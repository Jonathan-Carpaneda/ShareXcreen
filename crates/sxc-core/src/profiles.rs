use serde::{Deserialize, Serialize};
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodecPreference {
    Auto,
    H264,
    Hevc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RateControlMode {
    Cbr,
    Vbr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionPreset {
    Native,
    Custom { width: u32, height: u32 },
}

impl ResolutionPreset {
    /// Resolves the target capture/encode resolution given source dimensions,
    /// guaranteeing even dimensions and a minimum of 64x64.
    pub fn resolve(self, src_w: u32, src_h: u32) -> (u32, u32) {
        let (raw_w, raw_h) = match self {
            ResolutionPreset::Native => (src_w, src_h),
            ResolutionPreset::Custom { width, height } => (width, height),
        };
        let even_w = (raw_w & !1).max(64);
        let even_h = (raw_h & !1).max(64);
        (even_w, even_h)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioSourceMode {
    Muted,
    Desktop,
    Process { pid: u32, name: String },
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioConfig {
    pub mode: AudioSourceMode,
    pub sample_rate: u32,
    pub channels: u16,
    pub use_adpcm: bool,
    #[serde(default = "default_true")]
    pub exclude_discord_audio: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            mode: AudioSourceMode::Desktop,
            sample_rate: 48_000,
            channels: 2,
            use_adpcm: true,
            exclude_discord_audio: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharingProfile {
    pub id: String,
    pub name: String,
    pub description: String,
    pub resolution: ResolutionPreset,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub max_bitrate_kbps: u32,
    pub rate_control: RateControlMode,
    pub codec: VideoCodecPreference,
    pub keyframe_interval_secs: u32,
    pub low_latency: bool,
    #[serde(default = "default_true")]
    pub adaptive_bitrate: bool,
    pub audio: AudioConfig,
}

#[derive(Debug, Error)]
pub enum ProfileError {
    #[error("FPS ({0}) must be between 1 and 240")]
    InvalidFps(u32),
    #[error("Bitrate ({0} kbps) must be at least 200 kbps")]
    BitrateTooLow(u32),
    #[error("Max bitrate ({max} kbps) cannot be lower than target bitrate ({target} kbps)")]
    InvalidMaxBitrate { target: u32, max: u32 },
    #[error("Custom resolution {width}x{height} must have even dimensions >= 64x64")]
    InvalidResolution { width: u32, height: u32 },
    #[error("Keyframe interval ({0}s) must be between 1 and 30")]
    InvalidKeyframeInterval(u32),
    #[error("Invalid audio sample rate ({0} Hz); supported: 44100, 48000")]
    InvalidSampleRate(u32),
    #[error("Invalid audio channel count ({0}); supported: 1 or 2")]
    InvalidChannels(u16),
    #[error("Profile id cannot be empty")]
    EmptyId,
    #[error("Profile name cannot be empty")]
    EmptyName,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

impl SharingProfile {
    /// Returns the 6 built-in standard screen sharing profiles.
    pub fn builtins() -> Vec<SharingProfile> {
        vec![
            SharingProfile {
                id: "auto_adaptive".to_string(),
                name: "Automático (Recomendado)".to_string(),
                description:
                    "1080p 60 FPS com ajuste automático de bitrate (ABR) para evitar travamentos em qualquer conexão."
                        .to_string(),
                resolution: ResolutionPreset::Custom {
                    width: 1920,
                    height: 1080,
                },
                fps: 60,
                bitrate_kbps: 10_000,
                max_bitrate_kbps: 14_000,
                rate_control: RateControlMode::Cbr,
                codec: VideoCodecPreference::H264,
                keyframe_interval_secs: 1,
                low_latency: true,
                adaptive_bitrate: true,
                audio: AudioConfig::default(),
            },
            SharingProfile {
                id: "gaming_low_latency".to_string(),
                name: "Jogos / Baixa Latência".to_string(),
                description: "1080p 60 FPS em CBR com latência mínima na GPU detectada.".to_string(),
                resolution: ResolutionPreset::Custom {
                    width: 1920,
                    height: 1080,
                },
                fps: 60,
                bitrate_kbps: 15_000,
                max_bitrate_kbps: 15_000,
                rate_control: RateControlMode::Cbr,
                codec: VideoCodecPreference::H264,
                keyframe_interval_secs: 1,
                low_latency: true,
                adaptive_bitrate: true,
                audio: AudioConfig::default(),
            },
            SharingProfile {
                id: "balanced".to_string(),
                name: "Equilibrado".to_string(),
                description: "1080p 30 FPS para uso geral e reuniões fluidas.".to_string(),
                resolution: ResolutionPreset::Custom {
                    width: 1920,
                    height: 1080,
                },
                fps: 30,
                bitrate_kbps: 8_000,
                max_bitrate_kbps: 12_000,
                rate_control: RateControlMode::Vbr,
                codec: VideoCodecPreference::H264,
                keyframe_interval_secs: 2,
                low_latency: true,
                adaptive_bitrate: true,
                audio: AudioConfig::default(),
            },
            SharingProfile {
                id: "high_quality".to_string(),
                name: "Alta Qualidade / Cinema".to_string(),
                description: "Resolução nativa 60 FPS com máxima definição (HEVC/H.264).".to_string(),
                resolution: ResolutionPreset::Native,
                fps: 60,
                bitrate_kbps: 25_000,
                max_bitrate_kbps: 35_000,
                rate_control: RateControlMode::Vbr,
                codec: VideoCodecPreference::Auto,
                keyframe_interval_secs: 2,
                low_latency: true,
                adaptive_bitrate: true,
                audio: AudioConfig::default(),
            },
            SharingProfile {
                id: "presentation_text".to_string(),
                name: "Texto / Apresentação / Código".to_string(),
                description: "Resolução nativa 15 FPS otimizada para nitidez de texto.".to_string(),
                resolution: ResolutionPreset::Native,
                fps: 15,
                bitrate_kbps: 4_000,
                max_bitrate_kbps: 6_000,
                rate_control: RateControlMode::Vbr,
                codec: VideoCodecPreference::H264,
                keyframe_interval_secs: 3,
                low_latency: false,
                adaptive_bitrate: true,
                audio: AudioConfig::default(),
            },
            SharingProfile {
                id: "bandwidth_saver".to_string(),
                name: "Economia de Banda".to_string(),
                description: "720p 24 FPS para conexões lentas ou móveis.".to_string(),
                resolution: ResolutionPreset::Custom {
                    width: 1280,
                    height: 720,
                },
                fps: 24,
                bitrate_kbps: 2_500,
                max_bitrate_kbps: 2_500,
                rate_control: RateControlMode::Cbr,
                codec: VideoCodecPreference::H264,
                keyframe_interval_secs: 2,
                low_latency: true,
                adaptive_bitrate: true,
                audio: AudioConfig::default(),
            },
        ]
    }

    pub fn by_id(id: &str) -> Option<SharingProfile> {
        Self::builtins().into_iter().find(|p| p.id == id)
    }

    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.id.trim().is_empty() {
            return Err(ProfileError::EmptyId);
        }
        if self.name.trim().is_empty() {
            return Err(ProfileError::EmptyName);
        }
        if !(1..=240).contains(&self.fps) {
            return Err(ProfileError::InvalidFps(self.fps));
        }
        if self.bitrate_kbps < 200 {
            return Err(ProfileError::BitrateTooLow(self.bitrate_kbps));
        }
        if self.max_bitrate_kbps < self.bitrate_kbps {
            return Err(ProfileError::InvalidMaxBitrate {
                target: self.bitrate_kbps,
                max: self.max_bitrate_kbps,
            });
        }
        if let ResolutionPreset::Custom { width, height } = self.resolution {
            if width < 64 || height < 64 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
                return Err(ProfileError::InvalidResolution { width, height });
            }
        }
        if !(1..=30).contains(&self.keyframe_interval_secs) {
            return Err(ProfileError::InvalidKeyframeInterval(
                self.keyframe_interval_secs,
            ));
        }
        if !matches!(self.audio.sample_rate, 44_100 | 48_000) {
            return Err(ProfileError::InvalidSampleRate(self.audio.sample_rate));
        }
        if !matches!(self.audio.channels, 1 | 2) {
            return Err(ProfileError::InvalidChannels(self.audio.channels));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileStore {
    pub profiles: Vec<SharingProfile>,
}

impl Default for ProfileStore {
    fn default() -> Self {
        Self {
            profiles: SharingProfile::builtins(),
        }
    }
}

impl ProfileStore {
    pub fn load_or_default(path: &Path) -> Result<Self, ProfileError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path)?;
        let store: Self = serde_json::from_str(&raw)?;
        for profile in &store.profiles {
            profile.validate()?;
        }
        Ok(store)
    }

    pub fn save(&self, path: &Path) -> Result<(), ProfileError> {
        for profile in &self.profiles {
            profile.validate()?;
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    pub fn upsert(&mut self, profile: SharingProfile) -> Result<(), ProfileError> {
        profile.validate()?;
        if let Some(existing) = self.profiles.iter_mut().find(|p| p.id == profile.id) {
            *existing = profile;
        } else {
            self.profiles.push(profile);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_are_all_valid_and_unique() {
        let builtins = SharingProfile::builtins();
        assert_eq!(builtins.len(), 6);
        let expected_ids = [
            "auto_adaptive",
            "gaming_low_latency",
            "balanced",
            "high_quality",
            "presentation_text",
            "bandwidth_saver",
        ];
        for id in expected_ids {
            let p = SharingProfile::by_id(id).unwrap_or_else(|| panic!("Missing builtin {id}"));
            p.validate().expect("Builtin profile should validate");
        }
    }

    #[test]
    fn resolution_resolve_enforces_even_minimum() {
        assert_eq!(ResolutionPreset::Native.resolve(1921, 1081), (1920, 1080));
        assert_eq!(ResolutionPreset::Native.resolve(32, 17), (64, 64));
        assert_eq!(
            ResolutionPreset::Custom {
                width: 1281,
                height: 721
            }
            .resolve(3840, 2160),
            (1280, 720)
        );
    }

    #[test]
    fn validate_rejects_invalid_profiles() {
        let mut p = SharingProfile::by_id("balanced").unwrap();
        p.fps = 0;
        assert!(matches!(p.validate(), Err(ProfileError::InvalidFps(0))));

        let mut p = SharingProfile::by_id("balanced").unwrap();
        p.bitrate_kbps = 100;
        assert!(matches!(p.validate(), Err(ProfileError::BitrateTooLow(100))));

        let mut p = SharingProfile::by_id("balanced").unwrap();
        p.max_bitrate_kbps = 4_000;
        assert!(matches!(
            p.validate(),
            Err(ProfileError::InvalidMaxBitrate { .. })
        ));

        let mut p = SharingProfile::by_id("balanced").unwrap();
        p.resolution = ResolutionPreset::Custom {
            width: 1921,
            height: 1080,
        };
        assert!(matches!(
            p.validate(),
            Err(ProfileError::InvalidResolution { .. })
        ));

        let mut p = SharingProfile::by_id("balanced").unwrap();
        p.audio.channels = 6;
        assert!(matches!(
            p.validate(),
            Err(ProfileError::InvalidChannels(6))
        ));
    }

    #[test]
    fn profile_store_json_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "sxc_profile_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("profiles.json");

        let mut store = ProfileStore::load_or_default(&path).unwrap();
        assert_eq!(store.profiles.len(), 6);

        let mut custom = SharingProfile::by_id("balanced").unwrap();
        custom.id = "custom_app".to_string();
        custom.name = "Custom App".to_string();
        custom.audio.mode = AudioSourceMode::Process {
            pid: 4242,
            name: "game.exe".to_string(),
        };
        store.upsert(custom.clone()).unwrap();
        store.save(&path).unwrap();

        let reloaded = ProfileStore::load_or_default(&path).unwrap();
        assert_eq!(reloaded.profiles.len(), 7);
        assert_eq!(
            reloaded
                .profiles
                .iter()
                .find(|p| p.id == "custom_app")
                .unwrap(),
            &custom
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
