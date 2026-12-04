# Dynamic masking: provisional reference-scoring margins (HE-MASK-02)

Status: **provisional**, proposed by Claude Opus as acting lead while Codex quota
is exhausted. Final acceptance is reserved for Codex. This file is committed
**before** any HDMM or CBCT scoring of the dynamic-masking pose tables was
inspected. Nothing below changes the adopted December 1 results (Hall
`6c8aca9`).

## Comparison

- **Test method:** dynamic per-axis mask (strict gap rule as committed in
  `a18133f`, plus any gap policy evaluated under HE-MASK-01).
- **Comparator:** the adopted December 1 mask, fitted by the same driver
  engine, same frozen inputs and seeds (`adopted_*` columns of `poses.csv`).
  The comparison is paired, so estimator, calibration and clock alignment
  cancel. Only the mask differs.
- **Estimator (both methods):** per stationary interval, the component-wise
  median of valid per-frame driver poses inside the adopted interval bounds
  (`plateaus.csv` `t0_s`/`t1_s`). Reflector displacement is
  `moved_point(pose, reflector, C) − reflector`. HDMM is aligned with the
  adopted pairing offset and drift, zeroed on interval 0, as in
  `track_session.py`.
- **Plateau set:** plateaus 1…N, reported both "all" and "without the last
  Data3 plateau" (left plate bent), exactly as adopted.
- **Endpoint:** Data3 only (CBCT D→E primary printed frame). Last interval.

## Margins (non-inferiority, dynamic minus adopted-mask)

| Metric | Margin | Basis |
| --- | --- | --- |
| Per-recording plateau reflector RMS | ≤ +0.05 mm | Adopted RMS 0.11–0.24 mm. 0.05 mm is ≈ 10× the stationary pose SD (2–6 µm) and well under the 0.43–0.73 mm left-right model-error limit, so it detects a real masking defect while ignoring estimator noise |
| Any single plateau reflector error | ≤ +0.10 mm | Twice the RMS margin. Allows one plateau with a recovering axis held back, still below the adopted 0.18 mm RMS |
| Data3 endpoint translation error | ≤ +0.10 mm | Adopted 0.43 mm joint vs 0.19 mm independent: a 0.24 mm method spread. 0.10 mm is under half of it |
| Data3 endpoint rotation error | ≤ +0.05° | Adopted 0.31° joint vs 0.23° independent: 0.08° spread. Stationary rotation SD ≤ 0.009° |
| Plateau coverage | Every plateau the adopted mask scores must have ≥ 50% valid dynamic frames; otherwise it is reported as a **coverage failure**, never silently dropped | Prevents availability loss from masquerading as accuracy |

A recording passes when all applicable margins hold. Coverage failures are
reported separately from accuracy and do not count as accuracy passes.
Improvements are reported but are not claims.

## Gap-policy acceptance (HE-MASK-01)

A candidate gap policy is acceptable only if, under synthetic fault injection
on the real December 1 streams, **no** sample whose branch was flipped during
a gap reaches a valid fit (zero tolerance), for both short (≤ 1 s) and
prolonged (≥ 8 s) gaps. Availability is reported but is not an acceptance
criterion, and no parameter is tuned to recover Data2.
