"""Constrained 4x4 receiver-board pose from CT chip centroids.

The KiCad board fixes a planar 4x4 lattice at 4.5 mm pitch. Given a seed, this
measures each chip's own intensity centroid, fits the rigid lattice to the chips
that were seen directly, and labels every firmware site ``direct`` or
``inferred``. An inferred site is a lattice prediction, never a measurement.

Known limits from the synthetic phantom (tests/test_cbct_spatial_regions.py): the
depth centroid sits 0.17 to 0.23 mm toward the PCB because board density enters the
weighting, and a chip displaced by d appears displaced by about 0.35 d to 0.4 d,
so ``max_residual_mm`` = 0.6 flags true displacements of about 2 mm. The package
centroid is also not the Hall element. Treat site depth as uncertain by 0.4 mm.
"""
from __future__ import annotations

import numpy as np
from scipy import ndimage as ndi

PITCH_MM = 4.5
JST_DISTANCE_MM = 42.28          # KiCad chip-array centre to connector row
# Documented mounting, checked against the CT by the two evidence functions below.
JST_PRIOR = {"superior": (-1.0, 0.0, 0.0), "left": (0.0, 0.0, -1.0), "right": (0.0, 0.0, -1.0)}
FACE_PRIOR = {"superior": (2, -1.0), "left": (0, -1.0), "right": (0, 1.0)}
# Firmware index i = 4*column + row; columns along board right, rows along board up (away from JST).
LATTICE = np.array([[PITCH_MM * (c - 1.5), PITCH_MM * (r - 1.5), 0.0]
                    for c in range(4) for r in range(4)])


def fit_rigid(local, world):
    """Proper rotation R and t with world ~ local @ R.T + t."""
    a, b = local.mean(0), world.mean(0)
    u, _, vt = np.linalg.svd((local - a).T @ (world - b))
    r = vt.T @ np.diag([1, 1, np.sign(np.linalg.det(vt.T @ u.T))]) @ u.T
    return r, b - r @ a


def sample(volume, affine_lps, points, order=1, cval=-1000.0):
    inv = np.linalg.inv(affine_lps)
    q = np.asarray(points, float)
    ijk = q.reshape(-1, 3) @ inv[:3, :3].T + inv[:3, 3]
    return ndi.map_coordinates(volume, ijk.T, order=order, cval=cval).reshape(q.shape[:-1])


def initial_frame(points, normal, board):
    """Right/up/normal axes (columns) from a seed lattice and the mounting prior."""
    points = np.asarray(points, float)
    n = np.asarray(normal, float) / np.linalg.norm(normal)
    axis, sign = FACE_PRIOR[board]
    if abs(n[axis]) < 0.5:
        raise ValueError(f"{board}: board plane contradicts the documented mounting")
    n = n if n[axis] * sign > 0 else -n
    prior = -np.asarray(JST_PRIOR[board])
    # nearest-neighbour differences give the lattice directions
    diff = points[None] - points[:, None]
    length = np.linalg.norm(diff, axis=2)
    steps = diff[(length > 3.6) & (length < 5.4)]
    along = steps[(steps @ prior) / np.linalg.norm(steps, axis=1) > 0.8]
    if len(along) < 6:
        raise ValueError(f"{board}: seed lattice is not aligned with the JST direction")
    up = along.mean(0)
    up -= (up @ n) * n
    up /= np.linalg.norm(up)
    return np.column_stack([np.cross(up, n), up, n])


def fit_board(volume, affine_lps, seed_points, seed_normal, board, threshold,
              max_residual_mm=0.6, min_direct=10, iterations=5, depth_method="weighted"):
    """``depth_method``: "weighted" is the original estimator used for the December 1 geometry.
    "half_max" replaces each direct chip's depth by the centroid of its normal profile above
    half of the peak-to-air range, which board density does not reach.
    """
    if depth_method not in ("weighted", "half_max"):
        raise ValueError("depth_method must be weighted or half_max")
    frame = initial_frame(seed_points, seed_normal, board)
    center = np.asarray(seed_points, float).mean(0)
    g = np.arange(-1.9, 1.91, 0.2)
    h = np.arange(-1.4, 1.41, 0.2)
    patch = np.stack(np.meshgrid(g, g, h, indexing="ij"), -1)
    taper = np.exp(-(patch[..., 0] ** 2 + patch[..., 1] ** 2) / (2 * 1.2 ** 2))
    for _ in range(iterations):
        nodes = center + LATTICE @ frame.T
        measured, peaks = [], []
        for node in nodes:
            v = sample(volume, affine_lps, node + patch @ frame.T)
            peaks.append(float(v.max()))
            w = np.clip(v - np.percentile(v, 30), 0, None) * taper
            offset = (patch * w[..., None]).sum((0, 1, 2)) / max(w.sum(), 1e-9)
            measured.append(node + frame @ offset)
        measured = np.array(measured)
        direct = np.array(peaks) >= threshold
        for _ in range(6):
            if direct.sum() < min_direct:
                raise ValueError(f"{board}: only {int(direct.sum())} directly supported chips")
            r, t = fit_rigid(LATTICE[direct], measured[direct])
            residual = np.linalg.norm(LATTICE @ r.T + t - measured, axis=1)
            updated = (np.array(peaks) >= threshold) & (residual <= max_residual_mm)
            if (updated == direct).all():
                break
            direct = updated
        frame, center = r, t
    if depth_method == "half_max":
        for _ in range(3):
            depth = half_max_depth(volume, affine_lps, center, frame)
            local = (measured - center) @ frame
            local[:, 2] = depth
            use = direct & np.isfinite(depth)
            if use.sum() < min_direct:
                raise ValueError(f"{board}: chip depth profiles are not usable")
            measured = center + local @ frame.T
            direct = use
            frame, center = fit_rigid(LATTICE[direct], measured[direct])
        residual = np.linalg.norm(center + LATTICE @ frame.T - measured, axis=1)
    fitted = center + LATTICE @ frame.T
    free = np.c_[LATTICE[direct][:, :2], np.ones(direct.sum())]
    lattice_fit = np.linalg.lstsq(free, measured[direct], rcond=None)[0]
    return {
        "center_lps_mm": center, "axes_right_up_normal": frame,
        "sites_lps_mm": fitted, "measured_lps_mm": measured, "direct": direct,
        "peak_hu": np.array(peaks), "residual_mm": residual,
        "rms_direct_mm": float(np.sqrt(np.mean(residual[direct] ** 2))),
        "free_pitch_mm": [float(np.linalg.norm(x)) * PITCH_MM for x in lattice_fit[:2]],
        "raw_to_lps": np.column_stack([-frame[:, 1], frame[:, 0], frame[:, 2]]),
    }


def half_max_depth(volume, affine_lps, center, frame, air=-1000.0):
    """Signed offset of each chip from the lattice plane along the normal (mm), NaN if truncated."""
    t = np.arange(-2.4, 2.41, 0.1)
    g = np.arange(-0.6, 0.61, 0.3)
    patch = np.stack(np.meshgrid(g, g, t, indexing="ij"), -1)
    out = np.full(len(LATTICE), np.nan)
    for i, site in enumerate(LATTICE):
        prof = sample(volume, affine_lps, center + (site + patch) @ frame.T).mean((0, 1))
        w = np.clip(prof - 0.5 * (prof.max() + air), 0, None)
        k = int(np.argmax(prof))                                   # keep the lobe that holds the peak
        lo, hi = k, k
        while lo > 0 and w[lo - 1] > 0:
            lo -= 1
        while hi < len(t) - 1 and w[hi + 1] > 0:
            hi += 1
        if lo > 0 and hi < len(t) - 1:
            out[i] = float((t[lo:hi + 1] * w[lo:hi + 1]).sum() / w[lo:hi + 1].sum())
    return out


def connector_evidence(volume, affine_lps, pose, threshold):
    """Dense-material area at the expected JST row on each side of the chip array."""
    c, f = pose["center_lps_mm"], pose["axes_right_up_normal"]
    grid = np.stack(np.meshgrid(np.arange(-16, 16.1, .5), np.arange(-5, 5.1, .5),
                                np.arange(-4, 6.1, .5), indexing="ij"), -1)
    out = {}
    for name, sign in (("toward_prior_jst", -1.0), ("opposite", 1.0)):
        p = c + (grid + [0, sign * JST_DISTANCE_MM, 0]) @ f.T
        out[name] = float((sample(volume, affine_lps, p) > threshold).mean())
    return out


def face_evidence(volume, affine_lps, pose):
    """Depth (mm, + along the assumed chip normal) of chip sites minus bare-board sites."""
    c, f = pose["center_lps_mm"], pose["axes_right_up_normal"]
    t = np.arange(-4, 4.01, 0.2)

    def depth(xy):
        p = c + np.stack([np.broadcast_to([*q, 0.0], (len(t), 3)) for q in xy]) @ f.T + t[:, None] * f[:, 2]
        prof = sample(volume, affine_lps, p).mean(0)
        w = np.clip(prof - 0.5 * (prof.max() + prof.min()), 0, None)
        return float((t * w).sum() / w.sum())
    chips = LATTICE[:, :2]
    bare = [(x, y) for x in (-4.5, 0, 4.5) for y in (-4.5, 0, 4.5)]
    return depth(chips) - depth(bare)
