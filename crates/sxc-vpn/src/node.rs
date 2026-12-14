use anyhow::{anyhow, Context, Result};
use iroh::endpoint::{presets, Connection, QuicTransportConfig, RecvStream, SendStream, VarInt};
use iroh::{Endpoint, EndpointAddr};
use rand::RngCore;
use std::collections::HashSet;
use std::net::Ipv4Addr;
use sxc_core::account::MAX_AVATAR_BYTES;
use sxc_core::profiles::SharingProfile;
use sxc_core::protocol::{
    compute_room_auth_tag, read_message, verify_room_auth_tag, write_message, ControlMessage,
    ALPN_SHAREXCREEN,
};
use sxc_core::security::encode_hex_32;

use crate::ticket::RoomTicket;
use crate::virtual_ip::derive_virtual_ip;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VpnMode {
    /// Full P2P + NAT hole-punching + N0 relay + UPnP portmapper.
    InternetAndLan,
    /// Direct local socket mode without external discovery/relay (deterministic for tests).
    LocalOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionPath {
    LanDirect,
    P2pDirect,
    RelayEncrypted,
    Unknown,
}

impl ConnectionPath {
    pub fn label(self) -> &'static str {
        match self {
            ConnectionPath::LanDirect => "LAN Direto",
            ConnectionPath::P2pDirect => "P2P Direto",
            ConnectionPath::RelayEncrypted => "Relay Criptografado",
            ConnectionPath::Unknown => "Conectado",
        }
    }
}

#[derive(Debug, Clone)]
pub struct VpnConfig {
    pub peer_name: String,
    pub mode: VpnMode,
    pub enable_lan_discovery: bool,
    pub avatar_png: Option<Vec<u8>>,
    pub secret_key: Option<[u8; 32]>,
}

impl Default for VpnConfig {
    fn default() -> Self {
        Self {
            peer_name: hostname_default(),
            mode: VpnMode::InternetAndLan,
            enable_lan_discovery: true,
            avatar_png: None,
            secret_key: None,
        }
    }
}

fn hostname_default() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "ShareXcreen-PC".to_string())
}

pub struct RoomHandle {
    pub ticket: RoomTicket,
    pub ticket_string: String,
    pub room_name: String,
    pub password: String,
}

pub struct AuthenticatedPeer {
    pub connection: Connection,
    pub ctrl_send: SendStream,
    pub ctrl_recv: RecvStream,
    pub peer_name: String,
    pub public_key: [u8; 32],
    pub virtual_ip: Ipv4Addr,
    pub active_profile: SharingProfile,
    pub encoder_info: String,
    pub avatar_png: Option<Vec<u8>>,
}

/// Derives `(public_key_hex, virtual_ip)` deterministically from a 32-byte Ed25519 secret key.
pub fn derive_identity_from_secret(secret_key: &[u8; 32]) -> (String, String) {
    let sk = iroh::SecretKey::from_bytes(secret_key);
    let pk_bytes = *sk.public().as_bytes();
    (
        encode_hex_32(&pk_bytes),
        derive_virtual_ip(&pk_bytes).to_string(),
    )
}

/// Derives the 32-byte Ed25519 public key from a 32-byte secret key.
pub fn derive_public_key_bytes(secret_key: &[u8; 32]) -> [u8; 32] {
    *iroh::SecretKey::from_bytes(secret_key).public().as_bytes()
}

/// Bounds QUIC flow-control windows so CGNAT/WAN relays cannot queue multi-second video bursts,
/// while providing enough BDP headroom (384 KiB/stream ≈ 10+ Mbps even at 300 ms relay RTT).
fn streaming_transport_config() -> QuicTransportConfig {
    QuicTransportConfig::builder()
        .send_window(768 * 1024)
        .stream_receive_window(VarInt::from_u32(384 * 1024))
        .receive_window(VarInt::from_u32(1024 * 1024))
        .keep_alive_interval(std::time::Duration::from_secs(3))
        .build()
}

pub struct VpnNode {
    endpoint: Endpoint,
    virtual_ip: Ipv4Addr,
    peer_name: String,
    mode: VpnMode,
    avatar_png: Option<Vec<u8>>,
}

impl VpnNode {
    pub async fn bind(config: VpnConfig) -> Result<Self> {
        let endpoint = match config.mode {
            VpnMode::InternetAndLan => {
                let mut builder = Endpoint::builder(presets::N0)
                    .alpns(vec![ALPN_SHAREXCREEN.to_vec()])
                    .transport_config(streaming_transport_config());
                if let Some(sk) = config.secret_key {
                    builder = builder.secret_key(iroh::SecretKey::from_bytes(&sk));
                }
                builder
                    .bind()
                    .await
                    .context("Failed to bind iroh N0 endpoint")?
            }
            VpnMode::LocalOnly => {
                let mut builder = Endpoint::builder(presets::Minimal)
                    .alpns(vec![ALPN_SHAREXCREEN.to_vec()])
                    .transport_config(streaming_transport_config());
                if let Some(sk) = config.secret_key {
                    builder = builder.secret_key(iroh::SecretKey::from_bytes(&sk));
                }
                builder
                    .bind()
                    .await
                    .context("Failed to bind iroh LocalOnly endpoint")?
            }
        };

        let id_bytes = endpoint.id().as_bytes().to_vec();
        let virtual_ip = derive_virtual_ip(&id_bytes);

        let avatar_png = config
            .avatar_png
            .filter(|b| !b.is_empty() && b.len() <= MAX_AVATAR_BYTES);

        Ok(Self {
            endpoint,
            virtual_ip,
            peer_name: config.peer_name,
            mode: config.mode,
            avatar_png,
        })
    }

    pub fn virtual_ip(&self) -> Ipv4Addr {
        self.virtual_ip
    }

    pub fn peer_name(&self) -> &str {
        &self.peer_name
    }

    pub fn mode(&self) -> VpnMode {
        self.mode
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn endpoint_addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    pub async fn create_room(&self, room_name: String, password: String) -> Result<RoomHandle> {
        if self.mode == VpnMode::InternetAndLan {
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                self.endpoint.online(),
            )
            .await;
        }
        let mut addr = self.endpoint.addr();
        for sock in self.endpoint.bound_sockets() {
            let mapped = match sock {
                std::net::SocketAddr::V4(v4) if v4.ip().is_unspecified() => {
                    std::net::SocketAddr::V4(std::net::SocketAddrV4::new(
                        std::net::Ipv4Addr::LOCALHOST,
                        v4.port(),
                    ))
                }
                std::net::SocketAddr::V6(v6) if v6.ip().is_unspecified() => continue,
                other => other,
            };
            addr = addr.with_ip_addr(mapped);
        }
        let ticket = RoomTicket {
            room_name: room_name.clone(),
            host_name: self.peer_name.clone(),
            endpoint_addr: addr,
            requires_password: !password.is_empty(),
        };
        let ticket_string = ticket.encode()?;
        Ok(RoomHandle {
            ticket,
            ticket_string,
            room_name,
            password,
        })
    }

    pub async fn accept_authenticated(
        &self,
        room_name: &str,
        password: &str,
        active_profile: &SharingProfile,
        encoder_info: &str,
    ) -> Result<AuthenticatedPeer> {
        let incoming = self
            .endpoint
            .accept()
            .await
            .ok_or_else(|| anyhow!("Endpoint closed while waiting for incoming peer"))?;
        let conn = incoming
            .await
            .context("Failed to complete incoming QUIC handshake")?;

        self.authenticate_incoming(conn, room_name, password, active_profile, encoder_info)
            .await
    }

    pub async fn authenticate_incoming(
        &self,
        conn: Connection,
        room_name: &str,
        password: &str,
        active_profile: &SharingProfile,
        encoder_info: &str,
    ) -> Result<AuthenticatedPeer> {
        self.authenticate_incoming_with_allowlist(
            conn,
            room_name,
            password,
            active_profile,
            encoder_info,
            None,
        )
        .await
    }

    pub async fn authenticate_incoming_with_allowlist(
        &self,
        conn: Connection,
        room_name: &str,
        password: &str,
        active_profile: &SharingProfile,
        encoder_info: &str,
        allowed_peers: Option<&HashSet<[u8; 32]>>,
    ) -> Result<AuthenticatedPeer> {
        let remote_pk = *conn.remote_id().as_bytes();
        // Host opens the control bi-stream and immediately writes AuthChallenge
        // so QUIC transmits the STREAM frame without deadlocking.
        let (mut ctrl_send, mut ctrl_recv) = conn
            .open_bi()
            .await
            .context("Failed to open control bi-stream")?;
        let _ = ctrl_send.set_priority(100);

        let mut nonce = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut nonce);

        write_message(
            &mut ctrl_send,
            &ControlMessage::AuthChallenge {
                nonce,
                room_name: room_name.to_string(),
                host_name: self.peer_name.clone(),
            },
        )
        .await?;

        let resp: ControlMessage = read_message(&mut ctrl_recv).await?;
        let ControlMessage::AuthResponse {
            peer_name,
            hmac,
            avatar_png,
        } = resp
        else {
            conn.close(1u32.into(), b"unexpected handshake message");
            return Err(anyhow!("Peer sent unexpected handshake message"));
        };
        let avatar_png = avatar_png.filter(|b| !b.is_empty() && b.len() <= MAX_AVATAR_BYTES);

        if let Some(allow) = allowed_peers {
            if !allow.contains(&remote_pk) {
                let _ = write_message(
                    &mut ctrl_send,
                    &ControlMessage::AuthResult {
                        accepted: false,
                        reason: Some(
                            "Acesso negado: você não foi convidado para esta transmissão."
                                .to_string(),
                        ),
                        virtual_ip: String::new(),
                        active_profile: active_profile.clone(),
                        encoder_info: String::new(),
                        host_avatar_png: None,
                    },
                )
                .await;
                let _ = ctrl_send.finish();
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                conn.close(3u32.into(), b"peer not in friend allowlist");
                return Err(anyhow!(
                    "Rejected peer '{peer_name}': Ed25519 key not in invited allowlist"
                ));
            }
        }

        let expected = compute_room_auth_tag(password, room_name, &nonce);
        if !verify_room_auth_tag(&expected, &hmac) {
            let _ = write_message(
                &mut ctrl_send,
                &ControlMessage::AuthResult {
                    accepted: false,
                    reason: Some("Senha da sala incorreta.".to_string()),
                    virtual_ip: String::new(),
                    active_profile: active_profile.clone(),
                    encoder_info: String::new(),
                    host_avatar_png: None,
                },
            )
            .await;
            let _ = ctrl_send.finish();
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            conn.close(2u32.into(), b"invalid room password");
            return Err(anyhow!("Rejected peer '{peer_name}': invalid room password"));
        }

        let remote_vip = derive_virtual_ip(&remote_pk);
        write_message(
            &mut ctrl_send,
            &ControlMessage::AuthResult {
                accepted: true,
                reason: None,
                virtual_ip: remote_vip.to_string(),
                active_profile: active_profile.clone(),
                encoder_info: encoder_info.to_string(),
                host_avatar_png: self.avatar_png.clone(),
            },
        )
        .await?;

        Ok(AuthenticatedPeer {
            connection: conn,
            ctrl_send,
            ctrl_recv,
            peer_name,
            public_key: remote_pk,
            virtual_ip: remote_vip,
            active_profile: active_profile.clone(),
            encoder_info: encoder_info.to_string(),
            avatar_png,
        })
    }

    pub async fn join_room(&self, ticket: &RoomTicket, password: &str) -> Result<AuthenticatedPeer> {
        if ticket.endpoint_addr.id == self.endpoint.id() {
            return Err(anyhow!(
                "Não é possível conectar usando a mesma chave Ed25519 do host; use o botão Assistir Live."
            ));
        }
        let conn = self
            .endpoint
            .connect(ticket.endpoint_addr.clone(), ALPN_SHAREXCREEN)
            .await
            .context("Failed to connect to host via iroh P2P")?;

        let (mut ctrl_send, mut ctrl_recv) = conn
            .accept_bi()
            .await
            .context("Failed to accept control bi-stream")?;
        let _ = ctrl_send.set_priority(100);

        let challenge: ControlMessage = read_message(&mut ctrl_recv).await?;
        let ControlMessage::AuthChallenge {
            nonce,
            room_name,
            host_name,
        } = challenge
        else {
            conn.close(1u32.into(), b"expected auth challenge");
            return Err(anyhow!("Host did not send AuthChallenge"));
        };

        let hmac = compute_room_auth_tag(password, &room_name, &nonce);
        write_message(
            &mut ctrl_send,
            &ControlMessage::AuthResponse {
                peer_name: self.peer_name.clone(),
                hmac,
                avatar_png: self.avatar_png.clone(),
            },
        )
        .await?;

        let result: ControlMessage = read_message(&mut ctrl_recv).await?;
        let ControlMessage::AuthResult {
            accepted,
            reason,
            virtual_ip: _,
            active_profile,
            encoder_info,
            host_avatar_png,
        } = result
        else {
            conn.close(1u32.into(), b"expected auth result");
            return Err(anyhow!("Host did not send AuthResult"));
        };

        if !accepted {
            conn.close(2u32.into(), b"auth rejected");
            return Err(anyhow!(
                "{}",
                reason.unwrap_or_else(|| "Autenticação recusada pelo host.".to_string())
            ));
        }

        let host_avatar_png =
            host_avatar_png.filter(|b| !b.is_empty() && b.len() <= MAX_AVATAR_BYTES);
        let remote_pk = *conn.remote_id().as_bytes();
        let host_vip = derive_virtual_ip(&remote_pk);
        Ok(AuthenticatedPeer {
            connection: conn,
            ctrl_send,
            ctrl_recv,
            peer_name: host_name,
            public_key: remote_pk,
            virtual_ip: host_vip,
            active_profile,
            encoder_info,
            avatar_png: host_avatar_png,
        })
    }

    pub async fn close(self) {
        self.endpoint.close().await;
    }
}

pub fn rtt_ms(conn: &Connection) -> f32 {
    let mut best_ms = None;
    for path in &conn.paths() {
        if path.is_selected() {
            best_ms = Some(path.rtt().as_secs_f32() * 1000.0);
            break;
        }
    }
    best_ms.unwrap_or(0.0)
}

pub fn connection_path(conn: &Connection) -> ConnectionPath {
    for path in &conn.paths() {
        if path.is_selected() {
            if path.is_relay() {
                return ConnectionPath::RelayEncrypted;
            }
            if let iroh::TransportAddr::Ip(ip_addr) = path.remote_addr() {
                let ip = ip_addr.ip();
                let is_lan = match ip {
                    std::net::IpAddr::V4(v4) => {
                        v4.is_loopback() || v4.is_private() || v4.is_link_local()
                    }
                    std::net::IpAddr::V6(v6) => v6.is_loopback(),
                };
                if is_lan {
                    return ConnectionPath::LanDirect;
                }
            }
            return ConnectionPath::P2pDirect;
        }
    }
    ConnectionPath::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn two_node_local_p2p_auth_ping_pong_and_wrong_password_rejection() {
        let host = VpnNode::bind(VpnConfig {
            peer_name: "Host-PC".to_string(),
            mode: VpnMode::LocalOnly,
            enable_lan_discovery: false,
            avatar_png: None,
            secret_key: None,
        })
        .await
        .expect("Host bind failed");

        let viewer = VpnNode::bind(VpnConfig {
            peer_name: "Viewer-PC".to_string(),
            mode: VpnMode::LocalOnly,
            enable_lan_discovery: false,
            avatar_png: None,
            secret_key: None,
        })
        .await
        .expect("Viewer bind failed");

        let room = host
            .create_room("Sala-Teste".to_string(), "segredo123".to_string())
            .await
            .unwrap();
        let ticket = RoomTicket::decode(&room.ticket_string).unwrap();
        let profile = SharingProfile::by_id("balanced").unwrap();

        // 1. Wrong password must be rejected cleanly (with hard timeout)
        let (h_res, v_res) = tokio::time::timeout(Duration::from_secs(10), async {
            let host_rej_fut =
                host.accept_authenticated(&room.room_name, &room.password, &profile, "NVENC");
            let viewer_rej_fut = viewer.join_room(&ticket, "errado");
            tokio::join!(host_rej_fut, viewer_rej_fut)
        })
        .await
        .expect("Wrong password test timed out");
        assert!(h_res.is_err(), "Host should reject wrong password");
        assert!(v_res.is_err(), "Viewer should see rejection error");

        // 2. Valid password must connect, exchange virtual IPs, and exchange Ping/Pong
        let host_ok_fut =
            host.accept_authenticated(&room.room_name, &room.password, &profile, "NVENC H.264");
        let viewer_ok_fut = viewer.join_room(&ticket, "segredo123");
        let (mut host_peer, mut viewer_peer) = tokio::time::timeout(Duration::from_secs(10), async {
            let (h, v) = tokio::join!(host_ok_fut, viewer_ok_fut);
            (h.expect("Host accept failed"), v.expect("Viewer join failed"))
        })
        .await
        .expect("Join timed out");

        assert_eq!(host_peer.peer_name, "Viewer-PC");
        assert_eq!(viewer_peer.peer_name, "Host-PC");
        assert_eq!(host_peer.virtual_ip, viewer.virtual_ip());
        assert_eq!(viewer_peer.virtual_ip, host.virtual_ip());
        assert_eq!(viewer_peer.encoder_info, "NVENC H.264");

        // Ping -> Pong roundtrip
        write_message(
            &mut viewer_peer.ctrl_send,
            &ControlMessage::Ping {
                seq: 7,
                sent_unix_ms: 1000,
            },
        )
        .await
        .unwrap();
        let ping: ControlMessage = read_message(&mut host_peer.ctrl_recv).await.unwrap();
        assert_eq!(
            ping,
            ControlMessage::Ping {
                seq: 7,
                sent_unix_ms: 1000
            }
        );
        write_message(
            &mut host_peer.ctrl_send,
            &ControlMessage::Pong {
                seq: 7,
                sent_unix_ms: 1000,
            },
        )
        .await
        .unwrap();
        let pong: ControlMessage = read_message(&mut viewer_peer.ctrl_recv).await.unwrap();
        assert_eq!(
            pong,
            ControlMessage::Pong {
                seq: 7,
                sent_unix_ms: 1000
            }
        );

        let _path = connection_path(&viewer_peer.connection);
        let _rtt = rtt_ms(&viewer_peer.connection);

        host.close().await;
        viewer.close().await;
    }

    #[tokio::test]
    async fn invite_only_allowlist_accepts_invited_friend_and_rejects_uninvited_peer() {
        let host_sk = [0x11u8; 32];
        let friend_sk = [0x22u8; 32];
        let stranger_sk = [0x33u8; 32];

        let (friend_pk_hex, _) = derive_identity_from_secret(&friend_sk);
        let friend_pk = sxc_core::security::parse_hex_32(&friend_pk_hex).unwrap();

        let host = VpnNode::bind(VpnConfig {
            peer_name: "Host".to_string(),
            mode: VpnMode::LocalOnly,
            enable_lan_discovery: false,
            avatar_png: None,
            secret_key: Some(host_sk),
        })
        .await
        .unwrap();
        let friend = VpnNode::bind(VpnConfig {
            peer_name: "Friend".to_string(),
            mode: VpnMode::LocalOnly,
            enable_lan_discovery: false,
            avatar_png: None,
            secret_key: Some(friend_sk),
        })
        .await
        .unwrap();
        let stranger = VpnNode::bind(VpnConfig {
            peer_name: "Stranger".to_string(),
            mode: VpnMode::LocalOnly,
            enable_lan_discovery: false,
            avatar_png: None,
            secret_key: Some(stranger_sk),
        })
        .await
        .unwrap();

        let room = host
            .create_room("VIP-Room".to_string(), "tok".to_string())
            .await
            .unwrap();
        let ticket = RoomTicket::decode(&room.ticket_string).unwrap();
        let profile = SharingProfile::by_id("balanced").unwrap();

        let mut allow = HashSet::new();
        allow.insert(friend_pk);

        // Stranger knows token/password but is NOT in Ed25519 allowlist -> rejected!
        let (h_rej, s_rej) = tokio::time::timeout(Duration::from_secs(10), async {
            let accept_fut = async {
                let conn = host.endpoint().accept().await.unwrap().await.unwrap();
                host.authenticate_incoming_with_allowlist(
                    conn,
                    &room.room_name,
                    &room.password,
                    &profile,
                    "NVENC",
                    Some(&allow),
                )
                .await
            };
            tokio::join!(accept_fut, stranger.join_room(&ticket, "tok"))
        })
        .await
        .unwrap();
        assert!(h_rej.is_err());
        assert!(s_rej.is_err());

        // Invited friend connects cleanly
        let (h_ok, f_ok) = tokio::time::timeout(Duration::from_secs(10), async {
            let accept_fut = async {
                let conn = host.endpoint().accept().await.unwrap().await.unwrap();
                host.authenticate_incoming_with_allowlist(
                    conn,
                    &room.room_name,
                    &room.password,
                    &profile,
                    "NVENC",
                    Some(&allow),
                )
                .await
            };
            tokio::join!(accept_fut, friend.join_room(&ticket, "tok"))
        })
        .await
        .unwrap();
        let h_peer = h_ok.expect("Invited friend should be accepted");
        let _f_peer = f_ok.expect("Friend join should succeed");
        assert_eq!(h_peer.public_key, friend_pk);

        host.close().await;
        friend.close().await;
        stranger.close().await;
    }
}
