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
const QUEUE_FRAMES: usize = 65_536;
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
}

impl LogStats {
    pub fn pending(&self) -> u64 {
        self.accepted - self.written
    }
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
            Ok(()) => stats.accepted += 1,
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
        let (sender, receiver) = mpsc::sync_channel(QUEUE_FRAMES);
        let worker = thread::Builder::new()
            .name("raw-hall-writer".into())
            .spawn(move || {
                let mut file = file;
                write_batches(&mut file, receiver, &shared).and_then(|()| {
                    file.sync_data()
                        .map_err(|error| format!("Final sync: {error}"))
                })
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
        })
    }

    pub fn snapshot(&self) -> LogStats {
        *self.stats.lock().unwrap()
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
