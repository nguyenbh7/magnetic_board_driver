# Dynamic masking: final decision packet for Codex (provisional)

Prepared by Claude Opus as acting lead. **All findings are provisional;
scientific acceptance is reserved for Codex.** The production default is still
the strict gap rule. Nothing was deployed. Adopted December 1 results (Hall
`6c8aca9`) are unchanged. Margins were frozen at `223f2dc` before any scoring.
This supersedes [DYNAMIC_MASKING_DECISION_PACKET.md](DYNAMIC_MASKING_DECISION_PACKET.md),
which contains a confounded bridging result (see "Correction").

## Recommendations

| Decision | Recommendation |
| --- | --- |
| HE-MASK-01 gap policy | Keep **strict** as default. Offer evidence requalification only as the experimental option. Reject bridging. Whole-stream or whole-board loss needs explicit requalification under both. |
| HE-MASK-02 margins | Adopt the frozen margins (`223f2dc`). All three recordings pass accuracy and coverage at actual range. |
| HE-MASK-03 hysteresis | Retain 85% re-entry and 10 samples. No deficiency shown. |

## Experimental policy as implemented

`GapPolicy::EvidenceExperimental` (`app/src/gap_requal.rs`), off by default, with a UI checkbox labelled experimental.

- **Reference.** The reference pose is fitted only from support channels. A support channel is valid and has never been evidence-requalified since the last explicit requalification. Candidates never enter the reference, so there is no circular validation. Readmitted channels never support another readmission, so there is no cascade.
- **Gate.** The reference must pass the full pose gate: rank, σmin, condition, three boards with at least 12 axes each, RMSE and convergence. Otherwise nothing is readmitted, the pose stays suppressed, and only the Requalify button helps.
- **Candidates.** A candidate must be gap-unknown and inside the 85% band. Its residual against the reference must be under ½ rail (a quarter period). It then completes the normal 10-sample recovery.
- **Off the UI thread.** Live, the check runs inside the fit job. The decision is applied on completion, but only to channels that are still gap-unknown.
- **Tests.** 6 new tests cover:
  - support-only acceptance;
  - no gated pose, including all boards lost and one board lost;
  - a self-consistent period-shifted group;
  - a corrupted support board combined with a bad seed;
  - the rule that readmitted channels never support others;
  - the live path: partial gap readmitted, whole-stream loss not readmitted, explicit requalification restores the pose.

  App tests: 158 pass. data_transfer tests: 13 pass.

## Actual-range replay, all three recordings, every frame

This uses the evidence policy plus a simulated operator Requalify 1 s after a gap leaves any board under 12 axes. Real gaps in these recordings are whole-stream, so evidence requalification never had support and never fired. The Data2 recovery comes entirely from the two simulated explicit requalifications, at 186.4 s and 215.9 s.

| | Data1 | Data2 | Data3 |
| --- | --- | --- | --- |
| Pose availability, dynamic | 99.75% | **98.90%** (was 31.3%) | 99.82% |
| Adopted-wrapped samples valid | 0 | 0, including after both requalifications | 0 |
| Documented wraps excluded | all | all | all |
| Plateaus scored | 13 | **15 of 15** | 24 |
| Plateau RMS, adopted mask → dynamic (mm) | 0.154 → 0.154 | 0.111 → 0.113 | 0.243 → 0.246 |
| Worst plateau Δ (margin 0.10) | +0.001 | +0.013 | +0.028 |
| Data3 endpoint (margin 0.10 mm / 0.05°) | | | Δ 0 (0.429 mm / 0.313°) |

The adopted-mask driver replay reproduces the published values, including Data2's 0.111 mm.

## Fault injection

Method: real streams are re-wrapped on a 0.8× rail, which gives exact truth. Gaps are centred on wrap crossings. Channels truly wrapped at startup are excluded as an oracle, the way the adopted analysis excluded initially wrapped channels.

Coverage: 3 recordings × 6 scenarios × 2–4 durations (0.3–20 s), giving 2–66 hidden wraps per run.

| Scenario | Strict | Evidence |
| --- | --- | --- |
| Whole-stream loss (all boards) | 0 hazards | 0 readmissions; never had a gated support pose. Explicit requalification needed |
| Single-board dropout | 0 | 0 readmissions; two boards fail the gate |
| Partial sensor dropout | 0 | 35–71 readmissions, 0 wrong |
| Correlated hidden wraps (the wrapping sensors are the ones dropped) | 0 | 207–919 readmissions, 0 wrong. Availability 74% vs 46% (Data1, 1 s), 94% vs 56% (Data1, 8 s) |
| Misleading self-consistent group (readings 10 s stale) | 0 | 0 wrong; 0 accepted with deviation over tolerance |
| Incorrect reference (support board +1 mT) | 0 | 0 wrong. The biased reference almost never gated (1–2 of ~6,000 attempts gated) |

- **Totals:** 4,253 readmissions, **0 on the wrong branch**. 0 wrong-branch samples reached the fit on gap-affected channels.
- **Separation:**
  - True-branch candidates had residuals of at most 1.58 mT, for a stale group. In normal cases the residual was at most 0.45 mT.
  - Wrapped candidates had residuals of at least 7.7 mT.
  - The tolerance is 1.97 mT for X and Y and 3.17 mT for Z.
- **Thin margin:** the stale-group 1.58 mT case was accepted because it was within tolerance, so the branch was correct. That reading still carried a real error. Only the RMSE gate limits its effect on the pose.
- **0.6× rail:** the 0.6× rail run is archived, but it is mostly uninformative. Too few axes remain, and support fits almost never gate.

### Correction to the earlier packet

The earlier packet said bridging leaked 40k–122k wrong-branch samples after gaps. Most of that count came from channels already wrapped at startup on the reduced rail, not from gaps. With those excluded, **bridging leaked 0** of the 2–197 injected hidden wraps at both 0.6× and 0.8×; its step tests caught them. Bridging is still rejected because it accepts history it cannot verify. However, no injected case demonstrated a bridging leak.

## Startup ambiguity (unresolved)

A channel that is already wrapped but inside the guard when a baseline completes is accepted on branch 0 by every policy. This includes the baseline after an explicit requalification. Post-gap requalification does not address it.

- **On the 0.6× rail:** 8–10 such channels per recording.
- **Detection by the pose gate:**
  - With those channels included, the joint fit failed the RMSE gate (1.49–1.76 mT), so the pose was suppressed rather than wrong.
  - Their residuals were 2.2–3.7 mT. These are detectable as a group, but not attributable to a channel.
  - This protection is not guaranteed for a single channel.
- **On the 0.8× rail:** 0 such channels.
- **On real data:** 0 adopted-wrapped samples were valid after the two Data2 requalifications. That is one observation, not proof.

No model-residual startup check is implemented.

## Performance (offline, this desktop)

- **Frame interval:** 29.1 ms (about 34 Hz).
- **Mask classification:** 1.5 µs per frame median, ≤ 6.2 µs p99. Strict and evidence are identical here.
- **Masked pose fit, actual range:** 1.8 ms median, 3.0 ms p99. This ran with 9 replay threads in parallel.
- **Evidence attempt without a gated pose:** ≤ 9 ms p99.
- **Evidence attempt with a gated pose:**
  - Median 0.6–31 ms, p99 ≤ 38 ms, max 46 ms.
  - These figures were measured with about 100 harness threads competing for the CPU, so they are upper bounds, not uncontended costs.
- **Overhead versus strict:** while channels are gap-pending, live overhead is one extra support fit per fit job. That is about one masked fit, roughly 2–3 ms uncontended. The fit job skips frames while busy and does not block acquisition.
- **Not measured:** uncontended timing on the target laptop.

## Remaining risks

1. Real gaps seen so far are whole-stream, where evidence requalification cannot act. Its benefit is shown only on injected partial dropouts.
2. Injection uses a scaled rail, not real hidden wraps. Truth at startup comes from an oracle.
3. Startup ambiguity is unresolved (see above).
4. A within-tolerance but erroneous reading can be readmitted. Its pose effect is bounded only by the RMSE gate.
5. Live timing on the target laptop and hardware behaviour are unverified. The candidate build is not deployed.
6. December 1 ranges are inferred; there is no register readback.

## Reproduce

```powershell
app.exe mask-replay --private <hall data/private> --inputs <inputs> --session <session> --out <out> --phase replay --gap-policy evidence --explicit-requal-after-s 1.0
app.exe mask-replay ... --phase gap --range-scale 0.8
python -I app/python_cbct/validation/score_dynamic_masking_references.py --hall <hall 6c8aca9> --private <private> --poses <out> --out <scores>
```

## Build and archive

- Candidate build: commit `f5e2204e0a1cd033456d7c8d9f4c2e2c593c4fb1`, stamped, 15,589,376 bytes, SHA-256 `872b00199fe6a44dd90bc2070ee36c75f1676ed6d3b586f4072d2d57e0110787`. Not deployed; default gap policy Strict.
- Encrypted set `backup-20261204-driver-dynamic-masking-decisions` on F: and LabNAS: 22 members (including the previously unarchived provisional scoring and v1 gap evaluation, the actual-range replay, v2 fault injection and the candidate exe). Ciphertext SHA-256 `e3d08048234a3481e71fa02f3a8d8a3d6f1980ab1ade1e8dca90491d901d8acd`. Restored from LabNAS: tar hash matched, 22 of 22 verified.
