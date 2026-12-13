use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

pub fn default_session_path() -> PathBuf {
    if let Ok(appdata) = std::env::var("APPDATA") {
        PathBuf::from(appdata)
            .join("ShareXcreen")
            .join("session.bin")
    } else {
        PathBuf::from("sharexcreen_session.bin")
    }
}

/// Encrypts and persists the unlocked 32-byte Ed25519 key under the current Windows user's DPAPI key.
pub fn save_dpapi_secret(path: &Path, secret_key: &[u8; 32]) -> Result<()> {
    let mut raw = *secret_key;
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: raw.len() as u32,
        pbData: raw.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    let res = unsafe {
        CryptProtectData(
            &in_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    raw.fill(0);
    res.context("CryptProtectData failed")?;

    if out_blob.pbData.is_null() || out_blob.cbData == 0 {
        return Err(anyhow!("CryptProtectData returned empty buffer"));
    }

    let encrypted =
        unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) }.to_vec();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(out_blob.pbData.cast())));
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, encrypted).context("Failed to write DPAPI session file")?;
    Ok(())
}

/// Loads and decrypts the Windows DPAPI-protected 32-byte Ed25519 key if present and valid.
pub fn load_dpapi_secret(path: &Path) -> Option<[u8; 32]> {
    let mut bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }

    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_mut_ptr(),
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    let ok = unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    }
    .is_ok();

    if !ok || out_blob.pbData.is_null() {
        return None;
    }

    let mut result = None;
    unsafe {
        let slice = std::slice::from_raw_parts_mut(out_blob.pbData, out_blob.cbData as usize);
        if slice.len() == 32 {
            let mut key = [0u8; 32];
            key.copy_from_slice(slice);
            result = Some(key);
        }
        slice.fill(0);
        let _ = LocalFree(Some(HLOCAL(out_blob.pbData.cast())));
    }
    result
}

/// Removes any cached DPAPI login session file.
pub fn clear_dpapi_secret(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_secret_roundtrip_and_clear() {
        let dir = std::env::temp_dir().join(format!(
            "sxc_dpapi_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("session.bin");
        let secret = [42u8; 32];

        save_dpapi_secret(&path, &secret).expect("save_dpapi_secret should succeed");
        let raw_disk = std::fs::read(&path).unwrap();
        assert_ne!(raw_disk, secret);

        let loaded = load_dpapi_secret(&path).expect("load_dpapi_secret should decrypt key");
        assert_eq!(loaded, secret);

        clear_dpapi_secret(&path);
        assert!(load_dpapi_secret(&path).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
