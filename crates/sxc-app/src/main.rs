#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

mod avatar;
mod brand;
mod gl_nv12;
mod motion;
mod session_store;
mod tray;
mod ui;
mod updater;
mod widgets;

use anyhow::Result;
use clap::Parser;
use sxc_audio::list_capturable_apps;
use sxc_codec::detect_hardware;
use sxc_core::profiles::SharingProfile;
use sxc_session::{
    CaptureTarget, HostConfig, HostEvent, HostSession, ViewerConfig, ViewerEvent, ViewerSession,
};
use sxc_vpn::VpnMode;

#[derive(Debug, Parser)]
#[command(
    name = "sharexcreen",
    version,
    about = "ShareXcreen - Compartilhamento de tela e áudio P2P estilo Radmin com NVENC/AMD AMF"
)]
struct Cli {
    /// Detecta GPUs, SDKs NVENC/AMF e codecs de vídeo disponíveis
    #[arg(long)]
    detect_hardware: bool,

    /// Lista os perfis padrões de compartilhamento de tela
    #[arg(long)]
    list_profiles: bool,

    /// Lista aplicativos e sessões de áudio capturáveis
    #[arg(long)]
    list_audio_apps: bool,

    /// Executa em modo Host sem interface gráfica
    #[arg(long)]
    headless_host: bool,

    /// Executa em modo Viewer sem interface gráfica
    #[arg(long)]
    headless_viewer: bool,

    /// Nome da sala (modo --headless-host)
    #[arg(long, default_value = "Sala-ShareXcreen")]
    room: String,

    /// Senha da sala
    #[arg(long, default_value = "")]
    password: String,

    /// ID do perfil padrão (modo --headless-host)
    #[arg(long, default_value = "balanced")]
    profile: String,

    /// Ticket de convite sxc://... (modo --headless-viewer)
    #[arg(long)]
    ticket: Option<String>,

    /// Exporta o arquivo .ico multi-resolução da logo do aplicativo
    #[arg(long, hide = true)]
    export_ico: Option<std::path::PathBuf>,
}

fn main() -> Result<()> {
    #[cfg(all(target_os = "windows", not(test)))]
    if std::env::args_os().len() > 1 {
        use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }

    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

    let cli = Cli::parse();

    if let Some(ico_path) = &cli.export_ico {
        if let Some(parent) = ico_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let bytes = brand::build_app_ico_bytes()?;
        std::fs::write(ico_path, bytes)?;
        return Ok(());
    }

    if cli.detect_hardware {
        print_hardware_report();
        return Ok(());
    }

    if cli.list_profiles {
        print_profiles();
        return Ok(());
    }

    if cli.list_audio_apps {
        print_audio_apps()?;
        return Ok(());
    }

    if cli.headless_host {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        return rt.block_on(run_headless_host(cli.room, cli.password, cli.profile));
    }

    if cli.headless_viewer {
        let ticket = cli
            .ticket
            .ok_or_else(|| anyhow::anyhow!("--ticket é obrigatório com --headless-viewer"))?;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        return rt.block_on(run_headless_viewer(ticket, cli.password));
    }

    ui::launch_gui()
}

fn print_hardware_report() {
    let report = detect_hardware();
    println!("=== ShareXcreen - Detecção de Hardware & Codecs ===");
    println!("\nGPUs detectadas ({}):", report.gpus.len());
    for gpu in &report.gpus {
        println!(
            "  [{}] {} | Fabricante: {} (0x{:04X}) | VRAM: {} MB",
            gpu.adapter_index,
            gpu.name,
            gpu.vendor.label(),
            gpu.vendor_id,
            gpu.vram_mb
        );
    }

    println!("\nSDKs Nativos:");
    println!(
        "  NVIDIA NVENC (nvEncodeAPI64.dll): {} {}",
        if report.native_sdks.nvenc_dll_present {
            "Presente"
        } else {
            "Ausente"
        },
        report
            .native_sdks
            .nvenc_api_version
            .as_deref()
            .map(|v| format!("(API v{v})"))
            .unwrap_or_default()
    );
    println!(
        "  AMD AMF (amfrt64.dll):            {} {}",
        if report.native_sdks.amf_dll_present {
            "Presente"
        } else {
            "Ausente"
        },
        report
            .native_sdks
            .amf_runtime_version
            .as_deref()
            .map(|v| format!("(Runtime v{v})"))
            .unwrap_or_default()
    );

    println!("\nEncoders Media Foundation ({}):", report.encoders.len());
    for enc in &report.encoders {
        println!(
            "  - [{} / {}] {} ({})",
            enc.backend.label(),
            enc.codec.label(),
            enc.friendly_name,
            if enc.is_hardware { "Hardware" } else { "Software" }
        );
    }

    if let Some(rec) = &report.recommended {
        println!(
            "\nEncoder selecionado automaticamente: {} ({} {})",
            rec.friendly_name,
            rec.backend.label(),
            rec.codec.label()
        );
    } else {
        println!("\nNenhum encoder compatível encontrado.");
    }
}

fn print_profiles() {
    println!("=== Perfis Padrões de Compartilhamento ===");
    for p in SharingProfile::builtins() {
        let res = match p.resolution {
            sxc_core::profiles::ResolutionPreset::Native => "Nativa".to_string(),
            sxc_core::profiles::ResolutionPreset::Custom { width, height } => {
                format!("{width}x{height}")
            }
        };
        println!(
            "- {} ({}): {} @ {} FPS | {} kbps ({:?}) | Codec: {:?} | {}",
            p.id, p.name, res, p.fps, p.bitrate_kbps, p.rate_control, p.codec, p.description
        );
    }
}

fn print_audio_apps() -> Result<()> {
    let apps = list_capturable_apps()?;
    println!("=== Aplicativos Capturáveis para Áudio ({}) ===", apps.len());
    for app in apps {
        let audio_tag = if app.has_active_audio_session {
            "[ÁUDIO ATIVO]"
        } else {
            "[Janela]"
        };
        let title = app.window_title.as_deref().unwrap_or("-");
        println!("  PID {:>6} | {:<13} | {} | {}", app.pid, audio_tag, app.process_name, title);
    }
    Ok(())
}

async fn run_headless_host(room: String, password: String, profile_id: String) -> Result<()> {
    let profile = SharingProfile::by_id(&profile_id)
        .ok_or_else(|| anyhow::anyhow!("Perfil desconhecido: {profile_id}"))?;
    let peer_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "ShareXcreen-Host".to_string());

    let mut host = HostSession::start(HostConfig {
        peer_name,
        room_name: room,
        password,
        capture_target: CaptureTarget::Monitor(0),
        profile,
        force_backend: None,
        use_test_pattern: false,
        vpn_mode: VpnMode::InternetAndLan,
        enable_lan_beacon: true,
        inject_test_audio: false,
        secret_key: None,
        allowed_friend_keys: None,
        avatar_png: None,
    })
    .await?;

    println!("Iniciando sala... (Pressione Ctrl+C para encerrar)");
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("Encerrando host...");
                break;
            }
            ev = host.recv_event() => {
                let Some(ev) = ev else { break; };
                match ev {
                    HostEvent::RoomReady { ticket, virtual_ip, encoder_info } => {
                        println!("\nSala pronta!");
                        println!("  IP Virtual: {virtual_ip}");
                        println!("  Encoder:    {encoder_info}");
                        println!("  Convite:    {ticket}\n");
                    }
                    HostEvent::PeerConnected { peer_name, virtual_ip } => {
                        println!("[+] Peer conectado: {peer_name} ({virtual_ip})");
                    }
                    HostEvent::PeerDisconnected { peer_name } => {
                        println!("[-] Peer desconectado: {peer_name}");
                    }
                    HostEvent::StatsUpdated(st) => {
                        println!(
                            "[Stats] {:.1} FPS | {:.0} kbps | frames={} | audio={} | {}",
                            st.fps, st.bitrate_kbps, st.frames_sent, st.audio_packets, st.transport_kind
                        );
                    }
                    HostEvent::Error(e) => {
                        eprintln!("[Erro] {e}");
                        break;
                    }
                    HostEvent::ProfileUpdated(p) => {
                        println!("[Perfil] Atualizado para {}", p.name);
                    }
                }
            }
        }
    }
    host.stop().await;
    Ok(())
}

async fn run_headless_viewer(ticket: String, password: String) -> Result<()> {
    let peer_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "ShareXcreen-Viewer".to_string());
    let mut viewer = ViewerSession::connect(ViewerConfig {
        peer_name,
        ticket,
        password,
        vpn_mode: VpnMode::InternetAndLan,
        enable_audio_playback: true,
        start_muted: false,
        avatar_png: None,
        secret_key: None,
        connect_timeout: None,
    })
    .await?;

    println!("Conectando ao host... (Pressione Ctrl+C para sair)");
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("Desconectando...");
                break;
            }
            ev = viewer.recv_event() => {
                let Some(ev) = ev else { break; };
                match ev {
                    ViewerEvent::Connected { host_name, virtual_ip, profile, encoder_info, .. } => {
                        println!("Conectado a {host_name} ({virtual_ip}) | Perfil: {} | Codec: {encoder_info}", profile.name);
                    }
                    ViewerEvent::StatsUpdated(st) => {
                        println!(
                            "[Viewer] {:.1} FPS | {:.0} kbps | RTT {:.1} ms | frames={} | audio={} | {}",
                            st.fps, st.bitrate_kbps, st.rtt_ms, st.frames_received, st.audio_packets, st.transport_kind
                        );
                    }
                    ViewerEvent::Disconnected(reason) => {
                        println!("Desconectado: {reason}");
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    viewer.stop().await;
    Ok(())
}
