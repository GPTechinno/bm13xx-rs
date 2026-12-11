use crate::register::Register;

/// # Auto Work Config register (`AUTO_WORK_CFG`)
///
/// What the chip puts on its cores by itself (`WKRCFG_DATA`, 12:0, enabled by `WKRCFG_EN`, 15:13).
/// Bits 7:0 hold the value last written to core register 0 of every core; bits 10:9 hold a
/// `CLK_SEL` (core register 11). While bit 15 is set, the chip writes that `CLK_SEL` to every core
/// again within a second, so that a core set to another clock source goes back to it: a
/// `CLK_SEL` written to one core, or to a hash domain's cores, holds only with bit 15 clear.
/// Reset value `0x0000B850` (BM1370, BM1372).
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub struct AutoWorkCfg(pub u32);
impl_boilerplate_for!(AutoWorkCfg);

impl AutoWorkCfg {
    pub const ADDR: u8 = 0xC4;

    const CORE_REG0_OFFSET: u8 = 0;
    const CLK_SEL_OFFSET: u8 = 9;
    const WKRCFG_DATA_OFFSET: u8 = 0;
    const WKRCFG_EN_OFFSET: u8 = 13;
    const CLK_SEL_EN_OFFSET: u8 = 15;

    const CORE_REG0_MASK: u32 = 0xff;
    const CLK_SEL_MASK: u32 = 0b11;
    const WKRCFG_DATA_MASK: u32 = 0x1fff;
    const WKRCFG_EN_MASK: u32 = 0b111;
    const CLK_SEL_EN_MASK: u32 = 0b1;

    /// ## Handle the `WKRCFG_EN` field.
    ///
    /// ### Example
    /// ```
    /// use bm13xx_asic::register::{AutoWorkCfg, Register};
    ///
    /// let mut awc = AutoWorkCfg(0x0000_b850); // BM1370 default value
    /// assert_eq!(awc.wkrcfg_en(), 0b101);
    /// assert_eq!(awc.set_wkrcfg_en(0b001).wkrcfg_en(), 0b001);
    /// assert_eq!(awc.val(), 0x0000_3850);
    /// assert_eq!(awc.set_wkrcfg_en(0b1000).wkrcfg_en(), 0b000); // out of bound value
    /// ```
    pub const fn wkrcfg_en(&self) -> u8 {
        ((self.0 >> Self::WKRCFG_EN_OFFSET) & Self::WKRCFG_EN_MASK) as u8
    }
    pub fn set_wkrcfg_en(&mut self, en: u8) -> &mut Self {
        self.0 &= !(Self::WKRCFG_EN_MASK << Self::WKRCFG_EN_OFFSET);
        self.0 |= (en as u32 & Self::WKRCFG_EN_MASK) << Self::WKRCFG_EN_OFFSET;
        self
    }

    /// ## Handle the `WKRCFG_DATA` field.
    ///
    /// ### Example
    /// ```
    /// use bm13xx_asic::register::{AutoWorkCfg, Register};
    ///
    /// let mut awc = AutoWorkCfg(0x0000_b850); // BM1370 default value
    /// assert_eq!(awc.wkrcfg_data(), 0x1850);
    /// assert_eq!(awc.set_wkrcfg_data(0x1010).wkrcfg_data(), 0x1010);
    /// assert_eq!(awc.val(), 0x0000_b010);
    /// ```
    pub const fn wkrcfg_data(&self) -> u16 {
        ((self.0 >> Self::WKRCFG_DATA_OFFSET) & Self::WKRCFG_DATA_MASK) as u16
    }
    pub fn set_wkrcfg_data(&mut self, data: u16) -> &mut Self {
        self.0 &= !(Self::WKRCFG_DATA_MASK << Self::WKRCFG_DATA_OFFSET);
        self.0 |= (data as u32 & Self::WKRCFG_DATA_MASK) << Self::WKRCFG_DATA_OFFSET;
        self
    }

    /// ## Handle the core register 0 value of `WKRCFG_DATA`.
    ///
    /// The value last written to core register 0 of every core.
    ///
    /// ### Example
    /// ```
    /// use bm13xx_asic::register::{AutoWorkCfg, Register};
    ///
    /// let mut awc = AutoWorkCfg(0x0000_b850); // BM1370 default value
    /// assert_eq!(awc.core_reg0(), 0x50);
    /// assert_eq!(awc.set_core_reg0(0x10).core_reg0(), 0x10);
    /// assert_eq!(awc.val(), 0x0000_b810);
    /// ```
    pub const fn core_reg0(&self) -> u8 {
        ((self.0 >> Self::CORE_REG0_OFFSET) & Self::CORE_REG0_MASK) as u8
    }
    pub fn set_core_reg0(&mut self, value: u8) -> &mut Self {
        self.0 &= !(Self::CORE_REG0_MASK << Self::CORE_REG0_OFFSET);
        self.0 |= (value as u32) << Self::CORE_REG0_OFFSET;
        self
    }

    /// ## Handle the `CLK_SEL` of `WKRCFG_DATA`.
    ///
    /// The clock source the chip puts on every core while [`AutoWorkCfg::clk_sel_en`] is set: 0
    /// PLL0, 1 PLL1, 2 and 3 PLL2 (see [`ClockSelectCtrl`](crate::core_register::ClockSelectCtrl)).
    ///
    /// ### Example
    /// ```
    /// use bm13xx_asic::register::{AutoWorkCfg, Register};
    ///
    /// let mut awc = AutoWorkCfg(0x0000_b010);
    /// assert_eq!(awc.clk_sel(), 0);
    /// assert_eq!(awc.set_clk_sel(1).clk_sel(), 1);
    /// assert_eq!(awc.val(), 0x0000_b210);
    /// assert_eq!(awc.set_clk_sel(4).clk_sel(), 0); // out of bound value
    /// ```
    pub const fn clk_sel(&self) -> u8 {
        ((self.0 >> Self::CLK_SEL_OFFSET) & Self::CLK_SEL_MASK) as u8
    }
    pub fn set_clk_sel(&mut self, clk_sel: u8) -> &mut Self {
        self.0 &= !(Self::CLK_SEL_MASK << Self::CLK_SEL_OFFSET);
        self.0 |= (clk_sel as u32 & Self::CLK_SEL_MASK) << Self::CLK_SEL_OFFSET;
        self
    }

    /// ## Handle bit 15 of `WKRCFG_EN`.
    ///
    /// Set, the chip writes [`AutoWorkCfg::clk_sel`] to every core again and again.
    ///
    /// ### Example
    /// ```
    /// use bm13xx_asic::register::{AutoWorkCfg, Register};
    ///
    /// let mut awc = AutoWorkCfg(0x0000_b010);
    /// assert!(awc.clk_sel_en());
    /// assert!(!awc.set_clk_sel_en(false).clk_sel_en());
    /// assert_eq!(awc.val(), 0x0000_3010);
    /// assert!(awc.set_clk_sel_en(true).clk_sel_en());
    /// ```
    pub const fn clk_sel_en(&self) -> bool {
        (self.0 >> Self::CLK_SEL_EN_OFFSET) & Self::CLK_SEL_EN_MASK != 0
    }
    pub fn set_clk_sel_en(&mut self, en: bool) -> &mut Self {
        self.0 &= !(Self::CLK_SEL_EN_MASK << Self::CLK_SEL_EN_OFFSET);
        self.0 |= (en as u32) << Self::CLK_SEL_EN_OFFSET;
        self
    }
}

impl core::fmt::Display for AutoWorkCfg {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("AutoWorkCfg")
            .field("wkrcfg_en", &self.wkrcfg_en())
            .field("clk_sel", &self.clk_sel())
            .field("core_reg0", &self.core_reg0())
            .finish()
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for AutoWorkCfg {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(
            fmt,
            "AutoWorkCfg {{ wkrcfg_en: {}, clk_sel: {}, core_reg0: {} }}",
            self.wkrcfg_en(),
            self.clk_sel(),
            self.core_reg0(),
        );
    }
}
