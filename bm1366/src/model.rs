//! Model of the BM1366, for emulators and driver tests.
//!
//! [`Bm1366`] is what a `bm13xx_model::Chain` needs to know of the chip:
//!
//! ```
//! use bm1366::model::Bm1366;
//! use bm13xx_model::Chain;
//! use bm13xx_protocol::command::{Command, Destination};
//!
//! let mut chain = Chain::new(Bm1366, 2);
//! chain.set_nrst(true);
//! chain.receive(&Command::read_reg(0x00, Destination::All));
//! chain.advance(10_000_000);
//! let mut responses = [0; 18];
//! assert_eq!(chain.read(&mut responses), 18);
//! assert_eq!(responses[..6], [0xAA, 0x55, 0x13, 0x66, 0x00, 0x00]);
//! ```
//!
//! # What the model assumes
//!
//! - Bits 28:27 of the fast UART configuration alone set how long the cores count their hash clock
//!   and their process monitors: 4, 4, 8 and 16 periods of the crystal.
//! - The process monitors of every core read the same values.
//! - A sweep lasts 67 pairs of crystal periods more than the hash counting number.
//! - Clocked from PLL1, the serial port divides the VCO of PLL1 by bits 25:20 of the fast UART
//!   configuration plus one, as on the BM1368 and BM1370.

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
const DOMAIN_COUNTERS: [u8; 4] = [0x88, 0x89, 0x8A, 0x8B];
const TOTAL_COUNTER: u8 = 0x8C;
const VALID_COUNTER: u8 = 0x90;
const RETURNED_COUNTER: u8 = 0x94;
const VERSION_ROLLING: u8 = 0xA4;
const SOFT_RESET: u8 = 0xA8;

/// The cores stay on whatever their core enable register holds.
const PCE_EN: u32 = 1 << 8;
/// The cores answer the reads of their registers with a frame each.
const CORE_READ_RETURNS: u32 = 0x0F0F_0000;
const UART_ON_PLL1: u32 = 1 << 26;
const VERSION_ROLLING_EN: u32 = 1 << 31;
/// What a sweep lasts beyond the hash counting number, in pairs of crystal periods of 40 ns.
const SWEEP_OVERHEAD: u64 = 67;

mod core_reg {
    pub const CLOCK_DELAY: u8 = 0;
    pub const CORE_ENABLE: u8 = 2;
    pub const HASH_CLOCK_CTRL: u8 = 3;
    pub const HASH_CLOCK_COUNTER: u8 = 4;
    pub const AUTO_CLK_EN: u8 = 8;
    pub const JOB_VALID_CNT: u8 = 9;
    pub const GOLD_TICKET_CNT: u8 = 10;
    pub const PROCESS_MONITOR_CTRL: u8 = 15;
    pub const PROCESS_MONITOR: u8 = 16;
}

/// The core enable value that keeps a core on.
const CORE_ON: u16 = 0xAA;
/// What the four process monitors of a core count in 8 periods of the crystal.
const PROCESS_MONITORS: [u16; 4] = [0x0180, 0x01A0, 0x01A8, 0x0090];

/// The periods of the crystal the cores count their hash clock and their process monitors over,
/// set by bits 28:27 of `FAST_UART`.
fn core_count_periods(chip: &Chip) -> u64 {
    match chip.register(FAST_UART) >> 27 & 0b11 {
        0 | 1 => 4,
        2 => 8,
        _ => 16,
    }
}

const RESET_REGISTERS: [(u8, u32); 20] = [
    (0x08, 0xC054_0165),
    (0x18, 0x0000_C100),
    (0x20, 0x0000_0003),
    (0x24, 0x0010_0000),
    (0x28, 0x0130_1A00),
    (0x2C, 0x000F_0000),
    (0x30, 0x0000_0070),
    (0x58, 0x0001_2111),
    (0x5C, 0x0000_FFFF),
    (0x60, 0x2050_0174),
    (0x9C, 0x00FF_0077),
    (0xA4, 0x0000_FFFF),
    (0xA8, 0x0007_0000),
    (0xBC, 0x0000_3313),
    (0xC0, 0x0000_2000),
    (0xD0, 0x0000_0070),
    (0xD4, 0x0037_6400),
    (0xD8, 0x3030_3030),
    (0xDC, 0x0000_FFFF),
    (0xEC, 0x0000_0008),
];

const RESET_CORE_REGISTERS: [(u8, u16); 7] = [
    (0, 0x0098),
    (5, 0x0040),
    (6, 0x0008),
    (7, 0x0011),
    (17, 0x0004),
    (22, 0x0800),
    (23, 0x0080),
];

/// The BM1366.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bm1366;

impl Bm1366 {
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

impl Model for Bm1366 {
    fn name(&self) -> &'static str {
        "BM1366"
    }

    fn chip_id(&self) -> u16 {
        0x1366
    }

    fn core_count(&self) -> usize {
        112
    }

    fn core_small_core_count(&self) -> usize {
        8
    }

    fn short_cores(&self) -> &'static [(usize, usize)] {
        &[(111, 6)]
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
                // the cycles of PLL0 in 256 periods of the crystal
                let cycles = pll::output_hz(chip.register(PLL0)) * 256 / pll::CRYSTAL_HZ;
                stored | 1 << 16 | cycles.min(0xFFFF) as u32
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
            CORE_REGISTER_CONTROL => {
                let returns = chip.register(MISC_CONTROL) & CORE_READ_RETURNS == CORE_READ_RETURNS;
                CoreCommand::decode(value).run(self, chip, CORE_REGISTER_VALUE, returns);
                value
            }
            CORE_REGISTER_VALUE => return,
            // any write clears a counter
            0x4C | 0x50 | 0x88..=0x8C | VALID_COUNTER | RETURNED_COUNTER | CLOCK_MONITOR => 0,
            VERSION_ROLLING => value & 0xD000_FFFF,
            // its pulses clear themselves
            SOFT_RESET => value & !0xF000_01F0,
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
                // the cycles of the hash clock, in each byte
                let cycles = pll::output_hz(chip.register(PLL0)) * core_count_periods(chip)
                    / pll::CRYSTAL_HZ;
                let cycles = cycles.min(0xFF) as u16;
                cycles << 8 | cycles
            }
            core_reg::JOB_VALID_CNT => chip.jobs().min(0xFF) as u16,
            core_reg::GOLD_TICKET_CNT => chip.gold_tickets(core),
            core_reg::PROCESS_MONITOR => {
                let control = chip.core_register(core, core_reg::PROCESS_MONITOR_CTRL);
                if control & 0x04 != 0 {
                    PROCESS_MONITORS[usize::from(control & 3)] * core_count_periods(chip) as u16 / 8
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
            core_reg::AUTO_CLK_EN => value & 0x61,
            core_reg::HASH_CLOCK_COUNTER
            | core_reg::JOB_VALID_CNT
            | core_reg::GOLD_TICKET_CNT
            | core_reg::PROCESS_MONITOR
            // registers this chip has not
            | 11..=13 => return,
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
            pll::output_hz(chip.register(PLL0))
        } else {
            0
        }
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

    fn chain(count: usize) -> Chain<Bm1366> {
        let mut chain = Chain::new(Bm1366, count);
        chain.set_nrst(true);
        chain
    }

    #[test]
    fn small_cores_add_up() {
        assert_eq!(Bm1366.small_core_count(), 894);
        let sum: usize = (0..112).map(|core| Bm1366.small_cores_of(core)).sum();
        assert_eq!(sum, 894);
    }

    #[test]
    fn registers_read_their_reset_values() {
        let mut chain = chain(1);
        assert_eq!(chain.read_register(0, 0x00), Some(0x1366_0000));
        assert_eq!(chain.read_register(0, 0x08), Some(0xC054_0165));
        assert_eq!(chain.read_core_register(0, 0, 0), Some(0x0098));
        assert_eq!(chain.baudrate(), 115_740);
        assert_eq!(chain.chip_hashrate(0), 50_000_000 * 894);
        assert_eq!(chain.read_register(0, 0x6C), Some(0x0001_0200));
        // the version rolling register keeps its enable, bits 30 and 28 and the mask
        chain.write_register(0, 0xA4, 0xFFFF_FFFF);
        assert_eq!(chain.read_register(0, 0xA4), Some(0xD000_FFFF));
    }

    #[test]
    fn the_seconds_count_from_the_reset_or_a_write_of_zero() {
        let mut chain = chain(1);
        chain.advance(2_500_000_000);
        assert_eq!(chain.read_register(0, 0x04), Some(2));
        chain.write_register(0, 0x04, 5);
        assert_eq!(chain.read_register(0, 0x04), Some(2));
        chain.write_register(0, 0x04, 0);
        chain.advance(1_000_000_000);
        assert_eq!(chain.read_register(0, 0x04), Some(1));
    }

    #[test]
    fn the_hash_clock_counter_follows_pll0_once_written() {
        let mut chain = chain(1);
        chain.write_register(0, 0x3C, 0x8000_8301);
        assert_eq!(chain.read_core_register(0, 0, 4), Some(0x0808));
        // 25 MHz x 0x70 / 2 / (4 x 1) = 350 MHz
        chain.write_register(0, 0x08, 0x4070_0230);
        assert_eq!(chain.core_frequency_hz(0, 0), 350_000_000);
        assert_eq!(chain.read_core_register(0, 0, 4), Some(0x3838));
        chain.write_register(0, 0x3C, 0x8000_8F04);
        assert_eq!(chain.read_core_register(0, 0, 16), Some(0x00C0));
        // over twice the time once the driver has set a baud rate
        chain.write_register(0, 0x28, 0x1130_0200);
        assert_eq!(chain.read_core_register(0, 0, 4), Some(0x7070));
        assert_eq!(chain.read_core_register(0, 0, 16), Some(0x0180));
        // a core's clock delay loses bits 1 and 2, and it has no register 11
        chain.write_register(0, 0x3C, 0x0000_80FF);
        chain.write_register(0, 0x3C, 0x0000_8B02);
        assert_eq!(chain.read_core_register(0, 0, 0), Some(0x00F9));
        assert_eq!(chain.read_core_register(0, 0, 11), Some(0));
    }

    #[test]
    fn nonces_start_at_the_chip_address() {
        let mut chain = chain(1);
        chain.write_register(0, 0x00, 0x02);
        let chip = chain.chip(0).unwrap();
        // without version rolling the small core is in the nonce
        assert_eq!(Bm1366.nonce(chip, 1, 5, 0), 1 << 25 | 5 << 22 | 2 << 14);
        chain.write_register(0, 0xA4, 0x9000_FFFF);
        let chip = chain.chip(0).unwrap();
        assert_eq!(Bm1366.nonce(chip, 1, 5, 0), 1 << 25 | 2 << 17);
        assert_eq!(Bm1366.locate(chip, 1 << 25 | 2 << 17 | 9, 5), Some((1, 9)));
    }
}
