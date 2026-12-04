//! EXPERIMENTAL evidence-based gap requalification (HE-MASK-01, provisional).
//!
//! The production default is `GapPolicy::Strict`. Under
//! `GapPolicy::EvidenceExperimental`, a channel whose branch became unknown
//! only because of a sample gap may return on branch 0 when:
//!
//! 1. A reference pose is fitted from **support** channels only: valid and
//!    never evidence-requalified since the last explicit requalification.
//!    Candidates never enter the reference fit (no circular validation) and
//!    readmitted channels never support another readmission (no cascade).
//! 2. That reference passes the full pose gate (rank, conditioning, three
//!    active boards, RMSE, convergence). Otherwise nothing is readmitted, the
//!    pose stays suppressed and only an explicit requalification helps. This
//!    covers simultaneous loss of all boards.
//! 3. The candidate reading is inside the re-entry band and within a quarter
//!    period (half the rail) of the reference prediction. Branches are one
//!    full period apart.
//! 4. The readmitted channel still completes the normal recovery streak.
//!
//! Gap bridging is not offered.

use crate::channel_mask::ChannelMask;
use crate::rigid_fit::{fit_masked, predicted_raw_mt, AxisObservation, ConditioningThresholds, RigidProfile};

/// Fraction of the half range a residual may reach (quarter period).
pub const TOLERANCE_HALF_RANGE_FRACTION: f64 = 0.5;

#[derive(Debug, Clone)]
pub struct RequalRequest {
    pub support: Vec<AxisObservation>,
    /// (board, sensor, axis, single-axis observation, half range mT)
    pub candidates: Vec<(usize, usize, usize, AxisObservation, f64)>,
    pub seed: [f64; 6],
    pub cold_start: bool,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct RequalDecision {
    pub reference: Option<[f64; 6]>,
    pub reference_status: String,
    pub support_axes: usize,
    pub accepted: Vec<(usize, usize, usize, f64)>,
    pub rejected: Vec<(usize, usize, usize, f64)>,
}

/// Support observations from per-board raw fields, using only support axes.
pub fn support_observations(
    mask: &ChannelMask, profile: &RigidProfile, raw: &[[[f64; 3]; 16]; 3],
    background: impl Fn(usize, usize) -> [f64; 3],
) -> Vec<AxisObservation> {
    let mut out = Vec::new();
    for b in &profile.boards {
        let id = b.raw_board_id as usize;
        for s in 0..16 {
            let axes: [bool; 3] = std::array::from_fn(|a| mask.is_support(id, s, a) && raw[id][s][a].is_finite());
            if axes.iter().any(|x| *x) { out.push(AxisObservation::new(b, s, raw[id][s], background(id, s), axes)); }
        }
    }
    out
}

/// Gap-pending candidates whose latest reading is inside the re-entry band.
/// `reading(b, s, a)` returns the candidate's raw value for this instant.
pub fn candidates(
    mask: &ChannelMask, profile: &RigidProfile,
    reading: impl Fn(usize, usize, usize) -> Option<f64>, background: impl Fn(usize, usize) -> [f64; 3],
) -> Vec<(usize, usize, usize, AxisObservation, f64)> {
    let mut out = Vec::new();
    let reentry = mask.thresholds.reentry_fraction;
    for b in &profile.boards {
        let id = b.raw_board_id as usize;
        let Some(range) = mask.range(id).cloned() else { continue };
        for s in 0..16 { for a in 0..3 {
            if !mask.gap_pending(id, s, a) { continue; }
            let half = range.axes[a].half_range_mt;
            let Some(v) = reading(id, s, a).filter(|v| v.is_finite() && v.abs() < reentry * half) else { continue };
            let mut raw = [0.0; 3];
            raw[a] = v;
            let mut axes = [false; 3];
            axes[a] = true;
            out.push((id, s, a, AxisObservation::new(b, s, raw, background(id, s), axes), half));
        }}
    }
    out
}

/// Pure evaluation; safe to run off the UI thread.
pub fn evaluate(profile: &RigidProfile, req: &RequalRequest, noise_mt: [f64; 3], th: &ConditioningThresholds) -> RequalDecision {
    let support_axes = req.support.iter().map(AxisObservation::axis_count).sum();
    let mut d = RequalDecision { support_axes, ..Default::default() };
    if req.candidates.is_empty() { d.reference_status = "no candidates".into(); return d; }
    let o = fit_masked(profile, &req.support, req.seed, req.cold_start, noise_mt, th);
    let (Ok(()), Some(r)) = (&o.status, &o.result) else {
        d.reference_status = o.status.err().unwrap_or_else(|| "no result".into());
        return d;
    };
    d.reference = Some(r.pose);
    d.reference_status = "gated".into();
    let obs: Vec<AxisObservation> = req.candidates.iter().map(|c| c.3.clone()).collect();
    let pred = predicted_raw_mt(profile, &obs, r.pose);
    for ((b, s, a, o, half), p) in req.candidates.iter().zip(pred) {
        let res = o.measured_raw_mt[*a] - p[*a];
        if res.abs() < TOLERANCE_HALF_RANGE_FRACTION * half { d.accepted.push((*b, *s, *a, res)); }
        else { d.rejected.push((*b, *s, *a, res)); }
    }
    d
}

/// Applies accepted readmissions to channels still gap-pending.
pub fn apply(mask: &mut ChannelMask, d: &RequalDecision, time_us: u64) -> usize {
    d.accepted.iter().filter(|(b, s, a, r)| mask.requalify_gap_channel(*b, *s, *a, time_us,
        format!("evidence (experimental): residual {r:.4} mT, support {} axes", d.support_axes))).count()
}
