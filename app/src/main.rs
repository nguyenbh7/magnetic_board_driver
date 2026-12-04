

use std::ops::Deref;
use std::path::PathBuf;
use std::{collections::BTreeMap, time::Duration};

use crossterm::event::{self, Event, KeyCode};
use data_transfer::rpc::{BoardFrameTopic, StopFieldStream};
use postcard_rpc::host_client::{HostClient, Subscription};
use postcard_rpc::standard_icd::WireError;
use ratatui::{text::Text, widgets::Row, Frame};
mod sensor_monitor;
mod displacement_plot;
use displacement_plot::{displacement_plot, rotation_plot, hdmm_prediction_plot};
mod rigid_xyz_plot;
use rigid_xyz_plot::rigid_xyz_plot;
mod sensor_trace;
mod sensor_trace_plot;
mod offline_replay;
mod raw_logger;
mod sha256;
mod channel_mask;
mod mask_replay;
mod mask_gap_eval;
mod gap_requal;
mod logger_benchmark;
use raw_logger::{LogIngress, RawLogger, create_new_log, reopen_log_for_append};
use offline_replay::{OfflineRecording, OfflineReplay, ReplaySpeed};
use sensor_trace::SensorTraceState;
use sensor_trace_plot::{sensor_trace_plot, TraceRangeGuides};
mod live_fit;
mod rigid_fit;
mod stage_replay;
mod cbct_geometry;
mod hdmm_sticker;
mod hdmm_live_readout;
mod hdmm_ct_workflow;
use hdmm_ct_workflow::{HdmmProposal, HdmmApprovedFile};
mod gk_background;
use gk_background::GkBackgroundFile;
mod stage_presets;
use stage_presets::MagnetLocationPreset;
use rigid_fit::{RigidFitCompletion, RigidFitJob, RigidLiveFit, RigidProfile, RigidSummary};
use rigid_fit::MagnetDimensions;
use live_fit::{BoardFitSummary, BoardLiveFits, FitCompletion, FitJob, MagnetPreset};
use rfd::FileHandle;
use sensor_monitor::MagneticData;
use sipper::Sender;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch::{self, Receiver};

use crate::sensor_monitor::{SensorSubscription, SensorWatcher};
use iced::widget::{
    button, checkbox, column, combo_box, container, pick_list, row, scrollable, text, text_input,
};
use iced::{Element, Length, Task};
use std::fmt::{Display, format};
use std::sync::Arc;
use data_transfer::{
    self,
    conversions::{MagneticField, MagneticValue, TempValue, nominal_symmetric_mlx_half_ranges_mt},
    messaging::MessageReader,
    rpc::{
        SensorField,
        BoardFrame,
        SingleFieldValue,
        StartFieldStream,
        GetBoardPresence,
        BoardPresence,
        MAX_SENSOR_BOARDS,
        SENSOR_POSITIONS_MM,
        GetMlxBoardConfig, GetFirmwareVersion, MlxBoardConfig, MlxRegisterStatus,
        SetMlxSensitivity,
        MlxSensitivityConfig,
        MlxSensitivityStatus,
        GetMlxTiming,
        MlxTimingStatus,
    },
};

#[derive(Debug, Clone)]
struct SerialPortInfo(serialport::SerialPortInfo);

impl Display for SerialPortInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.port_name)
    }
}



#[derive(Debug, Clone)]
enum Message {
    PortSelected(SerialPortInfo),
    UpdatePorts,
    UpdatePingBoard(String),
    UpdatePingSensor(String),
    GetField,
    RecievedField(data_transfer::rpc::SensorField),
    ReceivedStreamFrame(data_transfer::rpc::BoardFrame),
    LoadOfflineReplay,
    ReplayFilePicked(Option<PathBuf>),
    ReplayLoaded(Result<Arc<OfflineRecording>, String>),
    ReplayPlay,
    ReplayPause,
    ReplayRestart,
    ReplayUnload,
    ReplaySpeedSelected(ReplaySpeed),
    ReplayTick,
    FitCompleted(FitCompletion),
    RigidFitCompleted(RigidFitCompletion),
    MaskedFitCompleted(rigid_fit::MaskedFitCompletion),
    ToggleDynamicMasking(bool),
    RequalifyChannels,
    ToggleExperimentalGapRequalification(bool),
    SelectMagnetLocations(MagnetLocationPreset),
    LoadRigidProfile,
    RigidProfilePicked(Option<PathBuf>),
    SelectCbctDetectorVariant(cbct_geometry::CbctDetectorVariant),
    CheckCbctSetup,
    CbctSetupChecked(Result<String,String>),
    CopyCbctSetupInstructions,
    CopyCbctSetupResults,
    ImportCbctZip,
    ImportCbctFolder,
    LoadCbctDetectionsJson,
    CbctImportPicked(Option<PathBuf>),
    CbctJsonPicked(Option<PathBuf>),
    SelectCbctRegionFile,
    CbctRegionFilePicked(Option<PathBuf>),
    OpenCbctRegionOverlay,
    ConfirmCbctOverlayReviewed,
    ApproveCbctInferredChips,
    CbctImportCompleted(Result<cbct_geometry::CbctGeometry, String>),
    CbctProgressTick,
    CancelCbctImport,
    ToggleCbctLog,
    ToggleCbctDetails,
    CopyCbctCoordinates,
    CopyCbctStatus,
    CopyCbctDetails,
    CopyCbctLog,
    CopyGkCalibrationStatus,
    ToggleCadMappingDetails,
    CopyCadMappingDetails,
    CaptureRigidBackground,
    BeginGkBackground,
    ExportGkBackground,
    GkBackgroundExportPicked(Option<PathBuf>),
    ImportGkBackground,
    GkBackgroundImportPicked(Option<PathBuf>),
    ConfirmImportedGkBackground,
    BeginGkReference,
    ReviewCadGkRegistration,
    ApproveCadGkRegistration,
    RevokeCadGkRegistration,
    CalibrateGkTracking,
    SetMarkerFreeStage(bool),
    SelectMagnetSize(usize, MagnetSizeChoice),
    EditMagnetDiameter(usize, String),
    EditMagnetThickness(usize, String),
    ApplyMagnetDimensions,
    EnableExperimentalGkTracking,
    ExportGkCalibration,
    GkCalibrationExportPicked(Option<PathBuf>),
    SelectTrackingMode(TrackingMode),
    ResetRigidZero,
    FindHdmmCtCandidates,
    HdmmCtCandidatesFound(Result<HdmmProposal, String>),
    SelectHdmmCtCandidate(String),
    UpdateHdmmReviewNote(String),
    ApproveHdmmCtCandidate,
    HdmmCtCandidateApproved(Result<HdmmApprovedFile, String>),
    OpenHdmmCtPreview,
    CopyHdmmCtReportPath,
    UpdateHdmmMarkerCoordinates(String),
    ImportReviewedHdmmSticker,
    ReviewedHdmmStickerFilePicked(Option<PathBuf>),
    ApplyHdmmMarkerCoordinates,
    ClearHdmmMarkerCoordinates,
    CopyRigidStatus,
    ResetTrackingFault,
    ReceivedBoardPresence(BoardPresence),
    ResetBoardDisplacement(u16),
    CalibrateBoardMagnet(u16),
    CaptureBoardBackground(u16),
    SelectBoardMagnetPreset {
        board_id: u16,
        preset: MagnetPreset,
    },

    SelectDashboardTab(DashboardTab),
    SelectSensorTrace {
        board_id: u16,
        sensor_index: u8,
    },

    StartFieldStream,
    FieldStreamStarted(Result<(), String>),
    FieldStreamStopped,
    StopFieldStream,
    SelectFile,
    FileOpened(Result<FileHandle, Error>),
    StartLogging,
    StopLogging,
    ResumeLogging,
    RawLogPoll,
    UpdateMlxGain(String),
    UpdateMlxResolution(String),
    UpdateMlxHallConf(String),
    SelectWideMlxRangePreset,
    GetMlxSensitivity,
    SetMlxSensitivity,
    ReceivedMlxHardware(u64, bool, Result<(MlxHardware, bool), String>),
    GetMlxTiming,
    ReceivedMlxTiming(MlxTimingStatus),
    UiScaleIncrease,
    UiScaleDecrease,
    UiScaleReset,
    CopyMlxStatus,
    CopyMlxTiming,
    CopyBoardCadence(u16),
    CopyFitStatus(u16),
    CopyLogStatus,
    CopyAllDiagnostics,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DashboardTab {
    #[default]
    LiveTracking,
    SensorTraces,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TrackingMode {
    #[default]
    Rigid6Dof,
    Independent,
}

impl Display for TrackingMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Rigid6Dof => "Rigid 6-DOF",
            Self::Independent => "Independent fits",
        })
    }
}

impl TrackingMode {
    const ALL: [Self; 2] = [Self::Rigid6Dof, Self::Independent];
}

#[derive(Debug, Clone, Default)]
struct PingArgs {
    board: String,
    sensor: String,
}


#[derive(Default)]
struct SensorGrid {
    sensor_cols: [[SensorField; 4]; 4]
}

#[derive(Default)]
struct SensorGridCollection(BTreeMap<u16, SensorGrid>);

impl SensorGridCollection {
    fn update_with_field(&mut self, field: &SensorField) {
        let grid = if let Some(v) = self.0.get_mut(&field.board_id) {
            v
        } else {
            self.0.insert(field.board_id, SensorGrid::default());
            self.0.get_mut(&field.board_id).unwrap()
        };
    }
}


// Per-experiment acquisition. The raw firmware order and axes are never guessed
// from CT detector ordering. A new CT or port invalidates these measurements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MagnetSizeChoice { Small, Large, Custom }

impl std::fmt::Display for MagnetSizeChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Small => "Small · Ø7.9375 × 3.175 mm",
            Self::Large => "Large · Ø7.9375 × 6.35 mm",
            Self::Custom => "Custom",
        })
    }
}

const MAGNET_LOCATIONS: [&str; 3] = ["Patient Left", "Patient Right", "Top of Head"];

struct MagnetSetup {
    applied: [MagnetDimensions; 3],
    choices: [MagnetSizeChoice; 3],
    diameter: [String; 3],
    thickness: [String; 3],
    recalibration_required: bool,
}

impl Default for MagnetSetup {
    fn default() -> Self {
        let mut setup = Self {
            applied: MagnetDimensions::GK_DEFAULT, choices: [MagnetSizeChoice::Small; 3],
            diameter: Default::default(), thickness: Default::default(), recalibration_required: false,
        };
        setup.load_dimensions(MagnetDimensions::GK_DEFAULT);
        setup
    }
}

impl MagnetSetup {
    fn load_dimensions(&mut self, sizes: [MagnetDimensions; 3]) {
        self.applied = sizes;
        self.choices = sizes.map(|size| match size {
            MagnetDimensions::SMALL => MagnetSizeChoice::Small,
            MagnetDimensions::LARGE => MagnetSizeChoice::Large,
            _ => MagnetSizeChoice::Custom,
        });
        self.diameter = sizes.map(|size| size.diameter_mm.to_string());
        self.thickness = sizes.map(|size| size.thickness_mm.to_string());
    }

    fn requested(&self) -> Result<[MagnetDimensions; 3], String> {
        let mut dims = self.applied;
        for (i, size) in dims.iter_mut().enumerate() {
            let invalid = || format!("{}: enter finite positive diameter and thickness in mm", MAGNET_LOCATIONS[i]);
            *size = match self.choices[i] {
                MagnetSizeChoice::Small => MagnetDimensions::SMALL,
                MagnetSizeChoice::Large => MagnetDimensions::LARGE,
                MagnetSizeChoice::Custom => MagnetDimensions {
                    diameter_mm: self.diameter[i].trim().parse().map_err(|_| invalid())?,
                    thickness_mm: self.thickness[i].trim().parse().map_err(|_| invalid())?,
                },
            };
            if !size.valid() { return Err(invalid()); }
        }
        Ok(dims)
    }
}

#[derive(Default)]
struct GkCalibration {
    background: Option<[[[f64; 3]; 16]; 3]>,
    /// Loaded files are NOT trusted for this setup until explicit confirmation.
    pending_background: Option<[[[f64; 3]; 16]; 3]>,
    reference: Option<[[[f64; 3]; 16]; 3]>,
    capturing: Option<GkCapture>,
    calibrated_candidate: Option<(RigidProfile, f64)>,
    /// A human must inspect candidate mapping and then separately approve
    /// the specific currently loaded CT. No persistence across CT/port reload.
    cad_review_preview: Option<String>,
    cad_review_summary: Option<String>,
    cad_review_details_expanded: bool,
    cad_mapping_approved: bool,
    status: String,
}
struct GkCapture {
    reference: bool,
    started: std::time::Instant,
    sum: [[[f64; 3]; 16]; 3],
    counts: [[u32; 16]; 3],
}
impl GkCalibration {
    fn begin(&mut self, reference: bool) {
        self.calibrated_candidate = None;
        self.capturing = Some(GkCapture {
            reference, started: std::time::Instant::now(),
            sum: [[[0.0; 3]; 16]; 3], counts: [[0; 16]; 3],
        });
        if reference { self.reference = None; }
        else { self.background = None; self.pending_background=None; self.reference = None; }
        self.status = if reference { "Capturing stationary magnet fields (3 seconds)..." }
            else { "Capturing no-magnet background (3 seconds)..." }.into();
    }
    fn accept_frame(&mut self, frame: &BoardFrame) {
        let Some(c) = &mut self.capturing else { return; };
        let id = frame.board_id as usize;
        if id >= 3 { return; }
        for (i, sample) in frame.samples.iter().enumerate().take(16) {
            if frame.sensor_mask & (1u16 << i) == 0 { continue; }
            let v = [sample.bx_ut as f64 / 1000.0,
                     sample.by_ut as f64 / 1000.0,
                     sample.bz_ut as f64 / 1000.0];
            if v.iter().any(|x| !x.is_finite()) { continue; }
            for (k, component) in v.iter().enumerate() { c.sum[id][i][k] += component; }
            c.counts[id][i] += 1;
        }
        if c.started.elapsed().as_secs_f64() < 3.0 { return; }
        // Do not accept missing sensors or a snapshot from a single frame.
        let min_count = c.counts.iter().flatten().copied().min().unwrap_or(0);
        if min_count < 2 {
            self.status = format!("Collecting all 48 sensors; minimum samples per sensor: {min_count}");
            return;
        }
        let mut average = c.sum;
        for (board, sensors) in average.iter_mut().enumerate() {
            for (i, vector) in sensors.iter_mut().enumerate() {
                for component in vector { *component /= c.counts[board][i] as f64; }
            }
        }
        let is_reference = c.reference;
        self.capturing = None;
        if is_reference { self.reference = Some(average); }
        else { self.background = Some(average); }
        self.status = format!("{} captured: 48/48 sensors, at least {min_count} frames each",
            if is_reference { "Stationary reference" } else { "No-magnet background" });
    }
}

#[derive(Default)]
struct Context {
    sensor_watcher: Option<SensorWatcher>,
    file_writer: Option<RawLogger>,
    /// Raw-step alert latched while dynamic masking replaces pose suspension.
    raw_step_alert: Option<String>,
    dynamic_masking_notice: String,
    log_ingress: LogIngress,
    sensors: combo_box::State<SerialPortInfo>,
    ping_args: PingArgs,
    ping_field: Option<SensorField>,
    sensor_grids: BTreeMap<u8, SensorGrid>,
    sensor_traces: SensorTraceState,
    offline_replay: Option<OfflineReplay>,
    replay_loading: bool,
    replay_notice: String,
    dashboard_tab: DashboardTab,
    tracking_mode: TrackingMode,
    board_presence: BoardPresence,
    live_fits: BoardLiveFits,
    rigid_fit: RigidLiveFit,
    cbct_geometry: Option<cbct_geometry::CbctGeometry>,
    cbct_detector_variant: cbct_geometry::CbctDetectorVariant,
    cbct_setup_status: String,
    cbct_setup_checking: bool,
    hdmm_marker_coordinate_input: String,
    hdmm_sticker_source_status: String,
    hdmm_ct_proposal: Option<HdmmProposal>,
    hdmm_ct_searching: bool,
    hdmm_ct_approving: bool,
    hdmm_ct_candidate_choice: Option<String>,
    hdmm_ct_review_note: String,
    hdmm_ct_status: String,
    gk_calibration: GkCalibration,
    magnet_setup: MagnetSetup,
    marker_free_stage: bool,
    cbct_importing: bool,
    cbct_status: String,
    cbct_progress: Option<Arc<std::sync::Mutex<cbct_geometry::ImportProgress>>>,
    cbct_started: Option<std::time::Instant>,
    cbct_show_log: bool,
    cbct_show_details: bool,
    cbct_last_log: String,
    /// Explicit region file for the spatial detector. Never defaulted.
    cbct_region_file: Option<PathBuf>,
    /// Review actions are bound to one detection output (its detections.json).
    cbct_overlay_reviewed_for: Option<PathBuf>,
    cbct_inferred_approved_for: Option<PathBuf>,
    mlx_gain: String,
    mlx_resolution: String,
    mlx_hall_conf: String,
    mlx_status: Option<MlxSensitivityStatus>,
    mlx_hardware: Option<MlxHardware>,
    mlx_diagnostic: String,
    mlx_session: u64,
    mlx_pending: bool,
    mlx_timing_status: Option<MlxTimingStatus>,
    ui_scale_steps: i8,
    logged_bytes: u64,
    log_stop_requested: bool,
    log_write_failed: bool,
    log_file_dialog_open: bool,
    log_file_path: Option<PathBuf>,
    // True only after a successfully flushed/closed log. A newly selected
    // filename is NOT a log until Start Logging atomically creates it.
    log_resume_available: bool,
    log_notice: String,
    /// Unix start time and append flag of the open logging session.
    log_session_started: Option<(f64, bool)>,
    stream_status: String,
    received_stream_frames: u64,
    latest_tracking_frame_us: Option<u64>,
    tracking_fault_events: Vec<TrackingFaultEvent>,
}

struct TrackingFaultEvent {
    action: &'static str,
    unix_ms: u128,
    sample_or_frame_us: Option<u64>,
    replay: bool,
    frame_count: u64,
    reason: String,
}

impl Context {
    fn record_tracking_fault_event(&mut self, action: &'static str, device_us: Option<u64>, reason: String) {
        let unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
        self.tracking_fault_events.push(TrackingFaultEvent {
            action, unix_ms, sample_or_frame_us: device_us,
            replay: self.offline_replay.is_some(), frame_count: self.received_stream_frames, reason,
        });
    }

    fn activate_gk_profile(&mut self, profile: RigidProfile, background: Option<[[[f64; 3]; 16]; 3]>) {
        let dimensions = std::array::from_fn(|i| MagnetDimensions {
            diameter_mm: profile.magnets[i].diameter_mm,
            thickness_mm: profile.magnets[i].thickness_mm,
        });
        let strengths = std::array::from_fn(|i| profile.magnets[i].remanence_mt);
        self.magnet_setup.load_dimensions(dimensions);
        self.magnet_setup.recalibration_required = false;
        self.live_fits.set_gk_magnets(dimensions, strengths);
        self.live_fits.set_gk_background(background);
        self.rigid_fit.set_experimental_gk_profile(profile, background);
        self.live_fits.set_fit_enabled(self.tracking_mode == TrackingMode::Independent
            && self.rigid_fit.input_unreliable().is_none() && self.raw_step_alert.is_none());
    }

    /// A candidate/approval from an earlier CT must not be reused after a new
    /// scan or a different CBCT detector is selected.
    fn clear_hdmm_ct_review(&mut self) {
        self.hdmm_ct_proposal = None;
        self.hdmm_ct_searching = false;
        self.hdmm_ct_approving = false;
        self.hdmm_ct_candidate_choice = None;
        self.hdmm_ct_review_note.clear();
        self.hdmm_ct_status.clear();
    }
}

#[derive(Debug, Clone)]
pub enum Error {
    DialogClosed,
    IoError(tokio::io::ErrorKind),
}

const MLX_HALL_CONF_DEFAULT_LABEL: &str = "0xC = Four-phase / default";
const MLX_HALL_CONF_FAST_LABEL: &str = "0x0 = Two-phase";

fn hall_conf_label_to_value(label: &str) -> u8 {
    match label {
        MLX_HALL_CONF_FAST_LABEL => 0x0,
        MLX_HALL_CONF_DEFAULT_LABEL => 0xC,
        "" => 0xC,
        _ => 0xC,
    }
}

fn hall_conf_value_to_label(value: u8) -> &'static str {
    match value {
        0x0 => MLX_HALL_CONF_FAST_LABEL,
        0xC => MLX_HALL_CONF_DEFAULT_LABEL,
        _ => MLX_HALL_CONF_DEFAULT_LABEL,
    }
}

/// One shared source of axis-specific limits for the live warning AND the
/// dotted Hall trace guides. Editing an un-applied gain/resolution control
/// MUST NOT enlarge the limits used during an existing stream.
#[derive(Debug, Clone, Copy)]
struct LiveHallRangeModel {
    digital_mt: [f64; 3],
    advisory_mt: [f64; 3],
    provenance: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct MlxHardware {
    firmware: String,
    boards: Vec<MlxBoardConfig>,
}

impl MlxHardware {
    fn uniform(&self) -> Option<MlxSensitivityStatus> {
        let mut uniform = None;
        for board in &self.boards {
            if board.busy { return None; }
            for (index, sensor) in board.sensors.iter().enumerate() {
                if board.present_mask & (1 << index) == 0 { continue; }
                if usize::from(sensor.index) != index { return None; }
                let [x, y, z] = sensor.resolution()?;
                if sensor.status != MlxRegisterStatus::Verified || x != y || y != z {
                    return None;
                }
                let status = MlxSensitivityStatus {
                    ok: true, gain: sensor.gain()?, resolution: x, hall_conf: sensor.hall_conf()?,
                };
                let identity = (status.gain, status.resolution, status.hall_conf, sensor.temperature_compensation()?);
                if uniform.as_ref().is_some_and(|(first, _)| *first != identity) {
                    return None;
                }
                uniform = Some((identity, status));
            }
        }
        uniform.map(|(_, status)| status)
    }

    fn metadata(&self) -> serde_json::Value {
        serde_json::json!({
            "format": "MLXBF002 settings sidecar v1",
            "desktop": option_env!("HE_BUILD_REVISION").unwrap_or(env!("CARGO_PKG_VERSION")),
            "hardware": self,
        })
    }
}

async fn read_mlx_hardware(client: HostClient<WireError>) -> Result<MlxHardware, String> {
    async_std::future::timeout(Duration::from_secs(5), async {
        let version = client.send_resp::<GetFirmwareVersion>(&()).await.map_err(|e| format!("{e:?}"))?;
        let firmware = String::from_utf8_lossy(&version).trim_end_matches('\0').to_owned();
        let presence = client.send_resp::<GetBoardPresence>(&()).await.map_err(|e| format!("{e:?}"))?;
        let mut boards = Vec::new();
        for index in 0..presence.sensor_masks.len() {
            let mut board = client.send_resp::<GetMlxBoardConfig>(&(index as u8)).await.map_err(|e| format!("{e:?}"))?;
            if board.board_id != index as u16 || board.busy {
                return Err(format!("Board {index} unavailable while the firmware is streaming"));
            }
            board.present_mask |= presence.sensor_masks[index];
            boards.push(board);
        }
        Ok(MlxHardware { firmware, boards })
    }).await.map_err(|_| "Timed out reading physical registers".to_owned())?
}

fn invalidate_mlx_calibration(context: &mut Context) {
    context.rigid_fit.clear_background_for_new_port();
    context.rigid_fit.invalidate_for_gk_calibration();
    context.rigid_fit.reset_input_guard_for_new_acquisition();
    context.raw_step_alert = None;
    context.live_fits = BoardLiveFits::default();
    context.sensor_traces.reset_histories();
    context.gk_calibration = GkCalibration::default();
    context.gk_calibration.status = "MLX configuration changed or is unknown. Retake background and stationary calibration.".into();
    if let Some(ranges) = dynamic_mask_ranges(context) {
        context.rigid_fit.dynamic_config_changed(ranges, context.latest_tracking_frame_us.unwrap_or(0));
    } else {
        context.rigid_fit.dynamic_config_changed([None, None, None], context.latest_tracking_frame_us.unwrap_or(0));
    }
}

fn mlx_sidecar_path(path: &std::path::Path) -> std::path::PathBuf {
    let mut metadata = path.as_os_str().to_os_string();
    metadata.push(".mlx.json");
    metadata.into()
}

fn live_hall_range_model(context: &Context) -> LiveHallRangeModel {
    let configured = context.mlx_status.as_ref().filter(|s| s.ok)
        .and_then(|s| nominal_symmetric_mlx_half_ranges_mt(
            s.gain, s.resolution, s.hall_conf));
    // Explicitly conservative fallback, never an assertion that any chip
    // is running the hardware-reset gain7/res0/four-phase configuration.
    let digital_mt = configured.unwrap_or([4.9152, 4.9152, 7.929856]);
    // The specific IMC option code is not verified. Use a provisional 25mT
    // analog guard against showing the entire digital range as safe.
    let advisory_mt = digital_mt.map(|digital| digital.min(25.0));
    LiveHallRangeModel {
        digital_mt,
        advisory_mt,
        provenance: if configured.is_some() {
            "Verified per-sensor MLX settings"
        } else {
            "UNVERIFIED conservative gain7/res0 reference; NOT actual chip settings"
        },
    }
}

fn live_hall_trace_guides(context: &Context) -> TraceRangeGuides {
    TraceRangeGuides {
        advisory_mt: live_hall_range_model(context).advisory_mt,
    }
}

fn live_hall_trace_limit_caption(context: &Context) -> String {
    let range = live_hall_range_model(context);
    format!(
        "DOTTED +/- advisory guides: Bx {:.2}, By {:.2}, Bz {:.2} mT; nominal digital +/- {:.2}/{:.2}/{:.2} mT. {}. Equal Bx/By guides overlap. Guides change only after a successful firmware configuration response, not by editing unapplied settings. Neither line is a verified analog saturation limit.",
        range.advisory_mt[0], range.advisory_mt[1], range.advisory_mt[2],
        range.digital_mt[0], range.digital_mt[1], range.digital_mt[2],
        range.provenance,
    )
}

/// Safety-oriented readout warning on the CURRENT frame of EVERY sensor,
/// not just the manually selected trace. The guides describe nominal digital
/// limits derived from verified register settings, not actual analog
/// acquisition-time register readbacks.
fn live_hall_range_status(context: &Context) -> String {
    let range = live_hall_range_model(context);
    let limits = range.digital_mt;
    let advisory_limits = range.advisory_mt;
    let provenance = range.provenance;
    let mut worst: Option<(f64, u16, u8, usize, f64)> = None;
    let mut invalid = 0u64;
    for board in context.sensor_traces.board_summaries() {
        invalid += board.invalid_samples;
        for (axis, peak) in board.latest_axis_peaks_mt.iter().enumerate() {
            if let Some((sensor, magnitude)) = peak {
                let fraction = magnitude / advisory_limits[axis];
                if worst.as_ref().is_none_or(|old| fraction > old.0) {
                    worst = Some((fraction, board.board_id, *sensor, axis, *magnitude));
                }
            }
        }
    }
    let source = format!(
        "Digital X/Y/Z +/-{:.2}/{:.2}/{:.2} mT; advisory X/Y/Z +/-{:.2}/{:.2}/{:.2} mT (25mT analog guard until option code verified; {provenance})",
        limits[0], limits[1], limits[2],
        advisory_limits[0], advisory_limits[1], advisory_limits[2]);
    match worst {
        Some((ratio, board, sensor, axis, measured)) => {
            let axis_name = ["Bx", "By", "Bz"][axis];
            let action = if ratio >= 0.80 {
                "RANGE ADVISORY (80%) — BACK OFF MAGNET"
            } else if ratio >= 0.65 {
                "RANGE CAUTION (65%) — approaching advisory limit"
            } else {
                "Below advisory warning thresholds"
            };
            format!(
                "{action} | raw board{board} sensor{sensor} {axis_name} latest |B|={measured:.3} mT / advisory {:.3} mT ({:.0}%) | {source}{}",
                advisory_limits[axis], ratio * 100.,
                if invalid > 0 { " | INVALID OR MISSING TRACE SAMPLES" } else { "" }
            )
        }
        None => format!("Hall range: awaiting all-sensor trace samples. {source}"),
    }
}

/// Only a detected raw discontinuity can latch this input guard.
fn critical_rigid_input_reason(step: sensor_trace::SuddenRawStep) -> String {
    let sensor_trace::SuddenRawStep { board_id, sensor, axis, delta_mt, .. } = step;
    format!(
        "raw Board {board_id} sensor {sensor} {} sudden {delta_mt:.2} mT step (>8 mT within 0.25 s)",
        ["Bx", "By", "Bz"][axis],
    )
}

fn raw_input_fault_status(reason: &str) -> String {
    format!(
        "SUSPECTED DIGITAL WRAPAROUND — {reason}. Rigid pose, HDMM prediction and independent fits suspended. Prior motion plots are frozen. Raw traces and acquisition continue. Review the field before acknowledging this fault."
    )
}

fn dynamic_masking_status_text(rigid: &RigidSummary, notice: &str) -> String {
    let Some(d) = &rigid.dynamic else {
        return format!("Default protection: any >8 mT raw step suspends the rigid pose until acknowledged. {notice}");
    };
    let status = match &d.pose_status {
        rigid_fit::PoseStatus::NoPose => "no pose since baseline".to_string(),
        rigid_fit::PoseStatus::Valid => "current pose VALID".to_string(),
        rigid_fit::PoseStatus::Suppressed(why) => format!("NO VALID CURRENT POSE: {why}"),
    };
    let cond = d.conditioning.as_ref().map(|c| format!(
        " · rank {} · σmin {:.0} · cond {:.1} · active boards {}",
        c.rank, c.singular_values[5], c.condition, c.active_boards)).unwrap_or_default();
    format!(
        "Active axes per board {:?} of 48 · unknown-branch axes {} · exclusions {} / recoveries {} / wraps {}+{} · {status}{cond} · suppressed {} · {} · {notice}",
        d.active_axes, d.unknown_axes, d.counters.exclusions, d.counters.recoveries,
        d.counters.wraps_away, d.counters.wraps_return, d.suppressed, d.provenance.join("; "))
}
fn tracking_fault_reset_button() -> iced::widget::Button<'static, Message> {
    button("Reset Tracking Fault").on_press(Message::ResetTrackingFault)
}

fn board_presence_text(presence: &BoardPresence) -> String {
    let mut lines = Vec::new();

    for board_index in 0..MAX_SENSOR_BOARDS {
        if presence.board_mask & (1u8 << board_index) == 0 {
            continue;
        }

        let sensor_count = presence.sensor_masks[board_index].count_ones();

        lines.push(format!(
            "Board {}: {}/16 sensors",
            board_index,
            sensor_count,
        ));
    }

    if lines.is_empty() {
        "Connected boards: none detected".to_string()
    } else {
        format!("Connected boards:\n{}", lines.join("\n"))
    }
}

fn ui_scale_factor(context: &Context) -> f32 {
    (1.0 + 0.10 * f32::from(context.ui_scale_steps)).clamp(0.60, 2.00)
}

fn mlx_status_text(context: &Context) -> String {
    match &context.mlx_status {
        Some(status) => format!(
            "Current: ok={} · gain={} · resolution={} · hall_conf=0x{:X}",
            status.ok,
            status.gain,
            status.resolution,
            status.hall_conf,
        ),
        None => "Current: unknown or mixed".to_string(),
    }
}

fn mlx_timing_text(context: &Context) -> String {
    match &context.mlx_timing_status {
        Some(status) if status.ok => format!(
            "Timing: board {} sensor {} · reg02=0x{:02X}{:02X} · OSR={} · DIG_FILT={} · OSR2={} · axis={} us · temp={} us · XYZ+T predicted={} us",
            status.board_id,
            status.sensor_index,
            status.register_02_msb,
            status.register_02_lsb,
            status.osr,
            status.dig_filt,
            status.osr2,
            status.magnetic_axis_conversion_time_us,
            status.temperature_conversion_time_us,
            status.xyz_t_single_measurement_time_us,
        ),
        Some(_) => "Timing: no detected sensor".to_string(),
        None => "Timing: not read yet".to_string(),
    }
}

fn board_cadence_text(summary: &BoardFitSummary) -> String {
    match (
        summary.frame_rate_hz,
        summary.frame_period_ms,
        summary.frame_span_ms,
    ) {
        (Some(rate_hz), Some(period_ms), Some(span_ms)) => format!(
            "Board {} · Cadence: {:.3} Hz · cycle {:.2} ms · acquisition span {:.2} ms · frame {} · incomplete {}",
            summary.board_id,
            rate_hz,
            period_ms,
            span_ms,
            summary
                .current_frame_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "-".to_string()),
            summary.incomplete_frames,
        ),
        _ => format!(
            "Board {} · Cadence: waiting for completed frames · frame {} · incomplete {}",
            summary.board_id,
            summary
                .current_frame_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "-".to_string()),
            summary.incomplete_frames,
        ),
    }
}

fn board_fit_status_text(summary: &BoardFitSummary) -> String {
    let duration_text = summary
        .last_fit_duration_ms
        .map(|ms| format!("{:.1} ms", ms))
        .unwrap_or_else(|| "-".to_string());

    format!(
        "Board {} · Fit worker: {} · completed {} · last {}",
        summary.board_id,
        if summary.fit_in_progress { "busy" } else { "idle" },
        summary.completed_fit_count,
        duration_text,
    )
}

fn rigid_fit_status_text(summary: &RigidSummary) -> String {
    let name = summary.profile_name.as_deref().unwrap_or("No calibrated profile loaded");
    let mut text = format!(
        "Rigid 6-DOF · {} · {} · {} · worker {} · completed {} · rejected {} · last {:.1} ms",
        name, if summary.enabled { "enabled" } else { "disabled" }, summary.status,
        if summary.busy { "busy" } else { "idle" },
        summary.completed, summary.rejected, summary.last_duration_ms.unwrap_or(0.0)
    );
    if let Some(result) = &summary.result {
        let p = result.pose;
        text.push_str(&format!(
            "\nAbsolute pose: translation [{:.3}, {:.3}, {:.3}] mm, rotation vector [{:.3}, {:.3}, {:.3}] deg, field RMSE {:.5} mT, sensors {}",
            p[0], p[1], p[2], p[3].to_degrees(), p[4].to_degrees(), p[5].to_degrees(),
            result.rmse_mt, result.sensor_count
        ));
    }
    if let (Some(t), Some(angle)) = (summary.translation_from_zero, summary.rotation_from_zero_deg) {
        text.push_str(&format!(
            "\nRelative to rigid zero: dx={:.3}, dy={:.3}, dz={:.3} mm; rotation={:.3} deg",
            t[0], t[1], t[2], angle
        ));
    }
    text
}

fn sensor_position_from_index(sensor_index: usize) -> (f32, f32, f32) {
    SENSOR_POSITIONS_MM[sensor_index]
}

fn sensor_address_from_index(board_id: u16, sensor_index: usize) -> u8 {
    let address = 0x0C + sensor_index as u8;

    if board_id == 2 {
        address ^ 0b0100_0000
    } else {
        address
    }
}

fn compact_sample_to_sensor_field(
    frame: &BoardFrame,
    sensor_index: usize,
) -> Option<SensorField> {
    if frame.sensor_mask & (1u16 << sensor_index) == 0 {
        return None;
    }

    let sample = frame.samples[sensor_index];

    let magnetic_value = |value: f32| {
        if value.is_finite() {
            Some(MagneticValue::uT(value as f64))
        } else {
            None
        }
    };

    let temperature = if sample.temperature_c.is_finite() {
        Some(TempValue::Celsius(sample.temperature_c as f64))
    } else {
        None
    };

    Some(SensorField {
        field: MagneticField {
            x: magnetic_value(sample.bx_ut),
            y: magnetic_value(sample.by_ut),
            z: magnetic_value(sample.bz_ut),
            t: temperature,
        },
        board_id: frame.board_id,
        frame_id: frame.frame_id,
        position: sensor_position_from_index(sensor_index),
        address: sensor_address_from_index(frame.board_id, sensor_index),
        time: frame.base_time_us + u64::from(sample.time_offset_us),
    })
}

fn log_status_text(context: &Context) -> String {
    let megabytes = context.logged_bytes as f64 / 1_000_000.0;

    if let Some(writer) = &context.file_writer {
        let state = if context.log_stop_requested {
            "draining"
        } else if context.stream_status == "receiving" {
            "recording"
        } else {
            "open / waiting for stream"
        };
        let stats = writer.snapshot();
        let pending = stats.pending();
        let rate = writer.frames_per_second;
        let eta = if context.log_stop_requested && pending > 0 && rate > 0.0 {
            format!(" · estimated drain {:.1} s + final sync", pending as f64 / rate)
        } else {
            String::new()
        };
        return format!(
            "Log: {state} · {:.2} MB written · {} frames written this session · {:.0} frames/s · {pending} pending (peak {} of {}){eta}{}",
            stats.bytes as f64 / 1e6, stats.written, rate, stats.queue_high_water,
            raw_logger::QUEUE_FRAMES, log_loss_status(stats),
        );
    }

    if context.log_resume_available {
        format!("Log: closed / append available · {:.2} MB · compact board-frame v2 format",megabytes)
    } else if context.log_file_path.is_some() {
        "Log: filename SELECTED — NOT recording. Press Start Logging · compact board-frame v2 format".into()
    } else {
        "Log: no filename selected — NOT recording · compact board-frame v2 format".into()
    }
}

fn log_loss_status(stats: raw_logger::LogStats) -> String {
    if stats.queue_drops == 0 && stats.writer_unavailable == 0 && stats.upstream_missing == 0 {
        return String::new();
    }
    format!(
        " · FRAME LOSS: {} dropped (queue full), {} dropped (writer unavailable), {} missing before logging (device frame-ID gaps)",
        stats.queue_drops, stats.writer_unavailable, stats.upstream_missing,
    )
}

fn all_diagnostics_text(context: &Context) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "Stream: {} · host frames received {}",
        if context.stream_status.is_empty() {
            "idle"
        } else {
            context.stream_status.as_str()
        },
        context.received_stream_frames,
    ));
    lines.push(log_status_text(context));
    if !context.log_notice.is_empty() { lines.push(format!("Log notice: {}", context.log_notice)); }
    if let Some(path) = &context.log_file_path { lines.push(format!("Log filename (current or last): {}", path.display())); }
    lines.push(rigid_fit_status_text(&context.rigid_fit.summary()));
    for event in &context.tracking_fault_events {
        let device = event.sample_or_frame_us.map_or_else(|| "unavailable".into(), |t| t.to_string());
        lines.push(format!(
            "Tracking fault {} | host Unix ms {} | device {} (us) {} | {} frame {} | {}",
            event.action, event.unix_ms, if event.action == "latched" { "sample" } else { "latest frame" },
            device, if event.replay { "replay" } else { "live" }, event.frame_count, event.reason,
        ));
    }

    for summary in context.live_fits.board_summaries() {
        lines.push(board_cadence_text(&summary));
        lines.push(board_fit_status_text(&summary));
    }

    lines.join("\n")
}

// Keep the archived RigidProfile Deserialize-only schema unchanged while
// exporting enough candidate information for offline review and replay.
fn p_to_json(p: &RigidProfile) -> serde_json::Value {
    serde_json::json!({
        "name":p.name, "coordinate_frame":p.coordinate_frame, "origin_mm":p.origin_mm,
        "boards":p.boards.iter().map(|b| serde_json::json!({
            "raw_board_id":b.raw_board_id,"sensors_mm":b.sensors_mm,
            "raw_to_world":b.raw_to_world,"background_mt":b.background_mt,
            "sensor_gains":b.sensor_gains
        })).collect::<Vec<_>>(),
        "magnets":p.magnets.iter().map(|m| serde_json::json!({
            "center_mm":m.center_mm,"axis":m.axis,
            "diameter_mm":m.diameter_mm,"thickness_mm":m.thickness_mm,
            "remanence_mt":m.remanence_mt
        })).collect::<Vec<_>>(),
        "initial_pose":p.initial_pose,"lower_bounds":p.lower_bounds,
        "upper_bounds":p.upper_bounds,"max_rmse_mt":p.max_rmse_mt
    })
}

type TrackingProfileImport = (RigidProfile, Option<[[[f64; 3]; 16]; 3]>, Option<bool>, bool);

fn load_tracking_profile(source: &str) -> Result<TrackingProfileImport, String> {
    let value: serde_json::Value = serde_json::from_str(source).map_err(|e| e.to_string())?;
    if value["format"].as_str() == Some("gk_experiment_calibration_inputs_v1") {
        let candidate = value.pointer("/calibration_candidate/candidate_profile")
            .filter(|p| !p.is_null()).ok_or("Export has no calibrated profile")?;
        let profile = RigidProfile::from_json(&candidate.to_string())?;
        let background = serde_json::from_value(value["background_raw_mt"].clone())
            .map_err(|e| e.to_string())?;
        return Ok((profile, background, value["marker_free_stage"].as_bool(), true));
    }
    let profile = RigidProfile::from_json(source)?;
    let gk = profile.name.starts_with("GK ") && profile.coordinate_frame.as_deref() == Some("DICOM_LPS_mm");
    let marker_free = profile.name.starts_with("GK marker-free").then_some(true);
    Ok((profile, None, marker_free, gk))
}

fn save_gk_background_file(
    window: &dyn iced::Window,
) -> impl Future<Output = Option<PathBuf>> + use<> {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Export NEW no-magnet GK background (48 raw sensor vectors)")
        .set_file_name("gk_raw_hall_background.json")
        .add_filter("JSON", &["json"])
        .set_parent(&window);
    async move { dialog.save_file().await.map(|handle|handle.path().to_path_buf()) }
}

fn import_gk_background_file(
    window: &dyn iced::Window,
) -> impl Future<Output = Option<PathBuf>> + use<> {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Import previously saved no-magnet GK background for the SAME setup")
        .add_filter("JSON", &["json"])
        .set_parent(&window);
    async move { dialog.pick_file().await.map(|handle|handle.path().to_path_buf()) }
}

fn pick_reviewed_hdmm_sticker_file(
    window: &dyn iced::Window,
) -> impl Future<Output = Option<PathBuf>> + use<> {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Import reviewed HDMM CT marker location (NOT raw bright-object candidates)")
        .add_filter("HDMM sticker geometry JSON", &["json"])
        .set_parent(&window);
    async move {
        dialog.pick_file().await.map(|handle| handle.path().to_path_buf())
    }
}

fn save_gk_calibration_file(
    window: &dyn iced::Window,
) -> impl Future<Output = Option<PathBuf>> + use<> {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Save NEW GK calibration inputs JSON (existing files are protected)")
        .set_file_name("gk_calibration_inputs.json")
        .add_filter("JSON", &["json"])
        .set_parent(&window);
    async move { dialog.save_file().await.map(|handle| handle.path().to_path_buf()) }
}

fn open_rigid_profile(
    window: &dyn iced::Window,
) -> impl Future<Output = Option<PathBuf>> + use<> {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Select rigid-body geometry/calibration JSON")
        .add_filter("JSON", &["json"])
        .set_parent(&window);
    async move { dialog.pick_file().await.map(|handle| handle.path().to_path_buf()) }
}

fn select_cbct_zip(
    window: &dyn iced::Window,
) -> impl Future<Output = Option<PathBuf>> + use<> {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Import CBCT/DICOM ZIP series (read-only geometry preview)")
        .add_filter("ZIP DICOM series", &["zip"])
        .set_parent(&window);
    async move { dialog.pick_file().await.map(|handle| handle.path().to_path_buf()) }
}

fn select_cbct_directory(
    window: &dyn iced::Window,
) -> impl Future<Output = Option<PathBuf>> + use<> {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Select directory containing a complete DICOM series")
        .set_parent(&window);
    async move { dialog.pick_folder().await.map(|handle| handle.path().to_path_buf()) }
}

fn select_cbct_detections_json(
    window: &dyn iced::Window,
) -> impl Future<Output = Option<PathBuf>> + use<> {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Load existing reviewed CBCT detector output (detections.json)")
        .add_filter("CBCT detector JSON", &["json"])
        .set_parent(&window);
    async move { dialog.pick_file().await.map(|handle| handle.path().to_path_buf()) }
}

fn pick_offline_replay_file(
    window: &dyn iced::Window,
) -> impl Future<Output = Option<PathBuf>> + use<> {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Open READ-ONLY MLXBF002 board-frame recording")
        .add_filter("MLXBF002 recording", &["bin"])
        .set_parent(&window);
    async move { dialog.pick_file().await.map(|handle| handle.path().to_path_buf()) }
}

async fn load_offline_replay_file(
    path: PathBuf,
) -> Result<Arc<OfflineRecording>, String> {
    async_std::task::spawn_blocking(move || OfflineRecording::load(&path)).await
}

async fn run_cbct_import_off_thread(
    path: PathBuf,
    variant: cbct_geometry::CbctDetectorVariant,
    regions: Option<PathBuf>,
    progress: Arc<std::sync::Mutex<cbct_geometry::ImportProgress>>,
) -> Result<cbct_geometry::CbctGeometry, String> {
    // Snapshot method BEFORE launch. Hybrid algorithm is maintained Python code,
    // not an external notebook selected at run time.
    async_std::task::spawn_blocking(move || {
        if variant.requires_regions() {
            cbct_geometry::import_dicom_with_regions(&path,variant,regions.as_deref(),progress)
        } else {
            cbct_geometry::import_dicom_with_variant(&path,variant,progress)
        }
    }).await
}

fn select_cbct_region_file(
    window: &dyn iced::Window,
) -> impl Future<Output = Option<PathBuf>> + use<> {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Select the spatial CT region file for THIS setup (gk_ct_spatial_regions_v1)")
        .add_filter("Spatial region JSON", &["json"])
        .set_parent(&window);
    async move { dialog.pick_file().await.map(|handle| handle.path().to_path_buf()) }
}

/// Operator review state for the geometry currently loaded, if spatial.
fn spatial_review(context: &Context) -> cbct_geometry::SpatialReview {
    let key = context.cbct_geometry.as_ref().map(|g| g.review_key());
    cbct_geometry::SpatialReview {
        overlay_reviewed: key.is_some() && context.cbct_overlay_reviewed_for == key,
        inferred_chips_approved: key.is_some() && context.cbct_inferred_approved_for == key,
    }
}

fn open_with_system_viewer(path: &std::path::Path) -> std::io::Result<std::process::Child> {
    let mut command = if cfg!(windows) {
        std::process::Command::new("explorer.exe")
    } else if cfg!(target_os="macos") {
        std::process::Command::new("open")
    } else {
        std::process::Command::new("xdg-open")
    };
    command.arg(path).spawn()
}

/// One JSON line per logging session event, linked to the recording file.
fn record_log_session(context: &Context, path: &std::path::Path, event: &str,
                      writer: Option<&RawLogger>, outcome: Option<&Result<(), String>>) -> Result<(), String> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64()).unwrap_or(f64::NAN);
    let (exe_sha256, exe_path) = match sha256::running_executable() {
        Ok((digest, path)) => (Some(digest.clone()), Some(path.display().to_string())),
        Err(error) => (None, Some(format!("UNAVAILABLE: {error}"))),
    };
    let stats = writer.map(RawLogger::snapshot);
    let drain = writer.and_then(RawLogger::drain_report);
    let record = serde_json::json!({
        "format": "MLXBF002 logger session diagnostics v1",
        "event": event,
        "unix_time_s": now,
        "session_started_unix_s": context.log_session_started.map(|s| s.0),
        "appended_to_existing_log": context.log_session_started.map(|s| s.1),
        "recording": path.file_name().map(|n| n.to_string_lossy().into_owned()),
        "desktop_build": option_env!("HE_BUILD_REVISION").unwrap_or(env!("CARGO_PKG_VERSION")),
        "executable_sha256": exe_sha256,
        "executable_path": exe_path,
        "queue_capacity_frames": raw_logger::QUEUE_FRAMES,
        "queue_high_water_frames": stats.map(|s| s.queue_high_water),
        "frames_accepted": stats.map(|s| s.accepted),
        "frames_written": stats.map(|s| s.written),
        "bytes_total": stats.map(|s| s.bytes),
        "dropped_queue_full": stats.map(|s| s.queue_drops),
        "dropped_writer_unavailable": stats.map(|s| s.writer_unavailable),
        "upstream_missing_frames": stats.map(|s| s.upstream_missing),
        "pending_at_stop_frames": drain.map(|d| d.pending_at_stop),
        "drain_writes_s": drain.map(|d| d.write_drain.as_secs_f64()),
        "drain_including_final_sync_s": drain.map(|d| d.total_drain.as_secs_f64()),
        "result": outcome.map(|r| match r { Ok(()) => "synced_and_closed".to_string(), Err(e) => format!("error: {e}") }),
    });
    raw_logger::append_diagnostics(path, &record)
        .map_err(|error| format!("Logger diagnostics not saved ({error})"))
}

fn short_sha() -> String {
    match sha256::running_executable() {
        Ok((digest, _)) => digest[..16].to_string(),
        Err(_) => "unavailable".into(),
    }
}

async fn find_hdmm_ct_candidates_off_thread(
    geometry: cbct_geometry::CbctGeometry,
) -> Result<HdmmProposal, String> {
    async_std::task::spawn_blocking(move || hdmm_ct_workflow::find_candidates(geometry)).await
}

async fn approve_hdmm_ct_candidate_off_thread(
    proposal: HdmmProposal,
    candidate_id: String,
    note: String,
) -> Result<HdmmApprovedFile, String> {
    async_std::task::spawn_blocking(move ||
        hdmm_ct_workflow::approve_candidate(proposal, candidate_id, note)
    ).await
}

async fn run_cbct_dependency_check_off_thread() -> Result<String,String> {
    async_std::task::spawn_blocking(cbct_geometry::inspect_dicom_environment).await
}

fn open_file(
    window: &dyn iced::Window,
) -> impl Future<Output = Result<rfd::FileHandle, Error>> + use<> {
    let dialog = rfd::AsyncFileDialog::new()
        .set_title("Select a NEW log filename (existing files are protected)")
        .set_directory("/")
        .add_filter("bin", &["bin"])
        .set_parent(&window);

    async move {
        let picked_file = dialog.save_file().await.ok_or(Error::DialogClosed);
        
        picked_file
        
    }
}

async fn get_single_value(board: u32, sensor: u32, client: HostClient<WireError>) -> SensorField {
    let args = (board, sensor);
    client.send_resp::<SingleFieldValue>(&args).await.unwrap()
}

async fn restart_field_stream(client: HostClient<WireError>, expected: MlxHardware) -> Result<(), String> {
    // App restarts can leave the firmware's spawned stream task alive.
    // Always request termination first, allow the current acquisition/publish
    // cycle to drain, then start one fresh task.
    let _ = async_std::future::timeout(Duration::from_secs(3), client.send_resp::<StopFieldStream>(&())).await;
    async_std::task::sleep(Duration::from_millis(100)).await;
    let actual = read_mlx_hardware(client.clone()).await?;
    if actual != expected || actual.uniform().is_none() {
        return Err("Hardware settings changed since verification. Read them again and recalibrate.".into());
    }

    async_std::future::timeout(Duration::from_secs(5), client.send_resp::<StartFieldStream>(&()))
        .await.map_err(|_| "Timed out verifying firmware acquisition settings".to_owned())?
        .map_err(|err| format!("{err:?}"))
}

async fn get_board_presence(client: HostClient<WireError>) -> BoardPresence {
    client
        .send_resp::<GetBoardPresence>(&())
        .await
        .unwrap_or_default()
}

async fn get_mlx_timing(client: HostClient<WireError>) -> MlxTimingStatus {
    client
        .send_resp::<GetMlxTiming>(&())
        .await
        .unwrap_or_default()
}

async fn field_subscribe(client: HostClient<WireError>) -> Option<SensorSubscription> {
    let subs = client.subscribe_exclusive::<BoardFrameTopic>(64).await.ok()?;
    Some(SensorSubscription::new(subs))
}

async fn relay_live_frames(
    mut frames: impl futures::Stream<Item = BoardFrame> + Unpin,
    ingress: LogIngress,
    ui: UnboundedSender<BoardFrame>,
) {
    use futures::StreamExt;

    loop {
        let frame = tokio::select! {
            _ = ui.closed() => break,
            frame = frames.next() => frame,
        };
        let Some(frame) = frame else { break; };
        ingress.offer(&frame);
        if ui.send(frame).is_err() {
            break;
        }
    }
}

async fn stop_field_stream(client: HostClient<WireError>) -> () {
    client.send_resp::<StopFieldStream>(&()).await.unwrap()
}

async fn run_fit_job(job: FitJob) -> FitCompletion {
    async_std::task::spawn_blocking(move || job.run()).await
}

async fn run_rigid_fit_job(job: RigidFitJob) -> RigidFitCompletion {
    async_std::task::spawn_blocking(move || job.run()).await
}

async fn run_masked_fit_job(job: rigid_fit::MaskedFitJob) -> rigid_fit::MaskedFitCompletion {
    async_std::task::spawn_blocking(move || job.run()).await
}

/// Ranges for dynamic masking: verified firmware settings, or for a loaded
/// historical recording the explicit, recorded December 1 inferred profile.
fn dynamic_mask_ranges(context: &Context) -> Option<[Option<channel_mask::BoardRange>; 3]> {
    if let Some(status) = context.mlx_status.as_ref().filter(|s| s.ok) {
        let range = channel_mask::BoardRange::verified(status.gain, status.resolution, status.hall_conf)?;
        return Some([Some(range.clone()), Some(range.clone()), Some(range)]);
    }
    if context.offline_replay.is_some() {
        let range = channel_mask::BoardRange::inferred_dec01();
        return Some([Some(range.clone()), Some(range.clone()), Some(range)]);
    }
    None
}

/// Appends mask, conditioning and pose-status lines next to an open recording.
fn write_dynamic_mask_log(context: &mut Context) {
    let lines = context.rigid_fit.take_dynamic_log();
    if lines.is_empty() || context.file_writer.is_none() { return; }
    let Some(path) = context.log_file_path.as_ref() else { return; };
    let mut target = path.as_os_str().to_os_string();
    target.push(".mask.jsonl");
    use std::io::Write;
    let written = std::fs::OpenOptions::new().create(true).append(true).open(&target)
        .and_then(|mut file| { for line in &lines { writeln!(file, "{line}")?; } Ok(()) });
    if let Err(err) = written {
        context.dynamic_masking_notice = format!("Mask diagnostics not saved: {err}");
    }
}

/// One shared path for frames from hardware and read-only offline replay.
/// Replay never drives the logging writer or pretends to be a live stream.
fn ingest_board_frame(
    context: &mut Context, frame: BoardFrame, from_replay: bool,
) -> Task<Message> {
    context.received_stream_frames =
        context.received_stream_frames.saturating_add(1);
    context.latest_tracking_frame_us = Some(frame.base_time_us);
    if !from_replay {
        context.stream_status = "receiving".to_string();
    }
    let mut fit_job = None;
    for sensor_index in 0..frame.samples.len() {
        let Some(field) = compact_sample_to_sensor_field(&frame, sensor_index)
        else { continue };
        if let Some(job) = context.live_fits.update(field.clone()) {
            fit_job = Some(job);
        }
        context.sensor_traces.update(&field);
        context.ping_field = Some(field);
    }
    // Protect the *pose*, not merely the warning banner. A faulty raw
    // channel anywhere on any available receiver invalidates the current
    // synchronized input set. The raw trace and optional original-source
    // logging continue for forensic review. No unwrapping is attempted.
    let dynamic = context.rigid_fit.dynamic_enabled();
    if dynamic && context.raw_step_alert.is_none() {
        // Research path: the >8 mT detector still latches the alert and
        // suspends independent fits and calibration capture. The rigid pose
        // is instead gated per axis by the channel mask and conditioning.
        if let Some(step) = context.sensor_traces.latched_raw_step() {
            let reason = critical_rigid_input_reason(step);
            context.raw_step_alert = Some(reason.clone());
            context.live_fits.suspend_for_input_fault();
            context.record_tracking_fault_event(
                "latched (dynamic masking: affected axes excluded, rigid pose gated)",
                Some(step.time_us), reason.clone());
            if context.gk_calibration.capturing.take().is_some() {
                context.gk_calibration.status = format!(
                    "CALIBRATION CAPTURE ABORTED: unreliable Hall input ({reason})");
            }
        }
    }
    if !dynamic && context.rigid_fit.input_unreliable().is_none() {
        if let Some(step) = context.sensor_traces.latched_raw_step() {
            let reason = critical_rigid_input_reason(step);
            context.rigid_fit.block_unreliable_input(reason.clone());
            context.live_fits.suspend_for_input_fault();
            context.record_tracking_fault_event("latched", Some(step.time_us), reason.clone());
            // Any in-progress GK calibration capture is also compromised.
            // Do not let discontinuous data become a new calibration reference.
            if context.gk_calibration.capturing.take().is_some() {
                context.gk_calibration.status = format!(
                    "CALIBRATION CAPTURE ABORTED: unreliable Hall input ({reason})"
                );
            }
        }
    }
    // A recording alone is not a new measurement/background reference.
    // Keep experimental calibration commands exclusively on live hardware.
    if !from_replay { context.gk_calibration.accept_frame(&frame); }
    let mut tasks = Vec::new();
    if dynamic {
        if let Some(job) = context.rigid_fit.receive_frame_dynamic(
            &frame, context.tracking_mode == TrackingMode::Rigid6Dof,
        ) {
            tasks.push(Task::perform(run_masked_fit_job(job), Message::MaskedFitCompleted));
        }
        write_dynamic_mask_log(context);
    } else if let Some(job) = context.rigid_fit.receive_frame(
        &frame, context.tracking_mode == TrackingMode::Rigid6Dof,
    ) {
        tasks.push(Task::perform(run_rigid_fit_job(job), Message::RigidFitCompleted));
    }
    if context.rigid_fit.input_unreliable().is_none() && context.raw_step_alert.is_none() {
        if let Some(job) = fit_job {
            tasks.push(Task::perform(run_fit_job(job), Message::FitCompleted));
        }
    }
    Task::batch(tasks)
}

fn update(context: &mut Context, message: Message) -> Task<Message> {

    //println!("{:#?}", message);
    match message {
        Message::LoadOfflineReplay => {
            if context.offline_replay.is_some() || context.replay_loading
                || (context.stream_status != "idle" && !context.stream_status.is_empty())
                || context.file_writer.is_some() || context.log_stop_requested
                || context.log_file_dialog_open
            {
                context.replay_notice = "Stop the hardware stream, finish/close logging, and unload any existing replay before opening a recording.".into();
                return Task::none();
            }
            context.replay_loading = true;
            context.replay_notice = "Selecting an existing MLXBF002 recording for READ-ONLY replay".into();
            iced::window::oldest()
                .and_then(|id| iced::window::run(id, pick_offline_replay_file))
                .then(Task::future)
                .map(Message::ReplayFilePicked)
        }
        Message::ReplayFilePicked(picked) => {
            if let Some(path) = picked {
                context.replay_notice = format!("Reading and validating: {}", path.display());
                Task::perform(load_offline_replay_file(path), Message::ReplayLoaded)
            } else {
                context.replay_loading = false;
                context.replay_notice = "Replay selection cancelled; no data modified.".into();
                Task::none()
            }
        }
        Message::ReplayLoaded(result) => {
            context.replay_loading = false;
            match result {
                Ok(recording) => {
                    let presence = recording.presence();
                    context.replay_notice = format!(
                        "OFFLINE REPLAY (READ ONLY): {} frames across {:.2}s; {} out-of-order board timestamps. The raw log does NOT contain per-chip gain/resolution or CT calibration. Any prior live calibration is cleared: explicitly load a verified matching rigid profile for optional motion fitting.",
                        recording.total_frames(), recording.duration_s(),
                        recording.reordered_timestamps(),
                    );
                    context.offline_replay = Some(OfflineReplay::new(recording));
                    context.sensor_traces = SensorTraceState::default();
                    context.board_presence = presence.clone();
                    context.sensor_traces.set_presence(presence.clone());
                    context.live_fits = BoardLiveFits::default();
                    context.live_fits.set_fit_enabled(context.tracking_mode == TrackingMode::Independent);
                    context.live_fits.set_presence(presence.clone());
                    // A live-session profile/HDMM target must never silently
                    // carry over to a historical log with unrelated geometry.
                    // A matching rigid profile may be loaded explicitly AFTER
                    // replay opens; raw field traces work without a profile.
                    context.rigid_fit.invalidate_for_gk_calibration();
                    context.rigid_fit.reset_input_guard_for_new_acquisition();
                    context.raw_step_alert = None;
                    context.rigid_fit.set_presence(presence);
                    context.gk_calibration = GkCalibration::default();
                    context.magnet_setup.recalibration_required = false;
                    context.cbct_geometry = None;
                    context.hdmm_marker_coordinate_input.clear();
                    context.hdmm_sticker_source_status.clear();
                    context.clear_hdmm_ct_review();
                    context.cbct_status = "Old live CBCT setup cleared when offline recording was loaded; explicitly import matching provenance for further analysis.".into();
                    context.mlx_status = None; // Historical log lacks true register settings.
                            context.received_stream_frames = 0;
                    context.dashboard_tab = DashboardTab::LiveTracking;
                    context.stream_status = "idle".into();
                }
                Err(err) => {
                    context.replay_notice = format!("REPLAY LOAD FAILED: {err}; original file unchanged.");
                }
            }
            Task::none()
        }
        Message::ReplayPlay => {
            if let Some(replay) = &mut context.offline_replay {
                replay.play();
            }
            Task::none()
        }
        Message::ReplayPause => {
            if let Some(replay) = &mut context.offline_replay {
                replay.pause();
                // Retain plotted history and invalidate in-flight fits so a
                // delayed completion cannot arrive while replay is paused.
                context.rigid_fit.stop_stream();
            }
            Task::none()
        }
        Message::ReplayRestart => {
            if let Some(replay) = &mut context.offline_replay {
                replay.restart();
                context.sensor_traces.reset_histories();
                context.live_fits.reset_for_replay();
                context.live_fits.set_fit_enabled(context.tracking_mode == TrackingMode::Independent
                    && !context.magnet_setup.recalibration_required);
                context.rigid_fit.reset_input_guard_for_new_acquisition();
                context.raw_step_alert = None;
                context.received_stream_frames = 0;
                context.replay_notice = "Replay reset to first frame. Press Play; no original file was changed.".into();
            }
            Task::none()
        }
        Message::ReplayUnload => {
            if context.offline_replay.take().is_some() {
                let none = BoardPresence::default();
                context.rigid_fit.set_presence(none.clone());
                context.sensor_traces = SensorTraceState::default();
                context.live_fits = BoardLiveFits::default();
                context.board_presence = none;
                context.mlx_status = None;
                context.ping_field = None;
                context.stream_status = "idle".into();
                context.received_stream_frames = 0;
                context.replay_notice = "Offline recording unloaded. Live hardware may be selected; a new stream must re-detect its boards.".into();
            }
            Task::none()
        }
        Message::ReplaySpeedSelected(speed) => {
            if let Some(replay) = &mut context.offline_replay {
                replay.speed = speed;
            }
            Task::none()
        }
        Message::ReplayTick => {
            let frames = context.offline_replay.as_mut()
                .map(|replay| replay.tick()).unwrap_or_default();
            let mut tasks = Vec::new();
            for frame in frames {
                tasks.push(ingest_board_frame(context, frame, true));
            }
            if context.offline_replay.as_ref().is_some_and(|replay| replay.finished()) {
                // Do not discard a solver job still completing from the last
                // replay frames; results are visibly research-only.
                context.replay_notice = "OFFLINE REPLAY COMPLETE. Source unchanged; last accepted rigid fit (if a matching profile was explicitly loaded) may still be finishing.".into();
            }
            Task::batch(tasks)
        }
        Message::PortSelected(serial_port_info) => {
            if context.offline_replay.is_some() || context.replay_loading {
                context.replay_notice = "Unload offline replay before switching to a live controller.".into();
                return Task::none();
            }
            context.sensor_watcher = Some(SensorWatcher::new(&serial_port_info));
            context.board_presence = BoardPresence::default();
            context.live_fits = BoardLiveFits::default();
            context.rigid_fit.clear_background_for_new_port();
            context.rigid_fit.invalidate_for_gk_calibration();
            context.rigid_fit.reset_input_guard_for_new_acquisition();
            context.raw_step_alert = None;
            context.gk_calibration = GkCalibration::default();
            context.sensor_traces = SensorTraceState::default();
            context.mlx_status = None;
            context.mlx_session = context.mlx_session.wrapping_add(1);
            context.mlx_hardware = None;
            context.mlx_pending = false;
            context.mlx_diagnostic.clear();
            context.hdmm_marker_coordinate_input.clear();
            context.hdmm_sticker_source_status.clear();
            context.clear_hdmm_ct_review();
            context.dashboard_tab = DashboardTab::LiveTracking;
            context.tracking_mode = TrackingMode::Rigid6Dof;
            context.stream_status = "idle".to_string();
            context.received_stream_frames = 0;
            Task::none()
        }
        Message::UpdatePorts => {
            let ports = serialport::available_ports()
                .unwrap_or(Vec::new())
                .into_iter()
                .map(SerialPortInfo)
                .collect();
            let port_info = context.sensor_watcher.as_ref().map(|s| s.port_info());
            context.sensors = combo_box::State::<_>::with_selection(ports, port_info);
            Task::none()
        }
        Message::UpdatePingBoard(s) => {
            context.ping_args.board = s;
            Task::none()
        }
        Message::UpdatePingSensor(s) => {
            context.ping_args.sensor = s;
            Task::none()
        }
        Message::GetField => {
            if context.offline_replay.is_some() { return Task::none(); }
            if let Some(sw) = &context.sensor_watcher {
                let board = &context.ping_args.board;
                let sensor = &context.ping_args.sensor;
                let board = board.parse().unwrap_or(0);
                let sensor = sensor.parse().unwrap_or(0);

                let client = sw.get_client();
                Task::perform(
                    get_single_value(board, sensor, client), 
                    Message::RecievedField,
                )
            } else {
                Task::none()
            }

        }
        Message::CalibrateBoardMagnet(board_id) => {
            context.live_fits.calibrate_board_magnet(board_id);
            Task::none()
        }
        Message::CaptureBoardBackground(board_id) => {
            context.live_fits.capture_board_background(board_id);
            Task::none()
        }
        Message::SelectBoardMagnetPreset { board_id, preset } => {
            context.live_fits.set_board_magnet_preset(board_id, preset);
            Task::none()
        }
        Message::SelectMagnetLocations(preset) => {
            if context.magnet_setup.recalibration_required || context.marker_free_stage { return Task::none(); }
            if preset == MagnetLocationPreset::A1Demo {
                context.live_fits.clear_gk_magnets();
            }
            context.rigid_fit.select_location_preset(preset);
            Task::none()
        }
        Message::LoadRigidProfile => {
            iced::window::oldest()
                .and_then(|id| iced::window::run(id, open_rigid_profile))
                .then(Task::future)
                .map(Message::RigidProfilePicked)
        }
        Message::RigidProfilePicked(path) => {
            if let Some(path) = path {
                match std::fs::read_to_string(&path)
                    .map_err(|e| e.to_string())
                    .and_then(|src| load_tracking_profile(&src)) {
                    Ok((profile, raw_background, marker_free, gk_profile)) => {
                        if gk_profile {
                            if let Some(marker_free) = marker_free {
                                context.marker_free_stage = marker_free;
                                context.clear_hdmm_ct_review();
                            }
                            context.activate_gk_profile(profile, raw_background);
                        } else if context.magnet_setup.recalibration_required || context.marker_free_stage {
                            context.rigid_fit.set_status("Load a matching GK calibration or recalibrate the selected magnet dimensions.");
                        } else {
                            context.live_fits.clear_gk_magnets();
                            context.rigid_fit.set_profile(profile);
                        }
                    }
                    Err(e) => context.rigid_fit.set_status(format!("Rigid profile load failed: {e}")),
                }
            }
            Task::none()
        }
        Message::SelectCbctDetectorVariant(variant) => {
            if context.cbct_importing { return Task::none(); }
            if context.cbct_detector_variant != variant {
                context.cbct_detector_variant = variant;
                // A different detector is a different unreviewed geometry source.
                // Never carry forward a prior CT-to-firmware approval or fit.
                context.cbct_geometry = None;
                context.gk_calibration.calibrated_candidate = None;
                context.gk_calibration.cad_review_preview = None;
                context.gk_calibration.cad_review_summary = None;
                context.gk_calibration.cad_review_details_expanded = false;
                context.gk_calibration.cad_mapping_approved = false;
                context.rigid_fit.invalidate_for_gk_calibration();
                context.hdmm_marker_coordinate_input.clear();
                context.hdmm_sticker_source_status.clear();
                context.clear_hdmm_ct_review();
                context.cbct_status = format!(
                    "Selected {}. Re-import CT; previous geometry and mapping approval cleared.",
                    variant
                );
                context.cbct_last_log.clear();
            }
            Task::none()
        }
        Message::CheckCbctSetup => {
            if context.cbct_setup_checking || context.cbct_importing {return Task::none();}
            context.cbct_setup_checking=true;
            context.cbct_setup_status="Checking the bundled DICOM script, Python environment and packages (no installation)...".into();
            Task::perform(run_cbct_dependency_check_off_thread(),Message::CbctSetupChecked)
        }
        Message::CbctSetupChecked(result) => {
            context.cbct_setup_checking=false;
            context.cbct_setup_status=match result {
                Ok(summary)=>format!("DICOM Python package check complete.\n{summary}"),
                Err(error)=>format!("DICOM setup needs attention:\n{error}"),
            };
            Task::none()
        }
        Message::CopyCbctSetupInstructions => {
            iced::clipboard::write(cbct_geometry::dicom_setup_instructions())
        }
        Message::CopyCbctSetupResults => {
            iced::clipboard::write(context.cbct_setup_status.clone())
        }
        Message::ImportCbctZip => {
            if context.cbct_importing { return Task::none(); }
            iced::window::oldest()
                .and_then(|id| iced::window::run(id, select_cbct_zip))
                .then(Task::future)
                .map(Message::CbctImportPicked)
        }
        Message::ImportCbctFolder => {
            if context.cbct_importing { return Task::none(); }
            iced::window::oldest()
                .and_then(|id| iced::window::run(id, select_cbct_directory))
                .then(Task::future)
                .map(Message::CbctImportPicked)
        }
        Message::LoadCbctDetectionsJson => {
            if context.cbct_importing { return Task::none(); }
            iced::window::oldest()
                .and_then(|id| iced::window::run(id, select_cbct_detections_json))
                .then(Task::future)
                .map(Message::CbctJsonPicked)
        }
        Message::CbctImportPicked(path) => {
            if let Some(path) = path {
                if context.cbct_importing { return Task::none(); }
                let variant=context.cbct_detector_variant;
                if variant.requires_regions() && context.cbct_region_file.is_none() {
                    context.cbct_status = "Spatially constrained detector: select the region file for this setup first. No default exists and no other detector is used instead.".into();
                    return Task::none();
                }
                context.cbct_importing = true;
                context.cbct_status = format!(
                    "{}: detecting magnets, 48 chips, and glass BB from {} (background task)...",
                    variant,path.display()
                );
                context.cbct_geometry = None;
                context.gk_calibration.calibrated_candidate = None;
                context.gk_calibration.cad_review_preview = None;
                context.gk_calibration.cad_review_summary = None;
                context.gk_calibration.cad_review_details_expanded = false;
                context.gk_calibration.cad_mapping_approved = false;
                context.rigid_fit.invalidate_for_gk_calibration();
                context.hdmm_marker_coordinate_input.clear();
                context.hdmm_sticker_source_status.clear();
                context.clear_hdmm_ct_review();
                context.cbct_last_log.clear();
                context.cbct_show_details = false;
                let progress = Arc::new(std::sync::Mutex::new(cbct_geometry::ImportProgress::default()));
                context.cbct_progress = Some(Arc::clone(&progress));
                context.cbct_started = Some(std::time::Instant::now());
                Task::perform(
                    run_cbct_import_off_thread(path,variant,context.cbct_region_file.clone(),progress),
                    Message::CbctImportCompleted,
                )
            } else {
                Task::none()
            }
        }
        Message::CbctJsonPicked(path) => {
            if let Some(path) = path {
                if context.cbct_importing { return Task::none(); }
                let loaded = std::fs::read_to_string(&path)
                    .map_err(|e| format!("Cannot open CBCT detector JSON: {e}"))
                    .and_then(|source| {
                        cbct_geometry::CbctGeometry::from_detector_json(
                            &source,
                            path.clone(),
                            path.parent().unwrap_or_else(|| std::path::Path::new(".")).to_path_buf(),
                        )
                    });
                match loaded {
                    Ok(geometry) => {
                        context.cbct_status = if context.marker_free_stage {
                        "Marker-free stage: CT geometry ready for sensor mapping and review."
                    } else {
                        "CT initial geometry imported for review. Optical HDMM sticker NOT SEARCHED."
                    }.into();
                        context.live_fits.set_gk_magnets(context.magnet_setup.applied, [1480.0; 3]);
                    context.cbct_geometry = Some(geometry);
                    // Preserve previously captured raw reference/background
                    // when DICOM is processed after acquisition. Review scan
                    // correspondence before enabling experimental tracking.
                    context.gk_calibration.calibrated_candidate = None;
                    context.gk_calibration.cad_review_preview = None;
                    context.gk_calibration.cad_review_summary = None;
                    context.gk_calibration.cad_review_details_expanded = false;
                    context.gk_calibration.cad_mapping_approved = false;
                    context.rigid_fit.invalidate_for_gk_calibration();
                    context.hdmm_marker_coordinate_input.clear();
                    context.hdmm_sticker_source_status.clear();
                    context.clear_hdmm_ct_review();
                    }
                    Err(error) => {
                        context.cbct_status = format!("CBCT import failed: {error}");
                    }
                }
            }
            Task::none()
        }
        Message::SelectCbctRegionFile => {
            if context.cbct_importing { return Task::none(); }
            iced::window::oldest()
                .and_then(|id| iced::window::run(id, select_cbct_region_file))
                .then(Task::future)
                .map(Message::CbctRegionFilePicked)
        }
        Message::CbctRegionFilePicked(path) => {
            if context.cbct_importing { return Task::none(); }
            if let Some(path) = path {
                if context.cbct_region_file.as_ref() != Some(&path) {
                    // Different regions are a different unreviewed geometry source.
                    if context.cbct_geometry.as_ref().is_some_and(|g| g.spatial_provenance().is_some()) {
                        context.cbct_geometry = None;
                        context.gk_calibration.calibrated_candidate = None;
                        context.gk_calibration.cad_review_preview = None;
                        context.gk_calibration.cad_review_summary = None;
                        context.gk_calibration.cad_review_details_expanded = false;
                        context.gk_calibration.cad_mapping_approved = false;
                        context.rigid_fit.invalidate_for_gk_calibration();
                    }
                    context.cbct_status = format!("Region file selected: {}. Import the CT with the spatially constrained detector.", path.display());
                    context.cbct_region_file = Some(path);
                }
            }
            Task::none()
        }
        Message::OpenCbctRegionOverlay => {
            let Some(overlay) = context.cbct_geometry.as_ref()
                .and_then(|g| g.spatial_provenance()).map(|p| p.overlay_png.clone()) else {
                context.cbct_status = "No spatial region overlay for the current geometry.".into();
                return Task::none();
            };
            context.cbct_status = if !overlay.is_file() {
                format!("Region overlay missing: {}. The geometry cannot be accepted without it.", overlay.display())
            } else {
                match open_with_system_viewer(&overlay) {
                    Ok(_) => format!("Opened region overlay {}. Check every board and magnet lies well inside its region, chips are green (direct) and no stage part is selected.", overlay.display()),
                    Err(e) => format!("Cannot open the overlay automatically ({e}). Open it manually: {}", overlay.display()),
                }
            };
            Task::none()
        }
        Message::ConfirmCbctOverlayReviewed => {
            match context.cbct_geometry.as_ref().and_then(|g| g.spatial_provenance().map(|p| (g.review_key(), p.overlay_png.clone()))) {
                Some((key, overlay)) if overlay.is_file() => {
                    context.cbct_overlay_reviewed_for = Some(key);
                    context.gk_calibration.cad_mapping_approved = false;
                    context.cbct_status = format!("Region overlay review recorded for this detection ({}). Mapping approval is still required.", overlay.display());
                }
                Some((_, overlay)) => context.cbct_status = format!("Region overlay missing: {}", overlay.display()),
                None => context.cbct_status = "No spatial geometry to review.".into(),
            }
            Task::none()
        }
        Message::ApproveCbctInferredChips => {
            match context.cbct_geometry.as_ref() {
                Some(g) if g.inferred_chip_count() > 0 && spatial_review(context).overlay_reviewed => {
                    context.cbct_inferred_approved_for = Some(g.review_key());
                    context.gk_calibration.cad_mapping_approved = false;
                    context.cbct_status = format!("Operator approved {} inferred chip site(s) as lattice predictions for this detection only.", g.inferred_chip_count());
                }
                Some(g) if g.inferred_chip_count() > 0 => context.cbct_status = "Review the region overlay before approving inferred chips.".into(),
                _ => context.cbct_status = "No inferred chips need approval.".into(),
            }
            Task::none()
        }
        Message::CbctProgressTick => {
            if let Some(progress) = &context.cbct_progress {
                if let Ok(state) = progress.lock() {
                    if !state.latest.is_empty() { context.cbct_status = state.latest.clone(); }
                }
            }
            Task::none()
        }
        Message::CancelCbctImport => {
            if let Some(progress) = &context.cbct_progress {
                if let Ok(state) = progress.lock() {
                    state.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                context.cbct_status = "Cancelling detection...".into();
            }
            Task::none()
        }
        Message::ToggleCbctDetails => {
            context.cbct_show_details = !context.cbct_show_details;
            Task::none()
        }
        Message::ToggleCbctLog => {
            context.cbct_show_log = !context.cbct_show_log;
            Task::none()
        }
        Message::CbctImportCompleted(result) => {
            if let Some(progress) = &context.cbct_progress {
                if let Ok(state) = progress.lock() { context.cbct_last_log = state.log.join("\n"); }
            }
            context.cbct_progress = None;
            context.cbct_started = None;
            context.cbct_importing = false;
            match result {
                Ok(geometry) => {
                    context.clear_hdmm_ct_review();
                    context.cbct_status = if context.marker_free_stage {
                        "Marker-free stage: CT geometry ready for sensor mapping and review.".into()
                    } else if geometry.markers.is_empty() {
                        format!("{}: 3 magnets and 48 chips detected; NO glass BB. Geometry ready for review. Optical HDMM sticker NOT SEARCHED; use Find HDMM candidates.",context.cbct_detector_variant)
                    } else {
                        format!("{}: initial geometry ready for review. Optical HDMM sticker NOT SEARCHED; use Find HDMM candidates. No magnetic calibration activated.",context.cbct_detector_variant)
                    };
                    context.live_fits.set_gk_magnets(context.magnet_setup.applied, [1480.0; 3]);
                    context.cbct_geometry = Some(geometry);
                context.gk_calibration.calibrated_candidate = None;
                context.gk_calibration.cad_review_preview = None;
                context.gk_calibration.cad_review_summary = None;
                context.gk_calibration.cad_review_details_expanded = false;
                context.gk_calibration.cad_mapping_approved = false;
                context.rigid_fit.invalidate_for_gk_calibration();
                }
                Err(error) => {
                    context.cbct_status = format!("DICOM import failed: {error}");
                }
            }
            Task::none()
        }
        Message::CopyCbctStatus => {
            iced::clipboard::write(format!("DICOM import status: {}\nSelected import method: {}\nCT registration: {}",
                context.cbct_status,
                context.cbct_detector_variant,
                context.cbct_geometry.as_ref().map(|g|g.registration_preview_v2())
                    .unwrap_or_else(|| "No geometry imported.".into())))
        }
        Message::CopyCbctDetails => {
            match &context.cbct_geometry {
                Some(g) => iced::clipboard::write(format!("{}\n\n{}",
                    g.summary(),g.registration_preview_v2())),
                None => iced::clipboard::write(format!("No CT geometry. Status: {}",context.cbct_status)),
            }
        }
        Message::CopyCbctLog => {
            let log=context.cbct_progress.as_ref()
                .and_then(|p|p.lock().ok().map(|state|state.log.join("\n")))
                .unwrap_or_else(||context.cbct_last_log.clone());
            iced::clipboard::write(format!("DICOM status: {}\n\n{}",context.cbct_status,log))
        }
        Message::CopyGkCalibrationStatus => {
            let mut result=format!("GK calibration status: {}\n",context.gk_calibration.status);
            if let Some(g)=&context.cbct_geometry {
                result.push_str(&format!("CT source: {}\nCT-only registration (no CAD):\n{}\n",
                    g.scan_path.display(),g.registration_preview_v2()));
            }
            result.push_str(&format!(
                "CAD-assisted mapping summary:\n{}\nApproved for experimental calibration only: {}\nFull sensor mapping and matrices: use Copy mapping.\n",
                context.gk_calibration.cad_review_summary.as_deref()
                    .unwrap_or("not reviewed"),
                context.gk_calibration.cad_mapping_approved));
            if let Some((profile,rmse))=&context.gk_calibration.calibrated_candidate {
                result.push_str(&format!("Experimental candidate strengths [mT]: {:?}; RMSE {:.5} mT\n",
                    profile.magnets.iter().map(|m|m.remanence_mt).collect::<Vec<_>>(),rmse));
            }
            iced::clipboard::write(result)
        }
        Message::CopyCbctCoordinates => {
            match &context.cbct_geometry {
                Some(geometry) => iced::clipboard::write(geometry.coordinates_csv()),
                None => Task::none(),
            }
        }
        Message::BeginGkBackground => {
            if context.offline_replay.is_some() {
                context.replay_notice = "No-magnet background capture requires live hardware, not an old recording.".into();
                return Task::none();
            }
            context.rigid_fit.invalidate_for_gk_calibration();
            context.hdmm_marker_coordinate_input.clear();
            context.hdmm_sticker_source_status.clear();
            context.gk_calibration.begin(false);
            Task::none()
        }
        Message::ExportGkBackground => {
            if context.gk_calibration.background.is_none() {
                context.gk_calibration.status = "Capture a no-magnet background before exporting it.".into();
                return Task::none();
            }
            iced::window::oldest()
                .and_then(|id| iced::window::run(id,save_gk_background_file))
                .then(Task::future)
                .map(Message::GkBackgroundExportPicked)
        }
        Message::GkBackgroundExportPicked(path) => {
            if let Some(path)=path {
                let saved = context.gk_calibration.background
                    .ok_or_else(||"No GK no-magnet background was captured".to_string())
                    .and_then(GkBackgroundFile::from_raw)
                    .and_then(|file|file.to_bytes())
                    .and_then(|bytes|{
                        use std::io::Write as _;
                        let mut writer=std::fs::OpenOptions::new()
                            .write(true).create_new(true).open(&path)
                            .map_err(|e|format!("Cannot create NEW file: {e}"))?;
                        writer.write_all(&bytes).map_err(|e|e.to_string())
                    });
                context.gk_calibration.status=match saved {
                    Ok(())=>format!("Standalone 48-sensor no-magnet background exported: {}",path.display()),
                    Err(e)=>format!("Background export failed: {e}"),
                };
            }
            Task::none()
        }
        Message::ImportGkBackground => {
            if context.gk_calibration.capturing.is_some() {
                context.gk_calibration.status="Finish the current 3-second Hall capture before importing a background".into();
                return Task::none();
            }
            iced::window::oldest()
                .and_then(|id| iced::window::run(id,import_gk_background_file))
                .then(Task::future)
                .map(Message::GkBackgroundImportPicked)
        }
        Message::GkBackgroundImportPicked(path) => {
            if let Some(path)=path {
                let loaded=std::fs::read(&path).map_err(|e|e.to_string())
                    .and_then(|raw|GkBackgroundFile::from_bytes(&raw));
                match loaded {
                    Ok(value)=>{
                        context.gk_calibration.pending_background=Some(value.raw());
                        context.gk_calibration.status=format!(
                            "Background file validated: {}. NOT ACTIVE. Explicitly confirm that all boards, sensor settings, mounting and magnetic environment match before using.",
                            path.display());
                    }
                    Err(e)=>{
                        context.gk_calibration.pending_background=None;
                        context.gk_calibration.status=format!("Background import rejected: {e}");
                    }
                }
            }
            Task::none()
        }
        Message::ConfirmImportedGkBackground => {
            if context.gk_calibration.capturing.is_some() {
                context.gk_calibration.status="Cannot replace background during an active Hall capture".into();
                return Task::none();
            }
            if let Some(raw)=context.gk_calibration.pending_background.take() {
                context.rigid_fit.invalidate_for_gk_calibration();
                context.gk_calibration.background=Some(raw);
                context.gk_calibration.reference=None;
                context.gk_calibration.calibrated_candidate=None;
                context.gk_calibration.status="Imported 48-sensor background ACTIVATED for this explicitly confirmed unchanged physical setup; capture a new stationary reference before calibration.".into();
            }
            Task::none()
        }
        Message::BeginGkReference => {
            if context.offline_replay.is_some() {
                context.replay_notice = "Stationary reference capture is disabled during offline replay.".into();
                return Task::none();
            }
            // Capture all 48 raw Hall fields even if CT cannot be imported
            // at the GK console. They can be paired with DICOM offline.
            context.rigid_fit.invalidate_for_gk_calibration();
            context.gk_calibration.begin(true);
            Task::none()
        }
        Message::ReviewCadGkRegistration => {
            context.gk_calibration.cad_mapping_approved = false;
            context.gk_calibration.cad_review_preview = None;
            context.gk_calibration.cad_review_summary = None;
            context.gk_calibration.cad_review_details_expanded = false;
            context.gk_calibration.calibrated_candidate = None;
            context.rigid_fit.invalidate_for_gk_calibration();
            match context.cbct_geometry.as_ref() {
                Some(geometry) => match geometry.registration_review_cad_preview()
                    .and_then(|details|geometry.registration_review_cad_summary()
                        .map(|summary|(details,summary))) {
                    Ok((details,summary)) => {
                        context.gk_calibration.cad_review_preview = Some(details);
                        context.gk_calibration.cad_review_summary = Some(summary);
                        context.gk_calibration.status =
                            "Mapping checks passed. Review the three boards, then approve for experimental calibration.".into();
                    }
                    Err(error) => {
                        context.gk_calibration.status =
                            format!("Mapping checks failed: {error}");
                    }
                },
                None => {
                    context.gk_calibration.status =
                        "Import CT geometry before reviewing the mapping.".into();
                }
            }
            Task::none()
        }
        Message::ToggleCadMappingDetails => {
            if context.gk_calibration.cad_review_preview.is_some() {
                context.gk_calibration.cad_review_details_expanded =
                    !context.gk_calibration.cad_review_details_expanded;
            }
            Task::none()
        }
        Message::CopyCadMappingDetails => {
            if let Some(report)=&context.gk_calibration.cad_review_preview {
                iced::clipboard::write(report.clone())
            } else {
                Task::none()
            }
        }
        Message::ApproveCadGkRegistration => {
            // Preview AND the current candidate must independently validate.
            let review=spatial_review(context);
            let validated=context.cbct_geometry.as_ref()
                .ok_or_else(|| "CT geometry missing".to_string())
                .and_then(|g|g.check_spatial_acceptance(review).map(|()|g))
                .and_then(|g|g.registration_review_cad_preview());
            match validated {
                Ok(current) if context.gk_calibration.cad_review_preview.as_ref()==Some(&current) => {
                    context.gk_calibration.cad_mapping_approved=true;
                    context.gk_calibration.calibrated_candidate=None;
                    context.gk_calibration.status =
                        "Mapping approved for experimental calibration. Tracking remains off until Hall calibration succeeds.".into();
                }
                Ok(_) => {
                    context.gk_calibration.cad_mapping_approved=false;
                    context.gk_calibration.status =
                        "Mapping changed or was not previewed. Review again.".into();
                }
                Err(error) => {
                    context.gk_calibration.cad_mapping_approved=false;
                    context.gk_calibration.status=format!(
                        "CAD mapping approval rejected: {error}");
                }
            }
            Task::none()
        }
        Message::RevokeCadGkRegistration => {
            context.gk_calibration.cad_mapping_approved=false;
            context.gk_calibration.cad_review_preview=None;
            context.gk_calibration.cad_review_summary=None;
            context.gk_calibration.cad_review_details_expanded=false;
            context.gk_calibration.calibrated_candidate=None;
            context.rigid_fit.invalidate_for_gk_calibration();
            context.gk_calibration.status =
                "Mapping approval revoked. Experimental tracking disabled.".into();
            Task::none()
        }
        Message::SetMarkerFreeStage(enabled) => {
            context.marker_free_stage = enabled;
            if enabled {
                context.clear_hdmm_ct_review();
                context.hdmm_marker_coordinate_input.clear();
                context.hdmm_sticker_source_status.clear();
                context.rigid_fit.clear_hdmm_target();
                if !context.rigid_fit.enabled() {
                    context.live_fits.set_gk_magnets(context.magnet_setup.applied, [1480.0; 3]);
                }
            }
            Task::none()
        }
        Message::SelectMagnetSize(i, choice) => {
            context.magnet_setup.choices[i] = choice;
            Task::none()
        }
        Message::EditMagnetDiameter(i, value) => {
            context.magnet_setup.diameter[i] = value;
            Task::none()
        }
        Message::EditMagnetThickness(i, value) => {
            context.magnet_setup.thickness[i] = value;
            Task::none()
        }
        Message::ApplyMagnetDimensions => {
            if context.offline_replay.is_some() { return Task::none(); }
            match context.magnet_setup.requested() {
                Ok(sizes) if sizes != context.magnet_setup.applied => {
                    context.magnet_setup.load_dimensions(sizes);
                    context.magnet_setup.recalibration_required = true;
                    context.gk_calibration.calibrated_candidate = None;
                    context.gk_calibration.capturing = None;
                    context.gk_calibration.reference = None;
                    context.rigid_fit.invalidate_for_gk_calibration();
                    context.live_fits.set_gk_magnets(sizes, [1480.0; 3]);
                    context.live_fits.set_fit_enabled(false);
                    context.gk_calibration.status =
                        "Magnet dimensions applied. Capture a new stationary reference and recalibrate. CT geometry, mapping approval and measured background are retained.".into();
                }
                Ok(sizes) if !context.rigid_fit.enabled() => {
                    context.live_fits.set_gk_magnets(sizes, [1480.0; 3]);
                }
                Ok(_) => {}
                Err(error) => context.gk_calibration.status = error,
            }
            Task::none()
        }
        Message::CalibrateGkTracking => {
            if context.offline_replay.is_some() {
                context.replay_notice = "Do not treat old replay frames as a new CT/Hall calibration. Load a verified matching rigid profile if needed.".into();
                return Task::none();
            }
            context.gk_calibration.calibrated_candidate = None;
            let outcome = (|| -> Result<(RigidProfile, [f64;3], f64, bool), String> {
                let geometry = context.cbct_geometry.as_ref().ok_or("Import the current CT first")?;
                let reference = context.gk_calibration.reference.as_ref()
                    .ok_or("Capture the stationary magnet fields first")?;
                if context.magnet_setup.requested()? != context.magnet_setup.applied {
                    return Err("Apply the edited magnet dimensions before calibrating".into());
                }
                let mut profile = geometry.experimental_profile_reviewed(
                    context.gk_calibration.cad_mapping_approved, context.magnet_setup.applied,
                    spatial_review(context))?;
                if context.marker_free_stage {
                    profile.name = "GK marker-free rotational stage".into();
                }
                let background_used=context.gk_calibration.background.is_some();
                let (strengths,rmse)=if let Some(background)=context.gk_calibration.background.as_ref() {
                    rigid_fit::fit_magnet_strengths(&profile,background,reference)?
                } else {
                    // No background: estimate 3 signed strengths AND 3
                    // board-constant nuisance field vectors from spatial
                    // sensor-to-sensor field differences. Lower-confidence fit.
                    let (strengths, offsets, rmse)=
                        rigid_fit::fit_strengths_with_board_offsets(&profile,reference)?;
                    for board in &mut profile.boards {
                        board.background_mt=offsets[board.raw_board_id as usize];
                    }
                    (strengths,rmse)
                };
                for (magnet, strength) in profile.magnets.iter_mut().zip(strengths) {
                    magnet.remanence_mt=strength;
                }
                Ok((profile,strengths,rmse,background_used))
            })();
            match outcome {
                Ok((profile,strengths,rmse,background_used)) => {
                    // Screening limits, not proof of clinical/HDMM accuracy.
                    let plausible = strengths.iter().all(|s|s.abs()>=300.0 && s.abs()<=2200.0);
                    if rmse <= profile.max_rmse_mt && plausible {
                        context.gk_calibration.calibrated_candidate=Some((profile,rmse));
                        context.gk_calibration.status=format!(
                            "EXPERIMENTAL {} calibration candidate: signed remanences [{:.1}, {:.1}, {:.1}] mT; field RMSE {:.4} mT. Review CT/JST and magnet dimensions before enabling.",
                            if background_used { "measured-background" } else { "NO-BACKGROUND (fitted board offsets; lower confidence)" },
                            strengths[0],strengths[1],strengths[2],rmse);
                    } else {
                        context.gk_calibration.status=format!(
                            "Calibration QC FAILED (not enabled): strengths [{:.1}, {:.1}, {:.1}] mT; field RMSE {:.4} mT (limit {:.2}); 300–2200 mT absolute strength required. Save data for offline analysis.",
                            strengths[0],strengths[1],strengths[2],rmse,profile.max_rmse_mt);
                    }
                }
                Err(error) => {
                    context.gk_calibration.status=format!(
                        "Calibration cannot proceed: {error}. Previous rigid profile remains disabled.");
                }
            }
            Task::none()
        }
        Message::EnableExperimentalGkTracking => {
            if context.offline_replay.is_some() {
                context.replay_notice = "Enabling a newly calibrated GK experiment is unavailable during offline replay.".into();
                return Task::none();
            }
            if let Some((profile,rmse)) = context.gk_calibration.calibrated_candidate.clone() {
                context.activate_gk_profile(profile, context.gk_calibration.background);
                context.tracking_mode=TrackingMode::Rigid6Dof;
                context.live_fits.set_fit_enabled(false);
                context.gk_calibration.status=format!(
                    "EXPERIMENTAL 6-DOF model enabled (stationary field RMSE {rmse:.4} mT). Review translation and rotation against stage motion.");
            } else {
                context.gk_calibration.status="No accepted experimental candidate; recalibrate.".into();
            }
            Task::none()
        }
        Message::ExportGkCalibration => {
            if context.gk_calibration.reference.is_none() {
                context.gk_calibration.status = "Capture stationary Hall reference before export; CT and background optional.".into();
                return Task::none();
            }
            iced::window::oldest()
                .and_then(|id| iced::window::run(id, save_gk_calibration_file))
                .then(Task::future)
                .map(Message::GkCalibrationExportPicked)
        }
        Message::GkCalibrationExportPicked(path) => {
            if let Some(path) = path {
                let mut data = context.cbct_geometry.as_ref()
                    .zip(context.gk_calibration.reference.as_ref())
                    .map(|(geometry, reference)| {
                        serde_json::json!({
                            "format": "gk_experiment_calibration_inputs_v1",
                            "status": "experimental_geometry_candidate_not_independently_validated",
                            "units": {"positions": "mm", "fields": "mT"},
                            "sensor_fields_order": "raw_firmware_index_0_to_15",
                            "geometry_sensor_order": "CT_detector_order_with_v2_JST_candidate",
                            "frame_of_reference_uid": geometry.frame_uid,
                            "selected_detector_variant":geometry.selected_detector_variant,
                            "hybrid_source_sha256":geometry.hybrid_source_sha256,
                            "detector_replay": {
                                "format": "gk_cbct_detections_v1",
                                "coordinate_frame": "DICOM_LPS_mm",
                                "frame_of_reference_uid": geometry.frame_uid,
                                "selected_detector_variant": geometry.selected_detector_variant,
                                "hybrid_source_sha256": geometry.hybrid_source_sha256,
                                "status": if geometry.markers.is_empty() {
                                    "unreviewed_optional_bb_absent"
                                } else { "unreviewed" },
                                "requires_review": true,
                                "objects": geometry.magnets.iter().map(|m|serde_json::json!({
                                    "kind":"magnet","name":m.name,
                                    "center_lps_mm":m.center_lps_mm,
                                    "unsigned_axis_lps":m.unsigned_axis_lps
                                })).chain(geometry.arrays.iter().map(|a|serde_json::json!({
                                    "kind":"array","name":a.name,
                                    "center_lps_mm":a.center_lps_mm,
                                    "chip_grid_lps_mm":a.detected_chip_positions_lps_mm,
                                    "grid_rms_mm":a.grid_rms_mm,
                                    "board_center_lps_mm":a.pcb_center_lps_mm,
                                    "board_center_source":a.board_center_source,
                                    "board_normal_lps":a.chip_face_normal_lps,
                                    "detection_method":a.detection_method,
                                    "pcb_center_cad_estimate_lps_mm":a.pcb_center_cad_estimate_lps_mm,
                                    "pcb_cad_geometry": if a.cad_nominal_prior_valid {
                                        Some(serde_json::json!({
                                            "status":"CAD_PREDICTION_NOT_CT_MEASUREMENT",
                                            "source":"MLX90393_board4/MLX90393_board3.kicad_pcb Edge.Cuts + J1-J3; known GK JST/chip-face mounting",
                                            "nominal_pcb_dimensions_mm":[43.4,60.45],
                                            "board_center_offset_toward_jst_mm":14.875,
                                            "jst_toward_from_documented_mounting_lps":match a.name.as_str() {
                                                "array_superior"=>[-1.,0.,0.],
                                                _=>[0.,0.,-1.]
                                            },
                                            "jst_connector_footprint_centers_lps_mm":a.jst_connector_cad_estimates_lps_mm,
                                            "connectors_found_in_ct":false,
                                            "pcb_outline_found_in_ct":false
                                        }))
                                    } else {None}
                                }))).chain(geometry.markers.iter().map(|m|serde_json::json!({
                                    "kind":"bb","name":m.name,
                                    "center_lps_mm":m.center_lps_mm
                                }))).collect::<Vec<_>>()
                            },
                            "scan_source": geometry.scan_path.to_string_lossy(),
                            "rigid_origin_lps_mm": geometry.rigid_origin_lps_mm,
                            "rigid_axes_to_lps": geometry.rigid_axes_to_lps,
                            "magnets": geometry.magnets.iter().map(|m| serde_json::json!({
                                "name": m.name, "center_lps_mm": m.center_lps_mm,
                                "unsigned_axis_lps": m.unsigned_axis_lps
                            })).collect::<Vec<_>>(),
                            "sensor_arrays": geometry.arrays.iter().map(|a| serde_json::json!({
                                "name": a.name, "center_lps_mm": a.center_lps_mm,
                                "detected_chip_positions_lps_mm": a.detected_chip_positions_lps_mm,
                                "grid_rms_mm": a.grid_rms_mm,
                                "pcb_center_lps_mm":a.pcb_center_lps_mm,
                                "board_center_source":a.board_center_source,
                                "chip_face_normal_lps":a.chip_face_normal_lps,
                                "pcb_center_cad_estimate_lps_mm":a.pcb_center_cad_estimate_lps_mm,
                                "jst_cad_landmarks_lps_mm":a.jst_connector_cad_estimates_lps_mm,
                                "cad_prior_validated_by_geometry":a.cad_nominal_prior_valid
                            })).collect::<Vec<_>>(),
                            "cad_mapping_review_preview":context.gk_calibration.cad_review_preview,
                            "cad_mapping_approved_in_session":context.gk_calibration.cad_mapping_approved,
                            "cad_mapping_approved_scope":"experimental_calibration_only_not_CT_JST_measurement",
                            "registration_v2_candidates": (
                                if context.gk_calibration.cad_mapping_approved {
                                    geometry.register_ct_boards_v2_with_reviewed_cad()
                                } else {geometry.register_ct_boards_v2()}
                            ).ok().map(|boards| {
                                boards.iter().map(|b|serde_json::json!({
                                    "detected_board":b.detection_name,"raw_board_id":b.raw_board_id,
                                    "firmware_to_detected_index":b.firmware_to_detector,
                                    "raw_to_lps":b.raw_to_lps,
                                    "geometric_rms_mm":b.geometric_rms_mm,
                                    "jst_proxy_offset_mm":b.jst_proxy_offset_mm
                                })).collect::<Vec<_>>()
                            }),
                            "background_raw_mt": context.gk_calibration.background.as_ref(),
                            "background_method": if context.gk_calibration.background.is_some() {
                                "measured_per_sensor"
                            } else {
                                "not_measured_board_constant_nuisance_fit_if_calibrated"
                            },
                            "stationary_raw_mt": reference,
                            "marker_free_stage": context.marker_free_stage,
                            "magnet_dimensions_left_right_superior_mm": context.magnet_setup.applied,
                            "calibration_candidate": context.gk_calibration.calibrated_candidate.as_ref()
                                .map(|(p,rmse)|serde_json::json!({
                                    "signed_strengths_mt": p.magnets.iter().map(|m|m.remanence_mt).collect::<Vec<_>>(),
                                    "stationary_rmse_mt": rmse,
                                    "candidate_profile": p_to_json(p)
                                })),
                            "calibration_model_activated": context.rigid_fit.enabled()
                        })
                    });
                if let (Some(value),Some(geometry))=(data.as_mut(),context.cbct_geometry.as_ref()) {
                    // Spatial provenance, firmware site order and chip provenance
                    // must survive export so a reload passes the same checks.
                    geometry.augment_detector_replay(&mut value["detector_replay"]);
                    if geometry.spatial_provenance().is_some() {
                        value["geometry_sensor_order"]=serde_json::json!("firmware_index_from_spatial_detector_verified");
                        value["spatial_review"]=serde_json::json!({
                            "overlay_reviewed": spatial_review(context).overlay_reviewed,
                            "inferred_chips_approved": spatial_review(context).inferred_chips_approved,
                            "inferred_chip_count": geometry.inferred_chip_count(),
                        });
                    }
                }
                let data = data.or_else(|| context.gk_calibration.reference.as_ref().map(|reference| {
                    // A complete raw-field record survives even if today's
                    // DICOM is missing or the detector finds too few objects.
                    serde_json::json!({
                        "format":"gk_experiment_calibration_inputs_v1",
                        "status":"pending_ct_geometry_no_model_activated",
                        "units":{"positions":"mm","fields":"mT"},
                        "sensor_fields_order":"raw_firmware_index_0_to_15",
                        "frame_of_reference_uid":null,
                        "detector_replay":null,
                        "registration_v2_candidates":null,
                        "background_raw_mt":context.gk_calibration.background.as_ref(),
                        "background_method":if context.gk_calibration.background.is_some() {
                            "measured_per_sensor"
                        } else {
                            "not_measured"
                        },
                        "stationary_raw_mt":reference,
                        "marker_free_stage":context.marker_free_stage,
                        "magnet_dimensions_left_right_superior_mm":context.magnet_setup.applied,
                        "calibration_candidate":null,
                        "calibration_model_activated":false,
                        "warning":"No verified CT geometry in this export; pair with matching DICOM scan offline. Do not treat absent background as zero."
                    })
                }));
                let result = data.ok_or_else(|| "Stationary Hall reference no longer available".to_string())
                    .and_then(|data| serde_json::to_vec_pretty(&data).map_err(|e|e.to_string()))
                    .and_then(|bytes| {
                        use std::io::Write as _;
                        let mut file = std::fs::OpenOptions::new()
                            .write(true).create_new(true).open(&path)
                            .map_err(|e| format!("Cannot create NEW file: {e}"))?;
                        file.write_all(&bytes).map_err(|e|e.to_string())
                    });
                context.gk_calibration.status = match result {
                    Ok(()) => format!("GK calibration inputs saved: {}",path.display()),
                    Err(e) => format!("GK calibration export failed: {e}"),
                };
            }
            Task::none()
        }
        Message::ResetRigidZero => {
            context.rigid_fit.reset_zero();
            Task::none()
        }
        Message::FindHdmmCtCandidates => {
            if context.marker_free_stage { return Task::none(); }
            if context.cbct_importing || context.hdmm_ct_searching ||
                context.hdmm_ct_approving { return Task::none(); }
            let Some(geometry) = context.cbct_geometry.clone() else {
                context.hdmm_ct_status =
                    "First import the ORIGINAL CBCT ZIP or DICOM folder.".into();
                return Task::none();
            };
            context.hdmm_ct_searching = true;
            context.hdmm_ct_proposal = None;
            context.hdmm_ct_candidate_choice = None;
            context.hdmm_ct_review_note.clear();
            context.hdmm_ct_status =
                "Searching CT for unverified nose-area HDMM sticker candidates (not identifying the optical reflector)...".into();
            Task::perform(
                find_hdmm_ct_candidates_off_thread(geometry),
                Message::HdmmCtCandidatesFound,
            )
        }
        Message::HdmmCtCandidatesFound(result) => {
            // A previously started worker must never attach its results to a
            // newly imported scan, or resurrect them after source invalidation.
            if !context.hdmm_ct_searching { return Task::none(); }
            context.hdmm_ct_searching = false;
            match result {
                Ok(proposal) => {
                    let same_scan = context.cbct_geometry.as_ref().is_some_and(|geometry|
                        geometry.frame_uid == proposal.frame_uid &&
                        geometry.scan_path == proposal.source_scan
                    );
                    if !same_scan {
                        context.hdmm_ct_status =
                            "Outdated HDMM search result discarded after CT change.".into();
                        return Task::none();
                    }
                    context.hdmm_ct_status = format!(
                        "CT search: {} — {} UNVERIFIED components. Review the original CT and PNG; no sticker automatically identified. {}",
                        proposal.status,
                        proposal.candidates.len(),
                        if proposal.preview_path.is_some() {
                            "Use Open CT review image before selecting a candidate."
                        } else { "No review preview produced (anatomy search abstained)." },
                    );
                    context.hdmm_ct_proposal = Some(proposal);
                }
                Err(e) => {
                    context.hdmm_ct_status = format!("HDMM CT candidate search FAILED: {e}");
                }
            }
            Task::none()
        }
        Message::SelectHdmmCtCandidate(id) => {
            if context.hdmm_ct_approving { return Task::none(); }
            // Explicitly selecting a candidate ID is NOT a sticker approval.
            if context.hdmm_ct_proposal.as_ref()
                .is_some_and(|p|p.candidates.iter().any(|c|c.id==id)) {
                if context.hdmm_ct_candidate_choice.as_deref() != Some(id.as_str()) {
                    // A review note belongs to a specific physical candidate.
                    context.hdmm_ct_review_note.clear();
                }
                context.hdmm_ct_candidate_choice = Some(id);
            }
            Task::none()
        }
        Message::UpdateHdmmReviewNote(value) => {
            context.hdmm_ct_review_note = value;
            Task::none()
        }
        Message::OpenHdmmCtPreview => {
            let Some(path) = context.hdmm_ct_proposal.as_ref()
                .and_then(|p|p.preview_path.clone()) else {
                context.hdmm_ct_status = "No HDMM CT preview image to open.".into();
                return Task::none();
            };
            if !path.is_file() {
                context.hdmm_ct_status =
                    format!("HDMM preview image no longer exists: {}",path.display());
                return Task::none();
            }
            let mut command = if cfg!(windows) {
                std::process::Command::new("explorer.exe")
            } else if cfg!(target_os="macos") {
                std::process::Command::new("open")
            } else {
                std::process::Command::new("xdg-open")
            };
            context.hdmm_ct_status = match command.arg(&path).spawn() {
                Ok(_) => format!("Opened CT review image: {}. Verify original CT slices as well; the review focus is NOT an optical sticker identification.",path.display()),
                Err(e) => format!("Cannot open CT preview automatically ({e}). Open this image manually: {}",path.display()),
            };
            Task::none()
        }
        Message::CopyHdmmCtReportPath => {
            if let Some(proposal) = context.hdmm_ct_proposal.as_ref() {
                iced::clipboard::write(format!(
                    "Candidate JSON: {}\nCT review PNG: {}",
                    proposal.proposal_path.display(),
                    proposal.preview_path.as_ref()
                        .map(|p|p.display().to_string())
                        .unwrap_or_else(||"none — anatomy search abstained".into())
                ))
            } else { Task::none() }
        }
        Message::ApproveHdmmCtCandidate => {
            if context.hdmm_ct_searching || context.hdmm_ct_approving {
                return Task::none();
            }
            let (Some(proposal), Some(selected_id)) = (
                context.hdmm_ct_proposal.clone(),
                context.hdmm_ct_candidate_choice.clone()
            ) else {
                context.hdmm_ct_status =
                    "Find and independently review a candidate in the original CT first.".into();
                return Task::none();
            };
            let note = context.hdmm_ct_review_note.trim().to_string();
            if note.chars().count() < 20 {
                context.hdmm_ct_status =
                    "Describe the original CT evidence verifying the physical optical sticker (20+ characters).".into();
                return Task::none();
            }
            if proposal.candidates.iter().any(|c|c.id==selected_id && c.edge_limited) {
                context.hdmm_ct_status =
                    "Selected component touches the CT/search boundary. Do NOT approve this partial candidate.".into();
                return Task::none();
            }
            context.hdmm_ct_approving = true;
            context.hdmm_ct_status =
                "Validating selected CT candidate against exact scan and detections (operator review; not optical calibration)...".into();
            Task::perform(
                approve_hdmm_ct_candidate_off_thread(proposal, selected_id, note),
                Message::HdmmCtCandidateApproved,
            )
        }
        Message::HdmmCtCandidateApproved(result) => {
            if !context.hdmm_ct_approving { return Task::none(); }
            context.hdmm_ct_approving = false;
            match result {
                Ok(approved) => {
                    let same_scan = context.cbct_geometry.as_ref().is_some_and(|geometry|
                        geometry.frame_uid == approved.frame_uid &&
                        geometry.scan_path == approved.source_scan
                    );
                    let same_proposal = context.hdmm_ct_proposal.as_ref()
                        .is_some_and(|p|p.proposal_path==approved.proposal_path);
                    if !same_scan || !same_proposal {
                        context.hdmm_ct_status =
                            "Outdated HDMM review result discarded after CT change.".into();
                        return Task::none();
                    }
                    // Reuse the existing strict JSON importer; success only
                    // stages the coordinates. A separate Set remains required.
                    context.hdmm_ct_status = format!(
                        "Operator-reviewed CT centroid saved to {}. Check staged coordinates, then click Set HDMM point. This is NOT a calibrated optical center.",
                        approved.path.display()
                    );
                    let next = update(context, Message::ReviewedHdmmStickerFilePicked(
                        Some(approved.path)
                    ));
                    if context.hdmm_sticker_source_status.starts_with(
                        "HDMM sticker geometry NOT accepted:"
                    ) {
                        context.hdmm_ct_status =
                            "CT reviewed file was created, but its stage/import failed; check the exact CT provenance shown below.".into();
                    }
                    next
                }
                Err(e) => {
                    context.hdmm_ct_status =
                        format!("CT sticker review REJECTED: {e}");
                    Task::none()
                }
            }
        }
        Message::UpdateHdmmMarkerCoordinates(value) => {
            // Editing a reviewed value breaks its file provenance. Invalidate
            // the active marker prediction until Set is explicitly pressed.
            context.rigid_fit.clear_hdmm_target();
            context.hdmm_marker_coordinate_input=value;
            context.hdmm_sticker_source_status =
                "MANUAL ENTRY — previous reviewed-file provenance no longer applies. Independently verify actual sticker identity and CURRENT CT LPS coordinates; press Set to reactivate.".into();
            Task::none()
        }
        Message::ImportReviewedHdmmSticker => {
            if context.marker_free_stage { return Task::none(); }
            if context.cbct_geometry.is_none() {
                context.hdmm_sticker_source_status =
                    "Import matching CT geometry BEFORE loading a reviewed HDMM marker.".into();
                return Task::none();
            }
            iced::window::oldest()
                .and_then(|id| iced::window::run(id, pick_reviewed_hdmm_sticker_file))
                .then(Task::future)
                .map(Message::ReviewedHdmmStickerFilePicked)
        }
        Message::ReviewedHdmmStickerFilePicked(picked) => {
            let Some(path) = picked else { return Task::none(); };
            // An old marker must not survive a newly attempted, incompatible
            // import. Operator has to click Set HDMM point after successful
            // review; the JSON picker NEVER directly activates fitting.
            context.rigid_fit.clear_hdmm_target();
            context.hdmm_marker_coordinate_input.clear();
            context.hdmm_sticker_source_status.clear();
            let result = (|| {
                let geometry = context.cbct_geometry.as_ref()
                    .ok_or("No current CT geometry loaded")?;
                let size = std::fs::metadata(&path)
                    .map_err(|e| format!("Cannot read marker JSON metadata: {e}"))?.len();
                if size > 2_000_000 {
                    return Err("HDMM marker JSON exceeds 2 MB".to_owned());
                }
                let raw = std::fs::read_to_string(&path)
                    .map_err(|e| format!("Cannot read marker JSON: {e}"))?;
                let magnets = geometry.magnets.iter()
                    .map(|m| (m.name.as_str(), m.center_lps_mm))
                    .collect::<Vec<_>>();
                hdmm_sticker::parse_reviewed_hdmm_point(
                    &raw, &magnets, &geometry.frame_uid
                )
            })();
            match result {
                Ok(reviewed) => {
                    let p = reviewed.marker_lps_mm;
                    context.hdmm_marker_coordinate_input =
                        format!("{:.6},{:.6},{:.6}", p[0], p[1], p[2]);
                    context.hdmm_sticker_source_status = format!(
                        "REVIEW REQUIRED BEFORE ACTIVATING: {}. Source file: {}. Inspect the predicted/reference point in its CT scan, then click Set HDMM point.",
                        reviewed.provenance, path.display()
                    );
                }
                Err(error) => {
                    context.hdmm_sticker_source_status =
                        format!("HDMM sticker geometry NOT accepted: {error}");
                }
            }
            Task::none()
        }
        Message::ApplyHdmmMarkerCoordinates => {
            if context.marker_free_stage { return Task::none(); }
            // Only a measured reflective sticker point, not a generic CT
            // glass BB. This point is not supplied by the automatic detector.
            let values=context.hdmm_marker_coordinate_input
                .split(',').map(str::trim).map(str::parse::<f64>)
                .collect::<Result<Vec<_>,_>>();
            let result=match values {
                Ok(ref v) if v.len()==3 =>
                    context.rigid_fit.set_hdmm_target_lps([v[0],v[1],v[2]]),
                _=>Err("Enter exactly three CT LPS coordinates in millimetres, e.g. 100.2,-75.0,28.4".into())
            };
            match result {
                Ok(()) => {
                    if context.hdmm_sticker_source_status.starts_with(
                        "REVIEW REQUIRED BEFORE ACTIVATING:"
                    ) {
                        // Importing a reviewed file is not the same as setting
                        // its point; preserve provenance after explicit Set.
                        context.hdmm_sticker_source_status =
                            context.hdmm_sticker_source_status.replacen(
                                "REVIEW REQUIRED BEFORE ACTIVATING:",
                                "REVIEWED CT POINT SET:",
                                1,
                            );
                    }
                }
                Err(e) => context.rigid_fit.set_status(format!("HDMM point rejected: {e}")),
            }
            Task::none()
        }
        Message::ClearHdmmMarkerCoordinates => {
            context.rigid_fit.clear_hdmm_target();
            context.hdmm_marker_coordinate_input.clear();
            context.hdmm_sticker_source_status.clear();
            context.hdmm_sticker_source_status = "HDMM point cleared".into();
            Task::none()
        }
        Message::CaptureRigidBackground => {
            if context.offline_replay.is_some() {
                context.replay_notice = "Background capture is live-hardware-only; replayed fields are not a new independent background.".into();
                return Task::none();
            }
            match context.rigid_fit.capture_a1_background() {
                Ok(raw) => context.live_fits.apply_background_snapshot(&raw),
                Err(e) => context.rigid_fit.set_status(format!("Background: {e}")),
            }
            Task::none()
        }
        Message::SelectTrackingMode(mode) => {
            context.tracking_mode = mode;
            // No tracking algorithm may resume silently by switching modes
            // after the acquisition's raw input was invalidated.
            context.live_fits.set_fit_enabled(
                mode == TrackingMode::Independent &&
                !context.magnet_setup.recalibration_required &&
                context.rigid_fit.input_unreliable().is_none() &&
                context.raw_step_alert.is_none()
            );
            Task::none()
        }
        Message::RigidFitCompleted(completion) => {
            // The fitter also independently rejects stale generations.
            if context.rigid_fit.input_unreliable().is_some() {
                return Task::none();
            }
            context.rigid_fit.apply_completion(completion);
            Task::none()
        }
        Message::MaskedFitCompleted(completion) => {
            context.rigid_fit.apply_masked_completion(completion);
            write_dynamic_mask_log(context);
            Task::none()
        }
        Message::ToggleDynamicMasking(on) => {
            if !on {
                context.rigid_fit.disable_dynamic_masking();
                context.dynamic_masking_notice = "Dynamic channel masking off: default raw-step fault protection active.".into();
                return Task::none();
            }
            if context.rigid_fit.input_unreliable().is_some() {
                context.dynamic_masking_notice = "Acknowledge or restart the latched acquisition before enabling dynamic masking.".into();
                return Task::none();
            }
            match dynamic_mask_ranges(context) {
                Some(ranges) => {
                    context.rigid_fit.enable_dynamic_masking(ranges);
                    context.dynamic_masking_notice = if context.offline_replay.is_some() && context.mlx_status.as_ref().is_none_or(|s| !s.ok) {
                        "RESEARCH: dynamic masking on with the INFERRED, recorded gain 7 / res 0 / 0xC profile (historical replay only).".into()
                    } else {
                        "RESEARCH: dynamic masking on with verified sensor settings. Channels start a new 50-frame baseline.".into()
                    };
                    write_dynamic_mask_log(context);
                }
                None => {
                    context.dynamic_masking_notice = "Dynamic masking needs verified sensor settings (read hardware settings first).".into();
                }
            }
            Task::none()
        }
        Message::ToggleExperimentalGapRequalification(on) => {
            let policy = if on { channel_mask::GapPolicy::EvidenceExperimental } else { channel_mask::GapPolicy::Strict };
            if context.rigid_fit.set_gap_policy(policy) {
                context.dynamic_masking_notice = if on {
                    "EXPERIMENTAL (HE-MASK-01, provisional): gap channels may return when they agree with a gated pose from trusted channels. Not the production default.".into()
                } else { "Strict gap rule (default): gaps require explicit requalification.".into() };
                write_dynamic_mask_log(context);
            }
            Task::none()
        }
        Message::RequalifyChannels => {
            context.rigid_fit.requalify_channels();
            context.dynamic_masking_notice = "All channels requalifying: hold the magnets still and well inside range for 50 frames.".into();
            write_dynamic_mask_log(context);
            Task::none()
        }
        Message::ResetTrackingFault if context.raw_step_alert.is_some() => {
            // Alert reset only. The channel mask is NOT requalified.
            let reason = context.raw_step_alert.take().unwrap_or_default();
            context.sensor_traces.acknowledge_raw_steps();
            context.live_fits.resume_after_input_fault(
                context.tracking_mode == TrackingMode::Independent
                    && !context.magnet_setup.recalibration_required,
            );
            context.record_tracking_fault_event("manually reset (channel mask unchanged)", context.latest_tracking_frame_us, reason);
            Task::none()
        }
        Message::ResetTrackingFault => {
            let Some(reason) = context.rigid_fit.input_unreliable().map(str::to_owned) else {
                return Task::none();
            };
            context.sensor_traces.acknowledge_raw_steps();
            context.rigid_fit.acknowledge_input_fault();
            context.live_fits.resume_after_input_fault(
                context.tracking_mode == TrackingMode::Independent
                    && !context.magnet_setup.recalibration_required,
            );
            context.record_tracking_fault_event("manually reset", context.latest_tracking_frame_us, reason);
            Task::none()
        }
        Message::CopyRigidStatus => {
            iced::clipboard::write(rigid_fit_status_text(&context.rigid_fit.summary()))
        }
        Message::RecievedField(sensor_field) => {
            if context.offline_replay.is_some() { return Task::none(); }
            context.sensor_traces.update(&sensor_field);
            context.ping_field = Some(sensor_field);
            Task::none()
        },
        Message::ReceivedStreamFrame(frame) => {
            // Firmware subscriptions must never contaminate an offline run.
            if context.offline_replay.is_some() || context.replay_loading {
                return Task::none();
            }
            ingest_board_frame(context, frame, false)
        },
        Message::FitCompleted(completion) => {
            if context.rigid_fit.input_unreliable().is_some() {
                return Task::none();
            }
            context.live_fits.apply_fit_completion(completion);
            Task::none()
        },
        Message::StartFieldStream => {
            if context.offline_replay.is_some() || context.replay_loading {
                context.replay_notice = "Unload offline replay before starting the hardware field stream.".into();
                return Task::none();
            }
            if context.sensor_watcher.is_some() && (context.mlx_pending || context.mlx_status.is_none()) {
                context.mlx_diagnostic = "Read and verify hardware settings before starting the live stream.".into();
                return Task::none();
            }
            context.rigid_fit.start_new_acquisition();
            context.raw_step_alert = None;
            context.sensor_traces.reset_histories();
            context.live_fits.set_fit_enabled(
                context.tracking_mode == TrackingMode::Independent
                    && !context.magnet_setup.recalibration_required
            );
            context.gk_calibration.capturing = None;
            context.stream_status = "detecting boards".to_string();
            context.received_stream_frames = 0;

            if let Some(sw) = &context.sensor_watcher {
                let client = sw.get_client();

                Task::perform(
                    get_board_presence(client),
                    Message::ReceivedBoardPresence,
                )
            } else {
                Task::none()
            }
        }
        Message::ReceivedBoardPresence(presence) => {
            println!("Detected board presence: {:#?}", presence);

            context.board_presence = presence;
            context.live_fits.set_presence(context.board_presence.clone());
            context.rigid_fit.set_presence(context.board_presence.clone());
            context.sensor_traces.set_presence(context.board_presence.clone());

            context.stream_status = "restarting firmware stream".to_string();

            if let Some(sw) = &context.sensor_watcher {
                let client = sw.get_client();

                let Some(expected) = context.mlx_hardware.clone() else {
                    context.stream_status = "idle".into();
                    return Task::none();
                };
                Task::perform(restart_field_stream(client, expected), Message::FieldStreamStarted)
            } else {
                Task::none()
            }
        }
        Message::ResetBoardDisplacement(board_id) => {
            context.live_fits.reset_displacement(board_id);
            Task::none()
        }
        Message::FieldStreamStarted(result) => {
            if let Err(err) = result {
                context.stream_status = "idle".into();
                context.mlx_diagnostic = err.clone();
                context.mlx_status = None;
                context.mlx_hardware = None;
                invalidate_mlx_calibration(context);
                eprintln!("Failed to start field stream: {err}");
                return Task::none();
            }

            context.stream_status = "subscribing".to_string();

            if let Some(sw) = &mut context.sensor_watcher {
                let client = sw.get_client();

                let ingress = context.log_ingress.clone();
                Task::future(async move {
                    let sub = field_subscribe(client).await?;
                    ingress.reset_frame_sequence();
                    // Iced's bounded event proxy can stall while rendering. Keep
                    // consuming serial frames and preserve their order for live fits.
                    let (ui, receiver) = tokio::sync::mpsc::unbounded_channel();
                    tokio::spawn(relay_live_frames(sub, ingress, ui));
                    Some(receiver)
                }).and_then(|receiver| {
                    Task::run(
                        futures::stream::unfold(receiver, |mut receiver| async move {
                            receiver.recv().await.map(|frame| (frame, receiver))
                        }),
                        Message::ReceivedStreamFrame,
                    )
                })
            } else {
                Task::none()
            }
        }

        Message::StopFieldStream => {
                if context.offline_replay.is_some() || context.replay_loading {
                    context.replay_notice = "Use Pause or Unload for offline replay.".into();
                    return Task::none();
                }
                context.gk_calibration.capturing = None;
                context.stream_status = "stopping".to_string();
                if let Some(sw) = &context.sensor_watcher {
                    let client = sw.get_client();
                    Task::perform(
                        stop_field_stream(client), 
                        |_| Message::FieldStreamStopped,
                    )
                } else {
                    Task::none()
                }                
            
        }
        Message::FieldStreamStopped => {
            // Freeze the completed rigid history for review (same behavior as
            // independent plots). The next StartFieldStream still resets
            // fitting state for a fresh acquisition.
            context.rigid_fit.stop_stream();
            context.stream_status = "idle".to_string();
            Task::none()
        },

        Message::SelectFile => {
            if context.offline_replay.is_some() || context.replay_loading {
                context.log_notice = "Logging is disabled during offline replay; recorded source files are read-only.".into();
                return Task::none();
            }
            if context.file_writer.is_some() || context.log_stop_requested {
                context.log_notice = "Finish stopping/closing the current log before selecting a new file.".into();
                return Task::none();
            }
            if context.log_file_dialog_open {return Task::none();}
            context.log_file_dialog_open=true;
            iced::window::oldest()
                .and_then(|id| iced::window::run(id, open_file))
                .then(Task::future)
                .map(Message::FileOpened)
        },
        Message::FileOpened(picked) => {
            context.log_file_dialog_open=false;
            if context.file_writer.is_some() || context.log_stop_requested {
                context.log_notice="File selection ignored: existing log is still open or closing.".into();
                return Task::none();
            }
            if let Ok(handle)=picked {
                let path=handle.path().to_path_buf();
                if path.exists() {
                    // Do not change a previously resumable log into a
                    // pending-new file, and NEVER overwrite an old recording.
                    context.log_notice=format!(
                        "EXISTING FILE PROTECTED: {}. To append to your last log, use Resume previous log; otherwise choose a NEW unique filename.",
                        path.display());
                } else {
                    // Selection ONLY stores the path; no file is opened or
                    // created until the user explicitly clicks Start Logging.
                    context.log_file_path=Some(path.clone());
                    context.log_resume_available=false;
                    context.logged_bytes=0;
                    context.log_stop_requested=false;
                    context.log_write_failed=false;
                    context.log_notice=format!(
                        "Filename selected (NOT recording): {}. Click Start Logging to create and record into it.",path.display());
                }
            }
            Task::none()
        },
        Message::StartLogging => {
            if context.offline_replay.is_some() || context.replay_loading {
                context.log_notice = "Recording replayed frames is disabled; unload replay to log a new hardware acquisition.".into();
                return Task::none();
            }
            if context.file_writer.is_some() || context.log_stop_requested
                || context.log_file_dialog_open {
                context.log_notice="Logging already active, selecting a file, or still closing.".into();
                return Task::none();
            }
            if context.log_resume_available {
                context.log_notice="This log already exists. Use Resume previous log (append) to preserve it, or Select File for a NEW recording.".into();
                return Task::none();
            }
            let Some(path)=context.log_file_path.clone() else {
                context.log_notice="Select a NEW filename before starting logging.".into();
                return Task::none();
            };
            if context.sensor_watcher.is_some() {
                let Some(hardware) = context.mlx_hardware.as_ref().filter(|_| context.mlx_status.is_some()) else {
                    context.log_notice = "Read and verify hardware settings before recording.".into();
                    return Task::none();
                };
                if !path.exists() {
                    let metadata = mlx_sidecar_path(&path);
                    let result = std::fs::OpenOptions::new().write(true).create_new(true).open(&metadata)
                        .and_then(|file| serde_json::to_writer_pretty(file, &hardware.metadata()).map_err(std::io::Error::other));
                    if let Err(error) = result {
                        context.log_notice = format!("Cannot write configuration provenance: {error}");
                        return Task::none();
                    }
                }
            }
            // Atomic create_new protects against another application creating
            // the selected file between the file dialog and this click.
            match create_new_log(&path).and_then(|file| RawLogger::start(file, 8, context.log_ingress.clone())) {
                Ok(writer) => {
                    context.file_writer=Some(writer);
                    context.logged_bytes=8;
                    context.log_stop_requested=false;
                    context.log_write_failed=false;
                    context.log_session_started=Some((std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH).map(|d|d.as_secs_f64()).unwrap_or(f64::NAN), false));
                    let provenance=record_log_session(context,&path,"start",None,None)
                        .err().map(|e|format!(" WARNING: {e}")).unwrap_or_default();
                    context.log_notice=format!(
                        "LOGGING STARTED: {}. Saving incoming board frames; start the field stream if needed. App SHA-256 {}…{provenance}",
                        path.display(),short_sha());
                }
                Err(error) if error.kind()==std::io::ErrorKind::AlreadyExists => {
                    context.log_notice=format!(
                        "EXISTING FILE PROTECTED: {}. No data overwritten. Select a NEW filename.",path.display());
                }
                Err(error) => {
                    context.log_notice=format!("Cannot start logging to {}: {error}",path.display());
                }
            }
            Task::none()
        },
        Message::ResumeLogging => {
            if context.offline_replay.is_some() || context.replay_loading {
                context.log_notice = "Cannot append replay frames into a hardware log.".into();
                return Task::none();
            }
            if context.file_writer.is_some() || context.log_stop_requested
                || context.log_file_dialog_open {
                context.log_notice = "Cannot resume until the prior log is fully flushed and closed.".into();
                return Task::none();
            }
            if context.log_write_failed {
                context.log_notice = "Previous write failed: resume refused. Preserve this file and select a NEW filename.".into();
                return Task::none();
            }
            if !context.log_resume_available {
                context.log_notice = "No successfully closed log to resume; press Start Logging for a new selected filename.".into();
                return Task::none();
            }
            if let Some(path) = context.log_file_path.clone() {
                if context.sensor_watcher.is_some() {
                let recorded = std::fs::read(mlx_sidecar_path(&path)).ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
                if recorded.is_none() || context.mlx_status.is_none()
                    || context.mlx_hardware.as_ref().map(MlxHardware::metadata) != recorded
                {
                    context.log_notice = "Recording configuration differs or is unknown. Select a new file.".into();
                    return Task::none();
                }
            }
            match reopen_log_for_append(&path).and_then(|(file, bytes)| {
                    RawLogger::start(file, bytes, context.log_ingress.clone()).map(|writer| (writer, bytes))
                }) {
                    Ok((writer,bytes)) => {
                        context.file_writer=Some(writer);
                        context.log_resume_available=false;
                        context.logged_bytes=bytes;
                        context.log_stop_requested=false;
                        context.log_session_started=Some((std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH).map(|d|d.as_secs_f64()).unwrap_or(f64::NAN), true));
                        let provenance=record_log_session(context,&path,"start",None,None)
                            .err().map(|e|format!(" WARNING: {e}")).unwrap_or_default();
                        context.log_notice=format!(
                            "APPENDING to existing log: {}. Previous bytes preserved; Start Field Stream if stopped.{provenance}",path.display());
                    }
                    Err(error) => {
                        context.log_notice=format!(
                            "Cannot safely resume {}: {error}. Existing file unchanged; select a NEW filename.",path.display());
                    }
                }
            } else {
                context.log_notice="No previous log to resume; select a NEW filename.".into();
            }
            Task::none()
        }
        Message::StopLogging => {
            if let Some(writer) = &mut context.file_writer {
                context.log_stop_requested = true;
                writer.stop();
                context.log_notice = "Stopping log: draining frames and syncing to disk...".into();
            }
            Task::none()
        },
        Message::RawLogPoll => {
            let finished = context.file_writer.as_mut().and_then(RawLogger::poll);
            if let Some(result) = finished {
                {
                    let writer = context.file_writer.as_ref().expect("polled writer");
                    let stats = writer.snapshot();
                    let drain = writer.drain_report();
                    let saved = context.log_file_path.as_deref()
                        .map(|path| record_log_session(context, path, "close", Some(writer), Some(&result)))
                        .unwrap_or_else(|| Err("Logger diagnostics not saved (no log path)".into()));
                    context.logged_bytes = stats.bytes;
                    context.file_writer = None;
                    context.log_stop_requested = false;
                    context.log_session_started = None;
                    context.log_resume_available = result.is_ok();
                    context.log_write_failed = result.is_err();
                    let losses = log_loss_status(stats);
                    let diagnostics = format!(
                        " Queue peak {} of {} frames; drain {}; app SHA-256 {}…{}",
                        stats.queue_high_water, raw_logger::QUEUE_FRAMES,
                        drain.map(|d| format!("{:.3} s writes, {:.3} s with final sync ({} frames pending at stop)",
                            d.write_drain.as_secs_f64(), d.total_drain.as_secs_f64(), d.pending_at_stop))
                            .unwrap_or_else(|| "not measured (writer ended before Stop Logging)".into()),
                        short_sha(),
                        match saved { Ok(()) => " (saved to .logger.jsonl)".to_string(), Err(e) => format!(" WARNING: {e}") },
                    );
                    context.log_notice = match result {
                        Ok(()) => format!(
                            "Log synced and closed. {} frames written this session{losses}. Resume previous log to append.{diagnostics}",
                            stats.written,
                        ),
                        Err(error) => format!(
                            "RAW LOG ERROR: {error}. {} frames written before error, {} accepted frames unconfirmed{losses}. Append disabled; verify the file.{diagnostics}",
                            stats.written, stats.pending(),
                        ),
                    };
                }
            }
            Task::none()
        },
        Message::UpdateMlxGain(s) => {
            context.mlx_gain = s;
            Task::none()
        }

        Message::UpdateMlxResolution(s) => {
            context.mlx_resolution = s;
            Task::none()
        }

        Message::UpdateMlxHallConf(s) => {
            context.mlx_hall_conf = s;
            Task::none()
        }

        Message::SelectWideMlxRangePreset => {
            // Preset only; never write hardware behind the operator's back.
            // RES=1 is the widest symmetric digital 16-bit mode supported
            // whether or not the existing chip has TCMP enabled.
            // RES=2/3 require independently checking TCMP and include an
            // asymmetric output encoding at RES=3.
            context.mlx_gain = "0".to_string();
            context.mlx_resolution = "1".to_string();
            context.mlx_hall_conf = MLX_HALL_CONF_DEFAULT_LABEL.to_string();
            Task::none()
        }

        Message::GetMlxSensitivity | Message::SetMlxSensitivity => {
            if context.offline_replay.is_some() || context.replay_loading
                || context.stream_status != "idle" || context.file_writer.is_some() || context.mlx_pending
            {
                return Task::none();
            }
            let Some(sw) = &context.sensor_watcher else { return Task::none(); };
            let client = sw.get_client();
            let applying = matches!(message, Message::SetMlxSensitivity);
            let wanted = MlxSensitivityConfig {
                gain: context.mlx_gain.parse().unwrap_or(u8::MAX),
                resolution: context.mlx_resolution.parse().unwrap_or(u8::MAX),
                hall_conf: hall_conf_label_to_value(&context.mlx_hall_conf),
            };
            if applying && !wanted.valid() {
                context.mlx_diagnostic = "Choose a supported gain, resolution and HALLCONF.".into();
                return Task::none();
            }
            context.mlx_pending = true;
            let session = context.mlx_session;
            Task::perform(async move {
                let result = async {
                    if applying {
                        let applied = async_std::future::timeout(Duration::from_secs(15), client.send_resp::<SetMlxSensitivity>(&wanted))
                            .await.map_err(|_| "Timed out applying volatile configuration".to_owned())?
                            .map_err(|e| format!("{e:?}"))?;
                        let hardware = read_mlx_hardware(client).await?;
                        let matching = hardware.uniform().is_some_and(|s| s.gain == wanted.gain
                            && s.resolution == wanted.resolution && s.hall_conf == wanted.hall_conf);
                        if !applied.ok || !matching {
                            return Ok((hardware, false));
                        }
                        Ok((hardware, true))
                    } else {
                        read_mlx_hardware(client).await.map(|hardware| (hardware, true))
                    }
                }.await;
                (session, applying, result)
            }, |(session, applying, result)| Message::ReceivedMlxHardware(session, applying, result))
        }
        Message::ReceivedMlxHardware(session, applying, result) => {
            if session != context.mlx_session || context.offline_replay.is_some() {
                return Task::none();
            }
            context.mlx_pending = false;
            let previous = context.mlx_hardware.take();
            context.mlx_status = None;
            match result {
                Ok((hardware, accepted)) => {
                    context.mlx_status = accepted.then(|| hardware.uniform()).flatten();
                    context.mlx_diagnostic = if context.mlx_status.is_some() {
                        "All detected sensors verified.".into()
                    } else {
                        "Mixed, failed, or unverified configuration. Live tracking is blocked.".into()
                    };
                    context.mlx_hardware = Some(hardware);
                }
                Err(error) => context.mlx_diagnostic = format!("Hardware readback unavailable: {error}"),
            }
            if applying || previous != context.mlx_hardware || context.mlx_status.is_none() {
                invalidate_mlx_calibration(context);
            }
            Task::none()
        }

        Message::GetMlxTiming => {
            if context.offline_replay.is_some() { return Task::none(); }
            if let Some(sw) = &context.sensor_watcher {
                let client = sw.get_client();
                Task::perform(
                    get_mlx_timing(client),
                    Message::ReceivedMlxTiming,
                )
            } else {
                Task::none()
            }
        }

        Message::ReceivedMlxTiming(status) => {
            context.mlx_timing_status = Some(status);
            Task::none()
        }


        Message::UiScaleIncrease => {
            context.ui_scale_steps = (context.ui_scale_steps + 1).min(10);
            Task::none()
        }

        Message::UiScaleDecrease => {
            context.ui_scale_steps = (context.ui_scale_steps - 1).max(-4);
            Task::none()
        }

        Message::UiScaleReset => {
            context.ui_scale_steps = 0;
            Task::none()
        }

        Message::CopyMlxStatus => {
            iced::clipboard::write(mlx_status_text(context))
        }

        Message::CopyMlxTiming => {
            iced::clipboard::write(mlx_timing_text(context))
        }

        Message::CopyBoardCadence(board_id) => {
            let cadence = context
                .live_fits
                .board_summaries()
                .into_iter()
                .find(|summary| summary.board_id == board_id)
                .map(|summary| board_cadence_text(&summary))
                .unwrap_or_else(|| format!("Board {} · Cadence: unavailable", board_id));

            iced::clipboard::write(cadence)
        }

        Message::CopyFitStatus(board_id) => {
            let status = context
                .live_fits
                .board_summaries()
                .into_iter()
                .find(|summary| summary.board_id == board_id)
                .map(|summary| board_fit_status_text(&summary))
                .unwrap_or_else(|| format!("Board {} · Fit worker: unavailable", board_id));

            iced::clipboard::write(status)
        }

        Message::CopyLogStatus => {
            iced::clipboard::write(log_status_text(context))
        }

        Message::CopyAllDiagnostics => {
            iced::clipboard::write(all_diagnostics_text(context))
        }

        Message::SelectDashboardTab(tab) => {
            // Switching between plots does not change the selected fitter:
            // Both always shows the same tracking mode plus sensor traces.
            context.dashboard_tab = tab;
            Task::none()
        }

        Message::SelectSensorTrace {
            board_id,
            sensor_index,
        } => {
            context.sensor_traces.select_sensor(board_id, sensor_index);
            Task::none()
        }
    }
}

fn view(context: &Context) -> Element<'_, Message> {
    let serial_selector = combo_box(
        &context.sensors,
        "Select Sensor",
        context.sensor_watcher.as_ref().map(|s| s.port_info()),
        Message::PortSelected,
    )
    .on_open(Message::UpdatePorts);

    let ping_widget = container(row![
        text("Board Number: "),
        text_input("Board Number", &context.ping_args.board).on_input(Message::UpdatePingBoard),
        text("Sensor Number: "),
        text_input("Sensor Number", &context.ping_args.sensor).on_input(Message::UpdatePingSensor),
        button("Get Field Value").on_press(Message::GetField),
        text(format!("x: {:.2}", context.ping_field.as_ref().map(|f| f.field.x.map(|x| x.value()).unwrap_or(0.0)).unwrap_or(0.0))),
        text(format!("y: {:.2}", context.ping_field.as_ref().map(|f| f.field.y.map(|y| y.value()).unwrap_or(0.0)).unwrap_or(0.0))),
        text(format!("z: {:.2}", context.ping_field.as_ref().map(|f| f.field.z.map(|z| z.value()).unwrap_or(0.0)).unwrap_or(0.0))),
    ]);

    let can_manage_log=context.file_writer.is_none()
        && !context.log_stop_requested && !context.log_file_dialog_open
        && context.offline_replay.is_none() && !context.replay_loading;
    let mut select_log_button=button("Select File");
    if can_manage_log {
        select_log_button=select_log_button.on_press(Message::SelectFile);
    }
    let mut start_log_button=button("Start Logging");
    if can_manage_log && context.log_file_path.is_some() && !context.log_resume_available {
        start_log_button=start_log_button.on_press(Message::StartLogging);
    }
    let mut resume_log_button=button("Resume Previous Log (append)");
    if can_manage_log && context.log_resume_available && !context.log_write_failed {
        resume_log_button=resume_log_button.on_press(Message::ResumeLogging);
    }
    let mut stop_log_button=button("Stop Logging");
    if context.file_writer.is_some() && !context.log_stop_requested {
        stop_log_button=stop_log_button.on_press(Message::StopLogging);
    }
    let log_path_label = context.log_file_path.as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "None selected".into());

    // Keep the complete acquisition workflow in one visually distinct panel.
    // The instructions deliberately precede Select File and the stream controls.
    let logging_panel = container(
        column![
            text("Measurement logging").size(18),
            text("1. Select File: choose a NEW .bin filename (nothing is created or recorded yet)."),
            text("2. Start Field Stream to view sensor data. Start Logging separately to CREATE the selected file and save incoming frames."),
            text("3. Stop Logging drains and closes the file. Resume Previous Log (append) continues that file; Start Logging never overwrites."),
            text("4. Stop Field Stream pauses acquisition only; Restart Field Stream continues recording if logging is active."),
            row![
                select_log_button,
                start_log_button,
                stop_log_button,
            ].spacing(8),
            row![
                resume_log_button,
            ].spacing(8),
            row![
                if context.offline_replay.is_some() || context.replay_loading {
                    button("Start Field Stream (disabled during replay)")
                } else {
                    button("Start Field Stream").on_press(Message::StartFieldStream)
                },
                if context.offline_replay.is_some() || context.replay_loading {
                    button("Stop Field Stream (use replay controls)")
                } else {
                    button("Stop Field Stream").on_press(Message::StopFieldStream)
                },
            ].spacing(8),
            text(format!("Current / last log: {log_path_label}")),
            row![
                text(log_status_text(context)),
                button("Copy log stats").on_press(Message::CopyLogStatus),
            ].spacing(8),
            text(if context.log_notice.is_empty() {
                "Select a new .bin filename before starting the stream.".to_string()
            } else {
                context.log_notice.clone()
            }),
            text("LOGGING and STREAMING are independent. File selected alone is NOT recording. Resume checks MLXBF002 frame boundaries and appends only; Stop Logging does not stop streaming."),
        ]
        .spacing(6),
    )
    .padding(12)
    .width(Length::Fill)
    .style(iced::widget::container::bordered_box);

    // Offline replay is a separate, read-only acquisition mode. Neither
    // its source file nor any existing hardware log can be written by it.
    let can_load_replay = context.offline_replay.is_none() && !context.replay_loading
        && (context.stream_status.is_empty() || context.stream_status == "idle")
        && context.file_writer.is_none() && !context.log_stop_requested
        && !context.log_file_dialog_open;
    let mut replay_load_button = button("Open MLXBF002 recording");
    if can_load_replay {
        replay_load_button = replay_load_button.on_press(Message::LoadOfflineReplay);
    }
    let mut replay_play_button = button("Play");
    let mut replay_pause_button = button("Pause");
    let mut replay_restart_button = button("Restart");
    let mut replay_unload_button = button("Unload");
    if let Some(replay) = &context.offline_replay {
        if !replay.running && !replay.finished() {
            replay_play_button = replay_play_button.on_press(Message::ReplayPlay);
        }
        if replay.running {
            replay_pause_button = replay_pause_button.on_press(Message::ReplayPause);
        }
        replay_restart_button = replay_restart_button.on_press(Message::ReplayRestart);
        replay_unload_button = replay_unload_button.on_press(Message::ReplayUnload);
    }
    let replay_status_text = if let Some(replay) = &context.offline_replay {
        format!("{} | {}", replay.recording.path().display(), replay.progress())
    } else if context.replay_loading {
        "Loading recording; please do not start a hardware stream.".to_string()
    } else {
        "No recording loaded".to_string()
    };
    let replay_panel = container(column![
        text("OFFLINE REPLAY — read-only, no sensor boards needed").size(18),
        text("Load an existing MLXBF002 log to drive raw Hall traces, range warnings and (only with a separately verified matching calibration profile) the experimental six-DOF fitter. This does NOT import measured optical HDMM."),
        row![
            replay_load_button,
            replay_play_button,
            replay_pause_button,
            replay_restart_button,
            replay_unload_button,
            text("Speed:"),
            pick_list(
                ReplaySpeed::ALL.to_vec(),
                context.offline_replay.as_ref().map(|replay| replay.speed),
                Message::ReplaySpeedSelected,
            ),
        ].spacing(8),
        text(replay_status_text),
        text(context.replay_notice.as_str())
            .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
        text("REPLAY SAFETY: live acquisition and logging are disabled while a file is loaded. Historical firmware gain/resolution is UNKNOWN from this binary; dotted limits are provisional. Raw fields may already be wrapped; QC and independent CT/HDMM truth are still required."),
    ].spacing(8))
        .padding(12)
        .width(Length::Fill)
        .style(iced::widget::container::bordered_box);

    let stream_widget = container(
        column![
            replay_panel,
            logging_panel,
            text(format!(
                "Stream: {} · host frames received {}",
                if context.offline_replay.is_some() {
                    "OFFLINE REPLAY (not hardware)"
                } else if context.stream_status.is_empty() {
                    "idle"
                } else {
                    context.stream_status.as_str()
                },
                context.received_stream_frames,
            )),
            text(board_presence_text(&context.board_presence)),
            if let Some(reason) = context.rigid_fit.input_unreliable() {
                Element::from(row![
                    text(raw_input_fault_status(reason))
                        .width(Length::Fill).wrapping(iced::widget::text::Wrapping::WordOrGlyph),
                    tracking_fault_reset_button(),
                ].spacing(10))
            } else if let Some(reason) = &context.raw_step_alert {
                Element::from(row![
                    text(format!("SUSPECTED DIGITAL WRAPAROUND — {reason}. Dynamic channel masking (research) excludes affected axes and gates the rigid pose; independent fits are suspended. Resetting this alert does not requalify any channel."))
                        .width(Length::Fill).wrapping(iced::widget::text::Wrapping::WordOrGlyph),
                    tracking_fault_reset_button(),
                ].spacing(10))
            } else {
                Element::from(text("Input QC: no raw-step fault latched."))
            },
            text(live_hall_range_status(context))
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            text("Range advisories use the latest X/Y/Z from every sensor. Caution starts at 65%; back off at 80%. The guides estimate headroom. A separate raw-step fault can suspend motion tracking."),
            button("Copy all diagnostics").on_press(Message::CopyAllDiagnostics),
        ]
        .spacing(10),
    );

    let live_tracking_widget = {
        let summaries = context.live_fits.board_summaries();

        let rigid = context.rigid_fit.summary();
        // Retained only for archived A1-specific background handling.
        let is_a1_demo = rigid.location_preset == Some(MagnetLocationPreset::A1Demo);
        let pose_label = rigid_fit_status_text(&rigid);
        let profile_status = if let Some(name) = &rigid.profile_name {
            format!("Active profile: {name}")
        } else if rigid.location_preset.is_some() {
            "Profile: calibration required (setup reference only)".to_string()
        } else {
            "Active profile: none — load a calibrated Gamma Knife profile".to_string()
        };
        let fit_quality = if rigid.input_unreliable.is_some() {
            format!("NO VALID CURRENT POSE — input QC latched; {} earlier completed fits retained for historical review ONLY.", rigid.completed)
        } else {
            rigid.result.as_ref()
                .map(|r| format!("Field RMSE {:.3} mT · {} sensors · accepted {} / rejected {} · fit {:.0} ms",
                    r.rmse_mt, r.sensor_count, rigid.completed.saturating_sub(rigid.rejected),
                    rigid.rejected, rigid.last_duration_ms.unwrap_or(0.0)))
                .unwrap_or_else(|| format!("No accepted fit yet · {} completed / {} rejected",
                    rigid.completed, rigid.rejected))
        };
        let stale_prefix = if rigid.dynamic.as_ref().is_some_and(|d| d.stale) { "STALE (last valid pose, not current) · " } else { "" };
        let position_line = rigid.translation_from_zero
            .map(|d| {
                let magnitude = (d[0]*d[0] + d[1]*d[1] + d[2]*d[2]).sqrt();
                format!("{stale_prefix}X {:+.2} mm     Y {:+.2} mm     Z {:+.2} mm     |Δr| {:.2} mm",
                    d[0], d[1], d[2], magnitude)
            }).unwrap_or_else(|| "XYZ: waiting for accepted fit and zero".into());
        let rotation_line = rigid.rotation_from_zero_deg
            .map(|angle| format!("{stale_prefix}Relative rotation: {:.2}°", angle))
            .unwrap_or_else(|| "Relative rotation: awaiting fit".into());
        let dynamic_panel = column![
            row![
                checkbox(rigid.dynamic.is_some())
                    .label("Dynamic channel masking (RESEARCH, opt-in)")
                    .on_toggle(Message::ToggleDynamicMasking),
                button("Requalify channels").on_press_maybe(rigid.dynamic.is_some().then_some(Message::RequalifyChannels)),
                checkbox(context.rigid_fit.gap_policy() == channel_mask::GapPolicy::EvidenceExperimental)
                    .label("Experimental gap requalification (not default)")
                    .on_toggle_maybe(rigid.dynamic.is_some().then_some(Message::ToggleExperimentalGapRequalification)),
            ].spacing(10),
            text(dynamic_masking_status_text(&rigid, &context.dynamic_masking_notice))
                .width(Length::Fill).wrapping(iced::widget::text::Wrapping::WordOrGlyph),
        ].spacing(6);
        let dicom_panel = container(column![
            text("DICOM Geometry — CT preview"),
            row![
                text("Detector:"),
                pick_list(
                    cbct_geometry::CbctDetectorVariant::SELECTABLE.to_vec(),
                    Some(context.cbct_detector_variant),
                    Message::SelectCbctDetectorVariant,
                ),
            ].spacing(8),
            text("Original: baseline detector, speedups off. Hybrid: alternate board detector. Optimized: accelerated maintained detector."),
            text("Spatially constrained: searches only inside the boxes of a region file you select for this setup. No default file, no automatic fallback. Sites arrive in firmware order with direct/inferred labels; review the region overlay before approval."),
            if context.cbct_detector_variant.requires_regions() {
                row![
                    if context.cbct_importing { button("Select region file") }
                    else { button("Select region file").on_press(Message::SelectCbctRegionFile) },
                    text(context.cbct_region_file.as_ref()
                        .map(|p| format!("Regions: {}", p.display()))
                        .unwrap_or_else(|| "No region file selected. Import is blocked.".into())),
                ].spacing(8)
            } else { row![] },
            if let Some(geometry) = context.cbct_geometry.as_ref().filter(|g| g.spatial_provenance().is_some()) {
                let review = spatial_review(context);
                let inferred = geometry.inferred_chip_count();
                column![
                    row![
                        button("Open region overlay").on_press(Message::OpenCbctRegionOverlay),
                        if review.overlay_reviewed { button("Overlay reviewed") }
                        else { button("I reviewed the overlay").on_press(Message::ConfirmCbctOverlayReviewed) },
                        if inferred > 0 && !review.inferred_chips_approved && review.overlay_reviewed {
                            button("Approve inferred chips").on_press(Message::ApproveCbctInferredChips)
                        } else { button("Approve inferred chips") },
                    ].spacing(8),
                    text(format!("Overlay review: {} · inferred chips: {}{}",
                        if review.overlay_reviewed { "DONE" } else { "REQUIRED before approval" },
                        inferred,
                        if inferred == 0 { String::new() }
                        else if review.inferred_chips_approved { " (operator approved)".into() }
                        else { " (APPROVAL REQUIRED)".into() })),
                    text(geometry.chip_provenance_lines().join("\n")),
                ].spacing(4)
            } else { column![] },
            text("Original, Hybrid and Optimized are bundled with the app. Hybrid uses separately reviewed PCB geometry; the DICOM Python environment is still required."),
            text("Changing detector revokes mapping approval. CT import detects magnets, chips and optional glass BB ONLY. The optical HDMM sticker is a separate, operator-reviewed search; importing CT never identifies it or enables tracking."),
            row![
                if context.cbct_setup_checking || context.cbct_importing {
                    button("Check DICOM packages")
                } else {button("Check DICOM packages").on_press(Message::CheckCbctSetup)},
                button("Copy setup commands").on_press(Message::CopyCbctSetupInstructions),
                button("Copy package report").on_press(Message::CopyCbctSetupResults),
            ].spacing(8),
            text("Install once on each lab computer: app/python_cbct/requirements.txt. Run scripts/setup_dicom_windows.ps1 or use Copy setup commands. No packages are installed by these buttons."),
            text(if context.cbct_setup_status.is_empty() {
                "DICOM Python environment not checked on this computer.".to_string()
            } else {context.cbct_setup_status.clone()}),
            row![
                button("Import CT ZIP").on_press(Message::ImportCbctZip),
                button("Import CT folder").on_press(Message::ImportCbctFolder),
                button("Load CT detections JSON").on_press(Message::LoadCbctDetectionsJson),
            ].spacing(8),
            text(if context.cbct_status.is_empty() {
                "No DICOM geometry imported".to_string()
            } else { context.cbct_status.clone() }),
            // Animated activity indicator: NOT a measured percentage. Detection
            // stages currently provide no reliable work denominator.
            text(if let Some(start) = context.cbct_started {
                let slot = (start.elapsed().as_millis() / 250 % 20) as usize;
                let mut cells = vec!['░'; 20];
                for offset in 0..5 { cells[(slot + offset) % 20] = '█'; }
                format!("{}  Working · {:.0}s elapsed", cells.into_iter().collect::<String>(),
                    start.elapsed().as_secs_f64())
            } else { String::new() }),
            row![
                if context.cbct_importing {
                    button("Cancel detection").on_press(Message::CancelCbctImport)
                } else {
                    button("Cancel detection")
                },
                button(if context.cbct_show_log { "Hide log" } else { "Show log" })
                    .on_press(Message::ToggleCbctLog),
                button(if context.cbct_show_details { "Hide details" } else { "Show details" })
                    .on_press(Message::ToggleCbctDetails),
            ].spacing(8),
            row![
                if context.cbct_geometry.is_some() {
                    button("Copy CT positions").on_press(Message::CopyCbctCoordinates)
                } else { button("Copy CT positions") },
                button("Copy CT status").on_press(Message::CopyCbctStatus),
                if context.cbct_geometry.is_some() {
                    button("Copy CT details").on_press(Message::CopyCbctDetails)
                } else { button("Copy CT details") },
                button("Copy CT log").on_press(Message::CopyCbctLog),
            ].spacing(8),
            text(context.cbct_geometry.as_ref().map(|geometry| {
                format!("{} · {} magnets · {} sensor arrays ({} chips) · {} glass BB candidate\nUnreviewed CT geometry only — magnetic calibration and HDMM identity not verified.",
                    geometry.scan_path.file_name().map(|v| v.to_string_lossy().into_owned()).unwrap_or_default(),
                    geometry.magnets.len(), geometry.arrays.len(),
                    geometry.arrays.iter().map(|a|a.detected_chip_positions_lps_mm.len()).sum::<usize>(),
                    geometry.markers.len())
            }).unwrap_or_default()),
            text(context.cbct_geometry.as_ref().map(|geometry| {
                match geometry.register_ct_boards_v2() {
                    Ok(boards) => format!("CT-only mapping: {} boards registered geometrically (provisional; confirm JST and chip faces).",boards.len()),
                    Err(error) => format!("CT-only mapping unavailable: {error}. The separate CAD-assisted review may still be valid.")
                }
            }).unwrap_or_default()),
            text(if context.cbct_show_details {
                context.cbct_geometry.as_ref()
                    .map(|geometry| format!("{}\n\n{}",geometry.summary(),geometry.registration_preview_v2()))
                    .unwrap_or_else(|| "No geometry results to display.".into())
            } else { String::new() }),
            text(if context.cbct_show_log {
                context.cbct_progress.as_ref()
                    .and_then(|p| p.lock().ok().map(|state| state.log.join("\n")))
                    .unwrap_or_else(|| if context.cbct_last_log.is_empty() {
                        "No detection log available.".into()
                    } else { context.cbct_last_log.clone() })
            } else { String::new() }),
        ].spacing(6))
        .padding(12)
        .width(Length::Fill)
        .style(iced::widget::container::bordered_box);

        // Keep the full scientific registration report available on demand
        // without flooding the main tracking controls with 48 indices and
        // three raw Hall-to-LPS matrices.
        let cad_mapping_panel = container(column![
            text("CT sensor mapping").size(20),
            text("CT measures the sensor chips. The top board's connector direction comes from a KiCad mounting estimate, not a CT measurement.")
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            row![
                if context.cbct_geometry.is_some() {
                    button("Preview mapping").on_press(Message::ReviewCadGkRegistration)
                } else { button("Preview mapping") },
                if context.gk_calibration.cad_review_preview.is_some() {
                    button(if context.gk_calibration.cad_review_details_expanded {
                        "Hide details"
                    } else { "Show details" }).on_press(Message::ToggleCadMappingDetails)
                } else { button("Show details") },
                if context.gk_calibration.cad_review_preview.is_some() {
                    button("Copy mapping").on_press(Message::CopyCadMappingDetails)
                } else { button("Copy mapping") },
            ].spacing(8),
            text(context.gk_calibration.cad_review_summary.as_deref()
                .unwrap_or("No mapping preview yet. Import CT results and select Preview mapping."))
                .size(16)
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            if context.gk_calibration.cad_review_details_expanded {
                // The scrollable and its content must BOTH fill the available
                // horizontal space. Otherwise Iced sizes the scroll area to
                // the unwrapped text, leaving a blank strip at the right.
                container(column![
                    text("Detailed sensor mapping (scroll for all three boards)")
                        .size(17).width(Length::Fill),
                    scrollable(
                        text(context.gk_calibration.cad_review_preview.as_deref()
                            .unwrap_or("No mapping details available."))
                            .size(16)
                            .width(Length::Fill)
                            .wrapping(iced::widget::text::Wrapping::WordOrGlyph)
                    )
                    .width(Length::Fill)
                    .height(Length::Fixed(420.0)),
                ]
                .spacing(8)
                .width(Length::Fill))
                .padding(12)
                .width(Length::Fill)
                .style(iced::widget::container::bordered_box)
            } else {
                container(text(""))
            },
            text("Before approval: confirm board 0 = top, 1 = left, 2 = right; correct PCB revision and chip-facing sides; top JST toward patient right and side JSTs inferior.")
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            row![
                if context.gk_calibration.cad_review_preview.is_some()
                    && !context.gk_calibration.cad_mapping_approved {
                    button("Approve for calibration")
                        .on_press(Message::ApproveCadGkRegistration)
                } else { button("Approve for calibration") },
                if context.gk_calibration.cad_mapping_approved {
                    button("Revoke approval").on_press(Message::RevokeCadGkRegistration)
                } else { button("Revoke approval") },
            ].spacing(8),
            text(if context.gk_calibration.cad_mapping_approved {
                "APPROVED for experimental calibration only. This does not validate tracking."
            } else if context.gk_calibration.cad_review_preview.is_some() {
                "PREVIEW PASSED. Awaiting explicit approval."
            } else {
                "NOT APPROVED. A valid CT mapping preview is required."
            }),
        ].spacing(9).width(Length::Fill))
        .padding(12)
        .width(Length::Fill)
        .style(iced::widget::container::bordered_box);

        // One HDMM CT workflow. Neither CBCT import nor ordinary bright-object
        // detection identifies a reflective sticker. Review the CT image before
        // approving an unverified candidate; only Set activates its position.
        let hdmm_choices = context.hdmm_ct_proposal.as_ref()
            .map(|p| p.candidates.iter().map(|c|c.id.clone()).collect::<Vec<_>>())
            .unwrap_or_default();
        let mut hdmm_candidate_rows = column![
            text("CT proposal components (NOT optical sticker identities)").size(14),
        ].spacing(4);
        if let Some(proposal) = context.hdmm_ct_proposal.as_ref() {
            if proposal.candidates.is_empty() {
                hdmm_candidate_rows = hdmm_candidate_rows.push(text(
                    "No candidate returned. The detector may have abstained; do not invent sticker coordinates."
                ));
            }
            for candidate in proposal.candidates.iter().take(24) {
                hdmm_candidate_rows = hdmm_candidate_rows.push(
                    text(candidate.detail.as_str()).size(12)
                        .wrapping(iced::widget::text::Wrapping::WordOrGlyph)
                );
            }
            if proposal.candidates.len() > 24 {
                hdmm_candidate_rows = hdmm_candidate_rows.push(
                    text(format!("Showing first 24 of {} candidates; full list in the saved JSON.",
                        proposal.candidates.len()))
                );
            }
            if let Some(focus) = proposal.distal_review_focus.as_deref() {
                hdmm_candidate_rows = hdmm_candidate_rows.push(text(format!(
                    "Preview focus: {focus} (anatomical review aid ONLY; NOT selected or approved)"
                )));
            }
        }
        let hdmm_ready_for_review = context.hdmm_ct_proposal.as_ref()
            .zip(context.hdmm_ct_candidate_choice.as_ref())
            .is_some_and(|(p, selected)| p.candidates.iter()
                .any(|c| &c.id == selected && !c.edge_limited));
        let hdmm_can_approve = hdmm_ready_for_review
            && context.hdmm_ct_review_note.trim().chars().count() >= 20
            && !context.hdmm_ct_searching && !context.hdmm_ct_approving
            && !context.cbct_importing;
        let hdmm_panel = container(column![
            text("HDMM optical sticker — CT detection and review").size(20),
            text("1. Import the original CT ZIP/folder above. 2. Find unverified candidate components. 3. Open the CT review image AND examine original slices. 4. Select the physically verified sticker and document evidence. 5. Approve/Set its CT coordinates. The glass BB is NOT the optical sticker.")
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            row![
                if context.cbct_geometry.is_some()
                    && !context.cbct_importing && !context.hdmm_ct_searching
                    && !context.hdmm_ct_approving
                {
                    button("Find HDMM candidates from CT")
                        .on_press(Message::FindHdmmCtCandidates)
                } else { button("Find HDMM candidates from CT") },
                if context.hdmm_ct_proposal.as_ref()
                    .and_then(|p|p.preview_path.as_ref()).is_some()
                {
                    button("Open CT review image").on_press(Message::OpenHdmmCtPreview)
                } else { button("Open CT review image") },
                if context.hdmm_ct_proposal.is_some() {
                    button("Copy CT review paths").on_press(Message::CopyHdmmCtReportPath)
                } else { button("Copy CT review paths") },
            ].spacing(8),
            text(if context.hdmm_ct_status.is_empty() {
                if context.cbct_geometry.is_some() {
                    "HDMM optical sticker NOT SEARCHED. The CBCT magnet/board/BB detector does not run this step."
                } else {
                    "No current CT geometry. Import a CBCT to enable the sticker search."
                }
            } else {
                context.hdmm_ct_status.as_str()
            }).wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            hdmm_candidate_rows,
            row![
                text("Operator-selected CT candidate:"),
                pick_list(
                    hdmm_choices,
                    context.hdmm_ct_candidate_choice.clone(),
                    Message::SelectHdmmCtCandidate,
                ),
            ].spacing(8),
            text("Approval is an explicit claim that you independently verified the physical sticker in the ORIGINAL CT, not just the suggested image crosshair. A candidate near the scan/ROI boundary is prohibited."),
            text_input("Document CT evidence for optical sticker identity (20+ characters)",
                &context.hdmm_ct_review_note)
                .on_input(Message::UpdateHdmmReviewNote)
                .width(Length::Fill),
            if hdmm_can_approve {
                button("Approve operator-reviewed CT candidate")
                    .on_press(Message::ApproveHdmmCtCandidate)
            } else { button("Approve operator-reviewed CT candidate") },
            text("An approved CT component centroid is an estimate, NOT the calibrated optical reflector center. Automatic selection/approval is disabled."),
            row![
                if context.cbct_geometry.is_some() {
                    button("Load existing reviewed sticker JSON")
                        .on_press(Message::ImportReviewedHdmmSticker)
                } else { button("Load existing reviewed sticker JSON") },
                text("Use this only for a separately reviewed same-CT reference or strict rigid transfer."),
            ].spacing(8),
            text(if context.hdmm_sticker_source_status.is_empty() {
                "No reviewed HDMM point staged. Manual CT LPS coordinates below are an explicit fallback requiring independent physical verification."
            } else {
                context.hdmm_sticker_source_status.as_str()
            }).wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            row![
                text_input("HDMM point CT LPS X,Y,Z (mm)",
                    &context.hdmm_marker_coordinate_input)
                    .on_input(Message::UpdateHdmmMarkerCoordinates),
                if context.cbct_geometry.is_some()
                    && !context.hdmm_marker_coordinate_input.trim().is_empty() {
                    button("Set HDMM point").on_press(Message::ApplyHdmmMarkerCoordinates)
                } else { button("Set HDMM point") },
                button("Clear HDMM point").on_press(Message::ClearHdmmMarkerCoordinates),
            ].spacing(8),
            text(if rigid.hdmm_point_ready {
                "HDMM CT point SET for Hall rigid projection; the numerical graph is NOT measured optical HDMM."
            } else {
                "HDMM point NOT SET: large Hall displacement remains disabled until approval/Set and rigid zero."
            }),
        ].spacing(9))
        .padding(12)
        .width(Length::Fill)
        .style(iced::widget::container::bordered_box);

        // Magnetic calibration stays separate from CT geometry and approval.
        let tracking_panel = container(column![
            text("Magnetic calibration and tracking").size(20),
            text("Experiment workflow: fixed boards, no magnets, then stationary magnets."),
            if context.gk_calibration.capturing.is_none() {
                button("Capture background").on_press(Message::BeginGkBackground)
            } else { button("Capture background") },
            text(if context.gk_calibration.background.is_some() {
                "No-magnet background ready (48 sensors); reusable only for unchanged hardware."
            } else {
                "No background captured. Optional; fitted offsets are less reliable."
            }),
            row![
                if context.gk_calibration.background.is_some() {
                    button("Save background only").on_press(Message::ExportGkBackground)
                } else { button("Save background only") },
                button("Load background").on_press(Message::ImportGkBackground),
            ].spacing(8),
            if context.gk_calibration.pending_background.is_some()
                && context.gk_calibration.capturing.is_none() {
                button("Confirm same setup and use background")
                    .on_press(Message::ConfirmImportedGkBackground)
            } else { button("Confirm same setup and use background") },
            text("Background needs NO CT or stationary reference. Export before changing the setup. Import requires confirmation; never reuse after board/magnet mounting changes."),
            if context.gk_calibration.capturing.is_none() {
                button("Capture stationary fields").on_press(Message::BeginGkReference)
            } else { button("Capture stationary fields") },
            text(if context.gk_calibration.reference.is_some() {
                "Stationary reference captured (48 sensors)."
            } else {
                "Stationary reference not captured."
            }),
            if context.gk_calibration.reference.is_some() {
                button("Calibrate tracking").on_press(Message::CalibrateGkTracking)
            } else { button("Calibrate tracking") },
            text(if context.gk_calibration.status.is_empty() {
                "Calibration not started.".to_string()
            } else { context.gk_calibration.status.clone() }),
            button("Copy calibration report").on_press(Message::CopyGkCalibrationStatus),
            text("Calibration requires matching CT and Hall measurements. Passing a stationary fit does not establish motion accuracy."),
            if context.gk_calibration.calibrated_candidate.is_some() {
                button("Enable experimental tracking").on_press(Message::EnableExperimentalGkTracking)
            } else { button("Enable experimental tracking") },
            text(if context.gk_calibration.calibrated_candidate.is_some() {
                "Experimental fit available after stationary calibration. Verify against HDMM."
            } else { "Experimental tracking disabled until calibration succeeds." }),
            if context.gk_calibration.reference.is_some() {
                button("Save calibration data").on_press(Message::ExportGkCalibration)
            } else { button("Save calibration data") },
            text("Keep DICOM and raw Hall logs for offline analysis. Save calibration data before leaving the GK setup."),
            button("Load calibration profile or export").on_press(Message::LoadRigidProfile),
            text(profile_status),
            row![
                if rigid.result.is_some() {
                    button(if rigid.hdmm_point_ready { "Set rigid/HDMM zero" } else { "Set rigid zero" }).on_press(Message::ResetRigidZero)
                } else { button("Set rigid/HDMM zero") },
                text(if rigid.zero_ready { "Reference set" } else { "Reference not set" }),
            ].spacing(8),
            text(position_line.clone()),
            text(rotation_line.clone()),
            text(if rigid.hdmm_point_ready && !context.marker_free_stage {
                "Set zero at the same stationary pose as the vendor optical HDMM zero."
            } else {
                "Set the rigid zero after an accepted stationary pose."
            }),
            text(format!("Tracking status: {}", rigid.status)),
            text(fit_quality.clone()),
        ].spacing(9))
        .padding(12)
        .width(Length::Fill)
        .style(iced::widget::container::bordered_box);

        // Put LIVE tracking and raw sensor traces together ABOVE long CT
        // detection/calibration details. A positioning operator should never
        // need to scroll through the DICOM setup just to see a range warning.
        let mut magnet_controls = column![text("GK magnet dimensions (mm)")].spacing(6);
        for (i, label) in MAGNET_LOCATIONS.into_iter().enumerate() {
            let mut controls = row![
                text(label).width(140),
                pick_list([MagnetSizeChoice::Small, MagnetSizeChoice::Large, MagnetSizeChoice::Custom],
                          Some(context.magnet_setup.choices[i]), move |choice| Message::SelectMagnetSize(i, choice)),
                text(format!("Applied: Ø{} × {}", context.magnet_setup.applied[i].diameter_mm,
                             context.magnet_setup.applied[i].thickness_mm)),
            ].spacing(8);
            if context.magnet_setup.choices[i] == MagnetSizeChoice::Custom {
                controls = controls
                    .push(text_input("Diameter (mm)", &context.magnet_setup.diameter[i])
                          .on_input(move |value| Message::EditMagnetDiameter(i, value)).width(120))
                    .push(text_input("Thickness (mm)", &context.magnet_setup.thickness[i])
                          .on_input(move |value| Message::EditMagnetThickness(i, value)).width(120));
            }
            magnet_controls = magnet_controls.push(controls);
        }
        if context.offline_replay.is_none() {
            magnet_controls = magnet_controls.push(button("Apply magnet dimensions").on_press(Message::ApplyMagnetDimensions));
        }
        if context.magnet_setup.recalibration_required {
            magnet_controls = magnet_controls.push(text(context.gk_calibration.status.as_str())
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph));
        } else if context.offline_replay.is_none() {
            match context.magnet_setup.requested() {
                Err(error) => magnet_controls = magnet_controls.push(text(error)),
                Ok(sizes) if sizes != context.magnet_setup.applied => {
                    magnet_controls = magnet_controls.push(text("Apply the selected dimensions before calibration."));
                }
                Ok(_) => {}
            }
        }
        let live_range_message = live_hall_range_status(context);
        let live_trace_limits = live_hall_trace_guides(context);
        let live_range_color = if live_range_message.contains("BACK OFF MAGNET") {
            iced::Color::from_rgb8(190, 25, 25)
        } else if live_range_message.contains("CAUTION") {
            iced::Color::from_rgb8(180, 110, 0)
        } else {
            iced::Color::from_rgb8(70, 90, 110)
        };
        let input_qc_banner = rigid.input_unreliable.as_deref()
            .map(raw_input_fault_status)
            .unwrap_or_else(|| "Input QC: no raw-step fault latched.".into());
        let input_qc_color = if rigid.input_unreliable.is_some() {
            iced::Color::from_rgb8(190, 25, 25)
        } else {
            iced::Color::from_rgb8(70, 90, 110)
        };
        let mut rigid_content = column![
            text(live_range_message)
                .size(18)
                .color(live_range_color)
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            text(position_line.clone()).size(18),
            text(rotation_line.clone()).size(17),
            text(fit_quality.clone()),
            dynamic_panel,
        ].spacing(12);
        // In the live 6-DOF view, the HDMM-point prediction is the primary
        // motion monitor beside the raw Hall traces. Translation/rotation
        // plots remain available underneath it for additional diagnostics.
        // This is NOT a live measurement from the vendor HDMM hardware.
        let hdmm_display = hdmm_live_readout::hdmm_live_readout(
            rigid.hdmm_point_ready,
            rigid.zero_ready,
            rigid.hdmm_current_mm,
            rigid.input_unreliable.is_some(),
            context.stream_status == "receiving",
            context.offline_replay.is_some(),
            &rigid.status,
        );
        let hdmm_value_color = if hdmm_display.invalid {
            iced::Color::from_rgb8(190, 25, 25)
        } else if hdmm_display.held {
            iced::Color::from_rgb8(105, 110, 120)
        } else {
            iced::Color::from_rgb8(20, 75, 110)
        };
        let hdmm_review_hint = if rigid.hdmm_point_ready {
            "Reviewed HDMM CT point selected. Numeric prediction is Hall-derived; optical HDMM stays external."
        } else if context.hdmm_sticker_source_status.starts_with(
            "REVIEW REQUIRED BEFORE ACTIVATING:"
        ) {
            "Reviewed sticker JSON staged. Confirm its CT identity, then use Set HDMM point in the CT sticker review panel."
        } else if context.hdmm_sticker_source_status.starts_with(
            "HDMM sticker geometry NOT accepted:"
        ) {
            "Sticker JSON rejected; see the CT sticker review panel for details."
        } else if !context.hdmm_marker_coordinate_input.trim().is_empty() {
            "Manual CT coordinates are unverified until explicitly Set in the CT sticker review panel."
        } else {
            "HDMM sticker not configured. Use the CT sticker review panel below (the CBCT import does not run sticker detection)."
        };
        let hdmm_plots = column![
            text(if rigid.input_unreliable.is_some() {
                "HDMM PREDICTION INVALID NOW — plot contains FROZEN earlier accepted estimates (NOT live HDMM)"
            } else {
                "Hall-predicted HDMM marker displacement (NOT measured HDMM)"
            }),
            // Keep a large Hall-derived numeric displacement immediately
            // above its graph for side-by-side comparison with the external
            // optical HDMM display. HOLD/INVALID must never look live.
            text(hdmm_display.value).size(34).color(hdmm_value_color),
            text(hdmm_display.caption)
                .size(13)
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            text(hdmm_review_hint)
                .size(12)
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            hdmm_prediction_plot(rigid.hdmm_history),
        ].spacing(9).width(Length::Fill);
        let mut rigid_plots = column![].spacing(9).width(Length::Fill);
        if rigid.hdmm_point_ready && !context.marker_free_stage {
            rigid_plots = rigid_plots.push(hdmm_plots);
        }
        let rigid_plots = rigid_plots.push(column![
            text(if rigid.input_unreliable.is_some() {
                "FROZEN PRE-FAULT RIGID MOTION — NOT CURRENT TRACKING"
            } else {
                "Additional rigid-motion diagnostics (experimental)"
            }),
            text("Joint rigid-body XYZ displacement"),
            rigid_xyz_plot(rigid.xyz_history),
            text("Rigid-body rotation"),
            rotation_plot(u16::MAX, rigid.rotation_history),
            // Keep the validity result WITH its rigid-motion charts:
            // on a tall lab monitor a banner above all plots is too far
            // from the rotation/HDMM monitor to be noticed while tracking.
            container(
                column![
                    if rigid.input_unreliable.is_some() {
                        Element::from(row![
                            text("TRACKING INVALID — RAW-STEP FAULT").size(19).color(input_qc_color),
                            tracking_fault_reset_button(),
                        ].spacing(8).wrap())
                    } else {
                        Element::from(text("Rigid-body input validity").size(14).color(input_qc_color))
                    },
                    text(input_qc_banner)
                        .size(if rigid.input_unreliable.is_some() { 16 } else { 12 })
                        .color(input_qc_color)
                        .width(Length::Fill)
                        .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
                ]
                .spacing(6)
            )
            .padding(10)
            .width(Length::Fill)
            .style(iced::widget::container::bordered_box),
        ].spacing(9).width(Length::Fill));

        if context.dashboard_tab == DashboardTab::LiveTracking {
            // Put guide instructions ABOVE both chart sections, never in a
            // narrow side column. The key Hall traces and HDMM prediction
            // share the window in a 3:2 row, with XYZ/rotation secondary.
            rigid_content = rigid_content
                .push(
                    text(live_hall_trace_limit_caption(context))
                        .size(12)
                        .width(Length::Fill)
                        .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
                );

            let mut live_traces = column![
                text("LIVE RAW HALL TRACES — keep visible while moving magnets")
                    .size(17),
                text("Selected Bx/By/Bz history; range warning checks latest X/Y/Z on EVERY sensor, including those not plotted."),
            ].spacing(8).width(Length::Fill);
            // Always reserve the three board trace panels, even without
            // connected hardware. Real data replaces each placeholder as
            // BoardPresence/SensorTraceState reports a board.
            let observed_boards = context.sensor_traces.board_summaries();
            for board_id in 0u16..3 {
                if let Some(sensor_board) =
                    observed_boards.iter().find(|board| board.board_id == board_id)
                {
                    let latest = sensor_board.latest_axis_peaks_mt;
                    let peak_labels = ["Bx", "By", "Bz"].into_iter()
                        .enumerate()
                        .map(|(axis, label)| match latest[axis] {
                            Some((sensor, value)) =>
                                format!("{label}: {value:.2} mT (sensor {sensor})"),
                            None => format!("{label}: waiting"),
                        }).collect::<Vec<_>>().join("  |  ");
                    live_traces = live_traces
                        .push(row![
                            text(format!("Board {board_id} — raw sensor")),
                            pick_list(
                                sensor_board.available_sensors.clone(),
                                sensor_board.selected_sensor_index,
                                move |sensor_index| Message::SelectSensorTrace {
                                    board_id, sensor_index
                                },
                            ),
                        ].spacing(8))
                        .push(text(format!("LATEST all-sensor peaks: {peak_labels}")))
                        .push(text(if sensor_board.invalid_samples > 0 {
                            format!("MISSING/INVALID DATA: {} fields", sensor_board.invalid_samples)
                        } else {
                            "Digital readout may already be wrapped even with no active warning.".to_string()
                        }))
                        .push(sensor_trace_plot(
                            board_id,
                            sensor_board.selected_sensor_index,
                            sensor_board.selected_trace.clone(),
                            live_trace_limits,
                        ));
                } else {
                    live_traces = live_traces
                        .push(text(format!(
                            "Board {board_id} — NOT CONNECTED (waiting for stream)"
                        )))
                        .push(sensor_trace_plot(
                            board_id,
                            None,
                            Vec::new(),
                            live_trace_limits,
                        ));
                }
            }
            // During the experiment the raw Bx/By/Bz traces AND the
            // Hall-predicted HDMM-point displacement must stay visible
            // together, near the top and immediately below the guide.
            // Allocate more width to the three Hall-board charts. Keep
            // secondary XYZ/rotation plots beneath HDMM in the right column.
            // Board placeholders remain visible when hardware is absent.
            rigid_content = rigid_content.push(
                row![
                    container(live_traces).width(Length::FillPortion(3)),
                    container(rigid_plots).width(Length::FillPortion(2)),
                ]
                .spacing(16)
                .width(Length::Fill)
            );
        } else {
            // The Both tab places the separate Sensor Traces panel below
            // full-width rigid plots rather than duplicating the raw charts.
            rigid_content = rigid_content.push(
                container(rigid_plots).width(Length::Fill)
            );
        }
        // CT import/mapping remains available when needed, but does not
        // obstruct monitoring during an active 6DOF positioning experiment.
        rigid_content = rigid_content.push(dicom_panel);
        if !context.marker_free_stage {
            rigid_content = rigid_content.push(hdmm_panel);
        }
        rigid_content = rigid_content
            .push(cad_mapping_panel)
            .push(tracking_panel);

        let mut live_fit_content = column![
            text("Independent magnet tracking — one fitted magnet per board"),
            text(live_hall_range_status(context))
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            text(rigid.input_unreliable.as_deref().map(raw_input_fault_status)
                .unwrap_or_else(|| "One fit per board from raw Hall fields. Background subtraction is optional.".into()))
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph).color(if rigid.input_unreliable.is_some() {
                iced::Color::from_rgb8(190, 25, 25)
            } else {
                iced::Color::from_rgb8(70, 90, 110)
            }),
        ].spacing(12);

        if summaries.is_empty() {
            live_fit_content = live_fit_content.push(text("No detected boards"));
        } else {
            for summary in summaries {
                let fit_text = match (rigid.input_unreliable.as_ref(), &summary.result) {
                    (Some(_), _) => "INVALID CURRENT INPUT — independent fitting suspended.".into(),
                    (None, Some(result)) => format!(
                        "Position: x={:.2} mm, y={:.2} mm, z={:.2} mm    Residual RMS: {:.4} mT    Sensors: {}    Fit scale: {:.3e}",
                        result.position.0,
                        result.position.1,
                        result.position.2,
                        result.residual_rms,
                        result.n_sensors,
                        result.moment_norm,
                    ),
                    (None, None) => format!(
                        "Waiting for completed frame; seen {}/{} sensors",
                        summary.seen_sensors,
                        summary.expected_sensors,
                    ),
                };

                let board_id = summary.board_id;
                let magnet_options = MagnetPreset::ALL.to_vec();

                let mode_text = if summary.use_known_magnet_prior {
                    "Mode: known magnet prior, free orientation"
                } else if summary.is_calibrated {
                    "Mode: calibrated strength prior, free orientation"
                } else {
                    "Mode: free moment"
                };

                let target_text = summary
                    .target_moment_norm
                    .map(|target| format!("Target moment: {:.3e} mT·mm³", target))
                    .unwrap_or_else(|| "Target moment: none".to_string());

                let cadence_text = board_cadence_text(&summary);
                let fit_status_text = board_fit_status_text(&summary);

                let mut board_controls = row![
                    text(format!("Board {}", summary.board_id)),
                    button("Reset displacement zero")
                        .on_press(Message::ResetBoardDisplacement(summary.board_id)),
                    button("Calibrate magnet / set zero")
                        .on_press(Message::CalibrateBoardMagnet(summary.board_id)),
                ].spacing(12);
                // An A1 snapshot can feed all three fitting boards at once.
                // Keep individual capture for custom/other board setups.
                if !is_a1_demo {
                    board_controls = board_controls.push(
                        button("Capture board background")
                            .on_press(Message::CaptureBoardBackground(summary.board_id))
                    );
                }
                let board_card = container(
                    column![
                        board_controls,

                        row![
                            text("Magnet:"),
                            if let Some(size) = summary.gk_dimensions {
                                Element::from(text(format!("Ø{} × {} mm (GK setup)",
                                                           size.diameter_mm, size.thickness_mm)))
                            } else {
                                Element::from(pick_list(
                                    magnet_options, Some(summary.magnet_preset),
                                    move |preset| Message::SelectBoardMagnetPreset { board_id, preset },
                                ))
                            },
                            text(format!(
                                "Effective scale: {:.3}×",
                                summary.magnet_effective_scale,
                            )),
                            text(target_text),
                        ]
                        .spacing(12),

                        text(mode_text),
                        row![
                            text(cadence_text),
                            button("Copy cadence")
                                .on_press(Message::CopyBoardCadence(summary.board_id)),
                        ]
                        .spacing(8),
                        row![
                            text(fit_status_text),
                            button("Copy fit status")
                                .on_press(Message::CopyFitStatus(summary.board_id)),
                        ]
                        .spacing(8),
                        text(if summary.has_background {
                            "Background: captured"
                        } else {
                            "Background: not captured"
                        }),
                        text(fit_text),
                        displacement_plot(
                            summary.board_id,
                            summary.displacement_history,
                        ),
                    ]
                    .spacing(6)
                )
                .padding(10);

                live_fit_content = live_fit_content.push(board_card);
            }
        }

        let selected_content = match context.tracking_mode {
            TrackingMode::Rigid6Dof => container(rigid_content)
                .padding(10).width(Length::Fill),
            TrackingMode::Independent => container(live_fit_content)
                .padding(10).width(Length::Fill),
        };

        let mut mode_header = column![
            row![
                text("Tracking model:"),
                pick_list(
                    TrackingMode::ALL.to_vec(),
                    Some(context.tracking_mode),
                    Message::SelectTrackingMode,
                ),
            ].spacing(10),
        ].spacing(7);

        if is_a1_demo {
            mode_header = mode_header.push(row![
                button("Capture background (all 3 boards)")
                    .on_press(Message::CaptureRigidBackground),
                text(if rigid.a1_background_ready {
                    "A1 background: captured"
                } else {
                    "A1 background: not captured (rigid fit needs it)"
                }),
            ].spacing(8));
        }

        mode_header = mode_header
            .push(checkbox(context.marker_free_stage).label("Marker-free rotational stage")
                  .on_toggle(Message::SetMarkerFreeStage))
            .push(magnet_controls);
        container(mode_header.push(selected_content))
            .padding(10).width(Length::Fill)
    };

    let sensor_trace_widget = {
        let summaries = context.sensor_traces.board_summaries();
        let trace_limits = live_hall_trace_guides(context);

        let mut trace_content = column![
            text("Sensor field traces"),
            text("Select one sensor per board to plot Bx, By, and Bz over time."),
            text(live_hall_range_status(context))
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            text(live_hall_trace_limit_caption(context))
                .size(12)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
            text("The warning scans every sensor. Dotted guides show advisory range; advisory crossings leave tracking enabled."),
        ]
        .spacing(12);

        if let Some(reason) = context.rigid_fit.input_unreliable() {
            trace_content = trace_content.push(text(raw_input_fault_status(reason))
                .color(iced::Color::from_rgb8(190, 25, 25))
                .width(Length::Fill)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph));
        }

        if summaries.is_empty() {
            trace_content = trace_content
                .push(text("NO SENSOR BOARDS DETECTED — waiting for streaming data. Dotted limits are provisional until the actual chip configuration is verified."));
            for board_id in 0u16..3 {
                trace_content = trace_content
                    .push(text(format!("Board {board_id} — NOT CONNECTED")))
                    .push(sensor_trace_plot(
                        board_id,
                        None,
                        Vec::new(),
                        trace_limits,
                    ));
            }
        } else {
            for summary in summaries {
                let board_id = summary.board_id;
                let sensor_options = summary.available_sensors.clone();
                let selected_sensor = summary.selected_sensor_index;

                let selected_text = selected_sensor
                    .map(|sensor| format!("Sensor {}", sensor))
                    .unwrap_or_else(|| "No sensor selected".to_string());

                let board_card = container(
                    column![
                        row![
                            text(format!("Board {}", board_id)),
                            text("Sensor index"),
                            pick_list(
                                sensor_options,
                                selected_sensor,
                                move |sensor_index| Message::SelectSensorTrace {
                                    board_id,
                                    sensor_index,
                                },
                            ),
                            text(selected_text),
                        ]
                        .spacing(12),
                        text(if summary.invalid_samples>0 {
                            format!("RAW DATA WARNING: {} invalid/missing components",summary.invalid_samples)
                        } else { "Received field values are finite; clipping remains possible".into() }),
                        text(match (summary.peak_component_mt,summary.peak_sensor_index) {
                            (Some(peak),Some(sensor)) => {
                                format!("Historical peak across all sensors: {:.3} mT (sensor {}). Use the shared current all-sensor axis-specific status above; historical peak alone cannot establish absence of clipping.",
                                    peak,sensor)
                            }
                            _=>"No Hall fields yet".into(),
                        }),
                        sensor_trace_plot(
                            board_id,
                            selected_sensor,
                            summary.selected_trace,
                            trace_limits,
                        ),
                    ]
                    .spacing(8)
                )
                .padding(10);

                trace_content = trace_content.push(board_card);
                if summary.sudden_jump_count > 0 {
                    trace_content = trace_content.push(text(format!(
                        "Board {board_id}: {} raw step(s) greater than 8 mT this acquisition",
                        summary.sudden_jump_count,
                    )));
                }
            }
        }

        container(trace_content).width(Length::Fill)
    };

    let mlx_status_text = mlx_status_text(context);

    let selected_hall_conf = Some(if context.mlx_hall_conf.is_empty() {
        MLX_HALL_CONF_DEFAULT_LABEL.to_string()
    } else {
        context.mlx_hall_conf.clone()
    });

    let mlx_timing_text = mlx_timing_text(context);

    let mlx_widget = container(
        column![
            row![
                text("MLX90393 sensitivity"),
                text(mlx_status_text),
                text(&context.mlx_diagnostic),
                text(context.mlx_hardware.as_ref().map(|hardware| {
                    let mut lines = vec![format!("Firmware {}", hardware.firmware)];
                    for board in &hardware.boards {
                        lines.push(format!("Board {} · mask 0x{:04X}", board.board_id, board.present_mask));
                        for (index, sensor) in board.sensors.iter().enumerate() {
                            if board.present_mask & (1 << index) != 0 {
                                lines.push(format!("  #{} 0x{:02X} · {:?} · gain {:?} · RES {:?} · HALLCONF {:?} · TC {:?} · registers {:04X?}",
                                    sensor.index, sensor.address, sensor.status, sensor.gain(), sensor.resolution(),
                                    sensor.hall_conf(), sensor.temperature_compensation(), sensor.registers));
                            }
                        }
                    }
                    lines.join("\n")
                }).unwrap_or_default()),
                button("Copy MLX status").on_press(Message::CopyMlxStatus),
            ]
            .spacing(16),

            text("The displayed range is digital readout range, NOT analog saturation or verified 48-chip settings. Stop streaming and logging before changing sensitivity; recalibrate after any change."),
            row![
                button("Select wider symmetric range (gain 0, res 1)")
                    .on_press(Message::SelectWideMlxRangePreset),
                text("Preset only: gain 0 / RES 1 / four-phase. Click Apply manually while stopped."),
            ].spacing(8),
            text("RES 2/3 can provide larger digital counts with TCMP disabled, but TCMP state must be read back and RES 3 is asymmetric; this preset avoids claiming unverified maximum physical range."),

            row![
                column![
                    text("Gain"),
                    text_input("0..7", &context.mlx_gain)
                        .on_input(Message::UpdateMlxGain),
                    text("0 = max range, 7 = highest sensitivity")
                ]
                .spacing(4),

                column![
                    text("Resolution"),
                    text_input("0..3", &context.mlx_resolution)
                        .on_input(Message::UpdateMlxResolution),
                    text("0 = finest/smallest range, 3 = coarser")
                ]
                .spacing(4),
            ]
            .spacing(18),

            column![
                text("Hall configuration"),
                pick_list(
                    vec![
                        MLX_HALL_CONF_DEFAULT_LABEL.to_string(),
                        MLX_HALL_CONF_FAST_LABEL.to_string(),
                    ],
                    selected_hall_conf,
                    Message::UpdateMlxHallConf,
                ),
                text("Hall configuration changes the Hall sampling topology; timing is diagnosed separately from OSR/DIG_FILT.")
            ]
            .spacing(4),

            row![
                text(mlx_timing_text),
                button("Copy timing").on_press(Message::CopyMlxTiming),
            ]
            .spacing(8),

            row![
                button("Read hardware settings").on_press(Message::GetMlxSensitivity),
                button("Read timing").on_press(Message::GetMlxTiming),
                if (context.stream_status.is_empty() || context.stream_status == "idle")
                    && context.file_writer.is_none()
                {
                    button("Apply to detected boards").on_press(Message::SetMlxSensitivity)
                } else {
                    button("Stop streaming/logging before Apply")
                },
            ]
            .spacing(12),
        ]
        .spacing(10)
    )
    .padding(10);

    let tab_selector = row![
        button("Live Tracking").on_press(Message::SelectDashboardTab(DashboardTab::LiveTracking)),
        button("Sensor Traces").on_press(Message::SelectDashboardTab(DashboardTab::SensorTraces)),
        button("Both (stacked details)").on_press(Message::SelectDashboardTab(DashboardTab::Both)),
    ]
    .spacing(8);

    let active_dashboard_widget = match context.dashboard_tab {
        DashboardTab::LiveTracking => live_tracking_widget,
        DashboardTab::SensorTraces => sensor_trace_widget,
        DashboardTab::Both => {
            // Stack entire panels rather than squeezing every chart into
            // two half-width columns. The sensor guide caption stays ABOVE
            // the separate raw trace plots in sensor_trace_widget.
            container(
                column![
                    live_tracking_widget.width(Length::Fill),
                    sensor_trace_widget.width(Length::Fill),
                ]
                .spacing(12)
                .width(Length::Fill)
            )
            .width(Length::Fill)
        }
    };
    
    let mut dashboard_sections = column![
        stream_widget,
        tab_selector,
        active_dashboard_widget,
    ].spacing(12);
    // Keep advanced board/timing settings accessible when the independent
    // tracking mode is selected, without adding a fourth dashboard tab.
    // Sensitivity and range controls must remain accessible with rigid 6DOF.
    // Changing settings is disabled by the handler while streaming/logging.
    if context.dashboard_tab == DashboardTab::LiveTracking {
        dashboard_sections = dashboard_sections.push(mlx_widget);
    }
    let dashboard_content = container(dashboard_sections).width(Length::Fill);

    let dashboard = scrollable(dashboard_content)
        .width(Length::Fill)
        .height(Length::Fill);

    let scale_percent = (ui_scale_factor(context) * 100.0).round() as u16;
    let scale_controls = row![
        text(format!("UI scale: {}%", scale_percent)),
        button("−").on_press(Message::UiScaleDecrease),
        button("+").on_press(Message::UiScaleIncrease),
        button("Reset").on_press(Message::UiScaleReset),
    ]
    .spacing(8);

    let mut content = column![
        scale_controls,
        serial_selector,
    ].spacing(10);
    if context.dashboard_tab == DashboardTab::LiveTracking
        && context.tracking_mode == TrackingMode::Independent
    {
        content = content.push(ping_widget);
    }
    content.push(dashboard).padding(10).into()
}

#[cfg(test)]
mod tracking_mode_ui_tests {
    use super::*;

    #[test]
    fn marker_free_stage_calibrates_mixed_magnets_and_round_trips_export() {
        let mut report = crate::cbct_geometry::tests::synthetic_reviewed_cad_report();
        report["objects"].as_array_mut().unwrap().retain(|o| o["kind"] != "bb");
        report["status"] = serde_json::json!("unreviewed_optional_bb_absent");
        let geometry = cbct_geometry::CbctGeometry::from_detector_json(
            &report.to_string(), "marker-free-stage.json".into(), "qc".into(),
        ).unwrap();
        assert!(geometry.markers.is_empty());
        let mut context = Context::default();
        assert_eq!(context.magnet_setup.applied, MagnetDimensions::GK_DEFAULT);
        let _ = update(&mut context, Message::SetMarkerFreeStage(true));
        let _ = update(&mut context, Message::CbctImportCompleted(Ok(geometry.clone())));
        context.gk_calibration.cad_review_preview = Some(geometry.registration_review_cad_preview().unwrap());
        let _ = update(&mut context, Message::ApproveCadGkRegistration);
        assert!(context.gk_calibration.cad_mapping_approved);

        let _ = update(&mut context, Message::SelectMagnetSize(0, MagnetSizeChoice::Large));
        let _ = update(&mut context, Message::SelectMagnetSize(2, MagnetSizeChoice::Custom));
        let _ = update(&mut context, Message::EditMagnetDiameter(2, "8.5".into()));
        let _ = update(&mut context, Message::EditMagnetThickness(2, "-4.2".into()));
        let _ = update(&mut context, Message::ApplyMagnetDimensions);
        assert_eq!(context.magnet_setup.applied, MagnetDimensions::GK_DEFAULT);
        let _ = update(&mut context, Message::EditMagnetThickness(2, "4.2".into()));
        let _ = update(&mut context, Message::ApplyMagnetDimensions);
        assert!(context.magnet_setup.recalibration_required);
        assert!(context.gk_calibration.cad_mapping_approved);
        assert!(context.cbct_geometry.is_some());
        let sizes = [MagnetDimensions::LARGE, MagnetDimensions::SMALL,
                     MagnetDimensions { diameter_mm: 8.5, thickness_mm: 4.2 }];
        assert_eq!(context.magnet_setup.applied, sizes);
        let _ = update(&mut context, Message::SelectTrackingMode(TrackingMode::Independent));
        assert!(!context.live_fits.fit_enabled());

        let strengths = [1320., -1420., 1300.];
        let mut truth = geometry.experimental_profile_with_dimensions(true, sizes).unwrap();
        for (magnet, strength) in truth.magnets.iter_mut().zip(strengths) {
            magnet.remanence_mt = strength;
        }
        let world = rigid_fit::forward_board_fields_mt(&truth, [0.; 6]);
        let mut raw = world;
        for b in &truth.boards {
            let id = b.raw_board_id as usize;
            for chip in 0..16 {
                raw[id][chip] = std::array::from_fn(|axis| {
                    (0..3).map(|i| b.raw_to_world[i][axis] * world[id][chip][i]).sum()
                });
            }
        }
        context.gk_calibration.background = Some([[[0.; 3]; 16]; 3]);
        context.gk_calibration.reference = Some(raw);
        let _ = update(&mut context, Message::CalibrateGkTracking);
        let (profile, rmse) = context.gk_calibration.calibrated_candidate.as_ref()
            .unwrap_or_else(|| panic!("{}", context.gk_calibration.status));
        assert!(*rmse < 1e-9);
        for (m, s) in profile.magnets.iter().zip(strengths) {
            assert!((m.remanence_mt-s).abs() < 1e-6);
        }
        let _ = update(&mut context, Message::EnableExperimentalGkTracking);
        assert!(context.rigid_fit.enabled());
        assert!(!context.rigid_fit.summary().hdmm_point_ready);

        let path = std::env::temp_dir().join(format!("gk_mixed_export_{}.json", std::process::id()));
        let _ = update(&mut context, Message::GkCalibrationExportPicked(Some(path.clone())));
        let source = std::fs::read_to_string(&path).unwrap();
        let (imported, background, marker_free, gk) = load_tracking_profile(&source).unwrap();
        assert!(gk && marker_free == Some(true) && background.is_some());
        for (magnet, size) in imported.magnets.iter().zip(sizes) {
            assert_eq!(magnet.diameter_mm, size.diameter_mm);
            assert_eq!(magnet.thickness_mm, size.thickness_mm);
        }
        let _ = update(&mut context, Message::RigidProfilePicked(Some(path.clone())));
        std::fs::remove_file(path).unwrap();
        let _ = update(&mut context, Message::ReceivedBoardPresence(BoardPresence {
            board_mask: 0b111, sensor_masks: [0xffff; 3],
        }));
        let mut dispatched = None;
        for cycle in 0..2 {
            for board_id in 0..3 {
                let mut frame = BoardFrame {
                    board_id, frame_id: cycle, sensor_mask: 0xffff,
                    base_time_us: 100_000 + u64::from(cycle) * 30_000 + u64::from(board_id),
                    ..Default::default()
                };
                for (sample, field) in frame.samples.iter_mut().zip(raw[board_id as usize]) {
                    sample.bx_ut = (1000.0 * field[0]) as f32;
                    sample.by_ut = (1000.0 * field[1]) as f32;
                    sample.bz_ut = (1000.0 * field[2]) as f32;
                }
                dispatched = context.rigid_fit.receive_frame(&frame, true).or(dispatched);
            }
        }
        let completion = dispatched.expect("three synchronized marker-free boards").run();
        let _ = update(&mut context, Message::RigidFitCompleted(completion));
        let summary = context.rigid_fit.summary();
        assert!(summary.result.is_some());
        assert!(!summary.xyz_history.is_empty() && !summary.rotation_history.is_empty());
        assert!(summary.hdmm_history.is_empty());

        let mut fault_frame = BoardFrame {
            sensor_mask: 0xffff, base_time_us: 160_000, frame_id: 2, ..Default::default()
        };
        fault_frame.samples[12].bz_ut = 4500.;
        let _ = update(&mut context, Message::ReceivedStreamFrame(fault_frame.clone()));
        fault_frame.frame_id += 1;
        fault_frame.base_time_us += 30_000;
        fault_frame.samples[12].bz_ut = -4500.;
        let _ = update(&mut context, Message::ReceivedStreamFrame(fault_frame));
        assert!(context.rigid_fit.input_unreliable().is_some());
        let _ = update(&mut context, Message::ResetTrackingFault);
        assert!(context.rigid_fit.input_unreliable().is_none());
        assert!(context.marker_free_stage && context.rigid_fit.enabled());
        assert_eq!(context.magnet_setup.applied, sizes);
        assert!(context.gk_calibration.background.is_some());
        assert!(context.cbct_geometry.is_some() && context.gk_calibration.cad_mapping_approved);
        let mut fresh = None;
        for cycle in 0..2 {
            for board_id in 0..3 {
                let mut frame = BoardFrame {
                    board_id, frame_id: 4 + cycle, sensor_mask: 0xffff,
                    base_time_us: 230_000 + u64::from(cycle)*30_000 + u64::from(board_id),
                    ..Default::default()
                };
                for (sample, field) in frame.samples.iter_mut().zip(raw[board_id as usize]) {
                    sample.bx_ut = (1000. * field[0]) as f32;
                    sample.by_ut = (1000. * field[1]) as f32;
                    sample.bz_ut = (1000. * field[2]) as f32;
                }
                fresh = context.rigid_fit.receive_frame(&frame, true).or(fresh);
            }
            if cycle == 0 { assert!(fresh.is_none(), "requires fresh synchronization"); }
        }
        let _ = update(&mut context, Message::RigidFitCompleted(fresh.unwrap().run()));
        let resumed = context.rigid_fit.summary();
        assert!(resumed.result.is_some() && !resumed.hdmm_point_ready);
        assert_eq!(resumed.xyz_history.len(), summary.xyz_history.len() + 1);
        assert!(resumed.xyz_history.last().unwrap().break_before);
        assert!(resumed.rotation_history.last().unwrap().break_before);

        // Both fits are invalidated again when dimensions change.
        let _ = update(&mut context, Message::SelectMagnetSize(0, MagnetSizeChoice::Small));
        let _ = update(&mut context, Message::ApplyMagnetDimensions);
        assert!(!context.rigid_fit.enabled());
        assert!(context.gk_calibration.calibrated_candidate.is_none());
        assert!(context.gk_calibration.reference.is_none());
        assert!(context.gk_calibration.background.is_some());
        assert!(context.gk_calibration.cad_mapping_approved);
    }

    #[test]
    fn mapping_details_are_optional_and_cannot_approve_without_valid_ct() {
        let mut context=Context::default();
        let _=update(&mut context,Message::ToggleCadMappingDetails);
        assert!(!context.gk_calibration.cad_review_details_expanded);
        assert!(!context.gk_calibration.cad_mapping_approved);

        context.gk_calibration.cad_review_preview=Some(
            "CANDIDATE — not an independently measured JST connector".into());
        context.gk_calibration.cad_review_summary=Some(
            "PASS: 3 boards, 48 CT sensor positions".into());
        let _=update(&mut context,Message::ToggleCadMappingDetails);
        assert!(context.gk_calibration.cad_review_details_expanded);
        let _=update(&mut context,Message::ToggleCadMappingDetails);
        assert!(!context.gk_calibration.cad_review_details_expanded);

        // Expanding the report and retaining a plausible-looking summary
        // can NEVER authorize CAD-based magnetic calibration by themselves.
        let _=update(&mut context,Message::ApproveCadGkRegistration);
        assert!(!context.gk_calibration.cad_mapping_approved);
        assert!(context.gk_calibration.calibrated_candidate.is_none());
        let _=update(&mut context,Message::RevokeCadGkRegistration);
        assert!(context.gk_calibration.cad_review_preview.is_none());
        assert!(context.gk_calibration.cad_review_summary.is_none());
        assert!(!context.gk_calibration.cad_review_details_expanded);
    }

    #[test]
    fn background_capture_and_portable_roundtrip_need_no_ct_or_stationary_reference() {
        let mut capture=GkCalibration::default();
        capture.begin(false);
        capture.capturing.as_mut().unwrap().started=
            std::time::Instant::now()-std::time::Duration::from_secs(4);
        for cycle in 0..2 {
            for raw_board in 0..3 {
                let mut frame=BoardFrame::default();
                frame.board_id=raw_board;
                frame.sensor_mask=0xffff;
                frame.frame_id=cycle;
                for (i,value) in frame.samples.iter_mut().enumerate() {
                    value.bx_ut=1000.0*raw_board as f32 + i as f32;
                    value.by_ut=0.0;
                    value.bz_ut=0.0;
                }
                capture.accept_frame(&frame);
            }
        }
        let raw=capture.background.expect("48 vectors must complete after two full board cycles");
        assert!(capture.reference.is_none());
        let json=GkBackgroundFile::from_raw(raw).unwrap().to_bytes().unwrap();
        assert_eq!(GkBackgroundFile::from_bytes(&json).unwrap().raw(),raw);
    }

    #[test]
    fn loaded_background_is_inactive_until_operator_confirms_matching_hardware() {
        let mut context=Context::default();
        let mut raw=[[[0.0;3];16];3];
        raw[0][0]=[0.012,-0.024,0.033];
        context.gk_calibration.pending_background=Some(raw);
        assert!(context.gk_calibration.background.is_none());
        let _=update(&mut context,Message::ConfirmImportedGkBackground);
        assert_eq!(context.gk_calibration.background,Some(raw));
        assert!(context.gk_calibration.pending_background.is_none());
        assert!(context.gk_calibration.reference.is_none());
        assert!(!context.rigid_fit.enabled());
    }

    #[test]
    fn rigid_live_range_warning_catches_all_sensors_and_uses_axis_limits() {
        let mut context = Context::default();
        context.board_presence = BoardPresence {
            board_mask: 0b001, sensor_masks: [0xffff, 0, 0],
        };
        context.sensor_traces.set_presence(context.board_presence.clone());
        let mut frame = BoardFrame::default();
        frame.board_id = 0;
        frame.sensor_mask = 0xffff;
        for (idx, sample) in frame.samples.iter_mut().enumerate() {
            sample.bx_ut = if idx == 15 { 4350.0 } else { 300.0 };
            sample.by_ut = 0.0;
            sample.bz_ut = if idx == 9 { 7300.0 } else { 0.0 };
        }
        let _=update(&mut context,Message::ReceivedStreamFrame(frame));
        let status = live_hall_range_status(&context);
        assert!(status.contains("BACK OFF MAGNET"));
        assert!(status.contains("UNVERIFIED"));
        // 7.3mT Z is a 92% warning; X 4.35mT is 89%.
        assert!(status.contains("sensor9 Bz"));
        assert!(status.contains("7.300 mT"));
        assert!(context.rigid_fit.input_unreliable().is_none());
    }

    fn fixture_mlx_hardware(gain: u8, resolution: u8) -> MlxHardware {
        let wanted = MlxSensitivityConfig { gain, resolution, hall_conf: 0xC };
        let (reg0, reg2) = wanted.volatile_words(0, 0);
        let mut board = MlxBoardConfig { present_mask: 1, ..Default::default() };
        board.sensors[0] = data_transfer::rpc::MlxSensorConfig {
            address: 0x0C,
            registers: [Some(reg0), Some(0), Some(reg2), Some(0)],
            status: MlxRegisterStatus::Verified,
            ..Default::default()
        };
        for (index, sensor) in board.sensors.iter_mut().enumerate() {
            sensor.index = index as u8;
        }
        MlxHardware { firmware: "test".into(), boards: vec![board] }
    }

    #[test]
    fn mixed_and_failed_readbacks_do_not_establish_a_range() {
        let mut report = fixture_mlx_hardware(4, 0);
        let mut other = fixture_mlx_hardware(7, 0).boards[0].sensors[0];
        other.index = 1;
        report.boards[0].present_mask = 3;
        report.boards[0].sensors[1] = other;
        assert!(report.uniform().is_none());
        report.boards[0].sensors[1].status = MlxRegisterStatus::BusError;
        assert!(report.uniform().is_none());
        assert!(report.metadata()["hardware"]["boards"][0]["sensors"][1]["status"] == "BusError");
    }

    #[test]
    fn dotted_trace_limits_follow_verified_settings_not_unapplied_input() {
        let mut context = Context::default();
        // Without a credible firmware status, both trace guides and the
        // all-48-sensor warning use the same conservative reference.
        let old = live_hall_range_model(&context);
        assert_eq!(old.advisory_mt, [4.9152, 4.9152, 7.929856]);
        assert_eq!(live_hall_trace_guides(&context).advisory_mt, old.advisory_mt);
        assert!(live_hall_trace_limit_caption(&context).contains("UNVERIFIED"));

        // Selecting a wider preset does NOT program chips. The plot must
        // not claim increased headroom before the hardware RPC responds.
        let _ = update(&mut context, Message::SelectWideMlxRangePreset);
        assert_eq!(context.mlx_gain, "0");
        assert_eq!(live_hall_trace_guides(&context).advisory_mt, old.advisory_mt);

        // The hardware snapshot verifies the settings used for conversion.
        let _ = update(&mut context, Message::ReceivedMlxHardware(0, false, Ok((fixture_mlx_hardware(0, 1), true))));
        let wide = live_hall_range_model(&context);
        assert!((wide.digital_mt[0] - 49.217536).abs() < 1e-8);
        assert!((wide.digital_mt[2] - 79.29856).abs() < 1e-8);
        assert_eq!(wide.advisory_mt, [25.0, 25.0, 25.0]);
        assert_eq!(live_hall_trace_guides(&context).advisory_mt, wide.advisory_mt);
        assert!(live_hall_trace_limit_caption(&context).contains("Verified"));

        // New text-entry settings cannot silently change active guides.
        let _ = update(&mut context, Message::UpdateMlxGain("7".into()));
        assert_eq!(live_hall_range_model(&context).advisory_mt, wide.advisory_mt);
        let _ = update(&mut context, Message::ReceivedMlxHardware(0, false, Ok((fixture_mlx_hardware(7, 1), true))));
        let changed = live_hall_range_model(&context);
        assert!((changed.advisory_mt[0] - 9.8304).abs() < 1e-8);
        assert!((changed.advisory_mt[1] - 9.8304).abs() < 1e-8);
        assert!((changed.advisory_mt[2] - 15.859712).abs() < 1e-8);
        // Unsupported RES2 is never displayed as a verified symmetric range.
        let _ = update(&mut context, Message::ReceivedMlxHardware(0, false, Ok((fixture_mlx_hardware(7, 2), true))));
        assert_eq!(live_hall_range_model(&context).advisory_mt, old.advisory_mt);
        assert!(live_hall_trace_limit_caption(&context).contains("UNVERIFIED"));
    }

    #[test]
    fn live_dashboard_pairs_hall_traces_with_hdmm_prediction() {
        // Structural regression: the primary monitoring columns must be
        // adjacent below the dotted-guide caption, not separated by
        // scroll-length rigid displacement/rotation charts.
        // Cargo check verifies Iced types; visual layout needs a GUI review.
        let source = include_str!("main.rs");
        let rigid_heading = source.find(
            "Hall-predicted HDMM marker displacement (NOT measured HDMM)"
        ).expect("HDMM prediction explicitly distinguished from measurement");
        let hdmm = source[rigid_heading..].find(
            "hdmm_prediction_plot(rigid.hdmm_history)"
        ).expect("HDMM prediction chart") + rigid_heading;
        let xyz = source[rigid_heading..].find(
            "rigid_xyz_plot(rigid.xyz_history)"
        ).expect("secondary displacement chart") + rigid_heading;
        let rotation = source[rigid_heading..].find(
            "rotation_plot(u16::MAX, rigid.rotation_history)"
        ).expect("secondary rotation chart") + rigid_heading;
        assert!(hdmm < xyz && xyz < rotation);
        let readout = source[rigid_heading..].find(
            "text(hdmm_display.value).size(34)"
        ).expect("prominent numeric Hall sticker prediction") + rigid_heading;
        let source_hint = source[rigid_heading..].find(
            "text(hdmm_display.caption)"
        ).expect("readout provenance and HOLD/INVALID indication") + rigid_heading;
        assert!(rigid_heading < readout && readout < source_hint && source_hint < hdmm);
        let readout_column = &source[rigid_heading..hdmm];
        assert!(!readout_column.contains("button(\"Set HDMM point\")"),
            "numerical HDMM monitor must not duplicate the CT setup action");
        assert!(!readout_column.contains("button(\"Load reviewed sticker"),
            "reviewed sticker import belongs in one CT setup panel");
        // The invalid/current status must live in the RIGHT-HAND
        // rigid-motion column, directly after its rotation chart—not
        // above the full-width plot row where it was hard to see.
        assert!(source.contains("if rigid.hdmm_point_ready && !context.marker_free_stage"));
        let rigid_section_end = source[rigid_heading..].find(
            "if context.dashboard_tab == DashboardTab::LiveTracking"
        ).expect("rigid column end") + rigid_heading;
        let rigid_column = &source[rigid_heading..rigid_section_end];
        let invalid_banner = rigid_column.find(
            "text(input_qc_banner)"
        ).expect("tracking validity status below rigid rotation");
        assert!(invalid_banner + rigid_heading > rotation);
        let top_section = &source[source.find("let mut rigid_content = column![")
            .expect("main tracking header")..rigid_heading];
        assert!(!top_section.contains("text(input_qc_banner)"),
            "tracking validity must not be separated from rigid charts");

        let start = source.find("// Put guide instructions ABOVE both chart sections")
            .expect("rigid monitoring section");
        let end = source[start..].find("// CT import/mapping")
            .expect("end of rigid monitoring section") + start;
        let live = &source[start..end];
        let guide = live.find("text(live_hall_trace_limit_caption(context))")
            .expect("dotted guide explanation");
        let trace_title = live.find("LIVE RAW HALL TRACES")
            .expect("raw sensor trace section");
        let paired = live.find(
            "container(live_traces).width(Length::FillPortion(3)),"
        ).expect("Hall traces in primary left column");
        let predicted = live.find(
            "container(rigid_plots).width(Length::FillPortion(2)),"
        ).expect("HDMM chart in adjacent right column");
        assert!(guide < trace_title && trace_title < paired && paired < predicted);
        assert!(live.contains("for board_id in 0u16..3"));
        assert!(live.contains("NOT CONNECTED (waiting for stream)"));
        assert!(source.contains("NO SENSOR BOARDS DETECTED — waiting for streaming data"));
        let start = source.find("let active_dashboard_widget = match context.dashboard_tab")
            .expect("dashboard tab selection");
        let end = source[start..].find("let mut dashboard_sections")
            .expect("end of dashboard tab selection") + start;
        let both = &source[start..end];
        // Structural invariant: Both stacks Live Tracking above Sensor Traces.
        // Ignore platform line endings and indentation (Windows CRLF vs LF).
        let normalized = both.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            normalized.contains(
                "column![ live_tracking_widget.width(Length::Fill), sensor_trace_widget.width(Length::Fill),"
            ),
            "Both tab must stack Live Tracking above Sensor Traces at full width"
        );
    }

    #[test]
    fn hdmm_ct_setup_has_one_explicit_review_and_activation_location() {
        let source = include_str!("main.rs");
        let panel_start = source.find("let hdmm_panel = container(column![")
            .expect("dedicated HDMM CT workflow panel");
        let panel_end = source[panel_start..].find("// Magnetic calibration stays separate")
            .expect("HDMM CT panel ends before calibration") + panel_start;
        let panel = &source[panel_start..panel_end];
        let find = panel.find("button(\"Find HDMM candidates from CT\")")
            .expect("run bundled anatomy-first CT algorithm");
        let preview = panel.find("button(\"Open CT review image\")")
            .expect("open visual candidate review");
        let approve = panel.find("button(\"Approve operator-reviewed CT candidate\")")
            .expect("explicit operator review");
        let existing = panel.find("button(\"Load existing reviewed sticker JSON\")")
            .expect("load previously reviewed reference");
        let set = panel.find("button(\"Set HDMM point\")")
            .expect("single explicit HDMM target activation");
        assert!(find < preview && preview < approve && approve < existing && existing < set);
        assert_eq!(source.matches("button(\"Set HDMM point\")").count(), 2,
            "one enabled and one disabled form of one CT setup button");
        assert_eq!(source.matches("button(\"Load existing reviewed sticker JSON\")").count(), 2,
            "only one GUI location to load a reviewed sticker");
        assert!(source.contains("Message::HdmmCtCandidatesFound(result) =>"));
        assert!(source.contains("Message::HdmmCtCandidateApproved(result) =>"));
        assert!(source.contains("context.clear_hdmm_ct_review();"));
        assert!(source.contains("Optical HDMM sticker NOT SEARCHED"));
    }

    #[test]
    fn offline_replay_is_read_only_updates_traces_and_blocks_live_acquisition() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};
        let suffix = SystemTime::now().duration_since(UNIX_EPOCH)
            .unwrap().as_nanos();
        let path = std::env::temp_dir().join(
            format!("mlx_offline_readonly_{}_{}.bin", std::process::id(), suffix)
        );
        let mut bytes = b"MLXBF002".to_vec();
        let mut original_frames = Vec::new();
        for (board_id, microsecond) in [(0u16, 1_000_000u64),
            (1, 1_010_000), (2, 1_020_000), (0, 1_050_000)]
        {
            let mut frame = BoardFrame::default();
            frame.board_id = board_id;
            frame.base_time_us = microsecond;
            frame.sensor_mask = 0xffff;
            for sample in frame.samples.iter_mut() {
                sample.bx_ut = 4_800.0;
                sample.by_ut = 500.0;
                sample.bz_ut = 7_300.0;
            }
            if microsecond == 1_050_000 {
                for sample in &mut frame.samples {
                    sample.bx_ut = 100.0;
                    sample.bz_ut = 200.0;
                }
            }
            let packed = postcard::to_stdvec(&frame).unwrap();
            bytes.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&packed);
            original_frames.push(frame);
        }
        fs::write(&path, &bytes).unwrap();
        let rec = OfflineRecording::load(&path).expect("decode actual logger framing");
        let mut context = Context::default();
        let _ = update(&mut context, Message::ReplayLoaded(Ok(rec)));
        assert!(context.offline_replay.is_some());
        assert_eq!(context.board_presence.board_mask, 0b111);
        assert!(!context.rigid_fit.enabled());
        assert!(live_hall_range_status(&context).contains("UNVERIFIED"));

        // While a recorded file is loaded, firmware and logging cannot run.
        let _ = update(&mut context, Message::StartFieldStream);
        assert_eq!(context.stream_status, "idle");
        let _ = update(&mut context, Message::StartLogging);
        assert!(context.file_writer.is_none());
        let _ = update(&mut context, Message::SetMlxSensitivity);
        assert!(context.mlx_status.is_none());

        let _ = update(&mut context, Message::ReplayPlay);
        let _ = update(&mut context, Message::ReplayTick);
        assert_eq!(context.received_stream_frames, 1);
        let boards = context.sensor_traces.board_summaries();
        assert_eq!(boards.len(), 3);
        assert_eq!(boards[0].selected_trace.len(), 1);
        assert!((boards[0].selected_trace[0].bx_mt - 4.8).abs() < 1e-6);
        assert!(live_hall_range_status(&context).contains("BACK OFF MAGNET"));
        assert!(context.rigid_fit.input_unreliable().is_none());
        let settling_frame = original_frames.last().unwrap().clone();
        let _ = ingest_board_frame(&mut context, settling_frame, true);
        assert!(live_hall_range_status(&context).contains("Below advisory warning thresholds"));
        assert!(context.rigid_fit.input_unreliable().is_none());
        assert!(context.rigid_fit.summary().hdmm_current_mm.is_none());

        // A stray firmware message must NOT be blended with recorded fields.
        let before = context.received_stream_frames;
        let _ = update(&mut context,
            Message::ReceivedStreamFrame(original_frames[0].clone()));
        assert_eq!(context.received_stream_frames, before);
        let _ = update(&mut context, Message::ReplayPause);
        let _ = update(&mut context, Message::ReplayRestart);
        assert_eq!(context.received_stream_frames, 0);
        assert!(context.rigid_fit.input_unreliable().is_none());
        assert!(context.sensor_traces.board_summaries()[0].selected_trace.is_empty());
        let _ = update(&mut context, Message::ReplayUnload);
        assert!(context.offline_replay.is_none());
        assert_eq!(context.board_presence.board_mask, 0);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn replay_interface_exposes_transport_and_explicit_source_label() {
        let source = include_str!("main.rs");
        assert!(source.contains("Open MLXBF002 recording"));
        assert!(source.contains("Message::ReplayPlay"));
        assert!(source.contains("Message::ReplayPause"));
        assert!(source.contains("Message::ReplayRestart"));
        assert!(source.contains("Message::ReplayUnload"));
        assert!(source.contains("OFFLINE REPLAY (not hardware)"));
        assert!(source.contains("Historical firmware gain/resolution is UNKNOWN"));
        assert!(source.contains("if !from_replay { context.gk_calibration.accept_frame(&frame); }"));
        assert!(source.contains("ingress.offer(&frame);"));
    }

    #[test]
    fn advisory_crossings_dispatch_both_fit_modes_and_downgrade_on_move_away() {
        for mode in [TrackingMode::Rigid6Dof, TrackingMode::Independent] {
            let mut context = Context::default();
            context.rigid_fit.set_experimental_gk_profile(
                RigidProfile::a1_reference().unwrap(), Some([[[0.0; 3]; 16]; 3]),
            );
            let _ = update(&mut context, Message::ReceivedBoardPresence(BoardPresence {
                board_mask: 0b111, sensor_masks: [0xffff; 3],
            }));
            let mut jobs_while_advisory = 0;
            for (cycle, z_ut) in [5500.0, 7100.0, 7100.0, 5500.0, 100.0].into_iter().enumerate() {
                if cycle == 1 {
                    // The first frame establishes the caution readout without
                    // leaving an unexecuted independent job in flight.
                    let _ = update(&mut context, Message::SelectTrackingMode(mode));
                }
                let mut jobs = 0;
                for board_id in 0u16..3 {
                    let mut frame = BoardFrame {
                        board_id, sensor_mask: 0xffff, frame_id: cycle as _,
                        base_time_us: 1_000_000 + 40_000 * cycle as u64 + u64::from(board_id),
                        ..Default::default()
                    };
                    if board_id == 0 {
                        frame.samples[12].bz_ut = z_ut;
                    }
                    jobs += update(&mut context, Message::ReceivedStreamFrame(frame)).units();
                }
                let status = live_hall_range_status(&context);
                assert!(status.contains("UNVERIFIED"));
                assert!(context.rigid_fit.enabled());
                assert!(context.rigid_fit.input_unreliable().is_none());
                assert_eq!(context.live_fits.fit_enabled(),
                           cycle > 0 && mode == TrackingMode::Independent);
                assert_eq!(status.contains("RANGE ADVISORY"), matches!(cycle, 1 | 2));
                assert_eq!(status.contains("RANGE CAUTION"), matches!(cycle, 0 | 3));
                if matches!(cycle, 1 | 2) {
                    assert!(status.contains("sensor12 Bz"));
                    jobs_while_advisory += jobs;
                }
            }
            assert!(jobs_while_advisory > 0, "{mode:?} must dispatch a fit during an advisory");
            assert!(live_hall_range_status(&context).contains("Below advisory warning thresholds"));
            let trace = &context.sensor_traces.board_summaries()[0].selected_trace;
            assert_eq!(trace.len(), 5);
        }
    }

    #[test]
    fn raw_wrap_latches_both_fit_modes_and_keeps_raw_log_frames() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let mut context = Context::default();
        let _ = update(&mut context, Message::ReceivedBoardPresence(BoardPresence {
            board_mask: 1, sensor_masks: [0xffff, 0, 0],
        }));
        let _ = update(&mut context, Message::SelectTrackingMode(TrackingMode::Independent));
        let suffix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("mlx_wrap_{}_{suffix}.bin", std::process::id()));
        context.file_writer = Some(RawLogger::start(create_new_log(&path).unwrap(), 8, context.log_ingress.clone()).unwrap());

        for (i, z_ut) in [7100.0, -7100.0, 50.0].into_iter().enumerate() {
            let mut frame = BoardFrame {
                sensor_mask: 0xffff, frame_id: i as _,
                base_time_us: 1_000_000 + 40_000 * i as u64, ..Default::default()
            };
            frame.samples[12].bz_ut = z_ut;
            context.log_ingress.offer(&frame);
            let tasks = update(&mut context, Message::ReceivedStreamFrame(frame));
            if i == 0 {
                assert!(tasks.units() > 0);
                assert!(context.rigid_fit.input_unreliable().is_none());
            } else {
                assert_eq!(tasks.units(), 0);
                let reason = context.rigid_fit.input_unreliable().expect("raw step stays latched");
                assert!(reason.contains("sensor 12 Bz sudden 14.20 mT"));
                assert!(raw_input_fault_status(reason).contains("SUSPECTED DIGITAL WRAPAROUND"));
                assert!(context.rigid_fit.summary().hdmm_current_mm.is_none());
            }
        }
        assert!(live_hall_range_status(&context).contains("Below advisory warning thresholds"));
        assert_eq!(context.sensor_traces.board_summaries()[0].selected_trace.len(), 3);
        let _ = update(&mut context, Message::SelectTrackingMode(TrackingMode::Rigid6Dof));
        let _ = update(&mut context, Message::SelectTrackingMode(TrackingMode::Independent));
        assert!(!context.live_fits.fit_enabled());

        let _ = update(&mut context, Message::ResetTrackingFault);
        assert!(context.rigid_fit.input_unreliable().is_none());
        assert!(context.live_fits.fit_enabled());
        assert_eq!(context.file_writer.as_ref().unwrap().snapshot().accepted, 3);

        assert_eq!(context.received_stream_frames, 3);
        assert!(context.sensor_traces.board_summaries()[0].selected_trace.len() == 3);

        let mut recovered = BoardFrame {
            sensor_mask: 0xffff, frame_id: 3, base_time_us: 1_120_000, ..Default::default()
        };
        recovered.samples[12].bz_ut = 9000.0;
        let mut next_fault = recovered.clone();
        next_fault.frame_id += 1;
        next_fault.base_time_us += 40_000;
        next_fault.samples[12].bz_ut = -9000.0;
        context.log_ingress.offer(&recovered);
        let tasks = update(&mut context, Message::ReceivedStreamFrame(recovered));
        assert!(tasks.units() > 0);
        assert!(context.rigid_fit.input_unreliable().is_none());
        context.log_ingress.offer(&next_fault);
        let tasks = update(&mut context, Message::ReceivedStreamFrame(next_fault));
        assert_eq!(tasks.units(), 0);
        assert!(context.rigid_fit.input_unreliable().unwrap().contains("18.00 mT"));
        let events = &context.tracking_fault_events;
        assert_eq!(events.iter().map(|e| e.action).collect::<Vec<_>>(),
                   ["latched", "manually reset", "latched"]);
        assert_eq!(events.iter().map(|e| e.sample_or_frame_us.unwrap()).collect::<Vec<_>>(),
                   [1_040_000, 1_080_000, 1_160_000]);
        assert!(events.iter().all(|e| e.unix_ms > 0));
        assert!(all_diagnostics_text(&context).contains("Tracking fault manually reset"));
        let _ = update(&mut context, Message::StopLogging);
        let mut logger = context.file_writer.take().unwrap();
        logger.join().unwrap();
        let stats = logger.snapshot();
        assert_eq!((stats.written, stats.pending(), stats.queue_drops), (5, 0, 0));
        let recorded = std::fs::read(&path).unwrap();
        let mut remaining = &recorded[8..];
        for (i, expected_z) in [7100.0, -7100.0, 50.0, 9000.0, -9000.0].into_iter().enumerate() {
            let len = u32::from_le_bytes(remaining[..4].try_into().unwrap()) as usize;
            let frame: BoardFrame = postcard::from_bytes(&remaining[4..4 + len]).unwrap();
            assert_eq!(frame.base_time_us, 1_000_000 + 40_000 * i as u64);
            assert_eq!(frame.samples[12].bz_ut, expected_z);
            remaining = &remaining[4 + len..];
        }
        assert!(remaining.is_empty());
        assert_eq!(OfflineRecording::load(&path).unwrap().total_frames(), 5);
        std::fs::remove_file(path).unwrap();

        let _ = update(&mut context, Message::StartFieldStream);
        assert!(context.rigid_fit.input_unreliable().is_none());
        assert!(context.sensor_traces.board_summaries()[0].selected_trace.is_empty());
        assert!(context.live_fits.fit_enabled());
    }

    #[test]
    fn caution_does_not_latch_but_jump_below_wide_range_limit_does() {
        let mut context = Context::default();
        let presence = BoardPresence {
            board_mask: 1, sensor_masks: [0xffff, 0, 0],
        };
        context.board_presence = presence.clone();
        context.sensor_traces.set_presence(presence);
        let mut first = BoardFrame::default();
        first.board_id = 0;
        first.sensor_mask = 0xffff;
        first.base_time_us = 1_000_000;
        for sample in first.samples.iter_mut() {
            sample.bx_ut = 3440.0; // 70% provisional X advisory, CAUTION only
        }
        let _ = update(&mut context, Message::ReceivedStreamFrame(first.clone()));
        assert!(live_hall_range_status(&context).contains("CAUTION"));
        assert!(context.rigid_fit.input_unreliable().is_none());

        // New separate wide-range acquisition: +9mT is BELOW its 20mT
        // 80% advisory threshold, but a fast >8mT jump must still halt.
        context.mlx_status = Some(MlxSensitivityStatus {
            ok: true, gain: 0, resolution: 1, hall_conf: 0xC,
        });
        context.sensor_traces.reset_histories();
        let mut baseline = first.clone();
        for sample in baseline.samples.iter_mut() { sample.bx_ut = 0.0; }
        let _ = update(&mut context, Message::ReceivedStreamFrame(baseline.clone()));
        assert!(context.rigid_fit.input_unreliable().is_none());
        let mut jumped = baseline;
        jumped.base_time_us += 40_000;
        jumped.frame_id = 1;
        jumped.samples[10].bx_ut = 9000.0;
        let _ = update(&mut context, Message::ReceivedStreamFrame(jumped));
        let fault = context.rigid_fit.input_unreliable().expect("jump must latch");
        assert!(fault.contains("sensor 10 Bx"));
        assert!(fault.contains("sudden"));
        assert!(raw_input_fault_status(fault).contains("SUSPECTED DIGITAL WRAPAROUND"));
        assert!(!live_hall_range_status(&context).contains("BACK OFF MAGNET"));
        assert!(context.rigid_fit.summary().result.is_none());
    }

    #[test]
    fn wide_range_preset_requires_explicit_apply_and_does_not_change_tracking_mode() {
        let mut context = Context::default();
        let initial_mode = context.tracking_mode;
        let _=update(&mut context,Message::SelectWideMlxRangePreset);
        assert_eq!(context.mlx_gain,"0");
        assert_eq!(context.mlx_resolution,"1");
        assert_eq!(context.mlx_hall_conf,MLX_HALL_CONF_DEFAULT_LABEL);
        assert_eq!(context.tracking_mode, initial_mode);
        context.stream_status="receiving".into();
        let _=update(&mut context,Message::SetMlxSensitivity);
        assert_eq!(context.stream_status,"receiving");
    }

    #[test]
    fn algorithm_selection_is_independent_of_the_three_plot_tabs() {
        let mut context = Context::default();
        assert_eq!(context.dashboard_tab, DashboardTab::LiveTracking);
        assert_eq!(context.tracking_mode, TrackingMode::Rigid6Dof);
        assert!(!context.live_fits.fit_enabled());

        let _ = update(&mut context, Message::SelectTrackingMode(TrackingMode::Independent));
        assert_eq!(context.tracking_mode, TrackingMode::Independent);
        assert!(context.live_fits.fit_enabled());
        // No background capture is required to activate independent fitting.
        assert!(!context.live_fits.board_summaries().iter().any(|b| b.has_background));

        let _ = update(&mut context, Message::SelectDashboardTab(DashboardTab::SensorTraces));
        assert!(context.live_fits.fit_enabled());
        let _ = update(&mut context, Message::SelectDashboardTab(DashboardTab::Both));
        assert_eq!(context.tracking_mode, TrackingMode::Independent);
        assert!(context.live_fits.fit_enabled());

        let _ = update(&mut context, Message::SelectTrackingMode(TrackingMode::Rigid6Dof));
        assert!(!context.live_fits.fit_enabled());
        assert_eq!(context.dashboard_tab, DashboardTab::Both);
    }
}

fn run_mlx_readback(port: &str) -> Result<(), String> {
    let port = serialport::available_ports().map_err(|e| e.to_string())?.into_iter()
        .find(|info| info.port_name.eq_ignore_ascii_case(port))
        .ok_or_else(|| format!("Serial port {port} is unavailable"))?;
    let runtime = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    runtime.block_on(async {
        let controller = SensorWatcher::new(&SerialPortInfo(port));
        let hardware = read_mlx_hardware(controller.get_client()).await?;
        let mut context = Context::default();
        let _ = update(&mut context, Message::ReceivedMlxHardware(0, false, Ok((hardware.clone(), true))));
        let range = live_hall_range_model(&context);
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({
            "configuration": hardware.metadata(),
            "verified_uniform": context.mlx_status.is_some(),
            "range_provenance": range.provenance,
            "nominal_digital_half_range_mt": context.mlx_status.as_ref()
                .and_then(|status| nominal_symmetric_mlx_half_ranges_mt(status.gain, status.resolution, status.hall_conf)),
            "advisory_half_range_mt": range.advisory_mt,
        })).map_err(|e| e.to_string())?);
        if context.mlx_status.is_none() {
            return Err("Hardware configuration is missing, mixed or unverified".into());
        }
        Ok(())
    })
}

pub fn main() -> iced::Result {
    // Explicit offline research subcommand only (`app stage-replay ...`).
    // Starting the GUI with no arguments is unchanged, and the live app never
    // calls stage_replay or selects its all-thin research profile.
    if std::env::args().nth(1).as_deref() == Some("stage-replay") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(stage_replay::run_cli(&args));
    }
    if std::env::args().nth(1).as_deref() == Some("mask-replay") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        let code = match mask_replay::run_cli(&args) { Ok(()) => 0, Err(e) => { eprintln!("mask-replay: {e}"); 1 } };
        std::process::exit(code);
    }
    if std::env::args().nth(1).as_deref() == Some("log-benchmark") {
        std::process::exit(logger_benchmark::run_cli());
    }
    if std::env::args().nth(1).as_deref() == Some("mlx-readback") {
        let result = std::env::args().nth(2).ok_or_else(|| "usage: app mlx-readback COM_PORT".to_owned())
            .and_then(|port| run_mlx_readback(&port));
        if let Err(error) = result {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    // Hash the running executable once, off the UI thread, for log provenance.
    std::thread::spawn(|| { let _ = sha256::running_executable(); });
    iced::application(Context::default, update, view)
        .subscription(|context: &Context| {
            let mut subscriptions = Vec::new();
            if context.file_writer.is_some() {
                subscriptions.push(iced::time::every(Duration::from_millis(250)).map(|_| Message::RawLogPoll));
            }
            if context.cbct_importing {
                subscriptions.push(
                    iced::time::every(std::time::Duration::from_millis(250))
                        .map(|_| Message::CbctProgressTick)
                );
            }
            if context.offline_replay.as_ref().is_some_and(|replay| replay.running) {
                subscriptions.push(
                    iced::time::every(std::time::Duration::from_millis(50))
                        .map(|_| Message::ReplayTick)
                );
            }
            iced::Subscription::batch(subscriptions)
        })
        .scale_factor(ui_scale_factor)
        .run()
}

#[cfg(test)]
mod logging_safety_tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn fresh_test_path() -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)
            .expect("System clock before Unix epoch").as_nanos();
        std::env::temp_dir().join(format!(
            "mlx_logging_protection_{}_{}.bin", std::process::id(), nanos
        ))
    }

    #[test]
    fn selection_alone_does_not_create_a_file_and_start_is_explicit() {
        let path=fresh_test_path();
        let mut context=Context::default();
        // The Select File dialog only chooses this path; it must not create
        // an open writer or write a header until Start Logging is requested.
        context.log_file_path=Some(path.clone());
        assert!(!path.exists());
        assert!(context.file_writer.is_none());
        assert!(log_status_text(&context).contains("NOT recording"));

        let _=update(&mut context,Message::StartLogging);
        assert!(context.file_writer.is_some());
        assert_eq!(context.logged_bytes,8);
        assert!(!context.log_resume_available);

        // Clicking Start again must not replace or reset an open recording.
        let _=update(&mut context,Message::StartLogging);
        assert_eq!(context.logged_bytes,8);
        context.file_writer=None;
        assert_eq!(fs::read(&path).unwrap(),b"MLXBF002");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn append_only_resume_requires_a_completed_prior_log() {
        let path=fresh_test_path();
        let mut context=Context::default();
        context.log_file_path=Some(path.clone());
        // A selected-but-not-yet-created log cannot be resumed.
        let _=update(&mut context,Message::ResumeLogging);
        assert!(context.file_writer.is_none());
        assert!(!path.exists());

        let mut file=create_new_log(&path).unwrap();
        use std::io::Write;
        // Valid header followed by a complete length-prefixed frame.
        file.write_all(&(4_u32).to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.flush().unwrap();
        drop(file);
        let before=fs::read(&path).unwrap();

        context.log_resume_available=true;
        let _=update(&mut context,Message::ResumeLogging);
        assert!(context.file_writer.is_some());
        assert_eq!(context.logged_bytes,before.len() as u64);
        context.file_writer=None;
        assert_eq!(fs::read(&path).unwrap(),before);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn stop_drains_preserves_existing_bytes_and_resume_appends_in_order() {
        let path = fresh_test_path();
        let mut context = Context::default();
        context.log_file_path = Some(path.clone());
        let frames: Vec<_> = (0..600).map(|i| {
            let mut frame = BoardFrame {
                board_id: (i % 3) as u16, frame_id: i / 3, sensor_mask: 0xffff,
                base_time_us: 15_000 + u64::from(i) * 100, ..Default::default()
            };
            frame.samples[0].bx_ut = i as f32;
            frame.samples[0].by_ut = -0.0;
            frame.samples[0].time_offset_us = i as u16;
            frame
        }).collect();
        let segments = 0..2;
        for (i, command) in segments.zip([Message::StartLogging, Message::ResumeLogging]) {
            let _ = update(&mut context, command);
            assert!(context.file_writer.is_some());
            for frame in &frames[300*i..300*(i+1)] { context.log_ingress.offer(frame); }
            let _ = update(&mut context, Message::StopLogging);
            context.log_ingress.offer(&BoardFrame::default()); // rejected after cut-off
            let start = std::time::Instant::now();
            while context.file_writer.is_some() {
                let _ = update(&mut context, Message::RawLogPoll);
                assert!(start.elapsed() < Duration::from_secs(5), "writer did not close");
                std::thread::yield_now();
            }
            assert!(context.log_resume_available, "{}", context.log_notice);
            let mut expected = raw_logger::MAGIC.to_vec();
            for frame in &frames[..300*(i+1)] {
                // Use the old record format directly as an independent oracle.
                let payload = postcard::to_stdvec(frame).unwrap();
                expected.extend_from_slice(&(payload.len() as u32).to_le_bytes());
                expected.extend_from_slice(&payload);
            }
            assert_eq!(fs::read(&path).unwrap(), expected);
            assert_eq!(OfflineRecording::load(&path).unwrap().total_frames(), 300*(i+1));
        }
        fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn live_frames_are_logged_without_consuming_ui_messages() {
        let path = fresh_test_path();
        let ingress = LogIngress::default();
        let mut logger = RawLogger::start(create_new_log(&path).unwrap(), 8, ingress.clone()).unwrap();
        let (ui, mut pending_ui) = tokio::sync::mpsc::unbounded_channel();
        let frames: Vec<_> = (0..512).map(|frame_id| BoardFrame {
            frame_id,
            sensor_mask: 0xffff,
            base_time_us: u64::from(frame_id) * 29_200,
            ..Default::default()
        }).collect();
        relay_live_frames(futures::stream::iter(frames.iter().cloned()), ingress, ui).await;
        logger.join().unwrap();
        assert_eq!(logger.snapshot().written, 512);
        assert_eq!(OfflineRecording::load(&path).unwrap().total_frames(), 512);
        for frame in frames {
            assert_eq!(pending_ui.try_recv().unwrap(), frame);
        }
        assert!(pending_ui.try_recv().is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn existing_log_is_preserved_byte_for_byte() {
        let path = fresh_test_path();
        let original = b"MLXBF002 original experiment data";
        fs::write(&path, original).expect("Create pre-existing log");
        let err = create_new_log(&path).expect_err("Refuse to overwrite existing log");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), original);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn new_log_has_magic_and_cannot_be_reopened() {
        let path = fresh_test_path();
        let writer = create_new_log(&path).expect("Create new log");
        drop(writer);
        assert_eq!(fs::read(&path).unwrap(), b"MLXBF002");
        let err = create_new_log(&path).expect_err("Refuse repeated file selection");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"MLXBF002");
        fs::remove_file(path).unwrap();
    }
}
