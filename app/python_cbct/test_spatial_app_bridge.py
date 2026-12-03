"""Fail-closed checks for the driver's spatially constrained detector bridge (synthetic only)."""
import json
import shutil
import subprocess
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import spatial_app_bridge as bridge  # noqa: E402

REGIONS = HERE / "region_configs" / "rotation_stage_20261201.json"


def test_shipped_sources_match_recorded_digests():
    assert bridge.verify_sources() == bridge.VENDORED_SHA256


def test_modified_or_missing_source_is_refused(tmp_path):
    for name in bridge.VENDORED_SHA256:
        shutil.copy(HERE / name, tmp_path / name)
    bridge.verify_sources(tmp_path)
    with open(tmp_path / "grid_pose.py", "ab") as fd:
        fd.write(b"\n")
    with pytest.raises(RuntimeError, match="grid_pose.py has SHA-256"):
        bridge.verify_sources(tmp_path)
    (tmp_path / "grid_pose.py").unlink()
    with pytest.raises(RuntimeError, match="missing"):
        bridge.verify_sources(tmp_path)


def cli(*args):
    return subprocess.run([sys.executable, str(HERE / "cbct_detect.py"), "scan.zip", "--output", "out", *args],
                          capture_output=True, text=True, cwd=HERE)


def test_spatial_requires_explicit_regions_and_regions_require_spatial():
    missing = cli("--detector-variant", "spatial")
    assert missing.returncode == 2 and "--regions is required" in missing.stderr
    misplaced = cli("--detector-variant", "optimized", "--regions", str(REGIONS))
    assert misplaced.returncode == 2 and "only to --detector-variant spatial" in misplaced.stderr
    assert "spatial" in cli("--help").stdout


def test_region_file_is_validated_before_any_scan_is_read(tmp_path):
    with pytest.raises(FileNotFoundError):
        bridge.run(tmp_path / "no_scan", tmp_path / "absent.json", tmp_path / "out")
    wrong = tmp_path / "wrong.json"
    wrong.write_text(json.dumps({"format": "something_else"}))
    with pytest.raises(ValueError, match="format"):
        bridge.run(tmp_path / "no_scan", wrong, tmp_path / "out")
    half = tmp_path / "half.json"
    config = json.loads(REGIONS.read_text())
    config["depth_method"] = "half_max"
    half.write_text(json.dumps(config))
    with pytest.raises(ValueError, match="half-maximum"):
        bridge.run(tmp_path / "no_scan", half, tmp_path / "out")
    assert not (tmp_path / "out").exists()


def report(**magnet):
    arrays = [{"kind": "array", "name": f"array_{t}", "site_order": "firmware_index"}
              for t in ("left", "right", "superior")]
    magnets = [{"kind": "magnet", "name": f"magnet_{t}", "clear_of_region_boundary_6mm": True}
               for t in ("left", "right", "superior")]
    magnets[0].update(magnet)
    return {"detector": bridge.EXPECTED_DETECTOR, "status": "unreviewed", "failures": {},
            "objects": arrays + magnets}


def test_blockers_cover_boundary_order_status_and_detector():
    assert bridge.blockers(report()) == []
    assert "6 mm" in bridge.blockers(report(clear_of_region_boundary_6mm=False))[0]
    assert bridge.blockers(report(clear_of_region_boundary_6mm=None))
    r = report()
    r["objects"][0]["site_order"] = "detector"
    assert "firmware order" in bridge.blockers(r)[0]
    r = report()
    r.update(status="incomplete_detection", failures={"magnets.left": []})
    assert "magnets.left" in bridge.blockers(r)[0]
    r = report()
    r["detector"] = "other"
    assert bridge.blockers(r)
