"""Reusable inclusion/exclusion regions for CBCT geometry detection.

Every coordinate is DICOM LPS in millimetres, as written by SimpleITK/GDCM
for the CT series itself (+X patient left, +Y posterior, +Z superior). Nothing
is expressed in voxel indices, so one configuration can be reused for any scan
of the same physical setup whatever its matrix, spacing or obliquity.

Shapes
  box           {"shape":"box","min":[x,y,z],"max":[x,y,z]}            LPS-aligned
  oriented_box  {"shape":"oriented_box","center":[..],"axes":[[..],[..],[..]],
                 "half_sizes":[..]}                                     orthonormal axes
  cylinder      {"shape":"cylinder","start":[..],"end":[..],"radius":r} flat ends
  sphere        {"shape":"sphere","center":[..],"radius":r}

A target (board or magnet) is searched in the union of its ``include`` shapes
minus its own ``exclude`` shapes minus the global ``exclude`` shapes.
Regions decide only WHERE to look. They never supply coordinates.
"""
from __future__ import annotations

import hashlib
import json
from itertools import product
from pathlib import Path

import numpy as np

FORMAT = "gk_ct_spatial_regions_v1"
FRAME = "DICOM_LPS_mm"
TARGETS = ("left", "right", "superior")
AIR = -1000.0
_KEYS = {
    "box": {"min", "max"},
    "oriented_box": {"center", "axes", "half_sizes"},
    "cylinder": {"start", "end", "radius"},
    "sphere": {"center", "radius"},
}


def _vec(value, name):
    v = np.asarray(value, dtype=float)
    if v.shape != (3,) or not np.isfinite(v).all():
        raise ValueError(f"{name}: expected three finite numbers")
    return v


def validate_shape(shape, name="shape"):
    if not isinstance(shape, dict) or shape.get("shape") not in _KEYS:
        raise ValueError(f"{name}: shape must be one of {sorted(_KEYS)}")
    kind = shape["shape"]
    keys = set(shape) - {"shape", "label"}
    if keys != _KEYS[kind]:
        raise ValueError(f"{name}: {kind} needs exactly {sorted(_KEYS[kind])}, got {sorted(keys)}")
    if kind == "box":
        if not (_vec(shape["min"], name) < _vec(shape["max"], name)).all():
            raise ValueError(f"{name}: box min must be below max on every axis")
    elif kind == "oriented_box":
        _vec(shape["center"], name)
        axes = np.asarray(shape["axes"], dtype=float)
        if axes.shape != (3, 3) or not np.allclose(axes @ axes.T, np.eye(3), atol=1e-6):
            raise ValueError(f"{name}: axes must be three orthonormal row vectors")
        if not (_vec(shape["half_sizes"], name) > 0).all():
            raise ValueError(f"{name}: half_sizes must be positive")
    else:
        if not (np.isfinite(shape["radius"]) and shape["radius"] > 0):
            raise ValueError(f"{name}: radius must be positive")
        if kind == "sphere":
            _vec(shape["center"], name)
        elif np.linalg.norm(_vec(shape["end"], name) - _vec(shape["start"], name)) < 1e-6:
            raise ValueError(f"{name}: cylinder has no length")


def contains(shape, points):
    """Boolean mask of (..., 3) LPS points inside one shape."""
    p = np.asarray(points, dtype=float)
    kind = shape["shape"]
    if kind == "box":
        return ((p >= np.asarray(shape["min"])) & (p <= np.asarray(shape["max"]))).all(-1)
    if kind == "oriented_box":
        local = (p - np.asarray(shape["center"])) @ np.asarray(shape["axes"], dtype=float).T
        return (np.abs(local) <= np.asarray(shape["half_sizes"])).all(-1)
    if kind == "sphere":
        return np.sum((p - np.asarray(shape["center"])) ** 2, -1) <= shape["radius"] ** 2
    start = np.asarray(shape["start"], dtype=float)
    axis = np.asarray(shape["end"], dtype=float) - start
    length = np.linalg.norm(axis)
    axis /= length
    d = p - start
    along = d @ axis
    radial2 = np.sum(d ** 2, -1) - along ** 2
    return (along >= 0) & (along <= length) & (radial2 <= shape["radius"] ** 2)


def bounds(shape):
    """LPS-aligned (min, max) enclosing one shape."""
    kind = shape["shape"]
    if kind == "box":
        return np.asarray(shape["min"], float), np.asarray(shape["max"], float)
    if kind == "sphere":
        c = np.asarray(shape["center"], float)
        return c - shape["radius"], c + shape["radius"]
    if kind == "oriented_box":
        c = np.asarray(shape["center"], float)
        reach = np.abs(np.asarray(shape["axes"], float)).T @ np.asarray(shape["half_sizes"], float)
        return c - reach, c + reach
    ends = np.array([shape["start"], shape["end"]], float)
    axis = ends[1] - ends[0]
    axis /= np.linalg.norm(axis)
    reach = shape["radius"] * np.sqrt(np.clip(1 - axis ** 2, 0, None))
    return ends.min(0) - reach, ends.max(0) + reach


def validate_config(config):
    if not isinstance(config, dict) or config.get("format") != FORMAT:
        raise ValueError(f"region config format must be {FORMAT}")
    if config.get("coordinate_frame") != FRAME or config.get("units") != "mm":
        raise ValueError(f"regions must be declared in {FRAME} with units mm")
    allowed = {"format", "coordinate_frame", "units", "name", "provenance", "thresholds",
               "boards", "magnets", "exclude", "depth_method"}
    if set(config) - allowed:
        raise ValueError(f"unknown region config keys {sorted(set(config) - allowed)}")
    if not str(config.get("provenance", "")).strip():
        raise ValueError("region provenance is required")
    thresholds = config.get("thresholds", {})
    if set(thresholds) != {"board_hu", "magnet_hu"} or not all(
            np.isfinite(v) for v in thresholds.values()):
        raise ValueError("thresholds needs finite board_hu and magnet_hu")
    if config.get("depth_method", "weighted") not in ("weighted", "half_max"):
        raise ValueError("depth_method must be weighted or half_max")
    for group in ("boards", "magnets"):
        section = config.get(group, {})
        if set(section) != set(TARGETS):
            raise ValueError(f"{group} needs exactly {list(TARGETS)}")
        for target, region in section.items():
            if set(region) - {"include", "exclude"} or not region.get("include"):
                raise ValueError(f"{group}.{target}: include shapes required")
            for key in ("include", "exclude"):
                for i, shape in enumerate(region.get(key, [])):
                    validate_shape(shape, f"{group}.{target}.{key}[{i}]")
    for i, shape in enumerate(config.get("exclude", [])):
        validate_shape(shape, f"exclude[{i}]")
    return config


def load_config(path):
    raw = Path(path).read_bytes()
    return validate_config(json.loads(raw)), hashlib.sha256(raw).hexdigest()


def region_contains(config, group, target, points):
    region = config[group][target]
    inside = np.zeros(np.asarray(points).shape[:-1], bool)
    for shape in region["include"]:
        inside |= contains(shape, points)
    for shape in [*region.get("exclude", []), *config.get("exclude", [])]:
        inside &= ~contains(shape, points)
    return inside


def crop_to_region(data, affine_lps, config, group, target, margin_mm=0.0):
    """Crop a volume (i,j,k) to one target's region and blank everything outside it.

    Returns (cropped copy, cropped voxel->LPS affine, inside mask).
    """
    affine = np.asarray(affine_lps, float)
    lows, highs = zip(*(bounds(s) for s in config[group][target]["include"]))
    lo, hi = np.min(lows, axis=0) - margin_mm, np.max(highs, axis=0) + margin_mm
    inverse = np.linalg.inv(affine)
    corners = np.array([[*c, 1.0] for c in product(*zip(lo, hi))]) @ inverse.T
    start = np.maximum(np.floor(corners[:, :3].min(0)).astype(int), 0)
    stop = np.minimum(np.ceil(corners[:, :3].max(0)).astype(int) + 1, data.shape)
    if (stop <= start).any():
        raise ValueError(f"{group}.{target}: region lies outside the scan")
    crop = np.array(data[tuple(slice(a, b) for a, b in zip(start, stop))], dtype=np.float32)
    local = affine.copy()
    local[:3, 3] = affine[:3, 3] + affine[:3, :3] @ start
    ijk = np.moveaxis(np.indices(crop.shape), 0, -1)
    inside = region_contains(config, group, target, ijk @ local[:3, :3].T + local[:3, 3])
    crop[~inside] = AIR
    return crop, local, inside


def outline_2d(shape, drop_axis, n=200):
    """Closed polygon (M,2) of a shape projected along one LPS axis, for QC plots."""
    from scipy.spatial import ConvexHull
    kind = shape["shape"]
    if kind == "box":
        pts = np.array(list(product(*zip(shape["min"], shape["max"]))), float)
    elif kind == "oriented_box":
        h = np.asarray(shape["half_sizes"], float)
        signs = np.array(list(product((-1, 1), repeat=3)), float)
        pts = np.asarray(shape["center"], float) + (signs * h) @ np.asarray(shape["axes"], float)
    elif kind == "sphere":
        g = np.linspace(0, 2 * np.pi, n)
        circle = np.zeros((n, 3))
        a, b = [k for k in range(3) if k != drop_axis]
        circle[:, a], circle[:, b] = np.cos(g), np.sin(g)
        pts = np.asarray(shape["center"], float) + shape["radius"] * circle
    else:
        s, e = np.asarray(shape["start"], float), np.asarray(shape["end"], float)
        axis = (e - s) / np.linalg.norm(e - s)
        helper = np.eye(3)[np.argmin(np.abs(axis))]
        u = np.cross(axis, helper)
        u /= np.linalg.norm(u)
        v = np.cross(axis, u)
        g = np.linspace(0, 2 * np.pi, n)[:, None]
        ring = shape["radius"] * (np.cos(g) * u + np.sin(g) * v)
        pts = np.r_[s + ring, e + ring]
    keep = [k for k in range(3) if k != drop_axis]
    q = pts[:, keep]
    hull = q[ConvexHull(q).vertices]
    return np.r_[hull, hull[:1]]
