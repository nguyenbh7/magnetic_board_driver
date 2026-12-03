"""Spatially constrained CBCT detector (offline research tool).

Runs the unchanged detector_core functions inside declared LPS regions, then
fits the KiCad 4x4 lattice to each receiver board. The unrestricted detector
(cbct_detect.py) is not modified.

Why fixed thresholds: the unrestricted detector scales its thresholds from the
99.5th percentile of the whole scan. A metal stage raises that percentile, so
boards and thin magnets fall below the derived thresholds and stage parts
outrank real magnets.

  python cbct_detect_spatial.py SCAN --regions region_configs/X.json --output DIR
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path

import numpy as np

from grid_pose import connector_evidence, face_evidence, fit_board
from spatial_regions import AIR, TARGETS, crop_to_region, load_config, outline_2d, region_contains

LPS_FROM_RAS = np.diag([-1.0, -1.0, 1.0, 1.0])
MAGNET_LEVELS = (3000.0, 3500.0, 4000.0, 4500.0)


def _image(crop, affine_lps):
    import torch
    import torchio as tio
    return tio.ScalarImage(tensor=torch.from_numpy(crop[None]), affine=LPS_FROM_RAS @ affine_lps)


def find_board(core, data, affine, config, target):
    threshold = float(config["thresholds"]["board_hu"])
    crop, local, _ = crop_to_region(data, affine, config, "boards", target)
    image = _image(crop, local)
    attempts = []
    found = core.find_arrays(image, expected=1, board_threshold=threshold, verbose=False)
    rejected = core.find_arrays.last_audit["rejected_candidates"]
    if found:
        seed, normal, method = found[0]["sensors_lps"], found[0]["normal_lps"], "board_outline"
        attempts.append({"method": method, "status": "seed"})
    else:
        attempts.append({"method": "board_outline", "status": "rejected",
                         "reasons": [r["reason"] for r in rejected]})
        from chip_grid_recovery import recover_grid
        seeds = [r["center_lps_mm"] for r in rejected] or [local[:3, :3] @ (np.array(crop.shape) / 2) + local[:3, 3]]
        best = None
        for level in (threshold, 0.65 * threshold):
            for s in seeds:
                trial = recover_grid(crop, LPS_FROM_RAS @ local, s, level)
                if trial["status"] == "strong_chip_grid_candidate" and (
                        best is None or trial["node_minus_interchip_contrast"] > best["node_minus_interchip_contrast"]):
                    best = trial
        if best is None:
            return {"status": "not_found", "attempts": attempts}
        seed, normal = best["chip_grid_lps_mm_not_firmware_order"], best["estimated_face_normal_lps"]
        method = "chip_lattice"
        attempts.append({"method": method, "status": "seed",
                         "contrast_hu": best["node_minus_interchip_contrast"]})
    try:
        pose = fit_board(crop, local, seed, normal, target, threshold,
                         depth_method=config.get("depth_method", "weighted"))
    except ValueError as error:
        attempts.append({"method": "lattice_fit", "status": "rejected", "reasons": [str(error)]})
        return {"status": "not_found", "attempts": attempts}
    # The connector row may lie outside the chip-search region: use the full scan.
    jst = connector_evidence(data, affine, pose, threshold)
    return {"status": "found", "seed_method": method, "attempts": attempts, "pose": pose,
            "jst_evidence": jst, "chip_face_minus_board_depth_mm": face_evidence(data, affine, pose)}


def find_magnet(core, data, affine, config, target):
    crop, local, inside = crop_to_region(data, affine, config, "magnets", target)
    image = _image(crop, local)
    size = (2.5, 20.0)
    per_level, primary, extra = [], None, 0
    for level in sorted({*MAGNET_LEVELS, float(config["thresholds"]["magnet_hu"])}):
        # min_peak_level=0 keeps the absolute threshold as the only density gate.
        found, _ = core.magnet_candidates(image, size=size, threshold=level, min_peak_level=0.0,
                                          min_solidity=0.6, max_elongation=4.0, verbose=False)
        found.sort(key=lambda f: -f["core_mm3"])
        if not found:
            continue
        per_level.append({"level_hu": level, "center_lps_mm": found[0]["center_lps"].tolist(),
                          "core_mm3": found[0]["core_mm3"], "volume_mm3": found[0]["volume_mm3"]})
        if level == config["thresholds"]["magnet_hu"]:
            primary, extra = found[0], len(found) - 1
    if primary is None:
        return {"status": "not_found", "levels": per_level}
    centers = np.array([p["center_lps_mm"] for p in per_level])
    ring = primary["center_lps"] + 6 * np.array(np.vstack([np.eye(3), -np.eye(3)]))
    return {"status": "found", "center_lps_mm": primary["center_lps"],
            "long_axis_lps": primary["axis_lps"], "apparent_dimensions_mm": primary["dims"],
            "core_mm3": primary["core_mm3"], "volume_mm3": primary["volume_mm3"],
            "other_candidates_in_region": extra, "levels": per_level,
            "center_spread_over_thresholds_mm": float(np.ptp(centers, axis=0).max()),
            "clear_of_region_boundary_6mm": bool(region_contains(config, "magnets", target, ring).all())}


def load_volume(scan):
    import detector_core as core
    image = core.load_scan(scan)
    return core, image.data[0].numpy().astype(np.float32), LPS_FROM_RAS @ np.asarray(image.affine, float)


def detect(scan, config, config_sha256, output):
    core, data, affine = load_volume(Path(scan))
    output = Path(output)
    output.mkdir(parents=True, exist_ok=True)
    boards = {t: find_board(core, data, affine, config, t) for t in TARGETS}
    magnets = {t: find_magnet(core, data, affine, config, t) for t in TARGETS}
    objects = []
    for t, b in boards.items():
        if b["status"] != "found":
            continue
        p = b["pose"]
        objects.append({
            "kind": "array", "name": f"array_{t}", "center_lps_mm": p["center_lps_mm"].tolist(),
            "chip_grid_lps_mm": p["sites_lps_mm"].tolist(), "site_order": "firmware_index",
            "chip_measured_lps_mm": p["measured_lps_mm"].tolist(),
            "chip_provenance": ["direct" if d else "inferred" for d in p["direct"]],
            "chip_residual_mm": p["residual_mm"].tolist(), "grid_shape": [4, 4],
            "grid_pitch_mm": [4.5, 4.5], "free_fit_pitch_mm": p["free_pitch_mm"],
            "grid_rms_mm": p["rms_direct_mm"],
            "board_normal_lps": p["axes_right_up_normal"][:, 2].tolist(),
            "raw_to_lps": p["raw_to_lps"].tolist(), "seed_method": b["seed_method"],
            "jst_dense_fraction": b["jst_evidence"],
            "chip_face_minus_board_depth_mm": b["chip_face_minus_board_depth_mm"]})
    for t, m in magnets.items():
        if m["status"] == "found":
            objects.append({
                "kind": "magnet", "name": f"magnet_{t}",
                "center_lps_mm": m["center_lps_mm"].tolist(),
                "unsigned_axis_lps": m["long_axis_lps"].tolist(),
                "axis_caveat": "long axis of the bloomed outline, not a verified cylinder axis",
                "apparent_dimensions_mm": m["apparent_dimensions_mm"].tolist(),
                **{k: m[k] for k in ("core_mm3", "volume_mm3", "levels", "other_candidates_in_region",
                                     "center_spread_over_thresholds_mm", "clear_of_region_boundary_6mm")}})
    counts = {k: sum(o["kind"] == k for o in objects) for k in ("array", "magnet")}
    result = {"format": "gk_cbct_detections_v1", "coordinate_frame": "DICOM_LPS_mm",
              "detector": "spatially_constrained_v1", "depth_method": config.get("depth_method", "weighted"), "region_config_name": config["name"],
              "region_config_sha256": config_sha256, "counts": {**counts, "bb": 0},
              "status": "unreviewed" if counts == {"array": 3, "magnet": 3} else "incomplete_detection",
              "requires_review": True,
              "failures": {f"{g}.{t}": v.get("attempts", v.get("levels")) for g, d in
                           (("boards", boards), ("magnets", magnets)) for t, v in d.items()
                           if v["status"] != "found"},
              "objects": objects}
    (output / "detections.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    draw_regions(data, affine, config, objects, output / "regions.png")
    return result


def draw_regions(data, affine, config, objects, path):
    import matplotlib
    matplotlib.use("Agg")
    import matplotlib.pyplot as plt
    names = "LPS"
    origin, step = affine[:3, 3], np.diag(affine)[:3]
    fig, axes = plt.subplots(1, 3, figsize=(19, 7.2))
    for drop, ax in zip((2, 1, 0), axes):
        a, b = [k for k in range(3) if k != drop]
        image = data.max(axis=drop)
        ext = [origin[a], origin[a] + step[a] * image.shape[0],
               origin[b], origin[b] + step[b] * image.shape[1]]
        ax.imshow(image.T, origin="lower", extent=ext, cmap="gray", vmin=0, vmax=5000)
        for group, color in (("boards", "tab:cyan"), ("magnets", "tab:orange")):
            for t in TARGETS:
                for s in config[group][t]["include"]:
                    ax.plot(*outline_2d(s, drop).T, color=color, lw=1.2)
        for s in config.get("exclude", []):
            ax.plot(*outline_2d(s, drop).T, color="red", lw=1.2, ls="--")
        for o in objects:
            if o["kind"] == "array":
                q = np.array(o["chip_grid_lps_mm"])
                d = np.array(o["chip_provenance"]) == "direct"
                ax.plot(q[d, a], q[d, b], ".", color="lime", ms=3)
                ax.plot(q[~d, a], q[~d, b], "x", color="magenta", ms=5)
            else:
                ax.plot(o["center_lps_mm"][a], o["center_lps_mm"][b], "+", color="yellow", ms=10)
        ax.set_xlabel(f"{names[a]} (mm)")
        ax.set_ylabel(f"{names[b]} (mm)")
        if 1 in (b,):
            ax.invert_yaxis()
    fig.suptitle("Regions and detections, approximate axis-aligned projection. Cyan board, orange magnet, "
                 "red dashed exclusion, green direct chip, magenta inferred chip, yellow magnet centre")
    fig.tight_layout()
    fig.savefig(path, dpi=90)
    plt.close(fig)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("scan", type=Path)
    ap.add_argument("--regions", type=Path, required=True)
    ap.add_argument("--output", type=Path, required=True)
    ap.add_argument("--depth-method", choices=("weighted", "half_max"),
                    help="override the configuration; default is the original weighted estimator")
    args = ap.parse_args()
    from cbct_detect import configure_speed_mode
    configure_speed_mode("optimized")
    config, digest = load_config(args.regions)
    if args.depth_method:
        config["depth_method"] = args.depth_method
    result = detect(args.scan, config, digest, args.output)
    print(result["counts"], result["status"], result["failures"] or "")
    if result["status"] != "unreviewed":
        raise SystemExit("Incomplete detection: review the region configuration and failures")


if __name__ == "__main__":
    main()
