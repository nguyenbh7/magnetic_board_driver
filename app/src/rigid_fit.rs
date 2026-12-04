//! Joint six-DOF finite-cylinder fit for three synchronized Hall boards.
//! Geometry and magnetic calibration are immutable during live tracking.
//! See docs/LIVE_RIGID_FITTING.md for profile provenance and acquisition conventions.
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::time::Instant;

use data_transfer::rpc::{BoardFrame, BoardPresence};
use serde::Deserialize;
use crate::live_fit::DisplacementPoint;
use crate::stage_presets::MagnetLocationPreset;

const HISTORY_LEN: usize = 600;
const FRAME_BUFFER_LEN: usize = 8;
const MAX_INTERPOLATION_US: u64 = 120_000;
const RAD_TO_DEG: f64 = 180.0 / PI;
const LEGENDRE_NODES: [f64; 4] = [
    -0.8611363115940526, -0.3399810435848563,
     0.3399810435848563,  0.8611363115940526,
];
const LEGENDRE_WEIGHTS: [f64; 4] = [
    0.3478548451374538, 0.6521451548625461,
    0.6521451548625461, 0.3478548451374538,
];

#[derive(Debug, Clone, Deserialize)]
pub struct RigidProfile {
    pub name: String,
    /// A tagged coordinate frame is needed before selecting a measured stage preset.
    /// Older/untagged files remain loadable as custom profiles but are never
    /// silently identified with CT or rotation-stage reference locations.
    #[serde(default)]
    pub coordinate_frame: Option<String>,
    /// Point about which the baseline constellation rotates.
    pub origin_mm: [f64; 3],
    /// Each board names its actual firmware ID; this is not a physical board index.
    pub boards: Vec<RigidBoard>,
    pub magnets: Vec<RigidMagnet>,
    /// Translation (mm) and rotation vector (radians).
    pub initial_pose: [f64; 6],
    pub lower_bounds: [f64; 6],
    pub upper_bounds: [f64; 6],
    pub max_rmse_mt: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RigidBoard {
    pub raw_board_id: u16,
    /// Sensor positions in the common (world/CT) coordinate frame, firmware indices 0..15.
    pub sensors_mm: Vec<[f64; 3]>,
    /// Multiply raw [Bx,By,Bz] by this matrix to obtain field components in world coordinates.
    pub raw_to_world: [[f64; 3]; 3],
    /// Frozen background in world coordinates, subtracted from live measurements.
    pub background_mt: [f64; 3],
    /// Optional per-sensor scalar gains (observations are divided by them).
    #[serde(default)]
    pub sensor_gains: Option<Vec<f64>>,
    /// Optional per-sensor raw-axis background (mT), subtracted before the
    /// axis transform. Used by replay profiles with a measured background.
    #[serde(default)]
    pub background_raw_mt: Option<Vec<[f64; 3]>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, serde::Serialize)]
pub struct MagnetDimensions {
    pub diameter_mm: f64,
    pub thickness_mm: f64,
}

impl MagnetDimensions {
    pub const SMALL: Self = Self { diameter_mm: 7.9375, thickness_mm: 3.175 };
    pub const LARGE: Self = Self { diameter_mm: 7.9375, thickness_mm: 6.35 };
    // Profile order is anatomical, distinct from firmware board order.
    pub const GK_DEFAULT: [Self; 3] = [Self::SMALL, Self::SMALL, Self::LARGE];

    pub fn valid(self) -> bool {
        [self.diameter_mm, self.thickness_mm].iter().all(|v| v.is_finite() && *v > 0.0)
            && self.diameter_mm.powi(2).mul_add(self.thickness_mm, 0.0).is_finite()
    }

    pub fn moment_norm_app(self) -> f64 {
        // Existing dipole prior: 1.48 T nominal remanence and cylindrical volume.
        let radius_m = self.diameter_mm * 0.5e-3;
        let volume_m3 = std::f64::consts::PI * radius_m.powi(2) * self.thickness_mm * 1e-3;
        1e5 * 1.48 * volume_m3 / (4.0 * std::f64::consts::PI * 1e-7)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RigidMagnet {
    /// Baseline center and signed axis in the same coordinate frame as sensors.
    pub center_mm: [f64; 3],
    pub axis: [f64; 3],
    pub diameter_mm: f64,
    pub thickness_mm: f64,
    /// Signed effective remanence; never re-estimated by the pose optimizer.
    pub remanence_mt: f64,
}

impl RigidProfile {
    pub fn from_json(source: &str) -> Result<Self, String> {
        let profile: Self = serde_json::from_str(source).map_err(|e| e.to_string())?;
        profile.validate()?;
        Ok(profile)
    }

    pub fn a1_reference() -> Result<Self, String> {
        Self::from_json(include_str!("../config/a1_rigid_reference.json"))
    }

    fn validate(&self) -> Result<(), String> {
        if self.boards.len() != 3 || self.magnets.len() != 3 {
            return Err("Rigid fitting needs exactly three boards and three magnets".into());
        }
        if self.name.trim().is_empty() || self.max_rmse_mt <= 0.0 || !self.max_rmse_mt.is_finite() {
            return Err("Profile name and positive finite max_rmse_mt are required".into());
        }
        if !self.origin_mm.iter().all(|x| x.is_finite()) {
            return Err("Nonfinite origin".into());
        }
        for i in 0..6 {
            if !self.initial_pose[i].is_finite()
                || !self.lower_bounds[i].is_finite()
                || !self.upper_bounds[i].is_finite()
                || self.lower_bounds[i] >= self.upper_bounds[i]
                || self.initial_pose[i] < self.lower_bounds[i]
                || self.initial_pose[i] > self.upper_bounds[i]
            {
                return Err(format!("Invalid parameter bounds or seed at index {i}"));
            }
        }
        let mut seen = [false; 3];
        for b in &self.boards {
            if b.raw_board_id > 2 || seen[b.raw_board_id as usize] {
                return Err("Board firmware IDs must be a permutation of 0, 1, 2".into());
            }
            seen[b.raw_board_id as usize] = true;
            if b.sensors_mm.len() != 16
                || b.sensors_mm.iter().flatten().any(|x| !x.is_finite())
                || b.raw_to_world.iter().flatten().any(|x| !x.is_finite())
                || b.background_mt.iter().any(|x| !x.is_finite())
            {
                return Err(format!("Invalid sensor geometry/field transform for board {}", b.raw_board_id));
            }
            if let Some(gains) = &b.sensor_gains {
                if gains.len() != 16 || gains.iter().any(|x| !x.is_finite() || *x <= 0.0) {
                    return Err("Sensor gain array must have 16 positive finite values".into());
                }
            }
            // Reject accidental transposes/scale factors in the sensor-axis transform.
            for i in 0..3 {
                for j in 0..3 {
                    let dot = dot(b.raw_to_world[i], b.raw_to_world[j]);
                    if (dot - if i == j { 1.0 } else { 0.0 }).abs() > 0.02 {
                        return Err(format!("Board {} field rotation is not orthonormal", b.raw_board_id));
                    }
                }
            }
        }
        for m in &self.magnets {
            if m.center_mm.iter().chain(m.axis.iter()).any(|x| !x.is_finite())
                || !m.remanence_mt.is_finite()
                || m.diameter_mm <= 0.0 || m.thickness_mm <= 0.0
                || !m.diameter_mm.is_finite() || !m.thickness_mm.is_finite()
                || (dot(m.axis, m.axis) - 1.0).abs() > 0.02
            {
                return Err("Invalid magnet geometry, signed field scale, or non-unit axis".into());
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
struct BoardSnapshot {
    time_us: u64,
    fields_mt: [Option<[f64; 3]>; 16],
}

#[derive(Debug, Clone)]
struct Observation {
    sensor_mm: [f64; 3],
    measured_mt: [f64; 3],
}

#[derive(Debug, Clone)]
pub struct RigidFitResult {
    pub pose: [f64; 6],
    pub rmse_mt: f64,
    pub sensor_count: usize,
}

#[derive(Debug, Clone)]
pub struct RigidFitJob {
    pub generation: u64,
    pub time_us: u64,
    profile: RigidProfile,
    observations: Vec<Observation>,
    seed: [f64; 6],
    cold_start: bool,
}

#[derive(Debug, Clone)]
pub struct RigidFitCompletion {
    pub generation: u64,
    pub time_us: u64,
    pub result: Option<RigidFitResult>,
    pub elapsed_ms: f64,
}

impl RigidFitJob {
    pub fn run(self) -> RigidFitCompletion {
        let start = Instant::now();
        // Warm-start is fast during ordinary tracking, but the weak far-field
        // A1 signal can lead to a falsely accepted pose on an XYZ bound.
        // As the carrier approaches a board, reusing that trapped seed can
        // yield a ~1.6 mT residual even though the calibrated model fits the
        // same measured fields at <0.04 mT. Retry from calibrated seeds only
        // when the warm-start RMSE fails the existing acceptance threshold.
        let mut best = optimize_pose(&self.profile, &self.observations, self.seed);
        let a1 = self.profile.name.starts_with("A1 ");
        if self.cold_start || (a1 && best.as_ref()
            .is_none_or(|r| r.rmse_mt > self.profile.max_rmse_mt))
        {
            let mut seeds = vec![self.profile.initial_pose];
            // A1 Z is an absolute magnet-board gap. The CT/GK profile
            // uses relative displacement; do not introduce A1 gap seeds.
            if a1 {
                for z in [22.0, 32.0, 44.0, 55.0] {
                    let mut pose = self.profile.initial_pose;
                    pose[2] = z;
                    seeds.push(pose);
                }
            }
            for seed in seeds {
                if seed == self.seed { continue; }
                if let Some(result) = optimize_pose(&self.profile, &self.observations, seed) {
                    if best.as_ref().is_none_or(|b| result.rmse_mt < b.rmse_mt) {
                        best = Some(result);
                    }
                }
                // During ordinary A1 tracking, stop once recovery has
                // produced an acceptable fit; extra seeds waste CPU.
                if !self.cold_start && best.as_ref()
                    .is_some_and(|b| b.rmse_mt <= self.profile.max_rmse_mt) {
                    break;
                }
            }
        }
        RigidFitCompletion {
            generation: self.generation,
            time_us: self.time_us,
            result: best,
            elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RigidXyzPoint {
    pub time_s: f64,
    pub break_before: bool,
    pub dx_mm: f64,
    pub dy_mm: f64,
    pub dz_mm: f64,
}

#[derive(Debug, Clone)]
pub struct RigidSummary {
    pub enabled: bool,
    pub location_preset: Option<MagnetLocationPreset>,
    /// True only after background captured on all 3 A1 boards.
    pub a1_background_ready: bool,
    pub zero_ready: bool,
    pub profile_name: Option<String>,
    pub status: String,
    /// Latched current-acquisition unsafe raw-input condition. Earlier
    /// trajectories remain in history for retrospective review only.
    pub input_unreliable: Option<String>,
    pub result: Option<RigidFitResult>,
    pub translation_from_zero: Option<[f64; 3]>,
    pub rotation_from_zero_deg: Option<f64>,
    pub displacement_history: Vec<DisplacementPoint>,
    pub xyz_history: Vec<RigidXyzPoint>,
    pub rotation_history: Vec<DisplacementPoint>,
    pub hdmm_history: Vec<DisplacementPoint>,
    pub hdmm_current_mm: Option<f64>,
    pub hdmm_point_ready: bool,
    pub busy: bool,
    pub completed: u64,
    pub last_duration_ms: Option<f64>,
    pub rejected: u64,
    /// Present only while the opt-in dynamic channel masking path is active.
    pub dynamic: Option<DynamicSummary>,
}

#[derive(Default)]
pub struct RigidLiveFit {
    profile: Option<RigidProfile>,
    location_preset: Option<MagnetLocationPreset>,
    enabled: bool,
    frames: [VecDeque<BoardSnapshot>; 3],
    presence: BoardPresence,
    /// A1 reference background from live sensor frames; the printer's G-code
    /// is responsible for moving the magnets sufficiently far away.
    background_raw: [Option<[[f64;3];16]>;3],
    generation: u64,
    busy: bool,
    last_dispatched_us: Option<u64>,
    first_time_us: Option<u64>,
    last_elapsed_ms: Option<f64>,
    completed: u64,
    rejected: u64,
    result: Option<RigidFitResult>,
    zero_pose: Option<[f64; 6]>,
    break_before_next_pose: bool,
    /// Previous accepted pose is only a seed, not a new registration.
    reacquisition_seed: Option<[f64;6]>,
    /// Manually CT-confirmed HDMM reflective sticker position in LPS mm.
    hdmm_target_world: Option<[f64;3]>,
    /// If set, further rigid optimization and completion acceptance stop
    /// until a NEW acquisition/replay restart resets the raw Hall epoch.
    input_unreliable: Option<String>,
    hdmm_history: VecDeque<DisplacementPoint>,
    displacement: VecDeque<DisplacementPoint>,
    xyz: VecDeque<RigidXyzPoint>,
    rotation: VecDeque<DisplacementPoint>,
    status: String,
    /// Opt-in research path; None keeps the default fault protection.
    dynamic: Option<DynamicMasking>,
}

impl RigidLiveFit {
    /// Begin a fresh Gamma Knife CT session. Previous profiles and fit results
    /// must not remain active when the geometry or magnetic field changes.
    pub fn invalidate_for_gk_calibration(&mut self) {
        self.profile = None;
        self.hdmm_target_world=None;
        self.location_preset = None;
        self.enabled = false;
        self.background_raw = [None; 3];
        self.reset_stream();
        self.status = "GK calibration incomplete; tracking disabled".into();
    }

    pub fn set_profile(&mut self, profile: RigidProfile) {
        // Switching to an actual calibrated profile also selects the matching
        // stage reference, if any; never allow stale location references to
        // override measured board/sensor geometry.
        self.location_preset = MagnetLocationPreset::identify_profile(&profile);
        self.profile = Some(profile);
        self.hdmm_target_world = None;
        self.background_raw = [None;3];
        self.enabled = true;
        self.reset_stream();
    }

    /// Activate an explicitly reviewed experimental GK profile using the
    /// recorded per-sensor no-magnet background in raw Hall axes. No double
    /// subtraction: the assembled CT profile has zero background_mt.
    pub fn set_experimental_gk_profile(
        &mut self, profile: RigidProfile, background_raw: Option<[[[f64;3];16];3]>
    ) {
        self.set_profile(profile);
        self.background_raw = background_raw.map_or([None;3], |raw| raw.map(Some));
        self.status = if self.background_raw.iter().all(Option::is_some) {
            "EXPERIMENTAL GK six-DOF tracking with measured sensor background; validate against HDMM".into()
        } else {
            "EXPERIMENTAL GK six-DOF with fitted board-constant offsets only; per-sensor backgrounds UNMEASURED".into()
        };
    }

    /// The A1 selection loads the bundled complete calibration automatically.
    /// The CT/rotation-stage selections are reference centers only until the
    /// user imports matching calibrated sensor geometry and magnetic nuisance data.
    pub fn select_location_preset(&mut self, preset: MagnetLocationPreset) {
        if preset == MagnetLocationPreset::A1Demo {
            match RigidProfile::a1_reference() {
                Ok(profile) => self.set_profile(profile),
                Err(error) => {
                    self.profile = None;
                    self.location_preset = Some(preset);
                    self.enabled = false;
                    self.reset_stream();
                    self.status = format!("Cannot load bundled A1 V1 setup: {error}");
                }
            }
            return;
        }
        let matching = self.profile.as_ref().is_some_and(|p| preset.matches_profile(p));
        self.location_preset = Some(preset);
        if !matching {
            self.profile = None;
            self.background_raw = [None; 3];
        }
        self.enabled = matching;
        self.reset_stream();
        if !matching {
            self.status = format!(
                "{} reference centers selected. Load a matching complete sensor/board/magnet calibration JSON before fitting.",
                preset.title()
            );
        }
    }

    pub fn set_status(&mut self, status: impl Into<String>) {
        if self.input_unreliable.is_none() {
            self.status = status.into();
        }
    }

    pub fn enabled(&self) -> bool { self.enabled }

    pub fn input_unreliable(&self) -> Option<&str> {
        self.input_unreliable.as_deref()
    }

    /// Fail closed on a temporally adjacent >8 mT raw step. Preserve
    /// pre-fault history, clear live
    /// pose and HDMM values, and invalidate any in-flight fitter job.
    pub fn block_unreliable_input(&mut self, reason: String) {
        if self.input_unreliable.is_some() { return; }
        self.input_unreliable = Some(reason.clone());
        self.generation = self.generation.wrapping_add(1);
        self.frames.iter_mut().for_each(VecDeque::clear);
        self.busy = false;
        self.last_dispatched_us = None;
        self.result = None;
        self.break_before_next_pose = true;
        self.reacquisition_seed = None;
        self.status = format!("INPUT UNRELIABLE — RIGID FIT SUSPENDED: {reason}");
    }

    /// Drop pre-reset synchronization buffers while retaining the original
    /// reference, time origin, and recorded motion.
    pub fn acknowledge_input_fault(&mut self) -> bool {
        if self.input_unreliable.take().is_none() { return false; }
        self.generation = self.generation.wrapping_add(1);
        self.frames.iter_mut().for_each(VecDeque::clear);
        self.last_dispatched_us = None;
        self.busy = false;
        self.status = "Fault acknowledged; waiting for fresh synchronized frames".into();
        true
    }

    /// Explicitly start a fresh recorded/live epoch. Switching calibration
    /// profiles, dashboard tabs or fit mode must NOT silently clear a latch.
    pub fn reset_input_guard_for_new_acquisition(&mut self) {
        self.input_unreliable = None;
        self.reset_stream();
    }

    pub fn set_presence(&mut self, presence: BoardPresence) {
        self.presence = presence;
        self.reset_stream();
    }

    pub fn reset_stream(&mut self) {
        self.status = if let Some(reason) = &self.input_unreliable {
            format!("INPUT UNRELIABLE — RIGID FIT SUSPENDED: {reason}. Review field range and reference before acknowledging the fault.")
        } else if !self.enabled {
            "Rigid fitting disabled".into()
        } else if self.profile.as_ref().is_some_and(|p| p.name.starts_with("A1 "))
            && self.background_raw.iter().any(Option::is_none)
        {
            "Capture A1 background on all 3 boards before fitting".into()
        } else {
            "Waiting for synchronized board frames".into()
        };
        self.generation = self.generation.wrapping_add(1);
        self.frames.iter_mut().for_each(VecDeque::clear);
        self.busy = false;
        self.last_dispatched_us = None;
        self.first_time_us = None;
        self.zero_pose = None;
        self.break_before_next_pose = false;
        self.reacquisition_seed=None;
        self.result = None;
        self.hdmm_history.clear();
        self.displacement.clear();
        self.xyz.clear();
        self.rotation.clear();
        self.completed = 0;
        self.rejected = 0;
        self.last_elapsed_ms = None;
        if let Some(dynamic) = &mut self.dynamic { dynamic.new_baseline("new stream or acquisition"); }
    }

    /// Restart with an unchanged fixed-board CT calibration. Keep only a
    /// previous absolute fit as a warm-start seed; the first accepted fit
    /// establishes the NEW relative zero and history.
    pub fn start_new_acquisition(&mut self) {
        let old=self.result.as_ref().map(|r|r.pose);
        self.input_unreliable = None;
        self.reset_stream();
        if self.enabled {
            self.reacquisition_seed=old;
            self.status=if old.is_some() {
                "New stream: reusing previous absolute fit as optimizer seed; new zero follows first accepted fit (requires unchanged receiver mounting)".into()
            } else {
                "New stream: waiting for first accepted fit to establish zero".into()
            };
        }
    }

    /// Stop acquisition without discarding the completed measurement.
    ///
    /// Keeping the last accepted pose, zero reference, and displacement/XYZ/
    /// rotation histories lets the user inspect plots after Stop Field Stream,
    /// just as they can with the independent fits. Still invalidate in-flight
    /// optimization and drop buffered frames so no stale completion can
    /// modify the frozen graphs after acquisition stops.
    pub fn stop_stream(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.frames.iter_mut().for_each(VecDeque::clear);
        self.busy = false;
        self.status = if let Some(reason) = &self.input_unreliable {
            format!("INPUT UNRELIABLE — RIGID FIT SUSPENDED: {reason}; historical plots frozen")
        } else {
            "Field stream stopped; last rigid fit and plots retained".into()
        };
    }

    /// Capture the existing raw A1 background (one complete frame per board).
    /// Timing and the magnet separation are controlled by the printer G-code.
    pub fn capture_a1_background(&mut self) -> Result<[[[f64; 3]; 16]; 3], String> {
        if !self.profile.as_ref().is_some_and(|p| p.name.starts_with("A1 ")) {
            return Err("Background capture is only offered for the A1 reference; CT uses frozen fitted background".into());
        }
        let mut captures = [[[0.0; 3]; 16]; 3];
        for board_id in 0..3 {
            let frame = self.frames[board_id].back().ok_or("No frame available on every board")?;
            for (i, v) in frame.fields_mt.iter().enumerate() {
                captures[board_id][i] = v.ok_or("Background frame is missing sensors")?;
            }
        }
        // Publish only after every sensor on every board has been checked.
        self.background_raw = captures.map(Some);
        self.reset_stream();
        self.status = "A1 background captured on all 3 boards".into();
        Ok(captures)
    }

    pub fn clear_background_for_new_port(&mut self) {
        self.background_raw = [None;3];
        self.reset_stream();
        self.status = "Board connection changed: verify profile and recapture backgrounds".into();
    }

    pub fn reset_zero(&mut self) {
        if self.input_unreliable.is_some() { return; }
        if let Some(result) = &self.result {
            self.zero_pose = Some(result.pose);
            self.break_before_next_pose = false;
            self.first_time_us = self.last_dispatched_us;
            self.displacement.clear();
            self.xyz.clear();
            self.rotation.clear();
            self.hdmm_history.clear();
            self.status = "Tracking; rigid zero set to current pose".into();
        } else {
            self.status = "Cannot set rigid zero yet: wait for an accepted fit".into();
        }
    }

    /// The user must independently identify the reflective sticker in CT.
    /// A detected glass BB cannot be silently equated with the HDMM marker.
    pub fn set_hdmm_target_lps(&mut self, xyz:[f64;3]) -> Result<(),String> {
        if xyz.iter().any(|v|!v.is_finite() || v.abs()>100_000.0) {
            return Err("HDMM CT LPS coordinates must be finite millimetres".into());
        }
        if !self.profile.as_ref().is_some_and(|p|
            p.coordinate_frame.as_deref()==Some("DICOM_LPS_mm")) {
            return Err("HDMM projection requires enabled CT-based GK profile".into());
        }
        self.hdmm_target_world=Some(xyz);
        self.hdmm_history.clear();
        if self.input_unreliable.is_none() {
            self.status="HDMM CT point selected: projected motion is derived from rigid fit, NOT an actual HDMM measurement".into();
        }
        Ok(())
    }

    pub fn clear_hdmm_target(&mut self) {
        self.hdmm_target_world=None;
        self.hdmm_history.clear();
    }

    pub fn summary(&self) -> RigidSummary {
        let rel = self.result.as_ref().and_then(|r| {
            self.zero_pose.map(|z| {
                let d = [
                    r.pose[0] - z[0],
                    r.pose[1] - z[1],
                    r.pose[2] - z[2],
                ];
                let rz = rodrigues([z[3], z[4], z[5]]);
                let rr = rodrigues([r.pose[3], r.pose[4], r.pose[5]]);
                let relative = mul_matrix(transpose(rz), rr);
                let trace = relative[0][0] + relative[1][1] + relative[2][2];
                let angle = ((trace - 1.0) * 0.5).clamp(-1.0, 1.0).acos() * RAD_TO_DEG;
                (d, angle)
            })
        });
        RigidSummary {
            enabled: self.enabled,
            location_preset: self.location_preset,
            a1_background_ready: self.profile.as_ref()
                .is_some_and(|p| p.name.starts_with("A1 "))
                && self.background_raw.iter().all(Option::is_some),
            zero_ready: self.zero_pose.is_some(),
            profile_name: self.profile.as_ref().map(|p| p.name.clone()),
            status: self.status.clone(),
            input_unreliable: self.input_unreliable.clone(),
            result: self.result.clone(),
            translation_from_zero: rel.map(|r| r.0),
            rotation_from_zero_deg: rel.map(|r| r.1),
            displacement_history: self.displacement.iter().cloned().collect(),
            xyz_history: self.xyz.iter().cloned().collect(),
            rotation_history: self.rotation.iter().cloned().collect(),
            hdmm_history: self.hdmm_history.iter().cloned().collect(),
            hdmm_current_mm: if self.input_unreliable.is_some()
                || self.dynamic.as_ref().is_some_and(|d| d.pose_status != PoseStatus::Valid) {
                None
            } else {
                self.hdmm_history.back().map(|p|p.displacement_mm)
            },
            hdmm_point_ready: self.hdmm_target_world.is_some(),
            busy: self.busy,
            completed: self.completed,
            last_duration_ms: self.last_elapsed_ms,
            rejected: self.rejected,
            dynamic: self.dynamic.as_ref().map(DynamicMasking::summary),
        }
    }

    /// Always receive the board's raw frames for A1 background capture.
    /// Only launch the expensive rigid solver when its tracking mode is selected.
    pub fn receive_frame(&mut self, frame: &BoardFrame, fit_active: bool) -> Option<RigidFitJob> {
        if !self.enabled || self.input_unreliable.is_some() { return None; }
        let profile = self.profile.as_ref()?;
        let b_id = frame.board_id as usize;
        if b_id >= 3 || !profile.boards.iter().any(|b| b.raw_board_id == frame.board_id)
            || self.presence.board_mask & (1u8 << b_id) == 0
        { return None; }
        let expected = self.presence.sensor_masks[b_id];
        if (frame.sensor_mask & expected).count_ones() < 8 { return None; }
        let mut fields_mt = [None; 16];
        let mut min_t = u64::MAX;
        let mut max_t = 0_u64;
        for (i, f) in frame.samples.iter().enumerate() {
            if (frame.sensor_mask & expected) & (1u16 << i) == 0 { continue; }
            if !(f.bx_ut.is_finite() && f.by_ut.is_finite() && f.bz_ut.is_finite()) {
                continue;
            }
            fields_mt[i] = Some([
                f.bx_ut as f64 / 1000.0,
                f.by_ut as f64 / 1000.0,
                f.bz_ut as f64 / 1000.0,
            ]);
            let time = frame.base_time_us + u64::from(f.time_offset_us);
            min_t = min_t.min(time);
            max_t = max_t.max(time);
        }
        if min_t == u64::MAX { return None; }
        let t = min_t + (max_t - min_t) / 2;
        let queue = &mut self.frames[b_id];
        if queue.back().is_some_and(|f| f.time_us >= t) { return None; }
        queue.push_back(BoardSnapshot { time_us: t, fields_mt });
        while queue.len() > FRAME_BUFFER_LEN { queue.pop_front(); }

        // In independent mode, continue buffering three-board fields, but
        // don't fit. That keeps shared A1 background capture functional
        // without forcing the rigid solver to compete for CPU.
        if !fit_active { return None; }

        if profile.name.starts_with("A1 ") && self.background_raw.iter().any(Option::is_none) {
            self.status = "Awaiting A1 background capture on all three boards".into();
            return None;
        }
        if self.busy { return None; }
        for b in &profile.boards {
            if self.frames[b.raw_board_id as usize].len() < 2 { return None; }
        }
        // Latest common timestamp, bracketed independently by each board.
        let common_t = profile.boards.iter()
            .filter_map(|b| self.frames[b.raw_board_id as usize].back().map(|f| f.time_us))
            .min()?;
        if self.last_dispatched_us.is_some_and(|last| common_t <= last) { return None; }

        let mut observations = Vec::with_capacity(48);
        for b in &profile.boards {
            let samples = interpolate(&self.frames[b.raw_board_id as usize], common_t)?;
            let mut used = 0;
            for (i, raw) in samples.iter().enumerate() {
                let Some(raw) = raw else { continue };
                let gain = b.sensor_gains.as_ref().map(|g| g[i]).unwrap_or(1.0);
                let background = self.background_raw[b.raw_board_id as usize]
                    .as_ref().map(|samples| samples[i]).unwrap_or([0.0;3]);
                let converted = mat_vec(b.raw_to_world, sub(*raw, background));
                observations.push(Observation {
                    sensor_mm: b.sensors_mm[i],
                    measured_mt: [
                        converted[0] / gain - b.background_mt[0],
                        converted[1] / gain - b.background_mt[1],
                        converted[2] / gain - b.background_mt[2],
                    ],
                });
                used += 1;
            }
            if used < 8 { return None; }
        }

        self.busy = true;
        self.last_dispatched_us = Some(common_t);
        self.status = "Fitting synchronized 6-DOF pose".into();
        Some(RigidFitJob {
            generation: self.generation,
            time_us: common_t,
            profile: profile.clone(),
            observations,
            seed: self.result.as_ref().map(|r|r.pose)
                .or(self.reacquisition_seed).unwrap_or(profile.initial_pose),
            cold_start: self.result.is_none(),
        })
    }

    pub fn apply_completion(&mut self, completion: RigidFitCompletion) {
        if self.input_unreliable.is_some() || completion.generation != self.generation {
            return;
        }
        self.busy = false;
        self.completed = self.completed.saturating_add(1);
        self.last_elapsed_ms = Some(completion.elapsed_ms);
        let Some(profile) = &self.profile else { return; };
        let Some(result) = completion.result else {
            self.rejected += 1;
            self.status = "Solver failed (previous pose retained)".into();
            return;
        };
        if result.rmse_mt > profile.max_rmse_mt {
            self.rejected += 1;
            self.status = format!(
                "Fit rejected: {:.3} mT exceeds {:.3} mT threshold",
                result.rmse_mt, profile.max_rmse_mt
            );
            return;
        }
        let zero = *self.zero_pose.get_or_insert(result.pose);
        self.reacquisition_seed=None;
        let initial_time = *self.first_time_us.get_or_insert(completion.time_us);
        let translation = [
            result.pose[0] - zero[0],
            result.pose[1] - zero[1],
            result.pose[2] - zero[2],
        ];
        let translation_norm = dot(translation, translation).sqrt();
        let relative = mul_matrix(
            transpose(rodrigues([zero[3], zero[4], zero[5]])),
            rodrigues([result.pose[3], result.pose[4], result.pose[5]])
        );
        let trace = relative[0][0] + relative[1][1] + relative[2][2];
        let angle_deg = ((trace - 1.0) * 0.5).clamp(-1.0, 1.0).acos() * RAD_TO_DEG;
        let time_s = completion.time_us.saturating_sub(initial_time) as f64 / 1_000_000.0;
        let break_before = std::mem::take(&mut self.break_before_next_pose);
        self.displacement.push_back(DisplacementPoint {time_s, break_before, displacement_mm: translation_norm});
        self.xyz.push_back(RigidXyzPoint {
            time_s,
            break_before,
            dx_mm: translation[0],
            dy_mm: translation[1],
            dz_mm: translation[2],
        });
        self.rotation.push_back(DisplacementPoint {time_s, break_before, displacement_mm: angle_deg});
        if let Some(point)=self.hdmm_target_world {
            let now=rigid_point_at_pose(profile,result.pose,point);
            let initial=rigid_point_at_pose(profile,zero,point);
            let delta=sub(now,initial);
            self.hdmm_history.push_back(DisplacementPoint {
                time_s, break_before, displacement_mm:dot(delta,delta).sqrt(),
            });
            while self.hdmm_history.len()>HISTORY_LEN {self.hdmm_history.pop_front();}
        }
        while self.displacement.len() > HISTORY_LEN { self.displacement.pop_front(); }
        while self.xyz.len() > HISTORY_LEN { self.xyz.pop_front(); }
        while self.rotation.len() > HISTORY_LEN { self.rotation.pop_front(); }
        self.result = Some(result);
        self.status = "Tracking".into();
    }
}

fn interpolate(queue: &VecDeque<BoardSnapshot>, time_us: u64) -> Option<[Option<[f64; 3]>; 16]> {
    let mut a = None;
    let mut b = None;
    for item in queue {
        if item.time_us <= time_us { a = Some(item); }
        if item.time_us >= time_us { b = Some(item); break; }
    }
    let a = a?;
    let b = b?;
    if time_us.saturating_sub(a.time_us) > MAX_INTERPOLATION_US
        || b.time_us.saturating_sub(time_us) > MAX_INTERPOLATION_US
    { return None; }
    let fraction = if a.time_us == b.time_us { 0.0 }
        else { (time_us - a.time_us) as f64 / (b.time_us - a.time_us) as f64 };
    let mut out = [None; 16];
    for (i, dst) in out.iter_mut().enumerate() {
        if let (Some(v0), Some(v1)) = (a.fields_mt[i], b.fields_mt[i]) {
            *dst = Some([
                v0[0] + fraction * (v1[0] - v0[0]),
                v0[1] + fraction * (v1[1] - v0[1]),
                v0[2] + fraction * (v1[2] - v0[2]),
            ]);
        }
    }
    Some(out)
}

fn rigid_point_at_pose(profile:&RigidProfile,pose:[f64;6],point:[f64;3]) -> [f64;3] {
    add(add(profile.origin_mm,[pose[0],pose[1],pose[2]]),
        mat_vec(rodrigues([pose[3],pose[4],pose[5]]),
                sub(point,profile.origin_mm)))
}

/// Test-only forward model for synthetic fixtures: world-frame (LPS) fields
/// of the profile's magnets at `pose`, per raw board and firmware sensor.
/// Uses the same quadrature/prediction as the production solver.
#[cfg(test)]
pub(crate) fn forward_board_fields_mt(profile:&RigidProfile,pose:[f64;6]) -> [[[f64;3];16];3] {
    let rotation = rodrigues([pose[3],pose[4],pose[5]]);
    let sources = profile.magnets.iter().map(|m| {
        let center = add(add(profile.origin_mm,[pose[0],pose[1],pose[2]]),
                         mat_vec(rotation,sub(m.center_mm,profile.origin_mm)));
        quadrature(m,center,mat_vec(rotation,m.axis))
    }).collect::<Vec<_>>();
    let mut out = [[[0.0;3];16];3];
    for b in &profile.boards {
        for i in 0..16 {
            out[b.raw_board_id as usize][i] = predict(b.sensors_mm[i],&sources);
        }
    }
    out
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 { a[0]*b[0] + a[1]*b[1] + a[2]*b[2] }
fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] { [a[0]+b[0],a[1]+b[1],a[2]+b[2]] }
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] { [a[0]-b[0],a[1]-b[1],a[2]-b[2]] }
fn scale(a: [f64; 3], t: f64) -> [f64; 3] { [a[0]*t,a[1]*t,a[2]*t] }
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1]*b[2]-a[2]*b[1], a[2]*b[0]-a[0]*b[2], a[0]*b[1]-a[1]*b[0]]
}
fn mat_vec(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    [dot(m[0],v),dot(m[1],v),dot(m[2],v)]
}
fn transpose(m: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    [[m[0][0],m[1][0],m[2][0]],[m[0][1],m[1][1],m[2][1]],[m[0][2],m[1][2],m[2][2]]]
}
fn mul_matrix(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let bt = transpose(b);
    [
        [dot(a[0],bt[0]),dot(a[0],bt[1]),dot(a[0],bt[2])],
        [dot(a[1],bt[0]),dot(a[1],bt[1]),dot(a[1],bt[2])],
        [dot(a[2],bt[0]),dot(a[2],bt[1]),dot(a[2],bt[2])],
    ]
}
fn rodrigues(v: [f64; 3]) -> [[f64; 3]; 3] {
    let angle2 = dot(v,v);
    let (alpha,beta) = if angle2 < 1e-12 {
        (1.0-angle2/6.0,0.5-angle2/24.0)
    } else {
        let a = angle2.sqrt();
        (a.sin()/a,(1.0-a.cos())/angle2)
    };
    let k = [[0.0,-v[2],v[1]],[v[2],0.0,-v[0]],[-v[1],v[0],0.0]];
    let k2 = mul_matrix(k,k);
    let mut result = [[0.0;3];3];
    for i in 0..3 { for j in 0..3 {
        result[i][j] = (if i==j {1.0} else {0.0}) + alpha*k[i][j] + beta*k2[i][j];
    }}
    result
}

fn quadrature(magnet: &RigidMagnet, center: [f64; 3], axis: [f64; 3]) -> Vec<([f64; 3], [f64; 3], f64)> {
    let u = scale(axis, 1.0 / dot(axis,axis).sqrt());
    let ref_axis = if u[2].abs() > 0.9 { [0.0,1.0,0.0] } else {[0.0,0.0,1.0]};
    let e1 = cross(ref_axis,u);
    let e1 = scale(e1, 1.0 / dot(e1,e1).sqrt());
    let e2 = cross(u,e1);
    let mut out = Vec::with_capacity(48);
    let radius = magnet.diameter_mm * 0.5;
    for (&node,&weight) in LEGENDRE_NODES.iter().zip(LEGENDRE_WEIGHTS.iter()) {
        let r = 0.5*radius*(node+1.0);
        let rw = 0.5*radius*weight;
        for k in 0..12 {
            let theta = 2.0*PI*k as f64 / 12.0;
            let offset = add(scale(e1,r*theta.cos()), scale(e2,r*theta.sin()));
            let top = add(add(center,offset),scale(u,magnet.thickness_mm*0.5));
            let bottom = sub(add(center,offset),scale(u,magnet.thickness_mm*0.5));
            out.push((top,bottom,r*rw*(2.0*PI/12.0)*magnet.remanence_mt/(4.0*PI)));
        }
    }
    out
}

fn predict(sensor: [f64; 3], sources: &[Vec<([f64; 3],[f64; 3],f64)>]) -> [f64;3] {
    let mut result = [0.0;3];
    for magnet_sources in sources {
        for &(top,bottom,w) in magnet_sources {
            let rt = sub(sensor,top);
            let rb = sub(sensor,bottom);
            let r2t = dot(rt,rt).max(1e-12);
            let r2b = dot(rb,rb).max(1e-12);
            let contribution = sub(scale(rt,1.0/(r2t*r2t.sqrt())),scale(rb,1.0/(r2b*r2b.sqrt())));
            result = add(result,scale(contribution,w));
        }
    }
    result
}

fn residual(profile: &RigidProfile, observations: &[Observation], pose: [f64;6]) -> Option<Vec<f64>> {
    let rotation = rodrigues([pose[3],pose[4],pose[5]]);
    let mut sources = Vec::with_capacity(profile.magnets.len());
    for magnet in &profile.magnets {
        let center = add(
            add(profile.origin_mm,[pose[0],pose[1],pose[2]]),
            mat_vec(rotation,sub(magnet.center_mm,profile.origin_mm))
        );
        let axis = mat_vec(rotation,magnet.axis);
        sources.push(quadrature(magnet,center,axis));
    }
    let mut out = Vec::with_capacity(3*observations.len());
    for sample in observations {
        let modeled = predict(sample.sensor_mm,&sources);
        for i in 0..3 { out.push(modeled[i]-sample.measured_mt[i]); }
    }
    if out.iter().any(|x| !x.is_finite()) { return None; }
    Some(out)
}


/// Fit three signed finite-cylinder strengths when CT chip registration is verified.
/// Caller must supply firmware-ordered chip positions and known raw Hall axes.
pub fn fit_magnet_strengths(
    profile: &RigidProfile,
    background: &[[[f64; 3]; 16]; 3],
    stationary: &[[[f64; 3]; 16]; 3],
) -> Result<([f64; 3], f64), String> {
    fit_magnet_strengths_masked(profile,background,stationary,[0xffff;3])
}

/// Research endpoint screening: masked channels NEVER enter calibration.
/// Default production/legacy callers still use all sensors via the wrapper.
pub fn fit_magnet_strengths_masked(
    profile: &RigidProfile,
    background: &[[[f64; 3]; 16]; 3],
    stationary: &[[[f64; 3]; 16]; 3],
    masks: [u16;3],
) -> Result<([f64; 3], f64), String> {
    profile.validate()?;
    if masks.iter().any(|m|m.count_ones()<8) {
        return Err("Fewer than 8 calibration sensors per board".into());
    }
    let sources: Vec<_> = profile.magnets.iter().map(|magnet| {
        let mut m = magnet.clone();
        m.remanence_mt = 1.0;
        vec![quadrature(&m, m.center_mm, m.axis)]
    }).collect();
    let mut a = [[0.0_f64; 4]; 3];
    let mut samples = Vec::new();
    for board in &profile.boards {
        let id = board.raw_board_id as usize;
        for i in 0..16 {
            if masks[id] & (1u16<<i) == 0 { continue; }
            let gain = board.sensor_gains.as_ref().map(|g| g[i]).unwrap_or(1.0);
            let observed = sub(
                scale(mat_vec(board.raw_to_world,
                    sub(stationary[id][i], background[id][i])), 1.0/gain),
                board.background_mt);
            let fields = [
                predict(board.sensors_mm[i], &sources[0]),
                predict(board.sensors_mm[i], &sources[1]),
                predict(board.sensors_mm[i], &sources[2]),
            ];
            for axis in 0..3 {
                let row = [fields[0][axis], fields[1][axis], fields[2][axis]];
                if !observed[axis].is_finite() || row.iter().any(|x| !x.is_finite()) {
                    return Err("Nonfinite calibration data".into());
                }
                for j in 0..3 {
                    for k in 0..3 { a[j][k] += row[j]*row[k]; }
                    a[j][3] += row[j]*observed[axis];
                }
                samples.push((row, observed[axis]));
            }
        }
    }
    let max_diag = (0..3).map(|i|a[i][i]).fold(0.0_f64,f64::max);
    for k in 0..3 {
        let pivot = (k..3).max_by(|&i,&j| a[i][k].abs().total_cmp(&a[j][k].abs())).unwrap();
        a.swap(k,pivot);
        if a[k][k].abs() < max_diag*1e-8 {
            return Err("Unobservable or ill-conditioned magnet strengths".into());
        }
        let scale = a[k][k];
        for j in k..4 {a[k][j]/=scale;}
        for i in 0..3 { if i!=k {
            let factor=a[i][k];
            for j in k..4 {a[i][j]-=factor*a[k][j];}
        }}
    }
    let strengths=[a[0][3],a[1][3],a[2][3]];
    let mse=samples.iter().map(|(row,y)| {
        let e=row.iter().zip(strengths).map(|(x,m)|x*m).sum::<f64>()-y;
        e*e
    }).sum::<f64>()/samples.len() as f64;
    if !mse.is_finite() {return Err("Nonfinite calibration residual".into());}
    Ok((strengths,mse.sqrt()))
}

/// Background-free experimental alternative. Estimate the three signed
/// magnet strengths and one constant nuisance field vector per BOARD
/// (9 more coefficients) from the spatial variations across 16 chips.
/// This does NOT recover per-sensor backgrounds or calibrate Hall gains.
pub fn fit_strengths_with_board_offsets(
    profile: &RigidProfile,
    stationary: &[[[f64;3];16];3],
) -> Result<([f64;3], [[f64;3];3], f64), String> {
    fit_strengths_with_board_offsets_masked(profile,stationary,[0xffff;3])
}

/// Same board-constant offset model as baseline, but only valid selected
/// sensor channels contribute to EACH board mean and design row.
pub fn fit_strengths_with_board_offsets_masked(
    profile: &RigidProfile,
    stationary: &[[[f64;3];16];3],
    masks: [u16;3],
) -> Result<([f64;3], [[f64;3];3], f64), String> {
    profile.validate()?;
    if masks.iter().any(|m|m.count_ones()<8) {
        return Err("Fewer than 8 calibration sensors per board".into());
    }
    let sources: Vec<_>=profile.magnets.iter().map(|m|{
        let mut unit=m.clone();
        unit.remanence_mt=1.0;
        quadrature(&unit,unit.center_mm,unit.axis)
    }).collect();
    let mut design=Vec::<([f64;3],f64)>::with_capacity(144);
    let mut model_board_means=[[[0.0;3];3];3]; // board, magnet, xyz
    let mut observed_means=[[0.0;3];3]; // board, xyz
    let mut board_values=Vec::with_capacity(3);
    for board in &profile.boards {
        let id=board.raw_board_id as usize;
        let n= f64::from(masks[id].count_ones());
        let mut predictions=[[[0.0_f64;3];3];16];
        let mut measured=[[0.0_f64;3];16];
        for i in 0..16 {
            if masks[id] & (1u16<<i) == 0 { continue; }
            let gain=board.sensor_gains.as_ref().map(|g|g[i]).unwrap_or(1.0);
            measured[i]=scale(mat_vec(board.raw_to_world,stationary[id][i]),1.0/gain);
            if measured[i].iter().any(|v|!v.is_finite()) {
                return Err("Nonfinite stationary Hall fields".into());
            }
            for j in 0..3 {
                predictions[i][j]=predict(board.sensors_mm[i],std::slice::from_ref(&sources[j]));
            }
            for axis in 0..3 {
                observed_means[id][axis]+=measured[i][axis]/n;
                for j in 0..3 {
                    model_board_means[id][j][axis]+=predictions[i][j][axis]/n;
                }
            }
        }
        board_values.push((id,predictions,measured));
    }
    let mut matrix=[[0.0_f64;4];3];
    for (id,predictions,measured) in &board_values {
        for i in 0..16 {
            if masks[*id] & (1u16<<i) == 0 { continue; }
            for axis in 0..3 {
                let row=std::array::from_fn::<_,3,_>(|j|
                    predictions[i][j][axis]-model_board_means[*id][j][axis]);
                let y=measured[i][axis]-observed_means[*id][axis];
                for j in 0..3 {
                    for k in 0..3 {matrix[j][k]+=row[j]*row[k];}
                    matrix[j][3]+=row[j]*y;
                }
                design.push((row,y));
            }
        }
    }
    let max_diag=(0..3).map(|i|matrix[i][i]).fold(0.0_f64,f64::max);
    if !max_diag.is_finite() || max_diag <= 0.0 {
        return Err("No spatial sensitivity to magnet strengths".into());
    }
    for k in 0..3 {
        let pivot=(k..3).max_by(|&i,&j|
            matrix[i][k].abs().total_cmp(&matrix[j][k].abs())).unwrap();
        matrix.swap(k,pivot);
        if !matrix[k][k].is_finite() || matrix[k][k].abs()<max_diag*1e-8 {
            return Err("Cannot distinguish three magnet strengths from spatial Hall gradients without background".into());
        }
        let scale=matrix[k][k];
        for col in k..4 {matrix[k][col]/=scale;}
        for row in 0..3 {
            if row==k {continue;}
            let factor=matrix[row][k];
            for col in k..4 {matrix[row][col]-=factor*matrix[k][col];}
        }
    }
    let strengths=[matrix[0][3],matrix[1][3],matrix[2][3]];
    let mut biases=[[0.0_f64;3];3];
    for board in &profile.boards {
        let id=board.raw_board_id as usize;
        for axis in 0..3 {
            biases[id][axis]=observed_means[id][axis]-
                (0..3).map(|j|model_board_means[id][j][axis]*strengths[j]).sum::<f64>();
        }
    }
    let mse=design.iter().map(|(row,y)|{
        let diff=row.iter().zip(strengths).map(|(a,s)|a*s).sum::<f64>()-y;
        diff*diff
    }).sum::<f64>()/design.len() as f64;
    let rmse=mse.sqrt();
    if !rmse.is_finite() || biases.iter().flatten().any(|v|!v.is_finite()) {
        return Err("Background-free fit produced nonfinite offsets or residuals".into());
    }
    Ok((strengths,biases,rmse))
}

fn solve_6(mut a: [[f64;6];6], mut b: [f64;6]) -> Option<[f64;6]> {
    for pivot in 0..6 {
        let max = (pivot..6).max_by(|&i,&j|
            a[i][pivot].abs().total_cmp(&a[j][pivot].abs())
        )?;
        if a[max][pivot].abs() < 1e-20 { return None; }
        a.swap(pivot,max); b.swap(pivot,max);
        let d = a[pivot][pivot];
        for j in pivot..6 { a[pivot][j] /= d; }
        b[pivot] /= d;
        for row in 0..6 {
            if row == pivot { continue; }
            let t = a[row][pivot];
            for col in pivot..6 { a[row][col] -= t*a[pivot][col]; }
            b[row] -= t*b[pivot];
        }
    }
    Some(b)
}

fn optimize_pose(profile: &RigidProfile, observations: &[Observation], initial: [f64;6]) -> Option<RigidFitResult> {
    optimize_pose_with(profile, initial, observations.len(), |p| residual(profile, observations, p))
        .map(|(result, _)| result)
}

/// Levenberg-Marquardt over any residual function. Returns the result and
/// whether the iteration stopped on convergence rather than the cap.
fn optimize_pose_with(
    profile: &RigidProfile, initial: [f64;6], sensor_count: usize,
    residual: impl Fn([f64;6]) -> Option<Vec<f64>>,
) -> Option<(RigidFitResult, bool)> {
    let mut p = initial;
    for i in 0..6 { p[i] = p[i].clamp(profile.lower_bounds[i],profile.upper_bounds[i]); }
    let mut r = residual(p)?;
    let mut converged = false;
    let mut cost: f64 = r.iter().map(|x| x*x).sum();
    let mut damping = 1e-3;
    for _ in 0..45 {
        let mut columns = Vec::with_capacity(6);
        for j in 0..6 {
            let h = if j < 3 { 0.02 } else { 0.0002 };
            let mut test = p;
            test[j] = (p[j] + h).min(profile.upper_bounds[j]);
            if test[j] == p[j] {test[j] = (p[j]-h).max(profile.lower_bounds[j]);}
            let delta = test[j]-p[j];
            if delta.abs() < 1e-12 {return None;}
            let rh = residual(test)?;
            columns.push(rh.iter().zip(&r).map(|(a,b)| (a-b)/delta).collect::<Vec<f64>>());
        }
        let mut hessian = [[0.0;6];6];
        let mut gradient = [0.0;6];
        for i in 0..6 {
            gradient[i] = -columns[i].iter().zip(&r).map(|(j,r)| j*r).sum::<f64>();
            for j in 0..6 {
                hessian[i][j] = columns[i].iter().zip(&columns[j]).map(|(a,b)| a*b).sum();
            }
        }
        let diagonal = std::array::from_fn::<f64,6,_>(|i| hessian[i][i].max(1e-10));
        let mut accepted = false;
        let mut step_small = false;
        for _ in 0..9 {
            let mut regularized = hessian;
            for i in 0..6 { regularized[i][i] += damping*diagonal[i]; }
            let Some(step) = solve_6(regularized,gradient) else {return None};
            let mut trial = p;
            for i in 0..6 {
                trial[i] = (p[i]+step[i]).clamp(profile.lower_bounds[i],profile.upper_bounds[i]);
            }
            step_small = (0..6).map(|i| (trial[i]-p[i]).abs()).fold(0.0_f64,f64::max) < 1e-7;
            let candidate = residual(trial)?;
            let trial_cost = candidate.iter().map(|x| x*x).sum::<f64>();
            if trial_cost < cost {
                let improvement = cost - trial_cost;
                cost = trial_cost; p = trial; r = candidate;
                damping = (damping*0.35).max(1e-8);
                accepted = true;
                if improvement < 1e-12 { step_small = true; }
                break;
            }
            damping = (damping*6.0).min(1e9);
        }
        if step_small || !accepted { converged = true; break; }
    }
    let rmse = (cost / r.len() as f64).sqrt();
    if !rmse.is_finite() {return None;}
    Some((RigidFitResult {pose:p,rmse_mt:rmse,sensor_count}, converged))
}

// ---------------------------------------------------------------------------
// Dynamic channel masking: per-axis fit and pose conditioning (research path).
// See docs/DYNAMIC_CHANNEL_MASKING.md. The default path above is unchanged.
// ---------------------------------------------------------------------------

/// Fixed geometry length that converts rotation (rad) into millimetres
/// before singular values are compared: about half the 167.8 mm left-right
/// magnet spacing of the December 1 constellation.
pub const ROTATION_SCALE_MM: f64 = 80.0;

/// One sensor of the masked fit. Only `axes` that are true reach the solver.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AxisObservation {
    pub board: usize,
    pub sensor: usize,
    pub sensor_mm: [f64; 3],
    pub raw_to_world: [[f64; 3]; 3],
    /// Inverse of `raw_to_world`: modeled world fields map to raw axes with it
    /// (the profile check allows a 2% departure from orthonormality).
    pub world_to_raw: [[f64; 3]; 3],
    /// Background-subtracted, gain-corrected raw-axis field, minus the
    /// board's world background expressed on the raw axes.
    pub measured_raw_mt: [f64; 3],
    /// The same measurement in world axes (used when all axes are kept, so
    /// an unmasked sensor gives exactly the default path's residual rows).
    pub measured_world_mt: [f64; 3],
    pub axes: [bool; 3],
}

impl AxisObservation {
    /// Builds a masked observation exactly as the default path converts raw
    /// fields. `raw_background` is the per-sensor raw background, if any.
    pub fn new(
        board: &RigidBoard, sensor: usize, raw_mt: [f64; 3], raw_background: [f64; 3], axes: [bool; 3],
    ) -> Self {
        let gain = board.sensor_gains.as_ref().map(|g| g[sensor]).unwrap_or(1.0);
        let net = sub(raw_mt, raw_background);
        let converted = mat_vec(board.raw_to_world, net);
        let world = [
            converted[0] / gain - board.background_mt[0],
            converted[1] / gain - board.background_mt[1],
            converted[2] / gain - board.background_mt[2],
        ];
        let world_to_raw = invert_3(board.raw_to_world);
        let raw = std::array::from_fn(|j| net[j] / gain - dot(world_to_raw[j], board.background_mt));
        Self {
            board: board.raw_board_id as usize, sensor, sensor_mm: board.sensors_mm[sensor],
            raw_to_world: board.raw_to_world, world_to_raw, measured_raw_mt: raw, measured_world_mt: world, axes,
        }
    }
    pub fn axis_count(&self) -> usize { self.axes.iter().filter(|a| **a).count() }
}

fn invert_3(m: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let c = |r: usize, k: usize| m[(r + 1) % 3][(k + 1) % 3] * m[(r + 2) % 3][(k + 2) % 3]
        - m[(r + 1) % 3][(k + 2) % 3] * m[(r + 2) % 3][(k + 1) % 3];
    let det = m[0][0] * c(0, 0) + m[0][1] * c(0, 1) + m[0][2] * c(0, 2);
    std::array::from_fn(|i| std::array::from_fn(|j| c(j, i) / det))
}

fn magnet_sources(profile: &RigidProfile, pose: [f64; 6]) -> Vec<Vec<([f64; 3], [f64; 3], f64)>> {
    let rotation = rodrigues([pose[3], pose[4], pose[5]]);
    profile.magnets.iter().map(|magnet| {
        let center = add(add(profile.origin_mm, [pose[0], pose[1], pose[2]]),
            mat_vec(rotation, sub(magnet.center_mm, profile.origin_mm)));
        quadrature(magnet, center, mat_vec(rotation, magnet.axis))
    }).collect()
}

/// Modeled field on each observation's raw axes at `pose`, in the same units
/// as `measured_raw_mt`. Used by the gap requalification research test.
pub fn predicted_raw_mt(profile: &RigidProfile, observations: &[AxisObservation], pose: [f64; 6]) -> Vec<[f64; 3]> {
    let sources = magnet_sources(profile, pose);
    observations.iter().map(|o| {
        let modeled = predict(o.sensor_mm, &sources);
        std::array::from_fn(|j| dot(o.world_to_raw[j], modeled))
    }).collect()
}

/// Residual rows of retained axes only. A sensor with all three axes kept
/// contributes world rows identical to `residual`; a partially kept sensor
/// contributes raw-axis rows, so an excluded axis never enters the fit.
fn residual_masked(profile: &RigidProfile, observations: &[AxisObservation], pose: [f64; 6]) -> Option<Vec<f64>> {
    let sources = magnet_sources(profile, pose);
    let mut out = Vec::with_capacity(3 * observations.len());
    for o in observations {
        let modeled = predict(o.sensor_mm, &sources);
        if o.axes == [true; 3] {
            for i in 0..3 { out.push(modeled[i] - o.measured_world_mt[i]); }
        } else {
            for j in 0..3 {
                if !o.axes[j] { continue; }
                out.push(dot(o.world_to_raw[j], modeled) - o.measured_raw_mt[j]);
            }
        }
    }
    if out.iter().any(|x| !x.is_finite()) { return None; }
    Some(out)
}

/// Raw-axis rows of every retained axis, divided by the raw-axis noise.
fn weighted_raw_rows(profile: &RigidProfile, observations: &[AxisObservation], pose: [f64; 6], noise_mt: [f64; 3]) -> Option<Vec<f64>> {
    let sources = magnet_sources(profile, pose);
    let mut out = Vec::new();
    for o in observations {
        let modeled = predict(o.sensor_mm, &sources);
        for j in 0..3 {
            if !o.axes[j] { continue; }
            out.push(dot(o.world_to_raw[j], modeled) / noise_mt[j]);
        }
    }
    out.iter().all(|x| x.is_finite()).then_some(out)
}

/// Frozen before HDMM or CT scoring; see docs/DYNAMIC_CHANNEL_MASKING.md.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ConditioningThresholds {
    /// Numerical rank counts singular values above this fraction of the largest.
    pub rank_relative_tolerance: f64,
    /// Smallest noise-weighted singular value (per mm, rotation scaled).
    pub min_singular_value: f64,
    pub max_condition: f64,
    /// A board is active when it keeps at least this many axes.
    pub min_axes_per_active_board: usize,
    pub min_active_boards: usize,
    pub min_total_axes: usize,
}

impl Default for ConditioningThresholds {
    fn default() -> Self {
        Self {
            rank_relative_tolerance: 1e-9,
            min_singular_value: 20.0,
            max_condition: 30.0,
            min_axes_per_active_board: 12,
            min_active_boards: 3,
            min_total_axes: 48,
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Conditioning {
    /// Descending singular values of the noise-weighted Jacobian, with the
    /// rotation columns scaled by ROTATION_SCALE_MM.
    pub singular_values: [f64; 6],
    pub condition: f64,
    pub rank: usize,
    pub axes_per_board: [usize; 3],
    pub active_boards: usize,
    pub total_axes: usize,
}

/// Noise-weighted six-DOF Jacobian at `pose` on the retained rows.
pub fn pose_conditioning(
    profile: &RigidProfile, observations: &[AxisObservation], pose: [f64; 6],
    noise_mt: [f64; 3], thresholds: &ConditioningThresholds,
) -> Option<Conditioning> {
    let mut axes_per_board = [0usize; 3];
    for o in observations { if o.board < 3 { axes_per_board[o.board] += o.axis_count(); } }
    let total_axes = axes_per_board.iter().sum();
    let active_boards = axes_per_board.iter().filter(|n| **n >= thresholds.min_axes_per_active_board).count();
    let mut columns: Vec<Vec<f64>> = Vec::with_capacity(6);
    for j in 0..6 {
        let h = if j < 3 { 0.02 } else { 0.0002 };
        let mut plus = pose; plus[j] += h;
        let mut minus = pose; minus[j] -= h;
        let a = weighted_raw_rows(profile, observations, plus, noise_mt)?;
        let b = weighted_raw_rows(profile, observations, minus, noise_mt)?;
        let scale = if j < 3 { 1.0 } else { 1.0 / ROTATION_SCALE_MM };
        columns.push(a.iter().zip(&b).map(|(a, b)| (a - b) / (2.0 * h) * scale).collect());
    }
    let mut normal = [[0.0; 6]; 6];
    for i in 0..6 { for k in 0..6 {
        normal[i][k] = columns[i].iter().zip(&columns[k]).map(|(a, b)| a * b).sum();
    }}
    let mut eigen = symmetric_eigenvalues_6(normal);
    eigen.sort_by(|a, b| b.total_cmp(a));
    let singular_values = eigen.map(|v| v.max(0.0).sqrt());
    let largest = singular_values[0];
    let rank = singular_values.iter().filter(|s| **s > thresholds.rank_relative_tolerance * largest && **s > 0.0).count();
    let smallest = singular_values[5];
    let condition = if smallest > 0.0 { largest / smallest } else { f64::INFINITY };
    Some(Conditioning { singular_values, condition, rank, axes_per_board, active_boards, total_axes })
}

/// Cyclic Jacobi eigenvalues of a symmetric 6x6 matrix.
fn symmetric_eigenvalues_6(mut a: [[f64; 6]; 6]) -> [f64; 6] {
    for _ in 0..100 {
        let off: f64 = (0..6).flat_map(|i| (0..6).filter(move |&j| j != i).map(move |j| (i, j)))
            .map(|(i, j)| a[i][j] * a[i][j]).sum();
        let scale: f64 = (0..6).map(|i| a[i][i] * a[i][i]).sum::<f64>().max(1e-300);
        if off <= 1e-30 * scale { break; }
        for p in 0..6 { for q in (p + 1)..6 {
            if a[p][q].abs() < 1e-300 { continue; }
            let theta = (a[q][q] - a[p][p]) / (2.0 * a[p][q]);
            let sign = if theta >= 0.0 { 1.0 } else { -1.0 };
            let t = sign / (theta.abs() + (theta * theta + 1.0).sqrt());
            let c = 1.0 / (t * t + 1.0).sqrt();
            let s = t * c;
            for k in 0..6 {
                let akp = a[k][p]; let akq = a[k][q];
                a[k][p] = c * akp - s * akq;
                a[k][q] = s * akp + c * akq;
            }
            for k in 0..6 {
                let apk = a[p][k]; let aqk = a[q][k];
                a[p][k] = c * apk - s * aqk;
                a[q][k] = s * apk + c * aqk;
            }
        }}
    }
    std::array::from_fn(|i| a[i][i])
}

/// Every reason a candidate pose is not valid, or Ok.
pub fn pose_gate(
    conditioning: &Conditioning, thresholds: &ConditioningThresholds,
    rmse_mt: f64, max_rmse_mt: f64, converged: bool,
) -> Result<(), String> {
    let mut why = Vec::new();
    if conditioning.active_boards < thresholds.min_active_boards || conditioning.total_axes < thresholds.min_total_axes {
        why.push(format!("spatial support {} active boards / {} axes", conditioning.active_boards, conditioning.total_axes));
    }
    if conditioning.rank < 6 { why.push(format!("numerical rank {}", conditioning.rank)); }
    if !(conditioning.singular_values[5] >= thresholds.min_singular_value) {
        why.push(format!("minimum singular value {:.3e}", conditioning.singular_values[5]));
    }
    if !(conditioning.condition <= thresholds.max_condition) {
        why.push(format!("condition {:.1}", conditioning.condition));
    }
    if !(rmse_mt <= max_rmse_mt) { why.push(format!("rmse {rmse_mt:.4} mT")); }
    if !converged { why.push("not converged".into()); }
    if why.is_empty() { Ok(()) } else { Err(why.join("; ")) }
}

#[derive(Debug, Clone)]
pub struct MaskedFitOutcome {
    pub result: Option<RigidFitResult>,
    pub converged: bool,
    pub conditioning: Option<Conditioning>,
    /// Ok only when the pose may be reported as current.
    pub status: Result<(), String>,
}

/// Fits retained axes only, then checks conditioning at the solution.
pub fn fit_masked(
    profile: &RigidProfile, observations: &[AxisObservation], seed: [f64; 6], cold_start: bool,
    noise_mt: [f64; 3], thresholds: &ConditioningThresholds,
) -> MaskedFitOutcome {
    let rows: usize = observations.iter().map(AxisObservation::axis_count).sum();
    if rows < 6 {
        return MaskedFitOutcome { result: None, converged: false, conditioning: None,
            status: Err(format!("only {rows} retained axes")) };
    }
    let run = |seed| optimize_pose_with(profile, seed, observations.len(),
        |p| residual_masked(profile, observations, p));
    let mut best = run(seed);
    if cold_start && seed != profile.initial_pose {
        if let Some(other) = run(profile.initial_pose) {
            if best.as_ref().is_none_or(|b| other.0.rmse_mt < b.0.rmse_mt) { best = Some(other); }
        }
    }
    let Some((result, converged)) = best else {
        return MaskedFitOutcome { result: None, converged: false, conditioning: None,
            status: Err("solver failed".into()) };
    };
    let conditioning = pose_conditioning(profile, observations, result.pose, noise_mt, thresholds);
    let status = match &conditioning {
        Some(c) => pose_gate(c, thresholds, result.rmse_mt, profile.max_rmse_mt, converged),
        None => Err("nonfinite Jacobian".into()),
    };
    MaskedFitOutcome { result: Some(result), converged, conditioning, status }
}

/// Replay helper: the DEFAULT (unmasked) job for one synchronized raw frame,
/// with observations built exactly as `receive_frame` builds them.
pub(crate) fn default_replay_job(
    profile: &RigidProfile, raw: &[[[f64; 3]; 16]; 3], seed: [f64; 6], cold_start: bool, time_us: u64,
) -> RigidFitJob {
    let mut observations = Vec::with_capacity(48);
    for b in &profile.boards {
        let id = b.raw_board_id as usize;
        for i in 0..16 {
            let gain = b.sensor_gains.as_ref().map(|g| g[i]).unwrap_or(1.0);
            let background = b.background_raw_mt.as_ref().map(|s| s[i]).unwrap_or([0.0; 3]);
            let converted = mat_vec(b.raw_to_world, sub(raw[id][i], background));
            observations.push(Observation {
                sensor_mm: b.sensors_mm[i],
                measured_mt: [
                    converted[0] / gain - b.background_mt[0],
                    converted[1] / gain - b.background_mt[1],
                    converted[2] / gain - b.background_mt[2],
                ],
            });
        }
    }
    RigidFitJob { generation: 0, time_us, profile: profile.clone(), observations, seed, cold_start }
}

/// Replay helper: masked observations of one synchronized raw frame.
pub(crate) fn replay_axis_observations(
    profile: &RigidProfile, raw: &[[[f64; 3]; 16]; 3], valid: &[[[bool; 3]; 16]; 3],
) -> Vec<AxisObservation> {
    let mut out = Vec::with_capacity(48);
    for b in &profile.boards {
        let id = b.raw_board_id as usize;
        for i in 0..16 {
            let axes = valid[id][i];
            if !axes.iter().any(|a| *a) { continue; }
            let background = b.background_raw_mt.as_ref().map(|s| s[i]).unwrap_or([0.0; 3]);
            out.push(AxisObservation::new(b, i, raw[id][i], background, axes));
        }
    }
    out
}

/// Per raw axis Hall noise (mT, one standard deviation) used to weight the
/// conditioning Jacobian. Median channel standard deviation of the
/// December 1 post-session background recording; see
/// docs/DYNAMIC_CHANNEL_MASKING.md.
pub const DEC01_NOISE_MT: [f64; 3] = [0.0052, 0.0052, 0.0077];

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub enum PoseStatus {
    /// No pose since the current baseline.
    NoPose,
    Valid,
    /// The current pose failed a check; any displayed pose is stale.
    Suppressed(String),
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DynamicSummary {
    pub provenance: Vec<String>,
    pub active_axes: [usize; 3],
    pub unknown_axes: usize,
    pub counters: crate::channel_mask::MaskCounters,
    pub pose_status: PoseStatus,
    pub conditioning: Option<Conditioning>,
    /// True when a displayed pose exists but is not the current valid pose.
    pub stale: bool,
    pub last_good_time_us: Option<u64>,
    pub suppressed: u64,
}

pub struct DynamicMasking {
    pub mask: crate::channel_mask::ChannelMask,
    pub noise_mt: [f64; 3],
    pub conditioning: ConditioningThresholds,
    last_conditioning: Option<Conditioning>,
    pose_status: PoseStatus,
    last_good_time_us: Option<u64>,
    has_displayed_pose: bool,
    suppressed: u64,
    log: Vec<String>,
    /// Production default Strict. EvidenceExperimental is provisional (HE-MASK-01).
    pub gap_policy: crate::channel_mask::GapPolicy,
}

impl DynamicMasking {
    pub fn new(ranges: [Option<crate::channel_mask::BoardRange>; 3]) -> Self {
        let mask = crate::channel_mask::ChannelMask::new(
            crate::channel_mask::MaskThresholds::default(), ranges).with_event_limit(4096);
        let mut this = Self {
            mask, noise_mt: DEC01_NOISE_MT, conditioning: ConditioningThresholds::default(),
            last_conditioning: None, pose_status: PoseStatus::NoPose, last_good_time_us: None,
            has_displayed_pose: false, suppressed: 0, log: Vec::new(),
            gap_policy: crate::channel_mask::GapPolicy::Strict,
        };
        this.log_configuration("enabled");
        this
    }

    fn log_configuration(&mut self, event: &str) {
        let ranges: Vec<_> = (0..3).map(|b| self.mask.range(b).cloned()).collect();
        self.log.push(serde_json::json!({
            "event": event, "mask_thresholds": self.mask.thresholds,
            "board_ranges": ranges, "noise_mt": self.noise_mt,
            "conditioning_thresholds": self.conditioning,
            "gap_policy": self.gap_policy,
            "rotation_scale_mm": ROTATION_SCALE_MM,
        }).to_string());
    }

    fn new_baseline(&mut self, why: &str) {
        self.mask.requalify_all(0, why);
        self.pose_status = PoseStatus::NoPose;
        self.last_conditioning = None;
        self.has_displayed_pose = false;
        self.log_configuration(why);
    }

    fn drain_mask_events(&mut self) {
        for e in self.mask.take_events() {
            self.log.push(serde_json::json!({"event": "mask", "detail": e}).to_string());
        }
    }

    fn summary(&self) -> DynamicSummary {
        DynamicSummary {
            provenance: (0..3).map(|b| match self.mask.range(b) {
                Some(r) => format!("board {b}: {:?}", r.provenance),
                None => format!("board {b}: no verified range, all axes excluded"),
            }).collect(),
            active_axes: self.mask.active_axes(),
            unknown_axes: self.mask.unknown_axes(),
            counters: self.mask.counters.clone(),
            pose_status: self.pose_status.clone(),
            conditioning: self.last_conditioning.clone(),
            stale: self.has_displayed_pose && self.pose_status != PoseStatus::Valid,
            last_good_time_us: self.last_good_time_us,
            suppressed: self.suppressed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MaskedFitJob {
    pub generation: u64,
    pub time_us: u64,
    profile: RigidProfile,
    observations: Vec<AxisObservation>,
    seed: [f64; 6],
    cold_start: bool,
    noise_mt: [f64; 3],
    thresholds: ConditioningThresholds,
    requal: Option<crate::gap_requal::RequalRequest>,
}

#[derive(Debug, Clone)]
pub struct MaskedFitCompletion {
    pub generation: u64,
    pub time_us: u64,
    pub outcome: MaskedFitOutcome,
    pub elapsed_ms: f64,
    pub requal: Option<crate::gap_requal::RequalDecision>,
}

impl MaskedFitJob {
    pub fn run(self) -> MaskedFitCompletion {
        let start = Instant::now();
        let outcome = fit_masked(&self.profile, &self.observations, self.seed, self.cold_start,
            self.noise_mt, &self.thresholds);
        let requal = self.requal.as_ref().map(|r| crate::gap_requal::evaluate(&self.profile, r, self.noise_mt, &self.thresholds));
        MaskedFitCompletion { generation: self.generation, time_us: self.time_us, outcome,
            elapsed_ms: start.elapsed().as_secs_f64() * 1000.0, requal }
    }
}

impl RigidLiveFit {
    pub fn dynamic_enabled(&self) -> bool { self.dynamic.is_some() }

    /// Opt in. Every board needs a verified (or, in replay, an explicitly
    /// recorded inferred) range; boards without one contribute no axes.
    pub fn enable_dynamic_masking(&mut self, ranges: [Option<crate::channel_mask::BoardRange>; 3]) {
        self.dynamic = Some(DynamicMasking::new(ranges));
        self.reset_stream();
    }

    /// Strict when dynamic masking is off.
    pub fn gap_policy(&self) -> crate::channel_mask::GapPolicy {
        self.dynamic.as_ref().map(|d| d.gap_policy).unwrap_or_default()
    }

    /// Returns false when dynamic masking is off.
    pub fn set_gap_policy(&mut self, policy: crate::channel_mask::GapPolicy) -> bool {
        let Some(d) = &mut self.dynamic else { return false };
        d.gap_policy = policy;
        d.log_configuration("gap_policy_changed");
        true
    }

    pub fn disable_dynamic_masking(&mut self) {
        if self.dynamic.take().is_some() { self.reset_stream(); }
    }

    /// Explicit operator requalification: a new startup baseline for every
    /// channel. Acknowledging a tracking alert never calls this.
    pub fn requalify_channels(&mut self) {
        if let Some(d) = &mut self.dynamic { d.new_baseline("operator requalification"); }
    }

    /// Sensor configuration changed: all branch history becomes unknown.
    pub fn dynamic_config_changed(&mut self, ranges: [Option<crate::channel_mask::BoardRange>; 3], time_us: u64) {
        if let Some(d) = &mut self.dynamic {
            d.mask.config_changed(ranges, time_us);
            d.pose_status = PoseStatus::Suppressed("sensor configuration changed; requalify channels".into());
            d.drain_mask_events();
            d.log_configuration("config_changed");
        }
    }

    /// JSON lines for `<recording>.mask.jsonl`.
    pub fn take_dynamic_log(&mut self) -> Vec<String> {
        self.dynamic.as_mut().map(|d| std::mem::take(&mut d.log)).unwrap_or_default()
    }

    /// Dynamic counterpart of `receive_frame`. Classifies every raw sample,
    /// buffers excluded axes as NaN (so interpolation can never mix a valid
    /// and an excluded reading) and builds a masked job.
    pub fn receive_frame_dynamic(&mut self, frame: &BoardFrame, fit_active: bool) -> Option<MaskedFitJob> {
        if !self.enabled || self.input_unreliable.is_some() { return None; }
        let profile = self.profile.as_ref()?;
        let dynamic = self.dynamic.as_mut()?;
        let b_id = frame.board_id as usize;
        if b_id >= 3 || !profile.boards.iter().any(|b| b.raw_board_id == frame.board_id)
            || self.presence.board_mask & (1u8 << b_id) == 0
        { return None; }
        if !dynamic.mask.begin_frame(b_id, frame.frame_id, frame.base_time_us) {
            dynamic.drain_mask_events();
            return None;
        }
        let expected = self.presence.sensor_masks[b_id];
        let mut fields_mt = [None; 16];
        let mut min_t = u64::MAX;
        let mut max_t = 0_u64;
        for (i, f) in frame.samples.iter().enumerate() {
            let present = (frame.sensor_mask & expected) & (1u16 << i) != 0;
            let time = frame.base_time_us + u64::from(f.time_offset_us);
            let raw = [f.bx_ut, f.by_ut, f.bz_ut].map(|v| v as f64 / 1000.0);
            let mut kept = [f64::NAN; 3];
            for a in 0..3 {
                let value = present.then_some(raw[a]);
                if dynamic.mask.observe(b_id, i, a, time, value) { kept[a] = raw[a]; }
            }
            if !present { continue; }
            min_t = min_t.min(time);
            max_t = max_t.max(time);
            if kept.iter().any(|v| v.is_finite()) { fields_mt[i] = Some(kept); }
        }
        dynamic.drain_mask_events();
        if min_t == u64::MAX { return None; }
        let t = min_t + (max_t - min_t) / 2;
        let queue = &mut self.frames[b_id];
        if queue.back().is_some_and(|f| f.time_us >= t) { return None; }
        queue.push_back(BoardSnapshot { time_us: t, fields_mt });
        while queue.len() > FRAME_BUFFER_LEN { queue.pop_front(); }
        if !fit_active || self.busy { return None; }
        for b in &profile.boards {
            if self.frames[b.raw_board_id as usize].len() < 2 { return None; }
        }
        let common_t = profile.boards.iter()
            .filter_map(|b| self.frames[b.raw_board_id as usize].back().map(|f| f.time_us))
            .min()?;
        if self.last_dispatched_us.is_some_and(|last| common_t <= last) { return None; }
        let mut observations = Vec::with_capacity(48);
        for b in &profile.boards {
            let id = b.raw_board_id as usize;
            // A board without bracketing frames contributes no axes.
            let Some(samples) = interpolate(&self.frames[id], common_t) else { continue };
            for (i, raw) in samples.iter().enumerate() {
                let Some(raw) = raw else { continue };
                let axes = raw.map(f64::is_finite);
                if !axes.iter().any(|a| *a) { continue; }
                let background = self.background_raw[id].as_ref().map(|s| s[i])
                    .or_else(|| b.background_raw_mt.as_ref().map(|s| s[i]))
                    .unwrap_or([0.0; 3]);
                observations.push(AxisObservation::new(b, i, *raw, background, axes));
            }
        }
        let seed = self.result.as_ref().map(|r| r.pose).or(self.reacquisition_seed).unwrap_or(profile.initial_pose);
        // EXPERIMENTAL gap requalification: support-only reference, candidates
        // read within half the interpolation limit of the fit instant.
        let requal = (dynamic.gap_policy == crate::channel_mask::GapPolicy::EvidenceExperimental).then(|| {
            let bg = |id: usize, s: usize| self.background_raw[id].as_ref().map(|x| x[s])
                .or_else(|| profile.boards.iter().find(|b| b.raw_board_id as usize == id).and_then(|b| b.background_raw_mt.as_ref().map(|x| x[s])))
                .unwrap_or([0.0; 3]);
            let mask = &dynamic.mask;
            let cands = crate::gap_requal::candidates(mask, profile, |b, s, a| mask.last_sample(b, s, a)
                .filter(|(t, _)| t.abs_diff(common_t) <= MAX_INTERPOLATION_US / 2).map(|x| x.1), &bg);
            let support: Vec<AxisObservation> = observations.iter().filter_map(|o| {
                let axes: [bool; 3] = std::array::from_fn(|a| o.axes[a] && mask.is_support(o.board, o.sensor, a));
                axes.iter().any(|x| *x).then(|| AxisObservation { axes, ..o.clone() })
            }).collect();
            crate::gap_requal::RequalRequest { support, candidates: cands, seed, cold_start: self.result.is_none() }
        }).filter(|r| !r.candidates.is_empty());
        if observations.is_empty() { return None; }
        self.busy = true;
        self.last_dispatched_us = Some(common_t);
        Some(MaskedFitJob {
            generation: self.generation, time_us: common_t, profile: profile.clone(), observations,
            seed, cold_start: self.result.is_none(),
            noise_mt: dynamic.noise_mt, thresholds: dynamic.conditioning.clone(), requal,
        })
    }

    /// Accepts a pose only when the masked fit passed every check. Otherwise
    /// the current pose is suppressed and any displayed pose becomes stale.
    pub fn apply_masked_completion(&mut self, completion: MaskedFitCompletion) {
        if self.input_unreliable.is_some() || completion.generation != self.generation { return; }
        let Some(dynamic) = self.dynamic.as_mut() else { return; };
        let MaskedFitCompletion { generation, time_us, outcome, elapsed_ms, requal } = completion;
        if let Some(d) = requal {
            let n = crate::gap_requal::apply(&mut dynamic.mask, &d, time_us);
            dynamic.drain_mask_events();
            dynamic.log.push(serde_json::json!({"event": "gap_requalification_experimental", "time_us": time_us,
                "applied": n, "decision": d}).to_string());
        }
        dynamic.last_conditioning = outcome.conditioning.clone();
        dynamic.log.push(serde_json::json!({
            "event": "fit", "time_us": time_us,
            "status": match &outcome.status { Ok(()) => "valid".to_string(), Err(e) => format!("suppressed: {e}") },
            "active_axes": dynamic.mask.active_axes(),
            "conditioning": outcome.conditioning, "converged": outcome.converged,
            "rmse_mt": outcome.result.as_ref().map(|r| r.rmse_mt),
            "pose": outcome.result.as_ref().map(|r| r.pose),
        }).to_string());
        match (outcome.status, outcome.result) {
            (Ok(()), Some(result)) => {
                dynamic.pose_status = PoseStatus::Valid;
                dynamic.last_good_time_us = Some(time_us);
                dynamic.has_displayed_pose = true;
                self.apply_completion(RigidFitCompletion { generation, time_us, result: Some(result), elapsed_ms });
            }
            (status, _) => {
                let why = status.err().unwrap_or_else(|| "no result".into());
                dynamic.pose_status = PoseStatus::Suppressed(why.clone());
                dynamic.suppressed += 1;
                self.busy = false;
                self.completed = self.completed.saturating_add(1);
                self.rejected += 1;
                self.last_elapsed_ms = Some(elapsed_ms);
                self.break_before_next_pose = true;
                self.status = format!("NO VALID CURRENT POSE (dynamic masking): {why}. Any displayed pose is STALE.");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Research replay only: do not expose this switch to live tracking.
    fn nov12_hypothetical_thin_superior(profile: &mut RigidProfile) {
        assert_eq!(profile.magnets.len(), 3);
        assert_eq!(profile.magnets[0].thickness_mm, 3.175);
        assert_eq!(profile.magnets[1].thickness_mm, 3.175);
        assert_eq!(profile.magnets[2].diameter_mm, 7.9375);
        assert_eq!(profile.magnets[2].thickness_mm, 6.35);
        profile.magnets[2].thickness_mm = 3.175;
    }

    #[test]
    fn nov12_hypothetical_thin_changes_only_superior_thickness() {
        let mut p = RigidProfile::a1_reference().unwrap();
        p.magnets[0].thickness_mm = 3.175;
        p.magnets[1].thickness_mm = 3.175;
        p.magnets[2].diameter_mm = 7.9375;
        p.magnets[2].thickness_mm = 6.35;
        let before = p.clone();
        nov12_hypothetical_thin_superior(&mut p);
        assert_eq!(p.magnets[2].thickness_mm, 3.175);
        for i in 0..3 {
            assert_eq!(p.magnets[i].center_mm, before.magnets[i].center_mm);
            assert_eq!(p.magnets[i].axis, before.magnets[i].axis);
            assert_eq!(p.magnets[i].diameter_mm, before.magnets[i].diameter_mm);
            assert_eq!(p.magnets[i].remanence_mt, before.magnets[i].remanence_mt);
            if i < 2 { assert_eq!(p.magnets[i].thickness_mm, before.magnets[i].thickness_mm); }
        }
        assert_eq!(format!("{:?}", p.boards), format!("{:?}", before.boards));
        assert_eq!(p.origin_mm, before.origin_mm);
        assert_eq!(p.max_rmse_mt, before.max_rmse_mt);
        assert_eq!(p.initial_pose, before.initial_pose);
        assert_eq!(p.lower_bounds, before.lower_bounds);
        assert_eq!(p.upper_bounds, before.upper_bounds);
    }

    /// Independent PRE-only linear proxy for the three magnetic axes. All CT
    /// magnet centers and Hall site geometry remain fixed. The model uses
    /// 9 free dipole-moment coefficients and subtracts a separate mean LPS
    /// vector within EACH board to remove the 9 board-constant nuisance
    /// terms. Original PRE 4x4 checkerboard sensors are held out entirely.
    /// This is NOT a finite-cylinder magnetic calibration: only moment
    /// directions are passed to the existing finite-cylinder solver.
    fn nov06_joint_dipole_pre_axes(
        profile:&RigidProfile,
        raw_pre:&[[[f64;3];16];3],
        raw_background:Option<&[[[f64;3];16];3]>,
        train_masks:[u16;3],
    )->Result<([[f64;3];3],[f64;3],f64),String> {
        let mut features=Vec::<(usize,[[f64;9];3],[f64;3])>::new();
        let mut xmeans=[[[0.0;9];3];3];
        let mut ymeans=[[0.0;3];3];
        for board in &profile.boards {
            let id=board.raw_board_id as usize;
            let count=train_masks[id].count_ones() as f64;
            if count<5.0 {return Err(format!("Insufficient PRE axis-training sites raw{id}"));}
            for idx in 0..16 {
                if train_masks[id]&(1<<idx)==0 {continue;}
                let sensor=board.sensors_mm[idx];
                let mut a=[[0.0_f64;9];3];
                for (j,magnet) in profile.magnets.iter().enumerate() {
                    let r=sub(sensor,magnet.center_mm);
                    let rs=dot(r,r);
                    if rs<1.0 {return Err("Near-zero CT magnet/sensor separation".into());}
                    let r3=rs*rs.sqrt();
                    let r5=r3*rs;
                    for component in 0..3 {
                        for moment_component in 0..3 {
                            a[component][3*j+moment_component]=1000.0*(
                                3.0*r[component]*r[moment_component]/r5-
                                if component==moment_component {1.0/r3} else {0.0});
                        }
                    }
                }
                let bg=raw_background.map(|v|v[id][idx]).unwrap_or([0.0;3]);
                let gain=board.sensor_gains.as_ref().map(|g|g[idx]).unwrap_or(1.0);
                let y=scale(mat_vec(board.raw_to_world,sub(raw_pre[id][idx],bg)),1.0/gain);
                for component in 0..3 {
                    if !y[component].is_finite() {return Err("Nonfinite PRE training Hall vector".into());}
                    ymeans[id][component]+=y[component]/count;
                    for j in 0..9 {xmeans[id][component][j]+=a[component][j]/count;}
                }
                features.push((id,a,y));
            }
        }
        let mut rows=Vec::<[f64;9]>::new();
        let mut values=Vec::<f64>::new();
        for (id,features,fields) in &features {
            for k in 0..3 {
                rows.push(std::array::from_fn(|j|
                    features[k][j]-xmeans[*id][k][j]));
                values.push(fields[k]-ymeans[*id][k]);
            }
        }
        let n=rows.len();
        if n<36 {return Err("Too few independent PRE training field components".into());}
        // Twice-reorthogonalized modified Gram-Schmidt on 9 normalized
        // columns; never invert an unscaled 9x9 normal matrix.
        let mut colnorm=[0.0_f64;9];
        for j in 0..9 {
            colnorm[j]=rows.iter().map(|row|row[j]*row[j]).sum::<f64>().sqrt();
            if colnorm[j]<1e-12 {return Err("Near-zero dipole design column".into());}
        }
        let mut qs=Vec::<Vec<f64>>::new();
        let mut upper=[[0.0_f64;9];9];
        let mut min_qr_diag=1.0_f64;
        for j in 0..9 {
            let mut v=rows.iter().map(|row|row[j]/colnorm[j]).collect::<Vec<_>>();
            for _ in 0..2 {
                for k in 0..j {
                    let projection=qs[k].iter().zip(&v).map(|(q,z)|q*z).sum::<f64>();
                    upper[k][j]+=projection;
                    for i in 0..n {v[i]-=projection*qs[k][i];}
                }
            }
            let length=v.iter().map(|z|z*z).sum::<f64>().sqrt();
            min_qr_diag=min_qr_diag.min(length);
            if !length.is_finite() || length < 1e-6 {
                return Err(format!("PRE joint dipole design near-singular at column {j}: {length}"));
            }
            upper[j][j]=length;
            qs.push(v.iter().map(|z|z/length).collect());
        }
        let mut x=[0.0_f64;9];
        for j in (0..9).rev() {
            let rhs=qs[j].iter().zip(&values).map(|(q,y)|q*y).sum::<f64>();
            x[j]=(rhs-(j+1..9).map(|k|upper[j][k]*x[k]).sum::<f64>())/upper[j][j];
        }
        let moments=std::array::from_fn::<_,3,_>(|j|
            std::array::from_fn::<_,3,_>(|component|
                x[3*j+component]/colnorm[3*j+component]));
        let norms=std::array::from_fn::<_,3,_>(|j|dot(moments[j],moments[j]).sqrt());
        if norms.iter().any(|v|!v.is_finite() || *v<1e-6) {
            return Err("PRE joint dipole moment direction unobservable".into());
        }
        let axes=std::array::from_fn::<_,3,_>(|j|scale(moments[j],1.0/norms[j]));
        Ok((axes,norms,min_qr_diag))
    }

    fn nov06_checkerboard_training_masks(original:[u16;3],parity:u32)->Result<[u16;3],String> {
        if parity>1 {return Err("PRE axis checkerboard parity must be 0 or 1".into());}
        let mut out=[0_u16;3];
        for board in 0..3 {
            for index in 0..16 {
                // Hardware Board4: firmware index=4*column+row.
                if ((index/4+index%4)%2) as u32==parity {
                    out[board]|=original[board]&(1u16<<index);
                }
            }
            // The EXISTING frozen-cylinder strength fitter requires
            // at least 8 sensors on EVERY board. For the Nov06 raw0
            // 90%-guard mask, channel 13 removes one checkerboard
            // training site, leaving only 7. Restore the very first
            // valid complementary firmware index deterministically.
            // This rule is specified without looking at ANY field
            // value, CT B, or holdout error, and preserves >=7
            // original independent raw0 heldout sensors.
            for index in 0..16 {
                if out[board].count_ones()>=8 {break;}
                let bit=1_u16<<index;
                if original[board]&bit!=0 && out[board]&bit==0 {
                    out[board]|=bit;
                }
            }
            if out[board].count_ones()<8 ||
               (original[board]&!out[board]).count_ones()<4 {
                return Err(format!("PRE checkerboard train/holdout count insufficient raw{board}"));
            }
        }
        Ok(out)
    }

    /// Research diagnostic ONLY: reveal which raw board/sensor/CT-world field
    /// component drives a failed Nov12 PRE stationary calibration. This reports
    /// exactly the residual of the existing unchanged finite-cylinder model.
    /// Does not adjust/remap any sensor, shift the fitted pose or relax QC.
    fn nov12_pre_calibration_residual_audit(
        profile:&RigidProfile,
        pre:&[[[f64;3];16];3],
        bg:Option<&[[[f64;3];16];3]>,
        masks:[u16;3],
        strengths:[f64;3],
        offsets:[[f64;3];3],
    )->serde_json::Value {
        let mut model=profile.clone();
        for (m,s) in model.magnets.iter_mut().zip(strengths) {
            m.remanence_mt=s;
        }
        let sources=model.magnets.iter()
            .map(|m|quadrature(m,m.center_mm,m.axis)).collect::<Vec<_>>();
        let mut all_sse=0.0_f64;
        let mut all_n=0_usize;
        let mut boards=Vec::new();
        for board in &model.boards {
            let id=board.raw_board_id as usize;
            let mut sum=[0.0_f64;3];
            let mut sse=[0.0_f64;3];
            let mut counts=0_usize;
            let mut sensors=Vec::new();
            for idx in 0..16 {
                if masks[id]&(1_u16<<idx)==0 {continue;}
                let gain=board.sensor_gains.as_ref().map(|g|g[idx]).unwrap_or(1.0);
                let background=bg.map(|b|b[id][idx]).unwrap_or([0.0;3]);
                let measured=sub(
                    scale(mat_vec(board.raw_to_world,sub(pre[id][idx],background)),
                          1.0/gain),
                    offsets[id],
                );
                let pred=predict(board.sensors_mm[idx],&sources);
                let diff=sub(pred,measured);
                for axis in 0..3 {
                    sum[axis]+=diff[axis];
                    sse[axis]+=diff[axis]*diff[axis];
                    all_sse+=diff[axis]*diff[axis];
                    all_n+=1;
                }
                counts+=1;
                sensors.push(serde_json::json!({
                    "sensor_id":idx,
                    "measured_world_lps_mt":measured,
                    "predicted_world_lps_mt":pred,
                    "model_minus_measurement_world_lps_mt":diff,
                    "residual_norm_mt":dot(diff,diff).sqrt(),
                }));
            }
            let n=counts as f64;
            let means=sum.map(|v|v/n);
            boards.push(serde_json::json!({
                "raw_board_id":id,
                "component_count":counts*3,
                "sensors_used":counts,
                "rmse_mt":((sse.iter().sum::<f64>())/(3.0*n)).sqrt(),
                "axis_rmse_lps_mt":sse.map(|v|(v/n).sqrt()),
                "axis_mean_model_minus_observed_lps_mt":means,
                "axis_demeaned_rmse_mt":std::array::from_fn::<_,3,_>(|j|
                    (sse[j]/n-means[j]*means[j]).max(0.0).sqrt()),
                "per_firmware_sensor":sensors,
            }));
        }
        serde_json::json!({
            "format":"gk_nov12_pre_calibration_residual_audit_v1",
            "status":"DIAGNOSTIC_ONLY_QC_UNCHANGED",
            "calibration_world_component_rmse_mt":(all_sse/all_n as f64).sqrt(),
            "background_subtracted_as_recorded":bg.is_some(),
            "axis_convention":"CT LPS: not raw Bx/By/Bz",
            "only_PRE_CT_and_PRE_Hall_used":true,
            "sensor_reassignment_or_background_adjustment_performed":false,
            "boardwise":boards,
        })
    }

    /// Same frozen finite-cylinder amplitude/board-offset calibration for
    /// both CT-axis control and PRE-joint-axis candidate on PRE TRAIN sensors.
    /// Evaluation at zero CT PRE magnet pose uses heldout *original sensor
    /// sites* and never uses POST fields/CT to select a candidate.
    fn nov06_pre_axis_crosscheck(
        profile:&RigidProfile,
        pre:&[[[f64;3];16];3],
        bg:Option<&[[[f64;3];16];3]>,
        train:[u16;3],
        original_masks:[u16;3],
    )->Result<serde_json::Value,String> {
        let (strengths,offsets,train_rmse)=if let Some(background)=bg {
            let (mag,rmse)=fit_magnet_strengths_masked(profile,background,pre,train)?;
            (mag,[[0.0_f64;3];3],rmse)
        } else {
            fit_strengths_with_board_offsets_masked(profile,pre,train)?
        };
        let mut calibrated=profile.clone();
        for (m,scale) in calibrated.magnets.iter_mut().zip(strengths) {m.remanence_mt=scale;}
        for board in &mut calibrated.boards {
            board.background_mt=offsets[board.raw_board_id as usize];
        }
        let sources=calibrated.magnets.iter()
            .map(|m|quadrature(m,m.center_mm,m.axis)).collect::<Vec<_>>();
        let mut field_sse=[0.0_f64;3];
        let mut count=[0_usize;3];
        for board in &calibrated.boards {
            let id=board.raw_board_id as usize;
            for idx in 0..16 {
                if original_masks[id]&(1u16<<idx)==0 || train[id]&(1u16<<idx)!=0 {continue;}
                let gain=board.sensor_gains.as_ref().map(|g|g[idx]).unwrap_or(1.0);
                let background=bg.map(|x|x[id][idx]).unwrap_or([0.0;3]);
                let measured=sub(scale(mat_vec(
                    board.raw_to_world,sub(pre[id][idx],background)),1.0/gain),
                    board.background_mt);
                let modeled=predict(board.sensors_mm[idx],&sources);
                for axis in 0..3 {
                    field_sse[id]+=(modeled[axis]-measured[axis]).powi(2);
                    count[id]+=1;
                }
            }
        }
        let total=field_sse.iter().sum::<f64>();
        let n=count.iter().sum::<usize>();
        if n==0 {return Err("Empty PRE holdout".into());}
        Ok(serde_json::json!({
            "PRE_train_finite_cylinder_rmse_mt":train_rmse,
            "PRE_heldout_finite_cylinder_rmse_mt":(total/n as f64).sqrt(),
            "PRE_heldout_by_raw_board_rmse_mt":(0..3).map(|i|
                if count[i]>0 {Some((field_sse[i]/count[i] as f64).sqrt())}
                else {None}).collect::<Vec<_>>(),
            "PRE_heldout_sensor_counts_by_board":
                count.map(|n|n/3),
            "PRE_train_strengths_mt":strengths,
            "PRE_train_board_offsets_mt":offsets,
            "CT_POST_NOT_USED":true,
        }))
    }

    #[test]
    fn synthetic_joint_pre_dipole_axes_recover_three_signed_directions_with_offsets() {
        // Ground truth is generated only for a UNIT TEST, never the Nov06
        // experimental replay. The same fixed CT-like magnet centers, 4x4
        // sensor sites and board transforms are used in the inverse.
        let mut profile=RigidProfile::a1_reference().expect("A1 synthetic fixture geometry");
        for board in &mut profile.boards {
            board.sensor_gains=None;
            board.background_mt=[0.0;3];
        }
        let moments=[
            [12.0,-7.0,20.0],
            [-8.0,15.0,18.0],
            [10.0,13.0,-16.0],
        ];
        let biases=[[0.3,-0.2,0.6],[-0.4,0.1,0.2],[0.5,0.3,-0.1]];
        let mut raw=[[[0.0_f64;3];16];3];
        for board in &profile.boards {
            let id=board.raw_board_id as usize;
            let back=transpose(board.raw_to_world);
            for (index,site) in board.sensors_mm.iter().enumerate() {
                let mut field=biases[id];
                for (j,magnet) in profile.magnets.iter().enumerate() {
                    let r=sub(*site,magnet.center_mm);
                    let rs=dot(r,r);
                    let r3=rs*rs.sqrt();
                    let r5=r3*rs;
                    for component in 0..3 {
                        for d in 0..3 {
                            field[component]+=1000.0*(
                                3.0*r[component]*r[d]/r5-
                                if component==d {1.0/r3} else {0.0}
                            )*moments[j][d];
                        }
                    }
                }
                raw[id][index]=mat_vec(back,field);
            }
        }
        let valid=[0xffff_u16 & !(1u16<<13),0xffff_u16,0xffff_u16];
        let train=nov06_checkerboard_training_masks(valid,0).unwrap();
        let (axes,norms,qr)=nov06_joint_dipole_pre_axes(&profile,&raw,None,train).unwrap();
        assert!(qr>1e-6,"Joint PRE dipole design near-singular: {qr}");
        for j in 0..3 {
            let expected=scale(moments[j],1.0/dot(moments[j],moments[j]).sqrt());
            assert!(dot(expected,axes[j])>0.99999,
                "Dipole axis {j} should recover planted direction: {:?}",axes[j]);
            assert!((norms[j]-dot(moments[j],moments[j]).sqrt()).abs()<1e-5);
        }
    }

    #[test]
    fn synthetic_pre_axis_opposite_checkerboard_preserves_mask_and_fixed_overlap() {
        let valid=[0xffff_u16&!(1_u16<<13),0xffff_u16,0xffff_u16];
        let even=nov06_checkerboard_training_masks(valid,0).unwrap();
        let odd=nov06_checkerboard_training_masks(valid,1).unwrap();
        // Odd has exactly 8 on all boards; even has a predeclared
        // deterministic fallback because Board0 sensor13 was masked.
        assert_eq!(even[0].count_ones(),8);
        assert_eq!(odd[0].count_ones(),8);
        for board in 0..3 {
            assert_eq!(even[board]&!valid[board],0);
            assert_eq!(odd[board]&!valid[board],0);
            assert_eq!((valid[board]&!odd[board]).count_ones(),
                valid[board].count_ones()-8);
            assert_eq!((valid[board]&!even[board]).count_ones(),
                valid[board].count_ones()-8);
        }
        assert_eq!(even[0]&odd[0],1_u16<<1,
            "Only fixed Board0 sensor1 is shared by opposite training folds");
        assert!(nov06_checkerboard_training_masks(valid,2).is_err());
    }

    #[test]
    fn synthetic_pre_heldout_field_check_never_uses_train_sites_as_test() {
        let mut profile=RigidProfile::a1_reference().unwrap();
        for board in &mut profile.boards {
            board.sensor_gains=None;
            board.background_mt=[0.0;3];
        }
        let sources=profile.magnets.iter().map(|m|
            quadrature(m,m.center_mm,m.axis)).collect::<Vec<_>>();
        let mut raw=[[[0.0_f64;3];16];3];
        for board in &profile.boards {
            let id=board.raw_board_id as usize;
            let back=transpose(board.raw_to_world);
            let nuisance=scale([1.0,-1.0,0.6],id as f64+1.0);
            for (i,site) in board.sensors_mm.iter().enumerate() {
                raw[id][i]=mat_vec(back,add(predict(*site,&sources),nuisance));
            }
        }
        let valid=[0xffff_u16&!(1u16<<13),0xffff,0xffff];
        let train=nov06_checkerboard_training_masks(valid,0).unwrap();
        for i in 0..3 {
            assert_eq!(train[i]&!valid[i],0);
            assert_eq!(train[i]&(valid[i]&!train[i]),0);
        }
        let diagnostic=nov06_pre_axis_crosscheck(&profile,&raw,None,train,valid).unwrap();
        let heldout=diagnostic["PRE_heldout_finite_cylinder_rmse_mt"]
            .as_f64().unwrap();
        assert!(heldout<1e-7,
            "Original frozen cylinders must predict independent PRE sensor sites: {heldout}");
        assert_eq!(diagnostic["CT_POST_NOT_USED"],serde_json::json!(true));
        let mut insufficient=valid;
        insufficient[0]=0x0001;
        assert!(nov06_checkerboard_training_masks(insufficient,0).is_err());
    }

    #[test]
    fn signed_strength_recovery_from_synthetic_stationary_fields() {
        let mut profile = RigidProfile::a1_reference().unwrap();
        let truth = [1250.0, -1370.0, 1410.0];
        for (i, m) in profile.magnets.iter_mut().enumerate() {
            m.remanence_mt = truth[i];
        }
        let mut background = [[[0.0;3];16];3];
        let mut measured = background;
        // predict expects one quadrature-source Vec per magnet, not an
        // extra Vec wrapper (the production strength fitter wraps each
        // magnet separately because it calls predict once per magnet).
        let src: Vec<_> = profile.magnets.iter()
            .map(|m| quadrature(m, m.center_mm, m.axis))
            .collect();
        for board in &mut profile.boards {
            board.background_mt = [0.0;3];
            board.sensor_gains = None;
            for (i, point) in board.sensors_mm.iter().enumerate() {
                let world = predict(*point, &src);
                let rotation = board.raw_to_world;
                let raw = [
                    rotation[0][0]*world[0]+rotation[1][0]*world[1]+rotation[2][0]*world[2],
                    rotation[0][1]*world[0]+rotation[1][1]*world[1]+rotation[2][1]*world[2],
                    rotation[0][2]*world[0]+rotation[1][2]*world[1]+rotation[2][2]*world[2],
                ];
                measured[board.raw_board_id as usize][i] = raw;
            }
        }
        let (estimated, rmse) = fit_magnet_strengths(&profile,&background,&measured).unwrap();
        for j in 0..3 {
            assert!((estimated[j]-truth[j]).abs()<1e-4);
        }
        assert!(rmse<1e-8, "calibration RMSE {rmse}");
        background[0][0][0]=f64::NAN;
        assert!(fit_magnet_strengths(&profile,&background,&measured).is_err());
    }

    /// Reconstruct CT registration and fit strengths using ONLY the GK app's
    /// own exported calibration-input JSON. No manually authored profile.
    /// This remains an experimental screening measurement, not HDMM validation.
    #[test]
    fn experimental_gk_automatic_ct_replay_from_export() {
        let Ok(path)=std::env::var("GK_CALIBRATION_INPUTS") else { return; };
        let input:serde_json::Value=serde_json::from_str(
            &std::fs::read_to_string(&path).expect("Read exported GK calibration JSON"))
            .expect("Parse calibration JSON");
        assert_eq!(input["format"],"gk_experiment_calibration_inputs_v1");
        let detector=input["detector_replay"].to_string();
        let geometry=crate::cbct_geometry::CbctGeometry::from_detector_json(
            &detector, "exported_gk_scan".into(), "exported_gk_qc".into())
            .expect("Reconstruct CT geometry from exported candidate");
        let approved_cad=input["cad_mapping_approved_in_session"].as_bool()==Some(true)
            && input["cad_mapping_review_preview"].as_str()
                .is_some_and(|s|s.contains("HUMAN REVIEW REQUIRED"));
        let registration=if approved_cad {
            geometry.register_ct_boards_v2_with_reviewed_cad()
        } else {
            geometry.register_ct_boards_v2()
        }.expect("Reviewed CT-to-v2 firmware indices/JST geometry");
        for board in &registration {
            println!("{} raw{}: CT grid RMS {:.3} mm, JST proxy {:.3} mm",
                board.detection_name, board.raw_board_id,
                board.geometric_rms_mm, board.jst_proxy_offset_mm);
        }
        let profile=if approved_cad {
            geometry.experimental_candidate_profile_with_reviewed_cad()
        } else {
            geometry.experimental_candidate_profile()
        }.expect("Build geometry candidate from explicitly reviewed CT registration");
        let background:[[[f64;3];16];3]=serde_json::from_value(
            input["background_raw_mt"].clone()).expect("48 background vectors");
        let stationary:[[[f64;3];16];3]=serde_json::from_value(
            input["stationary_raw_mt"].clone()).expect("48 stationary vectors");
        let (strengths,rmse)=fit_magnet_strengths(&profile,&background,&stationary)
            .expect("Signed magnet-strength calibration from CT and Hall fields");
        println!("EXPERIMENTAL automatic GK CT calibration, not HDMM-validated:");
        println!("  CT mapping source: {}",
            if approved_cad {"EXPLICITLY REVIEWED KiCad/JST PRIOR (NOT CT-detected connectors)"}
            else {"CT-detected PCB centroid/JST proxy"});
        println!("  signed strengths [mT]: {strengths:?}; stationary RMSE [mT]: {rmse:.6}");
        println!("  preliminary QC: {}, expected |M| 300..2200 mT and RMSE <= 0.50 mT",
            if strengths.iter().all(|x|x.abs()>=300.0 && x.abs()<=2200.0) && rmse<=0.5
                {"PASS (experimental only)"} else {"REVIEW REQUIRED"});
        assert!(rmse.is_finite());
    }

    /// Optional real-data diagnostic; never runs unless both paths are supplied.
    /// The geometry profile must have independently registered CT chip indices
    /// and raw Hall axes. These measurements are for analysis, NOT activation.
    #[test]
    fn experimental_gk_stationary_calibration_from_export() {
        let Ok(inputs_path) = std::env::var("GK_CALIBRATION_INPUTS") else { return; };
        let profile_path = std::env::var("GK_REGISTERED_GEOMETRY")
            .expect("Set GK_REGISTERED_GEOMETRY to a reviewed, firmware-indexed RigidProfile JSON");
        let inputs: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&inputs_path).expect("Read GK inputs"))
            .expect("Parse GK inputs");
        assert_eq!(inputs["format"], "gk_experiment_calibration_inputs_v1");
        assert_eq!(inputs["sensor_fields_order"], "raw_firmware_index_0_to_15");
        let background: [[[f64; 3]; 16]; 3] = serde_json::from_value(
            inputs["background_raw_mt"].clone()).expect("48 background vectors");
        let reference: [[[f64; 3]; 16]; 3] = serde_json::from_value(
            inputs["stationary_raw_mt"].clone()).expect("48 reference vectors");
        let profile = RigidProfile::from_json(
            &std::fs::read_to_string(&profile_path).expect("Read registered CT geometry"))
            .expect("Validated registered CT geometry");
        let (strengths, rmse) = fit_magnet_strengths(&profile, &background, &reference)
            .expect("Experimental signed-strength fit");
        println!("EXPERIMENTAL GK STATIONARY CALIBRATION (NOT A VALIDATED TRACKING PROFILE)");
        println!("signed strengths [mT]: {strengths:?}; field RMSE [mT]: {rmse:.6}");
        assert!(strengths.iter().all(|x|x.is_finite()) && rmse.is_finite());
    }

    /// The complete October30 GK recorded Hall NPZ->JSON replay, using exactly
    /// this app's RigidLiveFit receive_frame -> RigidFitJob::run ->
    /// apply_completion path. All private sensor frames and CT coordinates
    /// remain on the user's machine; only scalar results are saved.
    ///
    /// Opt-in env:
    /// GK_OCT30_REPLAY_IN, GK_OCT30_PRIMARY_PRE, GK_OCT30_SUMMARY_OUT.
    /// GK_OCT30_HYBRID_PRE is optional: registration failure is reported and
    /// does not block the original KiCad-based control.
    #[test]
    fn experimental_oct30_recorded_gk_motion_time_series_replay() {
        use serde::Deserialize;
        use std::path::Path;
        #[derive(Deserialize)]
        struct Frame {
            board_id:u16, frame_id:u32, base_time_us:u64, sensor_mask:u16,
            offsets_us:[u16;16], fields_ut:[[f64;3];16],
        }
        #[derive(Deserialize)]
        struct ChannelMask {board_id:u16, sensor_indices:Vec<usize>, valid_mask:u16}
        #[derive(Deserialize)]
        struct Truth {
            rotvec_rad:[f64;3], centroid_translation_lps_mm:[f64;3],
            angle_deg:f64, centroid_displacement_mm:f64,
        }
        #[derive(Deserialize)]
        struct Recorded {
            format:String,frame_count:usize,frame_counts_by_board:[usize;3],
            calibration_stationary_raw_mt:[[[f64;3];16];3],
            #[serde(default)]
            calibration_background_raw_mt:Option<[[[f64;3];16];3]>,
            excluded_channels:Vec<ChannelMask>,
            ct_reference:Truth, frames:Vec<Frame>,
        }
        let Ok(path)=std::env::var("GK_OCT30_REPLAY_IN") else {return};
        let pre=std::env::var("GK_OCT30_PRIMARY_PRE")
            .expect("GK_OCT30_PRIMARY_PRE must be original same-scan optimized+KiCad CT JSON");
        let out=std::env::var("GK_OCT30_SUMMARY_OUT")
            .expect("GK_OCT30_SUMMARY_OUT must be a new local path outside Git");
        assert!(!Path::new(&out).exists(),"Refusing overwrite of existing GK analysis report");
        let data:Recorded=serde_json::from_str(&std::fs::read_to_string(&path)
            .expect("Read PRIVATE recorded three-board Hall frames"))
            .expect("Parse private GK recorded frames");
        assert_eq!(data.format,"gk_oct30_private_hall_replay_frames_v1");
        assert_eq!(data.frame_counts_by_board,[1382;3]);
        assert_eq!(data.frame_count,4146);
        assert_eq!(data.frames.len(),4146);
        assert!(data.ct_reference.angle_deg>0.1 && data.ct_reference.angle_deg<15.0);
        assert!(data.ct_reference.centroid_displacement_mm>0.05
                && data.ct_reference.centroid_displacement_mm<20.0);
        let mut masks=[0_u16;3];
        assert_eq!(data.excluded_channels.len(),3);
        for (b,entry) in data.excluded_channels.iter().enumerate() {
            assert_eq!(entry.board_id as usize,b);
            assert!(entry.valid_mask.count_ones()>=8);
            for &i in &entry.sensor_indices {
                assert!(i<16 && entry.valid_mask&(1<<i)==0);
            }
            masks[b]=entry.valid_mask;
        }
        let ct_input=std::fs::read_to_string(&pre).expect("Read primary pre CT detector JSON");
        let geom=crate::cbct_geometry::CbctGeometry::from_detector_json(
            &ct_input,"oct30_pre".into(),"oct30_qc".into())
            .expect("Primary CT import");
        let baseline_mapping=geom.register_ct_boards_v2_with_reviewed_cad()
            .expect("Original KiCad CT-to-firmware registration");
        let baseline=geom.experimental_candidate_profile_with_reviewed_cad()
            .expect("Primary KiCad-reviewed experimental profile");

        let stride=std::env::var("GK_OCT30_FIT_STRIDE").ok()
            .map(|v|v.parse::<u32>().expect("GK_OCT30_FIT_STRIDE integer"))
            .unwrap_or(10);
        assert!((1..=100).contains(&stride),"Fit stride must be 1..100");

        // Report comparison of physical transforms; a matching angle magnitude
        // alone is NOT an accurate 6-DOF motion fit.
        fn pose_delta(first:[f64;6],last:[f64;6],truth:&Truth)
            -> serde_json::Value
        {
            let trans=[
                last[0]-first[0],last[1]-first[1],last[2]-first[2],
            ];
            let initial=rodrigues([first[3],first[4],first[5]]);
            let final_r=rodrigues([last[3],last[4],last[5]]);
            let relative=mul_matrix(final_r,transpose(initial));
            let tr=relative[0][0]+relative[1][1]+relative[2][2];
            let angle=(((tr-1.0)/2.0).clamp(-1.0,1.0)).acos()*RAD_TO_DEG;
            let ct_r=rodrigues(truth.rotvec_rad);
            let mismatch=mul_matrix(relative,transpose(ct_r));
            let mismatch_angle=(((mismatch[0][0]+mismatch[1][1]+mismatch[2][2]-1.0)/2.0)
                .clamp(-1.0,1.0)).acos()*RAD_TO_DEG;
            let shift_norm=dot(trans,trans).sqrt();
            let vector_err=sub(trans,truth.centroid_translation_lps_mm);
            serde_json::json!({
                "translation_lps_mm":trans,
                "translation_magnitude_mm":shift_norm,
                "translation_vector_error_vs_CT_mm":dot(vector_err,vector_err).sqrt(),
                "rotation_angle_deg":angle,
                "rotation_geodesic_error_vs_CT_deg":mismatch_angle,
                "rotation_angle_magnitude_error_vs_CT_deg":
                    (angle-truth.angle_deg).abs(),
                "translation_magnitude_error_vs_CT_mm":
                    (shift_norm-truth.centroid_displacement_mm).abs(),
                "rotation_reference_origin":"PRE magnet centroid; initial fitted pose is subtracted",
            })
        }
        fn med_pose(p:&[[f64;6]]) -> [f64;6] {
            std::array::from_fn(|i|{
                let mut v=p.iter().map(|x|x[i]).collect::<Vec<_>>();
                v.sort_by(f64::total_cmp);
                if v.len()%2==0 {(v[v.len()/2-1]+v[v.len()/2])*0.5}
                else {v[v.len()/2]}
            })
        }
        fn one_arm(
            name:&str,mut profile:RigidProfile,data:&Recorded,masks:[u16;3],
            stride:u32,trajectory:&mut Vec<serde_json::Value>
        )->serde_json::Value {
            // Reuse actual original no-magnet background if provided.
            // Otherwise match the app's explicit lower-confidence
            // per-board-constant nuisance-field calibration.
            let with_background=data.calibration_background_raw_mt.is_some();
            let fitted=if let Some(bg)=data.calibration_background_raw_mt.as_ref() {
                fit_magnet_strengths(
                    &profile,bg,&data.calibration_stationary_raw_mt)
                    .map(|(s,r)|(s,[[0.0;3];3],r))
            } else {
                fit_strengths_with_board_offsets(
                    &profile,&data.calibration_stationary_raw_mt)
            };
            let (strengths,offsets,calibration_rmse)=match fitted {
                Ok(v)=>v,
                Err(e)=>return serde_json::json!({
                    "arm":name,"status":"stationary_calibration_failed",
                    "background_measured":with_background,
                    "reason":e}),
            };
            for (m,s) in profile.magnets.iter_mut().zip(strengths) {
                m.remanence_mt=s;
            }
            for b in &mut profile.boards {
                b.background_mt=offsets[b.raw_board_id as usize];
            }
            let plausible=strengths.iter().all(|s|s.abs()>=300.0 && s.abs()<=2200.0);
            let acceptable=plausible && calibration_rmse<=profile.max_rmse_mt;
            let max_rmse=profile.max_rmse_mt;
            let mut fit=RigidLiveFit::default();
            fit.set_experimental_gk_profile(
                profile,data.calibration_background_raw_mt);
            fit.set_presence(BoardPresence {board_mask:0b111,sensor_masks:masks});
            let mut accepted=Vec::<(f64,[f64;6],f64,usize)>::new();
            let mut attempts=0;
            let mut fail_solver=0;
            for source in &data.frames {
                let mut frame=BoardFrame::default();
                frame.board_id=source.board_id;
                frame.frame_id=source.frame_id;
                frame.base_time_us=source.base_time_us;
                frame.sensor_mask=source.sensor_mask;
                for i in 0..16 {
                    frame.samples[i].bx_ut=source.fields_ut[i][0] as f32;
                    frame.samples[i].by_ut=source.fields_ut[i][1] as f32;
                    frame.samples[i].bz_ut=source.fields_ut[i][2] as f32;
                    frame.samples[i].time_offset_us=source.offsets_us[i];
                }
                // Ingest EVERY frame, but dispatch finite-cylinder fits at
                // a fixed, documented stride. This is offline subsampling,
                // NOT an assertion about achieved live frame rate.
                let Some(job)=fit.receive_frame(
                    &frame,source.frame_id%stride==0) else {continue};
                attempts+=1;
                let completed=job.run();
                let when=completed.time_us as f64/1e6;
                let elapsed=completed.elapsed_ms;
                let solved=completed.result.clone();
                let old_rejected=fit.summary().rejected;
                if solved.is_none(){fail_solver+=1;}
                fit.apply_completion(completed);
                let summary=fit.summary();
                let ok=summary.rejected==old_rejected;
                let (pose,rmse,count)=solved.map_or((None,None,None),
                    |v|(Some(v.pose),Some(v.rmse_mt),Some(v.sensor_count)));
                if ok {
                    if let (Some(p),Some(r),Some(n))=(pose,rmse,count) {
                        accepted.push((when,p,r,n));
                    }
                }
                trajectory.push(serde_json::json!({
                    "arm":name,"t_s":when,"accepted":ok,
                    "pose_mm_rad":pose,"rmse_mt":rmse,"sensor_count":count,
                    "solver_ms":elapsed,
                }));
            }
            let duration=data.frames.iter().map(|f|f.base_time_us)
                .max().unwrap_or(0) as f64/1e6;
            let pre=accepted.iter().filter(|(t,_,_,_)|
                *t>=1.0 && *t<=4.5).map(|(_,p,_,_)|*p).collect::<Vec<_>>();
            let post=accepted.iter().filter(|(t,_,_,_)|
                *t>=duration-8.0).map(|(_,p,_,_)|*p).collect::<Vec<_>>();
            let comparison=if pre.len()>=3 && post.len()>=3 {
                pose_delta(med_pose(&pre),med_pose(&post),&data.ct_reference)
            } else {
                serde_json::json!({"status":"insufficient_accepted_pre_or_post_plateau_fits",
                    "pre_fit_count":pre.len(),"post_fit_count":post.len()})
            };
            let rms=accepted.iter().map(|(_,_,r,_)|*r).collect::<Vec<_>>();
            let mean_rmse=if rms.is_empty(){None}else {
                Some(rms.iter().sum::<f64>()/rms.len() as f64)};
            serde_json::json!({
                "arm":name,
                "status":if acceptable {"research_replay_calibration_QC_pass"}
                    else {"research_replay_calibration_QC_FAILED_not_activated"},
                "calibration_source":if with_background {
                    "app fit_magnet_strengths with original measured raw sensor background"
                } else {
                    "app fit_strengths_with_board_offsets; no measured raw sensor background"
                },
                "measured_background_used":with_background,
                "signed_remanences_mt":strengths,
                "stationary_rmse_mt":calibration_rmse,
                "calibration_gate_max_rmse_mt":max_rmse,
                "calibration_strengths_plausible":plausible,
                "calibration_QC_pass":acceptable,
                "live_fitting_activated":false,
                "fit_stride_per_board_frame":stride,
                "all_raw_frames_ingested":true,
                "fit_attempts":attempts,
                "solver_failed_count":fail_solver,
                "accepted_fits":accepted.len(),
                "rejected_fits":fit.summary().rejected,
                "mean_accepted_pose_rmse_mt":mean_rmse,
                "pre_accepted_count":pre.len(),"post_accepted_count":post.len(),
                "rigid_motion_vs_CT":comparison
            })
        }

        let mut trajectory=Vec::new();
        let mut results=vec![one_arm(
            "A_original_CT_KiCad_prior",baseline,&data,masks,stride,&mut trajectory)];
        if let Ok(optional)=std::env::var("GK_OCT30_HYBRID_PRE") {
            let candidate=std::fs::read_to_string(&optional)
                .expect("Read hybrid PCB-only pre geometry");
            let check=crate::cbct_geometry::CbctGeometry::from_detector_json(
                &candidate,"oct30_pre".into(),"oct30_qc".into())
                .expect("Parse hybrid PCB-only geometry");
            // Registered CT measurements and the Hall chips are held fixed.
            assert_eq!(geom.magnets.len(),check.magnets.len());
            for (a,b) in geom.magnets.iter().zip(&check.magnets) {
                assert_eq!(a.center_lps_mm,b.center_lps_mm);
                assert_eq!(a.unsigned_axis_lps,b.unsigned_axis_lps);
            }
            for a in &geom.arrays {
                let b=check.arrays.iter().find(|b|b.name==a.name)
                    .expect("Hybrid missing board");
                assert_eq!(a.detected_chip_positions_lps_mm,b.detected_chip_positions_lps_mm);
                assert_eq!(a.chip_face_normal_lps,b.chip_face_normal_lps);
            }
            match check.register_ct_boards_v2() {
                Ok(registration) if registration.iter().all(|b| {
                    baseline_mapping.iter().any(|a|
                        a.raw_board_id==b.raw_board_id &&
                        a.firmware_to_detector==b.firmware_to_detector)
                })=>{
                    match check.experimental_candidate_profile() {
                        Ok(profile)=>results.push(one_arm(
                            "B_hybrid_superior_PCB_only",profile,
                            &data,masks,stride,&mut trajectory)),
                        Err(error)=>results.push(serde_json::json!({
                            "arm":"B_hybrid_superior_PCB_only",
                            "status":"hybrid_profile_construction_failed",
                            "error":error
                        })),
                    }
                }
                Ok(_)=>results.push(serde_json::json!({
                    "arm":"B_hybrid_superior_PCB_only",
                    "status":"firmware_sensor_correspondence_changed_REJECTED",
                    "reason":"Do not compare changed channel indices against baseline A",
                })),
                Err(error)=>results.push(serde_json::json!({
                    "arm":"B_hybrid_superior_PCB_only",
                    "status":"CT_to_firmware_registration_failed_do_NOT_relax_gate",
                    "error":error,
                })),
            }
        }
        let summary=serde_json::json!({
            "format":"gk_oct30_rust_recorded_motion_replay_summary_v1",
            "status":"RESEARCH_ONLY_NOT_VALIDATED_LIVE_GK_TRACKING",
            "source":"original 1382/board Oct30 Hall recording + independently registered CT pre/post",
            "ct_reference":{
                "rotation_vector_rad":data.ct_reference.rotvec_rad,
                "angle_deg":data.ct_reference.angle_deg,
                "magnet_centroid_translation_lps_mm":data.ct_reference.centroid_translation_lps_mm,
                "magnet_centroid_displacement_mm":data.ct_reference.centroid_displacement_mm,
            },
            "frame_count":data.frame_count,
            "sensor_exclusions":data.excluded_channels.iter()
                .map(|e|serde_json::json!({
                    "board_id":e.board_id,"sensor_indices":e.sensor_indices,
                    "valid_mask":e.valid_mask})).collect::<Vec<_>>(),
            "arms":results,
            "warnings":[
                "The movement NPZ has no no-magnet background; a separate matched original MLXBF002 background may be supplied, otherwise board-offset calibration is lower confidence.",
                "Magnet polarity and signed Hall-axis mapping remain experimental.",
                "Sensor gain/wrap state unavailable; predeclared channels are excluded, never unwrapped.",
                "Pre/post CT reference is one movement only. No intermediate CT ground truth.",
                "Finite-cylinder Rust model differs from earlier Python point-dipole differential fit.",
                "All recorded frames are ingested, but finite-cylinder solve is attempted only at fixed stride.",
                "Calibration or tracking acceptance must not be inferred from research replay alone."
            ]
        });
        let output=std::path::PathBuf::from(&out);
        if let Some(dir)=output.parent(){std::fs::create_dir_all(dir)
            .expect("Create local GK summary directory");}
        std::fs::write(&output,serde_json::to_string_pretty(&summary).unwrap()+"\n")
            .expect("Write sanitized scalar GK motion summary");
        if let Ok(traj_path)=std::env::var("GK_OCT30_TRAJECTORY_OUT") {
            assert!(!Path::new(&traj_path).exists(),"Refuse overwrite of trajectory file");
            let file=std::path::PathBuf::from(traj_path);
            if let Some(dir)=file.parent(){std::fs::create_dir_all(dir).unwrap();}
            std::fs::write(file,serde_json::to_string_pretty(&trajectory).unwrap()+"\n")
                .expect("Write private time-resolved pose trajectory");
        }
        println!("GK Oct30 recorded motion -> {}\n{}",
            out,serde_json::to_string_pretty(&summary).unwrap());
    }

    /// Nov06 strictly offline stationary-pre / stationary-post experiment.
    ///
    /// Reuses exactly the magnetic finite-cylinder solver and fixed strength
    /// calibration used in live fitting; intentionally receives NO middle
    /// movement frames, because Nov06 board0 raw components wrap ~65–73s.
    /// No live-tracking settings are changed; no result is clinical accuracy.
    #[test]
    fn experimental_gk_nov06_endpoint_only_finite_cylinder_replay() {
        use serde::Deserialize;
        use std::path::Path;
        #[derive(Deserialize)]
        struct Frame {
            board_id:u16, frame_id:u32, base_time_us:u64, sensor_mask:u16,
            offsets_us:[u16;16], fields_ut:[[f64;3];16],
        }
        #[derive(Deserialize)]
        struct Mask {board_id:u16, valid_mask:u16, sensor_indices:Vec<usize>}
        #[derive(Deserialize)]
        struct Truth {
            rotvec_rad:[f64;3], centroid_translation_lps_mm:[f64;3],
            angle_deg:f64, centroid_displacement_mm:f64,
        }
        #[derive(Deserialize)]
        struct BbReference {
            bb_pre_lps_mm:[f64;3],bb_delta_pre_lps_mm:[f64;3],
            bb_displacement_mm:f64, manual_review_completed:bool,
        }
        #[derive(Deserialize)]
        struct Data {
            format:String,status:String,frame_count:usize,
            frame_counts_by_board:[usize;3],
            source_frame_counts_by_board:[usize;3],
            time_duration_s:f64,
            stationary_window_s:[f64;2],
            final_window_last_s:f64,
            calibration_stationary_raw_mt:[[[f64;3];16];3],
            calibration_background_raw_mt:Option<[[[f64;3];16];3]>,
            endpoint_masks:Vec<Mask>,
            #[serde(default)]
            endpoint_range_guard: Option<serde_json::Value>,
            #[serde(default)]
            full_record_qc:Option<serde_json::Value>,
            ct_reference:Truth,ct_bb_reference:BbReference,
            #[serde(default)]
            ct_point_kind:String,
            frames:Vec<Frame>,
        }
        // The November 12 two-interval study reuses exactly the November 6
        // finite-cylinder solver/holdout/QC code. New variable aliases and
        // study labels keep the older replay byte-for-byte compatible.
        let nov12=std::env::var("GK_NOV12_ENDPOINT_REPLAY_IN").ok();
        let source=match nov12.as_ref() {
            Some(path)=>path.clone(),
            None=>match std::env::var("GK_NOV06_ENDPOINT_REPLAY_IN") {
                Ok(path)=>path,Err(_)=>return
            }
        };
        let study=if nov12.is_some() {"GK_20261112"}else{"GK_20261106"};
        let pre_path=if nov12.is_some() {
            std::env::var("GK_NOV12_PRE_CT")
                .expect("Set GK_NOV12_PRE_CT to the matching B or C detector JSON")
        } else {
            std::env::var("GK_NOV06_PRE_CT")
                .expect("GK_NOV06_PRE_CT must name the SAME Nov06 A detector JSON")
        };
        let summary_path=if nov12.is_some() {
            std::env::var("GK_NOV12_ENDPOINT_SUMMARY_OUT")
                .expect("Set GK_NOV12_ENDPOINT_SUMMARY_OUT to a NEW local private report")
        } else {
            std::env::var("GK_NOV06_ENDPOINT_SUMMARY_OUT")
                .expect("GK_NOV06_ENDPOINT_SUMMARY_OUT must be a NEW private report")
        };
        assert!(!Path::new(&summary_path).exists(),"Refusing to overwrite Nov06 endpoint report");
        let data:Data=serde_json::from_str(
            &std::fs::read_to_string(&source).expect("Read PRIVATE Nov06 plateau replay")
        ).expect("Parse Nov06 plateau replay");
        let is_motion=data.format=="gk_nov06_private_motion_replay_v1";
        if is_motion {
            assert_eq!(data.status,"RESEARCH_ONLY_DYNAMIC_MASK_NOT_VALIDATED_FIELD_BRANCH");
            assert!(data.full_record_qc.is_some(),"Full-motion mask provenance required");
            assert!(data.frame_count>1000,"Expected original full-run frames");
        } else {
            assert_eq!(data.format,"gk_nov06_private_endpoint_replay_v1");
            assert_eq!(data.status,"RESEARCH_ONLY_PRELIMINARY_ENDPOINT_FIT");
            assert!(data.full_record_qc.is_none());
        }
        // Optional read-only boardwise field residual audit. It reports
        // the field cost of an independently CT-imposed rigid endpoint
        // against the exact same calibrated Hall measurements and model.
        // No CT pose is used as a solver seed or fitting target.
        let pressure_path=if nov12.is_some() {
            std::env::var("GK_NOV12_BOARD_PRESSURE_OUT").ok()
        } else {std::env::var("GK_NOV06_BOARD_PRESSURE_OUT").ok()};
        // No switch is set for the published original CT-axis control.
        // The PRE-only candidate is an OPTIONAL, separate-source replay
        // that must use NEW output paths and keeps POST CT evaluation only.
        let axis_mode=std::env::var(if nov12.is_some() {
            "GK_NOV12_PRE_AXIS_MODE"
        } else {"GK_NOV06_PRE_AXIS_MODE"}).unwrap_or_default();
        assert!(axis_mode.is_empty() || axis_mode=="joint_dipole",
            "GK_NOV06_PRE_AXIS_MODE must be blank or joint_dipole");
        let fold=std::env::var(if nov12.is_some() {
            "GK_NOV12_PRE_AXIS_FOLD"
        } else {"GK_NOV06_PRE_AXIS_FOLD"}).unwrap_or_else(|_|"even".into());
        assert!(fold=="even" || fold=="odd",
            "GK_NOV06_PRE_AXIS_FOLD must be even or odd");
        assert!(axis_mode=="joint_dipole" || fold=="even",
            "Alternate PRE fold only supported for joint_dipole axis candidate");
        if let Some(path)=pressure_path.as_ref() {
            assert!(!Path::new(path).exists(),
                "Refuse overwrite of Nov06 private board-pressure diagnostic");
        }
        let motion_path=if is_motion {
            let path=std::env::var(if nov12.is_some() {
                "GK_NOV12_MOTION_POSES_OUT"
            } else {"GK_NOV06_MOTION_POSES_OUT"})
                .expect("Full-motion replay needs a NEW private MOTION_POSES_OUT file");
            assert!(!Path::new(&path).exists(),"Refusing to overwrite fitted private motion poses");
            Some(path)
        } else {None};
        assert_eq!(data.frames.len(),data.frame_count);
        assert_eq!(data.frame_counts_by_board.iter().sum::<usize>(),data.frame_count);
        assert_eq!(data.endpoint_masks.len(),3);
        assert_eq!(data.stationary_window_s,[1.0,4.5],
            "Do not tune pre plateau to the measured CT endpoint");
        assert_eq!(data.final_window_last_s,8.0,
            "Do not change final plateau to optimize agreement");
        assert!(data.time_duration_s>20.0 && data.time_duration_s<3600.0);
        assert!(data.source_frame_counts_by_board.iter().all(|n|*n>100));
        assert!(!data.ct_bb_reference.manual_review_completed,
            "Source CT is detector-derived: never claim automatic visual approval");
        assert!((0.05..20.0).contains(&data.ct_reference.centroid_displacement_mm));
        assert!((0.05..15.0).contains(&data.ct_reference.angle_deg));
        let mut masks=[0_u16;3];
        for (idx,m) in data.endpoint_masks.iter().enumerate() {
            assert_eq!(m.board_id as usize,idx);
            assert!(m.valid_mask.count_ones()>=8);
            for &sensor in &m.sensor_indices {
                assert!(sensor<16 && m.valid_mask&(1<<sensor)==0);
            }
            masks[idx]=m.valid_mask;
        }
        for frame in &data.frames {
            let t=frame.base_time_us as f64/1e6;
            assert!(is_motion || t<=data.stationary_window_s[1]+0.1 ||
                    t>=data.time_duration_s-data.final_window_last_s-0.1,
                "Mid-motion frames forbidden in unchanged endpoint baseline");
            if is_motion {
                assert!((frame.board_id as usize)<3);
                assert_eq!(frame.sensor_mask & !masks[frame.board_id as usize],0,
                    "Per-frame mask cannot reinstate a baseline-excluded channel");
            } else {
                assert_eq!(frame.sensor_mask,0xffff);
            }
        }
        let geom=crate::cbct_geometry::CbctGeometry::from_detector_json(
            &std::fs::read_to_string(&pre_path).expect("Read Nov06 A detector JSON"),
            "GK Nov06 A".into(),"pre-CT review".into()
        ).expect("Parse Nov06 source CT geometry (not approved)");
        // Prefer the same physically constrained board orientation/JST prior
        // used for the successful Oct30 experimental A arm. If its provenance
        // or CT-to-firmware checks fail, report that blockage, not a fallback
        // to a differently mapped geometry.
        let hypothetical_thin = nov12.is_some() &&
            std::env::var("GK_NOV12_HYPOTHETICAL_THIN_SUPERIOR").ok().as_deref() == Some("1");
        let profile=if hypothetical_thin {
            geom.experimental_nov12_all_thin_profile_with_reviewed_cad()
        } else {
            geom.experimental_candidate_profile_with_reviewed_cad()
        };
        let mut summary=serde_json::json!({
            "format":if is_motion {
                "gk_nov06_finite_cylinder_motion_diagnostic_v1"
            } else {"gk_nov06_finite_cylinder_endpoint_preliminary_v1"},
            "status":"RESEARCH_ONLY_NOT_VALIDATED_LIVE_GK_TRACKING",
            "experiment":study,
            "superior_geometry_hypothesis":if hypothetical_thin {
                "HYPOTHETICAL_7.9375_X_3.175_MM_NOT_PHYSICALLY_VERIFIED"
            } else {"ORIGINAL_7.9375_X_6.35_MM"},
            "ct_reference_point_kind":if data.ct_point_kind.is_empty() {
                "GLASS_BB_NOV06" } else {data.ct_point_kind.as_str()},
            "reference_point_is_not_optically_verified":nov12.is_some(),
            "window_source":"PRE 1.0..4.5 s and POST final 8 s only; middle frames omitted",
            "source_frame_count":data.source_frame_counts_by_board,
            "endpoint_frame_count":data.frame_counts_by_board,
            "source_detector_approved":false,
            "physical_post_ct_matches_final_plateau":false,
            "hdmm_clock_and_zero_verified":false,
            "background_source":if data.calibration_background_raw_mt.is_some() {
                "EXPLICITLY_OPERATOR_CONFIRMED_same_session_no_magnet"
            } else {"UNMEASURED_board_constant_offsets_only"},
            "global_wrap_exclusions_deliberately_not_reused":true,
            "endpoint_sensor_masks":masks,
            "range_guard":data.endpoint_range_guard,
            "full_record_frame_mask_qc":data.full_record_qc,
            "full_motion_replay":is_motion,
            "calibration_and_fit_use_identical_endpoint_masks":true,
            "PRE_magnetic_axis_variant":if axis_mode.is_empty() {
                "original_CT_unsigned_axes"
            } else {"PRE_joint_linear_dipole_direction_candidate"},
            "PRE_axis_candidate_never_optimized_against_CT_POST":true,
            "ct_reference":{
                "head_rotation_deg":data.ct_reference.angle_deg,
                "magnet_centroid_displacement_mm":data.ct_reference.centroid_displacement_mm,
                "bb_displacement_mm":data.ct_bb_reference.bb_displacement_mm
            },
            "warnings":[
                "Experimental input may be full motion. Board0 sensor wrapping still makes physical branch unverified.",
                "A stable post-wrap alias may evade local plateau jump screening.",
                "Detector-derived CT and superior KiCad/JST geometry are NOT independently reviewed.",
                "Final Hall plateau is not yet independently matched to CBCT1106B acquisition.",
                "Not a validated HDMM comparison or authorized live tracker.",
                "CT POST and BB coordinates are used only for evaluation, NEVER magnetic optimization."
            ]
        });
        match profile {
            Err(reason)=>{
                summary["fit_status"]=serde_json::json!("CT_to_firmware_KiCad_registration_blocked");
                summary["reason"]=serde_json::json!(reason);
            }
            Ok(mut profile)=>{
                // The November 12 no-background experiment tests original
                // CT axes on *unseen* PRE sensors. Only alternating training
                // sites fit three magnet strengths and one 3-vector per board;
                // the complementary sites are never used to fit those offsets.
                // The same evaluation is available for measured-background
                // controls, with no change to the solver or acceptance gate.
                if nov12.is_some() {
                    let mut holdouts=Vec::new();
                    for parity in 0..2 {
                        let train=nov06_checkerboard_training_masks(masks,parity)
                            .expect("Original CT-axis prespecified PRE train/holdout masks");
                        let score=nov06_pre_axis_crosscheck(
                            &profile,&data.calibration_stationary_raw_mt,
                            data.calibration_background_raw_mt.as_ref(),train,masks
                        ).expect("Original CT-axis PRE holdout control");
                        holdouts.push(serde_json::json!({
                            "training_fold":if parity==0 {"even"} else {"odd"},
                            "training_sensor_masks":train,
                            "heldout_sensor_masks":std::array::from_fn::<_,3,_>(|j|
                                masks[j]&!train[j]),
                            "field_scores":score,
                        }));
                    }
                    summary["pre_original_CT_axis_even_odd_holdout_diagnostics"]=
                        serde_json::json!(holdouts);
                }

                // TRAIN / HOLDOUT are alternated, physically prespecified
                // checkerboard sites within each original valid sensor mask.
                // Only TRAIN sites estimate magnetic axes and their
                // train-only nuisance scores. POST CT, POST Hall fields, and
                // POST BB locations are entirely absent from that estimation.
                // Final finite-cylinder amplitudes are subsequently fitted
                // from the SAME original PRE mask as the control.
                if axis_mode=="joint_dipole" {
                    let parity=if fold=="even" {0} else {1};
                    let train=nov06_checkerboard_training_masks(masks,parity)
                        .expect("Prespecified PRE checkerboard masks");
                    let original=nov06_pre_axis_crosscheck(
                        &profile,&data.calibration_stationary_raw_mt,
                        data.calibration_background_raw_mt.as_ref(),train,masks
                    ).expect("CT-axis PRE train/holdout field check");
                    let (axes,moment_norms,qr_min)=nov06_joint_dipole_pre_axes(
                        &profile,&data.calibration_stationary_raw_mt,
                        data.calibration_background_raw_mt.as_ref(),train
                    ).expect("PRE-only full-three-magnet joint dipole directions");
                    let ct_axes=profile.magnets.iter().map(|m|m.axis)
                        .collect::<Vec<_>>();
                    let angular_difference=(0..3).map(|j|{
                        let cosine=dot(ct_axes[j],axes[j]).abs().clamp(0.0,1.0);
                        cosine.acos()*RAD_TO_DEG
                    }).collect::<Vec<_>>();
                    for (m,axis) in profile.magnets.iter_mut().zip(axes) {
                        m.axis=axis;
                    }
                    let joint=nov06_pre_axis_crosscheck(
                        &profile,&data.calibration_stationary_raw_mt,
                        data.calibration_background_raw_mt.as_ref(),train,masks
                    ).expect("Joint PRE-axis candidate train/holdout field check");
                    summary["pre_only_joint_dipole_axis_diagnostic"]=serde_json::json!({
                        "status":"EXPERIMENTAL_PRE_ONLY_AXIS_ESTIMATE_NOT_APPROVED",
                        "method":"three-magnet simultaneous nine-moment linear dipole, each CT center FIXED",
                        "PRE_axis_fold":fold,
                        "PRE_training_parity":parity,
                        "PRE_training_sensor_masks":train,
                        "PRE_heldout_sensor_masks":std::array::from_fn::<_,3,_>(|j|masks[j]&!train[j]),
                        "PRE_joint_dipole_axis_lps_signed":axes,
                        "PRE_moment_norms_arbitrary_dipole_units":moment_norms,
                        "PRE_dipole_QR_min_normalized_diagonal":qr_min,
                        "CT_unsigned_magnet_axes_original":ct_axes,
                        "unsigned_axis_angle_relative_to_CT_deg":angular_difference,
                        "CT_axis_train_and_heldout_field_score":original,
                        "joint_PRE_axis_train_and_heldout_field_score":joint,
                        "NO_USE_OF_POST_CT_IN_ESTIMATION_OR_SELECTION":true,
                        "FINAL_PRE_refit_strengths_from_full_original_masks":true,
                        "candidate_axes_are_not_independently_verified":true,
                        "magnet_centers_and_original_chip_mapping_not_modified":true,
                    });
                }
                // Apply the SAME externally prespecified endpoint mask
                // to stationary remanence calibration and each pose fit.
                // Excluded near-range sensors must not silently influence
                // nuisance board offsets or fitted remanences.
                let calibrate=if let Some(bg)=data.calibration_background_raw_mt.as_ref(){
                    fit_magnet_strengths_masked(
                        &profile,bg,&data.calibration_stationary_raw_mt,masks)
                        .map(|(rem,rmse)|(rem,[[0.0;3];3],rmse))
                } else {
                    fit_strengths_with_board_offsets_masked(
                        &profile,&data.calibration_stationary_raw_mt,masks)
                };
                match calibrate {
                    Err(reason)=>{
                        summary["fit_status"]=serde_json::json!("stationary_calibration_failed");
                        summary["reason"]=serde_json::json!(reason);
                    }
                    Ok((strengths,offsets,calibration_rmse))=>{
                        let plausible=strengths.iter()
                            .all(|v|v.abs()>=300.0 && v.abs()<=2200.0);
                        let gate=calibration_rmse<=profile.max_rmse_mt && plausible;
                        summary["signed_remanences_mt"]=serde_json::json!(strengths);
                        summary["stationary_calibration_rmse_mt"]=serde_json::json!(calibration_rmse);
                        summary["stationary_calibration_QC_pass"]=serde_json::json!(gate);
                        if nov12.is_some() {
                            summary["pre_fitted_constant_board_offsets_lps_mt"]=
                                serde_json::json!(offsets);
                            summary["pre_background_treatment"]=
                                serde_json::json!(if data.calibration_background_raw_mt.is_some() {
                                    "measured_per_sensor_saved_background"
                                } else {
                                    "no_saved_background_nine_PRE_fitted_constant_board_components"
                                });
                        }
                        if nov12.is_some() {
                            summary["stationary_calibration_gate_max_rmse_mt"]=
                                serde_json::json!(profile.max_rmse_mt);
                            summary["stationary_calibration_strengths_plausible"]=
                                serde_json::json!(plausible);
                            summary["stationary_calibration_residual_qc"]=
                                nov12_pre_calibration_residual_audit(
                                    &profile,&data.calibration_stationary_raw_mt,
                                    data.calibration_background_raw_mt.as_ref(),
                                    masks,strengths,offsets);
                        }
                        if !gate {
                            summary["fit_status"]=serde_json::json!(
                                "calibration_QC_FAILED_pose_fit_not_run");
                        } else {
                            for (m,value) in profile.magnets.iter_mut().zip(strengths) {
                                m.remanence_mt=value;
                            }
                            for b in &mut profile.boards {
                                b.background_mt=offsets[b.raw_board_id as usize];
                            }
                            let origin=profile.origin_mm;
                            let pressure_profile=if pressure_path.is_some() {
                                Some(profile.clone())
                            } else {None};
                            let mut live=RigidLiveFit::default();
                            live.set_experimental_gk_profile(
                                profile,data.calibration_background_raw_mt);
                            live.set_presence(BoardPresence {
                                board_mask:0b111,sensor_masks:masks
                            });
                            let mut pre=Vec::<[f64;6]>::new();
                            let mut post=Vec::<[f64;6]>::new();
                            let mut errors=Vec::<f64>::new();
                            let mut motion_poses=Vec::<serde_json::Value>::new();
                            let mut pressure_pre=Vec::<Vec<Observation>>::new();
                            let mut pressure_post=Vec::<Vec<Observation>>::new();
                            let mut failed=0_usize;
                            let mut attempts=0_usize;
                            for src in &data.frames {
                                let mut frame=BoardFrame::default();
                                frame.board_id=src.board_id;
                                frame.frame_id=src.frame_id;
                                frame.base_time_us=src.base_time_us;
                                frame.sensor_mask=src.sensor_mask;
                                for i in 0..16 {
                                    frame.samples[i].bx_ut=src.fields_ut[i][0] as f32;
                                    frame.samples[i].by_ut=src.fields_ut[i][1] as f32;
                                    frame.samples[i].bz_ut=src.fields_ut[i][2] as f32;
                                    frame.samples[i].time_offset_us=src.offsets_us[i];
                                }
                                // Fixed 10-frame stride, based on original
                                // frame IDs, cannot be tuned against CT.
                                let Some(job)=live.receive_frame(
                                    &frame,src.frame_id%10==0) else {continue};
                                attempts+=1;
                                let snapshot=if pressure_path.is_some() {
                                    Some(job.observations.clone())
                                } else {None};
                                let completed=job.run();
                                let pose=completed.result.as_ref().map(|x|x.pose);
                                let rmse=completed.result.as_ref().map(|x|x.rmse_mt);
                                let was_rejected=live.summary().rejected;
                                let time=completed.time_us as f64/1e6;
                                live.apply_completion(completed);
                                if live.summary().rejected!=was_rejected {
                                    failed+=1;continue;
                                }
                                if let (Some(p),Some(e))=(pose,rmse){
                                    errors.push(e);
                                    if is_motion {
                                        motion_poses.push(serde_json::json!({
                                            "t_s":time,
                                            "pose_mm_rad":p,
                                            "field_rmse_mt":e,
                                            "fitted":true,
                                        }));
                                    }
                                    if time<=data.stationary_window_s[1]+0.1 {
                                        if time>=data.stationary_window_s[0] {
                                            if let Some(obs)=snapshot {
                                                pressure_pre.push(obs);
                                            }
                                        }
                                        pre.push(p)
                                    } else if time>=data.time_duration_s-
                                        data.final_window_last_s-0.1 {
                                        if let Some(obs)=snapshot {
                                            pressure_post.push(obs);
                                        }
                                        post.push(p)
                                    }
                                }
                            }
                            summary["fit_attempts"]=serde_json::json!(attempts);
                            summary["full_motion_accepted_poses"]=serde_json::json!(motion_poses.len());
                            if let Some(path)=motion_path.as_ref() {
                                let payload=serde_json::json!({
                                    "format":"gk_nov06_motion_masked_poses_v1",
                                    "status":"RESEARCH_ONLY_CANDIDATE_TRAJECTORY_NOT_VALIDATED",
                                    "source_replay_format":data.format,
                                    "candidate_gain7_setting_unverified":true,
                                    "experiment":study,
                                    "ct_reference_point_kind":if data.ct_point_kind.is_empty() {
                                        "GLASS_BB_NOV06" } else {data.ct_point_kind.as_str()},
                                    "not_optical_hdmm_measurement":true,
                                    "timestamps_are_relative_to_original_device_clock":true,
                                    "mask_and_synthetic_gap_interpolation":false,
                                    "ct_A_pose_correspondence_verified":false,
                                    "hdmm_clock_zero_verified":false,
                                    "bb_pre_lps_mm":data.ct_bb_reference.bb_pre_lps_mm,
                                    "initial_magnet_centroid_pre_lps_mm":origin,
                                    "framewise_mask_qc":data.full_record_qc,
                                    "poses":motion_poses,
                                });
                                let target=Path::new(path);
                                if let Some(parent)=target.parent() {
                                    std::fs::create_dir_all(parent)
                                        .expect("Create private motion output directory");
                                }
                                std::fs::write(target,
                                    serde_json::to_string(&payload).unwrap()+"\n")
                                    .expect("Write private full-motion fitted poses");
                                summary["private_motion_pose_path"]=serde_json::json!(path);
                            }
                            summary["fit_rejected"]=serde_json::json!(failed);
                            summary["pre_accepted"]=serde_json::json!(pre.len());
                            summary["post_accepted"]=serde_json::json!(post.len());
                            summary["mean_pose_field_rmse_mt"]=serde_json::json!(
                                if errors.is_empty(){None}else{
                                    Some(errors.iter().sum::<f64>()/errors.len() as f64)
                                });
                            if pre.len()<3 || post.len()<3 {
                                summary["fit_status"]=serde_json::json!(
                                    "insufficient_accepted_stationary_endpoint_poses");
                            } else {
                                fn median(v:&[[f64;6]])->[f64;6]{
                                    std::array::from_fn(|i|{
                                        let mut x=v.iter().map(|p|p[i]).collect::<Vec<_>>();
                                        x.sort_by(f64::total_cmp);
                                        let n=x.len();
                                        if n%2==0 {(x[n/2-1]+x[n/2])*0.5}else{x[n/2]}
                                    })
                                }
                                let a=median(&pre);
                                let b=median(&post);
                                let shift=sub([b[0],b[1],b[2]],[a[0],a[1],a[2]]);
                                let rot_a=rodrigues([a[3],a[4],a[5]]);
                                let rot_b=rodrigues([b[3],b[4],b[5]]);
                                let rel=mul_matrix(rot_b,transpose(rot_a));
                                let ct_rot=rodrigues(data.ct_reference.rotvec_rad);
                                let d_rot=mul_matrix(rel,transpose(ct_rot));
                                let angle=(((rel[0][0]+rel[1][1]+rel[2][2]-1.0)/2.0)
                                    .clamp(-1.0,1.0)).acos()*RAD_TO_DEG;
                                let rot_err=(((d_rot[0][0]+d_rot[1][1]+d_rot[2][2]-1.0)/2.0)
                                    .clamp(-1.0,1.0)).acos()*RAD_TO_DEG;
                                let trans_err=sub(shift,data.ct_reference.centroid_translation_lps_mm);
                                // Same physical BB in the PRE CT receiver frame.
                                let marker=data.ct_bb_reference.bb_pre_lps_mm;
                                let bb_a=add(add(origin,[a[0],a[1],a[2]]),
                                    mat_vec(rot_a,sub(marker,origin)));
                                let bb_b=add(add(origin,[b[0],b[1],b[2]]),
                                    mat_vec(rot_b,sub(marker,origin)));
                                let bb_delta=sub(bb_b,bb_a);
                                let bb_err=sub(bb_delta,data.ct_bb_reference.bb_delta_pre_lps_mm);
                                // PRIVATE local endpoint pose medians allow
                                // later conditional same-marker HDMM checking.
                                summary["pre_median_pose_xyzmm_rotvec_rad"]=serde_json::json!(a);
                                summary["post_median_pose_xyzmm_rotvec_rad"]=serde_json::json!(b);
                                summary["pre_ct_profile_origin_lps_mm"]=serde_json::json!(origin);
                                summary["fit_status"]=serde_json::json!(
                                    if is_motion {
                                        "computed_preliminary_unreviewed_full_motion_with_stationary_CT_endpoints"
                                    } else {
                                        "computed_preliminary_unreviewed_CT_and_stationary_windows"
                                    });
                                // Compare the ORIGINAL model's residuals at
                                // the fitted Hall POST pose and a hypothetical
                                // CT-imposed POST pose. The latter is defined by
                                // applying the independent CT relative motion to
                                // the fitted Hall PRE pose (not fitting to CT).
                                // Do not use these scores to choose sensor masks,
                                // remanence, magnet axes or a better CT offset.
                                if let (Some(path),Some(profile))=(
                                    pressure_path.as_ref(),pressure_profile.as_ref()
                                ) {
                                    fn score(
                                        profile:&RigidProfile,
                                        samples:&[Vec<Observation>],
                                        rotation:[[f64;3];3],
                                        translation:[f64;3],
                                    )->serde_json::Value {
                                        let sources=profile.magnets.iter().map(|magnet|{
                                            let center=add(
                                                add(profile.origin_mm,translation),
                                                mat_vec(rotation,sub(magnet.center_mm,profile.origin_mm))
                                            );
                                            let axis=mat_vec(rotation,magnet.axis);
                                            quadrature(magnet,center,axis)
                                        }).collect::<Vec<_>>();
                                        let mut sums=[[0.0_f64;3];3];
                                        let mut counts=[[0_usize;3];3];
                                        // Firmware sensor index, by raw board and
                                        // LPS magnetic vector component. This is
                                        // diagnostic field-model residual only.
                                        let mut sensor_ss=[[[0.0_f64;3];16];3];
                                        let mut sensor_signed=[[[0.0_f64;3];16];3];
                                        let mut sensor_n=[[[0_usize;3];16];3];
                                        for frame in samples {
                                            for obs in frame {
                                                let board=profile.boards.iter()
                                                    .find(|b|b.sensors_mm.contains(&obs.sensor_mm))
                                                    .expect("Original observed Hall site is absent from profile");
                                                let id=board.raw_board_id as usize;
                                                let channel=board.sensors_mm.iter()
                                                    .position(|x|*x==obs.sensor_mm)
                                                    .expect("Original sensor index missing in board");
                                                let pred=predict(obs.sensor_mm,&sources);
                                                for axis in 0..3 {
                                                    let diff=pred[axis]-obs.measured_mt[axis];
                                                    sums[id][axis]+=diff*diff;
                                                    counts[id][axis]+=1;
                                                    sensor_ss[id][channel][axis]+=diff*diff;
                                                    sensor_signed[id][channel][axis]+=diff;
                                                    sensor_n[id][channel][axis]+=1;
                                                }
                                            }
                                        }
                                        let mut per_board=Vec::new();
                                        let (mut ss,mut nn)=(0.0_f64,0_usize);
                                        for id in 0..3 {
                                            let bs=sums[id].iter().sum::<f64>();
                                            let bn=counts[id].iter().sum::<usize>();
                                            ss+=bs;nn+=bn;
                                            let per_sensor=(0..16).map(|index|{
                                                let n=sensor_n[id][index].iter().sum::<usize>();
                                                let ss=sensor_ss[id][index].iter().sum::<f64>();
                                                serde_json::json!({
                                                    "firmware_sensor_index":index,
                                                    "component_count":n,
                                                    "rmse_mt":if n>0 {Some((ss/n as f64).sqrt())} else {None},
                                                    "axis_rmse_mt_LPS":(0..3).map(|axis|{
                                                        if sensor_n[id][index][axis]>0 {
                                                            Some((sensor_ss[id][index][axis]/
                                                                sensor_n[id][index][axis] as f64).sqrt())
                                                        } else {None}
                                                    }).collect::<Vec<_>>(),
                                                    "mean_model_minus_observed_mt_LPS":(0..3).map(|axis|{
                                                        if sensor_n[id][index][axis]>0 {
                                                            Some(sensor_signed[id][index][axis]/
                                                                sensor_n[id][index][axis] as f64)
                                                        } else {None}
                                                    }).collect::<Vec<_>>(),
                                                })
                                            }).collect::<Vec<_>>();
                                            per_board.push(serde_json::json!({
                                                "raw_board_id":id,
                                                "sensor_component_count":bn,
                                                "rmse_mt":if bn>0 {Some((bs/bn as f64).sqrt())} else {None},
                                                "axis_rmse_mt":(0..3).map(|axis|{
                                                    if counts[id][axis]>0 {
                                                        Some((sums[id][axis]/counts[id][axis] as f64).sqrt())
                                                    } else {None}
                                                }).collect::<Vec<_>>(),
                                                "per_firmware_sensor_original_masked":per_sensor,
                                                "axis_convention":"CT DICOM LPS; NOT raw sensor Bx/By/Bz",
                                            }));
                                        }
                                        serde_json::json!({
                                            "frames_with_accepted_fit":samples.len(),
                                            "component_count":nn,
                                            "total_rmse_mt":if nn>0 {
                                                Some((ss/nn as f64).sqrt())
                                            } else {None},
                                            "per_board":per_board,
                                        })
                                    }
                                    let ct_candidate_rot=mul_matrix(ct_rot,rot_a);
                                    let ct_candidate_translation=add(
                                        [a[0],a[1],a[2]],
                                        data.ct_reference.centroid_translation_lps_mm,
                                    );
                                    // CONTROLLED SIDE-RECEIVERS-ONLY diagnostic.
                                    // Keep ALL original PRE-calibrated magnetic
                                    // strengths, per-board offsets, CT geometry
                                    // and masks unchanged; remove raw0 ONLY
                                    // from the endpoint pose optimization.
                                    // Refit both PRE and POST using the same
                                    // accepted snapshot selection; withheld
                                    // superior observations are scored afterward.
                                    // Absolutely no CT pose is used as a seed.
                                    fn side_only_poses(
                                        profile:&RigidProfile,
                                        snapshots:&[Vec<Observation>],
                                        full_control_seed:[f64;6],
                                    )->Vec<[f64;6]> {
                                        let superior=&profile.boards.iter()
                                            .find(|b|b.raw_board_id==0)
                                            .expect("Missing GK superior receiver")
                                            .sensors_mm;
                                        let mut accepted=Vec::new();
                                        for frame in snapshots {
                                            let side_obs=frame.iter()
                                                .filter(|o|!superior.contains(&o.sensor_mm))
                                                .cloned().collect::<Vec<_>>();
                                            if side_obs.len()<16 { continue; }
                                            let mut best:Option<RigidFitResult>=None;
                                            for seed in [full_control_seed,profile.initial_pose] {
                                                if let Some(result)=optimize_pose(profile,&side_obs,seed) {
                                                    if best.as_ref().is_none_or(
                                                        |old|result.rmse_mt<old.rmse_mt)
                                                    {
                                                        best=Some(result);
                                                    }
                                                }
                                            }
                                            if let Some(result)=best {
                                                if result.rmse_mt<=profile.max_rmse_mt {
                                                    accepted.push(result.pose);
                                                }
                                            }
                                        }
                                        accepted
                                    }
                                    let side_pre=side_only_poses(profile,&pressure_pre,a);
                                    let side_post=side_only_poses(profile,&pressure_post,b);
                                    let side_comparison=if side_pre.len()>=3 && side_post.len()>=3 {
                                        let sa=median(&side_pre);
                                        let sb=median(&side_post);
                                        let sa_rot=rodrigues([sa[3],sa[4],sa[5]]);
                                        let sb_rot=rodrigues([sb[3],sb[4],sb[5]]);
                                        let srel=mul_matrix(sb_rot,transpose(sa_rot));
                                        let srot_diff=mul_matrix(srel,transpose(ct_rot));
                                        let sgeodesic=(((srot_diff[0][0]+srot_diff[1][1]+
                                            srot_diff[2][2]-1.0)/2.0).clamp(-1.,1.))
                                            .acos()*RAD_TO_DEG;
                                        let st=sub([sb[0],sb[1],sb[2]],
                                            [sa[0],sa[1],sa[2]]);
                                        let sshift_error=sub(st,
                                            data.ct_reference.centroid_translation_lps_mm);
                                        let bb=data.ct_bb_reference.bb_pre_lps_mm;
                                        let bb_pre=add(add(origin,[sa[0],sa[1],sa[2]]),
                                            mat_vec(sa_rot,sub(bb,origin)));
                                        let bb_post=add(add(origin,[sb[0],sb[1],sb[2]]),
                                            mat_vec(sb_rot,sub(bb,origin)));
                                        let bb_delta=sub(bb_post,bb_pre);
                                        let bb_delta_error=sub(bb_delta,
                                            data.ct_bb_reference.bb_delta_pre_lps_mm);
                                        Some(serde_json::json!({
                                            "accepted_PRE_side_only":side_pre.len(),
                                            "accepted_POST_side_only":side_post.len(),
                                            "pose_change_relative_to_CT_translation_vector_error_mm":
                                                dot(sshift_error,sshift_error).sqrt(),
                                            "pose_change_relative_to_CT_rotation_geodesic_deg":sgeodesic,
                                            "pose_change_relative_to_CT_BB_vector_error_mm":
                                                dot(bb_delta_error,bb_delta_error).sqrt(),
                                            "PRE_side_only_median_pose_xyzmm_rotvec_rad":sa,
                                            "POST_side_only_median_pose_xyzmm_rotvec_rad":sb,
                                            "PRE_side_only_fitted_pose_scored_on_ALL_receivers":
                                                score(profile,&pressure_pre,sa_rot,[sa[0],sa[1],sa[2]]),
                                            "POST_side_only_fitted_pose_scored_on_ALL_receivers":
                                                score(profile,&pressure_post,sb_rot,[sb[0],sb[1],sb[2]]),
                                            "no_CT_used_for_pose_optimization":true,
                                            "calibration_remains_all_board_PRE_baseline":true,
                                            "side_only_pose_identifiability_NOT_established":true,
                                            "score_on_raw0_is_HELD_OUT_not_optimized":true,
                                        }))
                                    } else {None};
                                    // A low side-only field RMSE can coexist
                                    // with an ill-conditioned six-parameter
                                    // response or distinct optimizer basins.
                                    // Compute the LOCAL Jacobian at existing
                                    // poses only. Rotations are scaled so
                                    // 0.01 rad corresponds to 1 mm at 100 mm.
                                    // No new pose optimization is performed.
                                    fn local_pose_jacobian(
                                        profile:&RigidProfile,
                                        all:&[Observation],
                                        pose:[f64;6],
                                        side_only:bool,
                                    )->serde_json::Value {
                                        let superior=&profile.boards.iter()
                                            .find(|b|b.raw_board_id==0)
                                            .expect("GK raw0 receiver is required")
                                            .sensors_mm;
                                        let obs=all.iter()
                                            .filter(|o|!side_only || !superior.contains(&o.sensor_mm))
                                            .cloned().collect::<Vec<_>>();
                                        if obs.len()<6 {return serde_json::Value::Null;}
                                        let Some(base)=residual(profile,&obs,pose) else {
                                            return serde_json::Value::Null
                                        };
                                        let mut columns=Vec::<Vec<f64>>::with_capacity(6);
                                        for j in 0..6 {
                                            let h=if j<3 {0.02} else {0.0002};
                                            let mut shifted=pose;
                                            shifted[j]=if pose[j]+h<=profile.upper_bounds[j] {
                                                pose[j]+h
                                            } else if pose[j]-h>=profile.lower_bounds[j] {
                                                pose[j]-h
                                            } else {return serde_json::Value::Null};
                                            let delta=shifted[j]-pose[j];
                                            let Some(new_r)=residual(profile,&obs,shifted) else {
                                                return serde_json::Value::Null
                                            };
                                            let physical_unit=if j<3 {1.0} else {0.01};
                                            columns.push(new_r.iter().zip(&base)
                                                .map(|(v,b)|(v-b)/delta*physical_unit)
                                                .collect());
                                        }
                                        let mut a=[[0.0_f64;6];6];
                                        for j in 0..6 {
                                            for k in j..6 {
                                                let v=columns[j].iter().zip(&columns[k])
                                                    .map(|(x,y)|x*y).sum::<f64>()
                                                    /base.len() as f64;
                                                a[j][k]=v;a[k][j]=v;
                                            }
                                        }
                                        // Standard symmetric Jacobi eigenvalue
                                        // iteration on J^T J. Report singular
                                        // values, not marginal parameter errors.
                                        for _ in 0..128 {
                                            let (mut p,mut q,mut largest)=(0_usize,1_usize,0.0);
                                            for j in 0..6 {
                                                for k in j+1..6 {
                                                    if a[j][k].abs()>largest {
                                                        (p,q,largest)=(j,k,a[j][k].abs());
                                                    }
                                                }
                                            }
                                            let maxdiag=(0..6).map(|j|a[j][j].abs())
                                                .fold(0.0_f64,f64::max);
                                            if largest <= 1e-14*maxdiag.max(1e-20) {break;}
                                            let app=a[p][p];let aqq=a[q][q];let apq=a[p][q];
                                            let tau=(aqq-app)/(2.0*apq);
                                            let sign=if tau>=0.0 {1.0} else {-1.0};
                                            let tangent=sign/(tau.abs()+(1.0+tau*tau).sqrt());
                                            let c=1.0/(1.0+tangent*tangent).sqrt();
                                            let sn=tangent*c;
                                            a[p][p]=app-tangent*apq;
                                            a[q][q]=aqq+tangent*apq;
                                            a[p][q]=0.0;a[q][p]=0.0;
                                            for k in 0..6 {
                                                if k==p || k==q {continue;}
                                                let x=a[k][p];let y=a[k][q];
                                                a[k][p]=c*x-sn*y;
                                                a[p][k]=a[k][p];
                                                a[k][q]=sn*x+c*y;
                                                a[q][k]=a[k][q];
                                            }
                                        }
                                        let mut singular=(0..6)
                                            .map(|i|a[i][i].max(0.0).sqrt())
                                            .collect::<Vec<_>>();
                                        singular.sort_by(f64::total_cmp);
                                        let largest=singular[5];
                                        serde_json::json!({
                                            "receiver_selection":if side_only {
                                                "raw1_plus_raw2_only"
                                            } else {"all_raw0_raw1_raw2"},
                                            "observation_count":obs.len(),
                                            "singular_values_mt_per_scaled_1mm":singular,
                                            "rotation_parameter_scale_rad_per_1mm":0.01,
                                            "translation_parameter_scale_mm":1.0,
                                            "condition_number_scaled":
                                                if singular[0]>0.0 {
                                                    Some(largest/singular[0])
                                                } else {None},
                                            "singular_value_ratio_min_over_max":
                                                if largest>0.0 {
                                                    Some(singular[0]/largest)
                                                } else {None},
                                            "rank_at_relative_1e_minus_3":
                                                singular.iter().filter(|v|**v>largest*0.001).count(),
                                            "LOCAL_Jacobian_only_not_global_uniqueness":true,
                                        })
                                    }
                                    fn side_fit_bounds(
                                        profile:&RigidProfile,
                                        poses:&[[f64;6]],
                                    )->serde_json::Value {
                                        let mut rot_hits=0_usize;
                                        let mut xyz_hits=0_usize;
                                        let mut max_component=0.0_f64;
                                        for p in poses {
                                            if (3..6).any(|j|
                                                (p[j]-profile.lower_bounds[j]).abs()<0.00174533 ||
                                                (p[j]-profile.upper_bounds[j]).abs()<0.00174533
                                            ) {rot_hits+=1;}
                                            if (0..3).any(|j|
                                                (p[j]-profile.lower_bounds[j]).abs()<0.2 ||
                                                (p[j]-profile.upper_bounds[j]).abs()<0.2
                                            ) {xyz_hits+=1;}
                                            for j in 3..6 {
                                                max_component=max_component.max(p[j].abs()*RAD_TO_DEG);
                                            }
                                        }
                                        serde_json::json!({
                                            "number_of_accepted_poses":poses.len(),
                                            "poses_with_rotation_coordinate_within_0p1deg_of_bound":rot_hits,
                                            "poses_with_translation_coordinate_within_0p2mm_of_bound":xyz_hits,
                                            "max_abs_rotvec_coordinate_deg":max_component,
                                            "rotvec_components_bounded_individually_NOT_total_angle":true,
                                        })
                                    }
                                    let local_sensitivity=if let (
                                        Some(pre_obs),Some(post_obs)
                                    )=(pressure_pre.first(),pressure_post.first()) {
                                        serde_json::json!({
                                            "PRE_all_board_Hall_median_at_all_receivers":
                                                local_pose_jacobian(profile,pre_obs,a,false),
                                            "PRE_all_board_Hall_median_at_sides_only":
                                                local_pose_jacobian(profile,pre_obs,a,true),
                                            "POST_all_board_Hall_median_at_all_receivers":
                                                local_pose_jacobian(profile,post_obs,b,false),
                                            "POST_all_board_Hall_median_at_sides_only":
                                                local_pose_jacobian(profile,post_obs,b,true),
                                            "PRE_side_only_result_at_side_receivers":
                                                if side_pre.len()>=3 {
                                                    local_pose_jacobian(
                                                        profile,pre_obs,median(&side_pre),true
                                                    )
                                                } else {serde_json::Value::Null},
                                            "POST_side_only_result_at_side_receivers":
                                                if side_post.len()>=3 {
                                                    local_pose_jacobian(
                                                        profile,post_obs,median(&side_post),true
                                                    )
                                                } else {serde_json::Value::Null},
                                            "PRE_side_only_fit_bounds":
                                                side_fit_bounds(profile,&side_pre),
                                            "POST_side_only_fit_bounds":
                                                side_fit_bounds(profile,&side_post),
                                            "profile_rotation_component_bound_degrees":
                                                profile.upper_bounds[3]*RAD_TO_DEG,
                                            "all_probes_are_original_CALIBRATED_model_NO_refit":true,
                                            "no_accurate_pose_assertion_from_condition_numbers":true,
                                        })
                                    } else {serde_json::Value::Null};
                                    // PROBE FULL 3-BOARD LOCAL OPTIMIZER BASINS.
                                    // Local J^T J conditioning does not imply
                                    // global uniqueness. Use fixed calibration
                                    // and a single actual PRE/POST accepted
                                    // stationary observation snapshot each.
                                    // No CT pose or residual enters the fit.
                                    fn full_receiver_multistart(
                                        profile:&RigidProfile,
                                        observation:&[Observation],
                                        hall_pose:[f64;6],
                                    )->serde_json::Value {
                                        let offsets=[
                                            [0.0;6],
                                            [4.0,-4.0,3.0,0.0,0.0,0.0],
                                            [-4.0,4.0,-3.0,0.0,0.0,0.0],
                                            [0.0,0.0,0.0,0.20,-0.15,0.10],
                                            [0.0,0.0,0.0,-0.20,0.15,-0.10],
                                        ];
                                        let mut seeds=Vec::new();
                                        seeds.push(("hall_endpoint_median",hall_pose));
                                        seeds.push(("zero",profile.initial_pose));
                                        for (i,offset) in offsets.iter().enumerate().skip(1) {
                                            let mut v=hall_pose;
                                            for j in 0..6 {v[j]+=offset[j];}
                                            seeds.push((match i {
                                                1=>"translation_plus",
                                                2=>"translation_minus",
                                                3=>"rotation_plus",
                                                _=>"rotation_minus",
                                            },v));
                                        }
                                        let baseline=optimize_pose(profile,observation,hall_pose);
                                        let runs=seeds.iter().map(|(name,seed)|{
                                            let result=optimize_pose(profile,observation,*seed);
                                            match result {
                                                None=>serde_json::json!({
                                                    "seed":name,"fit_returned":false,
                                                }),
                                                Some(r)=>{
                                                    let r_ref=baseline.as_ref()
                                                        .map(|x|x.pose).unwrap_or(hall_pose);
                                                    let trans=sub(
                                                        [r.pose[0],r.pose[1],r.pose[2]],
                                                        [r_ref[0],r_ref[1],r_ref[2]]
                                                    );
                                                    let rel=mul_matrix(
                                                        rodrigues([r.pose[3],r.pose[4],r.pose[5]]),
                                                        transpose(rodrigues([
                                                            r_ref[3],r_ref[4],r_ref[5]
                                                        ]))
                                                    );
                                                    let rotation_disagreement=(((rel[0][0]+
                                                        rel[1][1]+rel[2][2]-1.0)/2.0)
                                                        .clamp(-1.0,1.0)).acos()*RAD_TO_DEG;
                                                    serde_json::json!({
                                                        "seed":name,
                                                        "fit_returned":true,
                                                        "rmse_mt":r.rmse_mt,
                                                        "passes_original_gate":
                                                            r.rmse_mt<=profile.max_rmse_mt,
                                                        "translation_distance_to_hall_seed_solution_mm":
                                                            dot(trans,trans).sqrt(),
                                                        "rotation_geodesic_to_hall_seed_solution_deg":
                                                            rotation_disagreement,
                                                        "rotation_coordinate_bound_contact":
                                                            (3..6).any(|j|
                                                                (r.pose[j]-profile.lower_bounds[j]).abs()<0.00174533 ||
                                                                (r.pose[j]-profile.upper_bounds[j]).abs()<0.00174533),
                                                        "pose_xyzmm_rotvec_rad":r.pose,
                                                    })
                                                }
                                            }
                                        }).collect::<Vec<_>>();
                                        serde_json::json!({
                                            "scored_stationary_snapshot_count":1,
                                            "input_observation_count":observation.len(),
                                            "starts":runs,
                                            "calibration_fixed":true,
                                            "CT_NOT_used_to_seed_optimize_or_select":true,
                                            "finite_seeds_cannot_prove_global_uniqueness":true,
                                        })
                                    }
                                    let multistart=if !pressure_pre.is_empty() && !pressure_post.is_empty() {
                                        serde_json::json!({
                                            "PRE_original_accepted_snapshot":full_receiver_multistart(
                                                profile,&pressure_pre[pressure_pre.len()/2],a),
                                            "POST_original_accepted_snapshot":full_receiver_multistart(
                                                profile,&pressure_post[pressure_post.len()/2],b),
                                            "sample_selection":"middle accepted snapshot in fixed 1-4.5s and final8s, not selected for CT agreement",
                                        })
                                    } else {serde_json::Value::Null};
                                    let outcome=serde_json::json!({
                                        "format":"gk_nov06_CT_imposed_vs_Hall_fitted_board_pressure_v3",
                                        "status":"DIAGNOSTIC_ONLY_NOT_RIGID_POSE_VALIDATION",
                                        "source_fit_summary_path":summary_path,
                                        "pre_accepted_snapshots":pressure_pre.len(),
                                        "post_accepted_snapshots":pressure_post.len(),
                                        "prespecified_PRE_window_s":data.stationary_window_s,
                                        "prespecified_POST_final_s":data.final_window_last_s,
                                        "PRE_at_Hall_fitted_median":score(
                                            profile,&pressure_pre,rot_a,[a[0],a[1],a[2]]
                                        ),
                                        "POST_at_Hall_fitted_median":score(
                                            profile,&pressure_post,rot_b,[b[0],b[1],b[2]]
                                        ),
                                        "POST_at_independently_CT_imposed_motion_from_Hall_PRE":score(
                                            profile,&pressure_post,ct_candidate_rot,ct_candidate_translation
                                        ),
                                        "NO_CT_USED_IN_CALIBRATION_OR_HALL_FIT":true,
                                        "CT_to_Hall_held_pose_equivalence_verified":false,
                                        "boardwise_field_cost_cannot_prove_true_sensor_mapping":true,
                                        "ct_field_cost_cannot_be_tuned_to_reconstruct_accuracy":true,
                                        "side_only_endpoint_pose_ablation_fixed_calibration":side_comparison,
                                        "local_six_DOF_Jacobian_sensitivity_and_bound_audit":
                                            local_sensitivity,
                                        "full_three_board_fixed_calibration_multistart_endpoint_probe":
                                            multistart,
                                        "control_all_board_centroid_translation_error_mm":
                                            dot(trans_err,trans_err).sqrt(),
                                        "control_all_board_rotation_geodesic_deg":rot_err,
                                        "control_all_board_bb_vector_error_mm":
                                            dot(bb_err,bb_err).sqrt(),
                                        "side_only_is_DIAGNOSTIC_not_better_calibration":true,
                                    });
                                    let dest=Path::new(path);
                                    if let Some(parent)=dest.parent() {
                                        std::fs::create_dir_all(parent)
                                            .expect("Create private board pressure directory");
                                    }
                                    std::fs::write(dest,serde_json::to_string_pretty(&outcome)
                                        .unwrap()+"\n").expect("Save private boardwise field cost");
                                    summary["board_pressure_diagnostic_path"]=serde_json::json!(path);
                                }
                                summary["finite_cylinder_pose"] = serde_json::json!({
                                    "comparison_point_kind":if data.ct_point_kind.is_empty() {
                                        "GLASS_BB_NOV06" } else {data.ct_point_kind.as_str()},
                                    "reference_is_not_optically_measured":nov12.is_some(),
                                    "reference_point_delta_lps_mm":bb_delta,
                                    "reference_point_vector_error_vs_CT_mm":dot(bb_err,bb_err).sqrt(),
                                    "head_rotation_deg":angle,
                                    "rotation_geodesic_error_vs_CT_deg":rot_err,
                                    "magnet_centroid_translation_lps_mm":shift,
                                    "magnet_centroid_translation_vector_error_vs_CT_mm":
                                        dot(trans_err,trans_err).sqrt(),
                                    "bb_delta_lps_mm":bb_delta,
                                    "bb_displacement_mm":dot(bb_delta,bb_delta).sqrt(),
                                    "bb_vector_error_vs_CT_mm":dot(bb_err,bb_err).sqrt(),
                                    "bb_displacement_magnitude_error_vs_CT_mm":
                                        (dot(bb_delta,bb_delta).sqrt()-
                                        data.ct_bb_reference.bb_displacement_mm).abs()
                                });
                            }
                        }
                    }
                }
            }
        }
        let target=Path::new(&summary_path);
        if let Some(parent)=target.parent(){
            std::fs::create_dir_all(parent).expect("Create private summary folder");
        }
        std::fs::write(target,serde_json::to_string_pretty(&summary).unwrap()+"\n")
            .expect("Write Nov06 scalar research summary");
        println!("NOV06 RESEARCH REPLAY {}: {}",if is_motion {
            "TIME-RESOLVED DYNAMIC MASK"
        } else {"STATIONARY ENDPOINT"},summary_path);
        println!("{}",serde_json::to_string_pretty(&summary).unwrap());
    }

    #[test]
    fn masked_calibration_does_not_use_excluded_sensor_fields() {
        let profile=RigidProfile::a1_reference().expect("A1 geometry profile");
        let mut stationary=[[[0.0_f64;3];16];3];
        let sources=profile.magnets.iter()
            .map(|m|quadrature(m,m.center_mm,m.axis)).collect::<Vec<_>>();
        for board in &profile.boards {
            let id=board.raw_board_id as usize;
            let world_to_raw=transpose(board.raw_to_world);
            for i in 0..16 {
                stationary[id][i]=mat_vec(
                    world_to_raw,predict(board.sensors_mm[i],&sources));
            }
        }
        let mut mask=[0xffff_u16;3];
        mask[0]&=!(1u16<<2);
        let clean=fit_strengths_with_board_offsets_masked(
            &profile,&stationary,mask).expect("At least 8 sensors remain");
        let full=fit_strengths_with_board_offsets(&profile,&stationary)
            .expect("All-sensor baseline");
        let all_mask=fit_strengths_with_board_offsets_masked(
            &profile,&stationary,[0xffff;3]).expect("All-sensor masked equivalent");
        for j in 0..3 {
            assert!((full.0[j]-all_mask.0[j]).abs()<1e-9);
        }
        let mut corrupted=stationary;
        corrupted[0][2]=[10000.0,-10000.0,10000.0];
        let unchanged=fit_strengths_with_board_offsets_masked(
            &profile,&corrupted,mask).expect("Excluded sensor cannot affect fit");
        for j in 0..3 {
            assert!((clean.0[j]-unchanged.0[j]).abs()<1e-9);
            for axis in 0..3 {
                assert!((clean.1[j][axis]-unchanged.1[j][axis]).abs()<1e-9);
            }
        }
        assert!((clean.2-unchanged.2).abs()<1e-9);
        mask[0]=0x007f;
        assert!(fit_strengths_with_board_offsets_masked(
            &profile,&stationary,mask).is_err());
        let background=[[[0.0_f64;3];16];3];
        assert!(fit_magnet_strengths_masked(
            &profile,&background,&stationary,mask).is_err());
    }

    #[test]
    fn profile_is_valid() { RigidProfile::a1_reference().unwrap(); }

    /// Small recorded-data fixture, NOT fields synthesized from the profile
    /// currently under test. Captured with the 3-board A1 V1 demo at gaps
    /// 25/30/40 mm while the carrier was moving in X or Y.
    ///
    /// This must fail if any bundled magnet polarity is inadvertently
    /// reversed again, or if coordinate/magnetic-model changes move fitted
    /// XYZ substantially or push field residuals above acceptance.
    #[test]
    fn measured_a1_three_gap_moving_fit_polarity_regression() {
        let profile = RigidProfile::a1_reference().expect("bundled A1 profile");
        let mut raw_ut = [[[[0.0_f64; 3]; 16]; 3]; 4];
        let mut rows_seen = [[false; 3]; 4];

        for row in include_str!("../testdata/a1_three_gap_fields_ut.csv").lines() {
            if row.is_empty() || row.starts_with('#') {
                continue;
            }
            let mut fields = row.split(',');
            let stage = match fields.next().expect("stage") {
                "background" => 0,
                "25" => 1,
                "30" => 2,
                "40" => 3,
                value => panic!("unknown recorded stage {value}"),
            };
            let board: usize = fields.next().expect("board").parse().expect("board ID");
            assert!(board < 3, "unexpected board ID");
            assert!(!rows_seen[stage][board], "duplicate recorded stage/board");
            rows_seen[stage][board] = true;
            let values: Vec<f64> = fields.map(|s| s.parse().expect("recorded µT")).collect();
            assert_eq!(values.len(), 16 * 3, "truncated measured board frame");
            for sensor in 0..16 {
                raw_ut[stage][board][sensor] = [
                    values[sensor*3],
                    values[sensor*3+1],
                    values[sensor*3+2],
                ];
            }
        }
        assert!(rows_seen.iter().flatten().all(|&seen| seen), "incomplete real-data fixture");

        // The measured BG is a stationary median of the first 8 seconds.
        // The expected poses come from independently reconstructing the
        // actual XY motion and commanded 25/30/40 mm gap sequence.
        let expected_translation = [
            [-4.926, -0.078, 26.650],
            [ 1.299, -0.111, 31.652],
            [-0.017, -2.052, 41.672],
        ];
        let gaps = [25, 30, 40];
        for case in 0..3 {
            let mut observations = Vec::with_capacity(48);
            for board in &profile.boards {
                let b = board.raw_board_id as usize;
                for sensor in 0..16 {
                    let observed_raw_mt = raw_ut[case+1][b][sensor].map(|v| v / 1000.0);
                    let background_mt = raw_ut[0][b][sensor].map(|v| v / 1000.0);
                    let corrected = mat_vec(
                        board.raw_to_world,
                        sub(observed_raw_mt, background_mt),
                    );
                    let gain = board.sensor_gains.as_ref()
                        .map(|g| g[sensor]).unwrap_or(1.0);
                    let measured_mt = std::array::from_fn(|i| {
                        corrected[i] / gain - board.background_mt[i]
                    });
                    observations.push(Observation {
                        sensor_mm: board.sensors_mm[sensor],
                        measured_mt,
                    });
                }
            }

            let xyz = expected_translation[case];
            let seed = [0.0, 0.0, xyz[2], 0.0, 0.0, 0.0];
            let fit = optimize_pose(&profile, &observations, seed)
                .unwrap_or_else(|| panic!("{} mm: optimization failed", gaps[case]));
            assert!(
                fit.rmse_mt < profile.max_rmse_mt,
                "{} mm: recorded moving pose RMSE {:.4} mT exceeds {:.4} mT",
                gaps[case], fit.rmse_mt, profile.max_rmse_mt,
            );
            assert_eq!(fit.sensor_count, 48);
            for (axis, expected) in xyz.iter().enumerate() {
                assert!(
                    (fit.pose[axis] - expected).abs() < 0.75,
                    "{} mm: XYZ axis {} recovered {:.3} mm, expected {:.3} mm",
                    gaps[case], axis, fit.pose[axis], expected,
                );
            }

            // Ensure each of the three signs is genuinely constrained
            // by measured fields, not merely checked by a literal
            // sign assertion in the configuration file.
            for magnet_index in 0..3 {
                let mut wrong_polarity = profile.clone();
                wrong_polarity.magnets[magnet_index].remanence_mt *= -1.0;
                let residuals = residual(&wrong_polarity, &observations, fit.pose)
                    .expect("finite wrong-polarity residuals");
                let wrong_rmse = (
                    residuals.iter().map(|r| r*r).sum::<f64>() / residuals.len() as f64
                ).sqrt();
                assert!(
                    wrong_rmse > profile.max_rmse_mt,
                    "{} mm: magnet {} sign flip unexpectedly fits measured fields",
                    gaps[case], magnet_index,
                );
            }
        }
    }


    /// Replays *measured* raw fields from the second A1 demo through the
    /// production frame -> synchronization -> job -> completion path.
    /// The approach to 25 mm previously got stuck using a far-field pose
    /// on the XYZ bounds: warm-only RMSE rose to roughly 1.6 mT while a
    /// properly initialized fit remained <0.04 mT.
    #[test]
    fn measured_a1_live_approach_recovers_from_far_field_seed() {
        let mut recorded = [[[[0.0_f32; 3]; 16]; 3]; 7];
        let mut present = [[false; 3]; 7];
        for line in include_str!("../testdata/a1_second_demo_live_approach_ut.csv").lines() {
            if line.is_empty() || line.starts_with('#') { continue; }
            let mut fields = line.split(',');
            let stage = match fields.next().expect("stage") {
                "background" => 0,
                "weak" => 1,
                "approach" => 2,
                "moving" => 3,
                "gap25" => 4,
                "gap30" => 5,
                "gap40" => 6,
                stage => panic!("unexpected measured stage {stage}"),
            };
            let board: usize = fields.next().expect("board ID").parse().unwrap();
            assert!(board < 3 && !present[stage][board]);
            present[stage][board] = true;
            let fields: Vec<f32> = fields.map(|v| v.parse().expect("raw microtesla")).collect();
            assert_eq!(fields.len(), 48);
            for sensor in 0..16 {
                recorded[stage][board][sensor] = [
                    fields[3*sensor], fields[3*sensor+1], fields[3*sensor+2],
                ];
            }
        }
        assert!(present.iter().flatten().all(|&ready| ready));

        let mut live = RigidLiveFit::default();
        live.set_profile(RigidProfile::a1_reference().unwrap());
        live.set_presence(BoardPresence { board_mask: 0b111, sensor_masks: [0xffff; 3] });

        for stage in 0..7 {
            // A weak far-field measurement can be accepted while XYZ lies on
            // optimizer bounds. Force that *observed* failure condition before
            // the recorded moving-approach frame to make the test deterministic.
            if stage == 3 {
                live.result = Some(RigidFitResult {
                    pose: [30.0, 30.0, 65.0, 0.0, 0.0, 0.0],
                    rmse_mt: 0.05,
                    sensor_count: 48,
                });
            }
            let mut job = None;
            // Provide two nearby real-field board cycles per sampled stage so
            // the app's normal three-board temporal interpolation is exercised.
            // Timestamps here are replay ticks; magnetic XYZ triples are from
            // the actual second demo's captured complete board frames.
            for cycle in 0..2 {
                for board in 0..3 {
                    let mut frame = BoardFrame::default();
                    frame.board_id = board as u16;
                    frame.frame_id = (2 * stage + cycle) as u32;
                    frame.sensor_mask = 0xffff;
                    frame.base_time_us = 1_000_000 * (stage as u64 + 1)
                        + 30_000 * cycle as u64 + 3_000 * board as u64;
                    for (sensor, sample) in frame.samples.iter_mut().enumerate() {
                        let value = recorded[stage][board][sensor];
                        sample.bx_ut = value[0];
                        sample.by_ut = value[1];
                        sample.bz_ut = value[2];
                        sample.time_offset_us = 175 * sensor as u16;
                    }
                    if let Some(next) = live.receive_frame(&frame, true) {
                        assert!(job.is_none(), "more than one in-flight fit");
                        job = Some(next);
                    }
                }
            }
            if stage == 0 {
                assert!(job.is_none(), "no fit should run without background");
                live.capture_a1_background().expect("recorded background");
                continue;
            }
            let job = job.unwrap_or_else(|| panic!("no interpolated fit at stage {stage}"));
            assert!(!job.cold_start || stage == 1);
            if stage == 3 {
                assert_eq!(&job.seed[..3], &[30.0, 30.0, 65.0]);
                let warm_only = optimize_pose(&job.profile, &job.observations, job.seed)
                    .expect("finite trapped warm-start fit");
                assert!(
                    warm_only.rmse_mt > job.profile.max_rmse_mt,
                    "regression fixture no longer triggers trapped-seed failure: {:.3} mT",
                    warm_only.rmse_mt,
                );
            }
            let completion = job.run();
            let fit = completion.result.as_ref().expect("optimizer returned pose");
            assert!(
                fit.rmse_mt < 0.15,
                "stage {stage} was rejected: {:.4} mT", fit.rmse_mt,
            );
            live.apply_completion(completion);
            assert_eq!(live.summary().rejected, 0, "live rejection at stage {stage}");
            if stage == 4 {
                live.reset_zero();
                assert!(live.summary().zero_ready);
            }
        }
        assert_eq!(live.summary().completed, 6);
        assert_eq!(live.summary().rejected, 0);
    }

    #[test]
    fn rodrigues_is_orthogonal_and_rotates_axes() {
        let r = rodrigues([0.0,0.0,PI/2.0]);
        let x = mat_vec(r,[1.0,0.0,0.0]);
        assert!((x[0]).abs()<1e-10 && (x[1]-1.0).abs()<1e-10);
        let ortho = mul_matrix(transpose(r),r);
        for i in 0..3 { for j in 0..3 {
            assert!((ortho[i][j] - if i==j {1.0} else {0.0}).abs()<1e-10);
        }}
    }

    #[test]
    fn synthetic_joint_pose_recovery() {
        let profile = RigidProfile::a1_reference().unwrap();
        let truth = [1.5,-1.3,32.0,0.03,-0.025,0.04];
        let rotation = rodrigues([truth[3],truth[4],truth[5]]);
        let sources = profile.magnets.iter().map(|m| {
            let center = add(add(profile.origin_mm,[truth[0],truth[1],truth[2]]),
                             mat_vec(rotation,sub(m.center_mm,profile.origin_mm)));
            quadrature(m,center,mat_vec(rotation,m.axis))
        }).collect::<Vec<_>>();
        let observations = profile.boards.iter().flat_map(|b|
            b.sensors_mm.iter().map(|&sensor_mm| Observation {
                sensor_mm, measured_mt: predict(sensor_mm,&sources)
            })
        ).collect::<Vec<_>>();
        let fit = optimize_pose(&profile,&observations,[0.0,0.0,30.0,0.0,0.0,0.0]).unwrap();
        for i in 0..3 {assert!((fit.pose[i]-truth[i]).abs()<0.05);}
        for i in 3..6 {assert!((fit.pose[i]-truth[i]).abs()<0.004);}
        assert!(fit.rmse_mt<1e-4);
    }

    #[test]
    fn choosing_a1_demo_loads_bundled_profile_and_requires_background() {
        let mut live = RigidLiveFit::default();
        live.select_location_preset(MagnetLocationPreset::A1Demo);
        let status = live.summary();
        assert_eq!(status.location_preset, Some(MagnetLocationPreset::A1Demo));
        assert!(status.enabled);
        assert!(status.profile_name.as_deref().is_some_and(|n| n.starts_with("A1 ")));
        assert!(!status.a1_background_ready);
        assert!(!status.zero_ready);
        assert!(status.status.contains("Capture A1 background"));
        // Reselecting the A1 preset keeps its full fitting profile ready.
        live.select_location_preset(MagnetLocationPreset::A1Demo);
        assert!(live.enabled());
        // An A1 fit must not be reused with Gamma Knife coordinates.
        live.select_location_preset(MagnetLocationPreset::RotationStage);
        assert!(live.profile.is_none());
        assert!(!live.enabled());
        live.select_location_preset(MagnetLocationPreset::A1Demo);
        assert!(live.enabled());
    }

    #[test]
    fn stage_selection_never_reuses_incompatible_calibration() {
        let mut live = RigidLiveFit::default();
        live.set_profile(RigidProfile::a1_reference().unwrap());
        assert!(live.enabled());
        live.select_location_preset(MagnetLocationPreset::LinearStageCt);
        assert!(!live.enabled());
        assert!(live.profile.is_none());
        // A location-only stage selection cannot enable fitting without
        // importing a matching full calibration profile.
        let mut ct_like = RigidProfile::a1_reference().unwrap();
        ct_like.coordinate_frame = Some("gk_may15_ct".to_owned());
        for (magnet, center) in ct_like.magnets.iter_mut()
            .zip(MagnetLocationPreset::LinearStageCt.centers_mm()) {
            magnet.center_mm = center;
        }
        live.set_profile(ct_like);
        assert_eq!(live.summary().location_preset, Some(MagnetLocationPreset::LinearStageCt));
        assert!(live.enabled());
        live.select_location_preset(MagnetLocationPreset::RotationStage);
        assert!(!live.enabled());
        assert!(live.profile.is_none());
    }

    #[test]
    fn cylinder_quadrature_matches_analytic_on_axis() {
        let magnet = RigidMagnet {
            center_mm: [0.0,0.0,0.0], axis: [0.0,0.0,1.0],
            diameter_mm: 7.9375, thickness_mm: 6.35, remanence_mt: 1480.0,
        };
        let z: f64 = 30.0;
        let r = magnet.diameter_mm * 0.5;
        let half = magnet.thickness_mm * 0.5;
        let expected = magnet.remanence_mt*0.5 * (
            (z+half) / ((z+half).powi(2)+r*r).sqrt()
            - (z-half) / ((z-half).powi(2)+r*r).sqrt()
        );
        let actual = predict([0.0,0.0,z], &[quadrature(&magnet,magnet.center_mm,magnet.axis)]);
        assert!(((actual[2]-expected)/expected).abs()<0.005);
        assert!(actual[0].abs()<1e-8 && actual[1].abs()<1e-8);
    }

    #[test]
    fn synchronized_frames_create_one_job_and_reset_invalidates_it() {
        let mut live = RigidLiveFit::default();
        live.set_profile(RigidProfile::a1_reference().unwrap());
        live.set_presence(BoardPresence {
            board_mask: 0b111, sensor_masks: [0xffff;3],
        });
        let mut job = None;
        for cycle in 0..4 {
            for board_id in 0..3 {
                let mut frame = BoardFrame::default();
                frame.board_id = board_id;
                frame.frame_id = cycle;
                frame.sensor_mask = 0xffff;
                frame.base_time_us = 100_000+100_000*cycle as u64+board_id as u64;
                for sample in &mut frame.samples {sample.bz_ut = 300.0;}
                job = live.receive_frame(&frame, true).or(job);
            }
            if cycle == 1 {
                assert!(job.is_none(), "A1 must not fit without a background capture");
                live.capture_a1_background().unwrap();
            }
        }
        let job = job.expect("Three bracketed board streams must provide a joint fit job");
        assert_eq!(job.observations.len(),48);
        assert!(live.summary().busy);
        live.reset_stream();
        live.apply_completion(RigidFitCompletion {
            generation: job.generation, time_us:job.time_us,
            result:Some(RigidFitResult {pose: [0.0;6],rmse_mt:0.0,sensor_count:48}),
            elapsed_ms: 1.0,
        });
        assert!(live.summary().result.is_none());
    }

    #[test]
    fn raw_input_fault_latches_and_rejects_even_same_generation_late_completion() {
        let mut rigid = RigidLiveFit::default();
        let old_generation = rigid.generation;
        let reference_result = RigidFitResult {
            pose: [0.0; 6], rmse_mt: 0.001, sensor_count: 48,
        };
        rigid.result = Some(reference_result.clone());
        rigid.zero_pose = Some([0.0; 6]);
        rigid.xyz.push_back(RigidXyzPoint {
            time_s: 1.0, break_before: false, dx_mm: 1.0, dy_mm: 0.0, dz_mm: 0.0,
        });
        rigid.hdmm_history.push_back(DisplacementPoint {
            time_s: 1.0, break_before: false, displacement_mm: 1.0,
        });
        rigid.block_unreliable_input(
            "raw Board 0 sensor 12 Bz sudden 10.0 mT step".into()
        );
        assert!(rigid.generation != old_generation);
        assert!(rigid.input_unreliable().unwrap().contains("sensor 12"));
        assert!(rigid.summary().input_unreliable.is_some());
        assert!(rigid.summary().result.is_none());
        assert!(rigid.summary().zero_ready);
        assert!(rigid.summary().hdmm_current_mm.is_none());
        assert_eq!(rigid.summary().xyz_history.len(), 1);
        assert_eq!(rigid.summary().hdmm_history.len(), 1);
        rigid.reset_zero();
        assert!(rigid.status.contains("INPUT UNRELIABLE"));

        // Both old completions and a completion with a forged/matched new
        // generation must be ignored when the fault remains latched.
        for generation in [old_generation, rigid.generation] {
            rigid.apply_completion(RigidFitCompletion {
                generation, time_us: 1_000_000,
                result: Some(reference_result.clone()), elapsed_ms: 2.0,
            });
        }
        assert_eq!(rigid.completed, 0);
        assert!(rigid.result.is_none());
        assert!(!rigid.busy);
        rigid.stop_stream();
        assert!(rigid.status.contains("INPUT UNRELIABLE"));
        rigid.reset_stream(); // Changing profile/receiver must not clear QC.
        assert!(rigid.input_unreliable().is_some());
        assert!(rigid.status.contains("INPUT UNRELIABLE"));
        rigid.reset_input_guard_for_new_acquisition();
        assert!(rigid.input_unreliable().is_none());
    }

    #[test]
    fn acknowledge_fault_preserves_rigid_zero_and_inserts_a_gap() {
        let mut rigid = RigidLiveFit::default();
        let mut profile = RigidProfile::a1_reference().unwrap();
        profile.coordinate_frame = Some("DICOM_LPS_mm".into());
        rigid.set_experimental_gk_profile(profile, Some([[[0.0; 3]; 16]; 3]));
        rigid.set_hdmm_target_lps([1., 2., 3.]).unwrap();
        let completion = |generation, time_us, x| RigidFitCompletion {
            generation, time_us, elapsed_ms: 1.,
            result: Some(RigidFitResult { pose: [x, 0., 0., 0., 0., 0.], rmse_mt: 0.001, sensor_count: 48 }),
        };
        let before = rigid.generation;
        rigid.apply_completion(completion(before, 1_000_000, 2.));
        rigid.apply_completion(completion(before, 1_100_000, 3.));
        rigid.block_unreliable_input("test step".into());
        assert!(rigid.acknowledge_input_fault());
        assert!(!rigid.acknowledge_input_fault());
        assert_eq!(rigid.zero_pose.unwrap()[0], 2.);
        assert_eq!(rigid.first_time_us, Some(1_000_000));
        assert!(rigid.frames.iter().all(VecDeque::is_empty));
        rigid.apply_completion(completion(before, 1_500_000, 20.));
        assert!(rigid.result.is_none());
        rigid.apply_completion(completion(rigid.generation, 2_000_000, 5.));
        let xyz = rigid.xyz.back().unwrap();
        assert!(xyz.break_before);
        assert_eq!(rigid.xyz.len(), 3);
        assert_eq!(xyz.time_s, 1.);
        assert_eq!(xyz.dx_mm, 3.);
        assert!(rigid.rotation.back().unwrap().break_before);
        assert!(rigid.displacement.back().unwrap().break_before);
        assert!(rigid.hdmm_history.back().unwrap().break_before);
        assert_eq!(rigid.summary().hdmm_current_mm, Some(3.));
    }

    #[test]
    fn stopping_stream_preserves_rigid_plots_but_invalidates_pending_fit() {
        let mut live = RigidLiveFit::default();
        live.set_profile(RigidProfile::a1_reference().unwrap());
        let generation = live.generation;
        live.apply_completion(RigidFitCompletion {
            generation, time_us: 1_000_000,
            result: Some(RigidFitResult {
                pose: [0.0, 0.0, 25.0, 0.0, 0.0, 0.0],
                rmse_mt: 0.03, sensor_count: 48,
            }),
            elapsed_ms: 5.0,
        });
        live.reset_zero();
        live.apply_completion(RigidFitCompletion {
            generation, time_us: 2_000_000,
            result: Some(RigidFitResult {
                pose: [5.0, -3.0, 25.0, 0.0, 0.0, 0.0],
                rmse_mt: 0.03, sensor_count: 48,
            }),
            elapsed_ms: 5.0,
        });
        let before = live.summary();
        assert!(before.zero_ready);
        assert_eq!(before.xyz_history.len(), 1);
        assert_eq!(before.rotation_history.len(), 1);
        assert_eq!(before.displacement_history.len(), 1);

        live.stop_stream();
        let stopped = live.summary();
        assert!(stopped.status.contains("stopped"));
        assert!(stopped.zero_ready);
        assert_eq!(stopped.completed, before.completed);
        assert_eq!(stopped.rejected, before.rejected);
        assert_eq!(stopped.xyz_history.len(), before.xyz_history.len());
        assert_eq!(stopped.rotation_history.len(), before.rotation_history.len());
        assert_eq!(stopped.displacement_history.len(), before.displacement_history.len());
        assert_eq!(stopped.xyz_history[0].dx_mm, 5.0);
        assert_eq!(stopped.xyz_history[0].dy_mm, -3.0);
        assert_eq!(stopped.result.unwrap().pose, [5.0, -3.0, 25.0, 0.0, 0.0, 0.0]);
        assert!(live.frames.iter().all(VecDeque::is_empty));
        assert!(!live.busy);

        // Any solver task launched before Stop must not change the frozen plot.
        live.apply_completion(RigidFitCompletion {
            generation, time_us: 3_000_000,
            result: Some(RigidFitResult {
                pose: [15.0, 0.0, 25.0, 0.0, 0.0, 0.0],
                rmse_mt: 0.03, sensor_count: 48,
            }),
            elapsed_ms: 5.0,
        });
        assert_eq!(live.summary().xyz_history.len(), 1);
        assert_eq!(live.summary().completed, before.completed);
    }

    #[test]
    fn accepted_rigid_poses_produce_signed_xyz_and_zero_reset() {
        let mut live = RigidLiveFit::default();
        live.set_profile(RigidProfile::a1_reference().unwrap());
        let generation = live.generation;
        for (time_us, dx, dy) in [(1_000_000, 0.0, 0.0), (2_000_000, 5.0, -5.0)] {
            live.apply_completion(RigidFitCompletion {
                generation, time_us,
                result: Some(RigidFitResult {
                    pose: [dx, dy, 30.0, 0.0, 0.0, 0.0],
                    rmse_mt: 0.0, sensor_count: 48,
                }),
                elapsed_ms: 1.0,
            });
        }
        let history = live.summary().xyz_history;
        assert_eq!(history.len(), 2);
        assert_eq!(history[1].dx_mm, 5.0);
        assert_eq!(history[1].dy_mm, -5.0);
        assert_eq!(history[1].dz_mm, 0.0);
        assert_eq!(history[1].time_s, 1.0);
        live.reset_zero();
        assert!(live.summary().xyz_history.is_empty());
    }

    #[test]
    fn independent_mode_keeps_raw_background_frames_without_running_rigid_solver() {
        let mut live = RigidLiveFit::default();
        live.set_profile(RigidProfile::a1_reference().unwrap());
        live.set_presence(BoardPresence {
            board_mask: 0b111,
            sensor_masks: [0xffff; 3],
        });
        for cycle in 0..2 {
            for board_id in 0..3 {
                let mut frame = BoardFrame::default();
                frame.board_id = board_id;
                frame.frame_id = cycle;
                frame.sensor_mask = 0xffff;
                frame.base_time_us = 100_000 + 100_000 * cycle as u64 + board_id as u64;
                for (index, sample) in frame.samples.iter_mut().enumerate() {
                    sample.bz_ut = (board_id as f32 * 100.0) + index as f32;
                }
                assert!(live.receive_frame(&frame, false).is_none());
            }
        }
        assert_eq!(live.summary().completed, 0);
        let raw = live.capture_a1_background().expect("capture works without rigid fitting");
        assert_eq!(raw[1][7][2], 0.107); // raw 107 microtesla -> 0.107 mT
        assert!(live.summary().a1_background_ready);
    }

    #[test]
    fn stream_restarts_from_last_pose_but_establishes_fresh_zero() {
        let mut live=RigidLiveFit::default();
        live.set_profile(RigidProfile::a1_reference().unwrap());
        let old_generation=live.generation;
        let previous=[4.0,1.0,30.0,0.01,0.0,0.0];
        live.apply_completion(RigidFitCompletion {
            generation:old_generation, time_us:1_000_000,
            result:Some(RigidFitResult {pose:previous,rmse_mt:0.02,sensor_count:48}),
            elapsed_ms:1.0,
        });
        assert!(live.summary().zero_ready);
        live.stop_stream();
        live.start_new_acquisition();
        assert_eq!(live.reacquisition_seed,Some(previous));
        assert!(live.summary().result.is_none());
        assert!(!live.summary().zero_ready);
        assert!(live.summary().displacement_history.is_empty());
        assert!(live.summary().xyz_history.is_empty());
        assert!(live.summary().rotation_history.is_empty());
        // Results from before restart are never accepted.
        live.apply_completion(RigidFitCompletion {
            generation:old_generation,time_us:2_000_000,
            result:Some(RigidFitResult {pose:previous,rmse_mt:0.0,sensor_count:48}),
            elapsed_ms:1.0,
        });
        assert!(live.summary().result.is_none());
        let new_pose=[8.0,2.0,31.0,0.0,0.0,0.0];
        live.apply_completion(RigidFitCompletion {
            generation:live.generation,time_us:3_000_000,
            result:Some(RigidFitResult {pose:new_pose,rmse_mt:0.0,sensor_count:48}),
            elapsed_ms:1.0,
        });
        assert_eq!(live.summary().translation_from_zero,Some([0.0;3]));
        assert!(live.reacquisition_seed.is_none());
        live.invalidate_for_gk_calibration();
        assert!(live.reacquisition_seed.is_none());
        assert!(!live.summary().zero_ready);
    }

    #[test]
    fn predicted_hdmm_marker_includes_rigid_rotation_and_translation() {
        let mut profile=RigidProfile::a1_reference().unwrap();
        profile.coordinate_frame=Some("DICOM_LPS_mm".into());
        profile.origin_mm=[0.0;3];
        let marker=[100.0,0.0,0.0];
        let a=rigid_point_at_pose(&profile,[0.0;6],marker);
        let b=rigid_point_at_pose(
            &profile,[0.0,0.0,0.0,0.0,0.0,PI/2.0],marker);
        assert!((dot(sub(b,a),sub(b,a)).sqrt()-100.0*2.0_f64.sqrt()).abs()<1e-8);
        let mut fit=RigidLiveFit::default();
        fit.set_profile(profile);
        fit.set_hdmm_target_lps(marker).unwrap();
        let generation=fit.generation;
        for (time_us,rotation) in [(1_000_000,0.0),(2_000_000,PI/2.0)] {
            fit.apply_completion(RigidFitCompletion {
                generation,time_us,
                result:Some(RigidFitResult {
                    pose:[0.0,0.0,0.0,0.0,0.0,rotation],rmse_mt:0.0,sensor_count:48
                }),elapsed_ms:1.0
            });
        }
        assert!((fit.summary().hdmm_current_mm.unwrap()-100.0*2.0_f64.sqrt()).abs()<1e-8);
        fit.reset_zero();
        assert!(fit.summary().hdmm_history.is_empty());
        fit.invalidate_for_gk_calibration();
        assert!(!fit.summary().hdmm_point_ready);
    }

    #[test]
    fn interpolation_refuses_unbracketed_samples() {
        let mut q = VecDeque::new();
        q.push_back(BoardSnapshot {time_us:100,fields_mt:[Some([0.0;3]);16]});
        q.push_back(BoardSnapshot {time_us:200,fields_mt:[Some([2.0;3]);16]});
        assert_eq!(interpolate(&q,150).unwrap()[0],Some([1.0;3]));
        assert!(interpolate(&q,250).is_none());
    }
}

// Separate research-only frozen-pose scorer. Compiled only for cargo test.
#[cfg(test)]
#[path = "gk1112_frozen_audit.rs"]
mod gk1112_frozen_audit;


#[cfg(test)]
mod dynamic_masking_tests {
    use super::*;
    use crate::channel_mask::BoardRange;

    fn synthetic_profile() -> RigidProfile {
        let mut p = RigidProfile::a1_reference().unwrap();
        p.name = "synthetic dynamic-masking fixture".into();
        p
    }

    const TRUTH: [f64; 6] = [1.5, -1.3, 32.0, 0.03, -0.025, 0.04];

    /// Raw-axis fields (mT) of the profile at `pose`.
    fn raw_fields(p: &RigidProfile, pose: [f64; 6]) -> [[[f64; 3]; 16]; 3] {
        let world = forward_board_fields_mt(p, pose);
        let mut raw = [[[0.0; 3]; 16]; 3];
        for b in &p.boards {
            let id = b.raw_board_id as usize;
            for s in 0..16 {
                // Invert the observation model: world = R raw / gain - background_mt.
                let gain = b.sensor_gains.as_ref().map(|g| g[s]).unwrap_or(1.0);
                raw[id][s] = mat_vec(invert_3(b.raw_to_world), scale(add(world[id][s], b.background_mt), gain));
            }
        }
        raw
    }

    fn all_valid() -> [[[bool; 3]; 16]; 3] { [[[true; 3]; 16]; 3] }

    #[test]
    fn masked_fit_with_every_axis_is_identical_to_the_default_path() {
        let p = synthetic_profile();
        let raw = raw_fields(&p, TRUTH);
        let seed = [0.0, 0.0, 30.0, 0.0, 0.0, 0.0];
        let default = default_replay_job(&p, &raw, seed, false, 0).run().result.unwrap();
        let obs = replay_axis_observations(&p, &raw, &all_valid());
        let masked = fit_masked(&p, &obs, seed, false, DEC01_NOISE_MT, &ConditioningThresholds::default());
        assert_eq!(masked.result.unwrap().pose, default.pose, "identical rows must give an identical pose");
    }

    #[test]
    fn an_excluded_wrapped_axis_never_reaches_the_solver() {
        let p = synthetic_profile();
        let mut raw = raw_fields(&p, TRUTH);
        let period = 2.0 * 4.9152;
        raw[1][3][0] -= period;   // a wrapped reading on board 1 sensor 3 X
        let seed = [0.0, 0.0, 30.0, 0.0, 0.0, 0.0];
        let mut valid = all_valid();
        valid[1][3][0] = false;
        let obs = replay_axis_observations(&p, &raw, &valid);
        assert!(obs.iter().any(|o| o.board == 1 && o.sensor == 3 && o.axes == [false, true, true]));
        let fit = fit_masked(&p, &obs, seed, false, DEC01_NOISE_MT, &ConditioningThresholds::default());
        let r = fit.result.unwrap();
        for i in 0..3 { assert!((r.pose[i] - TRUTH[i]).abs() < 0.05); }
        assert!(r.rmse_mt < 1e-3, "masked rows fit the model, rmse {}", r.rmse_mt);
        // The same reading passed to the default path corrupts the fit.
        let unmasked = default_replay_job(&p, &raw, seed, false, 0).run().result.unwrap();
        assert!(unmasked.rmse_mt > 0.3);
    }

    #[test]
    fn weak_geometry_never_yields_a_valid_pose() {
        let p = synthetic_profile();
        let raw = raw_fields(&p, TRUTH);
        let th = ConditioningThresholds::default();
        for keep_board in 0..3 {
            let valid: [[[bool; 3]; 16]; 3] = std::array::from_fn(|b| [[b == keep_board; 3]; 16]);
            let obs = replay_axis_observations(&p, &raw, &valid);
            let fit = fit_masked(&p, &obs, TRUTH, false, DEC01_NOISE_MT, &th);
            let why = fit.status.expect_err("one board alone is rank deficient for six DOF");
            assert!(why.contains("spatial support"), "{why}");
        }
        // Two sensors per board: too few axes per board.
        let valid: [[[bool; 3]; 16]; 3] = std::array::from_fn(|_| std::array::from_fn(|s| [s == 5 || s == 10; 3]));
        let obs = replay_axis_observations(&p, &raw, &valid);
        assert!(fit_masked(&p, &obs, TRUTH, false, DEC01_NOISE_MT, &th).status.is_err());
        // Intact geometry passes.
        let obs = replay_axis_observations(&p, &raw, &all_valid());
        let fit = fit_masked(&p, &obs, TRUTH, false, DEC01_NOISE_MT, &th);
        assert!(fit.status.is_ok(), "{:?} {:?}", fit.status, fit.conditioning);
        let c = fit.conditioning.unwrap();
        assert_eq!(c.rank, 6);
    }

    #[test]
    fn rank_deficient_jacobian_is_reported() {
        let p = synthetic_profile();
        let raw = raw_fields(&p, TRUTH);
        // A single sensor: three rows cannot determine six parameters.
        let valid: [[[bool; 3]; 16]; 3] = std::array::from_fn(|b| std::array::from_fn(|s| [b == 0 && s == 0; 3]));
        let obs = replay_axis_observations(&p, &raw, &valid);
        let c = pose_conditioning(&p, &obs, TRUTH, DEC01_NOISE_MT, &ConditioningThresholds::default()).unwrap();
        assert!(c.rank < 6, "{c:?}");
        assert!(pose_gate(&c, &ConditioningThresholds::default(), 0.0, 1.0, true).is_err());
    }

    fn frame(board: u16, id: u32, time_us: u64, raw: &[[f64; 3]; 16]) -> BoardFrame {
        let mut f = BoardFrame::default();
        f.board_id = board;
        f.frame_id = id;
        f.sensor_mask = 0xffff;
        f.base_time_us = time_us;
        for (s, sample) in f.samples.iter_mut().enumerate() {
            sample.bx_ut = (raw[s][0] * 1000.0) as f32;
            sample.by_ut = (raw[s][1] * 1000.0) as f32;
            sample.bz_ut = (raw[s][2] * 1000.0) as f32;
        }
        f
    }

    #[test]
    fn live_dynamic_path_excludes_wraps_marks_stale_and_needs_explicit_requalification() {
        let p = synthetic_profile();
        let mut raw = raw_fields(&p, TRUTH);
        let wide = BoardRange::verified(0, 0, 0xC).unwrap();
        let mut live = RigidLiveFit::default();
        live.set_profile(p.clone());
        live.set_presence(BoardPresence { board_mask: 0b111, sensor_masks: [0xffff; 3] });
        live.enable_dynamic_masking([Some(wide.clone()), Some(wide.clone()), Some(wide.clone())]);
        let mut time = 1_000_000u64;
        let mut id = 0u32;
        let mut feed = |live: &mut RigidLiveFit, raw: &[[[f64; 3]; 16]; 3]| -> Option<MaskedFitJob> {
            id += 1; time += 29_000;
            let mut job = None;
            for b in 0..3u16 { job = live.receive_frame_dynamic(&frame(b, id, time + b as u64, &raw[b as usize]), true).or(job); }
            job
        };
        // No job during the 50-frame startup baseline.
        for _ in 0..50 { if let Some(job) = feed(&mut live, &raw) { live.apply_masked_completion(job.run()); } }
        assert_ne!(live.summary().dynamic.unwrap().pose_status, PoseStatus::Valid);
        let mut valid_seen = false;
        for _ in 0..5 { if let Some(job) = feed(&mut live, &raw) { live.apply_masked_completion(job.run()); } }
        if live.summary().dynamic.unwrap().pose_status == PoseStatus::Valid { valid_seen = true; }
        assert!(valid_seen, "{:?}", live.summary().status);
        // A period-sized transition on board 2 sensor 7 Z: the axis must leave the fit.
        let period = wide.axes[2].period_mt();
        let z = raw[2][7][2];
        raw[2][7][2] = if z >= 0.0 { z - period } else { z + period };
        let mut checked = false;
        for round in 0..6 {
            if let Some(job) = feed(&mut live, &raw) {
                if round == 0 { live.apply_masked_completion(job.run()); continue; }   // may fit pre-step data
                // the first job after the step may bracket the step; afterwards the axis is NaN-free and excluded
                let excluded = job.observations.iter().any(|o| o.board == 2 && o.sensor == 7 && !o.axes[2])
                    || !job.observations.iter().any(|o| o.board == 2 && o.sensor == 7);
                assert!(excluded, "wrapped axis must be excluded");
                checked = true;
                live.apply_masked_completion(job.run());
            }
        }
        assert!(checked);
        assert!(live.summary().dynamic.unwrap().counters.wraps_away >= 1);
        // A failed check suppresses the current pose and labels the displayed one stale.
        let fake = MaskedFitCompletion { generation: live.generation, time_us: time + 1, elapsed_ms: 1.0, requal: None,
            outcome: MaskedFitOutcome { result: None, converged: false, conditioning: None, status: Err("condition 99.0".into()) } };
        live.busy = true;
        live.apply_masked_completion(fake);
        let s = live.summary();
        let d = s.dynamic.clone().unwrap();
        assert!(d.stale && matches!(d.pose_status, PoseStatus::Suppressed(_)));
        assert!(s.hdmm_current_mm.is_none());
        assert!(s.status.contains("STALE"));
        // Acknowledging an alert does not requalify the wrapped channel.
        assert!(!live.acknowledge_input_fault());
        assert_eq!(live.dynamic.as_ref().unwrap().mask.exclusion(2, 7, 2), Some(crate::channel_mask::Exclusion::WrappedBranch));
        // Explicit requalification starts a new baseline for every channel.
        live.requalify_channels();
        assert_eq!(live.dynamic.as_ref().unwrap().mask.exclusion(2, 7, 2), Some(crate::channel_mask::Exclusion::Startup));
        assert!(!live.take_dynamic_log().is_empty());
    }

    #[test]
    fn disabling_dynamic_masking_restores_the_default_path() {
        let mut live = RigidLiveFit::default();
        live.set_profile(synthetic_profile());
        live.enable_dynamic_masking([Some(BoardRange::inferred_dec01()), None, None]);
        assert!(live.dynamic_enabled());
        live.disable_dynamic_masking();
        assert!(!live.dynamic_enabled());
        assert!(live.summary().dynamic.is_none());
    }

    // ---- EXPERIMENTAL evidence gap requalification (HE-MASK-01, provisional)

    use crate::gap_requal::{evaluate, RequalRequest};

    fn wide() -> BoardRange { BoardRange::verified(0, 0, 0xC).unwrap() }

    fn single(p: &RigidProfile, raw: &[[[f64; 3]; 16]; 3], b: usize, s: usize, a: usize, v: f64) -> (usize, usize, usize, AxisObservation, f64) {
        let board = p.boards.iter().find(|x| x.raw_board_id as usize == b).unwrap();
        let mut r = raw[b][s];
        r[a] = v;
        let mut axes = [false; 3];
        axes[a] = true;
        let bg = board.background_raw_mt.as_ref().map(|x| x[s]).unwrap_or([0.0; 3]);
        (b, s, a, AxisObservation::new(board, s, r, bg, axes), wide().axes[a].half_range_mt)
    }

    fn request(p: &RigidProfile, raw: &[[[f64; 3]; 16]; 3], support: [[[bool; 3]; 16]; 3],
               cands: Vec<(usize, usize, usize, f64)>, seed: [f64; 6]) -> RequalRequest {
        RequalRequest {
            support: replay_axis_observations(p, raw, &support),
            candidates: cands.into_iter().map(|(b, s, a, v)| single(p, raw, b, s, a, v)).collect(),
            seed, cold_start: false,
        }
    }

    #[test]
    fn evidence_accepts_true_branch_and_rejects_a_period_shift_from_a_support_only_pose() {
        let p = synthetic_profile();
        let raw = raw_fields(&p, TRUTH);
        let period = wide().axes[0].period_mt();
        let mut support = all_valid();
        for s in 0..4 { support[0][s] = [false; 3]; }   // candidates are never support
        let cands = vec![(0, 0, 0, raw[0][0][0]), (0, 1, 1, raw[0][1][1] + period), (0, 2, 2, raw[0][2][2] - wide().axes[2].period_mt())];
        let d = evaluate(&p, &request(&p, &raw, support, cands, TRUTH), DEC01_NOISE_MT, &ConditioningThresholds::default());
        assert_eq!(d.reference_status, "gated");
        assert_eq!(d.accepted.iter().map(|x| (x.0, x.1, x.2)).collect::<Vec<_>>(), vec![(0, 0, 0)]);
        assert_eq!(d.rejected.len(), 2);
    }

    #[test]
    fn evidence_never_accepts_without_a_gated_support_pose() {
        let p = synthetic_profile();
        let raw = raw_fields(&p, TRUTH);
        let th = ConditioningThresholds::default();
        // All boards lost: no support at all.
        let d = evaluate(&p, &request(&p, &raw, [[[false; 3]; 16]; 3], vec![(0, 0, 0, raw[0][0][0])], TRUTH), DEC01_NOISE_MT, &th);
        assert!(d.reference.is_none() && d.accepted.is_empty(), "{d:?}");
        // One whole board lost: two boards fail the three-board gate.
        let support: [[[bool; 3]; 16]; 3] = std::array::from_fn(|b| [[b != 1; 3]; 16]);
        let d = evaluate(&p, &request(&p, &raw, support, vec![(1, 0, 0, raw[1][0][0])], TRUTH), DEC01_NOISE_MT, &th);
        assert!(d.reference.is_none() && d.accepted.is_empty(), "{d:?}");
    }

    #[test]
    fn self_consistent_shifted_group_is_rejected_because_it_never_enters_the_reference() {
        let p = synthetic_profile();
        let raw = raw_fields(&p, TRUTH);
        // Half of board 0, all shifted by one period together (correlated hidden wraps):
        // exactly consistent with each other, wrong against the support pose.
        let mut support = all_valid();
        let mut cands = Vec::new();
        for s in 0..8 { support[0][s] = [false; 3]; for a in 0..3 { cands.push((0, s, a, raw[0][s][a] + wide().axes[a].period_mt())); } }
        let d = evaluate(&p, &request(&p, &raw, support, cands, TRUTH), DEC01_NOISE_MT, &ConditioningThresholds::default());
        assert_eq!(d.reference_status, "gated");
        assert!(d.accepted.is_empty(), "{:?}", d.accepted);
        assert_eq!(d.rejected.len(), 24);
    }

    #[test]
    fn corrupted_support_or_a_bad_seed_never_admits_a_wrapped_candidate() {
        let p = synthetic_profile();
        let mut raw = raw_fields(&p, TRUTH);
        let wrapped = raw[0][0][0] + wide().axes[0].period_mt();
        for s in 0..16 { raw[1][s][2] += 2.0; }   // biased support board: wrong or rejected pose
        let mut support = all_valid();
        support[0][0] = [false; 3];
        for seed in [TRUTH, [9.0, -9.0, 20.0, 0.3, -0.3, 0.3]] {
            let d = evaluate(&p, &request(&p, &raw, support, vec![(0, 0, 0, wrapped)], seed), DEC01_NOISE_MT, &ConditioningThresholds::default());
            assert!(d.accepted.is_empty(), "seed {seed:?}: {d:?}");
        }
    }

    #[test]
    fn evidence_requalified_channels_never_support_until_explicit_requalification() {
        use crate::channel_mask::{ChannelMask, MaskThresholds};
        let r = wide();
        let mut m = ChannelMask::new(MaskThresholds::default(), [Some(r.clone()), Some(r.clone()), Some(r.clone())]);
        let mut t = 0u64;
        for _ in 0..60 { t += 29_000; m.observe(0, 0, 0, t, Some(1.0)); }
        assert!(m.is_support(0, 0, 0));
        t += 1_000_000;
        m.observe(0, 0, 0, t, Some(1.0));
        assert!(m.gap_pending(0, 0, 0) && !m.is_valid(0, 0, 0));
        assert!(m.requalify_gap_channel(0, 0, 0, t, "test".into()));
        for _ in 0..12 { t += 29_000; m.observe(0, 0, 0, t, Some(1.0)); }
        assert!(m.is_valid(0, 0, 0), "recovery streak completed");
        assert!(!m.is_support(0, 0, 0), "evidence-derived channel must not support others");
        m.requalify_all(t, "explicit");
        for _ in 0..60 { t += 29_000; m.observe(0, 0, 0, t, Some(1.0)); }
        assert!(m.is_support(0, 0, 0));
        // Only gap-unknown channels are eligible.
        m.observe(0, 0, 0, t + 29_000, Some(1.0 + 0.4 * r.axes[0].period_mt()));
        assert!(!m.gap_pending(0, 0, 0) && !m.requalify_gap_channel(0, 0, 0, t, "x".into()));
    }

    #[test]
    fn live_experimental_policy_readmits_partial_gaps_but_not_whole_stream_loss() {
        let p = synthetic_profile();
        let raw = raw_fields(&p, TRUTH);
        let mut live = RigidLiveFit::default();
        live.set_profile(p.clone());
        live.set_presence(BoardPresence { board_mask: 0b111, sensor_masks: [0xffff; 3] });
        live.enable_dynamic_masking([Some(wide()), Some(wide()), Some(wide())]);
        assert_eq!(live.gap_policy(), crate::channel_mask::GapPolicy::Strict, "strict is the default");
        assert!(live.set_gap_policy(crate::channel_mask::GapPolicy::EvidenceExperimental));
        let (mut time, mut id) = (1_000_000u64, 0u32);
        let mut step = |live: &mut RigidLiveFit, drop_b0: u16, time: &mut u64, id: &mut u32| {
            *id += 1; *time += 29_000;
            for b in 0..3u16 {
                let mut f = frame(b, *id, *time + b as u64, &raw[b as usize]);
                if b == 0 { f.sensor_mask &= !drop_b0; }
                if let Some(job) = live.receive_frame_dynamic(&f, true) { live.apply_masked_completion(job.run()); }
            }
        };
        for _ in 0..60 { step(&mut live, 0, &mut time, &mut id); }
        assert_eq!(live.summary().dynamic.unwrap().pose_status, PoseStatus::Valid);
        // Partial gap: four sensors of board 0 missing for ~0.45 s.
        for _ in 0..15 { step(&mut live, 0x000f, &mut time, &mut id); }
        step(&mut live, 0, &mut time, &mut id);
        let d = live.dynamic.as_ref().unwrap();
        assert!((0..4).all(|s| d.mask.gap_pending(0, s, 0) || d.mask.is_evidence_derived(0, s, 0)));
        for _ in 0..20 { step(&mut live, 0, &mut time, &mut id); }
        let d = live.dynamic.as_ref().unwrap();
        assert!((0..4).all(|s| (0..3).all(|a| d.mask.is_valid(0, s, a) && d.mask.is_evidence_derived(0, s, a))), "readmitted after evidence and recovery");
        // Whole-stream loss: one second with no frames from any board.
        time += 1_000_000;
        for _ in 0..30 { step(&mut live, 0, &mut time, &mut id); }
        let d = live.dynamic.as_ref().unwrap();
        assert_eq!(d.mask.active_axes(), [0, 0, 0], "no support, nothing readmitted");
        assert_ne!(live.summary().dynamic.unwrap().pose_status, PoseStatus::Valid);
        live.requalify_channels();
        for _ in 0..60 { step(&mut live, 0, &mut time, &mut id); }
        assert_eq!(live.summary().dynamic.unwrap().pose_status, PoseStatus::Valid, "explicit requalification restores the pose");
    }
}