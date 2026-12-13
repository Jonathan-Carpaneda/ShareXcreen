use anyhow::{Context, Result};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
use windows_core::PCWSTR;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    pub id: usize,
    pub adapter_index: u32,
    pub output_index: u32,
    pub name: String,
    pub adapter_name: String,
    pub width: u32,
    pub height: u32,
    pub left: i32,
    pub top: i32,
    pub refresh_rate_hz: u32,
    pub is_primary: bool,
}

pub fn enumerate_monitors() -> Result<Vec<MonitorInfo>> {
    let mut monitors = Vec::new();
    unsafe {
        let factory = CreateDXGIFactory1::<IDXGIFactory1>()
            .context("CreateDXGIFactory1 failed")?;

        let mut adapter_idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
            let adapter_name = adapter
                .GetDesc1()
                .map(|d| utf16_z(&d.Description))
                .unwrap_or_else(|_| format!("Adapter {adapter_idx}"));

            let mut output_idx = 0u32;
            while let Ok(output) = adapter.EnumOutputs(output_idx) {
                if let Ok(desc) = output.GetDesc() {
                    if desc.AttachedToDesktop.as_bool() {
                        let rect = desc.DesktopCoordinates;
                        let width = (rect.right - rect.left).max(0) as u32;
                        let height = (rect.bottom - rect.top).max(0) as u32;
                        let name = utf16_z(&desc.DeviceName);
                        let refresh_rate_hz = query_monitor_refresh_rate(&desc.DeviceName);
                        let is_primary = rect.left == 0 && rect.top == 0;
                        let id = monitors.len();
                        monitors.push(MonitorInfo {
                            id,
                            adapter_index: adapter_idx,
                            output_index: output_idx,
                            name,
                            adapter_name: adapter_name.clone(),
                            width,
                            height,
                            left: rect.left,
                            top: rect.top,
                            refresh_rate_hz,
                            is_primary,
                        });
                    }
                }
                output_idx += 1;
            }
            adapter_idx += 1;
        }
    }
    Ok(monitors)
}

fn query_monitor_refresh_rate(device_name: &[u16]) -> u32 {
    unsafe {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if EnumDisplaySettingsW(PCWSTR(device_name.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm)
            .as_bool()
        {
            let freq = dm.dmDisplayFrequency;
            if (15..=240).contains(&freq) {
                return freq;
            }
            if freq > 240 {
                return 240;
            }
        }
    }
    60
}

fn utf16_z(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    OsString::from_wide(&slice[..end])
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerate_monitors_succeeds() {
        let mons = enumerate_monitors().expect("enumerate_monitors should succeed");
        println!("Monitors found: {mons:#?}");
        for m in &mons {
            assert!(m.width > 0 && m.height > 0);
            assert!((15..=240).contains(&m.refresh_rate_hz));
        }
    }
}
