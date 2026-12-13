use anyhow::{anyhow, Context, Result};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};

use crate::capture::compute_visual_rms_level;
use crate::jitter::AudioJitterBuffer;

pub struct AudioPlayer {
    jitter: Arc<Mutex<AudioJitterBuffer>>,
    stop_flag: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU32>,
    level_bits: Arc<AtomicU32>,
    handle: Option<JoinHandle<()>>,
    sample_rate: u32,
    channels: u16,
}

impl AudioPlayer {
    pub fn start(sample_rate: u32, channels: u16) -> Result<Self> {
        let channels = channels.clamp(1, 2);
        let jitter = Arc::new(Mutex::new(AudioJitterBuffer::new(2, 10)));
        let jitter_clone = Arc::clone(&jitter);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let muted = Arc::new(AtomicBool::new(false));
        let muted_clone = Arc::clone(&muted);
        let volume_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let volume_clone = Arc::clone(&volume_bits);
        let level_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let level_clone = Arc::clone(&level_bits);

        let (init_tx, init_rx) = mpsc::sync_channel::<Result<()>>(1);

        let handle = std::thread::Builder::new()
            .name("sxc-audio-playback".to_string())
            .spawn(move || {
                let com_res = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                let should_uninit = com_res.is_ok();
                if com_res.is_err() && com_res != RPC_E_CHANGED_MODE {
                    let _ = init_tx.send(Err(anyhow!("CoInitializeEx failed: {com_res:?}")));
                    return;
                }

                let init_res = init_render_client(sample_rate, channels);
                let (audio_client, render_client, buffer_frames) = match init_res {
                    Ok(v) => {
                        let _ = init_tx.send(Ok(()));
                        v
                    }
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        if should_uninit {
                            unsafe { CoUninitialize() };
                        }
                        return;
                    }
                };

                run_playback_loop(
                    &audio_client,
                    &render_client,
                    buffer_frames,
                    sample_rate,
                    channels,
                    &jitter_clone,
                    &stop_clone,
                    &muted_clone,
                    &volume_clone,
                    &level_clone,
                );

                unsafe {
                    let _ = audio_client.Stop();
                    drop(render_client);
                    drop(audio_client);
                    if should_uninit {
                        CoUninitialize();
                    }
                }
            })
            .context("Failed to spawn audio playback thread")?;

        init_rx
            .recv()
            .context("Audio playback thread terminated before initialization")??;

        Ok(Self {
            jitter,
            stop_flag,
            muted,
            volume_bits,
            level_bits,
            handle: Some(handle),
            sample_rate,
            channels,
        })
    }

    pub fn push_packet(&self, seq: u64, pcm_i16: Vec<i16>) {
        if let Ok(mut jb) = self.jitter.lock() {
            jb.push(seq, pcm_i16);
        }
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn set_volume(&self, volume: f32) {
        let clamped = volume.clamp(0.0, 2.0);
        self.volume_bits.store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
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

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn init_render_client(sample_rate: u32, channels: u16) -> Result<(IAudioClient, IAudioRenderClient, u32)> {
    let block_align = channels * 2;
    let wfx = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: channels,
        nSamplesPerSec: sample_rate,
        nAvgBytesPerSec: sample_rate * (block_align as u32),
        nBlockAlign: block_align,
        wBitsPerSample: 16,
        cbSize: 0,
    };

    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("CoCreateInstance(MMDeviceEnumerator) failed")?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .context("GetDefaultAudioEndpoint(eRender) failed")?;
        let audio_client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .context("IMMDevice::Activate(IAudioClient) failed")?;

        let stream_flags =
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        audio_client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                stream_flags,
                1_000_000, // 100ms shared buffer prevents underruns while keeping chunk cadence smooth
                0,
                &wfx,
                None,
            )
            .context("Render IAudioClient::Initialize failed")?;

        let buffer_frames = audio_client.GetBufferSize().context("GetBufferSize failed")?;
        let render_client: IAudioRenderClient = audio_client
            .GetService()
            .context("IAudioClient::GetService(IAudioRenderClient) failed")?;

        audio_client.Start().context("Render IAudioClient::Start failed")?;
        Ok((audio_client, render_client, buffer_frames))
    }
}

#[allow(clippy::too_many_arguments)]
fn run_playback_loop(
    audio_client: &IAudioClient,
    render_client: &IAudioRenderClient,
    buffer_frames: u32,
    sample_rate: u32,
    channels: u16,
    jitter: &Mutex<AudioJitterBuffer>,
    stop_flag: &AtomicBool,
    muted: &AtomicBool,
    volume_bits: &AtomicU32,
    level_bits: &AtomicU32,
) {
    let ch = channels as usize;
    let chunk_frames = (sample_rate as usize) / 50; // 20ms
    let chunk_samples = chunk_frames * ch;
    let mut smoothed_level = 0.0f32;

    while !stop_flag.load(Ordering::Relaxed) {
        let padding = unsafe { audio_client.GetCurrentPadding().unwrap_or(buffer_frames) };
        let available_frames = buffer_frames.saturating_sub(padding) as usize;

        if available_frames >= chunk_frames {
            // Write exact 20ms chunk(s) to avoid over-draining the jitter buffer on wakeups
            let desired_chunks = if (padding as usize) < chunk_frames { 2 } else { 1 };
            let max_chunks = available_frames / chunk_frames;
            let chunks_to_write = desired_chunks.min(max_chunks);

            for _ in 0..chunks_to_write {
                let chunk = if let Ok(mut jb) = jitter.lock() {
                    jb.pop_or_silence(chunk_samples)
                } else {
                    vec![0; chunk_samples]
                };

                let is_muted = muted.load(Ordering::Relaxed);
                let vol = f32::from_bits(volume_bits.load(Ordering::Relaxed));

                let mut chunk_level = 0.0f32;
                unsafe {
                    if let Ok(ptr) = render_client.GetBuffer(chunk_frames as u32) {
                        let out = std::slice::from_raw_parts_mut(ptr.cast::<i16>(), chunk_samples);
                        if is_muted {
                            out.fill(0);
                        } else if (vol - 1.0).abs() < 0.01 {
                            out.copy_from_slice(&chunk);
                            chunk_level = compute_visual_rms_level(&chunk);
                        } else {
                            for (dst, &src) in out.iter_mut().zip(&chunk) {
                                *dst = ((src as f32) * vol).clamp(-32768.0, 32767.0) as i16;
                            }
                            chunk_level = compute_visual_rms_level(out);
                        }
                        let _ = render_client.ReleaseBuffer(chunk_frames as u32, 0);
                    }
                }
                smoothed_level = smoothed_level * 0.55 + chunk_level * 0.45;
                level_bits.store(smoothed_level.to_bits(), Ordering::Relaxed);
            }
        }

        std::thread::sleep(std::time::Duration::from_millis(4));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_player_starts_accepts_frames_and_stops_cleanly() {
        let player = AudioPlayer::start(48_000, 2).expect("AudioPlayer::start should succeed");
        player.set_volume(0.8);
        player.set_muted(true);
        for seq in 0..3u64 {
            player.push_packet(seq, vec![0i16; 960 * 2]);
        }
        std::thread::sleep(std::time::Duration::from_millis(80));
        drop(player);
    }
}
