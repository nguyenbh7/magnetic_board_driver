#![no_std]

use super::commands::{Command, RunCommand};
use data_transfer::conversions::MagneticBits;
use data_transfer::memory::{Register, TempRef};
use data_transfer::rpc::{MlxRegisterStatus, MlxSensorConfig, MlxSensitivityConfig};

use bitflags::bitflags;
use data_transfer::conversions::MagneticField;
use data_transfer::memory::{Gain, HallConf, Res3D, Resolution, TemperatureCompensation};
//use bitvec::prelude::*;
use defmt::{info, Format};
//use embassy_stm32::i2c::Error;
use embassy_time::{with_timeout, Duration, Timer};
//use embedded_hal::digital::v2::InputPin;
use embedded_hal_async::digital::Wait;
use embedded_hal_async::i2c::I2c;
//use heapless::Vec;

// Datasheet maximum fixed phases for conservative no-DRDY timing.
const T_STBY_MICRO: u64 = 264;
const T_ACTIVE_MICRO: u64 = 432;
const T_CONV_END_MICRO: u64 = 120;

bitflags! {
    struct StatusFlags: u8 {
        const burst = 0b10000000;
        const woc = 0b01000000;
        const sm = 0b00100000;
        const error = 0b00010000;
        const sed = 0b00001000;
        const rs = 0b00000100;
        const data = 0b00000011;
    }
}

#[derive(Debug, defmt::Format)]
pub struct Status {
    pub burst_mode: bool,
    pub woc_mode: bool,
    pub sm_mode: bool,
    pub error: bool,
    pub sed: bool,
    pub rs: bool,
    pub data: u8,
}

impl Status {
    fn from_u8(status: &u8) -> Self {
        let x = StatusFlags::from_bits_retain(*status);
        Status {
            burst_mode: x.contains(StatusFlags::burst),
            woc_mode: x.contains(StatusFlags::woc),
            sm_mode: x.contains(StatusFlags::sm),
            error: x.contains(StatusFlags::error),
            sed: x.contains(StatusFlags::sed),
            rs: x.contains(StatusFlags::rs),
            data: (x & StatusFlags::data).bits(),
        }
    }
}

pub struct MLX90393<I, P> {
    pub address: u8,
    pub interrupt: P,
    i2c: I,

    pub state: Option<MLXSettings>,
}

#[derive(Clone, Copy, Format)]
pub struct MLXSettings {
    resolution: Res3D,
    gain: Gain,
    temperature_compensation: TemperatureCompensation,
    hall_configuration: HallConf,
    temp_ref: TempRef,
    magnetic_conversion_time: u64,
    temperature_conversion_time: u64,
}

impl MLXSettings {
    fn same_configuration(self, other: Self) -> bool {
        self.gain.as_u8() == other.gain.as_u8()
            && self.hall_configuration.as_raw_u8() == other.hall_configuration.as_raw_u8()
            && self.resolution.x.as_u8() == other.resolution.x.as_u8()
            && self.resolution.y.as_u8() == other.resolution.y.as_u8()
            && self.resolution.z.as_u8() == other.resolution.z.as_u8()
            && matches!(self.temperature_compensation, TemperatureCompensation::Enabled)
                == matches!(other.temperature_compensation, TemperatureCompensation::Enabled)
            && self.magnetic_conversion_time == other.magnetic_conversion_time
            && self.temperature_conversion_time == other.temperature_conversion_time
    }
}

#[derive(Clone, Copy, Format)]
pub struct MlxTimingReadback {
    pub register_02_msb: u8,
    pub register_02_lsb: u8,
    pub osr: u8,
    pub dig_filt: u8,
    pub osr2: u8,
    pub magnetic_axis_conversion_time_us: u64,
    pub temperature_conversion_time_us: u64,
    pub xyz_t_single_measurement_time_us: u64,
}

impl<I: I2c, P: Wait> MLX90393<I, Option<P>> {
    async fn checked_register<const R: u8>(&mut self) -> Result<Register<R>, MlxRegisterStatus> {
        let command = Command::read_register(R);
        let mut reply = command.read_buffer();
        let request = command.write_command();
        with_timeout(Duration::from_millis(30), self.i2c.write_read(self.address, &request, &mut reply))
            .await.map_err(|_| MlxRegisterStatus::BusError)?
            .map_err(|_| MlxRegisterStatus::BusError)?;
        let [status, hi, lo] = reply;
        if Status::from_u8(&status).error {
            return Err(MlxRegisterStatus::SensorError);
        }
        Ok(Register::new([hi, lo]))
    }

    async fn checked_write(&mut self, address: u8, value: u16) -> bool {
        let command = Command::write_register(value.to_be_bytes(), address);
        let mut reply = command.read_buffer();
        let request = command.write_command();
        let exchanged = with_timeout(Duration::from_millis(30),
            self.i2c.write_read(self.address, &request, &mut reply)).await;
        Timer::after_millis(2).await;
        matches!(exchanged, Ok(Ok(()))) && !Status::from_u8(&reply[0]).error
    }

    async fn snapshot(&mut self, index: u8) -> MlxSensorConfig {
        let mut result = MlxSensorConfig { index, address: self.address, ..Default::default() };
        macro_rules! read {
            ($slot:literal, $addr:literal) => {
                match self.checked_register::<$addr>().await {
                    Ok(r) => result.registers[$slot] = Some(u16::from_be_bytes(r.bytes())),
                    Err(status) => {
                        result.status = status;
                        return result;
                    }
                }
            };
        }
        read!(0, 0x00);
        read!(1, 0x01);
        read!(2, 0x02);
        read!(3, 0x24);
        result.status = if matches!(result.hall_conf(), Some(0 | 0xC)) {
            MlxRegisterStatus::Verified
        } else {
            MlxRegisterStatus::Unsupported
        };
        result
    }

    pub async fn read_config(&mut self, index: u8) -> MlxSensorConfig {
        let mut result = self.snapshot(index).await;
        if result.status == MlxRegisterStatus::Verified && self.configuration_from(&result).is_none_or(|config| {
            self.state.is_none_or(|state| !state.same_configuration(config))
        }) {
            result.status = MlxRegisterStatus::ConversionMismatch;
        }
        result
    }

    pub async fn read_timing_values(&mut self) -> Option<MlxTimingReadback> {
        let reg2 = self.checked_register::<0x02>().await.ok()?;
        let [register_02_msb, register_02_lsb] = reg2.bytes();
        let magnetic_axis_conversion_time_us =
            reg2.magnetic_axis_conversion_time_micro();
        let temperature_conversion_time_us =
            reg2.temperature_conversion_time_micro();
        let xyz_t_single_measurement_time_us =
            T_STBY_MICRO
                + T_ACTIVE_MICRO
                + 3 * magnetic_axis_conversion_time_us
                + temperature_conversion_time_us
                + T_CONV_END_MICRO;

        Some(MlxTimingReadback {
            register_02_msb,
            register_02_lsb,
            osr: reg2.osr(),
            dig_filt: reg2.dig_filt(),
            osr2: reg2.osr2(),
            magnetic_axis_conversion_time_us,
            temperature_conversion_time_us,
            xyz_t_single_measurement_time_us,
        })
    }

    pub async fn probe(&mut self) -> bool {
        let command = Command::read_register(0x00);
        let commands = command.write_command();
        let mut buffer = command.read_buffer();

        match with_timeout(Duration::from_millis(30), self.i2c.write_read(self.address, &commands, &mut buffer)).await {
            Ok(Ok(())) => {
                let status = Status::from_u8(&buffer[0]);
                !status.error
            }
            _ => false,
        }
    }

    pub async fn set_sensitivity_registers(&mut self, gain: u8, resolution: u8, hall_conf: u8) -> bool {
        let requested = MlxSensitivityConfig { gain, resolution, hall_conf };
        if !requested.valid() {
            return false;
        }
        self.state = None;
        let Ok(reg0) = self.checked_register::<0x00>().await else { return false };
        let Ok(reg2) = self.checked_register::<0x02>().await else { return false };
        let original0 = u16::from_be_bytes(reg0.bytes());
        let original2 = u16::from_be_bytes(reg2.bytes());
        let (word0, word2) = requested.volatile_words(original0, original2);
        if (word0 != original0 && !self.checked_write(0x00, word0).await)
            || (word2 != original2 && !self.checked_write(0x02, word2).await)
        {
            return false;
        }
        let actual = self.snapshot(0).await;
        if actual.matches(&requested) && actual.registers[0] == Some(word0) && actual.registers[2] == Some(word2) {
            self.state = self.configuration_from(&actual);
        }
        self.state.is_some()
    }

    pub async fn set_sensitivity_registers_fast(&mut self, gain: u8, resolution: u8, hall_conf: u8) -> bool {
        self.set_sensitivity_registers(gain, resolution, hall_conf).await
    }

    pub fn new(address: u8, interrupt: Option<P>, i2c: I) -> Self {
        Self {
            address,
            interrupt,
            i2c,
            state: None,
        }
    }

    pub async fn run_command<C, T, const M: usize, const N: usize>(
        &mut self,
        command: C,
    ) -> (Status, [u8; N])
    where
        C: RunCommand<T, M, N>,
    {
        let commands = command.write_command();
        let mut buffer = command.read_buffer();

        //let mut operations = [Operation::Write(&commands), Operation::Read(&mut buffer)];

        //let transaction = self.i2c.transaction(self.address, &mut operations).await;

        if !matches!(with_timeout(Duration::from_millis(30), self.i2c.write_read(self.address, &commands, &mut buffer)).await, Ok(Ok(()))) {
            buffer[0] = 0x10;
        }
        let status = Status::from_u8(&buffer[0]);
        //debug!("{:#?}", status);

        (status, buffer)
    }

    pub async fn run_command_with_wait<C, T, const M: usize, const N: usize>(
        &mut self,
        command: C,
        millis: u64,
    ) -> (Status, [u8; N])
    where
        C: RunCommand<T, M, N>,
    {
        let commands = command.write_command();
        let mut buffer = command.read_buffer();
        if self.i2c.write(self.address, &commands).await.is_err() {
            buffer[0] = 0x10;
            return (Status::from_u8(&buffer[0]), buffer);
        }
        Timer::after_millis(millis).await;
        if self.i2c.read(self.address, &mut buffer).await.is_err() {
            buffer[0] = 0x10;
        }
        let status = Status::from_u8(&buffer[0]);
        //debug!("Status: {:#?}", &status);

        (status, buffer)
    }

    pub async fn reset(&mut self) {
        let exit = Command::exit();
        let (_status, _) = self.run_command(exit).await;
        Timer::after_micros(1500).await;
        let reset = Command::reset();
        let (_status, _) = self.run_command(reset).await;
        Timer::after_micros(2000).await;
    }

    pub async fn set_sm<const X: bool, const Y: bool, const Z: bool, const TEMP: bool>(&mut self) -> bool {
        if self.state.is_none() {
            return false;
        }
        let (status, _) = self.run_command(Command::single_measurement::<X, Y, Z, TEMP>()).await;
        if status.error || status.rs {
            self.state = None;
        }
        self.state.is_some()
    }

    pub async fn read_register<const R: u8>(&mut self) -> Register<R> {
        let command = Command::read_register(R);
        let (_status, data) = self.run_command(command).await;
        let [_, data1, data2] = data;
        let d = [data1, data2];
        Register::<R>::new(d)
    }

    pub async fn set_measurement_configuration(&mut self) -> &mut Self {
        self.state = self.get_measurement_configuration().await;
        //debug!("State: {}", self.state);
        self
    }

    pub async fn get_measurement_configuration(&mut self) -> Option<MLXSettings> {
        let readback = self.snapshot(0).await;
        self.configuration_from(&readback)
    }

    fn configuration_from(&self, readback: &MlxSensorConfig) -> Option<MLXSettings> {
        let r0 = Register::<0x00>::new(readback.registers[0]?.to_be_bytes());
        let r1 = Register::<0x01>::new(readback.registers[1]?.to_be_bytes());
        let r2 = Register::<0x02>::new(readback.registers[2]?.to_be_bytes());
        let tref = readback.registers[3]?.to_be_bytes();
        Some(MLXSettings {
            resolution: r2.resolution(),
            gain: r0.gain(),
            hall_configuration: r0.hall_conf()?,
            temperature_compensation: r1.temperature_compensation(),
            temp_ref: TempRef::from_u8_slice(&tref),
            magnetic_conversion_time: r2.magnetic_axis_conversion_time_micro(),
            temperature_conversion_time: r2.temperature_conversion_time_micro(),
        })
    }

    pub async fn set_woc<const X: bool, const Y: bool, const Z: bool, const TEMP: bool>(&mut self) {
        info!("Settings Mode to Wake On Change.");
        let _ = self
            .run_command(Command::start_wake_on_change::<X, Y, Z, TEMP>())
            .await;
    }
    pub async fn set_burst<const X: bool, const Y: bool, const Z: bool, const TEMP: bool>(
        &mut self,
    ) {
        info!("Settings Mode to Burst.");
        let (status, _buffer) = self
            .run_command(Command::start_burst::<X, Y, Z, TEMP>())
            .await;
        info!("{:#?}", status);
    }
    pub async fn set_single_measurmenet<
        const X: bool,
        const Y: bool,
        const Z: bool,
        const TEMP: bool,
    >(
        &mut self,
    ) {
        self.run_command(Command::single_measurement::<X, Y, Z, TEMP>())
            .await;
    }

    pub fn predicted_measurement_time_us<
        const X: bool,
        const Y: bool,
        const Z: bool,
        const TEMP: bool,
    >(&self) -> Option<u64> {
        self.state.map(|state| {
            let magnetic_axis_count =
                u64::try_from([X, Y, Z].into_iter().filter(|x| *x).count()).unwrap();
            T_STBY_MICRO
                + T_ACTIVE_MICRO
                + magnetic_axis_count * state.magnetic_conversion_time
                + if TEMP { state.temperature_conversion_time } else { 0 }
                + T_CONV_END_MICRO
        })
    }

    pub async fn get_measurement<const X: bool, const Y: bool, const Z: bool, const TEMP: bool>(
        &mut self,
    ) -> (Status, MagneticBits) {
        //info!("Waiting for interrupt.");
        if let Some(interrupt) = &mut self.interrupt {
            let _ = interrupt.wait_for_high().await;
            let _ = Timer::after_micros(140).await;
        } else if let Some(state) = self.state {
            let magnetic_axis_count =
                u64::try_from([X, Y, Z].into_iter().filter(|x| *x).count()).unwrap();
            let conversion_time = T_STBY_MICRO
                + T_ACTIVE_MICRO
                + magnetic_axis_count * state.magnetic_conversion_time
                + state.temperature_conversion_time
                + T_CONV_END_MICRO;
            let _ = Timer::after_micros(conversion_time).await;
        }
        //info!("Received Interrupt");
        let (status, mbits) = {
            match (X, Y, Z, TEMP) {
                (true, true, true, true) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<true, true, true, true>())
                        .await;
                    let [_, t1, t2, x1, x2, y1, y2, z1, z2] = buffer;
                    let x = Some([x1, x2]);
                    let y = Some([y1, y2]);
                    let z = Some([z1, z2]);
                    let temp = Some([t1, t2]);
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (true, true, true, false) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<true, true, true, false>())
                        .await;
                    let [_, x1, x2, y1, y2, z1, z2] = buffer;
                    let x = Some([x1, x2]);
                    let y = Some([y1, y2]);
                    let z = Some([z1, z2]);
                    let temp = None;
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (true, true, false, true) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<true, true, false, true>())
                        .await;
                    let [_, t1, t2, x1, x2, y1, y2] = buffer;
                    let x = Some([x1, x2]);
                    let y = Some([y1, y2]);
                    let z = None;
                    let temp = Some([t1, t2]);
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (true, true, false, false) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<true, true, false, false>())
                        .await;
                    let [_, x1, x2, y1, y2] = buffer;
                    let x = Some([x1, x2]);
                    let y = Some([y1, y2]);
                    let z = None;
                    let temp = None;
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (true, false, true, true) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<true, false, true, true>())
                        .await;
                    let [_, t1, t2, x1, x2, z1, z2] = buffer;
                    let x = Some([x1, x2]);
                    let y = None;
                    let z = Some([z1, z2]);
                    let temp = Some([t1, t2]);
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (true, false, true, false) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<true, false, true, false>())
                        .await;
                    let [_, x1, x2, z1, z2] = buffer;
                    let x = Some([x1, x2]);
                    let y = None;
                    let z = Some([z1, z2]);
                    let temp = None;
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (true, false, false, true) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<true, false, false, true>())
                        .await;
                    let [_, t1, t2, x1, x2] = buffer;
                    let x = Some([x1, x2]);
                    let y = None;
                    let z = None;
                    let temp = Some([t1, t2]);
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (true, false, false, false) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<true, false, false, false>())
                        .await;
                    let [_, x1, x2] = buffer;
                    let x = Some([x1, x2]);
                    let y = None;
                    let z = None;
                    let temp = None;
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (false, true, true, true) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<false, true, true, true>())
                        .await;
                    let [_, t1, t2, y1, y2, z1, z2] = buffer;
                    let x = None;
                    let y = Some([y1, y2]);
                    let z = Some([z1, z2]);
                    let temp = Some([t1, t2]);
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (false, true, true, false) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<false, true, true, true>())
                        .await;
                    let [_, t1, t2, y1, y2, z1, z2] = buffer;
                    let x = None;
                    let y = Some([y1, y2]);
                    let z = Some([z1, z2]);
                    let temp = Some([t1, t2]);
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (false, true, false, true) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<false, true, false, true>())
                        .await;
                    let [_, t1, t2, y1, y2] = buffer;
                    let x = None;
                    let y = Some([y1, y2]);
                    let z = None;
                    let temp = Some([t1, t2]);
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (false, true, false, false) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<false, true, false, false>())
                        .await;
                    let [_, y1, y2] = buffer;
                    let x = None;
                    let y = Some([y1, y2]);
                    let z = None;
                    let temp = None;
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (false, false, true, true) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<false, false, true, true>())
                        .await;
                    let [_, t1, t2, z1, z2] = buffer;
                    let x = None;
                    let y = None;
                    let z = Some([z1, z2]);
                    let temp = Some([t1, t2]);
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (false, false, true, false) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<false, false, true, false>())
                        .await;
                    let [_, z1, z2] = buffer;
                    let x = None;
                    let y = None;
                    let z = Some([z1, z2]);
                    let temp = None;
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (false, false, false, true) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<false, false, false, true>())
                        .await;
                    let [_, t1, t2] = buffer;
                    let x = None;
                    let y = None;
                    let z = None;
                    let temp = Some([t1, t2]);
                    (status, MagneticBits::new(x, y, z, temp))
                }
                (false, false, false, false) => {
                    let (status, buffer) = self
                        .run_command(Command::read_measurement::<false, false, false, false>())
                        .await;
                    let [_] = buffer;
                    let x = None;
                    let y = None;
                    let z = None;
                    let temp = None;
                    (status, MagneticBits::new(x, y, z, temp))
                }
            }
        };
        (status, mbits)
        //Timer::after_micros(15).await;
        //info!("{}", status);
    }

    pub async fn get_field_now_xyz_t(&mut self) -> (Status, Option<MagneticField>) {
        let state = self.state;
        let (status, buffer) = self
            .run_command(Command::read_measurement::<true, true, true, true>())
            .await;
        let [_, t1, t2, x1, x2, y1, y2, z1, z2] = buffer;
        let mbits = MagneticBits::new(
            Some([x1, x2]),
            Some([y1, y2]),
            Some([z1, z2]),
            Some([t1, t2]),
        );

        let field = state.and_then(|state| {
            MagneticField::from_mbits(
                mbits,
                state.temp_ref,
                state.temperature_compensation,
                state.gain,
                state.resolution,
                state.hall_configuration,
            )
        });
        if status.error || status.rs {
            self.state = None;
            return (status, None);
        }

        (status, field)
    }

    pub async fn get_field<
        const X: bool,
        const Y: bool,
        const Z: bool,
        const TEMP: bool,
    >(
        &mut self,
    ) -> (Status, Option<MagneticField>) {
        let state = self.state;
        let (status, mbits) = self.get_measurement::<X, Y, Z, TEMP>().await;

        if let Some(state) = state {
        }

        let field = state.and_then(|state| {
            MagneticField::from_mbits(
                mbits,
                state.temp_ref,
                state.temperature_compensation,
                state.gain,
                state.resolution,
                state.hall_configuration,
            )
        });
        if status.error || status.rs {
            self.state = None;
            return (status, None);
        }
        (status, field)
    }

    pub async fn has_measured(&mut self) {
        if let Some(interrupt) = &mut self.interrupt {
            let _ = interrupt.wait_for_high().await;
        }
    }

    fn gain_from_u8(value: u8) -> Option<Gain> {
        match value {
            0 => Some(Gain::ZERO),
            1 => Some(Gain::ONE),
            2 => Some(Gain::TWO),
            3 => Some(Gain::THREE),
            4 => Some(Gain::FOUR),
            5 => Some(Gain::FIVE),
            6 => Some(Gain::SIX),
            7 => Some(Gain::SEVEN),
            _ => None,
        }
    }

    fn resolution_from_u8(value: u8) -> Option<Resolution> {
        match value {
            0 => Some(Resolution::BIT19),
            1 => Some(Resolution::BIT18),
            2 => Some(Resolution::BIT17),
            3 => Some(Resolution::BIT16),
            _ => None,
        }
    }

    fn hall_conf_from_u8(value: u8) -> Option<HallConf> {
        match value {
            0x0 => Some(HallConf::TWOPHASE),
            0xC => Some(HallConf::FOURPHASE),
            _ => None,
        }
    }
}
