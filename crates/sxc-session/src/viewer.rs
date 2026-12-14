use anyhow::{Context, Result};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use sxc_audio::AudioPlayer;
use sxc_codec::{CodecKind, VideoDecoder};
use sxc_core::audio_codec::decode_ima_adpcm;
use sxc_core::profiles::SharingProfile;
use sxc_core::protocol::{
    read_message, write_message, AudioPacketHeader, ControlMessage, PeerSummary, StreamQualityTier,
    VideoPacketHeader, ViewerQualityPreference, WireAudioEncoding, WireVideoCodec, MAX_FRAME_SIZE,
};
use sxc_core::telemetry::{RateTracker, StreamStats};
use sxc_vpn::{connection_path, rtt_ms, RoomTicket, VpnConfig, VpnMode, VpnNode};
use tokio::sync::mpsc;

use crate::{STREAM_TAG_AUDIO, STREAM_TAG_VIDEO};

#[derive(Debug, Clone)]
pub struct ViewerConfig {
    pub peer_name: String,
    pub ticket: String,
    pub password: String,
    pub vpn_mode: VpnMode,
    pub enable_audio_playback: bool,
    pub start_muted: bool,
    pub avatar_png: Option<Vec<u8>>,
    pub secret_key: Option<[u8; 32]>,
    pub connect_timeout: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct ViewerFrame {
    pub seq: u64,
    pub y_plane: Vec<u8>,
    pub uv_plane: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub timestamp_us: u64,
}

impl ViewerFrame {
    /// Converts the tight NV12 Y/UV planes into tightly packed RGBA8 pixels (CPU fallback/tests).
    pub fn to_rgba(&self) -> Vec<u8> {
        let w = self.width as usize;
        let h = self.height as usize;
        if w < 2 || h < 2 {
            return Vec::new();
        }
        let mut nv12 = Vec::with_capacity(self.y_plane.len() + self.uv_plane.len());
        nv12.extend_from_slice(&self.y_plane);
        nv12.extend_from_slice(&self.uv_plane);
        let mut rgba = Vec::new();
        sxc_codec::color::nv12_to_rgba(&nv12, w, h, w, &mut rgba);
        rgba
    }
}

#[derive(Debug, Clone)]
pub enum ViewerEvent {
    Connected {
        host_name: String,
        host_avatar_png: Option<Vec<u8>>,
        virtual_ip: String,
        profile: SharingProfile,
        encoder_info: String,
    },
    RosterUpdated(Vec<PeerSummary>),
    ProfileChanged(SharingProfile),
    StatsUpdated(StreamStats),
    Disconnected(String),
}

enum ViewerCommand {
    RequestKeyframe,
    ChangeProfile(SharingProfile),
    SetQualityPreference(ViewerQualityPreference),
    Stop,
}

struct EncodedVideoIn {
    header: VideoPacketHeader,
    payload: Vec<u8>,
}

pub struct ViewerSession {
    cmd_tx: mpsc::UnboundedSender<ViewerCommand>,
    event_rx: mpsc::UnboundedReceiver<ViewerEvent>,
    latest_frame: Arc<Mutex<Option<ViewerFrame>>>,
    decoded_audio_packets: Arc<AtomicU64>,
    audio_player: Arc<Mutex<Option<AudioPlayer>>>,
    task_handle: Option<tokio::task::JoinHandle<()>>,
}

impl ViewerSession {
    pub async fn connect(config: ViewerConfig) -> Result<Self> {
        let ticket = RoomTicket::decode(&config.ticket)?;
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let latest_frame = Arc::new(Mutex::new(None));
        let decoded_audio_packets = Arc::new(AtomicU64::new(0));
        let audio_player = Arc::new(Mutex::new(None));

        let lf_clone = Arc::clone(&latest_frame);
        let dap_clone = Arc::clone(&decoded_audio_packets);
        let ap_clone = Arc::clone(&audio_player);

        let task_handle = tokio::spawn(async move {
            if let Err(err) = run_viewer(
                config,
                ticket,
                cmd_rx,
                event_tx.clone(),
                lf_clone,
                dap_clone,
                ap_clone,
            )
            .await
            {
                let _ = event_tx.send(ViewerEvent::Disconnected(format!("{err:#}")));
            }
        });

        Ok(Self {
            cmd_tx,
            event_rx,
            latest_frame,
            decoded_audio_packets,
            audio_player,
            task_handle: Some(task_handle),
        })
    }

    pub fn latest_frame(&self) -> Option<ViewerFrame> {
        self.latest_frame.lock().ok().and_then(|g| g.clone())
    }

    pub fn take_frame_if_newer(&self, last_seq: u64) -> Option<ViewerFrame> {
        let mut guard = self.latest_frame.lock().ok()?;
        if guard.as_ref().is_some_and(|f| f.seq > last_seq) {
            guard.take()
        } else {
            None
        }
    }

    pub fn decoded_audio_packet_count(&self) -> u64 {
        self.decoded_audio_packets.load(Ordering::Relaxed)
    }

    pub fn set_audio_muted(&self, muted: bool) {
        if let Ok(guard) = self.audio_player.lock() {
            if let Some(player) = guard.as_ref() {
                player.set_muted(muted);
            }
        }
    }

    pub fn set_audio_volume(&self, volume: f32) {
        if let Ok(guard) = self.audio_player.lock() {
            if let Some(player) = guard.as_ref() {
                player.set_volume(volume);
            }
        }
    }

    pub fn request_keyframe(&self) {
        let _ = self.cmd_tx.send(ViewerCommand::RequestKeyframe);
    }

    pub fn set_quality_preference(&self, pref: ViewerQualityPreference) {
        let _ = self.cmd_tx.send(ViewerCommand::SetQualityPreference(pref));
    }

    pub fn change_profile(&self, profile: SharingProfile) -> Result<()> {
        profile.validate()?;
        let _ = self.cmd_tx.send(ViewerCommand::ChangeProfile(profile));
        Ok(())
    }

    pub fn try_recv_event(&mut self) -> Option<ViewerEvent> {
        self.event_rx.try_recv().ok()
    }

    pub async fn recv_event(&mut self) -> Option<ViewerEvent> {
        self.event_rx.recv().await
    }

    pub async fn stop(mut self) {
        let _ = self.cmd_tx.send(ViewerCommand::Stop);
        if let Some(h) = self.task_handle.take() {
            let _ = tokio::time::timeout(Duration::from_secs(3), h).await;
        }
        if let Ok(mut guard) = self.audio_player.lock() {
            drop(guard.take());
        }
    }
}

async fn run_viewer(
    config: ViewerConfig,
    ticket: RoomTicket,
    mut cmd_rx: mpsc::UnboundedReceiver<ViewerCommand>,
    event_tx: mpsc::UnboundedSender<ViewerEvent>,
    latest_frame: Arc<Mutex<Option<ViewerFrame>>>,
    decoded_audio_packets: Arc<AtomicU64>,
    audio_player_slot: Arc<Mutex<Option<AudioPlayer>>>,
) -> Result<()> {
    let vpn = VpnNode::bind(VpnConfig {
        peer_name: config.peer_name.clone(),
        mode: config.vpn_mode,
        enable_lan_discovery: false,
        avatar_png: config.avatar_png.clone(),
        secret_key: config.secret_key,
    })
    .await
    .context("Failed to bind viewer VpnNode")?;

    let peer = match config.connect_timeout {
        Some(timeout) => {
            match tokio::time::timeout(timeout, vpn.join_room(&ticket, &config.password)).await {
                Ok(Ok(p)) => p,
                Ok(Err(e)) => {
                    vpn.close().await;
                    return Err(e);
                }
                Err(_) => {
                    vpn.close().await;
                    return Err(anyhow::anyhow!("Tempo limite ao conectar ao host."));
                }
            }
        }
        None => match vpn.join_room(&ticket, &config.password).await {
            Ok(p) => p,
            Err(e) => {
                vpn.close().await;
                return Err(e);
            }
        },
    };
    let conn = peer.connection;
    let mut ctrl_send = peer.ctrl_send;
    let mut ctrl_recv = peer.ctrl_recv;
    let mut active_profile = peer.active_profile.clone();
    let encoder_info = peer.encoder_info.clone();

    let _ = event_tx.send(ViewerEvent::Connected {
        host_name: peer.peer_name,
        host_avatar_png: peer.avatar_png,
        virtual_ip: peer.virtual_ip.to_string(),
        profile: active_profile.clone(),
        encoder_info: encoder_info.clone(),
    });

    let _ = write_message(&mut ctrl_send, &ControlMessage::RequestKeyframe).await;

    let (dec_tx, dec_rx) = std_mpsc::sync_channel::<EncodedVideoIn>(8);
    let (decoded_tick_tx, mut decoded_tick_rx) = mpsc::unbounded_channel::<()>();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_dec = Arc::clone(&stop_flag);
    let frames_decoded = Arc::new(AtomicU64::new(0));
    let frames_decoded_worker = Arc::clone(&frames_decoded);

    let dec_thread = std::thread::Builder::new()
        .name("sxc-viewer-decode".to_string())
        .spawn(move || {
            run_video_decode_thread(
                dec_rx,
                latest_frame,
                frames_decoded_worker,
                decoded_tick_tx,
                stop_dec,
            );
        })
        .context("Failed to spawn viewer decode thread")?;

    let mut audio_init_error: Option<String> = None;
    if config.enable_audio_playback {
        match AudioPlayer::start(
            active_profile.audio.sample_rate,
            active_profile.audio.channels,
        ) {
            Ok(player) => {
                if config.start_muted {
                    player.set_muted(true);
                }
                if let Ok(mut guard) = audio_player_slot.lock() {
                    *guard = Some(player);
                }
            }
            Err(err) => {
                tracing::warn!("Viewer audio playback unavailable: {err:#}");
                audio_init_error = Some(format!("Erro áudio: {err}"));
            }
        }
    }

    let mut ping_ticker = tokio::time::interval(Duration::from_secs(1));
    let mut stats_ticker = tokio::time::interval(Duration::from_millis(500));
    let mut ping_seq = 0u64;
    let mut rate_tracker = RateTracker::new(Duration::from_secs(2));
    let mut last_rtt_ms = 0.0f32;
    let mut frames_dropped = 0u64;
    let mut last_kf_req = std::time::Instant::now();
    let mut current_tier = StreamQualityTier::High;
    let mut quality_pref = ViewerQualityPreference::Auto;
    let mut waiting_for_keyframe = true;
    let mut disconnect_reason = String::from("Sessão encerrada.");

    // Cancel-safe control channel reader task (prevents select! from corrupting frame boundaries)
    let (ctrl_msg_tx, mut ctrl_msg_rx) = mpsc::unbounded_channel::<Option<ControlMessage>>();
    let ctrl_task = tokio::spawn(async move {
        while let Ok(msg) = read_message::<_, ControlMessage>(&mut ctrl_recv).await {
            if ctrl_msg_tx.send(Some(msg)).is_err() {
                return;
            }
        }
        let _ = ctrl_msg_tx.send(None);
    });

    let (uni_video_tx, mut uni_video_rx) = mpsc::channel::<(VideoPacketHeader, Vec<u8>)>(16);
    let (uni_audio_bytes_tx, mut uni_audio_bytes_rx) = mpsc::unbounded_channel::<usize>();

    // Accept persistent ordered uni-streams from host (one stream for video, one for audio)
    let conn_uni = conn.clone();
    let stop_uni = Arc::clone(&stop_flag);
    let audio_player_uni = Arc::clone(&audio_player_slot);
    let audio_packets_uni = Arc::clone(&decoded_audio_packets);
    let uni_task = tokio::spawn(async move {
        while !stop_uni.load(Ordering::Relaxed) {
            match conn_uni.accept_uni().await {
                Ok(mut recv) => {
                    let vtx = uni_video_tx.clone();
                    let abtx = uni_audio_bytes_tx.clone();
                    let player_slot = Arc::clone(&audio_player_uni);
                    let pkt_counter = Arc::clone(&audio_packets_uni);
                    let stop_stream = Arc::clone(&stop_uni);
                    tokio::spawn(async move {
                        let mut tag = [0u8; 1];
                        if recv.read_exact(&mut tag).await.is_err() {
                            return;
                        }
                        match tag[0] {
                            STREAM_TAG_VIDEO => {
                                while !stop_stream.load(Ordering::Relaxed) {
                                    let Ok(hdr) = read_message::<_, VideoPacketHeader>(&mut recv).await else {
                                        break;
                                    };
                                    let len = hdr.payload_len as usize;
                                    if len > MAX_FRAME_SIZE {
                                        break;
                                    }
                                    let mut payload = vec![0u8; len];
                                    if recv.read_exact(&mut payload).await.is_err() {
                                        break;
                                    }
                                    if vtx.send((hdr, payload)).await.is_err() {
                                        break;
                                    }
                                }
                            }
                            STREAM_TAG_AUDIO => {
                                while !stop_stream.load(Ordering::Relaxed) {
                                    let Ok(hdr) = read_message::<_, AudioPacketHeader>(&mut recv).await else {
                                        break;
                                    };
                                    let len = hdr.payload_len as usize;
                                    if len > MAX_FRAME_SIZE {
                                        break;
                                    }
                                    let mut payload = vec![0u8; len];
                                    if recv.read_exact(&mut payload).await.is_err() {
                                        break;
                                    }
                                    pkt_counter.fetch_add(1, Ordering::Relaxed);
                                    let _ = abtx.send(len);
                                    let pcm = match hdr.encoding {
                                        WireAudioEncoding::ImaAdpcm => {
                                            decode_ima_adpcm(&payload, hdr.channels, hdr.frame_samples as usize)
                                        }
                                        WireAudioEncoding::Pcm16 => payload
                                            .as_chunks::<2>()
                                            .0
                                            .iter()
                                            .map(|c| i16::from_le_bytes(*c))
                                            .collect(),
                                    };
                                    if let Ok(guard) = player_slot.lock() {
                                        if let Some(player) = guard.as_ref() {
                                            player.push_packet(hdr.seq, pcm);
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    });
                }
                Err(_) => break,
            }
        }
    });

    loop {
        tokio::select! {
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(ViewerCommand::RequestKeyframe) => {
                        let _ = write_message(&mut ctrl_send, &ControlMessage::RequestKeyframe).await;
                    }
                    Some(ViewerCommand::ChangeProfile(p)) => {
                        let _ = write_message(&mut ctrl_send, &ControlMessage::ChangeProfile(p)).await;
                    }
                    Some(ViewerCommand::SetQualityPreference(pref)) => {
                        quality_pref = pref;
                        let conn_rtt = rtt_ms(&conn);
                        let effective_rtt = if conn_rtt > 0.0 { conn_rtt } else { last_rtt_ms };
                        let _ = write_message(
                            &mut ctrl_send,
                            &ControlMessage::ViewerQualityReport {
                                preference: quality_pref,
                                rtt_ms: effective_rtt.round() as u32,
                                dropped_frames: frames_dropped,
                            },
                        )
                        .await;
                    }
                    Some(ViewerCommand::Stop) | None => {
                        let _ = write_message(&mut ctrl_send, &ControlMessage::StopStream).await;
                        break;
                    }
                }
            }

            ctrl_ev = ctrl_msg_rx.recv() => {
                match ctrl_ev {
                    Some(Some(ControlMessage::PeerRosterUpdate { peers })) => {
                        let _ = event_tx.send(ViewerEvent::RosterUpdated(peers));
                    }
                    Some(Some(ControlMessage::ChangeProfile(p))) => {
                        active_profile = p.clone();
                        let _ = event_tx.send(ViewerEvent::ProfileChanged(p));
                    }
                    Some(Some(ControlMessage::Pong { sent_unix_ms, .. })) => {
                        let now = now_unix_ms();
                        last_rtt_ms = now.saturating_sub(sent_unix_ms) as f32;
                    }
                    Some(Some(ControlMessage::QualityTierChanged { tier, .. })) => {
                        current_tier = tier;
                        waiting_for_keyframe = true;
                    }
                    Some(Some(ControlMessage::StopStream)) => {
                        disconnect_reason = "Host encerrou o compartilhamento.".to_string();
                        break;
                    }
                    Some(Some(_)) => {}
                    Some(None) | None => {
                        disconnect_reason = "Conexão com o host foi encerrada.".to_string();
                        break;
                    }
                }
            }

            Some((hdr, payload)) = uni_video_rx.recv() => {
                // Track network byte throughput here; FPS is recorded once frames actually decode.
                rate_tracker.record_audio(payload.len());
                let is_kf = hdr.is_keyframe;
                if waiting_for_keyframe && !is_kf {
                    frames_dropped += 1;
                    if last_kf_req.elapsed() >= Duration::from_millis(1_200) {
                        last_kf_req = std::time::Instant::now();
                        let _ = write_message(&mut ctrl_send, &ControlMessage::RequestKeyframe).await;
                    }
                    continue;
                }
                match dec_tx.try_send(EncodedVideoIn { header: hdr, payload }) {
                    Ok(()) => {
                        if is_kf {
                            waiting_for_keyframe = false;
                        }
                    }
                    Err(_) => {
                        frames_dropped += 1;
                        waiting_for_keyframe = true;
                        if last_kf_req.elapsed() >= Duration::from_millis(1_200) {
                            last_kf_req = std::time::Instant::now();
                            let _ = write_message(&mut ctrl_send, &ControlMessage::RequestKeyframe).await;
                        }
                    }
                }
            }

            Some(()) = decoded_tick_rx.recv() => {
                rate_tracker.record_frame(0);
            }

            Some(audio_len) = uni_audio_bytes_rx.recv() => {
                rate_tracker.record_audio(audio_len);
            }

            _ = ping_ticker.tick() => {
                ping_seq += 1;
                let _ = write_message(&mut ctrl_send, &ControlMessage::Ping {
                    seq: ping_seq,
                    sent_unix_ms: now_unix_ms(),
                }).await;
                let conn_rtt = rtt_ms(&conn);
                let effective_rtt = if conn_rtt > 0.0 { conn_rtt } else { last_rtt_ms };
                let _ = write_message(
                    &mut ctrl_send,
                    &ControlMessage::ViewerQualityReport {
                        preference: quality_pref,
                        rtt_ms: effective_rtt.round() as u32,
                        dropped_frames: frames_dropped,
                    },
                )
                .await;
            }

            _ = stats_ticker.tick() => {
                let (fps, bitrate_kbps) = rate_tracker.snapshot();
                let conn_rtt = rtt_ms(&conn);
                let effective_rtt = if conn_rtt > 0.0 { conn_rtt } else { last_rtt_ms };
                let audio_packets = decoded_audio_packets.load(Ordering::Relaxed);
                let audio_level = audio_player_slot
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|p| p.current_level()))
                    .unwrap_or(0.0);
                let audio_status = if let Some(err) = &audio_init_error {
                    err.clone()
                } else if !config.enable_audio_playback {
                    "Áudio desativado".to_string()
                } else if audio_packets > 0 {
                    "Áudio ativo".to_string()
                } else {
                    "Aguardando áudio".to_string()
                };

                let _ = event_tx.send(ViewerEvent::StatsUpdated(StreamStats {
                    fps,
                    bitrate_kbps,
                    rtt_ms: effective_rtt,
                    frames_sent: 0,
                    frames_received: frames_decoded.load(Ordering::Relaxed),
                    frames_dropped,
                    audio_packets,
                    active_encoder: encoder_info.clone(),
                    transport_kind: connection_path(&conn).label().to_string(),
                    target_bitrate_kbps: active_profile.bitrate_kbps,
                    abr_congested: false,
                    audio_level,
                    audio_status,
                    quality_tier: match current_tier {
                        StreamQualityTier::High => "Alta".to_string(),
                        StreamQualityTier::Low => "Eco 720p".to_string(),
                    },
                }));
            }
        }
    }

    stop_flag.store(true, Ordering::SeqCst);
    ctrl_task.abort();
    uni_task.abort();
    drop(dec_tx);
    conn.close(0u32.into(), b"viewer closed");
    vpn.close().await;
    let _ = dec_thread.join();
    let _ = event_tx.send(ViewerEvent::Disconnected(disconnect_reason));
    Ok(())
}

fn run_video_decode_thread(
    rx: std_mpsc::Receiver<EncodedVideoIn>,
    latest_frame: Arc<Mutex<Option<ViewerFrame>>>,
    frames_decoded: Arc<AtomicU64>,
    decoded_tick_tx: mpsc::UnboundedSender<()>,
    stop_flag: Arc<AtomicBool>,
) {
    let mut decoder: Option<(CodecKind, u16, u16, VideoDecoder)> = None;
    let mut seq = 0u64;

    while !stop_flag.load(Ordering::Relaxed) {
        let Ok(pkt) = rx.recv_timeout(Duration::from_millis(50)) else {
            continue;
        };
        let codec_kind = match pkt.header.codec {
            WireVideoCodec::H264 => CodecKind::H264,
            WireVideoCodec::Hevc => CodecKind::Hevc,
        };

        let needs_new = decoder
            .as_ref()
            .map(|(c, w, h, _)| {
                *c != codec_kind || *w != pkt.header.width || *h != pkt.header.height
            })
            .unwrap_or(true);
        if needs_new {
            if let Ok(dec) = VideoDecoder::new(
                codec_kind,
                pkt.header.width as u32,
                pkt.header.height as u32,
                60,
            ) {
                decoder = Some((codec_kind, pkt.header.width, pkt.header.height, dec));
            }
        }

        if let Some((_, _, _, dec)) = decoder.as_mut() {
            if let Ok(frames) = dec.decode_nv12(&pkt.payload, pkt.header.timestamp_us) {
                for f in frames {
                    seq += 1;
                    frames_decoded.store(seq, Ordering::Relaxed);
                    let _ = decoded_tick_tx.send(());
                    if let Ok(mut guard) = latest_frame.lock() {
                        *guard = Some(ViewerFrame {
                            seq,
                            y_plane: f.y_plane,
                            uv_plane: f.uv_plane,
                            width: f.width,
                            height: f.height,
                            timestamp_us: f.timestamp_us,
                        });
                    }
                }
            }
        }
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
