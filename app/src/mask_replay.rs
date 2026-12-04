//! Offline acceptance replay for dynamic channel masking (research path).
//!
//! `app.exe mask-replay --private <hall data/private> --inputs <exporter output>
//!   --session <hall results/he_rot_20261201_corrected/session> --out <private folder>
//!   [--phase evidence|freeze|replay|all] [--stride N]`
//!
//! Reads the original MLXBF002 recordings read-only and the frozen inputs
//! written by `python_cbct/validation/export_dec01_replay_inputs.py`. Writes
//! only to `--out`. HDMM and CT reference scoring are NOT performed here: the
//! pose tables are written so that scoring can follow once non-inferiority
//! margins are frozen.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use data_transfer::rpc::BoardFrame;
use serde_json::{json, Value};

use crate::channel_mask::{BoardRange, ChannelMask, Exclusion, MaskThresholds, UnknownCause, AXIS_NAMES};
use crate::offline_replay::OfflineRecording;
use crate::rigid_fit::{
    default_replay_job, fit_masked, pose_conditioning, replay_axis_observations, AxisObservation,
    ConditioningThresholds, RigidProfile, DEC01_NOISE_MT,
};

pub(crate) const RECORDINGS: [(&str, &str); 3] = [
    ("data1", "gk_20261201_unanalyzed/gk_data_12012026.bin"),
    ("data2", "gk_20261201_unanalyzed/gk_data2_12012026.bin"),
    ("data3", "gk_20261201/gk_data3_12012026.bin"),
];
const BACKGROUND: &str = "gk_20261201/gk_data_background_12012026.bin";
pub(crate) const CH: usize = 144;
const RAD_TO_DEG: f64 = 180.0 / std::f64::consts::PI;

struct Args { private: PathBuf, inputs: PathBuf, session: PathBuf, out: PathBuf, phase: String, stride: usize, range_scale: f64, gap_policy: String, explicit_requal_after_s: Option<f64> }

fn parse(args: &[String]) -> Result<Args, String> {
    let mut map = HashMap::new();
    let mut it = args.iter();
    while let Some(k) = it.next() {
        let v = it.next().ok_or(format!("missing value for {k}"))?;
        map.insert(k.trim_start_matches("--").to_string(), v.clone());
    }
    let get = |k: &str| map.get(k).cloned().ok_or(format!("--{k} is required"));
    Ok(Args {
        private: get("private")?.into(), inputs: get("inputs")?.into(), session: get("session")?.into(),
        out: get("out")?.into(), phase: map.get("phase").cloned().unwrap_or("all".into()),
        stride: map.get("stride").map(|s| s.parse().unwrap_or(1)).unwrap_or(1).max(1),
        gap_policy: map.get("gap-policy").cloned().unwrap_or("strict".into()),
        explicit_requal_after_s: map.get("explicit-requal-after-s").and_then(|s| s.parse().ok()),
        range_scale: map.get("range-scale").and_then(|s| s.parse().ok()).unwrap_or(0.6),
    })
}

pub fn run_cli(args: &[String]) -> Result<(), String> {
    let a = parse(args)?;
    std::fs::create_dir_all(&a.out).map_err(|e| e.to_string())?;
    let mut summary = json!({
        "tool": "mask-replay", "build": option_env!("HE_BUILD_REVISION").unwrap_or("unstamped"),
        "mask_thresholds": MaskThresholds::default(), "conditioning_thresholds": ConditioningThresholds::default(),
        "noise_mt": DEC01_NOISE_MT, "rotation_scale_mm": crate::rigid_fit::ROTATION_SCALE_MM,
        "stride": a.stride, "gap_policy": a.gap_policy, "explicit_requal_after_s": a.explicit_requal_after_s, "reference_scoring": "not performed; awaiting frozen non-inferiority margins",
    });
    if matches!(a.phase.as_str(), "evidence" | "all") { summary["evidence"] = evidence(&a)?; }
    if matches!(a.phase.as_str(), "freeze" | "all") { summary["conditioning_freeze"] = freeze(&a)?; }
    if matches!(a.phase.as_str(), "replay" | "all") {
        let results: Vec<Result<(String, Value), String>> = std::thread::scope(|scope| {
            let handles: Vec<_> = RECORDINGS.iter().map(|(name, rel)| {
                let a = &a;
                scope.spawn(move || replay(a, name, rel).map(|v| (name.to_string(), v)))
            }).collect();
            handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("replay thread panicked".into()))).collect()
        });
        let mut replays = serde_json::Map::new();
        for r in results { let (k, v) = r?; replays.insert(k, v); }
        summary["replay"] = Value::Object(replays);
    }
    if a.phase == "gap" { summary["gap_policy_fault_injection"] = crate::mask_gap_eval::run(&a.private, &a.inputs, a.range_scale)?; }
    let path = a.out.join(format!("summary_{}.json", a.phase));
    std::fs::write(&path, serde_json::to_string_pretty(&summary).unwrap()).map_err(|e| e.to_string())?;
    println!("wrote {}", path.display());
    Ok(())
}

// ----------------------------------------------------------------- matching

pub(crate) struct Matched {
    pub(crate) frame_id: Vec<u32>,
    pub(crate) base_us: Vec<[u64; 3]>,
    pub(crate) time_us: Vec<[[u64; 16]; 3]>,
    pub(crate) present: Vec<[u16; 3]>,
    pub(crate) field: Vec<[[[f64; 3]; 16]; 3]>,
    pub(crate) t0_us: u64,
}

impl Matched {
    pub(crate) fn t_s(&self, i: usize) -> f64 { (self.base_us[i][1] - self.t0_us) as f64 * 1e-6 }
}

/// Pair the three boards on the firmware frame id, first occurrence, as the
/// adopted `match_streams` does. Nothing is interpolated.
pub(crate) fn match_frames(rec: &OfflineRecording) -> Matched {
    let mut first: [BTreeMap<u32, &BoardFrame>; 3] = Default::default();
    let mut t0 = u64::MAX;
    for f in rec.board_frames() {
        t0 = t0.min(f.base_time_us);
        if (f.board_id as usize) < 3 { first[f.board_id as usize].entry(f.frame_id).or_insert(f); }
    }
    let ids: Vec<u32> = first[0].keys().copied()
        .filter(|id| first[1].contains_key(id) && first[2].contains_key(id)).collect();
    let mut m = Matched { frame_id: Vec::new(), base_us: Vec::new(), time_us: Vec::new(), present: Vec::new(), field: Vec::new(), t0_us: t0 };
    for id in ids {
        let frames = [first[0][&id], first[1][&id], first[2][&id]];
        m.frame_id.push(id);
        m.base_us.push(frames.map(|f| f.base_time_us));
        m.present.push(frames.map(|f| f.sensor_mask));
        m.time_us.push(frames.map(|f| std::array::from_fn(|s| f.base_time_us + u64::from(f.samples[s].time_offset_us))));
        m.field.push(frames.map(|f| std::array::from_fn(|s| {
            let x = &f.samples[s];
            [x.bx_ut as f64 / 1000.0, x.by_ut as f64 / 1000.0, x.bz_ut as f64 / 1000.0]
        })));
    }
    m
}

pub(crate) fn idx(b: usize, s: usize, a: usize) -> usize { (b * 16 + s) * 3 + a }

pub(crate) fn load(private: &Path, rel: &str) -> Result<std::sync::Arc<OfflineRecording>, String> {
    OfflineRecording::load(&private.join(rel))
}

fn dec01_range() -> BoardRange { BoardRange::inferred_dec01() }

fn quantile(v: &mut [f64], q: f64) -> f64 {
    if v.is_empty() { return f64::NAN; }
    v.sort_by(f64::total_cmp);
    v[((v.len() - 1) as f64 * q).round() as usize]
}

fn median(v: &[f64]) -> f64 { let mut v = v.to_vec(); quantile(&mut v, 0.5) }

// ----------------------------------------------------------------- evidence

/// Raw-only evidence used to freeze the mask constants (no HDMM, CT or pose).
fn evidence(a: &Args) -> Result<Value, String> {
    let range = dec01_range();
    let th = MaskThresholds::default();
    let bg = match_frames(&*load(&a.private, BACKGROUND)?);
    let n = bg.field.len();
    let mut diff_sd: [Vec<f64>; 3] = Default::default();
    let mut raw_sd: [Vec<f64>; 3] = Default::default();
    for b in 0..3 { for s in 0..16 { for ax in 0..3 {
        let x: Vec<f64> = (0..n).map(|i| bg.field[i][b][s][ax]).collect();
        let mean = x.iter().sum::<f64>() / n as f64;
        raw_sd[ax].push((x.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1) as f64).sqrt());
        let d: Vec<f64> = x.windows(2).map(|w| w[1] - w[0]).collect();
        let dm = d.iter().sum::<f64>() / d.len() as f64;
        diff_sd[ax].push((d.iter().map(|v| (v - dm).powi(2)).sum::<f64>() / (d.len() - 1) as f64).sqrt() / 2f64.sqrt());
    }}}
    let noise = json!({
        "background_frames": n,
        "white_noise_sd_from_first_differences_mt": {"median": (0..3).map(|a| median(&diff_sd[a])).collect::<Vec<_>>(),
            "max": (0..3).map(|a| diff_sd[a].iter().cloned().fold(0.0, f64::max)).collect::<Vec<_>>()},
        "raw_sd_mt_median": (0..3).map(|a| median(&raw_sd[a])).collect::<Vec<_>>(),
        "lsb_mt": range.axes.map(|r| r.lsb_mt),
    });
    let mut per_rec = serde_json::Map::new();
    let streaks = [1u32, 2, 3, 5, 8, 10, 15, 20, 30];
    for (name, rel) in RECORDINGS.iter().copied().chain([("background", BACKGROUND)]) {
        let m = if name == "background" { bg_clone(&bg) } else { match_frames(&*load(&a.private, rel)?) };
        let n = m.field.len();
        let mut max_nonperiod = [0.0f64; 3];
        let mut period_steps = [0u64; 3];
        let mut unexplained = [0u64; 3];
        let mut beyond_period = [0u64; 3];
        let mut legacy_nonperiod = 0u64;
        let mut pairs = 0u64;
        let mut gaps = Vec::new();
        let mut bins = [0u64; 6]; // |d|/P in [0,.05,.1,.2,.3,.6,1+]
        for i in 1..n {
            let dt = m.base_us[i][1].saturating_sub(m.base_us[i - 1][1]);
            if dt > th.max_continuity_us { gaps.push(json!({"t_s": m.t_s(i - 1), "dt_s": dt as f64 * 1e-6})); continue; }
            for b in 0..3 { for s in 0..16 { for ax in 0..3 {
                let p = range.axes[ax].period_mt();
                let d = (m.field[i][b][s][ax] - m.field[i - 1][b][s][ax]).abs();
                pairs += 1;
                let r = d / p;
                bins[if r < 0.05 { 0 } else if r < 0.1 { 1 } else if r < 0.2 { 2 } else if r < 0.3 { 3 } else if r < 0.6 { 4 } else { 5 }] += 1;
                if r >= th.wrap_step_fraction {
                    period_steps[ax] += 1;
                    if d > p + th.period_tolerance_lsb * range.axes[ax].lsb_mt { beyond_period[ax] += 1; }
                } else {
                    max_nonperiod[ax] = max_nonperiod[ax].max(d);
                    if r >= th.unexplained_step_fraction { unexplained[ax] += 1; }
                    if d > th.legacy_step_mt { legacy_nonperiod += 1; }
                }
            }}}
        }
        // Recovery streak evidence on raw values: after a guard excursion,
        // how often does a channel readmitted after N clean samples below the
        // re-entry level reach the guard again within 10 samples?
        let mut relapse = Vec::new();
        for &k in &streaks {
            let (mut episodes, mut relapses, mut delayed) = (0u64, 0u64, 0u64);
            for b in 0..3 { for s in 0..16 { for ax in 0..3 {
                let half = range.axes[ax].half_range_mt;
                let (guard, reentry) = (th.guard_fraction * half, th.reentry_fraction * half);
                let mut recovering = false;
                let mut streak = 0u32;
                let mut readmit: Option<usize> = None;
                for i in 0..n {
                    let v = m.field[i][b][s][ax].abs();
                    if let Some(r) = readmit {
                        if v >= guard && i - r <= 10 { relapses += 1; readmit = None; }
                        else if i - r > 10 { readmit = None; }
                    }
                    if v >= guard { if !recovering { episodes += 1; } recovering = true; streak = 0; continue; }
                    if recovering {
                        streak = if v < reentry { streak + 1 } else { 0 };
                        delayed += 1;
                        if streak >= k { recovering = false; readmit = Some(i); }
                    }
                }
            }}}
            relapse.push(json!({"streak": k, "episodes": episodes, "relapses_within_10_samples": relapses,
                "relapse_fraction": if episodes > 0 { relapses as f64 / episodes as f64 } else { 0.0 },
                "samples_held_back": delayed}));
        }
        per_rec.insert(name.into(), json!({
            "matched_frames": n, "adjacent_channel_pairs": pairs, "gaps_over_continuity": gaps,
            "period_sized_steps_xyz": period_steps, "steps_beyond_one_period_xyz": beyond_period,
            "max_non_period_step_mt_xyz": max_nonperiod, "non_period_steps_above_unexplained_xyz": unexplained,
            "non_period_steps_above_8mT": legacy_nonperiod,
            "step_fraction_of_period_histogram": {"<0.05": bins[0], "0.05-0.1": bins[1], "0.1-0.2": bins[2], "0.2-0.3": bins[3], "0.3-0.6": bins[4], ">=0.6": bins[5]},
            "recovery_streak_relapse": relapse,
        }));
    }
    // Clean recording: the dynamic mask must accept every background sample
    // after the startup interval (the adopted mask accepts all of them).
    let mut mask = ChannelMask::new(th.clone(), [Some(range.clone()), Some(range.clone()), Some(range.clone())]);
    let (mut after_startup, mut rejected_after_startup) = (0u64, 0u64);
    for i in 0..n {
        for b in 0..3 {
            mask.begin_frame(b, bg.frame_id[i], bg.base_us[i][b]);
            for s in 0..16 { for ax in 0..3 {
                let present = bg.present[i][b] & (1 << s) != 0;
                let ok = mask.observe(b, s, ax, bg.time_us[i][b][s], present.then_some(bg.field[i][b][s][ax]));
                if i >= th.startup_frames as usize { after_startup += 1; rejected_after_startup += (!ok) as u64; }
            }}
        }
    }
    let clean = json!({"recording": "background", "samples_after_startup": after_startup,
        "rejected_after_startup": rejected_after_startup, "events": mask.counters});
    Ok(json!({"noise": noise, "recordings": per_rec, "clean_background_mask_parity": clean,
        "period_mt": range.axes.map(|r| r.period_mt()), "unexplained_mt": range.axes.map(|r| r.period_mt() * th.unexplained_step_fraction)}))
}

fn bg_clone(m: &Matched) -> Matched {
    Matched { frame_id: m.frame_id.clone(), base_us: m.base_us.clone(), time_us: m.time_us.clone(),
        present: m.present.clone(), field: m.field.clone(), t0_us: m.t0_us }
}

// ----------------------------------------------------------------- freeze

fn profile(a: &Args, name: &str) -> Result<RigidProfile, String> {
    let text = std::fs::read_to_string(a.inputs.join(format!("{name}.profile.json"))).map_err(|e| e.to_string())?;
    RigidProfile::from_json(&text)
}

fn synthetic(profile: &RigidProfile, keep: impl Fn(usize, usize, usize) -> bool) -> Vec<AxisObservation> {
    let raw = [[[0.0; 3]; 16]; 3];
    let valid: [[[bool; 3]; 16]; 3] = std::array::from_fn(|b| std::array::from_fn(|s| std::array::from_fn(|ax| keep(b, s, ax))));
    replay_axis_observations(profile, &raw, &valid)
}

/// Conditioning of the intact geometry and of synthetic degeneracies, at the
/// PRE pose. Uses geometry only; no recorded field, HDMM or CT pose.
fn freeze(a: &Args) -> Result<Value, String> {
    let th = ConditioningThresholds::default();
    let mut out = serde_json::Map::new();
    for (name, _) in RECORDINGS {
        let p = profile(a, name)?;
        let mut cases: Vec<(String, Vec<AxisObservation>)> = vec![
            ("intact_all_144_axes".into(), synthetic(&p, |_, _, _| true)),
            ("superior_board_removed".into(), synthetic(&p, |b, _, _| b != 0)),
            ("left_board_removed".into(), synthetic(&p, |b, _, _| b != 1)),
            ("right_board_removed".into(), synthetic(&p, |b, _, _| b != 2)),
            ("superior_board_only".into(), synthetic(&p, |b, _, _| b == 0)),
            ("left_board_only".into(), synthetic(&p, |b, _, _| b == 1)),
            ("right_board_only".into(), synthetic(&p, |b, _, _| b == 2)),
            ("z_axes_only".into(), synthetic(&p, |_, _, ax| ax == 2)),
            ("x_axes_only".into(), synthetic(&p, |_, _, ax| ax == 0)),
            ("one_sensor_per_board".into(), synthetic(&p, |_, s, _| s == 5)),
            ("one_row_per_board".into(), synthetic(&p, |_, s, _| s % 4 == 0)),
            ("one_column_per_board".into(), synthetic(&p, |_, s, _| s < 4)),
            ("two_sensors_per_board".into(), synthetic(&p, |_, s, _| s == 5 || s == 10)),
            ("left_and_right_z_only".into(), synthetic(&p, |b, _, ax| b != 0 && ax == 2)),
            ("adopted_like_two_left_z_removed".into(), synthetic(&p, |b, s, ax| !(b == 1 && (s == 13 || s == 14) && ax == 2))),
        ];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for draw in 0..20 {
            let keep: Vec<bool> = (0..CH).map(|_| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed % 2 == 0 }).collect();
            cases.push((format!("random_half_axes_{draw}"), synthetic(&p, |b, s, ax| keep[idx(b, s, ax)])));
        }
        let mut rows = serde_json::Map::new();
        for (label, obs) in cases {
            let c = pose_conditioning(&p, &obs, [0.0; 6], DEC01_NOISE_MT, &th);
            rows.insert(label, match c {
                Some(c) => json!({"singular_values": c.singular_values, "condition": c.condition, "rank": c.rank,
                    "axes_per_board": c.axes_per_board, "active_boards": c.active_boards,
                    "gate": crate::rigid_fit::pose_gate(&c, &th, 0.0, 1.0, true).err().unwrap_or("pass".into())}),
                None => json!("nonfinite"),
            });
        }
        out.insert(name.into(), Value::Object(rows));
    }
    Ok(Value::Object(out))
}

// ----------------------------------------------------------------- replay

fn code(e: Option<Exclusion>) -> u8 {
    match e {
        None => 0,
        Some(Exclusion::Missing) => 1,
        Some(Exclusion::NonFinite) => 2,
        Some(Exclusion::Startup) => 3,
        Some(Exclusion::NearRail) => 4,
        Some(Exclusion::WrappedBranch) => 5,
        Some(Exclusion::Recovering) => 6,
        Some(Exclusion::UnknownBranch(c)) => 10 + c as u8,
    }
}

const CAUSES: [UnknownCause; 10] = [
    UnknownCause::StartupNearRail, UnknownCause::StartupDiscontinuity, UnknownCause::StartupMissing,
    UnknownCause::Gap, UnknownCause::UnexplainedStep, UnknownCause::ImpossibleStep, UnknownCause::LegacyStep,
    UnknownCause::ConfigChange, UnknownCause::ControllerReset, UnknownCause::UnverifiedRange,
];

fn code_name(c: u8) -> String {
    match c {
        0 => "valid".into(), 1 => "missing".into(), 2 => "nonfinite".into(), 3 => "startup".into(),
        4 => "near_rail".into(), 5 => "wrapped_branch".into(), 6 => "recovering".into(),
        c => format!("unknown_branch:{:?}", CAUSES.get((c - 10) as usize).copied().unwrap_or(UnknownCause::UnverifiedRange)),
    }
}

pub(crate) fn read_bytes(path: &Path) -> Result<Vec<u8>, String> { std::fs::read(path).map_err(|e| format!("{}: {e}", path.display())) }

#[derive(Default, Clone, Copy)]
struct PoseRow { valid: bool, pose: [f64; 6], rmse: f64, attempted: bool }

fn replay(a: &Args, name: &str, rel: &str) -> Result<Value, String> {
    let rec = load(&a.private, rel)?;
    let m = match_frames(&rec);
    let n = m.frame_id.len();
    // Frozen adopted inputs.
    let ids: Vec<u32> = read_bytes(&a.inputs.join(format!("{name}.frame_ids.u32")))?
        .chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    if ids != m.frame_id { return Err(format!("{name}: matched frame ids differ from the adopted export")); }
    let adopted_valid = read_bytes(&a.inputs.join(format!("{name}.adopted_valid.u8")))?;
    let adopted_branch: Vec<i8> = read_bytes(&a.inputs.join(format!("{name}.adopted_branch.i8")))?.into_iter().map(|b| b as i8).collect();
    if adopted_valid.len() != n * CH || adopted_branch.len() != n * CH { return Err(format!("{name}: adopted mask shape")); }
    let av = |i: usize, c: usize| adopted_valid[i * CH + c] != 0;

    // Adopted category counts, checked against the frozen exclusion table.
    let range = dec01_range();
    let th = MaskThresholds::default();
    let above = |i: usize, b: usize, s: usize, ax: usize| m.field[i][b][s][ax].abs() >= th.guard_fraction * range.axes[ax].half_range_mt;
    let mut started_above = [false; CH];
    for b in 0..3 { for s in 0..16 { for ax in 0..3 {
        started_above[idx(b, s, ax)] = (0..50.min(n)).any(|i| above(i, b, s, ax));
    }}}
    let mut cats = BTreeMap::<&str, u64>::new();
    for i in 0..n { for b in 0..3 { for s in 0..16 { for ax in 0..3 {
        let c = idx(b, s, ax);
        let wrapped = adopted_branch[i * CH + c] != 0;
        let key = if started_above[c] { "excluded_whole_recording_initially_above_guard" }
            else if wrapped && !above(i, b, s, ax) { "wrapped_branch_inside_guard" }
            else if wrapped { "wrapped_branch_above_guard" }
            else if above(i, b, s, ax) { "near_range_only" } else { "valid" };
        *cats.entry(key).or_default() += 1;
    }}}}
    let frozen = std::fs::read_to_string(a.session.join("qc/exclusion_categories.csv")).map_err(|e| e.to_string())?;
    let mut category_check = serde_json::Map::new();
    let mut categories_match = true;
    for line in frozen.lines().skip(1) {
        let f: Vec<&str> = line.split(',').collect();
        if f[0] != name { continue; }
        let frozen_n: u64 = f[2].parse().unwrap_or(u64::MAX);
        let ours = cats.get(f[1]).copied().unwrap_or(0);
        categories_match &= frozen_n == ours;
        category_check.insert(f[1].into(), json!({"frozen": frozen_n, "replay": ours}));
    }
    let adopted_valid_count = adopted_valid.iter().filter(|v| **v != 0).count() as u64;
    categories_match &= cats.get("valid").copied() == Some(adopted_valid_count);

    // Dynamic mask over the matched frames.
    let mut mask = ChannelMask::new(th.clone(), [Some(range.clone()), Some(range.clone()), Some(range.clone())]);
    let mut dyn_code = vec![0u8; n * CH];
    let mut dyn_branch_ok = true;
    let p0 = profile(a, name)?;
    let evidence = a.gap_policy == "evidence";
    if !matches!(a.gap_policy.as_str(), "strict" | "evidence") { return Err("--gap-policy must be strict or evidence (bridging is not offered)".into()); }
    let bg0 = |id: usize, s: usize| p0.boards.iter().find(|b| b.raw_board_id as usize == id)
        .and_then(|b| b.background_raw_mt.as_ref().map(|x| x[s])).unwrap_or([0.0; 3]);
    let cth0 = ConditioningThresholds::default();
    let (mut mask_ns, mut attempt_ms, mut attempt_frames) = (Vec::with_capacity(n), Vec::new(), 0usize);
    let (mut req_accepted, mut req_rejected, mut req_on_adopted_wrapped, mut req_no_reference) = (0u64, 0u64, 0u64, 0u64);
    let mut req_seed: Option<[f64; 6]> = None;
    let mut unsupported_since: Option<f64> = None;
    let mut explicit_requal_t = Vec::<f64>::new();
    let mut post_requal_wrapped_valid = 0u64;
    let mut since_explicit: Option<usize> = None;
    for i in 0..n {
        let clock = std::time::Instant::now();
        for b in 0..3 {
            mask.begin_frame(b, m.frame_id[i], m.base_us[i][b]);
            for s in 0..16 {
                let present = m.present[i][b] & (1 << s) != 0;
                for ax in 0..3 {
                    let ok = mask.observe(b, s, ax, m.time_us[i][b][s], present.then_some(m.field[i][b][s][ax]));
                    dyn_code[i * CH + idx(b, s, ax)] = if ok { 0 } else { code(mask.exclusion(b, s, ax)).max(1) };
                    if ok && adopted_branch[i * CH + idx(b, s, ax)] != 0 { dyn_branch_ok = false; if since_explicit.is_some() { post_requal_wrapped_valid += 1; } }
                }
            }
        }
        mask_ns.push(clock.elapsed().as_nanos() as f64);
        let pending = (0..3).any(|b| (0..16).any(|s| (0..3).any(|x| mask.gap_pending(b, s, x))));
        if evidence && pending {
            let t1 = std::time::Instant::now();
            let cands = crate::gap_requal::candidates(&mask, &p0, |b, s, x| (m.present[i][b] & (1 << s) != 0).then_some(m.field[i][b][s][x]), &bg0);
            if !cands.is_empty() {
                let req = crate::gap_requal::RequalRequest { support: crate::gap_requal::support_observations(&mask, &p0, &m.field[i], &bg0),
                    candidates: cands, seed: req_seed.unwrap_or(p0.initial_pose), cold_start: req_seed.is_none() };
                let d = crate::gap_requal::evaluate(&p0, &req, DEC01_NOISE_MT, &cth0);
                if d.reference.is_some() { req_seed = d.reference; } else { req_no_reference += 1; }
                req_rejected += d.rejected.len() as u64;
                req_on_adopted_wrapped += d.accepted.iter().filter(|(b, s, x, _)| adopted_branch[i * CH + idx(*b, *s, *x)] != 0).count() as u64;
                req_accepted += crate::gap_requal::apply(&mut mask, &d, m.time_us[i][0][0]) as u64;
                attempt_ms.push(t1.elapsed().as_secs_f64() * 1e3);
                attempt_frames += 1;
            }
        }
        // Simulated operator: explicit requalification once gap-unknown channels leave a board below
        // the gate's 12 axes for the configured delay (models the Requalify button).
        if let Some(delay) = a.explicit_requal_after_s {
            let short = mask.active_axes().iter().any(|x| *x < 12);
            if pending && short {
                let since = *unsupported_since.get_or_insert(m.t_s(i));
                if m.t_s(i) - since >= delay {
                    mask.requalify_all(m.time_us[i][0][0], "simulated operator requalification (replay model)");
                    explicit_requal_t.push(m.t_s(i));
                    since_explicit = Some(i);
                    unsupported_since = None;
                }
            } else { unsupported_since = None; }
        }
    }
    let events = mask.take_events();
    let dv = |i: usize, c: usize| dyn_code[i * CH + c] == 0;

    // Confusion and full accounting of disagreements.
    let (mut both, mut neither, mut adopted_only, mut dynamic_only) = (0u64, 0u64, 0u64, 0u64);
    let mut adopted_only_by = BTreeMap::<String, u64>::new();
    let mut dynamic_only_by = BTreeMap::<String, u64>::new();
    let mut wrapped_valid = 0u64;
    for i in 0..n { for c in 0..CH {
        match (av(i, c), dv(i, c)) {
            (true, true) => both += 1,
            (false, false) => neither += 1,
            (true, false) => { adopted_only += 1; *adopted_only_by.entry(code_name(dyn_code[i * CH + c])).or_default() += 1; }
            (false, true) => {
                dynamic_only += 1;
                let b = adopted_branch[i * CH + c] != 0;
                *dynamic_only_by.entry(if b { "adopted_wrapped_branch".into() } else if started_above[c] { "adopted_started_above_guard".into() } else { "adopted_near_range".into() }).or_default() += 1;
            }
        }
        if dv(i, c) && adopted_branch[i * CH + c] != 0 { wrapped_valid += 1; }
    }}
    // Recovery latency against the adopted mask: frames from adopted
    // readmission to dynamic readmission.
    let mut latency_frames = Vec::new();
    for c in 0..CH {
        let mut pending: Option<usize> = None;
        for i in 1..n {
            if av(i, c) && !av(i - 1, c) { pending = Some(i); }
            if let Some(start) = pending {
                if dv(i, c) { latency_frames.push((i - start) as f64); pending = None; }
                else if !av(i, c) { pending = None; }
            }
        }
    }
    let frame_dt = median(&(1..n).map(|i| (m.base_us[i][1] - m.base_us[i - 1][1]) as f64 * 1e-6).collect::<Vec<_>>());
    let latency = {
        let mut l = latency_frames.clone();
        json!({"readmissions": l.len(), "median_frames": quantile(&mut l, 0.5), "p95_frames": quantile(&mut l, 0.95),
            "max_frames": quantile(&mut l, 1.0), "frame_interval_s": frame_dt})
    };
    // Documented wrap events.
    let disc = std::fs::read_to_string(a.session.join("qc/discontinuities.csv")).map_err(|e| e.to_string())?;
    let pos: HashMap<u32, usize> = m.frame_id.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    let (mut ev_total, mut ev_checked, mut ev_unmatched, mut ev_leak, mut ev_over8) = (0u64, 0u64, 0u64, 0u64, 0u64);
    for line in disc.lines().skip(1) {
        let f: Vec<&str> = line.split(',').collect();
        if f[0] != name { continue; }
        let step: f64 = f[12].parse().unwrap_or(0.0);
        let (b, s, ax): (usize, usize, usize) = (f[2].parse().unwrap(), f[3].parse().unwrap(), f[4].parse().unwrap());
        let (id, prev): (u32, u32) = (f[6].parse().unwrap(), f[7].parse().unwrap());
        ev_total += 1;
        if step.abs() > 8.0 { ev_over8 += 1; }
        match (pos.get(&id), pos.get(&prev)) {
            (Some(&i), Some(&p)) => {
                ev_checked += 1;
                if dv(i, idx(b, s, ax)) || dv(p, idx(b, s, ax)) { ev_leak += 1; }
            }
            _ => ev_unmatched += 1,
        }
    }
    // Unmodified fault path: the app's own >8 mT detector over every frame in file order.
    let mut traces = crate::sensor_trace::SensorTraceState::default();
    traces.set_presence(rec.presence());
    let mut latch = None;
    for f in rec.board_frames() {
        for s in 0..f.samples.len() {
            if let Some(field) = crate::compact_sample_to_sensor_field(f, s) { traces.update(&field); }
        }
        if latch.is_none() { latch = traces.latched_raw_step(); }
    }
    let latch_us = latch.map(|l| l.time_us).unwrap_or(u64::MAX);

    // Pose replay of three methods on the same frames.
    let p = profile(a, name)?;
    let cth = ConditioningThresholds::default();
    let frames: Vec<usize> = (0..n).step_by(a.stride).collect();
    let to_valid = |f: &dyn Fn(usize) -> bool| -> [[[bool; 3]; 16]; 3] {
        std::array::from_fn(|b| std::array::from_fn(|s| std::array::from_fn(|ax| f(idx(b, s, ax)))))
    };
    #[derive(Clone)]
    struct DynRow { ms: f64, row: PoseRow, status: String, cond: f64, smin: f64, rank: usize, axes: [usize; 3], active_boards: usize }
    let (unmod, adopted_rows, dyn_rows) = std::thread::scope(|scope| {
        let u = scope.spawn(|| {
            let mut last: Option<[f64; 6]> = None;
            frames.iter().map(|&i| {
                let latest = m.time_us[i].iter().flatten().copied().max().unwrap_or(0);
                if latest >= latch_us { return PoseRow::default(); }
                let job = default_replay_job(&p, &m.field[i], last.unwrap_or(p.initial_pose), last.is_none(), latest);
                let r = job.run().result;
                let mut row = PoseRow { attempted: true, ..Default::default() };
                if let Some(r) = r { if r.rmse_mt <= p.max_rmse_mt { row = PoseRow { valid: true, pose: r.pose, rmse: r.rmse_mt, attempted: true }; last = Some(r.pose); } else { row.rmse = r.rmse_mt; } }
                row
            }).collect::<Vec<_>>()
        });
        let ad = scope.spawn(|| {
            let mut last: Option<[f64; 6]> = None;
            frames.iter().map(|&i| {
                let obs = replay_axis_observations(&p, &m.field[i], &to_valid(&|c| av(i, c)));
                let o = fit_masked(&p, &obs, last.unwrap_or(p.initial_pose), last.is_none(), DEC01_NOISE_MT, &cth);
                let mut row = PoseRow { attempted: true, ..Default::default() };
                if let Some(r) = &o.result {
                    row.rmse = r.rmse_mt;
                    if r.rmse_mt <= p.max_rmse_mt { row.valid = true; row.pose = r.pose; last = Some(r.pose); }
                }
                (row, o.status.is_ok(), o.conditioning.map(|c| c.condition).unwrap_or(f64::NAN))
            }).collect::<Vec<_>>()
        });
        let dy = scope.spawn(|| {
            let mut last: Option<[f64; 6]> = None;
            frames.iter().map(|&i| {
                let clock = std::time::Instant::now();
                let obs = replay_axis_observations(&p, &m.field[i], &to_valid(&|c| dv(i, c)));
                let o = fit_masked(&p, &obs, last.unwrap_or(p.initial_pose), last.is_none(), DEC01_NOISE_MT, &cth);
                let mut row = PoseRow { attempted: true, ..Default::default() };
                if let Some(r) = &o.result { row.rmse = r.rmse_mt; row.pose = r.pose; }
                if o.status.is_ok() { row.valid = true; last = Some(row.pose); }
                let c = o.conditioning.clone();
                DynRow {
                    ms: clock.elapsed().as_secs_f64() * 1e3,
                    row, status: match &o.status { Ok(()) => "valid".into(), Err(e) => e.clone() },
                    cond: c.as_ref().map(|c| c.condition).unwrap_or(f64::NAN),
                    smin: c.as_ref().map(|c| c.singular_values[5]).unwrap_or(f64::NAN),
                    rank: c.as_ref().map(|c| c.rank).unwrap_or(0),
                    axes: c.as_ref().map(|c| c.axes_per_board).unwrap_or([0; 3]),
                    active_boards: c.as_ref().map(|c| c.active_boards).unwrap_or(0),
                }
            }).collect::<Vec<_>>()
        });
        (u.join().unwrap(), ad.join().unwrap(), dy.join().unwrap())
    });

    let mut fit_ms: Vec<f64> = dyn_rows.iter().map(|r| r.ms).collect();
    // Availability, failure counts and conditioning.
    let count = |f: &dyn Fn(usize) -> bool| frames.iter().enumerate().filter(|(k, _)| f(*k)).count();
    let total = frames.len();
    let mut failures = BTreeMap::<String, u64>::new();
    for r in &dyn_rows {
        if r.row.valid { continue; }
        for part in r.status.split("; ") {
            let key = part.split(|c: char| c.is_ascii_digit()).next().unwrap_or(part).trim().to_string();
            *failures.entry(key).or_default() += 1;
        }
    }
    let unmod_fail_latched = frames.iter().zip(&unmod).filter(|(_, r)| !r.attempted).count();
    let unmod_fail_rmse = unmod.iter().filter(|r| r.attempted && !r.valid).count();
    let adopted_gate_pass = adopted_rows.iter().filter(|r| r.1).count();
    let mut dyn_cond: Vec<f64> = dyn_rows.iter().filter(|r| r.row.valid).map(|r| r.cond).collect();
    let mut dyn_smin: Vec<f64> = dyn_rows.iter().filter(|r| r.row.valid).map(|r| r.smin).collect();
    let mut ad_cond: Vec<f64> = adopted_rows.iter().filter(|r| r.0.valid).map(|r| r.2).collect();

    // Pose parity. (a) Default path versus masked path with all 144 axes, same
    // seed, on the first 50 fit frames: the residual rows are identical.
    let mut parity_same_seed = 0.0f64;
    let mut parity_same_seed_frames = 0u64;
    for &i in frames.iter().skip(2).take(50) {
        let a1 = default_replay_job(&p, &m.field[i], p.initial_pose, false, 0).run().result.map(|r| r.pose);
        let obs = replay_axis_observations(&p, &m.field[i], &to_valid(&|_| true));
        let a2 = fit_masked(&p, &obs, p.initial_pose, false, DEC01_NOISE_MT, &cth).result.map(|r| r.pose);
        if let (Some(x), Some(y)) = (a1, a2) {
            parity_same_seed_frames += 1;
            for j in 0..6 { parity_same_seed = parity_same_seed.max((x[j] - y[j]).abs()); }
        }
    }
    // (b) Frames where the dynamic and adopted masks are identical: both
    // methods fit the same rows (each warm-started from its own history).
    let mut parity_t = 0.0f64; let mut parity_r = 0.0f64; let mut parity_n = 0u64;
    let mut diff_t = Vec::new(); let mut diff_r = Vec::new();
    for (k, &i) in frames.iter().enumerate() {
        if !(adopted_rows[k].0.valid && dyn_rows[k].row.valid) { continue; }
        let dt = (0..3).map(|j| (adopted_rows[k].0.pose[j] - dyn_rows[k].row.pose[j]).powi(2)).sum::<f64>().sqrt();
        let dr = (3..6).map(|j| (adopted_rows[k].0.pose[j] - dyn_rows[k].row.pose[j]).powi(2)).sum::<f64>().sqrt() * RAD_TO_DEG;
        diff_t.push(dt); diff_r.push(dr);
        if (0..CH).any(|c| av(i, c) != dv(i, c)) { continue; }
        parity_n += 1;
        parity_t = parity_t.max(dt); parity_r = parity_r.max(dr);
    }
    // Sensitivity only (not adopted): the same mask with gaps bridged as
    // the adopted analysis does, to inform the gap-policy decision.
    let mut bridged = ChannelMask::new(MaskThresholds { max_continuity_us: u64::MAX, ..th.clone() },
        [Some(range.clone()), Some(range.clone()), Some(range.clone())]);
    let (mut bridged_invalid, mut bridged_adopted_only, mut bridged_wrapped_valid) = (0u64, 0u64, 0u64);
    let mut bridged_frames_three_boards = 0u64;
    for i in 0..n {
        let mut per_board = [0usize; 3];
        for b in 0..3 {
            bridged.begin_frame(b, m.frame_id[i], m.base_us[i][b]);
            for s in 0..16 { for ax in 0..3 {
                let present = m.present[i][b] & (1 << s) != 0;
                let ok = bridged.observe(b, s, ax, m.time_us[i][b][s], present.then_some(m.field[i][b][s][ax]));
                let c = idx(b, s, ax);
                if !ok { bridged_invalid += 1; if av(i, c) { bridged_adopted_only += 1; } } else { per_board[b] += 1; }
                if ok && adopted_branch[i * CH + c] != 0 { bridged_wrapped_valid += 1; }
            }}
        }
        if per_board.iter().all(|x| *x >= 12) { bridged_frames_three_boards += 1; }
    }
    let dyn_frames_three_boards = (0..n).filter(|&i| (0..3).all(|b| (0..48).filter(|&k| dv(i, b * 48 + k)).count() >= 12)).count();
    // Stationary repeatability on common valid samples, and per method.
    let manifest: Value = serde_json::from_str(&std::fs::read_to_string(a.inputs.join("manifest.json")).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let intervals: Vec<(f64, f64)> = manifest["recordings"][name]["stationary_intervals_s"].as_array().cloned().unwrap_or_default()
        .iter().filter_map(|v| Some((v[0].as_f64()?, v[1].as_f64()?))).collect();
    let rows_for = |method: usize, k: usize| -> PoseRow { match method { 0 => unmod[k], 1 => adopted_rows[k].0, _ => dyn_rows[k].row } };
    // common: 0 = each method's own valid frames, 1 = adopted and dynamic both valid, 2 = all three valid.
    let repeat = |common: u8| -> Value {
        let mut out = serde_json::Map::new();
        for (mi, label) in ["unmodified_fault_path", "adopted_mask_rust_solver", "dynamic_masking"].iter().enumerate() {
            let mut sds: [Vec<f64>; 6] = Default::default();
            let mut used = 0usize;
            let mut intervals_used = 0usize;
            for &(u, v) in &intervals {
                let ks: Vec<usize> = frames.iter().enumerate().filter(|&(_, &i)| { let t = m.t_s(i); t >= u && t <= v })
                    .map(|(k, _)| k)
                    .filter(|&k| match common { 2 => (0..3).all(|q| rows_for(q, k).valid), 1 => rows_for(mi, k).valid && rows_for(1, k).valid && rows_for(2, k).valid, _ => rows_for(mi, k).valid })
                    .collect();
                if ks.len() < 5 { continue; }
                intervals_used += 1; used += ks.len();
                for j in 0..6 {
                    let x: Vec<f64> = ks.iter().map(|&k| rows_for(mi, k).pose[j] * if j < 3 { 1000.0 } else { RAD_TO_DEG }).collect();
                    let mean = x.iter().sum::<f64>() / x.len() as f64;
                    sds[j].push((x.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (x.len() - 1) as f64).sqrt());
                }
            }
            out.insert(label.to_string(), json!({"intervals_used": intervals_used, "samples": used,
                "median_sd_translation_um_xyz": (0..3).map(|j| median(&sds[j])).collect::<Vec<_>>(),
                "median_sd_rotation_deg_xyz": (3..6).map(|j| median(&sds[j])).collect::<Vec<_>>()}));
        }
        Value::Object(out)
    };
    // Tables.
    let dir = a.out.join(name);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut csv = String::from("frame_index,frame_id,t_s,unmod_valid,unmod_tx,unmod_ty,unmod_tz,unmod_rx,unmod_ry,unmod_rz,unmod_rmse,adopted_valid,adopted_tx,adopted_ty,adopted_tz,adopted_rx,adopted_ry,adopted_rz,adopted_rmse,adopted_condition,dynamic_valid,dynamic_tx,dynamic_ty,dynamic_tz,dynamic_rx,dynamic_ry,dynamic_rz,dynamic_rmse,dynamic_condition,dynamic_smin,dynamic_rank,axes_b0,axes_b1,axes_b2,active_boards,dynamic_status\n");
    for (k, &i) in frames.iter().enumerate() {
        let f = |r: &PoseRow| format!("{},{:.6},{:.6},{:.6},{:.8},{:.8},{:.8},{:.6}", r.valid as u8, r.pose[0], r.pose[1], r.pose[2], r.pose[3], r.pose[4], r.pose[5], r.rmse);
        let d = &dyn_rows[k];
        let _ = writeln!(csv, "{i},{},{:.6},{},{},{:.3},{},{:.3},{:.3},{},{},{},{},{},\"{}\"", m.frame_id[i], m.t_s(i),
            f(&unmod[k]), f(&adopted_rows[k].0), adopted_rows[k].2, f(&d.row), d.cond, d.smin, d.rank,
            d.axes[0], d.axes[1], d.axes[2], d.active_boards, d.status.replace('"', "'"));
    }
    std::fs::write(dir.join("poses.csv"), csv).map_err(|e| e.to_string())?;
    let mut ev = String::from("time_us,t_s,board,sensor,axis,kind,detail,delay_us\n");
    for e in &events {
        let _ = writeln!(ev, "{},{:.6},{},{},{},{:?},\"{}\",{}", e.time_us, e.time_us.saturating_sub(m.t0_us) as f64 * 1e-6,
            e.board, e.sensor, AXIS_NAMES[e.axis], e.kind, e.detail, e.delay_us.map(|d| d.to_string()).unwrap_or_default());
    }
    std::fs::write(dir.join("mask_events.csv"), ev).map_err(|e| e.to_string())?;
    let mut per_channel = String::from("board,sensor,axis,adopted_valid,dynamic_valid,adopted_only,dynamic_only,first_dynamic_exclusion\n");
    for b in 0..3 { for s in 0..16 { for ax in 0..3 {
        let c = idx(b, s, ax);
        let (mut a1, mut d1, mut ao, mut do_) = (0, 0, 0, 0);
        let mut first = String::new();
        for i in 0..n {
            let (x, y) = (av(i, c), dv(i, c));
            a1 += x as u64; d1 += y as u64; ao += (x && !y) as u64; do_ += (!x && y) as u64;
            if first.is_empty() && i >= 50 && !y { first = format!("{:.3}s {}", m.t_s(i), code_name(dyn_code[i * CH + c])); }
        }
        let _ = writeln!(per_channel, "{b},{s},{},{a1},{d1},{ao},{do_},{first}", AXIS_NAMES[ax]);
    }}}
    std::fs::write(dir.join("mask_by_channel.csv"), per_channel).map_err(|e| e.to_string())?;

    Ok(json!({
        "matched_frames": n, "fit_frames": total, "frame_interval_s": frame_dt,
        "adopted_categories_reproduced": categories_match, "adopted_categories": category_check,
        "mask": {
            "samples": (n * CH) as u64, "both_valid": both, "both_invalid": neither,
            "adopted_valid_dynamic_invalid": adopted_only, "adopted_valid_dynamic_invalid_by_dynamic_reason": adopted_only_by,
            "dynamic_valid_adopted_invalid": dynamic_only, "dynamic_valid_adopted_invalid_by_adopted_category": dynamic_only_by,
            "dynamic_valid_on_adopted_wrapped_branch": wrapped_valid, "zero_wrapped_samples_valid": dyn_branch_ok && wrapped_valid == 0,
            "adopted_invalid_fraction": 1.0 - (adopted_valid_count as f64 / (n * CH) as f64),
            "dynamic_invalid_fraction": dyn_code.iter().filter(|c| **c != 0).count() as f64 / (n * CH) as f64,
            "recovery_latency_vs_adopted": latency, "counters": mask.counters,
        },
        "documented_wrap_events": {"total": ev_total, "over_8mT": ev_over8, "both_endpoints_in_matched_frames": ev_checked,
            "not_in_matched_frames": ev_unmatched, "endpoint_valid_in_dynamic_mask": ev_leak, "all_excluded": ev_leak == 0},
        "legacy_latch": latch.map(|l| json!({"t_s": l.time_us.saturating_sub(m.t0_us) as f64 * 1e-6, "board": l.board_id,
            "sensor": l.sensor, "axis": AXIS_NAMES[l.axis], "delta_mt": l.delta_mt})),
        "availability": {
            "unmodified_fault_path": count(&|k| unmod[k].valid) as f64 / total as f64,
            "adopted_mask_rust_solver": count(&|k| adopted_rows[k].0.valid) as f64 / total as f64,
            "dynamic_masking": count(&|k| dyn_rows[k].row.valid) as f64 / total as f64,
            "all_three_common": count(&|k| unmod[k].valid && adopted_rows[k].0.valid && dyn_rows[k].row.valid) as f64 / total as f64,
            "dynamic_and_adopted_common": count(&|k| adopted_rows[k].0.valid && dyn_rows[k].row.valid) as f64 / total as f64,
        },
        "failures": {
            "unmodified_fault_path": {"after_latch": unmod_fail_latched, "rmse_or_solver": unmod_fail_rmse},
            "adopted_mask_rust_solver": {"rmse_or_solver": adopted_rows.iter().filter(|r| !r.0.valid).count(), "would_fail_dynamic_conditioning_gate": total - adopted_gate_pass},
            "dynamic_masking_reason_counts": failures,
            "dynamic_masking_frames_suppressed": dyn_rows.iter().filter(|r| !r.row.valid).count(),
        },
        "conditioning": {
            "dynamic_valid_condition_median_max": [quantile(&mut dyn_cond.clone(), 0.5), quantile(&mut dyn_cond, 1.0)],
            "dynamic_valid_smin_min_median": [quantile(&mut dyn_smin.clone(), 0.0), quantile(&mut dyn_smin, 0.5)],
            "adopted_condition_median_max": [quantile(&mut ad_cond.clone(), 0.5), quantile(&mut ad_cond, 1.0)],
        },
        "pose_parity": {
            "default_vs_masked_all_axes_same_seed": {"frames": parity_same_seed_frames, "max_abs_param_diff": parity_same_seed},
            "identical_masks_dynamic_vs_adopted": {"frames": parity_n, "max_translation_diff_mm": parity_t, "max_rotation_diff_deg": parity_r},
            "all_common_valid_dynamic_vs_adopted": {"frames": diff_t.len(),
                "translation_diff_mm_median_p95_max": [quantile(&mut diff_t.clone(), 0.5), quantile(&mut diff_t.clone(), 0.95), quantile(&mut diff_t, 1.0)],
                "rotation_diff_deg_median_p95_max": [quantile(&mut diff_r.clone(), 0.5), quantile(&mut diff_r.clone(), 0.95), quantile(&mut diff_r, 1.0)]},
        },
        "sensitivity_gap_bridged_not_adopted": {
            "invalid_fraction": bridged_invalid as f64 / (n * CH) as f64,
            "adopted_valid_but_excluded": bridged_adopted_only, "wrapped_samples_valid": bridged_wrapped_valid,
            "frames_with_three_active_boards": bridged_frames_three_boards as f64 / n as f64,
            "strict_policy_frames_with_three_active_boards": dyn_frames_three_boards as f64 / n as f64,
        },
        "stationary_repeatability_all_three_common_valid": repeat(2),
        "stationary_repeatability_adopted_and_dynamic_common_valid": repeat(1),
        "stationary_repeatability_own_valid": repeat(0),
        "gap_policy_run": {
            "policy": a.gap_policy, "explicit_requalification_times_s": explicit_requal_t,
            "samples_valid_on_adopted_wrapped_branch_after_explicit_requalification": post_requal_wrapped_valid,
            "evidence": {"frames_with_attempts": attempt_frames, "accepted": req_accepted, "rejected": req_rejected,
                "accepted_on_adopted_wrapped_branch": req_on_adopted_wrapped, "attempts_without_gated_support_pose": req_no_reference},
            "timing": {"frame_interval_s": frame_dt,
                "mask_us_per_frame_median_p99_max": [quantile(&mut mask_ns.clone(), 0.5) / 1e3, quantile(&mut mask_ns.clone(), 0.99) / 1e3, quantile(&mut mask_ns.clone(), 1.0) / 1e3],
                "requalification_ms_median_p99_max": [quantile(&mut attempt_ms.clone(), 0.5), quantile(&mut attempt_ms.clone(), 0.99), quantile(&mut attempt_ms.clone(), 1.0)],
                "requalification_ms_total": attempt_ms.iter().sum::<f64>(),
                "dynamic_pose_fit_ms_median_p99": [quantile(&mut fit_ms.clone(), 0.5), quantile(&mut fit_ms, 0.99)]},
        },
    }))
}
