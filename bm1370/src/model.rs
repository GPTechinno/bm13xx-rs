//! Model of the BM1370, for emulators and driver tests.
//!
//! [`Bm1370`] is what a `bm13xx_model::Chain` needs to know of the chip:
//!
//! ```
//! use bm1370::model::Bm1370;
//! use bm13xx_model::Chain;
//! use bm13xx_protocol::command::{Command, Destination};
//!
//! let mut chain = Chain::new(Bm1370, 2);
//! chain.set_nrst(true);
//! chain.receive(&Command::read_reg(0x00, Destination::All));
//! chain.advance(10_000_000);
//! let mut responses = [0; 18];
//! assert_eq!(chain.read(&mut responses), 18);
//! assert_eq!(responses[..6], [0xAA, 0x55, 0x13, 0x70, 0x00, 0x00]);
//! ```
//!
//! # What the model assumes
//!
//! - An ADC conversion takes 30 ms. Bit 23 of `ADC_CTRL0` converts the die's sensor, which
//!   then gives its code in `DV0` and its complement to 32768 in `DV1`; without it the ADC
//!   converts the supply channel bits 15:13 select, `DV1` at mid-scale.
//! - The process monitors of every core read the same values.
//! - A sweep lasts 134 pairs of crystal periods more than the hash counting number.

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
const PLL1: u8 = 0x60;
const PLL2: u8 = 0x64;
const CLOCK_MONITOR: u8 = 0x6C;
const DOMAIN_COUNTERS: [u8; 4] = [0x88, 0x89, 0x8A, 0x8B];
const TOTAL_COUNTER: u8 = 0x8C;
const VALID_COUNTER: u8 = 0x90;
const RETURNED_COUNTER: u8 = 0x94;
const VERSION_ROLLING: u8 = 0xA4;
const SOFT_RESET: u8 = 0xA8;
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
const ADC_START: u32 = 1 << 21;
const ADC_DIE: u32 = 1 << 23;
const DATA_READY: u32 = 1 << 31;
/// `AUTO_WORK_CFG` writes its clock selection back to every core.
const CLK_SEL_EN: u32 = 1 << 15;
const ADC_CONVERSION_NS: u64 = 30_000_000;
/// The ADC's full scale on a supply channel, in mV.
const SUPPLY_SCALE_MV: f32 = crate::adc::SUPPLY_ADC.scale_mv;
/// What a sweep lasts beyond the hash counting number, in pairs of crystal periods of 40 ns.
const SWEEP_OVERHEAD: u64 = 134;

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

const RESET_REGISTERS: [(u8, u32); 27] = [
    (0x08, 0xC054_0165),
    (0x18, 0x0000_C100),
    (0x20, 0x0000_0007),
    (0x24, 0x0010_0000),
    (0x27, 0x0006_0000),
    (0x28, 0x0130_1A00),
    (0x2C, 0x000F_0000),
    (0x30, 0x0000_0080),
    (0x40, 0x007F_0129),
    (0x58, 0x0001_2111),
    (0x5C, 0x0000_FFFF),
    (0x60, 0x2050_0174),
    (0x64, 0x2050_0174),
    (0x9C, 0x00F7_0077),
    (0xA4, 0x0000_FFFF),
    (0xA8, 0x0007_0000),
    (0xB8, 0x2000_0000),
    (0xB9, 0x0000_4480),
    (0xBA, 0x0000_0010),
    (0xBC, 0x0000_3313),
    (0xBD, 0x0018_0400),
    (0xC0, 0x0000_2000),
    (0xC4, 0x0000_B850),
    (0xD1, 0x0000_FFFF),
    (0xD2, 0xFFFF_FFFF),
    (0xD5, 0x0000_0040),
    (0xD9, 0x3333_3333),
];

const RESET_CORE_REGISTERS: [(u8, u16); 5] = [
    (0, 0x0052),
    (6, 0x0008),
    (13, 0x0015),
    (22, 0x0800),
    (23, 0x0080),
];

/// The BM1370.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bm1370;

impl Bm1370 {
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

    /// Starts the conversion a write of `ADC_CTRL0` asks for.
    fn convert(chip: &mut Chip, control: u32) {
        // a conversion left unfinished changes nothing of the data
        if let Some(data) = chip.converted(Chip::ADC) {
            chip.set_register(ADC_DATA, data);
        }
        let (dv0, dv1) = if control & ADC_DIE != 0 {
            let code = (((chip.die_celsius() - crate::BM1370_ADC_CELSIUS_AT_CODE_0)
                / crate::BM1370_ADC_CELSIUS_PER_CODE
                + 0.5) as u32)
                .clamp(1, 0x7FFF);
            (code, 0x8000 - code)
        } else {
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
            (((code + 0.5) as u32).min(0x7FFF), 0x4000)
        };
        chip.start_conversion(Chip::ADC, dv1 << 16 | dv0, ADC_CONVERSION_NS);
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

impl Model for Bm1370 {
    fn name(&self) -> &'static str {
        "BM1370"
    }

    fn chip_id(&self) -> u16 {
        0x1370
    }

    fn core_count(&self) -> usize {
        128
    }

    fn core_small_core_count(&self) -> usize {
        16
    }

    fn short_cores(&self) -> &'static [(usize, usize)] {
        &[(15, 12), (127, 12)]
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
                // the cycles of the PLL in 256 periods of the crystal
                let cycles = pll::output_hz(chip.register(pll)) * 256 / pll::CRYSTAL_HZ;
                stored | 1 << 16 | cycles.min(0xFFFF) as u32
            }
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
            CORE_REGISTER_VALUE | ADC_DATA => return,
            // any write clears a counter
            0x4C | 0x50 | 0x88..=0x8C | VALID_COUNTER | RETURNED_COUNTER => 0,
            CLOCK_MONITOR => value & 0x0300_0000,
            VERSION_ROLLING => value & 0xC000_FFFF,
            // its pulses clear themselves
            SOFT_RESET => value & !0xF000_01F0,
            ADC_CTRL0 => {
                if value & ADC_START != 0 {
                    Self::convert(chip, value);
                }
                value & 0x3FDF_1F7F
            }
            0xB9 => value & 0xFFFF_7FFF,
            0xBA => value & 0xF0FF_1FFF,
            0xBB => value & 0x07FF_FFFF,
            0x20 => value & 0xC000_0007,
            0xA0 => value & 0xFF,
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
            core_reg::CLOCK_DELAY => value | 0x02,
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

    fn chain(count: usize) -> Chain<Bm1370> {
        let mut chain = Chain::new(Bm1370, count);
        chain.set_nrst(true);
        chain
    }

    #[test]
    fn small_cores_add_up() {
        assert_eq!(Bm1370.small_core_count(), 2040);
        let sum: usize = (0..128).map(|core| Bm1370.small_cores_of(core)).sum();
        assert_eq!(sum, 2040);
    }

    #[test]
    fn registers_read_their_reset_values() {
        let chain = chain(1);
        assert_eq!(chain.read_register(0, 0x00), Some(0x1370_0000));
        assert_eq!(chain.read_register(0, 0x08), Some(0xC054_0165));
        assert_eq!(chain.read_register(0, 0xA4), Some(0x0000_FFFF));
        assert_eq!(chain.read_core_register(0, 7, 0), Some(0x0052));
        assert_eq!(chain.baudrate(), 115_740);
        assert_eq!(chain.core_frequency_hz(0, 0), 50_000_000);
    }

    #[test]
    fn pll_and_uart_set_the_clocks() {
        let mut chain = chain(1);
        // 25 MHz x 0xA8 / 2 / (4 x 1) = 525 MHz
        chain.write_register(0, 0x08, 0x40A8_0230);
        assert_eq!(chain.read_register(0, 0x08), Some(0xC0A8_0230));
        assert_eq!(chain.core_frequency_hz(0, 0), 525_000_000);
        assert_eq!(chain.chip_hashrate(0), 525_000_000 * 2040);
        chain.write_register(0, 0x28, 0x0130_0200);
        assert_eq!(chain.baudrate(), 1_041_666);
        // PLL1 at 2.4 GHz, divided by 6
        chain.write_register(0, 0x60, 0x5060_0111);
        chain.write_register(0, 0x28, 0x8450_0300);
        assert_eq!(chain.baudrate(), 12_500_000);
    }

    #[test]
    fn cores_follow_their_registers() {
        let mut chain = chain(1);
        // every core off but by its enable register, then core 3 on
        chain.write_register(0, 0x18, 0x0000_C000);
        assert_eq!(chain.chip_hashrate(0), 0);
        chain.write_register(0, 0x3C, 0x0003_82AA);
        assert_eq!(chain.read_core_register(0, 3, 2), Some(0xAA55));
        assert_eq!(chain.chip_hashrate(0), 50_000_000 * 16);
        // core 3 on PLL1, bypassed
        chain.write_register(0, 0x3C, 0x0003_8B02);
        assert_eq!(chain.core_frequency_hz(0, 3), 25_000_000);
        // a write to every core is mirrored in AUTO_WORK_CFG, which writes it back
        chain.write_register(0, 0x3C, 0x8000_8B00);
        assert_eq!(chain.read_register(0, 0xC4), Some(0x0000_B850));
        chain.write_register(0, 0x3C, 0x0003_8B04);
        assert_eq!(chain.read_core_register(0, 3, 11), Some(0x04));
        chain.advance(1_000_000_000);
        assert_eq!(chain.read_core_register(0, 3, 11), Some(0x00));
    }

    #[test]
    fn core_reads_return_when_the_gate_is_open() {
        let mut chain = chain(1);
        chain.set_paced(false);
        chain.write_register(0, 0x3C, 0x8000_0000);
        assert_eq!(chain.readable(), 0);
        assert_eq!(chain.read_register(0, 0x40), Some(0x007F_0052));
        chain.write_register(0, 0x18, 0x0F0F_C100);
        chain.write_register(0, 0x3C, 0x0005_0000);
        let mut frame = [0; 9];
        assert_eq!(chain.read(&mut frame), 9);
        assert_eq!(frame[..7], [0xAA, 0x55, 0x00, 0x05, 0x00, 0x52, 0x00]);
        assert_eq!(frame[7], 0x40);
        // the hash clock counter: 50 MHz is 8 cycles in 4 periods of the crystal
        chain.write_register(0, 0x3C, 0x8000_8301);
        assert_eq!(chain.read_core_register(0, 0, 4), Some(0x0808));
    }

    #[test]
    fn the_adc_converts_the_die_and_the_supplies() {
        let mut chain = chain(1);
        chain.set_die_temperature(0, 61.5);
        chain.set_supply_voltage(0, 2, 290.0);
        chain.write_register(0, 0xB8, 0x23AC_000D);
        assert_eq!(chain.read_register(0, 0xB8), Some(0x238C_000D));
        // not converted yet
        assert_eq!(chain.read_register(0, 0xBD), Some(0x0018_0400));
        chain.advance(60_000_000);
        let data = chain.read_register(0, 0xBD).unwrap();
        assert_eq!(data >> 31, 1);
        let code = data & 0x7FFF;
        assert_eq!((data >> 16) & 0x7FFF, 0x8000 - code);
        let celsius =
            code as f32 * crate::BM1370_ADC_CELSIUS_PER_CODE + crate::BM1370_ADC_CELSIUS_AT_CODE_0;
        assert!((celsius - 61.5).abs() < 0.02);
        // supply channel 2 is selector 4
        chain.write_register(0, 0xB8, 0x232C_830D);
        chain.advance(60_000_000);
        let dv0 = (chain.read_register(0, 0xBD).unwrap() & 0x7FFF) as f32;
        assert!((2.0 * SUPPLY_SCALE_MV * (dv0 / 16384.0 - 1.0) - 290.0).abs() < 0.2);
    }

    #[test]
    fn nonces_tell_their_core_and_come_back() {
        let mut chain = chain(1);
        chain.write_register(0, 0x00, 0x04);
        let chip = chain.chip(0).unwrap();
        // without version rolling the small core is in the nonce
        assert_eq!(Bm1370.nonce_count_bits(chip), 21);
        let nonce = Bm1370.nonce(chip, 9, 13, 5);
        assert_eq!(nonce, 9 << 25 | 13 << 21 | ((0x08_0000 >> 4) + 5));
        assert_eq!(Bm1370.locate(chip, nonce, 13), Some((9, 5)));
        assert_eq!(Bm1370.locate(chip, nonce, 12), None);
        chain.write_register(0, 0xA4, 0x9000_FFFF);
        chain.write_register(0, 0x0C, 0x8000_4000);
        let chip = chain.chip(0).unwrap();
        assert_eq!(Bm1370.nonce_count_bits(chip), 25);
        assert_eq!(Bm1370.version_mask(chip), 0xFFFF);
        let nonce = Bm1370.nonce(chip, 127, 0, 0x1FF_FFFF);
        assert_eq!(nonce, 127 << 25 | 0x7F_FFFF);
        assert_eq!(Bm1370.locate(chip, nonce, 3), Some((127, 0x1FF_FFFF)));
        // a nonce offset without its valid bit is not taken
        chain.write_register(0, 0x0C, 0x0000_1234);
        assert_eq!(chain.read_register(0, 0x0C), Some(0x8000_4000));
    }

    #[test]
    fn a_sweep_follows_the_hash_counting_number() {
        let mut chain = chain(1);
        assert_eq!(Bm1370.sweep_ns(chain.chip(0).unwrap()), None);
        chain.write_register(0, 0x10, 0x0000_1EB5);
        assert_eq!(
            Bm1370.sweep_ns(chain.chip(0).unwrap()),
            Some((0x1EB5 + 134) * 80)
        );
    }
}
