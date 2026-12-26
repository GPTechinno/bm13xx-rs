//! BM13xx Chain representation based on
//! [`embedded-hal`](https://github.com/rust-embedded/embedded-hal).
//! Thanks to this abstraction layer, it can be used on full-fledged operating
//! systems as well as embedded devices.
//!
//! By default, this library exposes an async API.
//!
//! # Examples
//! The crate ships with a CLI example that utilize the library from your host computer:
//! * [`bm13xx-cli.rs`](examples/cli.rs) uses the asynchronous interface (embedded-io-async).
//!
//! The example below demonstrates how to use it with an ESP32S3,
//! showcasing the strength of the embedded-hal abstractions.
//!
//! ```ignore
//! #![no_std]
//! #![no_main]
//!
//! use embassy_executor::Spawner;
//! use embassy_time::{Delay, Duration, Timer};
//! use esp_backtrace as _;
//! use esp_hal::{
//!     gpio::Output,
//!     timer::timg::TimerGroup,
//!     uart::{Config, Uart},
//! };
//! use esp_println::println;
//! use bm1366::BM1366;
//! use bm13xx_chain::{Baud, Chain};
//!
//! #[esp_hal_embassy::main]
//! async fn main(_s: Spawner) {
//!     println!("Init!");
//!     let peripherals = esp_hal::init(esp_hal::Config::default());
//!
//!     let timg0 = TimerGroup::new(peripherals.TIMG0);
//!     esp_hal_embassy::init(timg0.timer0);
//!
//!     let (tx_pin, rx_pin) = (peripherals.GPIO43, peripherals.GPIO44);
//!
//!     let config = Config::default()
//!         .baudrate(115_200)
//!         .with_rx_fifo_full_threshold(bm13xx_protocol::READ_BUF_SIZE as u16);
//!     let mut uart0 = Uart::new(peripherals.UART0, config)
//!         .unwrap()
//!         .with_tx(tx_pin)
//!         .with_rx(rx_pin)
//!         .into_async();
//!
//!     let busy = Output::new(peripherals.GPIO0, Level::High);
//!     let reset = Output::new(peripherals.GPIO2, Level::Low);
//!
//!     let bm1366 = BM1366::default();
//!     let mut chain = Chain::enumerate(bm1366,&mut uart0, busy, reset, Delay).await.unwrap();
//!     println!("Enumerated {} asics", chain.asic_cnt);
//!     println!("Interval: {}", chain.asic_addr_interval);
//!     chain.init(256).await.unwrap();
//!     chain.set_baudrate(1_000_000).await.unwrap();
//!
//!     loop {
//!         Timer::after(Duration::from_millis(30)).await;
//!     }
//! }
//! ```

#![no_std]
pub(crate) mod fmt;

mod error;
pub mod pattern;
pub mod tuning;

use core::time::Duration;

pub use self::error::{Error, Result};
use self::fmt::Bytes;
use self::pattern::{KnownNonce, KnownNonceReport};

use bm13xx_asic::{
    core_register::{
        ClockDelayCtrlV2, CoreRegister, GoldTicketCnt, HashClockCounterV2, HashClockCtrlV2,
        ProcessMonitorCtrlV2, ProcessMonitorDataV2, ProcessMonitorSelect,
    },
    register::{
        ChipIdentification, CoreRegisterControl, CoreRegisterValueV2, I2CControl,
        OrderedClockMonitor, PLL0Parameter,
    },
    Asic, CmdDelay, SensorStep,
};
use bm13xx_protocol::{
    command::{Command, Destination},
    response::{Response, ResponseType, FRAME_SIZE, FRAME_SIZE_VER},
};

use embedded_hal::digital::OutputPin;
use embedded_hal_async::delay::DelayNs;
use embedded_io_async::{Read, ReadReady, Write};
use fugit::HertzU64;
use heapless::{Deque, Vec};

pub trait Baud {
    fn set_baudrate(&mut self, baudrate: u32);
}

const RX_BUF_SIZE: usize = 256;
/// Responses kept while waiting for a register answer, for [`Chain::poll_response`].
const PENDING_SIZE: usize = 16;

/// Enumeration stops once no ChipIdentification reply has come for this long.
const ENUM_QUIET_MS: u32 = 100;
/// Time to wait for the answer to a register read.
const READ_TIMEOUT_MS: u32 = 100;
/// Time to wait for the first core's answer to a core register read, then for each next one.
const CORE_READ_TIMEOUT_US: u32 = 50_000;
const CORE_READ_GAP_US: u32 = 30_000;
/// Between two looks at the serial line while the cores answer: their answers come back to back.
const CORE_READ_POLL_US: u32 = 100;
/// After the write that starts a core register's measurement.
const CORE_MEASURE_DELAY_MS: u32 = 10;
/// Reads of `I2CControl` waiting for the end of an I2C transaction.
const I2C_POLLS: usize = 16;
/// Values read by one sensor reading sequence.
const SENSOR_SAMPLES: usize = 64;

/// Largest number of chips in a chain: a chip address is one byte.
pub const MAX_ASIC_CNT: usize = 256;

/// ## A chip's sensor reading
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Sensor {
    /// The die temperature, in °C.
    DieTemp,
    /// A supply voltage, in mV, on one of the chip's sense channels (0 to 3).
    SupplyVoltage(u8),
}

/// ## A sensor reading of one asic, run one step at a time
///
/// [`Chain::sensor_step`] runs it a command or a register read at a time, so that the chain's other
/// uses ([`Chain::poll_response`], [`Chain::send_job`]) go on between the steps instead of waiting
/// for the whole reading (about 2.5 s for a BM1370's die temperature).
///
/// The chip model holds the reading's progress: run it to its end before another sensor reading,
/// and run none of the chip model's other sequences (init, baud rate, frequency…) in between.
#[derive(Debug)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct SensorRead {
    asic_index: usize,
    sensor: Sensor,
    samples: Vec<u32, SENSOR_SAMPLES>,
    answered: bool,
}

impl SensorRead {
    /// A reading of `sensor` on the asic at `asic_index`.
    pub fn new(asic_index: usize, sensor: Sensor) -> Self {
        Self {
            asic_index,
            sensor,
            samples: Vec::new(),
            answered: true,
        }
    }

    pub fn asic_index(&self) -> usize {
        self.asic_index
    }

    pub fn sensor(&self) -> Sensor {
        self.sensor
    }
}

/// ## A change of the chain's hash frequency, run one step at a time
///
/// [`Chain::hash_freq_step`] runs it a command at a time, so that the chain goes on mining between
/// the steps ([`Chain::send_job`], [`Chain::poll_response`]). It can be given up between two steps
/// for a change to another frequency. Run it neither during a [`SensorRead`] nor during another
/// sequence of the chip model.
#[derive(Debug)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct HashFreqRamp {
    target: HertzU64,
    stage: RampStage,
}

#[derive(Debug, PartialEq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
enum RampStage {
    /// Nothing sent yet.
    Start,
    /// The hash counting number fits the target, the frequency has not moved yet.
    Counting,
    /// The frequency moves.
    Moving,
    End,
}

impl HashFreqRamp {
    /// A change to `target`.
    pub fn new(target: HertzU64) -> Self {
        Self {
            target,
            stage: RampStage::Start,
        }
    }

    pub fn target(&self) -> HertzU64 {
        self.target
    }
}

/// ## What follows a step of a [`HashFreqRamp`]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct HashFreqStep {
    /// Time to wait before the next step.
    pub delay_ms: u32,
    /// Send a new job at once: the chips now work on shorter shares of the nonces, and a core
    /// already past the end of its new share goes on through those of the other chips until its
    /// next job, both returning the same nonces.
    pub new_job: bool,
}

/// Hashes behind one count of a chip's hash counter (a nonce at difficulty 1, on average).
pub const HASHES_PER_COUNT: u64 = 1 << 32;

/// Most hash domains a chip has.
pub const MAX_HASH_DOMAINS: usize = 8;

const NONCE_BITS: u32 = u32::BITS;
const CHIP_ADDR_BITS: u32 = u8::BITS;

/// A job sent with version rolling, kept to check the nonces found for it.
#[cfg(feature = "nonce-check")]
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
struct SentJob {
    version: u32,
    prev_block_header_hash: [u8; 32],
    merkle_root: [u8; 32],
    n_bits: u32,
    n_time: u32,
}

#[derive(Debug, PartialEq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct Chain<A, U, OB, OR, D> {
    pub asic_cnt: usize,
    asic: A,
    pub asic_addr_interval: usize,
    domain_cnt: usize,
    uart: U,
    rx_buf: [u8; RX_BUF_SIZE],
    rx_free_pos: usize,
    rx_dropped: usize,
    /// Responses received while waiting for a register answer, returned first by
    /// [`Chain::poll_response`].
    #[cfg_attr(feature = "defmt", defmt(Debug2Format))]
    pending: Deque<ResponseType, PENDING_SIZE>,
    busy: OB,
    reset: OR,
    delay: D,
    job_id: u8,
    version_rolling_mask: Option<u32>,
    chip_nonce_space: usize,
    /// Hash frequency of each chip.
    chip_freqs: Vec<HertzU64, MAX_ASIC_CNT>,
    /// Hash frequency the chips' hash counting number is for, once version rolling has set it: at
    /// least the one asked of each chip. The PLL may end 0.3 % over it, within the number's margin.
    counting_freq: HertzU64,
    /// Nonces received from each chip since the last clear.
    chip_nonces: Vec<u32, MAX_ASIC_CNT>,
    /// Difficulty of the ticket mask the chips use.
    ticket_difficulty: u32,
    /// Jobs sent, by job ID.
    #[cfg(feature = "nonce-check")]
    jobs: [Option<SentJob>; 32],
    /// Nonces from each chip that do not meet the ticket mask since the last clear.
    #[cfg(feature = "nonce-check")]
    chip_hw_errors: Vec<u32, MAX_ASIC_CNT>,
}

impl<A: Asic, U: Read + ReadReady + Write + Baud, OB: OutputPin, OR: OutputPin, D: DelayNs>
    Chain<A, U, OB, OR, D>
{
    async fn send(&mut self, step: CmdDelay) -> Result<(), U::Error, OB::Error, OR::Error> {
        self.uart.write_all(&step.cmd).await.map_err(Error::Io)?;
        self.delay.delay_ms(step.delay_ms).await;
        Ok(())
    }

    /// ## Get the rolling duration
    ///
    /// Total time to roll the Nonce space and Version space (if HW version rolling is enabled) for the full chain at current Hash frequency.
    /// A new job should be sent every `rolling_duration`.
    pub fn rolling_duration(&self) -> Duration {
        let space = self.chip_nonce_space as f32
            * if let Some(mask) = self.version_rolling_mask {
                (mask.count_ones() - 1) as f32
            } else {
                1.0
            };
        Duration::from_secs_f32(space / (self.asic.hash_freq().to_raw() as f32))
    }

    /// ## Get the theoretical Hashrate in GH/s
    pub fn theoretical_hashrate_ghs(&self) -> f32 {
        (self.asic.hash_freq().to_raw() as f32 * self.asic.small_core_count() as f32
            / 1_000_000_000.0)
            * self.asic_cnt as f32
    }

    /// ## Poll for a response
    ///
    /// Read data from the UART, and store them in the internal rx buffer.
    /// If only a partial frame or nothing has been received, this function will return None.
    /// If at least a complete frame has been received, this function will return the parsed response.
    /// If more than the first frame has been received, this function will keep the extra data in the internal rx buffer.
    /// In case of receiving a Frame with bad CRC or bad Preamble, this function will drop bytes up to the next
    /// possible Preamble, count them (see [`Chain::rx_dropped_bytes`]) and return None.
    /// The responses received while a register read waited for its answer come first.
    pub async fn poll_response(
        &mut self,
    ) -> Result<Option<ResponseType>, U::Error, OB::Error, OR::Error> {
        if let Some(resp) = self.pending.pop_front() {
            return Ok(Some(resp));
        }
        self.receive().await
    }

    /// Parse the next response from the rx buffer, then read what the UART has received.
    async fn receive(&mut self) -> Result<Option<ResponseType>, U::Error, OB::Error, OR::Error> {
        let mut resp = None;
        let expected_frame_size = if self.version_rolling_mask.is_some() {
            FRAME_SIZE_VER
        } else {
            FRAME_SIZE
        };
        if self.rx_free_pos >= expected_frame_size {
            let frame = &self.rx_buf[..expected_frame_size];
            let hex = Bytes(frame);
            let (used, dropped) = match if self.version_rolling_mask.is_some() {
                Response::parse_version(
                    frame.try_into().unwrap(),
                    self.asic.core_small_core_count(),
                )
            } else {
                Response::parse(frame.try_into().unwrap(), self.asic.core_small_core_count())
            } {
                Ok(r) => {
                    resp = Some(r);
                    (expected_frame_size, 0)
                }
                Err(bm13xx_protocol::Error::InvalidCrc { expected, actual }) => {
                    let offset = self.next_preamble_offset();
                    error!(
                        "Resync Frame {} because bad CRC {:02x}!={:02x}, dropping first {} bytes",
                        hex, expected, actual, offset
                    );
                    (offset, offset)
                }
                Err(bm13xx_protocol::Error::InvalidPreamble) => {
                    let offset = self.next_preamble_offset();
                    error!(
                        "Resync Frame {} because bad preamble, dropping first {} bytes",
                        hex, offset
                    );
                    (offset, offset)
                }
                Err(bm13xx_protocol::Error::UnsupportedCoreSmallCoreCnt) => {
                    error!(
                        "Ignoring Frame {} because bad CoreSmallCoreCnt {}",
                        hex,
                        self.asic.core_small_core_count()
                    );
                    (expected_frame_size, 0)
                }
            };
            self.rx_dropped = self.rx_dropped.wrapping_add(dropped);
            if self.rx_free_pos > used {
                debug!("copy reminder {} bytes @0", self.rx_free_pos - used);
                self.rx_buf.copy_within(used..self.rx_free_pos, 0);
            }
            self.rx_free_pos -= used;
        }
        if self.uart.read_ready().map_err(Error::Io)? {
            let n = self
                .uart
                .read(self.rx_buf[self.rx_free_pos..].as_mut())
                .await
                .map_err(Error::Io)?;
            debug!("read {} bytes @{}", n, self.rx_free_pos);
            trace!("{:?}", &self.rx_buf[self.rx_free_pos..self.rx_free_pos + n]);
            self.rx_free_pos += n;
        }
        if let Some(r) = &resp {
            self.count_nonce(r);
        }
        Ok(resp)
    }

    /// Count a nonce response for the chip that found it. With the nonce check, a nonce that does
    /// not meet the ticket mask counts as a hardware error of that chip instead.
    fn count_nonce(&mut self, resp: &ResponseType) {
        let (nonce, version_rolling) = match resp {
            ResponseType::Job(j) => (j.nonce, false),
            ResponseType::JobVer(j) => (j.nonce, true),
            ResponseType::Reg(_) => return,
        };
        let Some(i) = self.asic.nonce_chip_index(
            nonce,
            version_rolling,
            self.asic_cnt,
            self.asic_addr_interval,
        ) else {
            return;
        };
        #[cfg(feature = "nonce-check")]
        if let Some(zero_bits) = self.share_zero_bits(resp) {
            if zero_bits < 32 + self.ticket_difficulty.trailing_zeros() {
                if let Some(errors) = self.chip_hw_errors.get_mut(i) {
                    *errors = errors.wrapping_add(1);
                }
                return;
            }
        }
        if let Some(count) = self.chip_nonces.get_mut(i) {
            *count = count.wrapping_add(1);
        }
    }

    /// ## Count the leading zero bits of a share's hash
    ///
    /// Rebuilds the block header of a nonce response with version rolling from the job sent with
    /// its job ID, and double-hashes it: a nonce meets the ticket mask when its hash has at least
    /// `32 + log2(ticket mask difficulty)` leading zero bits. `None` for other responses or an
    /// unknown job.
    #[cfg(feature = "nonce-check")]
    pub fn share_zero_bits(&self, resp: &ResponseType) -> Option<u32> {
        use sha2::{Digest, Sha256};

        let ResponseType::JobVer(j) = resp else {
            return None;
        };
        let job = self.jobs.get(j.job_id)?.as_ref()?;
        let mut header = [0u8; 80];
        header[0..4].copy_from_slice(&(job.version | j.version_bit).to_le_bytes());
        header[4..36].copy_from_slice(&job.prev_block_header_hash);
        header[4..36].reverse();
        header[36..68].copy_from_slice(&job.merkle_root);
        header[36..68].reverse();
        header[68..72].copy_from_slice(&job.n_time.to_le_bytes());
        header[72..76].copy_from_slice(&job.n_bits.to_le_bytes());
        header[76..80].copy_from_slice(&j.nonce.to_le_bytes());
        let hash = Sha256::digest(Sha256::digest(header));
        let mut zero_bits = 0;
        for b in hash.iter().rev() {
            zero_bits += b.leading_zeros();
            if *b != 0 {
                break;
            }
        }
        Some(zero_bits)
    }

    /// Number of bytes to drop from the rx buffer to reach the next possible Preamble after the first byte.
    fn next_preamble_offset(&self) -> usize {
        let data = &self.rx_buf[..self.rx_free_pos];
        match data[1..].windows(2).position(|w| w == [0xAA, 0x55]) {
            Some(pos) => pos + 1,
            // keep a trailing 0xAA, it can be the start of the next Preamble
            None if data.last() == Some(&0xAA) => data.len() - 1,
            None => data.len(),
        }
    }

    /// ## Get the number of bytes dropped while resyncing on the response stream
    ///
    /// Bytes are dropped when a Frame has a bad Preamble or a bad CRC.
    /// A growing count is a sign of a noisy serial line or a wrong baudrate.
    pub fn rx_dropped_bytes(&self) -> usize {
        self.rx_dropped
    }

    /// Wait for the answer of chip `chip_addr` to a read of `reg_addr`. Other responses received
    /// meanwhile, nonces included, are kept for [`Chain::poll_response`] (up to `PENDING_SIZE`;
    /// beyond, they are dropped).
    async fn wait_register(
        &mut self,
        chip_addr: u8,
        reg_addr: u8,
    ) -> Result<Option<u32>, U::Error, OB::Error, OR::Error> {
        let mut waited_ms = 0;
        while waited_ms < READ_TIMEOUT_MS {
            match self.receive().await? {
                Some(ResponseType::Reg(r))
                    if r.chip_addr == chip_addr && r.reg_addr == reg_addr =>
                {
                    return Ok(Some(r.reg_value));
                }
                Some(other) => {
                    if let Err(resp) = self.pending.push_back(other) {
                        warn!(
                            "Dropping {:?}: too many responses while waiting for a register",
                            resp
                        );
                    }
                }
                None => {
                    self.delay.delay_ms(1).await;
                    waited_ms += 1;
                }
            }
        }
        Ok(None)
    }

    /// ## Read a register of one asic
    ///
    /// Returns `None` if the asic did not answer. Other responses received meanwhile, nonces
    /// included, are kept for [`Chain::poll_response`].
    pub async fn read_register(
        &mut self,
        asic_index: usize,
        reg_addr: u8,
    ) -> Result<Option<u32>, U::Error, OB::Error, OR::Error> {
        let chip_addr = (asic_index * self.asic_addr_interval) as u8;
        let cmd = Command::read_reg(reg_addr, Destination::Chip(chip_addr));
        self.uart.write_all(&cmd).await.map_err(Error::Io)?;
        self.wait_register(chip_addr, reg_addr).await
    }

    /// ## Read the hash counter of one asic
    ///
    /// The total of the chip's hash-domain counters: one count per [`HASHES_PER_COUNT`] hashes,
    /// wrapping around, so the hashrate is the difference between two readings over the time
    /// between them. `None` if the chip has no hash counter or did not answer. Other responses
    /// received meanwhile, nonces included, are kept for [`Chain::poll_response`].
    pub async fn read_hash_counter(
        &mut self,
        asic_index: usize,
    ) -> Result<Option<u32>, U::Error, OB::Error, OR::Error> {
        let Some(reg_addr) = self.asic.hash_counter_reg() else {
            return Ok(None);
        };
        self.read_register(asic_index, reg_addr).await
    }

    /// ## Read the hash-domain counters of one asic
    ///
    /// One counter per hash domain, in domain order, each counting one per [`HASHES_PER_COUNT`]
    /// hashes of its domain and wrapping around. Empty if the chip has none, `None` if it did not
    /// answer every read. Other responses received meanwhile, nonces included, are kept for
    /// [`Chain::poll_response`].
    pub async fn read_hash_domain_counters(
        &mut self,
        asic_index: usize,
    ) -> Result<Option<Vec<u32, MAX_HASH_DOMAINS>>, U::Error, OB::Error, OR::Error> {
        let mut values = Vec::new();
        for &reg_addr in self.asic.hash_domain_counter_regs() {
            match self.read_register(asic_index, reg_addr).await? {
                Some(value) => {
                    let _ = values.push(value);
                }
                None => return Ok(None),
            }
        }
        Ok(Some(values))
    }

    /// ## Let the cores of every asic return the reads of their registers, or stop them
    ///
    /// Sets (or clears) the bits of [`Asic::core_read_gate`] in each chip's register, read first,
    /// which [`Chain::read_core_register`] needs. Returns true, without a write, when the cores
    /// return them without any bit, and false when the chips' bits are not known or a chip did not
    /// answer.
    pub async fn enable_core_reads(
        &mut self,
        enable: bool,
    ) -> Result<bool, U::Error, OB::Error, OR::Error> {
        let Some((reg_addr, bits)) = self.asic.core_read_gate() else {
            return Ok(false);
        };
        if bits == 0 {
            return Ok(true);
        }
        for asic_index in 0..self.asic_cnt {
            let Some(value) = self.read_register(asic_index, reg_addr).await? else {
                return Ok(false);
            };
            let value = if enable { value | bits } else { value & !bits };
            let chip_addr = (asic_index * self.asic_addr_interval) as u8;
            let cmd = Command::write_reg(reg_addr, value, Destination::Chip(chip_addr));
            self.uart.write_all(&cmd).await.map_err(Error::Io)?;
        }
        Ok(true)
    }

    /// ## Read a core register of the cores of one asic
    ///
    /// Reads `core_reg` (its value in the read's value field) on every core of the chip (`core`
    /// `None`), each answering in turn, or on core `core` alone, once
    /// [`Chain::enable_core_reads`] has let them. Each answer's 16-bit value goes to
    /// `values[core]` (cores beyond `values` are only counted). Returns how many cores answered.
    /// Other responses received meanwhile, nonces included, are kept for
    /// [`Chain::poll_response`].
    pub async fn read_core_register(
        &mut self,
        asic_index: usize,
        core: Option<u16>,
        core_reg: impl CoreRegister,
        values: &mut [Option<u16>],
    ) -> Result<usize, U::Error, OB::Error, OR::Error> {
        self.read_core_answers(asic_index, core, core_reg, |core, data| {
            if let Some(value) = values.get_mut(usize::from(core)) {
                *value = Some(data);
            }
        })
        .await
    }

    /// Reads `core_reg` on the cores of one asic as [`Chain::read_core_register`] does, giving
    /// each answer's core and value to `answer`.
    async fn read_core_answers(
        &mut self,
        asic_index: usize,
        core: Option<u16>,
        core_reg: impl CoreRegister,
        mut answer: impl FnMut(u16, u16),
    ) -> Result<usize, U::Error, OB::Error, OR::Error> {
        let chip_addr = (asic_index * self.asic_addr_interval) as u8;
        let (control, expected) = match core {
            Some(core) => (CoreRegisterControl::read_one_core_reg(core, core_reg), 1),
            None => (
                CoreRegisterControl::read_core_reg(0, core_reg),
                self.asic.core_count(),
            ),
        };
        let cmd = Command::write_reg(
            CoreRegisterControl::ADDR,
            control,
            Destination::Chip(chip_addr),
        );
        self.uart.write_all(&cmd).await.map_err(Error::Io)?;
        let mut answered = 0;
        let mut quiet_us = 0;
        while answered < expected {
            match self.receive().await? {
                Some(ResponseType::Reg(r))
                    if r.chip_addr == chip_addr && r.reg_addr == CoreRegisterValueV2::ADDR =>
                {
                    let value = CoreRegisterValueV2(r.reg_value);
                    answer(value.core_id(), value.data());
                    answered += 1;
                    quiet_us = 0;
                }
                Some(other) => {
                    if let Err(resp) = self.pending.push_back(other) {
                        warn!(
                            "Dropping {:?}: too many responses while reading core registers",
                            resp
                        );
                    }
                }
                None => {
                    let limit = if answered == 0 {
                        CORE_READ_TIMEOUT_US
                    } else {
                        CORE_READ_GAP_US
                    };
                    if quiet_us >= limit {
                        break;
                    }
                    self.delay.delay_us(CORE_READ_POLL_US).await;
                    quiet_us += CORE_READ_POLL_US;
                }
            }
        }
        Ok(answered)
    }

    /// ## Write a core register of the cores of one asic
    ///
    /// Writes `core_reg` to every core of the chip (`core` `None`) or to core `core` alone. The
    /// write to one core sets, for example, a core's `CLOCK_SELECT_CTRL`; the chip's
    /// `AUTO_WORK_CFG` puts its own `CLK_SEL` back on every core while its `CLK_SEL` enable is set.
    pub async fn write_core_register(
        &mut self,
        asic_index: usize,
        core: Option<u16>,
        core_reg: impl CoreRegister,
    ) -> Result<(), U::Error, OB::Error, OR::Error> {
        let chip_addr = (asic_index * self.asic_addr_interval) as u8;
        let control = match core {
            Some(core) => CoreRegisterControl::write_one_core_reg(core, core_reg),
            None => CoreRegisterControl::write_core_reg(0, core_reg),
        };
        let cmd = Command::write_reg(
            CoreRegisterControl::ADDR,
            control,
            Destination::Chip(chip_addr),
        );
        self.uart.write_all(&cmd).await.map_err(Error::Io)
    }

    /// ## Get whether the cores of one asic answer
    ///
    /// Reads a register of its core 0, a second time without an answer to the first read. After a
    /// reset an asic may answer the reads of its own registers and its cores none: ask it of each
    /// asic once [`Chain::reset_all_cores`] has released the cores. Needs
    /// [`Chain::enable_core_reads`].
    ///
    /// ### Errors
    ///
    /// - I/O error
    /// - Unsupported: how the cores of the chip answer is not known
    pub async fn cores_answer(
        &mut self,
        asic_index: usize,
    ) -> Result<bool, U::Error, OB::Error, OR::Error> {
        if self.asic.core_read_gate().is_none() {
            return Err(Error::Unsupported);
        }
        for _ in 0..2 {
            let answered = self
                .read_core_answers(asic_index, Some(0), ClockDelayCtrlV2(0), |_, _| {})
                .await?;
            if answered != 0 {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// ## Measure the hash clock of each core of one asic
    ///
    /// Starts every core's hash clock counter (`HASH_CLOCK_CTRL` = 1), reads it
    /// (`HASH_CLOCK_COUNTER`), and stops it again; [`Asic::core_hash_clock_freq`] gives each
    /// core's frequency, in `freqs[core]`. Needs [`Chain::enable_core_reads`]. Returns how many
    /// cores answered.
    pub async fn read_core_hash_clocks(
        &mut self,
        asic_index: usize,
        freqs: &mut [Option<HertzU64>],
    ) -> Result<usize, U::Error, OB::Error, OR::Error> {
        self.write_core_register(asic_index, None, HashClockCtrlV2(1))
            .await?;
        self.delay.delay_ms(CORE_MEASURE_DELAY_MS).await;
        freqs.fill(None);
        // the counts first, each made a frequency once the chip model is free again
        let answered = self
            .read_core_answers(asic_index, None, HashClockCounterV2(0), |core, count| {
                if let Some(freq) = freqs.get_mut(usize::from(core)) {
                    *freq = Some(HertzU64::Hz(u64::from(count)));
                }
            })
            .await?;
        self.write_core_register(asic_index, None, HashClockCtrlV2(0))
            .await?;
        for freq in freqs.iter_mut() {
            *freq = freq.and_then(|count| self.asic.core_hash_clock_freq(count.to_Hz() as u16));
        }
        Ok(answered)
    }

    /// ## Read a process monitor of each core of one asic
    ///
    /// Starts monitor `pm_sel` of every core (`PROCESS_MONITOR_CTRL`), reads its count
    /// (`PROCESS_MONITOR_DATA`) into `values[core]`, and stops it again. Needs
    /// [`Chain::enable_core_reads`]. Returns how many cores answered.
    pub async fn read_core_process_monitors(
        &mut self,
        asic_index: usize,
        pm_sel: ProcessMonitorSelect,
        values: &mut [Option<u16>],
    ) -> Result<usize, U::Error, OB::Error, OR::Error> {
        self.write_core_register(
            asic_index,
            None,
            ProcessMonitorCtrlV2(ProcessMonitorCtrlV2::start(pm_sel)),
        )
        .await?;
        self.delay.delay_ms(CORE_MEASURE_DELAY_MS).await;
        let answered = self
            .read_core_register(asic_index, None, ProcessMonitorDataV2::of(pm_sel), values)
            .await?;
        self.write_core_register(asic_index, None, ProcessMonitorCtrlV2(0))
            .await?;
        Ok(answered)
    }

    /// ## Read the gold ticket count of each core of one asic
    ///
    /// Each core's hits at difficulty 1 (`GOLD_TICKET_CNT`) into `values[core]`, those that fail
    /// the chip's check included and whatever the ticket mask: less the core's nonces received
    /// ([`Asic::nonce_core`]), its errors. Needs [`Chain::enable_core_reads`]. Returns how many
    /// cores answered.
    pub async fn read_core_gold_tickets(
        &mut self,
        asic_index: usize,
        values: &mut [Option<u16>],
    ) -> Result<usize, U::Error, OB::Error, OR::Error> {
        self.read_core_register(asic_index, None, GoldTicketCnt(0), values)
            .await
    }

    /// ## Read the hash clock of one asic
    ///
    /// The chip counts its hash clock cycles during 256 cycles of its input clock: the frequency
    /// it really runs at. `None` if the asic did not answer or has no count ready.
    pub async fn read_chip_hash_clock(
        &mut self,
        asic_index: usize,
    ) -> Result<Option<HertzU64>, U::Error, OB::Error, OR::Error> {
        let input_clock_freq = self.asic.input_clock_freq();
        Ok(self
            .read_register(asic_index, OrderedClockMonitor::ADDR)
            .await?
            .map(OrderedClockMonitor)
            .filter(|m| m.data_ready())
            .map(|m| m.hash_freq(input_clock_freq)))
    }

    /// ## Read whether the hash PLL of one asic is locked
    ///
    /// The chip sets `PLL0Parameter` bit 31 once its PLL has locked. `None` if the asic did not
    /// answer.
    pub async fn read_chip_pll_locked(
        &mut self,
        asic_index: usize,
    ) -> Result<Option<bool>, U::Error, OB::Error, OR::Error> {
        Ok(self
            .read_register(asic_index, PLL0Parameter::ADDR)
            .await?
            .map(|v| v & 0x8000_0000 != 0))
    }

    /// ## Run the next step of a sensor reading
    ///
    /// Sends one command, or reads one register, with the delay that follows it. Returns `None`
    /// while the reading goes on, then `Some` of its value once it is over: `Some(None)` if the asic
    /// has no such reading or did not answer every read. Responses received while waiting for a
    /// register, nonces included, are kept for [`Chain::poll_response`].
    ///
    /// ### Example
    /// ```ignore
    /// let mut read = SensorRead::new(0, Sensor::DieTemp);
    /// let celsius = loop {
    ///     if let Some(value) = chain.sensor_step(&mut read).await? {
    ///         break value;
    ///     }
    ///     // the chain's other work: send the jobs, read the nonces
    ///     while let Some(resp) = chain.poll_response().await? { /* … */ }
    /// };
    /// ```
    pub async fn sensor_step(
        &mut self,
        read: &mut SensorRead,
    ) -> Result<Option<Option<f32>>, U::Error, OB::Error, OR::Error> {
        let chip_addr = (read.asic_index * self.asic_addr_interval) as u8;
        let dest = Destination::Chip(chip_addr);
        let step = match read.sensor {
            Sensor::DieTemp => self.asic.die_temp_next(dest),
            Sensor::SupplyVoltage(channel) => self.asic.supply_voltage_next(dest, channel),
        };
        match step {
            Some(SensorStep::Write(cmd)) => self.send(cmd).await?,
            Some(SensorStep::Read { reg_addr, delay_ms }) => {
                let cmd = Command::read_reg(reg_addr, dest);
                self.uart.write_all(&cmd).await.map_err(Error::Io)?;
                self.delay.delay_ms(delay_ms).await;
                match self.wait_register(chip_addr, reg_addr).await? {
                    Some(value) => {
                        let _ = read.samples.push(value);
                    }
                    None => read.answered = false,
                }
            }
            None => {
                let value = if read.answered {
                    match read.sensor {
                        Sensor::DieTemp => self.asic.die_temp_celsius(&read.samples),
                        Sensor::SupplyVoltage(channel) => {
                            self.asic.supply_voltage_mv(channel, &read.samples)
                        }
                    }
                } else {
                    None
                };
                return Ok(Some(value));
            }
        }
        Ok(None)
    }

    /// Runs a sensor reading to its end.
    async fn read_sensor(
        &mut self,
        mut read: SensorRead,
    ) -> Result<Option<f32>, U::Error, OB::Error, OR::Error> {
        loop {
            if let Some(value) = self.sensor_step(&mut read).await? {
                return Ok(value);
            }
        }
    }

    /// ## Enable the I2C master of one asic
    ///
    /// Routes the chip's I2C master to its pins, to reach the I2C devices behind it (temperature
    /// sensors) with [`Chain::chip_i2c_read`] and [`Chain::chip_i2c_write`].
    ///
    /// ### Errors
    ///
    /// - I/O error
    /// - Unsupported: the chip has no I2C master
    pub async fn enable_chip_i2c(
        &mut self,
        asic_index: usize,
    ) -> Result<(), U::Error, OB::Error, OR::Error> {
        let dest = Destination::Chip((asic_index * self.asic_addr_interval) as u8);
        let mut sent = false;
        while let Some(step) = self.asic.i2c_master_enable_next(dest) {
            self.send(step).await?;
            sent = true;
        }
        if sent {
            Ok(())
        } else {
            Err(Error::Unsupported)
        }
    }

    /// Run one I2C transaction through the I2C master of one asic: write `I2CControl`, then read it
    /// until the transaction is no longer busy. `None` if the asic did not answer or stayed busy.
    async fn i2c_transaction(
        &mut self,
        asic_index: usize,
        ctrl: I2CControl,
    ) -> Result<Option<I2CControl>, U::Error, OB::Error, OR::Error> {
        let dest = Destination::Chip((asic_index * self.asic_addr_interval) as u8);
        let cmd = Command::write_reg(I2CControl::ADDR, ctrl.0, dest);
        self.uart.write_all(&cmd).await.map_err(Error::Io)?;
        for _ in 0..I2C_POLLS {
            self.delay.delay_ms(1).await;
            match self.read_register(asic_index, I2CControl::ADDR).await? {
                None => return Ok(None),
                Some(v) if !I2CControl(v).busy() => return Ok(Some(I2CControl(v))),
                Some(_) => {}
            }
        }
        Ok(None)
    }

    /// ## Read a register of an I2C device behind one asic
    ///
    /// `i2c_addr` is the device's 7-bit address. Returns `None` if the transaction did not
    /// complete. Enable the asic's I2C master first ([`Chain::enable_chip_i2c`]).
    pub async fn chip_i2c_read(
        &mut self,
        asic_index: usize,
        i2c_addr: u8,
        reg: u8,
    ) -> Result<Option<u8>, U::Error, OB::Error, OR::Error> {
        Ok(self
            .i2c_transaction(asic_index, I2CControl::read(i2c_addr, reg))
            .await?
            .filter(|ctrl| ctrl.reg_addr() == reg)
            .map(|ctrl| ctrl.reg_val()))
    }

    /// ## Write a register of an I2C device behind one asic
    ///
    /// `i2c_addr` is the device's 7-bit address. Returns whether the transaction completed.
    /// Enable the asic's I2C master first ([`Chain::enable_chip_i2c`]).
    pub async fn chip_i2c_write(
        &mut self,
        asic_index: usize,
        i2c_addr: u8,
        reg: u8,
        val: u8,
    ) -> Result<bool, U::Error, OB::Error, OR::Error> {
        Ok(self
            .i2c_transaction(asic_index, I2CControl::write(i2c_addr, reg, val))
            .await?
            .is_some())
    }

    /// ## Check that each chip finds the known nonces of its share
    ///
    /// Sends each header of `vectors` as a job and waits up to `timeout_ms` for its nonce. The chip
    /// expected to find it is the one its nonce belongs to; headers whose nonce belongs to no chip
    /// are skipped. The chips must be hashing: initialized, at their hash frequency, with the
    /// nonce range split and version rolling enabled where they use them. Other responses
    /// received meanwhile are dropped.
    pub async fn known_nonce_test(
        &mut self,
        vectors: &[KnownNonce],
        timeout_ms: u32,
    ) -> Result<KnownNonceReport, U::Error, OB::Error, OR::Error> {
        let mut report = KnownNonceReport {
            expected: (0..self.asic_cnt.min(MAX_ASIC_CNT)).map(|_| 0).collect(),
            found: (0..self.asic_cnt.min(MAX_ASIC_CNT)).map(|_| 0).collect(),
            skipped: 0,
        };
        let version_rolling = self.version_rolling_mask.is_some();
        for v in vectors {
            let Some(chip) = self
                .asic
                .nonce_chip_index(
                    v.nonce,
                    version_rolling,
                    self.asic_cnt,
                    self.asic_addr_interval,
                )
                .filter(|&i| i < report.expected.len())
            else {
                report.skipped += 1;
                continue;
            };
            report.expected[chip] += 1;
            self.send_job(
                v.version,
                v.prev_block_header_hash,
                v.merkle_root,
                v.n_bits,
                v.n_time,
            )
            .await?;
            let mut waited_ms = 0;
            while waited_ms < timeout_ms {
                match self.poll_response().await? {
                    Some(ResponseType::JobVer(j)) if j.nonce == v.nonce => {
                        report.found[chip] += 1;
                        break;
                    }
                    Some(ResponseType::Job(j)) if j.nonce == v.nonce => {
                        report.found[chip] += 1;
                        break;
                    }
                    Some(_) => {}
                    None => {
                        self.delay.delay_ms(1).await;
                        waited_ms += 1;
                    }
                }
            }
        }
        Ok(report)
    }

    /// ## Read the die temperature of one asic, in °C
    ///
    /// Returns `None` if the asic has no die temperature reading or did not answer. Other
    /// responses received meanwhile, nonces included, are kept for [`Chain::poll_response`], up
    /// to `PENDING_SIZE`: while hashing, run the reading with [`Chain::sensor_step`] instead.
    pub async fn read_die_temp(
        &mut self,
        asic_index: usize,
    ) -> Result<Option<f32>, U::Error, OB::Error, OR::Error> {
        self.read_sensor(SensorRead::new(asic_index, Sensor::DieTemp))
            .await
    }

    /// ## Read a supply voltage of one asic, in mV
    ///
    /// `channel` is one of the chip's sense channels (0 to 3). Returns `None` if the asic has no
    /// such reading or did not answer. Other responses received meanwhile, nonces included, are
    /// kept for [`Chain::poll_response`].
    pub async fn read_chip_supply_voltage(
        &mut self,
        asic_index: usize,
        channel: u8,
    ) -> Result<Option<f32>, U::Error, OB::Error, OR::Error> {
        self.read_sensor(SensorRead::new(asic_index, Sensor::SupplyVoltage(channel)))
            .await
    }

    /// ## Enumerate all asics on the chain
    ///
    /// Sets the `asic_addr_interval` to the largest power of two that fits all the asics enumerated
    /// in the 8-bit chip address space, as the stock firmware does (2 for 65 to 128 asics).
    ///
    /// ### Errors
    ///
    /// - I/O error
    /// - Gpio error
    /// - Unexpected response
    /// - Bad register response
    /// - Unexpected asic
    /// - Protocol error
    /// - Empty chain
    pub async fn enumerate(
        asic: A,
        uart: U,
        busy: OB,
        reset: OR,
        delay: D,
    ) -> Result<Self, U::Error, OB::Error, OR::Error> {
        let mut chain = Chain::<A, U, OB, OR, D> {
            asic_cnt: 0,
            asic,
            asic_addr_interval: 0,
            domain_cnt: 1,
            uart,
            rx_buf: [0; RX_BUF_SIZE],
            rx_free_pos: 0,
            rx_dropped: 0,
            pending: Deque::new(),
            busy,
            reset,
            delay,
            job_id: 0,
            version_rolling_mask: None,
            chip_nonce_space: 0,
            chip_freqs: Vec::new(),
            counting_freq: HertzU64::Hz(0),
            chip_nonces: Vec::new(),
            ticket_difficulty: 1,
            #[cfg(feature = "nonce-check")]
            jobs: [None; 32],
            #[cfg(feature = "nonce-check")]
            chip_hw_errors: Vec::new(),
        };

        chain.reset.set_high().map_err(Error::Reset)?;
        chain.delay.delay_ms(10).await;
        chain.busy.set_low().map_err(Error::Busy)?;
        let cmd = Command::read_reg(ChipIdentification::ADDR, Destination::All);
        chain.uart.write_all(&cmd).await.map_err(Error::Io)?;

        let mut asic_cnt = 0;
        // `poll_response` can return None while replies are still coming, so only stop once
        // no reply has come for `ENUM_QUIET_MS`.
        let mut quiet_ms = 0;
        while quiet_ms < ENUM_QUIET_MS {
            chain.delay.delay_ms(10).await;
            quiet_ms += 10;
            if let Some(resp) = chain.poll_response().await? {
                quiet_ms = 0;
                if let ResponseType::Reg(reg_resp) = resp {
                    if reg_resp.chip_addr != 0 || reg_resp.reg_addr != ChipIdentification::ADDR {
                        warn!("reg_resp: {:#?}, {}", reg_resp, ChipIdentification::ADDR);
                        return Err(Error::BadRegisterResponse { reg_resp });
                    }
                    let chip_ident = ChipIdentification(reg_resp.reg_value);
                    if chain.asic.chip_id_matches(chip_ident.chip_id()) {
                        asic_cnt += 1;
                    } else {
                        // Heterogeneous chain is forbidden
                        return Err(Error::UnexpectedAsic { chip_ident });
                    }
                } else {
                    return Err(Error::UnexpectedResponse { resp });
                };
            }
        }
        if asic_cnt == 0 {
            return Err(Error::EmptyChain);
        }
        debug!("Enumerated {} asics", asic_cnt);
        chain.asic_addr_interval =
            (1 << (256usize / asic_cnt).max(1).ilog2()).min(chain.asic.max_addr_interval());
        chain.asic_cnt = asic_cnt;
        let freq = chain.asic.hash_freq();
        chain.chip_freqs = (0..asic_cnt).map(|_| freq).collect();
        chain.chip_nonces = (0..asic_cnt).map(|_| 0).collect();
        #[cfg(feature = "nonce-check")]
        {
            chain.chip_hw_errors = (0..asic_cnt).map(|_| 0).collect();
        }
        chain.chip_nonce_space = chain.asic_addr_interval
            << (NONCE_BITS
                - (chain.asic.core_count().next_power_of_two().ilog2())
                - (chain
                    .asic
                    .core_small_core_count()
                    .next_power_of_two()
                    .ilog2())
                - CHIP_ADDR_BITS);
        // TODO: try to determine domain_cnt according to known topologies
        chain.delay.delay_ms(50).await;
        let core_reset = chain.asic.core_reset_at_enumeration();
        if core_reset {
            chain.delay.delay_ms(100).await;
            while let Some(step) = chain.asic.reset_core_next(Destination::All) {
                chain.send(step).await?;
            }
        }
        let cmd = Command::chain_inactive();
        chain.uart.write_all(&cmd).await.map_err(Error::Io)?;
        if !core_reset {
            chain.delay.delay_ms(2).await;
            chain.uart.write_all(&cmd).await.map_err(Error::Io)?;
            chain.delay.delay_ms(2).await;
            chain.uart.write_all(&cmd).await.map_err(Error::Io)?;
        }
        chain.delay.delay_ms(30).await;
        for i in 0..asic_cnt {
            let cmd = Command::set_chip_addr((i * chain.asic_addr_interval) as u8);
            chain.uart.write_all(&cmd).await.map_err(Error::Io)?;
            chain.delay.delay_ms(10).await;
        }
        chain.delay.delay_ms(100).await;
        Ok(chain)
    }

    /// ## Set the number of domains in the chain
    ///
    /// In case we enumarted an unknown topology (custom HB?), this function is mandatory to set the number of domains.
    pub fn set_domain_cnt(&mut self, domain_cnt: usize) {
        self.domain_cnt = domain_cnt;
    }

    /// ## Reset all asics on the chain
    ///
    /// Act on the physical NRST signal propagating through the chain.
    /// A new chain enumeration is required to release the NRST signal.
    /// The serial interface is set back to 115200 baud, the chips' default after a reset.
    pub async fn reset(&mut self) -> Result<(), U::Error, OB::Error, OR::Error> {
        self.reset.set_low().map_err(Error::Reset)?;
        self.asic.reset();
        let freq = self.asic.hash_freq();
        self.chip_freqs.iter_mut().for_each(|f| *f = freq);
        self.clear_chip_nonce_counts();
        self.ticket_difficulty = 1;
        self.uart.set_baudrate(115_200);
        Ok(())
    }

    /// ## Initialize all asics on the chain
    ///
    /// Will launch the sequence of initialization steps according to the ASIC detected during enumeration.
    pub async fn init(&mut self, difficulty: u32) -> Result<(), U::Error, OB::Error, OR::Error> {
        while let Some(step) = self.asic.init_next(difficulty) {
            self.send(step).await?;
        }
        // the ticket mask keeps the largest power of two not above the difficulty
        self.ticket_difficulty = 1 << (31 - difficulty.max(1).leading_zeros());
        self.delay.delay_ms(100).await;
        Ok(())
    }

    /// ## Change the baudrate used by the chain to communicate
    pub async fn change_baudrate(
        &mut self,
        baudrate: u32,
    ) -> Result<(), U::Error, OB::Error, OR::Error> {
        while let Some(step) = self.asic.set_baudrate_next(
            baudrate,
            self.domain_cnt,
            self.asic_cnt / self.domain_cnt,
            self.asic_addr_interval,
        ) {
            self.send(step).await?;
        }
        self.delay.delay_ms(50).await;
        self.uart.set_baudrate(baudrate);
        self.delay.delay_ms(50).await;
        Ok(())
    }

    /// ## Reset all cores of all chip in the chain
    pub async fn reset_all_cores(&mut self) -> Result<(), U::Error, OB::Error, OR::Error> {
        for asic_i in 0..self.asic_cnt {
            while let Some(step) = self
                .asic
                .reset_core_next(Destination::Chip((asic_i * self.asic_addr_interval) as u8))
            {
                self.send(step).await?;
            }
        }
        self.delay.delay_ms(100).await;
        Ok(())
    }

    /// ## Set the SHA Hashing Frequency
    ///
    /// Will launch the sequence of frequencies ramp-up. No job is sent before its end: to change
    /// the frequency of a chain that mines, use [`Chain::hash_freq_step`].
    pub async fn set_hash_freq(
        &mut self,
        freq: HertzU64,
    ) -> Result<(), U::Error, OB::Error, OR::Error> {
        let mut ramp = HashFreqRamp::new(freq);
        while let Some(step) = self.hash_freq_step(&mut ramp).await? {
            self.delay.delay_ms(step.delay_ms).await;
        }
        self.delay.delay_ms(100).await;
        Ok(())
    }

    /// ## Run the next step of a hash frequency change
    ///
    /// Sends one command and returns what must follow it, `None` once the change is over. With
    /// version rolling enabled, the share of the nonces each core works on follows the frequency:
    /// it gets shorter before the chips go faster, and longer once they are slower.
    ///
    /// ### Example
    /// ```ignore
    /// let mut ramp = HashFreqRamp::new(HertzU64::MHz(525));
    /// while let Some(step) = chain.hash_freq_step(&mut ramp).await? {
    ///     if step.new_job {
    ///         chain.send_job(/* … */).await?;
    ///     }
    ///     // for `step.delay_ms`, the chain's other work: send the jobs, read the nonces
    /// }
    /// ```
    pub async fn hash_freq_step(
        &mut self,
        ramp: &mut HashFreqRamp,
    ) -> Result<Option<HashFreqStep>, U::Error, OB::Error, OR::Error> {
        if ramp.stage == RampStage::Start {
            let faster = ramp.target > self.counting_freq;
            let written = faster && self.set_hash_counting(ramp.target).await?;
            ramp.stage = RampStage::Counting;
            if written {
                return Ok(Some(HashFreqStep {
                    delay_ms: 0,
                    new_job: true,
                }));
            }
        }
        if ramp.stage != RampStage::End {
            let mut step = self.asic.set_hash_freq_next(ramp.target);
            if step.is_none() && ramp.stage == RampStage::Counting {
                // the end of a change given up after its last write, not of this one
                step = self.asic.set_hash_freq_next(ramp.target);
            }
            if let Some(step) = step {
                self.uart.write_all(&step.cmd).await.map_err(Error::Io)?;
                ramp.stage = RampStage::Moving;
                let freq = self.asic.hash_freq();
                self.chip_freqs.iter_mut().for_each(|f| *f = freq);
                return Ok(Some(HashFreqStep {
                    delay_ms: step.delay_ms,
                    new_job: false,
                }));
            }
            let freq = self.asic.hash_freq();
            let slower = freq < self.counting_freq;
            let written = slower && self.set_hash_counting(freq).await?;
            ramp.stage = RampStage::End;
            if written {
                return Ok(Some(HashFreqStep {
                    delay_ms: 0,
                    new_job: false,
                }));
            }
        }
        Ok(None)
    }

    /// Writes the hash counting number of chips at `freq` to every asic, once version rolling has
    /// set one. Returns whether it was written.
    async fn set_hash_counting(
        &mut self,
        freq: HertzU64,
    ) -> Result<bool, U::Error, OB::Error, OR::Error> {
        let mut written = false;
        if self.version_rolling_mask.is_some() {
            while let Some(step) =
                self.asic
                    .set_hash_counting_next(freq, self.asic_cnt, self.asic_addr_interval)
            {
                self.send(step).await?;
                written = true;
            }
            self.counting_freq = freq;
        }
        Ok(written)
    }

    /// Frequency of the fastest asic.
    fn top_chip_freq(&self) -> HertzU64 {
        self.chip_freqs
            .iter()
            .copied()
            .max()
            .unwrap_or_else(|| self.asic.hash_freq())
    }

    /// ## Get the difficulty of a share from its nonce response
    ///
    /// A nonce response with version rolling tells how many zero bits the share's hash has beyond
    /// those of the ticket mask: the share's difficulty is at least the ticket mask difficulty
    /// times `2^extra_zero_bits`, and less than twice that. `None` for other responses.
    pub fn share_difficulty(&self, resp: &ResponseType) -> Option<u64> {
        match resp {
            ResponseType::JobVer(j) => Some(
                ((self.ticket_difficulty as u128) << j.extra_zero_bits.min(64))
                    .min(u64::MAX as u128) as u64,
            ),
            _ => None,
        }
    }

    /// ## Get the model of the chips
    ///
    /// It follows what the chain writes to them, which some conversions depend on
    /// ([`Asic::core_hash_clock_freq`]): a new instance only knows their reset values.
    pub fn asic(&self) -> &A {
        &self.asic
    }

    /// ## Get the hash frequency of each chip
    ///
    /// In chain order. [`Chain::set_hash_freq`] sets them all, [`Chain::set_chip_hash_freqs`] one by
    /// one.
    pub fn chip_hash_freqs(&self) -> &[HertzU64] {
        &self.chip_freqs
    }

    /// ## Set the hash frequency of each chip
    ///
    /// Moves each chip towards its target in `targets` (in chain order) by steps of `step`, one
    /// chip per voltage domain at a time: in each pass, the first chip of each domain that is not
    /// at its target moves one step, then the chain waits `pass_delay_ms`. Passes go on until every
    /// chip is at its target. The domains are the chips split into equal groups along the chain
    /// (see [`Chain::set_domain_cnt`]), so the current drawn by each domain changes little at a time.
    ///
    /// With version rolling enabled, the share of the nonces each core works on follows the fastest
    /// chip. When it gets shorter, a chain that mines may return some nonces twice until its next
    /// job.
    ///
    /// ### Errors
    ///
    /// - I/O error
    /// - Unsupported: the chip cannot be set alone
    pub async fn set_chip_hash_freqs(
        &mut self,
        targets: &[HertzU64],
        step: HertzU64,
        pass_delay_ms: u32,
    ) -> Result<(), U::Error, OB::Error, OR::Error> {
        let cnt = self.asic_cnt.min(targets.len()).min(self.chip_freqs.len());
        if cnt == 0 {
            return Ok(());
        }
        let domain_cnt = self.domain_cnt.clamp(1, cnt);
        let domain_asic_cnt = cnt.div_ceil(domain_cnt);
        if let Some(&top) = targets[..cnt].iter().max() {
            if top > self.counting_freq {
                self.set_hash_counting(top).await?;
            }
        }
        loop {
            let mut moved = false;
            for domain in 0..domain_cnt {
                let start = domain * domain_asic_cnt;
                let end = (start + domain_asic_cnt).min(cnt);
                let Some(i) = (start..end).find(|&i| self.chip_freqs[i] != targets[i]) else {
                    continue;
                };
                let (current, target) = (self.chip_freqs[i], targets[i]);
                let freq = if target > current + step {
                    current + step
                } else if current > target + step {
                    current - step
                } else {
                    target
                };
                let dest = Destination::Chip((i * self.asic_addr_interval) as u8);
                let mut sent = false;
                while let Some(cmd) = self.asic.set_chip_hash_freq_next(dest, freq) {
                    self.send(cmd).await?;
                    sent = true;
                }
                if !sent {
                    return Err(Error::Unsupported);
                }
                self.chip_freqs[i] = freq;
                moved = true;
            }
            if !moved {
                let top = self.top_chip_freq();
                if top < self.counting_freq {
                    self.set_hash_counting(top).await?;
                }
                return Ok(());
            }
            self.delay.delay_ms(pass_delay_ms).await;
        }
    }

    /// ## Get the nonces received from each chip since the last clear
    ///
    /// In chain order, counted by [`Chain::poll_response`] when the nonce tells which chip found it.
    pub fn chip_nonce_counts(&self) -> &[u32] {
        &self.chip_nonces
    }

    /// ## Clear the nonce count of each chip
    pub fn clear_chip_nonce_counts(&mut self) {
        self.chip_nonces.iter_mut().for_each(|c| *c = 0);
        #[cfg(feature = "nonce-check")]
        self.chip_hw_errors.iter_mut().for_each(|c| *c = 0);
    }

    /// ## Get the nonces from each chip that did not meet the ticket mask since the last clear
    ///
    /// In chain order: the hardware errors found by checking each nonce of a job sent with version
    /// rolling (see [`Chain::share_zero_bits`]).
    #[cfg(feature = "nonce-check")]
    pub fn chip_hw_error_counts(&self) -> &[u32] {
        &self.chip_hw_errors
    }

    /// ## Get the chips that returned no nonce while some were expected
    ///
    /// In chain order: the chips with no nonce counted since the last clear although at least
    /// `min_expected` nonces were expected from them in `duration`.
    pub fn silent_chips(
        &self,
        duration: Duration,
        min_expected: f32,
    ) -> impl Iterator<Item = usize> + '_ {
        self.chip_nonces
            .iter()
            .enumerate()
            .filter(move |(i, &count)| {
                count == 0 && self.expected_chip_nonces(*i, duration) >= min_expected
            })
            .map(|(i, _)| i)
    }

    /// ## Reset the cores of one asic
    ///
    /// The per-chip core reset of the chip, as during the init, for a chip that stopped returning
    /// nonces (see [`Chain::silent_chips`]).
    pub async fn reset_chip_cores(
        &mut self,
        asic_index: usize,
    ) -> Result<(), U::Error, OB::Error, OR::Error> {
        let dest = Destination::Chip((asic_index * self.asic_addr_interval) as u8);
        while let Some(step) = self.asic.reset_core_next(dest) {
            self.send(step).await?;
        }
        Ok(())
    }

    /// ## Get the number of nonces expected from one chip in `duration`
    ///
    /// `f × small cores × t / (2^32 × d)`, with `f` the chip's hash frequency and `d` the ticket
    /// mask difficulty set by [`Chain::init`].
    pub fn expected_chip_nonces(&self, asic_index: usize, duration: Duration) -> f32 {
        let freq = self
            .chip_freqs
            .get(asic_index)
            .map_or(0.0, |f| f.to_raw() as f32);
        freq * self.asic.small_core_count() as f32 * duration.as_secs_f32()
            / (4_294_967_296.0 * self.ticket_difficulty as f32)
    }

    /// ## Split some Nonce space between chips
    pub async fn split_nonce_between_chips(
        &mut self,
    ) -> Result<(), U::Error, OB::Error, OR::Error> {
        while let Some(step) = self
            .asic
            .split_nonce_between_chips_next(self.asic_cnt, self.asic_addr_interval)
        {
            self.send(step).await?;
        }
        self.chip_nonce_space = self.asic.cno_interval()
            << (NONCE_BITS
                - (self.asic.core_count().next_power_of_two().ilog2())
                - if self.version_rolling_mask.is_none() {
                    0
                } else {
                    self.asic
                        .core_small_core_count()
                        .next_power_of_two()
                        .ilog2()
                }
                - self.asic.cno_bits());
        Ok(())
    }

    /// ## Enable Version Rolling in chips
    ///
    /// Enable Hardware Version Rolling with the given version mask.
    pub async fn enable_version_rolling(
        &mut self,
        mask: u32,
    ) -> Result<(), U::Error, OB::Error, OR::Error> {
        if self.version_rolling_mask.is_none() {
            while let Some(step) =
                self.asic
                    .set_version_rolling_next(mask, self.asic_cnt, self.asic_addr_interval)
            {
                self.send(step).await?;
            }
            self.version_rolling_mask = Some(mask);
            self.counting_freq = self.asic.hash_freq();
            let top = self.top_chip_freq();
            if top > self.counting_freq {
                // a chip was set faster than the chain
                self.set_hash_counting(top).await?;
            }
            self.delay.delay_ms(100).await;
            // when hw version rolling is enabled, the small cores split version_space and not nonce_space anymore
            self.chip_nonce_space <<= self
                .asic
                .core_small_core_count()
                .next_power_of_two()
                .ilog2();
        }
        Ok(())
    }

    /// ## Send a Job to the chain
    ///
    /// Return the Job ID affected for this job.
    pub async fn send_job(
        &mut self,
        version: u32,
        prev_block_header_hash: [u8; 32],
        merkle_root: [u8; 32],
        n_bits: u32,
        n_time: u32,
    ) -> Result<u8, U::Error, OB::Error, OR::Error> {
        // The job id is sent shifted left by 3 bits (by 2 on chips with 4 small cores per core).
        // With up to 8 small cores per core, the chip echoes the whole sent byte (bit 7 included,
        // seen on a stock S19 XP), so 32 job ids are usable.
        // With 16 small cores per core, only 4 job id bits fit next to the small core id in the
        // response: keep the sent byte below 0x80.
        let job_id_cnt = if self.asic.core_small_core_count() > 8 {
            16
        } else {
            32
        };
        self.job_id = (self.job_id + 1) % job_id_cnt;
        #[cfg(feature = "nonce-check")]
        {
            self.jobs[self.job_id as usize] = self.version_rolling_mask.map(|_| SentJob {
                version,
                prev_block_header_hash,
                merkle_root,
                n_bits,
                n_time,
            });
        }
        if self.version_rolling_mask.is_some() {
            let cmd = Command::job_header(
                self.job_id,
                n_bits,
                n_time,
                merkle_root,
                prev_block_header_hash,
                version,
            );
            self.uart.write_all(&cmd).await.map_err(Error::Io)?;
        } else {
            let merkle_root_end =
                u32::from_be_bytes(merkle_root[merkle_root.len() - 4..].try_into().unwrap());
            let mut midstates: Vec<[u8; 32], 4> = Vec::new();
            for _i in 0..self.asic.core_small_core_count() {
                midstates.push([0u8; 32]).unwrap(); // TODO finish midstate computation
            }
            let cmd = Command::job_midstate(
                self.job_id,
                n_bits,
                n_time,
                merkle_root_end,
                midstates,
                self.asic.core_small_core_count(),
            );
            self.uart.write_all(&cmd).await.map_err(Error::Io)?;
        };
        Ok(self.job_id)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use bm1366::BM1366;
    use bm1370::BM1370;
    use bm13xx_protocol::response::{JobVersionResponse, RegisterResponse};
    use core::convert::Infallible;
    use std::{collections::VecDeque, vec::Vec};

    /// ChipIdentification register response of a BM1397.
    const CHIP_ID: [u8; FRAME_SIZE] = [0xAA, 0x55, 0x13, 0x97, 0x18, 0x00, 0x00, 0x00, 0x06];

    /// A serial interface that returns the queued bytes and keeps what is written.
    struct MockUart(VecDeque<u8>, Vec<u8>);

    impl embedded_io_async::ErrorType for MockUart {
        type Error = Infallible;
    }

    impl Read for MockUart {
        async fn read(&mut self, buf: &mut [u8]) -> core::result::Result<usize, Infallible> {
            let n = buf.len().min(self.0.len());
            for (b, d) in buf.iter_mut().zip(self.0.drain(..n)) {
                *b = d;
            }
            Ok(n)
        }
    }

    impl ReadReady for MockUart {
        fn read_ready(&mut self) -> core::result::Result<bool, Infallible> {
            Ok(!self.0.is_empty())
        }
    }

    impl Write for MockUart {
        async fn write(&mut self, buf: &[u8]) -> core::result::Result<usize, Infallible> {
            self.1.extend_from_slice(buf);
            Ok(buf.len())
        }
        async fn flush(&mut self) -> core::result::Result<(), Infallible> {
            Ok(())
        }
    }

    impl Baud for MockUart {
        fn set_baudrate(&mut self, _baudrate: u32) {}
    }

    struct MockPin;

    impl embedded_hal::digital::ErrorType for MockPin {
        type Error = Infallible;
    }

    impl OutputPin for MockPin {
        fn set_low(&mut self) -> core::result::Result<(), Infallible> {
            Ok(())
        }
        fn set_high(&mut self) -> core::result::Result<(), Infallible> {
            Ok(())
        }
    }

    struct MockDelay;

    impl DelayNs for MockDelay {
        async fn delay_ns(&mut self, _ns: u32) {}
    }

    type MockChain = Chain<BM1366, MockUart, MockPin, MockPin, MockDelay>;

    fn chain(rx: &[u8]) -> MockChain {
        chain_with(
            BM1366::default(),
            MockUart(rx.iter().copied().collect(), Vec::new()),
        )
    }

    /// One chip of `asic` at address 0 on `uart`.
    fn chain_with<A: Asic, U>(asic: A, uart: U) -> Chain<A, U, MockPin, MockPin, MockDelay> {
        Chain {
            asic_cnt: 1,
            asic,
            asic_addr_interval: 256,
            domain_cnt: 1,
            uart,
            rx_buf: [0; RX_BUF_SIZE],
            rx_free_pos: 0,
            rx_dropped: 0,
            pending: Deque::new(),
            busy: MockPin,
            reset: MockPin,
            delay: MockDelay,
            job_id: 0,
            version_rolling_mask: None,
            chip_nonce_space: 0,
            chip_freqs: heapless::Vec::from_slice(&[HertzU64::MHz(50)]).unwrap(),
            counting_freq: HertzU64::Hz(0),
            chip_nonces: heapless::Vec::from_slice(&[0]).unwrap(),
            ticket_difficulty: 1,
            #[cfg(feature = "nonce-check")]
            jobs: [None; 32],
            #[cfg(feature = "nonce-check")]
            chip_hw_errors: heapless::Vec::from_slice(&[0]).unwrap(),
        }
    }

    async fn poll_all<A: Asic, U: Read + ReadReady + Write + Baud>(
        chain: &mut Chain<A, U, MockPin, MockPin, MockDelay>,
    ) -> Vec<ResponseType> {
        let mut resps = Vec::new();
        for _ in 0..8 {
            if let Some(resp) = chain.poll_response().await.unwrap() {
                resps.push(resp);
            }
        }
        resps
    }

    fn chip_id_resp() -> ResponseType {
        ResponseType::Reg(RegisterResponse {
            chip_addr: 0,
            reg_addr: 0,
            reg_value: 0x1397_1800,
        })
    }

    #[tokio::test]
    async fn poll_response_skips_garbage() {
        let mut chain = chain(&[[0x00, 0x12, 0xAA].as_slice(), &CHIP_ID].concat());
        assert_eq!(poll_all(&mut chain).await, [chip_id_resp()]);
        assert_eq!(chain.rx_dropped_bytes(), 3);
    }

    #[tokio::test]
    async fn poll_response_keeps_frame_after_false_preamble() {
        // a false Preamble whose Frame has a bad CRC must not swallow the real Frame after it
        let mut chain = chain(&[[0xAA, 0x55, 0x01, 0x02].as_slice(), &CHIP_ID].concat());
        assert_eq!(poll_all(&mut chain).await, [chip_id_resp()]);
        assert_eq!(chain.rx_dropped_bytes(), 4);
    }

    #[tokio::test]
    async fn poll_response_keeps_trailing_preamble_byte() {
        let mut chain = chain(&[[0x00; 10].as_slice(), &CHIP_ID[..1]].concat());
        assert_eq!(poll_all(&mut chain).await, []);
        assert_eq!(chain.rx_dropped_bytes(), 10);
        chain.uart.0.extend(&CHIP_ID[1..]);
        assert_eq!(poll_all(&mut chain).await, [chip_id_resp()]);
        assert_eq!(chain.rx_dropped_bytes(), 10);
    }

    /// ChipIdentification register response of a BM1366, with its CRC.
    fn bm1366_chip_id() -> [u8; FRAME_SIZE] {
        let mut frame = [0xAA, 0x55, 0x13, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00];
        frame[8] = (0..0x20)
            .find(|&crc| {
                frame[8] = crc;
                Response::parse(&frame, 8).is_ok()
            })
            .unwrap();
        frame
    }

    async fn enumerate(asic_cnt: usize) -> MockChain {
        let rx = bm1366_chip_id().repeat(asic_cnt);
        let uart = MockUart(rx.into_iter().collect(), Vec::new());
        Chain::enumerate(BM1366::default(), uart, MockPin, MockPin, MockDelay)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn enumerate_one_chip() {
        let chain = enumerate(1).await;
        assert_eq!(chain.asic_cnt, 1);
        assert_eq!(chain.asic_addr_interval, 256);
    }

    #[tokio::test]
    async fn enumerate_three_chips() {
        let chain = enumerate(3).await;
        assert_eq!(chain.asic_cnt, 3);
        assert_eq!(chain.asic_addr_interval, 64);
    }

    /// A chain of `asic_cnt` BM1366 chips `asic_addr_interval` apart in `domain_cnt` domains.
    fn chain_of(asic_cnt: usize, asic_addr_interval: usize, domain_cnt: usize) -> MockChain {
        let mut chain = chain(&[]);
        chain.asic_cnt = asic_cnt;
        chain.asic_addr_interval = asic_addr_interval;
        chain.domain_cnt = domain_cnt;
        chain.chip_freqs = (0..asic_cnt).map(|_| HertzU64::MHz(50)).collect();
        chain.chip_nonces = (0..asic_cnt).map(|_| 0).collect();
        #[cfg(feature = "nonce-check")]
        {
            chain.chip_hw_errors = (0..asic_cnt).map(|_| 0).collect();
        }
        chain
    }

    #[tokio::test]
    async fn set_chip_hash_freqs_moves_one_chip_per_domain_per_pass() {
        let mut chain = chain_of(4, 64, 2);
        let targets = [
            HertzU64::kHz(62_500),
            HertzU64::kHz(62_500),
            HertzU64::MHz(50),
            HertzU64::kHz(56_250),
        ];
        chain
            .set_chip_hash_freqs(&targets, HertzU64::kHz(6250), 0)
            .await
            .unwrap();
        assert_eq!(chain.chip_hash_freqs(), &targets);
        // one PLL0 write per step: chip 0 and chip 3, chip 0, chip 1, chip 1
        let writes: Vec<(u8, u8)> = chain.uart.1.chunks(11).map(|c| (c[4], c[5])).collect();
        assert_eq!(
            writes,
            [
                (0x00, 0x08),
                (0xC0, 0x08),
                (0x00, 0x08),
                (0x40, 0x08),
                (0x40, 0x08)
            ]
        );
    }

    /// The register and its value of each command written since the last call.
    fn writes(chain: &mut MockChain) -> Vec<(u8, u32)> {
        let sent = core::mem::take(&mut chain.uart.1);
        sent.chunks(11)
            .map(|c| (c[5], u32::from_be_bytes([c[6], c[7], c[8], c[9]])))
            .collect()
    }

    /// The registers written by a change to `mhz`, the jobs it asks for as `None`.
    async fn ramp(chain: &mut MockChain, mhz: u64) -> Vec<Option<u8>> {
        let mut ramp = HashFreqRamp::new(HertzU64::MHz(mhz));
        let mut steps = Vec::new();
        while let Some(step) = chain.hash_freq_step(&mut ramp).await.unwrap() {
            let written = writes(chain);
            assert_eq!(written.len(), 1);
            steps.push(Some(written[0].0));
            if step.new_job {
                steps.push(None);
            }
        }
        assert_eq!(writes(chain), []);
        steps
    }

    /// The hash counting number of a chain of four BM1366 at `mhz`.
    fn counting(mhz: u64) -> (u8, u32) {
        (0x10, (0.4 * f64::from(0x0C80_0000 / mhz as u32)) as u32)
    }

    #[tokio::test]
    async fn the_counting_number_leads_a_faster_clock_and_follows_a_slower_one() {
        let mut chain = chain_of(4, 64, 1);
        // no number until version rolling sets one: the clock dividers, then the frequency
        let first = ramp(&mut chain, 100).await;
        assert_eq!(first[0], Some(0x70));
        assert_eq!(first[1..], [Some(0x08); 8]);
        chain.enable_version_rolling(0x1fff_e000).await.unwrap();
        assert_eq!(writes(&mut chain), [counting(100), (0xA4, 0x9000_FFFF)]);
        let up = ramp(&mut chain, 125).await;
        assert_eq!(up[..3], [Some(0x10), None, Some(0x70)]);
        assert_eq!(up[3..], [Some(0x08); 4]);
        assert_eq!(chain.chip_hash_freqs(), &[HertzU64::MHz(125); 4]);
        let down = ramp(&mut chain, 100).await;
        assert_eq!(down[0], Some(0x70));
        let (last, moves) = down[1..].split_last().unwrap();
        assert!(moves.iter().all(|&reg| reg == Some(0x08)));
        assert_eq!(*last, Some(0x10));
        assert_eq!(chain.chip_hash_freqs(), &[HertzU64::MHz(100); 4]);
        // where it is already
        assert_eq!(ramp(&mut chain, 100).await, [Some(0x70), Some(0x08)]);
    }

    #[tokio::test]
    async fn a_ramp_given_up_leaves_the_next_one_whole() {
        let mut chain = chain_of(4, 64, 1);
        chain.enable_version_rolling(0x1fff_e000).await.unwrap();
        writes(&mut chain);
        // to 56.25 MHz up to the last write, the end never asked for
        let mut given_up = HashFreqRamp::new(HertzU64::kHz(56_250));
        for reg in [0x10, 0x70, 0x08] {
            assert!(chain.hash_freq_step(&mut given_up).await.unwrap().is_some());
            assert_eq!(writes(&mut chain)[0].0, reg);
        }
        assert_eq!(chain.chip_hash_freqs(), &[HertzU64::kHz(56_250); 4]);
        // down, so without a number first
        let down = ramp(&mut chain, 50).await;
        assert_eq!(down, [Some(0x70), Some(0x08), Some(0x10)]);
        assert_eq!(chain.chip_hash_freqs(), &[HertzU64::MHz(50); 4]);
    }

    #[tokio::test]
    async fn the_counting_number_is_for_the_fastest_chip() {
        let mut chain = chain_of(2, 64, 1);
        let step = HertzU64::MHz(25);
        // a chip faster than the chain before version rolling
        let targets = [HertzU64::MHz(75), HertzU64::MHz(50)];
        chain.set_chip_hash_freqs(&targets, step, 0).await.unwrap();
        writes(&mut chain);
        chain.enable_version_rolling(0x1fff_e000).await.unwrap();
        let written = writes(&mut chain);
        assert_eq!(written[0], counting(50));
        assert_eq!(written[2..], [counting(75)]);
        // another one faster still, then all slower
        let targets = [HertzU64::MHz(75), HertzU64::MHz(100)];
        chain.set_chip_hash_freqs(&targets, step, 0).await.unwrap();
        let written = writes(&mut chain);
        assert_eq!(written[0], counting(100));
        assert!(written[1..].iter().all(|&(reg, _)| reg == 0x08));
        let targets = [HertzU64::MHz(50); 2];
        chain.set_chip_hash_freqs(&targets, step, 0).await.unwrap();
        let written = writes(&mut chain);
        assert_eq!(written.last(), Some(&counting(50)));
        assert!(written[..written.len() - 1]
            .iter()
            .all(|&(reg, _)| reg == 0x08));
    }

    #[tokio::test]
    async fn cores_answer_asks_twice() {
        let mut chain = chain_of(2, 64, 1);
        chain.uart.0.extend(reg_frame(0x0000_0098, 0x00, 0x40));
        assert!(chain.cores_answer(0).await.unwrap());
        assert_eq!(writes(&mut chain), [(0x3C, 0)]);
        assert!(!chain.cores_answer(1).await.unwrap());
        assert_eq!(writes(&mut chain), [(0x3C, 0); 2]);
        // no way to read the cores of a BM1397
        let uart = MockUart(VecDeque::new(), Vec::new());
        let mut chain = chain_with(bm1397::BM1397::default(), uart);
        assert_eq!(chain.cores_answer(0).await, Err(Error::Unsupported));
    }

    #[tokio::test]
    async fn nonces_are_counted_per_chip() {
        // nonce from chip address 0x80 (bits 24:17 of bytes 2-5 read most significant byte
        // first), version rolling on
        let fields: u32 = 0x80 << 17;
        let mut frame = [0xAA, 0x55, 0, 0, 0, 0, 0x00, 0x00, 0x00, 0x00, 0x80];
        frame[2..6].copy_from_slice(&fields.to_be_bytes());
        frame[10] = (0x80..0xA0)
            .find(|&b| {
                frame[10] = b;
                Response::parse_version(&frame, 8).is_ok()
            })
            .unwrap();
        let mut chain = chain_of(4, 64, 1);
        chain.uart.0 = frame.repeat(3).into_iter().collect();
        chain.version_rolling_mask = Some(0x1fff_e000);
        for _ in 0..8 {
            chain.poll_response().await.unwrap();
        }
        assert_eq!(chain.chip_nonce_counts(), &[0, 0, 3, 0]);
        chain.clear_chip_nonce_counts();
        assert_eq!(chain.chip_nonce_counts(), &[0, 0, 0, 0]);
    }

    #[test]
    fn expected_chip_nonces_follow_frequency_and_ticket_mask() {
        let mut chain = chain_of(1, 256, 1);
        chain.chip_freqs[0] = HertzU64::MHz(500);
        chain.ticket_difficulty = 256;
        // 500 MHz × 894 small cores / 2^32 / 256 = 0.4065 nonce per second
        let n = chain.expected_chip_nonces(0, Duration::from_secs(100));
        assert!((n - 40.65).abs() < 0.01, "{n}");
        assert_eq!(chain.expected_chip_nonces(1, Duration::from_secs(100)), 0.0);
    }

    /// Register response of chip `chip_addr` without version rolling, with its CRC.
    fn reg_frame(value: u32, chip_addr: u8, reg_addr: u8) -> [u8; FRAME_SIZE] {
        let mut frame = [0xAA, 0x55, 0, 0, 0, 0, chip_addr, reg_addr, 0];
        frame[2..6].copy_from_slice(&value.to_be_bytes());
        frame[8] = (0..0x20)
            .find(|&crc| {
                frame[8] = crc;
                Response::parse(&frame, 8).is_ok()
            })
            .unwrap();
        frame
    }

    #[tokio::test]
    async fn read_chip_hash_clock_converts_the_count() {
        let mut chain = chain_of(2, 128, 1);
        chain.uart.0 = reg_frame(0x0001_1800, 128, 0x6C).into_iter().collect();
        assert_eq!(
            chain.read_chip_hash_clock(1).await.unwrap(),
            Some(HertzU64::MHz(600))
        );
        // the read command went to chip 128
        assert_eq!(chain.uart.1[2..6], [0x42, 0x05, 128, 0x6C]);
        chain.uart.0 = reg_frame(0x0000_1800, 0, 0x6C).into_iter().collect();
        assert_eq!(chain.read_chip_hash_clock(0).await.unwrap(), None); // no count ready
    }

    #[tokio::test]
    async fn read_chip_pll_locked_reads_bit_31() {
        let mut chain = chain_of(1, 256, 1);
        chain.uart.0 = reg_frame(0xC0A2_0255, 0, 0x08).into_iter().collect();
        assert_eq!(chain.read_chip_pll_locked(0).await.unwrap(), Some(true));
        chain.uart.0 = reg_frame(0x40A2_0255, 0, 0x08).into_iter().collect();
        assert_eq!(chain.read_chip_pll_locked(0).await.unwrap(), Some(false));
        assert_eq!(chain.read_chip_pll_locked(0).await.unwrap(), None); // no answer
    }

    #[test]
    fn share_difficulty_counts_the_extra_zero_bits() {
        let mut chain = chain(&[]);
        chain.ticket_difficulty = 256;
        let share = |extra_zero_bits| {
            ResponseType::JobVer(JobVersionResponse {
                nonce: 0,
                extra_zero_bits,
                job_id: 0,
                small_core_id: 0,
                version_bit: 0,
            })
        };
        assert_eq!(chain.share_difficulty(&share(0)), Some(256));
        assert_eq!(chain.share_difficulty(&share(3)), Some(2048));
        assert_eq!(chain.share_difficulty(&share(255)), Some(u64::MAX));
        assert_eq!(chain.share_difficulty(&chip_id_resp()), None);
    }

    /// The block header fields of the Bitcoin genesis block, hashes in display order.
    #[cfg(feature = "nonce-check")]
    const GENESIS_MERKLE_ROOT: [u8; 32] = [
        0x4a, 0x5e, 0x1e, 0x4b, 0xaa, 0xb8, 0x9f, 0x3a, 0x32, 0x51, 0x8a, 0x88, 0xc3, 0x1b, 0xc8,
        0x7f, 0x61, 0x8f, 0x76, 0x67, 0x3e, 0x2c, 0xc7, 0x7a, 0xb2, 0x12, 0x7b, 0x7a, 0xfd, 0xed,
        0xa3, 0x3b,
    ];

    #[cfg(feature = "nonce-check")]
    #[tokio::test]
    async fn nonces_are_checked_against_their_job() {
        let mut chain = chain_of(1, 256, 1);
        chain.version_rolling_mask = Some(0x1fff_e000);
        let job_id = chain
            .send_job(1, [0; 32], GENESIS_MERKLE_ROOT, 0x1d00_ffff, 1_231_006_505)
            .await
            .unwrap();
        let share = |nonce| {
            ResponseType::JobVer(JobVersionResponse {
                nonce,
                extra_zero_bits: 0,
                job_id: job_id as usize,
                small_core_id: 0,
                version_bit: 0,
            })
        };
        // the genesis block hash 000000000019d6689c08…
        assert_eq!(chain.share_zero_bits(&share(2_083_236_893)), Some(43));
        chain.count_nonce(&share(2_083_236_893));
        chain.count_nonce(&share(2_083_236_894));
        assert_eq!(chain.chip_nonce_counts(), &[1]);
        assert_eq!(chain.chip_hw_error_counts(), &[1]);
        chain.clear_chip_nonce_counts();
        assert_eq!(chain.chip_hw_error_counts(), &[0]);
    }

    #[tokio::test]
    async fn chip_i2c_read_polls_until_not_busy() {
        let mut chain = chain_of(1, 256, 1);
        chain.uart.0 = [
            reg_frame(0x8198_0100, 0, 0x1C),
            reg_frame(0x0198_0157, 0, 0x1C),
        ]
        .concat()
        .into_iter()
        .collect();
        assert_eq!(
            chain.chip_i2c_read(0, 0x4C, 0x01).await.unwrap(),
            Some(0x57)
        );
        // I2CControl = read register 0x01 of device 0x4C
        assert_eq!(chain.uart.1[5..10], [0x1C, 0x01, 0x98, 0x01, 0x00]);
        chain.uart.0 = reg_frame(0x0199_0904, 0, 0x1C).into_iter().collect();
        assert!(chain.chip_i2c_write(0, 0x4C, 0x09, 0x04).await.unwrap());
        assert!(!chain.chip_i2c_write(0, 0x4C, 0x09, 0x04).await.unwrap()); // no answer
        assert_eq!(chain.enable_chip_i2c(0).await, Err(Error::Unsupported));
    }

    /// Nonce response with version rolling, with its CRC.
    fn job_ver_frame(nonce: u32) -> [u8; FRAME_SIZE_VER] {
        let mut frame = [0xAA, 0x55, 0, 0, 0, 0, 0x00, 0x00, 0x00, 0x00, 0x80];
        frame[2..6].copy_from_slice(&nonce.to_le_bytes());
        frame[10] = (0x80..0xA0)
            .find(|&b| {
                frame[10] = b;
                Response::parse_version(&frame, 8).is_ok()
            })
            .unwrap();
        frame
    }

    #[tokio::test]
    async fn known_nonce_test_reports_each_chip() {
        use crate::pattern::BITCOIN_BLOCKS_0_TO_2;

        let mut chain = chain_of(1, 256, 1);
        chain.version_rolling_mask = Some(0x1fff_e000);
        chain.uart.0 = job_ver_frame(BITCOIN_BLOCKS_0_TO_2[0].nonce)
            .into_iter()
            .collect();
        let report = chain
            .known_nonce_test(&BITCOIN_BLOCKS_0_TO_2[..2], 10)
            .await
            .unwrap();
        // the genesis nonce came back, the block 1 one did not
        assert_eq!(report.expected, [2]);
        assert_eq!(report.found, [1]);
        assert_eq!(report.failing_chips().collect::<Vec<_>>(), [0]);
        // two jobs were sent
        assert_eq!(
            chain.uart.1.iter().filter(|&&b| b == 0x21).count() >= 2,
            true
        );
    }

    #[tokio::test]
    async fn silent_chips_get_their_cores_reset() {
        let mut chain = chain_of(3, 64, 1);
        chain.chip_freqs = (0..3).map(|_| HertzU64::MHz(500)).collect();
        chain.chip_nonces = heapless::Vec::from_slice(&[12, 0, 9]).unwrap();
        // about 40 nonces expected per chip in 100 s at difficulty 256
        chain.ticket_difficulty = 256;
        let silent: Vec<usize> = chain.silent_chips(Duration::from_secs(100), 20.0).collect();
        assert_eq!(silent, [1]);
        assert_eq!(chain.silent_chips(Duration::from_secs(1), 20.0).count(), 0);
        chain.reset_chip_cores(1).await.unwrap();
        // the per-chip core reset went to chip 64 only
        assert!(!chain.uart.1.is_empty());
        assert!(chain.uart.1.chunks(11).all(|c| c[2] == 0x41 && c[4] == 64));
    }

    #[tokio::test]
    async fn send_job_cycles_32_job_ids_with_8_small_cores() {
        let mut chain = chain(&[]);
        chain.version_rolling_mask = Some(0x1fff_e000);
        let mut job_ids = Vec::new();
        for _ in 0..33 {
            job_ids.push(chain.send_job(0, [0; 32], [0; 32], 0, 0).await.unwrap());
        }
        assert_eq!(job_ids, (1..32).chain(0..2).collect::<Vec<u8>>());
    }

    /// Nonce response without version rolling, with its CRC.
    fn nonce_frame(nonce: u32) -> [u8; FRAME_SIZE] {
        let mut frame = [0xAA, 0x55, 0, 0, 0, 0, 0x00, 0x08, 0x80];
        frame[2..6].copy_from_slice(&nonce.to_le_bytes());
        frame[8] = (0x80..0xA0)
            .find(|&crc| {
                frame[8] = crc;
                Response::parse(&frame, 8).is_ok()
            })
            .unwrap();
        frame
    }

    #[tokio::test]
    async fn read_register_keeps_the_nonces_received_meanwhile() {
        let nonce = 0x1234_5678;
        let rx = [
            nonce_frame(nonce),
            reg_frame(0x0000_04D2, 0, 0x8C),
            nonce_frame(nonce + 1),
        ]
        .concat();
        let mut chain = chain(&rx);
        assert_eq!(chain.read_register(0, 0x8C).await.unwrap(), Some(0x04D2));
        let nonces: Vec<u32> = poll_all(&mut chain)
            .await
            .into_iter()
            .filter_map(|r| match r {
                ResponseType::Job(j) => Some(j.nonce),
                _ => None,
            })
            .collect();
        assert_eq!(nonces, [nonce, nonce + 1]);
        // each nonce is counted once, when it is received
        assert_eq!(chain.chip_nonce_counts(), &[2]);
    }

    /// A chip on the serial line that answers each register read with the next of `values`, a
    /// nonce reaching the host before the answer to every command.
    struct ChipUart {
        rx: VecDeque<u8>,
        values: VecDeque<u32>,
        nonce: u32,
    }

    impl embedded_io_async::ErrorType for ChipUart {
        type Error = Infallible;
    }

    impl Read for ChipUart {
        async fn read(&mut self, buf: &mut [u8]) -> core::result::Result<usize, Infallible> {
            let n = buf.len().min(self.rx.len());
            for (b, d) in buf.iter_mut().zip(self.rx.drain(..n)) {
                *b = d;
            }
            Ok(n)
        }
    }

    impl ReadReady for ChipUart {
        fn read_ready(&mut self) -> core::result::Result<bool, Infallible> {
            Ok(!self.rx.is_empty())
        }
    }

    impl Write for ChipUart {
        async fn write(&mut self, buf: &[u8]) -> core::result::Result<usize, Infallible> {
            self.rx.extend(nonce_frame(self.nonce));
            self.nonce += 1;
            if buf.len() == 7 && buf == Command::read_reg(buf[5], Destination::Chip(buf[4])) {
                let value = self.values.pop_front().unwrap();
                self.rx.extend(reg_frame(value, buf[4], buf[5]));
            }
            Ok(buf.len())
        }
        async fn flush(&mut self) -> core::result::Result<(), Infallible> {
            Ok(())
        }
    }

    impl Baud for ChipUart {
        fn set_baudrate(&mut self, _baudrate: u32) {}
    }

    #[tokio::test]
    async fn sensor_step_lets_the_nonces_through() {
        // the samples of `BM1370::die_temp_celsius()`'s example: a = 8000, b = 8100
        let values = (0..42)
            .map(|i| if i < 21 { 8000 } else { 8100 << 16 })
            .collect();
        let uart = ChipUart {
            rx: VecDeque::new(),
            values,
            nonce: 0,
        };
        let mut chain = chain_with(BM1370::default(), uart);
        let mut read = SensorRead::new(0, Sensor::DieTemp);
        let mut steps = 0;
        let mut nonces = Vec::new();
        let celsius = loop {
            steps += 1;
            if let Some(value) = chain.sensor_step(&mut read).await.unwrap() {
                break value;
            }
            // at most the nonce that came before a register's answer waits
            assert!(chain.pending.len() <= 1);
            for resp in poll_all(&mut chain).await {
                if let ResponseType::Job(j) = resp {
                    nonces.push(j.nonce);
                }
            }
        };
        // 3 + 4 set-up writes, 2 x 21 conversions of a start, a write and a read, AdcCtrl1 written
        // back, then the end
        assert_eq!(steps, 3 + 21 * 3 + 4 + 21 * 3 + 1 + 1);
        assert!((celsius.unwrap() - (16334.0 * 0.0309 - 769.25)).abs() < 0.001);
        // every nonce, in order: one per command sent
        assert_eq!(nonces, (0..steps - 1).collect::<Vec<u32>>());
    }

    #[tokio::test]
    async fn sensor_step_ends_at_once_without_a_reading() {
        let mut chain = chain(&[]);
        let mut read = SensorRead::new(0, Sensor::DieTemp);
        assert_eq!(chain.sensor_step(&mut read).await.unwrap(), Some(None));
        assert!(chain.uart.1.is_empty());
    }

    /// A core's 11-byte answer to a core register read: `CORE_RESPONSE` of chip `chip_addr`.
    fn core_frame(core: u16, data: u16, chip_addr: u8) -> [u8; FRAME_SIZE_VER] {
        let mut frame = [0xAA, 0x55, 0, 0, 0, 0, chip_addr, 0x40, 0, 0, 0];
        frame[2..4].copy_from_slice(&core.to_be_bytes());
        frame[4..6].copy_from_slice(&data.to_be_bytes());
        frame[10] = (0..0x20)
            .find(|&crc| {
                frame[10] = crc;
                Response::parse_version(&frame, 16).is_ok()
            })
            .unwrap();
        frame
    }

    #[tokio::test]
    async fn read_core_register_takes_one_answer_per_core() {
        // every core of a BM1370 but core 5, with version rolling on
        let rx: Vec<u8> = (0..128u16)
            .filter(|&c| c != 5)
            .flat_map(|c| core_frame(c, 0x100 + c, 0))
            .collect();
        let mut chain = chain_with(
            BM1370::default(),
            MockUart(rx.into_iter().collect(), Vec::new()),
        );
        chain.version_rolling_mask = Some(0x1fff_e000);
        let mut values = [None; 128];
        let answered = chain
            .read_core_register(0, None, GoldTicketCnt(0), &mut values)
            .await
            .unwrap();
        assert_eq!(answered, 127);
        assert_eq!(values[0], Some(0x100));
        assert_eq!(values[5], None);
        assert_eq!(values[127], Some(0x17F));
        assert_eq!(
            chain.uart.1,
            Command::write_reg(0x3C, 0x8000_0A00, Destination::Chip(0))
        );
    }

    #[tokio::test]
    async fn read_core_register_reads_one_core() {
        let mut chain = chain_with(
            BM1370::default(),
            MockUart(core_frame(7, 0xAA55, 0).into_iter().collect(), Vec::new()),
        );
        chain.version_rolling_mask = Some(0x1fff_e000);
        let mut values = [None; 128];
        let answered = chain
            .read_core_register(0, Some(7), GoldTicketCnt(0), &mut values)
            .await
            .unwrap();
        assert_eq!((answered, values[7]), (1, Some(0xAA55)));
        assert_eq!(
            chain.uart.1,
            Command::write_reg(0x3C, 0x0007_0A00, Destination::Chip(0))
        );
        // no answer: the read gives up
        assert_eq!(
            chain
                .read_core_register(0, Some(7), GoldTicketCnt(0), &mut values)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn read_core_hash_clocks_measures_each_core() {
        let rx: Vec<u8> = (0..128u16).flat_map(|c| core_frame(c, 0x5858, 0)).collect();
        let mut chain = chain_with(
            BM1370::default(),
            MockUart(rx.into_iter().collect(), Vec::new()),
        );
        chain.version_rolling_mask = Some(0x1fff_e000);
        let mut freqs = [None; 128];
        assert_eq!(
            chain.read_core_hash_clocks(0, &mut freqs).await.unwrap(),
            128
        );
        assert!(freqs.iter().all(|&f| f == Some(HertzU64::MHz(550))));
        // core register 3 = 1, the read of core register 4, core register 3 = 0
        let sent: Vec<u8> = [
            Command::write_reg(0x3C, 0x8000_8301, Destination::Chip(0)),
            Command::write_reg(0x3C, 0x8000_0400, Destination::Chip(0)),
            Command::write_reg(0x3C, 0x8000_8300, Destination::Chip(0)),
        ]
        .concat();
        assert_eq!(chain.uart.1, sent);
    }

    #[tokio::test]
    async fn read_core_process_monitors_starts_the_monitor() {
        let rx: Vec<u8> = (0..128u16).flat_map(|c| core_frame(c, 0x1A0, 0)).collect();
        let mut chain = chain_with(
            BM1370::default(),
            MockUart(rx.into_iter().collect(), Vec::new()),
        );
        chain.version_rolling_mask = Some(0x1fff_e000);
        let mut values = [None; 128];
        let answered = chain
            .read_core_process_monitors(0, ProcessMonitorSelect::HVTDelayChain, &mut values)
            .await
            .unwrap();
        assert_eq!((answered, values[64]), (128, Some(0x1A0)));
        let sent: Vec<u8> = [
            Command::write_reg(0x3C, 0x8000_8F06, Destination::Chip(0)),
            Command::write_reg(0x3C, 0x8000_1006, Destination::Chip(0)),
            Command::write_reg(0x3C, 0x8000_8F00, Destination::Chip(0)),
        ]
        .concat();
        assert_eq!(chain.uart.1, sent);
    }

    #[tokio::test]
    async fn enable_core_reads_sets_and_clears_the_gate() {
        let mut gated = chain_with(
            BM1370::default(),
            MockUart(
                [
                    reg_frame(0xF000_C100, 0, 0x18),
                    reg_frame(0xFF0F_C100, 0, 0x18),
                ]
                .concat()
                .into_iter()
                .collect(),
                Vec::new(),
            ),
        );
        assert!(gated.enable_core_reads(true).await.unwrap());
        assert!(gated.enable_core_reads(false).await.unwrap());
        let sent: Vec<u8> = [
            Command::read_reg(0x18, Destination::Chip(0)).to_vec(),
            Command::write_reg(0x18, 0xFF0F_C100, Destination::Chip(0)).to_vec(),
            Command::read_reg(0x18, Destination::Chip(0)).to_vec(),
            Command::write_reg(0x18, 0xF000_C100, Destination::Chip(0)).to_vec(),
        ]
        .concat();
        assert_eq!(gated.uart.1, sent);
        // a chip that does not answer: nothing written
        let mut silent = chain(&[]);
        assert!(!silent.enable_core_reads(true).await.unwrap());
        assert_eq!(silent.uart.1, Command::read_reg(0x18, Destination::Chip(0)));
    }

    #[tokio::test]
    async fn read_hash_counter_reads_the_total_counter() {
        let mut chain = chain(&reg_frame(0x0001_2345, 0, 0x8C));
        assert_eq!(chain.read_hash_counter(0).await.unwrap(), Some(0x0001_2345));
        assert_eq!(chain.uart.1, Command::read_reg(0x8C, Destination::Chip(0)));
    }

    #[tokio::test]
    async fn read_hash_domain_counters_reads_each_domain() {
        let rx: Vec<u8> = (0..4u8)
            .flat_map(|d| reg_frame(100 + u32::from(d), 0, 0x88 + d))
            .collect();
        let mut chain = chain(&rx);
        let counters = chain.read_hash_domain_counters(0).await.unwrap().unwrap();
        assert_eq!(counters.as_slice(), &[100, 101, 102, 103]);
        // a chip that does not answer
        assert_eq!(chain.read_hash_domain_counters(0).await.unwrap(), None);
    }
}
