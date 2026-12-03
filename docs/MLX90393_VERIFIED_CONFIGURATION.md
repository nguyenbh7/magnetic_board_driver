# MLX90393 configuration verification and range study

## Disposition

Retain gain 4 / RES 0 / HALLCONF 0xC as the provisional controller startup default. All 48 connected sensors verified after deployment and again following a controller reset from gain 0. The December 1 field model uses at most 76% of the gain-4 digital range in the recorded motion. The stationary gain-4 noise increase is modest relative to gain 7. Gain 2 provides additional headroom for a geometry that exceeds the verified gain-4 margin. Absolute sensor calibration and a repeat with the repaired mount remain separate.

## Original state and root cause

On COM4, the installed Hall firmware echoed the protocol ping, detected board IDs 0, 1 and 2 with masks 0xFFFF and returned cache gain 0 / RES 0 / HALLCONF 0xC. Its timing endpoint returned register 0x02 bytes 0x00 / 0x00 for board 0, sensor 0. That endpoint does not expose all configuration words or all sensors, and the old code could turn communication failures into zero-valued replies. The installed firmware did not expose non-mutating per-chip configuration readback. No desktop Hall application process was active when inventoried. The original application build and flashed source revision remain unidentified. The original flash image is fingerprinted below.

Before any setting write, flash, restart or printer motion, a 20-second acquisition captured 683, 682 and 682 frames from the stream already running on the controller. The conversion lattice matches gain 7 / RES 0 / HALLCONF 0xC on every measured axis. About half the samples also land on the doubled-step lattice, as expected from count parity. The lattice identifies the effective conversion coefficients, while the original physical register words remain unknown.

In the driver baseline, the handler returns `Context.mlx_sensitivity`, initialized to gain 0. Sensor creation issues a reset and then reads a separate per-chip measurement configuration. Field conversion uses that chip state. The independent cache initialization, a cache-only getter and false-success register reads explain why the UI could report gain 0 while the field recording used gain-7 coefficients. The December 1 recollection and recording lattice are consistent with that mechanism. The present controller baseline cannot recover the actual register state or the application build on December 1.

## Firmware and desktop behavior

The firmware reads registers 0x00, 0x01, 0x02 and 0x24 for the firmware board slot and addressed chip. It reports unavailable, bus error, sensor error, unsupported configuration, conversion mismatch or verified status. Requested settings are distinct from the physical report. Only gain, HALLCONF and the three RES bit fields are changed by volatile register writes. Conversion state is established from verified register words. A failed or partial write leaves the affected conversion state unavailable. The stream preflights every detected or previously seen chip against the requested configuration and stops if it loses a configured sensor.

The desktop reads the per-chip endpoint and displays the verified range and settings. Unapplied controls leave the active range alone. An unknown or mixed result blocks calibrated live acquisition. The desktop reads the configuration again immediately before a stream starts and checks whether it differs from the prior snapshot. Configuration changes invalidate background and motion calibration. New logs keep MLXBF002 framing and use a companion `.mlx.json` containing the verified settings and build identities. Appending on live hardware requires compatible sidecar metadata. The desktop's `mlx-readback` command exercises the same readback, verification and range calculation as the dashboard.

The existing 8 mT wrap fault stays in place. Nominal gain-4 digital wrap periods are approximately 19.66 mT on X/Y and 31.72 mT on Z, versus 9.83 and 15.86 mT at gain 7. Configuration-aware discontinuity classification needs controlled replay across different ranges, continuity, real field changes and sensor faults before a production threshold change.

## Connected test and rollback receipt

- Target was the sole ST-Link V3 whose Windows serial-parent identity matched COM4, selected by its full probe serial and scoped to STM32WBA55CG. Exact identity is in the private receipt.
- The full 1 MiB internal application flash starting at 0x08000000 was read twice before deployment. Both images had SHA-256 `ef54eabea25bb15a8fa3e198ae1785f51769d5643e8dd75a5b083d4d3cd2a6c7`. A separate probe-rs verification successfully compared the binary with the live target.
- The first flashed build reached MCU initialization but did not answer the serial ping. The bounded-I²C version with combined write/read commands reached the RPC server and verified 48/48 sensors. The successful firmware build identifies itself as `ededf8cf630bab30`. The flashed ELF SHA-256 is `23dd7a0f6be2fb4a7da6421cd71584fee71d161de676dd4fa1ee440163e4ae70`. Deployment used flash readback verification and a probe-rs controller reset.
- Startup and reset readout on every sensor was register 0x00 = 0x004C, 0x01 = 0x0000 and 0x02 = 0x0000. Temperature compensation was off. Manual tests read reg0 = 0x007C, 0x004C, 0x002C and 0x000C for gains 7, 4, 2 and 0, respectively. Gain 7 / RES 1 read reg2 = 0x02A0. Reset after gain 0 re-established gain 4 and another 20-second capture completed. The desktop command reported verified range ±9.8304/9.8304/15.859712 mT using nominal signed half-span. A physical power cycle and an EEPROM write were outside the executed procedure.
- Restore procedure uses the original binary with the same identified probe, `--binary-format bin --base-address 0x08000000`, and `--verify`. Then reset the identified controller and compare pre-change RPC behavior. The original image was independently verified against the pre-change target. Rollback flashing was unnecessary.

With the exact target verified and a change authorized, the commands are:

```powershell
probe-rs download --chip STM32WBA55CG --probe $probe --non-interactive --verify $elf
probe-rs reset --chip STM32WBA55CG --probe $probe --non-interactive

# Recovery only, using the independently verified original flash binary
probe-rs download --chip STM32WBA55CG --probe $probe --non-interactive --verify --binary-format bin --base-address 0x08000000 $original
probe-rs verify --chip STM32WBA55CG --probe $probe --non-interactive --binary-format bin --base-address 0x08000000 $original
probe-rs reset --chip STM32WBA55CG --probe $probe --non-interactive
```

## Stationary comparison

Each mode was recorded for 20 seconds with the same arrangement, no printer motion and independent readback in its own sidecar. No magnet-free background is claimed from this stationary setup. All modes had zero missing frame IDs and sampled at 33.50 frames/s per board. Board median temperatures were 20.58–21.31 °C, and the largest median temperature rise within a run was 0.067 °C.

| Gain / RES | LSB X/Y, Z (µT) | Detrended noise X/Y/Z (µT SD) | RMS sensor mean shift X/Y/Z from gain 7 / RES 0 (µT) |
| --- | ---: | ---: | ---: |
| 7 / 0 | 0.150, 0.242 | 5.25 / 5.21 / 7.64 | reference |
| 4 / 0 | 0.300, 0.484 | 5.89 / 5.88 / 8.95 | 10.1 / 10.3 / 15.0 |
| 2 / 0 | 0.451, 0.726 | 6.92 / 6.96 / 10.62 | 17.0 / 18.5 / 26.3 |
| 0 / 0 | 0.751, 1.210 | 9.47 / 9.54 / 14.66 | 29.7 / 36.0 / 46.1 |
| 7 / 1 | 0.300, 0.484 | 5.17 / 5.21 / 7.65 | 0.6 / 0.7 / 0.9 |

Each reported SD is the average across boards of their median per-sensor SD after a per-sensor linear time trend is removed. The gain-7 / RES-1 control doubles the quantization step with nearly identical observed noise and mean field. The observed gain-4 noise difference therefore cannot be explained by output step size alone. The recordings match the expected count lattice for every verified mode. The largest stationary count magnitude is 4,739, under 15% of the signed range. These small-field captures show no clipping evidence and do not measure the near-limit analog transfer curve. Gain-dependent mean shifts motivate reacquiring the background and stationary calibration after a change. [Melexis MLX90393 datasheet, Table 17](https://www.melexis.com/en/documents/documentation/datasheets/datasheet-mlx90393)

## December 1 modeled field envelope

For each accepted joint-fit frame, the adopted model supplies six-degree-of-freedom pose. The finite cylinders use corrected nominal magnet sizes, frozen CT centres, fitted PRE remanence and the original background in raw sensor axes. Adding back the measured background gives estimated total field at the chip for range scoring. The model uses all 19,652 / 20,187 / 28,560 accepted frames. These estimates use reconstructed physical fields, including angles where readings wrapped. They do not use wrapped extrema to infer range. Maxima are 5.944 mT X, 7.459 mT Y and 11.892 mT Z across the three recordings. The largest Y is on the left board in Data2. The largest Z is on the left board in Data3.

| Gain / RES 0 | Positive digital limit X/Y, Z (mT) | Minimum modeled margin X/Y, Z (mT) | Largest fraction used X/Y, Z |
| --- | ---: | ---: | ---: |
| 7 | 4.915, 7.930 | −2.544, −3.962 | 152%, 150% |
| 4 | 9.830, 15.859 | 2.371, 3.968 | 76%, 75% |
| 2 | 14.778, 23.789 | 7.319, 11.897 | 50%, 50% |
| 0 | 24.608, 39.648 | 17.149, 27.757 | 30%, 30% |

Gain 4 would likely have prevented the observed digital wraps for the reconstructed motion. The margins are model estimates and do not establish analog linearity, safety for a changed geometry, or headroom through unrecorded transients. Increasing stand-off would reduce field gradients and could degrade rotational observability. The current results support testing the repaired geometry at gain 4 before using larger stand-off to solve an observed range problem.

The experimenter reports that the rotational stage for the tall-axis rotation came loose from the 3D-printed mount several times. The mount is being repaired. Individual slip times and magnitudes are unknown. The observation adds mechanical context and does not revise the adopted tracking results or identify the cause of a particular plateau error.

No A1 job was needed to answer the stationary and modeled range questions. The printer remained stationary and received no commands.

## Reproduction and custody

Firmware build used Rust 1.95.0, target `thumbv8m.main-none-eabi`, probe-rs 0.31.0 and the recorded lockfiles. Desktop build and tests used the same Rust release. Set `HE_BUILD_REVISION` to the commit identifier of the artifact being built.

```powershell
rustup target add thumbv8m.main-none-eabi
$env:HE_BUILD_REVISION = git rev-parse --short=16 HEAD
Push-Location firmware
cargo build --locked --release
Pop-Location
cargo build --locked -p app
cargo test --locked -p app -p data_transfer
cargo build --locked -p app --example mlx_stationary
target/debug/app.exe mlx-readback COM4
target/debug/examples/mlx_stationary.exe COM4 $captureFile 20 --verify
```

For authorized stationary settings use `mlx_stationary COM4 OUTPUT.bin 20 --apply GAIN RESOLUTION` with streaming idle. Archive and analysis paths are passed explicitly. For the model replay use the Hall worktree at adopted commit `6c8aca9076fb0304293a63dd2d2c26e243086b8d`, then run `python scripts/analyze_mlx90393_configuration.py --hall-worktree <path> --private-root <path> --capture <path> --out <path>` in that analysis Python environment.

The private capture folder holds the complete hardware receipts, stationary comparison by sensor board and axis, model range tables and rollback images. The existing desktop/LabNAS backup mechanism copied the encrypted set and restored all **49** files with verified SHA-256. Ciphertext SHA-256 `9bd953364a030351cc8e796161d7a20dd937ad324afaa04ba47bcca329978096`. Only code, lockfiles, tests and aggregate analysis are versioned.

## Director acceptance and pooled stationary noise

Gain 4 / RES 0 / HALLCONF 0xC is accepted as the provisional hardware default. The pooled statistics use the sample standard deviation of each chip's stationary time series after removing its own linear time trend. The median and 95th percentile are across all 48 chips for each axis, in µT. The percentile describes chip-to-chip variation in noise. The preceding summary averages the three board medians and therefore differs slightly from the pooled median.

| Gain / RES | Median X / Y / Z | 95th percentile X / Y / Z |
| --- | ---: | ---: |
| 7 / 0 | 5.25 / 5.18 / 7.67 | 5.50 / 5.47 / 8.13 |
| 4 / 0 | 5.88 / 5.87 / 8.92 | 6.36 / 6.28 / 9.56 |
| 2 / 0 | 6.96 / 6.95 / 10.60 | 7.56 / 7.44 / 11.47 |
| 0 / 0 | 9.45 / 9.51 / 14.86 | 10.87 / 10.81 / 17.69 |
| 7 / 1 | 5.17 / 5.17 / 7.68 | 5.49 / 5.47 / 8.08 |

Relative to gain 7 / RES 0, gain 4 / RES 0 increased median X/Y/Z noise by 11.8/13.4/16.3% and the 95th percentile by 15.7/14.8/17.6%. Relative to gain 0 / RES 0, gain 4 reduced the medians by 37.8/38.3/39.9% and the 95th percentiles by 41.4/41.9/46.0%. The analysis script writes the full-precision values to `stationary_noise_percentiles.csv`.

## A1 comparison readiness

The stationary gain-7 recording fingerprints controller slots 0/1/2 as historical boards B/A/C. After centering each axis across the chips, the matched L2 distances are 55.7/62.9/77.0 µT versus 1,610.8/1,759.4/1,887.8 µT for the closest alternatives. Correlations are 0.9994/0.9989/0.9990. This supports electronic identity and sensor ordering. It does not verify the current physical stations, PCB orientation, magnet carrier, polarity, installed Z datum, printer start pose or clearances.

The archived CLEAN-V2 numeric Job 2 payload in the Hall research checkout, `a1_numeric_fixed_transform/generated/A1_V1_JOB2_MAGNET_SWEEP.gcode`, matches its archived SHA-256 `8dbd71e3bcc46e3b90b47514e2e6953475e857cb8b621ff939bdb55ba6df1886` and both matching archived bundle copies. A read-only verifier passed its numeric order, 176 poses, 20–40 mm gaps, first Z256 lift, and single background pause. The historical protocol starts logging at the far-field pause and logs continuously through resume, with the first 10 seconds used for background. This verifies the text payload and sequence. It does not verify a selected printer-side package or the physical safety of the first rise from the current toolhead pose.

The original A/B/C capture matches the published source hash. All X/Y/Z samples lie within 0.002 count of the gain-7 / RES-0 / HALLCONF 0xC lattice. The gain-0 lattice matches only 0.39/0.37/20.00%, respectively. The November 30 repeat receipts likewise identify effective gain 7 despite the reported gain-0 cache setting. No compatible historical gain-0 sweep was established. The new gain-0 stationary recording supplies a noise comparison only. A single gain-4 printer run cannot produce a controlled gain-4 versus gain-0 sweep comparison. No job was started or sent to the printer. Field residuals, localization, linearity, wraparound and usable distance for a new sweep were therefore not measured.

The exact verified desktop executable (SHA-256 `d3f367959393ff5c393fea26edd3f45fd1e77a7e78a9fb5f5c555998b9afbdc8`) and pooled table are preserved in the desktop and LabNAS supplement `backup-20261203-he-mlx-desktop-and-noise`. All three restored files matched their SHA-256 manifests. Ciphertext SHA-256 `a7820947c70d5cc177ceb729213684451b9e123cb54623bf30581f06a167d191`. The verified firmware and original rollback are still in the initial archive.
