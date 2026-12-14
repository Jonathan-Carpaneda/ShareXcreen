use anyhow::Result;
use eframe::egui::{self, Color32, CornerRadius, Pos2, Sense, Stroke, Vec2};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use sxc_audio::find_discord_root_pid;
use sxc_capture::{enumerate_monitors, enumerate_windows, MonitorInfo, WindowInfo};
use sxc_codec::{detect_hardware, GpuVendor, HardwareReport};
use sxc_core::account::{initials_for_name, UserAccount};
use sxc_core::profiles::{
    AudioConfig, AudioSourceMode, RateControlMode, ResolutionPreset, SharingProfile,
    VideoCodecPreference,
};
use sxc_core::protocol::{PeerSummary, ViewerQualityPreference};
use sxc_core::security::{
    generate_secret_key, generate_session_token, AccountVault, FriendCode, InviteBundle,
};
use sxc_core::telemetry::StreamStats;
use sxc_session::{
    CaptureTarget, HostConfig, HostEvent, HostSession, ViewerConfig, ViewerEvent, ViewerSession,
};
use sxc_vpn::lan::{LanBeacon, LanDiscovery, DEFAULT_LAN_PORT};
use sxc_vpn::{derive_identity_from_secret, derive_public_key_bytes, RoomTicket, VpnMode};

use crate::avatar::{load_and_encode_avatar_png, pick_image_file_dialog, AvatarTextureCache};
use crate::brand::{
    apply_theme_visuals, generate_app_icon, install_windows_fonts, paint_backdrop,
    paint_brand_logo, Theme, CONNECTING_YELLOW, LIVE_GREEN,
};
use crate::gl_nv12::{fit_video_rect, GlNv12Renderer};
use crate::motion::{paint_sparkline, SparklineHistory, Spring, ToastKind, ToastState};
use crate::session_store::{
    clear_dpapi_secret, default_session_path, load_dpapi_secret, save_dpapi_secret,
};
use crate::tray::{
    acquire_app_single_instance, bring_hwnd_to_front, find_current_thread_main_hwnd,
    signal_existing_instance_to_restore, SingleInstanceOutcome, SystemTray, TrayStatus,
};
use crate::updater::{
    launch_updater_exe, spawn_update_check, AvailableUpdate, CURRENT_VERSION,
};
use crate::widgets::{
    browser_stream_tab, glass_card, hero_action_button, ios_toggle, paint_avatar_circle,
    paint_dynamic_toast, paint_speaker_icon, paint_viewer_idle_hero, paint_watchers_overlay,
    segmented_pill_bar, status_pill, status_pill_colored, theme_toggle_button, BrowserTabAction,
    BrowserTabStatus,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppTab {
    Host,
    Friends,
    JoinStream,
    WatchStream(u64),
    NetworkHardware,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShareSourceKind {
    Desktop = 0,
    Program = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamResolutionChoice {
    P720 = 0,
    P1080 = 1,
    P1440 = 2,
    Native = 3,
}

impl StreamResolutionChoice {
    fn preset(self) -> ResolutionPreset {
        match self {
            Self::P720 => ResolutionPreset::Custom {
                width: 1280,
                height: 720,
            },
            Self::P1080 => ResolutionPreset::Custom {
                width: 1920,
                height: 1080,
            },
            Self::P1440 => ResolutionPreset::Custom {
                width: 2560,
                height: 1440,
            },
            Self::Native => ResolutionPreset::Native,
        }
    }

    fn short_label(self) -> &'static str {
        match self {
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::P1440 => "1440p",
            Self::Native => "Nativo",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamFpsChoice {
    Fps15 = 0,
    Fps30 = 1,
    Fps60 = 2,
    Native = 3,
}

impl StreamFpsChoice {
    fn resolve_fps(self, native_hz: u32) -> u32 {
        match self {
            Self::Fps15 => 15,
            Self::Fps30 => 30,
            Self::Fps60 => 60,
            Self::Native => native_hz.clamp(15, 240),
        }
    }
}

/// Computes an appropriate nominal + ceiling bitrate (kbps) for automatic ABR from target size & FPS.
fn compute_auto_bitrate_kbps(
    resolution: ResolutionPreset,
    fps: u32,
    native_w: u32,
    native_h: u32,
) -> (u32, u32) {
    let (w, h) = resolution.resolve(native_w.max(64), native_h.max(64));
    let raw = ((w as u64) * (h as u64) * (fps.max(1) as u64) * 12_000) / (1920 * 1080 * 60);
    let rounded = ((raw as u32).div_ceil(500)) * 500;
    let nominal = rounded.clamp(2_500, 35_000);
    let max_kbps = (nominal + nominal / 4).min(40_000).max(nominal);
    (nominal, max_kbps)
}

/// Parses a typed volume percentage string (`"0"`..=`"200"`, with or without `%`).
fn parse_volume_percent_input(raw: &str) -> Option<u32> {
    let trimmed = raw.trim().trim_end_matches('%').trim();
    if trimmed.is_empty() {
        return None;
    }
    trimmed.parse::<u32>().ok().map(|v| v.min(200))
}

fn truncate_ellipsis(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let shortened: String = collected.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{shortened}...")
    } else {
        collected
    }
}

/// Returns true when the host explicitly rejected authentication or revoked the viewer's invite,
/// meaning automatic reconnection should stop instead of retrying.
fn is_auth_rejection_reason(reason: &str) -> bool {
    let lower = reason.to_lowercase();
    lower.contains("acesso negado")
        || lower.contains("não foi convidado")
        || lower.contains("senha da sala incorreta")
        || lower.contains("autenticação recusada")
        || lower.contains("mesma chave ed25519")
}

struct ViewerTabState {
    id: u64,
    title: String,
    host_avatar_png: Option<Vec<u8>>,
    connected_label: String,
    session: Option<ViewerSession>,
    stats: StreamStats,
    roster: Vec<PeerSummary>,
    status: String,
    volume: f32,
    muted: bool,
    editing_volume: bool,
    volume_input: String,
    quality_pref: ViewerQualityPreference,
    local_ephemeral_pk: Option<[u8; 32]>,
    video_texture: Option<egui::TextureHandle>,
    last_frame_seq: u64,
    host_public_key: Option<[u8; 32]>,
    is_self_stream: bool,
    reconnect_ticket: String,
    reconnect_password: String,
    auto_reconnect: bool,
    is_connected: bool,
    was_connected_once: bool,
    disconnected_at_ms: u64,
    next_reconnect_at: Option<std::time::Instant>,
}

pub fn launch_gui() -> Result<()> {
    let _instance_guard = match acquire_app_single_instance() {
        SingleInstanceOutcome::Primary(guard) => guard,
        SingleInstanceOutcome::AlreadyRunning => {
            signal_existing_instance_to_restore();
            return Ok(());
        }
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(generate_app_icon())
            .with_inner_size([1280.0, 840.0])
            .with_min_inner_size([920.0, 640.0])
            .with_title("ShareXcreen — P2P Screen & Audio"),
        ..Default::default()
    };

    eframe::run_native(
        "ShareXcreen",
        options,
        Box::new(|cc| Ok(Box::new(ShareXcreenApp::new(cc)))),
    )
    .map_err(|e| anyhow::anyhow!("Erro ao iniciar interface gráfica: {e}"))
}

struct ShareXcreenApp {
    rt: Option<tokio::runtime::Runtime>,
    tab: AppTab,

    // Encrypted Account Vault & Login Gate
    vault: Option<AccountVault>,
    unlocked_secret_key: Option<[u8; 32]>,
    auth_is_register: bool,
    auth_username: String,
    auth_password: String,
    auth_password_confirm: String,
    auth_error: String,

    // Account Profile & Friends
    account: UserAccount,
    account_draft: UserAccount,
    avatar_cache: AvatarTextureCache,
    friend_code_input: String,
    invited_friend_keys: HashSet<String>,

    // Theme (Dark = Lua / Light = Sol)
    is_light_theme: bool,
    theme_spring: Spring,
    theme_visuals_dirty: bool,

    // Hardware, Monitors & Windows
    hw_report: HardwareReport,
    monitors: Vec<MonitorInfo>,
    selected_monitor: usize,
    windows: Vec<WindowInfo>,
    selected_window_idx: usize,
    discord_running: bool,
    last_discord_check: std::time::Instant,

    // Host State (Invite-Only + Discord-style Screen & Audio + Auto ABR/GPU)
    host_session_token: String,
    res_choice: StreamResolutionChoice,
    fps_choice: StreamFpsChoice,
    share_source: ShareSourceKind,
    mute_stream_audio: bool,
    exclude_discord_audio: bool,
    host_session: Option<HostSession>,
    host_ticket: String,
    host_invite_bundle: String,
    host_virtual_ip: String,
    host_encoder_info: String,
    host_stats: StreamStats,
    host_peers: HashMap<String, String>,
    host_status: String,
    show_invite_modal: bool,
    local_self_viewer_keys: HashSet<[u8; 32]>,

    // Multi-Friend Viewer Tabs State
    lan_rooms: Arc<tokio::sync::RwLock<HashMap<String, LanBeacon>>>,
    viewer_invite_input: String,
    viewer_join_status: String,
    viewer_tabs: Vec<ViewerTabState>,
    next_viewer_tab_id: u64,
    viewer_fullscreen: bool,
    fullscreen_last_pointer_move: Option<std::time::Instant>,
    viewer_hud_spring: Spring,
    viewer_hud_rects: Vec<egui::Rect>,
    nv12_renderer: Arc<std::sync::Mutex<GlNv12Renderer>>,

    // Apple-style spring motion & telemetry history
    intro_spring: Spring,
    tab_transition_spring: Spring,
    tab_direction: f32,
    source_slide_spring: Spring,
    res_slide_spring: Spring,
    fps_slide_spring: Spring,
    mute_toggle_spring: Spring,
    discord_toggle_spring: Spring,
    host_cta_spring: Spring,
    viewer_cta_spring: Spring,
    toast: ToastState,
    fps_history: SparklineHistory,
    bitrate_history: SparklineHistory,
    tray: SystemTray,
    tray_toggle_spring: Spring,
    window_hidden: bool,
    main_hwnd: isize,
    last_tray_status_sync: std::time::Instant,
    show_profile_popover: bool,
    profile_popover_spring: Spring,
    profile_avatar_rect: Option<egui::Rect>,
    profile_popover_rect: Option<egui::Rect>,
    update_check_rx: Option<std::sync::mpsc::Receiver<Option<AvailableUpdate>>>,
    available_update: Option<AvailableUpdate>,
    update_banner_dismissed: bool,
    update_banner_spring: Spring,
    manual_update_check_pending: bool,
}

impl Drop for ShareXcreenApp {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

impl ShareXcreenApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_windows_fonts(&cc.egui_ctx);
        apply_theme_visuals(&cc.egui_ctx, &Theme::dark());

        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("Failed to create Tokio runtime");

        let account = UserAccount::load_or_default(&UserAccount::default_path());
        let account_draft = account.clone();

        let vault = AccountVault::load(&AccountVault::default_path());
        let mut unlocked_secret_key = None;
        let (auth_is_register, auth_username, host_virtual_ip, invited_friend_keys) =
            if let Some(v) = &vault {
                if let Some(sk) = load_dpapi_secret(&default_session_path()) {
                    let (derived_pk, _) = derive_identity_from_secret(&sk);
                    if derived_pk == v.public_key_hex {
                        unlocked_secret_key = Some(sk);
                    }
                }
                let invited = v
                    .friends
                    .iter()
                    .map(|f| f.public_key_hex.clone())
                    .collect();
                (false, v.username.clone(), v.virtual_ip.clone(), invited)
            } else {
                (true, account.nickname.clone(), "---".to_string(), HashSet::new())
            };

        let hw_report = detect_hardware();
        let monitors = enumerate_monitors().unwrap_or_default();
        let selected_monitor = monitors.iter().position(|m| m.is_primary).unwrap_or(0);
        let windows = enumerate_windows().unwrap_or_default();
        let discord_running = find_discord_root_pid().is_some();

        let lan_rooms = Arc::new(tokio::sync::RwLock::new(HashMap::new()));
        let lan_rooms_bg = Arc::clone(&lan_rooms);
        rt.spawn(async move {
            if let Ok((disc, sock)) = LanDiscovery::bind(DEFAULT_LAN_PORT).await {
                loop {
                    let _ = tokio::time::timeout(Duration::from_secs(2), disc.recv_once(&sock)).await;
                    let active = disc.list_active_rooms(Duration::from_secs(8)).await;
                    let mut map = lan_rooms_bg.write().await;
                    map.clear();
                    for b in active {
                        map.insert(b.ticket.clone(), b);
                    }
                }
            }
        });

        let mut intro_spring = Spring::smooth(0.0);
        intro_spring.set_target(1.0);
        let minimize_to_tray = account.minimize_to_tray;
        let tray = SystemTray::start(cc.egui_ctx.clone(), minimize_to_tray);
        let update_check_rx = Some(spawn_update_check(cc.egui_ctx.clone()));

        Self {
            rt: Some(rt),
            tab: AppTab::Host,
            vault,
            unlocked_secret_key,
            auth_is_register,
            auth_username,
            auth_password: String::new(),
            auth_password_confirm: String::new(),
            auth_error: String::new(),
            account,
            account_draft,
            avatar_cache: AvatarTextureCache::default(),
            friend_code_input: String::new(),
            invited_friend_keys,
            is_light_theme: false,
            theme_spring: Spring::smooth(0.0),
            theme_visuals_dirty: true,
            hw_report,
            monitors,
            selected_monitor,
            windows,
            selected_window_idx: 0,
            discord_running,
            last_discord_check: std::time::Instant::now(),
            host_session_token: String::new(),
            res_choice: StreamResolutionChoice::P1080,
            fps_choice: StreamFpsChoice::Fps60,
            share_source: ShareSourceKind::Desktop,
            mute_stream_audio: false,
            exclude_discord_audio: true,
            host_session: None,
            host_ticket: String::new(),
            host_invite_bundle: String::new(),
            host_virtual_ip,
            host_encoder_info: String::new(),
            host_stats: StreamStats::default(),
            host_peers: HashMap::new(),
            host_status: "Pronto para compartilhar apenas para amigos convidados.".to_string(),
            show_invite_modal: false,
            local_self_viewer_keys: HashSet::new(),
            lan_rooms,
            viewer_invite_input: String::new(),
            viewer_join_status: "Cole um convite sxc-invite:// recebido de um amigo.".to_string(),
            viewer_tabs: Vec::new(),
            next_viewer_tab_id: 1,
            viewer_fullscreen: false,
            fullscreen_last_pointer_move: None,
            viewer_hud_spring: Spring::smooth(1.0),
            viewer_hud_rects: Vec::new(),
            nv12_renderer: Arc::new(std::sync::Mutex::new(GlNv12Renderer::new())),
            intro_spring,
            tab_transition_spring: Spring::snappy(1.0),
            tab_direction: 1.0,
            source_slide_spring: Spring::snappy(0.0),
            res_slide_spring: Spring::snappy(StreamResolutionChoice::P1080 as usize as f32),
            fps_slide_spring: Spring::snappy(StreamFpsChoice::Fps60 as usize as f32),
            mute_toggle_spring: Spring::snappy(0.0),
            discord_toggle_spring: Spring::snappy(1.0),
            host_cta_spring: Spring::snappy(1.0),
            viewer_cta_spring: Spring::snappy(1.0),
            toast: ToastState::default(),
            fps_history: SparklineHistory::new(48),
            bitrate_history: SparklineHistory::new(48),
            tray,
            tray_toggle_spring: Spring::snappy(if minimize_to_tray { 1.0 } else { 0.0 }),
            window_hidden: false,
            main_hwnd: 0,
            last_tray_status_sync: std::time::Instant::now() - Duration::from_secs(5),
            show_profile_popover: false,
            profile_popover_spring: Spring::snappy(0.0),
            profile_avatar_rect: None,
            profile_popover_rect: None,
            update_check_rx,
            available_update: None,
            update_banner_dismissed: false,
            update_banner_spring: Spring::snappy(0.0),
            manual_update_check_pending: false,
        }
    }

    fn rt(&self) -> &tokio::runtime::Runtime {
        self.rt
            .as_ref()
            .expect("Tokio runtime is still active while UI runs")
    }

    fn tab_order(&self, tab: AppTab) -> i32 {
        match tab {
            AppTab::Host => 0,
            AppTab::Friends => 1,
            AppTab::JoinStream => 2,
            AppTab::WatchStream(id) => 10 + (id as i32),
            AppTab::NetworkHardware => 1000,
        }
    }

    fn switch_tab(&mut self, next: AppTab, ctx: &egui::Context) {
        self.show_profile_popover = false;
        if self.tab == next {
            return;
        }
        if self.viewer_fullscreen && !matches!(next, AppTab::WatchStream(_)) {
            self.set_viewer_fullscreen(ctx, false);
        }
        self.tab_direction = if self.tab_order(next) > self.tab_order(self.tab) {
            1.0
        } else {
            -1.0
        };
        self.tab = next;
        self.tab_transition_spring.snap(0.0);
        self.tab_transition_spring.set_target(1.0);
        self.sync_viewer_tab_audio();
    }

    fn sync_viewer_tab_audio(&self) {
        let active_watch_id = match self.tab {
            AppTab::WatchStream(id) => Some(id),
            _ => None,
        };
        for vt in &self.viewer_tabs {
            if let Some(sess) = &vt.session {
                let is_active_tab = active_watch_id == Some(vt.id);
                sess.set_audio_muted(!is_active_tab || vt.muted);
                sess.set_audio_volume(vt.volume);
            }
        }
    }

    fn is_live(&self) -> bool {
        self.host_session.is_some()
            || self.viewer_tabs.iter().any(|t| t.is_connected)
    }

    fn set_viewer_fullscreen(&mut self, ctx: &egui::Context, enabled: bool) {
        self.viewer_fullscreen = enabled;
        self.fullscreen_last_pointer_move = if enabled {
            Some(std::time::Instant::now())
        } else {
            None
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(enabled));
    }

    fn shutdown_all_sessions(&mut self) {
        let host = self.host_session.take();
        self.local_self_viewer_keys.clear();
        let viewers: Vec<ViewerSession> = self
            .viewer_tabs
            .iter_mut()
            .filter_map(|vt| vt.session.take())
            .collect();
        if host.is_none() && viewers.is_empty() {
            return;
        }
        if let Some(rt) = self.rt.as_ref() {
            rt.block_on(async move {
                let _ = tokio::time::timeout(Duration::from_millis(350), async move {
                    if let Some(sess) = host {
                        sess.stop().await;
                    }
                    for sess in viewers {
                        sess.stop().await;
                    }
                })
                .await;
            });
        }
        self.tray.update_status(self.current_tray_status());
    }

    fn finish_exit(&mut self) {
        self.shutdown_all_sessions();
        self.tray.shutdown();
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }

    fn step_motion(&mut self, ctx: &egui::Context) -> Theme {
        let dt = ctx.input(|i| i.unstable_dt).clamp(0.001, 0.05);
        self.theme_spring
            .set_target(if self.is_light_theme { 1.0 } else { 0.0 });
        self.theme_spring.step(dt);

        self.intro_spring.step(dt);
        self.tab_transition_spring.step(dt);
        self.source_slide_spring.step(dt);
        self.res_slide_spring.step(dt);
        self.fps_slide_spring.step(dt);
        self.mute_toggle_spring.step(dt);
        self.discord_toggle_spring.step(dt);
        self.tray_toggle_spring.step(dt);
        self.profile_popover_spring
            .set_target(if self.show_profile_popover { 1.0 } else { 0.0 });
        self.profile_popover_spring.step(dt);
        let show_update_banner = self.available_update.is_some() && !self.update_banner_dismissed;
        self.update_banner_spring
            .set_target(if show_update_banner { 1.0 } else { 0.0 });
        self.update_banner_spring.step(dt);
        self.viewer_hud_spring.step(dt);
        self.host_cta_spring.step(dt);
        self.viewer_cta_spring.step(dt);
        self.toast.update(dt);

        if self.last_discord_check.elapsed() >= Duration::from_secs(2) {
            self.discord_running = find_discord_root_pid().is_some();
            self.last_discord_check = std::time::Instant::now();
        }

        let theme = Theme::interpolate(self.theme_spring.value);
        if !self.theme_spring.is_settled() || self.theme_visuals_dirty {
            apply_theme_visuals(ctx, &theme);
            self.theme_visuals_dirty = false;
        }
        theme
    }

    fn effective_capture_target(&self) -> CaptureTarget {
        match self.share_source {
            ShareSourceKind::Desktop => CaptureTarget::Monitor(self.selected_monitor),
            ShareSourceKind::Program => {
                if let Some(win) = self.windows.get(self.selected_window_idx) {
                    CaptureTarget::Window {
                        hwnd: win.hwnd,
                        pid: win.pid,
                        process_name: win.process_name.clone(),
                        title: win.title.clone(),
                    }
                } else {
                    CaptureTarget::Monitor(self.selected_monitor)
                }
            }
        }
    }

    fn selected_monitor_dims_and_hz(&self) -> (u32, u32, u32) {
        self.monitors
            .get(self.selected_monitor)
            .or_else(|| self.monitors.first())
            .map(|m| (m.width, m.height, m.refresh_rate_hz))
            .unwrap_or((1920, 1080, 60))
    }

    /// Discord-style coupled audio + automatic GPU codec + automatic ABR bitrate from Resolution & FPS.
    fn effective_profile(&self) -> SharingProfile {
        let (native_w, native_h, native_hz) = self.selected_monitor_dims_and_hz();
        let resolution = self.res_choice.preset();
        let fps = self.fps_choice.resolve_fps(native_hz);
        let (bitrate_kbps, max_bitrate_kbps) =
            compute_auto_bitrate_kbps(resolution, fps, native_w, native_h);

        let audio_mode = if self.mute_stream_audio {
            AudioSourceMode::Muted
        } else {
            match self.share_source {
                ShareSourceKind::Desktop => AudioSourceMode::Desktop,
                ShareSourceKind::Program => {
                    if let Some(win) = self.windows.get(self.selected_window_idx) {
                        AudioSourceMode::Process {
                            pid: win.pid,
                            name: win.process_name.clone(),
                        }
                    } else {
                        AudioSourceMode::Desktop
                    }
                }
            }
        };

        SharingProfile {
            id: "auto_quality".to_string(),
            name: format!("{} • {} FPS", self.res_choice.short_label(), fps),
            description: "Codec na GPU e bitrate adaptativo (ABR) automáticos.".to_string(),
            resolution,
            fps,
            bitrate_kbps,
            max_bitrate_kbps,
            rate_control: RateControlMode::Cbr,
            codec: VideoCodecPreference::H264,
            keyframe_interval_secs: 1,
            low_latency: true,
            adaptive_bitrate: true,
            audio: AudioConfig {
                exclude_discord_audio: self.exclude_discord_audio,
                mode: audio_mode,
                ..AudioConfig::default()
            },
        }
    }

    fn current_allowed_friend_keys(&self) -> HashSet<[u8; 32]> {
        let mut keys = if let Some(v) = &self.vault {
            v.allowed_friend_key_set(&self.invited_friend_keys, false)
        } else {
            HashSet::new()
        };
        keys.extend(self.local_self_viewer_keys.iter().copied());
        keys
    }

    fn apply_live_allowlist_if_hosting(&self) {
        if let Some(host) = &self.host_session {
            host.update_allowed_friends(self.current_allowed_friend_keys());
        }
    }

    fn apply_live_profile_and_target_if_hosting(&mut self, update_target: bool) {
        if let Some(host) = &self.host_session {
            if update_target {
                host.update_capture_target(self.effective_capture_target());
            }
            let prof = self.effective_profile();
            if host.update_profile(prof).is_ok() {
                self.toast
                    .show("Configuração da transmissão atualizada", ToastKind::Info, 1.8);
            }
        }
    }

    fn save_vault(&self) {
        if let Some(v) = &self.vault {
            let _ = v.save(&AccountVault::default_path());
        }
    }

    fn poll_host_events(&mut self) {
        let mut clear_session = false;
        if let Some(host) = &mut self.host_session {
            while let Some(ev) = host.try_recv_event() {
                match ev {
                    HostEvent::RoomReady {
                        ticket,
                        virtual_ip,
                        encoder_info,
                    } => {
                        self.host_ticket = ticket.clone();
                        self.host_invite_bundle = InviteBundle {
                            ticket,
                            token: self.host_session_token.clone(),
                        }
                        .encode()
                        .unwrap_or_default();
                        self.host_virtual_ip = virtual_ip;
                        self.host_encoder_info = encoder_info;
                        self.host_status =
                            "Transmissão online! Envie o convite aos amigos selecionados.".to_string();
                        self.toast.show(
                            "Transmissão online e criptografada!",
                            ToastKind::Success,
                            2.8,
                        );
                    }
                    HostEvent::PeerConnected {
                        peer_name,
                        virtual_ip,
                    } => {
                        self.toast.show(
                            format!("Amigo conectado: {peer_name}"),
                            ToastKind::Success,
                            2.5,
                        );
                        self.host_peers.insert(peer_name, virtual_ip);
                    }
                    HostEvent::PeerDisconnected { peer_name } => {
                        self.toast
                            .show(format!("{peer_name} desconectou"), ToastKind::Info, 2.0);
                        self.host_peers.remove(&peer_name);
                    }
                    HostEvent::StatsUpdated(st) => {
                        self.fps_history.push(st.fps);
                        self.bitrate_history.push(st.bitrate_kbps / 1000.0);
                        self.host_stats = st;
                    }
                    HostEvent::ProfileUpdated(p) => {
                        self.host_status = format!("Qualidade ativa: {}", p.name);
                    }
                    HostEvent::Error(err) => {
                        self.host_status = format!("Erro: {err}");
                        self.toast.show("Falha na transmissão", ToastKind::Warning, 3.0);
                        clear_session = true;
                    }
                }
            }
        }
        if clear_session {
            self.host_session = None;
            self.host_invite_bundle.clear();
            self.host_ticket.clear();
            self.local_self_viewer_keys.clear();
        }
    }

    fn poll_viewer_events(&mut self, ctx: &egui::Context) {
        let mut toast_msg: Option<(String, ToastKind)> = None;
        let mut exit_fullscreen = false;
        let mut allowlist_dirty = false;
        let active_watch_id = match self.tab {
            AppTab::WatchStream(id) => Some(id),
            _ => None,
        };

        for vt in &mut self.viewer_tabs {
            let mut drop_session = false;
            let mut sync_audio = false;
            let tex_key = format!("stream_frame_{}", vt.id);

            if let Some(viewer) = &mut vt.session {
                while let Some(ev) = viewer.try_recv_event() {
                    match ev {
                        ViewerEvent::Connected {
                            host_name,
                            host_avatar_png,
                            virtual_ip,
                            profile,
                            encoder_info,
                        } => {
                            vt.title = host_name.clone();
                            vt.host_avatar_png = host_avatar_png;
                            vt.connected_label = format!(
                                "{host_name} ({virtual_ip})  •  {}  •  {encoder_info}",
                                profile.name
                            );
                            vt.status = "Recebendo transmissão ao vivo".to_string();
                            vt.is_connected = true;
                            vt.last_frame_seq = 0;
                            vt.next_reconnect_at = None;
                            let msg = if vt.was_connected_once {
                                format!("Reconectado a {host_name}!")
                            } else {
                                format!("Conectado a {host_name}")
                            };
                            vt.was_connected_once = true;
                            toast_msg = Some((msg, ToastKind::Success));
                            sync_audio = true;
                        }
                        ViewerEvent::RosterUpdated(roster) => {
                            vt.roster = roster;
                        }
                        ViewerEvent::ProfileChanged(p) => {
                            vt.status = format!("Qualidade: {}", p.name);
                        }
                        ViewerEvent::StatsUpdated(st) => {
                            vt.stats = st;
                        }
                        ViewerEvent::Disconnected(reason) => {
                            let was_connected = vt.is_connected;
                            drop_session = true;
                            if is_auth_rejection_reason(&reason) {
                                vt.auto_reconnect = false;
                                vt.status = reason.clone();
                                toast_msg = Some((reason, ToastKind::Warning));
                            } else if vt.auto_reconnect {
                                if was_connected {
                                    vt.disconnected_at_ms = LanBeacon::now_ms();
                                    vt.next_reconnect_at = Some(
                                        std::time::Instant::now() + Duration::from_millis(1_500),
                                    );
                                    toast_msg = Some((
                                        format!(
                                            "Transmissão de {} encerrada — aguardando voltar...",
                                            vt.title
                                        ),
                                        ToastKind::Info,
                                    ));
                                } else {
                                    vt.next_reconnect_at = Some(
                                        std::time::Instant::now() + Duration::from_millis(2_500),
                                    );
                                }
                                vt.status = if vt.is_self_stream {
                                    "Transmissão encerrada — aguardando você transmitir novamente..."
                                        .to_string()
                                } else {
                                    format!(
                                        "Transmissão encerrada — aguardando {} voltar ao vivo...",
                                        vt.title
                                    )
                                };
                            } else {
                                vt.status = reason.clone();
                                toast_msg = Some((reason, ToastKind::Warning));
                            }
                        }
                    }
                }

                if sync_audio {
                    let is_active = active_watch_id == Some(vt.id);
                    viewer.set_audio_volume(vt.volume);
                    viewer.set_audio_muted(!is_active || vt.muted);
                    viewer.set_quality_preference(vt.quality_pref);
                    if is_active {
                        self.fullscreen_last_pointer_move = Some(std::time::Instant::now());
                        self.viewer_hud_spring.snap(1.0);
                    }
                }

                if !self.window_hidden && active_watch_id == Some(vt.id) {
                    if let Some(frame) = viewer.take_frame_if_newer(vt.last_frame_seq) {
                        vt.last_frame_seq = frame.seq;
                        let use_gl_nv12 = self
                            .nv12_renderer
                            .lock()
                            .map(|mut r| {
                                if r.is_failed() {
                                    false
                                } else {
                                    r.submit_frame(vt.id, Arc::new(frame.clone()));
                                    true
                                }
                            })
                            .unwrap_or(false);
                        if !use_gl_nv12 {
                            let rgba = frame.to_rgba();
                            let image = egui::ColorImage::from_rgba_unmultiplied(
                                [frame.width as usize, frame.height as usize],
                                &rgba,
                            );
                            if let Some(tex) = &mut vt.video_texture {
                                tex.set(image, egui::TextureOptions::LINEAR);
                            } else {
                                vt.video_texture = Some(ctx.load_texture(
                                    tex_key,
                                    image,
                                    egui::TextureOptions::LINEAR,
                                ));
                            }
                        }
                    }
                }
            }

            if drop_session {
                vt.session = None;
                vt.is_connected = false;
                vt.connected_label.clear();
                vt.roster.clear();
                vt.video_texture = None;
                vt.last_frame_seq = 0;
                if let Ok(mut r) = self.nv12_renderer.lock() {
                    r.mark_tab_removed(vt.id);
                }
                if let Some(eph_pk) = vt.local_ephemeral_pk.take() {
                    self.local_self_viewer_keys.remove(&eph_pk);
                    allowlist_dirty = true;
                }
                if active_watch_id == Some(vt.id) && self.viewer_fullscreen {
                    exit_fullscreen = true;
                }
            }
        }
        if allowlist_dirty {
            self.apply_live_allowlist_if_hosting();
        }
        if exit_fullscreen {
            self.set_viewer_fullscreen(ctx, false);
        }

        if let Some((msg, kind)) = toast_msg {
            self.toast.show(msg, kind, 2.8);
        }

        self.tick_viewer_auto_reconnects();
    }

    fn freshest_ticket_for_host(&self, host_pk: Option<[u8; 32]>, fallback_ticket: &str, min_ts_ms: u64) -> String {
        if let Some(pk) = host_pk {
            if let Ok(guard) = self.lan_rooms.try_read() {
                let mut best: Option<&LanBeacon> = None;
                for beacon in guard.values() {
                    if beacon.timestamp_ms < min_ts_ms {
                        continue;
                    }
                    if let Ok(parsed) = RoomTicket::decode(&beacon.ticket) {
                        if *parsed.endpoint_addr.id.as_bytes() == pk
                            && best.is_none_or(|b| beacon.timestamp_ms > b.timestamp_ms)
                        {
                            best = Some(beacon);
                        }
                    }
                }
                if let Some(b) = best {
                    return b.ticket.clone();
                }
            }
        }

        if let Ok(parsed) = RoomTicket::decode(fallback_ticket) {
            if let Ok(stripped) = parsed.without_stale_addrs().encode() {
                return stripped;
            }
        }
        fallback_ticket.to_string()
    }

    fn tick_viewer_auto_reconnects(&mut self) {
        let now = std::time::Instant::now();
        for idx in 0..self.viewer_tabs.len() {
            let needs_reconnect = {
                let vt = &self.viewer_tabs[idx];
                vt.session.is_none()
                    && vt.auto_reconnect
                    && vt.next_reconnect_at.is_none_or(|t| now >= t)
            };
            if !needs_reconnect {
                continue;
            }

            if self.viewer_tabs[idx].is_self_stream {
                if self.host_session.is_none() || self.host_ticket.is_empty() {
                    continue;
                }
                let eph_sk = generate_secret_key();
                let eph_pk = derive_public_key_bytes(&eph_sk);
                self.local_self_viewer_keys.insert(eph_pk);
                self.apply_live_allowlist_if_hosting();

                let ticket = self.host_ticket.clone();
                let password = self.host_session_token.clone();
                let start_muted = self.viewer_tabs[idx].muted;
                let cfg = ViewerConfig {
                    peer_name: self.account.nickname.clone(),
                    ticket: ticket.clone(),
                    password: password.clone(),
                    vpn_mode: VpnMode::InternetAndLan,
                    enable_audio_playback: true,
                    start_muted,
                    avatar_png: self.account.avatar_png.clone(),
                    secret_key: Some(eph_sk),
                    connect_timeout: Some(Duration::from_secs(6)),
                };
                match self.rt().block_on(ViewerSession::connect(cfg)) {
                    Ok(sess) => {
                        let vt = &mut self.viewer_tabs[idx];
                        vt.local_ephemeral_pk = Some(eph_pk);
                        vt.reconnect_ticket = ticket;
                        vt.reconnect_password = password;
                        vt.session = Some(sess);
                        vt.is_connected = false;
                        vt.last_frame_seq = 0;
                        vt.status = "Reconectando à sua transmissão...".to_string();
                    }
                    Err(_) => {
                        self.local_self_viewer_keys.remove(&eph_pk);
                        self.apply_live_allowlist_if_hosting();
                        let vt = &mut self.viewer_tabs[idx];
                        vt.local_ephemeral_pk = None;
                        vt.next_reconnect_at = Some(now + Duration::from_millis(2_500));
                    }
                }
            } else {
                let (host_pk, fallback_ticket, password, min_ts_ms, start_muted, title) = {
                    let vt = &self.viewer_tabs[idx];
                    (
                        vt.host_public_key,
                        vt.reconnect_ticket.clone(),
                        vt.reconnect_password.clone(),
                        vt.disconnected_at_ms,
                        vt.muted,
                        vt.title.clone(),
                    )
                };
                let ticket = self.freshest_ticket_for_host(host_pk, &fallback_ticket, min_ts_ms);
                let cfg = ViewerConfig {
                    peer_name: self.account.nickname.clone(),
                    ticket: ticket.clone(),
                    password,
                    vpn_mode: VpnMode::InternetAndLan,
                    enable_audio_playback: true,
                    start_muted,
                    avatar_png: self.account.avatar_png.clone(),
                    secret_key: self.unlocked_secret_key,
                    connect_timeout: Some(Duration::from_secs(6)),
                };
                match self.rt().block_on(ViewerSession::connect(cfg)) {
                    Ok(sess) => {
                        let vt = &mut self.viewer_tabs[idx];
                        vt.reconnect_ticket = ticket;
                        vt.session = Some(sess);
                        vt.is_connected = false;
                        vt.last_frame_seq = 0;
                        vt.status = format!("Aguardando {title} voltar ao vivo...");
                    }
                    Err(_) => {
                        self.viewer_tabs[idx].next_reconnect_at =
                            Some(now + Duration::from_millis(2_500));
                    }
                }
            }
        }
    }

    fn connect_new_viewer_tab(&mut self, raw_invite: &str, ctx: &egui::Context) {
        let bundle = match InviteBundle::decode(raw_invite) {
            Ok(b) => b,
            Err(err) => {
                self.viewer_join_status = format!("{err}");
                self.toast.show("Convite inválido", ToastKind::Warning, 2.5);
                return;
            }
        };

        let decoded_ticket = RoomTicket::decode(&bundle.ticket).ok();
        let host_public_key = decoded_ticket
            .as_ref()
            .map(|t| *t.endpoint_addr.id.as_bytes());
        let own_pk = self
            .unlocked_secret_key
            .as_ref()
            .map(derive_public_key_bytes);
        let is_self_stream = self.host_session.is_some()
            && own_pk.is_some_and(|pk| host_public_key == Some(pk));

        if is_self_stream {
            if let Some(idx) = self.viewer_tabs.iter().position(|t| t.is_self_stream) {
                let existing_id = self.viewer_tabs[idx].id;
                if self.viewer_tabs[idx].session.is_none() {
                    self.viewer_tabs[idx].auto_reconnect = true;
                    self.viewer_tabs[idx].next_reconnect_at = None;
                    self.tick_viewer_auto_reconnects();
                }
                self.switch_tab(AppTab::WatchStream(existing_id), ctx);
                return;
            }
        } else if let Some(hpk) = host_public_key {
            if let Some(idx) = self
                .viewer_tabs
                .iter()
                .position(|t| !t.is_self_stream && t.host_public_key == Some(hpk))
            {
                let existing_id = self.viewer_tabs[idx].id;
                self.viewer_tabs[idx].reconnect_ticket = bundle.ticket.clone();
                self.viewer_tabs[idx].reconnect_password = bundle.token.clone();
                self.viewer_tabs[idx].auto_reconnect = true;
                self.viewer_tabs[idx].next_reconnect_at = None;
                if self.viewer_tabs[idx].session.is_none() {
                    self.tick_viewer_auto_reconnects();
                }
                self.switch_tab(AppTab::WatchStream(existing_id), ctx);
                return;
            }
        }

        let (secret_key, local_ephemeral_pk, password) = if is_self_stream {
            let eph_sk = generate_secret_key();
            let eph_pk = derive_public_key_bytes(&eph_sk);
            self.local_self_viewer_keys.insert(eph_pk);
            self.apply_live_allowlist_if_hosting();
            let pass = if bundle.token.is_empty() {
                self.host_session_token.clone()
            } else {
                bundle.token
            };
            (Some(eph_sk), Some(eph_pk), pass)
        } else {
            (self.unlocked_secret_key, None, bundle.token)
        };

        let initial_title = decoded_ticket
            .as_ref()
            .map(|t| t.host_name.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Conectando...".to_string());

        let cfg = ViewerConfig {
            peer_name: self.account.nickname.clone(),
            ticket: bundle.ticket.clone(),
            password: password.clone(),
            vpn_mode: VpnMode::InternetAndLan,
            enable_audio_playback: true,
            start_muted: true,
            avatar_png: self.account.avatar_png.clone(),
            secret_key,
            connect_timeout: None,
        };

        match self.rt().block_on(ViewerSession::connect(cfg)) {
            Ok(sess) => {
                let id = self.next_viewer_tab_id;
                self.next_viewer_tab_id += 1;
                self.viewer_tabs.push(ViewerTabState {
                    id,
                    title: initial_title,
                    host_avatar_png: if is_self_stream {
                        self.account.avatar_png.clone()
                    } else {
                        None
                    },
                    connected_label: String::new(),
                    session: Some(sess),
                    stats: StreamStats::default(),
                    roster: Vec::new(),
                    status: "Estabelecendo túnel Ed25519 P2P...".to_string(),
                    volume: 1.0,
                    muted: true,
                    editing_volume: false,
                    volume_input: String::new(),
                    quality_pref: ViewerQualityPreference::Auto,
                    local_ephemeral_pk,
                    video_texture: None,
                    last_frame_seq: 0,
                    host_public_key,
                    is_self_stream,
                    reconnect_ticket: bundle.ticket,
                    reconnect_password: password,
                    auto_reconnect: true,
                    is_connected: false,
                    was_connected_once: false,
                    disconnected_at_ms: 0,
                    next_reconnect_at: None,
                });
                self.viewer_invite_input.clear();
                self.fullscreen_last_pointer_move = Some(std::time::Instant::now());
                self.viewer_hud_spring.snap(1.0);
                self.switch_tab(AppTab::WatchStream(id), ctx);
            }
            Err(e) => {
                if let Some(eph_pk) = local_ephemeral_pk {
                    self.local_self_viewer_keys.remove(&eph_pk);
                    self.apply_live_allowlist_if_hosting();
                }
                self.viewer_join_status = format!("Falha ao conectar: {e:#}");
                self.toast
                    .show("Falha ao conectar na transmissão", ToastKind::Warning, 2.5);
            }
        }
    }

    fn close_viewer_tab(&mut self, tab_id: u64, ctx: &egui::Context) {
        if let Some(pos) = self.viewer_tabs.iter().position(|t| t.id == tab_id) {
            let mut removed = self.viewer_tabs.remove(pos);
            if let Ok(mut r) = self.nv12_renderer.lock() {
                r.mark_tab_removed(tab_id);
            }
            if let Some(eph_pk) = removed.local_ephemeral_pk.take() {
                self.local_self_viewer_keys.remove(&eph_pk);
                self.apply_live_allowlist_if_hosting();
            }
            if let Some(sess) = removed.session.take() {
                self.rt().block_on(sess.stop());
            }
            if self.tab == AppTab::WatchStream(tab_id) {
                if self.viewer_fullscreen {
                    self.set_viewer_fullscreen(ctx, false);
                }
                if let Some(next_tab) = self.viewer_tabs.last() {
                    self.switch_tab(AppTab::WatchStream(next_tab.id), ctx);
                } else {
                    self.switch_tab(AppTab::JoinStream, ctx);
                }
            }
            self.viewer_hud_rects.clear();
        }
    }

    fn render_auth_gate(&mut self, ui: &mut egui::Ui, time: f64, theme: &Theme) {
        let avail = ui.available_size();
        let card_w = avail.x.clamp(360.0, 460.0);
        let top_pad = ((avail.y - 380.0) * 0.42).max(24.0);
        let side_pad = ((avail.x - card_w) * 0.5).max(0.0);

        ui.add_space(top_pad);
        ui.horizontal(|ui| {
            ui.add_space(side_pad);
            ui.allocate_ui_with_layout(
                Vec2::new(card_w, (avail.y - top_pad).max(300.0)),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    glass_card(ui, theme, true, |ui| {
                        ui.horizontal(|ui| {
                            let (logo_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
                            paint_brand_logo(
                                ui.painter(),
                                logo_rect.center(),
                                16.0,
                                time,
                                false,
                                theme,
                            );
                            ui.vertical(|ui| {
                                ui.label(
                                    egui::RichText::new(if self.auth_is_register {
                                        "Criar Conta ShareXcreen"
                                    } else {
                                        "Entrar no ShareXcreen"
                                    })
                                    .size(18.0)
                                    .strong()
                                    .color(theme.text_primary),
                                );
                                ui.label(
                                    egui::RichText::new(
                                        "Identidade Ed25519 protegida por chave derivada da senha.",
                                    )
                                    .size(11.5)
                                    .color(theme.text_muted),
                                );
                            });
                        });

                        ui.add_space(14.0);
                        ui.label(
                            egui::RichText::new("Nome de usuário")
                                .size(12.0)
                                .color(theme.text_secondary),
                        );
                        ui.add_sized(
                            [ui.available_width(), 34.0],
                            egui::TextEdit::singleline(&mut self.auth_username)
                                .hint_text("Seu apelido / login")
                                .margin(egui::Margin::symmetric(10, 8)),
                        );

                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new("Senha")
                                .size(12.0)
                                .color(theme.text_secondary),
                        );
                        let pass_resp = ui.add_sized(
                            [ui.available_width(), 34.0],
                            egui::TextEdit::singleline(&mut self.auth_password)
                                .password(true)
                                .hint_text("Sua senha")
                                .margin(egui::Margin::symmetric(10, 8)),
                        );

                        let mut submit =
                            pass_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));

                        if self.auth_is_register {
                            ui.add_space(8.0);
                            ui.label(
                                egui::RichText::new("Confirmar senha")
                                    .size(12.0)
                                    .color(theme.text_secondary),
                            );
                            let conf_resp = ui.add_sized(
                                [ui.available_width(), 34.0],
                                egui::TextEdit::singleline(&mut self.auth_password_confirm)
                                    .password(true)
                                    .margin(egui::Margin::symmetric(10, 8)),
                            );
                            if conf_resp.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter))
                            {
                                submit = true;
                            }
                        }

                        if !self.auth_error.is_empty() {
                            ui.add_space(8.0);
                            ui.label(
                                egui::RichText::new(&self.auth_error)
                                    .size(12.0)
                                    .color(theme.text_primary),
                            );
                        }

                        ui.add_space(14.0);
                        let cta_label = if self.auth_is_register {
                            "Criar Conta e Entrar"
                        } else {
                            "Desbloquear e Entrar"
                        };
                        if hero_action_button(
                            ui,
                            "auth_submit",
                            cta_label,
                            false,
                            time,
                            &mut self.host_cta_spring,
                            theme,
                        ) {
                            submit = true;
                        }

                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if self.vault.is_some() {
                                let switch_label = if self.auth_is_register {
                                    "Já tenho conta (Entrar)"
                                } else {
                                    "Criar nova conta"
                                };
                                if ui.button(switch_label).clicked() {
                                    self.auth_is_register = !self.auth_is_register;
                                    self.auth_error.clear();
                                    self.auth_password.clear();
                                    self.auth_password_confirm.clear();
                                }
                            }
                        });

                        if submit {
                            self.handle_auth_submit();
                        }
                    });
                },
            );
        });
    }

    fn handle_auth_submit(&mut self) {
        self.auth_error.clear();
        if self.auth_is_register {
            let clean_user = self.auth_username.trim().to_string();
            if clean_user.is_empty() {
                self.auth_error = "Informe um nome de usuário.".to_string();
                return;
            }
            if self.auth_password.len() < 4 {
                self.auth_error = "A senha deve ter pelo menos 4 caracteres.".to_string();
                return;
            }
            if self.auth_password != self.auth_password_confirm {
                self.auth_error = "As senhas não conferem.".to_string();
                return;
            }

            let sk = generate_secret_key();
            let (pk_hex, vip) = derive_identity_from_secret(&sk);
            match AccountVault::create(
                &clean_user,
                &self.auth_password,
                sk,
                &pk_hex,
                &vip,
                self.account.avatar_png.clone(),
            ) {
                Ok(vault) => {
                    if let Err(err) = vault.save(&AccountVault::default_path()) {
                        self.auth_error = format!("Falha ao salvar cofre: {err}");
                        return;
                    }
                    self.account.nickname = clean_user;
                    self.account.sanitize();
                    let _ = self.account.save(&UserAccount::default_path());
                    self.account_draft = self.account.clone();
                    self.host_virtual_ip = vip;
                    self.unlocked_secret_key = Some(sk);
                    let _ = save_dpapi_secret(&default_session_path(), &sk);
                    self.invited_friend_keys.clear();
                    self.vault = Some(vault);
                    self.auth_password.clear();
                    self.auth_password_confirm.clear();
                    self.toast.show(
                        "Conta criptografada criada!",
                        ToastKind::Success,
                        2.5,
                    );
                }
                Err(err) => {
                    self.auth_error = format!("{err}");
                }
            }
        } else if let Some(vault) = &self.vault {
            match vault.unlock(&self.auth_username, &self.auth_password) {
                Ok(sk) => {
                    self.unlocked_secret_key = Some(sk);
                    let _ = save_dpapi_secret(&default_session_path(), &sk);
                    if self.account.nickname.trim().is_empty() {
                        self.account.nickname = vault.username.clone();
                    }
                    if self.account.avatar_png.is_none() {
                        self.account.avatar_png = vault.avatar_png.clone();
                    }
                    self.account_draft = self.account.clone();
                    self.host_virtual_ip = vault.virtual_ip.clone();
                    self.invited_friend_keys = vault
                        .friends
                        .iter()
                        .map(|f| f.public_key_hex.clone())
                        .collect();
                    self.auth_password.clear();
                    self.toast.show(
                        format!("Bem-vindo, {}!", vault.username),
                        ToastKind::Success,
                        2.0,
                    );
                }
                Err(err) => {
                    self.auth_error = format!("{err}");
                }
            }
        }
    }

    fn nav_pill_button(
        &self,
        ui: &mut egui::Ui,
        label: &str,
        selected: bool,
        live_dot: Option<f64>,
        theme: &Theme,
    ) -> egui::Response {
        let fg = if selected {
            theme.accent_fg
        } else {
            theme.text_secondary
        };
        let bg = if selected {
            theme.accent
        } else {
            theme.well
        };
        let border = if selected {
            theme.accent
        } else {
            theme.border
        };

        let font = egui::FontId::proportional(12.5);
        let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
        let dot_w = if live_dot.is_some() { 12.0 } else { 0.0 };
        let desired = Vec2::new(galley.size().x + 22.0 + dot_w, 30.0);
        let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(15), bg);
        painter.rect_stroke(
            rect,
            CornerRadius::same(15),
            Stroke::new(1.0_f32, border),
            egui::StrokeKind::Inside,
        );

        let mut text_x = rect.left() + 11.0;
        if let Some(t) = live_dot {
            let breath = ((t * 3.5).sin() * 0.5 + 0.5) as f32;
            painter.circle_filled(
                Pos2::new(rect.left() + 12.0, rect.center().y),
                2.8 + breath * 1.1,
                LIVE_GREEN,
            );
            text_x += dot_w;
        }
        painter.galley(
            Pos2::new(text_x, rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
        resp
    }

    fn render_top_header(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        time: f64,
        theme: &Theme,
    ) {
        let frame = egui::Frame::NONE
            .fill(theme.surface)
            .corner_radius(CornerRadius::same(14))
            .inner_margin(egui::Margin::symmetric(12, 7))
            .stroke(Stroke::new(1.0_f32, theme.border));

        frame.show(ui, |ui| {
            ui.horizontal(|ui| {
                let (logo_rect, _) =
                    ui.allocate_exact_size(Vec2::splat(30.0), egui::Sense::hover());
                paint_brand_logo(
                    ui.painter(),
                    logo_rect.center(),
                    14.0,
                    time,
                    self.is_live(),
                    theme,
                );

                ui.add_space(6.0);
                if self
                    .nav_pill_button(ui, "Transmitir", self.tab == AppTab::Host, None, theme)
                    .clicked()
                {
                    self.switch_tab(AppTab::Host, ctx);
                }
                if self
                    .nav_pill_button(ui, "Amigos", self.tab == AppTab::Friends, None, theme)
                    .clicked()
                {
                    self.switch_tab(AppTab::Friends, ctx);
                }
                if self
                    .nav_pill_button(ui, "Hardware", self.tab == AppTab::NetworkHardware, None, theme)
                    .clicked()
                {
                    self.switch_tab(AppTab::NetworkHardware, ctx);
                }

                ui.separator();

                // Browser-style top tabs: host circular avatar + name + integrated X
                let tabs_meta: Vec<(u64, String, BrowserTabStatus, Option<Vec<u8>>)> = self
                    .viewer_tabs
                    .iter()
                    .map(|t| {
                        let status = if t.is_connected {
                            BrowserTabStatus::Live
                        } else if t.session.is_some() || t.auto_reconnect {
                            BrowserTabStatus::Connecting
                        } else {
                            BrowserTabStatus::Offline
                        };
                        (
                            t.id,
                            t.title.clone(),
                            status,
                            t.host_avatar_png.clone(),
                        )
                    })
                    .collect();
                let mut switch_to_watch: Option<u64> = None;
                let mut close_id: Option<u64> = None;
                for (id, title, tab_status, avatar) in tabs_meta {
                    let is_active = self.tab == AppTab::WatchStream(id);
                    match browser_stream_tab(
                        ui,
                        ctx,
                        id,
                        &title,
                        avatar.as_deref(),
                        &mut self.avatar_cache,
                        is_active,
                        tab_status,
                        time,
                        theme,
                    ) {
                        BrowserTabAction::Select => switch_to_watch = Some(id),
                        BrowserTabAction::Close => close_id = Some(id),
                        BrowserTabAction::None => {}
                    }
                }
                if let Some(id) = switch_to_watch {
                    self.switch_tab(AppTab::WatchStream(id), ctx);
                }
                if let Some(id) = close_id {
                    self.close_viewer_tab(id, ctx);
                }

                if self
                    .nav_pill_button(
                        ui,
                        "+ Assistir",
                        self.tab == AppTab::JoinStream,
                        None,
                        theme,
                    )
                    .clicked()
                {
                    self.switch_tab(AppTab::JoinStream, ctx);
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (av_rect, av_resp) =
                        ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
                    self.profile_avatar_rect = Some(av_rect);
                    if av_resp.hovered() {
                        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    let av_tex = self
                        .account
                        .avatar_png
                        .as_deref()
                        .and_then(|png| self.avatar_cache.get_or_load(ctx, png));
                    let initials = self.account.initials();
                    paint_avatar_circle(ui.painter(), av_rect, av_tex, &initials, theme);
                    if self.show_profile_popover {
                        ui.painter().circle_stroke(
                            av_rect.center(),
                            av_rect.width() * 0.5 + 1.5_f32,
                            Stroke::new(1.5_f32, theme.accent),
                        );
                    }
                    if av_resp
                        .on_hover_text(format!("Perfil: {}", self.account.nickname))
                        .clicked()
                    {
                        self.show_profile_popover = !self.show_profile_popover;
                        if self.show_profile_popover {
                            self.account_draft = self.account.clone();
                        }
                    }

                    if theme_toggle_button(
                        ui,
                        &mut self.is_light_theme,
                        &mut self.theme_spring,
                        theme,
                    ) {
                        self.theme_visuals_dirty = true;
                    }

                    status_pill(
                        ui,
                        "VIP",
                        self.is_live(),
                        if self.is_live() { Some(time) } else { None },
                        theme,
                    );
                });
            });
        });
    }

    fn render_friends_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, theme: &Theme) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.columns(2, |cols| {
                glass_card(&mut cols[0], theme, true, |ui| {
                    ui.label(
                        egui::RichText::new("Sua Identidade Criptográfica")
                            .size(16.0)
                            .strong()
                            .color(theme.text_primary),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Envie seu Código de Amigo para que outros adicionem sua chave pública Ed25519.",
                        )
                        .size(11.5)
                        .color(theme.text_muted),
                    );
                    ui.add_space(10.0);

                    if let Some(vault) = &self.vault {
                        ui.label(
                            egui::RichText::new(format!("Usuário: {}", vault.username))
                                .strong()
                                .color(theme.text_primary),
                        );
                        ui.label(
                            egui::RichText::new(format!("IP Virtual Radmin: {}", vault.virtual_ip))
                                .size(12.0)
                                .color(theme.text_secondary),
                        );
                        let short_pk = if vault.public_key_hex.len() >= 16 {
                            format!(
                                "{}...{}",
                                &vault.public_key_hex[..10],
                                &vault.public_key_hex[vault.public_key_hex.len() - 6..]
                            )
                        } else {
                            vault.public_key_hex.clone()
                        };
                        ui.label(
                            egui::RichText::new(format!("Chave Ed25519: {short_pk}"))
                                .size(11.5)
                                .monospace()
                                .color(theme.text_muted),
                        );
                        ui.add_space(8.0);
                        if let Ok(code) = vault.friend_code() {
                            let mut preview = code.clone();
                            ui.add_sized(
                                [ui.available_width(), 32.0],
                                egui::TextEdit::singleline(&mut preview)
                                    .font(egui::TextStyle::Monospace)
                                    .margin(egui::Margin::symmetric(8, 6)),
                            );
                            ui.add_space(6.0);
                            if ui.button("Copiar Meu Código de Amigo").clicked() {
                                ctx.copy_text(code);
                                self.toast.show(
                                    "Código de amigo copiado!",
                                    ToastKind::Success,
                                    2.2,
                                );
                            }
                        }
                    }
                });

                glass_card(&mut cols[1], theme, false, |ui| {
                    let count = self.vault.as_ref().map(|v| v.friends.len()).unwrap_or(0);
                    ui.label(
                        egui::RichText::new(format!("Amigos Adicionados ({count})"))
                            .size(16.0)
                            .strong()
                            .color(theme.text_primary),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Apenas amigos convidados podem autenticar e assistir suas transmissões.",
                        )
                        .size(11.5)
                        .color(theme.text_muted),
                    );
                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.friend_code_input)
                                .font(egui::TextStyle::Monospace)
                                .hint_text("sxc-friend://...")
                                .margin(egui::Margin::symmetric(8, 6))
                                .desired_width((ui.available_width() - 140.0).max(160.0)),
                        );
                        if ui.button("+ Adicionar Amigo").clicked() {
                            match FriendCode::decode(&self.friend_code_input) {
                                Ok(code) => {
                                    let pk = code.public_key_hex.clone();
                                    let nick = code.nickname.clone();
                                    if let Some(v) = &mut self.vault {
                                        if v.add_friend(code).is_ok() {
                                            self.invited_friend_keys.insert(pk);
                                            self.friend_code_input.clear();
                                            self.save_vault();
                                            self.apply_live_allowlist_if_hosting();
                                            self.toast.show(
                                                format!("Amigo '{nick}' adicionado!"),
                                                ToastKind::Success,
                                                2.2,
                                            );
                                        }
                                    }
                                }
                                Err(err) => {
                                    self.toast.show(
                                        format!("Código inválido: {err}"),
                                        ToastKind::Warning,
                                        2.5,
                                    );
                                }
                            }
                        }
                    });

                    ui.add_space(10.0);
                    let mut remove_pk: Option<String> = None;
                    if let Some(vault) = &self.vault {
                        if vault.friends.is_empty() {
                            ui.label(
                                egui::RichText::new(
                                    "Nenhum amigo adicionado ainda. Cole um código sxc-friend:// acima.",
                                )
                                .size(12.0)
                                .color(theme.text_muted),
                            );
                        } else {
                            for friend in &vault.friends {
                                egui::Frame::NONE
                                    .fill(theme.well)
                                    .corner_radius(CornerRadius::same(10))
                                    .inner_margin(egui::Margin::symmetric(10, 7))
                                    .stroke(Stroke::new(1.0_f32, theme.border))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            let (av_rect, _) = ui.allocate_exact_size(
                                                Vec2::splat(26.0),
                                                Sense::hover(),
                                            );
                                            let init = initials_for_name(&friend.nickname);
                                            paint_avatar_circle(
                                                ui.painter(),
                                                av_rect,
                                                None,
                                                &init,
                                                theme,
                                            );
                                            ui.vertical(|ui| {
                                                ui.label(
                                                    egui::RichText::new(&friend.nickname)
                                                        .strong()
                                                        .color(theme.text_primary),
                                                );
                                                ui.label(
                                                    egui::RichText::new(format!(
                                                        "VIP {}",
                                                        friend.virtual_ip
                                                    ))
                                                    .size(11.0)
                                                    .color(theme.text_muted),
                                                );
                                            });
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui.button("Remover").clicked() {
                                                        remove_pk =
                                                            Some(friend.public_key_hex.clone());
                                                    }
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(4.0);
                            }
                        }
                    }

                    if let Some(pk) = remove_pk {
                        if let Some(v) = &mut self.vault {
                            v.remove_friend(&pk);
                            self.invited_friend_keys.remove(&pk);
                            self.save_vault();
                            self.apply_live_allowlist_if_hosting();
                            self.toast
                                .show("Amigo removido da lista", ToastKind::Info, 2.0);
                        }
                    }
                });
            });
        });
    }

    fn render_host_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, time: f64, theme: &Theme) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            if self.host_session.is_some() {
                let mut stop_now = false;
                let mut watch_own_live = false;
                glass_card(ui, theme, true, |ui| {
                    ui.horizontal(|ui| {
                        let (live_label, live_dot_col) = if self.host_ticket.is_empty() {
                            ("CONECTANDO", CONNECTING_YELLOW)
                        } else {
                            ("AO VIVO", LIVE_GREEN)
                        };
                        status_pill_colored(ui, live_label, true, Some(time), live_dot_col, theme);
                        let audio_badge = if self.host_stats.audio_status.is_empty() {
                            "Áudio..."
                        } else {
                            &self.host_stats.audio_status
                        };
                        status_pill(ui, audio_badge, false, None, theme);
                        ui.label(
                            egui::RichText::new(format!(
                                "{:.1} FPS  •  {:.1} Mbps  •  {} amigos",
                                self.host_stats.fps,
                                self.host_stats.bitrate_kbps / 1000.0,
                                self.host_peers.len()
                            ))
                            .size(12.0)
                            .color(theme.text_secondary),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Encerrar").clicked() {
                                stop_now = true;
                            }
                            if !self.host_invite_bundle.is_empty()
                                && ui.button("Assistir Live").clicked()
                            {
                                watch_own_live = true;
                            }
                            if !self.host_invite_bundle.is_empty()
                                && ui.button("Copiar Convite").clicked()
                            {
                                ctx.copy_text(self.host_invite_bundle.clone());
                                self.toast.show(
                                    "Convite criptografado copiado! Somente convidados entram.",
                                    ToastKind::Success,
                                    2.6,
                                );
                            }
                            if ui.button("Convidar Amigos").clicked() {
                                self.show_invite_modal = true;
                            }
                        });
                    });
                });
                if stop_now {
                    if let Some(sess) = self.host_session.take() {
                        self.rt().block_on(sess.stop());
                    }
                    self.host_ticket.clear();
                    self.host_invite_bundle.clear();
                    self.host_peers.clear();
                    self.local_self_viewer_keys.clear();
                    self.host_status = "Compartilhamento encerrado.".to_string();
                    self.tray.update_status(self.current_tray_status());
                    self.toast
                        .show("Transmissão encerrada", ToastKind::Info, 2.0);
                } else if watch_own_live && !self.host_invite_bundle.is_empty() {
                    let bundle = self.host_invite_bundle.clone();
                    self.connect_new_viewer_tab(&bundle, ctx);
                }
                ui.add_space(10.0);
            }

            ui.columns(2, |cols| {
                glass_card(&mut cols[0], theme, self.host_session.is_some(), |ui| {
                    ui.label(
                        egui::RichText::new("Sua Transmissão")
                            .size(16.0)
                            .strong()
                            .color(theme.text_primary),
                    );

                    ui.add_space(6.0);
                    let host_avatar_tex = self
                        .account
                        .avatar_png
                        .as_deref()
                        .and_then(|png| self.avatar_cache.get_or_load(ctx, png));
                    let host_initials = self.account.initials();
                    ui.horizontal(|ui| {
                        let (av_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
                        paint_avatar_circle(
                            ui.painter(),
                            av_rect,
                            host_avatar_tex,
                            &host_initials,
                            theme,
                        );
                        ui.label(
                            egui::RichText::new("Transmitindo como")
                                .color(theme.text_secondary),
                        );
                        ui.label(
                            egui::RichText::new(&self.account.nickname)
                                .strong()
                                .color(theme.text_primary),
                        );
                    });

                    ui.add_space(10.0);
                    let total_friends = self.vault.as_ref().map(|v| v.friends.len()).unwrap_or(0);
                    let invited_count = self
                        .vault
                        .as_ref()
                        .map(|v| {
                            v.friends
                                .iter()
                                .filter(|f| self.invited_friend_keys.contains(&f.public_key_hex))
                                .count()
                        })
                        .unwrap_or(0);

                    ui.horizontal(|ui| {
                        let invite_btn_text = if invited_count > 0 {
                            format!("Convidar Amigos ({invited_count})")
                        } else {
                            "Convidar Amigos".to_string()
                        };
                        if ui.button(invite_btn_text).clicked() {
                            self.show_invite_modal = true;
                        }
                        let summary = if total_friends == 0 {
                            "Adicione amigos na aba Amigos".to_string()
                        } else if invited_count == 0 {
                            "Nenhum convidado selecionado".to_string()
                        } else if invited_count == 1 {
                            "1 amigo convidado".to_string()
                        } else {
                            format!("{invited_count} amigos convidados")
                        };
                        ui.label(
                            egui::RichText::new(summary)
                                .size(12.0)
                                .color(theme.text_muted),
                        );
                    });

                    ui.add_space(10.0);
                    if self.host_session.is_none() {
                        if hero_action_button(
                            ui,
                            "host_start",
                            "Iniciar Transmissão",
                            false,
                            time,
                            &mut self.host_cta_spring,
                            theme,
                        ) {
                            let allow_set = self.current_allowed_friend_keys();
                            if self.host_session_token.is_empty() {
                                self.host_session_token = generate_session_token();
                            }
                            let profile = self.effective_profile();
                            let capture_target = self.effective_capture_target();
                            let cfg = HostConfig {
                                peer_name: self.account.nickname.clone(),
                                room_name: self.account.nickname.clone(),
                                password: self.host_session_token.clone(),
                                capture_target,
                                profile,
                                force_backend: None,
                                use_test_pattern: false,
                                vpn_mode: VpnMode::InternetAndLan,
                                enable_lan_beacon: true,
                                inject_test_audio: false,
                                secret_key: self.unlocked_secret_key,
                                allowed_friend_keys: Some(allow_set),
                                avatar_png: self.account.avatar_png.clone(),
                            };
                            match self.rt().block_on(HostSession::start(cfg)) {
                                Ok(sess) => {
                                    self.host_session = Some(sess);
                                    self.host_peers.clear();
                                    self.local_self_viewer_keys.clear();
                                    self.host_status =
                                        "Inicializando captura e chave Ed25519...".to_string();
                                    self.tray.update_status(self.current_tray_status());
                                }
                                Err(e) => {
                                    self.host_status = format!("Falha ao iniciar: {e:#}");
                                    self.toast.show(
                                        "Erro ao iniciar transmissão",
                                        ToastKind::Warning,
                                        2.8,
                                    );
                                }
                            }
                        }
                    } else if hero_action_button(
                        ui,
                        "host_stop",
                        "Encerrar Transmissão",
                        true,
                        time,
                        &mut self.host_cta_spring,
                        theme,
                    ) {
                        if let Some(sess) = self.host_session.take() {
                            self.rt().block_on(sess.stop());
                        }
                        self.host_ticket.clear();
                        self.host_invite_bundle.clear();
                        self.host_peers.clear();
                        self.local_self_viewer_keys.clear();
                        self.host_status = "Compartilhamento encerrado.".to_string();
                        self.tray.update_status(self.current_tray_status());
                        self.toast
                            .show("Transmissão encerrada", ToastKind::Info, 2.0);
                    }

                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(&self.host_status)
                            .size(12.0)
                            .color(theme.text_secondary),
                    );
                });

                cols[0].add_space(12.0);

                // Discord-style unified Screen & Audio card
                glass_card(&mut cols[0], theme, false, |ui| {
                    ui.label(
                        egui::RichText::new("O que compartilhar")
                            .size(16.0)
                            .strong()
                            .color(theme.text_primary),
                    );
                    ui.add_space(6.0);

                    let prev_kind = self.share_source;
                    let prev_mon = self.selected_monitor;
                    let prev_win = self.selected_window_idx;
                    let prev_mute = self.mute_stream_audio;
                    let prev_discord = self.exclude_discord_audio;

                    let source_items = [
                        (ShareSourceKind::Desktop, "Tela (Desktop)"),
                        (ShareSourceKind::Program, "Programa (Janela)"),
                    ];
                    let source_changed = segmented_pill_bar(
                        ui,
                        "share_source_bar",
                        &mut self.share_source,
                        &source_items,
                        &mut self.source_slide_spring,
                        174.0,
                        36.0,
                        theme,
                    );

                    ui.add_space(8.0);
                    match self.share_source {
                        ShareSourceKind::Desktop => {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new("Monitor:").color(theme.text_secondary));
                                let current_mon = self
                                    .monitors
                                    .get(self.selected_monitor)
                                    .map(|m| {
                                        format!(
                                            "{} ({}x{} @ {}Hz)",
                                            m.name, m.width, m.height, m.refresh_rate_hz
                                        )
                                    })
                                    .unwrap_or_else(|| "Nenhum".to_string());
                                let combo_w = (ui.available_width() - 140.0).clamp(140.0, 320.0);
                                egui::ComboBox::from_id_salt("monitor_combo")
                                    .selected_text(truncate_ellipsis(&current_mon, 38))
                                    .width(combo_w)
                                    .truncate()
                                    .show_ui(ui, |ui| {
                                        for (i, m) in self.monitors.iter().enumerate() {
                                            let label = format!(
                                                "{} ({}x{} @ {}Hz){}",
                                                m.name,
                                                m.width,
                                                m.height,
                                                m.refresh_rate_hz,
                                                if m.is_primary { " [Principal]" } else { "" }
                                            );
                                            ui.selectable_value(
                                                &mut self.selected_monitor,
                                                i,
                                                truncate_ellipsis(&label, 52),
                                            )
                                            .on_hover_text(label);
                                        }
                                    });
                                if ui.button("Atualizar").on_hover_text("Atualizar monitores").clicked() {
                                    self.monitors = enumerate_monitors().unwrap_or_default();
                                    if self.selected_monitor >= self.monitors.len() {
                                        self.selected_monitor = 0;
                                    }
                                    self.toast
                                        .show("Lista de monitores atualizada", ToastKind::Info, 1.8);
                                }
                            });
                            ui.label(
                                egui::RichText::new(
                                    "Captura a tela inteira (incluindo jogos em Tela Cheia Exclusiva) + áudio geral.",
                                )
                                .size(11.5)
                                .color(theme.text_muted),
                            );
                        }
                        ShareSourceKind::Program => {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new("Janela:").color(theme.text_secondary));
                                let selected_label = self
                                    .windows
                                    .get(self.selected_window_idx)
                                    .map(|w| format!("{} — {}", w.process_name, w.title))
                                    .unwrap_or_else(|| "Nenhuma janela encontrada".to_string());
                                let combo_w = (ui.available_width() - 135.0).clamp(140.0, 320.0);
                                egui::ComboBox::from_id_salt("window_combo")
                                    .selected_text(truncate_ellipsis(&selected_label, 38))
                                    .width(combo_w)
                                    .truncate()
                                    .show_ui(ui, |ui| {
                                        for (idx, w) in self.windows.iter().enumerate() {
                                            let label = format!(
                                                "{} — {} ({}x{})",
                                                w.process_name, w.title, w.width, w.height
                                            );
                                            ui.selectable_value(
                                                &mut self.selected_window_idx,
                                                idx,
                                                truncate_ellipsis(&label, 52),
                                            )
                                            .on_hover_text(label);
                                        }
                                    });
                                if ui
                                    .button("Atualizar")
                                    .on_hover_text("Atualizar janelas abertas")
                                    .clicked()
                                {
                                    self.windows = enumerate_windows().unwrap_or_default();
                                    self.selected_window_idx = 0;
                                    self.toast.show(
                                        format!("{} janelas disponíveis", self.windows.len()),
                                        ToastKind::Info,
                                        1.8,
                                    );
                                }
                            });
                            ui.label(
                                egui::RichText::new(
                                    "Captura a janela selecionada + áudio desse programa. (Nota: jogos em Tela Cheia Exclusiva exigem 'Tela (Desktop)' ou Sem Bordas.)",
                                )
                                .size(11.5)
                                .color(theme.text_muted),
                            );
                        }
                    }

                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ios_toggle(
                            ui,
                            &mut self.mute_stream_audio,
                            &mut self.mute_toggle_spring,
                            theme,
                        );
                        ui.label(
                            egui::RichText::new("Transmitir mudo (sem áudio)")
                                .color(theme.text_primary),
                        );
                    });

                    ui.horizontal(|ui| {
                        ios_toggle(
                            ui,
                            &mut self.exclude_discord_audio,
                            &mut self.discord_toggle_spring,
                            theme,
                        );
                        ui.label(
                            egui::RichText::new("Proteção anti-eco do Discord")
                                .color(theme.text_primary),
                        );
                        if self.exclude_discord_audio {
                            let badge = if self.discord_running {
                                "Discord isolado"
                            } else {
                                "Proteção ativa"
                            };
                            status_pill(ui, badge, self.discord_running, None, theme);
                        }
                    });

                    let target_changed = source_changed
                        || prev_kind != self.share_source
                        || prev_mon != self.selected_monitor
                        || prev_win != self.selected_window_idx;
                    let audio_changed = prev_mute != self.mute_stream_audio
                        || prev_discord != self.exclude_discord_audio;
                    if target_changed || audio_changed {
                        self.apply_live_profile_and_target_if_hosting(target_changed);
                    }
                });

                glass_card(&mut cols[1], theme, false, |ui| {
                    let gpu_label = match &self.hw_report.recommended {
                        Some(rec) => format!("{} {}", rec.backend.label(), rec.codec.label()),
                        None => "Software CPU".to_string(),
                    };
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Qualidade da Transmissão")
                                .size(16.0)
                                .strong()
                                .color(theme.text_primary),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            status_pill(ui, &gpu_label, false, None, theme);
                        });
                    });
                    ui.label(
                        egui::RichText::new(
                            "Codec na GPU, ABR adaptativo e camada secundária por espectador automáticos.",
                        )
                        .size(11.5)
                        .color(theme.text_muted),
                    );
                    ui.add_space(10.0);

                    let pill_w = ((ui.available_width() - 8.0) / 4.0).clamp(72.0, 148.0);

                    ui.label(
                        egui::RichText::new("Resolução")
                            .size(12.5)
                            .strong()
                            .color(theme.text_secondary),
                    );
                    ui.add_space(4.0);
                    let res_items = [
                        (StreamResolutionChoice::P720, "720p"),
                        (StreamResolutionChoice::P1080, "1080p"),
                        (StreamResolutionChoice::P1440, "1440p"),
                        (StreamResolutionChoice::Native, "Nativo"),
                    ];
                    let res_changed = segmented_pill_bar(
                        ui,
                        "stream_res_bar",
                        &mut self.res_choice,
                        &res_items,
                        &mut self.res_slide_spring,
                        pill_w,
                        38.0,
                        theme,
                    );

                    ui.add_space(12.0);
                    ui.label(
                        egui::RichText::new("Taxa de Quadros (FPS)")
                            .size(12.5)
                            .strong()
                            .color(theme.text_secondary),
                    );
                    ui.add_space(4.0);
                    let fps_items = [
                        (StreamFpsChoice::Fps15, "15"),
                        (StreamFpsChoice::Fps30, "30"),
                        (StreamFpsChoice::Fps60, "60"),
                        (StreamFpsChoice::Native, "Nativo"),
                    ];
                    let fps_changed = segmented_pill_bar(
                        ui,
                        "stream_fps_bar",
                        &mut self.fps_choice,
                        &fps_items,
                        &mut self.fps_slide_spring,
                        pill_w,
                        38.0,
                        theme,
                    );

                    if res_changed || fps_changed {
                        self.apply_live_profile_and_target_if_hosting(false);
                    }

                    ui.add_space(12.0);
                    let (native_w, native_h, native_hz) = self.selected_monitor_dims_and_hz();
                    let (out_w, out_h) = self.res_choice.preset().resolve(native_w, native_h);
                    let out_fps = self.fps_choice.resolve_fps(native_hz);
                    let (nom_kbps, _) = compute_auto_bitrate_kbps(
                        self.res_choice.preset(),
                        out_fps,
                        native_w,
                        native_h,
                    );
                    let fps_suffix = if self.fps_choice == StreamFpsChoice::Native {
                        format!("{out_fps} FPS (Nativo)")
                    } else {
                        format!("{out_fps} FPS")
                    };

                    egui::Frame::NONE
                        .fill(theme.well)
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(egui::Margin::symmetric(12, 9))
                        .stroke(Stroke::new(1.0_f32, theme.border))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(format!(
                                    "{out_w}×{out_h}  •  {fps_suffix}  •  ABR automático (até {:.1} Mbps)",
                                    nom_kbps as f32 / 1000.0
                                ))
                                .size(12.0)
                                .color(theme.text_primary),
                            );
                        });
                });

                cols[1].add_space(12.0);

                glass_card(&mut cols[1], theme, false, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "Telemetria & Espectadores ({})",
                                self.host_peers.len()
                            ))
                            .size(16.0)
                            .strong()
                            .color(theme.text_primary),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !self.host_stats.quality_tier.is_empty()
                                && self.host_session.is_some()
                            {
                                status_pill(
                                    ui,
                                    &self.host_stats.quality_tier,
                                    false,
                                    None,
                                    theme,
                                );
                            }
                            if self.host_session.is_some()
                                && self.host_stats.target_bitrate_kbps > 0
                            {
                                let abr_text = format!(
                                    "ABR {:.1} Mbps",
                                    self.host_stats.target_bitrate_kbps as f32 / 1000.0
                                );
                                status_pill(
                                    ui,
                                    &abr_text,
                                    self.host_stats.abr_congested,
                                    None,
                                    theme,
                                );
                            }
                        });
                    });

                    ui.add_space(6.0);
                    if self.host_peers.is_empty() {
                        ui.label(
                            egui::RichText::new("Nenhum amigo assistindo no momento.")
                                .size(12.5)
                                .color(theme.text_muted),
                        );
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            for (name, vip) in &self.host_peers {
                                status_pill(
                                    ui,
                                    &format!("{name} • {vip}"),
                                    true,
                                    Some(time),
                                    theme,
                                );
                            }
                        });
                    }

                    ui.add_space(8.0);
                    let is_hosting = self.host_session.is_some();
                    ui.columns(2, |spark_cols| {
                        paint_sparkline(
                            &mut spark_cols[0],
                            &self.fps_history,
                            theme,
                            72.0,
                            "Taxa de Quadros",
                            &format!("{:.1} FPS", self.host_stats.fps),
                            is_hosting,
                        );
                        paint_sparkline(
                            &mut spark_cols[1],
                            &self.bitrate_history,
                            theme,
                            72.0,
                            "Taxa de Bits",
                            &format!("{:.2} Mbps", self.host_stats.bitrate_kbps / 1000.0),
                            is_hosting,
                        );
                    });
                });
            });
        });

        if self.show_invite_modal {
            self.render_invite_friends_modal(ctx, theme);
        }
    }

    fn render_invite_friends_modal(&mut self, ctx: &egui::Context, theme: &Theme) {
        let friends: Vec<(String, String, String)> = self
            .vault
            .as_ref()
            .map(|v| {
                v.friends
                    .iter()
                    .map(|f| {
                        (
                            f.public_key_hex.clone(),
                            f.nickname.clone(),
                            f.virtual_ip.clone(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut open = self.show_invite_modal;
        let mut go_to_friends = false;
        let mut copy_invite = false;
        let mut allow_changed = false;

        egui::Window::new("Convidar Amigos")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(420.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(
                egui::Frame::NONE
                    .fill(theme.surface_elevated)
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(egui::Margin::same(16))
                    .stroke(Stroke::new(1.0_f32, theme.border_strong)),
            )
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(
                        "Escolha quais amigos têm autorização criptográfica (Ed25519) para assistir sua transmissão:",
                    )
                    .size(12.5)
                    .color(theme.text_secondary),
                );
                ui.add_space(10.0);

                if friends.is_empty() {
                    ui.label(
                        egui::RichText::new("Você ainda não adicionou amigos na sua lista.")
                            .size(13.0)
                            .color(theme.text_muted),
                    );
                    ui.add_space(8.0);
                    if ui.button("Ir para aba Amigos").clicked() {
                        go_to_friends = true;
                    }
                } else {
                    egui::ScrollArea::vertical()
                        .max_height(240.0)
                        .show(ui, |ui| {
                            for (pk, nick, vip) in &friends {
                                let is_invited = self.invited_friend_keys.contains(pk);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new(nick)
                                            .size(13.5)
                                            .strong()
                                            .color(theme.text_primary),
                                    );
                                    ui.label(
                                        egui::RichText::new(vip)
                                            .size(11.5)
                                            .color(theme.text_muted),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let label = if is_invited {
                                                "Convidado"
                                            } else {
                                                "Convidar"
                                            };
                                            if ui.selectable_label(is_invited, label).clicked() {
                                                if is_invited {
                                                    self.invited_friend_keys.remove(pk);
                                                } else {
                                                    self.invited_friend_keys.insert(pk.clone());
                                                }
                                                allow_changed = true;
                                            }
                                        },
                                    );
                                });
                                ui.add_space(4.0);
                            }
                        });
                }

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if !friends.is_empty() && ui.button("Convidar Todos").clicked() {
                        for (pk, _, _) in &friends {
                            self.invited_friend_keys.insert(pk.clone());
                        }
                        allow_changed = true;
                    }
                    if !self.host_invite_bundle.is_empty() && ui.button("Copiar Convite").clicked() {
                        copy_invite = true;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Fechar").clicked() {
                            self.show_invite_modal = false;
                        }
                    });
                });
            });

        if !open {
            self.show_invite_modal = false;
        }
        if allow_changed {
            self.save_vault();
            self.apply_live_allowlist_if_hosting();
        }
        if copy_invite {
            ctx.copy_text(self.host_invite_bundle.clone());
            self.toast.show(
                "Convite criptografado copiado!",
                ToastKind::Success,
                2.2,
            );
        }
        if go_to_friends {
            self.show_invite_modal = false;
            self.switch_tab(AppTab::Friends, ctx);
        }
    }

    fn render_join_stream_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, time: f64, theme: &Theme) {
        let lan_entries: Vec<(String, String, String)> = self
            .lan_rooms
            .try_read()
            .map(|guard| {
                guard
                    .values()
                    .map(|b| (b.ticket.clone(), b.host_name.clone(), b.virtual_ip.clone()))
                    .collect()
            })
            .unwrap_or_default();

        let avail = ui.available_size();
        let card_w = avail.x.clamp(360.0, 660.0);
        let est_h = if lan_entries.is_empty() { 250.0 } else { 320.0 };
        let top_pad = ((avail.y - est_h) * 0.42).max(16.0);
        let side_pad = ((avail.x - card_w) * 0.5).max(0.0);

        ui.add_space(top_pad);
        ui.horizontal(|ui| {
            ui.add_space(side_pad);
            ui.allocate_ui_with_layout(
                Vec2::new(card_w, (avail.y - top_pad).max(220.0)),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    let mut connect_input: Option<String> = None;
                    glass_card(ui, theme, false, |ui| {
                        ui.horizontal(|ui| {
                            let (logo_rect, _) =
                                ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                            paint_brand_logo(
                                ui.painter(),
                                logo_rect.center(),
                                15.0,
                                time,
                                false,
                                theme,
                            );
                            ui.vertical(|ui| {
                                ui.label(
                                    egui::RichText::new("Assistir Amigo")
                                        .size(18.0)
                                        .strong()
                                        .color(theme.text_primary),
                                );
                                ui.label(
                                    egui::RichText::new(
                                        "Cada amigo assistido abre em uma aba dedicada no topo.",
                                    )
                                    .size(12.0)
                                    .color(theme.text_muted),
                                );
                            });
                        });

                        ui.add_space(12.0);
                        ui.label(
                            egui::RichText::new("Convite recebido (sxc-invite://)")
                                .size(12.0)
                                .color(theme.text_secondary),
                        );
                        let resp = ui.add_sized(
                            [ui.available_width(), 34.0],
                            egui::TextEdit::singleline(&mut self.viewer_invite_input)
                                .font(egui::TextStyle::Monospace)
                                .hint_text("sxc-invite://...")
                                .margin(egui::Margin::symmetric(10, 8)),
                        );
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            connect_input = Some(self.viewer_invite_input.clone());
                        }

                        ui.add_space(12.0);
                        if hero_action_button(
                            ui,
                            "viewer_connect",
                            "Entrar e Assistir",
                            false,
                            time,
                            &mut self.viewer_cta_spring,
                            theme,
                        ) {
                            connect_input = Some(self.viewer_invite_input.clone());
                        }

                        if !lan_entries.is_empty() {
                            ui.add_space(12.0);
                            ui.label(
                                egui::RichText::new("Transmissões na LAN:")
                                    .size(12.0)
                                    .color(theme.text_primary),
                            );
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                for (ticket, host_name, vip) in &lan_entries {
                                    if ui
                                        .button(format!("{host_name} ({vip})"))
                                        .clicked()
                                    {
                                        connect_input = Some(ticket.clone());
                                    }
                                }
                            });
                        }

                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new(&self.viewer_join_status)
                                .size(12.0)
                                .color(theme.text_muted),
                        );
                    });

                    if let Some(raw) = connect_input {
                        self.connect_new_viewer_tab(&raw, ctx);
                    }
                },
            );
        });
    }

    fn floating_pill_frame(theme: &Theme, alpha: f32) -> egui::Frame {
        let a = (228.0 * alpha) as u8;
        let bg = Color32::from_rgba_unmultiplied(theme.surface.r(), theme.surface.g(), theme.surface.b(), a);
        let border = Color32::from_rgba_unmultiplied(
            theme.border_strong.r(),
            theme.border_strong.g(),
            theme.border_strong.b(),
            a,
        );
        egui::Frame::NONE
            .fill(bg)
            .corner_radius(CornerRadius::same(16))
            .inner_margin(egui::Margin::symmetric(10, 5))
            .stroke(Stroke::new(1.0_f32, border))
    }

    fn render_watch_stream_tab(
        &mut self,
        tab_id: u64,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        time: f64,
        theme: &Theme,
    ) {
        let editing_vol = self
            .viewer_tabs
            .iter()
            .find(|t| t.id == tab_id)
            .is_some_and(|t| t.editing_volume);
        if ctx.input(|i| i.key_pressed(egui::Key::F11)) {
            let next = !self.viewer_fullscreen;
            self.set_viewer_fullscreen(ctx, next);
        } else if self.viewer_fullscreen && !editing_vol && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.set_viewer_fullscreen(ctx, false);
        }

        let Some(idx) = self.viewer_tabs.iter().position(|t| t.id == tab_id) else {
            self.switch_tab(AppTab::JoinStream, ctx);
            return;
        };

        let is_fs = self.viewer_fullscreen;
        let avail = ui.available_size();
        let canvas_size = Vec2::new(avail.x.max(200.0), avail.y.max(200.0));
        let (canvas_rect, canvas_resp) = ui.allocate_exact_size(canvas_size, Sense::click());

        let pointer_pos = ctx.input(|i| i.pointer.hover_pos());
        let over_hud = pointer_pos.is_some_and(|p| self.viewer_hud_rects.iter().any(|r| r.contains(p)));
        if canvas_resp.double_clicked() && !over_hud {
            self.set_viewer_fullscreen(ctx, !is_fs);
        }

        let painter = ui.painter_at(canvas_rect);
        let theater_bg = if is_fs {
            Color32::BLACK
        } else {
            Color32::from_rgb(5, 5, 5)
        };
        if is_fs {
            painter.rect_filled(canvas_rect, CornerRadius::ZERO, theater_bg);
        } else {
            painter.rect_filled(canvas_rect, CornerRadius::same(14), theater_bg);
            painter.rect_stroke(
                canvas_rect,
                CornerRadius::same(14),
                Stroke::new(1.0_f32, theme.border),
                egui::StrokeKind::Inside,
            );
        }

        let (gl_failed, nv12_dims) = self
            .nv12_renderer
            .lock()
            .map(|r| (r.is_failed(), r.frame_dims(tab_id)))
            .unwrap_or((true, None));
        let has_tex = (!gl_failed && nv12_dims.is_some())
            || self.viewer_tabs[idx].video_texture.is_some();

        if !gl_failed {
            if let Some((vw, vh)) = nv12_dims {
                let img_rect = fit_video_rect(canvas_rect, vw, vh);
                let renderer_arc = Arc::clone(&self.nv12_renderer);
                painter.add(egui::PaintCallback {
                    rect: img_rect,
                    callback: Arc::new(eframe::egui_glow::CallbackFn::new(
                        move |_info, glow_painter| {
                            if let Ok(mut r) = renderer_arc.lock() {
                                r.paint_tab(glow_painter.gl(), tab_id);
                            }
                        },
                    )),
                });
            } else {
                paint_viewer_idle_hero(ui, canvas_rect, time, &self.viewer_tabs[idx].status, theme);
            }
        } else if let Some(tex) = &self.viewer_tabs[idx].video_texture {
            let tex_size = tex.size_vec2();
            let scale = (canvas_rect.width() / tex_size.x)
                .min(canvas_rect.height() / tex_size.y)
                .max(0.1);
            let draw_size = tex_size * scale;
            let img_rect = egui::Rect::from_center_size(canvas_rect.center(), draw_size);
            painter.image(
                tex.id(),
                img_rect,
                egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            paint_viewer_idle_hero(ui, canvas_rect, time, &self.viewer_tabs[idx].status, theme);
        }

        // Top-right floating watcher avatars
        paint_watchers_overlay(
            ui,
            canvas_rect,
            &self.viewer_tabs[idx].roster,
            &mut self.avatar_cache,
            ctx,
            theme,
        );

        let pointer_moved =
            ctx.input(|i| i.pointer.delta().length_sq() > 0.5 || i.pointer.any_click());
        if pointer_moved {
            self.fullscreen_last_pointer_move = Some(std::time::Instant::now());
        }
        let near_edge = pointer_pos.is_some_and(|p| {
            canvas_rect.contains(p)
                && (p.y >= canvas_rect.bottom() - 90.0 || p.y <= canvas_rect.top() + 70.0)
        });
        let recently_moved = self
            .fullscreen_last_pointer_move
            .is_some_and(|t| t.elapsed() < Duration::from_millis(2_500));
        let hud_visible =
            near_edge || recently_moved || over_hud || !has_tex || self.viewer_tabs[idx].editing_volume;
        self.viewer_hud_spring
            .set_target(if hud_visible { 1.0 } else { 0.0 });

        let hud_alpha = self.viewer_hud_spring.value.clamp(0.0, 1.0);
        self.viewer_hud_rects.clear();
        if hud_alpha <= 0.04 {
            return;
        }

        let mut req_kf = false;
        let mut toggle_fs = false;
        let mut toggle_mute = false;
        let mut cycle_quality = false;

        // 1) Compact Floating Bottom-Left Pills: Clean Speaker Mute + Slider (+ editable %) + Telemetry + Quality
        let bot_left_resp = egui::Area::new(egui::Id::new(("vw_bot_left", tab_id)))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(
                canvas_rect.left() + 14.0,
                canvas_rect.bottom() - 14.0,
            ))
            .pivot(egui::Align2::LEFT_BOTTOM)
            .show(ctx, |ui| {
                ui.multiply_opacity(hud_alpha);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;

                    // Floating Audio Control Pill: vector speaker button + volume slider + % on interaction
                    Self::floating_pill_frame(theme, hud_alpha).show(ui, |ui| {
                        let vt = &mut self.viewer_tabs[idx];
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (sp_rect, sp_resp) =
                                ui.allocate_exact_size(Vec2::new(24.0, 20.0), Sense::click());
                            if sp_resp.hovered() {
                                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            let icon_col = if sp_resp.hovered() {
                                theme.text_primary
                            } else {
                                theme.text_secondary
                            };
                            paint_speaker_icon(
                                ui.painter(),
                                sp_rect.center(),
                                vt.muted,
                                icon_col,
                            );
                            if sp_resp
                                .on_hover_text(if vt.muted {
                                    "Ativar som"
                                } else {
                                    "Silenciar"
                                })
                                .clicked()
                            {
                                toggle_mute = true;
                            }

                            let slider_resp = ui.add_sized(
                                [82.0, 16.0],
                                egui::Slider::new(&mut vt.volume, 0.0..=2.0).show_value(false),
                            );
                            if slider_resp.changed() {
                                vt.editing_volume = false;
                                if vt.volume > 0.001 && vt.muted {
                                    vt.muted = false;
                                    if let Some(s) = &vt.session {
                                        s.set_audio_muted(false);
                                    }
                                }
                                if let Some(s) = &vt.session {
                                    s.set_audio_volume(vt.volume);
                                }
                            }

                            let vol_edit_id = egui::Id::new(("vw_vol_edit", tab_id));
                            if vt.editing_volume {
                                let edit_resp = ui.add(
                                    egui::TextEdit::singleline(&mut vt.volume_input)
                                        .id(vol_edit_id)
                                        .desired_width(34.0)
                                        .horizontal_align(egui::Align::Center)
                                        .margin(egui::Margin::symmetric(4, 2)),
                                );
                                vt.volume_input.retain(|c| c.is_ascii_digit());
                                vt.volume_input.truncate(3);
                                ui.label(
                                    egui::RichText::new("%")
                                        .size(11.5)
                                        .strong()
                                        .color(theme.text_secondary),
                                );

                                let pressed_enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                                let pressed_esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                                if pressed_esc {
                                    vt.editing_volume = false;
                                } else if pressed_enter || edit_resp.lost_focus() {
                                    if let Some(pct) = parse_volume_percent_input(&vt.volume_input) {
                                        vt.volume = (pct as f32) / 100.0;
                                        vt.muted = pct == 0;
                                        if let Some(s) = &vt.session {
                                            s.set_audio_volume(vt.volume);
                                            s.set_audio_muted(vt.muted);
                                        }
                                    }
                                    vt.editing_volume = false;
                                }
                            } else {
                                let pct_text = if vt.muted {
                                    "Mudo".to_string()
                                } else {
                                    format!("{}%", (vt.volume * 100.0).round() as u32)
                                };
                                let pct_resp = ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(pct_text)
                                            .size(11.5)
                                            .strong()
                                            .color(theme.text_primary),
                                    )
                                    .sense(Sense::click()),
                                );
                                if pct_resp.hovered() {
                                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if pct_resp
                                    .on_hover_text("Clique para digitar uma % de volume (0% a 200%)")
                                    .clicked()
                                {
                                    vt.editing_volume = true;
                                    vt.volume_input = if vt.muted {
                                        "0".to_string()
                                    } else {
                                        format!("{}", (vt.volume * 100.0).round() as u32)
                                    };
                                    ctx.memory_mut(|m| m.request_focus(vol_edit_id));
                                }
                            }
                        });
                    });

                    // Floating Compact Telemetry Pill
                    Self::floating_pill_frame(theme, hud_alpha).show(ui, |ui| {
                        let st = &self.viewer_tabs[idx].stats;
                        let path_tag = match st.transport_kind.as_str() {
                            "LAN Direto" => "LAN",
                            "P2P Direto" => "P2P",
                            "Relay Criptografado" => "Relay",
                            _ => "",
                        };
                        let text = if path_tag.is_empty() {
                            format!(
                                "{:.0} FPS • {:.1} Mbps • {:.0} ms",
                                st.fps,
                                st.bitrate_kbps / 1000.0,
                                st.rtt_ms
                            )
                        } else {
                            format!(
                                "{:.0} FPS • {:.1} Mbps • {:.0} ms • {path_tag}",
                                st.fps,
                                st.bitrate_kbps / 1000.0,
                                st.rtt_ms
                            )
                        };
                        ui.label(
                            egui::RichText::new(text)
                                .size(11.5)
                                .color(theme.text_secondary),
                        )
                        .on_hover_text(&st.transport_kind);
                    });

                    // Floating Per-Viewer Quality Selector Pill (Auto / Alta / Eco 720p)
                    Self::floating_pill_frame(theme, hud_alpha).show(ui, |ui| {
                        let vt = &self.viewer_tabs[idx];
                        let pref_text = match vt.quality_pref {
                            ViewerQualityPreference::Auto => {
                                let tier = if vt.stats.quality_tier.is_empty() {
                                    "Alta"
                                } else {
                                    &vt.stats.quality_tier
                                };
                                format!("Qualidade: Auto ({tier})")
                            }
                            ViewerQualityPreference::High => "Qualidade: Alta".to_string(),
                            ViewerQualityPreference::Low => "Qualidade: Eco 720p".to_string(),
                        };
                        if ui
                            .button(egui::RichText::new(pref_text).size(11.5))
                            .on_hover_text(
                                "Clique para alternar: Auto (ajusta pela sua internet) / Alta / Eco 720p",
                            )
                            .clicked()
                        {
                            cycle_quality = true;
                        }
                    });
                });
            });
        self.viewer_hud_rects.push(bot_left_resp.response.rect);

        // 3) Compact Floating Bottom-Right Buttons: Keyframe + Fullscreen (detached, NO full-width bar)
        let bot_right_resp = egui::Area::new(egui::Id::new(("vw_bot_right", tab_id)))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(
                canvas_rect.right() - 14.0,
                canvas_rect.bottom() - 14.0,
            ))
            .pivot(egui::Align2::RIGHT_BOTTOM)
            .show(ctx, |ui| {
                ui.multiply_opacity(hud_alpha);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    Self::floating_pill_frame(theme, hud_alpha).show(ui, |ui| {
                        if ui
                            .button(egui::RichText::new("Keyframe").size(11.5))
                            .clicked()
                        {
                            req_kf = true;
                        }
                    });
                    Self::floating_pill_frame(theme, hud_alpha).show(ui, |ui| {
                        let fs_label = if is_fs {
                            "Sair (Esc)"
                        } else {
                            "Tela Cheia"
                        };
                        if ui.button(egui::RichText::new(fs_label).size(11.5)).clicked() {
                            toggle_fs = true;
                        }
                    });
                });
            });
        self.viewer_hud_rects.push(bot_right_resp.response.rect);

        if toggle_mute {
            let vt = &mut self.viewer_tabs[idx];
            vt.muted = !vt.muted;
            if let Some(s) = &vt.session {
                s.set_audio_muted(vt.muted);
            }
        }
        if cycle_quality {
            let vt = &mut self.viewer_tabs[idx];
            vt.quality_pref = match vt.quality_pref {
                ViewerQualityPreference::Auto => ViewerQualityPreference::High,
                ViewerQualityPreference::High => ViewerQualityPreference::Low,
                ViewerQualityPreference::Low => ViewerQualityPreference::Auto,
            };
            if let Some(s) = &vt.session {
                s.set_quality_preference(vt.quality_pref);
            }
        }
        if req_kf {
            if let Some(s) = &self.viewer_tabs[idx].session {
                s.request_keyframe();
                self.toast.show("Keyframe solicitado", ToastKind::Info, 1.5);
            }
        }
        if toggle_fs {
            self.set_viewer_fullscreen(ctx, !is_fs);
        }
    }

    fn render_network_hardware_tab(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        time: f64,
        theme: &Theme,
    ) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Hardware Gráfico & Codecs")
                        .size(18.0)
                        .strong()
                        .color(theme.text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Re-detectar Hardware").clicked() {
                        self.hw_report = detect_hardware();
                        self.toast.show(
                            "Hardware e codecs re-escaneados!",
                            ToastKind::Success,
                            2.0,
                        );
                    }
                });
            });
            ui.add_space(8.0);

            ui.columns(2, |cols| {
                glass_card(&mut cols[0], theme, false, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.set_min_height(88.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Bandeja do Sistema")
                                .size(15.5)
                                .strong()
                                .color(theme.text_primary),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let status_text = if self.account.minimize_to_tray {
                                "ATIVA"
                            } else {
                                "DESATIVADA"
                            };
                            status_pill(
                                ui,
                                status_text,
                                self.account.minimize_to_tray,
                                None,
                                theme,
                            );
                        });
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let toggled = ios_toggle(
                            ui,
                            &mut self.account.minimize_to_tray,
                            &mut self.tray_toggle_spring,
                            theme,
                        );
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(
                                egui::RichText::new("Minimizar para a bandeja ao fechar (X)")
                                    .strong()
                                    .color(theme.text_primary),
                            );
                            ui.label(
                                egui::RichText::new(
                                    "Mantém transmissões e áudio ativos em segundo plano.",
                                )
                                .size(11.5)
                                .color(theme.text_secondary),
                            );
                        });
                        if toggled {
                            self.account_draft.minimize_to_tray = self.account.minimize_to_tray;
                            let _ = self.account.save(&UserAccount::default_path());
                            self.tray.set_enabled(self.account.minimize_to_tray);
                            let msg = if self.account.minimize_to_tray {
                                "Bandeja do sistema ativada"
                            } else {
                                "Bandeja do sistema desativada"
                            };
                            self.toast.show(msg, ToastKind::Info, 2.0);
                        }
                    });
                });

                glass_card(&mut cols[1], theme, false, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.set_min_height(88.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Rede Virtual P2P (VIP)")
                                .size(15.5)
                                .strong()
                                .color(theme.text_primary),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let vip_badge = format!("VIP {}", self.host_virtual_ip);
                            status_pill(ui, &vip_badge, self.is_live(), None, theme);
                        });
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(
                                egui::RichText::new(
                                    "IP virtual derivado da sua chave Ed25519.",
                                )
                                .strong()
                                .color(theme.text_primary),
                            );
                            ui.label(
                                egui::RichText::new(
                                    "Identificador da rede P2P — não expõe seu IP real de internet.",
                                )
                                .size(11.5)
                                .color(theme.text_secondary),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Copiar VIP").clicked() {
                                ui.ctx().copy_text(self.host_virtual_ip.clone());
                                self.toast
                                    .show("IP virtual (VIP) copiado!", ToastKind::Success, 2.0);
                            }
                        });
                    });
                });
            });

            ui.add_space(10.0);
            let mut trigger_recheck = false;
            let mut start_update_tag: Option<String> = None;
            let available_update = self.available_update.clone();
            let is_checking_update = self.update_check_rx.is_some();
            if is_checking_update || available_update.is_some() {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            glass_card(ui, theme, available_update.is_some(), |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Versão & Atualizações")
                            .size(15.5)
                            .strong()
                            .color(theme.text_primary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if is_checking_update {
                            status_pill_colored(
                                ui,
                                "VERIFICANDO",
                                false,
                                Some(time),
                                CONNECTING_YELLOW,
                                theme,
                            );
                        } else if let Some(upd) = &available_update {
                            status_pill_colored(
                                ui,
                                &format!("NOVA v{}", upd.version),
                                true,
                                Some(time),
                                LIVE_GREEN,
                                theme,
                            );
                        } else {
                            status_pill(ui, "ATUALIZADO", false, None, theme);
                        }
                    });
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.label(
                            egui::RichText::new(format!(
                                "Versão instalada: v{CURRENT_VERSION}"
                            ))
                            .strong()
                            .color(theme.text_primary),
                        );
                        let subtitle = if is_checking_update {
                            "Consultando a última release publicada no GitHub...".to_string()
                        } else if let Some(upd) = &available_update {
                            format!(
                                "Nova versão v{} disponível para download e compilação via Updater.",
                                upd.version
                            )
                        } else {
                            "Você já está utilizando a versão mais recente publicada.".to_string()
                        };
                        ui.label(
                            egui::RichText::new(subtitle)
                                .size(11.5)
                                .color(theme.text_secondary),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !is_checking_update {
                            if let Some(upd) = &available_update {
                                let upd_btn = egui::Button::new(
                                    egui::RichText::new("Atualizar agora")
                                        .size(12.0)
                                        .strong()
                                        .color(theme.accent_fg),
                                )
                                .fill(theme.accent)
                                .corner_radius(CornerRadius::same(10));
                                let upd_resp = ui.add_sized([132.0, 28.0], upd_btn);
                                if upd_resp.hovered() {
                                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if upd_resp.clicked() {
                                    start_update_tag = Some(upd.tag.clone());
                                }
                                ui.add_space(6.0);
                            }
                        }
                        let check_btn = ui.add_enabled(
                            !is_checking_update,
                            egui::Button::new("Verificar atualizações"),
                        );
                        if check_btn.hovered() && !is_checking_update {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        }
                        if check_btn.clicked() {
                            trigger_recheck = true;
                        }
                    });
                });
            });
            if trigger_recheck {
                self.manual_update_check_pending = true;
                self.update_check_rx = Some(spawn_update_check(ctx.clone()));
            } else if let Some(tag) = start_update_tag {
                self.start_app_update(ctx, &tag);
            }

            ui.add_space(10.0);
            ui.columns(2, |cols| {
                glass_card(&mut cols[0], theme, false, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        egui::RichText::new("GPUs Detectadas")
                            .size(15.5)
                            .strong()
                            .color(theme.text_primary),
                    );
                    ui.add_space(6.0);
                    for gpu in &self.hw_report.gpus {
                        let is_dedicated =
                            matches!(gpu.vendor, GpuVendor::Nvidia | GpuVendor::Amd | GpuVendor::Intel);
                        ui.horizontal(|ui| {
                            status_pill(ui, gpu.vendor.label(), is_dedicated, None, theme);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.label(
                                    egui::RichText::new(&gpu.name)
                                        .strong()
                                        .color(theme.text_primary),
                                );
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Adaptador #{} • VRAM: {} MB • ID 0x{:04X}",
                                        gpu.adapter_index, gpu.vram_mb, gpu.vendor_id
                                    ))
                                    .size(11.5)
                                    .color(theme.text_secondary),
                                );
                            });
                        });
                        ui.add_space(4.0);
                    }
                });

                cols[0].add_space(10.0);
                glass_card(&mut cols[0], theme, false, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        egui::RichText::new("SDKs Nativos (NVENC / AMD AMF)")
                            .size(15.5)
                            .strong()
                            .color(theme.text_primary),
                    );
                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        let nv_ok = self.hw_report.native_sdks.nvenc_dll_present;
                        status_pill(
                            ui,
                            if nv_ok { "NVENC ATIVO" } else { "AUSENTE" },
                            nv_ok,
                            None,
                            theme,
                        );
                        let ver = self
                            .hw_report
                            .native_sdks
                            .nvenc_api_version
                            .as_deref()
                            .map(|v| format!("nvEncodeAPI64.dll • API v{v}"))
                            .unwrap_or_else(|| "nvEncodeAPI64.dll não encontrada".to_string());
                        ui.label(egui::RichText::new(ver).color(theme.text_secondary));
                    });

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let amd_ok = self.hw_report.native_sdks.amf_dll_present;
                        status_pill(
                            ui,
                            if amd_ok { "AMD AMF ATIVO" } else { "AUSENTE" },
                            amd_ok,
                            None,
                            theme,
                        );
                        let ver = self
                            .hw_report
                            .native_sdks
                            .amf_runtime_version
                            .as_deref()
                            .map(|v| format!("amfrt64.dll • Runtime v{v}"))
                            .unwrap_or_else(|| "amfrt64.dll não encontrada".to_string());
                        ui.label(egui::RichText::new(ver).color(theme.text_secondary));
                    });
                });

                glass_card(&mut cols[1], theme, false, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(
                        egui::RichText::new("Encoders Media Foundation Disponíveis")
                            .size(15.5)
                            .strong()
                            .color(theme.text_primary),
                    );
                    ui.add_space(6.0);

                    for enc in &self.hw_report.encoders {
                        let is_rec = self
                            .hw_report
                            .recommended
                            .as_ref()
                            .map(|r| r.friendly_name == enc.friendly_name && r.codec == enc.codec)
                            .unwrap_or(false);

                        ui.horizontal_wrapped(|ui| {
                            status_pill(ui, enc.backend.label(), enc.is_hardware, None, theme);
                            status_pill(ui, enc.codec.label(), false, None, theme);
                            ui.label(
                                egui::RichText::new(&enc.friendly_name)
                                    .color(theme.text_primary),
                            );
                            ui.label(
                                egui::RichText::new(if enc.is_hardware {
                                    "Hardware"
                                } else {
                                    "Software"
                                })
                                .size(11.5)
                                .color(theme.text_secondary),
                            );
                            if is_rec {
                                status_pill(ui, "RECOMENDADO", true, None, theme);
                            }
                        });
                        ui.add_space(4.0);
                    }
                });
            });
        });
    }

    fn render_profile_popover(&mut self, ctx: &egui::Context, time: f64, theme: &Theme) {
        let screen = ctx.screen_rect();
        let pop_w = 316.0_f32;
        let anchor_x = self
            .profile_avatar_rect
            .map(|r| (r.right() - pop_w).clamp(screen.left() + 12.0, screen.right() - pop_w - 12.0))
            .unwrap_or_else(|| (screen.right() - pop_w - 14.0).max(12.0));
        let anchor_y = self
            .profile_avatar_rect
            .map(|r| r.bottom() + 8.0)
            .unwrap_or(54.0);

        let p = self.profile_popover_spring.value.clamp(0.0, 1.0);
        let slide_x = (1.0 - p) * 8.0;
        let slide_y = (1.0 - p) * -10.0;

        let mut file_dialog_opened = false;
        let mut close_popover = false;

        let frame = egui::Frame::NONE
            .fill(theme.surface_elevated)
            .stroke(Stroke::new(1.0_f32, theme.border_strong))
            .corner_radius(CornerRadius::same(16))
            .inner_margin(egui::Margin::same(16))
            .shadow(egui::epaint::Shadow {
                offset: [0, 10],
                blur: 28,
                spread: 0,
                color: if theme.is_light {
                    Color32::from_black_alpha(48)
                } else {
                    Color32::from_black_alpha(165)
                },
            });

        let area_resp = egui::Area::new(egui::Id::new("profile_popover_balloon"))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(anchor_x + slide_x, anchor_y + slide_y))
            .show(ctx, |ui| {
                ui.multiply_opacity(p);
                if !self.show_profile_popover {
                    ui.disable();
                }
                ui.set_width(pop_w);
                frame.show(ui, |ui| {
                    ui.set_width(pop_w - 32.0);
                    ui.horizontal(|ui| {
                        let (av_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(52.0), Sense::hover());
                        let tex = self
                            .account_draft
                            .avatar_png
                            .as_deref()
                            .and_then(|png| self.avatar_cache.get_or_load(ctx, png));
                        let initials = initials_for_name(&self.account_draft.nickname);
                        paint_avatar_circle(ui.painter(), av_rect, tex, &initials, theme);

                        ui.add_space(10.0);
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new(&self.account_draft.nickname)
                                    .size(15.5)
                                    .strong()
                                    .color(theme.text_primary),
                            );
                            if let Some(vault) = &self.vault {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{}  •  VIP {}",
                                        vault.username, vault.virtual_ip
                                    ))
                                    .size(11.5)
                                    .color(theme.text_muted),
                                );
                            }
                        });
                    });

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if ui.button("Escolher Foto...").clicked() {
                            file_dialog_opened = true;
                            if let Some(path) = pick_image_file_dialog() {
                                match load_and_encode_avatar_png(&path) {
                                    Ok(png) => {
                                        self.account_draft.avatar_png = Some(png);
                                        self.toast.show(
                                            "Prévia da foto carregada!",
                                            ToastKind::Info,
                                            2.0,
                                        );
                                    }
                                    Err(err) => {
                                        self.toast.show(
                                            format!("Erro na imagem: {err}"),
                                            ToastKind::Warning,
                                            3.0,
                                        );
                                    }
                                }
                            }
                        }
                        if self.account_draft.avatar_png.is_some()
                            && ui.button("Remover Foto").clicked()
                        {
                            self.account_draft.avatar_png = None;
                        }
                    });

                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(8.0);

                    ui.label(
                        egui::RichText::new("Apelido exibido na rede")
                            .size(12.0)
                            .color(theme.text_secondary),
                    );
                    ui.add_space(4.0);
                    ui.add_sized(
                        [ui.available_width(), 32.0],
                        egui::TextEdit::singleline(&mut self.account_draft.nickname)
                            .margin(egui::Margin::symmetric(10, 7)),
                    );

                    ui.add_space(10.0);
                    let mut dummy_spring = Spring::snappy(1.0);
                    if hero_action_button(
                        ui,
                        "save_account_popover",
                        "Salvar Perfil",
                        false,
                        time,
                        &mut dummy_spring,
                        theme,
                    ) {
                        self.account_draft.minimize_to_tray = self.account.minimize_to_tray;
                        self.account_draft.sanitize();
                        match self.account_draft.save(&UserAccount::default_path()) {
                            Ok(()) => {
                                self.account = self.account_draft.clone();
                                if let Some(v) = &mut self.vault {
                                    v.avatar_png = self.account.avatar_png.clone();
                                    let _ = v.save(&AccountVault::default_path());
                                }
                                self.toast.show(
                                    "Perfil salvo com sucesso!",
                                    ToastKind::Success,
                                    2.4,
                                );
                                close_popover = true;
                            }
                            Err(err) => {
                                self.toast.show(
                                    format!("Erro ao salvar: {err}"),
                                    ToastKind::Warning,
                                    3.0,
                                );
                            }
                        }
                    }

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(8.0);

                    let danger = if theme.is_light {
                        Color32::from_rgb(205, 52, 48)
                    } else {
                        Color32::from_rgb(242, 95, 92)
                    };
                    let logout_btn = egui::Button::new(
                        egui::RichText::new("Deslogar")
                            .size(13.0)
                            .strong()
                            .color(danger),
                    )
                    .fill(Color32::from_rgba_unmultiplied(
                        danger.r(),
                        danger.g(),
                        danger.b(),
                        20,
                    ))
                    .stroke(Stroke::new(
                        1.0_f32,
                        Color32::from_rgba_unmultiplied(
                            danger.r(),
                            danger.g(),
                            danger.b(),
                            70,
                        ),
                    ))
                    .corner_radius(CornerRadius::same(10));
                    let logout_resp = ui.add_sized([ui.available_width(), 34.0], logout_btn);
                    if logout_resp.hovered() {
                        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if logout_resp.clicked() {
                        self.shutdown_all_sessions();
                        self.host_session_token.clear();
                        self.viewer_tabs.clear();
                        if let Ok(mut r) = self.nv12_renderer.lock() {
                            r.clear_all_tabs();
                        }
                        clear_dpapi_secret(&default_session_path());
                        self.unlocked_secret_key = None;
                        self.show_profile_popover = false;
                        self.auth_is_register = false;
                        self.auth_password.clear();
                        self.auth_error.clear();
                        self.tray.update_status(self.current_tray_status());
                        self.toast.show("Você saiu da conta.", ToastKind::Info, 2.2);
                    }
                });
            });

        let pop_rect = area_resp.response.rect;
        self.profile_popover_rect = Some(pop_rect);

        if !self.show_profile_popover {
            return;
        }

        if close_popover {
            self.show_profile_popover = false;
            return;
        }

        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.show_profile_popover = false;
            return;
        }

        if !file_dialog_opened {
            let clicked_outside = ctx.input(|i| {
                if !i.pointer.primary_clicked() {
                    return false;
                }
                let Some(pos) = i.pointer.interact_pos() else {
                    return false;
                };
                let in_pop = pop_rect.contains(pos);
                let in_avatar = self
                    .profile_avatar_rect
                    .map(|r| r.contains(pos))
                    .unwrap_or(false);
                !in_pop && !in_avatar
            });
            if clicked_outside {
                self.show_profile_popover = false;
            }
        }
    }

    fn poll_update_check(&mut self) {
        let Some(rx) = self.update_check_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(result) => {
                let manual = self.manual_update_check_pending;
                self.manual_update_check_pending = false;
                if let Some(upd) = result {
                    if manual {
                        self.toast.show(
                            format!("Nova versão v{} disponível!", upd.version),
                            ToastKind::Success,
                            2.8,
                        );
                    }
                    self.available_update = Some(upd);
                    self.update_banner_dismissed = false;
                } else {
                    self.available_update = None;
                    if manual {
                        self.toast.show(
                            format!(
                                "Você já está na versão mais recente (v{CURRENT_VERSION})!"
                            ),
                            ToastKind::Info,
                            2.5,
                        );
                    }
                }
                self.update_check_rx = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.update_check_rx = None;
                self.manual_update_check_pending = false;
            }
        }
    }

    fn start_app_update(&mut self, ctx: &egui::Context, tag: &str) {
        match launch_updater_exe(tag) {
            Ok(()) => {
                self.tray.request_quit();
                self.finish_exit();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                std::process::exit(0);
            }
            Err(err) => {
                self.toast.show(
                    format!("Não foi possível abrir o Updater: {err}"),
                    ToastKind::Warning,
                    3.5,
                );
            }
        }
    }

    fn render_update_banner(&mut self, ctx: &egui::Context, time: f64, theme: &Theme) {
        let Some(upd) = self.available_update.clone() else {
            return;
        };
        let p = self.update_banner_spring.value.clamp(0.0, 1.0);
        if p <= 0.02 {
            return;
        }

        let mut start_update_tag: Option<String> = None;
        let mut dismiss_now = false;

        egui::TopBottomPanel::top("update_banner")
            .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(14, 2)))
            .show(ctx, |ui| {
                ui.multiply_opacity(p);
                let frame = egui::Frame::NONE
                    .fill(theme.surface_elevated)
                    .stroke(Stroke::new(1.0_f32, theme.border_strong))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(12, 7));

                frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let breath = ((time * 3.4).sin() * 0.5 + 0.5) as f32;
                        let (dot_r, _) =
                            ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                        ui.painter().circle_filled(
                            dot_r.center(),
                            3.5 + breath * 1.1,
                            LIVE_GREEN,
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "Nova atualização disponível: v{}  (atual: v{CURRENT_VERSION})",
                                upd.version
                            ))
                            .size(12.5)
                            .strong()
                            .color(theme.text_primary),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (x_rect, x_resp) =
                                ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
                            if x_resp.hovered() {
                                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                                ui.painter().circle_filled(
                                    x_rect.center(),
                                    11.0,
                                    theme.well,
                                );
                            }
                            let x_col = if x_resp.hovered() {
                                theme.text_primary
                            } else {
                                theme.text_secondary
                            };
                            let c = x_rect.center();
                            ui.painter().line_segment(
                                [Pos2::new(c.x - 4.0, c.y - 4.0), Pos2::new(c.x + 4.0, c.y + 4.0)],
                                Stroke::new(1.5_f32, x_col),
                            );
                            ui.painter().line_segment(
                                [Pos2::new(c.x + 4.0, c.y - 4.0), Pos2::new(c.x - 4.0, c.y + 4.0)],
                                Stroke::new(1.5_f32, x_col),
                            );
                            if x_resp
                                .on_hover_text("Dispensar atualização por agora")
                                .clicked()
                            {
                                dismiss_now = true;
                            }

                            ui.add_space(6.0);
                            let upd_btn = egui::Button::new(
                                egui::RichText::new("Atualizar agora")
                                    .size(12.0)
                                    .strong()
                                    .color(theme.accent_fg),
                            )
                            .fill(theme.accent)
                            .corner_radius(CornerRadius::same(10));
                            let upd_resp = ui.add_sized([122.0, 26.0], upd_btn);
                            if upd_resp.hovered() {
                                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if upd_resp.clicked() {
                                start_update_tag = Some(upd.tag.clone());
                            }
                        });
                    });
                });
            });

        if dismiss_now {
            self.update_banner_dismissed = true;
        } else if let Some(tag) = start_update_tag {
            self.start_app_update(ctx, &tag);
        }
    }

    fn current_tray_status(&self) -> TrayStatus {
        TrayStatus {
            is_hosting: self.host_session.is_some(),
            host_peers: self.host_peers.len(),
        }
    }
}

impl eframe::App for ShareXcreenApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.main_hwnd == 0 {
            if let Some(hwnd) = find_current_thread_main_hwnd() {
                self.main_hwnd = hwnd;
                self.tray.set_main_hwnd(hwnd);
            }
        }

        if self.tray.take_restore_requested() {
            self.window_hidden = false;
            bring_hwnd_to_front(self.main_hwnd);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }

        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if self.tray.is_quit_requested() {
            self.finish_exit();
            if !close_requested {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        } else if close_requested {
            if self.account.minimize_to_tray {
                if self.main_hwnd == 0 {
                    if let Some(hwnd) = find_current_thread_main_hwnd() {
                        self.main_hwnd = hwnd;
                        self.tray.set_main_hwnd(hwnd);
                    }
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.window_hidden = true;
                self.show_profile_popover = false;
                self.tray.update_status(self.current_tray_status());
                self.tray.set_enabled(true);
                self.tray.hide_main_window();
                self.tray.show_minimized_toast();
            } else {
                self.finish_exit();
            }
        }

        if self.last_tray_status_sync.elapsed() >= Duration::from_secs(1) {
            self.last_tray_status_sync = std::time::Instant::now();
            self.tray.update_status(self.current_tray_status());
        }

        let time = ctx.input(|i| i.time);
        let theme = self.step_motion(ctx);

        if self.unlocked_secret_key.is_none() {
            let screen = ctx.screen_rect();
            paint_backdrop(
                &ctx.layer_painter(egui::LayerId::background()),
                screen,
                &theme,
            );
            if !self.theme_spring.is_settled() || !self.intro_spring.is_settled() {
                ctx.request_repaint_after(Duration::from_millis(16));
            }
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(14, 12)))
                .show(ctx, |ui| {
                    self.render_auth_gate(ui, time, &theme);
                });
            paint_dynamic_toast(ctx, &self.toast, &theme);
            return;
        }

        self.poll_host_events();
        self.poll_viewer_events(ctx);
        self.poll_update_check();

        let in_fullscreen = self.viewer_fullscreen && matches!(self.tab, AppTab::WatchStream(_));
        let screen = ctx.screen_rect();
        if !in_fullscreen {
            paint_backdrop(
                &ctx.layer_painter(egui::LayerId::background()),
                screen,
                &theme,
            );
        }

        let animating = !self.theme_spring.is_settled()
            || !self.intro_spring.is_settled()
            || !self.tab_transition_spring.is_settled()
            || !self.source_slide_spring.is_settled()
            || !self.res_slide_spring.is_settled()
            || !self.fps_slide_spring.is_settled()
            || !self.mute_toggle_spring.is_settled()
            || !self.discord_toggle_spring.is_settled()
            || !self.tray_toggle_spring.is_settled()
            || !self.profile_popover_spring.is_settled()
            || !self.update_banner_spring.is_settled()
            || !self.host_cta_spring.is_settled()
            || !self.viewer_cta_spring.is_settled()
            || !self.viewer_hud_spring.is_settled();

        let has_reconnecting_tab = self
            .viewer_tabs
            .iter()
            .any(|t| t.auto_reconnect && !t.is_connected);

        if !self.window_hidden {
            if animating || in_fullscreen || matches!(self.tab, AppTab::WatchStream(_)) {
                ctx.request_repaint_after(Duration::from_millis(16));
            } else if self.is_live() || has_reconnecting_tab {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        } else if has_reconnecting_tab {
            ctx.request_repaint_after(Duration::from_millis(500));
        }

        if !in_fullscreen {
            egui::TopBottomPanel::top("top_bar")
                .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(14, 6)))
                .show(ctx, |ui| {
                    self.render_top_header(ui, ctx, time, &theme);
                });
            if (self.available_update.is_some() && !self.update_banner_dismissed)
                || self.update_banner_spring.value > 0.02
            {
                self.render_update_banner(ctx, time, &theme);
            }
        }

        let in_stream_theater = matches!(self.tab, AppTab::WatchStream(_));
        let central_frame = if in_fullscreen {
            egui::Frame::NONE
                .inner_margin(egui::Margin::ZERO)
                .fill(Color32::BLACK)
        } else if in_stream_theater {
            egui::Frame::NONE.inner_margin(egui::Margin::symmetric(12, 6))
        } else {
            egui::Frame::NONE.inner_margin(egui::Margin::symmetric(14, 6))
        };

        egui::CentralPanel::default()
            .frame(central_frame)
            .show(ctx, |ui| {
                if in_fullscreen {
                    if let AppTab::WatchStream(tab_id) = self.tab {
                        self.render_watch_stream_tab(tab_id, ui, ctx, time, &theme);
                    }
                    return;
                }

                let tab_p = self.tab_transition_spring.value.clamp(0.0, 1.0);
                let intro_p = self.intro_spring.value.clamp(0.0, 1.0);
                let shift_x = (1.0 - tab_p) * 24.0 * self.tab_direction;
                let shift_y = (1.0 - intro_p) * 12.0;
                let mut child_rect = ui.available_rect_before_wrap();
                child_rect = child_rect.translate(Vec2::new(shift_x, shift_y));

                let mut child_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(child_rect)
                        .layout(*ui.layout()),
                );
                let opacity = (tab_p * intro_p).clamp(0.0, 1.0);
                child_ui.multiply_opacity(opacity);

                match self.tab {
                    AppTab::Host => self.render_host_tab(&mut child_ui, ctx, time, &theme),
                    AppTab::Friends => self.render_friends_tab(&mut child_ui, ctx, &theme),
                    AppTab::JoinStream => {
                        self.render_join_stream_tab(&mut child_ui, ctx, time, &theme)
                    }
                    AppTab::WatchStream(tab_id) => {
                        self.render_watch_stream_tab(tab_id, &mut child_ui, ctx, time, &theme)
                    }
                    AppTab::NetworkHardware => {
                        self.render_network_hardware_tab(&mut child_ui, ctx, time, &theme)
                    }
                }
            });

        if (self.show_profile_popover || self.profile_popover_spring.value > 0.02) && !in_fullscreen {
            self.render_profile_popover(ctx, time, &theme);
        }

        paint_dynamic_toast(ctx, &self.toast, &theme);
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let Some(gl) = gl {
            if let Ok(mut r) = self.nv12_renderer.lock() {
                r.destroy(gl);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_bitrate_scales_monotonically_with_resolution_and_fps() {
        let (b_720_30, _) =
            compute_auto_bitrate_kbps(StreamResolutionChoice::P720.preset(), 30, 1920, 1080);
        let (b_1080_60, max_1080_60) =
            compute_auto_bitrate_kbps(StreamResolutionChoice::P1080.preset(), 60, 1920, 1080);
        let (b_1440_60, _) =
            compute_auto_bitrate_kbps(StreamResolutionChoice::P1440.preset(), 60, 2560, 1440);
        let (b_native_200, max_native_200) =
            compute_auto_bitrate_kbps(StreamResolutionChoice::Native.preset(), 200, 1920, 1080);

        assert!(b_720_30 >= 2_500);
        assert!(b_720_30 < b_1080_60);
        assert!(b_1080_60 < b_1440_60);
        assert!(max_1080_60 >= b_1080_60);
        assert!(b_native_200 <= 35_000);
        assert!(max_native_200 <= 40_000);
    }

    #[test]
    fn volume_percent_parser_clamps_and_rejects_invalid() {
        assert_eq!(parse_volume_percent_input("0"), Some(0));
        assert_eq!(parse_volume_percent_input("93"), Some(93));
        assert_eq!(parse_volume_percent_input(" 150% "), Some(150));
        assert_eq!(parse_volume_percent_input("250"), Some(200));
        assert_eq!(parse_volume_percent_input(""), None);
        assert_eq!(parse_volume_percent_input("abc"), None);
    }

    #[test]
    fn auth_rejection_classifier_distinguishes_fatal_from_host_stop() {
        assert!(is_auth_rejection_reason(
            "Acesso negado: você não foi convidado para esta transmissão."
        ));
        assert!(is_auth_rejection_reason("Senha da sala incorreta."));
        assert!(is_auth_rejection_reason("Autenticação recusada pelo host."));
        assert!(!is_auth_rejection_reason("Host encerrou o compartilhamento."));
        assert!(!is_auth_rejection_reason("Conexão com o host foi encerrada."));
        assert!(!is_auth_rejection_reason("Tempo limite ao conectar ao host."));
    }
}
