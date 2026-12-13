use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MAX_AVATAR_BYTES: usize = 64 * 1024;

fn default_minimize_to_tray() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserAccount {
    pub nickname: String,
    pub avatar_png: Option<Vec<u8>>,
    #[serde(default = "default_minimize_to_tray")]
    pub minimize_to_tray: bool,
}

impl Default for UserAccount {
    fn default() -> Self {
        let nickname =
            std::env::var("COMPUTERNAME").unwrap_or_else(|_| "ShareXcreen-PC".to_string());
        Self {
            nickname,
            avatar_png: None,
            minimize_to_tray: true,
        }
    }
}

impl UserAccount {
    pub fn default_path() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA") {
            PathBuf::from(appdata)
                .join("ShareXcreen")
                .join("account.json")
        } else {
            PathBuf::from("sharexcreen_account.json")
        }
    }

    pub fn load_or_default(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(mut acc) = serde_json::from_str::<Self>(&raw) else {
            return Self::default();
        };
        acc.sanitize();
        acc
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let mut copy = self.clone();
        copy.sanitize();
        if let Some(bytes) = &copy.avatar_png {
            if bytes.len() > MAX_AVATAR_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("Avatar excede o limite de {MAX_AVATAR_BYTES} bytes"),
                ));
            }
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(&copy)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, json)
    }

    pub fn sanitize(&mut self) {
        let trimmed = self.nickname.trim();
        if trimmed.is_empty() {
            self.nickname = Self::default().nickname;
        } else if trimmed != self.nickname {
            self.nickname = trimmed.to_string();
        }
        if let Some(bytes) = &self.avatar_png {
            if bytes.is_empty() || bytes.len() > MAX_AVATAR_BYTES {
                self.avatar_png = None;
            }
        }
    }

    /// Computes a crisp 1-2 character uppercase monogram from the account nickname.
    pub fn initials(&self) -> String {
        initials_for_name(&self.nickname)
    }
}

pub fn initials_for_name(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().filter(|w| !w.is_empty()).collect();
    if words.is_empty() {
        return "SX".to_string();
    }
    if words.len() >= 2 {
        let a = words[0].chars().next().unwrap_or('S');
        let b = words[1].chars().next().unwrap_or('X');
        return format!("{a}{b}").to_uppercase();
    }
    let chars: Vec<char> = words[0].chars().take(2).collect();
    chars.into_iter().collect::<String>().to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_account_json_roundtrip_and_oversized_avatar_rejection() {
        let dir = std::env::temp_dir().join(format!(
            "sxc_account_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("account.json");

        let acc = UserAccount {
            nickname: "João Silva".to_string(),
            avatar_png: Some(vec![137, 80, 78, 71, 1, 2, 3, 4]),
            minimize_to_tray: false,
        };
        acc.save(&path).unwrap();

        let loaded = UserAccount::load_or_default(&path);
        assert_eq!(loaded, acc);
        assert!(!loaded.minimize_to_tray);

        // Legacy JSON without minimize_to_tray defaults to true
        let legacy_json = r#"{"nickname":"LegacyUser","avatar_png":null}"#;
        let legacy: UserAccount = serde_json::from_str(legacy_json).unwrap();
        assert!(legacy.minimize_to_tray);

        // Oversized avatar gets sanitized to None on load
        let mut oversized = UserAccount {
            nickname: "  TestUser  ".to_string(),
            avatar_png: Some(vec![9u8; MAX_AVATAR_BYTES + 1]),
            minimize_to_tray: true,
        };
        oversized.sanitize();
        assert_eq!(oversized.nickname, "TestUser");
        assert!(oversized.avatar_png.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn initials_computes_clean_monograms() {
        assert_eq!(initials_for_name("João Silva"), "JS");
        assert_eq!(initials_for_name("Admin"), "AD");
        assert_eq!(initials_for_name("x"), "X");
        assert_eq!(initials_for_name("   "), "SX");
    }
}
