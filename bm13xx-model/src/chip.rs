//! One chip of the chain: what the model keeps of it, for its [`Model`](crate::Model) to work
//! with.

use alloc::vec;
use alloc::vec::Vec;

use crate::Model;

const NS_PER_S: u64 = 1_000_000_000;
/// The registers of a core.
const CORE_REGS: usize = 32;

/// What surrounds a chip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Env {
    pub die_celsius: f32,
    pub supply_mv: [f32; 4],
}

impl Default for Env {
    fn default() -> Self {
        Env {
            die_celsius: 25.0,
            supply_mv: [0.0; 4],
        }
    }
}

/// A conversion started, and what it gives once done.
#[derive(Debug, Clone, Copy)]
struct Conversion {
    done_ns: u64,
    data: u32,
}

/// The state of one chip of a [`Chain`](crate::Chain).
///
/// The chain keeps what every chip has: 256 registers of 32 bits, 32 registers of 16 bits for
/// each core, an address, the time, two converters, and the die temperature and supply voltages
/// around it. What they mean is the [`Model`]'s.
pub struct Chip {
    regs: [u32; 256],
    cores: Vec<[u16; CORE_REGS]>,
    /// The hashes of difficulty 1 each core found.
    gold: Vec<u16>,
    address: u8,
    /// The chip took an address since the chain went inactive.
    pub(crate) addressed: bool,
    /// The chip passes what it receives on to the next one.
    pub(crate) relay: bool,
    /// The serial of the job the chip took last (0: none), and of the chain's last job.
    pub(crate) job: u64,
    pub(crate) current: u64,
    /// The next sample of its search of that job.
    pub(crate) next: u64,
    jobs: u32,
    pub(crate) nonces: u32,
    pub(crate) now_ns: u64,
    seconds_base_ns: u64,
    /// When the chip's next second starts.
    pub(crate) tick_ns: u64,
    conversions: [Option<Conversion>; 2],
    pub(crate) env: Env,
    /// The register responses the chip has to send: register address and value.
    pub(crate) answers: Vec<(u8, u32)>,
    /// What each hash domain hashed since its last count, in hashes × ns / s.
    pub(crate) uncounted: [u128; 8],
    /// Hashes per second of each hash domain, hashed and counted, until a write changes them.
    pub(crate) rates: Option<([u64; 8], [u64; 8])>,
    /// What the chip is owed of the hashes of a search, in hashes × its share of them.
    pub(crate) credit: u128,
}

impl Chip {
    /// The on-chip ADC, as a converter.
    pub const ADC: usize = 0;
    /// The die temperature sensor, as a converter.
    pub const TEMPERATURE_SENSOR: usize = 1;

    /// A chip as its reset leaves it, released at `now_ns`.
    pub(crate) fn new(model: &dyn Model, now_ns: u64, env: Env) -> Self {
        let mut regs = [0; 256];
        for &(addr, value) in model.reset_registers() {
            regs[usize::from(addr)] = value;
        }
        let mut core = [0; CORE_REGS];
        for &(id, value) in model.reset_core_registers() {
            core[usize::from(id) % CORE_REGS] = value;
        }
        Chip {
            regs,
            cores: vec![core; model.core_count()],
            gold: vec![0; model.core_count()],
            address: 0,
            addressed: false,
            relay: true,
            job: 0,
            current: 0,
            next: 0,
            jobs: 0,
            nonces: 0,
            now_ns,
            seconds_base_ns: now_ns,
            tick_ns: now_ns + NS_PER_S,
            conversions: [None; 2],
            env,
            answers: Vec::new(),
            uncounted: [0; 8],
            rates: None,
            credit: 0,
        }
    }

    /// A register, as stored.
    pub fn register(&self, addr: u8) -> u32 {
        self.regs[usize::from(addr)]
    }

    /// Stores a register.
    pub fn set_register(&mut self, addr: u8, value: u32) {
        self.regs[usize::from(addr)] = value;
    }

    /// The address of the chip on the chain: 0 after a reset.
    pub fn address(&self) -> u8 {
        self.address
    }

    pub fn set_address(&mut self, address: u8) {
        self.address = address;
    }

    /// The time, in ns.
    pub fn now_ns(&self) -> u64 {
        self.now_ns
    }

    /// The whole seconds since the reset was released, or since [`Chip::restart_seconds`].
    pub fn seconds(&self) -> u32 {
        (self.now_ns.saturating_sub(self.seconds_base_ns) / NS_PER_S) as u32
    }

    pub fn restart_seconds(&mut self) {
        self.seconds_base_ns = self.now_ns;
    }

    /// The chip has the chain's last job.
    pub fn working(&self) -> bool {
        self.job != 0 && self.job == self.current
    }

    /// The jobs the chip took since its reset.
    pub fn jobs(&self) -> u32 {
        self.jobs
    }

    /// The nonces the chip returned since its reset.
    pub fn nonces(&self) -> u32 {
        self.nonces
    }

    pub(crate) fn take_job(&mut self, serial: u64) {
        self.job = serial;
        self.next = 0;
        self.jobs = self.jobs.saturating_add(1);
    }

    /// The temperature of the die, in °C.
    pub fn die_celsius(&self) -> f32 {
        self.env.die_celsius
    }

    /// What supply channel `channel` (0 to 3) of the chip's ADC reads, in mV: 0 for another.
    pub fn supply_millivolts(&self, channel: usize) -> f32 {
        self.env.supply_mv.get(channel).copied().unwrap_or(0.0)
    }

    /// Starts a conversion of `converter` ([`Chip::ADC`], [`Chip::TEMPERATURE_SENSOR`]) that
    /// gives `data` after `ns`, in place of the one it ran.
    pub fn start_conversion(&mut self, converter: usize, data: u32, ns: u64) {
        if let Some(slot) = self.conversions.get_mut(converter) {
            *slot = Some(Conversion {
                done_ns: self.now_ns + ns,
                data,
            });
        }
    }

    /// Stops `converter`, which then holds no conversion.
    pub fn stop_conversion(&mut self, converter: usize) {
        if let Some(slot) = self.conversions.get_mut(converter) {
            *slot = None;
        }
    }

    /// The data of the conversion of `converter`, once it is done.
    pub fn converted(&self, converter: usize) -> Option<u32> {
        match self.conversions.get(converter) {
            Some(Some(conversion)) if self.now_ns >= conversion.done_ns => Some(conversion.data),
            _ => None,
        }
    }

    /// Register `id` (0 to 31) of `core`, as stored: 0 for a core or a register the chip has not.
    pub fn core_register(&self, core: usize, id: u8) -> u16 {
        self.cores
            .get(core)
            .and_then(|regs| regs.get(usize::from(id)))
            .copied()
            .unwrap_or(0)
    }

    /// Stores register `id` of `core`.
    pub fn set_core_register(&mut self, core: usize, id: u8, value: u16) {
        if let Some(reg) = self
            .cores
            .get_mut(core)
            .and_then(|regs| regs.get_mut(usize::from(id)))
        {
            *reg = value;
        }
    }

    /// The hashes of difficulty 1 the model's search found on `core`, up to 65535.
    pub fn gold_tickets(&self, core: usize) -> u16 {
        self.gold.get(core).copied().unwrap_or(0)
    }

    pub(crate) fn count_gold_ticket(&mut self, core: usize) {
        if let Some(count) = self.gold.get_mut(core) {
            *count = count.saturating_add(1);
        }
    }

    /// Sends a register response from the chip, with register address `addr`: what a chip does
    /// of itself, as for a read of the registers of its cores.
    pub fn answer(&mut self, addr: u8, value: u32) {
        self.answers.push((addr, value));
    }
}
