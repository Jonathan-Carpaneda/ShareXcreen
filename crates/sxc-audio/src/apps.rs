use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use windows::core::Interface;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RPC_E_CHANGED_MODE};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    MMDeviceEnumerator,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
};
use windows_core::BOOL;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioAppInfo {
    pub pid: u32,
    pub process_name: String,
    pub window_title: Option<String>,
    pub has_active_audio_session: bool,
}

pub fn list_capturable_apps() -> Result<Vec<AudioAppInfo>> {
    let active_pids = enumerate_active_audio_pids().unwrap_or_default();
    let window_titles = enumerate_visible_window_titles();
    let proc_names = enumerate_process_names().context("Failed to enumerate processes")?;

    let self_pid = std::process::id();
    let mut seen: HashMap<u32, AudioAppInfo> = HashMap::new();

    for (pid, proc_name) in proc_names {
        if pid == 0 || pid == self_pid {
            continue;
        }
        let has_audio = active_pids.contains(&pid);
        let title = window_titles.get(&pid).cloned();
        if !has_audio && title.is_none() {
            continue;
        }
        seen.entry(pid).or_insert(AudioAppInfo {
            pid,
            process_name: proc_name,
            window_title: title,
            has_active_audio_session: has_audio,
        });
    }

    // Ensure any active audio session PID whose process name wasn't matched still appears
    for pid in active_pids {
        if pid == 0 || pid == self_pid {
            continue;
        }
        seen.entry(pid).or_insert_with(|| AudioAppInfo {
            pid,
            process_name: format!("PID {pid}"),
            window_title: window_titles.get(&pid).cloned(),
            has_active_audio_session: true,
        });
    }

    let mut apps: Vec<AudioAppInfo> = seen.into_values().collect();
    apps.sort_by(|a, b| {
        b.has_active_audio_session
            .cmp(&a.has_active_audio_session)
            .then_with(|| {
                a.process_name
                    .to_ascii_lowercase()
                    .cmp(&b.process_name.to_ascii_lowercase())
            })
            .then_with(|| a.pid.cmp(&b.pid))
    });

    Ok(apps)
}

fn enumerate_active_audio_pids() -> Result<HashSet<u32>> {
    let mut pids = HashSet::new();
    unsafe {
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            hr.ok().context("CoInitializeEx failed")?;
        }

        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("CoCreateInstance(MMDeviceEnumerator) failed")?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .context("GetDefaultAudioEndpoint failed")?;
        let mgr: IAudioSessionManager2 = device
            .Activate(CLSCTX_ALL, None)
            .context("Activate IAudioSessionManager2 failed")?;
        let session_enum = mgr
            .GetSessionEnumerator()
            .context("GetSessionEnumerator failed")?;
        let count = session_enum.GetCount().unwrap_or(0);

        for i in 0..count {
            if let Ok(ctrl) = session_enum.GetSession(i) {
                if let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() {
                    if let Ok(pid) = ctrl2.GetProcessId() {
                        if pid != 0 {
                            pids.insert(pid);
                        }
                    }
                }
            }
        }
    }
    Ok(pids)
}

fn enumerate_visible_window_titles() -> HashMap<u32, String> {
    let mut map: HashMap<u32, String> = HashMap::new();
    unsafe {
        let ptr = &mut map as *mut HashMap<u32, String>;
        let _ = EnumWindows(Some(enum_windows_cb), LPARAM(ptr as isize));
    }
    map
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return BOOL(1);
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = GetWindowTextW(hwnd, &mut buf);
    if copied <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&buf[..copied as usize]);
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return BOOL(1);
    }

    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != 0 {
        let map = &mut *(lparam.0 as *mut HashMap<u32, String>);
        map.entry(pid).or_insert_with(|| trimmed.to_string());
    }
    BOOL(1)
}

pub fn is_discord_process_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "discord.exe" | "discordptb.exe" | "discordcanary.exe" | "discorddevelopment.exe"
    )
}

/// Given `(pid, parent_pid, exe_name)` tuples, picks the root Discord process PID
/// whose parent is not also a Discord process, so excluding its tree isolates all subprocesses.
pub fn select_discord_root_pid(procs: &[(u32, u32, &str)]) -> Option<u32> {
    let discord_pids: HashSet<u32> = procs
        .iter()
        .filter(|(_, _, name)| is_discord_process_name(name))
        .map(|(pid, _, _)| *pid)
        .collect();
    if discord_pids.is_empty() {
        return None;
    }
    procs
        .iter()
        .filter(|(pid, parent_pid, _)| {
            discord_pids.contains(pid) && !discord_pids.contains(parent_pid)
        })
        .map(|(pid, _, _)| *pid)
        .min()
        .or_else(|| discord_pids.into_iter().min())
}

pub fn select_process_tree_root_pid(
    window_pid: u32,
    process_name: &str,
    procs: &[(u32, u32, &str)],
    active_audio_pids: &HashSet<u32>,
) -> u32 {
    let by_pid: HashMap<u32, (u32, &str)> = procs
        .iter()
        .map(|&(pid, ppid, name)| (pid, (ppid, name)))
        .collect();

    let tree_root = |start_pid: u32| -> u32 {
        let mut curr = start_pid;
        let mut visited = HashSet::new();
        while visited.insert(curr) {
            let Some(&(ppid, name)) = by_pid.get(&curr) else {
                break;
            };
            if let Some(&(_, parent_name)) = by_pid.get(&ppid) {
                if parent_name.eq_ignore_ascii_case(name) {
                    curr = ppid;
                    continue;
                }
            }
            break;
        }
        curr
    };

    let window_root = tree_root(window_pid);

    let mut sibling_candidate: Option<u32> = None;
    for &apid in active_audio_pids {
        let Some(&(_, aproc)) = by_pid.get(&apid) else {
            continue;
        };
        if !aproc.eq_ignore_ascii_case(process_name) {
            continue;
        }
        let active_root = tree_root(apid);
        if active_root == window_root {
            return window_root;
        }
        sibling_candidate.get_or_insert(active_root);
    }

    sibling_candidate.unwrap_or(window_root)
}

/// Resolves the best root PID to pass to `AudioCapturer::start_process_loopback(..., true)`
/// for multi-process apps (e.g. Electron/Chromium/Nuvio where audio runs in a child or sibling PID).
pub fn resolve_audio_target_pid(window_pid: u32, process_name: &str) -> u32 {
    let Ok(procs) = enumerate_processes_with_parents() else {
        return window_pid;
    };
    let active_pids = enumerate_active_audio_pids().unwrap_or_default();
    let refs: Vec<(u32, u32, &str)> = procs
        .iter()
        .map(|(pid, ppid, name)| (*pid, *ppid, name.as_str()))
        .collect();
    select_process_tree_root_pid(window_pid, process_name, &refs, &active_pids)
}

pub fn find_discord_root_pid() -> Option<u32> {
    let procs = enumerate_processes_with_parents().ok()?;
    let refs: Vec<(u32, u32, &str)> = procs
        .iter()
        .map(|(pid, ppid, name)| (*pid, *ppid, name.as_str()))
        .collect();
    select_discord_root_pid(&refs)
}

fn enumerate_process_names() -> Result<Vec<(u32, String)>> {
    Ok(enumerate_processes_with_parents()?
        .into_iter()
        .map(|(pid, _, name)| (pid, name))
        .collect())
}

fn enumerate_processes_with_parents() -> Result<Vec<(u32, u32, String)>> {
    let mut list = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
            .context("CreateToolhelp32Snapshot failed")?;
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                list.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_capturable_apps_succeeds() {
        let apps = list_capturable_apps().expect("list_capturable_apps should succeed");
        println!("Capturable apps count: {}", apps.len());
        for app in apps.iter().take(10) {
            println!("  {app:?}");
        }
    }

    #[test]
    fn discord_process_detection_and_root_pid_selection() {
        assert!(is_discord_process_name("Discord.exe"));
        assert!(is_discord_process_name("DiscordPTB.exe"));
        assert!(is_discord_process_name("discordcanary.exe"));
        assert!(!is_discord_process_name("brave.exe"));

        let no_discord = vec![(100, 4, "explorer.exe"), (200, 100, "chrome.exe")];
        assert_eq!(select_discord_root_pid(&no_discord), None);

        let tree = vec![
            (100, 4, "explorer.exe"),
            (500, 100, "Discord.exe"),
            (510, 500, "Discord.exe"),
            (520, 510, "Discord.exe"),
        ];
        assert_eq!(select_discord_root_pid(&tree), Some(500));
    }

    #[test]
    fn select_process_tree_root_handles_parent_child_and_sibling_audio() {
        let procs = vec![
            (100, 4, "explorer.exe"),
            (1000, 100, "Nuvio.exe"),
            (1010, 1000, "Nuvio.exe"), // UI window child
            (1020, 1000, "Nuvio.exe"), // Audio utility child
            (2000, 100, "brave.exe"),
            (2050, 100, "brave.exe"), // Separate sibling process with audio
        ];
        let mut active = HashSet::new();
        active.insert(1020);
        // Window is on child PID 1010, audio is on sibling child 1020 -> root 1000 covers both
        assert_eq!(
            select_process_tree_root_pid(1010, "Nuvio.exe", &procs, &active),
            1000
        );

        let mut brave_active = HashSet::new();
        brave_active.insert(2050);
        // Separate sibling brave.exe PID 2050 holds the active audio session
        assert_eq!(
            select_process_tree_root_pid(2000, "brave.exe", &procs, &brave_active),
            2050
        );
    }
}
