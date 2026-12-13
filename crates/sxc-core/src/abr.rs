//! Automatic adaptive bitrate controller (ABR) for unstable network connections.

use crate::protocol::{StreamQualityTier, ViewerQualityPreference};
use serde::{Deserialize, Serialize};

/// Current state snapshot exposed to UI telemetry and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbrState {
    pub enabled: bool,
    pub target_bitrate_kbps: u32,
    pub min_bitrate_kbps: u32,
    pub max_bitrate_kbps: u32,
    pub congested: bool,
}

/// Signal observed at each telemetry interval by the host session.
#[derive(Debug, Clone, Copy, Default)]
pub struct AbrObservation {
    /// Total frames dropped due to backpressure since last tick.
    pub dropped_frames_delta: u64,
    /// Worst round-trip time among connected peers in milliseconds.
    pub max_rtt_ms: u32,
    /// Number of connected viewers currently receiving frames.
    pub viewer_count: usize,
}

/// Adjusts video encoder target bitrate smoothly based on transport congestion.
#[derive(Debug, Clone)]
pub struct AdaptiveBitrateController {
    enabled: bool,
    min_bitrate_kbps: u32,
    max_bitrate_kbps: u32,
    current_bitrate_kbps: u32,
    healthy_ticks: u32,
    congested: bool,
}

impl AdaptiveBitrateController {
    /// Create a controller anchored to the profile's nominal bitrate as ceiling.
    pub fn new(nominal_bitrate_kbps: u32, enabled: bool) -> Self {
        let max_kbps = nominal_bitrate_kbps.max(800);
        let min_kbps = (max_kbps / 5).clamp(600, 2_000).min(max_kbps);
        Self {
            enabled,
            min_bitrate_kbps: min_kbps,
            max_bitrate_kbps: max_kbps,
            current_bitrate_kbps: max_kbps,
            healthy_ticks: 0,
            congested: false,
        }
    }

    /// Snapshot current ABR state.
    pub fn state(&self) -> AbrState {
        AbrState {
            enabled: self.enabled,
            target_bitrate_kbps: self.current_bitrate_kbps,
            min_bitrate_kbps: self.min_bitrate_kbps,
            max_bitrate_kbps: self.max_bitrate_kbps,
            congested: self.congested,
        }
    }

    /// Reset target bitrate after a profile change.
    pub fn reset(&mut self, nominal_bitrate_kbps: u32, enabled: bool) {
        *self = Self::new(nominal_bitrate_kbps, enabled);
    }

    /// Evaluate latest observation and return `Some(new_bitrate_kbps)` if the encoder
    /// should be updated.
    pub fn observe(&mut self, obs: AbrObservation) -> Option<u32> {
        if !self.enabled || obs.viewer_count == 0 {
            self.congested = false;
            return None;
        }

        let severe_congestion = obs.dropped_frames_delta >= 2 || obs.max_rtt_ms >= 250;
        let mild_congestion = obs.dropped_frames_delta > 0 || obs.max_rtt_ms >= 150;

        let previous = self.current_bitrate_kbps;

        if severe_congestion || mild_congestion {
            self.healthy_ticks = 0;
            self.congested = true;
            // Step down fast on frame drops or high RTT (25% severe, 15% mild)
            let factor_num = if severe_congestion { 75 } else { 85 };
            let next = ((self.current_bitrate_kbps as u64 * factor_num) / 100) as u32;
            self.current_bitrate_kbps = next.max(self.min_bitrate_kbps);
        } else {
            self.healthy_ticks = self.healthy_ticks.saturating_add(1);
            if self.healthy_ticks >= 4 {
                self.healthy_ticks = 0;
                if self.current_bitrate_kbps < self.max_bitrate_kbps {
                    let step = (self.max_bitrate_kbps / 10).max(250);
                    self.current_bitrate_kbps = (self.current_bitrate_kbps + step)
                        .min(self.max_bitrate_kbps);
                }
                if self.current_bitrate_kbps >= self.max_bitrate_kbps {
                    self.congested = false;
                }
            }
        }

        // Only signal encoder update when change is meaningful (>= 150 kbps or hitting bounds)
        let delta = self.current_bitrate_kbps.abs_diff(previous);
        if delta >= 150
            || (self.current_bitrate_kbps != previous
                && (self.current_bitrate_kbps == self.min_bitrate_kbps
                    || self.current_bitrate_kbps == self.max_bitrate_kbps))
        {
            Some(self.current_bitrate_kbps)
        } else {
            None
        }
    }
}

/// Per-viewer simulcast quality tier selector (`High` native stream vs `Low` 720p@30 fallback)
/// so one viewer on slow internet gets downgraded without degrading other viewers.
#[derive(Debug, Clone)]
pub struct ViewerTierController {
    preference: ViewerQualityPreference,
    current_tier: StreamQualityTier,
    congested_ticks: u32,
    healthy_ticks: u32,
}

impl Default for ViewerTierController {
    fn default() -> Self {
        Self::new()
    }
}

impl ViewerTierController {
    pub fn new() -> Self {
        Self {
            preference: ViewerQualityPreference::Auto,
            current_tier: StreamQualityTier::High,
            congested_ticks: 0,
            healthy_ticks: 0,
        }
    }

    pub fn tier(&self) -> StreamQualityTier {
        self.current_tier
    }

    pub fn preference(&self) -> ViewerQualityPreference {
        self.preference
    }

    /// Applies an explicit viewer preference (`Auto`, `High`, or `Low`) and returns `Some(new_tier)` if changed.
    pub fn set_preference(&mut self, pref: ViewerQualityPreference) -> Option<StreamQualityTier> {
        self.preference = pref;
        let next = match pref {
            ViewerQualityPreference::High => StreamQualityTier::High,
            ViewerQualityPreference::Low => StreamQualityTier::Low,
            ViewerQualityPreference::Auto => self.current_tier,
        };
        if next != self.current_tier {
            self.current_tier = next;
            self.congested_ticks = 0;
            self.healthy_ticks = 0;
            Some(next)
        } else {
            None
        }
    }

    /// Evaluates per-viewer transport telemetry and returns `Some(new_tier)` on tier switch.
    pub fn observe(&mut self, dropped_delta: u64, rtt_ms: u32) -> Option<StreamQualityTier> {
        match self.preference {
            ViewerQualityPreference::High => return self.switch_to(StreamQualityTier::High),
            ViewerQualityPreference::Low => return self.switch_to(StreamQualityTier::Low),
            ViewerQualityPreference::Auto => {}
        }

        let congested = dropped_delta >= 2 || rtt_ms >= 180;
        let severe = dropped_delta >= 5 || rtt_ms >= 320;
        if congested {
            self.healthy_ticks = 0;
            self.congested_ticks = self.congested_ticks.saturating_add(1);
            if self.current_tier == StreamQualityTier::High && (self.congested_ticks >= 2 || severe) {
                return self.switch_to(StreamQualityTier::Low);
            }
        } else {
            self.congested_ticks = 0;
            if self.current_tier == StreamQualityTier::Low && dropped_delta == 0 && rtt_ms < 120 {
                self.healthy_ticks = self.healthy_ticks.saturating_add(1);
                if self.healthy_ticks >= 12 {
                    return self.switch_to(StreamQualityTier::High);
                }
            } else {
                self.healthy_ticks = 0;
            }
        }
        None
    }

    fn switch_to(&mut self, tier: StreamQualityTier) -> Option<StreamQualityTier> {
        if self.current_tier != tier {
            self.current_tier = tier;
            self.congested_ticks = 0;
            self.healthy_ticks = 0;
            Some(tier)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_down_on_congestion_and_recovers_after_healthy_ticks() {
        let mut abr = AdaptiveBitrateController::new(10_000, true);
        assert_eq!(abr.state().target_bitrate_kbps, 10_000);
        assert!(!abr.state().congested);

        // Severe drop triggers immediate step-down
        let updated = abr.observe(AbrObservation {
            dropped_frames_delta: 3,
            max_rtt_ms: 40,
            viewer_count: 1,
        });
        assert_eq!(updated, Some(7_500));
        assert!(abr.state().congested);

        // 3 healthy ticks should NOT raise bitrate yet
        for _ in 0..3 {
            assert_eq!(
                abr.observe(AbrObservation {
                    dropped_frames_delta: 0,
                    max_rtt_ms: 25,
                    viewer_count: 1,
                }),
                None
            );
        }

        // 4th healthy tick ramps bitrate back up
        let recovered = abr.observe(AbrObservation {
            dropped_frames_delta: 0,
            max_rtt_ms: 25,
            viewer_count: 1,
        });
        assert_eq!(recovered, Some(8_500));
    }

    #[test]
    fn disabled_controller_never_changes_bitrate() {
        let mut abr = AdaptiveBitrateController::new(12_000, false);
        let updated = abr.observe(AbrObservation {
            dropped_frames_delta: 10,
            max_rtt_ms: 500,
            viewer_count: 2,
        });
        assert_eq!(updated, None);
        assert_eq!(abr.state().target_bitrate_kbps, 12_000);
        assert!(!abr.state().congested);
    }

    #[test]
    fn clamps_down_to_floor_without_going_lower() {
        let mut abr = AdaptiveBitrateController::new(10_000, true);
        let min_kbps = abr.state().min_bitrate_kbps;
        for _ in 0..20 {
            abr.observe(AbrObservation {
                dropped_frames_delta: 5,
                max_rtt_ms: 400,
                viewer_count: 1,
            });
        }
        assert_eq!(abr.state().target_bitrate_kbps, min_kbps);
    }

    #[test]
    fn viewer_tier_controller_downgrades_slow_viewer_and_recovers() {
        let mut ctrl = ViewerTierController::new();
        assert_eq!(ctrl.tier(), StreamQualityTier::High);

        // Single mild tick holds High to avoid flapping
        assert_eq!(ctrl.observe(0, 200), None);
        // Second consecutive congested tick downgrades viewer to Low
        assert_eq!(ctrl.observe(0, 210), Some(StreamQualityTier::Low));
        assert_eq!(ctrl.tier(), StreamQualityTier::Low);

        // 11 healthy ticks hold Low; 12th healthy tick recovers to High
        for _ in 0..11 {
            assert_eq!(ctrl.observe(0, 35), None);
        }
        assert_eq!(ctrl.observe(0, 35), Some(StreamQualityTier::High));

        // Explicit manual override forces Low regardless of low RTT
        assert_eq!(
            ctrl.set_preference(ViewerQualityPreference::Low),
            Some(StreamQualityTier::Low)
        );
        assert_eq!(ctrl.observe(0, 5), None);
        assert_eq!(ctrl.tier(), StreamQualityTier::Low);
    }
}
