use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use iroh::EndpointAddr;
use serde::{Deserialize, Serialize};

pub const TICKET_PREFIX: &str = "sxc://";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomTicket {
    pub room_name: String,
    pub host_name: String,
    pub endpoint_addr: EndpointAddr,
    pub requires_password: bool,
}

impl RoomTicket {
    pub fn encode(&self) -> Result<String> {
        let json = serde_json::to_vec(self).context("Failed to serialize RoomTicket")?;
        let b64 = URL_SAFE_NO_PAD.encode(json);
        Ok(format!("{TICKET_PREFIX}{b64}"))
    }

    pub fn decode(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let encoded = trimmed
            .strip_prefix(TICKET_PREFIX)
            .ok_or_else(|| anyhow!("Invalid ticket: expected '{TICKET_PREFIX}' prefix"))?;
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .context("Invalid ticket base64 payload")?;
        let ticket: Self =
            serde_json::from_slice(&bytes).context("Invalid ticket JSON payload")?;
        if ticket.room_name.trim().is_empty() {
            return Err(anyhow!("Ticket room_name cannot be empty"));
        }
        Ok(ticket)
    }

    /// Returns a copy stripped of stale direct IP:port addresses, keeping only the host's
    /// Ed25519 `EndpointId` so Iroh N0 discovery resolves fresh relay/direct addresses after a host restart.
    pub fn without_stale_addrs(&self) -> Self {
        Self {
            room_name: self.room_name.clone(),
            host_name: self.host_name.clone(),
            endpoint_addr: EndpointAddr::new(self.endpoint_addr.id),
            requires_password: self.requires_password,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    #[test]
    fn room_ticket_encode_decode_roundtrip_and_rejection() {
        let secret = SecretKey::generate();
        let addr = EndpointAddr::new(secret.public());

        let ticket = RoomTicket {
            room_name: "Sala-Gamer".to_string(),
            host_name: "Desktop-RTX".to_string(),
            endpoint_addr: addr,
            requires_password: true,
        };

        let encoded = ticket.encode().unwrap();
        assert!(encoded.starts_with(TICKET_PREFIX));

        let decoded = RoomTicket::decode(&encoded).unwrap();
        assert_eq!(decoded, ticket);

        assert!(RoomTicket::decode("http://invalid").is_err());
        assert!(RoomTicket::decode("sxc://!!!not-base64!!!").is_err());
    }

    #[test]
    fn without_stale_addrs_strips_ip_addrs_and_keeps_endpoint_id() {
        let secret = SecretKey::generate();
        let socket: std::net::SocketAddr = "127.0.0.1:45678".parse().unwrap();
        let addr = EndpointAddr::new(secret.public()).with_ip_addr(socket);
        let ticket = RoomTicket {
            room_name: "Sala-Teste".to_string(),
            host_name: "Host-PC".to_string(),
            endpoint_addr: addr,
            requires_password: true,
        };
        assert_eq!(ticket.endpoint_addr.ip_addrs().count(), 1);

        let stripped = ticket.without_stale_addrs();
        assert_eq!(stripped.endpoint_addr.id, secret.public());
        assert_eq!(stripped.endpoint_addr.ip_addrs().count(), 0);
        assert_eq!(stripped.room_name, "Sala-Teste");
        assert_eq!(stripped.host_name, "Host-PC");
        assert!(stripped.requires_password);
    }
}
