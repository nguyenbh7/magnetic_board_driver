//! Synthetic-only benchmark. Never opens a controller or an existing log.
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use data_transfer::rpc::{BoardFrame, BoardFrameSample};
use iced::{Element, Task};
use postcard::experimental::max_size::MaxSize;

use crate::raw_logger::{self, LogIngress, RawLogger};

fn synthetic_frame(index: u32) -> BoardFrame {
    BoardFrame {
        board_id: (index % 3) as u16,
        frame_id: index / 3,
        sensor_mask: 0xffff,
        base_time_us: 1_000_000 + 29_200 * u64::from(index / 3) + u64::from(index % 3),
        samples: std::array::from_fn(|chip| BoardFrameSample {
            bx_ut: index as f32 / 16.0,
            by_ut: -((index % 4096) as f32) + chip as f32 / 8.0,
            bz_ut: if chip == 15 { -0.0 } else { chip as f32 * 17.0 },
            temperature_c: 21.0 + chip as f32 * 0.03125,
            time_offset_us: (chip * 128) as u16,
        }),
    }
}

fn verify(path: &Path, total: u32) -> Result<u64, String> {
    let mut reader = BufReader::new(File::open(path).map_err(|e| e.to_string())?);
    let mut header = [0; 8];
    reader.read_exact(&mut header).map_err(|e| e.to_string())?;
    if &header != raw_logger::MAGIC {
        return Err("Header mismatch".into());
    }
    let mut data = [0; BoardFrame::POSTCARD_MAX_SIZE];
    let mut bytes = 8;
    for index in 0..total {
        let mut len = [0; 4];
        reader
            .read_exact(&mut len)
            .map_err(|e| format!("Missing record {index}: {e}"))?;
        let len = u32::from_le_bytes(len) as usize;
        let record = data.get_mut(..len).ok_or("Invalid record length")?;
        reader.read_exact(record).map_err(|e| e.to_string())?;
        let decoded: BoardFrame = postcard::from_bytes(record).map_err(|e| e.to_string())?;
        let expected = postcard::to_stdvec(&synthetic_frame(index)).map_err(|e| e.to_string())?;
        let reencoded = postcard::to_stdvec(&decoded).map_err(|e| e.to_string())?;
        if record != expected || reencoded != expected {
            return Err(format!(
                "Record {index} differs from expected order, timestamps or raw bits"
            ));
        }
        bytes += 4 + len as u64;
    }
    if reader.read(&mut [0]).map_err(|e| e.to_string())? != 0 {
        return Err("Unexpected trailing records".into());
    }
    Ok(bytes)
}

type LegacyWriter = Arc<tokio::sync::Mutex<BufWriter<File>>>;

/// Old writer path, including one iced completion and subsequent dispatch
/// per frame. Its input backlog is prefilled. Hidden window, no sensors.
struct Legacy {
    writer: LegacyWriter,
    path: PathBuf,
    next: u32,
    total: u32,
    elapsed: Instant,
    result: Arc<std::sync::Mutex<Option<Result<f64, String>>>>,
}

#[derive(Debug)]
enum Event {
    Start,
    WroteFile(Result<(), String>),
    Closed(Result<(), String>),
}

fn legacy_write(writer: &mut BufWriter<File>, frame: &BoardFrame) -> Result<(), String> {
    let mut data = [0; BoardFrame::POSTCARD_MAX_SIZE];
    let encoded = postcard::to_slice(frame, &mut data).map_err(|e| e.to_string())?;
    writer
        .write_all(&(encoded.len() as u32).to_le_bytes())
        .and_then(|()| writer.write_all(encoded))
        .map_err(|e| e.to_string())
}

fn next(state: &mut Legacy) -> Task<Event> {
    let writer = state.writer.clone();
    if state.next == state.total {
        return Task::perform(
            async move { writer.lock().await.flush().map_err(|e| e.to_string()) },
            Event::Closed,
        );
    }
    let frame = synthetic_frame(state.next);
    state.next += 1;
    Task::perform(
        async move { legacy_write(&mut *writer.lock().await, &frame) },
        Event::WroteFile,
    )
}

fn legacy_update(state: &mut Legacy, event: Event) -> Task<Event> {
    match event {
        Event::Start => {
            state.elapsed = Instant::now();
            next(state)
        }
        Event::WroteFile(Ok(())) => next(state),
        Event::Closed(Ok(())) => {
            let seconds = state.elapsed.elapsed().as_secs_f64();
            *state.result.lock().unwrap() = Some(verify(&state.path, state.total).map(|_| seconds));
            iced::exit()
        }
        Event::WroteFile(Err(error)) | Event::Closed(Err(error)) => {
            *state.result.lock().unwrap() = Some(Err(error));
            iced::exit()
        }
    }
}

fn legacy_view(_: &Legacy) -> Element<'_, Event> {
    iced::widget::text("Synthetic raw writer benchmark").into()
}

fn benchmark_legacy(path: &Path, total: u32) -> Result<f64, String> {
    let result = Arc::new(std::sync::Mutex::new(None));
    let shared = result.clone();
    let path = path.to_path_buf();
    let writer = Arc::new(tokio::sync::Mutex::new(BufWriter::new(
        raw_logger::create_new_log(&path).map_err(|e| e.to_string())?,
    )));
    iced::application(
        move || {
            (
                Legacy {
                    writer: writer.clone(),
                    path: path.clone(),
                    next: 0,
                    total,
                    elapsed: Instant::now(),
                    result: shared.clone(),
                },
                Task::done(Event::Start),
            )
        },
        legacy_update,
        legacy_view,
    )
    .window(iced::window::Settings {
        visible: false,
        ..Default::default()
    })
    .run()
    .map_err(|e| e.to_string())?;
    result
        .lock()
        .unwrap()
        .take()
        .ok_or_else(|| "Legacy benchmark exited early".to_string())?
}

fn benchmark_paced(path: &Path, rate: u32, seconds: u32) -> Result<(), String> {
    let total = rate * seconds;
    let ingress = LogIngress::default();
    let mut logger = RawLogger::start(
        raw_logger::create_new_log(path).map_err(|e| e.to_string())?,
        8,
        ingress.clone(),
    )
    .map_err(|e| e.to_string())?;
    let start = Instant::now();
    let mut max_pending = 0;
    for i in (0..total).step_by(3) {
        let deadline = start + Duration::from_secs_f64(i as f64 / rate as f64);
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        for index in i..(i + 3).min(total) {
            ingress.offer(&synthetic_frame(index));
        }
        max_pending = max_pending.max(logger.snapshot().pending());
    }
    let submitted = start.elapsed().as_secs_f64();
    let pending_at_stop = logger.snapshot().pending();
    let drain = Instant::now();
    logger.join()?;
    let drained = drain.elapsed().as_secs_f64();
    let stats = logger.snapshot();
    let bytes = verify(path, total)?;
    if stats.written != u64::from(total)
        || stats.bytes != bytes
        || stats.queue_drops != 0
        || stats.writer_unavailable != 0
        || stats.upstream_missing != 0
    {
        return Err("Sustained benchmark reported a frame accounting discrepancy".into());
    }
    println!(
        "new paced {rate}/s: {total} verified, observed {:.1}/s, max pending {max_pending}, at Stop {pending_at_stop}, drain + sync {:.3}s, zero loss",
        total as f64 / submitted,
        drained
    );
    Ok(())
}

fn run(base_rate: u32) -> Result<(), String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("hall_logger_bench_{}_{stamp}", std::process::id()));
    std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
    let legacy_count = 10_000;
    let direct = dir.join("legacy-direct.bin");
    let mut writer =
        BufWriter::new(raw_logger::create_new_log(&direct).map_err(|e| e.to_string())?);
    let started = Instant::now();
    for i in 0..legacy_count {
        legacy_write(&mut writer, &synthetic_frame(i))?;
    }
    writer.flush().map_err(|e| e.to_string())?;
    drop(writer);
    let direct_secs = started.elapsed().as_secs_f64();
    verify(&direct, legacy_count)?;
    println!(
        "old encode + buffered disk writes without iced: {:.0} frames/s",
        f64::from(legacy_count) / direct_secs
    );

    for multiple in [1, 2, 5] {
        benchmark_paced(
            &dir.join(format!("new-{multiple}x.bin")),
            multiple * base_rate,
            10,
        )?;
    }
    let burst = dir.join("new-burst.bin");
    let ingress = LogIngress::default();
    let mut logger = RawLogger::start(
        raw_logger::create_new_log(&burst).map_err(|e| e.to_string())?,
        8,
        ingress.clone(),
    )
    .map_err(|e| e.to_string())?;
    let start = Instant::now();
    for i in 0..30_000 {
        ingress.offer(&synthetic_frame(i));
    }
    let pending_at_stop = logger.snapshot().pending();
    let drain_start = Instant::now();
    logger.join()?;
    let drain_seconds = drain_start.elapsed().as_secs_f64();
    let seconds = start.elapsed().as_secs_f64();
    verify(&burst, 30_000)?;
    println!(
        "new burst: 30000 verified, at Stop {pending_at_stop}, drain + sync {drain_seconds:.3}s, total {seconds:.3}s ({:.0} frames/s)",
        30_000.0 / seconds
    );
    let elapsed = benchmark_legacy(&dir.join("legacy-iced.bin"), legacy_count)?;
    println!(
        "old iced one-task/one-completion path, hidden window: {:.0} frames/s ({legacy_count} verified)",
        f64::from(legacy_count) / elapsed
    );
    println!("Verified benchmark files: {}", dir.display());
    Ok(())
}

pub(crate) fn run_cli() -> i32 {
    let rate = match std::env::args().nth(2) {
        None => 103,
        Some(text) => match text.parse::<u32>() {
            Ok(rate) if (1..=2000).contains(&rate) => rate,
            _ => {
                eprintln!("usage: app log-benchmark [base aggregate frames/s]");
                return 2;
            }
        },
    };
    match run(rate) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("Logger benchmark failed: {error}");
            1
        }
    }
}
