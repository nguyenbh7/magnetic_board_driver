"""Provisional HE-MASK-02 reference scoring of the dynamic-masking pose tables.

Applies the margins committed in docs/DYNAMIC_MASKING_MARGINS.md (223f2dc)
before this script was run. Paired comparison: dynamic mask vs the adopted
mask fitted by the same driver engine (``adopted_*`` columns of poses.csv).
HDMM alignment, reflector point, plateau bounds and the Data3 CBCT endpoint
are the adopted Hall 6c8aca9 definitions (track_session.py). Outputs stay in
the private --out folder. Provisional pending Codex acceptance.
"""
from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

import numpy as np

MARGIN = {"rms_mm": 0.05, "plateau_mm": 0.10, "endpoint_mm": 0.10, "endpoint_deg": 0.05, "coverage": 0.5}


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--hall", type=Path, required=True)
    ap.add_argument("--private", type=Path, required=True)
    ap.add_argument("--poses", type=Path, required=True, help="replay folder holding dataN/poses.csv")
    ap.add_argument("--out", type=Path, required=True)
    a = ap.parse_args()
    os.environ["HE_ROT_MAGNETS"] = "corrected"
    for p in ("scripts/he_rot_20261201/session", "scripts/he_rot_20261201", "scripts", "src", "tools/cbct_bridge"):
        sys.path.insert(0, str(a.hall / p))
    import pandas as pd
    import session_common as sc
    import track_session as ts
    from hall_model import rotation_error_deg
    from run_analysis import moved_point

    session = a.hall / "results/he_rot_20261201_corrected/session"
    ct = json.loads((session / "ct_session.json").read_text())
    center = np.array(ct["reference_point_c_lps_mm"])
    pairs = pd.read_csv(session / "pairing_matrix.csv")
    adopted_plateaus = pd.read_csv(session / "tracking/plateaus.csv")
    a.out.mkdir(parents=True, exist_ok=True)
    rows, summary, endpoint = [], [], []
    for name, (scan, end, log) in ts.SETUP.items():
        d = pd.read_csv(a.poses / name / "poses.csv")
        offset, ppm = ts.hdmm_clock(pairs, name, log)
        _, ht, hx, _ = sc.hdmm(a.private, log)
        tt = (ht - offset) / (1 + ppm * 1e-6)
        ref = adopted_plateaus[(adopted_plateaus.recording == name) & (adopted_plateaus.variant == "per_recording")
                               & (adopted_plateaus.method == "joint_6dof")].sort_values("plateau")
        stops = list(zip(ref.t0_s, ref.t1_s))
        zero = np.median(hx[(tt > stops[0][0]) & (tt < stops[0][1])], 0)
        marker = np.array(ct["reflector"][scan]["disc_center_lps_mm"])
        poses = {}
        for k, (u, v) in enumerate(stops):
            inside = (d.t_s >= u) & (d.t_s <= v)
            m = (tt > u) & (tt < v)
            hd = np.median(hx[m], 0) - zero if m.sum() >= 5 else np.full(3, np.nan)
            for method in ("adopted", "dynamic"):
                ok = inside & (d[f"{method}_valid"] == 1)
                cov = float(ok.sum() / max(inside.sum(), 1))
                if ok.sum():
                    p = np.median(d.loc[ok, [f"{method}_{c}" for c in ("tx", "ty", "tz", "rx", "ry", "rz")]].to_numpy(), 0)
                    e = moved_point(p, marker, center) - marker - hd
                    err = float(np.linalg.norm(e))
                else:
                    p, err = np.full(6, np.nan), np.nan
                poses[k, method] = p
                rows.append({"recording": name, "plateau": k, "method": method, "coverage": cov, "frames": int(ok.sum()),
                             "hdmm_displacement_mm": float(np.linalg.norm(hd)), "hdmm_error_mm": err})
        last = len(stops) - 1
        if end and name == "data3":
            q = json.loads((a.hall / "results/he_rot_20261201/ct/ct_reference.json").read_text())["primary_printed_frame"]
            truth = np.r_[q["translation_lps_mm"], np.radians(q["rotation_vector_lps_deg"])]
            for method in ("adopted", "dynamic"):
                p = poses[last, method]
                endpoint.append({"recording": name, "method": method, "translation_error_mm": float(np.linalg.norm(p[:3] - truth[:3])),
                                 "rotation_error_deg": rotation_error_deg(p, truth)})
    r = pd.DataFrame(rows)
    r.to_csv(a.out / "plateau_scores.csv", index=False)
    rms = lambda x: float(np.sqrt(np.nanmean(np.asarray(x) ** 2)))
    verdict = {}
    for name, g in r[r.plateau > 0].groupby("recording"):
        for label in ("all", "without_last_of_data3"):
            q = g if label == "all" or name != "data3" else g[g.plateau < g.plateau.max()]
            ad, dy = q[q.method == "adopted"].set_index("plateau"), q[q.method == "dynamic"].set_index("plateau")
            uncovered = [int(k) for k in dy.index if dy.coverage[k] < MARGIN["coverage"] and ad.coverage[k] >= MARGIN["coverage"]]
            both = [k for k in dy.index if k not in uncovered and np.isfinite(dy.hdmm_error_mm[k]) and np.isfinite(ad.hdmm_error_mm[k])]
            d_rms = rms(dy.hdmm_error_mm[both]) - rms(ad.hdmm_error_mm[both])
            d_max = float(np.max(dy.hdmm_error_mm[both] - ad.hdmm_error_mm[both])) if both else np.nan
            summary.append({"recording": name, "plateaus": label, "n_scored": len(both), "coverage_failures": uncovered,
                            "adopted_mask_rms_mm": rms(ad.hdmm_error_mm[both]), "dynamic_rms_mm": rms(dy.hdmm_error_mm[both]),
                            "delta_rms_mm": d_rms, "max_plateau_delta_mm": d_max,
                            "pass_accuracy": bool(d_rms <= MARGIN["rms_mm"] and d_max <= MARGIN["plateau_mm"]),
                            "pass_coverage": not uncovered})
    e = pd.DataFrame(endpoint)
    if len(e):
        ad, dy = e[e.method == "adopted"].iloc[0], e[e.method == "dynamic"].iloc[0]
        verdict["data3_endpoint"] = {"adopted_mask": ad.to_dict(), "dynamic": dy.to_dict(),
                                     "delta_mm": dy.translation_error_mm - ad.translation_error_mm,
                                     "delta_deg": dy.rotation_error_deg - ad.rotation_error_deg,
                                     "pass": bool(dy.translation_error_mm - ad.translation_error_mm <= MARGIN["endpoint_mm"]
                                                  and dy.rotation_error_deg - ad.rotation_error_deg <= MARGIN["endpoint_deg"])}
    verdict["plateaus"] = summary
    verdict["margins"] = MARGIN
    verdict["status"] = "provisional; Codex acceptance reserved"
    (a.out / "reference_scores.json").write_text(json.dumps(verdict, indent=1, default=float) + "\n")
    print(json.dumps(verdict, indent=1, default=float))


if __name__ == "__main__":
    main()
