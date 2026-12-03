"""Driver bridge for the vendored spatially constrained CBCT detector.

The three research modules (``spatial_regions.py``, ``grid_pose.py`` and
``cbct_detect_spatial.py``) are byte-identical copies from the HE repository.
This module, owned by the driver, refuses to run them unless their SHA-256
digests match the recorded values, adds the provenance and DICOM frame fields
the desktop importer requires, and never falls back to another detector.

Regions are mandatory and explicit. There is no default region file. The
half-maximum depth option is refused in the application.
"""
from __future__ import annotations

import hashlib
import json
from pathlib import Path
from time import perf_counter

HERE = Path(__file__).resolve().parent
HALL_SOURCE_REPOSITORY = "nguyenbh7/hall-effect-motion-tracking"
HALL_SOURCE_COMMIT = "6c8aca9076fb0304293a63dd2d2c26e243086b8d"
VENDORED_SHA256 = {
    "spatial_regions.py": "7abc0e22cad1584edd37c500985b8a1ed238bf7d34b6219e7535ba98ce335b8b",
    "grid_pose.py": "76fc5c321ad15c4828057602c3a9175d89c51366a3b3db3d7f222bc05af359ec",
    "cbct_detect_spatial.py": "102c3f25a556a1746df3b9a2eef4ace4623cac6086dfd0eabf841c0e4eea0735",
}
EXPECTED_DETECTOR = "spatially_constrained_v1"
BOUNDARY_RULE = ("Magnet within 6 mm of its region edge: the region may have missed a moved magnet "
                 "or a stage part. This is an error, not a note.")


def _digest(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def verify_sources(folder=HERE):
    """Return the vendored digests, or raise if any source differs from the record."""
    found = {}
    for name, expected in VENDORED_SHA256.items():
        path = Path(folder) / name
        if not path.is_file():
            raise RuntimeError(f"Spatial detector source missing: {path}. No fallback was performed.")
        actual = _digest(path)
        if actual != expected:
            raise RuntimeError(
                f"Spatial detector source {name} has SHA-256 {actual}, expected {expected} "
                f"(HE {HALL_SOURCE_COMMIT[:12]}). No fallback was performed.")
        found[name] = actual
    return found


def frame_of_reference_uid(folder):
    """DICOM Frame of Reference UID, read exactly as the legacy importer reads it."""
    import SimpleITK as sitk
    folder = Path(folder)
    if not folder.is_dir():
        return None
    files = sorted(folder.rglob("IMG*.dcm")) or sorted(folder.rglob("*.dcm"))
    if not files:
        return None
    header = sitk.ImageFileReader()
    header.SetFileName(str(files[0]))
    header.ReadImageInformation()
    if header.HasMetaDataKey("0020|0052"):
        return header.GetMetaData("0020|0052").strip() or None
    return None


def blockers(result):
    """Conditions that the desktop importer must refuse. Recomputed independently in Rust."""
    found = []
    if result.get("detector") != EXPECTED_DETECTOR:
        found.append(f"unexpected detector {result.get('detector')!r}")
    if result.get("status") != "unreviewed":
        found.append(f"detection incomplete: {sorted(result.get('failures') or {})}")
    for o in result.get("objects", []):
        if o["kind"] == "magnet" and o.get("clear_of_region_boundary_6mm") is not True:
            found.append(f"{o['name']}: {BOUNDARY_RULE}")
        if o["kind"] == "array" and o.get("site_order") != "firmware_index":
            found.append(f"{o['name']}: sites are not in firmware order")
    return found


def run(scan, regions, output):
    """Detect with explicit regions, write ``detections.json`` and ``regions.png``."""
    started = perf_counter()
    from cbct_detect import configure_speed_mode, progress, scan_path, sha256
    sources = verify_sources()
    regions = Path(regions)
    if not regions.is_file():
        raise FileNotFoundError(f"Region file not found: {regions}")
    from spatial_regions import load_config
    config, config_sha256 = load_config(regions)
    if config.get("depth_method", "weighted") != "weighted":
        raise ValueError("Region file requests the half-maximum depth option, which the application "
                         "does not enable. Use the default weighted estimator.")
    configure_speed_mode("optimized")
    import cbct_detect_spatial as spatial
    output = Path(output)
    output.mkdir(parents=True, exist_ok=True)
    progress(f"Spatially constrained detector, regions {config['name']!r} (SHA-256 {config_sha256[:12]})")
    with scan_path(Path(scan)) as folder:
        progress("Detecting boards and magnets inside the declared regions...")
        result = spatial.detect(folder, config, config_sha256, output)
        uid = frame_of_reference_uid(folder)
    result.update({
        "selected_detector_variant": "spatial",
        "frame_of_reference_uid": uid,
        "source_name": Path(scan).name,
        "source_archive_sha256": sha256(scan) if Path(scan).is_file() else None,
        "region_config_path": str(regions.resolve()),
        "spatial_source_repository": HALL_SOURCE_REPOSITORY,
        "spatial_source_commit": HALL_SOURCE_COMMIT,
        "spatial_source_sha256": sources,
        "accelerated_detector_core": True,
        "overlay_png": "regions.png",
        "warning": ("Sites are in firmware order with direct/inferred provenance. Magnet axes are unsigned "
                    "outline axes and unreliable near metal. Regions decide only where to look. "
                    "No glass BB search. Review regions.png before accepting any geometry."),
        "total_timing_seconds": round(perf_counter() - started, 3),
    })
    result["spatial_blockers"] = blockers(result)
    (output / "detections.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote {output / 'detections.json'}: {result['counts']}, status={result['status']}")
    for item in result["spatial_blockers"]:
        print(f"SPATIAL BLOCKER: {item}")
    progress("Detection complete")
    return result
