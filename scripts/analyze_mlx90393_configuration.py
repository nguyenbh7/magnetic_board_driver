"""Compare verified stationary MLXBF002 gains and the adopted December 1 field model."""
import argparse
import json
from pathlib import Path
import sys

import numpy as np
import pandas as pd

# MLX90393 datasheet, Table 17. HALLCONF 0xC, TC off, 25 °C.
MICROTESLA_PER_COUNT = {
    (7, 0): (0.150, 0.150, 0.242),
    (4, 0): (0.300, 0.300, 0.484),
    (2, 0): (0.451, 0.451, 0.726),
    (0, 0): (0.751, 0.751, 1.210),
    (7, 1): (0.300, 0.300, 0.484),
}


def verify_sidecar(config, gain, res):
    for board in config["hardware"]["boards"]:
        assert board["present_mask"] == 0xFFFF, board
        for sensor in board["sensors"]:
            reg0, reg1, reg2, _ = sensor["registers"]
            assert sensor["status"] == "Verified", sensor
            assert reg0 & 0x7F == (gain << 4) | 0xC, sensor
            assert reg2 & 0x07E0 == res * 0x15 << 5, sensor
            assert not reg1 & 0x0400, sensor


def stationary(capture, read_recording):
    rows = []
    means = {}
    distributions = []
    for (gain, res), lsb in MICROTESLA_PER_COUNT.items():
        path = capture / f"gain{gain}_res{res}.bin"
        verify_sidecar(json.loads(Path(str(path) + ".mlx.json").read_text()), gain, res)
        recording = read_recording(path)
        means[gain, res] = []
        sensor_noise = []
        for board in np.unique(recording.board_id):
            selected = recording.board_id == board
            field = recording.field_mt[selected] * 1000
            temps = recording.temperature_c[selected]
            elapsed = (recording.base_time_us[selected] - recording.base_time_us[selected][0]) / 1e6
            frames = recording.frame_id[selected]
            values = field.mean(axis=0)
            means[gain, res].append(values)
            delta = np.diff(frames.astype(np.int64))
            design = np.stack([np.ones(len(elapsed)), elapsed - elapsed.mean()], axis=1)
            trend = design @ np.linalg.lstsq(design, field.reshape(len(field), -1), rcond=None)[0]
            detrended = field - trend.reshape(field.shape)
            noise = detrended.std(axis=0, ddof=1)
            sensor_noise.append(noise)
            count = field / np.asarray(lsb)
            for axis, label in enumerate("XYZ"):
                rows.append({
                    "gain": gain, "resolution": res, "board": int(board), "axis": label,
                    "frames": len(elapsed), "sample_rate_hz": (len(elapsed)-1)/elapsed[-1],
                    "missing_frames": np.maximum(delta-1, 0).sum(),
                    "lsb_uT": lsb[axis], "quantization_sd_uT_uniform": lsb[axis]/np.sqrt(12),
                    "lattice_match": np.mean(np.abs(count[..., axis] - np.rint(count[..., axis])) < 0.004),
                    "median_sensor_sd_uT": np.median(field[..., axis].std(axis=0, ddof=1)),
                    "median_detrended_sensor_sd_uT": np.median(noise[:, axis]),
                    "median_sensor_abs_mean_uT": np.median(np.abs(values[:, axis])),
                    "max_abs_counts": np.abs(count[..., axis]).max(),
                    "median_temperature_c": np.median(temps),
                    "median_temperature_change_c": np.median(temps[-30:] - temps[:30]),
                })
        p50, p95 = np.quantile(np.concatenate(sensor_noise), (0.5, 0.95), axis=0)
        for axis, median, upper in zip("XYZ", p50, p95):
            distributions.append({
                "gain": gain, "resolution": res, "axis": axis,
                "median_sensor_sd_uT": median, "p95_sensor_sd_uT": upper,
            })
    table = pd.DataFrame(rows)
    reference = np.asarray(means[7, 0])
    for mode, values in means.items():
        difference = np.asarray(values) - reference
        for b in range(len(difference)):
            for axis, label in enumerate("XYZ"):
                use = (table.gain == mode[0]) & (table.resolution == mode[1]) & (table.board == b) & (table.axis == label)
                table.loc[use, "rms_sensor_mean_delta_from_gain7_res0_uT"] = np.sqrt(np.mean(difference[b, :, axis]**2))
    return table, pd.DataFrame(distributions)


def envelope(hall, private):
    from hall_model import rigid_fields
    from remanence import prepare, fit

    results = hall / "results/he_rot_20261201_corrected/session"
    geometry = json.loads((results / "ct_session.json").read_text())
    rows = []
    for recording, initial in prepare(private, geometry).items():
        calibration = fit(initial, recording)
        tracks = pd.read_csv(private / "gk_20261201/derived/magnets_corrected" / f"session_track_{recording}.csv")
        accepted = tracks.success & (tracks.rmse_mt < .5)
        poses = tracks.loc[accepted, ["tx", "ty", "tz", "rx", "ry", "rz"]].to_numpy()
        maximum = np.zeros((3, 3))
        for chunk in np.array_split(poses, (len(poses) + 127) // 128):
            prediction = rigid_fields(calibration, chunk) + calibration.background
            maximum = np.maximum(maximum, np.abs(prediction).max(axis=(0, 2)))
        for board, values in zip(("superior", "left", "right"), maximum):
            for axis, axis_name in enumerate("XYZ"):
                for gain in (7, 4, 2, 0):
                    limit = 32767 * MICROTESLA_PER_COUNT[gain, 0][axis] / 1000
                    rows.append({
                        "recording": recording, "board": board, "axis": axis_name,
                        "accepted_frames": len(poses), "gain": gain,
                        "modeled_abs_max_mt": values[axis], "positive_digital_limit_mt": limit,
                        "modeled_headroom_mt": limit - values[axis], "modeled_fraction_used": values[axis]/limit,
                    })
    return pd.DataFrame(rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--hall-worktree", type=Path, required=True)
    parser.add_argument("--private-root", type=Path, required=True)
    parser.add_argument("--capture", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    hall = args.hall_worktree.resolve()
    sys.path[:0] = [str(hall / directory) for directory in (
        "scripts/he_rot_20261201/session", "scripts/he_rot_20261201", "src",
    )]
    from gk_analysis.io.mlxbf002 import read_mlxbf002

    args.out.mkdir(parents=True, exist_ok=True)
    by_board, pooled = stationary(args.capture, read_mlxbf002)
    by_board.to_csv(args.out / "stationary_gain_summary.csv", index=False, float_format="%.8g")
    pooled.to_csv(args.out / "stationary_noise_percentiles.csv", index=False, float_format="%.8g")
    envelope(hall, args.private_root).to_csv(args.out / "dec1_modeled_range.csv", index=False, float_format="%.8g")


if __name__ == "__main__":
    main()
