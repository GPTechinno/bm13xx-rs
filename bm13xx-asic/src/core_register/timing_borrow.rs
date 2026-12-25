use crate::core_register::CoreRegister;

/// # Timing Borrow Monitor Ctrl core register (`TIMING_BORROW_MONITOR_CTRL`)
///
/// Core register numbering of the BM1362, BM1366 and later.
///
/// The BM1368 resets it to `0x50`, the BM1362 and BM1366 to `0x40`, which their init writes; the
/// BM1370 has none. The BM1362 keeps only bit 0 of a write.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub struct TimingBorrowMonitorCtrl(pub u8);
impl_boilerplate_for_core_reg!(TimingBorrowMonitorCtrl);

impl TimingBorrowMonitorCtrl {
    pub const ID: u8 = 5;

    /// ## Get the value.
    ///
    /// ### Example
    ///
    /// ```
    /// use bm13xx_asic::core_register::{CoreRegister, TimingBorrowMonitorCtrl};
    ///
    /// let reg = TimingBorrowMonitorCtrl(0x50);
    /// assert_eq!(reg.value(), 0x50);
    /// assert_eq!(reg.id(), 5);
    /// ```
    pub const fn value(&self) -> u8 {
        self.0
    }
}

impl ::core::fmt::Display for TimingBorrowMonitorCtrl {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        f.debug_struct("TimingBorrowMonitorCtrl")
            .field("value", &self.value())
            .finish()
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for TimingBorrowMonitorCtrl {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "TimingBorrowMonitorCtrl {{ value: {} }}", self.value());
    }
}
