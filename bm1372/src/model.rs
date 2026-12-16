//! Models of the BM1372 and of the chip that identifies as BM1373, for emulators and driver
//! tests.
//!
//! [`Bm1372`] and [`Bm1373`] are what a `bm13xx_model::Chain` needs to know of the chips:
//!
//! ```
//! use bm1372::model::Bm1373;
//! use bm13xx_model::Chain;
//! use bm13xx_protocol::command::{Command, Destination};
//!
//! let mut chain = Chain::new(Bm1373, 2);
//! chain.set_nrst(true);
//! chain.receive(&Command::read_reg(0x00, Destination::All));
//! chain.advance(10_000_000);
//! let mut responses = [0; 18];
//! assert_eq!(chain.read(&mut responses), 18);
//! assert_eq!(responses[..6], [0xAA, 0x55, 0x13, 0x73, 0x00, 0x00]);
//! ```
//!
//! # What the model assumes
//!
//! - The serial port is clocked by the crystal only.
//! - An ADC conversion takes 30 ms, a conversion of the die temperature sensor 5 ms.
//! - The registers of the cores are the BM1370's, less the choice of a hash clock, and the
//!   process monitors of every core read the same values.
//! - A nonce holds bit 4 of the chip address in its bit 24, bit 5 in its bit 22 and bit 6 in its
//!   bit 21, the two lowest bits of the core number in its bits 23 and 20.
//! - A sweep lasts 134 pairs of crystal periods more than the hash counting number.

use bm13xx_model::{pll, Chip, CoreCommand, JobFormat, Model};

const CHIP_ADDRESS: u8 = 0x00;
const SECONDS: u8 = 0x04;
const PLL0: u8 = 0x08;
const HASH_COUNTING_NUMBER: u8 = 0x10;
const MISC_CONTROL: u8 = 0x18;
const FAST_UART: u8 = 0x28;
const CORE_REGISTER_CONTROL: u8 = 0x3C;
const CORE_REGISTER_VALUE: u8 = 0x40;
const PLL1: u8 = 0x60;
const PLL2: u8 = 0x61;
const CLOCK_MONITOR: u8 = 0x6C;
const DOMAIN_COUNTERS: [u8; 8] = [0x88, 0x89, 0x8A, 0x8B, 0xAC, 0xAD, 0xAE, 0xAF];
const TOTAL_COUNTER: u8 = 0x8C;
const VALID_COUNTER: u8 = 0x90;
const RETURNED_COUNTER: u8 = 0x94;
const VERSION_ROLLING: u8 = 0xA4;
const SOFT_RESET: u8 = 0xA8;
const SENSOR_CTRL: u8 = 0xB2;
const SENSOR_DATA: u8 = 0xB3;
const ADC_CTRL0: u8 = 0xB8;
const ADC_DATA: u8 = 0xBD;
const AUTO_WORK_CFG: u8 = 0xC4;

/// The cores stay on whatever their core enable register holds.
const PCE_EN: u32 = 1 << 8;
/// The cores answer the reads of their registers with a frame each.
const CORE_READ_RETURNS: u32 = 0x0F0F_0000;
const VERSION_ROLLING_EN: u32 = 1 << 31;
/// The die temperature sensor: powered down, running, and out of its reset.
const TS_PD: u32 = 1 << 31;
const TS_RUN_EN: u32 = 1 << 28;
const TS_SOFT_RSTN: u32 = 1 << 17;
const ADC_START: u32 = 1 << 21;
const DATA_READY: u32 = 1 << 31;
const ADC_CONVERSION_NS: u64 = 30_000_000;
const SENSOR_CONVERSION_NS: u64 = 5_000_000;
/// The ADC's full scale on a supply channel, in mV.
const SUPPLY_SCALE_MV: f32 = crate::adc::SUPPLY_ADC.scale_mv;
/// What a sweep lasts beyond the hash counting number, in pairs of crystal periods of 40 ns.
const SWEEP_OVERHEAD: u64 = 134;
/// The bits a small core counts through.
const COUNT_BITS: u32 = 20;
const COUNT_MASK: u32 = (1 << COUNT_BITS) - 1;
/// The bits of a nonce that tell its chip.
const CHIP_BITS: u32 = 1 << 24 | 1 << 22 | 1 << 21;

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

const RESET_REGISTERS: [(u8, u32); 30] = [
    (0x08, 0xC054_0165),
    (0x18, 0x0000_C100),
    (0x20, 0x0000_000F),
    (0x24, 0x0010_0000),
    (0x27, 0x0006_0000),
    (0x28, 0x0000_1A00),
    (0x2C, 0x000F_0000),
    (0x30, 0x0000_01B0),
    (0x40, 0x0030_0010),
    (0x54, 0x0000_0002),
    (0x58, 0x0001_2111),
    (0x5C, 0x0000_FFFF),
    (0x60, 0x2050_0174),
    (0x61, 0x2050_0174),
    (0x9C, 0x00F7_0075),
    (0xA4, 0x0000_FFFF),
    (0xA8, 0x0007_0000),
    (0xB0, 0xF9C1_E60B),
    (0xB2, 0x8000_0000),
    (0xB8, 0x2000_0000),
    (0xB9, 0x0000_4480),
    (0xBC, 0x0000_3313),
    (0xBD, 0x1000_4008),
    (0xC0, 0x0000_2000),
    (0xC4, 0x0000_B850),
    (0xD1, 0x0000_FFFF),
    (0xD2, 0xFFFF_FFFF),
    (0xD5, 0x0000_0040),
    (0xD9, 0x3333_3333),
    (0xDF, 0x3333_3333),
];

const RESET_CORE_REGISTERS: [(u8, u16); 5] = [
    (0, 0x0052),
    (6, 0x0008),
    (13, 0x0015),
    (22, 0x0800),
    (23, 0x0080),
];

/// The BM1372.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bm1372;

/// The chip that identifies as BM1373: a BM1372 but for its chip identification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bm1373;

/// The chip rolls the version of the block headers it is given.
fn rolls(chip: &Chip) -> bool {
    chip.register(VERSION_ROLLING) & VERSION_ROLLING_EN != 0
}

/// The bits of its nonces that tell the chip, from its address.
fn chip_bits(chip: &Chip) -> u32 {
    let index = u32::from(chip.address() >> 4);
    (index & 1) << 24 | ((index >> 1) & 1) << 22 | ((index >> 2) & 1) << 21
}

/// Starts a conversion of the supply channel bits 15:13 of `ADC_CTRL0` select.
fn convert(chip: &mut Chip, control: u32) {
    // a conversion left unfinished changes nothing of the data
    if let Some(data) = chip.converted(Chip::ADC) {
        chip.set_register(ADC_DATA, data);
    }
    let channel = match (control >> 13) & 7 {
        1 => Some(0),
        2 => Some(1),
        4 => Some(2),
        5 => Some(3),
        _ => None,
    };
    let millivolts = channel.map_or(0.0, |channel| chip.supply_millivolts(channel));
    // channels 2 and 3 sense half of their rail
    let k = if matches!(channel, Some(2 | 3)) {
        2.0
    } else {
        1.0
    };
    let code = 16384.0 * (millivolts / (k * SUPPLY_SCALE_MV) + 1.0);
    let dv0 = ((code + 0.5) as u32).min(0x7FFF);
    chip.start_conversion(Chip::ADC, 0x4000 << 16 | dv0, ADC_CONVERSION_NS);
}

/// The die temperature sensor converts while it runs, powered and out of its reset.
fn sense(chip: &mut Chip, control: u32) {
    if control & TS_RUN_EN != 0 && control & TS_SOFT_RSTN != 0 && control & TS_PD == 0 {
        let dout = ((chip.die_celsius() - crate::BM1372_TS_CELSIUS_AT_DOUT_0)
            / crate::BM1372_TS_CELSIUS_PER_DOUT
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
        core_reg::CLOCK_SELECT if value & 0x08 == 0 => (auto & !(3 << 9)) | ((value >> 1) & 3) << 9,
        core_reg::NONCE_BIN_OVERFLOW => {
            (auto & !(3 << 11)) | (value & 1) << 11 | ((value >> 2) & 1) << 12
        }
        _ => auto,
    };
    chip.set_register(AUTO_WORK_CFG, auto);
}

macro_rules! model {
    ($chip:ident, $name:literal, $chip_id:literal) => {
        impl Model for $chip {
            fn name(&self) -> &'static str {
                $name
            }

            fn chip_id(&self) -> u16 {
                $chip_id
            }

            fn core_count(&self) -> usize {
                432
            }

            fn core_small_core_count(&self) -> usize {
                16
            }

            fn short_cores(&self) -> &'static [(usize, usize)] {
                &[(26, 12), (431, 12)]
            }

            fn hash_domain_count(&self) -> usize {
                8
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
                        let pll = match (stored >> 24) & 7 {
                            0 => PLL0,
                            1 => PLL1,
                            _ => PLL2,
                        };
                        // the cycles of the PLL in 256 periods of the crystal
                        let cycles = pll::output_hz(chip.register(pll)) * 256 / pll::CRYSTAL_HZ;
                        stored | 1 << 16 | cycles.min(0xFFFF) as u32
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
                    CORE_REGISTER_CONTROL => {
                        let command = CoreCommand::decode(value);
                        let returns =
                            chip.register(MISC_CONTROL) & CORE_READ_RETURNS == CORE_READ_RETURNS;
                        command.run(self, chip, CORE_REGISTER_VALUE, returns);
                        if command.all && command.write {
                            mirror(chip, command.id, command.value);
                        }
                        value
                    }
                    CORE_REGISTER_VALUE | SENSOR_DATA | ADC_DATA => return,
                    // any write clears a counter
                    0x4C | 0x50 | 0x88..=0x8C | 0xAC..=0xAF | VALID_COUNTER | RETURNED_COUNTER => 0,
                    CLOCK_MONITOR => value & 0x0700_0000,
                    VERSION_ROLLING => value & 0xC000_FFFF,
                    // its pulses clear themselves
                    SOFT_RESET => value & !0xF000_01F0,
                    SENSOR_CTRL => {
                        sense(chip, value);
                        value
                    }
                    ADC_CTRL0 => {
                        if value & ADC_START != 0 {
                            convert(chip, value);
                        }
                        value & 0x3FDF_1F7F
                    }
                    0xB9 => value & 0xFFFF_7FFF,
                    0xBA => value & 0xF0FF_1FFF,
                    0xBB => value & 0x07FF_FFFF,
                    AUTO_WORK_CFG => value & 0xFFFF,
                    _ => value,
                };
                chip.set_register(addr, stored);
            }

            fn core_read(&self, chip: &Chip, core: usize, id: u8) -> u16 {
                let stored = chip.core_register(core, id);
                match id {
                    core_reg::HASH_CLOCK_COUNTER
                        if chip.core_register(core, core_reg::HASH_CLOCK_CTRL) & 1 != 0 =>
                    {
                        // the cycles of the hash clock in 4 periods of the crystal, in each byte
                        let hz = pll::output_hz(chip.register(PLL0));
                        let cycles = (hz * 4 / pll::CRYSTAL_HZ).min(0xFF) as u16;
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
                    core_reg::CLOCK_DELAY => value | 0x02,
                    // the value and its complement
                    core_reg::CORE_ENABLE => value << 8 | (!value & 0xFF),
                    core_reg::AUTO_CLK_EN => value & 0x60,
                    core_reg::CLOCK_SELECT => {
                        // with its mask bit, a write leaves bits 2:1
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
                let divider = u64::from((chip.register(FAST_UART) >> 8) & 0x1FF) + 1;
                (pll::CRYSTAL_HZ / (divider * 8)) as u32
            }

            fn job_format(&self, chip: &Chip) -> JobFormat {
                if rolls(chip) {
                    JobFormat::Header
                } else {
                    JobFormat::Midstate
                }
            }

            fn core_frequency_hz(&self, chip: &Chip, core: usize) -> u64 {
                let on = chip.register(MISC_CONTROL) & PCE_EN != 0
                    || chip.core_register(core, core_reg::CORE_ENABLE) >> 8 == CORE_ON;
                if on {
                    pll::output_hz(chip.register(PLL0))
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

            fn nonce_count_bits(&self, _chip: &Chip) -> u32 {
                COUNT_BITS
            }

            fn nonce(&self, chip: &Chip, core: usize, _small_core: usize, count: u32) -> u32 {
                let core = core as u32;
                (core >> 2) << 25
                    | ((core >> 1) & 1) << 23
                    | (core & 1) << 20
                    | chip_bits(chip)
                    | (count & COUNT_MASK)
            }

            fn locate(&self, chip: &Chip, nonce: u32, _small_core: usize) -> Option<(usize, u32)> {
                if nonce & CHIP_BITS != chip_bits(chip) {
                    return None;
                }
                let core = (nonce >> 25) << 2 | ((nonce >> 23) & 1) << 1 | ((nonce >> 20) & 1);
                Some((core as usize, nonce & COUNT_MASK))
            }

            fn version_mask(&self, chip: &Chip) -> u16 {
                if rolls(chip) {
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
    };
}

model!(Bm1372, "BM1372", 0x1372);
model!(Bm1373, "BM1373", 0x1373);

#[cfg(test)]
mod tests {
    use super::*;
    use bm13xx_model::Chain;

    fn chain(count: usize) -> Chain<Bm1373> {
        let mut chain = Chain::new(Bm1373, count);
        chain.set_nrst(true);
        chain
    }

    #[test]
    fn small_cores_add_up() {
        assert_eq!(Bm1372.small_core_count(), 6904);
        let sum: usize = (0..432).map(|core| Bm1373.small_cores_of(core)).sum();
        assert_eq!(sum, 6904);
    }

    #[test]
    fn both_chips_tell_which_they_are() {
        let mut bm1372 = Chain::new(Bm1372, 1);
        bm1372.set_nrst(true);
        assert_eq!(bm1372.read_register(0, 0x00), Some(0x1372_0000));
        assert_eq!(bm1372.model().name(), "BM1372");
        let chain = chain(1);
        assert_eq!(chain.read_register(0, 0x00), Some(0x1373_0000));
        assert_eq!(chain.model().name(), "BM1373");
    }

    #[test]
    fn registers_read_their_reset_values() {
        let mut chain = chain(1);
        assert_eq!(chain.read_register(0, 0x28), Some(0x0000_1A00));
        assert_eq!(chain.read_register(0, 0x6C), Some(0x0001_0200));
        assert_eq!(chain.read_core_register(0, 431, 0), Some(0x0052));
        assert_eq!(chain.baudrate(), 115_740);
        assert_eq!(chain.chip_hashrate(0), 50_000_000 * 6904);
        // 1 Mbaud
        chain.write_register(0, 0x28, 0x0000_0200);
        assert_eq!(chain.baudrate(), 1_041_666);
        // the version rolling register does not keep bit 28
        chain.write_register(0, 0xA4, 0x9000_FFFF);
        assert_eq!(chain.read_register(0, 0xA4), Some(0x8000_FFFF));
        // the clock monitor at 500 MHz
        chain.write_register(0, 0x08, 0x40A0_0230);
        assert_eq!(chain.read_register(0, 0x6C), Some(0x0001_1400));
    }

    #[test]
    fn the_die_sensor_converts_while_it_runs() {
        let mut chain = chain(1);
        chain.set_die_temperature(0, 58.0);
        for control in [0x4002_0000, 0x6002_0000, 0x6102_0000] {
            chain.write_register(0, 0xB2, control);
            chain.advance(10_000_000);
        }
        assert_eq!(chain.read_register(0, 0xB3), Some(0));
        chain.write_register(0, 0xB2, 0x7002_0000);
        chain.advance(10_000_000);
        let data = chain.read_register(0, 0xB3).unwrap();
        assert_eq!(data >> 31, 1);
        let celsius = (data & 0xFFFF) as f32 * crate::BM1372_TS_CELSIUS_PER_DOUT
            + crate::BM1372_TS_CELSIUS_AT_DOUT_0;
        assert!((celsius - 58.0).abs() < 0.1);
    }

    #[test]
    fn the_adc_converts_the_supplies() {
        let mut chain = chain(1);
        chain.set_supply_voltage(0, 3, 310.0);
        // supply channel 3 is selector 5
        chain.write_register(0, 0xB8, 0x232C_A00D);
        chain.advance(60_000_000);
        let data = chain.read_register(0, 0xBD).unwrap();
        assert_eq!(data >> 31, 1);
        let millivolts = 2.0 * SUPPLY_SCALE_MV * ((data & 0x7FFF) as f32 / 16384.0 - 1.0);
        assert!((millivolts - 310.0).abs() < 0.2);
    }

    #[test]
    fn nonces_tell_their_core_and_their_chip() {
        let mut chain = chain(2);
        chain.write_register(1, 0x00, 0x10);
        let chip = chain.chip(1).unwrap();
        assert_eq!(Bm1373.nonce_count_bits(chip), 20);
        // core 431 is 107 in bits 31:25, 1 in bit 23 and 1 in bit 20
        let nonce = Bm1373.nonce(chip, 431, 0, 0x1234);
        assert_eq!(nonce, 107 << 25 | 1 << 24 | 1 << 23 | 1 << 20 | 0x1234);
        assert_eq!(Bm1373.locate(chip, nonce, 0), Some((431, 0x1234)));
        // the other chip has not that nonce
        assert_eq!(Bm1373.locate(chain.chip(0).unwrap(), nonce, 0), None);
    }

    #[test]
    fn the_hash_counters_count_eight_domains() {
        let mut chain = chain(1);
        chain.write_register(0, 0xAC, 0x1234);
        assert_eq!(chain.read_register(0, 0xAC), Some(0));
        assert_eq!(Bm1373.hash_domain_count(), 8);
        assert_eq!(Bm1373.hash_domain_of(0), 0);
        assert_eq!(Bm1373.hash_domain_of(431), 7);
    }
}
