//! HE-MASK-01 research evaluation: gap policies under synthetic fault injection.
//!
//! `app.exe mask-replay ... --phase gap [--range-scale 0.6]`
//!
//! Real December 1 streams are unwrapped with the adopted branch, then
//! re-wrapped on a simulated smaller rail (`range-scale` × the inferred rail),
//! so that real motion produces real-looking wraps with an exactly known true
//! branch. Whole-stream gaps are then injected centred on wrap crossings, so
//! the crossing is unseen. Three policies are compared:
//!
//! - `strict`: a gap longer than the continuity limit makes the branch unknown
//!   until full requalification (committed behaviour).
//! - `bridge`: the gap is ignored and step tests run across it.
//! - `evidence`: a gap-unknown channel returns on branch 0 only when its raw
//!   reading agrees with the pose predicted by the rigid model (from trusted
//!   axes when they pass the pose gate, otherwise a trimmed joint fit that must
//!   pass the gate) within half a rail, then completes the recovery streak.
//!
//! Research only. The live application keeps the strict rule.

use serde_json::{json, Value};
use std::path::Path;

use crate::channel_mask::{AxisRange, BoardRange, ChannelMask, MaskThresholds, RangeProvenance};
use crate::mask_replay::{idx, load, match_frames, read_bytes, Matched, CH, RECORDINGS};
use crate::rigid_fit::{fit_masked, predicted_raw_mt, replay_axis_observations, ConditioningThresholds, RigidProfile, DEC01_NOISE_MT};

const DURATIONS_S: [f64; 5] = [0.0, 0.3, 1.0, 8.0, 20.0];
const POLICIES: [&str; 3] = ["strict", "bridge", "evidence"];
const ATTEMPT_EVERY: usize = 5;
const SETTLE_S: f64 = 15.0;
const SPACING_S: f64 = 20.0;

struct Sim {
    m: Matched,
    raw: Vec<[[[f64; 3]; 16]; 3]>,
    k: Vec<i8>,          // true branch on the simulated rail
    certain: Vec<bool>,  // truth known (adopted valid or adopted-unwrapped)
    half: [f64; 3],
}

pub fn run(private: &Path, inputs: &Path, scale: f64) -> Result<Value, String> {
    let results: Vec<Result<(String, Value), String>> = std::thread::scope(|scope| {
        RECORDINGS.iter().map(|(name, rel)| scope.spawn(move || one(private, inputs, name, rel, scale).map(|v| (name.to_string(), v))))
            .collect::<Vec<_>>().into_iter().map(|h| h.join().unwrap_or_else(|_| Err("gap thread panicked".into()))).collect()
    });
    let mut out = serde_json::Map::new();
    out.insert("range_scale".into(), json!(scale));
    out.insert("durations_s".into(), json!(DURATIONS_S));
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
    // Wrap crossings with known truth on both sides.
    let crossings: Vec<usize> = (1..n).filter(|&i| (0..CH).any(|c| {
        sim.certain[i * CH + c] && sim.certain[(i - 1) * CH + c] && sim.k[i * CH + c] != sim.k[(i - 1) * CH + c]
    })).collect();
    let mut by_duration = serde_json::Map::new();
    for d in DURATIONS_S {
        let gaps = place_gaps(&sim, &crossings, d);
        let hidden: usize = gaps.iter().map(|g| hidden_wraps(&sim, g)).sum();
        let rows: Vec<Value> = std::thread::scope(|scope| {
            POLICIES.iter().map(|pol| { let (s, g, p) = (&sim, &gaps, &p); scope.spawn(move || simulate(s, g, p, pol)) })
                .collect::<Vec<_>>().into_iter().map(|h| h.join().unwrap()).collect()
        });
        let mut pol = serde_json::Map::new();
        for (name, r) in POLICIES.iter().zip(rows) { pol.insert(name.to_string(), r); }
        by_duration.insert(format!("{d}"), json!({"gaps": gaps.len(), "channels_wrapped_unseen_across_gaps": hidden, "policies": pol}));
    }
    Ok(json!({"frames": n, "simulated_half_range_mt": sim.half, "wrap_crossing_frames": crossings.len(),
        "true_wrapped_certain_samples": (0..n * CH).filter(|&j| sim.certain[j] && sim.k[j] != 0).count(),
        "by_gap_duration_s": by_duration}))
}

/// Whole-stream gaps [start, end) in frame indices, each centred on a crossing.
fn place_gaps(sim: &Sim, crossings: &[usize], d: f64) -> Vec<(usize, usize)> {
    if d <= 0.0 { return vec![]; }
    let t = |i: usize| sim.m.t_s(i);
    let n = sim.m.frame_id.len();
    let mut out = Vec::new();
    let mut next = SETTLE_S;
    for &c in crossings {
        let tc = t(c);
        if tc - d / 2.0 < next { continue; }
        let start = (0..=c).rev().take_while(|&i| t(i) >= tc - d / 2.0).last().unwrap_or(c);
        let end = (c..n).take_while(|&i| t(i) <= tc + d / 2.0).last().unwrap_or(c) + 1;
        if end >= n { break; }
        out.push((start, end));
        next = tc + d / 2.0 + SPACING_S;
    }
    out
}

fn hidden_wraps(sim: &Sim, g: &(usize, usize)) -> usize {
    if g.0 == 0 { return 0; }
    let (a, b) = (g.0 - 1, g.1);
    (0..CH).filter(|&c| sim.certain[a * CH + c] && sim.certain[b * CH + c] && sim.k[a * CH + c] != sim.k[b * CH + c]).count()
}

fn quant(mut v: Vec<f64>, q: f64) -> f64 {
    if v.is_empty() { return f64::NAN; }
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * q).round() as usize]
}

fn simulate(sim: &Sim, gaps: &[(usize, usize)], p: &RigidProfile, policy: &str) -> Value {
    let n = sim.m.frame_id.len();
    let mut th = MaskThresholds::default();
    if policy == "bridge" { th.max_continuity_us = u64::MAX; }
    let range = BoardRange {
        axes: sim.half.map(AxisRange::from_half_range),
        provenance: RangeProvenance::InferredRecorded { gain: 0, resolution: 0, hall_conf: 0, basis: "synthetic reduced rail".into() },
    };
    let reentry = th.reentry_fraction;
    let mut mask = ChannelMask::new(th, [Some(range.clone()), Some(range.clone()), Some(range)]);
    let cth = ConditioningThresholds::default();
    let in_gap = |i: usize| gaps.iter().any(|g| i >= g.0 && i < g.1);
    let (mut false_valid, mut false_valid_after_gap, mut avail, mut frames) = (0u64, 0u64, 0u64, 0u64);
    let (mut requal, mut requal_wrong, mut attempts, mut attempts_ok) = (0u64, 0u64, 0u64, 0u64);
    let (mut ok_res, mut bad_res) = (Vec::<f64>::new(), Vec::<f64>::new());
    let mut requal_latency = Vec::new();
    let mut last_pose: Option<[f64; 6]> = None;
    let mut last_gap_end: Option<usize> = None;
    let mut false_channels = std::collections::BTreeSet::new();
    for i in 0..n {
        if in_gap(i) { continue; }
        if gaps.iter().any(|g| g.1 == i) { last_gap_end = Some(i); }
        frames += 1;
        for b in 0..3 {
            mask.begin_frame(b, sim.m.frame_id[i], sim.m.base_us[i][b]);
            for s in 0..16 {
                let present = sim.m.present[i][b] & (1 << s) != 0;
                for a in 0..3 { mask.observe(b, s, a, sim.m.time_us[i][b][s], present.then_some(sim.raw[i][b][s][a])); }
            }
        }
        // Evidence requalification attempt.
        let pending: Vec<(usize, usize, usize)> = (0..3).flat_map(|b| (0..16).flat_map(move |s| (0..3).map(move |a| (b, s, a))))
            .filter(|&(b, s, a)| mask.gap_pending(b, s, a)).collect();
        if policy == "evidence" && !pending.is_empty() && i % ATTEMPT_EVERY == 0 {
            attempts += 1;
            let cand: Vec<(usize, usize, usize)> = pending.into_iter()
                .filter(|&(b, s, a)| sim.raw[i][b][s][a].abs() < reentry * sim.half[a]).collect();
            let valid: [[[bool; 3]; 16]; 3] = std::array::from_fn(|b| std::array::from_fn(|s| std::array::from_fn(|a| mask.is_valid(b, s, a))));
            let seed = last_pose.unwrap_or(p.initial_pose);
            let trusted = replay_axis_observations(p, &sim.raw[i], &valid);
            let o = fit_masked(p, &trusted, seed, last_pose.is_none(), DEC01_NOISE_MT, &cth);
            let mut set = valid;
            let mut pose = None;
            if o.status.is_ok() {
                pose = o.result.map(|r| r.pose);
                for &(b, s, a) in &cand { set[b][s][a] = true; }
            } else {
                for &(b, s, a) in &cand { set[b][s][a] = true; }
                for _ in 0..40 {
                    let obs = replay_axis_observations(p, &sim.raw[i], &set);
                    let f = fit_masked(p, &obs, seed, true, DEC01_NOISE_MT, &cth);
                    let Some(r) = f.result else { break };
                    let res = residuals(p, &obs, r.pose);
                    let worst = cand.iter().filter(|&&(b, s, a)| set[b][s][a])
                        .map(|&(b, s, a)| ((b, s, a), res(b, s, a).abs() / (0.5 * sim.half[a])))
                        .max_by(|x, y| x.1.total_cmp(&y.1));
                    match worst {
                        Some(((b, s, a), w)) if w >= 1.0 => { set[b][s][a] = false; }
                        _ => { if f.status.is_ok() { pose = Some(r.pose); } break; }
                    }
                }
            }
            if let Some(pose) = pose {
                attempts_ok += 1;
                last_pose = Some(pose);
                let cset: [[[bool; 3]; 16]; 3] = std::array::from_fn(|b| std::array::from_fn(|s| std::array::from_fn(|a| cand.contains(&(b, s, a)))));
                let obs = replay_axis_observations(p, &sim.raw[i], &cset);
                let res = residuals(p, &obs, pose);
                for &(b, s, a) in &cand {
                    let r = res(b, s, a).abs();
                    let c = idx(b, s, a);
                    let truth_bad = sim.certain[i * CH + c] && sim.k[i * CH + c] != 0;
                    if sim.certain[i * CH + c] { if truth_bad { bad_res.push(r) } else { ok_res.push(r) } }
                    if r < 0.5 * sim.half[a] {
                        mask.requalify_gap_channel(b, s, a, sim.m.time_us[i][b][s], format!("evidence residual {r:.4} mT"));
                        requal += 1;
                        if truth_bad { requal_wrong += 1; }
                        if let Some(g) = last_gap_end { requal_latency.push(sim.m.t_s(i) - sim.m.t_s(g)); }
                    }
                }
            }
        }
        // Score.
        let mut per_board = [0usize; 3];
        for b in 0..3 { for s in 0..16 { for a in 0..3 {
            if !mask.is_valid(b, s, a) { continue; }
            per_board[b] += 1;
            let c = idx(b, s, a);
            if sim.certain[i * CH + c] && sim.k[i * CH + c] != 0 {
                false_valid += 1;
                false_channels.insert(c);
                if last_gap_end.is_some() { false_valid_after_gap += 1; }
            }
        }}}
        if per_board.iter().all(|x| *x >= 12) { avail += 1; }
    }
    json!({
        "wrong_branch_samples_valid": false_valid, "of_which_after_a_gap": false_valid_after_gap,
        "distinct_channels_with_wrong_branch_valid": false_channels.len(),
        "three_board_availability": avail as f64 / frames.max(1) as f64, "frames_outside_gaps": frames,
        "requalified": requal, "requalified_on_wrong_branch": requal_wrong,
        "attempts": attempts, "attempts_with_gated_pose": attempts_ok,
        "residual_true_branch0_mt": {"n": ok_res.len(), "p99": quant(ok_res.clone(), 0.99), "max": quant(ok_res, 1.0)},
        "residual_true_wrapped_mt": {"n": bad_res.len(), "min": quant(bad_res.clone(), 0.0), "p01": quant(bad_res, 0.01)},
        "requalification_latency_s": {"n": requal_latency.len(), "median": quant(requal_latency.clone(), 0.5), "p95": quant(requal_latency, 0.95)},
    })
}

/// Raw-axis residual lookup (measured − modeled) for the given observations.
fn residuals<'a>(p: &RigidProfile, obs: &'a [crate::rigid_fit::AxisObservation], pose: [f64; 6]) -> impl Fn(usize, usize, usize) -> f64 + 'a {
    let pred = predicted_raw_mt(p, obs, pose);
    move |b, s, a| obs.iter().zip(&pred).find(|(o, _)| o.board == b && o.sensor == s)
        .map(|(o, q)| o.measured_raw_mt[a] - q[a]).unwrap_or(f64::NAN)
}
