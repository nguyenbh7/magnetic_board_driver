# Dynamic invalid-channel masking (research path)

This implements the HE coordination handoff
`docs/research_tracking/DYNAMIC_CHANNEL_MASKING_HANDOFF.md` (commit `5ee6ad3`).
The path is opt-in. With it switched off, the app keeps the default fault
protection unchanged: any raw step above 8 mT suspends the rigid pose until
the operator acknowledges it. The raw recording format is unchanged. The
adopted December 1 results are not modified. Here they serve only as frozen
references.

## What it does

| Requirement | Implementation |
| --- | --- |
| Per-axis validity | `app/src/channel_mask.rs`. One state for each physical board, firmware sensor and axis, applied to raw unsubtracted readings before background, calibration and fitting. |
| Rails and periods | Signed rail = nominal half range of the firmware-acknowledged gain, resolution and Hall setting. Wrap period = twice the rail. Historical replay uses an explicit, recorded inferred profile (`BoardRange::inferred_dec01`: gain 7, resolution 0, 0xC). A board with no verified range keeps no axes. |
| Rejection | Missing, bad status, nonfinite, duplicate or non-advancing frame, at or beyond 90% of the signed rail, on a wrapped branch, during startup, while recovering, or on an unknown branch. The 80% advisory is still shown, and the >8 mT detector still latches its alert. |
| Period transitions | Detected separately from the 8 mT rule: \|step\| ≥ 0.6 period, \|step\| ≤ period + 2 LSB, and opposite signs. Shorter periods (lower gain) are therefore detected too. |
| Ambiguous history | Unexplained steps (0.3–0.6 period, or any non-period step > 8 mT), steps larger than one period, gaps longer than 250 ms, configuration changes, controller resets and startup problems make the branch **unknown**. |
| Baseline | Each stream starts a 50-frame startup interval (the adopted startup guard). A channel at or beyond the guard, or with a transition during startup, is unknown. This includes channels that start wrapped near the rail. |
| Branch through rejections | The branch is tracked on every finite reading, including near-rail and rejected ones, while continuity holds. Missing samples do not break continuity inside 250 ms. |
| No repair | No wrap period is ever added. Excluded axes are buffered as NaN, so interpolation cannot mix an excluded reading with a valid one. |
| Recovery | Near-rail: 10 consecutive samples below 85% of the rail. Wrapped: a supported reverse transition back to branch 0, then the same streak. Unknown: only **Requalify channels** or a new acquisition, each of which starts a new baseline. **Reset Tracking Fault** clears the alert only. |
| Fit | Only retained axes. A sensor with all three axes contributes exactly the default world rows. A partly retained sensor contributes raw-axis rows through the exact inverse of its axis transform. |
| Conditioning | Noise-weighted six-DOF Jacobian (central differences) at the candidate pose. Rotation columns are scaled by `ROTATION_SCALE_MM = 80` (about half the 167.8 mm left–right magnet spacing). Pose valid only with rank 6, σmin ≥ 20, condition ≤ 30, three active boards (each ≥ 12 axes, ≥ 48 in total), RMSE ≤ profile limit, and convergence. |
| Failure | No current pose. HDMM projection hidden. The displayed last valid pose is labelled **STALE**. |
| Logging | With logging active, `<recording>.mask.jsonl` gets configuration and provenance, every exclusion, recovery, wrap and unknown-branch event, and per fit: status, active axes per board, singular values, condition, RMSE and pose. |

The controls are in Live Tracking. **Dynamic channel masking (RESEARCH, opt-in)**
needs verified sensor settings. For a loaded historical recording it uses the
recorded inferred December 1 profile and says so on screen. **Requalify
channels** sits beside it.

## Frozen constants and their evidence

All of these were frozen before replay scoring. They used raw Hall data and
geometry only. HDMM and CT were not used. Evidence is in `summary_all.json` →
`evidence` and `conditioning_freeze`.

| Constant | Value | Evidence |
| --- | --- | --- |
| Guard, advisory | 90%, 80% | Adopted mask, existing advisory |
| Startup | 50 frames | Adopted startup guard |
| Wrap transition | ≥ 0.6 period, ≤ period + 2 LSB | Adopted 1.2 × full scale. Two in-range readings cannot differ by more than one period. In Data1–3, 1,687 transitions, none beyond one period |
| Unexplained step | 0.3 period (2.95 mT X/Y, 4.76 mT Z) | Largest non-period step in Data1–3 and background: 0.80 mT. No step between 0.1 and 0.6 period |
| Re-entry | 85% | Margin of 0.25/0.40 mT below the guard, ≈ 47–51 times the white noise |
| Recovery streak | 10 samples (0.29 s) | Relapses within 10 samples of readmission: 0–1 for any streak of 1–30 samples. Held-back samples grow slowly. Most delay comes from the re-entry band |
| Continuity | 250 ms | Adopted audit's adjacent-sample window. Bridges Data3's 0.204 s gap. Breaks at Data2's 0.291 s and 8.0 s gaps |
| Noise | 5.2, 5.2, 7.7 µT | Median white-noise SD (first differences / √2) of the 48 channels of the post-session background |
| σmin, condition | ≥ 20, ≤ 30 | Intact PRE geometry: σmin 79.6–140.7, condition 5.6–9.8. Removing any board: σmin ≤ 5.1, condition ≥ 119. Random half of axes: σmin ≥ 42, condition ≤ 13.2. X axes only: condition ≤ 17.3 |
| Active boards | 3, each ≥ 12 axes, ≥ 48 total | Every two-board case is degenerate (condition ≥ 119) |
| RMSE limit | 3 × in-sample PRE RMSE | 0.24, 0.22, 0.22 mT for Data1–3 |

## Offline replay acceptance, December 1

Replay uses the frozen inputs:
- the PRE geometry of each recording (CBCT A, C and D);
- the post-session background;
- the adopted per-recording calibration with the corrected magnets;
- the adopted mask from `hall_model.validity`.

All are exported by the adopted Hall code at `6c8aca9`. The calibration
reproduces the frozen table to within 2.3e-13 mT. Matched frames are
identical to the adopted ones. Every frame is fitted: 19,652, 20,187 and
28,560 frames for Data1, Data2 and Data3.

Methods compared:
- **unmodified fault path:** the app's own >8 mT detector over every frame in
  file order, with all 144 axes;
- **adopted mask:** the frozen mask with the Rust solver;
- **dynamic masking.**

| Check | Data1 | Data2 | Data3 |
| --- | ---: | ---: | ---: |
| Adopted exclusion categories reproduced exactly | yes | yes | yes |
| Documented wrap events, both endpoints excluded | 190 / 190 | 130 / 130 | 1,367 / 1,367 |
| Samples on an adopted wrapped branch reaching a valid fit | 0 | 0 | 0 |
| Dynamic valid where adopted invalid | 0 | 0 | 0 |
| Adopted valid, dynamic invalid: startup (50 frames) | 7,150 | 7,100 | 7,100 |
| … recovery hysteresis | 2,231 | 965 | 6,610 |
| … unknown branch after gap | 0 | 1,934,489 | 0 |
| Invalid fraction, adopted / dynamic | 1.50% / 1.83% | 2.58% / 69.4% | 2.30% / 2.63% |
| Readmission delay after the adopted readmission, median / p95 / max (frames of 29 ms) | 62 / 231 / 747 | 65 / 671 / 671 | 61 / 267 / 353 |
| Legacy latch (unmodified path) | 45.78 s, right 4 Z | 14.63 s, left 13 Z | 60.38 s, left 13 Z |
| Availability: unmodified / adopted / dynamic | 8.00% / 100% / 99.75% | 0% / 100% / 31.28% | 0% / 100% / 99.82% |
| Dynamic failures | 50 startup frames | 50 startup + 13,823 after the 8 s gap (no axes) | 50 startup frames |
| Unmodified failures (RMSE before latch / after latch) | 0 / 18,080 | 502 / 19,685 | 2,075 / 26,485 |
| Adopted-mask frames that would fail the conditioning gate | 0 | 0 | 0 |
| Dynamic condition median / max | 5.61 / 7.97 | 9.30 / 10.34 | 9.33 / 12.99 |
| Dynamic minimum σmin | 87.5 | 69.0 | 47.4 |

Data3's latch time matches the wraparound audit (60.38 s). Before its latch,
the unmodified path fails the RMSE limit on most frames, because it fits
channels that started at or beyond the rail.

Pose parity:
- **Default versus masked fit, all 144 axes, same seed:** identical, with a
  maximum parameter difference of exactly 0. This holds on 50 recorded frames
  of each recording and in the unit test.
- **Frames where the dynamic and adopted masks are identical:** at most 0.27 µm
  and 0.0004° apart, from warm-start history only. This covers 17,561, 5,407
  and 22,374 frames.
- **All common valid frames, dynamic versus adopted:** p95 13, 22 and 24 µm;
  maximum 32, 31 and 41 µm and 0.028°. The differences come from axes held
  back during recovery.
- **Clean background recording:** 264,384 samples after startup, 0 rejected,
  and no events.

Stationary repeatability uses frames where both the adopted and dynamic
methods are valid. It is the median within-interval SD over the Hall-only
stationary intervals.

| | Translation X/Y/Z (µm) | Rotation X/Y/Z (°) | Intervals |
| --- | --- | --- | ---: |
| Data1 adopted / dynamic | 2.17 / 3.72 / 2.92 (identical) | 0.0053 / 0.0017 / 0.0017 (identical) | 14 |
| Data2 adopted / dynamic | 2.11 / 5.47 / 3.33 vs 2.13 / 5.47 / 3.33 | 0.0088 / 0.0017 / 0.0017 | 5 |
| Data3 adopted / dynamic | 2.33 / 5.66 / 3.56 vs 2.34 / 5.66 / 3.56 | 0.0091 / 0.0017 / 0.0020 | 25 |

The unmodified path covers one Data1 interval only, at 2.24 / 3.22 / 2.91 µm.

### Not performed: reference scoring

Plateau HDMM reflector error and Data3 endpoint translation and rotation were
**not** scored. The handoff requires the non-inferiority margins to be frozen
with Codex before reference scoring. `poses.csv` for each recording holds
every method's poses, so scoring can follow without a rerun.

### Gap policy sensitivity (not adopted)

The same mask with gaps bridged, as the adopted analysis does, keeps three
active boards on 99.75% of Data2 frames instead of 31.28%. It still lets no
wrapped sample through.

## Limitations and decisions for Codex

1. **Gap policy.** The strict rule follows the handoff: gaps are ambiguous
   history. It removes Data2 after 185.1 s. Choosing between this rule,
   bridging, or an independent requalification baseline (for example the
   wraparound audit's neighbour test) is a scientific decision.
2. **Non-inferiority margins** for HDMM plateau and endpoint CT scoring must be
   frozen before scoring.
3. **Recovery hysteresis** delays readmission by a median of about 1.8 s after
   the adopted mask readmits, mostly while a channel sits in the 85–90% band.
4. **Wrapped start inside the guard** cannot be detected from one channel. The
   adopted mask has the same limit, and the audit's neighbour test found no
   such channel. No neighbour test runs live.
5. The **continuity limit** (250 ms) is the audit window, not a slew bound.
   The largest per-frame change, 0.8 mT, would allow about 7 mT in 250 ms.
6. **Replay versus live.** Replay fits every matched frame synchronously, with
   no interpolation. Live fitting interpolates between board frames and skips
   frames while busy. Live and hardware timing are unverified. No firmware,
   deployment or physical experiment was done.
7. Ranges for December 1 are inferred from the count lattice. No register
   readback exists.

## Reproduce

```powershell
./app/python_cbct/validation/run_dynamic_masking_replay.ps1 `
  -AnalysisPython '<HE analysis venv>/Scripts/python.exe' `
  -HallWorktree '<hall worktree at 6c8aca9>' -PrivateRoot '<hall>/data/private' `
  -App target/release/app.exe -Output '<private folder>'
cargo test -p app -p data_transfer
```

Tests: `channel_mask::tests` (12) and `rigid_fit::dynamic_masking_tests` (6).
They cover:
- forward and reverse wraps, and sub-8 mT periods;
- rail chatter;
- wrapped or near-rail starts and startup discontinuities;
- gaps, unexplained and impossible steps, and the kept 8 mT rule;
- duplicates, controller resets and configuration changes;
- mixed settings and an unverified range;
- pose parity, and wrapped axes kept out of the solver;
- weak geometry and rank deficiency;
- stale labelling, and alert reset versus requalification.

## Build and archive

| Item | Value |
| --- | --- |
| Implementation commit | `a18133f449812c4eed4af0130a117df9acc1010f` on `research/dynamic-channel-masking` (base `7176d95`) |
| Release build | `HE_BUILD_REVISION=a18133f… cargo build --release -p app`, rustc and cargo 1.95.0, 15,393,792 bytes, SHA-256 `2130e1d00f3fa84a748ad0694175dface5e6de9308400a3d78dda97e917f0074`. Not deployed |
| Replay with that build | Summary identical to the pre-commit run except the build field. All three pose tables byte-identical |
| Encrypted archive (F: and LabNAS) | `backup-20261204-driver-dynamic-masking-validation`, 59 members, ciphertext SHA-256 `55a6707690f8b1b208507bbb42b87399cbebfed91cb8235fe2265f8e4738d760`. Restored from LabNAS: tar hash matched and 59 of 59 members verified |
