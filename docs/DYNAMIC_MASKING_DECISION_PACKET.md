# Dynamic masking decision packet: HE-MASK-01 to 03 (provisional)

> **Superseded and corrected** by [DYNAMIC_MASKING_FINAL_DECISION_PACKET.md](DYNAMIC_MASKING_FINAL_DECISION_PACKET.md). The bridging leak counts below were confounded by channels wrapped at startup on the reduced rail; with those excluded, bridging leaked 0 injected hidden wraps.

Prepared by Claude Opus as acting lead while Codex quota is exhausted.
**Everything here is provisional; scientific acceptance is reserved for Codex.**
Adopted December 1 results (Hall `6c8aca9`) are unchanged. The live app still
uses the strict gap rule; nothing was deployed or relaxed.

Margins were committed in `223f2dc` ([DYNAMIC_MASKING_MARGINS.md](DYNAMIC_MASKING_MARGINS.md))
before any scoring was run. Private outputs:
`Downloads/GK_CBCT_Results/driver_dynamic_masking_20261204/{reference_scoring_provisional,gap_eval_s060}`.

## HE-MASK-02: reference scoring (paired, dynamic minus adopted mask, same engine)

Check of the comparator: the driver's adopted-mask replay reproduces the
published numbers (Data1 plateau RMS 0.154 mm; Data3 0.243 mm all plateaus;
Data3 endpoint 0.429 mm / 0.313° vs published 0.429 mm / 0.314°).

| Recording | Plateaus scored | Adopted RMS | Dynamic RMS | Δ RMS (≤ 0.05) | Max plateau Δ (≤ 0.10) | Coverage |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Data1 | 13 | 0.154 | 0.154 | +0.0001 | +0.0009 | pass |
| Data2 | 4 of 15 | 0.165 | 0.168 | +0.003 | +0.013 | **fail: plateaus 5–15** (strict gap rule) |
| Data3, all | 24 | 0.243 | 0.246 | +0.004 | +0.028 | pass |
| Data3, without last | 23 | 0.165 | 0.171 | +0.006 | +0.028 | pass |

Data3 CBCT endpoint: dynamic identical to adopted mask (0.429 mm, 0.313°; Δ 0).
**Accuracy passes every margin. Data2 fails coverage only**, which is the gap policy.

## HE-MASK-01: gap policy under synthetic fault injection

Method (`mask-replay --phase gap --range-scale 0.6`, `app/src/mask_gap_eval.rs`):
real streams are unwrapped with the adopted branch, then re-wrapped on a rail
0.6× the inferred one (2.95/2.95/4.76 mT), so real motion makes 1,208 / 2,873 /
1,974 wrap-crossing frames with exactly known truth. Whole-stream gaps of 0.3,
1, 8 and 20 s are centred on crossings (12–27 gaps per run), hiding 15–197
channel wraps per run. Policies: strict, bridge, evidence (gap-unknown channel
returns on branch 0 only if its raw reading matches the gated rigid-fit
prediction within half a rail, then completes the normal recovery streak).

Wrong-branch samples reaching the fit **after a gap** (the hazard):

| Gap | Data1 strict / bridge / evidence | Data2 | Data3 |
| --- | --- | --- | --- |
| 0.3 s | 0 / 104,479 / 0 | 0 / 95,993 / 0 | 0 / 121,990 / 0 |
| 1 s | 0 / 102,346 / 0 | 0 / 93,494 / 0 | 0 / 118,880 / 0 |
| 8 s | 0 / 84,534 / 0 | 0 / 74,737 / 0 | 0 / 95,551 / 0 |
| 20 s | 0 / 58,615 / 0 | 0 / 40,327 / 0 | 0 / 53,189 / 0 |

- **Bridging fails** for short and long gaps alike: a hidden crossing leaves a
  small, plausible step, so it is never seen. Its 99.75% Data2 availability in
  the earlier replay is not evidence of safety.
- **Evidence requalification**: 961–1,928 requalifications per run, **0 on the
  wrong branch**. Residual separation: true-branch max 0.33 mT, wrong-branch
  minimum 5.58 mT (17×; the acceptance threshold is half a rail, 1.47 mT).
  Median latency after the gap 0.12–1.1 s (8.8 s for Data3 20 s gaps).
- Total wrong-branch valid samples are identical for strict and evidence in
  every scenario. The remainder (e.g. 115,490 in Data1 with no gaps) are
  channels already beyond the reduced rail at startup: the known
  "wrapped start inside the guard" limit, an artefact of the reduced rail, and
  the same for all policies.
- Availability (three boards ≥ 12 axes): strict 3–10%, evidence 45–83% with
  injected gaps. On Data2 with only its real gaps: strict 31.3%, evidence
  99.65% (at the reduced rail). No parameter was tuned for Data2.

**Recommendation:** adopt the evidence policy as the replacement for
permanent gap-unknown, keeping strict as the fail-closed fallback whenever no
gated pose is available. Reject unconditional bridging.

## HE-MASK-03: recovery hysteresis

Retain 85% re-entry and 10 samples. No deficiency shown: its cost in accuracy
is ≤ 0.006 mm RMS and ≤ 0.028 mm on any plateau, and the evidence policy
reuses the same streak.

## Remaining risks

1. The fault injection uses a reduced simulated rail, not real unseen wraps;
   the real-rail evidence policy replay of Data2 was not run.
2. Requalification needs a gated pose. If all boards gap and many channels
   wrap together, the trimmed joint fit could in principle settle on a wrong
   consistent set; not observed (0 of ~16,000 requalifications), not proven.
3. Evidence policy is research code only (`requalify_gap_channel`), not wired
   into the live fitter; live timing, compute cost of per-frame refits and
   hardware behaviour are unverified.
4. Data2 plateaus 5–15 remain unscored under the committed strict rule.
5. Inferred December 1 ranges (no register readback) and the startup
   wrapped-inside-guard limit remain.
