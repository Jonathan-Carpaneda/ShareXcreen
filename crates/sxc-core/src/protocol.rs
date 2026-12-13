use crate::profiles::SharingProfile;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PROTOCOL_VERSION: u16 = 1;
pub const ALPN_SHAREXCREEN: &[u8] = b"sharexcreen/1";
pub const MAX_FRAME_SIZE: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerSummary {
    pub peer_name: String,
    pub virtual_ip: String,
    pub rtt_ms: u32,
    pub transport: String,
    pub avatar_png: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamQualityTier {
    High,
    Low,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ViewerQualityPreference {
    Auto,
    High,
    Low,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlMessage {
    AuthChallenge {
        nonce: [u8; 32],
        room_name: String,
        host_name: String,
    },
    AuthResponse {
        peer_name: String,
        hmac: [u8; 32],
        avatar_png: Option<Vec<u8>>,
    },
    AuthResult {
        accepted: bool,
        reason: Option<String>,
        virtual_ip: String,
        active_profile: SharingProfile,
        encoder_info: String,
        host_avatar_png: Option<Vec<u8>>,
    },
    PeerRosterUpdate {
        peers: Vec<PeerSummary>,
    },
    RequestKeyframe,
    ChangeProfile(SharingProfile),
    Ping {
        seq: u64,
        sent_unix_ms: u64,
    },
    Pong {
        seq: u64,
        sent_unix_ms: u64,
    },
    ViewerQualityReport {
        preference: ViewerQualityPreference,
        rtt_ms: u32,
        dropped_frames: u64,
    },
    QualityTierChanged {
        tier: StreamQualityTier,
        width: u16,
        height: u16,
        fps: u32,
    },
    StopStream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireVideoCodec {
    H264,
    Hevc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoPacketHeader {
    pub seq: u64,
    pub timestamp_us: u64,
    pub codec: WireVideoCodec,
    pub width: u16,
    pub height: u16,
    pub is_keyframe: bool,
    pub payload_len: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireAudioEncoding {
    Pcm16,
    ImaAdpcm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPacketHeader {
    pub seq: u64,
    pub timestamp_us: u64,
    pub encoding: WireAudioEncoding,
    pub sample_rate: u32,
    pub channels: u16,
    pub frame_samples: u32,
    pub payload_len: u32,
}

#[derive(Debug, Error)]
pub enum WireError {
    #[error("Frame size {0} exceeds maximum allowed {MAX_FRAME_SIZE}")]
    FrameTooLarge(usize),
    #[error("Truncated frame: expected {expected} bytes, got {actual}")]
    TruncatedFrame { expected: usize, actual: usize },
    #[error("Serialization error: {0}")]
    Bincode(#[from] bincode::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, WireError> {
    let payload = bincode::serialize(msg)?;
    if payload.len() > MAX_FRAME_SIZE {
        return Err(WireError::FrameTooLarge(payload.len()));
    }
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

pub fn decode_frame<T: for<'de> Deserialize<'de>>(frame: &[u8]) -> Result<T, WireError> {
    if frame.len() < 4 {
        return Err(WireError::TruncatedFrame {
            expected: 4,
            actual: frame.len(),
        });
    }
    let len = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
    if len > MAX_FRAME_SIZE {
        return Err(WireError::FrameTooLarge(len));
    }
    let body = &frame[4..];
    if body.len() < len {
        return Err(WireError::TruncatedFrame {
            expected: len,
            actual: body.len(),
        });
    }
    Ok(bincode::deserialize(&body[..len])?)
}

pub async fn write_message<W, T>(writer: &mut W, msg: &T) -> Result<(), WireError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let frame = encode_frame(msg)?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn read_message<R, T>(reader: &mut R) -> Result<T, WireError>
where
    R: AsyncRead + Unpin,
    T: for<'de> Deserialize<'de>,
{
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_SIZE {
        return Err(WireError::FrameTooLarge(len));
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    Ok(bincode::deserialize(&body)?)
}

/// Computes a deterministic 32-byte authentication tag bound to password, room_name, and challenge nonce.
pub fn compute_room_auth_tag(password: &str, room_name: &str, nonce: &[u8; 32]) -> [u8; 32] {
    let context = format!("sharexcreen-room-auth-v1:{room_name}");
    let key = blake3::derive_key(&context, password.as_bytes());
    let hash = blake3::keyed_hash(&key, nonce);
    *hash.as_bytes()
}

/// Constant-time verification of two 32-byte authentication tags.
pub fn verify_room_auth_tag(expected: &[u8; 32], actual: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (a, b) in expected.iter().zip(actual.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::SharingProfile;

    #[tokio::test]
    async fn control_message_roundtrip_all_variants() {
        let profile = SharingProfile::by_id("gaming_low_latency").unwrap();
        let messages = vec![
            ControlMessage::AuthChallenge {
                nonce: [7u8; 32],
                room_name: "sala-1".to_string(),
                host_name: "PC-Host".to_string(),
            },
            ControlMessage::AuthResponse {
                peer_name: "PC-Viewer".to_string(),
                hmac: [9u8; 32],
                avatar_png: Some(vec![1, 2, 3, 4]),
            },
            ControlMessage::AuthResult {
                accepted: true,
                reason: None,
                virtual_ip: "26.10.20.30".to_string(),
                active_profile: profile.clone(),
                encoder_info: "NVIDIA NVENC H.264".to_string(),
                host_avatar_png: Some(vec![10, 20, 30]),
            },
            ControlMessage::PeerRosterUpdate {
                peers: vec![PeerSummary {
                    peer_name: "PC-Viewer".to_string(),
                    virtual_ip: "26.10.20.31".to_string(),
                    rtt_ms: 4,
                    transport: "P2P".to_string(),
                    avatar_png: Some(vec![5, 6, 7, 8]),
                }],
            },
            ControlMessage::RequestKeyframe,
            ControlMessage::ChangeProfile(profile),
            ControlMessage::Ping {
                seq: 42,
                sent_unix_ms: 1234567,
            },
            ControlMessage::Pong {
                seq: 42,
                sent_unix_ms: 1234567,
            },
            ControlMessage::ViewerQualityReport {
                preference: ViewerQualityPreference::Auto,
                rtt_ms: 95,
                dropped_frames: 2,
            },
            ControlMessage::QualityTierChanged {
                tier: StreamQualityTier::Low,
                width: 1280,
                height: 720,
                fps: 30,
            },
            ControlMessage::StopStream,
        ];

        for msg in messages {
            let encoded = encode_frame(&msg).unwrap();
            let decoded: ControlMessage = decode_frame(&encoded).unwrap();
            assert_eq!(decoded, msg);

            let (mut tx, mut rx) = tokio::io::duplex(64 * 1024);
            write_message(&mut tx, &msg).await.unwrap();
            let async_decoded: ControlMessage = read_message(&mut rx).await.unwrap();
            assert_eq!(async_decoded, msg);
        }
    }

    #[test]
    fn video_and_audio_headers_roundtrip() {
        let vh = VideoPacketHeader {
            seq: 1001,
            timestamp_us: 99_500,
            codec: WireVideoCodec::H264,
            width: 1920,
            height: 1080,
            is_keyframe: true,
            payload_len: 45_123,
        };
        let v_bytes = encode_frame(&vh).unwrap();
        let vh_out: VideoPacketHeader = decode_frame(&v_bytes).unwrap();
        assert_eq!(vh, vh_out);

        let ah = AudioPacketHeader {
            seq: 55,
            timestamp_us: 20_000,
            encoding: WireAudioEncoding::ImaAdpcm,
            sample_rate: 48_000,
            channels: 2,
            frame_samples: 960,
            payload_len: 968,
        };
        let a_bytes = encode_frame(&ah).unwrap();
        let ah_out: AudioPacketHeader = decode_frame(&a_bytes).unwrap();
        assert_eq!(ah, ah_out);
    }

    #[test]
    fn oversized_frame_is_rejected() {
        let mut bad = Vec::new();
        bad.extend_from_slice(&((MAX_FRAME_SIZE as u32) + 1).to_be_bytes());
        bad.extend_from_slice(&[0u8; 16]);
        let res: Result<ControlMessage, WireError> = decode_frame(&bad);
        assert!(matches!(res, Err(WireError::FrameTooLarge(_))));
    }

    #[test]
    fn auth_tag_matches_and_rejects_wrong_inputs() {
        let nonce = [0xABu8; 32];
        let tag = compute_room_auth_tag("minha_senha", "sala_games", &nonce);
        let same = compute_room_auth_tag("minha_senha", "sala_games", &nonce);
        let wrong_pass = compute_room_auth_tag("outra_senha", "sala_games", &nonce);
        let wrong_room = compute_room_auth_tag("minha_senha", "outra_sala", &nonce);
        let wrong_nonce = compute_room_auth_tag("minha_senha", "sala_games", &[0xCDu8; 32]);

        assert!(verify_room_auth_tag(&tag, &same));
        assert!(!verify_room_auth_tag(&tag, &wrong_pass));
        assert!(!verify_room_auth_tag(&tag, &wrong_room));
        assert!(!verify_room_auth_tag(&tag, &wrong_nonce));
    }
}
