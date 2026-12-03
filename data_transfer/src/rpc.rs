

use postcard_rpc::{endpoints, topics, TopicDirection};
use postcard_schema::Schema;
use postcard::experimental::max_size::MaxSize;
use serde::{Deserialize, Serialize};
use crate::conversions::MagneticField;

#[cfg_attr(feature = "use-defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Default, Serialize, Deserialize, Schema, PartialEq, MaxSize)]
pub struct SensorField {
    pub field: MagneticField,
    pub board_id: u16,
    pub frame_id: u32,
    pub position: (f32, f32, f32),
    pub address: u8,
    pub time: u64,
}

pub const SENSORS_PER_BOARD: usize = 16;

/// Canonical physical 4x4 MLX90393 sensor-center coordinates in firmware/address
/// order. The PCB spans 13.5 mm center-to-center across each axis, which means
/// three 4.5 mm intervals between four sensor centers.
///
/// The September 2026 A1/Aug-14 coordinate audit established that centered
/// KiCad X had previously been interpreted from the opposite PCB viewing side.
/// In the physical calibration view with JST connectors toward the user/front:
///
/// ```text
///      3   7  11  15
///      2   6  10  14
///      1   5   9  13
///      0   4   8  12
/// ```
///
/// Firmware coordinates use -Y for the front/JST edge. Acquisition/address
/// index advances along +Y first; adding four moves one column toward +X.
pub const SENSOR_POSITIONS_MM: [(f32, f32, f32); SENSORS_PER_BOARD] = [
    (-6.75, -6.75, 0.0),
    (-6.75, -2.25, 0.0),
    (-6.75,  2.25, 0.0),
    (-6.75,  6.75, 0.0),
    (-2.25, -6.75, 0.0),
    (-2.25, -2.25, 0.0),
    (-2.25,  2.25, 0.0),
    (-2.25,  6.75, 0.0),
    ( 2.25, -6.75, 0.0),
    ( 2.25, -2.25, 0.0),
    ( 2.25,  2.25, 0.0),
    ( 2.25,  6.75, 0.0),
    ( 6.75, -6.75, 0.0),
    ( 6.75, -2.25, 0.0),
    ( 6.75,  2.25, 0.0),
    ( 6.75,  6.75, 0.0),
];

#[cfg_attr(feature = "use-defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, Schema, PartialEq, MaxSize)]
pub struct BoardFrameSample {
    pub bx_ut: f32,
    pub by_ut: f32,
    pub bz_ut: f32,
    pub temperature_c: f32,
    pub time_offset_us: u16,
}

#[cfg_attr(feature = "use-defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Default, Serialize, Deserialize, Schema, PartialEq, MaxSize)]
pub struct BoardFrame {
    pub board_id: u16,
    pub frame_id: u32,
    pub sensor_mask: u16,
    pub base_time_us: u64,
    pub samples: [BoardFrameSample; SENSORS_PER_BOARD],
}

#[cfg_attr(feature = "use-defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Default, Serialize, Deserialize, Schema, PartialEq, MaxSize)]
pub struct MlxSensitivityConfig {
    pub gain: u8,       // 0..7
    pub resolution: u8, // 0..3, later map to 16/17/18/19-bit
    pub hall_conf: u8,  // 0 = 2-phase, 1 = 4-phase
}

#[cfg_attr(feature = "use-defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Default, Serialize, Deserialize, Schema, PartialEq, MaxSize)]
pub struct MlxSensitivityStatus {
    pub ok: bool,
    pub gain: u8,
    pub resolution: u8,
    pub hall_conf: u8,
}

pub const MLX_STARTUP: MlxSensitivityConfig = MlxSensitivityConfig {
    gain: 4,
    resolution: 0,
    hall_conf: 0xC,
};

impl MlxSensitivityConfig {
    pub fn valid(&self) -> bool {
        self.gain <= 7 && self.resolution <= 3 && matches!(self.hall_conf, 0 | 0xC)
    }

    /// Modify only GAIN_SEL, HALLCONF and the three RES fields.
    pub fn volatile_words(&self, reg0: u16, reg2: u16) -> (u16, u16) {
        (
            (reg0 & !0x007f) | (u16::from(self.gain) << 4) | u16::from(self.hall_conf),
            (reg2 & !0x07e0) | ((u16::from(self.resolution) * 0x15) << 5),
        )
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, Schema, PartialEq, Eq, MaxSize)]
pub enum MlxRegisterStatus {
    #[default]
    Unavailable,
    BusError,
    SensorError,
    Unsupported,
    ConversionMismatch,
    Verified,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, Schema, PartialEq, Eq, MaxSize)]
pub struct MlxSensorConfig {
    pub index: u8,
    pub address: u8,
    pub registers: [Option<u16>; 4], // 0x00, 0x01, 0x02, 0x24
    pub status: MlxRegisterStatus,
}

impl MlxSensorConfig {
    pub fn gain(&self) -> Option<u8> {
        self.registers[0].map(|w| ((w >> 4) & 7) as u8)
    }

    pub fn hall_conf(&self) -> Option<u8> {
        self.registers[0].map(|w| (w & 15) as u8)
    }

    pub fn resolution(&self) -> Option<[u8; 3]> {
        self.registers[2].map(|w| [((w >> 5) & 3) as u8, ((w >> 7) & 3) as u8, ((w >> 9) & 3) as u8])
    }

    pub fn temperature_compensation(&self) -> Option<bool> {
        self.registers[1].map(|w| w & 0x0400 != 0)
    }

    pub fn matches(&self, wanted: &MlxSensitivityConfig) -> bool {
        self.status == MlxRegisterStatus::Verified
            && self.gain() == Some(wanted.gain)
            && self.hall_conf() == Some(wanted.hall_conf)
            && self.resolution() == Some([wanted.resolution; 3])
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Schema, PartialEq, Eq, MaxSize)]
pub struct MlxBoardConfig {
    pub board_id: u16,
    pub present_mask: u16,
    pub busy: bool,
    pub sensors: [MlxSensorConfig; SENSORS_PER_BOARD],
}

#[cfg_attr(feature = "use-defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Default, Serialize, Deserialize, Schema, PartialEq, MaxSize)]
pub struct MlxTimingStatus {
    pub ok: bool,
    pub board_id: u16,
    pub sensor_index: u8,
    pub register_02_msb: u8,
    pub register_02_lsb: u8,
    pub osr: u8,
    pub dig_filt: u8,
    pub osr2: u8,
    pub magnetic_axis_conversion_time_us: u64,
    pub temperature_conversion_time_us: u64,
    pub xyz_t_single_measurement_time_us: u64,
}

pub const MAX_SENSOR_BOARDS: usize = 3;

#[cfg_attr(feature = "use-defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Default, Serialize, Deserialize, Schema, PartialEq, MaxSize)]
pub struct BoardPresence {
    pub board_mask: u8,
    pub sensor_masks: [u16; MAX_SENSOR_BOARDS],
}

endpoints! {
    list = ENDPOINT_LIST;
    | EndpointTy                | RequestTy     | ResponseTy            | Path              |
    | ----------                | ---------     | ----------            | ----              |
    | PingEndpoint              | u32           | u32                   | "ping"            |
    | SingleFieldValue          | (u32, u32)    | SensorField           | "bfield/single"   |
    | StartFieldStream          | ()            | ()                    | "bfield/start"    |
    | StopFieldStream           | ()            | ()                    | "bfield/stop"     |
    | GetMlxSensitivity         | ()            | MlxSensitivityStatus  | "mlx/sensitivity/get" |
    | SetMlxSensitivity  | MlxSensitivityConfig | MlxSensitivityStatus  | "mlx/sensitivity/set" |
    | GetMlxBoardConfig        | u8            | MlxBoardConfig        | "mlx/config/board/v1" |
    | GetFirmwareVersion       | ()            | [u8; 32]              | "firmware/version/v1" |
    | GetMlxTiming             | ()            | MlxTimingStatus       | "mlx/timing/get" |
    | GetBoardPresence        | ()            | BoardPresence        | "boards/presence" |
}


topics! {
    list = TOPICS_IN_LIST;
    direction = TopicDirection::ToServer;
    | TopicTy                   | MessageTy     | Path              |
    | -------                   | ---------     | ----              |
}

topics! {
    list = TOPICS_OUT_LIST;
    direction = TopicDirection::ToClient;
    | TopicTy                   | MessageTy     | Path              | Cfg                           |
    | -------                   | ---------     | ----              | ---                           |
    | MagneticTopic             | SensorField   | "bfield/data"     |                               |
    | BoardFrameTopic           | BoardFrame    | "bfield/frame"    |                               |
}


#[cfg(test)]
mod mlx_config_tests {
    use super::*;
    use crate::memory::Register;

    #[test]
    fn volatile_update_preserves_all_other_bits() {
        for gain in 0..=7 {
            for resolution in 0..=3 {
                for hall_conf in [0, 0xC] {
                    let requested = MlxSensitivityConfig { gain, resolution, hall_conf };
                    let (reg0, reg2) = requested.volatile_words(0xA5D2, 0xF83B);
                    assert_eq!(reg0 & !0x007F, 0xA5D2 & !0x007F);
                    assert_eq!(reg2 & !0x07E0, 0xF83B & !0x07E0);
                    let cfg = MlxSensorConfig {
                        registers: [Some(reg0), Some(0x0400), Some(reg2), Some(0)],
                        status: MlxRegisterStatus::Verified,
                        ..Default::default()
                    };
                    assert!(cfg.matches(&requested));
                    assert_eq!(cfg.temperature_compensation(), Some(true));
                    let decoded = Register::<0x02>::new(reg2.to_be_bytes()).resolution();
                    assert_eq!([decoded.x.as_u8(), decoded.y.as_u8(), decoded.z.as_u8()], [resolution; 3]);
                    assert!(!MlxSensorConfig { status: MlxRegisterStatus::BusError, ..cfg }.matches(&requested));
                }
            }
        }
    }
}
