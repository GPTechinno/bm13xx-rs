//! The chain: its serial line, what each command does to its chips, and their search.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use bm13xx_protocol::command::{Command, CommandType, Destination, JobFormat};
use bm13xx_protocol::response::{JobResponse, JobVersionResponse, RegisterResponse, Response};

use crate::work::{self, Job};
use crate::{Chip, Model};

const NS_PER_S: u64 = 1_000_000_000;
/// The bits a byte takes on the line: a start bit, 8 data bits, a stop bit.
const BITS_PER_BYTE: u64 = 10;
/// A byte sent more than a 20th away from the chips' rate is not received.
const RATE_TOLERANCE: u64 = 20;
/// The response bytes the line keeps for a reader.
const TX_CAPACITY: usize = 1 << 16;
/// Spreads the nonces a search tries over those a small core counts through: a prime above
/// every count.
const SPREAD: u64 = 33_554_467;
/// The hashes it takes, on average, to find one of difficulty 1.
const HASHES_PER_COUNT: u128 = 1 << 32;

/// What a chain did since it was made.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// The jobs received.
    pub jobs: u64,
    /// The hashes its searches computed.
    pub hashes: u64,
    /// The nonces its chips returned.
    pub nonces: u64,
    /// The frames dropped: an unknown command, a wrong length or a wrong CRC.
    pub bad_frames: u64,
    /// The bytes dropped: outside a frame, sent at another rate than the chips', or to chips in
    /// reset.
    pub dropped_bytes: u64,
    /// The responses lost for want of a reader.
    pub lost_responses: u64,
}

/// A nonce a search found.
struct Found {
    job_id: u8,
    /// The job gave block headers: the response carries the version.
    versioned: bool,
    nonce: u32,
    small_core: usize,
    version_bits: u32,
    midstate: usize,
    zero_bits: u32,
}

/// A chain of chips of one [`Model`] on a serial line.
///
/// The bytes a host sends go in through [`Chain::receive`], the responses come out of
/// [`Chain::read`] at the rate of the chips' serial port, time passes with [`Chain::advance`],
/// and the chips hash what [`Chain::search`] lets them.
pub struct Chain<M> {
    model: M,
    chips: Vec<Chip>,
    now_ns: u64,
    nrst: bool,
    busy: bool,
    paced: bool,
    cut: Option<usize>,
    /// What was received of a frame not whole yet.
    rx: Vec<u8>,
    /// The responses the busy signal holds.
    held: Vec<u8>,
    /// The response bytes on the line, each with the time it is there.
    tx: VecDeque<(u64, u8)>,
    line_free_ns: u64,
    job: Option<Job>,
    serial: u64,
    easy_bits: Option<u32>,
    solutions: Vec<[u8; 80]>,
    stats: Stats,
}

impl<M: Model> Chain<M> {
    /// A chain of `count` chips, held in reset: NRST low, the busy signal low.
    pub fn new(model: M, count: usize) -> Self {
        let chips = (0..count)
            .map(|_| Chip::new(&model, 0, Default::default()))
            .collect();
        Chain {
            model,
            chips,
            now_ns: 0,
            nrst: false,
            busy: false,
            paced: true,
            cut: None,
            rx: Vec::new(),
            held: Vec::new(),
            tx: VecDeque::new(),
            line_free_ns: 0,
            job: None,
            serial: 0,
            easy_bits: None,
            solutions: Vec::new(),
            stats: Stats::default(),
        }
    }

    pub fn model(&self) -> &M {
        &self.model
    }

    /// The chips of the chain.
    pub fn len(&self) -> usize {
        self.chips.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chips.is_empty()
    }

    /// Chip `index`, the first being the one the host talks to.
    pub fn chip(&self, index: usize) -> Option<&Chip> {
        self.chips.get(index)
    }

    /// The time, in ns.
    pub fn now_ns(&self) -> u64 {
        self.now_ns
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// Drives NRST. Low, the chips are in reset: they hear nothing and say nothing. Its rise
    /// leaves every chip as a power-up does, but for what surrounds it
    /// ([`Chain::set_die_temperature`], [`Chain::set_supply_voltage`]).
    pub fn set_nrst(&mut self, high: bool) {
        if high == self.nrst {
            return;
        }
        self.nrst = high;
        self.rx.clear();
        self.held.clear();
        self.tx.clear();
        self.line_free_ns = self.now_ns;
        self.job = None;
        for chip in &mut self.chips {
            *chip = Chip::new(&self.model, self.now_ns, chip.env);
        }
    }

    /// The chips are in reset.
    pub fn in_reset(&self) -> bool {
        !self.nrst
    }

    /// Drives the busy signal. High, the chips hold their responses, and send them once it is
    /// low again.
    pub fn set_busy(&mut self, high: bool) {
        self.busy = high;
        if !high && !self.held.is_empty() {
            let held = core::mem::take(&mut self.held);
            self.transmit(&held);
        }
    }

    /// Whether the responses come out at the rate of the chips' serial port, one byte after
    /// another (the default), or at once.
    pub fn set_paced(&mut self, paced: bool) {
        self.paced = paced;
    }

    /// Cuts the chain before chip `index`: nothing reaches it nor the chips after it, and
    /// nothing comes back from them. `None` mends it.
    pub fn set_cut(&mut self, index: Option<usize>) {
        self.cut = index;
    }

    /// The die temperature of chip `index`, in °C: 25 until set.
    pub fn set_die_temperature(&mut self, index: usize, celsius: f32) {
        if let Some(chip) = self.chips.get_mut(index) {
            chip.env.die_celsius = celsius;
        }
    }

    /// What supply channel `channel` (0 to 3) of the ADC of chip `index` reads, in mV: 0 until
    /// set.
    pub fn set_supply_voltage(&mut self, index: usize, channel: usize, millivolts: f32) {
        if let Some(supply) = self
            .chips
            .get_mut(index)
            .and_then(|chip| chip.env.supply_mv.get_mut(channel))
        {
            *supply = millivolts;
        }
    }

    /// The chips return every hash that starts with `bits` zero bits or more, whatever their
    /// ticket mask: a search of few hashes then finds nonces, which meet no ticket mask.
    /// `None` puts the ticket mask back.
    pub fn set_easy_bits(&mut self, bits: Option<u32>) {
        self.easy_bits = bits;
    }

    /// Tells the chain a solved block header. A chip that is given its work, and whose search
    /// would reach its nonce, returns it at the next [`Chain::search`], once for each job with
    /// that work.
    pub fn add_solution(&mut self, header: &[u8; 80]) {
        self.solutions.push(*header);
    }

    pub fn clear_solutions(&mut self) {
        self.solutions.clear();
    }

    /// The rate of the line, in bit/s: the first chip's.
    pub fn baudrate(&self) -> u32 {
        self.chips
            .first()
            .map_or(0, |chip| self.model.baudrate(chip))
    }

    /// The chips before the cut.
    fn limit(&self) -> usize {
        self.cut
            .map_or(self.chips.len(), |cut| cut.min(self.chips.len()))
    }

    /// The chips a command reaches: each chip passes it on to the next one once it has an
    /// address, or since its reset until the chain is made inactive.
    fn reach(&self) -> usize {
        let mut reached = 0;
        for chip in &self.chips[..self.limit()] {
            reached += 1;
            if !chip.relay {
                break;
            }
        }
        reached
    }

    /// Bytes from the host, sent at the rate of the chips.
    pub fn receive(&mut self, bytes: &[u8]) {
        self.receive_at(self.baudrate(), bytes);
    }

    /// Bytes from the host, sent at `baud` bit/s: the chips take them only at their own rate.
    pub fn receive_at(&mut self, baud: u32, bytes: &[u8]) {
        if !self.nrst || self.limit() == 0 || !self.hears(baud) {
            self.stats.dropped_bytes += bytes.len() as u64;
            return;
        }
        self.rx.extend_from_slice(bytes);
        self.pump(baud);
    }

    fn hears(&self, baud: u32) -> bool {
        let own = self.baudrate();
        own != 0 && u64::from(baud.abs_diff(own)) * RATE_TOLERANCE <= u64::from(own)
    }

    /// Takes the frames received.
    fn pump(&mut self, baud: u32) {
        loop {
            // a frame may have changed the rate of the chips, which the bytes after it lack
            if !self.hears(baud) {
                self.stats.dropped_bytes += self.rx.len() as u64;
                self.rx.clear();
                return;
            }
            let dropped = match self.rx.windows(2).position(|pair| pair == [0x55, 0xAA]) {
                Some(start) => start,
                // a last 0x55 may begin a preamble
                None if self.rx.last() == Some(&0x55) => self.rx.len() - 1,
                None => self.rx.len(),
            };
            self.rx.drain(..dropped);
            self.stats.dropped_bytes += dropped as u64;
            let Some(first) = self.chips.first() else {
                return;
            };
            let format = self.model.job_format(first);
            match Command::frame_len(&self.rx, format) {
                Ok(Some(len)) if self.rx.len() >= len => {
                    let frame: Vec<u8> = self.rx.drain(..len).collect();
                    match Command::parse(&frame, format, self.model.core_small_core_count()) {
                        Ok(command) => self.dispatch(command),
                        Err(_) => self.stats.bad_frames += 1,
                    }
                }
                Ok(_) => return,
                Err(_) => {
                    self.stats.bad_frames += 1;
                    self.rx.drain(..2);
                }
            }
        }
    }

    fn addressed(chip: &Chip, dest: Destination) -> bool {
        match dest {
            Destination::All => true,
            Destination::Chip(address) => chip.address() == address,
        }
    }

    fn dispatch(&mut self, command: CommandType) {
        let reach = self.reach();
        match command {
            CommandType::ChainInactive => {
                for chip in &mut self.chips[..reach] {
                    chip.relay = false;
                    chip.addressed = false;
                }
            }
            // the first chip without an address takes it, and passes the next ones on
            CommandType::SetChipAddr(address) => {
                for chip in &mut self.chips[..reach] {
                    if !chip.addressed {
                        chip.set_address(address);
                        chip.addressed = true;
                        chip.relay = true;
                    }
                }
            }
            CommandType::ReadReg { reg_addr, dest } => {
                for index in 0..reach {
                    if Self::addressed(&self.chips[index], dest) {
                        let value = self.model.read(&self.chips[index], reg_addr);
                        self.respond_register(index, reg_addr, value);
                    }
                }
            }
            CommandType::WriteReg {
                reg_addr,
                reg_val,
                dest,
            } => {
                for index in 0..reach {
                    if Self::addressed(&self.chips[index], dest) {
                        self.write_register(index, reg_addr, reg_val);
                    }
                }
            }
            CommandType::JobMidstate(job) => {
                self.serial += 1;
                self.take(Job::midstates(&job, self.now_ns, self.serial), reach);
            }
            CommandType::JobHeader(job) => {
                self.serial += 1;
                self.take(Job::header(&job, self.now_ns, self.serial), reach);
            }
        }
    }

    /// The chips a job reaches take it; the others are left with work the chain no longer
    /// has.
    fn take(&mut self, mut job: Job, reach: usize) {
        self.stats.jobs += 1;
        let mask = self
            .chips
            .first()
            .map_or(0, |chip| u32::from(self.model.version_mask(chip)) << 13);
        job.solution = self.solutions.iter().find_map(|solved| {
            job.solved_by(solved, mask)
                .map(|midstate| (*solved, midstate))
        });
        for chip in &mut self.chips {
            chip.current = job.serial;
        }
        for chip in &mut self.chips[..reach] {
            chip.take_job(job.serial);
        }
        self.job = Some(job);
    }

    /// What a read of register `addr` of chip `index` answers.
    pub fn read_register(&self, index: usize, addr: u8) -> Option<u32> {
        self.chips
            .get(index)
            .map(|chip| self.model.read(chip, addr))
    }

    /// What a read of register `id` of `core` of chip `index` gives.
    pub fn read_core_register(&self, index: usize, core: usize, id: u8) -> Option<u16> {
        self.chips
            .get(index)
            .map(|chip| self.model.core_read(chip, core, id))
    }

    /// Writes register `addr` of chip `index`, as a write command that reaches it does.
    pub fn write_register(&mut self, index: usize, addr: u8, value: u32) {
        let Some(chip) = self.chips.get_mut(index) else {
            return;
        };
        chip.rates = None;
        self.model.write(chip, addr, value);
        self.flush(index);
    }

    /// Sends what a chip has to say of itself.
    fn flush(&mut self, index: usize) {
        let answers = core::mem::take(&mut self.chips[index].answers);
        for (addr, value) in answers {
            self.respond_register(index, addr, value);
        }
    }

    fn respond_register(&mut self, index: usize, reg_addr: u8, reg_value: u32) {
        let chip = &self.chips[index];
        let response = RegisterResponse {
            chip_addr: chip.address(),
            reg_addr,
            reg_value,
        };
        match self.model.job_format(chip) {
            JobFormat::Header => self.send(&Response::register_version(&response)),
            JobFormat::Midstate => self.send(&Response::register(&response)),
        }
    }

    fn respond_nonce(&mut self, index: usize, found: &Found) {
        let small_cores = self.model.core_small_core_count();
        let frame = if found.versioned {
            // what the job ID and the small core leave of two bytes
            let extra_bits = 11u32.saturating_sub(small_cores.max(1).ilog2());
            let ticket = self.model.ticket_mask(&self.chips[index]).count_ones();
            let extra = found
                .zero_bits
                .saturating_sub(32 + ticket)
                .min((1 << extra_bits) - 1);
            Response::job_version(
                &JobVersionResponse {
                    nonce: found.nonce.swap_bytes(),
                    extra_zero_bits: extra as u8,
                    job_id: usize::from(found.job_id),
                    small_core_id: found.small_core,
                    version_bit: found.version_bits,
                },
                small_cores,
            )
            .map(|frame| frame.to_vec())
        } else {
            Response::job(
                &JobResponse {
                    nonce: found.nonce.swap_bytes(),
                    job_id: usize::from(found.job_id),
                    midstate_id: found.midstate,
                    small_core_id: found.small_core,
                },
                small_cores,
            )
            .map(|frame| frame.to_vec())
        };
        if let Ok(frame) = frame {
            let chip = &mut self.chips[index];
            chip.nonces = chip.nonces.saturating_add(1);
            self.model.count_nonce(chip);
            self.stats.nonces += 1;
            self.send(&frame);
        }
    }

    fn send(&mut self, frame: &[u8]) {
        if self.busy {
            if self.held.len() + frame.len() > TX_CAPACITY {
                self.stats.lost_responses += 1;
            } else {
                self.held.extend_from_slice(frame);
            }
        } else {
            self.transmit(frame);
        }
    }

    /// Puts bytes on the line, after those already there.
    fn transmit(&mut self, bytes: &[u8]) {
        let baud = u64::from(self.baudrate());
        if baud == 0 || self.tx.len() + bytes.len() > TX_CAPACITY {
            self.stats.lost_responses += 1;
            return;
        }
        let byte_ns = if self.paced {
            BITS_PER_BYTE * NS_PER_S / baud
        } else {
            0
        };
        let mut at = self.line_free_ns.max(self.now_ns);
        for &byte in bytes {
            at += byte_ns;
            self.tx.push_back((at, byte));
        }
        self.line_free_ns = at;
    }

    /// The response bytes a host has received by now and not read.
    pub fn readable(&self) -> usize {
        self.tx.partition_point(|&(at, _)| at <= self.now_ns)
    }

    /// Reads the response bytes received by now into `buf`, and returns how many.
    pub fn read(&mut self, buf: &mut [u8]) -> usize {
        let count = self.readable().min(buf.len());
        for (slot, (_, byte)) in buf.iter_mut().zip(self.tx.drain(..count)) {
            *slot = byte;
        }
        count
    }

    /// Reads one response byte, if one was received by now.
    pub fn read_byte(&mut self) -> Option<u8> {
        match self.tx.front() {
            Some(&(at, _)) if at <= self.now_ns => self.tx.pop_front().map(|(_, byte)| byte),
            _ => None,
        }
    }

    /// The time until the next response byte is received: 0 when one is there to read, `None`
    /// when the line is silent.
    pub fn next_byte_ns(&self) -> Option<u64> {
        self.tx
            .front()
            .map(|&(at, _)| at.saturating_sub(self.now_ns))
    }

    /// Lets `ns` pass.
    pub fn advance(&mut self, ns: u64) {
        self.now_ns += ns;
        if !self.nrst {
            return;
        }
        for index in 0..self.chips.len() {
            let chip = &mut self.chips[index];
            chip.now_ns = self.now_ns;
            if chip.working() {
                let (_, counted) = Self::rates(&self.model, chip);
                let per_count = HASHES_PER_COUNT * u128::from(NS_PER_S);
                for (domain, rate) in counted.iter().enumerate() {
                    chip.uncounted[domain] += u128::from(*rate) * u128::from(ns);
                    let count = (chip.uncounted[domain] / per_count) as u32;
                    chip.uncounted[domain] %= per_count;
                    if count != 0 {
                        self.model.count_hashes(chip, domain, count);
                    }
                }
            }
            while chip.now_ns >= chip.tick_ns {
                chip.tick_ns += NS_PER_S;
                chip.rates = None;
                self.model.second(chip);
            }
            self.flush(index);
        }
    }

    /// Hashes per second of each hash domain of a chip with work: what its cores hash, and what
    /// the chip counts of it.
    fn rates(model: &M, chip: &mut Chip) -> ([u64; 8], [u64; 8]) {
        if let Some(rates) = chip.rates {
            return rates;
        }
        let mut hashed = [0; 8];
        let mut counted = [0; 8];
        for core in 0..model.core_count() {
            let rate = model.core_frequency_hz(chip, core) * model.small_cores_of(core) as u64;
            if rate == 0 {
                continue;
            }
            let domain = model.hash_domain_of(core).min(hashed.len() - 1);
            hashed[domain] += rate;
            if model.core_returns(chip, core) {
                counted[domain] += rate;
            }
        }
        chip.rates = Some((hashed, counted));
        (hashed, counted)
    }

    /// Chip `index` has the chain's last job.
    pub fn hashing(&self, index: usize) -> bool {
        self.nrst && index < self.limit() && self.chips[index].working()
    }

    /// The hash clock of `core` of chip `index`, in Hz: 0 for a core that is off.
    pub fn core_frequency_hz(&self, index: usize, core: usize) -> u64 {
        self.chips
            .get(index)
            .map_or(0, |chip| self.model.core_frequency_hz(chip, core))
    }

    /// What chip `index` hashes with work, in hashes per second: each of its cores that are
    /// on, at its hash clock, on each of its small cores.
    pub fn chip_hashrate(&mut self, index: usize) -> u64 {
        match self.chips.get_mut(index) {
            Some(chip) if self.nrst => Self::rates(&self.model, chip).0.iter().sum(),
            _ => 0,
        }
    }

    /// What the chain hashes, in hashes per second: the chips that have its last job.
    pub fn hashrate(&mut self) -> u64 {
        let mut rate = 0;
        for index in 0..self.limit() {
            if self.hashing(index) {
                rate += self.chip_hashrate(index);
            }
        }
        rate
    }

    /// The sweep a small core of a core clocked at `hz` is in, `elapsed` ns into a job, and the
    /// nonces of a sweep.
    fn sweep(model: &M, chip: &Chip, hz: u64, elapsed: u64) -> (u64, u64) {
        let space = 1u64 << model.nonce_count_bits(chip).min(32);
        match model.sweep_ns(chip) {
            Some(period) if period > 0 => {
                let nonces = u128::from(period) * u128::from(hz) / u128::from(NS_PER_S);
                (elapsed / period, nonces.clamp(1, u128::from(space)) as u64)
            }
            _ => (0, space),
        }
    }

    /// Lets the chips compute `hashes` hashes of their work, shared among them in proportion
    /// to what each hashes, and return the nonces they find.
    ///
    /// A chip hashes far more than a host computes: a search tries only some of the nonces the
    /// chip goes through, the same ones for the same work.
    pub fn search(&mut self, hashes: u32) {
        if !self.nrst || self.job.is_none() {
            return;
        }
        self.solve();
        let limit = self.limit();
        let mut total = 0;
        for chip in &mut self.chips[..limit] {
            if chip.working() {
                total += u128::from(Self::rates(&self.model, chip).0.iter().sum::<u64>());
            }
        }
        if total == 0 {
            return;
        }
        for index in 0..limit {
            let chip = &mut self.chips[index];
            if !chip.working() {
                continue;
            }
            let rate: u64 = Self::rates(&self.model, chip).0.iter().sum();
            chip.credit += u128::from(hashes) * u128::from(rate);
            let turns = (chip.credit / total).min(u128::from(hashes));
            chip.credit %= total;
            for _ in 0..turns {
                if !self.sample(index) {
                    break;
                }
            }
        }
    }

    /// One hash of chip `index`: false when it hashes nothing.
    fn sample(&mut self, index: usize) -> bool {
        let Some(job) = self.job.as_mut() else {
            return false;
        };
        let model = &self.model;
        let chip = &mut self.chips[index];
        if chip.job != job.serial {
            return false;
        }
        let small_cores = model.core_small_core_count().max(1) as u64;
        let cores = model.core_count().max(1) as u64;
        let round = small_cores * cores;
        let elapsed = self.now_ns.saturating_sub(job.start_ns);
        let mut found = None;
        let mut hashed = false;
        // the small cores take turns, those that hash nothing passing theirs
        for _ in 0..round {
            let turn = chip.next;
            chip.next = chip.next.wrapping_add(1);
            let small_core = (turn % small_cores) as usize;
            let core = (turn / small_cores % cores) as usize;
            if small_core >= model.small_cores_of(core) {
                continue;
            }
            let hz = model.core_frequency_hz(chip, core);
            if hz == 0 {
                continue;
            }
            let (sweep, nonces) = Self::sweep(model, chip, hz, elapsed);
            let count = (turn / round % nonces * SPREAD % nonces) as u32;
            let nonce = model.nonce(chip, core, small_core, count);
            let (hash, version_bits, midstate) = if let Some(base) = job.version() {
                // each small core hashes its own version of the header, and the next ones at
                // each sweep
                let mask = model.version_mask(chip);
                let bits = mask.count_ones();
                if small_core as u64 >> bits != 0 {
                    continue;
                }
                let roll = sweep
                    .wrapping_mul(small_cores)
                    .wrapping_add(small_core as u64)
                    & ((1 << bits) - 1);
                let rolled = work::deposit(roll as u32, u32::from(mask)) << 13;
                if base & rolled != 0 {
                    continue;
                }
                let hash = job.hash_header(base | rolled, nonce.to_be_bytes(), small_core);
                (hash, rolled, 0)
            } else {
                // each small core hashes its own midstate, as far as there are
                let midstates = job.midstate_count();
                if midstates == 0 {
                    continue;
                }
                let midstate = small_core % midstates;
                if small_core >= midstates && nonce == model.nonce(chip, core, midstate, count) {
                    continue;
                }
                (
                    job.hash_midstate(midstate, nonce.to_be_bytes()),
                    0,
                    midstate,
                )
            };
            hashed = true;
            self.stats.hashes += 1;
            let zero_bits = work::zero_bits(&hash);
            let hit = match self.easy_bits {
                Some(easy) => zero_bits >= easy,
                None => work::meets_ticket(&hash, model.ticket_mask(chip)),
            };
            if hit || hash[7] == 0 {
                chip.count_gold_ticket(core);
            }
            if hit && model.core_returns(chip, core) {
                found = Some(Found {
                    job_id: job.id,
                    versioned: job.version().is_some(),
                    nonce,
                    small_core,
                    version_bits,
                    midstate,
                    zero_bits,
                });
            }
            break;
        }
        if let Some(found) = found {
            self.respond_nonce(index, &found);
        }
        hashed
    }

    /// Returns the nonce of a solved header of the job, from the chip whose search reaches it
    /// first.
    fn solve(&mut self) {
        let limit = self.limit();
        let Some(job) = self.job.as_mut() else {
            return;
        };
        let Some((solved, midstate)) = job.solution.take() else {
            return;
        };
        let model = &self.model;
        let nonce = u32::from_be_bytes(solved[76..80].try_into().unwrap());
        let version = u32::from_le_bytes(solved[0..4].try_into().unwrap());
        let small_cores = model.core_small_core_count().max(1);
        // the chip, its core, its small core, its count and the version bits
        let mut first: Option<(usize, usize, usize, u32, u32)> = None;
        for (index, chip) in self.chips[..limit].iter().enumerate() {
            if chip.job != job.serial {
                continue;
            }
            // the small cores that hash this version of the header, or this midstate
            let (start, step, version_bits) = match job.version() {
                Some(base) => {
                    let mask = u32::from(model.version_mask(chip));
                    let rolled = ((version & !base) >> 13) & mask;
                    if base | rolled << 13 != version {
                        continue;
                    }
                    let roll = work::extract(rolled, mask) as usize;
                    (roll % small_cores, small_cores, rolled << 13)
                }
                None => (midstate, job.midstate_count().max(1), 0),
            };
            for small_core in (start..small_cores).step_by(step) {
                let Some((core, count)) = model.locate(chip, nonce, small_core) else {
                    continue;
                };
                if core >= model.core_count() || small_core >= model.small_cores_of(core) {
                    continue;
                }
                let hz = model.core_frequency_hz(chip, core);
                let (_, nonces) = Self::sweep(model, chip, hz, 0);
                if hz == 0 || u64::from(count) >= nonces || !model.core_returns(chip, core) {
                    continue;
                }
                if first.is_none_or(|(.., sooner, _)| count < sooner) {
                    first = Some((index, core, small_core, count, version_bits));
                }
                break;
            }
        }
        let Some((index, core, small_core, _, version_bits)) = first else {
            return;
        };
        let state = work::midstate(solved[..64].try_into().unwrap());
        let hash = work::hash(&state, solved[64..].try_into().unwrap());
        let found = Found {
            job_id: job.id,
            versioned: job.version().is_some(),
            nonce,
            small_core,
            version_bits,
            midstate,
            zero_bits: work::zero_bits(&hash),
        };
        self.chips[index].count_gold_ticket(core);
        self.respond_nonce(index, &found);
    }
}

#[cfg(test)]
mod tests {
    use super::SPREAD;

    #[test]
    fn the_spread_is_a_prime_above_every_count() {
        const { assert!(SPREAD > 1 << 25) };
        assert!((2..=SPREAD.isqrt()).all(|divisor| !SPREAD.is_multiple_of(divisor)));
    }
}
