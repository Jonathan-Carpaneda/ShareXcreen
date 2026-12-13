pub mod brand;
pub mod windows_ops;
pub mod worker;

use clap::Parser;
use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Sense, Stroke, Vec2};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use crate::brand::{
    apply_theme_visuals, generate_app_icon, glass_card, hero_action_button,
    hero_action_button_enabled, install_windows_fonts, ios_toggle, lerp_color, paint_brand_logo,
    status_pill_colored, theme_toggle_button, with_alpha, Spring, Theme, CONNECTING_YELLOW,
    LIVE_GREEN,
};
use crate::windows_ops::{
    default_install_dir, drive_label, format_storage_size, has_git, pick_folder_dialog,
    query_disk_space, resolve_cargo_path, uninstall_sharexcreen, DiskSpaceInfo, APP_VERSION,
    CREATE_NO_WINDOW, DEFAULT_REPO_URL, FINAL_INSTALLED_SIZE_MB, TEMP_BUILD_REQUIRED_BYTES,
};
use crate::worker::{spawn_install_worker, InstallEvent, InstallOptions, InstallStage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    Auto,
    Install,
    Update,
    Uninstall,
}

pub fn detect_mode_from_exe_name(file_name: &str) -> LaunchMode {
    let lower = file_name.to_ascii_lowercase();
    if lower.contains("uninstall") {
        LaunchMode::Uninstall
    } else if lower.contains("updater") {
        LaunchMode::Update
    } else {
        LaunchMode::Install
    }
}

#[derive(Debug, Parser)]
#[command(name = "ShareXcreen-Setup", version, about = "Instalador oficial do ShareXcreen")]
struct Cli {
    /// Abre o modo desinstalador
    #[arg(long)]
    uninstall: bool,

    /// Abre o modo atualizador
    #[arg(long)]
    update: bool,

    /// Pasta instalada do ShareXcreen (usada pelo atualizador/desinstalador)
    #[arg(long)]
    dir: Option<PathBuf>,

    /// PID da instância do ShareXcreen aguardando encerramento antes de atualizar
    #[arg(long)]
    pid: Option<u32>,

    /// Versão/tag alvo da atualização (ex: v0.1.3)
    #[arg(long)]
    target_version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WizardPage {
    Welcome,
    Options,
    Installing,
    Finished,
    UninstallConfirm,
    UninstallDone,
}

impl WizardPage {
    fn order(self) -> i32 {
        match self {
            Self::Welcome => 0,
            Self::Options => 1,
            Self::Installing => 2,
            Self::Finished => 3,
            Self::UninstallConfirm => 10,
            Self::UninstallDone => 11,
        }
    }
}

fn infer_dir_near_exe(exe_path: &Path) -> Option<PathBuf> {
    let parent = exe_path.parent()?;
    if parent.join("sharexcreen.exe").is_file()
        || parent
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("ShareXcreen"))
    {
        return Some(parent.to_path_buf());
    }
    None
}

pub fn run_launcher(default_mode: LaunchMode) -> anyhow::Result<()> {
    let cli = Cli::parse();
    let current_exe = std::env::current_exe().ok();
    let exe_detected = current_exe
        .as_deref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(detect_mode_from_exe_name)
        .unwrap_or(LaunchMode::Install);

    let effective_mode = if cli.uninstall {
        LaunchMode::Uninstall
    } else if cli.update {
        LaunchMode::Update
    } else {
        match default_mode {
            LaunchMode::Auto => exe_detected,
            other => other,
        }
    };

    let initial_dir = cli
        .dir
        .or_else(|| {
            if matches!(effective_mode, LaunchMode::Update | LaunchMode::Uninstall) {
                current_exe.as_deref().and_then(infer_dir_near_exe)
            } else {
                None
            }
        })
        .unwrap_or_else(default_install_dir);

    let wait_pid = cli.pid;
    let target_version = cli.target_version;

    let window_title = match effective_mode {
        LaunchMode::Uninstall => "Desinstalar ShareXcreen",
        LaunchMode::Update => "Atualizador ShareXcreen",
        LaunchMode::Install | LaunchMode::Auto => "Instalador ShareXcreen",
    };

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_icon(generate_app_icon())
            .with_inner_size([760.0, 620.0])
            .with_min_inner_size([680.0, 560.0])
            .with_resizable(true)
            .with_title(window_title),
        ..Default::default()
    };

    eframe::run_native(
        "ShareXcreen Setup",
        options,
        Box::new(move |cc| {
            Ok(Box::new(InstallerApp::new(
                cc,
                effective_mode,
                initial_dir,
                wait_pid,
                target_version,
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("Falha ao abrir interface do instalador: {e}"))
}

struct InstallerApp {
    page: WizardPage,
    page_direction: f32,
    is_update_mode: bool,
    wait_pid: Option<u32>,
    target_version: Option<String>,
    pending_auto_update: bool,
    is_light_theme: bool,
    theme_visuals_dirty: bool,

    // Options
    install_dir_str: String,
    cached_disk_path: String,
    cached_disk_info: Option<DiskSpaceInfo>,
    last_disk_check: Instant,
    create_desktop_shortcut: bool,
    create_start_menu_shortcut: bool,
    register_windows_uninstall: bool,
    start_with_windows: bool,
    auto_install_rust: bool,
    clean_build_cache: bool,
    cargo_detected: bool,
    git_detected: bool,
    launch_after_finish: bool,
    remove_user_data_on_uninstall: bool,

    // Progress & Logs
    stage: InstallStage,
    progress_target: f32,
    logs: Vec<String>,
    show_logs: bool,
    error_message: Option<String>,
    installed_exe_path: Option<PathBuf>,
    worker_rx: Option<Receiver<InstallEvent>>,

    // Springs for fluid animations
    intro_spring: Spring,
    page_spring: Spring,
    theme_spring: Spring,
    progress_spring: Spring,
    cta_spring: Spring,
    secondary_spring: Spring,
    desktop_toggle_spring: Spring,
    startmenu_toggle_spring: Spring,
    uninstall_reg_toggle_spring: Spring,
    autostart_toggle_spring: Spring,
    rust_toggle_spring: Spring,
    clean_toggle_spring: Spring,
}

impl InstallerApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        mode: LaunchMode,
        install_dir: PathBuf,
        wait_pid: Option<u32>,
        target_version: Option<String>,
    ) -> Self {
        install_windows_fonts(&cc.egui_ctx);
        apply_theme_visuals(&cc.egui_ctx, &Theme::dark());

        let mut intro_spring = Spring::smooth(0.0);
        intro_spring.set_target(1.0);
        let is_update_mode = mode == LaunchMode::Update;
        let initial_page = match mode {
            LaunchMode::Uninstall => WizardPage::UninstallConfirm,
            LaunchMode::Update => WizardPage::Installing,
            LaunchMode::Install | LaunchMode::Auto => WizardPage::Welcome,
        };

        let initial_dir_str = install_dir.to_string_lossy().into_owned();
        let initial_disk_info = query_disk_space(&install_dir);

        Self {
            page: initial_page,
            page_direction: 1.0,
            is_update_mode,
            wait_pid,
            target_version,
            pending_auto_update: is_update_mode,
            is_light_theme: false,
            theme_visuals_dirty: true,

            install_dir_str: initial_dir_str.clone(),
            cached_disk_path: initial_dir_str,
            cached_disk_info: initial_disk_info,
            last_disk_check: Instant::now(),
            create_desktop_shortcut: true,
            create_start_menu_shortcut: true,
            register_windows_uninstall: true,
            start_with_windows: false,
            auto_install_rust: true,
            clean_build_cache: true,
            cargo_detected: resolve_cargo_path().is_some(),
            git_detected: has_git(),
            launch_after_finish: true,
            remove_user_data_on_uninstall: false,

            stage: InstallStage::CheckingTools,
            progress_target: 0.0,
            logs: Vec::new(),
            show_logs: false,
            error_message: None,
            installed_exe_path: None,
            worker_rx: None,

            intro_spring,
            page_spring: Spring::snappy(1.0),
            theme_spring: Spring::smooth(0.0),
            progress_spring: Spring::smooth(0.0),
            cta_spring: Spring::snappy(1.0),
            secondary_spring: Spring::snappy(1.0),
            desktop_toggle_spring: Spring::snappy(1.0),
            startmenu_toggle_spring: Spring::snappy(1.0),
            uninstall_reg_toggle_spring: Spring::snappy(1.0),
            autostart_toggle_spring: Spring::snappy(0.0),
            rust_toggle_spring: Spring::snappy(1.0),
            clean_toggle_spring: Spring::snappy(1.0),
        }
    }

    fn refresh_disk_space_if_needed(&mut self) {
        if self.install_dir_str != self.cached_disk_path
            || self.last_disk_check.elapsed() >= Duration::from_secs(2)
        {
            self.cached_disk_path = self.install_dir_str.clone();
            let trimmed = self.install_dir_str.trim();
            self.cached_disk_info = if trimmed.is_empty() {
                None
            } else {
                query_disk_space(Path::new(trimmed))
            };
            self.last_disk_check = Instant::now();
        }
    }

    fn switch_page(&mut self, next: WizardPage) {
        if self.page == next {
            return;
        }
        self.page_direction = if next.order() >= self.page.order() {
            1.0
        } else {
            -1.0
        };
        self.page = next;
        self.page_spring.snap(0.0);
        self.page_spring.set_target(1.0);
    }

    fn start_installation(&mut self, ctx: &egui::Context) {
        self.logs.clear();
        self.error_message = None;
        self.installed_exe_path = None;
        self.stage = InstallStage::CheckingTools;
        self.progress_target = 0.03;
        self.progress_spring.snap(0.0);
        self.switch_page(WizardPage::Installing);

        let dir = PathBuf::from(self.install_dir_str.trim());
        let opts = InstallOptions {
            repo_url: DEFAULT_REPO_URL.to_string(),
            install_dir: if dir.as_os_str().is_empty() {
                default_install_dir()
            } else {
                dir
            },
            create_desktop_shortcut: self.create_desktop_shortcut,
            create_start_menu_shortcut: self.create_start_menu_shortcut,
            register_windows_uninstall: self.register_windows_uninstall,
            start_with_windows: self.start_with_windows,
            auto_install_rust: self.auto_install_rust,
            clean_build_cache: self.clean_build_cache,
            is_update: self.is_update_mode,
            wait_pid: self.wait_pid,
            target_version: self.target_version.clone(),
        };
        self.worker_rx = Some(spawn_install_worker(opts, ctx.clone()));
    }

    fn poll_worker(&mut self) {
        let events: Vec<InstallEvent> = {
            let Some(rx) = self.worker_rx.as_ref() else {
                return;
            };
            rx.try_iter().collect()
        };
        let mut finished = false;
        for ev in events {
            match ev {
                InstallEvent::Stage(st) => self.stage = st,
                InstallEvent::Progress(p) => {
                    self.progress_target = self.progress_target.max(p.clamp(0.0, 1.0));
                }
                InstallEvent::Log(line) => {
                    self.logs.push(line);
                    if self.logs.len() > 400 {
                        let excess = self.logs.len() - 400;
                        self.logs.drain(0..excess);
                    }
                }
                InstallEvent::Finished { exe_path } => {
                    self.progress_target = 1.0;
                    self.installed_exe_path = Some(exe_path);
                    self.stage = InstallStage::Done;
                    self.switch_page(WizardPage::Finished);
                    finished = true;
                }
                InstallEvent::Error(msg) => {
                    self.error_message = Some(msg);
                    self.show_logs = true;
                    finished = true;
                }
            }
        }
        if finished {
            self.worker_rx = None;
        }
    }

    fn step_animations(&mut self, ctx: &egui::Context) -> Theme {
        let dt = ctx.input(|i| i.unstable_dt).clamp(0.001, 0.05);
        self.theme_spring
            .set_target(if self.is_light_theme { 1.0 } else { 0.0 });
        self.theme_spring.step(dt);

        self.intro_spring.step(dt);
        self.page_spring.step(dt);
        self.progress_spring.set_target(self.progress_target);
        self.progress_spring.step(dt);
        self.cta_spring.step(dt);
        self.secondary_spring.step(dt);
        self.desktop_toggle_spring.step(dt);
        self.startmenu_toggle_spring.step(dt);
        self.uninstall_reg_toggle_spring.step(dt);
        self.autostart_toggle_spring.step(dt);
        self.rust_toggle_spring.step(dt);
        self.clean_toggle_spring.step(dt);

        let theme = Theme::interpolate(self.theme_spring.value);
        if !self.theme_spring.is_settled() || self.theme_visuals_dirty {
            apply_theme_visuals(ctx, &theme);
            self.theme_visuals_dirty = false;
        }
        theme
    }

    fn render_header(&mut self, ui: &mut egui::Ui, time: f64, theme: &Theme) {
        let active_work = self.page == WizardPage::Installing && self.error_message.is_none();
        ui.horizontal(|ui| {
            let (logo_rect, _) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
            paint_brand_logo(
                ui.painter(),
                logo_rect.center(),
                16.0,
                time,
                active_work,
                theme,
            );
            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(
                    egui::RichText::new("ShareXcreen")
                        .size(17.5)
                        .strong()
                        .color(theme.text_primary),
                );
                let subtitle = match self.page {
                    WizardPage::UninstallConfirm | WizardPage::UninstallDone => {
                        format!("Desinstalador Oficial • v{APP_VERSION}")
                    }
                    _ if self.is_update_mode => {
                        if let Some(target) = &self.target_version {
                            format!("Updater Oficial • {target}")
                        } else {
                            format!("Updater Oficial • v{APP_VERSION}")
                        }
                    }
                    _ => format!("Setup Oficial • v{APP_VERSION}"),
                };
                ui.label(
                    egui::RichText::new(subtitle)
                        .size(11.5)
                        .color(theme.text_muted),
                );
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme_toggle_button(ui, &mut self.is_light_theme, &mut self.theme_spring, theme) {
                    self.theme_visuals_dirty = true;
                }
                let (pill_label, pill_col) = match self.page {
                    WizardPage::Installing if self.error_message.is_some() => {
                        ("ERRO", Color32::from_rgb(242, 95, 92))
                    }
                    WizardPage::Installing if self.is_update_mode => {
                        ("ATUALIZANDO", CONNECTING_YELLOW)
                    }
                    WizardPage::Installing => ("INSTALANDO", CONNECTING_YELLOW),
                    WizardPage::Finished | WizardPage::UninstallDone => ("PRONTO", LIVE_GREEN),
                    WizardPage::UninstallConfirm => ("DESINSTALAR", Color32::from_rgb(242, 95, 92)),
                    _ => ("REPOSITÓRIO GITHUB", LIVE_GREEN),
                };
                status_pill_colored(
                    ui,
                    pill_label,
                    matches!(self.page, WizardPage::Finished | WizardPage::Installing),
                    Some(time),
                    pill_col,
                    theme,
                );
            });
        });
    }

    fn render_welcome_page(&mut self, ui: &mut egui::Ui, time: f64, theme: &Theme) {
        glass_card(ui, theme, false, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let (badge_rect, _) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::hover());
                paint_brand_logo(
                    ui.painter(),
                    badge_rect.center(),
                    25.0,
                    time,
                    true,
                    theme,
                );
                ui.add_space(10.0);
                ui.vertical(|ui| {
                    ui.label(
                        egui::RichText::new("Bem-vindo ao ShareXcreen")
                            .size(21.0)
                            .strong()
                            .color(theme.text_primary),
                    );
                    ui.label(
                        egui::RichText::new(
                            "Este instalador baixa o código-fonte oficial diretamente do GitHub e compila o aplicativo nativamente no seu computador — transparência total, sem binários ocultos.",
                        )
                        .size(12.5)
                        .color(theme.text_secondary),
                    );
                });
            });

            ui.add_space(14.0);
            ui.separator();
            ui.add_space(12.0);

            let highlights = [
                (
                    "Código Aberto & Verificável",
                    "Compilado diretamente de github.com/Jonathan-Carpaneda/ShareXcreen na sua máquina.",
                ),
                (
                    "Conexão Direta P2P Criptografada",
                    "Túnel TLS 1.3 / QUIC com chaves Ed25519 — somente amigos convidados podem assistir.",
                ),
                (
                    "Hardware GPU + Áudio Isolado",
                    "NVIDIA NVENC / AMD AMF, HDR → SDR automático e proteção anti-eco para Discord.",
                ),
                (
                    "Leve no Disco (~45 MB final)",
                    "Usa ~4.0 GB temporários durante a compilação (apagados automaticamente ao concluir).",
                ),
            ];
            for (title, desc) in highlights {
                ui.horizontal(|ui| {
                    let (dot_r, _) = ui.allocate_exact_size(Vec2::new(14.0, 18.0), Sense::hover());
                    ui.painter()
                        .circle_filled(Pos2::new(dot_r.center().x, dot_r.top() + 8.0), 3.5, LIVE_GREEN);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(egui::RichText::new(title).strong().color(theme.text_primary));
                        ui.label(
                            egui::RichText::new(desc)
                                .size(11.5)
                                .color(theme.text_secondary),
                        );
                    });
                });
                ui.add_space(6.0);
            }
        });

        ui.add_space(14.0);
        ui.columns(2, |cols| {
            cols[0].horizontal(|ui| {
                let env_ok = if self.cargo_detected {
                    "Cargo/Rust detectado"
                } else {
                    "Rust será baixado automaticamente"
                };
                status_pill_colored(
                    ui,
                    env_ok,
                    false,
                    Some(time),
                    if self.cargo_detected {
                        LIVE_GREEN
                    } else {
                        CONNECTING_YELLOW
                    },
                    theme,
                );
            });
            if hero_action_button(
                &mut cols[1],
                "welcome_next",
                "Continuar",
                false,
                &mut self.cta_spring,
                theme,
            ) {
                self.switch_page(WizardPage::Options);
            }
        });
    }

    fn render_options_page(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, theme: &Theme) {
        self.refresh_disk_space_if_needed();

        glass_card(ui, theme, false, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                egui::RichText::new("Local & Opções de Instalação")
                    .size(17.5)
                    .strong()
                    .color(theme.text_primary),
            );
            ui.add_space(8.0);

            ui.label(
                egui::RichText::new("Pasta de instalação")
                    .size(12.0)
                    .color(theme.text_secondary),
            );
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 110.0).max(200.0);
                ui.add_sized(
                    [w, 34.0],
                    egui::TextEdit::singleline(&mut self.install_dir_str)
                        .margin(egui::Margin::symmetric(10, 8)),
                );
                if ui.add_sized([100.0, 34.0], egui::Button::new("Alterar...")).clicked() {
                    if let Some(chosen) = pick_folder_dialog() {
                        self.install_dir_str =
                            chosen.join("ShareXcreen").to_string_lossy().into_owned();
                        self.last_disk_check = Instant::now() - Duration::from_secs(10);
                        self.refresh_disk_space_if_needed();
                    }
                }
            });

            ui.add_space(10.0);
            let danger_col = Color32::from_rgb(242, 95, 92);
            let is_insufficient = self
                .cached_disk_info
                .is_some_and(|d| !d.has_enough_for_install());
            let is_tight = self
                .cached_disk_info
                .is_some_and(|d| d.is_tight_for_install());
            let is_missing = self.cached_disk_info.is_none();
            let (dot_col, frame_stroke) = if is_insufficient {
                (danger_col, Stroke::new(1.0_f32, with_alpha(danger_col, 140)))
            } else if is_tight || is_missing {
                (
                    CONNECTING_YELLOW,
                    Stroke::new(1.0_f32, with_alpha(CONNECTING_YELLOW, 120)),
                )
            } else {
                (LIVE_GREEN, Stroke::new(1.0_f32, theme.border))
            };

            egui::Frame::NONE
                .fill(theme.well)
                .stroke(frame_stroke)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(egui::Margin::symmetric(12, 9))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    let drive = drive_label(Path::new(self.install_dir_str.trim()));

                    ui.horizontal(|ui| {
                        let (dot_r, _) =
                            ui.allocate_exact_size(Vec2::new(10.0, 14.0), Sense::hover());
                        ui.painter().circle_filled(dot_r.center(), 4.0, dot_col);
                        ui.label(
                            egui::RichText::new(format!("Espaço em {drive}"))
                                .size(12.5)
                                .strong()
                                .color(theme.text_primary),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if let Some(disk) = self.cached_disk_info {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "de {}",
                                        format_storage_size(disk.total_bytes)
                                    ))
                                    .size(11.5)
                                    .color(theme.text_muted),
                                );
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} livres",
                                        format_storage_size(disk.available_bytes)
                                    ))
                                    .size(12.5)
                                    .monospace()
                                    .strong()
                                    .color(dot_col),
                                );
                            } else {
                                ui.label(
                                    egui::RichText::new("Unidade não encontrada")
                                        .size(11.5)
                                        .color(CONNECTING_YELLOW),
                                );
                            }
                        });
                    });

                    if let Some(disk) = self.cached_disk_info {
                        ui.add_space(5.0);
                        let desired = Vec2::new(ui.available_width().max(120.0), 5.0);
                        let (bar_rect, _) = ui.allocate_exact_size(desired, Sense::hover());
                        let p = ui.painter_at(bar_rect);
                        p.rect_filled(bar_rect, CornerRadius::same(3), theme.surface_elevated);
                        let used_w = (bar_rect.width() * disk.used_fraction())
                            .clamp(0.0, bar_rect.width());
                        if used_w > 1.0 {
                            let used_rect = Rect::from_min_size(
                                bar_rect.min,
                                Vec2::new(used_w, bar_rect.height()),
                            );
                            let fill_col = if is_insufficient {
                                with_alpha(danger_col, 190)
                            } else {
                                theme.border_strong
                            };
                            p.rect_filled(used_rect, CornerRadius::same(3), fill_col);
                        }
                        p.rect_stroke(
                            bar_rect,
                            CornerRadius::same(3),
                            Stroke::new(1.0_f32, theme.border),
                            egui::StrokeKind::Inside,
                        );
                    }

                    ui.add_space(6.0);
                    if self.clean_build_cache {
                        ui.label(
                            egui::RichText::new(format!(
                                "Temporário na instalação: ~{}  •  App instalado: ~{} MB",
                                format_storage_size(TEMP_BUILD_REQUIRED_BYTES),
                                FINAL_INSTALLED_SIZE_MB
                            ))
                            .size(11.5)
                            .color(theme.text_secondary),
                        );
                        if !is_insufficient {
                            ui.label(
                                egui::RichText::new(
                                    "Os ~4.0 GB temporários são removidos automaticamente ao terminar.",
                                )
                                .size(11.0)
                                .color(theme.text_muted),
                            );
                        }
                    } else {
                        ui.label(
                            egui::RichText::new(format!(
                                "Necessário na instalação: ~{}  •  App + cache mantido: ~{}",
                                format_storage_size(TEMP_BUILD_REQUIRED_BYTES),
                                format_storage_size(TEMP_BUILD_REQUIRED_BYTES)
                            ))
                            .size(11.5)
                            .color(theme.text_secondary),
                        );
                    }

                    if is_insufficient {
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new(
                                "Espaço insuficiente neste disco! Libere pelo menos 4.0 GB temporários ou clique em 'Alterar...' para escolher outro disco.",
                            )
                            .size(11.5)
                            .strong()
                            .color(danger_col),
                        );
                    } else if is_tight {
                        ui.add_space(2.0);
                        ui.label(
                            egui::RichText::new(
                                "Espaço justo — recomendável ter ao menos 6.0 GB livres para maior folga durante o build.",
                            )
                            .size(11.0)
                            .color(CONNECTING_YELLOW),
                        );
                    }
                });

            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);

            ui.columns(2, |cols| {
                toggle_row(
                    &mut cols[0],
                    &mut self.create_desktop_shortcut,
                    &mut self.desktop_toggle_spring,
                    "Atalho na Área de Trabalho",
                    "Cria o ícone ShareXcreen no Desktop",
                    theme,
                );
                cols[0].add_space(6.0);
                toggle_row(
                    &mut cols[0],
                    &mut self.create_start_menu_shortcut,
                    &mut self.startmenu_toggle_spring,
                    "Atalho no Menu Iniciar",
                    "Adiciona ShareXcreen aos programas",
                    theme,
                );
                cols[0].add_space(6.0);
                toggle_row(
                    &mut cols[0],
                    &mut self.register_windows_uninstall,
                    &mut self.uninstall_reg_toggle_spring,
                    "Registrar no Windows",
                    "Permite remover em Aplicativos e Recursos",
                    theme,
                );

                toggle_row(
                    &mut cols[1],
                    &mut self.start_with_windows,
                    &mut self.autostart_toggle_spring,
                    "Iniciar com o Windows",
                    "Abre automaticamente ao ligar o PC",
                    theme,
                );
                cols[1].add_space(6.0);
                toggle_row(
                    &mut cols[1],
                    &mut self.auto_install_rust,
                    &mut self.rust_toggle_spring,
                    "Instalar Rust se ausente",
                    if self.cargo_detected {
                        "Cargo já encontrado no sistema"
                    } else {
                        "Baixa rustup-init automaticamente"
                    },
                    theme,
                );
                cols[1].add_space(6.0);
                toggle_row(
                    &mut cols[1],
                    &mut self.clean_build_cache,
                    &mut self.clean_toggle_spring,
                    "Limpar cache pós-build",
                    "Remove arquivos temporários de compilação",
                    theme,
                );
            });
        });

        ui.add_space(14.0);
        ui.columns(2, |cols| {
            if hero_action_button(
                &mut cols[0],
                "opt_back",
                "Voltar",
                false,
                &mut self.secondary_spring,
                theme,
            ) {
                self.switch_page(WizardPage::Welcome);
            }
            let can_install = self
                .cached_disk_info
                .is_none_or(|d| d.has_enough_for_install());
            if hero_action_button_enabled(
                &mut cols[1],
                "opt_install",
                if can_install {
                    "Baixar e Instalar"
                } else {
                    "Espaço Insuficiente"
                },
                !can_install,
                can_install,
                &mut self.cta_spring,
                theme,
            ) {
                self.start_installation(ctx);
            }
        });
    }

    fn render_installing_page(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        time: f64,
        theme: &Theme,
    ) {
        glass_card(ui, theme, self.error_message.is_none(), |ui| {
            ui.set_min_width(ui.available_width());
            let pct = (self.progress_spring.value * 100.0).round().clamp(0.0, 100.0) as u32;
            ui.horizontal(|ui| {
                let heading = if self.error_message.is_some() {
                    if self.is_update_mode {
                        "Falha durante a atualização"
                    } else {
                        "Falha durante a instalação"
                    }
                } else {
                    self.stage.label(self.is_update_mode)
                };
                ui.label(
                    egui::RichText::new(heading)
                        .size(16.0)
                        .strong()
                        .color(theme.text_primary),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!("{pct}%"))
                            .size(15.0)
                            .monospace()
                            .strong()
                            .color(if self.error_message.is_some() {
                                Color32::from_rgb(242, 95, 92)
                            } else {
                                LIVE_GREEN
                            }),
                    );
                });
            });

            ui.add_space(10.0);
            paint_animated_progress_bar(
                ui,
                self.progress_spring.value,
                time,
                self.error_message.is_some(),
                theme,
            );
            ui.add_space(10.0);

            if let Some(err) = &self.error_message {
                ui.label(
                    egui::RichText::new(err)
                        .size(12.0)
                        .color(Color32::from_rgb(242, 95, 92)),
                );
                ui.add_space(8.0);
            } else {
                let method = if self.git_detected {
                    "git clone / fetch + cargo build --release"
                } else {
                    "GitHub ZIP + cargo build --release"
                };
                ui.label(
                    egui::RichText::new(format!("Pipeline: {method}"))
                        .size(11.5)
                        .color(theme.text_muted),
                );
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let toggle_txt = if self.show_logs {
                    "Ocultar log da compilação"
                } else {
                    "Ver log da compilação"
                };
                if ui.button(toggle_txt).clicked() {
                    self.show_logs = !self.show_logs;
                }
                if let Some(last) = self.logs.last() {
                    ui.label(
                        egui::RichText::new(truncate_line(last, 62))
                            .size(11.0)
                            .monospace()
                            .color(theme.text_muted),
                    );
                }
            });

            if self.show_logs {
                ui.add_space(6.0);
                egui::Frame::NONE
                    .fill(theme.well)
                    .stroke(Stroke::new(1.0_f32, theme.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        let inner_w = ui.available_width();
                        ui.set_min_width(inner_w);
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .max_height(185.0)
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                for line in &self.logs {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(line)
                                                .size(11.0)
                                                .monospace()
                                                .color(theme.text_secondary),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                    });
            }
        });

        if self.error_message.is_some() {
            ui.add_space(12.0);
            if self.is_update_mode {
                if hero_action_button(
                    ui,
                    "err_retry_update",
                    "Tentar Atualizar Novamente",
                    false,
                    &mut self.cta_spring,
                    theme,
                ) {
                    self.start_installation(ctx);
                }
            } else {
                ui.columns(2, |cols| {
                    if hero_action_button(
                        &mut cols[0],
                        "err_back",
                        "Voltar às Opções",
                        false,
                        &mut self.secondary_spring,
                        theme,
                    ) {
                        self.error_message = None;
                        self.switch_page(WizardPage::Options);
                    }
                    if hero_action_button(
                        &mut cols[1],
                        "err_retry",
                        "Tentar Novamente",
                        false,
                        &mut self.cta_spring,
                        theme,
                    ) {
                        self.start_installation(ctx);
                    }
                });
            }
        }
    }

    fn render_finished_page(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        time: f64,
        theme: &Theme,
    ) {
        glass_card(ui, theme, true, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let (badge_rect, _) = ui.allocate_exact_size(Vec2::splat(52.0), Sense::hover());
                paint_brand_logo(ui.painter(), badge_rect.center(), 23.0, time, true, theme);
                ui.add_space(10.0);
                ui.vertical(|ui| {
                    let done_title = if self.is_update_mode {
                        "ShareXcreen atualizado com sucesso!"
                    } else {
                        "ShareXcreen instalado com sucesso!"
                    };
                    ui.label(
                        egui::RichText::new(done_title)
                            .size(20.0)
                            .strong()
                            .color(theme.text_primary),
                    );
                    if let Some(exe) = &self.installed_exe_path {
                        ui.label(
                            egui::RichText::new(format!("Local: {}", exe.display()))
                                .size(11.5)
                                .monospace()
                                .color(theme.text_secondary),
                        );
                    }
                });
            });

            ui.add_space(14.0);
            ui.separator();
            ui.add_space(12.0);

            ui.checkbox(
                &mut self.launch_after_finish,
                "Abrir o ShareXcreen imediatamente ao concluir",
            );
            ui.add_space(8.0);
            let done_sub = if self.is_update_mode {
                "Sua conta, foto de perfil, amigos e atalhos foram preservados intactos."
            } else {
                "Todos os atalhos solicitados já possuem a logo do ShareXcreen e você pode desinstalar a qualquer momento pelo Painel do Windows ou pelo Uninstall-ShareXcreen.exe."
            };
            ui.label(
                egui::RichText::new(done_sub)
                    .size(12.0)
                    .color(theme.text_muted),
            );
        });

        ui.add_space(16.0);
        if hero_action_button(
            ui,
            "finish_btn",
            if self.launch_after_finish {
                "Concluir e Abrir ShareXcreen"
            } else {
                "Concluir"
            },
            false,
            &mut self.cta_spring,
            theme,
        ) {
            if self.launch_after_finish {
                if let Some(exe) = &self.installed_exe_path {
                    let mut cmd = Command::new(exe);
                    if let Some(parent) = exe.parent() {
                        cmd.current_dir(parent);
                    }
                    let _ = cmd.creation_flags(CREATE_NO_WINDOW).spawn();
                }
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn render_uninstall_confirm_page(&mut self, ui: &mut egui::Ui, theme: &Theme) {
        glass_card(ui, theme, false, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                egui::RichText::new("Desinstalar ShareXcreen")
                    .size(20.0)
                    .strong()
                    .color(theme.text_primary),
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(format!("Pasta: {}", self.install_dir_str))
                    .size(12.0)
                    .monospace()
                    .color(theme.text_secondary),
            );
            ui.add_space(12.0);
            ui.label(
                egui::RichText::new(
                    "Isso removerá o executável, o código compilado, os atalhos e o registro no Windows.",
                )
                .color(theme.text_secondary),
            );
            ui.add_space(10.0);
            ui.checkbox(
                &mut self.remove_user_data_on_uninstall,
                "Também apagar conta, chave Ed25519 e lista de amigos (%APPDATA%\\ShareXcreen)",
            );
        });

        ui.add_space(16.0);
        ui.columns(2, |cols| {
            if hero_action_button(
                &mut cols[0],
                "uninst_cancel",
                "Cancelar",
                false,
                &mut self.secondary_spring,
                theme,
            ) {
                cols[0].ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
            if hero_action_button(
                &mut cols[1],
                "uninst_go",
                "Desinstalar Agora",
                true,
                &mut self.cta_spring,
                theme,
            ) {
                let dir = PathBuf::from(self.install_dir_str.trim());
                let _ = uninstall_sharexcreen(&dir, self.remove_user_data_on_uninstall);
                self.switch_page(WizardPage::UninstallDone);
            }
        });
    }

    fn render_uninstall_done_page(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        theme: &Theme,
    ) {
        glass_card(ui, theme, false, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                egui::RichText::new("ShareXcreen removido com sucesso")
                    .size(19.0)
                    .strong()
                    .color(theme.text_primary),
            );
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(
                    "Todos os atalhos e registros do sistema foram removidos. Os arquivos restantes serão limpos assim que esta janela fechar.",
                )
                .color(theme.text_secondary),
            );
        });
        ui.add_space(16.0);
        if hero_action_button(
            ui,
            "uninst_close",
            "Fechar",
            false,
            &mut self.cta_spring,
            theme,
        ) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl eframe::App for InstallerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.pending_auto_update {
            self.pending_auto_update = false;
            self.start_installation(ctx);
        }
        self.poll_worker();
        let time = ctx.input(|i| i.time);
        let theme = self.step_animations(ctx);

        let animating = !self.intro_spring.is_settled()
            || !self.page_spring.is_settled()
            || !self.theme_spring.is_settled()
            || !self.progress_spring.is_settled()
            || !self.cta_spring.is_settled()
            || !self.secondary_spring.is_settled()
            || !self.desktop_toggle_spring.is_settled()
            || !self.startmenu_toggle_spring.is_settled()
            || !self.uninstall_reg_toggle_spring.is_settled()
            || !self.autostart_toggle_spring.is_settled()
            || !self.rust_toggle_spring.is_settled()
            || !self.clean_toggle_spring.is_settled()
            || (self.page == WizardPage::Installing && self.error_message.is_none());

        if animating {
            ctx.request_repaint_after(Duration::from_millis(16));
        }

        let screen = ctx.screen_rect();
        ctx.layer_painter(egui::LayerId::background())
            .rect_filled(screen, CornerRadius::ZERO, theme.bg);

        egui::TopBottomPanel::top("setup_header")
            .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(20, 14)))
            .show(ctx, |ui| {
                self.render_header(ui, time, &theme);
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.inner_margin(egui::Margin::symmetric(20, 10)))
            .show(ctx, |ui| {
                let p = self.page_spring.value.clamp(0.0, 1.0);
                let intro = self.intro_spring.value.clamp(0.0, 1.0);
                let shift_x = (1.0 - p) * 26.0 * self.page_direction;
                let shift_y = (1.0 - intro) * 14.0;
                let child_rect = ui
                    .available_rect_before_wrap()
                    .translate(Vec2::new(shift_x, shift_y));

                let mut child_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(child_rect)
                        .layout(*ui.layout()),
                );
                child_ui.multiply_opacity((p * intro).clamp(0.0, 1.0));

                match self.page {
                    WizardPage::Welcome => self.render_welcome_page(&mut child_ui, time, &theme),
                    WizardPage::Options => self.render_options_page(&mut child_ui, ctx, &theme),
                    WizardPage::Installing => {
                        self.render_installing_page(&mut child_ui, ctx, time, &theme)
                    }
                    WizardPage::Finished => {
                        self.render_finished_page(&mut child_ui, ctx, time, &theme)
                    }
                    WizardPage::UninstallConfirm => {
                        self.render_uninstall_confirm_page(&mut child_ui, &theme)
                    }
                    WizardPage::UninstallDone => {
                        self.render_uninstall_done_page(&mut child_ui, ctx, &theme)
                    }
                }
            });
    }
}

fn toggle_row(
    ui: &mut egui::Ui,
    on: &mut bool,
    spring: &mut Spring,
    title: &str,
    subtitle: &str,
    theme: &Theme,
) {
    ui.horizontal(|ui| {
        let _ = ios_toggle(ui, on, spring, theme);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            ui.label(egui::RichText::new(title).strong().color(theme.text_primary));
            ui.label(
                egui::RichText::new(subtitle)
                    .size(11.0)
                    .color(theme.text_muted),
            );
        });
    });
}

fn paint_animated_progress_bar(
    ui: &mut egui::Ui,
    progress: f32,
    time: f64,
    is_error: bool,
    theme: &Theme,
) {
    let desired = Vec2::new(ui.available_width().max(120.0), 12.0);
    let (rect, _) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter_at(rect);

    painter.rect_filled(rect, CornerRadius::same(6), theme.well);
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0_f32, theme.border),
        egui::StrokeKind::Inside,
    );

    let clamped = progress.clamp(0.0, 1.0);
    if clamped > 0.005 {
        let fill_w = (rect.width() * clamped).max(12.0);
        let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
        let base_col = if is_error {
            Color32::from_rgb(242, 95, 92)
        } else {
            LIVE_GREEN
        };
        painter.rect_filled(fill_rect, CornerRadius::same(6), base_col);

        if !is_error && clamped < 0.999 {
            let phase = (time * 0.9).fract() as f32;
            let shimmer_x = fill_rect.left() + phase * fill_rect.width();
            let shimmer_w = 42.0_f32;
            let shimmer_rect = Rect::from_min_max(
                Pos2::new((shimmer_x - shimmer_w).max(fill_rect.left()), fill_rect.top()),
                Pos2::new((shimmer_x + shimmer_w).min(fill_rect.right()), fill_rect.bottom()),
            );
            if shimmer_rect.width() > 2.0 {
                let glow = lerp_color(base_col, Color32::WHITE, 0.35);
                painter.rect_filled(shimmer_rect, CornerRadius::same(6), with_alpha(glow, 130));
            }
        }
    }
}

fn truncate_line(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_mode_from_exe_name_works() {
        assert_eq!(
            detect_mode_from_exe_name("Uninstall-ShareXcreen.exe"),
            LaunchMode::Uninstall
        );
        assert_eq!(
            detect_mode_from_exe_name("Updater.exe"),
            LaunchMode::Update
        );
        assert_eq!(
            detect_mode_from_exe_name("ShareXcreen-Setup.exe"),
            LaunchMode::Install
        );
    }
}
