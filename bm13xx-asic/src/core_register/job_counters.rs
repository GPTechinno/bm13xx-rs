use crate::core_register::CoreRegister;

/// # Job Valid Count core register (`JOB_VALID_CNT`)
///
/// Core register numbering of the BM1362, BM1366 and later.
///
/// 0 after the reset, it counts up to `0xFF` and stays there.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub struct JobValidCnt(pub u8);
impl_boilerplate_for_core_reg!(JobValidCnt);

impl JobValidCnt {
    pub const ID: u8 = 9;

    /// ## Get the value.
    ///
    /// ### Example
    ///
    /// ```
    /// use bm13xx_asic::core_register::{CoreRegister, JobValidCnt};
    ///
    /// let reg = JobValidCnt(0xff);
    /// assert_eq!(reg.value(), 0xff);
    /// assert_eq!(reg.id(), 9);
    /// ```
    pub const fn value(&self) -> u8 {
        self.0
    }
}

impl ::core::fmt::Display for JobValidCnt {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        f.debug_struct("JobValidCnt")
            .field("value", &self.value())
            .finish()
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for JobValidCnt {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "JobValidCnt {{ value: {} }}", self.value());
    }
}

/// # Gold Ticket Count core register (`GOLD_TICKET_CNT`)
///
/// Core register numbering of the BM1362, BM1366 and later.
///
/// Each core counts its hits at difficulty 1, those that fail the chip's check included,
/// whatever the ticket mask, in more than 8 bits (read back in 16), from the reset on. Its count less
/// the core's nonces received is the core's errors.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub struct GoldTicketCnt(pub u8);
impl_boilerplate_for_core_reg!(GoldTicketCnt);

impl GoldTicketCnt {
    pub const ID: u8 = 10;

    /// ## Get the value.
    ///
    /// ### Example
    ///
    /// ```
    /// use bm13xx_asic::core_register::{CoreRegister, GoldTicketCnt};
    ///
    /// let reg = GoldTicketCnt(0);
    /// assert_eq!(reg.value(), 0);
    /// assert_eq!(reg.id(), 10);
    /// ```
    pub const fn value(&self) -> u8 {
        self.0
    }
}

impl ::core::fmt::Display for GoldTicketCnt {
    fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
        f.debug_struct("GoldTicketCnt")
            .field("value", &self.value())
            .finish()
    }
}

#[cfg(feature = "defmt")]
impl defmt::Format for GoldTicketCnt {
    fn format(&self, fmt: defmt::Formatter) {
        defmt::write!(fmt, "GoldTicketCnt {{ value: {} }}", self.value());
    }
}
