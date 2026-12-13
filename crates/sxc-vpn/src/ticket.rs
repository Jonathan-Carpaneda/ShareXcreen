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
}
