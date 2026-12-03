use data_transfer::{
    conversions::MagneticField,
    messaging::{self, Writable},
    rpc,
};
use defmt::Format;
use embassy_futures::join::join_array;
use embassy_stm32::exti::ExtiInput;
use embassy_time::{Instant, Timer};
use embedded_hal_async::{digital::Wait, i2c::I2c};
use embedded_io::Write;

use super::sensor::{Status, MLX90393};

pub struct Sensor<I, P> {
    pub position: (f32, f32, f32),
    mlx: MLX90393<I, P>,
    pub seen: bool,
}

#[derive(Debug, Format)]
pub enum Error {
    DataError(messaging::Error),
    StatusError(Status),
}

impl From<messaging::Error> for Error {
    fn from(value: messaging::Error) -> Self {
        Self::DataError(value)
    }
}

impl<I: I2c, P: Wait> Sensor<I, Option<P>> {
    pub async fn is_present(&mut self) -> bool {
        self.mlx.probe().await
    }
    pub async fn set_sensitivity(
        &mut self,
        gain: u8,
        resolution: u8,
        hall_conf: u8,
    ) -> bool {
        self.mlx
            .set_sensitivity_registers(gain, resolution, hall_conf)
            .await
    }
    pub async fn set_sensitivity_fast(
        &mut self,
        gain: u8,
        resolution: u8,
        hall_conf: u8,
    ) -> bool {
        self.mlx
            .set_sensitivity_registers_fast(gain, resolution, hall_conf)
            .await
    }
    pub async fn read_config(&mut self, index: u8) -> rpc::MlxSensorConfig {
        let result = self.mlx.read_config(index).await;
        self.seen |= result.registers[0].is_some() || result.status == rpc::MlxRegisterStatus::SensorError;
        result
    }
    pub async fn read_timing(&mut self) -> Option<super::sensor::MlxTimingReadback> {
        self.mlx.read_timing_values().await
    }
    pub async fn new(address: u8, i2c: I, position: (f32, f32, f32)) -> Self
        where {
        let mlx = MLX90393::new(address, None, i2c);
        Self::from_mlx(mlx, position).await
    }

    pub async fn from_mlx(mlx: MLX90393<I, Option<P>>, position: (f32, f32, f32)) -> Self {
        let mut sensor = Self { mlx, position, seen: false };
        sensor.seen = sensor.is_present().await;
        if sensor.seen {
            sensor.mlx.reset().await;
            Timer::after_micros(500).await;
            let wanted = rpc::MLX_STARTUP;
            let _ = sensor.set_sensitivity(wanted.gain, wanted.resolution, wanted.hall_conf).await;
        }
        //sensor.mlx.set_burst::<true, true, true, true>().await;
        sensor
    }

    pub async fn send_message<W: embedded_io_async::Write>(
        &mut self,
        writer: &mut W,
    ) -> Result<messaging::Message, Error> {
        self.mlx
            .set_single_measurmenet::<true, true, true, true>()
            .await;
        //Timer::after_millis(50).await;
        let (status, field) = self.mlx.get_field::<true, true, true, true>().await;
        //if status.is_some_and(|val| !val.burst_mode) {
        //self.mlx.set_burst::<true, true, true, true>().await;
        //}
        if status.error {
            return Err(Error::StatusError(status));
        }
        let time = Instant::now().as_micros();
        let message =
            field.map(|f| messaging::Message::new(f, self.position, self.mlx.address, time));
        let message = message.ok_or(data_transfer::messaging::Error::FailedRead)?;
        message.write_to(writer).await?;
        Ok(message)
    }

    pub async fn get_message(&mut self) -> Result<messaging::Message, ()> {
        self.mlx
            .set_single_measurmenet::<true, true, true, true>()
            .await;

        let (status, field) = self.mlx.get_field::<true, true, true, true>().await;

        if status.error {
            return Err(());
        }

        let time = Instant::now().as_micros();
        let message =
            field.map(|f| messaging::Message::new(f, self.position, self.mlx.address, time));

        message.ok_or(())
    }

    pub async fn trigger_xyz_t(&mut self) -> bool {
        self.mlx.set_sm::<true, true, true, true>().await
    }

    pub fn predicted_xyz_t_time_us(&self) -> Option<u64> {
        self.mlx
            .predicted_measurement_time_us::<true, true, true, true>()
    }

    pub async fn read_xyz_t_message_at(
        &mut self,
        measurement_time_us: u64,
    ) -> Result<messaging::Message, ()> {
        let (status, field) = self.mlx.get_field_now_xyz_t().await;

        if status.error {
            return Err(());
        }

        field
            .map(|f| {
                messaging::Message::new(
                    f,
                    self.position,
                    self.mlx.address,
                    measurement_time_us,
                )
            })
            .ok_or(())
    }

    pub async fn set_burst_mode(&mut self) {
        self.mlx.set_burst::<true, true, true, true>().await
    }
}

impl<'a, I: I2c> Sensor<I, Option<ExtiInput<'a>>>
where
    <I as embedded_hal_async::i2c::ErrorType>::Error: Format,
{
    pub async fn new_stm(address: u8, position: (f32, f32, f32), i2c: I) -> Self {
        Self::new(address, i2c, position).await
    }
}

trait SendValues {
    async fn send_message<W: Write>(
        &mut self,
        writer: &mut W,
    ) -> Result<MagneticField, data_transfer::messaging::Error>;
}

pub struct SensorBuilder {
    pub address: u8,
    pub position: (f32, f32, f32),
}

impl<'a> SensorBuilder {
    pub fn new_stm(address: u8, position: (f32, f32, f32)) -> Self {
        Self { address, position }
    }

    pub async fn with_i2c<I: I2c>(&mut self, i2c: I) -> Sensor<I, Option<ExtiInput<'a>>>
    where
        <I as embedded_hal_async::i2c::ErrorType>::Error: Format,
    {
        Sensor::new_stm(self.address, self.position, i2c).await
    }
}

pub struct SensorGroup<I, P, const N: usize = 16> {
    pub board_id: u16,
    pub sensors: [Sensor<I, P>; N],
}

impl<I: I2c, P: Wait, const N: usize> SensorGroup<I, Option<P>, N> {
    pub async fn detect_sensor_mask(&mut self) -> u16 {
        let mut mask = 0u16;

        for sensor_index in 0..self.num_sensors() {
            if self.sensors[sensor_index].is_present().await {
                mask |= 1u16 << sensor_index;
            }
        }

        mask
    }
    pub async fn set_sensitivity_all(
        &mut self,
        gain: u8,
        resolution: u8,
        hall_conf: u8,
    ) -> bool {
        let mut all_ok = true;

        for sensor in self.sensors.iter_mut() {
            let ok = sensor
                .set_sensitivity(gain, resolution, hall_conf)
                .await;
            all_ok = all_ok && ok;
        }

        all_ok
    }

    pub async fn set_sensitivity_all_fast(
        &mut self,
        gain: u8,
        resolution: u8,
        hall_conf: u8,
    ) -> bool {
        let mut all_ok = true;

        for sensor in self.sensors.iter_mut() {
            let ok = sensor
                .set_sensitivity_fast(gain, resolution, hall_conf)
                .await;

            all_ok = all_ok && ok;
        }

        all_ok
    }

    pub async fn get_message(&mut self, index: usize) -> Result<rpc::SensorField, ()> {
        let sensor = self.sensors.get_mut(index).ok_or(())?;
        let message = sensor.get_message().await?;
        Ok(rpc::SensorField {
            address: message.address,
            field: message.field,
            position: message.position,
            time: message.time,
            board_id: self.board_id,
            frame_id: 0,
        })
    }

    pub async fn trigger_measurement(&mut self, index: usize) -> Result<(), ()> {
        let sensor = self.sensors.get_mut(index).ok_or(())?;
        sensor.trigger_xyz_t().await.then_some(()).ok_or(())
    }

    pub fn predicted_measurement_time_us(&self, index: usize) -> Option<u64> {
        self.sensors
            .get(index)?
            .predicted_xyz_t_time_us()
    }

    pub async fn read_message_at(
        &mut self,
        index: usize,
        measurement_time_us: u64,
        frame_id: u32,
    ) -> Result<rpc::SensorField, ()> {
        let sensor = self.sensors.get_mut(index).ok_or(())?;
        let message = sensor.read_xyz_t_message_at(measurement_time_us).await?;

        Ok(rpc::SensorField {
            address: message.address,
            field: message.field,
            position: message.position,
            time: message.time,
            board_id: self.board_id,
            frame_id,
        })
    }

    pub fn num_sensors(&self) -> usize {
        N
    }
}

pub struct SensorGroupBuilder<const N: usize> {
    board_id: u16,
    sensor_builders: [SensorBuilder; N],
}

impl<'a, const N: usize> SensorGroupBuilder<N> {
    pub fn new_stm(board_id: u16, sensor_builders: [SensorBuilder; N]) -> Self {
        Self {
            board_id,
            sensor_builders,
        }
    }
    pub async fn with_i2c<I: I2c>(
        &mut self,
        i2cs: [I; N],
    ) -> SensorGroup<I, Option<ExtiInput<'a>>, N>
    where
        <I as embedded_hal_async::i2c::ErrorType>::Error: Format,
    {
        let sensors_builders = self.sensor_builders.each_mut();

        let sensors_future = core::array::from_fn(async |i| {
            //SAFETY: Zipping arrays together together
            let sensor_builder = unsafe { core::ptr::read(&sensors_builders[i]) };
            let i2c = unsafe { core::ptr::read(&i2cs[i]) };
            sensor_builder.with_i2c(i2c).await
        });

        let sensors = join_array(sensors_future).await;

        SensorGroup {
            board_id: self.board_id,
            sensors,
        }
    }
}
