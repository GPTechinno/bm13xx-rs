//! Model of the BM1397, for emulators and driver tests.
//!
//! [`Bm1397`] is what a `bm13xx_model::Chain` needs to know of the chip:
//!
//! ```
//! use bm1397::model::Bm1397;
//! use bm13xx_model::Chain;
//! use bm13xx_protocol::command::{Command, Destination};
//!
//! let mut chain = Chain::new(Bm1397, 2);
//! chain.set_nrst(true);
//! chain.receive(&Command::read_reg(0x00, Destination::All));
//! chain.advance(10_000_000);
//! let mut responses = [0; 18];
//! assert_eq!(chain.read(&mut responses), 18);
//! assert_eq!(responses[..6], [0xAA, 0x55, 0x13, 0x97, 0x18, 0x00]);
//! ```
//!
//! # What the model assumes
//!
//! - The registers but the chip address, the PLLs, the hash rate and those of the serial port
//!   keep what is written to them and do nothing.
//! - A nonce, as the block header holds it, has its core in bits 31:24.
//! - A sweep lasts what the hash counting number says, and the whole of a core's nonces when
//!   it is 0.

use bm13xx_model::{pll, Chip, Model};

const CHIP_ADDRESS: u8 = 0x00;
const HASH_RATE: u8 = 0x04;
const PLL0: u8 = 0x08;
const HASH_COUNTING_NUMBER: u8 = 0x10;
const MISC_CONTROL: u8 = 0x18;
const FAST_UART: u8 = 0x28;
const PLL1: u8 = 0x60;
const PLL2: u8 = 0x64;
const PLL3: u8 = 0x68;
const PLL0_DIVIDER: u8 = 0x70;

/// Bits 15:8 of the chip identification register.
const IDENT: u32 = 0x18;
/// The serial port is clocked by PLL3.
const UART_ON_PLL3: u32 = 1 << 16;
/// The bits a small core counts through.
const COUNT_BITS: u32 = 16;

const RESET_REGISTERS: [(u8, u32); 16] = [
    (0x04, 0x8000_0000),
    (0x08, 0xC060_0161),
    (0x18, 0x0000_3A01),
    (0x1C, 0x0100_0000),
    (0x20, 0x0000_FFFF),
    (0x28, 0x0600_000F),
    (0x3C, 0x0000_4000),
    (0x44, 0x0000_0100),
    (0x58, 0x0211_2111),
    (0x60, 0x0064_0111),
    (0x64, 0x0068_0111),
    (0x68, 0x0070_0111),
    (0x70, 0x0304_0607),
    (0x74, 0x0304_0506),
    (0x78, 0x0304_0506),
    (0x7C, 0x0304_0506),
];

/// The BM1397.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bm1397;

impl Bm1397 {
    /// The hash clock: PLL0, whose post dividers divide by their value, through the divider of
    /// its first output.
    fn hash_hz(chip: &Chip) -> u64 {
        let pll0 = chip.register(PLL0);
        if !pll::enabled(pll0) {
            return 0;
        }
        let (post1, post2) = pll::post_divs(pll0);
        let output = u64::from(chip.register(PLL0_DIVIDER) & 0xF) + 1;
        pll::vco_hz(pll0) / (post1.max(1) * post2.max(1) * output)
    }

    /// The frequency of PLL3, whose post dividers divide by their value plus one.
    fn pll3_hz(chip: &Chip) -> u64 {
        let pll3 = chip.register(PLL3);
        if !pll::enabled(pll3) {
            return 0;
        }
        let (post1, post2) = pll::post_divs(pll3);
        pll::vco_hz(pll3) / ((post1 + 1) * (post2 + 1))
    }
}

impl Model for Bm1397 {
    fn name(&self) -> &'static str {
        "BM1397"
    }

    fn chip_id(&self) -> u16 {
        0x1397
    }

    fn core_count(&self) -> usize {
        168
    }

    fn core_small_core_count(&self) -> usize {
        4
    }

    fn reset_registers(&self) -> &'static [(u8, u32)] {
        &RESET_REGISTERS
    }

    fn read(&self, chip: &Chip, addr: u8) -> u32 {
        match addr {
            CHIP_ADDRESS => {
                u32::from(self.chip_id()) << 16 | IDENT << 8 | u32::from(chip.address())
            }
            // the hash rate of the chip while it works, in units of 2^20 hashes per second
            HASH_RATE if chip.working() => {
                let rate = u128::from(Self::hash_hz(chip)) * self.small_core_count() as u128;
                (rate >> 20) as u32 & 0x7FFF_FFFF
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
            PLL0 | PLL1 | PLL2 | PLL3 => pll::stored(value),
            _ => value,
        };
        chip.set_register(addr, stored);
    }

    fn baudrate(&self, chip: &Chip) -> u32 {
        let misc = chip.register(MISC_CONTROL);
        // the divider's bits 4:0 in bits 12:8 and its bits 8:5 in bits 27:24
        let divider = u64::from(((misc >> 8) & 0x1F) | ((misc >> 24) & 0xF) << 5) + 1;
        let baudrate = if misc & UART_ON_PLL3 != 0 {
            let pll3_divider = u64::from((chip.register(FAST_UART) >> 24) & 0xF) + 1;
            Self::pll3_hz(chip) / (pll3_divider * divider * 2)
        } else {
            pll::CRYSTAL_HZ / (divider * 8)
        };
        baudrate as u32
    }

    fn core_frequency_hz(&self, chip: &Chip, _core: usize) -> u64 {
        Self::hash_hz(chip)
    }

    fn nonce_count_bits(&self, _chip: &Chip) -> u32 {
        COUNT_BITS
    }

    fn nonce(&self, chip: &Chip, core: usize, _small_core: usize, count: u32) -> u32 {
        // as the block header holds it: the chip address between the count's two highest
        // bits and its fourteen lowest
        let header = (core as u32) << 24
            | ((count >> 14) & 3) << 22
            | u32::from(chip.address()) << 14
            | (count & 0x3FFF);
        header.swap_bytes()
    }

    fn locate(&self, chip: &Chip, nonce: u32, _small_core: usize) -> Option<(usize, u32)> {
        let header = nonce.swap_bytes();
        if (header >> 14) & 0xFF != u32::from(chip.address()) {
            return None;
        }
        let count = ((header >> 22) & 3) << 14 | (header & 0x3FFF);
        Some(((header >> 24) as usize, count))
    }

    fn sweep_ns(&self, chip: &Chip) -> Option<u64> {
        match chip.register(HASH_COUNTING_NUMBER) {
            0 => None,
            number => Some(2 * u64::from(number) * 40),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BM1397;
    use bm13xx_asic::Asic;
    use bm13xx_model::Chain;

    fn chain(count: usize) -> Chain<Bm1397> {
        let mut chain = Chain::new(Bm1397, count);
        chain.set_nrst(true);
        chain
    }

    #[test]
    fn registers_read_their_reset_values() {
        let mut chain = chain(1);
        assert_eq!(Bm1397.small_core_count(), 672);
        assert_eq!(chain.read_register(0, 0x00), Some(0x1397_1800));
        assert_eq!(chain.read_register(0, 0x04), Some(0x8000_0000));
        assert_eq!(chain.baudrate(), 115_740);
        // 25 MHz x 0x60 / 6, through an output divider of 8
        assert_eq!(chain.core_frequency_hz(0, 0), 50_000_000);
        assert_eq!(chain.chip_hashrate(0), 50_000_000 * 672);
    }

    #[test]
    fn pll_and_uart_set_the_clocks() {
        let mut chain = chain(1);
        // 25 MHz x 0x70 / 2 / (4 x 1) = 350 MHz, the output divider at 1
        chain.write_register(0, 0x70, 0x0F0F_0F00);
        chain.write_register(0, 0x08, 0x4070_0241);
        assert_eq!(chain.read_register(0, 0x08), Some(0xC070_0241));
        assert_eq!(chain.core_frequency_hz(0, 0), 350_000_000);
        // 1.5625 Mbaud from the crystal
        chain.write_register(0, 0x18, 0x0000_2101);
        assert_eq!(chain.baudrate(), 1_562_500);
        // PLL3 at 2.8 GHz, divided by 7, then by 9 and 2 for the serial port
        chain.write_register(0, 0x68, 0xC070_0111);
        chain.write_register(0, 0x28, 0x0600_000F);
        chain.write_register(0, 0x18, 0x0001_2801);
        assert_eq!(chain.baudrate(), 2_800_000_000 / 4 / 7 / 9 / 2);
    }

    #[test]
    fn nonces_hold_the_chip_address() {
        let mut chain = chain(2);
        chain.write_register(1, 0x00, 0x80);
        let chip = chain.chip(1).unwrap();
        let nonce = Bm1397.nonce(chip, 5, 0, 0xC001);
        assert_eq!(nonce.swap_bytes(), 5 << 24 | 3 << 22 | 0x80 << 14 | 1);
        assert_eq!(Bm1397.locate(chip, nonce, 0), Some((5, 0xC001)));
        // the other chip has not that nonce
        assert_eq!(Bm1397.locate(chain.chip(0).unwrap(), nonce, 0), None);
        // the driver finds the chip in it
        let driver = BM1397::default();
        assert_eq!(driver.nonce_chip_index(nonce, false, 2, 0x80), Some(1));
    }
}
