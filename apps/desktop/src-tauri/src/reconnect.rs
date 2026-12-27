//! Auto-reconnect decision after a probe cycle.

use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};

use crate::probe::cycle::{ProbeServerEvent, ProbeServerStatus};
use crate::storage::models::Settings;

/// Action to take after a probe cycle when auto-connect is enabled.
/// When no profile passes, the live connection is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconnectDecision {
    /// Keep the current connection.
    None,
    /// Switch the active proxy to the named profile.
    Switch { profile_id: String },
}

/// Decide whether to stay or switch after a probe cycle.
///
/// `candidates` is `(profile_id, latency_ms, passes_all_active_profiles)`.
/// Only passing candidates are eligible. The best one has the lowest latency
/// (profile id breaks ties). A current profile that fails the filters is
/// replaced immediately, ignoring cooldown, only when a passing candidate
/// exists; with none the live connection is kept. Enabling the feature and
/// persisting the switch time are the caller's responsibility.
pub fn decide_reconnect(
    current_id: Option<&str>,
    candidates: &[(String, u64, bool)],
    settings: &Settings,
    now: DateTime<Utc>,
    last_switch: Option<DateTime<Utc>>,
) -> ReconnectDecision {
    if candidates.is_empty() {
        return ReconnectDecision::None;
    }

    let passing: Vec<&(String, u64, bool)> =
        candidates.iter().filter(|(_, _, passes)| *passes).collect();
    let best = passing
        .iter()
        .copied()
        .min_by(|left, right| (left.1, left.0.as_str()).cmp(&(right.1, right.0.as_str())));

    let current = passing
        .iter()
        .copied()
        .find(|(profile_id, _, _)| Some(profile_id.as_str()) == current_id);
    if current.is_none() {
        return match best {
            Some((profile_id, _, _)) => ReconnectDecision::Switch {
                profile_id: profile_id.clone(),
            },
            None => ReconnectDecision::None,
        };
    }

    let Some((best_id, best_latency, _)) = best else {
        return ReconnectDecision::None;
    };
    if best_id == current_id.expect("current profile passes") {
        return ReconnectDecision::None;
    }

    // Stickiness: keep a passing current server when the improvement is below
    // the tolerance. Ties still favour the current server (id tiebreak would
    // otherwise switch to a lexicographically smaller id of equal latency).
    if let Some((_, current_latency, _)) = current {
        let tolerance = settings.reconnect_switch_tolerance_ms.clamp(0, 5_000) as u64;
        if current_latency.saturating_sub(*best_latency) <= tolerance {
            return ReconnectDecision::None;
        }
    }

    let cooldown = Duration::seconds(settings.reconnect_cooldown_seconds.max(0));
    let cooldown_elapsed = last_switch
        .map(|last| now.signed_duration_since(last) >= cooldown)
        .unwrap_or(true);
    if !cooldown_elapsed {
        return ReconnectDecision::None;
    }

    ReconnectDecision::Switch {
        profile_id: best_id.clone(),
    }
}

/// Whether a completed per-server probe event is a failed sample.
///
/// A sample fails when it finished but has no positive latency, or when any
/// enabled service profile is missing from the results or reported
/// unreachable. Both terminal `Done` and `Failed` statuses count; `Testing`
/// and `Cancelled` do not.
pub fn is_failed_sample(
    event: &ProbeServerEvent,
    enabled_service_ids: Option<&HashSet<String>>,
) -> bool {
    if event.status != ProbeServerStatus::Done && event.status != ProbeServerStatus::Failed {
        return false;
    }
    if event.latency_ms.unwrap_or(0) == 0 {
        return true;
    }
    enabled_service_ids
        .map(|ids| {
            ids.iter().any(|id| {
                event
                    .service_results
                    .iter()
                    .find(|result| &result.service_profile_id == id)
                    .map(|result| !result.reachable)
                    .unwrap_or(true)
            })
        })
        .unwrap_or(false)
}

/// Best passing candidate other than `current_id`: lowest latency, id breaks
/// ties. Sentinels (`u64::MAX`) are excluded.
pub fn best_excluding_current(
    candidates: &[(String, u64, bool)],
    current_id: Option<&str>,
) -> Option<String> {
    candidates
        .iter()
        .filter(|(id, latency, passes)| {
            *passes && *latency < u64::MAX && Some(id.as_str()) != current_id
        })
        .min_by(|left, right| (left.1, left.0.as_str()).cmp(&(right.1, right.0.as_str())))
        .map(|(id, _, _)| id.clone())
}

/// True when a manual pin must protect the live server from an ordinary
/// latency-based auto-reconnect switch. A failed current sample still allows
/// failover; only a currently passing pinned server is protected.
pub fn manual_pin_blocks_switch(
    current_id: Option<&str>,
    manual_profile_id: Option<&str>,
    candidates: &[(String, u64, bool)],
) -> bool {
    match (current_id, manual_profile_id) {
        (Some(current), Some(manual)) if current == manual => candidates
            .iter()
            .any(|(id, _, passes)| id == current && *passes),
        _ => false,
    }
}

/// Consecutive-sample failure/recovery streak state for one profile.
/// Session-only: reset on switch, disconnect, pin change and settings update.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SampleStreak {
    pub failed: u32,
    pub passed: u32,
}

impl SampleStreak {
    /// Record a terminal sample. Returns `true` when the streak just reached
    /// `threshold` (or already exceeded it on a repeated failure).
    pub fn record(&mut self, failed: bool, threshold: u32) -> bool {
        let threshold = threshold.max(1);
        if failed {
            self.failed = self.failed.saturating_add(1).min(threshold);
            self.passed = 0;
        } else {
            self.passed = self.passed.saturating_add(1).min(threshold);
            self.failed = 0;
        }
        self.failed >= threshold
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// First recovery retry delay, in seconds.
pub(crate) const RECOVERY_INITIAL_SECONDS: u64 = 1;
/// Upper bound on recovery retry delay, in seconds.
pub(crate) const RECOVERY_MAX_SECONDS: u64 = 60;

/// Next recovery delay after `current_seconds`: double, saturating, capped
/// at [`RECOVERY_MAX_SECONDS`]. `0` (no prior failure) yields the initial
/// delay, so `u64::MAX` also yields the cap.
pub(crate) fn next_recovery_delay(current_seconds: u64) -> u64 {
    if current_seconds == 0 {
        return RECOVERY_INITIAL_SECONDS;
    }
    current_seconds.saturating_mul(2).min(RECOVERY_MAX_SECONDS)
}

/// Recovery delay after `attempt` (0-based) consecutive failures:
/// 1, 2, 4, 8, 16, 32, 60, 60, ...
pub(crate) fn recovery_delay_after_attempt(attempt: u32) -> u64 {
    let mut delay = RECOVERY_INITIAL_SECONDS;
    for _ in 0..attempt {
        if delay >= RECOVERY_MAX_SECONDS {
            break;
        }
        delay = next_recovery_delay(delay);
    }
    delay
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::cycle::ProbeServiceResult;

    const NOW: &str = "2026-11-25T00:00:00.000Z";

    fn utc(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .expect("parse timestamp")
            .with_timezone(&Utc)
    }

    fn settings(cooldown_seconds: i64) -> Settings {
        Settings {
            auto_reconnect_enabled: true,
            reconnect_cooldown_seconds: cooldown_seconds,
            reconnect_switch_tolerance_ms: 0,
            ..Default::default()
        }
    }

    fn candidates(entries: &[(&str, u64, bool)]) -> Vec<(String, u64, bool)> {
        entries
            .iter()
            .map(|(id, latency, passes)| ((*id).to_string(), *latency, *passes))
            .collect()
    }

    #[test]
    fn manual_pin_blocks_better_latency_switch_when_current_passes() {
        let entries = candidates(&[("pinned", 50, true), ("fast", 10, true)]);
        assert!(manual_pin_blocks_switch(
            Some("pinned"),
            Some("pinned"),
            &entries
        ));
    }

    #[test]
    fn manual_pin_allows_failed_current_switch() {
        let entries = candidates(&[("pinned", 50, false), ("fast", 10, true)]);
        assert!(!manual_pin_blocks_switch(
            Some("pinned"),
            Some("pinned"),
            &entries
        ));
    }

    #[test]
    fn manual_pin_does_not_block_unrelated_current() {
        let entries = candidates(&[("other", 50, true), ("fast", 10, true)]);
        assert!(!manual_pin_blocks_switch(
            Some("other"),
            Some("pinned"),
            &entries
        ));
    }

    #[test]
    fn no_better_candidate_none() {
        let now = utc(NOW);
        let entries = candidates(&[("current", 10, true), ("other", 20, true)]);
        assert_eq!(
            decide_reconnect(Some("current"), &entries, &settings(60), now, None),
            ReconnectDecision::None
        );
    }

    #[test]
    fn better_candidate_switches_after_cooldown() {
        let now = utc(NOW);
        let entries = candidates(&[("current", 20, true), ("best", 10, true)]);
        let last_switch = now - Duration::seconds(61);
        assert_eq!(
            decide_reconnect(
                Some("current"),
                &entries,
                &settings(60),
                now,
                Some(last_switch)
            ),
            ReconnectDecision::Switch {
                profile_id: "best".to_string()
            }
        );
    }

    #[test]
    fn cooldown_blocks_switch() {
        let now = utc(NOW);
        let entries = candidates(&[("current", 20, true), ("best", 10, true)]);
        let last_switch = now - Duration::seconds(59);
        assert_eq!(
            decide_reconnect(
                Some("current"),
                &entries,
                &settings(60),
                now,
                Some(last_switch)
            ),
            ReconnectDecision::None
        );
    }

    #[test]
    fn current_fails_filters_forces_switch_ignoring_cooldown() {
        let now = utc(NOW);
        let entries = candidates(&[("current", 1, false), ("best", 50, true)]);
        let last_switch = now - Duration::seconds(1);
        assert_eq!(
            decide_reconnect(
                Some("current"),
                &entries,
                &settings(60),
                now,
                Some(last_switch)
            ),
            ReconnectDecision::Switch {
                profile_id: "best".to_string()
            }
        );
    }

    #[test]
    fn no_passing_candidate_keeps_current_connection() {
        let now = utc(NOW);
        let entries = candidates(&[("current", 10, false)]);
        assert_eq!(
            decide_reconnect(Some("current"), &entries, &settings(60), now, None),
            ReconnectDecision::None
        );
    }

    #[test]
    fn no_active_profiles_uses_delay_only() {
        let now = utc(NOW);
        let entries = candidates(&[("slow", 50, true), ("fast", 10, true)]);
        assert_eq!(
            decide_reconnect(Some("slow"), &entries, &settings(60), now, None),
            ReconnectDecision::Switch {
                profile_id: "fast".to_string()
            }
        );
    }

    #[test]
    fn no_measurement_no_switch() {
        let now = utc(NOW);
        let entries: Vec<(String, u64, bool)> = Vec::new();
        assert_eq!(
            decide_reconnect(Some("current"), &entries, &settings(60), now, None),
            ReconnectDecision::None
        );
    }

    #[test]
    fn future_last_switch_blocks_switch() {
        let now = utc(NOW);
        let entries = candidates(&[("fast", 5, true), ("slow", 10, true)]);
        assert_eq!(
            decide_reconnect(
                Some("slow"),
                &entries,
                &settings(60),
                now,
                Some(now + Duration::seconds(1))
            ),
            ReconnectDecision::None
        );
    }

    fn done_event(latency: Option<u64>, services: &[(&str, bool)]) -> ProbeServerEvent {
        ProbeServerEvent {
            profile_id: "server".to_string(),
            status: ProbeServerStatus::Done,
            latency_ms: latency,
            service_results: services
                .iter()
                .map(|(id, reachable)| ProbeServiceResult {
                    service_profile_id: (*id).to_string(),
                    reachable: *reachable,
                    latency_ms: None,
                    failure_code: None,
                    message: None,
                })
                .collect(),
            ..Default::default()
        }
    }

    fn ids(entries: &[&str]) -> HashSet<String> {
        entries.iter().map(|id| (*id).to_string()).collect()
    }

    #[test]
    fn failed_sample_when_latency_missing() {
        let event = done_event(None, &[]);
        assert!(is_failed_sample(&event, Some(&ids(&[]))));
    }

    #[test]
    fn failed_status_is_a_failed_sample() {
        let mut event = done_event(None, &[]);
        event.status = ProbeServerStatus::Failed;
        assert!(is_failed_sample(&event, Some(&ids(&[]))));
    }

    #[test]
    fn failed_sample_when_service_unreachable() {
        let event = done_event(Some(10), &[("service", false)]);
        assert!(is_failed_sample(&event, Some(&ids(&["service"]))));
    }

    #[test]
    fn passing_sample_when_all_services_reachable() {
        let event = done_event(Some(10), &[("service", true)]);
        assert!(!is_failed_sample(&event, Some(&ids(&["service"]))));
    }

    #[test]
    fn failed_sample_when_latency_zero_despite_reachable_service() {
        let event = done_event(Some(0), &[("service", true)]);
        assert!(is_failed_sample(&event, Some(&ids(&["service"]))));
    }

    #[test]
    fn tolerance_suppresses_small_latency_gain() {
        let now = utc(NOW);
        let entries = candidates(&[("current", 100, true), ("best", 60, true)]);
        let last_switch = now - Duration::seconds(61);
        let mut cfg = settings(60);
        cfg.reconnect_switch_tolerance_ms = 50;
        assert_eq!(
            decide_reconnect(Some("current"), &entries, &cfg, now, Some(last_switch)),
            ReconnectDecision::None
        );
    }

    #[test]
    fn tolerance_allows_improvement_above_threshold() {
        let now = utc(NOW);
        let entries = candidates(&[("current", 100, true), ("best", 49, true)]);
        let last_switch = now - Duration::seconds(61);
        assert_eq!(
            decide_reconnect(Some("current"), &entries, &settings(60), now, Some(last_switch)),
            ReconnectDecision::Switch { profile_id: "best".to_string() }
        );
    }

    #[test]
    fn zero_tolerance_switches_on_any_gain() {
        let now = utc(NOW);
        let entries = candidates(&[("current", 100, true), ("best", 99, true)]);
        let mut cfg = settings(60);
        cfg.reconnect_switch_tolerance_ms = 0;
        let last_switch = now - Duration::seconds(61);
        assert_eq!(
            decide_reconnect(Some("current"), &entries, &cfg, now, Some(last_switch)),
            ReconnectDecision::Switch { profile_id: "best".to_string() }
        );
    }

    #[test]
    fn streak_reaches_threshold_on_consecutive_failures_only() {
        let mut streak = SampleStreak::default();
        assert!(!streak.record(true, 2));
        assert!(streak.record(true, 2));
        assert!(!streak.record(false, 2));
        assert!(!streak.record(true, 2));
    }

    #[test]
    fn streak_passes_reset_failed_counter() {
        let mut streak = SampleStreak::default();
        streak.record(true, 3);
        streak.record(true, 3);
        assert!(!streak.record(false, 3));
        assert!(!streak.record(true, 3));
        assert!(!streak.record(true, 3));
        assert!(streak.record(true, 3));
        streak.reset();
        assert_eq!(streak, SampleStreak::default());
    }

    #[test]
    fn best_excluding_current_skips_failed_current() {
        let entries = candidates(&[
            ("current", 5, false),
            ("fast", 10, true),
            ("slow", 20, true),
        ]);
        assert_eq!(
            best_excluding_current(&entries, Some("current")),
            Some("fast".to_string())
        );
    }

    #[test]
    fn best_excluding_current_none_without_passing() {
        let entries = candidates(&[("current", 5, false)]);
        assert_eq!(best_excluding_current(&entries, Some("current")), None);
    }

    #[test]
    fn lowest_positive_median_wins() {
        let now = utc(NOW);
        let entries = candidates(&[("current", 817, true), ("fast", 34, true)]);
        assert_eq!(
            decide_reconnect(
                Some("current"),
                &entries,
                &settings(60),
                now,
                Some(now - Duration::seconds(61))
            ),
            ReconnectDecision::Switch {
                profile_id: "fast".to_string()
            }
        );
    }

    #[test]
    fn recovery_delay_after_attempt_sequence() {
        let expected = [1u64, 2, 4, 8, 16, 32, 60, 60];
        for (attempt, want) in expected.iter().enumerate() {
            assert_eq!(
                recovery_delay_after_attempt(attempt as u32),
                *want,
                "attempt {attempt}"
            );
        }
    }

    #[test]
    fn next_recovery_delay_cases() {
        assert_eq!(next_recovery_delay(0), 1);
        assert_eq!(next_recovery_delay(1), 2);
        assert_eq!(next_recovery_delay(2), 4);
        assert_eq!(next_recovery_delay(30), 60);
        assert_eq!(next_recovery_delay(60), 60);
        assert_eq!(next_recovery_delay(u64::MAX), 60);
        assert_eq!(RECOVERY_INITIAL_SECONDS, 1);
        assert_eq!(RECOVERY_MAX_SECONDS, 60);
    }

    #[test]
    fn failed_median_candidates_are_excluded() {
        let now = utc(NOW);
        let entries = candidates(&[
            ("current", 0, false),
            ("failed-none", u64::MAX, false),
            ("fast", 34, true),
        ]);
        assert_eq!(
            best_excluding_current(&entries, Some("current")),
            Some("fast".to_string())
        );
        assert_eq!(
            decide_reconnect(Some("current"), &entries, &settings(60), now, None),
            ReconnectDecision::Switch {
                profile_id: "fast".to_string()
            }
        );
    }
}
