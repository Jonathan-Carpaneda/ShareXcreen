use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
};

/// High-precision Windows frame pacer backed by `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`
/// (~0.5 ms kernel sleep resolution without spin-waiting or altering global timer resolution).
pub struct HighResFramePacer {
    timer: Option<HANDLE>,
    interval: Duration,
    next_deadline: Instant,
}

unsafe impl Send for HighResFramePacer {}

impl Drop for HighResFramePacer {
    fn drop(&mut self) {
        if let Some(h) = self.timer.take() {
            if !h.is_invalid() {
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
        }
    }
}

impl HighResFramePacer {
    pub fn new(fps: u32) -> Self {
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .or_else(|_| CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0))
            .ok()
        };
        let interval = Self::interval_for_fps(fps);
        Self {
            timer,
            interval,
            next_deadline: Instant::now() + interval,
        }
    }

    #[inline]
    fn interval_for_fps(fps: u32) -> Duration {
        Duration::from_nanos(1_000_000_000 / (fps.max(1) as u64))
    }

    pub fn set_fps(&mut self, fps: u32) {
        self.interval = Self::interval_for_fps(fps);
        self.next_deadline = Instant::now() + self.interval;
    }

    /// Returns a capture wait timeout that keeps high-FPS modes responsive without oversleeping.
    pub fn capture_timeout_ms(&self) -> u32 {
        (self.interval.as_millis() as u32)
            .saturating_sub(1)
            .clamp(2, 16)
    }

    /// Waits cleanly in the kernel until the next frame deadline and advances with drift compensation.
    pub fn wait_next_frame(&mut self) {
        let now = Instant::now();
        if now < self.next_deadline {
            let rem = self.next_deadline - now;
            if let Some(handle) = self.timer {
                let due_100ns = -((rem.as_nanos() / 100).max(1) as i64);
                let ok = unsafe { SetWaitableTimer(handle, &due_100ns, 0, None, None, false).is_ok() };
                if ok {
                    unsafe {
                        let _ = WaitForSingleObject(handle, u32::MAX);
                    }
                } else {
                    std::thread::sleep(rem);
                }
            } else {
                std::thread::sleep(rem);
            }
            self.next_deadline += self.interval;
        } else {
            let lateness = now.saturating_duration_since(self.next_deadline);
            if lateness < self.interval / 2 {
                self.next_deadline += self.interval;
            } else {
                self.next_deadline = now + self.interval;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_res_pacer_hits_target_60fps_cadence() {
        let mut pacer = HighResFramePacer::new(60);
        let start = Instant::now();
        for _ in 0..12 {
            pacer.wait_next_frame();
        }
        let elapsed_ms = start.elapsed().as_millis();
        assert!(
            (170..=270).contains(&elapsed_ms),
            "Expected 12 ticks at 60 FPS (~200 ms), got {elapsed_ms} ms"
        );
    }

    #[test]
    fn high_res_pacer_resyncs_cleanly_after_stall() {
        let mut pacer = HighResFramePacer::new(144);
        assert!(pacer.capture_timeout_ms() <= 8);
        pacer.set_fps(60);
        assert_eq!(pacer.capture_timeout_ms(), 15);

        std::thread::sleep(Duration::from_millis(65));
        let t0 = Instant::now();
        pacer.wait_next_frame();
        pacer.wait_next_frame();
        let after_ms = t0.elapsed().as_millis();
        // After a stall, wait_next_frame resyncs instead of catching up missed frames in 0 ms
        assert!(
            after_ms >= 10,
            "Expected pacer to resync interval rather than burst immediately (got {after_ms} ms)"
        );
    }
}
