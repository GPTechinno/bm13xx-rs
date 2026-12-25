use crate::core_register::CoreRegister;

/// # OCV Select core register (`OCV_SEL`)
///
/// Core register numbering of the BM1362, BM1366 and later.
///
/// Reset value `0x80` on the BM1362, BM1366, BM1368 and BM1370.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub struct OcvSel(pub u8);
impl_boilerplate_for_core_reg!(OcvSel);

impl OcvSel {
    pub const ID: u8 = 23;

    /// ## Get the value.
    ///
    /// ### Example
    ///
    /// ```
    /// use bm13xx_asic::core_register::{CoreRegister, OcvSel};
    ///
    /// let reg = OcvSel(0x80);
    /// assert_eq!(reg.value(), 0x80);
    /// assert_eq!(reg.id(), 23);
    /// ```
    pub const fn value(&self) -> u8 {
        self.0
    }
}

impl ::core::fmt::Display for OcvSel {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        f.debug_struct("OcvSel")
            .field("value", &self.value())
            .finish()
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for OcvSel {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "OcvSel {{ value: {} }}", self.value());
    }
}
