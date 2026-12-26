//! Model of the BM1362, for emulators and driver tests.
//!
//! [`Bm1362`] is what a `bm13xx_model::Chain` needs to know of the chip:
//!
//! ```
//! use bm1362::model::Bm1362;
//! use bm13xx_model::Chain;
//! use bm13xx_protocol::command::{Command, Destination};
//!
//! let mut chain = Chain::new(Bm1362, 2);
//! chain.set_nrst(true);
//! chain.receive(&Command::read_reg(0x00, Destination::All));
//! chain.advance(10_000_000);
//! let mut responses = [0; 18];
//! assert_eq!(chain.read(&mut responses), 18);
//! assert_eq!(responses[..6], [0xAA, 0x55, 0x13, 0x62, 0x03, 0x00]);
//! ```
//!
//! # What the model assumes
//!
//! - The top process monitor counts nothing, and the chip answers whatever its response time out.
//! - A write of any value clears a counter.
//! - The clock monitor measures the crystal once it is written.
//! - The process monitors of every core read the same values.
//! - Every core hashes once it is out of its soft reset, whatever its core enable register holds.
//! - A core in its soft reset takes the writes of its registers.
//! - A sweep lasts 67 pairs of crystal periods more than the hash counting number.

use bm13xx_model::{pll, Chip, CoreCommand, JobFormat, Model, NonceFields};

const CHIP_ADDRESS: u8 = 0x00;
const SECONDS: u8 = 0x04;
const PLL0: u8 = 0x08;
const HASH_COUNTING_NUMBER: u8 = 0x10;
const MISC_CONTROL: u8 = 0x18;
const FAST_UART: u8 = 0x28;
const CORE_REGISTER_CONTROL: u8 = 0x3C;
const CORE_REGISTER_VALUE: u8 = 0x40;
const PLL1: u8 = 0x60;
const CLOCK_MONITOR: u8 = 0x6C;
const TOTAL_COUNTER: u8 = 0x8C;
/// The nonces the ticket mask keeps the chip from returning.
const HELD_COUNTER: u8 = 0x90;
const RETURNED_COUNTER: u8 = 0x94;
const PAD_CHECK: u8 = 0x9C;
const VERSION_ROLLING: u8 = 0xA4;
const SOFT_RESET: u8 = 0xA8;

/// Bits 15:8 of the chip identification register.
const IDENT: u32 = 0x03;
/// Bits 31:28 of `MISC_CONTROL` that take the cores out of their soft reset.
const CORES_RELEASED: u32 = 0xB;
const UART_ON_PLL1: u32 = 1 << 26;
const VERSION_ROLLING_EN: u32 = 1 << 31;
/// `CORE_REGISTER_CONTROL` holds a read the cores have answered.
const CORE_READ_DONE: u32 = 1 << 14;
/// The hash counting number reads something else than what was written.
const HCN_RD_CTRL: u32 = 1 << 31;
/// `CLOCK_MONITOR` holds a count.
const CLOCK_COUNTED: u32 = 1 << 16;
/// The clock `CLOCK_MONITOR` counts.
const MON_CLK_SEL: u32 = 1 << 24;
/// The periods of the crystal `CLOCK_MONITOR` counts over.
const MONITOR_PERIODS: u32 = 256;
/// The bits of `PAD_CHECK` that take a write.
const PAD_CHECK_WRITABLE: u32 = 0xF700_0000;
/// What a sweep lasts beyond the hash counting number, in pairs of crystal periods of 40 ns.
const SWEEP_OVERHEAD: u64 = 67;

mod core_reg {
    pub const CLOCK_DELAY: u8 = 0;
    pub const CORE_ENABLE: u8 = 2;
    pub const HASH_CLOCK_CTRL: u8 = 3;
    pub const HASH_CLOCK_COUNTER: u8 = 4;
    pub const TIMING_BORROW: u8 = 5;
    pub const PG_MONT: u8 = 6;
    pub const AUTO_CLK_EN: u8 = 8;
    pub const JOB_VALID_CNT: u8 = 9;
    pub const GOLD_TICKET_CNT: u8 = 10;
    pub const PROCESS_MONITOR_CTRL: u8 = 15;
    pub const PROCESS_MONITOR: u8 = 16;
    pub const OCV_PULSE_WIDTH: u8 = 22;
    pub const OCV_SEL: u8 = 23;
}

/// The start bit of a core's process monitors, which reads 0.
const PROCESS_MONITOR_START: u16 = 1 << 2;
/// What the four process monitors of a core count in 4 periods of the crystal.
const PROCESS_MONITORS: [u16; 4] = [0x0077, 0x00D1, 0x00CF, 0x0030];

/// The periods of the crystal the cores count their hash clock and their process monitors over,
/// set by bits 28:27 of `FAST_UART`.
fn core_count_periods(chip: &Chip) -> u64 {
    match chip.register(FAST_UART) >> 27 & 0b11 {
        0 | 1 => 4,
        2 => 8,
        _ => 16,
    }
}

const RESET_REGISTERS: [(u8, u32); 19] = [
    (0x08, 0xC054_0165),
    (0x18, 0x0000_C100),
    (0x20, 0x0000_0003),
    (0x24, 0x0010_0000),
    (0x28, 0x0130_1A00),
    (0x2C, 0x000F_0000),
    (0x30, 0x0000_0041),
    (0x58, 0x0001_2111),
    (0x5C, 0x0000_FFFF),
    (0x60, 0x2050_0174),
    (0x9C, 0x0003_00F3),
    (0xA4, 0x0000_FFFF),
    (0xBC, 0x0000_3313),
    (0xC0, 0x0000_2000),
    (0xD0, 0x0000_0070),
    (0xD4, 0x0037_6400),
    (0xD8, 0x3030_3030),
    (0xDC, 0x0000_FFFF),
    (0xEC, 0x0000_0008),
];

const RESET_CORE_REGISTERS: [(u8, u16); 10] = [
    (0, 0x0070),
    (5, 0x0040),
    (6, 0x0008),
    (7, 0x0011),
    (17, 0x0004),
    (22, 0x0800),
    (23, 0x0080),
    (26, 0x00FF),
    (27, 0x005A),
    (28, 0x00A5),
];

/// The BM1362.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bm1362;

impl Bm1362 {
    /// The cores are out of their soft reset.
    fn cores_released(chip: &Chip) -> bool {
        chip.register(MISC_CONTROL) >> 28 == CORES_RELEASED
    }

    /// The chip rolls the version of the block headers it is given.
    fn rolls(chip: &Chip) -> bool {
        chip.register(VERSION_ROLLING) & VERSION_ROLLING_EN != 0
    }

    fn fields(chip: &Chip) -> NonceFields {
        let start = u32::from(chip.address()) << 17;
        if Self::rolls(chip) {
            NonceFields {
                bits: 25,
                small_core_bits: 0,
                start,
            }
        } else {
            NonceFields {
                bits: 25,
                small_core_bits: 3,
                start: start >> 3,
            }
        }
    }
}

impl Model for Bm1362 {
    fn name(&self) -> &'static str {
        "BM1362"
    }

    fn chip_id(&self) -> u16 {
        0x1362
    }

    fn core_count(&self) -> usize {
        65
    }

    fn core_small_core_count(&self) -> usize {
        8
    }

    fn short_cores(&self) -> &'static [(usize, usize)] {
        &[(4, 5), (64, 5)]
    }

    fn reset_registers(&self) -> &'static [(u8, u32)] {
        &RESET_REGISTERS
    }

    fn reset_core_registers(&self) -> &'static [(u8, u16)] {
        &RESET_CORE_REGISTERS
    }

    // the chip has one hash counter
    fn hash_domain_count(&self) -> usize {
        1
    }

    fn read(&self, chip: &Chip, addr: u8) -> u32 {
        let stored = chip.register(addr);
        match addr {
            CHIP_ADDRESS => {
                u32::from(self.chip_id()) << 16 | IDENT << 8 | u32::from(chip.address())
            }
            SECONDS => chip.seconds(),
            HASH_COUNTING_NUMBER if stored & HCN_RD_CTRL != 0 => HCN_RD_CTRL,
            // until it is written, the cycles of PLL0
            CLOCK_MONITOR if stored == 0 => {
                let cycles = pll::output_hz(chip.register(PLL0)) * u64::from(MONITOR_PERIODS)
                    / pll::CRYSTAL_HZ;
                CLOCK_COUNTED | cycles.min(0xFFFF) as u32
            }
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
            PLL0 | PLL1 => pll::stored(value),
            0x0C => value & 0x8000_FFFF,
            MISC_CONTROL => value & 0xB010_FFFF,
            0x20 => value & 0x8000_0003,
            0x24 => value & 0x0030_0000,
            0x30 => value & 0xFF,
            CORE_REGISTER_CONTROL => {
                let command = CoreCommand::decode(value);
                let released = Self::cores_released(chip);
                // a core in its soft reset leaves the last value read where it is
                if command.write || released {
                    command.run(self, chip, CORE_REGISTER_VALUE, released);
                }
                if !command.write && released {
                    value | CORE_READ_DONE
                } else {
                    value
                }
            }
            0x48 | 0x4C | 0x50 | TOTAL_COUNTER | HELD_COUNTER | RETURNED_COUNTER => 0,
            0x54 => value & 0x0F,
            0x5C => value & 0xFFFF,
            CLOCK_MONITOR => value & MON_CLK_SEL | CLOCK_COUNTED | MONITOR_PERIODS,
            PAD_CHECK => {
                value & PAD_CHECK_WRITABLE | chip.register(PAD_CHECK) & !PAD_CHECK_WRITABLE
            }
            0xA0 => value & 0x07,
            VERSION_ROLLING => value & 0xF000_FFFF,
            // its bits clear themselves
            SOFT_RESET => 0,
            // registers that take no write
            0x1C | 0x34 | CORE_REGISTER_VALUE | 0x44 | 0x78..=0x98 | 0xAC..=0xB8 | 0xC4..=0xFF => {
                return
            }
            _ => value,
        };
        chip.set_register(addr, stored);
    }

    fn core_read(&self, chip: &Chip, core: usize, id: u8) -> u16 {
        let stored = chip.core_register(core, id);
        match id {
            // a command, which reads 0
            core_reg::HASH_CLOCK_CTRL => 0,
            core_reg::HASH_CLOCK_COUNTER
                if chip.core_register(core, core_reg::HASH_CLOCK_CTRL) & 1 != 0 =>
            {
                // the cycles of the hash clock, in each byte
                let cycles = pll::output_hz(chip.register(PLL0)) * core_count_periods(chip)
                    / pll::CRYSTAL_HZ;
                let cycles = cycles.min(0xFF) as u16;
                cycles << 8 | cycles
            }
            core_reg::JOB_VALID_CNT => chip.jobs().min(0xFF) as u16,
            core_reg::GOLD_TICKET_CNT => chip.gold_tickets(core),
            core_reg::PROCESS_MONITOR_CTRL => stored & !PROCESS_MONITOR_START,
            core_reg::PROCESS_MONITOR => {
                let control = chip.core_register(core, core_reg::PROCESS_MONITOR_CTRL);
                if control & PROCESS_MONITOR_START != 0 {
                    PROCESS_MONITORS[usize::from(control & 3)] * core_count_periods(chip) as u16 / 4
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
            core_reg::CLOCK_DELAY => value & 0xF9,
            // the value and its complement
            core_reg::CORE_ENABLE => value << 8 | (!value & 0xFF),
            core_reg::HASH_CLOCK_CTRL => value & 0x01,
            core_reg::TIMING_BORROW => 0x40 | value & 0x01,
            core_reg::PG_MONT | 14 => value,
            7 => value & 0x11,
            core_reg::AUTO_CLK_EN => value & 0x61,
            core_reg::PROCESS_MONITOR_CTRL => value & 0x07,
            17 => value & 0xF7,
            18 | 19 => value & 0x3F,
            core_reg::OCV_PULSE_WIDTH => 0x0800 | value,
            core_reg::OCV_SEL => 0x80 | value & 0x5F,
            // registers that take no write
            _ => return,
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
        (clock / ((u64::from((uart >> 8) & 0x1FF) + 1) * 8)) as u32
    }

    fn job_format(&self, chip: &Chip) -> JobFormat {
        if Self::rolls(chip) {
            JobFormat::Header
        } else {
            JobFormat::Midstate
        }
    }

    fn core_frequency_hz(&self, chip: &Chip, _core: usize) -> u64 {
        pll::output_hz(chip.register(PLL0))
    }

    fn core_returns(&self, chip: &Chip, _core: usize) -> bool {
        Self::cores_released(chip)
    }

    fn count_hashes(&self, chip: &mut Chip, _domain: usize, count: u32) {
        for addr in [TOTAL_COUNTER, HELD_COUNTER] {
            chip.set_register(addr, chip.register(addr).wrapping_add(count));
        }
    }

    fn count_nonce(&self, chip: &mut Chip) {
        let returned = chip.register(RETURNED_COUNTER).wrapping_add(1);
        chip.set_register(RETURNED_COUNTER, returned);
        let held = chip.register(HELD_COUNTER).saturating_sub(1);
        chip.set_register(HELD_COUNTER, held);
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
        match chip.register(HASH_COUNTING_NUMBER) & !HCN_RD_CTRL {
            0 => None,
            number => Some(2 * (u64::from(number) + SWEEP_OVERHEAD) * 40),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BM1362;
    use bm13xx_model::Chain;

    fn chain(count: usize) -> Chain<Bm1362> {
        let mut chain = Chain::new(Bm1362, count);
        chain.set_nrst(true);
        chain
    }

    #[test]
    fn small_cores_add_up() {
        assert_eq!(Bm1362.small_core_count(), 514);
        let sum: usize = (0..65).map(|core| Bm1362.small_cores_of(core)).sum();
        assert_eq!(sum, 514);
    }

    #[test]
    fn registers_read_their_reset_values() {
        let mut chain = chain(1);
        assert_eq!(chain.read_register(0, 0x00), Some(0x1362_0300));
        assert_eq!(chain.read_register(0, 0x08), Some(0xC054_0165));
        assert_eq!(chain.baudrate(), 115_740);
        assert_eq!(chain.chip_hashrate(0), 50_000_000 * 514);
        chain.write_register(0, 0x00, 0x08);
        assert_eq!(chain.read_register(0, 0x00), Some(0x1362_0308));
    }

    #[test]
    fn the_driver_starts_from_the_reset_values() {
        let chain = chain(1);
        let driver = BM1362::default();
        for (&addr, &value) in &driver.registers {
            assert_eq!(chain.read_register(0, addr), Some(value), "{addr:#04X}");
        }
        for (&id, &value) in &driver.core_registers {
            let read = chain.read_core_register(0, 64, id).unwrap();
            assert_eq!(read as u8, value, "core register {id}");
        }
    }

    #[test]
    fn registers_keep_the_bits_they_have() {
        let mut chain = chain(1);
        for (addr, ones, zeros) in [
            (0x0C, 0x8000_FFFF, 0),
            (0x10, 0x8000_0000, 0),
            (0x14, 0xFFFF_FFFF, 0),
            (0x18, 0xB010_FFFF, 0),
            (0x1C, 0, 0),
            (0x20, 0x8000_0003, 0),
            (0x30, 0x0000_00FF, 0),
            (0x54, 0x0000_000F, 0),
            (0x5C, 0x0000_FFFF, 0),
            (0x6C, 0x0101_0100, 0x0001_0100),
            (0x9C, 0xF703_00F3, 0x0003_00F3),
            (0xA0, 0x0000_0007, 0),
            (0xA4, 0xF000_FFFF, 0),
            (0xD8, 0x3030_3030, 0x3030_3030),
        ] {
            chain.write_register(0, addr, 0xFFFF_FFFF);
            assert_eq!(chain.read_register(0, addr), Some(ones), "{addr:#04X}");
            chain.write_register(0, addr, 0);
            assert_eq!(chain.read_register(0, addr), Some(zeros), "{addr:#04X}");
        }
        chain.write_register(0, 0x10, 0x7FFF_FFFF);
        assert_eq!(chain.read_register(0, 0x10), Some(0x7FFF_FFFF));
        chain.write_register(0, 0xA8, 0x0000_0002);
        assert_eq!(chain.read_register(0, 0xA8), Some(0));
    }

    #[test]
    fn core_registers_keep_the_bits_they_have() {
        let mut chain = chain(1);
        for (id, ones, zeros) in [
            (0u32, 0x00F9, 0x0000),
            (1, 0, 0),
            (2, 0xFF00, 0x00FF),
            (3, 0, 0),
            (5, 0x0041, 0x0040),
            (6, 0x00FF, 0x0000),
            (8, 0x0061, 0x0000),
            (15, 0x0003, 0x0000),
            (17, 0x00F7, 0x0000),
            (18, 0x003F, 0x0000),
            (23, 0x00DF, 0x0080),
        ] {
            chain.write_register(0, 0x3C, 0x8000_80FF | id << 8);
            assert_eq!(chain.read_core_register(0, 7, id as u8), Some(ones), "{id}");
            chain.write_register(0, 0x3C, 0x8000_8000 | id << 8);
            assert_eq!(
                chain.read_core_register(0, 7, id as u8),
                Some(zeros),
                "{id}"
            );
        }
    }

    #[test]
    fn the_cores_answer_once_released() {
        let mut chain = chain(1);
        let mut frames = [0; 1024];
        chain.write_register(0, 0x3C, 0x8000_0000);
        chain.advance(100_000_000);
        assert_eq!(chain.read(&mut frames), 0);
        assert_eq!(chain.read_register(0, 0x40), Some(0));
        // the bits other chips need for it are not kept, and not needed
        chain.write_register(0, 0x18, 0xBF0F_C100);
        assert_eq!(chain.read_register(0, 0x18), Some(0xB000_C100));
        chain.write_register(0, 0x3C, 0x8000_0000);
        chain.advance(100_000_000);
        assert_eq!(chain.read(&mut frames), 65 * 9);
        assert_eq!(chain.read_register(0, 0x40), Some(64 << 16 | 0x0070));
        chain.write_register(0, 0x3C, 0x0000_0200);
        assert_eq!(chain.read_register(0, 0x3C), Some(0x0000_4200));
        chain.write_register(0, 0x3C, 0x8000_82AA);
        assert_eq!(chain.read_register(0, 0x3C), Some(0x8000_82AA));
    }

    #[test]
    fn the_hash_clock_counters_follow_pll0() {
        let mut chain = chain(1);
        assert_eq!(chain.read_register(0, 0x6C), Some(0x0001_0200));
        chain.write_register(0, 0x3C, 0x8000_8301);
        assert_eq!(chain.read_core_register(0, 0, 4), Some(0x0808));
        // 25 MHz x 0xA8 / 2 / (7 x 3) = 100 MHz
        chain.write_register(0, 0x08, 0x40A8_0262);
        assert_eq!(chain.core_frequency_hz(0, 0), 100_000_000);
        assert_eq!(chain.read_core_register(0, 0, 4), Some(0x1010));
        assert_eq!(chain.read_register(0, 0x6C), Some(0x0001_0400));
    }

    #[test]
    fn the_cores_count_over_the_time_of_the_uart_setting() {
        let mut chain = chain(1);
        // 100 MHz
        chain.write_register(0, 0x08, 0x40A8_0262);
        chain.write_register(0, 0x3C, 0x8000_8301);
        chain.write_register(0, 0x3C, 0x8000_8F04);
        for (fast_uart, clock, monitor) in [
            (0x0130_1A00, 0x1010, 119),
            (0x0930_1A00, 0x1010, 119),
            (0x1130_1A00, 0x2020, 238),
            (0x1930_1A00, 0x4040, 476),
        ] {
            chain.write_register(0, 0x28, fast_uart);
            assert_eq!(chain.read_core_register(0, 0, 4), Some(clock));
            assert_eq!(chain.read_core_register(0, 0, 16), Some(monitor));
        }
    }

    #[test]
    fn pll_and_uart_set_the_clocks() {
        let mut chain = chain(1);
        // 25 MHz x 0xA8 / 2 / (4 x 1) = 525 MHz
        chain.write_register(0, 0x08, 0x40A8_0230);
        assert_eq!(chain.read_register(0, 0x08), Some(0xC0A8_0230));
        assert_eq!(chain.core_frequency_hz(0, 0), 525_000_000);
        // the divider of the serial port has 9 bits
        chain.write_register(0, 0x28, 0x0131_0000);
        assert_eq!(chain.baudrate(), 25_000_000 / (257 * 8));
        // PLL1 at 2.4 GHz, divided by 6
        chain.write_register(0, 0x60, 0x5060_0111);
        chain.write_register(0, 0x28, 0x0450_0300);
        assert_eq!(chain.baudrate(), 12_500_000);
    }

    #[test]
    fn nonces_start_at_the_chip_address() {
        let mut chain = chain(1);
        chain.write_register(0, 0x00, 0x04);
        let chip = chain.chip(0).unwrap();
        assert_eq!(Bm1362.job_format(chip), JobFormat::Midstate);
        // without version rolling the small core is in the nonce
        assert_eq!(
            Bm1362.nonce(chip, 64, 2, 1),
            64 << 25 | 2 << 22 | 4 << 14 | 1
        );
        chain.write_register(0, 0xA4, 0x8000_FFFF);
        let chip = chain.chip(0).unwrap();
        assert_eq!(Bm1362.job_format(chip), JobFormat::Header);
        assert_eq!(Bm1362.version_mask(chip), 0xFFFF);
        assert_eq!(Bm1362.nonce(chip, 64, 2, 1), 64 << 25 | 4 << 17 | 1);
        assert_eq!(
            Bm1362.locate(chip, 64 << 25 | 4 << 17 | 1, 2),
            Some((64, 1))
        );
    }
}
