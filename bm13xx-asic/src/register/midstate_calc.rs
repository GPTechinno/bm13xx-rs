use crate::register::Register;

/// # MidstateCalc register
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub struct MidstateCalc(pub u32);
impl_boilerplate_for!(MidstateCalc);

impl MidstateCalc {
    pub const ADDR: u8 = 0xA4;

    const EN_OFFSET: u8 = 31;
    const EN2_OFFSET: u8 = 28;
    const MASK_OFFSET: u8 = 0;

    const EN_MASK: u32 = 0x1;
    const MASK_MASK: u32 = 0xffff;

    /// ## Handle the enabled field.
    ///
    /// Get and set the enabled state. Bit 31 (`MID_AUTO_GEN`) alone switches the nonce responses
    /// to 11 bytes with the version bits. `enable()` also sets bit 28, which the BM1366 stores and
    /// the BM1368, BM1370 and BM1372 do not (they read `0x9000_FFFF` back as `0x8000_FFFF`), so
    /// `enabled()` reads bit 31 only.
    ///
    /// ### Example
    ///
    /// ```
    /// use bm13xx_asic::register::{MidstateCalc, Register};
    ///
    /// let mut vers_roll = MidstateCalc(0x0000_FFFF);
    /// assert!(!vers_roll.enabled());
    /// assert!(vers_roll.enable().enabled());
    /// assert_eq!(vers_roll.val(), 0x9000_FFFF);
    /// assert!(MidstateCalc(0x8000_FFFF).enabled());
    /// assert!(!vers_roll.disable().enabled());
    /// assert_eq!(vers_roll.val(), 0x0000_FFFF);
    /// ```
    pub const fn enabled(&self) -> bool {
        (self.0 >> Self::EN_OFFSET) & Self::EN_MASK == Self::EN_MASK
    }
    pub fn enable(&mut self) -> &mut Self {
        self.0 |= Self::EN_MASK << Self::EN_OFFSET;
        self.0 |= Self::EN_MASK << Self::EN2_OFFSET;
        self
    }
    pub fn disable(&mut self) -> &mut Self {
        self.0 &= !(Self::EN_MASK << Self::EN_OFFSET);
        self.0 &= !(Self::EN_MASK << Self::EN2_OFFSET);
        self
    }

    /// ## Handle the mask field.
    ///
    /// Get and set the mask value.
    ///
    /// ### Example
    ///
    /// ```
    /// use bm13xx_asic::register::MidstateCalc;
    ///
    /// let mut vers_roll = MidstateCalc(0x0000_FFFF);
    /// assert_eq!(vers_roll.mask(), 0x1fff_e000);
    /// assert_eq!(vers_roll.set_mask(0x1fff_e000).mask(), 0x1fff_e000);
    /// ```
    pub const fn mask(&self) -> u32 {
        ((self.0 >> Self::MASK_OFFSET) & Self::MASK_MASK) << 13
    }
    pub fn set_mask(&mut self, mask: u32) -> &mut Self {
        self.0 &= !(Self::MASK_MASK << Self::MASK_OFFSET);
        self.0 |= ((mask >> 13) & Self::MASK_MASK) << Self::MASK_OFFSET;
        self
    }
}

impl core::fmt::Display for MidstateCalc {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("VersionRolling").finish()
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for MidstateCalc {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "VersionRolling {{  }}",);
    }
}
