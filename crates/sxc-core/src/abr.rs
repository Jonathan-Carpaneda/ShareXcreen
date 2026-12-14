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

/// Tracks the minimum propagation RTT floor and returns queuing inflation above that baseline.
fn observe_queuing_delay(baseline: &mut Option<u32>, drift_ticks: &mut u32, rtt_ms: u32) -> u32 {
    if rtt_ms == 0 {
        return 0;
    }
    let Some(base) = *baseline else {
        *baseline = Some(rtt_ms);
        *drift_ticks = 0;
        return 0;
    };
    if rtt_ms <= base {
        *baseline = Some(rtt_ms);
        *drift_ticks = 0;
        return 0;
    }
    *drift_ticks = drift_ticks.saturating_add(1);
    if *drift_ticks >= 10 {
        *drift_ticks = 0;
        let step = ((rtt_ms - base) / 4).clamp(1, 5);
        *baseline = Some(base.saturating_add(step));
    }
    rtt_ms.saturating_sub(baseline.unwrap_or(rtt_ms))
}

/// Adjusts video encoder target bitrate smoothly based on transport congestion.
#[derive(Debug, Clone)]
pub struct AdaptiveBitrateController {
    enabled: bool,
    min_bitrate_kbps: u32,
    max_bitrate_kbps: u32,
    effective_max_kbps: u32,
    current_bitrate_kbps: u32,
    healthy_ticks: u32,
    congested: bool,
    baseline_rtt_ms: Option<u32>,
    baseline_drift_ticks: u32,
}

impl AdaptiveBitrateController {
    /// Create a controller anchored to the profile's nominal bitrate as ceiling.
    pub fn new(nominal_bitrate_kbps: u32, enabled: bool) -> Self {
        let max_kbps = nominal_bitrate_kbps.max(800);
        let min_kbps = (max_kbps / 10).clamp(500, 1_200).min(max_kbps);
        Self {
            enabled,
            min_bitrate_kbps: min_kbps,
            max_bitrate_kbps: max_kbps,
            effective_max_kbps: max_kbps,
            current_bitrate_kbps: max_kbps,
            healthy_ticks: 0,
            congested: false,
            baseline_rtt_ms: None,
            baseline_drift_ticks: 0,
        }
    }

    /// Snapshot current ABR state.
    pub fn state(&self) -> AbrState {
        AbrState {
            enabled: self.enabled,
            target_bitrate_kbps: self.current_bitrate_kbps,
            min_bitrate_kbps: self.min_bitrate_kbps,
            max_bitrate_kbps: self.effective_max_kbps,
            congested: self.congested,
        }
    }

    /// Caps maximum bitrate dynamically (e.g. when routing through an encrypted CGNAT relay)
    /// and returns `Some(new_bitrate_kbps)` if the active target must be clamped downward right now.
    pub fn set_ceiling(&mut self, ceiling_kbps: Option<u32>) -> Option<u32> {
        let cap = ceiling_kbps
            .map(|c| c.clamp(self.min_bitrate_kbps, self.max_bitrate_kbps))
            .unwrap_or(self.max_bitrate_kbps);
        self.effective_max_kbps = cap;
        if self.current_bitrate_kbps > self.effective_max_kbps {
            self.current_bitrate_kbps = self.effective_max_kbps;
            Some(self.current_bitrate_kbps)
        } else {
            None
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

        let queuing_delay_ms = observe_queuing_delay(
            &mut self.baseline_rtt_ms,
            &mut self.baseline_drift_ticks,
            obs.max_rtt_ms,
        );
        let very_severe =
            obs.dropped_frames_delta >= 4 || queuing_delay_ms >= 250 || obs.max_rtt_ms >= 1_000;
        let severe_congestion =
            obs.dropped_frames_delta >= 2 || queuing_delay_ms >= 140 || obs.max_rtt_ms >= 750;
        let mild_congestion =
            obs.dropped_frames_delta > 0 || queuing_delay_ms >= 65 || obs.max_rtt_ms >= 550;

        let previous = self.current_bitrate_kbps;

        if severe_congestion || mild_congestion {
            self.healthy_ticks = 0;
            self.congested = true;
            // Step down fast on frame drops or high RTT (35% very severe, 25% severe, 15% mild)
            let factor_num = if very_severe {
                65
            } else if severe_congestion {
                75
            } else {
                85
            };
            let next = ((self.current_bitrate_kbps as u64 * factor_num) / 100) as u32;
            self.current_bitrate_kbps = next.max(self.min_bitrate_kbps);
        } else {
            self.healthy_ticks = self.healthy_ticks.saturating_add(1);
            if self.healthy_ticks >= 4 {
                self.healthy_ticks = 0;
                if self.current_bitrate_kbps < self.effective_max_kbps {
                    let step = (self.effective_max_kbps / 10).max(250);
                    self.current_bitrate_kbps =
                        (self.current_bitrate_kbps + step).min(self.effective_max_kbps);
                }
                if self.current_bitrate_kbps >= self.effective_max_kbps {
                    self.congested = false;
                }
            }
        }

        // Only signal encoder update when change is meaningful (>= 150 kbps or hitting bounds)
        let delta = self.current_bitrate_kbps.abs_diff(previous);
        if delta >= 150
            || (self.current_bitrate_kbps != previous
                && (self.current_bitrate_kbps == self.min_bitrate_kbps
                    || self.current_bitrate_kbps == self.effective_max_kbps))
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
    baseline_rtt_ms: Option<u32>,
    baseline_drift_ticks: u32,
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
            baseline_rtt_ms: None,
            baseline_drift_ticks: 0,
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
        self.observe_with_link(dropped_delta, rtt_ms, 0, false)
    }

    /// Evaluates per-viewer transport telemetry including QUIC socket write stall and relay path.
    pub fn observe_with_link(
        &mut self,
        dropped_delta: u64,
        rtt_ms: u32,
        write_stall_ms: u64,
        is_relay: bool,
    ) -> Option<StreamQualityTier> {
        match self.preference {
            ViewerQualityPreference::High => return self.switch_to(StreamQualityTier::High),
            ViewerQualityPreference::Low => return self.switch_to(StreamQualityTier::Low),
            ViewerQualityPreference::Auto => {}
        }

        let queuing_delay_ms =
            observe_queuing_delay(&mut self.baseline_rtt_ms, &mut self.baseline_drift_ticks, rtt_ms);

        let (congested, severe, healthy_for_upgrade) = if is_relay {
            (
                dropped_delta >= 2
                    || queuing_delay_ms >= 90
                    || rtt_ms >= 650
                    || write_stall_ms >= 220,
                dropped_delta >= 5
                    || queuing_delay_ms >= 180
                    || rtt_ms >= 900
                    || write_stall_ms >= 380,
                dropped_delta == 0
                    && write_stall_ms < 80
                    && queuing_delay_ms < 45
                    && rtt_ms < 500,
            )
        } else {
            (
                dropped_delta >= 2
                    || rtt_ms >= 180
                    || queuing_delay_ms >= 85
                    || write_stall_ms >= 180,
                dropped_delta >= 5
                    || rtt_ms >= 320
                    || queuing_delay_ms >= 180
                    || write_stall_ms >= 320,
                dropped_delta == 0 && write_stall_ms < 60 && rtt_ms < 120,
            )
        };

        if congested {
            self.healthy_ticks = 0;
            self.congested_ticks = self.congested_ticks.saturating_add(1);
            if self.current_tier == StreamQualityTier::High && (self.congested_ticks >= 2 || severe)
            {
                return self.switch_to(StreamQualityTier::Low);
            }
        } else {
            self.congested_ticks = 0;
            if self.current_tier == StreamQualityTier::Low && healthy_for_upgrade {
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

    #[test]
    fn relay_ceiling_clamps_immediately_and_lifts_on_p2p() {
        let mut abr = AdaptiveBitrateController::new(12_000, true);
        assert_eq!(abr.state().target_bitrate_kbps, 12_000);

        // Relay path caps ceiling immediately at 4.5 Mbps
        assert_eq!(abr.set_ceiling(Some(4_500)), Some(4_500));
        assert_eq!(abr.state().max_bitrate_kbps, 4_500);

        // Healthy ticks must not overshoot the relay ceiling
        for _ in 0..8 {
            assert_eq!(
                abr.observe(AbrObservation {
                    dropped_frames_delta: 0,
                    max_rtt_ms: 45,
                    viewer_count: 1,
                }),
                None
            );
        }
        assert_eq!(abr.state().target_bitrate_kbps, 4_500);

        // Switching back to direct P2P lifts the ceiling so ABR can climb back up
        assert_eq!(abr.set_ceiling(None), None);
        assert_eq!(abr.state().max_bitrate_kbps, 12_000);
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
        let ramped = abr.observe(AbrObservation {
            dropped_frames_delta: 0,
            max_rtt_ms: 25,
            viewer_count: 1,
        });
        assert!(ramped.is_some_and(|b| b > 4_500));
    }

    #[test]
    fn viewer_tier_controller_downgrades_fast_on_relay_and_avoids_flapping() {
        let mut ctrl = ViewerTierController::new();
        // Severe relay write stall (>= 380 ms) drops viewer to Eco 720p immediately
        assert_eq!(
            ctrl.observe_with_link(0, 290, 390, true),
            Some(StreamQualityTier::Low)
        );
        assert_eq!(ctrl.tier(), StreamQualityTier::Low);

        // Elevated queuing delay (+55 ms above 290 ms baseline) prevents premature bounce back to High
        for _ in 0..15 {
            assert_eq!(ctrl.observe_with_link(0, 345, 10, true), None);
        }
        assert_eq!(ctrl.tier(), StreamQualityTier::Low);

        // Clean baseline relay (~285 ms, no queue inflation, low write stall) recovers after 12 ticks
        for _ in 0..11 {
            assert_eq!(ctrl.observe_with_link(0, 285, 5, true), None);
        }
        assert_eq!(
            ctrl.observe_with_link(0, 285, 5, true),
            Some(StreamQualityTier::High)
        );
    }

    #[test]
    fn abr_and_tier_stay_sharp_on_stable_300ms_relay() {
        let mut abr = AdaptiveBitrateController::new(12_000, true);
        assert_eq!(abr.set_ceiling(Some(6_500)), Some(6_500));
        let mut ctrl = ViewerTierController::new();

        for i in 0..24 {
            let rtt = 290 + (i % 4) * 5; // Stable 290-305 ms cross-continent relay RTT
            assert_eq!(
                abr.observe(AbrObservation {
                    dropped_frames_delta: 0,
                    max_rtt_ms: rtt,
                    viewer_count: 1,
                }),
                None
            );
            assert_eq!(ctrl.observe_with_link(0, rtt, 12, true), None);
        }

        assert_eq!(abr.state().target_bitrate_kbps, 6_500);
        assert!(!abr.state().congested);
        assert_eq!(ctrl.tier(), StreamQualityTier::High);
    }
}
