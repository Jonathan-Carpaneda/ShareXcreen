#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

fn main() -> anyhow::Result<()> {
    sxc_installer::run_launcher(sxc_installer::LaunchMode::Update)
}
