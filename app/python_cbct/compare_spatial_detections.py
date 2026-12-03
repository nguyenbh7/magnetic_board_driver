"""Compare two spatial detector outputs (``detections.json``) object by object.

Used for archive acceptance: the driver's spatially constrained path against
frozen HE reference outputs of the same code. Sites are compared index to
index in firmware order, so a reordering counts as a difference. Prints JSON;
exit status 1 if any difference exceeds ``--tolerance-mm`` or any label,
count or status differs. Reads only the two JSON files; no scan data.

  python compare_spatial_detections.py NEW.json REFERENCE.json [--tolerance-mm 0.01]
"""
from __future__ import annotations

import argparse
import json
import math
import sys
from pathlib import Path


def _max_distance(a, b):
    if len(a) != len(b):
        return math.inf
    return max((math.dist(p, q) for p, q in zip(a, b)), default=0.0)


def _axis_degrees(a, b):
    dot = abs(sum(x * y for x, y in zip(a, b))) / (math.hypot(*a) * math.hypot(*b))
    return math.degrees(math.acos(min(1.0, dot)))


def compare(new, reference, tolerance_mm=0.01):
    rows, problems = {}, []
    if new.get("status") != reference.get("status"):
        problems.append(f"status {new.get('status')} != {reference.get('status')}")
    if new.get("counts") != reference.get("counts"):
        problems.append(f"counts {new.get('counts')} != {reference.get('counts')}")
    ours = {o["name"]: o for o in new["objects"]}
    theirs = {o["name"]: o for o in reference["objects"]}
    if set(ours) != set(theirs):
        problems.append(f"objects {sorted(ours)} != {sorted(theirs)}")
    for name in sorted(set(ours) & set(theirs)):
        o, r = ours[name], theirs[name]
        row = {"center_mm": math.dist(o["center_lps_mm"], r["center_lps_mm"])}
        if o["kind"] == "array":
            row["sites_max_mm"] = _max_distance(o["chip_grid_lps_mm"], r["chip_grid_lps_mm"])
            row["measured_max_mm"] = _max_distance(o["chip_measured_lps_mm"], r["chip_measured_lps_mm"])
            row["normal_deg"] = _axis_degrees(o["board_normal_lps"], r["board_normal_lps"])
            row["provenance_equal"] = o["chip_provenance"] == r["chip_provenance"]
            row["site_order"] = o.get("site_order")
            row["jst_delta"] = max(abs(o["jst_dense_fraction"][k] - r["jst_dense_fraction"][k])
                                   for k in ("toward_prior_jst", "opposite"))
            if not row["provenance_equal"]:
                problems.append(f"{name}: chip provenance differs")
            if row["site_order"] != "firmware_index":
                problems.append(f"{name}: site order {row['site_order']}")
            worst = max(row["center_mm"], row["sites_max_mm"], row["measured_max_mm"])
        else:
            row["axis_deg"] = _axis_degrees(o["unsigned_axis_lps"], r["unsigned_axis_lps"])
            row["clear_equal"] = o["clear_of_region_boundary_6mm"] == r["clear_of_region_boundary_6mm"]
            if not row["clear_equal"]:
                problems.append(f"{name}: boundary flag differs")
            worst = row["center_mm"]
        row["worst_mm"] = worst
        if not worst <= tolerance_mm:
            problems.append(f"{name}: {worst:.6f} mm exceeds {tolerance_mm} mm")
        rows[name] = row
    worst = max((r["worst_mm"] for r in rows.values()), default=math.inf)
    return {"pass": not problems, "worst_mm": worst, "tolerance_mm": tolerance_mm,
            "problems": problems, "objects": rows}


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("new", type=Path)
    ap.add_argument("reference", type=Path)
    ap.add_argument("--tolerance-mm", type=float, default=0.01)
    a = ap.parse_args()
    result = compare(json.loads(a.new.read_text(encoding="utf-8")),
                     json.loads(a.reference.read_text(encoding="utf-8")), a.tolerance_mm)
    print(json.dumps(result, indent=1))
    sys.exit(0 if result["pass"] else 1)


if __name__ == "__main__":
    main()
