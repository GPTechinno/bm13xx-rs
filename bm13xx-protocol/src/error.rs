use derive_more::From;

pub type Result<T> = core::result::Result<T, Error>;

#[derive(Debug, PartialEq, From)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Error {
    // -- response
    InvalidPreamble,
    UnsupportedCoreSmallCoreCnt,
    InvalidCrc { expected: u8, actual: u8 },
}

impl core::error::Error for Error {}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{self:?}")
    }
}

/// Why a command frame is not one a chip takes.
#[derive(Debug, PartialEq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum CommandError {
    /// The first 2 bytes are not `[0x55, 0xAA]`.
    InvalidPreamble,
    /// The header byte names no command.
    UnknownCommand(u8),
    /// The length byte, or the length of the frame, is not the command's.
    InvalidLength,
    /// The CRC5 of a command is not valid.
    InvalidCrc { expected: u8, actual: u8 },
    /// The CRC16 of a job is not valid.
    InvalidCrc16 { expected: u16, actual: u16 },
    /// More midstates than a job holds here.
    UnsupportedMidstateCnt,
}

impl core::error::Error for CommandError {}

impl core::fmt::Display for CommandError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{self:?}")
    }
}
