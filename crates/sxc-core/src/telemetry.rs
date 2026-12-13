use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StreamStats {
    pub fps: f32,
    pub bitrate_kbps: f32,
    pub rtt_ms: f32,
    pub frames_sent: u64,
    pub frames_received: u64,
    pub frames_dropped: u64,
    pub audio_packets: u64,
    pub active_encoder: String,
    pub transport_kind: String,
    pub target_bitrate_kbps: u32,
    pub abr_congested: bool,
    pub audio_level: f32,
    pub audio_status: String,
    pub quality_tier: String,
}

#[derive(Debug, Clone)]
struct SampleEntry {
    at: Instant,
    bytes: usize,
    is_frame: bool,
}

/// Sliding-window throughput and frame-rate calculator.
#[derive(Debug)]
pub struct RateTracker {
    window: Duration,
    entries: VecDeque<SampleEntry>,
    total_bytes: usize,
    total_frames: usize,
}

impl RateTracker {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            entries: VecDeque::new(),
            total_bytes: 0,
            total_frames: 0,
        }
    }

    pub fn record_frame(&mut self, bytes: usize) {
        self.record_at(Instant::now(), bytes, true);
    }

    pub fn record_audio(&mut self, bytes: usize) {
        self.record_at(Instant::now(), bytes, false);
    }

    pub fn record_at(&mut self, now: Instant, bytes: usize, is_frame: bool) {
        self.prune(now);
        self.entries.push_back(SampleEntry {
            at: now,
            bytes,
            is_frame,
        });
        self.total_bytes += bytes;
        if is_frame {
            self.total_frames += 1;
        }
    }

    pub fn snapshot(&mut self) -> (f32, f32) {
        self.snapshot_at(Instant::now())
    }

    pub fn snapshot_at(&mut self, now: Instant) -> (f32, f32) {
        self.prune(now);
        if self.entries.is_empty() {
            return (0.0, 0.0);
        }
        let elapsed = self
            .entries
            .front()
            .map(|first| now.saturating_duration_since(first.at))
            .unwrap_or(self.window);
        let secs = elapsed.as_secs_f32().max(0.25).min(self.window.as_secs_f32());
        let fps = self.total_frames as f32 / secs;
        let bitrate_kbps = (self.total_bytes as f32 * 8.0) / 1000.0 / secs;
        (fps, bitrate_kbps)
    }

    fn prune(&mut self, now: Instant) {
        while let Some(front) = self.entries.front() {
            if now.saturating_duration_since(front.at) > self.window {
                let removed = self.entries.pop_front().unwrap();
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
                if removed.is_frame {
                    self.total_frames = self.total_frames.saturating_sub(1);
                }
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_tracker_computes_fps_and_kbps_over_window() {
        let mut tracker = RateTracker::new(Duration::from_secs(2));
        let start = Instant::now();
        // 30 frames over 1 second, 10_000 bytes each => 300_000 bytes/s = 2400 kbps
        for i in 0..30 {
            let t = start + Duration::from_millis(i * 33);
            tracker.record_at(t, 10_000, true);
        }
        let (fps, kbps) = tracker.snapshot_at(start + Duration::from_secs(1));
        assert!((fps - 30.0).abs() < 2.0, "fps was {fps}");
        assert!((kbps - 2400.0).abs() < 100.0, "kbps was {kbps}");
    }

    #[test]
    fn rate_tracker_prunes_old_samples() {
        let mut tracker = RateTracker::new(Duration::from_secs(1));
        let start = Instant::now();
        tracker.record_at(start, 50_000, true);
        let (fps, kbps) = tracker.snapshot_at(start + Duration::from_secs(3));
        assert_eq!(fps, 0.0);
        assert_eq!(kbps, 0.0);
    }
}
