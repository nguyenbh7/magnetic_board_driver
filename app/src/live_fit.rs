use crate::rigid_fit::MagnetDimensions;
use std::collections::{BTreeMap, VecDeque};
use std::fmt;

use data_transfer::rpc::{BoardPresence, SensorField};

const MAX_HISTORY_POINTS: usize = 600;
const UT_PER_MT: f64 = 1000.0;
const MOMENT_NORM_PRIOR_WEIGHT_MT: f64 = 0.25;

#[derive(Debug, Clone, Default)]
pub struct BoardLiveFits {
    gk_magnets: Option<[(MagnetDimensions, f64); 3]>,
    gk_background: Option<[[[f64; 3]; 16]; 3]>,
    boards: BTreeMap<u16, BoardLiveFitState>,
    presence: BoardPresence,
    // Keep complete frames/background snapshots in both UI modes,
    // but never launch expensive independent fitting unless requested.
    fit_enabled: bool,
}

#[derive(Debug, Clone)]
pub struct BoardLiveFitState {
    current_frame: BoardFrameAccumulator,
    result: Option<FitResult>,
    calibrated_moment_norm: Option<f64>,

    latest_raw_samples: Vec<Sample>,
    background: Option<BTreeMap<u8, [f64; 3]>>,

    origin: Option<(f64, f64, f64)>,
    start_time_us: Option<u64>,
    last_fit_time_us: Option<u64>,
    last_completed_frame_mid_time_us: Option<u64>,
    last_completed_frame_id: Option<u32>,
    frame_period_history_us: VecDeque<u64>,
    latest_frame_span_us: Option<u64>,
    displacement_history: VecDeque<DisplacementPoint>,
    break_before_next_pose: bool,

    magnet_preset: MagnetPreset,
    gk_magnet: Option<(MagnetDimensions, f64)>,
    magnet_effective_scale: f64,
    use_known_magnet_prior: bool,
    fit_in_progress: bool,
    fit_generation: u64,
    completed_fit_count: u64,
    last_fit_duration_ms: Option<f64>,
}

impl Default for BoardLiveFitState {
    fn default() -> Self {
        Self {
            current_frame: BoardFrameAccumulator::default(),
            result: None,
            calibrated_moment_norm: None,

            latest_raw_samples: Vec::new(),
            background: None,

            origin: None,
            start_time_us: None,
            last_fit_time_us: None,
            last_completed_frame_mid_time_us: None,
            last_completed_frame_id: None,
            frame_period_history_us: VecDeque::new(),
            latest_frame_span_us: None,
            displacement_history: VecDeque::new(),
            break_before_next_pose: false,

            magnet_preset: MagnetPreset::ThickD54N52,
            gk_magnet: None,
            magnet_effective_scale: 1.0,
            use_known_magnet_prior: true,
            fit_in_progress: false,
            fit_generation: 0,
            completed_fit_count: 0,
            last_fit_duration_ms: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct BoardFrameAccumulator {
    frame_id: Option<u32>,
    fields: BTreeMap<u8, SensorField>,
    frame_start_time_us: Option<u64>,
    frame_end_time_us: Option<u64>,
    incomplete_frames: u64,
}

#[derive(Debug, Clone)]
pub struct FitResult {
    pub position: (f64, f64, f64),
    pub residual_rms: f64,
    pub objective_score: f64,
    pub n_sensors: usize,
    pub moment: (f64, f64, f64),
    pub moment_norm: f64,
}

#[derive(Debug, Clone)]
pub struct FitJob {
    pub board_id: u16,
    pub generation: u64,
    pub frame_mid_time_us: u64,
    samples: Vec<Sample>,
    target_moment_norm: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct FitCompletion {
    pub board_id: u16,
    pub generation: u64,
    pub frame_mid_time_us: u64,
    pub result: Option<FitResult>,
    pub duration_ms: f64,
}

impl FitJob {
    pub fn run(self) -> FitCompletion {
        let started_at = std::time::Instant::now();

        let result = if let Some(target_moment_norm) = self.target_moment_norm {
            fit_dipole_grid_moment_norm_prior(&self.samples, target_moment_norm)
        } else {
            fit_dipole_grid(&self.samples)
        };

        FitCompletion {
            board_id: self.board_id,
            generation: self.generation,
            frame_mid_time_us: self.frame_mid_time_us,
            result,
            duration_ms: started_at.elapsed().as_secs_f64() * 1000.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DisplacementPoint {
    pub time_s: f64,
    pub break_before: bool,
    pub displacement_mm: f64,
}

#[derive(Debug, Clone)]
struct CompletedBoardFrame {
    frame_id: u32,
    fields: Vec<SensorField>,
    frame_start_time_us: u64,
    frame_end_time_us: u64,
}

#[derive(Debug, Clone)]
struct Sample {
    sensor_index: u8,
    position: [f64; 3],
    field: [f64; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MagnetPreset {
    ThinD52N52,
    ThickD54N52,
}

impl MagnetPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::ThinD52N52 => "Thin D52-N52",
            Self::ThickD54N52 => "Thick D54-N52",
        }
    }

    pub fn diameter_mm(self) -> f64 {
        7.94
    }

    pub fn thickness_mm(self) -> f64 {
        match self {
            Self::ThinD52N52 => 3.17,
            Self::ThickD54N52 => 6.35,
        }
    }

    pub fn br_t(self) -> f64 {
        1.48
    }

    pub fn moment_norm_app(self) -> f64 {
        let radius_m = (self.diameter_mm() * 1.0e-3) / 2.0;
        let thickness_m = self.thickness_mm() * 1.0e-3;
        let volume_m3 = std::f64::consts::PI * radius_m * radius_m * thickness_m;
        let mu0 = 4.0 * std::f64::consts::PI * 1.0e-7;

        let moment_si = self.br_t() * volume_m3 / mu0;

        // The app's dipole matrix uses mm^-3 and field units of mT.
        // B_mT = A_mm * moment_app, so moment_app = 1e5 * moment_si.
        1.0e5 * moment_si
    }
}

impl MagnetPreset {
    pub const ALL: [MagnetPreset; 2] = [
        MagnetPreset::ThinD52N52,
        MagnetPreset::ThickD54N52,
    ];
}

impl fmt::Display for MagnetPreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

impl Default for MagnetPreset {
    fn default() -> Self {
        Self::ThickD54N52
    }
}

impl BoardLiveFits {
    /// Anatomical profile order left/right/superior maps to receiver IDs 1/2/0.
    pub fn set_gk_magnets(&mut self, sizes: [MagnetDimensions; 3], strengths_mt: [f64; 3]) {
        self.gk_magnets = Some([2, 0, 1].map(|i| (sizes[i], strengths_mt[i].abs() / 1480.0)));
        for (&id, board) in &mut self.boards {
            board.set_gk_magnet(self.gk_magnets.and_then(|m| m.get(id as usize).copied()));
        }
    }

    pub fn set_gk_background(&mut self, background: Option<[[[f64; 3]; 16]; 3]>) {
        self.gk_background = background;
        for (&id, board) in &mut self.boards {
            let raw = self.gk_background.as_ref().and_then(|fields| fields.get(id as usize));
            board.replace_background(raw.map(background_from_snapshot));
        }
    }

    pub fn clear_gk_magnets(&mut self) {
        self.gk_magnets = None;
        if self.gk_background.is_some() { self.set_gk_background(None); }
        for board in self.boards.values_mut() { board.set_gk_magnet(None); }
    }

    pub fn reset_for_replay(&mut self) {
        for board in self.boards.values_mut() {
            *board = BoardLiveFitState {
                background: board.background.take(),
                gk_magnet: board.gk_magnet,
                magnet_preset: board.magnet_preset,
                magnet_effective_scale: board.magnet_effective_scale,
                calibrated_moment_norm: board.calibrated_moment_norm,
                fit_generation: board.fit_generation.wrapping_add(1),
                ..Default::default()
            };
        }
    }

    pub fn fit_enabled(&self) -> bool { self.fit_enabled }

    pub fn suspend_for_input_fault(&mut self) {
        self.fit_enabled = false;
        for board in self.boards.values_mut() {
            board.discard_pending_frame();
            board.result = None;
            board.break_before_next_pose = true;
        }
    }

    pub fn resume_after_input_fault(&mut self, enabled: bool) {
        self.fit_enabled = enabled;
        for board in self.boards.values_mut() {
            board.discard_pending_frame();
        }
    }

    pub fn set_fit_enabled(&mut self, enabled: bool) {
        if self.fit_enabled == enabled { return; }
        self.fit_enabled = enabled;
        for board in self.boards.values_mut() {
            // Any in-flight completion from the previous fitting state is stale.
            board.fit_generation = board.fit_generation.wrapping_add(1);
            board.fit_in_progress = false;
            board.result = None;
            board.origin = None;
            board.start_time_us = None;
            board.last_fit_time_us = None;
            board.displacement_history.clear();
            board.break_before_next_pose = false;
        }
    }

    /// Use the *same* raw three-board snapshots as the rigid A1 fitter.
    /// Call only after that fitter has successfully captured complete frames;
    /// the individual fits retain their own field/model conventions.
    pub fn apply_background_snapshot(&mut self, raw_mt: &[[[f64; 3]; 16]; 3]) {
        for (id, frame) in raw_mt.iter().enumerate() {
            if let Some(board) = self.boards.get_mut(&(id as u16)) {
                board.set_background(background_from_snapshot(frame));
            }
        }
    }

    pub fn set_presence(&mut self, presence: BoardPresence) {
        self.presence = presence;

        self.boards.retain(|board_id, _| {
            let index = *board_id as usize;
            index < self.presence.sensor_masks.len()
                && self.presence.board_mask & (1u8 << index) != 0
        });

        for board_index in 0..self.presence.sensor_masks.len() {
            if self.presence.board_mask & (1u8 << board_index) != 0 {
                let board = self.boards.entry(board_index as u16).or_insert_with(|| BoardLiveFitState {
                    background: self.gk_background.as_ref().map(|fields| background_from_snapshot(&fields[board_index])),
                    ..Default::default()
                });
                board.set_gk_magnet(self.gk_magnets.and_then(|m| m.get(board_index).copied()));
            }
        }

        for board in self.boards.values_mut() {
            board.reset_frame_timing();
            board.fit_generation = board.fit_generation.wrapping_add(1);
            board.fit_in_progress = false;
        }
    }

    pub fn reset_displacement(&mut self, board_id: u16) {
        if let Some(board) = self.boards.get_mut(&board_id) {
            board.reset_displacement();
        }
    }

    pub fn calibrate_board_magnet(&mut self, board_id: u16) {
        if let Some(board) = self.boards.get_mut(&board_id) {
            board.calibrate_current_magnet();
        }
    }

    pub fn capture_board_background(&mut self, board_id: u16) {
        if let Some(board) = self.boards.get_mut(&board_id) {
            board.capture_background_from_latest_frame();
        }
    }

    pub fn update(&mut self, field: SensorField) -> Option<FitJob> {
        if !self.is_expected_field(&field) {
            return None;
        }

        let board_id = field.board_id;
        let expected_sensor_count = self.expected_sensor_count(board_id).unwrap_or(16);
        let fit_enabled = self.fit_enabled;

        let board = self.boards.entry(board_id).or_default();

        if let Some(frame) = board.current_frame.update(field, expected_sensor_count) {
            return board.update_from_completed_frame(frame, fit_enabled);
        }

        None
    }

    pub fn apply_fit_completion(&mut self, completion: FitCompletion) {
        let Some(board) = self.boards.get_mut(&completion.board_id) else {
            return;
        };

        if completion.generation != board.fit_generation {
            return;
        }

        board.fit_in_progress = false;
        board.completed_fit_count = board.completed_fit_count.saturating_add(1);
        board.last_fit_duration_ms = Some(completion.duration_ms);

        if let Some(result) = completion.result {
            board.last_fit_time_us = Some(completion.frame_mid_time_us);
            board.record_displacement(completion.frame_mid_time_us, &result);
            board.result = Some(result);
        }
    }

    pub fn board_summaries(&self) -> Vec<BoardFitSummary> {
        self.boards
            .iter()
            .map(|(board_id, board)| BoardFitSummary {
                board_id: *board_id,
                seen_sensors: board.current_frame.fields.len(),
                expected_sensors: self.expected_sensor_count(*board_id).unwrap_or(16),
                result: board.result.clone(),
                displacement_history: board.displacement_history.iter().cloned().collect(),
                is_calibrated: board.calibrated_moment_norm.is_some(),
                has_background: board.background.is_some(),
                magnet_preset: board.magnet_preset,
                gk_dimensions: board.gk_magnet.map(|(size, _)| size),
                magnet_effective_scale: board.magnet_effective_scale,
                use_known_magnet_prior: board.use_known_magnet_prior,
                target_moment_norm: if board.use_known_magnet_prior {
                    Some(board.nominal_moment() * board.magnet_effective_scale)
                } else {
                    board.calibrated_moment_norm
                },
                frame_rate_hz: board.frame_rate_hz(),
                frame_period_ms: board.frame_period_ms(),
                frame_span_ms: board.latest_frame_span_us.map(|us| us as f64 / 1000.0),
                current_frame_id: board.current_frame.frame_id,
                incomplete_frames: board.current_frame.incomplete_frames,
                fit_in_progress: board.fit_in_progress,
                completed_fit_count: board.completed_fit_count,
                last_fit_duration_ms: board.last_fit_duration_ms,
            })
            .collect()
    }

    fn is_expected_field(&self, field: &SensorField) -> bool {
        let board_index = field.board_id as usize;

        if board_index >= self.presence.sensor_masks.len() {
            return false;
        }

        if self.presence.board_mask & (1u8 << board_index) == 0 {
            return false;
        }

        let Some(sensor_index) = address_to_sensor_index(field.address) else {
            return false;
        };

        self.presence.sensor_masks[board_index] & (1u16 << sensor_index) != 0
    }

    fn expected_sensor_count(&self, board_id: u16) -> Option<usize> {
        let board_index = board_id as usize;
        let sensor_mask = *self.presence.sensor_masks.get(board_index)?;

        let count = sensor_mask.count_ones() as usize;

        if count == 0 {
            None
        } else {
            Some(count)
        }
    }
    pub fn set_board_magnet_preset(&mut self, board_id: u16, preset: MagnetPreset) {
        if let Some(board) = self.boards.get_mut(&board_id) {
            if board.gk_magnet.is_some() { return; }
            board.magnet_preset = preset;
            board.magnet_effective_scale = 1.0;
            board.calibrated_moment_norm = None;
            board.fit_generation = board.fit_generation.wrapping_add(1);
            board.fit_in_progress = false;
            board.reset_displacement();
        }
    }
}

#[derive(Debug, Clone)]
pub struct BoardFitSummary {
    pub board_id: u16,
    pub seen_sensors: usize,
    pub expected_sensors: usize,
    pub result: Option<FitResult>,
    pub displacement_history: Vec<DisplacementPoint>,
    pub is_calibrated: bool,
    pub has_background: bool,
    pub magnet_preset: MagnetPreset,
    pub gk_dimensions: Option<MagnetDimensions>,
    pub magnet_effective_scale: f64,
    pub use_known_magnet_prior: bool,
    pub target_moment_norm: Option<f64>,
    pub frame_rate_hz: Option<f64>,
    pub frame_period_ms: Option<f64>,
    pub frame_span_ms: Option<f64>,
    pub current_frame_id: Option<u32>,
    pub incomplete_frames: u64,
    pub fit_in_progress: bool,
    pub completed_fit_count: u64,
    pub last_fit_duration_ms: Option<f64>,
}
fn background_from_snapshot(fields: &[[f64; 3]; 16]) -> BTreeMap<u8, [f64; 3]> {
    fields.iter().enumerate().map(|(index, field)| (index as u8, *field)).collect()
}

impl BoardLiveFitState {
    fn discard_pending_frame(&mut self) {
        self.fit_generation = self.fit_generation.wrapping_add(1);
        self.fit_in_progress = false;
        self.current_frame = BoardFrameAccumulator::default();
        self.latest_raw_samples.clear();
    }

    fn set_gk_magnet(&mut self, magnet: Option<(MagnetDimensions, f64)>) {
        if self.gk_magnet == magnet { return; }
        self.gk_magnet = magnet;
        self.magnet_effective_scale = magnet.map_or(1.0, |(_, strength)| strength);
        self.calibrated_moment_norm = None;
        self.fit_generation = self.fit_generation.wrapping_add(1);
        self.fit_in_progress = false;
        self.result = None;
        self.reset_displacement();
    }

    fn nominal_moment(&self) -> f64 {
        self.gk_magnet.map_or_else(|| self.magnet_preset.moment_norm_app(),
                                   |(size, _)| size.moment_norm_app())
    }

    fn update_from_completed_frame(&mut self, frame: CompletedBoardFrame, fit_enabled: bool) -> Option<FitJob> {
        let frame_mid_time_us =
            frame.frame_start_time_us
                + (frame.frame_end_time_us.saturating_sub(frame.frame_start_time_us) / 2);

        self.latest_frame_span_us = Some(
            frame.frame_end_time_us.saturating_sub(frame.frame_start_time_us)
        );

        if let (Some(previous_mid_time_us), Some(previous_frame_id)) = (
            self.last_completed_frame_mid_time_us,
            self.last_completed_frame_id,
        ) {
            let elapsed_us = frame_mid_time_us.saturating_sub(previous_mid_time_us);
            let frame_delta = frame.frame_id.wrapping_sub(previous_frame_id);

            if elapsed_us > 0 && frame_delta > 0 {
                let period_us = elapsed_us / u64::from(frame_delta);
                self.frame_period_history_us.push_back(period_us);
                while self.frame_period_history_us.len() > 31 {
                    self.frame_period_history_us.pop_front();
                }
            }
        }
        self.last_completed_frame_mid_time_us = Some(frame_mid_time_us);
        self.last_completed_frame_id = Some(frame.frame_id);

        let raw_samples: Vec<_> = frame
            .fields
            .iter()
            .filter_map(sensor_field_to_sample)
            .collect();

        if raw_samples.len() < 6 {
            return None;
        }

        self.latest_raw_samples = raw_samples.clone();

        // Diagnostics may be hidden, but this cached complete frame is still
        // needed for background capture and cadence/board availability.
        if !fit_enabled { return None; }

        if self.fit_in_progress {
            return None;
        }

        let samples = if let Some(background) = &self.background {
            subtract_background_samples(&raw_samples, background)
        } else {
            raw_samples
        };

        if samples.len() < 6 {
            return None;
        }

        let target_moment_norm = if self.use_known_magnet_prior {
            Some(self.nominal_moment() * self.magnet_effective_scale)
        } else {
            self.calibrated_moment_norm
        };

        self.fit_in_progress = true;

        Some(FitJob {
            board_id: frame.fields.first().map(|field| field.board_id).unwrap_or(0),
            generation: self.fit_generation,
            frame_mid_time_us,
            samples,
            target_moment_norm,
        })
    }

    fn median_frame_period_us(&self) -> Option<f64> {
        if self.frame_period_history_us.is_empty() {
            return None;
        }

        let mut periods = self
            .frame_period_history_us
            .iter()
            .copied()
            .collect::<Vec<_>>();
        periods.sort_unstable();

        let middle = periods.len() / 2;
        if periods.len() % 2 == 0 {
            Some((periods[middle - 1] as f64 + periods[middle] as f64) / 2.0)
        } else {
            Some(periods[middle] as f64)
        }
    }

    fn frame_period_ms(&self) -> Option<f64> {
        self.median_frame_period_us().map(|us| us / 1000.0)
    }

    fn frame_rate_hz(&self) -> Option<f64> {
        self.median_frame_period_us()
            .filter(|us| *us > 0.0)
            .map(|us| 1_000_000.0 / us)
    }

    fn record_displacement(&mut self, time_us: u64, result: &FitResult) {
        let position = result.position;

        let origin = *self.origin.get_or_insert(position);
        let start_time_us = *self.start_time_us.get_or_insert(time_us);

        let dx = position.0 - origin.0;
        let dy = position.1 - origin.1;
        let dz = position.2 - origin.2;

        let displacement_mm = (dx * dx + dy * dy + dz * dz).sqrt();
        let time_s = time_us.saturating_sub(start_time_us) as f64 / 1_000_000.0;

        self.displacement_history.push_back(DisplacementPoint {
            time_s,
            break_before: std::mem::take(&mut self.break_before_next_pose),
            displacement_mm,
        });

        while self.displacement_history.len() > MAX_HISTORY_POINTS {
            self.displacement_history.pop_front();
        }
    }

    fn reset_frame_timing(&mut self) {
        self.last_completed_frame_mid_time_us = None;
        self.last_completed_frame_id = None;
        self.frame_period_history_us.clear();
        self.latest_frame_span_us = None;
    }

    fn reset_displacement(&mut self) {
        self.displacement_history.clear();
        self.break_before_next_pose = false;

        if let Some(result) = &self.result {
            self.origin = Some(result.position);
            self.start_time_us = self.last_fit_time_us;

            if self.last_fit_time_us.is_some() {
                self.displacement_history.push_back(DisplacementPoint {
                    time_s: 0.0,
                    break_before: false,
                    displacement_mm: 0.0,
                });
            }
        } else {
            self.origin = None;
            self.start_time_us = None;
            self.last_fit_time_us = None;
        }
    }

    fn calibrate_current_magnet(&mut self) {
        let Some(result) = &self.result else {
            return;
        };

        if !result.moment_norm.is_finite() || result.moment_norm <= 1.0e-12 {
            return;
        }

        if self.use_known_magnet_prior {
            let model_moment_norm = self.nominal_moment();

            if model_moment_norm.is_finite() && model_moment_norm > 1.0e-12 {
                self.magnet_effective_scale = result.moment_norm / model_moment_norm;
            }

            self.calibrated_moment_norm = None;
        } else {
            self.calibrated_moment_norm = Some(result.moment_norm);
        }

        self.fit_generation = self.fit_generation.wrapping_add(1);
        self.fit_in_progress = false;
        self.reset_displacement();
    }

    fn capture_background_from_latest_frame(&mut self) {
        if self.latest_raw_samples.is_empty() {
            return;
        }

        let background = self
            .latest_raw_samples
            .iter()
            .map(|sample| (sample.sensor_index, sample.field))
            .collect::<BTreeMap<_, _>>();

        self.set_background(background);
    }

    fn set_background(&mut self, background: BTreeMap<u8, [f64; 3]>) {
        self.replace_background(Some(background));
    }

    fn replace_background(&mut self, background: Option<BTreeMap<u8, [f64; 3]>>) {
        self.background = background;

        // Existing calibration and displacement zero are no longer valid
        // because the field model changed from raw to background-subtracted.
        self.calibrated_moment_norm = None;
        self.result = None;
        self.origin = None;
        self.start_time_us = None;
        self.last_fit_time_us = None;
        self.fit_generation = self.fit_generation.wrapping_add(1);
        self.fit_in_progress = false;
        self.displacement_history.clear();
    }

}

impl BoardFrameAccumulator {
    fn update(
        &mut self,
        field: SensorField,
        expected_sensor_count: usize,
    ) -> Option<CompletedBoardFrame> {
        if self.frame_id != Some(field.frame_id) {
            if self.frame_id.is_some() && !self.fields.is_empty() {
                self.incomplete_frames = self.incomplete_frames.saturating_add(1);
            }

            self.frame_id = Some(field.frame_id);
            self.fields.clear();
            self.frame_start_time_us = Some(field.time);
            self.frame_end_time_us = Some(field.time);
        } else {
            self.frame_start_time_us = Some(
                self.frame_start_time_us
                    .map(|time| time.min(field.time))
                    .unwrap_or(field.time),
            );
            self.frame_end_time_us = Some(
                self.frame_end_time_us
                    .map(|time| time.max(field.time))
                    .unwrap_or(field.time),
            );
        }

        self.fields.insert(field.address, field);

        if self.fields.len() < expected_sensor_count {
            return None;
        }

        let fields = std::mem::take(&mut self.fields)
            .into_values()
            .collect::<Vec<_>>();

        let frame_start_time_us = self.frame_start_time_us.take().unwrap_or(0);
        let frame_end_time_us = self.frame_end_time_us.take().unwrap_or(frame_start_time_us);

        Some(CompletedBoardFrame {
            frame_id: self.frame_id.unwrap_or(0),
            fields,
            frame_start_time_us,
            frame_end_time_us,
        })
    }
}

fn address_to_sensor_index(address: u8) -> Option<u8> {
    let normalized = address & !0b0100_0000;

    if (0x0C..=0x1B).contains(&normalized) {
        Some(normalized - 0x0C)
    } else {
        None
    }
}

fn sensor_field_to_sample(field: &SensorField) -> Option<Sample> {
    let sensor_index = address_to_sensor_index(field.address)?;

    let bx = field.field.x?.value() / UT_PER_MT;
    let by = field.field.y?.value() / UT_PER_MT;
    let bz = field.field.z?.value() / UT_PER_MT;

    Some(Sample {
        sensor_index,
        position: [
            field.position.0 as f64,
            field.position.1 as f64,
            field.position.2 as f64,
        ],
        field: [bx, by, bz],
    })
}

fn subtract_background_samples(
    samples: &[Sample],
    background: &BTreeMap<u8, [f64; 3]>,
) -> Vec<Sample> {
    samples
        .iter()
        .filter_map(|sample| {
            let background_field = background.get(&sample.sensor_index)?;

            Some(Sample {
                sensor_index: sample.sensor_index,
                position: sample.position,
                field: [
                    sample.field[0] - background_field[0],
                    sample.field[1] - background_field[1],
                    sample.field[2] - background_field[2],
                ],
            })
        })
        .collect()
}

fn sparkline(values: &[f64]) -> String {
    const BARS: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

    if values.is_empty() {
        return String::new();
    }

    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);

    if (max - min).abs() < 1.0e-12 {
        return "▁".repeat(values.len().min(80));
    }

    let stride = (values.len() / 80).max(1);

    values
        .iter()
        .step_by(stride)
        .map(|value| {
            let normalized = ((*value - min) / (max - min)).clamp(0.0, 1.0);
            let index = (normalized * (BARS.len() as f64 - 1.0)).round() as usize;
            BARS[index]
        })
        .collect()
}

fn fit_dipole_grid(samples: &[Sample]) -> Option<FitResult> {
    fit_dipole_grid_with(samples, evaluate_position)
}

fn fit_dipole_grid_moment_norm_prior(
    samples: &[Sample],
    target_moment_norm: f64,
) -> Option<FitResult> {
    fit_dipole_grid_with(samples, |samples, magnet_pos| {
        evaluate_position_moment_norm_prior(samples, magnet_pos, target_moment_norm)
    })
}

fn fit_dipole_grid_with(
    samples: &[Sample],
    mut evaluate: impl FnMut(&[Sample], [f64; 3]) -> Option<FitResult>,
) -> Option<FitResult> {
    let (min_x, max_x, min_y, max_y) = sensor_bounds(samples)?;

    let mut best: Option<(FitResult, [f64; 3])> = None;

    let mut center = [
        0.5 * (min_x + max_x),
        0.5 * (min_y + max_y),
        10.0,
    ];

    let passes = [
        // Coarse/global passes.
        (8.0, 2.0, 36.0, false),
        (4.0, 2.0, 28.0, false),
        (2.0, 2.0, 20.0, false),
        (1.0, 2.0, 14.0, false),

        // Fine/local passes to reduce threshold/jump behavior.
        (0.5, 2.0, 14.0, true),
        (0.25, 2.0, 14.0, true),
        (0.10, 2.0, 14.0, true),
    ];

    for (step, z_min, z_max, local_z) in passes {
        let x_min = center[0] - 3.0 * step;
        let x_max = center[0] + 3.0 * step;
        let y_min = center[1] - 3.0 * step;
        let y_max = center[1] + 3.0 * step;

        let mut x = x_min.max(min_x - 10.0);

        while x <= x_max.min(max_x + 10.0) {
            let mut y = y_min.max(min_y - 10.0);

            while y <= y_max.min(max_y + 10.0) {
                let z_start = if local_z {
                    (center[2] - 3.0 * step).max(z_min)
                } else {
                    z_min
                };

                let z_stop = if local_z {
                    (center[2] + 3.0 * step).min(z_max)
                } else {
                    z_max
                };

                let mut z = z_start;

                while z <= z_stop {
                    let candidate_pos = [x, y, z];

                    if let Some(candidate) = evaluate(samples, candidate_pos) {
                        let is_better = best
                            .as_ref()
                            .map(|(best_result, _)| {
                                candidate.objective_score < best_result.objective_score
                            })
                            .unwrap_or(true);

                        if is_better {
                            best = Some((candidate, candidate_pos));
                        }
                    }

                    z += step;
                }

                y += step;
            }

            x += step;
        }

        if let Some((_, best_pos)) = &best {
            center = *best_pos;
        }
    }

    best.map(|(result, _)| result)
}

fn sensor_bounds(samples: &[Sample]) -> Option<(f64, f64, f64, f64)> {
    let first = samples.first()?;

    let mut min_x = first.position[0];
    let mut max_x = first.position[0];
    let mut min_y = first.position[1];
    let mut max_y = first.position[1];

    for sample in samples {
        min_x = min_x.min(sample.position[0]);
        max_x = max_x.max(sample.position[0]);
        min_y = min_y.min(sample.position[1]);
        max_y = max_y.max(sample.position[1]);
    }

    Some((min_x, max_x, min_y, max_y))
}

fn evaluate_position(samples: &[Sample], magnet_pos: [f64; 3]) -> Option<FitResult> {
    let mut ata = [[0.0_f64; 3]; 3];
    let mut atb = [0.0_f64; 3];

    for sample in samples {
        let a = dipole_matrix(sample.position, magnet_pos)?;

        for row in 0..3 {
            let b = sample.field[row];

            for col in 0..3 {
                atb[col] += a[row][col] * b;

                for col2 in 0..3 {
                    ata[col][col2] += a[row][col] * a[row][col2];
                }
            }
        }
    }

    let moment = solve_3x3(ata, atb)?;

    let mut sum_sq = 0.0;
    let mut n_components = 0usize;

    for sample in samples {
        let a = dipole_matrix(sample.position, magnet_pos)?;
        let pred = mat_vec_mul(a, moment);

        for i in 0..3 {
            let r = pred[i] - sample.field[i];
            sum_sq += r * r;
            n_components += 1;
        }
    }

    let residual_rms = (sum_sq / n_components as f64).sqrt();

    let moment_norm = (
        moment[0] * moment[0]
            + moment[1] * moment[1]
            + moment[2] * moment[2]
    ).sqrt();

    Some(FitResult {
        position: (magnet_pos[0], magnet_pos[1], magnet_pos[2]),
        residual_rms,
        objective_score: residual_rms,
        n_sensors: samples.len(),
        moment: (moment[0], moment[1], moment[2]),
        moment_norm,
    })
}

fn evaluate_position_moment_norm_prior(
    samples: &[Sample],
    magnet_pos: [f64; 3],
    target_moment_norm: f64,
) -> Option<FitResult> {
    if !target_moment_norm.is_finite() || target_moment_norm <= 1.0e-12 {
        return None;
    }

    let mut result = evaluate_position(samples, magnet_pos)?;

    if !result.moment_norm.is_finite() || result.moment_norm <= 1.0e-12 {
        return None;
    }

    let log_ratio = (result.moment_norm / target_moment_norm).ln();
    let moment_penalty = MOMENT_NORM_PRIOR_WEIGHT_MT * log_ratio * log_ratio;

    result.objective_score = result.residual_rms + moment_penalty;

    Some(result)
}

fn dipole_matrix(sensor_pos: [f64; 3], magnet_pos: [f64; 3]) -> Option<[[f64; 3]; 3]> {
    let rx = sensor_pos[0] - magnet_pos[0];
    let ry = sensor_pos[1] - magnet_pos[1];
    let rz = sensor_pos[2] - magnet_pos[2];

    let r2 = rx * rx + ry * ry + rz * rz;

    if r2 < 1.0e-9 {
        return None;
    }

    let r = r2.sqrt();
    let r3 = r2 * r;
    let r5 = r3 * r2;

    let rr = [
        [rx * rx, rx * ry, rx * rz],
        [ry * rx, ry * ry, ry * rz],
        [rz * rx, rz * ry, rz * rz],
    ];

    let mut a = [[0.0_f64; 3]; 3];

    for i in 0..3 {
        for j in 0..3 {
            let identity = if i == j { 1.0 } else { 0.0 };
            a[i][j] = 3.0 * rr[i][j] / r5 - identity / r3;
        }
    }

    Some(a)
}

fn mat_vec_mul(a: [[f64; 3]; 3], x: [f64; 3]) -> [f64; 3] {
    [
        a[0][0] * x[0] + a[0][1] * x[1] + a[0][2] * x[2],
        a[1][0] * x[0] + a[1][1] * x[1] + a[1][2] * x[2],
        a[2][0] * x[0] + a[2][1] * x[1] + a[2][2] * x[2],
    ]
}

fn solve_3x3(a: [[f64; 3]; 3], b: [f64; 3]) -> Option<[f64; 3]> {
    let det = determinant_3x3(a);

    if det.abs() < 1.0e-18 {
        return None;
    }

    let mut ax = a;
    ax[0][0] = b[0];
    ax[1][0] = b[1];
    ax[2][0] = b[2];

    let mut ay = a;
    ay[0][1] = b[0];
    ay[1][1] = b[1];
    ay[2][1] = b[2];

    let mut az = a;
    az[0][2] = b[0];
    az[1][2] = b[1];
    az[2][2] = b[2];

    Some([
        determinant_3x3(ax) / det,
        determinant_3x3(ay) / det,
        determinant_3x3(az) / det,
    ])
}

fn determinant_3x3(a: [[f64; 3]; 3]) -> f64 {
    a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1])
        - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
        + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0])
}
#[cfg(test)]
mod ui_background_tests {
    use super::*;

    #[test]
    fn independent_fault_resume_keeps_reference_calibration_and_plot_gap() {
        let mut live = BoardLiveFits::default();
        live.set_presence(BoardPresence { board_mask: 1, sensor_masks: [0xffff, 0, 0] });
        live.set_fit_enabled(true);
        let completion = |generation, time_us, x| FitCompletion {
            board_id: 0, generation, frame_mid_time_us: time_us, duration_ms: 1.,
            result: Some(FitResult {
                position: (x, 0., 0.), residual_rms: 0.01, objective_score: 0.01, n_sensors: 16,
                moment: (0., 0., 1.), moment_norm: 1.,
            }),
        };
        let board = live.boards.get_mut(&0).unwrap();
        let old = board.fit_generation;
        board.calibrated_moment_norm = Some(2.);
        live.apply_fit_completion(completion(old, 1_000_000, 3.));
        live.apply_fit_completion(completion(old, 1_100_000, 4.));
        live.suspend_for_input_fault();
        assert!(!live.fit_enabled());
        assert!(live.board_summaries()[0].result.is_none());
        live.resume_after_input_fault(true);
        live.apply_fit_completion(completion(old, 1_200_000, 50.));
        let board = &live.boards[&0];
        assert!(board.result.is_none());
        assert_eq!(board.calibrated_moment_norm, Some(2.));
        assert!(board.current_frame.fields.is_empty());
        live.apply_fit_completion(completion(board.fit_generation, 2_000_000, 6.));
        let summary = &live.board_summaries()[0];
        assert_eq!(summary.displacement_history.len(), 3);
        let last = summary.displacement_history.last().unwrap();
        assert!(last.break_before);
        assert_eq!((last.time_s, last.displacement_mm), (1., 3.));
    }

    #[test]
    fn gk_dimensions_and_strengths_follow_firmware_receiver_order_after_restart() {
        let mut live = BoardLiveFits::default();
        let custom = MagnetDimensions { diameter_mm: 8.5, thickness_mm: 4.2 };
        live.set_gk_magnets([MagnetDimensions::LARGE, MagnetDimensions::SMALL, custom],
                            [1480., -740., 1480.]);
        live.set_gk_background(Some([[[0.001, 0.002, 0.003]; 16]; 3]));
        live.set_presence(BoardPresence { board_mask: 7, sensor_masks: [0xffff; 3] });
        live.reset_for_replay();
        let expected = [(custom, 1.), (MagnetDimensions::LARGE, 1.), (MagnetDimensions::SMALL, 0.5)];
        for (board, (size, scale)) in live.board_summaries().iter().zip(expected) {
            assert!(board.has_background);
            assert_eq!(board.gk_dimensions, Some(size));
            assert_eq!(board.target_moment_norm, Some(size.moment_norm_app() * scale));
        }
        live.set_gk_background(None);
        assert!(live.board_summaries().iter().all(|board| !board.has_background));
    }

    #[test]
    fn one_a1_snapshot_populates_all_three_board_backgrounds() {
        let mut live = BoardLiveFits::default();
        live.set_presence(BoardPresence {
            board_mask: 0b111,
            sensor_masks: [0xffff; 3],
        });
        assert!(!live.fit_enabled()); // default live-demo mode
        let mut snapshot = [[[0.0; 3]; 16]; 3];
        for board in 0..3 {
            for sensor in 0..16 {
                snapshot[board][sensor] = [
                    board as f64, sensor as f64 / 100.0,
                    (board * 16 + sensor) as f64 / 1000.0
                ];
            }
        }
        live.apply_background_snapshot(&snapshot);
        for board in 0..3 {
            let fitted = &live.boards[&(board as u16)];
            let background = fitted.background.as_ref().expect("shared background available");
            assert_eq!(background.len(), 16);
            for sensor in 0..16 {
                assert_eq!(background[&(sensor as u8)], snapshot[board][sensor]);
            }
        }
        live.set_fit_enabled(true);
        assert!(live.fit_enabled());
        live.set_fit_enabled(false);
        assert!(!live.fit_enabled());
        // Pause doesn't remove the captured background.
        assert!(live.boards[&0].background.is_some());
    }
}
