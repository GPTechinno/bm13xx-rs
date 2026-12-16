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
//! - The registers but the chip address, the PLLs, the serial port's and the version rolling's
//!   keep what is written to them and do nothing; the registers of the cores are not modelled.
//! - A sweep lasts 67 pairs of crystal periods more than the hash counting number.

use bm13xx_model::{pll, Chip, JobFormat, Model, NonceFields};

const CHIP_ADDRESS: u8 = 0x00;
const PLL0: u8 = 0x08;
const HASH_COUNTING_NUMBER: u8 = 0x10;
const FAST_UART: u8 = 0x28;
const PLL1: u8 = 0x60;
const VERSION_ROLLING: u8 = 0xA4;

/// Bits 15:8 of the chip identification register.
const IDENT: u32 = 0x03;
const UART_ON_PLL1: u32 = 1 << 26;
const VERSION_ROLLING_EN: u32 = 1 << 31;
/// What a sweep lasts beyond the hash counting number, in pairs of crystal periods of 40 ns.
const SWEEP_OVERHEAD: u64 = 67;

const RESET_REGISTERS: [(u8, u32); 6] = [
    (0x08, 0xC054_0165),
    (0x18, 0x0000_C100),
    (0x28, 0x0130_1A00),
    (0x58, 0x0001_2111),
    (0x60, 0x2050_0174),
    (0xA4, 0x0000_FFFF),
];

/// The BM1362.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bm1362;

impl Bm1362 {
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

    fn read(&self, chip: &Chip, addr: u8) -> u32 {
        match addr {
            CHIP_ADDRESS => {
                u32::from(self.chip_id()) << 16 | IDENT << 8 | u32::from(chip.address())
            }
            _ => chip.register(addr),
        }
    }

    fn write(&self, chip: &mut Chip, addr: u8, value: u32) {
        let stored = match addr {
            CHIP_ADDRESS => {
                chip.set_address(value as u8);
                return;
            }
            PLL0 | PLL1 => pll::stored(value),
            _ => value,
        };
        chip.set_register(addr, stored);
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
