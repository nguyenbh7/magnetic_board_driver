use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::Duration;

use data_transfer::rpc::{
    BoardFrameTopic, GetBoardPresence, GetFirmwareVersion, GetMlxBoardConfig, GetMlxSensitivity,
    GetMlxTiming, MlxSensitivityConfig, PingEndpoint, SetMlxSensitivity, StartFieldStream,
    StopFieldStream,
};
use postcard_rpc::{
    header::VarSeqKind,
    host_client::HostClient,
    standard_icd::{ERROR_PATH, WireError},
};
use tokio::time::{Instant, timeout};

#[tokio::main]
async fn main() -> color_eyre::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let port = args
        .next()
        .ok_or_else(|| color_eyre::eyre::eyre!("usage: mlx_stationary PORT OUTPUT.bin SECONDS"))?;
    let output = PathBuf::from(
        args.next()
            .ok_or_else(|| color_eyre::eyre::eyre!("missing output"))?,
    );
    let duration: u64 = args
        .next()
        .ok_or_else(|| color_eyre::eyre::eyre!("missing seconds"))?
        .to_str()
        .ok_or_else(|| color_eyre::eyre::eyre!("invalid seconds"))?
        .parse()?;
    let option = args.next();
    let requested = if option.as_deref() == Some(std::ffi::OsStr::new("--apply")) {
        let gain = args
            .next()
            .and_then(|s| s.to_str()?.parse::<u8>().ok())
            .ok_or_else(|| color_eyre::eyre::eyre!("missing gain"))?;
        let resolution = args
            .next()
            .and_then(|s| s.to_str()?.parse::<u8>().ok())
            .ok_or_else(|| color_eyre::eyre::eyre!("missing resolution"))?;
        let config = MlxSensitivityConfig {
            gain,
            resolution,
            hall_conf: 0xC,
        };
        color_eyre::eyre::ensure!(config.valid(), "invalid sensitivity");
        Some(config)
    } else {
        color_eyre::eyre::ensure!(
            option.is_none() || option.as_deref() == Some(std::ffi::OsStr::new("--verify")),
            "unknown option"
        );
        None
    };
    color_eyre::eyre::ensure!(
        args.next().is_none() && duration <= 300,
        "invalid duration or extra arguments"
    );
    let port = port
        .to_str()
        .ok_or_else(|| color_eyre::eyre::eyre!("invalid port"))?;
    let client =
        HostClient::<WireError>::new_serial_cobs(port, ERROR_PATH, 64, 921_600, VarSeqKind::Seq2);
    let rpc = Duration::from_secs(5);
    let ping = timeout(rpc, client.send_resp::<PingEndpoint>(&0x48454D58)).await??;
    color_eyre::eyre::ensure!(
        ping == 0x48454D58,
        "unexpected Hall-controller ping response"
    );
    let cache = timeout(rpc, client.send_resp::<GetMlxSensitivity>(&())).await??;
    let presence = timeout(rpc, client.send_resp::<GetBoardPresence>(&())).await??;
    let timing = timeout(rpc, client.send_resp::<GetMlxTiming>(&())).await??;
    println!("port={port} firmware_cache={cache:?} board_presence={presence:?} timing={timing:?}");
    color_eyre::eyre::ensure!(presence.board_mask != 0, "no boards detected");

    if option.is_some() {
        let version = timeout(rpc, client.send_resp::<GetFirmwareVersion>(&())).await??;
        if let Some(wanted) = &requested {
            let ack = timeout(
                Duration::from_secs(15),
                client.send_resp::<SetMlxSensitivity>(wanted),
            )
            .await??;
            color_eyre::eyre::ensure!(ack.ok, "apply rejected: {ack:?}");
        }
        let mut boards = Vec::new();
        for i in 0..presence.sensor_masks.len() {
            let board = timeout(rpc, client.send_resp::<GetMlxBoardConfig>(&(i as u8))).await??;
            color_eyre::eyre::ensure!(
                !board.busy && board.present_mask == presence.sensor_masks[i],
                "board {i} readback/mask mismatch"
            );
            for sensor in &board.sensors {
                if board.present_mask & (1 << sensor.index) != 0 {
                    color_eyre::eyre::ensure!(
                        sensor.status == data_transfer::rpc::MlxRegisterStatus::Verified
                            && requested
                                .as_ref()
                                .is_none_or(|wanted| sensor.matches(wanted)),
                        "board {i}: {sensor:?}"
                    );
                }
            }
            boards.push(board);
        }
        let mut sidecar = output.clone().into_os_string();
        sidecar.push(".mlx.json");
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(sidecar)?;
        serde_json::to_writer_pretty(
            &file,
            &serde_json::json!({
                "format": "MLXBF002 settings sidecar v1",
                "desktop": option_env!("HE_BUILD_REVISION").unwrap_or(env!("CARGO_PKG_VERSION")),
                "hardware": {"firmware": String::from_utf8_lossy(&version).trim_end_matches('\0'), "boards": boards},
            }),
        )?;
        file.sync_all()?;
    }
    if duration == 0 {
        return Ok(());
    }

    let mut writer = BufWriter::new(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)?,
    );
    writer.write_all(b"MLXBF002")?;
    let mut frames = client.subscribe_exclusive::<BoardFrameTopic>(64).await?;
    let started = timeout(rpc, client.send_resp::<StartFieldStream>(&())).await?;
    if let Err(ref error) = started {
        color_eyre::eyre::ensure!(
            option.is_none(),
            "verified acquisition could not start: {error:?}"
        );
        eprintln!("Start response: {error:?}. Listening for an existing stream.");
    }
    let until = Instant::now() + Duration::from_secs(duration);
    let capture = async {
        let mut counts = [0u32; 3];
        while let Ok(frame) = tokio::time::timeout_at(until, frames.recv()).await {
            let frame = frame.ok_or_else(|| color_eyre::eyre::eyre!("stream closed"))?;
            let encoded = postcard::to_stdvec(&frame)?;
            writer.write_all(&(encoded.len() as u32).to_le_bytes())?;
            writer.write_all(&encoded)?;
            if let Some(count) = counts.get_mut(usize::from(frame.board_id)) {
                *count += 1;
            }
        }
        writer.flush()?;
        writer.get_ref().sync_all()?;
        Ok::<_, color_eyre::Report>(counts)
    }
    .await;
    let stop = if started.is_ok() {
        Some(timeout(rpc, client.send_resp::<StopFieldStream>(&())).await)
    } else {
        None
    };
    let counts = capture?;
    println!("frames={counts:?}");
    if let Some(stop) = stop {
        stop??;
    }
    color_eyre::eyre::ensure!(counts.iter().sum::<u32>() != 0, "no stationary frames");
    Ok(())
}
