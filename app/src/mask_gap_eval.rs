//! HE-MASK-01 research evaluation: gap policies under synthetic fault injection.
//!
//! `app.exe mask-replay ... --phase gap [--range-scale 0.6]`
//!
//! Real December 1 streams are unwrapped with the adopted branch, then
//! re-wrapped on a simulated smaller rail (`range-scale` × the inferred rail),
//! so that real motion produces wraps with an exactly known true branch. Gaps
//! are injected centred on wrap crossings, so the crossing is unseen. The
//! evidence policy runs through the same `gap_requal` code as the live app.
//!
//! Scenarios: whole-stream loss (all boards), single-board dropout, partial
//! sensor dropout, correlated hidden wraps (the sensors that wrap are the
//! ones dropped), a misleading self-consistent group (dropped channels return
//! with readings from 10 s earlier: a real, self-consistent but wrong pose),
//! an incorrect reference (support board biased by 1 mT after the gap), and
//! wrapped startup (characterised, not solved).
//!
//! Research only. The live default keeps the strict rule.

use serde_json::{json, Value};
use std::path::Path;

use crate::channel_mask::{AxisRange, BoardRange, ChannelMask, MaskThresholds, RangeProvenance};
use crate::gap_requal::{apply, candidates, evaluate, support_observations, RequalRequest, TOLERANCE_HALF_RANGE_FRACTION};
use crate::mask_replay::{idx, load, match_frames, read_bytes, Matched, CH, RECORDINGS};
use crate::rigid_fit::{fit_masked, predicted_raw_mt, replay_axis_observations, ConditioningThresholds, RigidProfile, DEC01_NOISE_MT};

const ATTEMPT_EVERY: usize = 3;
const SETTLE_S: f64 = 15.0;
const SPACING_S: f64 = 20.0;
const WINDOW_S: f64 = 3.0;
const STALE_GROUP_FRAMES: usize = 300;
const SUPPORT_BIAS_MT: f64 = 1.0;

#[derive(Clone, Copy, PartialEq)]
enum Kind { WholeStream, SingleBoard, Partial, Correlated, Misleading, IncorrectReference }

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::WholeStream => "whole_stream_all_boards", Kind::SingleBoard => "single_board_dropout",
            Kind::Partial => "partial_sensor_dropout", Kind::Correlated => "correlated_hidden_wraps",
            Kind::Misleading => "misleading_self_consistent_group", Kind::IncorrectReference => "incorrect_reference_pose",
        }
    }
}

const SCENARIOS: [(Kind, &[f64], &[&str]); 6] = [
    (Kind::WholeStream, &[0.3, 1.0, 8.0, 20.0], &["strict", "bridge", "evidence"]),
    (Kind::SingleBoard, &[1.0, 8.0], &["strict", "evidence"]),
    (Kind::Partial, &[0.3, 1.0, 8.0, 20.0], &["strict", "evidence"]),
    (Kind::Correlated, &[1.0, 8.0], &["strict", "evidence"]),
    (Kind::Misleading, &[1.0, 8.0], &["strict", "evidence"]),
    (Kind::IncorrectReference, &[1.0, 8.0], &["strict", "evidence"]),
];

struct Sim {
    m: Matched,
    raw: Vec<[[[f64; 3]; 16]; 3]>,
    k: Vec<i8>,
    certain: Vec<bool>,
    half: [f64; 3],
}

impl Sim {
    fn kk(&self, i: usize, c: usize) -> Option<i8> { self.certain[i * CH + c].then_some(self.k[i * CH + c]) }
}

struct Gap { start: usize, end: usize, drop: [u16; 3] }

pub fn run(private: &Path, inputs: &Path, scale: f64) -> Result<Value, String> {
    let results: Vec<Result<(String, Value), String>> = std::thread::scope(|scope| {
        RECORDINGS.iter().map(|(name, rel)| scope.spawn(move || one(private, inputs, name, rel, scale).map(|v| (name.to_string(), v))))
            .collect::<Vec<_>>().into_iter().map(|h| h.join().unwrap_or_else(|_| Err("gap thread panicked".into()))).collect()
    });
    let mut out = serde_json::Map::new();
    out.insert("range_scale".into(), json!(scale));
    out.insert("attempt_every_frames".into(), json!(ATTEMPT_EVERY));
    out.insert("tolerance_half_range_fraction".into(), json!(TOLERANCE_HALF_RANGE_FRACTION));
    for r in results { let (k, v) = r?; out.insert(k, v); }
    Ok(Value::Object(out))
}

fn one(private: &Path, inputs: &Path, name: &str, rel: &str, scale: f64) -> Result<Value, String> {
    let rec = load(private, rel)?;
    let m = match_frames(&rec);
    let n = m.frame_id.len();
    let ids: Vec<u32> = read_bytes(&inputs.join(format!("{name}.frame_ids.u32")))?
        .chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    if ids != m.frame_id { return Err(format!("{name}: frame ids differ from export")); }
    let av = read_bytes(&inputs.join(format!("{name}.adopted_valid.u8")))?;
    let ab: Vec<i8> = read_bytes(&inputs.join(format!("{name}.adopted_branch.i8")))?.into_iter().map(|b| b as i8).collect();
    let text = std::fs::read_to_string(inputs.join(format!("{name}.profile.json"))).map_err(|e| e.to_string())?;
    let p = RigidProfile::from_json(&text)?;
    let real = BoardRange::inferred_dec01();
    let half: [f64; 3] = std::array::from_fn(|a| scale * real.axes[a].half_range_mt);
    let mut raw = vec![[[[0.0; 3]; 16]; 3]; n];
    let mut k = vec![0i8; n * CH];
    let mut certain = vec![false; n * CH];
    for i in 0..n { for b in 0..3 { for s in 0..16 { for a in 0..3 {
        let c = idx(b, s, a);
        let t = m.field[i][b][s][a] + ab[i * CH + c] as f64 * real.axes[a].period_mt();
        let kk = (t / (2.0 * half[a])).round();
        raw[i][b][s][a] = t - kk * 2.0 * half[a];
        k[i * CH + c] = kk as i8;
        certain[i * CH + c] = av[i * CH + c] != 0 || ab[i * CH + c] != 0;
    }}}}
    let sim = Sim { m, raw, k, certain, half };
    let crossings: Vec<usize> = (1..n).filter(|&i| (0..CH).any(|c| matches!((sim.kk(i, c), sim.kk(i - 1, c)), (Some(x), Some(y)) if x != y))).collect();
    let mut scen = serde_json::Map::new();
    let jobs: Vec<(Kind, f64, &str)> = SCENARIOS.iter().flat_map(|(kd, ds, ps)| ds.iter().flat_map(move |d| ps.iter().map(move |p| (*kd, *d, *p)))).collect();
    let rows: Vec<(Kind, f64, &str, Value)> = std::thread::scope(|scope| {
        jobs.iter().map(|&(kd, d, pol)| {
            let (sim, p, cr) = (&sim, &p, &crossings);
            scope.spawn(move || {
                let gaps = place_gaps(sim, cr, d, kd);
                (kd, d, pol, simulate(sim, &gaps, p, pol, kd))
            })
        }).collect::<Vec<_>>().into_iter().map(|h| h.join().unwrap()).collect()
    });
    for (kd, d, pol, v) in rows {
        let e = scen.entry(kd.name()).or_insert_with(|| json!({})).as_object_mut().unwrap()
            .entry(format!("{d}")).or_insert_with(|| json!({}));
        e[pol] = v;
    }
    Ok(json!({"frames": n, "simulated_half_range_mt": sim.half, "wrap_crossing_frames": crossings.len(),
        "wrapped_startup": wrapped_startup(&sim, &p), "scenarios": scen}))
}

/// Gaps centred on crossings. `drop` is the per-board sensor set lost (whole
/// stream: every frame skipped instead).
fn place_gaps(sim: &Sim, crossings: &[usize], d: f64, kind: Kind) -> Vec<Gap> {
    let t = |i: usize| sim.m.t_s(i);
    let n = sim.m.frame_id.len();
    let mut out = Vec::new();
    let mut next = SETTLE_S;
    for &c in crossings {
        let tc = t(c);
        if tc - d / 2.0 < next { continue; }
        let start = (0..=c).rev().take_while(|&i| t(i) >= tc - d / 2.0).last().unwrap_or(c);
        let end = (c..n).take_while(|&i| t(i) <= tc + d / 2.0).last().unwrap_or(c) + 1;
        if end + 1 >= n || start == 0 { break; }
        let g = out.len();
        let drop: [u16; 3] = match kind {
            Kind::WholeStream => [0xffff; 3],
            Kind::SingleBoard => std::array::from_fn(|b| if b == g % 3 { 0xffff } else { 0 }),
            Kind::Correlated => std::array::from_fn(|b| {
                let mut score: Vec<(usize, usize)> = (0..16).map(|s| ((0..3).filter(|&a| {
                    let c = idx(b, s, a);
                    matches!((sim.kk(start - 1, c), sim.kk(end, c)), (Some(x), Some(y)) if x != y)
                }).count(), s)).collect();
                score.sort_by(|x, y| y.cmp(x));
                score.iter().take(6).fold(0u16, |m, (_, s)| m | (1 << s))
            }),
            _ => std::array::from_fn(|_| (0..4).fold(0u16, |m, j| m | (1 << ((g * 4 + j) % 16)))),
        };
        out.push(Gap { start, end, drop });
        next = tc + d / 2.0 + SPACING_S;
    }
    out
}

fn quant(mut v: Vec<f64>, q: f64) -> f64 {
    if v.is_empty() { return f64::NAN; }
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * q).round() as usize]
}

fn sim_range(half: [f64; 3]) -> BoardRange {
    BoardRange { axes: half.map(AxisRange::from_half_range),
        provenance: RangeProvenance::InferredRecorded { gain: 0, resolution: 0, hall_conf: 0, basis: "synthetic reduced rail".into() } }
}

fn simulate(sim: &Sim, gaps: &[Gap], p: &RigidProfile, policy: &str, kind: Kind) -> Value {
    let n = sim.m.frame_id.len();
    let mut th = MaskThresholds::default();
    if policy == "bridge" { th.max_continuity_us = u64::MAX; }
    let r = sim_range(sim.half);
    let mut mask = ChannelMask::new(th, [Some(r.clone()), Some(r.clone()), Some(r)]);
    let cth = ConditioningThresholds::default();
    let bg = |id: usize, s: usize| p.boards.iter().find(|b| b.raw_board_id as usize == id)
        .and_then(|b| b.background_raw_mt.as_ref().map(|x| x[s])).unwrap_or([0.0; 3]);
    let window = |i: usize| gaps.iter().find(|g| i >= g.end && sim.m.t_s(i) - sim.m.t_s(g.end) < WINDOW_S);
    let mut exposed = [false; CH];      // hidden wrap across a gap, not yet re-observed by a full requalification
    let (mut hazard, mut wrong_total, mut avail, mut frames) = (0u64, 0u64, 0u64, 0u64);
    let (mut accepted, mut accepted_wrong_branch, mut accepted_beyond_tol, mut rejected, mut no_ref, mut attempts) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut res_ok, mut res_bad) = (Vec::new(), Vec::new());
    let mut hidden = 0usize;
    let (mut ms_gated, mut ms_ungated, mut mask_us) = (Vec::new(), Vec::new(), Vec::new());
    let mut seed: Option<[f64; 6]> = None;
    // Oracle startup exclusion (emulates the adopted analysis's exclusion of channels wrapped
    // at the start): a channel truly wrapped or of unknown truth during the baseline is fed as
    // missing there, so it stays unknown. The ambiguity itself is reported by wrapped_startup.
    let base = MaskThresholds::default().startup_frames as usize + 5;
    let startup_excluded: Vec<bool> = (0..CH).map(|c| (0..=base.min(n - 1)).any(|i| sim.kk(i, c) != Some(0))).collect();
    for i in 0..n {
        let gap = gaps.iter().find(|g| i >= g.start && i < g.end);
        if kind == Kind::WholeStream && gap.is_some() { continue; }
        if let Some(g) = gaps.iter().find(|g| g.end == i) {
            for c in 0..CH {
                let (b, s) = (c / 48, (c / 3) % 16);
                if g.drop[b] & (1 << s) == 0 { continue; }
                if matches!((sim.kk(g.start - 1, c), sim.kk(i, c)), (Some(x), Some(y)) if x != y) { exposed[c] = true; hidden += 1; }
            }
        }
        frames += 1;
        // Readings for this frame, with injected faults.
        let mut raw = sim.raw[i];
        if let Some(g) = window(i) {
            for b in 0..3 { for s in 0..16 {
                let dropped = g.drop[b] & (1 << s) != 0;
                if kind == Kind::Misleading && dropped && i >= STALE_GROUP_FRAMES { raw[b][s] = sim.raw[i - STALE_GROUP_FRAMES][b][s]; }
                if kind == Kind::IncorrectReference && !dropped && b == 1 { for a in 0..3 { raw[b][s][a] += SUPPORT_BIAS_MT; } }
            }}
        }
        let clock = std::time::Instant::now();
        for b in 0..3 {
            mask.begin_frame(b, sim.m.frame_id[i], sim.m.base_us[i][b]);
            for s in 0..16 {
                let lost = gap.is_some_and(|g| g.drop[b] & (1 << s) != 0);
                let present = !lost && sim.m.present[i][b] & (1 << s) != 0;
                let present = present && !(i <= base && (0..3).any(|a| startup_excluded[idx(b, s, a)]));
                for a in 0..3 { mask.observe(b, s, a, sim.m.time_us[i][b][s], present.then_some(raw[b][s][a])); }
            }
        }
        mask_us.push(clock.elapsed().as_secs_f64() * 1e6);
        if policy == "evidence" && i % ATTEMPT_EVERY == 0 {
            let clock = std::time::Instant::now();
            let cands = candidates(&mask, p, |b, s, a| (sim.m.present[i][b] & (1 << s) != 0 && !gap.is_some_and(|g| g.drop[b] & (1 << s) != 0)).then_some(raw[b][s][a]), &bg);
            if !cands.is_empty() {
                attempts += 1;
                let req = RequalRequest { support: support_observations(&mask, p, &raw, &bg), candidates: cands, seed: seed.unwrap_or(p.initial_pose), cold_start: seed.is_none() };
                let d = evaluate(p, &req, DEC01_NOISE_MT, &cth);
                if d.reference.is_some() { seed = d.reference; } else { no_ref += 1; }
                rejected += d.rejected.len() as u64;
                for (b, s, a, res) in d.accepted.iter().chain(&d.rejected) {
                    let c = idx(*b, *s, *a);
                    match sim.kk(i, c) { Some(0) => res_ok.push(res.abs()), Some(_) => res_bad.push(res.abs()), None => {} }
                }
                for (b, s, a, _) in &d.accepted {
                    let c = idx(*b, *s, *a);
                    if sim.kk(i, c).is_some_and(|x| x != 0) { accepted_wrong_branch += 1; }
                    if (raw[*b][*s][*a] - sim.raw[i][*b][*s][*a]).abs() >= TOLERANCE_HALF_RANGE_FRACTION * sim.half[*a] { accepted_beyond_tol += 1; }
                }
                accepted += apply(&mut mask, &d, sim.m.time_us[i][0][0]) as u64;
                let ms = clock.elapsed().as_secs_f64() * 1e3;
                if d.reference.is_some() { ms_gated.push(ms) } else { ms_ungated.push(ms) }
            }
        }
        let mut per_board = [0usize; 3];
        for b in 0..3 { for s in 0..16 { for a in 0..3 {
            if !mask.is_valid(b, s, a) { continue; }
            per_board[b] += 1;
            let c = idx(b, s, a);
            if sim.kk(i, c).is_some_and(|x| x != 0) {
                wrong_total += 1;
                if exposed[c] || mask.is_evidence_derived(b, s, a) { hazard += 1; }
            }
        }}}
        if per_board.iter().all(|x| *x >= 12) { avail += 1; }
    }
    json!({
        "gaps": gaps.len(), "channels_wrapped_unseen_across_gaps": hidden,
        "startup_excluded_axes_oracle": startup_excluded.iter().filter(|x| **x).count(),
        "wrong_branch_valid_samples_on_gap_affected_channels": hazard,
        "wrong_branch_valid_samples_all_causes": wrong_total,
        "three_board_availability": avail as f64 / frames.max(1) as f64,
        "timing": {"mask_us_per_frame_median_p99": [quant(mask_us.clone(), 0.5), quant(mask_us, 0.99)],
            "attempt_ms_gated_median_p99_max": [quant(ms_gated.clone(), 0.5), quant(ms_gated.clone(), 0.99), quant(ms_gated, 1.0)],
            "attempt_ms_ungated_median_p99": [quant(ms_ungated.clone(), 0.5), quant(ms_ungated, 0.99)]},
        "evidence": {"attempts": attempts, "attempts_without_gated_support_pose": no_ref, "accepted": accepted, "rejected": rejected,
            "accepted_on_wrong_branch": accepted_wrong_branch, "accepted_with_injected_deviation_beyond_tolerance": accepted_beyond_tol,
            "residual_true_branch0_mt_p99_max": [quant(res_ok.clone(), 0.99), quant(res_ok, 1.0)],
            "residual_true_wrapped_mt_min_p01": [quant(res_bad.clone(), 0.0), quant(res_bad, 0.01)]},
    })
}

/// Startup ambiguity on the reduced rail: channels truly beyond the rail but
/// inside the guard when the 50-frame baseline completes are accepted on
/// branch 0 by every policy. Reports how many, and whether a rigid-model
/// residual would reveal them (diagnostic only; not implemented as a check).
fn wrapped_startup(sim: &Sim, p: &RigidProfile) -> Value {
    let th = MaskThresholds::default();
    let r = sim_range(sim.half);
    let mut mask = ChannelMask::new(th.clone(), [Some(r.clone()), Some(r.clone()), Some(r)]);
    let n = sim.m.frame_id.len();
    let at = (th.startup_frames as usize + 5).min(n - 1);
    for i in 0..=at {
        for b in 0..3 {
            mask.begin_frame(b, sim.m.frame_id[i], sim.m.base_us[i][b]);
            for s in 0..16 { let pr = sim.m.present[i][b] & (1 << s) != 0;
                for a in 0..3 { mask.observe(b, s, a, sim.m.time_us[i][b][s], pr.then_some(sim.raw[i][b][s][a])); } }
        }
    }
    let valid: [[[bool; 3]; 16]; 3] = std::array::from_fn(|b| std::array::from_fn(|s| std::array::from_fn(|a| mask.is_valid(b, s, a))));
    let wrapped: Vec<usize> = (0..CH).filter(|&c| valid[c / 48][(c / 3) % 16][c % 3] && sim.kk(at, c).is_some_and(|x| x != 0)).collect();
    let clean: [[[bool; 3]; 16]; 3] = std::array::from_fn(|b| std::array::from_fn(|s| std::array::from_fn(|a| valid[b][s][a] && !wrapped.contains(&idx(b, s, a)))));
    let cth = ConditioningThresholds::default();
    let all = fit_masked(p, &replay_axis_observations(p, &sim.raw[at], &valid), p.initial_pose, true, DEC01_NOISE_MT, &cth);
    let cl = fit_masked(p, &replay_axis_observations(p, &sim.raw[at], &clean), p.initial_pose, true, DEC01_NOISE_MT, &cth);
    let res_of = |pose: [f64; 6]| -> Vec<f64> {
        let obs = replay_axis_observations(p, &sim.raw[at], &valid);
        let pred = predicted_raw_mt(p, &obs, pose);
        wrapped.iter().filter_map(|&c| obs.iter().zip(&pred).find(|(o, _)| o.board == c / 48 && o.sensor == (c / 3) % 16)
            .map(|(o, q)| (o.measured_raw_mt[c % 3] - q[c % 3]).abs())).collect()
    };
    json!({
        "frame": at, "valid_axes": valid.iter().flatten().flatten().filter(|x| **x).count(),
        "accepted_while_truly_wrapped": wrapped.len(),
        "fit_including_them": {"status": format!("{:?}", all.status), "rmse_mt": all.result.as_ref().map(|r| r.rmse_mt),
            "their_abs_residual_mt_min_median": all.result.as_ref().map(|r| { let v = res_of(r.pose); [quant(v.clone(), 0.0), quant(v, 0.5)] })},
        "fit_without_them_oracle": {"status": format!("{:?}", cl.status),
            "their_abs_residual_mt_min_median": cl.result.as_ref().map(|r| { let v = res_of(r.pose); [quant(v.clone(), 0.0), quant(v, 0.5)] })},
        "note": "unresolved: the mask cannot see a wrap that happened before the baseline; every policy accepts these channels",
    })
}
