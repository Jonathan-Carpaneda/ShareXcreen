use anyhow::{anyhow, Context, Result};
use eframe::egui;
use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use crate::windows_ops::{
    cargo_bin_dir, create_shortcut, desktop_shortcut_path, drive_label,
    force_kill_sharexcreen_processes, format_storage_size, github_zip_url, has_git,
    query_disk_space, read_workspace_version_from_cargo_toml, register_uninstall_entry,
    replace_binary_safe, request_running_sharexcreen_exit, resolve_cargo_path, set_autostart,
    start_menu_shortcut_path, wait_for_process_exit, APP_VERSION, CREATE_NO_WINDOW,
    FINAL_INSTALLED_SIZE_MB, TEMP_BUILD_REQUIRED_BYTES,
};

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub repo_url: String,
    pub install_dir: PathBuf,
    pub create_desktop_shortcut: bool,
    pub create_start_menu_shortcut: bool,
    pub register_windows_uninstall: bool,
    pub start_with_windows: bool,
    pub auto_install_rust: bool,
    pub clean_build_cache: bool,
    pub is_update: bool,
    pub wait_pid: Option<u32>,
    pub target_version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallStage {
    CheckingTools,
    DownloadingSource,
    CompilingApp,
    InstallingFiles,
    RegisteringWindows,
    Done,
}

impl InstallStage {
    pub fn label(self, is_update: bool) -> &'static str {
        match (self, is_update) {
            (Self::CheckingTools, true) => "Preparando atualização e encerrando instância ativa...",
            (Self::CheckingTools, false) => "Verificando ambiente de compilação (Rust / Git)...",
            (Self::DownloadingSource, true) => "Baixando versão mais recente do GitHub...",
            (Self::DownloadingSource, false) => "Baixando código-fonte oficial do GitHub...",
            (Self::CompilingApp, _) => "Compilando ShareXcreen nativamente em modo Release...",
            (Self::InstallingFiles, true) => "Substituindo executável mantendo seus dados...",
            (Self::InstallingFiles, false) => "Instalando executáveis, Updater e desinstalador...",
            (Self::RegisteringWindows, true) => "Atualizando versão registrada no Windows...",
            (Self::RegisteringWindows, false) => "Criando atalhos e registrando no Windows...",
            (Self::Done, true) => "ShareXcreen atualizado com sucesso!",
            (Self::Done, false) => "Instalação concluída com sucesso!",
        }
    }
}

pub enum InstallEvent {
    Stage(InstallStage),
    Progress(f32),
    Log(String),
    Finished { exe_path: PathBuf },
    Error(String),
}

fn emit(tx: &Sender<InstallEvent>, ctx: &egui::Context, ev: InstallEvent) {
    let _ = tx.send(ev);
    ctx.request_repaint();
}

pub fn spawn_install_worker(
    opts: InstallOptions,
    ctx: egui::Context,
) -> Receiver<InstallEvent> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("sxc-install-worker".to_string())
        .spawn(move || {
            if let Err(err) = run_install(&opts, &tx, &ctx) {
                emit(&tx, &ctx, InstallEvent::Log(format!("ERRO: {err:#}")));
                emit(&tx, &ctx, InstallEvent::Error(format!("{err:#}")));
            }
        });
    rx
}

fn copy_with_retry(src: &Path, dst: &Path) -> Result<()> {
    let mut last_err = None;
    for attempt in 0..20 {
        match replace_binary_safe(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt == 1 {
                    request_running_sharexcreen_exit();
                } else if attempt == 5 {
                    force_kill_sharexcreen_processes();
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }
    Err(last_err.unwrap())
}

fn run_install(
    opts: &InstallOptions,
    tx: &Sender<InstallEvent>,
    ctx: &egui::Context,
) -> Result<()> {
    std::fs::create_dir_all(&opts.install_dir).with_context(|| {
        format!(
            "Não foi possível criar a pasta de instalação: {}",
            opts.install_dir.display()
        )
    })?;

    if let Some(disk) = query_disk_space(&opts.install_dir) {
        let drive = drive_label(&opts.install_dir);
        emit(
            tx,
            ctx,
            InstallEvent::Log(format!(
                "Espaço disponível em {}: {} livres de {}",
                drive,
                format_storage_size(disk.available_bytes),
                format_storage_size(disk.total_bytes)
            )),
        );
        if !disk.has_enough_for_install() {
            anyhow::bail!(
                "Espaço insuficiente em {} ({} livres). São necessários pelo menos {} temporários para compilar o ShareXcreen (o app ocupa ~{} MB após instalado).",
                drive,
                format_storage_size(disk.available_bytes),
                format_storage_size(TEMP_BUILD_REQUIRED_BYTES),
                FINAL_INSTALLED_SIZE_MB
            );
        }
    }

    // 1. Wait on closing app (if updating) & check/install Rust toolchain
    emit(tx, ctx, InstallEvent::Stage(InstallStage::CheckingTools));
    emit(tx, ctx, InstallEvent::Progress(0.05));
    if opts.is_update {
        if let Some(pid) = opts.wait_pid {
            emit(
                tx,
                ctx,
                InstallEvent::Log(format!("Aguardando processo PID {pid} encerrar...")),
            );
            wait_for_process_exit(pid, 6000);
        } else {
            request_running_sharexcreen_exit();
            std::thread::sleep(Duration::from_millis(450));
        }
    }

    let cargo_exe = ensure_cargo(opts, tx, ctx)?;
    emit(
        tx,
        ctx,
        InstallEvent::Log(format!("Toolchain pronta: {}", cargo_exe.display())),
    );
    emit(tx, ctx, InstallEvent::Progress(0.14));

    // 2. Download / update source code from GitHub
    emit(tx, ctx, InstallEvent::Stage(InstallStage::DownloadingSource));
    let src_dir = fetch_github_source(&opts.repo_url, &opts.install_dir, tx, ctx)?;
    let detected_version = read_workspace_version_from_cargo_toml(&src_dir)
        .or_else(|| {
            opts.target_version
                .as_deref()
                .map(|v| v.trim_start_matches(['v', 'V']).to_string())
        })
        .unwrap_or_else(|| APP_VERSION.to_string());
    emit(
        tx,
        ctx,
        InstallEvent::Log(format!("Versão do código-fonte obtida: v{detected_version}")),
    );
    emit(tx, ctx, InstallEvent::Progress(0.28));

    // 3. Build sharexcreen.exe and Updater.exe
    emit(tx, ctx, InstallEvent::Stage(InstallStage::CompilingApp));
    build_release_binaries(&cargo_exe, &src_dir, true, tx, ctx)?;
    emit(tx, ctx, InstallEvent::Progress(0.86));

    // 4. Copy binaries & clean temporary build cache
    emit(tx, ctx, InstallEvent::Stage(InstallStage::InstallingFiles));
    for old_name in [
        "sharexcreen.exe.old",
        "Updater.exe.old",
        "Uninstall-ShareXcreen.exe.old",
    ] {
        let old_path = opts.install_dir.join(old_name);
        if old_path.exists() {
            let _ = std::fs::remove_file(old_path);
        }
    }

    let release_dir = src_dir.join("target").join("release");
    let built_exe = release_dir.join("sharexcreen.exe");
    if !built_exe.is_file() {
        anyhow::bail!(
            "A compilação terminou sem gerar o executável em {}",
            built_exe.display()
        );
    }

    let installed_exe = opts.install_dir.join("sharexcreen.exe");
    copy_with_retry(&built_exe, &installed_exe)?;
    emit(
        tx,
        ctx,
        InstallEvent::Log(format!("Executável instalado em {}", installed_exe.display())),
    );

    let uninstaller_exe = opts.install_dir.join("Uninstall-ShareXcreen.exe");
    let updater_exe = opts.install_dir.join("Updater.exe");
    let built_updater = release_dir.join("Updater.exe");
    if built_updater.is_file() {
        let _ = replace_binary_safe(&built_updater, &updater_exe);
    } else if let Ok(self_exe) = std::env::current_exe() {
        if self_exe != updater_exe {
            let _ = replace_binary_safe(&self_exe, &updater_exe);
        }
    }
    let uninstaller_src = if built_updater.is_file() {
        Some(built_updater.clone())
    } else {
        std::env::current_exe().ok()
    };
    if let Some(src_uninst) = uninstaller_src {
        if src_uninst != uninstaller_exe {
            let _ = replace_binary_safe(&src_uninst, &uninstaller_exe);
        }
    }

    if opts.clean_build_cache {
        let target_dir = src_dir.join("target");
        if target_dir.exists() {
            emit(
                tx,
                ctx,
                InstallEvent::Log("Limpando cache temporário de compilação...".to_string()),
            );
            let _ = std::fs::remove_dir_all(&target_dir);
        }
    }
    emit(tx, ctx, InstallEvent::Progress(0.93));

    // 5. Shortcuts, Uninstall registry & Autostart
    emit(tx, ctx, InstallEvent::Stage(InstallStage::RegisteringWindows));
    if !opts.is_update {
        if opts.create_desktop_shortcut {
            if let Some(lnk) = desktop_shortcut_path() {
                create_shortcut(
                    &lnk,
                    &installed_exe,
                    &opts.install_dir,
                    "ShareXcreen — Compartilhamento de Tela e Áudio P2P",
                )?;
                emit(
                    tx,
                    ctx,
                    InstallEvent::Log(format!("Atalho criado na Área de Trabalho: {}", lnk.display())),
                );
            }
        }
        if opts.create_start_menu_shortcut {
            if let Some(lnk) = start_menu_shortcut_path() {
                create_shortcut(
                    &lnk,
                    &installed_exe,
                    &opts.install_dir,
                    "ShareXcreen — Compartilhamento de Tela e Áudio P2P",
                )?;
                emit(
                    tx,
                    ctx,
                    InstallEvent::Log(format!("Atalho criado no Menu Iniciar: {}", lnk.display())),
                );
            }
        }
        if opts.start_with_windows {
            set_autostart(true, &installed_exe)?;
            emit(
                tx,
                ctx,
                InstallEvent::Log("Inicialização automática com o Windows ativada.".to_string()),
            );
        }
    }

    if opts.register_windows_uninstall || opts.is_update {
        let uninst = if uninstaller_exe.is_file() {
            &uninstaller_exe
        } else {
            &installed_exe
        };
        let _ = register_uninstall_entry(
            &opts.install_dir,
            &installed_exe,
            uninst,
            &detected_version,
        );
        emit(
            tx,
            ctx,
            InstallEvent::Log(format!(
                "Registro do Windows atualizado para v{detected_version}."
            )),
        );
    }

    emit(tx, ctx, InstallEvent::Progress(1.0));
    emit(tx, ctx, InstallEvent::Stage(InstallStage::Done));
    emit(
        tx,
        ctx,
        InstallEvent::Finished {
            exe_path: installed_exe,
        },
    );
    Ok(())
}

fn ensure_cargo(
    opts: &InstallOptions,
    tx: &Sender<InstallEvent>,
    ctx: &egui::Context,
) -> Result<PathBuf> {
    if let Some(cargo) = resolve_cargo_path() {
        return Ok(cargo);
    }
    if !opts.auto_install_rust {
        return Err(anyhow!(
            "Rust/Cargo não encontrado neste PC. Instale em https://rustup.rs ou marque a instalação automática."
        ));
    }

    emit(
        tx,
        ctx,
        InstallEvent::Log(
            "Rust não encontrado. Baixando instalador oficial (rustup-init.exe)...".to_string(),
        ),
    );
    let init_exe = std::env::temp_dir().join("sxc-rustup-init.exe");
    let dl = Command::new("curl.exe")
        .args([
            "-fsSL",
            "https://win.rustup.rs/x86_64",
            "-o",
            &init_exe.to_string_lossy(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("Falha ao executar curl.exe para baixar rustup-init")?;
    if !dl.status.success() {
        anyhow::bail!(
            "Não foi possível baixar o Rustup (código {:?}). Verifique sua conexão com a internet.",
            dl.status.code()
        );
    }

    emit(
        tx,
        ctx,
        InstallEvent::Log(
            "Instalando toolchain Rust stable (pode levar ~1 minuto)...".to_string(),
        ),
    );
    emit(tx, ctx, InstallEvent::Progress(0.10));

    let out = Command::new(&init_exe)
        .args(["-y", "--default-toolchain", "stable", "--profile", "minimal"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("Falha ao executar rustup-init.exe")?;
    let _ = std::fs::remove_file(&init_exe);

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!("rustup-init falhou: {stderr}");
    }

    resolve_cargo_path().ok_or_else(|| {
        anyhow!("Rust foi instalado, mas cargo.exe não foi encontrado em %USERPROFILE%\\.cargo\\bin.")
    })
}

fn fetch_github_source(
    repo_url: &str,
    install_dir: &Path,
    tx: &Sender<InstallEvent>,
    ctx: &egui::Context,
) -> Result<PathBuf> {
    let src_dir = install_dir.join("src");
    if has_git() {
        if src_dir.join(".git").is_dir() {
            emit(
                tx,
                ctx,
                InstallEvent::Log("Atualizando repositório local via git fetch...".to_string()),
            );
            let fetch_ok = Command::new("git")
                .args([
                    "-C",
                    &src_dir.to_string_lossy(),
                    "fetch",
                    "--depth",
                    "1",
                    "origin",
                    "main",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .is_ok_and(|s| s.success());
            let reset_ok = fetch_ok
                && Command::new("git")
                    .args([
                        "-C",
                        &src_dir.to_string_lossy(),
                        "reset",
                        "--hard",
                        "origin/main",
                    ])
                    .creation_flags(CREATE_NO_WINDOW)
                    .status()
                    .is_ok_and(|s| s.success());
            if reset_ok && src_dir.join("Cargo.toml").is_file() {
                return Ok(src_dir);
            }
            let _ = std::fs::remove_dir_all(&src_dir);
        } else if src_dir.exists() {
            let _ = std::fs::remove_dir_all(&src_dir);
        }

        emit(
            tx,
            ctx,
            InstallEvent::Log(format!("Clonando {repo_url} ...")),
        );
        let status = Command::new("git")
            .args([
                "clone",
                "--depth",
                "1",
                repo_url,
                &src_dir.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .context("Falha ao executar git clone")?;
        if status.status.success() && src_dir.join("Cargo.toml").is_file() {
            return Ok(src_dir);
        }
        emit(
            tx,
            ctx,
            InstallEvent::Log(
                "git clone falhou; tentando download direto em ZIP do GitHub...".to_string(),
            ),
        );
        let _ = std::fs::remove_dir_all(&src_dir);
    }

    let zip_url = github_zip_url(repo_url);
    let zip_path = install_dir.join("src.zip");
    let extract_tmp = install_dir.join("src_tmp");
    let _ = std::fs::remove_dir_all(&extract_tmp);
    let _ = std::fs::remove_dir_all(&src_dir);
    std::fs::create_dir_all(&extract_tmp)?;

    emit(
        tx,
        ctx,
        InstallEvent::Log(format!("Baixando {zip_url} ...")),
    );
    let dl = Command::new("curl.exe")
        .args(["-fsSL", &zip_url, "-o", &zip_path.to_string_lossy()])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("Falha ao baixar código-fonte do GitHub")?;
    if !dl.status.success() {
        anyhow::bail!(
            "Falha ao baixar arquivo ZIP do GitHub ({}). Verifique a URL ou sua conexão.",
            String::from_utf8_lossy(&dl.stderr).trim()
        );
    }

    emit(
        tx,
        ctx,
        InstallEvent::Log("Extraindo código-fonte...".to_string()),
    );
    let tar_out = Command::new("tar.exe")
        .args([
            "-xf",
            &zip_path.to_string_lossy(),
            "-C",
            &extract_tmp.to_string_lossy(),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("Falha ao extrair arquivo ZIP")?;
    let _ = std::fs::remove_file(&zip_path);
    if !tar_out.status.success() {
        anyhow::bail!(
            "Não foi possível extrair o código-fonte: {}",
            String::from_utf8_lossy(&tar_out.stderr)
        );
    }

    let extracted_root = locate_cargo_root(&extract_tmp).ok_or_else(|| {
        anyhow!("Cargo.toml não encontrado dentro do pacote baixado do GitHub.")
    })?;
    std::fs::rename(&extracted_root, &src_dir).context("Falha ao mover pasta src extraída")?;
    let _ = std::fs::remove_dir_all(&extract_tmp);
    Ok(src_dir)
}

fn locate_cargo_root(dir: &Path) -> Option<PathBuf> {
    if dir.join("Cargo.toml").is_file() {
        return Some(dir.to_path_buf());
    }
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() && p.join("Cargo.toml").is_file() {
            return Some(p);
        }
    }
    None
}

fn build_release_binaries(
    cargo_exe: &Path,
    src_dir: &Path,
    include_updater: bool,
    tx: &Sender<InstallEvent>,
    ctx: &egui::Context,
) -> Result<()> {
    let mut args = vec!["build", "--release", "--bin", "sharexcreen"];
    if include_updater && src_dir.join("crates").join("sxc-installer").join("src").join("updater_bin.rs").is_file() {
        args.extend(["--bin", "Updater"]);
    }
    emit(
        tx,
        ctx,
        InstallEvent::Log(format!("Executando: cargo {}", args.join(" "))),
    );

    let mut cmd = Command::new(cargo_exe);
    cmd.args(&args)
        .current_dir(src_dir)
        .env("CARGO_TERM_COLOR", "never")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);

    if let Some(bin_dir) = cargo_bin_dir() {
        let current_path = std::env::var("PATH").unwrap_or_default();
        let new_path = format!("{};{current_path}", bin_dir.display());
        cmd.env("PATH", new_path);
    }

    let mut child = cmd.spawn().context("Falha ao iniciar cargo build --release")?;

    let stdout_thread = child.stdout.take().map(|out| {
        let tx_out = tx.clone();
        let ctx_out = ctx.clone();
        std::thread::spawn(move || {
            let reader = BufReader::new(out);
            for line in reader.lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    emit(&tx_out, &ctx_out, InstallEvent::Log(line));
                }
            }
        })
    });

    let mut compiled_crates = 0u32;
    let mut saw_msvc_error = false;
    if let Some(err_stream) = child.stderr.take() {
        let reader = BufReader::new(err_stream);
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.contains("link.exe` not found")
                || (trimmed.contains("MSVC") && trimmed.contains("not found"))
            {
                saw_msvc_error = true;
            }
            if trimmed.starts_with("Compiling ") {
                compiled_crates = compiled_crates.saturating_add(1);
                let frac = (compiled_crates as f32 / 220.0).clamp(0.0, 1.0);
                emit(tx, ctx, InstallEvent::Progress(0.30 + frac * 0.55));
            } else if trimmed.starts_with("Finished ") {
                emit(tx, ctx, InstallEvent::Progress(0.85));
            }
            emit(tx, ctx, InstallEvent::Log(line));
        }
    }

    if let Some(h) = stdout_thread {
        let _ = h.join();
    }

    let status = child
        .wait()
        .context("Falha ao aguardar término do cargo build")?;
    if !status.success() {
        if saw_msvc_error {
            anyhow::bail!(
                "Compilação falhou porque o linker C++ da Microsoft (MSVC Build Tools) não está instalado. Instale o 'Desktop development with C++' via Visual Studio Build Tools e tente novamente."
            );
        }
        anyhow::bail!(
            "cargo build --release falhou com código {:?}. Abra o log para detalhes.",
            status.code()
        );
    }
    Ok(())
}
