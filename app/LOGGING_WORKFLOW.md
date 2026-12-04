# Safe Hall measurement logging

The desktop app records `MLXBF002` compact board-frame binary logs.

## Workflow

The desktop app groups the instructions, file-selection controls, current/last
filename, log status, and warnings inside a **Measurement logging** bordered
panel. Follow the numbered instructions shown at the top of the panel.

1. Click **Select File** and choose a new `.bin` filename.
2. Click **Start Logging** to create the log. Click **Start Field Stream** to
   begin acquiring data, if the stream is idle.
3. To pause acquisition and leave the log open, click **Stop Field Stream**.
   **Start Field Stream** then resumes recording into the open file.
4. Click **Stop Logging** to finish recording. Incoming frames stop entering
   the log queue while the writer drains, syncs, and closes the file. Wait for
   **Log synced and closed** before using the completed file.
5. Use **Resume Previous Log (append)** to continue a successfully closed log,
   or select a new filename and click **Start Logging** for a new recording.

Starting the field stream with logging off displays live data. **Stop Logging**
leaves streaming active. Use **Stop Field Stream** to stop streaming.

## Overwrite and loss protection

- An existing path is protected with Rust's atomic
  `OpenOptions::create_new(true)`. The application will display an
  **EXISTING FILE PROTECTED** notice and keep the old file unchanged.
- **Select File** is unavailable while a log is open or draining, and
  the async file dialog's completion handler independently checks that
  state. Two simultaneous selection dialogs are prevented.
- The logging panel shows the current or last log path, frames written, recent
  write throughput, and frames pending. During a drain it estimates remaining
  write time when the measured rate is positive. Final disk sync is additional.
- **FRAME LOSS** reports new arrivals dropped because the 65,536-frame writer
  queue was full, arrivals rejected after the writer failed, and missing frames
  inferred from device frame-ID gaps. The gap count covers each board's
  observed frame-ID sequence during logging.
- Encoding, disk-write, and final sync failures raise **RAW LOG ERROR**, report
  accepted frames whose writes could not be confirmed, and disable append. Keep
  the affected file for integrity inspection before scientific use.

## Acquisition diagnostics

Each logging session appends JSON lines to `<recording>.logger.jsonl` next to
the recording. A `start` line is written when logging starts or resumes, so it
survives a later crash. A `close` line is written when the writer finishes.
Each line records the following values:

- the SHA-256 and path of the running executable, hashed once at startup
  from the file that is actually running, with the build revision
- the queue capacity and the **queue high-water mark**, which is the largest
  number of accepted but unwritten frames in the session
- frames accepted and written, bytes and each loss counter
- the **measured drain duration**, timed by the writer thread from **Stop
  Logging** to the last write and to the end of the final sync, with the
  frames pending at stop

The panel shows the current pending count and its peak. The closing notice
repeats the peak, the measured drain and the leading part of the executable
hash. A drain is reported as not measured when the writer ended before
**Stop Logging**. The `.mlx.json` settings sidecar is unchanged.

With the opt-in dynamic channel masking path active, a third file,
`<recording>.mask.jsonl`, receives the mask configuration and range provenance,
every exclusion, recovery, wrap and unknown-branch event, and the status,
active axes and conditioning of each fit. See
[../docs/DYNAMIC_CHANNEL_MASKING.md](../docs/DYNAMIC_CHANNEL_MASKING.md).

The native save dialog may also ask for overwrite confirmation. That
confirmation is *not* the app's security boundary; the atomic exclusive
open refuses existing files regardless of the dialog result.

## Suggested filenames

For traceability use a unique experiment identifier, date, and run number,
for example `GK_mannequin_20261027_run01.bin` and
`GK_mannequin_20261027_run02.bin`.

## Developer checks

Run the logging safety tests from the repository root:

```powershell
cargo test -p app logging_safety_tests
```

These tests cover exclusive creation, draining and appending, and logging while
the live UI is behind. The `raw_logger::tests` also exercise queue overflow,
device sequence gaps, and disk-write failure.

Run the synthetic Windows benchmark from the repository root with the release
executable. The argument is the aggregate three-board rate in frames per second.

```powershell
& .\target\logger-throughput\release\app.exe log-benchmark 103
```

The benchmark uses fresh temporary files and a hidden Iced window for the legacy
writer path. It decodes every generated file and checks exact frame counts,
arrival order, timestamps, and payload bits. The 103 frames/s default comes
from approximately 34.28 frames/s per board in the three-board A1 D/E/F capture.
The paced runs last 10 seconds each at 1×, 2×, and 5×. The final burst submits
30,000 frames to test stop and drain with a backlog. These are synthetic timings on
the local Windows filesystem. The legacy window has no live fitting or plotting.

| Input rate | Frames decoded | Peak pending | Pending at Stop | Drain and sync |
| ---: | ---: | ---: | ---: | ---: |
| 103 frames/s | 1,030 | 3 | 1 | 2 ms |
| 206 frames/s | 2,060 | 6 | 2 | 3 ms |
| 515 frames/s | 5,150 | 9 | 5 | 2 ms |
| 30,000-frame burst | 30,000 | | 28,592 | 15 ms |

All frames matched the generated inputs. The legacy Iced loop processed 19,157
frames/s. The same encoder and buffered writes reached 2,399,578 frames/s when
called directly. This isolates the per-frame Iced task and completion cycle as
the dominant cost in the synthetic legacy benchmark. The measurements above
use a local temporary directory. The original rotational-stage backlog had no
equivalent timing instrumentation.

For a manual GUI smoke test, try selecting an existing disposable test file,
then a new path; start/stop the stream twice while leaving the new log open;
finally stop logging and confirm the file size is preserved when attempting
to select the old path again. Run this with disposable files, not lab data.

### Notes for operators

The offline parser expects every board frame to have a valid length-prefixed
Postcard payload. A log with only the `MLXBF002` header means no
board frames were recorded. A write failure in the middle of a frame can
leave a truncated final payload; check and retain such recordings for
diagnosis rather than treating them as valid experimental results.
