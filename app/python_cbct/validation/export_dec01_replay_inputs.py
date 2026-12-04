"""Export the frozen December 1 inputs for the dynamic channel masking replay.

Runs the adopted Hall analysis code (pinned worktree at 6c8aca9) with the
corrected magnet configuration and writes, per recording, into a PRIVATE folder:

  <name>.profile.json   Rust RigidProfile: PRE CT geometry of the session analysis,
                        per-recording calibration (the adopted ``calibrate`` call)
                        and the measured post-session background per channel
  <name>.frame_ids.u32  matched frame identifiers (little endian)
  <name>.adopted_valid.u8, <name>.adopted_branch.i8
                        adopted ``hall_model.validity`` mask and branch, frames x 144
                        in (board, sensor, axis) order
  manifest.json         intervals, calibration checks against the frozen table, hashes

Nothing is refitted beyond the adopted calibration, nothing is scored, and the
adopted results are not modified. Usage (Hall venv python):

  python -I export_dec01_replay_inputs.py --hall <hall worktree> --private <hall>/data/private --out <private folder>
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys
from pathlib import Path

import numpy as np

MAX_RMSE_FACTOR = 3.0   # pose acceptance: 3 x the in-sample PRE calibration RMSE (frozen before scoring)
BOUNDS = [40.0, 40.0, 40.0, 0.6, 0.6, 0.6]


def sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--hall", type=Path, required=True)
    ap.add_argument("--private", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    a = ap.parse_args()
    os.environ["HE_ROT_MAGNETS"] = "corrected"
    for p in ("scripts/he_rot_20261201/session", "scripts/he_rot_20261201", "scripts", "src", "tools/cbct_bridge"):
        sys.path.insert(0, str(a.hall / p))
    import hall_model as hm
    import pandas as pd
    import session_common as sc
    import track_session as ts

    a.out.mkdir(parents=True, exist_ok=True)
    session = a.hall / "results/he_rot_20261201_corrected/session"
    ct = json.loads((session / "ct_session.json").read_text())
    frozen = pd.read_csv(session / "tracking/calibration.csv")
    geo = sc.geometry(a.private)
    center = np.array(ct["reference_point_c_lps_mm"])
    bg = np.median(hm.match_streams(sc.recording(a.private, "background")).field, 0)
    import subprocess
    head = subprocess.run(["git", "-C", str(a.hall), "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
    manifest = {"hall_head": head, "recordings": {},
                "background_median_raw_mt_shape": list(bg.shape), "magnet_mode": "corrected"}
    for name, (scan, _, _) in ts.SETUP.items():
        s = hm.match_streams(sc.recording(a.private, name))
        valid, reasons, branch = hm.validity(s)
        stops, _ = sc.stationary(s)
        pre = (s.t >= stops[0][0]) & (s.t <= stops[0][1])
        obs, ok = np.median(s.field[pre], 0), valid[pre].all(0)
        sites, raw, bsrc = ts.boards(geo, scan)
        mag, msrc = ts.magnets(geo, ct, scan, center)
        size = ts.dims(name)
        cal = ts.calibrate(obs, ok, bg, False, size, sites, raw, mag)
        br = np.linalg.norm(cal.vectors, axis=1)
        row = frozen[(frozen.recording == name) & (frozen.variant == "per_recording")].iloc[0]
        check = {"br_mt": br.tolist(), "frozen_br_mt": [row.br_left_mt, row.br_right_mt, row.br_superior_mt],
                 "max_abs_diff_mt": float(np.max(np.abs(br - [row.br_left_mt, row.br_right_mt, row.br_superior_mt]))),
                 "initial_rmse_mt": cal.rmse(), "frozen_initial_rmse_mt": float(row.initial_rmse_mt)}
        profile = {
            "name": f"HE-ROT 2026-12-01 {name} frozen replay (corrected magnets)",
            "coordinate_frame": "DICOM_LPS_mm",
            "origin_mm": center.tolist(),
            "boards": [{"raw_board_id": b, "sensors_mm": sites[16 * b:16 * b + 16].tolist(), "raw_to_world": raw[b].tolist(),
                        "background_mt": [0.0, 0.0, 0.0], "background_raw_mt": bg[b].tolist()} for b in range(3)],
            "magnets": [{"center_mm": mag[i].tolist(), "axis": (cal.vectors[i] / br[i]).tolist(),
                         "diameter_mm": size[i][0], "thickness_mm": size[i][1], "remanence_mt": float(br[i])} for i in range(3)],
            "initial_pose": [0.0] * 6,
            "lower_bounds": [-x for x in BOUNDS], "upper_bounds": BOUNDS,
            "max_rmse_mt": MAX_RMSE_FACTOR * cal.rmse(),
        }
        files = {"profile": a.out / f"{name}.profile.json", "frame_ids": a.out / f"{name}.frame_ids.u32",
                 "adopted_valid": a.out / f"{name}.adopted_valid.u8", "adopted_branch": a.out / f"{name}.adopted_branch.i8"}
        files["profile"].write_text(json.dumps(profile, indent=1))
        s.frame_id.astype("<u4").tofile(files["frame_ids"])
        valid.reshape(len(s.t), -1).astype(np.uint8).tofile(files["adopted_valid"])
        branch.reshape(len(s.t), -1).astype(np.int8).tofile(files["adopted_branch"])
        manifest["recordings"][name] = {
            "frames": int(len(s.t)), "initial_scan": scan, "board_geometry_source": bsrc, "magnet_geometry_source": msrc,
            "pre_interval_s": stops[0], "stationary_intervals_s": stops, "pre_channels": int(ok.sum()),
            "validity": reasons, "calibration_check": check,
            "files_sha256": {k: sha(v) for k, v in files.items()},
        }
        print(name, json.dumps(check))
    (a.out / "manifest.json").write_text(json.dumps(manifest, indent=1, default=lambda o: o.tolist() if hasattr(o, "tolist") else str(o)))


if __name__ == "__main__":
    main()
