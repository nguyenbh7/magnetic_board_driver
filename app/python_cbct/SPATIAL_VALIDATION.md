# Spatial detector validation: reproduction record

This records how the spatial detector integration (driver commit
`51e6fed3c97f7ea013082661ef3eeebbe5e9b2dd`) was validated on 2026-12-03, and
how to repeat it. The scans and all outputs are private. They are never
committed. Scripts take every private location as a parameter.

## Inputs

| Input | Source |
| --- | --- |
| Python | Hall `tools/cbct_bridge/.venv` (pytest added from a system Python 3.12 through `PYTHONPATH` for the unit tests) |
| Scans D and E | Hall `data/private/gk_20261201/CBCT_12012026{d,e}` |
| Scans Nov 6 A and B | Hall `data/private/gk_20261106/CBCT1106{A,B}` |
| Scans Nov 12 A to D | `CBCT20261112{A..D}.zip`, kept outside Git |
| References | Hall `data/private/gk_20261201/derived/extended_detector/<label>_weighted/detections.json` |
| Region files | `region_configs/rotation_stage_20261201.json` (D, E), Hall `6c8aca9` `tools/cbct_bridge/region_configs/gk_mannequin_202611.json` (November scans) |
| Legacy base | `app/python_cbct` of commit `3f27faf`, for example from `git archive 3f27faf app/python_cbct` |

## Commands

Run from the repository root in PowerShell. Replace the angle-bracket values.

```powershell
$py = '<hall>/tools/cbct_bridge/.venv/Scripts/python.exe'
$priv = '<hall>/data/private'
$nov12 = '<folder with CBCT20261112*.zip>'
$mannequin = '<hall@6c8aca9>/tools/cbct_bridge/region_configs/gk_mannequin_202611.json'
$out = '<private output folder>'

# 1. Spatial detector on all eight scans, compared with the frozen references (0.01 mm).
./app/python_cbct/validation/run_spatial_archive.ps1 -Python $py -PrivateRoot $priv `
  -Nov12Dir $nov12 -MannequinRegions $mannequin -Output $out

# 2. Legacy parity, base 3f27faf against this checkout (12 cases).
git archive 3f27faf app/python_cbct | tar -x -C <base folder>
./app/python_cbct/validation/run_legacy_parity.ps1 -Python $py -BaseApp '<base folder>/app/python_cbct' `
  -PrivateRoot $priv -Nov12Dir $nov12 -Output "$out/legacy_parity"

# 3. Fail-closed checks on real scans. Both must exit 1.
& $py app/python_cbct/cbct_detect.py "$nov12/CBCT20261112A.zip" --output "$out/fail_closed/wrong_regions" `
  --detector-variant spatial --regions app/python_cbct/region_configs/rotation_stage_20261201.json
# outside.json is the stage region file with boards.left moved to 900-910 mm in each axis.
& $py app/python_cbct/cbct_detect.py "$priv/gk_20261201/CBCT_12012026d" --output "$out/fail_closed/outside" `
  --detector-variant spatial --regions "$out/fail_closed/outside.json"

# 4. Rust import and registration of the step 1 outputs, and the test suites.
$env:GK_SPATIAL_ARCHIVE_DIR = $out
cargo test -p app -- --include-ignored private_spatial_archive_outputs_import_and_register
cargo test -p app
& $py -m pytest app/python_cbct/test_spatial_regions.py app/python_cbct/test_spatial_app_bridge.py

# 5. Release build stamped with the commit.
$env:HE_BUILD_REVISION = (git rev-parse HEAD)
cargo build --release -p app
Get-FileHash target/release/app.exe -Algorithm SHA256
```

## Recorded results

| Check | Result |
| --- | --- |
| Spatial, 8 scans | All exit 0. Largest coordinate difference from the references 7.15e-12 mm. Chip provenance and firmware order identical. About 19 to 25 s each on the desktop |
| Rust import of the 8 outputs | Passed |
| Legacy parity | 12 of 12 cases: identical `detections.json` (timing and output path ignored) and identical tables. D and E fail under the legacy detectors in both base and new |
| Wrong region file (Nov 12 A, stage regions) | Exit 1, `incomplete_detection`, blockers `boards.left`, `magnets.superior` |
| Region outside the scan (D) | Exit 1, `boards.left: region lies outside the scan`, no `detections.json` |
| Tests | Rust 134 passed plus the ignored archive test. Python 22 passed |

Stage-in-region, obscured-chip and missing-magnet cases are covered by
synthetic tests only.

## Release build manifest

| Item | Value |
| --- | --- |
| Commit | `51e6fed3c97f7ea013082661ef3eeebbe5e9b2dd` |
| Command | `HE_BUILD_REVISION=51e6fed3c97f7ea013082661ef3eeebbe5e9b2dd cargo build --release -p app` |
| Toolchain | rustc 1.95.0 (59807616e 2026-04-14), cargo 1.95.0, Windows 11 x86_64 MSVC |
| Executable | `app.exe`, 14,852,096 bytes |
| SHA-256 | `2a7a63da80bf8e5698895fa4d88cb68299370668ce67a5e546a15b9424644cac` |
| Deployed | No |

The executable and private outputs are archived in the encrypted LabNAS set
`backup-20261204-driver-spatial-cbct-validation`. The HE coordination tracker
records its restore test. Ciphertext SHA-256`nb98eb9e12e9c63f17b06f38d1def07f66b29c6bdb07d961d4fe05a12dcf11f1a.
