use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use data_transfer::rpc::BoardFrame;
use postcard::experimental::max_size::MaxSize;

pub(crate) const MAGIC: &[u8; 8] = b"MLXBF002";
pub(crate) const QUEUE_FRAMES: usize = 65_536;
const BATCH_FRAMES: usize = 128;
const BATCH_WAIT: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, Default)]
pub(crate) struct LogStats {
    pub accepted: u64,
    pub written: u64,
    pub bytes: u64,
    pub queue_drops: u64,
    pub writer_unavailable: u64,
    pub upstream_missing: u64,
    /// Largest number of accepted-but-unwritten frames seen this session,
    /// sampled at every enqueue (the moment the backlog can grow).
    pub queue_high_water: u64,
}

impl LogStats {
    pub fn pending(&self) -> u64 {
        self.accepted - self.written
    }
}

/// Measured from Stop Logging (ingress closed) to the writer thread's own
/// timestamps, not estimated from throughput.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DrainReport {
    pub pending_at_stop: u64,
    /// Stop until the last queued frame was written and flushed.
    pub write_drain: Duration,
    /// Stop until the final disk sync returned.
    pub total_drain: Duration,
}

#[derive(Default)]
struct WriterTiming {
    writes_done: Option<Instant>,
    finished: Option<Instant>,
}

/// The acquisition stream offers frames here before queuing UI work.
#[derive(Clone, Default)]
pub(crate) struct LogIngress(Arc<Mutex<Option<ActiveQueue>>>);

struct ActiveQueue {
    sender: SyncSender<BoardFrame>,
    stats: Arc<Mutex<LogStats>>,
    previous_ids: [Option<u32>; 3],
}

impl LogIngress {
    /// Never waits for disk or queue capacity. Both locks cover only
    /// counters and a nonblocking queue insertion.
    pub fn offer(&self, frame: &BoardFrame) {
        let mut ingress = self.0.lock().unwrap();
        let Some(queue) = ingress.as_mut() else {
            return;
        };
        let mut stats = queue.stats.lock().unwrap();
        if let Some(previous) = queue.previous_ids.get_mut(frame.board_id as usize) {
            match *previous {
                Some(id) => {
                    let distance = frame.frame_id.wrapping_sub(id);
                    if distance > 0 && distance < (1 << 31) {
                        stats.upstream_missing += u64::from(distance - 1);
                        *previous = Some(frame.frame_id);
                    }
                }
                None => *previous = Some(frame.frame_id),
            }
        }
        match queue.sender.try_send(frame.clone()) {
            Ok(()) => {
                stats.accepted += 1;
                stats.queue_high_water = stats.queue_high_water.max(stats.pending());
            }
            Err(TrySendError::Full(_)) => stats.queue_drops += 1,
            Err(TrySendError::Disconnected(_)) => stats.writer_unavailable += 1,
        }
    }

    pub fn reset_frame_sequence(&self) {
        if let Some(queue) = self.0.lock().unwrap().as_mut() {
            queue.previous_ids = [None; 3];
        }
    }
}

pub(crate) struct RawLogger {
    ingress: LogIngress,
    worker: Option<JoinHandle<Result<(), String>>>,
    stats: Arc<Mutex<LogStats>>,
    rate_sample: (Instant, u64),
    pub frames_per_second: f64,
    timing: Arc<Mutex<WriterTiming>>,
    stopped: Option<(Instant, u64)>,
}

impl RawLogger {
    pub fn start(file: File, existing_bytes: u64, ingress: LogIngress) -> io::Result<Self> {
        let mut slot = ingress.0.lock().unwrap();
        if slot.is_some() {
            return Err(io::Error::other("Raw log is already open"));
        }
        let stats = Arc::new(Mutex::new(LogStats {
            bytes: existing_bytes,
            ..Default::default()
        }));
        let shared = stats.clone();
        let timing = Arc::new(Mutex::new(WriterTiming::default()));
        let clock = timing.clone();
        let (sender, receiver) = mpsc::sync_channel(QUEUE_FRAMES);
        let worker = thread::Builder::new()
            .name("raw-hall-writer".into())
            .spawn(move || {
                let mut file = file;
                let written = write_batches(&mut file, receiver, &shared);
                clock.lock().unwrap().writes_done = Some(Instant::now());
                let result = written.and_then(|()| {
                    file.sync_data()
                        .map_err(|error| format!("Final sync: {error}"))
                });
                clock.lock().unwrap().finished = Some(Instant::now());
                result
            })?;
        *slot = Some(ActiveQueue {
            sender,
            stats: stats.clone(),
            previous_ids: [None; 3],
        });
        drop(slot);
        Ok(Self {
            ingress,
            worker: Some(worker),
            stats,
            rate_sample: (Instant::now(), 0),
            frames_per_second: 0.0,
            timing,
            stopped: None,
        })
    }

    pub fn snapshot(&self) -> LogStats {
        *self.stats.lock().unwrap()
    }

    /// Available once the writer has finished after Stop Logging.
    pub fn drain_report(&self) -> Option<DrainReport> {
        let (stopped, pending_at_stop) = self.stopped?;
        let timing = self.timing.lock().unwrap();
        Some(DrainReport {
            pending_at_stop,
            write_drain: timing.writes_done?.saturating_duration_since(stopped),
            total_drain: timing.finished?.saturating_duration_since(stopped),
        })
    }

    pub fn poll(&mut self) -> Option<Result<(), String>> {
        let now = Instant::now();
        let elapsed = now.duration_since(self.rate_sample.0);
        if elapsed >= Duration::from_millis(500) {
            let written = self.snapshot().written;
            self.frames_per_second = (written - self.rate_sample.1) as f64 / elapsed.as_secs_f64();
            self.rate_sample = (now, written);
        }
        if self.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            return Some(self.join());
        }
        None
    }

    pub fn stop(&mut self) {
        let mut slot = self.ingress.0.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|queue| Arc::ptr_eq(&queue.stats, &self.stats))
        {
            slot.take();
            // Holding the ingress lock: no frame can be accepted after this.
            // A writer that already ended (error) has no drain to measure.
            if self.stopped.is_none()
                && self.worker.as_ref().is_some_and(|w| !w.is_finished())
            {
                self.stopped = Some((Instant::now(), self.snapshot().pending()));
            }
        }
    }

    pub fn join(&mut self) -> Result<(), String> {
        self.stop();
        match self.worker.take() {
            Some(worker) => worker
                .join()
                .map_err(|_| "Raw writer thread panicked".to_string())?,
            None => Ok(()),
        }
    }
}

impl Drop for RawLogger {
    fn drop(&mut self) {
        // Graceful window exit closes the channel and drains any accepted frames.
        if let Err(error) = self.join() {
            eprintln!("RAW LOG ERROR on close: {error}");
        }
    }
}

/// One ordered Windows write per batch, including the little-endian record
/// lengths. No extra framing, timestamp reconstruction, or field conversion.
fn write_batches(
    writer: &mut impl Write,
    receiver: Receiver<BoardFrame>,
    stats: &Mutex<LogStats>,
) -> Result<(), String> {
    let mut batch = Vec::with_capacity(BATCH_FRAMES * (4 + BoardFrame::POSTCARD_MAX_SIZE));
    while let Ok(frame) = receiver.recv() {
        batch.clear();
        encode_record(&mut batch, &frame)?;
        let deadline = Instant::now() + BATCH_WAIT;
        let mut count = 1;
        while count < BATCH_FRAMES {
            let Ok(frame) =
                receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            else {
                break;
            };
            encode_record(&mut batch, &frame)?;
            count += 1;
        }
        writer
            .write_all(&batch)
            .map_err(|error| format!("Batch write: {error}"))?;
        let mut status = stats.lock().unwrap();
        status.written += count as u64;
        status.bytes += batch.len() as u64;
    }
    writer
        .flush()
        .map_err(|error| format!("Final flush: {error}"))
}

pub(crate) fn encode_record(out: &mut Vec<u8>, frame: &BoardFrame) -> Result<(), String> {
    let mut data = [0; BoardFrame::POSTCARD_MAX_SIZE];
    let encoded = postcard::to_slice(frame, &mut data)
        .map_err(|error| format!("Encode BoardFrame: {error}"))?;
    out.extend_from_slice(&(encoded.len() as u32).to_le_bytes());
    out.extend_from_slice(encoded);
    Ok(())
}

/// Acquisition-linked logger diagnostics: one JSON line per session event,
/// appended beside the recording so it survives a crash after start.
pub(crate) fn diagnostics_path(log: &Path) -> std::path::PathBuf {
    let mut path = log.as_os_str().to_os_string();
    path.push(".logger.jsonl");
    path.into()
}

pub(crate) fn append_diagnostics(log: &Path, record: &serde_json::Value) -> io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(diagnostics_path(log))?;
    let mut line = serde_json::to_vec(record).map_err(io::Error::other)?;
    line.push(b'\n');
    file.write_all(&line)?;
    file.sync_data()
}

pub(crate) fn create_new_log(path: &Path) -> io::Result<File> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(MAGIC)?;
    Ok(file)
}

/// Append only to a fully framed file. Buffered validation avoids a disk
/// seek for every short record, without repairing/truncating earlier bytes.
pub(crate) fn reopen_log_for_append(path: &Path) -> io::Result<(File, u64)> {
    let file = OpenOptions::new().read(true).append(true).open(path)?;
    let size = file.metadata()?.len();
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut header = [0; 8];
    reader.read_exact(&mut header)?;
    let invalid = |reason| io::Error::new(io::ErrorKind::InvalidData, reason);
    if &header != MAGIC {
        return Err(invalid("Not an MLXBF002 board-frame log"));
    }
    let mut offset = 8;
    while offset < size {
        if size - offset < 4 {
            return Err(invalid("Truncated length at end of log"));
        }
        let mut bytes = [0; 4];
        reader.read_exact(&mut bytes)?;
        let len = u64::from(u32::from_le_bytes(bytes));
        if len == 0 || len > BoardFrame::POSTCARD_MAX_SIZE as u64 || len > size - offset - 4 {
            return Err(invalid("Invalid or incomplete record at end of log"));
        }
        reader.seek_relative(len as i64)?;
        offset += 4 + len;
    }
    Ok((reader.into_inner(), size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_queue_overflow_disconnection_and_input_sequence_gaps() {
        let ingress = LogIngress::default();
        let (tx, rx) = mpsc::sync_channel(1);
        let stats = Arc::new(Mutex::new(LogStats::default()));
        *ingress.0.lock().unwrap() = Some(ActiveQueue {
            sender: tx,
            stats: stats.clone(),
            previous_ids: [None; 3],
        });
        for frame_id in [u32::MAX, 0, 2] {
            ingress.offer(&BoardFrame {
                frame_id,
                ..Default::default()
            });
        }
        drop(rx);
        ingress.offer(&BoardFrame {
            frame_id: 3,
            ..Default::default()
        });
        ingress.reset_frame_sequence();
        ingress.offer(&BoardFrame {
            frame_id: 10,
            ..Default::default()
        });
        let s = stats.lock().unwrap();
        assert_eq!(
            (
                s.accepted,
                s.queue_drops,
                s.writer_unavailable,
                s.upstream_missing
            ),
            (1, 2, 2, 1)
        );
    }

    #[test]
    fn queue_high_water_mark_tracks_peak_backlog_not_current_depth() {
        let ingress = LogIngress::default();
        let (tx, rx) = mpsc::sync_channel(8);
        let stats = Arc::new(Mutex::new(LogStats::default()));
        *ingress.0.lock().unwrap() = Some(ActiveQueue {
            sender: tx,
            stats: stats.clone(),
            previous_ids: [None; 3],
        });
        for frame_id in 0..5 {
            ingress.offer(&BoardFrame { frame_id, ..Default::default() });
        }
        assert_eq!(stats.lock().unwrap().queue_high_water, 5);
        // The writer catches up; the peak is retained.
        for _ in 0..5 {
            rx.recv().unwrap();
        }
        stats.lock().unwrap().written = 5;
        ingress.offer(&BoardFrame { frame_id: 5, ..Default::default() });
        let s = *stats.lock().unwrap();
        assert_eq!((s.pending(), s.queue_high_water), (1, 5));
    }

    #[test]
    fn drain_is_measured_from_stop_to_writer_completion() {
        let dir = std::env::temp_dir().join(format!("raw_logger_drain_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drain.bin");
        let _ = std::fs::remove_file(&path);
        let ingress = LogIngress::default();
        let mut logger = RawLogger::start(create_new_log(&path).unwrap(), 8, ingress.clone()).unwrap();
        for frame_id in 0..300 {
            ingress.offer(&BoardFrame { frame_id, ..Default::default() });
        }
        assert!(logger.drain_report().is_none());
        logger.stop();
        let before = Instant::now();
        logger.join().unwrap();
        let elapsed = before.elapsed();
        let report = logger.drain_report().unwrap();
        let stats = logger.snapshot();
        assert_eq!((stats.written, stats.pending()), (300, 0));
        assert!(stats.queue_high_water >= 1 && stats.queue_high_water <= 300);
        assert!(report.pending_at_stop <= 300);
        assert!(report.write_drain <= report.total_drain);
        assert!(report.total_drain <= elapsed + Duration::from_millis(50));
        let record = serde_json::json!({"event": "close", "queue_high_water": stats.queue_high_water});
        append_diagnostics(&path, &record).unwrap();
        append_diagnostics(&path, &record).unwrap();
        let text = std::fs::read_to_string(diagnostics_path(&path)).unwrap();
        assert_eq!(text.lines().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn partial_disk_write_leaves_batch_unconfirmed_and_reports_failure() {
        struct FailingDisk(bool);
        impl Write for FailingDisk {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                if !std::mem::replace(&mut self.0, true) {
                    return Ok(7);
                }
                Err(io::Error::other("injected disk failure"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (tx, rx) = mpsc::sync_channel(4);
        for frame_id in 0..4 {
            tx.send(BoardFrame {
                frame_id,
                ..Default::default()
            })
            .unwrap();
        }
        drop(tx);
        let stats = Mutex::new(LogStats {
            accepted: 4,
            bytes: 8,
            ..Default::default()
        });
        let error = write_batches(&mut FailingDisk(false), rx, &stats).unwrap_err();
        assert!(error.contains("injected disk failure"));
        let s = stats.lock().unwrap();
        assert_eq!((s.written, s.pending(), s.bytes), (0, 4, 8));
    }
}
