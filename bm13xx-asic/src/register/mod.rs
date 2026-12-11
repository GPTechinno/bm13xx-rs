pub trait Register {
    fn addr(&self) -> u8;
    fn val(&self) -> u32;
}

macro_rules! impl_boilerplate_for {
    ($REG:ident) => {
        impl From<u32> for $REG {
            fn from(val: u32) -> Self {
                Self(val)
            }
        }

        impl From<$REG> for u32 {
            fn from(val: $REG) -> u32 {
                val.0
            }
        }

        impl Register for $REG {
            fn addr(&self) -> u8 {
                Self::ADDR
            }
            fn val(&self) -> u32 {
                self.0
            }
        }
    };
}

mod analog_mux;
mod auto_work_cfg;
mod chip_identification;
mod chip_nonce_offset;
mod clock_order;
mod core_register;
mod error_flag;
mod external_temperature_sensor;
mod fast_uart;
mod fast_uart_add;
mod frequency_sweep;
mod hash_counting_number;
mod hash_rate;
mod i2c;
mod io_driver_strenght;
mod midstate_calc;
mod misc;
mod misc_add;
mod nonce_counter;
mod nonce_returned_timeout;
mod pll_divider;
mod pll_parameter;
mod return_group_pattern_status;
mod returned_single_pattern_status;
mod rosc_pad_disable;
mod soft_reset;
mod temp_sensor;
mod ticket_mask;
mod timeout;
mod uart_relay;
mod unknown;

pub use analog_mux::{AnalogMuxControl, AnalogMuxControlV2};
pub use auto_work_cfg::AutoWorkCfg;
pub use chip_identification::ChipIdentification;
pub use chip_nonce_offset::{ChipNonceOffset, ChipNonceOffsetV2};
pub use clock_order::{
    ClockOrderControl0, ClockOrderControl1, ClockOrderStatus, ClockSelect, OrderedClockEnable,
    OrderedClockMonitor,
};
pub use core_register::{CoreRegisterControl, CoreRegisterValue, CoreRegisterValueV2};
pub use error_flag::ErrorFlag;
pub use external_temperature_sensor::ExternalTemperatureSensorRead;
pub use fast_uart::{
    BaudrateClockSelectV2, FastUARTConfiguration, FastUARTConfigurationV2, FastUARTConfigurationV3,
};
pub use fast_uart_add::FastUARTConfigurationAdd;
pub use frequency_sweep::{FrequencySweepControl1, GoldenNonceForSweepReturn};
pub use hash_counting_number::HashCountingNumber;
pub use hash_rate::HashRate;
pub use i2c::I2CControl;
pub use io_driver_strenght::{DriverRSelect, DriverSelect, IoDriverStrenghtConfiguration};
pub use midstate_calc::MidstateCalc;
pub use misc::{BaudrateClockSelect, MiscControl, MiscControlV2, MiscControlV3};
pub use misc_add::MiscControlAdd;
pub use nonce_counter::{NonceErrorCounter, NonceOverflowCounter};
pub use nonce_returned_timeout::NonceReturnedTimeout;
pub use pll_divider::{PLL0Divider, PLL1Divider, PLL2Divider, PLL3Divider};
pub use pll_parameter::{PLL0Parameter, PLL1Parameter, PLL2Parameter, PLL3Parameter};
pub use return_group_pattern_status::ReturnedGroupPatternStatus;
pub use returned_single_pattern_status::ReturnedSinglePatternStatus;
pub use rosc_pad_disable::RoscPadDisable;
pub use soft_reset::{SoftResetControl, SoftResetControlV2};
pub use temp_sensor::{TempSensorCtrl, TempSensorCtrl0, TempSensorData, TempSensorData0};
pub use ticket_mask::{TicketMask, TicketMask2};
pub use timeout::TimeOut;
pub use uart_relay::UARTRelay;
pub use unknown::{
    AdcCtrl0, AdcCtrl1, CoreNumber, Domain0GotNonceCounter, Domain1GotNonceCounter,
    Domain2GotNonceCounter, Domain3GotNonceCounter, Domain4GotNonceCounter, Domain5GotNonceCounter,
    Domain6GotNonceCounter, Domain7GotNonceCounter, FrequencySweepControl, GotNonceCounter,
    NtickNonceCounter, Pll0ChargePumpProgramming, Pll0OffsetCalibration, Reg34, RegAC, RegB0,
    RegB4, RegC8, RegCC, RegD4, RegD8, RegE0, RegE4, RegE8, RegEC, RegF0, RegF4, RegF8, RegFC,
    SweepNonceRetTimeout, TickNonceCounter, Time1sCounter, TopProcessMonitor,
};
