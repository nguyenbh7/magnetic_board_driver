"""Synthetic checks for spatial CT regions and constrained 4x4 board pose.

Ported from HE 6c8aca9 tests/test_cbct_spatial_regions.py; only the import paths differ.
"""
import copy
import json
import sys
from pathlib import Path

import numpy as np
import pytest
from scipy.spatial.transform import Rotation

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))
from grid_pose import LATTICE, connector_evidence, fit_board  # noqa: E402
from spatial_regions import (AIR, bounds, contains, crop_to_region, load_config,  # noqa: E402
                             outline_2d, validate_config, validate_shape)

CONFIGS = sorted((ROOT / "region_configs").glob("*.json"))
TILT = Rotation.from_euler("xyz", [10, -20, 30], degrees=True).as_matrix()
SHAPES = [
    {"shape": "box", "min": [-3, -2, -1], "max": [3, 2, 1]},
    {"shape": "sphere", "center": [1, 2, 3], "radius": 4},
    {"shape": "oriented_box", "center": [1, -1, 2], "axes": TILT.T.tolist(), "half_sizes": [5, 2, 1]},
    {"shape": "cylinder", "start": [0, 0, 0], "end": [6, 6, 3], "radius": 2},
]
VOLUMES = [6 * 4 * 2, 4 / 3 * np.pi * 64, 10 * 4 * 2, np.pi * 4 * 9]


@pytest.mark.parametrize("path", CONFIGS, ids=lambda p: p.stem)
def test_shipped_configs_validate(path):
    load_config(path)


@pytest.mark.parametrize("shape,volume", list(zip(SHAPES, VOLUMES)), ids=lambda x: x["shape"] if isinstance(x, dict) else "")
def test_shape_volume_and_bounds(shape, volume):
    validate_shape(shape)
    lo, hi = bounds(shape)
    p = np.random.default_rng(1).uniform(lo - 1, hi + 1, (400000, 3))
    inside = contains(shape, p)
    assert inside.mean() * np.prod(hi - lo + 2) == pytest.approx(volume, rel=0.03)
    assert ((p[inside] >= lo) & (p[inside] <= hi)).all()
    # bounds are tight: sampled extent reaches within 0.4 mm on every axis
    assert (p[inside].min(0) - lo < 0.4).all() and (hi - p[inside].max(0) < 0.4).all()
    assert outline_2d(shape, 2).shape[1] == 2


@pytest.mark.parametrize("change", [
    lambda c: c.update(coordinate_frame="voxel"), lambda c: c.update(units="cm"),
    lambda c: c.update(provenance=" "), lambda c: c["boards"].pop("left"),
    lambda c: c.update(extra=1), lambda c: c["thresholds"].update(board_hu=float("nan")),
    lambda c: c["boards"]["left"]["include"][0].update(min=[999, 0, 0]),
    lambda c: c["exclude"].append({"shape": "cylinder", "start": [0, 0, 0], "end": [0, 0, 0], "radius": 1})])
def test_bad_configs_are_rejected(change):
    c = copy.deepcopy(json.loads(CONFIGS[-1].read_text()))
    change(c)
    with pytest.raises(ValueError):
        validate_config(c)


def phantom(rng, missing=(), shift=None, board="right"):
    """Oblique anisotropic grid holding a 16-chip board, its connector row and a bright stage block."""
    spacing = np.array([0.5, 0.45, 0.6])
    obliq = Rotation.from_euler("z", 0.4, degrees=True).as_matrix()
    affine = np.eye(4)
    affine[:3, :3] = obliq * spacing
    affine[:3, 3] = [-25, -40, -70]
    shape = (110, 180, 170)
    ijk = np.moveaxis(np.indices(shape), 0, -1)
    xyz = ijk @ affine[:3, :3].T + affine[:3, 3]
    normal = np.array([1.0, -0.03, 0.02]) / np.linalg.norm([1.0, -0.03, 0.02])
    up = np.array([0.0, 0.0, 1.0]) - normal * normal[2]
    up /= np.linalg.norm(up)
    frame = np.column_stack([np.cross(up, normal), up, normal])
    center = np.array([0.3, 0.2, 0.1])
    local = (xyz - center) @ frame
    vol = np.full(shape, AIR, np.float32)
    vol[(np.abs(local[..., 0]) < 21) & (local[..., 1] < 15) & (local[..., 1] > -45) & (np.abs(local[..., 2] + 1.2) < .8)] = 400
    for i, site in enumerate(LATTICE):
        if i in missing:
            continue
        s = site + (shift or {}).get(i, 0)
        vol[(np.abs(local[..., :2] - s[:2]) < 1.5).all(-1) & (np.abs(local[..., 2]) < 0.6)] = 4800
    vol[(np.abs(local[..., 0]) < 12) & (np.abs(local[..., 1] + 42.28) < 3) & (np.abs(local[..., 2]) < 2)] = 4000
    vol += rng.normal(0, 40, shape).astype(np.float32)
    return vol, affine, center, frame


def test_grid_pose_recovers_position_axes_and_firmware_order():
    vol, affine, center, frame = phantom(np.random.default_rng(0))
    seed = np.random.default_rng(2).permutation(center + LATTICE @ frame.T + [0.2, 0.3, -0.2])
    fit = fit_board(vol, affine, seed, -frame[:, 2], "right", 2300)   # unsigned normal, unordered seed
    assert fit["direct"].all()
    error = (fit["sites_lps_mm"] - (center + LATTICE @ frame.T)) @ frame
    assert np.abs(error[:, :2]).max() < 0.15
    # Known limitation: board density under the chips pulls the depth centroid toward the PCB.
    assert (error[:, 2] > -0.3).all() and (error[:, 2] < 0.05).all()
    assert np.degrees(np.arccos(np.clip((np.trace(fit["axes_right_up_normal"].T @ frame) - 1) / 2, -1, 1))) < 0.7
    assert np.linalg.det(fit["raw_to_lps"]) == pytest.approx(1)
    jst = connector_evidence(vol, affine, fit, 2300)
    assert jst["toward_prior_jst"] > 10 * max(jst["opposite"], 1e-3)


def test_obscured_and_displaced_chips_are_inferred_not_measured():
    vol, affine, center, frame = phantom(np.random.default_rng(0), missing=(3, 9), shift={14: np.array([2.2, 0, 0])})
    fit = fit_board(vol, affine, center + LATTICE @ frame.T, frame[:, 2], "right", 2300)
    assert set(np.flatnonzero(~fit["direct"])) == {3, 9, 14}
    truth = center + LATTICE @ frame.T
    assert np.linalg.norm(fit["sites_lps_mm"] - truth, axis=1).max() < 0.35


def test_too_few_chips_fails_closed():
    vol, affine, center, frame = phantom(np.random.default_rng(0), missing=range(9))
    with pytest.raises(ValueError, match="directly supported"):
        fit_board(vol, affine, center + LATTICE @ frame.T, frame[:, 2], "right", 2300)


def test_crop_blanks_exclusions_and_preserves_lps():
    vol, affine, center, _ = phantom(np.random.default_rng(0))
    region = {"include": [{"shape": "box", "min": [-12, -14, -12], "max": [10, 14, 12]}]}
    config = {"boards": {"right": region}, "exclude": [{"shape": "sphere", "center": [0, 0, 8], "radius": 3}]}
    crop, local, inside = crop_to_region(vol, affine, config, "boards", "right")
    assert (crop[~inside] == AIR).all()
    ijk = np.array([20, 25, 18])
    p = local[:3, :3] @ ijk + local[:3, 3]
    back = np.rint(np.linalg.inv(affine) @ np.r_[p, 1])[:3].astype(int)
    assert inside[tuple(ijk)] and crop[tuple(ijk)] == vol[tuple(back)]
    assert not inside[tuple(np.rint(np.linalg.inv(local) @ [0, 0, 8, 1])[:3].astype(int))]
    with pytest.raises(ValueError, match="outside the scan"):
        crop_to_region(vol, affine, {"boards": {"right": {"include": [
            {"shape": "box", "min": [900, 0, 0], "max": [910, 5, 5]}]}}}, "boards", "right")
