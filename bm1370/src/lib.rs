//! BM1370 ASIC implementation.

#![no_std]
pub mod adc;
pub(crate) mod fmt;
#[cfg(feature = "model")]
pub mod model;

use bm13xx_asic::{core_register::*, register::*, Asic, CmdDelay, SensorStep, SequenceStep};
use bm13xx_protocol::command::{Command, Destination};

use adc::SUPPLY_ADC;

use fugit::HertzU64;
use heapless::index_map::FnvIndexMap;

pub const BM1370_CHIP_ID: u16 = 0x1370;
pub const BM1370_CORE_CNT: usize = 128;
pub const BM1370_SMALL_CORE_CNT: usize = 2040;
/// The cores with fewer small cores than the others, as (core, its small cores).
pub const BM1370_SHORT_CORES: [(usize, usize); 2] = [(15, 12), (127, 12)];
pub const BM1370_CORE_SMALL_CORE_CNT: usize = 16;
pub const BM1370_DOMAIN_CNT: usize = 4;
pub const BM1370_PLL_CNT: usize = 4;
pub const BM1370_PLL_ID_HASH: usize = 0; // PLL0 is used for Hashing
pub const BM1370_PLL_OUT_HASH: usize = 0; // specifically PLL0_OUT0 is used for Hashing
pub const BM1370_PLL_ID_UART: usize = 1; // PLL1's VCO gives the UART clock above 3.125 Mbaud
pub const BM1370_ADC_CELSIUS_PER_CODE: f32 = 0.0309; // °C per code of the ADC's die temperature
pub const BM1370_ADC_CELSIUS_AT_CODE_0: f32 = -769.25; // °C at a code of 0
#[deprecated(note = "the UART clock is PLL1's VCO divided by `USRC_DIV + 1`, not a PLL output")]
pub const BM1370_PLL_OUT_UART: usize = 4;
/// PLL1's feedback divider for the UART clock: a 2400 MHz VCO.
const UART_PLL_FB_DIV: u16 = 0x60;
/// `USRC_DIV` of `FastUARTConfigurationV2` (bits 25:20): the UART clock is PLL1's VCO divided by
/// `USRC_DIV + 1`, 400 MHz.
const UART_USRC_DIV: u8 = 5;
/// First `SequenceStep::HashFreq` step of the writes done once before the first ramp.
const PREPARE_STEP: usize = 10;

/// # Hashboard settings
///
/// Settings that differ from one hashboard to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct BoardConfig {
    /// `pwth` of core register `ClockDelayCtrlV3`, written by `init_next()` and `reset_core_next()`.
    pub clock_delay_pwth: u8,
    /// `diode_vdd_mux_sel` of `AnalogMuxControlV2`, written by `init_next()` when the board does.
    pub diode_vdd_mux_sel: Option<u8>,
    /// `CLKO` driver strength in `IoDriverStrenghtConfiguration` of the last chip of each voltage
    /// domain, written by `set_baudrate_next()`.
    pub domain_end_clko_strength: u8,
    /// Frequency the `HashCountingNumber` written by `set_version_rolling_next()` is computed for.
    /// `None`: the current hash frequency.
    pub hash_counting_freq: Option<HertzU64>,
}

impl BoardConfig {
    /// Antminer S21 Pro: 65 chips in 13 voltage domains.
    pub const S21_PRO: Self = Self {
        clock_delay_pwth: 3,
        diode_vdd_mux_sel: None,
        domain_end_clko_strength: 15,
        hash_counting_freq: Some(HertzU64::MHz(596)),
    };
    /// Antminer S21 XP: 91 chips in 13 voltage domains.
    pub const S21_XP: Self = Self {
        clock_delay_pwth: 4,
        diode_vdd_mux_sel: Some(3),
        domain_end_clko_strength: 3,
        hash_counting_freq: Some(HertzU64::MHz(490)),
    };
}

impl Default for BoardConfig {
    /// The S21 XP settings, with the `HashCountingNumber` computed for the current hash frequency.
    fn default() -> Self {
        Self {
            hash_counting_freq: None,
            ..Self::S21_XP
        }
    }
}

/// ## ADC die temperature to °C
///
/// From two series of ADC conversions read in `ADC_VOLTAGE_DATAOUT` (`0xBD`): `dv0` holds the
/// `DV0` values (bits 14:0) of the first series, `dv1` the `DV1` values (bits 30:16) of the second
/// one. The first value of each series is discarded and the others are averaged.
///
/// ### Example
///
/// ```
/// use bm1370::adc_to_celsius;
///
/// // a = 8000, b = 8100: code = 8000 + 16384 - 8050 = 16334
/// let t = adc_to_celsius(&[0, 8000, 8000], &[0, 8100, 8100]).unwrap();
/// assert!((t - (16334.0 * 0.0309 - 769.25)).abs() < 0.001);
/// assert_eq!(adc_to_celsius(&[0], &[0, 8100]), None);
/// ```
pub fn adc_to_celsius(dv0: &[u16], dv1: &[u16]) -> Option<f32> {
    if dv0.len() < 2 || dv1.len() < 2 {
        return None;
    }
    let a = dv0[1..].iter().map(|&v| v as u32).sum::<u32>() / (dv0.len() as u32 - 1);
    let b = dv1[1..].iter().map(|&v| v as u32).sum::<u32>() / (dv1.len() as u32 - 1);
    let code = a + 16384 - ((a + b) >> 1);
    Some(code as f32 * BM1370_ADC_CELSIUS_PER_CODE + BM1370_ADC_CELSIUS_AT_CODE_0)
}

/// # BM1370
#[derive(Debug)]
// #[cfg_attr(feature = "defmt", derive(defmt::Format))] // FnvIndexMap doesn't implement defmt
pub struct BM1370 {
    seq_step: SequenceStep,
    pub sha: bm13xx_asic::sha::Sha<
        BM1370_CORE_CNT,
        BM1370_SMALL_CORE_CNT,
        BM1370_CORE_SMALL_CORE_CNT,
        BM1370_DOMAIN_CNT,
    >,
    pub input_clock_freq: HertzU64,
    pub plls: [bm13xx_asic::pll::Pll; BM1370_PLL_CNT],
    pub chip_addr: u8,
    pub registers: FnvIndexMap<u8, u32, 64>,
    pub core_registers: FnvIndexMap<u8, u8, 16>,
    cno_interval: usize,
    /// Settings of the hashboard the chip is on.
    pub board: BoardConfig,
    /// The writes done once before the first hash frequency ramp are done.
    hash_freq_prepared: bool,
}

impl BM1370 {
    /// ## Hash counting number for a chain of `chain_asic_num` chips
    ///
    /// 80 % of a core's half nonce range time when the chips split the whole nonce range, minus
    /// 800, at least 2800: `⌊0.4 × ⌊⌊⌊2^32 / chain_asic_num⌋ / 128⌋ × 25 / f⌋ − 800⌋`, `f` in MHz: the
    /// board's `hash_counting_freq`, or else the current hash frequency.
    ///
    /// ### Example
    ///
    /// ```
    /// use bm1370::BM1370;
    /// use fugit::HertzU64;
    ///
    /// let mut bm1370 = BM1370::default();
    /// bm1370.set_hash_freq(HertzU64::MHz(448));
    /// assert_eq!(bm1370.hash_counting_number(91), 7430);
    /// bm1370.set_hash_freq(HertzU64::MHz(525));
    /// assert_eq!(bm1370.hash_counting_number(1), 638_332); // single chip
    /// ```
    pub fn hash_counting_number(&self, chain_asic_num: usize) -> u32 {
        let hash_freq = self
            .board
            .hash_counting_freq
            .unwrap_or_else(|| self.hash_freq());
        Self::hash_counting_number_at(hash_freq, chain_asic_num)
    }

    /// The hash counting number at `hash_freq`.
    fn hash_counting_number_at(hash_freq: HertzU64, chain_asic_num: usize) -> u32 {
        bm13xx_asic::hash_counting::hash_counting_number(
            (1u64 << 32) / chain_asic_num.max(1) as u64,
            BM1370_CORE_CNT,
            hash_freq,
            80,
        )
        .saturating_sub(800)
        .max(2800)
    }

    /// The write of the hash counting number `hcn` to every chip.
    fn hash_counting_step(&mut self, hcn: u32) -> CmdDelay {
        self.registers
            .insert(HashCountingNumber::ADDR, hcn)
            .unwrap();
        CmdDelay {
            cmd: Command::write_reg(HashCountingNumber::ADDR, hcn, Destination::All),
            delay_ms: 1,
        }
    }

    pub fn new_with_clk(clk: HertzU64) -> Self {
        BM1370 {
            input_clock_freq: clk,
            ..Default::default()
        }
    }

    /// ## Create a BM1370 on a given hashboard
    ///
    /// ### Example
    /// ```
    /// use bm1370::{BoardConfig, BM1370};
    ///
    /// assert_eq!(BM1370::default().board, BoardConfig::default());
    /// assert_eq!(BoardConfig::default().hash_counting_freq, None);
    /// let bm1370 = BM1370::new_with_board(BoardConfig::S21_PRO);
    /// assert_eq!(bm1370.board, BoardConfig::S21_PRO);
    /// ```
    pub fn new_with_board(board: BoardConfig) -> Self {
        BM1370 {
            board,
            ..Default::default()
        }
    }

    /// Write the shadow `AdcCtrl1` value back to the chips of `dest`, after an ADC reading.
    fn adc_ctrl1_back(&self, dest: Destination) -> SensorStep {
        SensorStep::Write(CmdDelay {
            cmd: Command::write_reg(
                AdcCtrl1::ADDR,
                *self.registers.get(&AdcCtrl1::ADDR).unwrap(),
                dest,
            ),
            delay_ms: 0,
        })
    }

    /// Write the shadow `AdcCtrl1` value (its reset value) to all chips.
    fn write_adc_ctrl1(&self) -> CmdDelay {
        CmdDelay {
            cmd: Command::write_reg(
                AdcCtrl1::ADDR,
                *self.registers.get(&AdcCtrl1::ADDR).unwrap(),
                Destination::All,
            ),
            delay_ms: 20,
        }
    }

    /// First step of a hash frequency ramp: PLL0 output divider to 0.
    fn hash_freq_start(&mut self) -> CmdDelay {
        self.seq_step = SequenceStep::HashFreq(0);
        self.plls[BM1370_PLL_ID_HASH].set_out_div(BM1370_PLL_OUT_HASH, 0);
        self.registers
            .insert(PLL0Divider::ADDR, self.plls[BM1370_PLL_ID_HASH].divider())
            .unwrap();
        CmdDelay {
            cmd: Command::write_reg(
                PLL0Divider::ADDR,
                self.plls[BM1370_PLL_ID_HASH].divider(),
                Destination::All,
            ),
            delay_ms: 2,
        }
    }

    /// ## Set the Chip Address
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    ///
    /// let mut bm1370 = BM1370::default();
    /// bm1370.set_chip_addr(2);
    /// assert_eq!(bm1370.chip_addr, 2);
    /// ```
    pub fn set_chip_addr(&mut self, chip_addr: u8) {
        self.chip_addr = chip_addr;
    }

    pub fn set_hash_freq(&mut self, freq: HertzU64) -> &mut Self {
        self.plls[BM1370_PLL_ID_HASH].set_frequency(
            self.input_clock_freq,
            BM1370_PLL_OUT_HASH,
            freq,
            false,
        );
        self
    }

    /*
    const BM1370_NONCE_CORES_BITS: usize = 7; // Core ID is hardcoded on Nonce[31:25] -> 7 bits
    const BM1370_NONCE_CORES_MASK: u32 = 0b111_1111;
    const BM1370_NONCE_CHIP_BITS: usize = 16; // Chip ID is hardcoded left-aligned on Nonce[24:9] -> 16 bits
    const BM1370_NONCE_CHIP_MASK: u32 = 0b1111_1111_1111_1111;

    /// ## Get the Core ID that produced a given Nonce
    ///
    /// Core ID is always hardcoded in Nonce\[31:25\].
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    ///
    /// let bm1370 = BM1370::default();
    /// assert_eq!(bm1370.nonce2core_id(0x12345678), 0x09);
    /// assert_eq!(bm1370.nonce2core_id(0x906732c8), 72); // first Bitaxe Block 853742
    /// ```
    pub fn nonce2core_id(&self, nonce: u32) -> usize {
        ((nonce >> (NONCE_BITS - BM1370_NONCE_CORES_BITS)) & BM1370_NONCE_CORES_MASK) as usize
    }

    /// ## Get the Chip ID that produced a given Nonce
    ///
    /// If the Nonce space has been splitted between chips (usage of ChipNonceOffset),
    /// the Chip ID is hardcoded in Nonce\[24:9\] left aligned.
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    ///
    /// let bm1370 = BM1370::default();
    /// assert_eq!(bm1370.nonce2chip_id(0xfe00_01ff, 65), 0);
    /// assert_eq!(bm1370.nonce2chip_id(0xfe07_e1ff, 65), 0);
    /// assert_eq!(bm1370.nonce2chip_id(0xfe07_e3ff, 65), 1);
    /// assert_eq!(bm1370.nonce2chip_id(0xfe0f_c1ff, 65), 1);
    /// assert_eq!(bm1370.nonce2chip_id(0xfe0f_c3ff, 65), 2);
    /// assert_eq!(bm1370.nonce2chip_id(0xfe17_a1ff, 65), 2);
    /// assert_eq!(bm1370.nonce2chip_id(0xfe17_a3ff, 65), 3);
    /// ```
    pub fn nonce2chip_id(&self, nonce: u32, chain_asic_num: usize) -> usize {
        (((nonce >> (NONCE_BITS - BM1370_NONCE_CORES_BITS - BM1370_NONCE_CHIP_BITS))
            & BM1370_NONCE_CHIP_MASK) as usize
            * chain_asic_num)
            >> 16
    }
    */
}

impl Default for BM1370 {
    fn default() -> Self {
        let mut bm1370 = Self {
            seq_step: SequenceStep::default(),
            sha: bm13xx_asic::sha::Sha::default(),
            input_clock_freq: HertzU64::MHz(25),
            plls: [bm13xx_asic::pll::Pll::default(); BM1370_PLL_CNT],
            chip_addr: 0,
            registers: FnvIndexMap::<_, _, 64>::new(),
            core_registers: FnvIndexMap::<_, _, 16>::new(),
            cno_interval: 0,
            board: BoardConfig::default(),
            hash_freq_prepared: false,
        };
        bm1370.reset();
        bm1370
    }
}

impl Asic for BM1370 {
    /// ## Register of the hash counter
    ///
    /// `GotNonceCounter`, the total of the four hash-domain counters, one count per 2^32 hashes.
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    /// use bm13xx_asic::Asic;
    ///
    /// assert_eq!(BM1370::default().hash_counter_reg(), Some(0x8C));
    /// ```
    fn hash_counter_reg(&self) -> Option<u8> {
        Some(GotNonceCounter::ADDR)
    }

    /// ## Registers of the hash-domain counters
    ///
    /// `Domain0GotNonceCounter` to `Domain3GotNonceCounter`, one per hash domain.
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    /// use bm13xx_asic::Asic;
    ///
    /// assert_eq!(
    ///     BM1370::default().hash_domain_counter_regs(),
    ///     [0x88, 0x89, 0x8A, 0x8B]
    /// );
    /// ```
    fn hash_domain_counter_regs(&self) -> &'static [u8] {
        &[
            Domain0GotNonceCounter::ADDR,
            Domain1GotNonceCounter::ADDR,
            Domain2GotNonceCounter::ADDR,
            Domain3GotNonceCounter::ADDR,
        ]
    }

    /// ## Get the register and bits that let the cores return their register reads
    ///
    /// `MISC_CONTROL`'s `RTST_F_EN` and `RTST_M_EN`.
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    /// use bm13xx_asic::Asic;
    ///
    /// assert_eq!(BM1370::default().core_read_gate(), Some((0x18, 0x0F0F_0000)));
    /// ```
    fn core_read_gate(&self) -> Option<(u8, u32)> {
        Some((MiscControlV2::ADDR, MiscControlV2::CORE_READ_RETURNS))
    }

    /// ## Get the hash domain of a core
    ///
    /// Each hash domain is a quarter of the cores, in order.
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    /// use bm13xx_asic::Asic;
    ///
    /// let chip = BM1370::default();
    /// assert_eq!(chip.core_hash_domain(0), Some(0));
    /// assert_eq!(chip.core_hash_domain(31), Some(0));
    /// assert_eq!(chip.core_hash_domain(32), Some(1));
    /// assert_eq!(chip.core_hash_domain(127), Some(3));
    /// assert_eq!(chip.core_hash_domain(128), None);
    /// ```
    fn core_hash_domain(&self, core: usize) -> Option<usize> {
        let per_domain = self.core_count() / self.hash_domain_counter_regs().len();
        (core < self.core_count()).then(|| core / per_domain)
    }

    /// ## Get the core that found a nonce
    ///
    /// Bits 7:1 of the nonce's first response byte.
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    /// use bm13xx_asic::Asic;
    ///
    /// let nonce = u32::from_le_bytes([0xFF, 0x12, 0x34, 0x56]);
    /// assert_eq!(BM1370::default().nonce_core(nonce), Some(0x7F));
    /// ```
    fn nonce_core(&self, nonce: u32) -> Option<usize> {
        Some(usize::from(nonce as u8 >> 1))
    }

    /// ## Get a core's hash clock from its `HASH_CLOCK_COUNTER`
    ///
    /// Its high byte counts the hash clock cycles in 4 periods of the input clock.
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    /// use bm13xx_asic::Asic;
    /// use fugit::HertzU64;
    ///
    /// assert_eq!(BM1370::default().core_hash_clock_freq(0x5858), Some(HertzU64::MHz(550)));
    /// ```
    fn core_hash_clock_freq(&self, count: u16) -> Option<HertzU64> {
        Some(HertzU64::Hz(
            self.input_clock_freq().to_Hz() * u64::from(count >> 8) / 4,
        ))
    }

    /// ## Reset the Chip to default state
    fn reset(&mut self) {
        self.seq_step = SequenceStep::default();
        self.sha = bm13xx_asic::sha::Sha::default();
        self.input_clock_freq = HertzU64::MHz(25);
        self.plls = [bm13xx_asic::pll::Pll::default(); BM1370_PLL_CNT];
        self.chip_addr = 0;
        self.registers = FnvIndexMap::<_, _, 64>::new();
        self.core_registers = FnvIndexMap::<_, _, 16>::new();
        self.hash_freq_prepared = false;
        // Default PLLs Parameter
        self.plls[0].set_parameter(0xC054_0165);
        self.plls[1].set_parameter(0x2050_0174);
        self.plls[2].set_parameter(0x2050_0174);
        self.plls[3].set_parameter(0x0000_0000);
        // Default PLLs Divider
        self.plls[0].set_divider(0x0000_0000);
        self.plls[1].set_divider(0x0000_0000);
        self.plls[2].set_divider(0x0000_0000);
        self.plls[3].set_divider(0x0000_0000);
        // Default Registers Value
        self.registers
            .insert(ChipIdentification::ADDR, 0x1370_0000)
            .unwrap();
        self.registers
            .insert(Time1sCounter::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(PLL0Parameter::ADDR, 0xc054_0165)
            .unwrap();
        self.registers
            .insert(ChipNonceOffsetV2::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(HashCountingNumber::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(TicketMask::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(MiscControl::ADDR, 0x0000_c100)
            .unwrap();
        self.registers
            .insert(I2CControl::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(OrderedClockEnable::ADDR, 0x0000_0007)
            .unwrap();
        self.registers
            .insert(TopProcessMonitor::ADDR, 0x0010_0000)
            .unwrap();
        self.registers
            .insert(FastUARTConfigurationV2::ADDR, 0x0130_1a00)
            .unwrap();
        self.registers.insert(UARTRelay::ADDR, 0x000f_0000).unwrap();
        self.registers
            .insert(CoreNumber::ADDR, 0x0000_0080)
            .unwrap();
        self.registers.insert(Reg34::ADDR, 0x0000_0000).unwrap();
        self.registers
            .insert(TicketMask2::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(CoreRegisterControl::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(CoreRegisterValue::ADDR, 0x0802_0100)
            .unwrap();
        self.registers
            .insert(ExternalTemperatureSensorRead::ADDR, 0x0000_0000)
            .unwrap();
        self.registers.insert(ErrorFlag::ADDR, 0x0000_0000).unwrap();
        self.registers
            .insert(NonceErrorCounter::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(NonceOverflowCounter::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(AnalogMuxControlV2::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(IoDriverStrenghtConfiguration::ADDR, 0x0001_2111)
            .unwrap();
        self.registers.insert(TimeOut::ADDR, 0x0000_FFFF).unwrap();
        self.registers
            .insert(PLL1Parameter::ADDR, 0x2050_0174)
            .unwrap();
        self.registers
            .insert(PLL2Parameter::ADDR, 0x2050_0174)
            .unwrap();
        self.registers
            .insert(RoscPadDisable::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(OrderedClockMonitor::ADDR, 0x0001_0200)
            .unwrap();
        self.registers
            .insert(PLL0Divider::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(PLL1Divider::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(PLL2Divider::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(PLL3Divider::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(ClockOrderControl0::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(ClockOrderControl1::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(GotNonceCounter::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(NtickNonceCounter::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(GoldenNonceForSweepReturn::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(ReturnedGroupPatternStatus::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(NonceReturnedTimeout::ADDR, 0x00f7_0077)
            .unwrap();
        self.registers
            .insert(ReturnedSinglePatternStatus::ADDR, 0x0000_0000)
            .unwrap();
        self.registers
            .insert(MidstateCalc::ADDR, 0x0000_ffff)
            .unwrap();

        self.registers
            .insert(SoftResetControl::ADDR, 0x0007_0000)
            .unwrap();
        self.registers.insert(RegAC::ADDR, 0x0000_0000).unwrap();
        self.registers.insert(RegB0::ADDR, 0x0000_0000).unwrap();
        self.registers.insert(RegB4::ADDR, 0x0000_0000).unwrap();
        self.registers.insert(AdcCtrl0::ADDR, 0x2000_0000).unwrap();
        self.registers.insert(AdcCtrl1::ADDR, 0x0000_4480).unwrap();
        // self.registers.insert(RegBA::ADDR, 0x0000_0000).unwrap();
        // self.registers.insert(RegBB::ADDR, 0x0000_0000).unwrap();
        self.registers
            .insert(Pll0ChargePumpProgramming::ADDR, 0x0000_3313)
            .unwrap();
        // self.registers.insert(RegBD::ADDR, 0x0000_0000).unwrap();
        self.registers
            .insert(Pll0OffsetCalibration::ADDR, 0x0000_2000)
            .unwrap();
        self.registers
            .insert(AutoWorkCfg::ADDR, 0x0000_b850)
            .unwrap();
        self.registers.insert(RegC8::ADDR, 0x0000_0000).unwrap();
        self.registers.insert(RegCC::ADDR, 0x0000_0000).unwrap();
        self.registers
            .insert(FrequencySweepControl::ADDR, 0x0000_0000)
            .unwrap();
        self.registers.insert(RegD4::ADDR, 0x0000_0000).unwrap();
        self.registers.insert(RegD8::ADDR, 0x0000_0000).unwrap();
        self.registers
            .insert(SweepNonceRetTimeout::ADDR, 0x0000_0000)
            .unwrap();
        self.registers.insert(RegE0::ADDR, 0x0000_0000).unwrap();
        self.registers.insert(RegE4::ADDR, 0x0000_0000).unwrap();
        self.registers.insert(RegE8::ADDR, 0x0000_0000).unwrap();
        self.registers.insert(RegEC::ADDR, 0x0000_0000).unwrap();
        self.registers.insert(RegF0::ADDR, 0x0000_0000).unwrap();
        self.registers.insert(RegF4::ADDR, 0x0000_0000).unwrap();
        self.registers.insert(RegF8::ADDR, 0x0000_0000).unwrap();
        self.registers.insert(RegFC::ADDR, 0x0000_0000).unwrap();
        // Default Core Registers Value, as the cores read them after the reset
        self.core_registers
            .insert(ClockDelayCtrlV3::ID, 0x52)
            .unwrap();
        self.core_registers.insert(CoreEnableV2::ID, 0x00).unwrap();
        self.core_registers
            .insert(HashClockCtrlV2::ID, 0x00)
            .unwrap();
        self.core_registers
            .insert(HashClockCounterV2::ID, 0x00)
            .unwrap();
        self.core_registers.insert(PgMont::ID, 0x08).unwrap();
        self.core_registers.insert(AutoClkEn::ID, 0x00).unwrap();
        self.core_registers
            .insert(ClockSelectCtrl::ID, 0x00)
            .unwrap();
        self.core_registers.insert(FakeNonceData::ID, 0x00).unwrap();
        self.core_registers
            .insert(NonceBinOverflowControl::ID, 0x15)
            .unwrap();
        self.core_registers.insert(OcvPulseWidth::ID, 0x00).unwrap();
        self.core_registers.insert(OcvSel::ID, 0x80).unwrap();
    }

    /// ## Get the Chip ID
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    /// use bm13xx_asic::Asic;
    ///
    /// let bm1370 = BM1370::default();
    /// assert_eq!(bm1370.chip_id(), 0x1370);
    /// ```
    fn chip_id(&self) -> u16 {
        BM1370_CHIP_ID
    }

    /// ## Get the Chip Core count
    ///
    /// ### Example
    /// ```
    /// use bm1370::{BM1370, BM1370_CORE_CNT};
    /// use bm13xx_asic::Asic;
    ///
    /// let bm1370 = BM1370::default();
    /// assert_eq!(bm1370.core_count(), BM1370_CORE_CNT);
    /// ```
    fn core_count(&self) -> usize {
        self.sha.core_count()
    }

    /// ## Get the Chip Small Core count per Core
    ///
    /// ### Example
    /// ```
    /// use bm1370::{BM1370, BM1370_CORE_SMALL_CORE_CNT};
    /// use bm13xx_asic::Asic;
    ///
    /// let bm1370 = BM1370::default();
    /// assert_eq!(bm1370.core_small_core_count(), BM1370_CORE_SMALL_CORE_CNT);
    /// ```
    fn core_small_core_count(&self) -> usize {
        self.sha.core_small_core_count()
    }

    /// ## Get the Chip Small Core count
    ///
    /// ### Example
    /// ```
    /// use bm1370::{BM1370, BM1370_SMALL_CORE_CNT};
    /// use bm13xx_asic::Asic;
    ///
    /// let bm1370 = BM1370::default();
    /// assert_eq!(bm1370.small_core_count(), BM1370_SMALL_CORE_CNT);
    /// ```
    fn small_core_count(&self) -> usize {
        self.sha.small_core_count()
    }

    /// ## Get the Cores with fewer Small Cores
    ///
    /// ### Example
    /// ```
    /// use bm1370::{BM1370, BM1370_SHORT_CORES};
    /// use bm13xx_asic::Asic;
    ///
    /// let bm1370 = BM1370::default();
    /// assert_eq!(bm1370.short_cores(), &BM1370_SHORT_CORES);
    /// let small_cores: usize = (0..bm1370.core_count()).map(|c| bm1370.small_cores_of(c)).sum();
    /// assert_eq!(small_cores, bm1370.small_core_count());
    /// ```
    fn short_cores(&self) -> &'static [(usize, usize)] {
        &BM1370_SHORT_CORES
    }

    fn cno_interval(&self) -> usize {
        self.cno_interval
    }

    fn cno_bits(&self) -> u32 {
        ChipNonceOffsetV2::CNO_MASK.count_ones()
    }

    fn input_clock_freq(&self) -> HertzU64 {
        self.input_clock_freq
    }

    /// ## Get the SHA Hashing Frequency
    ///
    /// ### Example
    /// ```
    /// use bm1370::{BM1370, BM1370_PLL_ID_HASH};
    /// use bm13xx_asic::Asic;
    /// use fugit::HertzU64;
    ///
    /// let mut bm1370 = BM1370::default();
    /// assert_eq!(bm1370.hash_freq(), HertzU64::MHz(50));
    /// assert_eq!(bm1370.set_hash_freq(HertzU64::MHz(200)).hash_freq(), HertzU64::MHz(200));
    /// ```
    fn hash_freq(&self) -> HertzU64 {
        self.plls[BM1370_PLL_ID_HASH].frequency(self.input_clock_freq, BM1370_PLL_OUT_HASH)
    }

    /// ## Init the Chip command list
    ///
    /// ### Example
    /// ```
    /// use bm1370::{BoardConfig, BM1370};
    /// use bm13xx_asic::{core_register::*, register::*, Asic, CmdDelay};
    ///
    /// let mut bm1370 = BM1370::default();
    /// // Seen on S21XP
    /// assert_eq!(bm1370.init_next(256), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x3c, 0x80, 0x00, 0x8B, 0x00, 0x12], delay_ms: 10}));
    /// assert_eq!(bm1370.init_next(256), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x3c, 0x80, 0x00, 0x80, 0x10, 0x12], delay_ms: 10}));
    /// assert_eq!(bm1370.init_next(256), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x14, 0x00, 0x00, 0x00, 0xFF, 0x08], delay_ms: 10}));
    /// assert_eq!(bm1370.init_next(256), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x54, 0x00, 0x00, 0x00, 0x03, 0x1d], delay_ms: 0}));
    /// assert_eq!(bm1370.init_next(256), None);
    /// assert_eq!(bm1370.core_registers.get(&ClockSelectCtrl::ID).unwrap(), &0x00);
    /// assert_eq!(bm1370.core_registers.get(&ClockDelayCtrlV3::ID).unwrap(), &0x10);
    /// assert_eq!(bm1370.registers.get(&TicketMask::ADDR).unwrap(), &0x0000_00ff);
    /// assert_eq!(bm1370.registers.get(&AnalogMuxControlV2::ADDR).unwrap(), &0x0000_0003);
    ///
    /// // Seen on S21Pro: pwth 3, no AnalogMuxControl
    /// let mut bm1370 = BM1370::new_with_board(BoardConfig::S21_PRO);
    /// assert_eq!(bm1370.init_next(256), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x3c, 0x80, 0x00, 0x8B, 0x00, 0x12], delay_ms: 10}));
    /// assert_eq!(bm1370.init_next(256), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x3c, 0x80, 0x00, 0x80, 0x0c, 0x11], delay_ms: 10}));
    /// assert_eq!(bm1370.init_next(256), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x14, 0x00, 0x00, 0x00, 0xFF, 0x08], delay_ms: 10}));
    /// assert_eq!(bm1370.init_next(256), None);
    /// assert_eq!(bm1370.registers.get(&AnalogMuxControlV2::ADDR).unwrap(), &0x0000_0000);
    /// ```
    fn init_next(&mut self, difficulty: u32) -> Option<CmdDelay> {
        match self.seq_step {
            SequenceStep::Init(step) => {
                match step {
                    0 => {
                        self.seq_step = SequenceStep::Init(1);
                        // 2 - [55, AA, 51, 09, 00, 3C, 80, 00, 80, 0C, 11] // S21 Pro: pwth 3
                        // 2 - [55, AA, 51, 09, 00, 3C, 80, 00, 80, 10, 12] // S21 XP: pwth 4
                        // the whole register is written, other fields cleared
                        let clk_dly_ctrl = ClockDelayCtrlV3(0)
                            .set_ccdly(0)
                            .set_pwth(self.board.clock_delay_pwth)
                            .disable_sweep_frequency_mode()
                            .val();
                        self.core_registers
                            .insert(ClockDelayCtrlV3::ID, clk_dly_ctrl)
                            .unwrap();
                        Some(CmdDelay {
                            cmd: Command::write_reg(
                                CoreRegisterControl::ADDR,
                                CoreRegisterControl::write_core_reg(
                                    0,
                                    ClockDelayCtrlV3(clk_dly_ctrl),
                                ),
                                Destination::All,
                            ),
                            delay_ms: 10,
                        })
                    }
                    1 => {
                        self.seq_step = SequenceStep::Init(2);
                        let tck_mask = TicketMask::from_difficulty(difficulty).val();
                        self.registers.insert(TicketMask::ADDR, tck_mask).unwrap();
                        Some(CmdDelay {
                            cmd: Command::write_reg(TicketMask::ADDR, tck_mask, Destination::All),
                            delay_ms: 10,
                        })
                    }
                    2 => {
                        self.seq_step = SequenceStep::Init(3);
                        // S21 XP only
                        let Some(diode_vdd_mux_sel) = self.board.diode_vdd_mux_sel else {
                            self.seq_step = SequenceStep::None;
                            return None;
                        };
                        let ana_mux_ctrl = AnalogMuxControlV2(
                            *self.registers.get(&AnalogMuxControlV2::ADDR).unwrap(),
                        )
                        .set_diode_vdd_mux_sel(diode_vdd_mux_sel)
                        .val();
                        self.registers
                            .insert(AnalogMuxControlV2::ADDR, ana_mux_ctrl)
                            .unwrap();
                        Some(CmdDelay {
                            cmd: Command::write_reg(
                                AnalogMuxControlV2::ADDR,
                                ana_mux_ctrl,
                                Destination::All,
                            ),
                            delay_ms: 0,
                        })
                    }
                    3 => {
                        self.seq_step = SequenceStep::None;
                        None
                    }
                    _ => unreachable!(),
                }
            }
            _ => {
                // authorize an Init sequence start whatever the current step was
                self.seq_step = SequenceStep::Init(0);
                let reg11 =
                    ClockSelectCtrl(*self.core_registers.get(&ClockSelectCtrl::ID).unwrap()).val();
                // reg11 = 0x00; // TODO: replace by some field specific method when they are known
                self.core_registers
                    .insert(ClockSelectCtrl::ID, reg11)
                    .unwrap();
                Some(CmdDelay {
                    cmd: Command::write_reg(
                        CoreRegisterControl::ADDR,
                        CoreRegisterControl::write_core_reg(0, ClockSelectCtrl(reg11)),
                        Destination::All,
                    ),
                    delay_ms: 10,
                })
            }
        }
    }

    /// ## Send Baudrate command list
    ///
    /// Up to 3.125 Mbaud the UART clock is the 25 MHz input clock: `25 MHz / (8 × (BT8D + 1))`.
    /// Above, PLL1 runs at a 2400 MHz VCO and the UART clock is that VCO divided by 6:
    /// `400 MHz / (8 × (BT8D + 1))`, 6.25 Mbaud at `BT8D` 7, 12.5 Mbaud at 3.
    ///
    /// ### Example
    /// ```
    /// use bm1370::{BoardConfig, BM1370, BM1370_PLL_ID_UART};
    /// use bm13xx_asic::{register::*, Asic, CmdDelay};
    ///
    /// let mut bm1370 = BM1370::default();
    /// // real example from S21XP
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x58, 0x00, 0x01, 0x11, 0x11, 0x0D], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0xb4, 0x58, 0x00, 0x01, 0x31, 0x11, 0x00], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0xa6, 0x58, 0x00, 0x01, 0x31, 0x11, 0x1c], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x98, 0x58, 0x00, 0x01, 0x31, 0x11, 0x0e], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x8a, 0x58, 0x00, 0x01, 0x31, 0x11, 0x12], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x7c, 0x58, 0x00, 0x01, 0x31, 0x11, 0x07], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x6e, 0x58, 0x00, 0x01, 0x31, 0x11, 0x1b], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x60, 0x58, 0x00, 0x01, 0x31, 0x11, 0x0c], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x52, 0x58, 0x00, 0x01, 0x31, 0x11, 0x16], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x44, 0x58, 0x00, 0x01, 0x31, 0x11, 0x11], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x36, 0x58, 0x00, 0x01, 0x31, 0x11, 0x07], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x28, 0x58, 0x00, 0x01, 0x31, 0x11, 0x13], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x1a, 0x58, 0x00, 0x01, 0x31, 0x11, 0x09], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x0c, 0x58, 0x00, 0x01, 0x31, 0x11, 0x0e], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x68, 0x5a, 0xa5, 0x5a, 0xa5, 0x1c], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0xa8, 0x2C, 0x00, 0x15, 0x00, 0x03, 0x14], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0xb4, 0x2C, 0x00, 0x15, 0x00, 0x03, 0x1f], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x9a, 0x2C, 0x00, 0x1c, 0x00, 0x03, 0x08], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0xa6, 0x2C, 0x00, 0x1c, 0x00, 0x03, 0x05], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x8c, 0x2C, 0x00, 0x23, 0x00, 0x03, 0x1d], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x98, 0x2C, 0x00, 0x23, 0x00, 0x03, 0x05], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x7e, 0x2C, 0x00, 0x2a, 0x00, 0x03, 0x15], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x8a, 0x2C, 0x00, 0x2a, 0x00, 0x03, 0x1f], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x70, 0x2C, 0x00, 0x31, 0x00, 0x03, 0x08], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x7c, 0x2C, 0x00, 0x31, 0x00, 0x03, 0x00], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x62, 0x2C, 0x00, 0x38, 0x00, 0x03, 0x12], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x6e, 0x2C, 0x00, 0x38, 0x00, 0x03, 0x1a], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x54, 0x2C, 0x00, 0x3f, 0x00, 0x03, 0x11], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x60, 0x2C, 0x00, 0x3f, 0x00, 0x03, 0x0f], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x46, 0x2C, 0x00, 0x46, 0x00, 0x03, 0x0e], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x52, 0x2C, 0x00, 0x46, 0x00, 0x03, 0x16], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x38, 0x2C, 0x00, 0x4d, 0x00, 0x03, 0x03], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x44, 0x2C, 0x00, 0x4d, 0x00, 0x03, 0x02], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x2a, 0x2C, 0x00, 0x54, 0x00, 0x03, 0x00], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x36, 0x2C, 0x00, 0x54, 0x00, 0x03, 0x0b], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x1c, 0x2C, 0x00, 0x5b, 0x00, 0x03, 0x1d], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x28, 0x2C, 0x00, 0x5b, 0x00, 0x03, 0x03], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x0e, 0x2C, 0x00, 0x62, 0x00, 0x03, 0x09], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x1a, 0x2C, 0x00, 0x62, 0x00, 0x03, 0x11], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x00, 0x2C, 0x00, 0x69, 0x00, 0x03, 0x0d], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x0c, 0x2C, 0x00, 0x69, 0x00, 0x03, 0x05], delay_ms: 200}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x28, 0x01, 0x30, 0x00, 0x00, 0x1a], delay_ms: 200}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 7, 2), None);
    // assert!(bm1370.plls[BM1370_PLL_ID_UART].enabled());
    /// assert_eq!(bm1370.registers.get(&IoDriverStrenghtConfiguration::ADDR).unwrap(), &0x0001_1111);
    /// assert_eq!(bm1370.registers.get(&RoscPadDisable::ADDR).unwrap(), &0x5aa5_5aa5);
    /// assert_eq!(bm1370.registers.get(&FastUARTConfigurationV2::ADDR).unwrap(), &0x0130_0000);
    ///
    /// // Seen on S21Pro: CLKO 15 on the last chip of each voltage domain
    /// let mut bm1370 = BM1370::new_with_board(BoardConfig::S21_PRO);
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 5, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x58, 0x00, 0x01, 0x11, 0x11, 0x0d], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 5, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x80, 0x58, 0x00, 0x01, 0xf1, 0x11, 0x14], delay_ms: 0}));
    /// assert_eq!(bm1370.set_baudrate_next(3_125_000, 13, 5, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x76, 0x58, 0x00, 0x01, 0xf1, 0x11, 0x01], delay_ms: 0}));
    ///
    /// // 6.25 Mbaud: PLL1, then the UART clock from its VCO; ROSC_PAD_DIS keeps its value
    /// let mut bm1370 = BM1370::default();
    /// let mut steps = Vec::new();
    /// while let Some(step) = bm1370.set_baudrate_next(6_250_000, 12, 9, 2) {
    ///     steps.push(step);
    /// }
    /// let pll1 = &steps[steps.len() - 2];
    /// assert_eq!(pll1.cmd[5..10], [PLL1Parameter::ADDR, 0x50, 0x60, 0x01, 0x11]);
    /// assert_eq!(pll1.delay_ms, 10);
    /// let uart = &steps[steps.len() - 1];
    /// assert_eq!(uart.cmd[5..10], [FastUARTConfigurationV2::ADDR, 0x84, 0x50, 0x07, 0x00]);
    /// assert!(steps.iter().all(|s| s.cmd[5] != RoscPadDisable::ADDR || s.cmd[6..10] == [0x5a, 0xa5, 0x5a, 0xa5]));
    /// assert_eq!(bm1370.registers.get(&RoscPadDisable::ADDR).unwrap(), &0x5aa5_5aa5);
    /// assert_eq!(bm1370.registers.get(&PLL1Parameter::ADDR).unwrap(), &0xd060_0111); // locked
    ///
    /// // 12.5 Mbaud
    /// let mut bm1370 = BM1370::default();
    /// let mut last = None;
    /// while let Some(step) = bm1370.set_baudrate_next(12_500_000, 12, 9, 2) {
    ///     last = Some(step);
    /// }
    /// assert_eq!(last.unwrap().cmd[5..10], [FastUARTConfigurationV2::ADDR, 0x84, 0x50, 0x03, 0x00]);
    /// ```
    fn set_baudrate_next(
        &mut self,
        baudrate: u32,
        chain_domain_cnt: usize,
        domain_asic_cnt: usize,
        asic_addr_interval: usize,
    ) -> Option<CmdDelay> {
        let sub_seq1_start = 0;
        let sub_seq2_start = sub_seq1_start + chain_domain_cnt;
        let sub_seq3_start = sub_seq2_start + 1;
        let sub_seq4_start = sub_seq3_start + chain_domain_cnt;
        let sub_seq5_start = sub_seq4_start + chain_domain_cnt;
        let sub_seq6_start = sub_seq5_start + 1;
        let end = sub_seq6_start + 1;
        match self.seq_step {
            SequenceStep::Baudrate(step) => {
                if (sub_seq1_start..sub_seq2_start).contains(&step) {
                    self.seq_step = SequenceStep::Baudrate(step + 1);
                    // the last chip of each voltage domain gets a stronger CLKO driver
                    // (S21 XP: 0x0001_3111, S21 Pro: 0x0001_f111)
                    // (iterating voltage domain in decreasing chip address order)
                    let dom = sub_seq2_start - step - 1;
                    let io_drv_st_cfg = IoDriverStrenghtConfiguration(
                        *self
                            .registers
                            .get(&IoDriverStrenghtConfiguration::ADDR)
                            .unwrap(),
                    )
                    .set_strenght(DriverSelect::CLKO, self.board.domain_end_clko_strength)
                    .val();
                    // do not save any chip-specific value
                    Some(CmdDelay {
                        cmd: Command::write_reg(
                            IoDriverStrenghtConfiguration::ADDR,
                            io_drv_st_cfg,
                            Destination::Chip(
                                (((dom + 1) * domain_asic_cnt - 1) * asic_addr_interval) as u8,
                            ),
                        ),
                        delay_ms: 0,
                    })
                } else if step == sub_seq2_start {
                    self.seq_step = SequenceStep::Baudrate(sub_seq3_start);
                    let rosc = RoscPadDisable(*self.registers.get(&RoscPadDisable::ADDR).unwrap())
                        .disable()
                        .val();
                    self.registers.insert(RoscPadDisable::ADDR, rosc).unwrap();
                    Some(CmdDelay {
                        cmd: Command::write_reg(RoscPadDisable::ADDR, rosc, Destination::All),
                        delay_ms: 0,
                    })
                } else if (sub_seq3_start..sub_seq4_start).contains(&step) {
                    // first and last chip of each voltage domain should have UARTRelay with
                    // GAP_CNT=domain_asic_num*(chain_domain_num-domain_i)+14
                    // RO_REL_EN=CO_REL_EN=1
                    // (iterating voltage domain in decreasing chip address order)
                    self.seq_step = SequenceStep::Baudrate(step + chain_domain_cnt);
                    // jump to next sub-seq to alternate
                    let dom = sub_seq4_start - step - 1;
                    let uart_delay = UARTRelay(*self.registers.get(&UARTRelay::ADDR).unwrap())
                        .set_gap_cnt(
                            (domain_asic_cnt as u16) * ((chain_domain_cnt as u16) - (dom as u16))
                                + 14,
                        )
                        .enable_ro_relay()
                        .enable_co_relay()
                        .val();
                    // do not save any chip-specific value
                    Some(CmdDelay {
                        cmd: Command::write_reg(
                            UARTRelay::ADDR,
                            uart_delay,
                            Destination::Chip((dom * domain_asic_cnt * asic_addr_interval) as u8),
                        ),
                        delay_ms: 0,
                    })
                } else if (sub_seq4_start..sub_seq5_start).contains(&step) {
                    // same for last chip of each voltage domain
                    self.seq_step = SequenceStep::Baudrate(if step == sub_seq5_start - 1 {
                        sub_seq5_start
                    } else {
                        step - chain_domain_cnt + 1
                    });
                    // jump back to previous sub-seq to alternate
                    let dom = sub_seq5_start - step - 1;
                    let uart_delay = UARTRelay(*self.registers.get(&UARTRelay::ADDR).unwrap())
                        .set_gap_cnt(
                            (domain_asic_cnt as u16) * ((chain_domain_cnt as u16) - (dom as u16))
                                + 14,
                        )
                        .enable_ro_relay()
                        .enable_co_relay()
                        .val();
                    // do not save any chip-specific value
                    Some(CmdDelay {
                        cmd: Command::write_reg(
                            UARTRelay::ADDR,
                            uart_delay,
                            Destination::Chip(
                                (((dom + 1) * domain_asic_cnt - 1) * asic_addr_interval) as u8,
                            ),
                        ),
                        delay_ms: if step == sub_seq5_start - 1 { 200 } else { 0 },
                    })
                } else if step == sub_seq5_start {
                    if baudrate <= self.input_clock_freq.to_raw() as u32 / 8 {
                        self.seq_step = SequenceStep::Baudrate(end);
                        let fbase = self.input_clock_freq.to_raw() as u32;
                        let bt8d = (fbase / (8 * baudrate)) - 1;
                        let fast_uart_cfg = FastUARTConfigurationV2(
                            *self.registers.get(&FastUARTConfigurationV2::ADDR).unwrap(),
                        )
                        .clr_b28()
                        // .set_b24()
                        .set_bclk_sel(BaudrateClockSelectV2::Clki)
                        .set_bt8d(bt8d as u8)
                        .val();
                        self.registers
                            .insert(FastUARTConfigurationV2::ADDR, fast_uart_cfg)
                            .unwrap();
                        Some(CmdDelay {
                            cmd: Command::write_reg(
                                FastUARTConfigurationV2::ADDR,
                                fast_uart_cfg,
                                Destination::All,
                            ),
                            delay_ms: 200,
                        })
                    } else {
                        self.seq_step = SequenceStep::Baudrate(sub_seq6_start);
                        // PLL1 at a 2400 MHz VCO, LOCKED written clear
                        self.plls[BM1370_PLL_ID_UART]
                            .enable()
                            .lock()
                            .set_vco_high_freq()
                            .set_fb_div(UART_PLL_FB_DIV)
                            .set_ref_div(1)
                            .set_post1_div(1)
                            .set_post2_div(1);
                        let pll1 = self.plls[BM1370_PLL_ID_UART];
                        self.registers
                            .insert(PLL1Parameter::ADDR, pll1.parameter())
                            .unwrap();
                        Some(CmdDelay {
                            cmd: Command::write_reg(
                                PLL1Parameter::ADDR,
                                pll1.parameter_to_write(),
                                Destination::All,
                            ),
                            delay_ms: 10,
                        })
                    }
                } else if step == sub_seq6_start {
                    self.seq_step = SequenceStep::Baudrate(end);
                    // UART clock: PLL1's VCO divided by USRC_DIV + 1
                    let fbase = (self.plls[BM1370_PLL_ID_UART]
                        .vco_freq(self.input_clock_freq)
                        .to_raw()
                        / (UART_USRC_DIV as u64 + 1)) as u32;
                    if baudrate > fbase / 8 {
                        warn!("{} baud is above {} baud", baudrate, fbase / 8);
                    }
                    let bt8d = (fbase / (8 * baudrate)).saturating_sub(1);
                    // VCO_CLK_EN (bit 31) set, DSCLK_SEL (28:27) 0, BCLK_SEL (26) 1,
                    // USRC_DIV (25:20) 5
                    let fast_uart_cfg = FastUARTConfigurationV2(
                        *self.registers.get(&FastUARTConfigurationV2::ADDR).unwrap(),
                    )
                    .set_b31()
                    .clr_b28()
                    .set_bclk_sel(BaudrateClockSelectV2::Pll1)
                    .clr_b24()
                    .set_pll1_div4(UART_USRC_DIV)
                    .set_bt8d(bt8d as u8)
                    .val();
                    self.registers
                        .insert(FastUARTConfigurationV2::ADDR, fast_uart_cfg)
                        .unwrap();
                    Some(CmdDelay {
                        cmd: Command::write_reg(
                            FastUARTConfigurationV2::ADDR,
                            fast_uart_cfg,
                            Destination::All,
                        ),
                        delay_ms: 200,
                    })
                } else if step == end {
                    self.seq_step = SequenceStep::None;
                    None
                } else {
                    unreachable!("step={}", step)
                }
            }
            _ => {
                // authorize a SetBaudrate sequence start whatever the current step was
                self.seq_step = SequenceStep::Baudrate(sub_seq1_start);
                let io_drv_st_cfg = IoDriverStrenghtConfiguration(
                    *self
                        .registers
                        .get(&IoDriverStrenghtConfiguration::ADDR)
                        .unwrap(),
                )
                .set_strenght(DriverSelect::RF, 0)
                .disable(DriverRSelect::D3R)
                .disable(DriverRSelect::D2R)
                .disable(DriverRSelect::D1R)
                .disable(DriverRSelect::D0R)
                .set_strenght(DriverSelect::RO, 1)
                .set_strenght(DriverSelect::CLKO, 1)
                .set_strenght(DriverSelect::NRSTO, 1)
                .set_strenght(DriverSelect::BO, 1)
                .set_strenght(DriverSelect::CO, 1)
                .val();
                self.registers
                    .insert(IoDriverStrenghtConfiguration::ADDR, io_drv_st_cfg)
                    .unwrap();
                Some(CmdDelay {
                    cmd: Command::write_reg(
                        IoDriverStrenghtConfiguration::ADDR,
                        io_drv_st_cfg,
                        Destination::All,
                    ),
                    delay_ms: 0,
                })
            }
        }
    }

    /// ## Reset the Chip Cores command list
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    /// use bm13xx_asic::{core_register::*, register::*, Asic, CmdDelay};
    /// use bm13xx_protocol::command::Destination;
    ///
    /// let mut bm1370 = BM1370::default();
    /// assert_eq!(bm1370.reset_core_next(Destination::All), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0xa8, 0x00, 0x07, 0x00, 0x00, 0x03], delay_ms: 0}));
    /// assert_eq!(bm1370.reset_core_next(Destination::All), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x18, 0xf0, 0x00, 0xc1, 0x00, 0x04], delay_ms: 100}));
    /// assert_eq!(bm1370.reset_core_next(Destination::All), None);
    /// let mut bm1370 = BM1370::default();
    /// assert_eq!(bm1370.reset_core_next(Destination::Chip(0)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x00, 0xa8, 0x00, 0x07, 0x01, 0xf0, 0x15], delay_ms: 10}));
    /// assert_eq!(bm1370.reset_core_next(Destination::Chip(0)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x00, 0x18, 0xf0, 0x00, 0xc1, 0x00, 0x0c], delay_ms: 10}));
    /// assert_eq!(bm1370.reset_core_next(Destination::Chip(0)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x00, 0x3c, 0x80, 0x00, 0x8B, 0x00, 0x1a], delay_ms: 10}));
    // assert_eq!(bm1370.reset_core_next(Destination::Chip(0)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x00, 0x3c, 0x80, 0x00, 0x80, 0x0c, 0x19], delay_ms: 10})); // S21Pro
    /// assert_eq!(bm1370.reset_core_next(Destination::Chip(0)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x00, 0x3c, 0x80, 0x00, 0x80, 0x10, 0x1a], delay_ms: 10})); // S21XP
    /// assert_eq!(bm1370.reset_core_next(Destination::Chip(0)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x00, 0x3c, 0x80, 0x00, 0x82, 0xaa, 0x05], delay_ms: 10}));
    /// assert_eq!(bm1370.reset_core_next(Destination::Chip(0)), None);
    /// ```
    fn reset_core_next(&mut self, dest: Destination) -> Option<CmdDelay> {
        if dest == Destination::All {
            match self.seq_step {
                SequenceStep::ResetCore(step) => match step {
                    0 => {
                        self.seq_step = SequenceStep::ResetCore(1);
                        let misc =
                            MiscControlV2(*self.registers.get(&MiscControlV2::ADDR).unwrap())
                                .set_core_return_nonce(0xf)
                                .set_b27_26(0)
                                .set_b25_24(0)
                                .set_b19_16(0)
                                .val();
                        self.registers.insert(MiscControlV2::ADDR, misc).unwrap();
                        Some(CmdDelay {
                            cmd: Command::write_reg(MiscControlV2::ADDR, misc, dest),
                            delay_ms: 100,
                        })
                    }
                    1 => {
                        self.seq_step = SequenceStep::None;
                        None
                    }
                    _ => unreachable!(),
                },
                _ => {
                    // authorize a ResetCore sequence start whatever the current step was
                    self.seq_step = SequenceStep::ResetCore(0);
                    let soft_reset_ctrl =
                        SoftResetControl(*self.registers.get(&SoftResetControl::ADDR).unwrap())
                            .clr_b10()
                            .clr_b8()
                            .set_b7_4(0)
                            .set_b3_0(0)
                            .val();
                    self.registers
                        .insert(SoftResetControl::ADDR, soft_reset_ctrl)
                        .unwrap();
                    Some(CmdDelay {
                        cmd: Command::write_reg(SoftResetControl::ADDR, soft_reset_ctrl, dest),
                        delay_ms: 0,
                    })
                }
            }
        } else {
            match self.seq_step {
                SequenceStep::ResetCore(step) => match step {
                    0 => {
                        self.seq_step = SequenceStep::ResetCore(1);
                        let misc =
                            MiscControlV2(*self.registers.get(&MiscControlV2::ADDR).unwrap())
                                .set_core_return_nonce(0xf)
                                .set_b27_26(0)
                                .set_b25_24(0)
                                .set_b19_16(0)
                                .val();
                        self.registers.insert(MiscControlV2::ADDR, misc).unwrap();
                        Some(CmdDelay {
                            cmd: Command::write_reg(MiscControlV2::ADDR, misc, dest),
                            delay_ms: 10,
                        })
                    }
                    1 => {
                        self.seq_step = SequenceStep::ResetCore(2);
                        // let core_reg_11 =
                        //     ClockSelectCtrl(*self.core_registers.get(&ClockSelectCtrl::ID).unwrap())
                        //         .val();
                        let core_reg_11 = 0x00;
                        self.core_registers
                            .insert(ClockSelectCtrl::ID, core_reg_11)
                            .unwrap();
                        Some(CmdDelay {
                            cmd: Command::write_reg(
                                CoreRegisterControl::ADDR,
                                CoreRegisterControl::write_core_reg(
                                    0,
                                    ClockSelectCtrl(core_reg_11),
                                ),
                                dest,
                            ),
                            delay_ms: 10,
                        })
                    }
                    2 => {
                        self.seq_step = SequenceStep::ResetCore(3);
                        // S21 Pro uses pwth 3 (0x0c), S21 XP pwth 4 (0x10)
                        let clk_dly_ctrl = ClockDelayCtrlV3(0)
                            .set_ccdly(0)
                            .set_pwth(self.board.clock_delay_pwth)
                            .disable_sweep_frequency_mode()
                            .val();
                        self.core_registers
                            .insert(ClockDelayCtrlV3::ID, clk_dly_ctrl)
                            .unwrap();
                        Some(CmdDelay {
                            cmd: Command::write_reg(
                                CoreRegisterControl::ADDR,
                                CoreRegisterControl::write_core_reg(
                                    0,
                                    ClockDelayCtrlV3(clk_dly_ctrl),
                                ),
                                dest,
                            ),
                            delay_ms: 10,
                        })
                    }
                    3 => {
                        self.seq_step = SequenceStep::ResetCore(4);
                        let core_reg2 = 0xAA;
                        self.core_registers
                            .insert(CoreEnableV2::ID, core_reg2)
                            .unwrap();
                        Some(CmdDelay {
                            cmd: Command::write_reg(
                                CoreRegisterControl::ADDR,
                                CoreRegisterControl::write_core_reg(0, CoreEnableV2(core_reg2)),
                                dest,
                            ),
                            delay_ms: 10,
                        })
                    }
                    4 => {
                        self.seq_step = SequenceStep::None;
                        None
                    }
                    _ => unreachable!(),
                },
                _ => {
                    // authorize a ResetCore sequence start whatever the current step was
                    self.seq_step = SequenceStep::ResetCore(0);
                    let soft_rst_ctrl =
                        SoftResetControl(*self.registers.get(&SoftResetControl::ADDR).unwrap())
                            .clr_b10()
                            .set_b8()
                            .set_b7_4(0xf)
                            .set_b3_0(0)
                            .val();
                    self.registers
                        .insert(SoftResetControl::ADDR, soft_rst_ctrl)
                        .unwrap();
                    Some(CmdDelay {
                        cmd: Command::write_reg(SoftResetControl::ADDR, soft_rst_ctrl, dest),
                        delay_ms: 10,
                    })
                }
            }
        }
    }

    /// ## Send Hash Frequency command list
    ///
    /// ### Example
    /// ```
    /// use bm1370::{BM1370, BM1370_PLL_ID_HASH};
    /// use bm13xx_asic::{register::*, Asic, CmdDelay};
    /// use fugit::HertzU64;
    ///
    /// let mut bm1370 = BM1370::default();
    /// // once before the first ramp
    /// assert_eq!(bm1370.set_hash_freq_next(HertzU64::MHz(75)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0xb9, 0x00, 0x00, 0x44, 0x80, 0x0d], delay_ms: 20}));
    /// assert_eq!(bm1370.set_hash_freq_next(HertzU64::MHz(75)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x54, 0x00, 0x00, 0x00, 0x02, 0x18], delay_ms: 100}));
    /// assert_eq!(bm1370.set_hash_freq_next(HertzU64::MHz(75)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0xb9, 0x00, 0x00, 0x44, 0x80, 0x0d], delay_ms: 20}));
    /// assert_eq!(bm1370.set_hash_freq_next(HertzU64::MHz(75)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x3c, 0x80, 0x00, 0x8d, 0xee, 0x1b], delay_ms: 10}));
    /// assert_eq!(bm1370.set_hash_freq_next(HertzU64::MHz(75)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x70, 0x00, 0x00, 0x00, 0x00, 24], delay_ms: 2}));
    /// assert_eq!(bm1370.set_hash_freq_next(HertzU64::MHz(75)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x08, 0x40, 0xb4, 0x02, 0x74, 0x18], delay_ms: 400}));
    // assert_eq!(bm1370.set_hash_freq_next(HertzU64::MHz(75)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x08, 0x40, 0xa2, 0x02, 0x55, 0x30], delay_ms: 400})); // seen on S21XP, but equivalent
    /// assert_eq!(bm1370.set_hash_freq_next(HertzU64::MHz(75)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x08, 0x40, 0xaf, 0x02, 0x64, 0x08], delay_ms: 400}));
    /// assert_eq!(bm1370.set_hash_freq_next(HertzU64::MHz(75)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x08, 0x40, 0xb0, 0x02, 0x73, 0x0c], delay_ms: 400}));
    // assert_eq!(bm1370.set_hash_freq_next(HertzU64::MHz(75)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x08, 0x40, 0xa5, 0x02, 0x54, 0x09], delay_ms: 400})); // seen on S21XP, but equivalent
    /// assert_eq!(bm1370.set_hash_freq_next(HertzU64::MHz(75)), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x08, 0x40, 0xa8, 0x02, 0x63, 0x11], delay_ms: 400}));
    /// assert_eq!(bm1370.set_hash_freq_next(HertzU64::MHz(75)), None);
    /// assert_eq!(bm1370.plls[BM1370_PLL_ID_HASH].parameter(), 0xc0a8_0263);
    /// // the last word sent is the target, even off the 6.25 MHz grid
    /// let mut last = [0; 11];
    /// while let Some(step) = bm1370.set_hash_freq_next(HertzU64::MHz(80)) {
    ///     last = step.cmd;
    /// }
    /// assert_eq!(last[6..10], bm1370.plls[BM1370_PLL_ID_HASH].parameter_to_write().to_be_bytes());
    /// // and going down, without the writes done before the first ramp
    /// assert_eq!(bm1370.set_hash_freq_next(HertzU64::MHz(75)).unwrap().cmd[5], PLL0Divider::ADDR);
    /// while let Some(step) = bm1370.set_hash_freq_next(HertzU64::MHz(75)) {
    ///     last = step.cmd;
    /// }
    /// assert_eq!(last[6..10], bm1370.plls[BM1370_PLL_ID_HASH].parameter_to_write().to_be_bytes());
    /// ```
    fn set_hash_freq_next(&mut self, target_freq: HertzU64) -> Option<CmdDelay> {
        match self.seq_step {
            SequenceStep::HashFreq(1) => {
                self.seq_step = SequenceStep::None;
                None
            }
            SequenceStep::HashFreq(PREPARE_STEP) => {
                self.seq_step = SequenceStep::HashFreq(PREPARE_STEP + 1);
                // [55, AA, 51, 09, 00, 54, 00, 00, 00, 02, 18]
                let ana_mux_ctrl =
                    AnalogMuxControlV2(*self.registers.get(&AnalogMuxControlV2::ADDR).unwrap())
                        .set_diode_vdd_mux_sel(2)
                        .val();
                self.registers
                    .insert(AnalogMuxControlV2::ADDR, ana_mux_ctrl)
                    .unwrap();
                Some(CmdDelay {
                    cmd: Command::write_reg(
                        AnalogMuxControlV2::ADDR,
                        ana_mux_ctrl,
                        Destination::All,
                    ),
                    delay_ms: 100,
                })
            }
            SequenceStep::HashFreq(step) if step == PREPARE_STEP + 1 => {
                self.seq_step = SequenceStep::HashFreq(PREPARE_STEP + 2);
                // [55, AA, 51, 09, 00, B9, 00, 00, 44, 80, 0D] again
                Some(self.write_adc_ctrl1())
            }
            SequenceStep::HashFreq(step) if step == PREPARE_STEP + 2 => {
                self.seq_step = SequenceStep::HashFreq(PREPARE_STEP + 3);
                self.hash_freq_prepared = true;
                // [55, AA, 51, 09, 00, 3C, 80, 00, 8D, EE, 1B]
                let core_reg13 = 0xee;
                self.core_registers
                    .insert(NonceBinOverflowControl::ID, core_reg13)
                    .unwrap();
                Some(CmdDelay {
                    cmd: Command::write_reg(
                        CoreRegisterControl::ADDR,
                        CoreRegisterControl::write_core_reg(0, NonceBinOverflowControl(core_reg13)),
                        Destination::All,
                    ),
                    delay_ms: 10,
                })
            }
            SequenceStep::HashFreq(step) if step == PREPARE_STEP + 3 => {
                Some(self.hash_freq_start())
            }
            SequenceStep::HashFreq(_) => {
                let step = HertzU64::kHz(6250);
                let current = self.hash_freq();
                let freq = if current + step < target_freq {
                    current + step
                } else if current > target_freq + step {
                    current - step
                } else {
                    target_freq
                };
                let prev_pll0_param = self.plls[BM1370_PLL_ID_HASH].parameter();
                self.set_hash_freq(freq);
                let pll0_param = self.plls[BM1370_PLL_ID_HASH].parameter();
                // stop at the target, or if the PLL can't get closer to it
                if freq == target_freq || pll0_param == prev_pll0_param {
                    self.seq_step = SequenceStep::HashFreq(1);
                }
                self.registers
                    .insert(PLL0Parameter::ADDR, pll0_param)
                    .unwrap();
                Some(CmdDelay {
                    cmd: Command::write_reg(
                        PLL0Parameter::ADDR,
                        self.plls[BM1370_PLL_ID_HASH].parameter_to_write(),
                        Destination::All,
                    ),
                    delay_ms: 400,
                })
            }
            _ => {
                // authorize a SetHashFreq sequence start whatever the current step was
                if self.hash_freq_prepared {
                    Some(self.hash_freq_start())
                } else {
                    // Before the first ramp: AdcCtrl1, AnalogMuxControl, AdcCtrl1 again and
                    // NonceBinOverflowControl to all chips.
                    // [55, AA, 51, 09, 00, B9, 00, 00, 44, 80, 0D]
                    self.seq_step = SequenceStep::HashFreq(PREPARE_STEP);
                    Some(self.write_adc_ctrl1())
                }
            }
        }
    }

    /// ## Set the hash frequency of one chip
    ///
    /// One `PLL0Parameter` write to `dest`, without ramp. `hash_freq()` keeps the frequency of the
    /// whole chain.
    ///
    /// ### Example
    /// ```
    /// use bm1370::{BM1370, BM1370_PLL_ID_HASH};
    /// use bm13xx_asic::{register::PLL0Parameter, Asic};
    /// use bm13xx_protocol::command::Destination;
    /// use fugit::HertzU64;
    ///
    /// let mut bm1370 = BM1370::default();
    /// let step = bm1370.set_chip_hash_freq_next(Destination::Chip(4), HertzU64::MHz(75)).unwrap();
    /// assert_eq!(step.cmd[2..6], [0x41, 0x09, 0x04, PLL0Parameter::ADDR]);
    /// let mut at_75_mhz = BM1370::default();
    /// at_75_mhz.set_hash_freq(HertzU64::MHz(75));
    /// assert_eq!(step.cmd[6..10], at_75_mhz.plls[BM1370_PLL_ID_HASH].parameter_to_write().to_be_bytes());
    /// assert_eq!(bm1370.set_chip_hash_freq_next(Destination::Chip(4), HertzU64::MHz(75)), None);
    /// assert_eq!(bm1370.hash_freq(), HertzU64::MHz(50));
    /// ```
    fn set_chip_hash_freq_next(&mut self, dest: Destination, freq: HertzU64) -> Option<CmdDelay> {
        match self.seq_step {
            SequenceStep::ChipHashFreq(_) => {
                self.seq_step = SequenceStep::None;
                None
            }
            _ => {
                self.seq_step = SequenceStep::ChipHashFreq(0);
                let mut pll = self.plls[BM1370_PLL_ID_HASH];
                pll.set_frequency(self.input_clock_freq, BM1370_PLL_OUT_HASH, freq, false);
                Some(CmdDelay {
                    cmd: Command::write_reg(PLL0Parameter::ADDR, pll.parameter_to_write(), dest),
                    delay_ms: 0,
                })
            }
        }
    }

    /// ## Index of the chip that found a nonce
    ///
    /// With version rolling, once the nonce range is split between the chips
    /// (`split_nonce_between_chips_next()`), chip `i` of `n` covers the nonces whose bits 24:9,
    /// read most significant byte first (`nonce.swap_bytes()`), are from `⌈i × 0x10000 / n⌉` on.
    /// Without version rolling, `None`.
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    /// use bm13xx_asic::Asic;
    ///
    /// let bm1370 = BM1370::default();
    /// // response bytes 2-5: fe 07 e3 ff, offset 0x03f1, chip 1 of 65
    /// assert_eq!(bm1370.nonce_chip_index(0xffe3_07fe, true, 65, 2), Some(1));
    /// assert_eq!(bm1370.nonce_chip_index(0xfe00_01ffu32.swap_bytes(), true, 65, 2), Some(0));
    /// assert_eq!(bm1370.nonce_chip_index(0xfe07_e1ffu32.swap_bytes(), true, 65, 2), Some(0));
    /// assert_eq!(bm1370.nonce_chip_index(0xfe07_e3ffu32.swap_bytes(), true, 65, 2), Some(1));
    /// assert_eq!(bm1370.nonce_chip_index(0xfe0f_c3ffu32.swap_bytes(), true, 65, 2), Some(2));
    /// assert_eq!(bm1370.nonce_chip_index(0x01ff_ffffu32.swap_bytes(), true, 65, 2), Some(64));
    /// assert_eq!(bm1370.nonce_chip_index(0xfe0f_c3ffu32.swap_bytes(), false, 65, 2), None);
    /// ```
    fn nonce_chip_index(
        &self,
        nonce: u32,
        version_rolling: bool,
        chain_asic_num: usize,
        _asic_addr_interval: usize,
    ) -> Option<usize> {
        if !version_rolling {
            return None;
        }
        Some((((nonce.swap_bytes() >> 9) & 0xffff) as usize * chain_asic_num) >> 16)
    }

    /// ## Send Split Nonce Between Chips command list
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    /// use bm13xx_asic::{Asic, CmdDelay};
    ///
    /// let mut bm1370 = BM1370::default(); // S21Pro case
    /// assert_eq!(bm1370.split_nonce_between_chips_next(65, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x00, 0x0c, 0x80, 0x00, 0x00, 0x00, 0x1a], delay_ms: 0}));
    /// assert_eq!(bm1370.split_nonce_between_chips_next(65, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x02, 0x0c, 0x80, 0x00, 0x03, 0xf1, 0x03], delay_ms: 0}));
    /// assert_eq!(bm1370.split_nonce_between_chips_next(65, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x04, 0x0c, 0x80, 0x00, 0x07, 0xe1, 0x02], delay_ms: 0}));
    /// assert_eq!(bm1370.split_nonce_between_chips_next(65, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x06, 0x0c, 0x80, 0x00, 0x0b, 0xd1, 0x12], delay_ms: 0}));
    /// assert_eq!(bm1370.split_nonce_between_chips_next(65, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x08, 0x0c, 0x80, 0x00, 0x0f, 0xc1, 0x00], delay_ms: 0}));
    /// assert_eq!(bm1370.split_nonce_between_chips_next(65, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x41, 0x09, 0x0a, 0x0c, 0x80, 0x00, 0x13, 0xb2, 0x0b], delay_ms: 0}));
    // assert_eq!(bm1370.split_nonce_between_chips_next(65, 2), None);
    /// ```
    fn split_nonce_between_chips_next(
        &mut self,
        chain_asic_num: usize,
        asic_addr_interval: usize,
    ) -> Option<CmdDelay> {
        match self.seq_step {
            SequenceStep::SplitNonce(step) if step > 0 && step < chain_asic_num => {
                self.seq_step = SequenceStep::SplitNonce(step + 1);
                let cno = ChipNonceOffsetV2::new(step, chain_asic_num).val();
                if step == 1 {
                    self.cno_interval = ChipNonceOffsetV2(cno).offset() as usize;
                }
                self.registers.insert(ChipNonceOffsetV2::ADDR, cno).unwrap();
                Some(CmdDelay {
                    cmd: Command::write_reg(
                        ChipNonceOffsetV2::ADDR,
                        cno,
                        Destination::Chip((step * asic_addr_interval) as u8),
                    ),
                    delay_ms: 0,
                })
            }
            SequenceStep::SplitNonce(step) if step == chain_asic_num => {
                self.seq_step = SequenceStep::None;
                None
            }
            _ => {
                // authorize a VersionRolling sequence start whatever the current step was
                self.seq_step = SequenceStep::SplitNonce(1);
                let cno = ChipNonceOffsetV2::new(0, chain_asic_num).val();
                self.registers.insert(ChipNonceOffsetV2::ADDR, cno).unwrap();
                Some(CmdDelay {
                    cmd: Command::write_reg(ChipNonceOffsetV2::ADDR, cno, Destination::Chip(0)),
                    delay_ms: 0,
                })
            }
        }
    }

    /// ## Set the hash counting number of chips at `hash_freq`
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    /// use bm13xx_asic::{register::HashCountingNumber, Asic};
    /// use fugit::HertzU64;
    ///
    /// let mut bm1370 = BM1370::default(); // at its reset frequency
    /// let step = bm1370.set_hash_counting_next(HertzU64::MHz(448), 91, 2).unwrap();
    /// assert_eq!(step.cmd[5..10], [HashCountingNumber::ADDR, 0x00, 0x00, 0x1d, 0x06]);
    /// assert_eq!(bm1370.set_hash_counting_next(HertzU64::MHz(448), 91, 2), None);
    /// ```
    fn set_hash_counting_next(
        &mut self,
        hash_freq: HertzU64,
        chain_asic_num: usize,
        _asic_addr_interval: usize,
    ) -> Option<CmdDelay> {
        match self.seq_step {
            SequenceStep::HashCounting(_) => {
                self.seq_step = SequenceStep::None;
                None
            }
            _ => {
                // authorize a HashCounting sequence start whatever the current step was
                self.seq_step = SequenceStep::HashCounting(0);
                let hcn = Self::hash_counting_number_at(
                    // a board's own number holds up to the frequency it is for
                    self.board
                        .hash_counting_freq
                        .map_or(hash_freq, |freq| freq.max(hash_freq)),
                    chain_asic_num,
                );
                Some(self.hash_counting_step(hcn))
            }
        }
    }

    /// ## Send Enable Version Rolling command list
    ///
    /// ### Example
    /// ```
    /// use bm1370::{BoardConfig, BM1370};
    /// use bm13xx_asic::{Asic, CmdDelay};
    ///
    /// let mut bm1370 = BM1370::default(); // computed at the 50 MHz reset frequency
    /// let hcn = bm1370.set_version_rolling_next(0x1fff_e000, 91, 2).unwrap();
    /// assert_eq!(hcn.cmd[5..10], [0x10, 0x00, 0x01, 0x1c, 0xf2]); // 72946
    /// assert_eq!(bm1370.set_version_rolling_next(0x1fff_e000, 91, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0xa4, 0x90, 0x00, 0xff, 0xff, 0x1c], delay_ms: 1}));
    /// assert_eq!(bm1370.set_version_rolling_next(0x1fff_e000, 91, 2), None);
    /// assert_eq!(bm1370.registers.get(&0xa4), Some(&0x8000_ffff)); // bit 28 is not stored
    ///
    /// let mut bm1370 = BM1370::new_with_board(BoardConfig::S21_XP);
    /// assert_eq!(bm1370.set_version_rolling_next(0x1fff_e000, 91, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x10, 0x00, 0x00, 0x1a, 0x44, 0x17], delay_ms: 1})); // S21XP
    /// assert_eq!(bm1370.set_version_rolling_next(0x1fff_e000, 91, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0xa4, 0x90, 0x00, 0xff, 0xff, 0x1c], delay_ms: 1}));
    /// assert_eq!(bm1370.set_version_rolling_next(0x1fff_e000, 91, 2), None);
    ///
    /// let mut bm1370 = BM1370::new_with_board(BoardConfig::S21_PRO);
    /// assert_eq!(bm1370.set_version_rolling_next(0x1fff_e000, 65, 2), Some(CmdDelay{cmd: [0x55, 0xaa, 0x51, 0x09, 0x00, 0x10, 0x00, 0x00, 0x1e, 0xb5, 0x0f], delay_ms: 1})); // S21Pro
    /// ```
    fn set_version_rolling_next(
        &mut self,
        mask: u32,
        chain_asic_num: usize,
        _asic_addr_interval: usize,
    ) -> Option<CmdDelay> {
        match self.seq_step {
            SequenceStep::VersionRolling(step) => match step {
                0 => {
                    self.seq_step = SequenceStep::VersionRolling(1);
                    let vers_roll = MidstateCalc(*self.registers.get(&MidstateCalc::ADDR).unwrap())
                        .enable()
                        .set_mask(mask)
                        .val();
                    // the chip does not store bit 28
                    self.registers
                        .insert(MidstateCalc::ADDR, vers_roll & !(1 << 28))
                        .unwrap();
                    Some(CmdDelay {
                        cmd: Command::write_reg(MidstateCalc::ADDR, vers_roll, Destination::All),
                        delay_ms: 1,
                    })
                }
                1 => {
                    self.seq_step = SequenceStep::None;
                    None
                }
                _ => unreachable!(),
            },
            _ => {
                // authorize a VersionRolling sequence start whatever the current step was
                self.seq_step = SequenceStep::VersionRolling(0);
                let hcn = self.hash_counting_number(chain_asic_num);
                Some(self.hash_counting_step(hcn))
            }
        }
    }

    /// ## Supply voltage reading command list
    ///
    /// One of the four sense channels (0 to 3) through the ADC: four set-up writes, then ten
    /// conversions 60 ms apart, each read in `ADC_VOLTAGE_DATAOUT` (`0xBD`), and `AdcCtrl1` (`0xB9`)
    /// written back to its value from the init.
    ///
    /// The chip's core supply is split into four tiers in series, one per hash domain: channel
    /// `d` reads the tier of hash domain `d`. A hash domain run slower takes a larger share of
    /// the supply from the three others.
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    /// use bm1370::adc::SUPPLY_CONVERSIONS;
    /// use bm13xx_asic::{Asic, SensorStep};
    /// use bm13xx_protocol::command::Destination;
    ///
    /// let mut bm1370 = BM1370::default();
    /// let dest = Destination::Chip(0);
    /// let mut reads = 0;
    /// while let Some(step) = bm1370.supply_voltage_next(dest, 1) {
    ///     if let SensorStep::Read { reg_addr, .. } = step {
    ///         assert_eq!(reg_addr, 0xBD);
    ///         reads += 1;
    ///     }
    /// }
    /// assert_eq!(reads, SUPPLY_CONVERSIONS);
    /// assert_eq!(bm1370.supply_voltage_next(dest, 4), None);
    /// let samples = [0x8000_6000u32; SUPPLY_CONVERSIONS];
    /// assert_eq!(bm1370.supply_voltage_mv(0, &samples), Some(500.0));
    ///
    /// // the last step writes AdcCtrl1 back
    /// let mut last = None;
    /// while let Some(step) = bm1370.supply_voltage_next(dest, 1) {
    ///     last = Some(step);
    /// }
    /// let Some(SensorStep::Write(cmd)) = last else { panic!() };
    /// assert_eq!(cmd.cmd[5..10], [0xB9, 0x00, 0x00, 0x44, 0x80]);
    /// ```
    fn supply_voltage_next(&mut self, dest: Destination, channel: u8) -> Option<SensorStep> {
        let step = match self.seq_step {
            SequenceStep::SupplyVoltage(step) => step,
            _ => 0,
        };
        let out = SUPPLY_ADC.step(step, dest, channel).or_else(|| {
            // once, after the last conversion
            (step > 0 && SUPPLY_ADC.step(step - 1, dest, channel).is_some())
                .then(|| self.adc_ctrl1_back(dest))
        });
        self.seq_step = if out.is_some() {
            SequenceStep::SupplyVoltage(step + 1)
        } else {
            SequenceStep::None
        };
        out
    }

    fn supply_voltage_mv(&self, channel: u8, samples: &[u32]) -> Option<f32> {
        SUPPLY_ADC.millivolts(channel, samples)
    }

    /// ## Die temperature reading command list
    ///
    /// Through the ADC: two series of 21 conversions read in `ADC_VOLTAGE_DATAOUT` (`0xBD`), then
    /// `AdcCtrl1` (`0xB9`) written back to its value from the init.
    ///
    /// ### Example
    /// ```
    /// use bm1370::BM1370;
    /// use bm13xx_asic::{Asic, CmdDelay, SensorStep};
    /// use bm13xx_protocol::command::Destination;
    ///
    /// let mut bm1370 = BM1370::default();
    /// let dest = Destination::Chip(0);
    /// let mut writes = 0;
    /// let mut reads = 0;
    /// while let Some(step) = bm1370.die_temp_next(dest) {
    ///     match step {
    ///         SensorStep::Write(_) => writes += 1,
    ///         SensorStep::Read{reg_addr, ..} => {
    ///             assert_eq!(reg_addr, 0xBD);
    ///             reads += 1;
    ///         }
    ///     }
    /// }
    /// // AdcCtrl1 written back at the end
    /// assert_eq!((writes, reads), (3 + 21 * 2 + 4 + 21 * 2 + 1, 42));
    /// // a = 8000, b = 8100
    /// let mut samples = [8000u32; 42];
    /// for s in samples[21..].iter_mut() {
    ///     *s = 8100 << 16;
    /// }
    /// let t = bm1370.die_temp_celsius(&samples).unwrap();
    /// assert!((t - (16334.0 * 0.0309 - 769.25)).abs() < 0.001);
    /// assert_eq!(bm1370.die_temp_celsius(&samples[..41]), None);
    /// ```
    fn die_temp_next(&mut self, dest: Destination) -> Option<SensorStep> {
        const ADC_CTRL2: u8 = 0xBA;
        const ADC_CTRL3: u8 = 0xBB;
        const ADC_VOLTAGE_DATAOUT: u8 = 0xBD;
        const CONVERSIONS: usize = 21;
        // phase A: set-up, then CONVERSIONS x (start, ADC_CTRL1, read)
        const A_SETUP: [(u8, u32); 3] = [
            (AdcCtrl0::ADDR, 0x238C_000D),
            (ADC_CTRL2, 0x0004_0010),
            (ADC_CTRL3, 0x0334_0E80),
        ];
        const B_SETUP: [(u8, u32); 4] = [
            (AdcCtrl0::ADDR, 0x238C_E00D),
            (AdcCtrl1::ADDR, 0x3F01_41AF),
            (ADC_CTRL2, 0x0004_0010),
            (ADC_CTRL3, 0x0334_0E80),
        ];
        let step = match self.seq_step {
            SequenceStep::DieTemp(step) => step,
            _ => 0,
        };
        let a_end = A_SETUP.len() + CONVERSIONS * 3;
        let b_setup_end = a_end + B_SETUP.len();
        let b_end = b_setup_end + CONVERSIONS * 3;
        let write = |addr: u8, value: u32, delay_ms: u32| {
            SensorStep::Write(CmdDelay {
                cmd: Command::write_reg(addr, value, dest),
                delay_ms,
            })
        };
        let conversion = |i: usize, start: u32| match i % 3 {
            0 => write(AdcCtrl0::ADDR, start, 0),
            1 => write(AdcCtrl1::ADDR, 0x3F41_41AF, 60),
            _ => SensorStep::Read {
                reg_addr: ADC_VOLTAGE_DATAOUT,
                delay_ms: 0,
            },
        };
        let out = if step < A_SETUP.len() {
            let (addr, value) = A_SETUP[step];
            write(addr, value, if step + 1 == A_SETUP.len() { 20 } else { 0 })
        } else if step < a_end {
            conversion(step - A_SETUP.len(), 0x23AC_000D)
        } else if step < b_setup_end {
            let (addr, value) = B_SETUP[step - a_end];
            write(addr, value, if step + 1 == b_setup_end { 20 } else { 0 })
        } else if step < b_end {
            conversion(step - b_setup_end, 0x23AC_E00D)
        } else if step == b_end {
            self.adc_ctrl1_back(dest)
        } else {
            self.seq_step = SequenceStep::None;
            return None;
        };
        self.seq_step = SequenceStep::DieTemp(step + 1);
        Some(out)
    }

    fn die_temp_celsius(&self, samples: &[u32]) -> Option<f32> {
        if samples.len() != 42 {
            return None;
        }
        let mut dv0 = [0u16; 21];
        let mut dv1 = [0u16; 21];
        for i in 0..21 {
            dv0[i] = (samples[i] & 0x7FFF) as u16;
            dv1[i] = ((samples[21 + i] >> 16) & 0x7FFF) as u16;
        }
        adc_to_celsius(&dv0, &dv1)
    }
}
