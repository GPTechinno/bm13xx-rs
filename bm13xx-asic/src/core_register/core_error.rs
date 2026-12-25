use crate::core_register::CoreRegister;

/// # Core Error core register
///
/// Core register 3 of the older numbering (BM1397). On the BM1362, BM1366 and later, core register 3 is [`HashClockCtrlV2`](crate::core_register::HashClockCtrlV2).
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub struct CoreError(pub u8);
impl_boilerplate_for_core_reg!(CoreError);

impl CoreError {
    pub const ID: u8 = 3;

    const INI_NONCE_ERR_OFFSET: u8 = 4;
    const CMD_ERR_CNT_OFFSET: u8 = 0;

    const INI_NONCE_ERR_MASK: u8 = 0b1;
    const CMD_ERR_CNT_MASK: u8 = 0b1111;

    /// ## Get the Ini Nonce Error state.
    ///
    /// This returns an `bool` with the Ini Nonce Error state.
    ///
    /// ### Example
    ///
    /// ```
    /// use bm13xx_asic::core_register::CoreError;
    ///
    /// assert!(!CoreError(0x00).ini_nonce_err());
    /// ```
    pub const fn ini_nonce_err(&self) -> bool {
        (self.0 >> Self::INI_NONCE_ERR_OFFSET) & Self::INI_NONCE_ERR_MASK
            == Self::INI_NONCE_ERR_MASK
    }

    /// ## Get the Command Error Count.
    ///
    /// This returns an `u8` with the Command Error Count.
    ///
    /// ### Example
    ///
    /// ```
    /// use bm13xx_asic::core_register::CoreError;
    ///
    /// assert_eq!(CoreError(0x00).cmd_err_cnt(), 0x00);
    /// ```
    pub const fn cmd_err_cnt(&self) -> u8 {
        (self.0 >> Self::CMD_ERR_CNT_OFFSET) & Self::CMD_ERR_CNT_MASK
    }
}

impl ::core::fmt::Display for CoreError {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        f.debug_struct("CoreError")
            .field("ini_nonce_err", &self.ini_nonce_err())
            .field("cmd_err_cnt", &self.cmd_err_cnt())
            .finish()
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for CoreError {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(
            fmt,
            "CoreError {{ ini_nonce_err: {}, cmd_err_cnt: {} }}",
            self.ini_nonce_err(),
            self.cmd_err_cnt()
        );
    }
}

/// # Core Front Error core register (`CORE_FRONT_ERROR`)
///
/// Core register numbering of the BM1362, BM1366 and later.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub struct CoreFrontError(pub u8);
impl_boilerplate_for_core_reg!(CoreFrontError);

impl CoreFrontError {
    pub const ID: u8 = 1;

    /// ## Get the value.
    ///
    /// ### Example
    ///
    /// ```
    /// use bm13xx_asic::core_register::{CoreRegister, CoreFrontError};
    ///
    /// let reg = CoreFrontError(0);
    /// assert_eq!(reg.value(), 0);
    /// assert_eq!(reg.id(), 1);
    /// ```
    pub const fn value(&self) -> u8 {
        self.0
    }
}

impl ::core::fmt::Display for CoreFrontError {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        f.debug_struct("CoreFrontError")
            .field("value", &self.value())
            .finish()
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for CoreFrontError {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "CoreFrontError {{ value: {} }}", self.value());
    }
}

/// # Core Mid Error core register (`CORE_MID_ERROR`)
///
/// Core register numbering of the BM1362, BM1366 and later.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub struct CoreMidError(pub u8);
impl_boilerplate_for_core_reg!(CoreMidError);

impl CoreMidError {
    pub const ID: u8 = 14;

    /// ## Get the value.
    ///
    /// ### Example
    ///
    /// ```
    /// use bm13xx_asic::core_register::{CoreRegister, CoreMidError};
    ///
    /// let reg = CoreMidError(0);
    /// assert_eq!(reg.value(), 0);
    /// assert_eq!(reg.id(), 14);
    /// ```
    pub const fn value(&self) -> u8 {
        self.0
    }
}

impl ::core::fmt::Display for CoreMidError {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        f.debug_struct("CoreMidError")
            .field("value", &self.value())
            .finish()
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for CoreMidError {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "CoreMidError {{ value: {} }}", self.value());
    }
}
