use crate::core_register::CoreRegister;

/// # Fake Nonce Data core register (`FAKE_NONCE_DATA`)
///
/// Core register numbering of the BM1362, BM1366 and later. The BM1368 and BM1370 keep the 8 bits
/// of a write, the BM1362 and BM1366 none. Reset value 0.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub struct FakeNonceData(pub u8);
impl_boilerplate_for_core_reg!(FakeNonceData);

impl FakeNonceData {
    pub const ID: u8 = 12;

    /// ## Get the value.
    ///
    /// ### Example
    ///
    /// ```
    /// use bm13xx_asic::core_register::{CoreRegister, FakeNonceData};
    ///
    /// let reg = FakeNonceData(0);
    /// assert_eq!(reg.value(), 0);
    /// assert_eq!(reg.id(), 12);
    /// ```
    pub const fn value(&self) -> u8 {
        self.0
    }
}

impl ::core::fmt::Display for FakeNonceData {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        f.debug_struct("FakeNonceData")
            .field("value", &self.value())
            .finish()
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for FakeNonceData {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "FakeNonceData {{ value: {} }}", self.value());
    }
}
