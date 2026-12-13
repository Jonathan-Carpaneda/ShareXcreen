use anyhow::{Context, Result};
use std::ffi::OsStr;
use std::iter::once;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, RPC_E_CHANGED_MODE};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
use windows::Win32::UI::Shell::{
    FileOpenDialog, FOLDERID_Desktop, FOLDERID_Programs, IFileOpenDialog, IShellLinkW,
    SHGetKnownFolderPath, ShellLink, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, KNOWN_FOLDER_FLAG,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, PostMessageW, HWND_MESSAGE, WM_APP, WM_CLOSE,
};

pub const DEFAULT_REPO_URL: &str = "https://github.com/Jonathan-Carpaneda/ShareXcreen";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const TEMP_BUILD_REQUIRED_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const RECOMMENDED_FREE_BYTES: u64 = 6 * 1024 * 1024 * 1024;
pub const FINAL_INSTALLED_SIZE_MB: u64 = 45;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskSpaceInfo {
    pub available_bytes: u64,
    pub total_bytes: u64,
}

impl DiskSpaceInfo {
    pub fn has_enough_for_install(&self) -> bool {
        self.available_bytes >= TEMP_BUILD_REQUIRED_BYTES
    }

    pub fn is_tight_for_install(&self) -> bool {
        self.available_bytes >= TEMP_BUILD_REQUIRED_BYTES
            && self.available_bytes < RECOMMENDED_FREE_BYTES
    }

    pub fn used_fraction(&self) -> f32 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        let used = self.total_bytes.saturating_sub(self.available_bytes);
        (used as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
    }
}

fn existing_ancestor_for_disk_query(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    for anc in path.ancestors() {
        if anc.exists() {
            return Some(anc.to_path_buf());
        }
    }
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next() {
        let root = PathBuf::from(format!("{}\\", prefix.as_os_str().to_string_lossy()));
        if root.exists() {
            return Some(root);
        }
    }
    None
}

pub fn query_disk_space(path: &Path) -> Option<DiskSpaceInfo> {
    let target = existing_ancestor_for_disk_query(path)?;
    let wide = to_wide_null(&target);
    let mut avail: u64 = 0;
    let mut total: u64 = 0;
    let mut total_free: u64 = 0;
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut avail as *mut u64),
            Some(&mut total as *mut u64),
            Some(&mut total_free as *mut u64),
        )
        .ok()?;
    }
    Some(DiskSpaceInfo {
        available_bytes: avail,
        total_bytes: total,
    })
}

pub fn drive_label(path: &Path) -> String {
    if let Some(std::path::Component::Prefix(prefix)) = path.components().next() {
        let s = prefix.as_os_str().to_string_lossy();
        let bytes = s.as_bytes();
        if bytes.len() == 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
            return format!("Disco {}", s.to_ascii_uppercase());
        }
        if !s.is_empty() {
            return s.into_owned();
        }
    }
    "Disco selecionado".to_string()
}

pub fn format_storage_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let val = bytes as f64;
    if val >= TB {
        format!("{:.2} TB", val / TB)
    } else if val >= GB {
        format!("{:.1} GB", val / GB)
    } else {
        format!("{:.0} MB", val / MB)
    }
}

const UNINSTALL_REG_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\ShareXcreen";
const RUN_REG_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "ShareXcreen";

fn to_wide_null<S: AsRef<OsStr>>(s: S) -> Vec<u16> {
    s.as_ref().encode_wide().chain(once(0)).collect()
}

fn ensure_com_init() {
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if hr.is_err() && hr != RPC_E_CHANGED_MODE {
        // Best effort: COM may already be initialized in MTA on this thread.
    }
}

pub fn default_install_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        if !local.is_empty() {
            return PathBuf::from(local).join("ShareXcreen");
        }
    }
    PathBuf::from(r"C:\ShareXcreen")
}

pub fn github_zip_url(repo_url: &str) -> String {
    let trimmed = repo_url.trim().trim_end_matches('/');
    let clean = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    format!("{clean}/archive/refs/heads/main.zip")
}

pub fn cargo_bin_dir() -> Option<PathBuf> {
    let home = std::env::var("USERPROFILE").ok()?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(".cargo").join("bin"))
}

pub fn resolve_cargo_path() -> Option<PathBuf> {
    if Command::new("cargo")
        .arg("--version")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return Some(PathBuf::from("cargo"));
    }

    if let Some(bin_dir) = cargo_bin_dir() {
        let candidate = bin_dir.join("cargo.exe");
        if candidate.is_file()
            && Command::new(&candidate)
                .arg("--version")
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .is_ok_and(|o| o.status.success())
        {
            return Some(candidate);
        }
    }
    None
}

pub fn has_git() -> bool {
    Command::new("git")
        .arg("--version")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .is_ok_and(|o| o.status.success())
}

pub fn wait_for_process_exit(pid: u32, timeout_ms: u32) {
    if pid == 0 {
        return;
    }
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            let _ = WaitForSingleObject(handle, timeout_ms);
            let _ = CloseHandle(handle);
        }
    }
}

pub fn request_running_sharexcreen_exit() {
    const WM_TRAY_FORCE_QUIT: u32 = WM_APP + 7;
    unsafe {
        if let Ok(tray_hwnd) = FindWindowExW(
            Some(HWND_MESSAGE),
            None,
            w!("ShareXcreenTrayWindowClass"),
            PCWSTR::null(),
        ) {
            if !tray_hwnd.is_invalid() {
                let _ = PostMessageW(Some(tray_hwnd), WM_TRAY_FORCE_QUIT, Default::default(), Default::default());
            }
        }
        if let Ok(main_hwnd) = FindWindowW(
            PCWSTR::null(),
            w!("ShareXcreen — P2P Screen & Audio"),
        ) {
            if !main_hwnd.is_invalid() {
                let _ = PostMessageW(Some(main_hwnd), WM_CLOSE, Default::default(), Default::default());
            }
        }
    }
}

pub fn force_kill_sharexcreen_processes() {
    let _ = Command::new("taskkill")
        .args(["/F", "/IM", "sharexcreen.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

/// Safely replaces a Windows executable even if the target is temporarily locked,
/// falling back to renaming the old binary aside (`*.exe.old`) before copying the new one.
pub fn replace_binary_safe(src: &Path, dst: &Path) -> Result<()> {
    let backup = dst.with_extension("exe.old");
    if backup.exists() {
        let _ = std::fs::remove_file(&backup);
    }
    if std::fs::copy(src, dst).is_ok() {
        return Ok(());
    }
    if dst.exists() && std::fs::rename(dst, &backup).is_ok() {
        match std::fs::copy(src, dst) {
            Ok(_) => {
                let _ = std::fs::remove_file(&backup);
                return Ok(());
            }
            Err(copy_err) => {
                let _ = std::fs::rename(&backup, dst);
                return Err(copy_err).with_context(|| {
                    format!(
                        "Falha ao copiar executável para {} após mover versão anterior.",
                        dst.display()
                    )
                });
            }
        }
    }
    std::fs::copy(src, dst).map(|_| ()).with_context(|| {
        format!(
            "Falha ao copiar executável para {} (feche o ShareXcreen e tente novamente).",
            dst.display()
        )
    })
}

pub fn read_workspace_version_from_cargo_toml(src_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(src_dir.join("Cargo.toml")).ok()?;
    let mut in_pkg = false;
    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_pkg = t == "[workspace.package]";
            continue;
        }
        if in_pkg {
            if let Some(rest) = t.strip_prefix("version") {
                if let Some((_, val)) = rest.split_once('=') {
                    let clean = val.trim().trim_matches('"').trim_matches('\'');
                    if !clean.is_empty() {
                        return Some(clean.to_string());
                    }
                }
            }
        }
    }
    None
}

fn known_folder_path(folder_id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let pwstr = SHGetKnownFolderPath(folder_id, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let path_str = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.as_ptr().cast()));
        path_str.map(PathBuf::from)
    }
}

pub fn desktop_shortcut_path() -> Option<PathBuf> {
    known_folder_path(&FOLDERID_Desktop).map(|d| d.join("ShareXcreen.lnk"))
}

pub fn start_menu_shortcut_path() -> Option<PathBuf> {
    known_folder_path(&FOLDERID_Programs).map(|p| p.join("ShareXcreen").join("ShareXcreen.lnk"))
}

pub fn pick_folder_dialog() -> Option<PathBuf> {
    ensure_com_init();
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let mut opts = dialog.GetOptions().ok()?;
        opts |= FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM;
        dialog.SetOptions(opts).ok()?;
        let title = to_wide_null("Selecionar pasta de instalação do ShareXcreen");
        let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));
        if dialog.Show(None).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let chosen = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.as_ptr().cast()));
        chosen.map(PathBuf::from)
    }
}

pub fn create_shortcut(
    lnk_path: &Path,
    target_exe: &Path,
    working_dir: &Path,
    description: &str,
) -> Result<()> {
    if let Some(parent) = lnk_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("Falha ao criar pasta para atalho: {}", parent.display())
        })?;
    }

    ensure_com_init();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_ALL)
            .context("CoCreateInstance(ShellLink) falhou")?;

        let target_w = to_wide_null(target_exe);
        let dir_w = to_wide_null(working_dir);
        let desc_w = to_wide_null(description);

        link.SetPath(PCWSTR(target_w.as_ptr()))
            .context("IShellLinkW::SetPath falhou")?;
        link.SetWorkingDirectory(PCWSTR(dir_w.as_ptr()))
            .context("IShellLinkW::SetWorkingDirectory falhou")?;
        link.SetDescription(PCWSTR(desc_w.as_ptr()))
            .context("IShellLinkW::SetDescription falhou")?;
        link.SetIconLocation(PCWSTR(target_w.as_ptr()), 0)
            .context("IShellLinkW::SetIconLocation falhou")?;

        let persist: IPersistFile = link.cast()?;
        let lnk_w = to_wide_null(lnk_path);
        persist
            .Save(PCWSTR(lnk_w.as_ptr()), true)
            .context("IPersistFile::Save falhou")?;
    }
    Ok(())
}

fn reg_set_sz(hkey: HKEY, name: &str, value: &str) -> Result<()> {
    let name_w = to_wide_null(name);
    let val_w = to_wide_null(value);
    let bytes = unsafe {
        std::slice::from_raw_parts(val_w.as_ptr().cast::<u8>(), val_w.len() * 2)
    };
    let err = unsafe { RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), None, REG_SZ, Some(bytes)) };
    if err.0 != 0 {
        anyhow::bail!("RegSetValueExW({name}) falhou com código {}", err.0);
    }
    Ok(())
}

fn reg_set_dword(hkey: HKEY, name: &str, value: u32) -> Result<()> {
    let name_w = to_wide_null(name);
    let bytes = value.to_le_bytes();
    let err =
        unsafe { RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), None, REG_DWORD, Some(&bytes)) };
    if err.0 != 0 {
        anyhow::bail!("RegSetValueExW({name}) falhou com código {}", err.0);
    }
    Ok(())
}

pub fn register_uninstall_entry(
    install_dir: &Path,
    exe_path: &Path,
    uninstaller_path: &Path,
    version: &str,
) -> Result<()> {
    let subkey_w = to_wide_null(UNINSTALL_REG_SUBKEY);
    let mut hkey = HKEY::default();
    let err = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if err.0 != 0 {
        anyhow::bail!("RegCreateKeyExW falhou com código {}", err.0);
    }

    let res = (|| -> Result<()> {
        reg_set_sz(hkey, "DisplayName", "ShareXcreen")?;
        reg_set_sz(hkey, "DisplayVersion", version)?;
        reg_set_sz(hkey, "Publisher", "Jonathan-Carpaneda")?;
        reg_set_sz(hkey, "InstallLocation", &install_dir.to_string_lossy())?;
        reg_set_sz(hkey, "DisplayIcon", &format!("{},0", exe_path.display()))?;
        reg_set_sz(
            hkey,
            "UninstallString",
            &format!(
                "\"{}\" --uninstall --dir \"{}\"",
                uninstaller_path.display(),
                install_dir.display()
            ),
        )?;
        reg_set_sz(hkey, "URLInfoAbout", DEFAULT_REPO_URL)?;
        reg_set_dword(hkey, "NoModify", 1)?;
        reg_set_dword(hkey, "NoRepair", 1)?;
        Ok(())
    })();

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    res
}

pub fn set_autostart(enabled: bool, exe_path: &Path) -> Result<()> {
    let subkey_w = to_wide_null(RUN_REG_SUBKEY);
    let mut hkey = HKEY::default();
    let err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if err.0 != 0 {
        if !enabled {
            return Ok(());
        }
        anyhow::bail!("RegOpenKeyExW(Run) falhou com código {}", err.0);
    }

    let res = if enabled {
        reg_set_sz(hkey, RUN_VALUE_NAME, &format!("\"{}\"", exe_path.display()))
    } else {
        let val_w = to_wide_null(RUN_VALUE_NAME);
        let _ = unsafe { RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr())) };
        Ok(())
    };

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    res
}

pub fn uninstall_sharexcreen(install_dir: &Path, remove_user_data: bool) -> Result<()> {
    if let Some(desktop) = desktop_shortcut_path() {
        let _ = std::fs::remove_file(desktop);
    }
    if let Some(start_lnk) = start_menu_shortcut_path() {
        let _ = std::fs::remove_file(&start_lnk);
        if let Some(folder) = start_lnk.parent() {
            let _ = std::fs::remove_dir_all(folder);
        }
    }

    let _ = set_autostart(false, Path::new(""));
    let subkey_w = to_wide_null(UNINSTALL_REG_SUBKEY);
    let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(subkey_w.as_ptr())) };

    let exe_path = install_dir.join("sharexcreen.exe");
    if exe_path.exists() {
        let _ = std::fs::remove_file(&exe_path);
    }
    let updater_path = install_dir.join("Updater.exe");
    if updater_path.exists() {
        let _ = std::fs::remove_file(&updater_path);
    }
    let src_dir = install_dir.join("src");
    if src_dir.exists() {
        let _ = std::fs::remove_dir_all(&src_dir);
    }
    let zip_path = install_dir.join("src.zip");
    if zip_path.exists() {
        let _ = std::fs::remove_file(&zip_path);
    }

    if remove_user_data {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let data_dir = PathBuf::from(appdata).join("ShareXcreen");
            if data_dir.exists() {
                let _ = std::fs::remove_dir_all(data_dir);
            }
        }
    }

    // Schedule delayed removal of install_dir so the running Uninstall-ShareXcreen.exe exits cleanly.
    if install_dir.exists() {
        let cmd_str = format!(
            "ping 127.0.0.1 -n 3 >NUL & rmdir /S /Q \"{}\"",
            install_dir.display()
        );
        let _ = Command::new("cmd")
            .args(["/C", &cmd_str])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_zip_url_normalizes_repo_urls() {
        assert_eq!(
            github_zip_url("https://github.com/Jonathan-Carpaneda/ShareXcreen"),
            "https://github.com/Jonathan-Carpaneda/ShareXcreen/archive/refs/heads/main.zip"
        );
        assert_eq!(
            github_zip_url("https://github.com/Jonathan-Carpaneda/ShareXcreen.git/"),
            "https://github.com/Jonathan-Carpaneda/ShareXcreen/archive/refs/heads/main.zip"
        );
    }

    #[test]
    fn default_install_dir_ends_with_sharexcreen() {
        let dir = default_install_dir();
        assert_eq!(
            dir.file_name().and_then(|s| s.to_str()),
            Some("ShareXcreen")
        );
    }

    #[test]
    fn create_shortcut_writes_valid_lnk_file() {
        let tmp = std::env::temp_dir().join(format!(
            "sxc_shortcut_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create tmp dir");
        let lnk = tmp.join("ShareXcreen.lnk");
        let target = std::env::current_exe().expect("current_exe");
        create_shortcut(&lnk, &target, &tmp, "ShareXcreen Test Shortcut")
            .expect("create_shortcut should succeed");
        let bytes = std::fs::read(&lnk).expect("read .lnk");
        // Shell Link Binary File Format header starts with HeaderSize = 0x0000004C
        assert!(bytes.len() > 76);
        assert_eq!(&bytes[0..4], &[0x4C, 0x00, 0x00, 0x00]);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn replace_binary_safe_replaces_existing_file_cleanly() {
        let tmp = std::env::temp_dir().join(format!(
            "sxc_replace_bin_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create tmp dir");

        let src = tmp.join("new.exe");
        let dst = tmp.join("app.exe");
        std::fs::write(&dst, b"old-binary").unwrap();
        std::fs::write(&src, b"new-binary").unwrap();

        replace_binary_safe(&src, &dst).expect("replace_binary_safe should succeed");
        assert_eq!(std::fs::read(&dst).unwrap(), b"new-binary");
        assert!(!dst.with_extension("exe.old").exists());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn format_storage_size_formats_mb_gb_tb() {
        assert_eq!(format_storage_size(45 * 1024 * 1024), "45 MB");
        assert_eq!(format_storage_size(4 * 1024 * 1024 * 1024), "4.0 GB");
        assert_eq!(format_storage_size(2 * 1024 * 1024 * 1024 * 1024), "2.00 TB");
    }

    #[test]
    fn drive_label_extracts_windows_drive() {
        assert_eq!(drive_label(Path::new(r"c:\ShareXcreen")), "Disco C:");
        assert_eq!(drive_label(Path::new(r"D:\Games\ShareXcreen")), "Disco D:");
        assert_eq!(drive_label(Path::new("relative_folder")), "Disco selecionado");
    }

    #[test]
    fn query_disk_space_works_for_existing_and_nonexistent_nested_path() {
        let nested = std::env::temp_dir()
            .join("sxc_nonexistent_sub")
            .join("deep");
        let info = query_disk_space(&nested).expect("query_disk_space should resolve ancestor");
        assert!(info.total_bytes > 0);
        assert!(info.available_bytes <= info.total_bytes);
    }
}
