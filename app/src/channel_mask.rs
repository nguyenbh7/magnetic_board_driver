//! Dynamic per-axis validity of raw Hall channels (opt-in research path).
//!
//! Each physical board, firmware sensor and axis is classified from its RAW,
//! unsubtracted reading, before background subtraction, calibration and
//! fitting. Wrapped samples are excluded and never repaired: no wrap period is
//! ever added to a value. The specification is the HE coordination handoff
//! `docs/research_tracking/DYNAMIC_CHANNEL_MASKING_HANDOFF.md` (commit
//! `5ee6ad3`); thresholds and their evidence are in
//! `docs/DYNAMIC_CHANNEL_MASKING.md`.
//!
//! Branch numbers count signed period-sized transitions from a trusted
//! baseline. A channel is passed to the solver only on branch 0, inside the
//! 90% signed range guard, after its startup interval and after any recovery
//! streak. Ambiguous history (gaps, unexplained or impossible steps, config
//! changes, controller resets, startup near the rail) makes the branch
//! UNKNOWN. Only an explicit requalification, which starts a new startup
//! baseline, can clear it. Acknowledging a tracking alert does not.

use serde::Serialize;

pub const BOARDS: usize = 3;
pub const SENSORS: usize = 16;
pub const AXES: usize = 3;
pub const AXIS_NAMES: [&str; 3] = ["X", "Y", "Z"];

/// Signed digital rail of one raw axis. The wrap period is twice the rail.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AxisRange {
    pub half_range_mt: f64,
    pub lsb_mt: f64,
}

impl AxisRange {
    pub fn from_half_range(half_range_mt: f64) -> Self {
        Self { half_range_mt, lsb_mt: half_range_mt / 32768.0 }
    }
    pub fn period_mt(&self) -> f64 { 2.0 * self.half_range_mt }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum RangeProvenance {
    /// Settings acknowledged by the firmware for this acquisition.
    VerifiedRegisters { gain: u8, resolution: u8, hall_conf: u8 },
    /// Historical replay only: an explicit, recorded inferred profile.
    InferredRecorded { gain: u8, resolution: u8, hall_conf: u8, basis: String },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BoardRange {
    pub axes: [AxisRange; 3],
    pub provenance: RangeProvenance,
}

impl BoardRange {
    pub fn verified(gain: u8, resolution: u8, hall_conf: u8) -> Option<Self> {
        let half = data_transfer::conversions::nominal_symmetric_mlx_half_ranges_mt(
            gain, resolution, hall_conf)?;
        Some(Self {
            axes: half.map(AxisRange::from_half_range),
            provenance: RangeProvenance::VerifiedRegisters { gain, resolution, hall_conf },
        })
    }

    /// December 1 replay profile. The count lattice of every recorded sample
    /// is compatible with gain 7, resolution 0, Hall config 0xC, and register
    /// readback does not exist (HE wraparound audit section 8).
    pub fn inferred_dec01() -> Self {
        let half = data_transfer::conversions::nominal_symmetric_mlx_half_ranges_mt(7, 0, 0xC)
            .expect("gain 7 resolution 0 is a nominal symmetric setting");
        Self {
            axes: half.map(AxisRange::from_half_range),
            provenance: RangeProvenance::InferredRecorded {
                gain: 7, resolution: 0, hall_conf: 0xC,
                basis: "HE-ROT 2026-12-01 count lattice; no register readback".into(),
            },
        }
    }
}

/// How a channel whose branch became unknown through a sample gap may return.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub enum GapPolicy {
    /// Production default: only an explicit requalification clears it.
    #[default]
    Strict,
    /// EXPERIMENTAL (HE-MASK-01, provisional): readmit on branch 0 when the
    /// reading agrees with a gated pose fitted from support channels only.
    EvidenceExperimental,
}

/// Frozen before any HDMM or CT scoring. See docs/DYNAMIC_CHANNEL_MASKING.md.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MaskThresholds {
    /// Reject at or beyond this fraction of the signed rail (adopted 90%).
    pub guard_fraction: f64,
    /// Existing operator advisory; reported, never used to exclude.
    pub advisory_fraction: f64,
    /// Recovery needs a streak strictly below this lower re-entry fraction.
    pub reentry_fraction: f64,
    /// Consecutive clean samples needed to recover.
    pub recovery_streak: u32,
    /// Adopted first-50-frame startup guard.
    pub startup_frames: u32,
    /// Period-sized transition: |step| at least this fraction of the period
    /// (0.6 period = the adopted 1.2 x full scale)...
    pub wrap_step_fraction: f64,
    /// ...and no larger than the period plus this many LSB. A larger step
    /// cannot occur between two in-range readings.
    pub period_tolerance_lsb: f64,
    /// Steps between this fraction and the wrap fraction are unexplained.
    pub unexplained_step_fraction: f64,
    /// Existing protection: any non-period step above this is unexplained.
    pub legacy_step_mt: f64,
    /// Longer sample gaps break continuity (ambiguous branch history).
    pub max_continuity_us: u64,
}

impl Default for MaskThresholds {
    fn default() -> Self {
        Self {
            guard_fraction: 0.90,
            advisory_fraction: 0.80,
            reentry_fraction: 0.85,
            recovery_streak: 10,
            startup_frames: 50,
            wrap_step_fraction: 0.60,
            period_tolerance_lsb: 2.0,
            unexplained_step_fraction: 0.30,
            legacy_step_mt: 8.0,
            max_continuity_us: 250_000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum UnknownCause {
    StartupNearRail,
    StartupDiscontinuity,
    StartupMissing,
    Gap,
    UnexplainedStep,
    ImpossibleStep,
    LegacyStep,
    ConfigChange,
    ControllerReset,
    UnverifiedRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Exclusion {
    Missing,
    NonFinite,
    Startup,
    NearRail,
    WrappedBranch,
    Recovering,
    UnknownBranch(UnknownCause),
}

impl Exclusion {
    pub fn label(&self) -> String {
        match self {
            Self::UnknownBranch(c) => format!("unknown_branch:{c:?}"),
            other => format!("{other:?}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trust { Startup(u32), Trusted, Unknown(UnknownCause) }

#[derive(Debug, Clone, Copy)]
struct Channel {
    trust: Trust,
    branch: i32,
    last: Option<(u64, f64)>,
    recovering: bool,
    streak: u32,
    valid: bool,
    exclusion: Option<Exclusion>,
    invalid_since_us: Option<u64>,
    advisory: bool,
    /// Readmitted by evidence after a gap. Never counts as trusted support
    /// for another requalification until an explicit requalification.
    evidence_derived: bool,
}

impl Channel {
    fn fresh() -> Self {
        Self {
            trust: Trust::Startup(0), branch: 0, last: None, recovering: false, streak: 0,
            valid: false, exclusion: Some(Exclusion::Startup), invalid_since_us: None, advisory: false, evidence_derived: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum MaskEventKind {
    Excluded,
    Recovered,
    WrapAway,
    WrapReturn,
    BranchUnknown,
    Requalified,
}

#[derive(Debug, Clone, Serialize)]
pub struct MaskEvent {
    pub time_us: u64,
    pub board: usize,
    pub sensor: usize,
    pub axis: usize,
    pub kind: MaskEventKind,
    pub detail: String,
    /// Recovery delay from first exclusion to readmission.
    pub delay_us: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MaskCounters {
    pub samples: u64,
    pub valid: u64,
    pub exclusions: u64,
    pub recoveries: u64,
    pub wraps_away: u64,
    pub wraps_return: u64,
    pub unknown: u64,
    pub ignored_duplicate_frames: u64,
}

/// Per-axis validity state for up to three boards.
#[derive(Debug, Clone)]
pub struct ChannelMask {
    pub thresholds: MaskThresholds,
    ranges: [Option<BoardRange>; BOARDS],
    channels: [[[Channel; AXES]; SENSORS]; BOARDS],
    last_frame: [Option<(u32, u64)>; BOARDS],
    pub counters: MaskCounters,
    events: Vec<MaskEvent>,
    max_events: usize,
}

impl ChannelMask {
    pub fn new(thresholds: MaskThresholds, ranges: [Option<BoardRange>; BOARDS]) -> Self {
        let mut mask = Self {
            thresholds, ranges,
            channels: [[[Channel::fresh(); AXES]; SENSORS]; BOARDS],
            last_frame: [None; BOARDS],
            counters: MaskCounters::default(),
            events: Vec::new(),
            max_events: usize::MAX,
        };
        for b in 0..BOARDS {
            if mask.ranges[b].is_none() { mask.set_board_unknown(b, 0, UnknownCause::UnverifiedRange); }
        }
        mask
    }

    /// Keep only the most recent events (live use). Replay keeps all.
    pub fn with_event_limit(mut self, limit: usize) -> Self { self.max_events = limit.max(1); self }

    pub fn range(&self, board: usize) -> Option<&BoardRange> { self.ranges.get(board)?.as_ref() }

    pub fn events(&self) -> &[MaskEvent] { &self.events }

    pub fn take_events(&mut self) -> Vec<MaskEvent> { std::mem::take(&mut self.events) }

    fn push(&mut self, event: MaskEvent) {
        match event.kind {
            MaskEventKind::Excluded => self.counters.exclusions += 1,
            MaskEventKind::Recovered => self.counters.recoveries += 1,
            MaskEventKind::WrapAway => self.counters.wraps_away += 1,
            MaskEventKind::WrapReturn => self.counters.wraps_return += 1,
            MaskEventKind::BranchUnknown => self.counters.unknown += 1,
            MaskEventKind::Requalified => {}
        }
        if self.events.len() >= self.max_events {
            let drop = self.events.len() + 1 - self.max_events;
            self.events.drain(..drop);
        }
        self.events.push(event);
    }

    /// Explicit requalification: every channel starts a NEW startup baseline.
    /// This is the only way to clear an unknown branch. Call it at the start
    /// of an acquisition or on an explicit operator request, never on an
    /// alert reset.
    pub fn requalify_all(&mut self, time_us: u64, why: &str) {
        for b in 0..BOARDS {
            if self.ranges[b].is_none() { continue; }
            for s in 0..SENSORS { for a in 0..AXES {
                self.channels[b][s][a] = Channel::fresh();
            }}
            self.last_frame[b] = None;
            self.push(MaskEvent { time_us, board: b, sensor: 0, axis: 0,
                kind: MaskEventKind::Requalified, detail: why.into(), delay_us: None });
        }
    }

    /// A sensor configuration change invalidates all branch history.
    pub fn config_changed(&mut self, ranges: [Option<BoardRange>; BOARDS], time_us: u64) {
        self.ranges = ranges;
        for b in 0..BOARDS {
            let cause = if self.ranges[b].is_some() { UnknownCause::ConfigChange } else { UnknownCause::UnverifiedRange };
            self.set_board_unknown(b, time_us, cause);
        }
    }

    fn set_board_unknown(&mut self, b: usize, time_us: u64, cause: UnknownCause) {
        for s in 0..SENSORS { for a in 0..AXES { self.set_unknown(b, s, a, time_us, cause); } }
    }

    fn set_unknown(&mut self, b: usize, s: usize, a: usize, time_us: u64, cause: UnknownCause) {
        let ch = &mut self.channels[b][s][a];
        if matches!(ch.trust, Trust::Unknown(_)) { return; }
        ch.trust = Trust::Unknown(cause);
        if ch.valid {
            ch.valid = false;
            ch.invalid_since_us = Some(time_us);
        }
        ch.exclusion = Some(Exclusion::UnknownBranch(cause));
        self.push(MaskEvent { time_us, board: b, sensor: s, axis: a,
            kind: MaskEventKind::BranchUnknown, detail: format!("{cause:?}"), delay_us: None });
    }

    /// Board-level frame check. Returns false for a duplicate or
    /// non-advancing (stale) frame, which must be ignored entirely. A frame
    /// identifier or clock that runs backwards is a controller reset.
    pub fn begin_frame(&mut self, board: usize, frame_id: u32, base_time_us: u64) -> bool {
        if board >= BOARDS { return false; }
        if let Some((id, time)) = self.last_frame[board] {
            if frame_id < id || base_time_us < time {
                self.set_board_unknown(board, base_time_us, UnknownCause::ControllerReset);
            } else if frame_id == id || base_time_us == time {
                self.counters.ignored_duplicate_frames += 1;
                return false;
            }
        }
        self.last_frame[board] = Some((frame_id, base_time_us));
        true
    }

    /// True when the channel's branch is unknown because of a sample gap.
    /// Research hook for the HE-MASK-01 evidence policy; not used live.
    pub fn gap_pending(&self, b: usize, s: usize, a: usize) -> bool {
        matches!(self.channels[b][s][a].trust, Trust::Unknown(UnknownCause::Gap))
    }

    /// Last finite raw reading of a channel.
    pub fn last_raw(&self, b: usize, s: usize, a: usize) -> Option<f64> { self.channels[b][s][a].last.map(|x| x.1) }

    /// Last finite reading with its time.
    pub fn last_sample(&self, b: usize, s: usize, a: usize) -> Option<(u64, f64)> { self.channels[b][s][a].last }

    /// Valid and never evidence-requalified since the last explicit
    /// requalification: the only channels allowed to support a requalification.
    pub fn is_support(&self, b: usize, s: usize, a: usize) -> bool {
        let ch = &self.channels[b][s][a];
        ch.valid && !ch.evidence_derived
    }

    pub fn is_evidence_derived(&self, b: usize, s: usize, a: usize) -> bool { self.channels[b][s][a].evidence_derived }

    /// Evidence-based requalification after a gap (HE-MASK-01 candidate,
    /// research only). Acts only on a gap-unknown channel; any other unknown
    /// cause still needs a full requalification. The channel returns on
    /// branch 0 and must still complete the recovery streak.
    pub fn requalify_gap_channel(&mut self, b: usize, s: usize, a: usize, time_us: u64, detail: String) -> bool {
        if !self.gap_pending(b, s, a) { return false; }
        let ch = &mut self.channels[b][s][a];
        ch.trust = Trust::Trusted;
        ch.branch = 0;
        ch.recovering = true;
        ch.streak = 0;
        ch.evidence_derived = true;
        self.push(MaskEvent { time_us, board: b, sensor: s, axis: a, kind: MaskEventKind::Requalified, detail, delay_us: None });
        true
    }

    pub fn is_valid(&self, b: usize, s: usize, a: usize) -> bool { self.channels[b][s][a].valid }
    pub fn exclusion(&self, b: usize, s: usize, a: usize) -> Option<Exclusion> {
        let ch = &self.channels[b][s][a];
        match ch.trust {
            Trust::Unknown(cause) => Some(Exclusion::UnknownBranch(cause)),
            _ => ch.exclusion,
        }
    }
    pub fn branch(&self, b: usize, s: usize, a: usize) -> Option<i32> {
        let ch = &self.channels[b][s][a];
        (!matches!(ch.trust, Trust::Unknown(_))).then_some(ch.branch)
    }
    pub fn advisory(&self, b: usize, s: usize, a: usize) -> bool { self.channels[b][s][a].advisory }

    /// Valid axes of one board as [sensor][axis].
    pub fn board_valid(&self, b: usize) -> [[bool; AXES]; SENSORS] {
        std::array::from_fn(|s| std::array::from_fn(|a| self.channels[b][s][a].valid))
    }

    pub fn active_axes(&self) -> [usize; BOARDS] {
        std::array::from_fn(|b| self.channels[b].iter().flatten().filter(|c| c.valid).count())
    }

    pub fn unknown_axes(&self) -> usize {
        self.channels.iter().flatten().flatten().filter(|c| matches!(c.trust, Trust::Unknown(_))).count()
    }

    /// Classify one raw sample. `value` is None for a missing sample or bad
    /// status. Returns whether the sample may reach the solver.
    pub fn observe(&mut self, b: usize, s: usize, a: usize, time_us: u64, value: Option<f64>) -> bool {
        self.counters.samples += 1;
        let th = self.thresholds.clone();
        let Some(range) = self.ranges[b].as_ref().map(|r| r.axes[a]) else {
            return self.finish(b, s, a, time_us, Err(Exclusion::UnknownBranch(UnknownCause::UnverifiedRange)));
        };
        let half = range.half_range_mt;
        let period = range.period_mt();
        let Some(v) = value else {
            if let Trust::Startup(_) = self.channels[b][s][a].trust {
                self.set_unknown(b, s, a, time_us, UnknownCause::StartupMissing);
            }
            return self.finish(b, s, a, time_us, Err(Exclusion::Missing));
        };
        if !v.is_finite() {
            if let Trust::Startup(_) = self.channels[b][s][a].trust {
                self.set_unknown(b, s, a, time_us, UnknownCause::StartupMissing);
            }
            return self.finish(b, s, a, time_us, Err(Exclusion::NonFinite));
        }
        // Continuity and branch tracking on every finite reading, including
        // near-rail readings and samples that will be rejected.
        if let Some((t0, v0)) = self.channels[b][s][a].last {
            let dt = time_us.saturating_sub(t0);
            let d = v - v0;
            if dt > th.max_continuity_us {
                self.set_unknown(b, s, a, time_us, UnknownCause::Gap);
            } else if d.abs() >= th.wrap_step_fraction * period {
                if d.abs() <= period + th.period_tolerance_lsb * range.lsb_mt
                    && v.signum() != v0.signum()
                {
                    let ch = &mut self.channels[b][s][a];
                    let before = ch.branch;
                    ch.branch -= d.signum() as i32;
                    let after = ch.branch;
                    let trusted = !matches!(ch.trust, Trust::Unknown(_));
                    if trusted {
                        let kind = if after.abs() < before.abs() { MaskEventKind::WrapReturn } else { MaskEventKind::WrapAway };
                        self.push(MaskEvent { time_us, board: b, sensor: s, axis: a, kind,
                            detail: format!("step {d:.4} mT, branch {before} -> {after}"), delay_us: None });
                    }
                    if let Trust::Startup(_) = self.channels[b][s][a].trust {
                        self.set_unknown(b, s, a, time_us, UnknownCause::StartupDiscontinuity);
                    }
                } else {
                    self.set_unknown(b, s, a, time_us, UnknownCause::ImpossibleStep);
                }
            } else if d.abs() >= th.unexplained_step_fraction * period {
                self.set_unknown(b, s, a, time_us, UnknownCause::UnexplainedStep);
            } else if d.abs() > th.legacy_step_mt {
                self.set_unknown(b, s, a, time_us, UnknownCause::LegacyStep);
            }
        }
        let guard = th.guard_fraction * half;
        let reentry = th.reentry_fraction * half;
        let ch = &mut self.channels[b][s][a];
        ch.last = Some((time_us, v));
        ch.advisory = v.abs() >= th.advisory_fraction * half;
        let outcome = match ch.trust {
            Trust::Unknown(cause) => Err(Exclusion::UnknownBranch(cause)),
            Trust::Startup(count) => {
                if v.abs() >= guard {
                    self.set_unknown(b, s, a, time_us, UnknownCause::StartupNearRail);
                    Err(Exclusion::UnknownBranch(UnknownCause::StartupNearRail))
                } else {
                    let count = count + 1;
                    ch.trust = if count >= th.startup_frames { Trust::Trusted } else { Trust::Startup(count) };
                    Err(Exclusion::Startup)
                }
            }
            Trust::Trusted => {
                if ch.branch != 0 {
                    ch.recovering = true; ch.streak = 0;
                    Err(Exclusion::WrappedBranch)
                } else if v.abs() >= guard {
                    ch.recovering = true; ch.streak = 0;
                    Err(Exclusion::NearRail)
                } else if ch.recovering {
                    ch.streak = if v.abs() < reentry { ch.streak + 1 } else { 0 };
                    if ch.streak >= th.recovery_streak { ch.recovering = false; Ok(()) }
                    else { Err(Exclusion::Recovering) }
                } else { Ok(()) }
            }
        };
        self.finish(b, s, a, time_us, outcome)
    }

    fn finish(&mut self, b: usize, s: usize, a: usize, time_us: u64, outcome: Result<(), Exclusion>) -> bool {
        let ch = &mut self.channels[b][s][a];
        // Any rejection of a trusted channel requires a clean recovery streak.
        if outcome.is_err() && matches!(ch.trust, Trust::Trusted)
            && matches!(outcome, Err(Exclusion::Missing | Exclusion::NonFinite))
        {
            ch.recovering = true; ch.streak = 0;
        }
        let was_valid = ch.valid;
        let first_valid = ch.invalid_since_us.is_none() && !was_valid && outcome.is_ok();
        ch.valid = outcome.is_ok();
        ch.exclusion = outcome.err();
        if ch.valid { self.counters.valid += 1; }
        let event = match (was_valid, ch.valid) {
            (true, false) => {
                ch.invalid_since_us = Some(time_us);
                Some(MaskEvent { time_us, board: b, sensor: s, axis: a, kind: MaskEventKind::Excluded,
                    detail: ch.exclusion.map(|e| e.label()).unwrap_or_default(), delay_us: None })
            }
            (false, true) if !first_valid => {
                let since = ch.invalid_since_us.take();
                Some(MaskEvent { time_us, board: b, sensor: s, axis: a, kind: MaskEventKind::Recovered,
                    detail: String::new(), delay_us: since.map(|t| time_us.saturating_sub(t)) })
            }
            _ => None,
        };
        if let Some(event) = event { self.push(event); }
        self.channels[b][s][a].valid
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: u64 = 29_000;

    fn mask_with(range: BoardRange) -> ChannelMask {
        ChannelMask::new(MaskThresholds::default(), [Some(range.clone()), Some(range.clone()), Some(range)])
    }

    fn dec01() -> ChannelMask { mask_with(BoardRange::inferred_dec01()) }

    /// Feed a sequence to one channel; returns validity per sample.
    fn feed(mask: &mut ChannelMask, a: usize, values: &[f64], t0: u64) -> Vec<bool> {
        values.iter().enumerate().map(|(i, v)| mask.observe(0, 0, a, t0 + i as u64 * DT, Some(*v))).collect()
    }

    fn startup(mask: &mut ChannelMask, a: usize, value: f64) -> u64 {
        let n = mask.thresholds.startup_frames as usize;
        let ok = feed(mask, a, &vec![value; n], 0);
        assert!(ok.iter().all(|v| !v), "startup samples are never passed to the solver");
        n as u64 * DT
    }

    #[test]
    fn clean_channel_becomes_valid_after_startup_and_stays_valid() {
        let mut m = dec01();
        let t = startup(&mut m, 0, 1.0);
        let v = feed(&mut m, 0, &[1.0, 1.5, 0.0, -1.5, -2.5, -4.3], t);
        assert_eq!(v, [true; 6]);
        assert_eq!(m.branch(0, 0, 0), Some(0));
    }

    #[test]
    fn forward_wrap_is_excluded_even_inside_guard_and_reverse_wrap_recovers_only_after_streak() {
        let mut m = dec01();
        let z = 2;
        let half = 7.929856;
        let mut t = startup(&mut m, z, 5.0);
        // approach the rail, wrap forward, then move inside the guard on the wrapped branch
        let up = [6.5, 7.2, 7.9];
        assert_eq!(feed(&mut m, z, &up, t), [true, false, false]);
        t += 3 * DT;
        let wrapped = [-7.9, -7.0, -6.0, -4.0];   // raw values inside guard, true field beyond the rail
        assert!(feed(&mut m, z, &wrapped, t).iter().all(|v| !v));
        assert_eq!(m.branch(0, 0, z), Some(1));
        assert_eq!(m.exclusion(0, 0, z), Some(Exclusion::WrappedBranch));
        t += 4 * DT;
        // reverse crossing back to the trusted branch, then a clean streak below re-entry
        let back = [-6.5, -7.8, 7.85, 7.5];
        assert!(feed(&mut m, z, &back, t).iter().all(|v| !v));
        assert_eq!(m.branch(0, 0, z), Some(0));
        t += 4 * DT;
        let streak = m.thresholds.recovery_streak as usize;
        let clean = vec![0.5 * half; streak];
        let v = feed(&mut m, z, &clean, t);
        assert!(v[..streak - 1].iter().all(|v| !v));
        assert!(v[streak - 1]);
        let ev = m.events();
        assert!(ev.iter().any(|e| e.kind == MaskEventKind::WrapAway));
        assert!(ev.iter().any(|e| e.kind == MaskEventKind::WrapReturn));
        assert!(ev.iter().any(|e| e.kind == MaskEventKind::Recovered && e.delay_us.is_some()));
    }

    #[test]
    fn sub_8mt_period_is_detected_where_the_legacy_8mt_rule_is_blind() {
        // Gain 0 res 0 X half range 0.751*... use a 2 mT rail: 4 mT period.
        let range = BoardRange {
            axes: [AxisRange::from_half_range(2.0); 3],
            provenance: RangeProvenance::InferredRecorded { gain: 0, resolution: 0, hall_conf: 0xC, basis: "synthetic".into() },
        };
        let mut m = mask_with(range);
        let mut t = startup(&mut m, 0, 0.5);
        let v = feed(&mut m, 0, &[1.5, 1.95, -1.96, -1.0], t);
        assert_eq!(v, [true, false, false, false]);
        assert_eq!(m.branch(0, 0, 0), Some(1));
        t += 4 * DT;
        assert!(!m.observe(0, 0, 0, t, Some(0.1)), "wrapped branch stays excluded");
    }

    #[test]
    fn rail_chatter_needs_a_clean_streak_below_reentry() {
        let mut m = dec01();
        let half = 4.9152;
        let t = startup(&mut m, 0, 3.0);
        // hover between 0.86 and 0.92 of the rail: never readmitted
        let chatter: Vec<f64> = (0..40).map(|i| if i % 2 == 0 { 0.92 * half } else { 0.86 * half }).collect();
        assert!(feed(&mut m, 0, &chatter, t).iter().all(|v| !v));
        assert_eq!(m.exclusion(0, 0, 0), Some(Exclusion::Recovering));
    }

    #[test]
    fn wrapped_or_near_rail_start_is_rejected_until_requalified() {
        let mut m = dec01();
        // starts at 97% of the Z rail (left 13 Z in Data3) or wrapped near the rail (left 14 Z)
        let v = feed(&mut m, 2, &[7.74, 7.70, 2.0, 1.0], 0);
        assert!(v.iter().all(|v| !v));
        assert_eq!(m.exclusion(0, 0, 2), Some(Exclusion::UnknownBranch(UnknownCause::StartupNearRail)));
        // later in-range readings do not requalify it
        assert!(!m.observe(0, 0, 2, 10 * DT, Some(0.0)));
        // explicit requalification starts a new baseline
        m.requalify_all(11 * DT, "operator");
        let t = 12 * DT;
        let n = m.thresholds.startup_frames as usize;
        let v = feed(&mut m, 2, &vec![1.0; n + 1], t);
        assert!(v[n]);
    }

    #[test]
    fn startup_discontinuity_is_unknown() {
        let mut m = dec01();
        let v = feed(&mut m, 2, &[3.0, 3.5, -5.0, 2.0], 0);   // 8.5 mT unexplained step in startup
        assert!(v.iter().all(|v| !v));
        assert!(matches!(m.exclusion(0, 0, 2), Some(Exclusion::UnknownBranch(_))));
    }

    #[test]
    fn gap_makes_branch_unknown_but_short_rejections_preserve_branch() {
        let mut m = dec01();
        let t = startup(&mut m, 0, 1.0);
        // missing samples inside the continuity window keep branch state
        assert!(!m.observe(0, 0, 0, t, None));
        assert!(!m.observe(0, 0, 0, t + DT, Some(f64::NAN)));
        let streak = m.thresholds.recovery_streak as usize;
        let v = feed(&mut m, 0, &vec![1.0; streak], t + 2 * DT);
        assert!(v[streak - 1]);
        assert_eq!(m.branch(0, 0, 0), Some(0));
        // a gap longer than the continuity limit is ambiguous history
        let late = t + 2 * DT + streak as u64 * DT + 400_000;
        assert!(!m.observe(0, 0, 0, late, Some(1.0)));
        assert_eq!(m.exclusion(0, 0, 0), Some(Exclusion::UnknownBranch(UnknownCause::Gap)));
        assert_eq!(m.branch(0, 0, 0), None);
    }

    #[test]
    fn unexplained_and_impossible_steps_are_unknown() {
        let mut m = dec01();
        let t = startup(&mut m, 0, 0.0);
        assert!(!m.observe(0, 0, 0, t, Some(3.5)));     // 3.5 mT on a 9.83 mT period: unexplained
        assert_eq!(m.exclusion(0, 0, 0), Some(Exclusion::UnknownBranch(UnknownCause::UnexplainedStep)));
        let mut m = dec01();
        let t = startup(&mut m, 1, 4.0);
        assert!(m.observe(0, 0, 1, t, Some(4.4)));
        assert!(!m.observe(0, 0, 1, t + DT, Some(-6.0)));  // larger than one period: impossible
        assert_eq!(m.exclusion(0, 0, 1), Some(Exclusion::UnknownBranch(UnknownCause::ImpossibleStep)));
    }

    #[test]
    fn legacy_8mt_rule_is_kept_for_wide_periods() {
        let range = BoardRange {
            axes: [AxisRange::from_half_range(40.0); 3],
            provenance: RangeProvenance::InferredRecorded { gain: 0, resolution: 1, hall_conf: 0, basis: "synthetic".into() },
        };
        let mut m = mask_with(range);
        let t = startup(&mut m, 0, 0.0);
        assert!(!m.observe(0, 0, 0, t, Some(9.0)));    // 9 mT < 0.3 x 80 mT, but above 8 mT
        assert_eq!(m.exclusion(0, 0, 0), Some(Exclusion::UnknownBranch(UnknownCause::LegacyStep)));
    }

    #[test]
    fn duplicate_frames_are_ignored_and_resets_or_config_changes_are_unknown() {
        let mut m = dec01();
        assert!(m.begin_frame(1, 10, 1000));
        assert!(!m.begin_frame(1, 10, 1000));
        assert_eq!(m.counters.ignored_duplicate_frames, 1);
        assert!(m.begin_frame(1, 11, 2000));
        assert!(m.begin_frame(1, 3, 500));   // controller reset
        assert_eq!(m.exclusion(1, 5, 2), Some(Exclusion::UnknownBranch(UnknownCause::ControllerReset)));
        assert_eq!(m.exclusion(0, 5, 2), Some(Exclusion::Startup));
        m.config_changed([BoardRange::verified(7, 0, 0xC), BoardRange::verified(5, 0, 0xC), None], 600);
        assert_eq!(m.exclusion(0, 0, 0), Some(Exclusion::UnknownBranch(UnknownCause::ConfigChange)));
        assert_eq!(m.exclusion(2, 0, 0), Some(Exclusion::UnknownBranch(UnknownCause::UnverifiedRange)));
    }

    #[test]
    fn mixed_settings_use_each_boards_own_period() {
        let wide = BoardRange::verified(4, 0, 0xC).unwrap();     // larger rail than gain 7
        let narrow = BoardRange::inferred_dec01();
        let mut m = ChannelMask::new(MaskThresholds::default(), [Some(narrow.clone()), Some(wide.clone()), Some(narrow)]);
        let n = m.thresholds.startup_frames as u64;
        for i in 0..n { m.observe(0, 0, 0, i * DT, Some(4.0)); m.observe(1, 0, 0, i * DT, Some(4.0)); }
        // a 4.0 -> 4.6 mT reading is inside the wide rail but beyond the narrow guard
        assert!(!m.observe(0, 0, 0, n * DT, Some(4.6)));
        assert!(m.observe(1, 0, 0, n * DT, Some(4.6)));
        assert!(wide.axes[0].half_range_mt > 4.6 / 0.9);
    }

    #[test]
    fn unverified_board_range_never_passes() {
        let mut m = ChannelMask::new(MaskThresholds::default(), [Some(BoardRange::inferred_dec01()), None, None]);
        for i in 0..80 { assert!(!m.observe(1, 0, 0, i * DT, Some(0.1))); }
    }
}
