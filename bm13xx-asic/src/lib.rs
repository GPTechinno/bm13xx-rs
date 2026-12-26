//! BM13xx ASIC representation.

#![no_std]
pub(crate) mod fmt;

pub mod core_register;
mod error;
pub mod hash_counting;
pub mod pll;
pub mod register;
pub mod sha;

pub use self::error::{Error, Result};

use bm13xx_protocol::command::Destination;

use fugit::HertzU64;

#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct CmdDelay {
    pub cmd: [u8; 11],
    pub delay_ms: u32,
}

#[derive(Debug, Default, Clone, PartialEq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum SequenceStep {
    #[default]
    None,
    Init(usize),
    Baudrate(usize),
    ResetCore(usize),
    HashFreq(usize),
    SplitNonce(usize),
    VersionRolling(usize),
    DieTemp(usize),
    ChipHashFreq(usize),
    SupplyVoltage(usize),
    I2cEnable(usize),
    HashCounting(usize),
}

/// One step of a sensor reading sequence.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum SensorStep {
    /// Send this command, then wait.
    Write(CmdDelay),
    /// Read this register of the chip the sequence is for, wait `delay_ms`, then collect the
    /// chip's answer.
    Read { reg_addr: u8, delay_ms: u32 },
}

pub trait Asic {
    fn reset(&mut self);
    fn chip_id(&self) -> u16;
    /// Whether a chip identification read with this chip ID is one of these chips.
    fn chip_id_matches(&self, chip_id: u16) -> bool {
        chip_id == self.chip_id()
    }
    /// Largest interval between two chip addresses.
    fn max_addr_interval(&self) -> usize {
        256
    }
    /// Whether the chain enumeration resets the cores of all chips (`reset_core_next()` to
    /// `Destination::All`) and sends a single chain inactive before addressing the chips. When it
    /// does not, it sends chain inactive three times and no core reset.
    fn core_reset_at_enumeration(&self) -> bool {
        true
    }
    fn core_count(&self) -> usize;
    fn core_small_core_count(&self) -> usize;
    fn small_core_count(&self) -> usize;
    /// The cores that have fewer small cores than `core_small_core_count()`, as (core, its small
    /// cores): `small_core_count()` is `core_count()` × `core_small_core_count()` less what they
    /// lack. A core finds nonces in proportion to its small cores.
    fn short_cores(&self) -> &'static [(usize, usize)] {
        &[]
    }
    /// The small cores of core `core`.
    fn small_cores_of(&self, core: usize) -> usize {
        self.short_cores()
            .iter()
            .find(|&&(c, _)| c == core)
            .map_or(self.core_small_core_count(), |&(_, n)| n)
    }
    fn cno_interval(&self) -> usize;
    fn cno_bits(&self) -> u32;
    fn hash_freq(&self) -> HertzU64;
    /// Frequency of the chip's input clock.
    fn input_clock_freq(&self) -> HertzU64 {
        HertzU64::MHz(25)
    }
    fn init_next(&mut self, difficulty: u32) -> Option<CmdDelay>;
    fn set_baudrate_next(
        &mut self,
        baudrate: u32,
        chain_domain_cnt: usize,
        domain_asic_cnt: usize,
        asic_addr_interval: usize,
    ) -> Option<CmdDelay>;
    fn reset_core_next(&mut self, dest: Destination) -> Option<CmdDelay>;
    fn set_hash_freq_next(&mut self, target_freq: HertzU64) -> Option<CmdDelay>;
    /// Set the hash frequency of one chip (`dest`) to `freq` at once, without ramp, leaving
    /// `hash_freq()` (the frequency of the whole chain) unchanged. `None` at once when the chip
    /// cannot be set alone.
    fn set_chip_hash_freq_next(&mut self, _dest: Destination, _freq: HertzU64) -> Option<CmdDelay> {
        None
    }
    /// Index in the chain of the chip that found `nonce`, received with or without version
    /// rolling, in a chain of `chain_asic_num` chips `asic_addr_interval` apart. `None` when the
    /// nonce does not tell.
    ///
    /// `nonce` is the header nonce, as `JobResponse::nonce` and `JobVersionResponse::nonce` give
    /// it (response bytes 2–5, least significant byte first). The chip's fields are in the same
    /// bytes read most significant byte first, `nonce.swap_bytes()`.
    fn nonce_chip_index(
        &self,
        _nonce: u32,
        _version_rolling: bool,
        _chain_asic_num: usize,
        _asic_addr_interval: usize,
    ) -> Option<usize> {
        None
    }
    fn split_nonce_between_chips_next(
        &mut self,
        chain_asic_num: usize,
        asic_addr_interval: usize,
    ) -> Option<CmdDelay>;
    /// Enable version rolling with `mask`. The hash counting number written first depends on the
    /// current hash frequency, the chain's chip count and their address interval.
    fn set_version_rolling_next(
        &mut self,
        mask: u32,
        chain_asic_num: usize,
        asic_addr_interval: usize,
    ) -> Option<CmdDelay>;
    /// Set how long the cores work on their share of the nonces, the hash counting number, for
    /// chips at `hash_freq`, with the chain's chip count and their address interval. Chips faster
    /// than their number is for go on into the share of the other chips, which then return the
    /// same nonces: write it before the frequency goes up. A core already past its new number
    /// goes on until its next job. `None` at once when the chip has no such number.
    fn set_hash_counting_next(
        &mut self,
        _hash_freq: HertzU64,
        _chain_asic_num: usize,
        _asic_addr_interval: usize,
    ) -> Option<CmdDelay> {
        None
    }
    /// Register of the chip's hash counter: the total of its hash-domain counters, one count per
    /// 2^32 hashes (a nonce at difficulty 1), wrapping around. `None` when the chip has none.
    fn hash_counter_reg(&self) -> Option<u8> {
        None
    }
    /// Registers of the chip's hash-domain counters, in domain order, each counting one per 2^32
    /// hashes of its domain and wrapping around. Empty when the chip has none.
    fn hash_domain_counter_regs(&self) -> &'static [u8] {
        &[]
    }
    /// Register and bits that let the cores return the reads of their registers, set while they
    /// are read: no bit (0) when the cores return them without any. `None` when not known.
    fn core_read_gate(&self) -> Option<(u8, u32)> {
        None
    }
    /// Hash domain of core `core`, the index of its counter in `hash_domain_counter_regs()`.
    /// `None` when not known.
    fn core_hash_domain(&self, _core: usize) -> Option<usize> {
        None
    }
    /// Core of its chip that found `nonce` (the header nonce, as `nonce_chip_index()` takes it).
    /// `None` when the nonce does not tell.
    fn nonce_core(&self, _nonce: u32) -> Option<usize> {
        None
    }
    /// Hash clock of a core from its `HASH_CLOCK_COUNTER` (core register 4), read once its
    /// `HASH_CLOCK_CTRL` (core register 3) is 1. `None` when not known.
    fn core_hash_clock_freq(&self, _count: u16) -> Option<HertzU64> {
        None
    }
    /// Die temperature reading sequence for one chip (`dest`). `None` at once when the chip has no
    /// die temperature reading.
    fn die_temp_next(&mut self, _dest: Destination) -> Option<SensorStep> {
        None
    }
    /// Die temperature in °C from the values read by `die_temp_next()`, in order.
    fn die_temp_celsius(&self, _samples: &[u32]) -> Option<f32> {
        None
    }
    /// Route the I2C master of one chip (`dest`) to its pins, to reach the I2C devices behind it
    /// through `I2CControl`. `None` at once when the chip has no I2C master.
    fn i2c_master_enable_next(&mut self, _dest: Destination) -> Option<CmdDelay> {
        None
    }
    /// Supply voltage reading sequence of sense channel `channel` for one chip (`dest`). `None` at
    /// once when the chip has no such reading.
    fn supply_voltage_next(&mut self, _dest: Destination, _channel: u8) -> Option<SensorStep> {
        None
    }
    /// Supply voltage of sense channel `channel` in mV from the values read by
    /// `supply_voltage_next()`, in order.
    fn supply_voltage_mv(&self, _channel: u8, _samples: &[u32]) -> Option<f32> {
        None
    }
}
