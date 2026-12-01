# Gamma Knife live tracking: fail-closed raw-input validity gate

**Current behavior (Dec 1, 2026):** Range warnings are advisory. Only the
observed raw-step criterion below can latch this input guard.

## Why this gate is needed

The original November 6 SUPERIOR receiver (raw Board 0) had **66
sensor/frame >8 mT steps across 11/16 sensors** near 65–73 seconds.
Those events are consistent with possible digital field wrapping, but the
recording does not independently establish the true magnetic field branch
or analog saturation. The UI previously warned about raw steps/range but
did not invalidate the current 6-DOF pose. A low optimizer RMSE does not
prove measurements from a wrapped/overranged sensor were physically
correct. The new gate prevents a questionable pose being shown as a
**current reliable** estimate.

## Live and replay behavior

After processing **every observed raw Hall sensor** in a complete
`BoardFrame`, but *before dispatching* a new six-DOF fit, the app checks:

- **Range advisories:** the latest X/Y/Z values across every sensor
  trigger caution at 65% and a back-off advisory at 80% of the respective
  limit. Both clear below their thresholds and leave motion tracking
  enabled. Cached or unverified settings determine the displayed guides.
  The 25 mT provisional analog guard and nominal digital ranges estimate
  headroom.
- **Suspected digital wraparound:** a same-chip component changes by
  **more than 8 mT** within **0.25 seconds** between adjacent raw samples.
  This fault alone latches the tracking guard.
- Missing or nonfinite samples follow the existing valid-sensor counts
  and fit QC.

At the first critical event, the active rigid fitter:

1. Latches a specific **INPUT UNRELIABLE — RIGID FIT SUSPENDED** reason
   identifying the board, firmware sensor index, field component, and
   observed severity. This is a conservative risk screen, NOT a verified
   digital-wrap or analog-saturation diagnosis.
2. Cancels all buffered synchronized frames and invalidates in-flight
   rigid fitter jobs through a generation change. Any delayed completion,
   even with a matching generation while the latch is set, is discarded.
   No subsequent pose job is dispatched while the latch is active.
3. Clears the **current pose** and active predicted-HDMM readout.
   The existing reference and pre-fault motion curves are kept.
   While suspended, the charts show frozen pre-fault history.
4. Suspends independent fitting too; switching the fitting model cannot
   bypass the latch. An ongoing new calibration background/reference
   capture is aborted if a critical event occurs.
5. Continues the **original raw Hall recording**, all-sensor range/step
   warnings, and selectable Bx/By/Bz traces. Sensor raw samples are **never
   automatically unwrapped, clipped, masked, corrected, or modified** by
   the gate. The source file in Offline Replay remains read-only.

The latch remains active when the field settles, when the operator switches
tracking models, and when replay is paused. After reviewing the suspected
step, choose **Reset Tracking Fault** beside the fault banner. This is an
explicit acknowledgment. Each affected chip takes its next valid sample
as a fresh step-detection baseline. A subsequent qualifying step latches
again. Fitting waits for fresh frames and resumes against the original
displacement reference. The charts leave a gap between the last valid
pre-fault fit and the first valid post-reset fit. Raw recording, acquisition
time, and calibration remain in place.

**Copy all diagnostics** includes each latch and manual reset, with host
Unix time in milliseconds, the fault's device sample timestamp or the
reset's latest device frame timestamp, and the live/replay frame count.
Starting a new stream or restarting replay still starts a fresh tracking
epoch.

The optical HDMM instrument is **not** connected to the app. Its chart
is only a Hall-rigid-pose prediction at a separately confirmed reflector
position, never a measurement from the HDMM camera.

## Rigid dashboard warning placement (Nov 9, 2026)

The main **INPUT UNRELIABLE / TRACKING INVALID** notice is now in the
**right-hand rigid-motion plot column, directly below the rigid-body
rotation chart**. It shares a bordered, full-column-width status area
with the predicted HDMM and rigid-motion plots, rather than sitting
far above those large charts. When a critical raw-input event is latched,
it displays a prominent red **TRACKING INVALID** heading and a
wrapping explanation with the exact affected board/sensor/axis and
a reset button and instructions to review the field. When no
critical event has been detected, the same location shows a smaller,
neutral input-QC status.

The separate **live Hall range advisory** above the monitoring
row remains in place so a magnet-positioning operator can still see
the immediate sensor back-off warning. The source-derived input-validity
latch, raw warning thresholds, numerical results, and frozen pre-warning
trajectory handling were not changed by this purely visual move.

---

## Tests and limits of interpretation

Regression tests exercise advisory dispatch and warning clearance in
both fit modes, even with unverified settings. They also check the
independent raw-step latch, retained original logging, read-only replay,
and stale fit-completion rejection. These checks establish application
behavior. A discontinuity can have causes other than digital wrapping,
and an already wrapped sample can appear below the advisory limit.

## Run on Windows

```powershell
cd F:\GitHub\magnetic_board_driver

cargo test -p app raw_input_fault_latches
cargo test -p app advisory_crossings_dispatch_both_fit_modes
cargo test -p app raw_wrap_latches_both_fit_modes
cargo test -p app caution_does_not_latch
cargo test -p app offline_replay_is_read_only
cargo test -p app
cargo check -p app
cargo run -p app --release
```

Choose **Offline Replay**, select `GK11062026.bin`, and play through
the problematic Board 0 interval. Verify the fault banner, frozen motion curves and advancing raw traces.
After reviewing the step, use Reset Tracking Fault. Confirm the old zero,
a gap in the motion plots, and both events in Copy all diagnostics. Do not claim the
entire acquisition has usable 6-DOF positions without a matching
independently verified CT/Hall calibration profile.
