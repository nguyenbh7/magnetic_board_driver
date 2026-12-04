# Live rigid-body fitting

Experimental desktop-app feature branch: feature/live-rigid-body-fit.

For the next Gamma Knife phantom measurement, see
[reviewed CT HDMM sticker → live Hall-predicted displacement workflow](GK_NEXT_HDMM_STICKER_LIVE_COMPARISON.md).
The live dashboard displays a large, explicitly labeled Hall-predicted sticker
displacement (mm) directly above its graph, with **Load reviewed sticker** and
**Set HDMM point** controls beside the plot. LIVE / HOLD / INVALID / REPLAY
labels distinguish current accepted fits from stale or unsafe values; the
actual optical HDMM remains on its independent display.

## Build and run (Windows PowerShell)

    git fetch origin
    git switch feature/live-rigid-body-fit
    cargo test -p app
    cargo run -p app --release

The joint six-DOF fitter shares the live Hall streams with the existing independent single-board fitters, but the expensive independent fitting workers are **paused by default** for the demo. Select **Tracking model → Independent fits** under **Live Tracking** to run the independent fitters. The joint fitter interpolates three complete BoardFrame streams to a common bracketed timestamp and jointly fits XYZ translation (mm) and rotation-vector components (radians). All three finite-cylinder magnet fields contribute at all 48 Hall sensors. Relative magnet centers/axes, strengths, sensor positions, board rotations, gains, and backgrounds are fixed by the loaded geometry profile. Fits run off the UI thread; new fits are skipped while a worker is busy.

## Live Tracking, Sensor Traces, and Both

There are three **dashboard tabs**:

- **Live Tracking**: select **Tracking model → Rigid 6-DOF** or
  **Independent fits** in the live-tracking panel.
- **Sensor Traces**: raw Bx, By, Bz plots for the selected sensor on
  each board. These plots work immediately from streaming data and
  **never require background capture or either fitting model**.
- **Both**: side-by-side views of the **currently selected** Live
  Tracking model and Sensor Traces. Changing tabs does not change
  which tracking model is selected.

**Rigid 6-DOF** is the initial tracking mode. Its main panel contains
the A1/CT/rotation-stage selector, signed XYZ rigid-origin displacement
graph, relative rigid-body rotation graph, fit residuals, and Set rigid
zero. For A1, its calibrated joint model intentionally **waits until
the background is captured** at the far-field pause. Its plots and
controls are visible *before* capture, showing a waiting state rather
than disappearing. No pose is reported until the fit has sufficient
calibrated measurements. Gamma Knife CT profiles use their own fixed
baseline instead.

**Independent fits** uses the original one-magnet-per-board algorithm.
Switching to this model immediately enables the three independent
magnet fit workers and shows the Board 0/1/2 displacement plots,
position estimates and per-board controls directly **inside Live
Tracking**. Independent fitting works from raw Hall fields without a
background capture; optional captured background is subtracted when
present. The global A1 capture and legacy per-board captures remain
available as appropriate.

Only the **selected fitting model** launches new optimization jobs.
The rigid-body stream still caches raw sensor frames while independent
fits are selected, allowing the shared A1 background capture to work
without performing rigid optimization. Switching back to Rigid 6-DOF
pauses new independent fits. Choosing Sensor Traces or Both does not
switch the fitting model or alter magnetic logging.

For A1, **Capture background (all 3 boards)** takes the same complete
three-board raw field snapshot for both solvers (each retains its own
field transformation and calibration). It is a convenience feature, not
a requirement for the legacy raw-field independent fits. The physical
printer's G-code handles far-field parking and pauses; the app merely
captures the latest raw Hall snapshots. Capturing a fresh background
invalidates previously established fit zeros.

Per-board magnet calibration, timing and detailed settings are
accessible in the **Independent fits** part of Live Tracking. The
single-sensor query and MLX Hall/timing settings appear beneath the
independent view when the Live Tracking tab is open.

The signed XYZ curves represent translation of the common rigid-body
reference origin relative to the rigid zero pose. Independent-board
curves represent motion of individual fitted magnets. Neither is a
Gamma Knife Nose reconstruction unless an explicit Nose lever arm
is used.

## A1 polarity correction and recorded-data regression (2026-10-13)

The bundled `app/config/a1_rigid_reference.json` now uses the
**positive** effective remanence magnitudes, respectively **1307.072,
1372.343, and 1410.267 mT** for Boards 0, 1 and 2. The earlier
negative signs were inconsistent with measured field polarity. The
physical magnet axes remain oriented near -Z; axis vectors and
remanence-sign conventions must not be interchanged casually.

The new `measured_a1_three_gap_moving_fit_polarity_regression` unit test
uses `app/testdata/a1_three_gap_fields_ut.csv`, a small **recorded**
fixture extracted from `All_Boards_RigidBody_Demo.bin`. It contains
parked/background magnetic measurements and complete three-board
measurements while moving at each of the **25, 30, and 40 mm** gaps.
The test recreates the production raw-to-world and sensor-gain
transformations, optimizes all six pose coordinates, checks that
field RMSE stays **below 0.150 mT**, and checks recovered XYZ against
independently reconstructed positions (within 0.75 mm). Finally, it
tests that reversing **any single magnet's** sign at the recovered
pose causes a measurable field-model mismatch exceeding the threshold.

An independent Python cross-check of the recorded fixture gave
RMSE **0.0312 / 0.0214 / 0.0135 mT** at the three gaps. This
numerical check is **not a compiled Rust test run**; run
`cargo test -p app` on a machine with the Rust toolchain.

This regression prevents accidental profile/forward-model polarity
regressions; it does not independently validate angular accuracy,
guarantee live-frame acceptance, or replace synchronization/hardware
tests. The acceptance limit remains `max_rmse_mt = 0.15`.

## A1 V1 live-demo setup (Zoom-ready)

Choose **Live Tracking → Tracking model: Rigid 6-DOF → Setup: A1 V1 — calibrated demo**. This automatically loads the bundled reference
profile; no CT workbook or custom JSON is required. A1 uses the 110-mm
triangle and per-magnet calibration in
`hall-effect-motion-tracking/data/reference/a1_v1_rigid_constellation_2026-10-05.json`.
The field convention is model = [By,-Bx,Bz], with Board 2 on the right,
Board 0 upper-left, and Board 1 lower-left. Magnet offsets are **effective
calibrated locations**, not independently CT-measured locations.

**Prepare for a screen-shared demo using the validated two-job A1 workflow:**

1. **Job 1: guarded homing, carrier OFF.** Run the hand-validated
   `calibration/a1/reference_jobs/A1_V1_JOB1_HOME_BACKGROUND.gcode` with the
   three-magnet carrier removed, as required for safe homing. After Job 1
   finishes, fit the carrier and preserve the printer's coordinate state.
   **Do not re-home, release motors, manually push an axis, or run an ordinary
   print-start sequence with the carrier installed.**
2. Start all three Hall board streams; confirm Boards 0/1/2 are receiving
   complete frames. Select **Rigid 6-DOF → A1 V1 — calibrated demo**.
   Selecting this setup clears any previous A1 background/zero.
3. **Job 2: carrier INSTALLED.** Run the verified A1 V1 Job 2
   `A1_V1_JOB2_MAGNET_SWEEP.gcode.3mf` generated by
   `scripts/build_a1_v1_two_job_3mfs.ps1`. It first lifts the nozzle to
   **Z256** and moves to **X132.401 Y250**. At its single intentional
   **`M400 U1` background pause**, leave the carrier installed. While paused
   and streaming, press **Capture background (all 3 boards)** in the live app.
   The UI should show **Background: captured**.
4. Resume Job 2. As the magnets approach the measurement positions, wait
   until the 6-DOF status reports **Tracking** (an accepted fit, not a
   rejection). At a stationary, stable fit, press **Set rigid zero**.
   The relative translation and rotation graphs then reference that pose.
5. Screen-share the tracking panel while the job performs the controlled
   20–40 mm-gap XYZ/sensor-index motion. Interpret the live translation and
   fitted rotation as estimates, not independently verified physical
   ground truth for the A1 rotation DOFs.

**No magnet removal is needed to capture Job 2 background.** The
far-field separation and one deliberate pause are already controlled by
the Job 2 G-code/3MF, not by the fitting app. At that pause, click the
app's **Capture background (all 3 boards)** button. The app simply snapshots
one complete raw frame per board; it does not communicate with the
printer, reposition the carrier, or inspect its machine coordinates.
The operator confirms the correct pause before capture. If the carrier
or pedestal geometry changes, do not assume the parking position remains
magnetically negligible or mechanically safe.

Re-selecting A1 **reloads the profile and requires a fresh parked
background capture**. Changing the serial connection also clears its
capture. The existing per-board fit view and magnetic logging are
unchanged.

The tracking-model selector starts the chosen optimizer automatically once its required calibration is ready. **Set rigid zero** remains in the Rigid 6-DOF panel; there is no separate Enable/Disable rigid fit button. **Copy all diagnostics** is at the top of the dashboard. The
**Capture background (all 3 boards)** button only appears for A1.

## Default Gamma Knife stage magnet locations

In Rigid 6-DOF mode, the Live Tracking dashboard offers a **Setup** dropdown:
**A1 V1** (complete bundled demo calibration), **Linear stage — May-15 CT**
(reference centers), and **Rotation stage** (reference centers). Only
the two Gamma Knife stage selections are magnet-center-only references.

- **Linear stage — May-15 CT**: in the May-15 CT world frame, Left/M1
  (180.20, 114.40, 114.30) mm, Top/M2 (104.10, 95.20, -14.30) mm,
  Right/M3 (17.70, 105.00, 112.40) mm. Source: the
  `markers_051526` sheet of `sensor_position_data_05152026.xlsx`.
  The matching offline CT fit uses Left<-raw1, Top<-raw0, Right<-raw2
  and right-board sensor permutation `flip_rot180`.
- **Rotation stage — measured centers**: relative to the rotation-stage
  origin, Top (126.89, 0.00, -90.59) mm, Left (0.00, 82.03, -94.15) mm,
  Right (0.00, -82.03, -94.15) mm. Source:
  `hall-effect-motion-tracking/src/gk_analysis/rotation_stage.py`
  constant `MEASURED_MAGNET_CENTERS_STAGE_MM` on branch
  `magnet-simulations`. The 25-mm tangent board geometry there is a
  **simulation assumption**, not independently measured sensor poses.

Selecting either **Gamma Knife** dropdown reference **does not fabricate sensor positions,
magnet axes, board orientations, or per-board field corrections**. If the
currently loaded full profile is incompatible, live rigid fitting is disabled;
the selected reference points are shown and the app requests a complete
calibration profile. The user can still run independent per-board fits.

To activate a matching stage fit, press **Load geometry (.json)** and
choose a full profile with the corresponding coordinate-frame key:

- `"coordinate_frame": "gk_may15_ct"` for the May-15 CT linear reference.
- `"coordinate_frame": "gk_rotation_stage"` for a calibrated rotation-stage setup.

The magnet centers must match the chosen reference within 0.05 mm, in the
displayed order. A custom profile without one of these explicit frame tags
remains supported, but is **not** identified as either built-in stage preset.
The CT export utility now writes `gk_may15_ct` and checks the measured
magnet locations. Re-export any older May-15 JSON profile to enable
automatic dropdown identification.

Selecting **A1 V1 — calibrated demo** switches back to the bundled A1
profile, clears the previous background and rigid zero, and lets you
capture a fresh parked far-field background during the Job 2 pause before tracking.

## Gamma Knife CT setup

Run hall-effect-motion-tracking/scripts/fit_gk_05152026_ct_rigid.py with the May-15 CT workbook and original raw dataset, producing one dataset folder containing manifest.json and baseline_calibration.csv. Then from magnetic_board_driver run:

    python .\tools\export_gk_ct_live_profile.py `
      --analysis-repo F:\GitHub\hall-effect-motion-tracking `
      --ct-xlsx "PATH_TO_CT_WORKBOOK.xlsx" `
      --fit-results "PATH_TO_RESULTS\gk_05152026_ct_rigid\gk_data_05152026" `
      --output .\app\config\gk_ct_live_profile.json

Choose **Load geometry (.json)** in the app and select this exported file. The exporter verifies CT sensor index correspondence identity,identity,flip_rot180 and physical-to-raw Left<-1, Top<-0, Right<-2. It rotates historical raw Hall fields into CT coordinates, rather than applying the A1 [By,-Bx,Bz] transform. The fixed per-board CT backgrounds are already part of the profile; do NOT capture an A1 no-magnet background.

A May-15 profile cannot be assumed valid after remounting a headrest, changing magnet orientation, moving sensors or changing the background field. Regenerate the geometry/calibration for the actual apparatus.

## Geometry JSON and computation

Profile fields: name, origin_mm, boards (raw_board_id, 16 sensors_mm in firmware order, 3x3 raw_to_world, background_mt, optional 16 sensor_gains), magnets (center_mm, signed axis, diameter_mm, thickness_mm, signed remanence_mt), initial_pose, lower_bounds, upper_bounds, max_rmse_mt. The body transform is center_i = origin + t + R*(center_i0-origin), axis_i = R*axis_i0.

Each frame is timestamped using sample offsets; interpolation requires bracketing and <=120 ms gap on either side, with at least eight usable sensors per board. The solver uses the Python model's 4x12 magnetic-charge face quadrature but an independent six-parameter damped least-squares optimizer, NOT the SciPy trust-region-reflective implementation. It warm-starts from the previous pose, rejects fits above the configured RMS threshold, and cancels stale completions by generation.

Live Tracking shows zero-relative signed XYZ translation, numeric 3-D magnitude, and zero-relative rotation, plus fit field residual and worker status. Independent mode provides per-board fit plots and controls. Copy all diagnostics captures detailed pose/status and per-board information. Existing logging and raw Hall sensor trace functionality are unchanged.

## Validation required

1. Build/test and run the app in the user's Rust toolchain. A build could not be executed in this environment.
2. Verify raw board IDs, sensor correspondence and orientation at the physical installation.
3. Run stationary, known-translation and known-rotation trials, and compare fits and field residuals against offline Python with the same profile and measured frames.
4. Benchmark release-build worker elapsed time and the actual live update rate; long fits cause skipped intermediate snapshots but do not intentionally block acquisition.
5. Confirm port changes, stream restarts, profile loads and background recaptures invalidate old fits.

Research results from the offline SciPy solver must not be attributed to the live solver until the parity and hardware tests pass.

## A1 live-fit recovery during the printer approach

The A1 magnetic field is too weak to localize a 6-DOF pose reliably while
the carrier is parked far from the boards. An accepted low-residual fit can
therefore sit on XYZ parameter bounds (e.g., x=30, y=30, z=65 mm). Reusing
that accepted pose as the only optimizer seed during descent can trap the
Levenberg-Marquardt iteration and cause the field residual to climb to
~1.6 mT even when the corrected A1 reference model fits the same recorded
data at ~0.03 mT.

To recover without weakening quality control, the A1 live solver still
tries its most recent accepted pose first. **Only when that fit fails
the configured 0.150 mT threshold** does it try the bundled A1 seed
and alternate calibrated Z starting positions (22, 32, 44, 55 mm).
It stops retrying once an acceptable pose is found, and retains the
unchanged 0.150 mT acceptance rule. This recovery applies only to the
A1 preset; CT/Gamma Knife warm starts are unchanged.

Regression coverage: `measured_a1_live_approach_recovers_from_far_field_seed`
uses the recorded fields in
`app/testdata/a1_second_demo_live_approach_ut.csv`, extracted from the
second `All_Boards_RigidBody_Demo(1).bin`. It runs the ordinary
background/frame interpolation/live-job path, reproduces the bad
far-field accepted seed, confirms that the warm-only result exceeds
threshold, and checks recovery through the approach and 25/30/40 mm
stages. The sampled fields are measured, not generated by the model.
The test has to be run in an environment with Rust/Cargo.

A fit accepted very far from the boards **does not** establish an
accurate physical XYZ reference just because RMSE is low. Set rigid
zero at each 30-second centered height hold after a recent accepted fit.

## Plot retention on field-stream stop

**Stop Field Stream** now leaves the last rigid-body signed-XYZ,
displacement, and relative-rotation histories visible for review, as
the independent-fit graphs already do. It retains the most recent
accepted pose, zero reference, field-RMSE readout and acceptance
counters. The stop event invalidates in-flight fitting jobs and drops
raw frame buffers, so an old completion cannot overwrite the frozen
plots.

**Start Field Stream** intentionally resets the rigid measurement
histories for a new run. Explicit profile/background changes and
**Set rigid zero** retain their existing reset semantics. The
`stopping_stream_preserves_rigid_plots_but_invalidates_pending_fit`
regression test covers the stop behavior.


## Dynamic channel masking (research, opt-in)

The default raw-step protection above is unchanged. An opt-in research path classifies every raw axis, fits only retained axes and accepts a pose only after a conditioning check. See [DYNAMIC_CHANNEL_MASKING.md](DYNAMIC_CHANNEL_MASKING.md).
