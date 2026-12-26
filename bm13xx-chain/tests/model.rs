//! The driver against the models of the chips: what the driver sends reaches a chain of modelled
//! chips, whose responses come back at the rate of their serial port.

use std::cell::{Cell, RefCell};
use std::convert::Infallible;
use std::rc::Rc;

use bm13xx_asic::core_register::ProcessMonitorSelect;
use bm13xx_asic::Asic;
use bm13xx_chain::pattern::{KnownNonce, KnownNonceReport, BITCOIN_BLOCKS_0_TO_2};
use bm13xx_chain::{Baud, Chain, HashFreqRamp};
use bm13xx_model::{Chain as Chips, JobFormat, Model};
use bm13xx_protocol::response::{JobVersionResponse, ResponseType};
use embedded_hal::digital::OutputPin;
use embedded_hal_async::delay::DelayNs;
use embedded_io_async::{Read, ReadReady, Write};
use fugit::HertzU64;

/// The chips, and what the host computes of their hashes.
struct Board<M: Model> {
    chips: RefCell<Chips<M>>,
    /// Hashes the chips compute in each ms that passes.
    hashes_per_ms: Cell<u32>,
}

impl<M: Model> Board<M> {
    fn new(model: M, count: usize) -> Rc<Self> {
        Rc::new(Self {
            chips: RefCell::new(Chips::new(model, count)),
            hashes_per_ms: Cell::new(0),
        })
    }

    /// Lets `ns` pass, the chips hashing meanwhile.
    fn run(&self, ns: u64) {
        let mut chips = self.chips.borrow_mut();
        chips.advance(ns);
        chips.search((u64::from(self.hashes_per_ms.get()) * ns / 1_000_000) as u32);
    }

    fn register(&self, index: usize, addr: u8) -> u32 {
        self.chips.borrow().read_register(index, addr).unwrap()
    }

    /// The chips took every byte the driver sent, and the driver every response.
    fn assert_clean(&self) {
        let stats = self.chips.borrow().stats();
        assert_eq!(stats.bad_frames, 0, "frames the chips refused");
        assert_eq!(stats.dropped_bytes, 0, "bytes the chips did not take");
        assert_eq!(stats.lost_responses, 0, "responses nobody read");
    }
}

/// The host's serial port.
struct Uart<M: Model> {
    board: Rc<Board<M>>,
    baudrate: u32,
}

impl<M: Model> embedded_io_async::ErrorType for Uart<M> {
    type Error = Infallible;
}

impl<M: Model> Read for Uart<M> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Infallible> {
        let mut chips = self.board.chips.borrow_mut();
        if chips.readable() != 0 {
            // a host hears chips that send at another rate as noise
            let rate = chips.baudrate();
            assert!(
                rate.abs_diff(self.baudrate) <= rate / 20,
                "the host listens at {} bit/s to chips sending at {rate} bit/s",
                self.baudrate
            );
        }
        Ok(chips.read(buf))
    }
}

impl<M: Model> ReadReady for Uart<M> {
    fn read_ready(&mut self) -> Result<bool, Infallible> {
        Ok(self.board.chips.borrow().readable() != 0)
    }
}

impl<M: Model> Write for Uart<M> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Infallible> {
        self.board.chips.borrow_mut().receive_at(self.baudrate, buf);
        Ok(buf.len())
    }

    async fn flush(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
}

impl<M: Model> Baud for Uart<M> {
    fn set_baudrate(&mut self, baudrate: u32) {
        self.baudrate = baudrate;
    }
}

/// The NRST signal of the chain.
struct Reset<M: Model>(Rc<Board<M>>);

impl<M: Model> embedded_hal::digital::ErrorType for Reset<M> {
    type Error = Infallible;
}

impl<M: Model> OutputPin for Reset<M> {
    fn set_low(&mut self) -> Result<(), Infallible> {
        self.0.chips.borrow_mut().set_nrst(false);
        Ok(())
    }

    fn set_high(&mut self) -> Result<(), Infallible> {
        self.0.chips.borrow_mut().set_nrst(true);
        Ok(())
    }
}

/// The busy signal of the chain.
struct Busy<M: Model>(Rc<Board<M>>);

impl<M: Model> embedded_hal::digital::ErrorType for Busy<M> {
    type Error = Infallible;
}

impl<M: Model> OutputPin for Busy<M> {
    fn set_low(&mut self) -> Result<(), Infallible> {
        self.0.chips.borrow_mut().set_busy(false);
        Ok(())
    }

    fn set_high(&mut self) -> Result<(), Infallible> {
        self.0.chips.borrow_mut().set_busy(true);
        Ok(())
    }
}

/// Time passes for the chips while the driver waits.
struct Delay<M: Model>(Rc<Board<M>>);

impl<M: Model> DelayNs for Delay<M> {
    async fn delay_ns(&mut self, ns: u32) {
        self.0.run(u64::from(ns));
    }
}

type Driver<A, M> = Chain<A, Uart<M>, Busy<M>, Reset<M>, Delay<M>>;

/// The chain of `board`, enumerated by the driver.
async fn connect<A: Asic, M: Model>(asic: A, board: &Rc<Board<M>>) -> Driver<A, M> {
    let uart = Uart {
        board: board.clone(),
        baudrate: 115_200,
    };
    Chain::enumerate(
        asic,
        uart,
        Busy(board.clone()),
        Reset(board.clone()),
        Delay(board.clone()),
    )
    .await
    .unwrap()
}

/// A chain of `count` chips, enumerated by the driver.
async fn enumerate<A: Asic, M: Model>(
    asic: A,
    model: M,
    count: usize,
) -> (Driver<A, M>, Rc<Board<M>>) {
    let board = Board::new(model, count);
    let chain = connect(asic, &board).await;
    assert_eq!(chain.asic_cnt, count);
    for index in 0..count {
        let address = board.chips.borrow().chip(index).unwrap().address();
        assert_eq!(usize::from(address), index * chain.asic_addr_interval);
    }
    (chain, board)
}

/// The block header of a known nonce.
fn header(known: &KnownNonce) -> [u8; 80] {
    let mut header = [0; 80];
    header[0..4].copy_from_slice(&known.version.to_le_bytes());
    header[4..36].copy_from_slice(&known.prev_block_header_hash);
    header[4..36].reverse();
    header[36..68].copy_from_slice(&known.merkle_root);
    header[36..68].reverse();
    header[68..72].copy_from_slice(&known.n_time.to_le_bytes());
    header[72..76].copy_from_slice(&known.n_bits.to_le_bytes());
    header[76..80].copy_from_slice(&known.nonce.to_le_bytes());
    header
}

/// What the driver counted for chip `index`, whether or not it checks the nonces.
fn counted<A: Asic, M: Model>(chain: &Driver<A, M>, index: usize) -> u32 {
    let count = chain.chip_nonce_counts()[index];
    #[cfg(feature = "nonce-check")]
    let count = count + chain.chip_hw_error_counts()[index];
    count
}

/// The chips return every hash of `EASY_BITS` zero bits.
const EASY_BITS: u32 = 10;

/// Sends the work of a block and lets the chips hash it for `ms`: the nonces they return.
async fn mine<A: Asic, M: Model>(
    chain: &mut Driver<A, M>,
    board: &Board<M>,
    ms: u32,
) -> Vec<JobVersionResponse> {
    let work = &BITCOIN_BLOCKS_0_TO_2[1];
    board.chips.borrow_mut().set_easy_bits(Some(EASY_BITS));
    board.hashes_per_ms.set(1_000);
    chain
        .send_job(
            0x2000_0000,
            work.prev_block_header_hash,
            work.merkle_root,
            work.n_bits,
            work.n_time,
        )
        .await
        .unwrap();
    let mut nonces = Vec::new();
    for step in 0..ms + 20 {
        // the last ones only let the responses come
        if step == ms {
            board.hashes_per_ms.set(0);
        }
        board.run(1_000_000);
        while let Some(response) = chain.poll_response().await.unwrap() {
            #[cfg(feature = "nonce-check")]
            {
                let zero_bits = chain.share_zero_bits(&response);
                assert!(
                    zero_bits.is_some_and(|bits| bits >= EASY_BITS),
                    "{response:?} hashes to {zero_bits:?} zero bits"
                );
            }
            match response {
                ResponseType::JobVer(nonce) => nonces.push(nonce),
                response => panic!("{response:?}"),
            }
        }
    }
    nonces
}

/// How a chain is brought up.
struct Setup {
    /// The rates the serial line goes through, in bit/s.
    bauds: &'static [u32],
    /// The hash frequency, in MHz.
    mhz: u64,
    /// Whether each chip gets its own share of the nonces.
    split: bool,
}

/// A chain of `count` chips brought up as a miner does, ready for the work of a block.
async fn bring_up<A: Asic, M: Model>(
    asic: A,
    model: M,
    count: usize,
    setup: Setup,
) -> (Driver<A, M>, Rc<Board<M>>) {
    let (mut chain, board) = enumerate(asic, model, count).await;
    chain.init(256).await.unwrap();
    for &baud in setup.bauds {
        chain.change_baudrate(baud).await.unwrap();
        let rate = board.chips.borrow().baudrate();
        assert!(
            rate.abs_diff(baud) <= baud / 20,
            "chips at {rate} bit/s for {baud} bit/s"
        );
        for index in 0..count {
            let id = chain.read_register(index, 0x00).await.unwrap();
            assert_eq!(id, Some(board.register(index, 0x00)));
        }
    }
    chain.reset_all_cores().await.unwrap();
    chain.set_hash_freq(HertzU64::MHz(setup.mhz)).await.unwrap();
    {
        let chips = board.chips.borrow();
        let cores = chips.model().core_count();
        for index in 0..count {
            for core in [0, cores / 2, cores - 1] {
                let hz = chips.core_frequency_hz(index, core);
                assert_eq!(hz, setup.mhz * 1_000_000, "core {core} of chip {index}");
            }
        }
    }
    if setup.split {
        chain.split_nonce_between_chips().await.unwrap();
    }
    chain.enable_version_rolling(0x1fff_e000).await.unwrap();
    {
        let chips = board.chips.borrow();
        for index in 0..count {
            let chip = chips.chip(index).unwrap();
            assert_eq!(chips.model().job_format(chip), JobFormat::Header);
            assert_eq!(chips.model().version_mask(chip), 0xFFFF);
            // difficulty 256
            assert_eq!(chip.register(0x14), 0x0000_00FF);
        }
    }
    board.assert_clean();
    (chain, board)
}

/// Runs the driver's known nonce test on chips that find the nonces of the blocks, and checks
/// its report against what each chip returned.
async fn known_nonces<A: Asic, M: Model>(
    chain: &mut Driver<A, M>,
    board: &Board<M>,
) -> KnownNonceReport {
    let returned = |index: usize| board.chips.borrow().chip(index).unwrap().nonces();
    for known in &BITCOIN_BLOCKS_0_TO_2 {
        board.chips.borrow_mut().add_solution(&header(known));
    }
    let before: Vec<u32> = (0..chain.asic_cnt).map(returned).collect();
    let report = chain
        .known_nonce_test(&BITCOIN_BLOCKS_0_TO_2, 50)
        .await
        .unwrap();
    board.chips.borrow_mut().clear_solutions();
    for (index, before) in before.into_iter().enumerate() {
        assert_eq!(
            u32::from(report.found[index]),
            returned(index) - before,
            "chip {index}"
        );
        assert!(
            report.found[index] <= report.expected[index],
            "chip {index}"
        );
    }
    report
}

/// The driver gave every nonce to the chip that returned it.
fn assert_attribution<A: Asic, M: Model>(chain: &Driver<A, M>, board: &Board<M>) {
    for index in 0..chain.asic_cnt {
        let returned = board.chips.borrow().chip(index).unwrap().nonces();
        assert_eq!(counted(chain, index), returned, "chip {index}");
    }
}

/// The driver reads the temperature each die is at.
async fn check_die_temperatures<A: Asic, M: Model>(
    chain: &mut Driver<A, M>,
    board: &Board<M>,
    tolerance: f32,
) {
    let celsius = |index: usize| 38.0 + 13.5 * index as f32;
    for index in 0..chain.asic_cnt {
        board
            .chips
            .borrow_mut()
            .set_die_temperature(index, celsius(index));
    }
    for index in 0..chain.asic_cnt {
        let read = chain.read_die_temp(index).await.unwrap();
        assert!(
            read.is_some_and(|read| (read - celsius(index)).abs() <= tolerance),
            "chip {index} at {} °C read as {read:?}",
            celsius(index)
        );
    }
}

/// The driver reads the voltage on each supply channel of a chip's ADC.
async fn check_supply_voltages<A: Asic, M: Model>(chain: &mut Driver<A, M>, board: &Board<M>) {
    let index = chain.asic_cnt - 1;
    for channel in 0..4u8 {
        let millivolts = 265.0 + 17.5 * f32::from(channel);
        board
            .chips
            .borrow_mut()
            .set_supply_voltage(index, usize::from(channel), millivolts);
    }
    for channel in 0..4u8 {
        let millivolts = 265.0 + 17.5 * f32::from(channel);
        let read = chain
            .read_chip_supply_voltage(index, channel)
            .await
            .unwrap();
        assert!(
            read.is_some_and(|read| (read - millivolts).abs() <= 0.5),
            "channel {channel} at {millivolts} mV read as {read:?}"
        );
    }
}

/// The driver reads hash counters that advance at the hash rate of the chips.
async fn check_hash_counters<A: Asic, M: Model>(chain: &mut Driver<A, M>, board: &Board<M>) {
    const HASHES_PER_COUNT: f64 = 4_294_967_296.0;
    // the domains of a chip, at the same rate, count together
    let tolerance = board.chips.borrow().model().hash_domain_count() as f64 + 0.5;
    for index in 0..chain.asic_cnt {
        let first = chain.read_hash_counter(index).await.unwrap().unwrap();
        let start = board.chips.borrow().now_ns();
        board.run(700_000_000);
        let second = chain.read_hash_counter(index).await.unwrap().unwrap();
        let seconds = (board.chips.borrow().now_ns() - start) as f64 / 1e9;
        let rate = board.chips.borrow_mut().chip_hashrate(index) as f64;
        assert!(rate > 0.0);
        let counted = f64::from(second.wrapping_sub(first));
        let expected = rate * seconds / HASHES_PER_COUNT;
        assert!(
            (counted - expected).abs() <= tolerance,
            "chip {index} counted {counted} for {expected}"
        );
    }
}

/// The driver reads a hash counter per hash domain, which add up to the chip's.
async fn check_hash_domain_counters<A: Asic, M: Model>(chain: &mut Driver<A, M>, board: &Board<M>) {
    for index in 0..chain.asic_cnt {
        let domains = chain
            .read_hash_domain_counters(index)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            domains.len(),
            board.chips.borrow().model().hash_domain_count()
        );
        let total: u64 = domains.iter().map(|&count| u64::from(count)).sum();
        let chip = u64::from(chain.read_hash_counter(index).await.unwrap().unwrap());
        assert!(
            total.abs_diff(chip) <= domains.len() as u64,
            "chip {index} counted {chip}, its domains {total}"
        );
    }
}

/// The driver reads the registers of the cores: hash clocks, process monitors, gold tickets.
/// Returns the gold tickets of the chain.
async fn check_core_reads<A: Asic, M: Model>(
    chain: &mut Driver<A, M>,
    board: &Board<M>,
    mhz: u64,
) -> u32 {
    assert!(chain.enable_core_reads(true).await.unwrap());
    let cores = board.chips.borrow().model().core_count();
    let mut total = 0;
    for index in 0..chain.asic_cnt {
        assert!(chain.cores_answer(index).await.unwrap());
        let mut freqs = vec![None; cores];
        let answered = chain
            .read_core_hash_clocks(index, &mut freqs)
            .await
            .unwrap();
        assert_eq!(answered, cores);
        for (core, freq) in freqs.iter().enumerate() {
            // the count lasts a few periods of the 25 MHz clock
            assert!(
                freq.is_some_and(|freq| freq.to_Hz().abs_diff(mhz * 1_000_000) <= 6_250_000),
                "core {core} of chip {index} at {freq:?}"
            );
        }
        let mut monitors = vec![None; cores];
        let answered = chain
            .read_core_process_monitors(index, ProcessMonitorSelect::LVTDelayChain, &mut monitors)
            .await
            .unwrap();
        assert_eq!(answered, cores);
        assert!(monitors.iter().all(|count| count.is_some_and(|c| c != 0)));
        let mut tickets = vec![None; cores];
        let answered = chain
            .read_core_gold_tickets(index, &mut tickets)
            .await
            .unwrap();
        assert_eq!(answered, cores);
        for (core, count) in tickets.iter().enumerate() {
            let found = board.chips.borrow().chip(index).unwrap().gold_tickets(core);
            assert_eq!(*count, Some(found), "core {core} of chip {index}");
            total += u32::from(found);
        }
    }
    assert!(chain.enable_core_reads(false).await.unwrap());
    total
}

/// The nonces a core of each chip goes through in a sweep at `mhz`, or else at its frequency.
fn sweeps<M: Model>(board: &Board<M>, count: usize, mhz: Option<u64>) -> Vec<u64> {
    let chips = board.chips.borrow();
    (0..count)
        .map(|index| {
            let ns = chips.model().sweep_ns(chips.chip(index).unwrap()).unwrap();
            let hz = mhz.map_or_else(|| chips.core_frequency_hz(index, 0), |mhz| mhz * 1_000_000);
            ns * hz / 1_000_000_000
        })
        .collect()
}

/// A chain that mines goes from 200 to 500 MHz and back between its jobs: no core ever goes
/// beyond its chip's `share` of its nonces.
async fn check_ramps_while_mining<A: Asic, M: Model>(asic: A, model: M, share: u64) {
    let setup = Setup {
        bauds: &[1_000_000],
        mhz: 200,
        split: true,
    };
    let (mut chain, board) = bring_up(asic, model, 4, setup).await;
    let fits = |board: &Board<M>| sweeps(board, 4, None).iter().all(|&sweep| sweep <= share);
    assert!(fits(&board));
    // the number of 200 MHz would not do at 500
    assert!(sweeps(&board, 4, Some(500)).iter().all(|&n| n > share));
    for (mhz, new_jobs) in [(500, 1), (200, 0)] {
        let mut ramp = HashFreqRamp::new(HertzU64::MHz(mhz));
        let mut jobs = 0;
        while let Some(step) = chain.hash_freq_step(&mut ramp).await.unwrap() {
            assert!(fits(&board), "{:?}", sweeps(&board, 4, None));
            if step.new_job {
                jobs += 1;
                mine(&mut chain, &board, 20).await;
            }
            board.run(u64::from(step.delay_ms) * 1_000_000);
        }
        assert_eq!(jobs, new_jobs);
        assert!(!mine(&mut chain, &board, 40).await.is_empty());
        // and the shares are swept as far as after a bring-up at that frequency
        assert!(sweeps(&board, 4, None).iter().all(|&n| n > share * 3 / 4));
    }
    // in one go too
    chain.set_hash_freq(HertzU64::MHz(500)).await.unwrap();
    assert!(fits(&board));
    board.assert_clean();
}

#[tokio::test]
async fn bm1362_ramps_while_mining() {
    check_ramps_while_mining(bm1362::BM1362::default(), bm1362::model::Bm1362, 1 << 23).await;
}

#[tokio::test]
async fn bm1366_ramps_while_mining() {
    check_ramps_while_mining(bm1366::BM1366::default(), bm1366::model::Bm1366, 1 << 23).await;
}

#[tokio::test]
async fn bm1368_ramps_while_mining() {
    check_ramps_while_mining(bm1368::BM1368::default(), bm1368::model::Bm1368, 1 << 23).await;
}

#[tokio::test]
async fn bm1370_ramps_while_mining() {
    check_ramps_while_mining(bm1370::BM1370::default(), bm1370::model::Bm1370, 1 << 23).await;
}

#[tokio::test]
async fn bm1372_ramps_while_mining() {
    check_ramps_while_mining(bm1372::BM1372::default(), bm1372::model::Bm1372, 1 << 20).await;
}

#[tokio::test]
async fn bm1370_mines() {
    let setup = Setup {
        bauds: &[1_000_000, 3_125_000, 5_000_000],
        mhz: 525,
        split: true,
    };
    let (mut chain, board) =
        bring_up(bm1370::BM1370::default(), bm1370::model::Bm1370, 4, setup).await;
    // each block's nonce is in the part of its chip's share that the chip hashes
    let report = known_nonces(&mut chain, &board).await;
    assert_eq!(report.skipped, 0);
    assert_eq!(report.found, report.expected);
    assert_eq!(report.found.iter().sum::<u16>(), 3);
    let nonces = mine(&mut chain, &board, 100).await;
    assert!(nonces.len() > 50);
    assert_attribution(&chain, &board);
    board.assert_clean();
}

#[tokio::test]
async fn bm1370_reads_its_chips() {
    let setup = Setup {
        bauds: &[1_000_000],
        mhz: 525,
        split: true,
    };
    let (mut chain, board) =
        bring_up(bm1370::BM1370::default(), bm1370::model::Bm1370, 4, setup).await;
    known_nonces(&mut chain, &board).await;
    mine(&mut chain, &board, 20).await;
    check_die_temperatures(&mut chain, &board, 0.1).await;
    check_supply_voltages(&mut chain, &board).await;
    check_hash_counters(&mut chain, &board).await;
    check_hash_domain_counters(&mut chain, &board).await;
    // a gold ticket for each nonce the chips returned
    let tickets = check_core_reads(&mut chain, &board, 525).await;
    assert_eq!(u64::from(tickets), board.chips.borrow().stats().nonces);
    board.assert_clean();
}

#[tokio::test]
async fn bm1368_mines() {
    let setup = Setup {
        bauds: &[1_000_000, 3_125_000, 5_000_000],
        mhz: 490,
        split: true,
    };
    let (mut chain, board) =
        bring_up(bm1368::BM1368::default(), bm1368::model::Bm1368, 2, setup).await;
    let report = known_nonces(&mut chain, &board).await;
    assert_eq!(report.skipped, 0);
    assert!(report.found.iter().sum::<u16>() >= 1);
    let nonces = mine(&mut chain, &board, 100).await;
    assert!(nonces.len() > 50);
    assert_attribution(&chain, &board);
    board.assert_clean();
}

#[tokio::test]
async fn bm1368_reads_its_chips() {
    let setup = Setup {
        bauds: &[1_000_000],
        mhz: 490,
        split: true,
    };
    let (mut chain, board) =
        bring_up(bm1368::BM1368::default(), bm1368::model::Bm1368, 2, setup).await;
    known_nonces(&mut chain, &board).await;
    mine(&mut chain, &board, 20).await;
    check_die_temperatures(&mut chain, &board, 0.2).await;
    check_hash_counters(&mut chain, &board).await;
    check_hash_domain_counters(&mut chain, &board).await;
    // a gold ticket for each nonce the chips returned
    let tickets = check_core_reads(&mut chain, &board, 490).await;
    assert_eq!(u64::from(tickets), board.chips.borrow().stats().nonces);
    board.assert_clean();
}

#[tokio::test]
async fn bm1366_mines() {
    let setup = Setup {
        bauds: &[1_000_000, 3_125_000],
        mhz: 485,
        split: false,
    };
    let (mut chain, board) =
        bring_up(bm1366::BM1366::default(), bm1366::model::Bm1366, 2, setup).await;
    let report = known_nonces(&mut chain, &board).await;
    assert_eq!(report.skipped, 0);
    assert!(report.found.iter().sum::<u16>() >= 1);
    let nonces = mine(&mut chain, &board, 100).await;
    assert!(nonces.len() > 50);
    assert_attribution(&chain, &board);
    board.assert_clean();
}

#[tokio::test]
async fn bm1366_reads_its_chips() {
    let setup = Setup {
        bauds: &[1_000_000],
        mhz: 485,
        split: false,
    };
    let (mut chain, board) =
        bring_up(bm1366::BM1366::default(), bm1366::model::Bm1366, 2, setup).await;
    known_nonces(&mut chain, &board).await;
    mine(&mut chain, &board, 20).await;
    check_hash_counters(&mut chain, &board).await;
    check_hash_domain_counters(&mut chain, &board).await;
    // a gold ticket for each nonce the chips returned
    let tickets = check_core_reads(&mut chain, &board, 485).await;
    assert_eq!(u64::from(tickets), board.chips.borrow().stats().nonces);
    board.assert_clean();
}

/// A chain of two chips that identify as `model` does, on the `bm1372` driver.
async fn bm1372_chain<M: Model>(model: M) {
    let setup = Setup {
        bauds: &[1_000_000, 3_125_000],
        mhz: 490,
        split: false,
    };
    let (mut chain, board) = bring_up(bm1372::BM1372::default(), model, 2, setup).await;
    // the driver cannot tell which chip a nonce comes from
    let report = known_nonces(&mut chain, &board).await;
    assert_eq!(report.skipped, 3);
    let nonces = mine(&mut chain, &board, 100).await;
    assert!(nonces.len() > 50);
    assert_eq!(nonces.len() as u64, board.chips.borrow().stats().nonces);
    check_die_temperatures(&mut chain, &board, 0.2).await;
    check_supply_voltages(&mut chain, &board).await;
    check_hash_counters(&mut chain, &board).await;
    check_hash_domain_counters(&mut chain, &board).await;
    board.assert_clean();
}

#[tokio::test]
async fn bm1372_mines_and_reads_its_chips() {
    bm1372_chain(bm1372::model::Bm1372).await;
}

#[tokio::test]
async fn bm1373_mines_and_reads_its_chips() {
    bm1372_chain(bm1372::model::Bm1373).await;
}

#[tokio::test]
async fn bm1362_mines() {
    let setup = Setup {
        bauds: &[1_000_000, 3_125_000, 6_250_000],
        mhz: 525,
        split: false,
    };
    let (mut chain, board) =
        bring_up(bm1362::BM1362::default(), bm1362::model::Bm1362, 4, setup).await;
    let report = known_nonces(&mut chain, &board).await;
    assert_eq!(report.skipped, 0);
    assert!(report.found.iter().sum::<u16>() >= 1);
    let nonces = mine(&mut chain, &board, 100).await;
    assert!(nonces.len() > 50);
    assert_attribution(&chain, &board);
    board.assert_clean();
}

#[tokio::test]
async fn bm1362_reads_its_chips() {
    let setup = Setup {
        bauds: &[1_000_000],
        mhz: 525,
        split: false,
    };
    let (mut chain, board) =
        bring_up(bm1362::BM1362::default(), bm1362::model::Bm1362, 4, setup).await;
    known_nonces(&mut chain, &board).await;
    let mined = mine(&mut chain, &board, 20).await;
    for nonce in &mined {
        let core = chain.asic().nonce_core(nonce.nonce);
        assert!(core.is_some(), "{nonce:?}");
    }
    check_hash_counters(&mut chain, &board).await;
    // the chip has no counter per hash domain
    let domains = chain.read_hash_domain_counters(0).await.unwrap();
    assert!(domains.is_some_and(|domains| domains.is_empty()));
    // a gold ticket for each nonce the chips returned
    let tickets = check_core_reads(&mut chain, &board, 525).await;
    assert_eq!(u64::from(tickets), board.chips.borrow().stats().nonces);
    board.assert_clean();
}

/// The cores count their hash clock over another time before the baudrate changes.
#[tokio::test]
async fn bm1362_reads_its_cores_at_the_reset_baudrate() {
    let setup = Setup {
        bauds: &[],
        mhz: 400,
        split: false,
    };
    let (mut chain, board) =
        bring_up(bm1362::BM1362::default(), bm1362::model::Bm1362, 4, setup).await;
    check_core_reads(&mut chain, &board, 400).await;
    board.assert_clean();
}

#[tokio::test]
async fn bm1397_starts() {
    let (mut chain, board) = enumerate(bm1397::BM1397::default(), bm1397::model::Bm1397, 3).await;
    chain.init(256).await.unwrap();
    for baud in [1_000_000, 3_125_000, 6_250_000] {
        chain.change_baudrate(baud).await.unwrap();
        let rate = board.chips.borrow().baudrate();
        assert!(
            rate.abs_diff(baud) <= baud / 20,
            "chips at {rate} bit/s for {baud} bit/s"
        );
        for index in 0..3 {
            let id = chain.read_register(index, 0x00).await.unwrap();
            assert_eq!(id, Some(board.register(index, 0x00)));
        }
    }
    chain.set_hash_freq(HertzU64::MHz(425)).await.unwrap();
    for index in 0..3 {
        let chips = board.chips.borrow();
        assert_eq!(chips.core_frequency_hz(index, 0), 425_000_000);
        assert_eq!(
            chips.model().job_format(chips.chip(index).unwrap()),
            JobFormat::Midstate
        );
    }
    board.assert_clean();
}

#[tokio::test]
async fn bm1397_nonces_name_their_chip_and_core() {
    const CHIPS: usize = 4;
    let (mut chain, board) =
        enumerate(bm1397::BM1397::default(), bm1397::model::Bm1397, CHIPS).await;
    chain.init(256).await.unwrap();
    chain.change_baudrate(3_125_000).await.unwrap();
    chain.set_hash_freq(HertzU64::MHz(425)).await.unwrap();
    let work = &BITCOIN_BLOCKS_0_TO_2[1];
    board.chips.borrow_mut().set_easy_bits(Some(EASY_BITS));
    chain
        .send_job(
            0x2000_0000,
            work.prev_block_header_hash,
            work.merkle_root,
            work.n_bits,
            work.n_time,
        )
        .await
        .unwrap();
    board.hashes_per_ms.set(1_000);
    let mut nonces = 0;
    for step in 0..320 {
        // the last ones only let the responses come
        if step == 300 {
            board.hashes_per_ms.set(0);
        }
        board.run(1_000_000);
        while let Some(response) = chain.poll_response().await.unwrap() {
            let ResponseType::Job(job) = response else {
                panic!("{response:?}");
            };
            let core = chain.asic().nonce_core(job.nonce);
            assert!(core.is_some(), "{job:?} comes from no core");
            nonces += 1;
        }
    }
    assert!(nonces > 100, "{nonces} nonces");
    for index in 0..CHIPS {
        let found = board.chips.borrow().chip(index).unwrap().nonces();
        assert!(found > 0, "chip {index} found no nonce");
        assert_eq!(chain.chip_nonce_counts()[index], found, "chip {index}");
    }
    board.assert_clean();
}

#[tokio::test]
async fn enumerates_the_chips_before_a_break() {
    let board = Board::new(bm1370::model::Bm1370, 4);
    board.chips.borrow_mut().set_cut(Some(2));
    let chain = connect(bm1370::BM1370::default(), &board).await;
    assert_eq!(chain.asic_cnt, 2);
    assert_eq!(chain.asic_addr_interval, 128);
    board.assert_clean();
}
