use anyhow::{Context, Result};
use iroh::endpoint::Connection;
use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use sxc_audio::{
    find_discord_root_pid, is_discord_process_name, resolve_audio_target_pid, AudioCapturer,
};
use sxc_capture::{
    enumerate_monitors, DxgiCapturer, HighResFramePacer, ScreenCaptureSource, TestPatternCapturer,
    WindowCapturer,
};
use sxc_codec::{
    create_d3d11_dxgi_manager_for_adapter, D3dDeviceBundle, EncodedPacket, EncoderBackend,
    EncoderConfig, VideoEncoder,
};
use sxc_core::abr::{AbrObservation, AdaptiveBitrateController, ViewerTierController};
use sxc_core::audio_codec::encode_ima_adpcm;
use sxc_core::profiles::{AudioSourceMode, SharingProfile};
use sxc_core::protocol::{
    encode_frame, read_message, write_message, AudioPacketHeader, ControlMessage, PeerSummary,
    StreamQualityTier, VideoPacketHeader, ViewerQualityPreference, WireAudioEncoding,
    WireVideoCodec,
};
use sxc_core::telemetry::{RateTracker, StreamStats};
use sxc_vpn::lan::{LanBeacon, LanDiscovery, DEFAULT_LAN_PORT};
use sxc_vpn::{connection_path, rtt_ms, ConnectionPath, VpnConfig, VpnMode, VpnNode};
use tokio::sync::{mpsc, RwLock};
use tracing::{info, warn};

use crate::{STREAM_TAG_AUDIO, STREAM_TAG_VIDEO};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    Monitor(usize),
    Window {
        hwnd: isize,
        pid: u32,
        process_name: String,
        title: String,
    },
}

#[derive(Debug, Clone)]
pub struct HostConfig {
    pub peer_name: String,
    pub room_name: String,
    pub password: String,
    pub capture_target: CaptureTarget,
    pub profile: SharingProfile,
    pub force_backend: Option<EncoderBackend>,
    pub use_test_pattern: bool,
    pub vpn_mode: VpnMode,
    pub enable_lan_beacon: bool,
    pub inject_test_audio: bool,
    pub secret_key: Option<[u8; 32]>,
    pub allowed_friend_keys: Option<HashSet<[u8; 32]>>,
    pub avatar_png: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub enum HostCommand {
    UpdateProfile(SharingProfile),
    UpdateCaptureTarget(CaptureTarget),
    UpdateAllowedFriends(HashSet<[u8; 32]>),
    ViewerQualityReport {
        peer_id: u64,
        preference: ViewerQualityPreference,
        rtt_ms: u32,
        dropped_frames: u64,
    },
    RequestKeyframe,
    Stop,
}

#[derive(Debug, Clone)]
pub enum HostEvent {
    RoomReady {
        ticket: String,
        virtual_ip: String,
        encoder_info: String,
    },
    PeerConnected {
        peer_name: String,
        virtual_ip: String,
    },
    PeerDisconnected {
        peer_name: String,
    },
    StatsUpdated(StreamStats),
    ProfileUpdated(SharingProfile),
    Error(String),
}

#[derive(Clone)]
struct EncodedVideoMsg {
    tier: StreamQualityTier,
    header: VideoPacketHeader,
    payload: Vec<u8>,
}

#[derive(Clone)]
struct EncodedAudioMsg {
    header: AudioPacketHeader,
    payload: Vec<u8>,
}

type EncodedChunk = (Arc<Vec<u8>>, Arc<Vec<u8>>);

struct ConnectedViewer {
    peer_name: String,
    public_key: [u8; 32],
    virtual_ip: String,
    avatar_png: Option<Vec<u8>>,
    connection: Connection,
    ctrl_send: Arc<tokio::sync::Mutex<iroh::endpoint::SendStream>>,
    video_tx: mpsc::Sender<EncodedChunk>,
    audio_tx: mpsc::Sender<EncodedChunk>,
    assigned_tier: StreamQualityTier,
    tier_ctrl: ViewerTierController,
    dropped_frames: Arc<AtomicU64>,
    prev_host_dropped: u64,
    prev_viewer_dropped: u64,
    latest_viewer_dropped: u64,
    reported_rtt_ms: u32,
    waiting_for_keyframe: AtomicBool,
    last_kf_req_ms: AtomicU64,
    max_write_stall_ms: Arc<AtomicU64>,
}

pub struct HostSession {
    cmd_tx: mpsc::UnboundedSender<HostCommand>,
    event_rx: mpsc::UnboundedReceiver<HostEvent>,
    allowed_keys: Arc<std::sync::RwLock<Option<HashSet<[u8; 32]>>>>,
    task_handle: Option<tokio::task::JoinHandle<()>>,
}

impl HostSession {
    pub async fn start(config: HostConfig) -> Result<Self> {
        config.profile.validate()?;

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let cmd_tx_loop = cmd_tx.clone();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let allowed_keys = Arc::new(std::sync::RwLock::new(config.allowed_friend_keys.clone()));
        let allowed_clone = Arc::clone(&allowed_keys);

        let task_handle = tokio::spawn(async move {
            if let Err(err) =
                run_host(config, cmd_tx_loop, cmd_rx, event_tx.clone(), allowed_clone).await
            {
                let _ = event_tx.send(HostEvent::Error(format!("{err:#}")));
            }
        });

        Ok(Self {
            cmd_tx,
            event_rx,
            allowed_keys,
            task_handle: Some(task_handle),
        })
    }

    pub fn update_profile(&self, profile: SharingProfile) -> Result<()> {
        profile.validate()?;
        let _ = self.cmd_tx.send(HostCommand::UpdateProfile(profile));
        Ok(())
    }

    pub fn update_capture_target(&self, target: CaptureTarget) {
        let _ = self.cmd_tx.send(HostCommand::UpdateCaptureTarget(target));
    }

    pub fn update_allowed_friends(&self, allowed: HashSet<[u8; 32]>) {
        if let Ok(mut g) = self.allowed_keys.write() {
            *g = Some(allowed.clone());
        }
        let _ = self
            .cmd_tx
            .send(HostCommand::UpdateAllowedFriends(allowed));
    }

    pub fn request_keyframe(&self) {
        let _ = self.cmd_tx.send(HostCommand::RequestKeyframe);
    }

    pub fn try_recv_event(&mut self) -> Option<HostEvent> {
        self.event_rx.try_recv().ok()
    }

    pub async fn recv_event(&mut self) -> Option<HostEvent> {
        self.event_rx.recv().await
    }

    pub async fn stop(mut self) {
        let _ = self.cmd_tx.send(HostCommand::Stop);
        if let Some(h) = self.task_handle.take() {
            let _ = tokio::time::timeout(Duration::from_secs(3), h).await;
        }
    }
}

enum WorkerCommand {
    UpdateProfile(SharingProfile),
    UpdateCaptureTarget(CaptureTarget),
    SetBitrateKbps(u32),
    SetLowLayerActive(bool),
    SetLowBitrateKbps(u32),
    RequestKeyframe,
    RequestLowKeyframe,
    Stop,
}

async fn run_host(
    config: HostConfig,
    cmd_tx_loop: mpsc::UnboundedSender<HostCommand>,
    mut cmd_rx: mpsc::UnboundedReceiver<HostCommand>,
    event_tx: mpsc::UnboundedSender<HostEvent>,
    allowed_keys: Arc<std::sync::RwLock<Option<HashSet<[u8; 32]>>>>,
) -> Result<()> {
    let vpn = Arc::new(
        VpnNode::bind(VpnConfig {
            peer_name: config.peer_name.clone(),
            mode: config.vpn_mode,
            enable_lan_discovery: config.enable_lan_beacon,
            avatar_png: config.avatar_png.clone(),
            secret_key: config.secret_key,
        })
        .await
        .context("Failed to bind host VpnNode")?,
    );

    let room = vpn
        .create_room(config.room_name.clone(), config.password.clone())
        .await?;

    let (video_tx, mut video_rx) = mpsc::channel::<EncodedVideoMsg>(4);
    let (audio_tx, mut audio_rx) = mpsc::channel::<EncodedAudioMsg>(32);
    let (worker_cmd_tx, worker_cmd_rx) = std_mpsc::channel::<WorkerCommand>();
    let (encoder_info_tx, encoder_info_rx) = tokio::sync::oneshot::channel::<Result<String>>();

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_worker = Arc::clone(&stop_flag);
    let worker_profile = config.profile.clone();
    let initial_target = config.capture_target.clone();
    let force_backend = config.force_backend;
    let use_test_pattern = config.use_test_pattern;
    let inject_test_audio = config.inject_test_audio;

    let video_thread = std::thread::Builder::new()
        .name("sxc-host-video".to_string())
        .spawn(move || {
            run_video_capture_encode_thread(
                worker_profile,
                initial_target,
                force_backend,
                use_test_pattern,
                worker_cmd_rx,
                video_tx,
                encoder_info_tx,
                stop_worker,
            );
        })
        .context("Failed to spawn host video thread")?;

    let encoder_info = encoder_info_rx
        .await
        .context("Video thread exited before reporting encoder info")??;

    // Audio thread
    let audio_stop = Arc::clone(&stop_flag);
    let audio_level_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
    let audio_level_worker = Arc::clone(&audio_level_bits);
    let audio_status_slot = Arc::new(StdMutex::new(String::from("Inicializando áudio...")));
    let audio_status_worker = Arc::clone(&audio_status_slot);
    let (audio_mode_tx, audio_mode_rx) = std_mpsc::channel::<sxc_core::profiles::AudioConfig>();
    let _ = audio_mode_tx.send(config.profile.audio.clone());
    let audio_thread = std::thread::Builder::new()
        .name("sxc-host-audio".to_string())
        .spawn(move || {
            run_audio_capture_encode_thread(
                audio_mode_rx,
                audio_tx,
                inject_test_audio,
                audio_level_worker,
                audio_status_worker,
                audio_stop,
            );
        })
        .context("Failed to spawn host audio thread")?;

    let virtual_ip = vpn.virtual_ip().to_string();
    let _ = event_tx.send(HostEvent::RoomReady {
        ticket: room.ticket_string.clone(),
        virtual_ip: virtual_ip.clone(),
        encoder_info: encoder_info.clone(),
    });

    // Optional LAN beacon broadcaster
    let lan_stop = Arc::clone(&stop_flag);
    let lan_task = if config.enable_lan_beacon {
        let beacon_room = config.room_name.clone();
        let beacon_host = config.peer_name.clone();
        let beacon_ticket = room.ticket_string.clone();
        let beacon_vip = virtual_ip.clone();
        Some(tokio::spawn(async move {
            if let Ok((_, sock)) = LanDiscovery::bind(0).await {
                let target = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, DEFAULT_LAN_PORT));
                while !lan_stop.load(Ordering::Relaxed) {
                    let beacon = LanBeacon {
                        room_name: beacon_room.clone(),
                        host_name: beacon_host.clone(),
                        ticket: beacon_ticket.clone(),
                        virtual_ip: beacon_vip.clone(),
                        timestamp_ms: LanBeacon::now_ms(),
                    };
                    let _ = LanDiscovery::broadcast_beacon(&sock, target, &beacon).await;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }))
    } else {
        None
    };

    let peers: Arc<RwLock<HashMap<u64, ConnectedViewer>>> = Arc::new(RwLock::new(HashMap::new()));
    let active_profile = Arc::new(RwLock::new(config.profile.clone()));
    let mut abr = AdaptiveBitrateController::new(
        config.profile.bitrate_kbps,
        config.profile.adaptive_bitrate,
    );
    let mut abr_low = AdaptiveBitrateController::new(
        config.profile.bitrate_kbps.clamp(800, 2_000),
        config.profile.adaptive_bitrate,
    );
    let mut low_layer_active = false;
    let mut next_peer_id = 1u64;

    let mut stats_ticker = tokio::time::interval(Duration::from_millis(500));
    let host_started_at = Instant::now();
    let mut rate_tracker = RateTracker::new(Duration::from_secs(2));
    let mut frames_sent: u64 = 0;
    let mut frames_dropped: u64 = 0;
    let mut audio_packets: u64 = 0;

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(HostCommand::UpdateProfile(new_prof)) => {
                        *active_profile.write().await = new_prof.clone();
                        abr.reset(new_prof.bitrate_kbps, new_prof.adaptive_bitrate);
                        abr_low.reset(
                            new_prof.bitrate_kbps.clamp(800, 2_000),
                            new_prof.adaptive_bitrate,
                        );
                        let _ = worker_cmd_tx.send(WorkerCommand::UpdateProfile(new_prof.clone()));
                        let _ = audio_mode_tx.send(new_prof.audio.clone());
                        let _ = event_tx.send(HostEvent::ProfileUpdated(new_prof.clone()));
                        let map = peers.read().await;
                        for viewer in map.values() {
                            let ctrl = Arc::clone(&viewer.ctrl_send);
                            let p = new_prof.clone();
                            tokio::spawn(async move {
                                let mut guard = ctrl.lock().await;
                                let _ = write_message(&mut *guard, &ControlMessage::ChangeProfile(p)).await;
                            });
                        }
                    }
                    Some(HostCommand::UpdateCaptureTarget(target)) => {
                        let _ = worker_cmd_tx.send(WorkerCommand::UpdateCaptureTarget(target));
                    }
                    Some(HostCommand::UpdateAllowedFriends(new_set)) => {
                        if let Ok(mut g) = allowed_keys.write() {
                            *g = Some(new_set.clone());
                        }
                        let map = peers.read().await;
                        for viewer in map.values() {
                            if !new_set.contains(&viewer.public_key) {
                                let ctrl = Arc::clone(&viewer.ctrl_send);
                                let conn = viewer.connection.clone();
                                tokio::spawn(async move {
                                    let mut guard = ctrl.lock().await;
                                    let _ = write_message(&mut *guard, &ControlMessage::StopStream).await;
                                    conn.close(3u32.into(), b"removed from invited allowlist");
                                });
                            }
                        }
                    }
                    Some(HostCommand::ViewerQualityReport {
                        peer_id,
                        preference,
                        rtt_ms,
                        dropped_frames,
                    }) => {
                        let mut map = peers.write().await;
                        if let Some(viewer) = map.get_mut(&peer_id) {
                            viewer.reported_rtt_ms = rtt_ms;
                            viewer.latest_viewer_dropped = dropped_frames;
                            if let Some(new_tier) = viewer.tier_ctrl.set_preference(preference) {
                                viewer.assigned_tier = new_tier;
                                viewer.waiting_for_keyframe.store(true, Ordering::Relaxed);
                                let prof_snap = active_profile.read().await.clone();
                                let (w, h, fps) = tier_dimensions_and_fps(&prof_snap, new_tier);
                                let ctrl = Arc::clone(&viewer.ctrl_send);
                                tokio::spawn(async move {
                                    let mut g = ctrl.lock().await;
                                    let _ = write_message(
                                        &mut *g,
                                        &ControlMessage::QualityTierChanged {
                                            tier: new_tier,
                                            width: w as u16,
                                            height: h as u16,
                                            fps,
                                        },
                                    )
                                    .await;
                                });
                                let want_low = map.values().any(|v| v.assigned_tier == StreamQualityTier::Low);
                                if want_low != low_layer_active {
                                    low_layer_active = want_low;
                                    let _ = worker_cmd_tx.send(WorkerCommand::SetLowLayerActive(want_low));
                                }
                                match new_tier {
                                    StreamQualityTier::High => {
                                        let _ = worker_cmd_tx.send(WorkerCommand::RequestKeyframe);
                                    }
                                    StreamQualityTier::Low => {
                                        let _ = worker_cmd_tx.send(WorkerCommand::RequestLowKeyframe);
                                    }
                                }
                            }
                        }
                    }
                    Some(HostCommand::RequestKeyframe) => {
                        let _ = worker_cmd_tx.send(WorkerCommand::RequestKeyframe);
                        if low_layer_active {
                            let _ = worker_cmd_tx.send(WorkerCommand::RequestLowKeyframe);
                        }
                    }
                    Some(HostCommand::Stop) | None => {
                        break;
                    }
                }
            }

            incoming = vpn.endpoint().accept() => {
                let Some(incoming) = incoming else {
                    break;
                };
                let vpn_clone = Arc::clone(&vpn);
                let room_name = room.room_name.clone();
                let room_pass = room.password.clone();
                let enc_info = encoder_info.clone();
                let active_prof_clone = Arc::clone(&active_profile);
                let allowed_clone = Arc::clone(&allowed_keys);
                let peers_clone = Arc::clone(&peers);
                let ev_clone = event_tx.clone();
                let worker_tx_clone = worker_cmd_tx.clone();
                let cmd_tx_peer = cmd_tx_loop.clone();
                let peer_id = next_peer_id;
                next_peer_id += 1;

                tokio::spawn(async move {
                    let conn = match incoming.await {
                        Ok(c) => c,
                        Err(err) => {
                            warn!("Incoming QUIC handshake failed: {err:#}");
                            return;
                        }
                    };
                    let prof = active_prof_clone.read().await.clone();
                    let allow_guard = allowed_clone.read().ok().and_then(|g| g.clone());
                    let peer = match vpn_clone
                        .authenticate_incoming_with_allowlist(
                            conn,
                            &room_name,
                            &room_pass,
                            &prof,
                            &enc_info,
                            allow_guard.as_ref(),
                        )
                        .await
                    {
                        Ok(p) => p,
                        Err(err) => {
                            warn!("Incoming peer auth rejected/failed: {err:#}");
                            return;
                        }
                    };

                    let peer_name = peer.peer_name.clone();
                    let peer_vip = peer.virtual_ip.to_string();
                    let _ = ev_clone.send(HostEvent::PeerConnected {
                        peer_name: peer_name.clone(),
                        virtual_ip: peer_vip.clone(),
                    });
                    let _ = worker_tx_clone.send(WorkerCommand::RequestKeyframe);

                    let ctrl_send = Arc::new(tokio::sync::Mutex::new(peer.ctrl_send));
                    let mut ctrl_recv = peer.ctrl_recv;
                    let conn = peer.connection.clone();

                    // Dedicated persistent ordered uni-streams for low-latency video and continuous audio
                    let (v_tx, mut v_rx) = mpsc::channel::<EncodedChunk>(6);
                    let (a_tx, mut a_rx) = mpsc::channel::<EncodedChunk>(32);
                    let max_write_stall_ms = Arc::new(AtomicU64::new(0));
                    let v_stall = Arc::clone(&max_write_stall_ms);

                    let conn_v = conn.clone();
                    let v_task = tokio::spawn(async move {
                        if let Ok(mut uni) = conn_v.open_uni().await {
                            let _ = uni.set_priority(0);
                            if uni.write_all(&[STREAM_TAG_VIDEO]).await.is_err() {
                                return;
                            }
                            while let Some((hdr, payload)) = v_rx.recv().await {
                                let t0 = Instant::now();
                                if uni.write_all(&hdr).await.is_err()
                                    || uni.write_all(&payload).await.is_err()
                                {
                                    break;
                                }
                                let stall_ms = t0.elapsed().as_millis() as u64;
                                v_stall.fetch_max(stall_ms, Ordering::Relaxed);
                            }
                            let _ = uni.finish();
                        }
                    });

                    let conn_a = conn.clone();
                    let a_task = tokio::spawn(async move {
                        if let Ok(mut uni) = conn_a.open_uni().await {
                            let _ = uni.set_priority(50);
                            if uni.write_all(&[STREAM_TAG_AUDIO]).await.is_err() {
                                return;
                            }
                            while let Some((hdr, payload)) = a_rx.recv().await {
                                if uni.write_all(&hdr).await.is_err()
                                    || uni.write_all(&payload).await.is_err()
                                {
                                    break;
                                }
                            }
                            let _ = uni.finish();
                        }
                    });

                    peers_clone.write().await.insert(
                        peer_id,
                        ConnectedViewer {
                            peer_name: peer_name.clone(),
                            public_key: peer.public_key,
                            virtual_ip: peer_vip,
                            avatar_png: peer.avatar_png,
                            connection: conn,
                            ctrl_send: Arc::clone(&ctrl_send),
                            video_tx: v_tx,
                            audio_tx: a_tx,
                            assigned_tier: StreamQualityTier::High,
                            tier_ctrl: ViewerTierController::new(),
                            dropped_frames: Arc::new(AtomicU64::new(0)),
                            prev_host_dropped: 0,
                            prev_viewer_dropped: 0,
                            latest_viewer_dropped: 0,
                            reported_rtt_ms: 0,
                            waiting_for_keyframe: AtomicBool::new(true),
                            last_kf_req_ms: AtomicU64::new(0),
                            max_write_stall_ms,
                        },
                    );
                    broadcast_roster(&peers_clone).await;

                    while let Ok(msg) = read_message::<_, ControlMessage>(&mut ctrl_recv).await {
                        match msg {
                            ControlMessage::RequestKeyframe => {
                                let _ = worker_tx_clone.send(WorkerCommand::RequestKeyframe);
                                let _ = worker_tx_clone.send(WorkerCommand::RequestLowKeyframe);
                            }
                            ControlMessage::Ping { seq, sent_unix_ms } => {
                                let mut guard = ctrl_send.lock().await;
                                let _ = write_message(
                                    &mut *guard,
                                    &ControlMessage::Pong { seq, sent_unix_ms },
                                )
                                .await;
                            }
                            ControlMessage::ViewerQualityReport {
                                preference,
                                rtt_ms,
                                dropped_frames,
                            } => {
                                let _ = cmd_tx_peer.send(HostCommand::ViewerQualityReport {
                                    peer_id,
                                    preference,
                                    rtt_ms,
                                    dropped_frames,
                                });
                            }
                            ControlMessage::ChangeProfile(p) => {
                                if p.validate().is_ok() {
                                    let _ = cmd_tx_peer.send(HostCommand::UpdateProfile(p));
                                }
                            }
                            ControlMessage::StopStream => break,
                            _ => {}
                        }
                    }
                    v_task.abort();
                    a_task.abort();
                    peers_clone.write().await.remove(&peer_id);
                    broadcast_roster(&peers_clone).await;
                    let _ = ev_clone.send(HostEvent::PeerDisconnected { peer_name });
                });
            }

            Some(vmsg) = video_rx.recv() => {
                if vmsg.tier == StreamQualityTier::High {
                    frames_sent += 1;
                    rate_tracker.record_frame(vmsg.payload.len());
                }

                let hdr_bytes = match encode_frame(&vmsg.header) {
                    Ok(b) => b,
                    Err(_) => continue,
                };
                let payload = Arc::new(vmsg.payload);
                let hdr_arc = Arc::new(hdr_bytes);

                let map = peers.read().await;
                let mut dropped_any = false;
                let now_ms = host_started_at.elapsed().as_millis() as u64;
                for viewer in map.values() {
                    if viewer.assigned_tier != vmsg.tier {
                        continue;
                    }
                    let waiting_kf = viewer.waiting_for_keyframe.load(Ordering::Relaxed);
                    if waiting_kf && !vmsg.header.is_keyframe {
                        continue;
                    }
                    match viewer
                        .video_tx
                        .try_send((Arc::clone(&hdr_arc), Arc::clone(&payload)))
                    {
                        Ok(()) => {
                            if waiting_kf && vmsg.header.is_keyframe {
                                viewer.waiting_for_keyframe.store(false, Ordering::Relaxed);
                            }
                        }
                        Err(_) => {
                            viewer.dropped_frames.fetch_add(1, Ordering::Relaxed);
                            viewer.waiting_for_keyframe.store(true, Ordering::Relaxed);
                            dropped_any = true;
                            let prev_kf = viewer.last_kf_req_ms.load(Ordering::Relaxed);
                            if now_ms.saturating_sub(prev_kf) >= 1_200 {
                                viewer.last_kf_req_ms.store(now_ms, Ordering::Relaxed);
                                match vmsg.tier {
                                    StreamQualityTier::High => {
                                        let _ = worker_cmd_tx.send(WorkerCommand::RequestKeyframe);
                                    }
                                    StreamQualityTier::Low => {
                                        let _ =
                                            worker_cmd_tx.send(WorkerCommand::RequestLowKeyframe);
                                    }
                                }
                            }
                        }
                    }
                }
                if dropped_any {
                    frames_dropped += 1;
                }
            }

            Some(amsg) = audio_rx.recv() => {
                audio_packets += 1;
                rate_tracker.record_audio(amsg.payload.len());

                let hdr_bytes = match encode_frame(&amsg.header) {
                    Ok(b) => b,
                    Err(_) => continue,
                };
                let hdr_arc = Arc::new(hdr_bytes);
                let payload = Arc::new(amsg.payload);

                let map = peers.read().await;
                for viewer in map.values() {
                    let _ = viewer
                        .audio_tx
                        .try_send((Arc::clone(&hdr_arc), Arc::clone(&payload)));
                }
            }

            _ = stats_ticker.tick() => {
                let (fps, bitrate_kbps) = rate_tracker.snapshot();
                let mut avg_rtt = 0.0f32;
                let mut transport = String::from("Aguardando peers");
                let roster = build_roster_snapshot(&peers, &mut avg_rtt, &mut transport).await;
                if !roster.is_empty() {
                    let msg = ControlMessage::PeerRosterUpdate { peers: roster.clone() };
                    let map = peers.read().await;
                    for v in map.values() {
                        let ctrl = Arc::clone(&v.ctrl_send);
                        let m = msg.clone();
                        tokio::spawn(async move {
                            let mut g = ctrl.lock().await;
                            let _ = write_message(&mut *g, &m).await;
                        });
                    }
                }

                let prof_snap = active_profile.read().await.clone();
                let mut high_count = 0usize;
                let mut high_drops = 0u64;
                let mut high_max_rtt = 0u32;
                let mut all_high_relay = true;
                let mut low_count = 0usize;
                let mut low_drops = 0u64;
                let mut low_max_rtt = 0u32;
                let mut all_low_relay = true;
                let mut req_high_kf = false;
                let mut req_low_kf = false;
                let mut want_low_layer = false;

                {
                    let mut map = peers.write().await;
                    for viewer in map.values_mut() {
                        let cur_host_drop = viewer.dropped_frames.load(Ordering::Relaxed);
                        let host_delta = cur_host_drop.saturating_sub(viewer.prev_host_dropped);
                        viewer.prev_host_dropped = cur_host_drop;

                        let cur_vw_drop = viewer.latest_viewer_dropped;
                        let vw_delta = cur_vw_drop.saturating_sub(viewer.prev_viewer_dropped);
                        viewer.prev_viewer_dropped = cur_vw_drop;

                        let drop_delta = host_delta.saturating_add(vw_delta);
                        let link_rtt = (rtt_ms(&viewer.connection).round() as u32)
                            .max(viewer.reported_rtt_ms);
                        let is_relay =
                            connection_path(&viewer.connection) == ConnectionPath::RelayEncrypted;
                        let stall_ms = viewer.max_write_stall_ms.swap(0, Ordering::Relaxed);
                        let stall_drops: u64 = if stall_ms >= 200 {
                            2
                        } else if stall_ms >= 120 {
                            1
                        } else {
                            0
                        };

                        if let Some(new_tier) = viewer
                            .tier_ctrl
                            .observe_with_link(drop_delta, link_rtt, stall_ms, is_relay)
                        {
                            viewer.assigned_tier = new_tier;
                            viewer.waiting_for_keyframe.store(true, Ordering::Relaxed);
                            let (w, h, tfps) = tier_dimensions_and_fps(&prof_snap, new_tier);
                            let ctrl = Arc::clone(&viewer.ctrl_send);
                            tokio::spawn(async move {
                                let mut g = ctrl.lock().await;
                                let _ = write_message(
                                    &mut *g,
                                    &ControlMessage::QualityTierChanged {
                                        tier: new_tier,
                                        width: w as u16,
                                        height: h as u16,
                                        fps: tfps,
                                    },
                                )
                                .await;
                            });
                            match new_tier {
                                StreamQualityTier::High => req_high_kf = true,
                                StreamQualityTier::Low => req_low_kf = true,
                            }
                        }

                        match viewer.assigned_tier {
                            StreamQualityTier::High => {
                                high_count += 1;
                                high_drops += drop_delta + stall_drops;
                                high_max_rtt = high_max_rtt.max(link_rtt);
                                all_high_relay &= is_relay;
                            }
                            StreamQualityTier::Low => {
                                want_low_layer = true;
                                low_count += 1;
                                low_drops += drop_delta + stall_drops;
                                low_max_rtt = low_max_rtt.max(link_rtt);
                                all_low_relay &= is_relay;
                            }
                        }
                    }
                }

                if want_low_layer != low_layer_active {
                    low_layer_active = want_low_layer;
                    let _ = worker_cmd_tx.send(WorkerCommand::SetLowLayerActive(want_low_layer));
                }
                if req_high_kf {
                    let _ = worker_cmd_tx.send(WorkerCommand::RequestKeyframe);
                }
                if req_low_kf {
                    let _ = worker_cmd_tx.send(WorkerCommand::RequestLowKeyframe);
                }

                if let Some(capped_kbps) = abr.set_ceiling(if high_count > 0 && all_high_relay {
                    Some(4_500)
                } else {
                    None
                }) {
                    let _ = worker_cmd_tx.send(WorkerCommand::SetBitrateKbps(capped_kbps));
                }
                if let Some(capped_low) = abr_low.set_ceiling(if low_count > 0 && all_low_relay {
                    Some(1_600)
                } else {
                    None
                }) {
                    let _ = worker_cmd_tx.send(WorkerCommand::SetLowBitrateKbps(capped_low));
                }

                if let Some(new_kbps) = abr.observe(AbrObservation {
                    dropped_frames_delta: high_drops,
                    max_rtt_ms: high_max_rtt,
                    viewer_count: high_count,
                }) {
                    let _ = worker_cmd_tx.send(WorkerCommand::SetBitrateKbps(new_kbps));
                }
                if let Some(new_low_kbps) = abr_low.observe(AbrObservation {
                    dropped_frames_delta: low_drops,
                    max_rtt_ms: low_max_rtt,
                    viewer_count: low_count,
                }) {
                    let _ = worker_cmd_tx.send(WorkerCommand::SetLowBitrateKbps(new_low_kbps));
                }

                let abr_state = abr.state();
                let audio_level = f32::from_bits(audio_level_bits.load(Ordering::Relaxed));
                let audio_status = audio_status_slot
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_default();

                let _ = event_tx.send(HostEvent::StatsUpdated(StreamStats {
                    fps,
                    bitrate_kbps,
                    rtt_ms: avg_rtt,
                    frames_sent,
                    frames_received: 0,
                    frames_dropped,
                    audio_packets,
                    active_encoder: encoder_info.clone(),
                    transport_kind: transport,
                    target_bitrate_kbps: abr_state.target_bitrate_kbps,
                    abr_congested: abr_state.congested,
                    audio_level,
                    audio_status,
                    quality_tier: if low_layer_active {
                        "Dual (Alta + Eco)".to_string()
                    } else {
                        "Alta".to_string()
                    },
                }));
            }
        }
    }

    stop_flag.store(true, Ordering::SeqCst);
    let _ = worker_cmd_tx.send(WorkerCommand::Stop);
    if let Some(t) = lan_task {
        t.abort();
    }
    let map = peers.read().await;
    for v in map.values() {
        let mut g = v.ctrl_send.lock().await;
        let _ = write_message(&mut *g, &ControlMessage::StopStream).await;
        v.connection.close(0u32.into(), b"host stopped");
    }
    drop(map);

    if let Ok(v) = Arc::try_unwrap(vpn) {
        v.close().await;
    }
    let _ = video_thread.join();
    let _ = audio_thread.join();
    Ok(())
}

async fn build_roster_snapshot(
    peers: &RwLock<HashMap<u64, ConnectedViewer>>,
    avg_rtt: &mut f32,
    transport: &mut String,
) -> Vec<PeerSummary> {
    let map = peers.read().await;
    let mut roster = Vec::with_capacity(map.len());
    for v in map.values() {
        let r = rtt_ms(&v.connection);
        let p = connection_path(&v.connection);
        *avg_rtt = r;
        *transport = p.label().to_string();
        roster.push(PeerSummary {
            peer_name: v.peer_name.clone(),
            virtual_ip: v.virtual_ip.clone(),
            rtt_ms: r.round() as u32,
            transport: transport.clone(),
            avatar_png: v.avatar_png.clone(),
        });
    }
    roster
}

async fn broadcast_roster(peers: &RwLock<HashMap<u64, ConnectedViewer>>) {
    let mut avg_rtt = 0.0f32;
    let mut transport = String::new();
    let roster = build_roster_snapshot(peers, &mut avg_rtt, &mut transport).await;
    if roster.is_empty() {
        return;
    }
    let msg = ControlMessage::PeerRosterUpdate { peers: roster };
    let map = peers.read().await;
    for v in map.values() {
        let ctrl = Arc::clone(&v.ctrl_send);
        let m = msg.clone();
        tokio::spawn(async move {
            let mut g = ctrl.lock().await;
            let _ = write_message(&mut *g, &m).await;
        });
    }
}

struct OpenedCapture {
    source: Box<dyn ScreenCaptureSource>,
    d3d_bundle: Option<Arc<D3dDeviceBundle>>,
    adapter_index: Option<u32>,
}

fn open_capture_source(
    target: &CaptureTarget,
    profile: &SharingProfile,
    use_test_pattern: bool,
    existing_d3d: Option<(&Arc<D3dDeviceBundle>, Option<u32>)>,
) -> Result<OpenedCapture> {
    if use_test_pattern {
        let (w, h) = profile.resolution.resolve(640, 360);
        return Ok(OpenedCapture {
            source: Box::new(TestPatternCapturer::new(w, h, profile.fps)),
            d3d_bundle: None,
            adapter_index: None,
        });
    }
    match target {
        CaptureTarget::Monitor(monitor_index) => {
            let mons = enumerate_monitors()?;
            if mons.is_empty() {
                return Err(anyhow::anyhow!("Nenhum monitor ativo encontrado."));
            }
            let mon = mons
                .get(*monitor_index)
                .or_else(|| mons.iter().find(|m| m.is_primary))
                .unwrap_or(&mons[0])
                .clone();

            let d3d = match existing_d3d {
                Some((bundle, prev_idx)) if prev_idx == Some(mon.adapter_index) => {
                    Some(Arc::clone(bundle))
                }
                _ => create_d3d11_dxgi_manager_for_adapter(Some(mon.adapter_index))
                    .ok()
                    .map(Arc::new),
            };
            if let Some(bundle) = &d3d {
                if let Ok(dxgi) = DxgiCapturer::open_on_device(
                    mon.clone(),
                    bundle.device.clone(),
                    bundle.context.clone(),
                ) {
                    return Ok(OpenedCapture {
                        source: Box::new(dxgi),
                        d3d_bundle: d3d,
                        adapter_index: Some(mon.adapter_index),
                    });
                }
            }
            Ok(OpenedCapture {
                source: Box::new(DxgiCapturer::open(mon)?),
                d3d_bundle: None,
                adapter_index: None,
            })
        }
        CaptureTarget::Window { hwnd, .. } => {
            let d3d = match existing_d3d {
                Some((bundle, None)) => Some(Arc::clone(bundle)),
                _ => create_d3d11_dxgi_manager_for_adapter(None)
                    .ok()
                    .map(Arc::new),
            };
            if let Some(bundle) = &d3d {
                if let Ok(win) = WindowCapturer::open_on_device(
                    *hwnd,
                    bundle.device.clone(),
                    bundle.context.clone(),
                ) {
                    return Ok(OpenedCapture {
                        source: Box::new(win),
                        d3d_bundle: d3d,
                        adapter_index: None,
                    });
                }
            }
            Ok(OpenedCapture {
                source: Box::new(WindowCapturer::open(*hwnd)?),
                d3d_bundle: None,
                adapter_index: None,
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn push_encoded_video_packets(
    packets: Vec<EncodedPacket>,
    tier: StreamQualityTier,
    width: u32,
    height: u32,
    seq: &mut u64,
    last_kf_at: &mut Instant,
    force_kf: &mut bool,
    video_tx: &mpsc::Sender<EncodedVideoMsg>,
) {
    if !packets.is_empty() {
        *force_kf = false;
    }
    for pkt in packets {
        if pkt.is_keyframe {
            *last_kf_at = Instant::now();
        }
        let wire_codec = match pkt.codec {
            sxc_codec::CodecKind::H264 => WireVideoCodec::H264,
            sxc_codec::CodecKind::Hevc => WireVideoCodec::Hevc,
        };
        let msg = EncodedVideoMsg {
            tier,
            header: VideoPacketHeader {
                seq: *seq,
                timestamp_us: pkt.timestamp_us,
                codec: wire_codec,
                width: width as u16,
                height: height as u16,
                is_keyframe: pkt.is_keyframe,
                payload_len: pkt.data.len() as u32,
            },
            payload: pkt.data,
        };
        *seq += 1;
        let _ = video_tx.try_send(msg);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_video_capture_encode_thread(
    mut profile: SharingProfile,
    capture_target: CaptureTarget,
    force_backend: Option<EncoderBackend>,
    use_test_pattern: bool,
    cmd_rx: std_mpsc::Receiver<WorkerCommand>,
    video_tx: mpsc::Sender<EncodedVideoMsg>,
    encoder_info_tx: tokio::sync::oneshot::Sender<Result<String>>,
    stop_flag: Arc<AtomicBool>,
) {
    let opened = match open_capture_source(&capture_target, &profile, use_test_pattern, None) {
        Ok(c) => c,
        Err(err) => {
            let _ = encoder_info_tx.send(Err(err));
            return;
        }
    };
    let mut capturer = opened.source;
    let mut d3d_bundle = opened.d3d_bundle;
    let mut adapter_index = opened.adapter_index;

    let (mut src_w, mut src_h) = capturer.dimensions();
    let (mut enc_w, mut enc_h) = profile.resolution.resolve(src_w, src_h);

    let mut encoder = match VideoEncoder::new_with_d3d(
        EncoderConfig {
            width: enc_w,
            height: enc_h,
            fps: profile.fps,
            bitrate_kbps: profile.bitrate_kbps,
            max_bitrate_kbps: profile.max_bitrate_kbps,
            keyframe_interval_secs: profile.keyframe_interval_secs,
            low_latency: profile.low_latency,
            rate_control: profile.rate_control,
            codec_pref: profile.codec,
            force_backend,
        },
        d3d_bundle.clone(),
    ) {
        Ok(e) => e,
        Err(err) => {
            let _ = encoder_info_tx.send(Err(err));
            return;
        }
    };

    let mut gpu_zero_copy_enabled = capturer.supports_gpu_capture() && encoder.supports_d3d11_input();
    let zero_copy_tag = if gpu_zero_copy_enabled {
        " • GPU Zero-Copy"
    } else {
        ""
    };
    let info_label = format!(
        "{} ({} {}){zero_copy_tag}",
        encoder.active_info().friendly_name,
        encoder.active_info().backend.label(),
        encoder.active_info().codec.label()
    );
    let _ = encoder_info_tx.send(Ok(info_label));

    let mut seq = 0u64;
    let mut low_seq = 0u64;
    let mut force_kf = true;
    let mut force_low_kf = true;
    let mut last_kf_at = Instant::now();
    let mut last_low_kf_at = Instant::now();
    let mut low_encoder: Option<(u32, u32, u32, VideoEncoder)> = None;
    let mut low_frame_skip_counter = 0u64;
    let mut last_encoded_at = Instant::now() - Duration::from_secs(1);
    let mut pacer = HighResFramePacer::new(profile.fps);

    while !stop_flag.load(Ordering::Relaxed) {
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                WorkerCommand::Stop => return,
                WorkerCommand::RequestKeyframe => {
                    force_kf = true;
                }
                WorkerCommand::RequestLowKeyframe => {
                    force_low_kf = true;
                }
                WorkerCommand::SetLowLayerActive(active) => {
                    if active {
                        if low_encoder.is_none() {
                            let (lw, lh, lfps, lkbps) =
                                compute_low_layer_params(enc_w, enc_h, &profile);
                            if let Ok(enc) = VideoEncoder::new_with_d3d(
                                EncoderConfig {
                                    width: lw,
                                    height: lh,
                                    fps: lfps,
                                    bitrate_kbps: lkbps,
                                    max_bitrate_kbps: lkbps,
                                    keyframe_interval_secs: 1,
                                    low_latency: true,
                                    rate_control: profile.rate_control,
                                    codec_pref: profile.codec,
                                    force_backend,
                                },
                                d3d_bundle.clone(),
                            ) {
                                low_encoder = Some((lw, lh, lfps, enc));
                                force_low_kf = true;
                            }
                        }
                    } else {
                        low_encoder = None;
                    }
                }
                WorkerCommand::SetLowBitrateKbps(kbps) => {
                    if let Some((_, _, _, low_enc)) = low_encoder.as_mut() {
                        let _ = low_enc.set_bitrate_kbps(kbps);
                    }
                }
                WorkerCommand::UpdateCaptureTarget(new_target) => {
                    let prev_d3d_pair = d3d_bundle.as_ref().map(|b| (b, adapter_index));
                    if let Ok(new_cap) =
                        open_capture_source(&new_target, &profile, use_test_pattern, prev_d3d_pair)
                    {
                        let d3d_changed = match (&d3d_bundle, &new_cap.d3d_bundle) {
                            (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
                            (None, None) => false,
                            _ => true,
                        };
                        capturer = new_cap.source;
                        d3d_bundle = new_cap.d3d_bundle;
                        adapter_index = new_cap.adapter_index;

                        let (nsw, nsh) = capturer.dimensions();
                        src_w = nsw;
                        src_h = nsh;
                        let (nw, nh) = profile.resolution.resolve(src_w, src_h);
                        if nw != enc_w || nh != enc_h || d3d_changed {
                            enc_w = nw;
                            enc_h = nh;
                            if let Ok(new_enc) = VideoEncoder::new_with_d3d(
                                EncoderConfig {
                                    width: enc_w,
                                    height: enc_h,
                                    fps: profile.fps,
                                    bitrate_kbps: profile.bitrate_kbps,
                                    max_bitrate_kbps: profile.max_bitrate_kbps,
                                    keyframe_interval_secs: profile.keyframe_interval_secs,
                                    low_latency: profile.low_latency,
                                    rate_control: profile.rate_control,
                                    codec_pref: profile.codec,
                                    force_backend,
                                },
                                d3d_bundle.clone(),
                            ) {
                                encoder = new_enc;
                            }
                            if low_encoder.is_some() && d3d_changed {
                                let (lw, lh, lfps, lkbps) =
                                    compute_low_layer_params(enc_w, enc_h, &profile);
                                if let Ok(new_low) = VideoEncoder::new_with_d3d(
                                    EncoderConfig {
                                        width: lw,
                                        height: lh,
                                        fps: lfps,
                                        bitrate_kbps: lkbps,
                                        max_bitrate_kbps: lkbps,
                                        keyframe_interval_secs: 1,
                                        low_latency: true,
                                        rate_control: profile.rate_control,
                                        codec_pref: profile.codec,
                                        force_backend,
                                    },
                                    d3d_bundle.clone(),
                                ) {
                                    low_encoder = Some((lw, lh, lfps, new_low));
                                }
                            }
                        }
                        gpu_zero_copy_enabled =
                            capturer.supports_gpu_capture() && encoder.supports_d3d11_input();
                        force_kf = true;
                        force_low_kf = true;
                    }
                }
                WorkerCommand::SetBitrateKbps(kbps) => {
                    let _ = encoder.set_bitrate_kbps(kbps);
                }
                WorkerCommand::UpdateProfile(new_prof) => {
                    profile = new_prof;
                    pacer.set_fps(profile.fps);
                    let (nw, nh) = profile.resolution.resolve(src_w, src_h);
                    enc_w = nw;
                    enc_h = nh;
                    if let Ok(new_enc) = VideoEncoder::new_with_d3d(
                        EncoderConfig {
                            width: enc_w,
                            height: enc_h,
                            fps: profile.fps,
                            bitrate_kbps: profile.bitrate_kbps,
                            max_bitrate_kbps: profile.max_bitrate_kbps,
                            keyframe_interval_secs: profile.keyframe_interval_secs,
                            low_latency: profile.low_latency,
                            rate_control: profile.rate_control,
                            codec_pref: profile.codec,
                            force_backend,
                        },
                        d3d_bundle.clone(),
                    ) {
                        encoder = new_enc;
                        gpu_zero_copy_enabled =
                            capturer.supports_gpu_capture() && encoder.supports_d3d11_input();
                        force_kf = true;
                    }
                    if low_encoder.is_some() {
                        let (lw, lh, lfps, lkbps) =
                            compute_low_layer_params(enc_w, enc_h, &profile);
                        if let Ok(new_low) = VideoEncoder::new_with_d3d(
                            EncoderConfig {
                                width: lw,
                                height: lh,
                                fps: lfps,
                                bitrate_kbps: lkbps,
                                max_bitrate_kbps: lkbps,
                                keyframe_interval_secs: 1,
                                low_latency: true,
                                rate_control: profile.rate_control,
                                codec_pref: profile.codec,
                                force_backend,
                            },
                            d3d_bundle.clone(),
                        ) {
                            low_encoder = Some((lw, lh, lfps, new_low));
                            force_low_kf = true;
                        }
                    }
                }
            }
        }

        let cap_timeout_ms = pacer.capture_timeout_ms();

        if gpu_zero_copy_enabled && capturer.supports_gpu_capture() && encoder.supports_d3d11_input() {
            match capturer.next_gpu_frame(cap_timeout_ms) {
                Ok(Some(gpu_frame)) => {
                    if last_kf_at.elapsed()
                        >= Duration::from_secs(profile.keyframe_interval_secs.max(1) as u64)
                    {
                        force_kf = true;
                    }
                    if gpu_frame.is_duplicate
                        && !force_kf
                        && last_encoded_at.elapsed() < Duration::from_millis(66)
                    {
                        pacer.wait_next_frame();
                        continue;
                    }
                    last_encoded_at = Instant::now();
                    match encoder.encode_d3d11_texture(
                        &gpu_frame.texture,
                        gpu_frame.width,
                        gpu_frame.height,
                        gpu_frame.sdr_white_multiplier,
                        gpu_frame.timestamp_us,
                        force_kf,
                    ) {
                        Ok(packets) => {
                            push_encoded_video_packets(
                                packets,
                                StreamQualityTier::High,
                                enc_w,
                                enc_h,
                                &mut seq,
                                &mut last_kf_at,
                                &mut force_kf,
                                &video_tx,
                            );
                        }
                        Err(err) => {
                            warn!("GPU Zero-Copy encode failed, falling back to CPU path: {err:#}");
                            gpu_zero_copy_enabled = false;
                        }
                    }

                    // On-demand Low Simulcast layer on GPU (reuses HDR-tonemapped SDR texture with 0% CPU pixel work)
                    if gpu_zero_copy_enabled {
                        if let Some((lw, lh, lfps, low_enc)) = low_encoder.as_mut() {
                            low_frame_skip_counter += 1;
                            let stride = (profile.fps / (*lfps).max(1)).max(1) as u64;
                            if low_frame_skip_counter.is_multiple_of(stride) || force_low_kf {
                                if last_low_kf_at.elapsed() >= Duration::from_secs(2) {
                                    force_low_kf = true;
                                }
                                let low_src = encoder
                                    .last_sdr_texture()
                                    .unwrap_or_else(|| gpu_frame.texture.clone());
                                if low_enc.supports_d3d11_input() {
                                    if let Ok(packets) = low_enc.encode_d3d11_texture(
                                        &low_src,
                                        gpu_frame.width,
                                        gpu_frame.height,
                                        gpu_frame.sdr_white_multiplier,
                                        gpu_frame.timestamp_us,
                                        force_low_kf,
                                    ) {
                                        push_encoded_video_packets(
                                            packets,
                                            StreamQualityTier::Low,
                                            *lw,
                                            *lh,
                                            &mut low_seq,
                                            &mut last_low_kf_at,
                                            &mut force_low_kf,
                                            &video_tx,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    warn!("GPU screen capture error: {err:#}");
                }
            }
        } else {
            match capturer.next_frame(cap_timeout_ms) {
                Ok(Some(frame)) => {
                    if last_kf_at.elapsed()
                        >= Duration::from_secs(profile.keyframe_interval_secs.max(1) as u64)
                    {
                        force_kf = true;
                    }
                    if frame.is_duplicate
                        && !force_kf
                        && last_encoded_at.elapsed() < Duration::from_millis(66)
                    {
                        pacer.wait_next_frame();
                        continue;
                    }
                    last_encoded_at = Instant::now();
                    match encoder.encode_bgra(
                        &frame.bgra,
                        frame.width,
                        frame.height,
                        frame.timestamp_us,
                        force_kf,
                    ) {
                        Ok(packets) => {
                            push_encoded_video_packets(
                                packets,
                                StreamQualityTier::High,
                                enc_w,
                                enc_h,
                                &mut seq,
                                &mut last_kf_at,
                                &mut force_kf,
                                &video_tx,
                            );
                        }
                        Err(err) => {
                            warn!("Video encode error: {err:#}");
                        }
                    }

                    // On-demand Low simulcast layer (only encodes when at least one viewer is on Low tier)
                    if let Some((lw, lh, lfps, low_enc)) = low_encoder.as_mut() {
                        low_frame_skip_counter += 1;
                        let stride = (profile.fps / (*lfps).max(1)).max(1) as u64;
                        if low_frame_skip_counter.is_multiple_of(stride) || force_low_kf {
                            if last_low_kf_at.elapsed() >= Duration::from_secs(2) {
                                force_low_kf = true;
                            }
                            if let Ok(packets) = low_enc.encode_bgra(
                                &frame.bgra,
                                frame.width,
                                frame.height,
                                frame.timestamp_us,
                                force_low_kf,
                            ) {
                                push_encoded_video_packets(
                                    packets,
                                    StreamQualityTier::Low,
                                    *lw,
                                    *lh,
                                    &mut low_seq,
                                    &mut last_low_kf_at,
                                    &mut force_low_kf,
                                    &video_tx,
                                );
                            }
                        }
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    warn!("Screen capture error: {err:#}");
                }
            }
        }

        pacer.wait_next_frame();
    }
}

fn run_audio_capture_encode_thread(
    mode_rx: std_mpsc::Receiver<sxc_core::profiles::AudioConfig>,
    audio_tx: mpsc::Sender<EncodedAudioMsg>,
    inject_test_audio: bool,
    audio_level_bits: Arc<AtomicU32>,
    audio_status_slot: Arc<StdMutex<String>>,
    stop_flag: Arc<AtomicBool>,
) {
    let mut current_cfg = mode_rx.recv().unwrap_or_default();
    let (mut capturer, initial_status) = open_audio_capturer(&current_cfg, inject_test_audio);
    if let Ok(mut g) = audio_status_slot.lock() {
        *g = initial_status;
    }
    let mut seq = 0u64;
    let started_at = Instant::now();

    while !stop_flag.load(Ordering::Relaxed) {
        while let Ok(new_cfg) = mode_rx.try_recv() {
            if new_cfg != current_cfg {
                current_cfg = new_cfg;
                let (new_cap, new_status) = open_audio_capturer(&current_cfg, inject_test_audio);
                capturer = new_cap;
                if let Ok(mut g) = audio_status_slot.lock() {
                    *g = new_status;
                }
                if capturer.is_none() {
                    audio_level_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
                }
            }
        }

        if inject_test_audio && !matches!(current_cfg.mode, AudioSourceMode::Muted) {
            audio_level_bits.store(0.55f32.to_bits(), Ordering::Relaxed);
            let frames = (current_cfg.sample_rate as usize) / 50;
            let ch = current_cfg.channels as usize;
            let mut pcm = Vec::with_capacity(frames * ch);
            for i in 0..frames {
                let t = (seq as usize * frames + i) as f64 / current_cfg.sample_rate as f64;
                let sample = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 8_000.0) as i16;
                for _ in 0..ch {
                    pcm.push(sample);
                }
            }
            let payload = if current_cfg.use_adpcm {
                encode_ima_adpcm(&pcm, current_cfg.channels)
            } else {
                pcm.iter().flat_map(|s| s.to_le_bytes()).collect()
            };
            let encoding = if current_cfg.use_adpcm {
                WireAudioEncoding::ImaAdpcm
            } else {
                WireAudioEncoding::Pcm16
            };
            let _ = audio_tx.try_send(EncodedAudioMsg {
                header: AudioPacketHeader {
                    seq,
                    timestamp_us: started_at.elapsed().as_micros() as u64,
                    encoding,
                    sample_rate: current_cfg.sample_rate,
                    channels: current_cfg.channels,
                    frame_samples: frames as u32,
                    payload_len: payload.len() as u32,
                },
                payload,
            });
            seq += 1;
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }

        if let Some(cap) = &capturer {
            audio_level_bits.store(cap.current_level().to_bits(), Ordering::Relaxed);
            if let Some(chunk) = cap.try_recv() {
                let frames = (chunk.pcm_i16.len() / (chunk.channels as usize)) as u32;
                let payload = if current_cfg.use_adpcm {
                    encode_ima_adpcm(&chunk.pcm_i16, chunk.channels)
                } else {
                    chunk.pcm_i16.iter().flat_map(|s| s.to_le_bytes()).collect()
                };
                let encoding = if current_cfg.use_adpcm {
                    WireAudioEncoding::ImaAdpcm
                } else {
                    WireAudioEncoding::Pcm16
                };
                let _ = audio_tx.try_send(EncodedAudioMsg {
                    header: AudioPacketHeader {
                        seq,
                        timestamp_us: chunk.timestamp_us,
                        encoding,
                        sample_rate: chunk.sample_rate,
                        channels: chunk.channels,
                        frame_samples: frames,
                        payload_len: payload.len() as u32,
                    },
                    payload,
                });
                seq += 1;
                continue;
            }
        } else {
            audio_level_bits.store(0.0f32.to_bits(), Ordering::Relaxed);
        }

        std::thread::sleep(Duration::from_millis(5));
    }
}

fn tier_dimensions_and_fps(profile: &SharingProfile, tier: StreamQualityTier) -> (u32, u32, u32) {
    let (hw, hh) = profile.resolution.resolve(1920, 1080);
    match tier {
        StreamQualityTier::High => (hw, hh, profile.fps),
        StreamQualityTier::Low => {
            let (lw, lh, lfps, _) = compute_low_layer_params(hw, hh, profile);
            (lw, lh, lfps)
        }
    }
}

fn compute_low_layer_params(enc_w: u32, enc_h: u32, profile: &SharingProfile) -> (u32, u32, u32, u32) {
    let scale = (1280.0 / enc_w.max(64) as f32)
        .min(720.0 / enc_h.max(64) as f32)
        .min(1.0);
    let lw = (((enc_w as f32) * scale) as u32 & !1).max(64);
    let lh = (((enc_h as f32) * scale) as u32 & !1).max(64);
    let lfps = profile.fps.clamp(15, 30);
    let lkbps = profile.bitrate_kbps.clamp(800, 2_000);
    (lw, lh, lfps, lkbps)
}

fn open_audio_capturer(
    cfg: &sxc_core::profiles::AudioConfig,
    inject_test_audio: bool,
) -> (Option<AudioCapturer>, String) {
    if inject_test_audio {
        return (None, "Áudio de teste (440 Hz)".to_string());
    }
    match &cfg.mode {
        AudioSourceMode::Muted => (None, "Transmissão muda".to_string()),
        AudioSourceMode::Desktop => {
            if cfg.exclude_discord_audio {
                if let Some(discord_pid) = find_discord_root_pid() {
                    match AudioCapturer::start_desktop_loopback_excluding_process(
                        discord_pid,
                        cfg.sample_rate,
                        cfg.channels,
                    ) {
                        Ok(c) => {
                            info!(
                                "Audio capture started: Desktop loopback (excluding Discord tree PID {discord_pid})"
                            );
                            return (Some(c), "Desktop (Discord isolado)".to_string());
                        }
                        Err(err) => {
                            warn!(
                                "Discord exclusion loopback failed ({err:#}); falling back to standard desktop loopback"
                            );
                        }
                    }
                }
            }
            match AudioCapturer::start_desktop_loopback(cfg.sample_rate, cfg.channels) {
                Ok(c) => {
                    info!("Audio capture started: Desktop loopback");
                    (Some(c), "Desktop".to_string())
                }
                Err(err) => {
                    warn!("Desktop audio loopback unavailable ({err:#}); continuing video-only");
                    (None, "Áudio indisponível".to_string())
                }
            }
        }
        AudioSourceMode::Process { pid, name } => {
            if cfg.exclude_discord_audio && is_discord_process_name(name) {
                info!("Discord audio protection active: muted audio for '{name}' (PID {pid})");
                return (None, "Discord isolado (mudo)".to_string());
            }
            let target_pid = resolve_audio_target_pid(*pid, name);
            match AudioCapturer::start_process_loopback(target_pid, true, cfg.sample_rate, cfg.channels) {
                Ok(c) => {
                    info!(
                        "Audio capture started: Process '{name}' (window PID {pid}, target tree PID {target_pid})"
                    );
                    (Some(c), format!("App: {name}"))
                }
                Err(err) => {
                    warn!(
                        "Process loopback for '{name}' (window PID {pid}, target PID {target_pid}) failed ({err:#}); continuing video-only"
                    );
                    (None, format!("Falha áudio ({name})"))
                }
            }
        }
    }
}
