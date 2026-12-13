use anyhow::{anyhow, Context, Result};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::Instant;
use windows::core::{implement, Interface, Ref, HRESULT};
use windows::Win32::Foundation::{CloseHandle, HANDLE, RPC_E_CHANGED_MODE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    eConsole, eRender, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IAgileObject, IAgileObject_Impl, BLOB,
    CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;

#[derive(Debug, Clone)]
pub struct AudioCaptureChunk {
    pub pcm_i16: Vec<i16>,
    pub sample_rate: u32,
    pub channels: u16,
    pub timestamp_us: u64,
}

#[derive(Debug, Clone, Copy)]
enum CaptureMode {
    Desktop,
    Process { pid: u32, include_tree: bool },
}

pub struct AudioCapturer {
    stop_flag: Arc<AtomicBool>,
    level_bits: Arc<AtomicU32>,
    handle: Option<JoinHandle<()>>,
    rx: mpsc::Receiver<AudioCaptureChunk>,
    sample_rate: u32,
    channels: u16,
}

impl AudioCapturer {
    pub fn start_desktop_loopback(sample_rate: u32, channels: u16) -> Result<Self> {
        Self::start(CaptureMode::Desktop, sample_rate, channels)
    }

    pub fn start_process_loopback(
        pid: u32,
        include_tree: bool,
        sample_rate: u32,
        channels: u16,
    ) -> Result<Self> {
        Self::start(
            CaptureMode::Process { pid, include_tree },
            sample_rate,
            channels,
        )
    }

    /// Captures all desktop audio while excluding `exclude_pid` and its entire child process tree
    /// (used to prevent Discord voice echo when sharing the whole desktop).
    pub fn start_desktop_loopback_excluding_process(
        exclude_pid: u32,
        sample_rate: u32,
        channels: u16,
    ) -> Result<Self> {
        Self::start_process_loopback(exclude_pid, false, sample_rate, channels)
    }

    fn start(mode: CaptureMode, sample_rate: u32, channels: u16) -> Result<Self> {
        let channels = channels.clamp(1, 2);
        let (tx, rx) = mpsc::sync_channel::<AudioCaptureChunk>(64);
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<()>>(1);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let level_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let level_clone = Arc::clone(&level_bits);

        let handle = std::thread::Builder::new()
            .name("sxc-audio-capture".to_string())
            .spawn(move || {
                let com_res = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let should_uninit = com_res.is_ok();
                if com_res.is_err() && com_res != RPC_E_CHANGED_MODE {
                    let _ = init_tx.send(Err(anyhow!("CoInitializeEx failed: {com_res:?}")));
                    return;
                }

                let init_outcome = init_audio_client(mode, sample_rate, channels);
                let (audio_client, capture_client, ready_event) = match init_outcome {
                    Ok(triple) => {
                        let _ = init_tx.send(Ok(()));
                        triple
                    }
                    Err(err) => {
                        let _ = init_tx.send(Err(err));
                        if should_uninit {
                            unsafe { CoUninitialize() };
                        }
                        return;
                    }
                };

                run_capture_loop(
                    &audio_client,
                    &capture_client,
                    ready_event,
                    sample_rate,
                    channels,
                    &stop_clone,
                    &level_clone,
                    &tx,
                );

                unsafe {
                    let _ = audio_client.Stop();
                    if let Some(ev) = ready_event {
                        let _ = CloseHandle(ev);
                    }
                    drop(capture_client);
                    drop(audio_client);
                    if should_uninit {
                        CoUninitialize();
                    }
                }
            })
            .context("Failed to spawn audio capture thread")?;

        init_rx
            .recv()
            .context("Audio capture thread terminated before initialization")??;

        Ok(Self {
            stop_flag,
            level_bits,
            handle: Some(handle),
            rx,
            sample_rate,
            channels,
        })
    }

    pub fn try_recv(&self) -> Option<AudioCaptureChunk> {
        self.rx.try_recv().ok()
    }

    pub fn receiver(&self) -> &mpsc::Receiver<AudioCaptureChunk> {
        &self.rx
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    pub fn current_level(&self) -> f32 {
        f32::from_bits(self.level_bits.load(Ordering::Relaxed))
    }
}

impl Drop for AudioCapturer {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn build_pcm16_waveformat(sample_rate: u32, channels: u16) -> WAVEFORMATEX {
    let block_align = channels * 2;
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: channels,
        nSamplesPerSec: sample_rate,
        nAvgBytesPerSec: sample_rate * (block_align as u32),
        nBlockAlign: block_align,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

fn init_audio_client(
    mode: CaptureMode,
    sample_rate: u32,
    channels: u16,
) -> Result<(IAudioClient, IAudioCaptureClient, Option<HANDLE>)> {
    let wfx = build_pcm16_waveformat(sample_rate, channels);

    let (audio_client, is_process_loopback) = match mode {
        CaptureMode::Desktop => unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .context("CoCreateInstance(MMDeviceEnumerator) failed")?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .context("GetDefaultAudioEndpoint(eRender) failed")?;
            let client = device
                .Activate::<IAudioClient>(CLSCTX_ALL, None)
                .context("IMMDevice::Activate(IAudioClient) failed")?;
            (client, false)
        },
        CaptureMode::Process { pid, include_tree } => {
            (activate_process_loopback_client(pid, include_tree)?, true)
        }
    };

    unsafe {
        let ready_event = if is_process_loopback {
            let stream_flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
            let ev = CreateEventW(None, false, false, None)
                .context("CreateEventW failed for process loopback ready event")?;
            if let Err(err) = audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                stream_flags,
                0,
                0,
                &wfx,
                None,
            ) {
                let _ = CloseHandle(ev);
                return Err(err).context("Process loopback IAudioClient::Initialize failed");
            }
            if let Err(err) = audio_client.SetEventHandle(ev) {
                let _ = CloseHandle(ev);
                return Err(err).context("Process loopback SetEventHandle failed");
            }
            Some(ev)
        } else {
            let stream_flags = AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            // 40ms shared buffer duration in 100ns units
            audio_client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    stream_flags,
                    400_000,
                    0,
                    &wfx,
                    None,
                )
                .context("IAudioClient::Initialize failed")?;
            None
        };

        let capture_client: IAudioCaptureClient = match audio_client.GetService() {
            Ok(c) => c,
            Err(err) => {
                if let Some(ev) = ready_event {
                    let _ = CloseHandle(ev);
                }
                return Err(err).context("IAudioClient::GetService(IAudioCaptureClient) failed");
            }
        };

        if let Err(err) = audio_client.Start() {
            if let Some(ev) = ready_event {
                let _ = CloseHandle(ev);
            }
            return Err(err).context("IAudioClient::Start failed");
        }

        Ok((audio_client, capture_client, ready_event))
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct ProcessLoopbackCompletionHandler {
    event: HANDLE,
}

impl IAgileObject_Impl for ProcessLoopbackCompletionHandler_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for ProcessLoopbackCompletionHandler_Impl {
    fn ActivateCompleted(
        &self,
        _activateoperation: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        unsafe {
            let _ = SetEvent(self.event);
        }
        Ok(())
    }
}

fn activate_process_loopback_client(pid: u32, include_tree: bool) -> Result<IAudioClient> {
    unsafe {
        let event = CreateEventW(None, true, false, None)
            .context("CreateEventW failed for process loopback")?;

        let mut activation_params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: if include_tree {
                        PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                    } else {
                        PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                    },
                },
            },
        };

        let prop_var = std::mem::ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: windows::Win32::System::Com::StructuredStorage::PROPVARIANT_0_0_0 {
                        blob: BLOB {
                            cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                            pBlobData: (&mut activation_params as *mut AUDIOCLIENT_ACTIVATION_PARAMS)
                                .cast(),
                        },
                    },
                }),
            },
        });

        let handler: IActivateAudioInterfaceCompletionHandler =
            ProcessLoopbackCompletionHandler { event }.into();

        let op_res = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop_var),
            &handler,
        );

        let op = match op_res {
            Ok(o) => o,
            Err(e) => {
                drop(handler);
                let _ = CloseHandle(event);
                return Err(e).context("ActivateAudioInterfaceAsync failed");
            }
        };

        let wait_res = WaitForSingleObject(event, 5000);
        drop(handler);
        let _ = CloseHandle(event);

        // Keep activation_params & prop_var alive until completion wait finishes
        let _ = &prop_var;
        let _ = &activation_params;

        if wait_res != WAIT_OBJECT_0 {
            return Err(anyhow!("Timed out waiting for process loopback activation"));
        }

        let mut activate_hr = HRESULT(0);
        let mut unknown = None;
        op.GetActivateResult(&mut activate_hr, &mut unknown)
            .context("GetActivateResult failed")?;
        activate_hr
            .ok()
            .context("Process loopback activation returned error HRESULT")?;

        let unk = unknown.context("ActivateAudioInterfaceAsync returned null interface")?;
        let client: IAudioClient = unk
            .cast()
            .context("Activated interface is not IAudioClient")?;
        Ok(client)
    }
}

#[allow(clippy::too_many_arguments)]
fn run_capture_loop(
    _audio_client: &IAudioClient,
    capture_client: &IAudioCaptureClient,
    ready_event: Option<HANDLE>,
    sample_rate: u32,
    channels: u16,
    stop_flag: &AtomicBool,
    level_bits: &AtomicU32,
    tx: &mpsc::SyncSender<AudioCaptureChunk>,
) {
    let ch = channels as usize;
    let chunk_frames = (sample_rate as usize) / 50; // 20ms (960 frames @ 48kHz)
    let chunk_samples = chunk_frames * ch;
    let mut accum: Vec<i16> = Vec::with_capacity(chunk_samples * 2);
    let started_at = Instant::now();
    let mut smoothed_level = 0.0f32;

    while !stop_flag.load(Ordering::Relaxed) {
        let mut had_packet = false;
        unsafe {
            while let Ok(pkt_frames) = capture_client.GetNextPacketSize() {
                if pkt_frames == 0 {
                    break;
                }
                had_packet = true;
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames: u32 = 0;
                let mut flags: u32 = 0;

                if capture_client
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                    .is_err()
                {
                    break;
                }

                let sample_count = (num_frames as usize) * ch;
                if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null() {
                    accum.resize(accum.len() + sample_count, 0);
                } else {
                    let samples = std::slice::from_raw_parts(data_ptr.cast::<i16>(), sample_count);
                    accum.extend_from_slice(samples);
                }

                let _ = capture_client.ReleaseBuffer(num_frames);

                while accum.len() >= chunk_samples {
                    let pcm_i16: Vec<i16> = accum.drain(..chunk_samples).collect();
                    let inst = compute_visual_rms_level(&pcm_i16);
                    smoothed_level = smoothed_level * 0.55 + inst * 0.45;
                    level_bits.store(smoothed_level.to_bits(), Ordering::Relaxed);

                    let chunk = AudioCaptureChunk {
                        pcm_i16,
                        sample_rate,
                        channels,
                        timestamp_us: started_at.elapsed().as_micros() as u64,
                    };
                    let _ = tx.try_send(chunk);
                }
            }
        }

        if !had_packet {
            if let Some(ev) = ready_event {
                unsafe {
                    let _ = WaitForSingleObject(ev, 15);
                }
            } else {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
    }
}

pub(crate) fn compute_visual_rms_level(pcm: &[i16]) -> f32 {
    if pcm.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = pcm
        .iter()
        .map(|&s| {
            let f = s as f64;
            f * f
        })
        .sum();
    let rms = (sum_sq / (pcm.len() as f64)).sqrt() / 32768.0;
    ((rms as f32) * 4.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jitter::AudioJitterBuffer;
    use sxc_core::audio_codec::{decode_ima_adpcm, encode_ima_adpcm};

    #[test]
    fn desktop_loopback_starts_and_stops_cleanly() {
        let cap = AudioCapturer::start_desktop_loopback(48_000, 2)
            .expect("Desktop loopback should initialize cleanly");
        std::thread::sleep(std::time::Duration::from_millis(150));
        while let Some(chunk) = cap.try_recv() {
            assert_eq!(chunk.sample_rate, 48_000);
            assert_eq!(chunk.channels, 2);
            assert_eq!(chunk.pcm_i16.len(), 960 * 2);
        }
        drop(cap);
    }

    #[test]
    fn process_loopback_starts_and_stops_cleanly() {
        let pid = std::process::id();
        let cap = AudioCapturer::start_process_loopback(pid, true, 48_000, 2)
            .expect("Process loopback activation should succeed on Windows 11");
        std::thread::sleep(std::time::Duration::from_millis(150));
        while let Some(chunk) = cap.try_recv() {
            assert_eq!(chunk.sample_rate, 48_000);
            assert_eq!(chunk.channels, 2);
            assert_eq!(chunk.pcm_i16.len(), 960 * 2);
        }
        drop(cap);
    }

    #[test]
    fn exclude_process_loopback_starts_and_stops_cleanly() {
        let pid = std::process::id();
        let cap = AudioCapturer::start_desktop_loopback_excluding_process(pid, 48_000, 2)
            .expect("Process exclusion loopback activation should succeed on Windows 11");
        std::thread::sleep(std::time::Duration::from_millis(120));
        drop(cap);
    }

    #[test]
    fn audio_pipeline_chunk_to_adpcm_to_jitter_buffer() {
        let chunk = AudioCaptureChunk {
            pcm_i16: vec![1200i16; 960 * 2],
            sample_rate: 48_000,
            channels: 2,
            timestamp_us: 20_000,
        };
        let encoded = encode_ima_adpcm(&chunk.pcm_i16, chunk.channels);
        let decoded = decode_ima_adpcm(&encoded, chunk.channels, 960);

        let mut jb = AudioJitterBuffer::new(1, 8);
        jb.push(0, decoded);
        let out = jb.pop_or_silence(960 * 2);
        assert_eq!(out.len(), 960 * 2);
        assert!((out[0] - 1200).abs() < 10);
    }

    #[test]
    fn process_loopback_captures_packets_from_self_player() {
        let player = crate::playback::AudioPlayer::start(48_000, 2)
            .expect("AudioPlayer should start cleanly");
        player.set_volume(0.03);

        let frames = 960;
        for seq in 0..14u64 {
            let mut pcm = Vec::with_capacity(frames * 2);
            for i in 0..frames {
                let t = (seq as usize * frames + i) as f64 / 48_000.0;
                let s = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 14_000.0) as i16;
                pcm.push(s);
                pcm.push(s);
            }
            player.push_packet(seq, pcm);
        }

        let cap = AudioCapturer::start_process_loopback(std::process::id(), true, 48_000, 2)
            .expect("Process loopback capture should initialize");
        std::thread::sleep(std::time::Duration::from_millis(280));

        let mut chunks_received = 0usize;
        let mut peak_sample = 0i16;
        while let Some(chunk) = cap.try_recv() {
            chunks_received += 1;
            for &s in &chunk.pcm_i16 {
                let abs = s.saturating_abs();
                if abs > peak_sample {
                    peak_sample = abs;
                }
            }
        }
        println!(
            "Process loopback self-capture test: chunks={chunks_received}, peak={peak_sample}, level={:.3}",
            cap.current_level()
        );
        assert!(
            chunks_received >= 3,
            "Expected >= 3 captured packets from process loopback, got {chunks_received}"
        );
        drop(cap);
        drop(player);
    }
}
