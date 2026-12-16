//! Model of the BM1368, for emulators and driver tests.
//!
//! [`Bm1368`] is what a `bm13xx_model::Chain` needs to know of the chip:
//!
//! ```
//! use bm1368::model::Bm1368;
//! use bm13xx_model::Chain;
//! use bm13xx_protocol::command::{Command, Destination};
//!
//! let mut chain = Chain::new(Bm1368, 2);
//! chain.set_nrst(true);
//! chain.receive(&Command::read_reg(0x00, Destination::All));
//! chain.advance(10_000_000);
//! let mut responses = [0; 18];
//! assert_eq!(chain.read(&mut responses), 18);
//! assert_eq!(responses[..6], [0xAA, 0x55, 0x13, 0x68, 0x00, 0x00]);
//! ```
//!
//! # What the model assumes
//!
//! - An ADC conversion takes 30 ms, a conversion of the die temperature sensor 5 ms.
//! - The process monitors of every core read the same values.
//! - A sweep lasts 94 pairs of crystal periods more than the hash counting number.

use bm13xx_model::{pll, Chip, CoreCommand, JobFormat, Model, NonceFields};

const CHIP_ADDRESS: u8 = 0x00;
const SECONDS: u8 = 0x04;
const PLL0: u8 = 0x08;
const NONCE_OFFSET: u8 = 0x0C;
const HASH_COUNTING_NUMBER: u8 = 0x10;
const MISC_CONTROL: u8 = 0x18;
const FAST_UART: u8 = 0x28;
const CORE_REGISTER_CONTROL: u8 = 0x3C;
const CORE_REGISTER_VALUE: u8 = 0x40;
const ANALOG_MUX: u8 = 0x54;
const PLL1: u8 = 0x60;
const PLL2: u8 = 0x64;
const CLOCK_MONITOR: u8 = 0x6C;
const DOMAIN_COUNTERS: [u8; 4] = [0x88, 0x89, 0x8A, 0x8B];
const TOTAL_COUNTER: u8 = 0x8C;
const VALID_COUNTER: u8 = 0x90;
const RETURNED_COUNTER: u8 = 0x94;
const VERSION_ROLLING: u8 = 0xA4;
const SOFT_RESET: u8 = 0xA8;
const SENSOR_CTRL: u8 = 0xB0;
const SENSOR_DATA: u8 = 0xB4;
const ADC_CTRL0: u8 = 0xB8;
const ADC_DATA: u8 = 0xBD;
const AUTO_WORK_CFG: u8 = 0xC4;

/// The cores stay on whatever their core enable register holds.
const PCE_EN: u32 = 1 << 8;
/// The cores answer the reads of their registers with a frame each.
const CORE_READ_RETURNS: u32 = 0x0F0F_0000;
/// The nonce offset register is taken only with this bit.
const NONCE_OFFSET_VALID: u32 = 1 << 31;
const UART_ON_PLL1: u32 = 1 << 26;
const VERSION_ROLLING_EN: u32 = 1 << 31;
/// The die temperature sensor: powered down, running, and out of its reset.
const TS_PD: u32 = 1 << 31;
const TS_RUN_EN: u32 = 1 << 28;
const TS_SOFT_RSTN: u32 = 1 << 17;
const ADC_START: u32 = 1 << 21;
const DATA_READY: u32 = 1 << 31;
/// `AUTO_WORK_CFG` writes its clock selection back to every core.
const CLK_SEL_EN: u32 = 1 << 15;
const ADC_CONVERSION_NS: u64 = 30_000_000;
const SENSOR_CONVERSION_NS: u64 = 5_000_000;
/// The ADC's full scale on a supply channel, in mV.
const SUPPLY_SCALE_MV: f32 = 600.0;
/// What a sweep lasts beyond the hash counting number, in pairs of crystal periods of 40 ns.
const SWEEP_OVERHEAD: u64 = 94;

mod core_reg {
    pub const CLOCK_DELAY: u8 = 0;
    pub const CORE_ENABLE: u8 = 2;
    pub const HASH_CLOCK_CTRL: u8 = 3;
    pub const HASH_CLOCK_COUNTER: u8 = 4;
    pub const PG_MONT: u8 = 6;
    pub const AUTO_CLK_EN: u8 = 8;
    pub const JOB_VALID_CNT: u8 = 9;
    pub const GOLD_TICKET_CNT: u8 = 10;
    pub const CLOCK_SELECT: u8 = 11;
    pub const NONCE_BIN_OVERFLOW: u8 = 13;
    pub const PROCESS_MONITOR_CTRL: u8 = 15;
    pub const PROCESS_MONITOR: u8 = 16;
}

/// The core enable value that keeps a core on.
const CORE_ON: u16 = 0xAA;
/// What the first three process monitors of a core read; the fourth reads 0.
const PROCESS_MONITORS: [u16; 3] = [0x0180, 0x01A0, 0x01A8];

const RESET_REGISTERS: [(u8, u32); 31] = [
    (0x08, 0xC054_0165),
    (0x18, 0x0000_C100),
    (0x20, 0x0000_0007),
    (0x24, 0x0010_0000),
    (0x26, 0x001E_0000),
    (0x27, 0x0006_0000),
    (0x28, 0x0130_1A00),
    (0x2C, 0x000F_0000),
    (0x30, 0x0000_0050),
    (0x40, 0x004F_00F6),
    (0x58, 0x0001_2111),
    (0x5C, 0x0000_FFFF),
    (0x60, 0x2050_0174),
    (0x64, 0x2050_0174),
    (0x70, 0x0000_0108),
    (0x9C, 0x0007_0077),
    (0xA4, 0x0000_FFFF),
    (0xA8, 0x0007_0000),
    (0xB0, 0x8000_0000),
    (0xB8, 0x1000_0000),
    (0xB9, 0x0000_4480),
    (0xBA, 0x0000_0010),
    (0xBC, 0x0000_3313),
    (0xBD, 0x5FFD_3FF2),
    (0xC0, 0x0000_2000),
    (0xC4, 0x0000_B898),
    (0xD0, 0x0000_0070),
    (0xD4, 0x0037_6400),
    (0xD8, 0x3030_3030),
    (0xDC, 0x0000_FFFF),
    (0xEC, 0x0000_0008),
];

const RESET_CORE_REGISTERS: [(u8, u16); 6] = [
    (0, 0x009A),
    (5, 0x0050),
    (6, 0x0008),
    (13, 0x0015),
    (22, 0x0800),
    (23, 0x0080),
];

/// The BM1368.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bm1368;

impl Bm1368 {
    /// The chip rolls the version of the block headers it is given.
    fn rolls(chip: &Chip) -> bool {
        chip.register(VERSION_ROLLING) & VERSION_ROLLING_EN != 0
    }

    /// The hash clock a core picks among the PLLs.
    fn clock_hz(chip: &Chip, core: usize) -> u64 {
        let pll = match (chip.core_register(core, core_reg::CLOCK_SELECT) >> 1) & 3 {
            0 => PLL0,
            1 => PLL1,
            _ => PLL2,
        };
        pll::output_hz(chip.register(pll))
    }

    fn fields(chip: &Chip) -> NonceFields {
        let offset = chip.register(NONCE_OFFSET);
        let start = if offset & NONCE_OFFSET_VALID != 0 {
            (offset & 0xFFFF) << 9
        } else {
            u32::from(chip.address()) << 17
        };
        if Self::rolls(chip) {
            NonceFields {
                bits: 25,
                small_core_bits: 0,
                start,
            }
        } else {
            NonceFields {
                bits: 25,
                small_core_bits: 4,
                start: start >> 4,
            }
        }
    }

    /// Starts a conversion of the supply channel the analog multiplexer picks.
    fn convert(chip: &mut Chip) {
        // a conversion left unfinished changes nothing of the data
        if let Some(data) = chip.converted(Chip::ADC) {
            chip.set_register(ADC_DATA, data);
        }
        let millivolts = match chip.register(ANALOG_MUX) {
            mux @ 4..=7 => chip.supply_millivolts(mux as usize - 4),
            _ => 0.0,
        };
        let code = 16384.0 * (millivolts / SUPPLY_SCALE_MV + 1.0);
        let dv0 = ((code + 0.5) as u32).min(0x7FFF);
        chip.start_conversion(Chip::ADC, 0x4000 << 16 | dv0, ADC_CONVERSION_NS);
    }

    /// The die temperature sensor converts while it runs, powered and out of its reset.
    fn sense(chip: &mut Chip, control: u32) {
        if control & TS_RUN_EN != 0 && control & TS_SOFT_RSTN != 0 && control & TS_PD == 0 {
            let dout = ((chip.die_celsius() - crate::BM1368_TS_CELSIUS_AT_DOUT_0)
                / crate::BM1368_TS_CELSIUS_PER_DOUT
                + 0.5) as u32;
            chip.start_conversion(
                Chip::TEMPERATURE_SENSOR,
                dout.min(0xFFFF),
                SENSOR_CONVERSION_NS,
            );
        } else {
            chip.stop_conversion(Chip::TEMPERATURE_SENSOR);
        }
    }

    /// `AUTO_WORK_CFG` follows what is written to every core at once.
    fn mirror(chip: &mut Chip, id: u8, value: u8) {
        let value = u32::from(value);
        let auto = chip.register(AUTO_WORK_CFG);
        let auto = match id {
            core_reg::CLOCK_DELAY => (auto & !0xFF) | value,
            core_reg::PG_MONT => (auto & !(1 << 8)) | (value & 1) << 8,
            core_reg::CLOCK_SELECT if value & 0x08 == 0 => {
                (auto & !(3 << 9)) | ((value >> 1) & 3) << 9
            }
            core_reg::NONCE_BIN_OVERFLOW => {
                (auto & !(3 << 11)) | (value & 1) << 11 | ((value >> 2) & 1) << 12
            }
            _ => auto,
        };
        chip.set_register(AUTO_WORK_CFG, auto);
    }
}

impl Model for Bm1368 {
    fn name(&self) -> &'static str {
        "BM1368"
    }

    fn chip_id(&self) -> u16 {
        0x1368
    }

    fn core_count(&self) -> usize {
        80
    }

    fn core_small_core_count(&self) -> usize {
        16
    }

    fn short_cores(&self) -> &'static [(usize, usize)] {
        &[(79, 12)]
    }

    fn reset_registers(&self) -> &'static [(u8, u32)] {
        &RESET_REGISTERS
    }

    fn reset_core_registers(&self) -> &'static [(u8, u16)] {
        &RESET_CORE_REGISTERS
    }

    fn read(&self, chip: &Chip, addr: u8) -> u32 {
        let stored = chip.register(addr);
        match addr {
            CHIP_ADDRESS => u32::from(self.chip_id()) << 16 | u32::from(chip.address()),
            SECONDS => chip.seconds(),
            CLOCK_MONITOR => {
                let pll = match (stored >> 24) & 3 {
                    0 => PLL0,
                    1 => PLL1,
                    _ => PLL2,
                };
                // the cycles of the PLL in 256 periods of the crystal, less one
                let cycles = pll::output_hz(chip.register(pll)) * 256 / pll::CRYSTAL_HZ;
                stored | 1 << 16 | cycles.saturating_sub(1).min(0xFFFF) as u32
            }
            SENSOR_DATA => match chip.converted(Chip::TEMPERATURE_SENSOR) {
                Some(dout) => dout | DATA_READY,
                None => 0,
            },
            ADC_DATA => match chip.converted(Chip::ADC) {
                Some(data) => data | DATA_READY,
                None => stored & !DATA_READY,
            },
            _ => stored,
        }
    }

    fn write(&self, chip: &mut Chip, addr: u8, value: u32) {
        let stored = match addr {
            CHIP_ADDRESS => {
                chip.set_address(value as u8);
                return;
            }
            SECONDS => {
                if value == 0 {
                    chip.restart_seconds();
                }
                return;
            }
            PLL0 | PLL1 | PLL2 => pll::stored(value),
            NONCE_OFFSET if value & NONCE_OFFSET_VALID == 0 => return,
            CORE_REGISTER_CONTROL => {
                let command = CoreCommand::decode(value);
                let returns = chip.register(MISC_CONTROL) & CORE_READ_RETURNS == CORE_READ_RETURNS;
                command.run(self, chip, CORE_REGISTER_VALUE, returns);
                if command.all && command.write {
                    Self::mirror(chip, command.id, command.value);
                }
                value
            }
            CORE_REGISTER_VALUE | SENSOR_DATA | ADC_DATA => return,
            // any write clears a counter
            0x4C | 0x50 | 0x88..=0x8C | VALID_COUNTER | RETURNED_COUNTER => 0,
            CLOCK_MONITOR => value & 0x0300_0000,
            VERSION_ROLLING => value & 0xC000_FFFF,
            // its pulses clear themselves
            SOFT_RESET => value & !0xF000_01F0,
            SENSOR_CTRL => {
                Self::sense(chip, value);
                value
            }
            ADC_CTRL0 => {
                if value & ADC_START != 0 {
                    Self::convert(chip);
                }
                value & 0x1FEF_8FFF
            }
            AUTO_WORK_CFG => value & 0xFFFF,
            _ => value,
        };
        chip.set_register(addr, stored);
    }

    fn second(&self, chip: &mut Chip) {
        let auto = chip.register(AUTO_WORK_CFG);
        if auto & CLK_SEL_EN != 0 {
            let select = ((auto >> 9) & 3) as u16;
            for core in 0..self.core_count() {
                let stored = chip.core_register(core, core_reg::CLOCK_SELECT);
                chip.set_core_register(
                    core,
                    core_reg::CLOCK_SELECT,
                    (stored & !0x06) | select << 1,
                );
            }
        }
    }

    fn core_read(&self, chip: &Chip, core: usize, id: u8) -> u16 {
        let stored = chip.core_register(core, id);
        match id {
            core_reg::HASH_CLOCK_COUNTER
                if chip.core_register(core, core_reg::HASH_CLOCK_CTRL) & 1 != 0 =>
            {
                // the cycles of the hash clock in 4 periods of the crystal, in each byte
                let cycles = (Self::clock_hz(chip, core) * 4 / pll::CRYSTAL_HZ).min(0xFF) as u16;
                cycles << 8 | cycles
            }
            core_reg::JOB_VALID_CNT => chip.jobs().min(0xFF) as u16,
            core_reg::GOLD_TICKET_CNT => chip.gold_tickets(core),
            core_reg::PROCESS_MONITOR => {
                let control = chip.core_register(core, core_reg::PROCESS_MONITOR_CTRL);
                if control & 0x04 != 0 {
                    PROCESS_MONITORS
                        .get(usize::from(control & 3))
                        .copied()
                        .unwrap_or(0)
                } else {
                    stored
                }
            }
            _ => stored,
        }
    }

    fn core_write(&self, chip: &mut Chip, core: usize, id: u8, value: u8) {
        let value = u16::from(value);
        let stored = match id {
            core_reg::CLOCK_DELAY => (value & 0xFB) | 0x02,
            // the value and its complement
            core_reg::CORE_ENABLE => value << 8 | (!value & 0xFF),
            core_reg::AUTO_CLK_EN => value & 0x60,
            core_reg::CLOCK_SELECT => {
                // with its mask bit, a write leaves the clock selection
                let select = if value & 0x08 != 0 {
                    chip.core_register(core, id) & 0x06
                } else {
                    value & 0x06
                };
                select | (value & 0x01)
            }
            // the overflow status sets itself again
            core_reg::NONCE_BIN_OVERFLOW => (value & 0x05) | 0x10,
            core_reg::HASH_CLOCK_COUNTER
            | core_reg::JOB_VALID_CNT
            | core_reg::GOLD_TICKET_CNT
            | core_reg::PROCESS_MONITOR => return,
            _ => value,
        };
        chip.set_core_register(core, id, stored);
    }

    fn baudrate(&self, chip: &Chip) -> u32 {
        let uart = chip.register(FAST_UART);
        let clock = if uart & UART_ON_PLL1 != 0 {
            pll::vco_hz(chip.register(PLL1)) / (u64::from((uart >> 20) & 0x3F) + 1)
        } else {
            pll::CRYSTAL_HZ
        };
        (clock / ((u64::from((uart >> 8) & 0xFF) + 1) * 8)) as u32
    }

    fn job_format(&self, chip: &Chip) -> JobFormat {
        if Self::rolls(chip) {
            JobFormat::Header
        } else {
            JobFormat::Midstate
        }
    }

    fn core_frequency_hz(&self, chip: &Chip, core: usize) -> u64 {
        let on = chip.register(MISC_CONTROL) & PCE_EN != 0
            || chip.core_register(core, core_reg::CORE_ENABLE) >> 8 == CORE_ON;
        if on {
            Self::clock_hz(chip, core)
        } else {
            0
        }
    }

    fn core_returns(&self, chip: &Chip, core: usize) -> bool {
        chip.core_register(core, core_reg::NONCE_BIN_OVERFLOW) & 0x04 != 0
    }

    fn count_hashes(&self, chip: &mut Chip, domain: usize, count: u32) {
        let Some(&counter) = DOMAIN_COUNTERS.get(domain) else {
            return;
        };
        for addr in [counter, TOTAL_COUNTER, VALID_COUNTER] {
            chip.set_register(addr, chip.register(addr).wrapping_add(count));
        }
    }

    fn count_nonce(&self, chip: &mut Chip) {
        let count = chip.register(RETURNED_COUNTER).wrapping_add(1);
        chip.set_register(RETURNED_COUNTER, count);
    }

    fn nonce_count_bits(&self, chip: &Chip) -> u32 {
        Self::fields(chip).count_bits()
    }

    fn nonce(&self, chip: &Chip, core: usize, small_core: usize, count: u32) -> u32 {
        Self::fields(chip).nonce(core, small_core, count)
    }

    fn locate(&self, chip: &Chip, nonce: u32, small_core: usize) -> Option<(usize, u32)> {
        Self::fields(chip).locate(nonce, small_core)
    }

    fn version_mask(&self, chip: &Chip) -> u16 {
        if Self::rolls(chip) {
            chip.register(VERSION_ROLLING) as u16
        } else {
            0
        }
    }

    fn sweep_ns(&self, chip: &Chip) -> Option<u64> {
        match chip.register(HASH_COUNTING_NUMBER) {
            0 => None,
            number => Some(2 * (u64::from(number) + SWEEP_OVERHEAD) * 40),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bm13xx_model::Chain;

    fn chain(count: usize) -> Chain<Bm1368> {
        let mut chain = Chain::new(Bm1368, count);
        chain.set_nrst(true);
        chain
    }

    #[test]
    fn small_cores_add_up() {
        assert_eq!(Bm1368.small_core_count(), 1276);
        let sum: usize = (0..80).map(|core| Bm1368.small_cores_of(core)).sum();
        assert_eq!(sum, 1276);
    }

    #[test]
    fn registers_read_their_reset_values() {
        let mut chain = chain(1);
        assert_eq!(chain.read_register(0, 0x00), Some(0x1368_0000));
        assert_eq!(chain.read_register(0, 0xC4), Some(0x0000_B898));
        assert_eq!(chain.read_core_register(0, 79, 0), Some(0x009A));
        assert_eq!(chain.baudrate(), 115_740);
        assert_eq!(chain.chip_hashrate(0), 50_000_000 * 1276);
        // the clock monitor counts PLL0 over 256 periods of the crystal, less one
        assert_eq!(chain.read_register(0, 0x6C), Some(0x0001_01FF));
        // a core's clock delay keeps bit 1 and loses bit 2
        chain.write_register(0, 0x3C, 0x0000_80FF);
        assert_eq!(chain.read_core_register(0, 0, 0), Some(0x00FB));
    }

    #[test]
    fn the_die_sensor_converts_while_it_runs() {
        let mut chain = chain(1);
        chain.set_die_temperature(0, 64.0);
        chain.write_register(0, 0xB0, 0x0002_0000);
        chain.write_register(0, 0xB0, 0x0102_0000);
        chain.advance(10_000_000);
        assert_eq!(chain.read_register(0, 0xB4), Some(0));
        chain.write_register(0, 0xB0, 0x1002_0000);
        chain.advance(10_000_000);
        let data = chain.read_register(0, 0xB4).unwrap();
        assert_eq!(data >> 31, 1);
        let celsius = (data & 0xFFFF) as f32 * crate::BM1368_TS_CELSIUS_PER_DOUT
            + crate::BM1368_TS_CELSIUS_AT_DOUT_0;
        assert!((celsius - 64.0).abs() < 0.1);
        // powered down
        chain.write_register(0, 0xB0, 0x8000_0000);
        assert_eq!(chain.read_register(0, 0xB4), Some(0));
    }

    #[test]
    fn the_adc_converts_the_supply_the_multiplexer_picks() {
        let mut chain = chain(1);
        chain.set_supply_voltage(0, 1, 75.0);
        chain.write_register(0, 0xB8, 0x200C_C005);
        chain.write_register(0, 0x54, 5);
        chain.write_register(0, 0xB8, 0x202C_C005);
        assert_eq!(chain.read_register(0, 0xBD), Some(0x5FFD_3FF2));
        chain.advance(40_000_000);
        let data = chain.read_register(0, 0xBD).unwrap();
        assert_eq!(data >> 31, 1);
        let millivolts = 600.0 * ((data & 0x7FFF) as f32 / 16384.0 - 1.0);
        assert!((millivolts - 75.0).abs() < 0.1);
    }

    #[test]
    fn nonces_start_at_the_nonce_offset() {
        let mut chain = chain(1);
        chain.write_register(0, 0xA4, 0x9000_FFFF);
        chain.write_register(0, 0x0C, 0x8000_8000);
        let chip = chain.chip(0).unwrap();
        assert_eq!(Bm1368.nonce(chip, 2, 0, 1), 2 << 25 | 0x100_0001);
        assert_eq!(Bm1368.locate(chip, 2 << 25 | 0x100_0001, 0), Some((2, 1)));
        assert_eq!(Bm1368.sweep_ns(chip), None);
    }
}
