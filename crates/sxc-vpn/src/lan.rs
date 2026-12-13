use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;
use tokio::sync::RwLock;

pub const DEFAULT_LAN_PORT: u16 = 47821;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanBeacon {
    pub room_name: String,
    pub host_name: String,
    pub ticket: String,
    pub virtual_ip: String,
    pub timestamp_ms: u64,
}

impl LanBeacon {
    pub fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }
}

pub struct LanDiscovery {
    rooms: Arc<RwLock<HashMap<String, LanBeacon>>>,
    bind_addr: SocketAddr,
}

impl LanDiscovery {
    pub async fn bind(port: u16) -> Result<(Self, UdpSocket)> {
        let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port));
        let sock = UdpSocket::bind(addr)
            .await
            .context("Failed to bind LAN discovery UDP socket")?;
        sock.set_broadcast(true)?;
        let local = sock.local_addr()?;
        Ok((
            Self {
                rooms: Arc::new(RwLock::new(HashMap::new())),
                bind_addr: local,
            },
            sock,
        ))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.bind_addr
    }

    pub fn rooms_handle(&self) -> Arc<RwLock<HashMap<String, LanBeacon>>> {
        Arc::clone(&self.rooms)
    }

    pub async fn broadcast_beacon(sock: &UdpSocket, target: SocketAddr, beacon: &LanBeacon) -> Result<()> {
        let payload = serde_json::to_vec(beacon)?;
        sock.send_to(&payload, target).await?;
        Ok(())
    }

    pub async fn recv_once(&self, sock: &UdpSocket) -> Result<Option<LanBeacon>> {
        let mut buf = [0u8; 4096];
        let (len, _from) = sock.recv_from(&mut buf).await?;
        let Ok(beacon) = serde_json::from_slice::<LanBeacon>(&buf[..len]) else {
            return Ok(None);
        };
        let mut map = self.rooms.write().await;
        map.insert(beacon.ticket.clone(), beacon.clone());
        Ok(Some(beacon))
    }

    pub async fn list_active_rooms(&self, max_age: Duration) -> Vec<LanBeacon> {
        let now = LanBeacon::now_ms();
        let max_age_ms = max_age.as_millis() as u64;
        let mut map = self.rooms.write().await;
        map.retain(|_, b| now.saturating_sub(b.timestamp_ms) <= max_age_ms);
        let mut list: Vec<LanBeacon> = map.values().cloned().collect();
        list.sort_by(|a, b| a.room_name.cmp(&b.room_name));
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lan_beacon_localhost_discovery_roundtrip() {
        let (listener, rx_sock) = LanDiscovery::bind(0).await.unwrap();
        let (_, tx_sock) = LanDiscovery::bind(0).await.unwrap();

        let beacon = LanBeacon {
            room_name: "Sala-LAN".to_string(),
            host_name: "PC-1".to_string(),
            ticket: "sxc://test-ticket".to_string(),
            virtual_ip: "26.1.2.3".to_string(),
            timestamp_ms: LanBeacon::now_ms(),
        };

        let target = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, listener.local_addr().port()));
        LanDiscovery::broadcast_beacon(&tx_sock, target, &beacon)
            .await
            .unwrap();

        let received = tokio::time::timeout(Duration::from_secs(2), listener.recv_once(&rx_sock))
            .await
            .expect("recv timed out")
            .unwrap()
            .expect("valid beacon expected");

        assert_eq!(received.room_name, "Sala-LAN");
        assert_eq!(received.virtual_ip, "26.1.2.3");

        let active = listener.list_active_rooms(Duration::from_secs(10)).await;
        assert_eq!(active.len(), 1);
    }
}
