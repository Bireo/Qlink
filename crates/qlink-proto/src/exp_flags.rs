//! Lightweight atomic trigger counters for Qlink P1.3 experimental feature flags.
//!
//! Each experimental env switch (`QLINK_ADAPTIVE_CWND`, `QLINK_SMOOTH_WAN`,
//! `QLINK_OUTPUT_DEADLINE`, `QLINK_STRICT_WIRE_BUDGET`, `QLINK_FRAME_AGE`,
//! `QLINK_NORMALIZE_CONTENT`, `QLINK_STABLE_UPSCALE`) increments its dedicated
//! counter ONLY when the flag-gated branch actually executes (not merely when the
//! env var is parsed). This prevents hollow A/B runs where a flag was enabled in
//! the environment but never exercised during the session.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

/// Canonical names of the 7 P1.3 experimental environment flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExpFlag {
    AdaptiveCwnd,
    SmoothWan,
    OutputDeadline,
    StrictWireBudget,
    FrameAge,
    NormalizeContent,
    StableUpscale,
}

impl ExpFlag {
    pub const ALL: [ExpFlag; 7] = [
        ExpFlag::AdaptiveCwnd,
        ExpFlag::SmoothWan,
        ExpFlag::OutputDeadline,
        ExpFlag::StrictWireBudget,
        ExpFlag::FrameAge,
        ExpFlag::NormalizeContent,
        ExpFlag::StableUpscale,
    ];

    pub const fn env_name(self) -> &'static str {
        match self {
            ExpFlag::AdaptiveCwnd => "QLINK_ADAPTIVE_CWND",
            ExpFlag::SmoothWan => "QLINK_SMOOTH_WAN",
            ExpFlag::OutputDeadline => "QLINK_OUTPUT_DEADLINE",
            ExpFlag::StrictWireBudget => "QLINK_STRICT_WIRE_BUDGET",
            ExpFlag::FrameAge => "QLINK_FRAME_AGE",
            ExpFlag::NormalizeContent => "QLINK_NORMALIZE_CONTENT",
            ExpFlag::StableUpscale => "QLINK_STABLE_UPSCALE",
        }
    }

    pub const fn index(self) -> usize {
        match self {
            ExpFlag::AdaptiveCwnd => 0,
            ExpFlag::SmoothWan => 1,
            ExpFlag::OutputDeadline => 2,
            ExpFlag::StrictWireBudget => 3,
            ExpFlag::FrameAge => 4,
            ExpFlag::NormalizeContent => 5,
            ExpFlag::StableUpscale => 6,
        }
    }

    pub fn from_env_name(name: &str) -> Option<Self> {
        match name {
            "QLINK_ADAPTIVE_CWND" => Some(ExpFlag::AdaptiveCwnd),
            "QLINK_SMOOTH_WAN" => Some(ExpFlag::SmoothWan),
            "QLINK_OUTPUT_DEADLINE" => Some(ExpFlag::OutputDeadline),
            "QLINK_STRICT_WIRE_BUDGET" => Some(ExpFlag::StrictWireBudget),
            "QLINK_FRAME_AGE" => Some(ExpFlag::FrameAge),
            "QLINK_NORMALIZE_CONTENT" => Some(ExpFlag::NormalizeContent),
            "QLINK_STABLE_UPSCALE" => Some(ExpFlag::StableUpscale),
            _ => None,
        }
    }
}

static EXP_FLAG_TRIGGERS: [AtomicU64; 7] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

/// Records one real runtime execution of the branch guarded by `flag`.
#[inline]
pub fn record_exp_flag_trigger(flag: ExpFlag) {
    EXP_FLAG_TRIGGERS[flag.index()].fetch_add(1, Ordering::Relaxed);
}

/// Returns the current trigger count for a single experimental flag.
#[inline]
pub fn exp_flag_trigger_count(flag: ExpFlag) -> u64 {
    EXP_FLAG_TRIGGERS[flag.index()].load(Ordering::Relaxed)
}

/// Resets all experimental flag trigger counters to zero (useful at session start / tests).
pub fn reset_exp_flag_triggers() {
    for c in &EXP_FLAG_TRIGGERS {
        c.store(0, Ordering::Relaxed);
    }
}

/// Serializable snapshot of all 7 P1.3 experimental flag trigger counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpFlagTriggerSnapshot {
    #[serde(rename = "QLINK_ADAPTIVE_CWND")]
    pub adaptive_cwnd: u64,
    #[serde(rename = "QLINK_SMOOTH_WAN")]
    pub smooth_wan: u64,
    #[serde(rename = "QLINK_OUTPUT_DEADLINE")]
    pub output_deadline: u64,
    #[serde(rename = "QLINK_STRICT_WIRE_BUDGET")]
    pub strict_wire_budget: u64,
    #[serde(rename = "QLINK_FRAME_AGE")]
    pub frame_age: u64,
    #[serde(rename = "QLINK_NORMALIZE_CONTENT")]
    pub normalize_content: u64,
    #[serde(rename = "QLINK_STABLE_UPSCALE")]
    pub stable_upscale: u64,
}

impl ExpFlagTriggerSnapshot {
    pub fn capture() -> Self {
        Self {
            adaptive_cwnd: exp_flag_trigger_count(ExpFlag::AdaptiveCwnd),
            smooth_wan: exp_flag_trigger_count(ExpFlag::SmoothWan),
            output_deadline: exp_flag_trigger_count(ExpFlag::OutputDeadline),
            strict_wire_budget: exp_flag_trigger_count(ExpFlag::StrictWireBudget),
            frame_age: exp_flag_trigger_count(ExpFlag::FrameAge),
            normalize_content: exp_flag_trigger_count(ExpFlag::NormalizeContent),
            stable_upscale: exp_flag_trigger_count(ExpFlag::StableUpscale),
        }
    }

    pub fn delta_since(self, baseline: Self) -> Self {
        Self {
            adaptive_cwnd: self.adaptive_cwnd.saturating_sub(baseline.adaptive_cwnd),
            smooth_wan: self.smooth_wan.saturating_sub(baseline.smooth_wan),
            output_deadline: self.output_deadline.saturating_sub(baseline.output_deadline),
            strict_wire_budget: self.strict_wire_budget.saturating_sub(baseline.strict_wire_budget),
            frame_age: self.frame_age.saturating_sub(baseline.frame_age),
            normalize_content: self.normalize_content.saturating_sub(baseline.normalize_content),
            stable_upscale: self.stable_upscale.saturating_sub(baseline.stable_upscale),
        }
    }

    pub fn get(&self, flag: ExpFlag) -> u64 {
        match flag {
            ExpFlag::AdaptiveCwnd => self.adaptive_cwnd,
            ExpFlag::SmoothWan => self.smooth_wan,
            ExpFlag::OutputDeadline => self.output_deadline,
            ExpFlag::StrictWireBudget => self.strict_wire_budget,
            ExpFlag::FrameAge => self.frame_age,
            ExpFlag::NormalizeContent => self.normalize_content,
            ExpFlag::StableUpscale => self.stable_upscale,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp_flag_counters_increment_and_diff_accurately() {
        let before = ExpFlagTriggerSnapshot::capture();
        for flag in ExpFlag::ALL {
            assert_eq!(ExpFlag::from_env_name(flag.env_name()), Some(flag));
            record_exp_flag_trigger(flag);
        }
        let after = ExpFlagTriggerSnapshot::capture();
        let delta = after.delta_since(before);
        for flag in ExpFlag::ALL {
            assert!(delta.get(flag) >= 1, "{} must increment", flag.env_name());
        }
    }
}
