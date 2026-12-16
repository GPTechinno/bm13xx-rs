//! What a chip is to the chain: the [`Model`] trait, and what several chips share to implement
//! it.

use alloc::boxed::Box;

use bm13xx_protocol::command::JobFormat;

use crate::Chip;

/// A chip of the family: what its registers do, how fast it talks and hashes, and where its
/// nonces come from.
///
/// A model holds no state: the state of each chip of a [`Chain`](crate::Chain) is a [`Chip`],
/// which the chain hands to these methods.
pub trait Model {
    /// The name of the chip.
    fn name(&self) -> &'static str;

    /// What the chip identification register reads in bits 31:16.
    fn chip_id(&self) -> u16;

    /// The cores of a chip.
    fn core_count(&self) -> usize;

    /// The small cores of a core, but for the short ones ([`Model::short_cores`]).
    fn core_small_core_count(&self) -> usize;

    /// The cores with fewer small cores, each with its count.
    fn short_cores(&self) -> &'static [(usize, usize)] {
        &[]
    }

    /// The small cores of `core`.
    fn small_cores_of(&self, core: usize) -> usize {
        self.short_cores()
            .iter()
            .find(|&&(short, _)| short == core)
            .map_or(self.core_small_core_count(), |&(_, count)| count)
    }

    /// The small cores of a chip: what it hashes in one cycle of its hash clock.
    fn small_core_count(&self) -> usize {
        let lacking: usize = self
            .short_cores()
            .iter()
            .map(|&(_, count)| self.core_small_core_count().saturating_sub(count))
            .sum();
        self.core_count() * self.core_small_core_count() - lacking
    }

    /// The hash domains of a chip, 8 at most, each with its hash counter.
    fn hash_domain_count(&self) -> usize {
        4
    }

    /// The hash domain of `core`: the domains share the cores evenly, in order.
    fn hash_domain_of(&self, core: usize) -> usize {
        core * self.hash_domain_count() / self.core_count().max(1)
    }

    /// The registers that do not read 0 after a reset, each with its value.
    fn reset_registers(&self) -> &'static [(u8, u32)];

    /// The core registers that do not read 0 after a reset, the same on every core.
    fn reset_core_registers(&self) -> &'static [(u8, u16)] {
        &[]
    }

    /// What a read of register `addr` answers.
    fn read(&self, chip: &Chip, addr: u8) -> u32 {
        chip.register(addr)
    }

    /// A write of `value` to register `addr`.
    fn write(&self, chip: &mut Chip, addr: u8, value: u32) {
        chip.set_register(addr, value);
    }

    /// What the chip does of itself, called at each second since its reset was released.
    fn second(&self, _chip: &mut Chip) {}

    /// What a read of register `id` of `core` gives.
    fn core_read(&self, chip: &Chip, core: usize, id: u8) -> u16 {
        chip.core_register(core, id)
    }

    /// A write of `value` to register `id` of `core`.
    fn core_write(&self, chip: &mut Chip, core: usize, id: u8, value: u8) {
        chip.set_core_register(core, id, u16::from(value));
    }

    /// The rate of the chip's serial port, in bit/s: 0 while its clock is off.
    fn baudrate(&self, chip: &Chip) -> u32;

    /// The jobs the chip takes. A chip that takes block headers
    /// ([`JobFormat::Header`]) answers in 11 bytes, a chip that takes midstates in 9.
    fn job_format(&self, _chip: &Chip) -> JobFormat {
        JobFormat::Midstate
    }

    /// The hash clock of `core`, in Hz: 0 for a core that is off.
    fn core_frequency_hz(&self, chip: &Chip, core: usize) -> u64;

    /// `core` returns the nonces it finds, and the chip counts its hashes.
    fn core_returns(&self, _chip: &Chip, _core: usize) -> bool {
        true
    }

    /// Hash domain `domain` made `count` more hashes of difficulty 1 on cores that return
    /// theirs.
    fn count_hashes(&self, _chip: &mut Chip, _domain: usize, _count: u32) {}

    /// The chip returned a nonce.
    fn count_nonce(&self, _chip: &mut Chip) {}

    /// The ticket mask: a hash of difficulty 1 is returned when it has a zero bit wherever the
    /// mask has a one, in its 32 bits below those of difficulty 1, bit 0 of the first byte of
    /// the mask against the highest of them.
    fn ticket_mask(&self, chip: &Chip) -> u32 {
        chip.register(0x14)
    }

    /// The bits of a nonce a small core counts through.
    fn nonce_count_bits(&self, chip: &Chip) -> u32;

    /// The nonce small core `small_core` of `core` hashes at `count`, as the response carries
    /// it, its first byte the most significant.
    fn nonce(&self, chip: &Chip, core: usize, small_core: usize, count: u32) -> u32;

    /// The core whose small core `small_core` hashes `nonce`, and at which count: what
    /// [`Model::nonce`] gives `nonce` for. `None` when the chip never hashes it.
    fn locate(&self, chip: &Chip, nonce: u32, small_core: usize) -> Option<(usize, u32)>;

    /// The bits of the block version the chip rolls, as bits 28:13 of the version: none for a
    /// chip that rolls no version.
    fn version_mask(&self, _chip: &Chip) -> u16 {
        0
    }

    /// How long a small core counts nonces before it starts again from its first one, on the
    /// next version of the block header when the chip rolls it. `None` when it counts through
    /// all of them.
    fn sweep_ns(&self, _chip: &Chip) -> Option<u64> {
        None
    }
}

macro_rules! forward {
    ($($pointer:ty),+) => {$(
        impl<M: Model + ?Sized> Model for $pointer {
            fn name(&self) -> &'static str {
                (**self).name()
            }
            fn chip_id(&self) -> u16 {
                (**self).chip_id()
            }
            fn core_count(&self) -> usize {
                (**self).core_count()
            }
            fn core_small_core_count(&self) -> usize {
                (**self).core_small_core_count()
            }
            fn short_cores(&self) -> &'static [(usize, usize)] {
                (**self).short_cores()
            }
            fn small_cores_of(&self, core: usize) -> usize {
                (**self).small_cores_of(core)
            }
            fn small_core_count(&self) -> usize {
                (**self).small_core_count()
            }
            fn hash_domain_count(&self) -> usize {
                (**self).hash_domain_count()
            }
            fn hash_domain_of(&self, core: usize) -> usize {
                (**self).hash_domain_of(core)
            }
            fn reset_registers(&self) -> &'static [(u8, u32)] {
                (**self).reset_registers()
            }
            fn reset_core_registers(&self) -> &'static [(u8, u16)] {
                (**self).reset_core_registers()
            }
            fn read(&self, chip: &Chip, addr: u8) -> u32 {
                (**self).read(chip, addr)
            }
            fn write(&self, chip: &mut Chip, addr: u8, value: u32) {
                (**self).write(chip, addr, value)
            }
            fn second(&self, chip: &mut Chip) {
                (**self).second(chip)
            }
            fn core_read(&self, chip: &Chip, core: usize, id: u8) -> u16 {
                (**self).core_read(chip, core, id)
            }
            fn core_write(&self, chip: &mut Chip, core: usize, id: u8, value: u8) {
                (**self).core_write(chip, core, id, value)
            }
            fn baudrate(&self, chip: &Chip) -> u32 {
                (**self).baudrate(chip)
            }
            fn job_format(&self, chip: &Chip) -> JobFormat {
                (**self).job_format(chip)
            }
            fn core_frequency_hz(&self, chip: &Chip, core: usize) -> u64 {
                (**self).core_frequency_hz(chip, core)
            }
            fn core_returns(&self, chip: &Chip, core: usize) -> bool {
                (**self).core_returns(chip, core)
            }
            fn count_hashes(&self, chip: &mut Chip, domain: usize, count: u32) {
                (**self).count_hashes(chip, domain, count)
            }
            fn count_nonce(&self, chip: &mut Chip) {
                (**self).count_nonce(chip)
            }
            fn ticket_mask(&self, chip: &Chip) -> u32 {
                (**self).ticket_mask(chip)
            }
            fn nonce_count_bits(&self, chip: &Chip) -> u32 {
                (**self).nonce_count_bits(chip)
            }
            fn nonce(&self, chip: &Chip, core: usize, small_core: usize, count: u32) -> u32 {
                (**self).nonce(chip, core, small_core, count)
            }
            fn locate(&self, chip: &Chip, nonce: u32, small_core: usize) -> Option<(usize, u32)> {
                (**self).locate(chip, nonce, small_core)
            }
            fn version_mask(&self, chip: &Chip) -> u16 {
                (**self).version_mask(chip)
            }
            fn sweep_ns(&self, chip: &Chip) -> Option<u64> {
                (**self).sweep_ns(chip)
            }
        }
    )+};
}

forward!(&M, Box<M>);

/// A write of the register through which a chip's cores have their own registers read and
/// written: bit 31 for every core, the core in bits 24:16, bit 15 for a write, the core
/// register in bits 12:8 and the value written in bits 7:0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreCommand {
    /// Every core, or `core` alone.
    pub all: bool,
    pub core: usize,
    /// A write, or a read.
    pub write: bool,
    /// The core register.
    pub id: u8,
    /// What a write puts in it.
    pub value: u8,
}

impl CoreCommand {
    /// The command a value written holds.
    ///
    /// ```
    /// use bm13xx_model::CoreCommand;
    ///
    /// let command = CoreCommand::decode(0x8000_82AA);
    /// assert!(command.all && command.write);
    /// assert_eq!((command.id, command.value), (2, 0xAA));
    /// let command = CoreCommand::decode(0x0005_0400);
    /// assert!(!command.all && !command.write);
    /// assert_eq!((command.core, command.id), (5, 4));
    /// ```
    pub const fn decode(value: u32) -> Self {
        CoreCommand {
            all: value & (1 << 31) != 0,
            core: ((value >> 16) & 0x1ff) as usize,
            write: value & (1 << 15) != 0,
            id: ((value >> 8) & 0x1f) as u8,
            value: value as u8,
        }
    }

    /// Runs the command on the cores of `chip`: a write through [`Model::core_write`], a read
    /// through [`Model::core_read`]. Each core read leaves its number in bits 31:16 and what it
    /// read in bits 15:0 of register `answer`, and sends it as a register response when
    /// `returns`.
    pub fn run<M: Model + ?Sized>(&self, model: &M, chip: &mut Chip, answer: u8, returns: bool) {
        let cores = if self.all {
            0..model.core_count()
        } else if self.core < model.core_count() {
            self.core..self.core + 1
        } else {
            0..0
        };
        for core in cores {
            if self.write {
                model.core_write(chip, core, self.id, self.value);
            } else {
                let value = (core as u32) << 16 | u32::from(model.core_read(chip, core, self.id));
                chip.set_register(answer, value);
                if returns {
                    chip.answer(answer, value);
                }
            }
        }
    }
}

/// A nonce made of a core number above the bits its small cores count through, read with the
/// first byte of the response's nonce the most significant.
///
/// ```
/// use bm13xx_model::NonceFields;
///
/// // 25 bits below the core, the count starting at 0x20000
/// let fields = NonceFields { bits: 25, small_core_bits: 0, start: 0x2_0000 };
/// assert_eq!(fields.nonce(3, 0, 5), 0x0602_0005);
/// assert_eq!(fields.locate(0x0602_0005, 0), Some((3, 5)));
/// // the count wraps
/// assert_eq!(fields.nonce(3, 0, 0x1FF_0000), 0x0601_0000);
/// assert_eq!(fields.locate(0x0601_0000, 0), Some((3, 0x1FF_0000)));
/// // the small core in the 3 highest of the 25 bits
/// let fields = NonceFields { bits: 25, small_core_bits: 3, start: 0 };
/// assert_eq!(fields.nonce(1, 5, 7), 0x0340_0007);
/// assert_eq!(fields.locate(0x0340_0007, 5), Some((1, 7)));
/// assert_eq!(fields.locate(0x0340_0007, 4), None);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NonceFields {
    /// The bits below the core number.
    pub bits: u32,
    /// How many of them, the highest, hold the small core.
    pub small_core_bits: u32,
    /// The value the count starts from.
    pub start: u32,
}

impl NonceFields {
    /// The bits a small core counts through.
    pub const fn count_bits(&self) -> u32 {
        self.bits - self.small_core_bits
    }

    const fn count_mask(&self) -> u32 {
        (1 << self.count_bits()) - 1
    }

    const fn small_core_mask(&self) -> u32 {
        (1 << self.small_core_bits) - 1
    }

    /// The nonce `small_core` of `core` hashes at `count`.
    pub const fn nonce(&self, core: usize, small_core: usize, count: u32) -> u32 {
        (core as u32) << self.bits
            | (small_core as u32 & self.small_core_mask()) << self.count_bits()
            | (self.start.wrapping_add(count) & self.count_mask())
    }

    /// The core that hashes `nonce` on its small core `small_core`, and at which count.
    pub const fn locate(&self, nonce: u32, small_core: usize) -> Option<(usize, u32)> {
        if (nonce >> self.count_bits()) & self.small_core_mask()
            != small_core as u32 & self.small_core_mask()
        {
            return None;
        }
        Some((
            (nonce >> self.bits) as usize,
            nonce.wrapping_sub(self.start) & self.count_mask(),
        ))
    }
}
