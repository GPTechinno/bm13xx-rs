//! BM13xx Protocol Commands.

use heapless::Vec;

use crate::crc::{crc16, crc5};
use crate::CommandError;

/// Some command can be send to All chip in the chain or to a specific one
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Destination {
    All,
    Chip(u8),
}

/// The job frame a chip takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum JobFormat {
    /// Midstates computed by the host ([`Command::job_midstate`]).
    Midstate,
    /// The block header, the chip rolling the version ([`Command::job_header`]).
    Header,
}

/// A job with midstates, as [`Command::job_midstate`] sends it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct MidstateJob {
    pub job_id: u8,
    pub n_bits: u32,
    pub n_time: u32,
    pub merkle_root_end: u32,
    pub midstates: Vec<[u8; 32], 4>,
}

/// A job with the block header, as [`Command::job_header`] sends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct HeaderJob {
    pub job_id: u8,
    pub n_bits: u32,
    pub n_time: u32,
    pub full_merkle_root: [u8; 32],
    pub prev_block_header_hash: [u8; 32],
    pub version: u32,
}

/// A command frame, as a chip receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum CommandType {
    ChainInactive,
    SetChipAddr(u8),
    ReadReg {
        reg_addr: u8,
        dest: Destination,
    },
    WriteReg {
        reg_addr: u8,
        reg_val: u32,
        dest: Destination,
    },
    JobMidstate(MidstateJob),
    JobHeader(HeaderJob),
}

#[derive(Debug, PartialEq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct Command;

impl Command {
    const CMD_ALL_CHIP: u8 = 0x10;
    const CMD_SEND_JOB: u8 = 0x21;
    const CMD_SET_CHIP_ADDR: u8 = 0x40;
    const CMD_WRITE_REGISTER: u8 = 0x41;
    const CMD_READ_REGISTER: u8 = 0x42;
    const CMD_CHAIN_INACTIVE: u8 = 0x43;

    /// # Chain Inactive Command
    ///
    /// This disable the relay ability of every chip on the chain (CI signal is no more relayed to CO pin).
    /// Usually done before setting each chip address individually using `Command::set_chip_addr`.
    ///
    /// ## Example
    /// ```
    /// use bm13xx_protocol::command::Command;
    ///
    /// let cmd = Command::chain_inactive();
    /// assert_eq!(cmd, [0x55, 0xAA, 0x53, 0x05, 0x00, 0x00, 0x03]);
    /// ```
    pub fn chain_inactive() -> [u8; 7] {
        let mut data: [u8; 7] = [
            0x55,
            0xAA,
            Self::CMD_CHAIN_INACTIVE + Self::CMD_ALL_CHIP,
            5,
            0,
            0,
            0,
        ];
        data[6] = crc5(&data[2..6]);
        data
    }

    /// # Set Chip Address Command
    ///
    /// Give a logical `ChipAddress` to the chip on the chain that does not have one yet.
    /// Usually done after sending `Command::chain_inactive` so only the first chip in the
    /// chain will receive it's chip address, then it will start relaying CI signal to
    /// CO pin and subsequent `Command::set_chip_addr` will be received by the next chip only.
    /// This way all chips will be addressed one by one and will received differents `ChipAddress`.
    ///
    /// This logical `ChipAddress` have 2 utilities :
    /// - sending command to a specific chip on the chain, using `Destination::Chip(ChipAddress)`.
    /// - when mining, the nonce space (u32) will be divided evenly according to `ChipAddress` :
    ///   each chip will add it's own `ChipAddress` near by the MSB of the starting nonce for a job.
    ///
    /// ## Example
    /// ```
    /// use bm13xx_protocol::command::Command;
    ///
    /// let cmd = Command::set_chip_addr(0x00);
    /// assert_eq!(cmd, [0x55, 0xAA, 0x40, 0x05, 0x00, 0x00, 0x1C]);
    ///
    /// let cmd = Command::set_chip_addr(0x08);
    /// assert_eq!(cmd, [0x55, 0xAA, 0x40, 0x05, 0x08, 0x00, 0x07]);
    /// ```
    pub fn set_chip_addr(addr: u8) -> [u8; 7] {
        let mut data: [u8; 7] = [0x55, 0xAA, Self::CMD_SET_CHIP_ADDR, 5, addr, 0, 0];
        data[6] = crc5(&data[2..6]);
        data
    }

    /// # Read Register Command
    ///
    /// Used to send a Read Register command on the chain.
    ///
    /// All chips on the chain or only a specific one can be addressed by this command
    /// using the `dest` parameter.
    ///
    /// Usually the first command sent by a driver to the chain is the Read Register
    /// command of `ChipIdentification` to all chips on the chain, this is usefull to
    /// enumerate all chips on the chain.
    ///
    /// ## Example
    /// ```
    /// use bm13xx_protocol::command::{Command, Destination};
    ///
    /// // Enumerate the chain
    /// let cmd = Command::read_reg(0x00, Destination::All);
    /// assert_eq!(cmd, [0x55, 0xAA, 0x52, 0x05, 0x00, 0x00, 0x0A]);
    ///
    /// // Read I2CControl on chip with ChipAddress@64
    /// let cmd = Command::read_reg(0x1C, Destination::Chip(64));
    /// assert_eq!(cmd, [0x55, 0xAA, 0x42, 0x05, 0x40, 0x1C, 0x0B]);
    /// ```
    pub fn read_reg(reg_addr: u8, dest: Destination) -> [u8; 7] {
        let mut data: [u8; 7] = [0x55, 0xAA, Self::CMD_READ_REGISTER, 5, 0, reg_addr, 0];
        match dest {
            Destination::All => data[2] += Self::CMD_ALL_CHIP,
            Destination::Chip(c) => data[4] = c,
        }
        data[6] = crc5(&data[2..6]);
        data
    }

    /// # Write Register Command
    ///
    /// Used to send a Write Register command on the chain.
    ///
    /// All chips on the chain or only a specific one can be addressed by this command
    /// using the `dest` parameter.
    ///
    /// ## Example
    /// ```
    /// use bm13xx_protocol::command::{Command, Destination};
    ///
    /// // Write ClockOrderControl0 value 0x0000_0000 on All chip of the chain
    /// let cmd = Command::write_reg(0x80, 0x0000_0000, Destination::All);
    /// assert_eq!(cmd, [0x55, 0xAA, 0x51, 0x09, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x1C]);
    ///
    /// // Write MiscControl value 0x0000_7A31 on chip with ChipAddress@64
    /// let cmd = Command::write_reg(0x18, 0x0000_7A31, Destination::Chip(64));
    /// assert_eq!(cmd, [0x55, 0xAA, 0x41, 0x09, 0x40, 0x18, 0x00, 0x00, 0x7A, 0x31, 0x11]);
    /// ```
    pub fn write_reg(reg_addr: u8, reg_val: u32, dest: Destination) -> [u8; 11] {
        let mut data: [u8; 11] = [
            0x55,
            0xAA,
            Self::CMD_WRITE_REGISTER,
            9,
            0,
            reg_addr,
            ((reg_val >> 24) & 0xff) as u8,
            ((reg_val >> 16) & 0xff) as u8,
            ((reg_val >> 8) & 0xff) as u8,
            (reg_val & 0xff) as u8,
            0,
        ];
        match dest {
            Destination::All => data[2] += Self::CMD_ALL_CHIP,
            Destination::Chip(c) => data[4] = c,
        }
        data[10] = crc5(&data[2..10]);
        data
    }

    /// # Job with Midstates Command
    ///
    /// ## Example
    /// ```
    /// use bm13xx_protocol::command::Command;
    /// use heapless::Vec;
    ///
    /// let mut midstates: Vec<[u8; 32], 4> = Vec::new();
    /// midstates.push([
    ///         0xDE, 0x60, 0x4A, 0x09, 0xE9, 0x30, 0x1D, 0xE1, 0x25, 0x6D, 0x7E, 0xB8, 0x0E, 0xA1,
    ///         0xE6, 0x43, 0x82, 0xDF, 0x61, 0x14, 0x15, 0x03, 0x96, 0x6C, 0x18, 0x5F, 0x50, 0x2F,
    ///         0x55, 0x74, 0xD4, 0xBA,
    /// ]);
    /// assert_eq!(
    ///     Command::job_midstate(0, 0x1707_9E15, 0x638E_3275, 0x706A_B3A2, midstates.clone(), 4),
    ///     [
    ///         0x55, 0xAA, 0x21, 0x36, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x15, 0x9E, 0x07, 0x17,
    ///         0x75, 0x32, 0x8E, 0x63, 0xA2, 0xB3, 0x6A, 0x70, 0xDE, 0x60, 0x4A, 0x09, 0xE9, 0x30,
    ///         0x1D, 0xE1, 0x25, 0x6D, 0x7E, 0xB8, 0x0E, 0xA1, 0xE6, 0x43, 0x82, 0xDF, 0x61, 0x14,
    ///         0x15, 0x03, 0x96, 0x6C, 0x18, 0x5F, 0x50, 0x2F, 0x55, 0x74, 0xD4, 0xBA, 0xD3, 0xDC
    ///     ]
    /// );
    ///
    /// midstates.push([
    ///         0xAE, 0x2F, 0x3F, 0xC6, 0x02, 0xD9, 0xCD, 0x3B, 0x9E, 0x39, 0xAD, 0x97, 0x9C, 0xFD,
    ///         0xFF, 0x3A, 0x40, 0x49, 0x4D, 0xB6, 0xD7, 0x8D, 0xA4, 0x51, 0x34, 0x99, 0x29, 0xD1,
    ///         0xAD, 0x36, 0x66, 0x1D,
    /// ]);
    /// midstates.push([
    ///         0xDF, 0xFF, 0xC1, 0xCC, 0x89, 0x33, 0xEA, 0xF3, 0xE8, 0x3A, 0x91, 0x58, 0xA6, 0xD6,
    ///         0xFA, 0x02, 0x0D, 0xCF, 0x60, 0xF8, 0xC1, 0x0E, 0x99, 0x36, 0xDE, 0x71, 0xDB, 0xD3,
    ///         0xF7, 0xD2, 0x86, 0xAF,
    /// ]);
    /// midstates.push([
    ///         0xAD, 0x62, 0x59, 0x3A, 0x8D, 0xA3, 0x28, 0xAF, 0xEC, 0x09, 0x6D, 0x86, 0xB9, 0x8E,
    ///         0x30, 0xE5, 0x79, 0xAE, 0xA4, 0x35, 0xE1, 0x4B, 0xB5, 0xD7, 0x09, 0xCC, 0xE1, 0x74,
    ///         0x04, 0x3A, 0x7C, 0x2D,
    /// ]);
    /// assert_eq!(
    ///     Command::job_midstate(0, 0x1707_9E15, 0x638E_3275, 0x706A_B3A2, midstates, 4),
    ///     [
    ///         0x55, 0xAA, 0x21, 0x96, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x15, 0x9E, 0x07, 0x17,
    ///         0x75, 0x32, 0x8E, 0x63, 0xA2, 0xB3, 0x6A, 0x70, 0xDE, 0x60, 0x4A, 0x09, 0xE9, 0x30,
    ///         0x1D, 0xE1, 0x25, 0x6D, 0x7E, 0xB8, 0x0E, 0xA1, 0xE6, 0x43, 0x82, 0xDF, 0x61, 0x14,
    ///         0x15, 0x03, 0x96, 0x6C, 0x18, 0x5F, 0x50, 0x2F, 0x55, 0x74, 0xD4, 0xBA, 0xAE, 0x2F,
    ///         0x3F, 0xC6, 0x02, 0xD9, 0xCD, 0x3B, 0x9E, 0x39, 0xAD, 0x97, 0x9C, 0xFD, 0xFF, 0x3A,
    ///         0x40, 0x49, 0x4D, 0xB6, 0xD7, 0x8D, 0xA4, 0x51, 0x34, 0x99, 0x29, 0xD1, 0xAD, 0x36,
    ///         0x66, 0x1D, 0xDF, 0xFF, 0xC1, 0xCC, 0x89, 0x33, 0xEA, 0xF3, 0xE8, 0x3A, 0x91, 0x58,
    ///         0xA6, 0xD6, 0xFA, 0x02, 0x0D, 0xCF, 0x60, 0xF8, 0xC1, 0x0E, 0x99, 0x36, 0xDE, 0x71,
    ///         0xDB, 0xD3, 0xF7, 0xD2, 0x86, 0xAF, 0xAD, 0x62, 0x59, 0x3A, 0x8D, 0xA3, 0x28, 0xAF,
    ///         0xEC, 0x09, 0x6D, 0x86, 0xB9, 0x8E, 0x30, 0xE5, 0x79, 0xAE, 0xA4, 0x35, 0xE1, 0x4B,
    ///         0xB5, 0xD7, 0x09, 0xCC, 0xE1, 0x74, 0x04, 0x3A, 0x7C, 0x2D, 0x1B, 0x5C
    ///     ]
    /// );
    /// ```
    pub fn job_midstate(
        job_id: u8,
        n_bits: u32,
        n_time: u32,
        merkle_root_end: u32,
        midstates: Vec<[u8; 32], 4>,
        core_small_core_cnt: usize,
    ) -> Vec<u8, 152> {
        let mut data = Vec::new();
        data.push(0x55).unwrap();
        data.push(0xAA).unwrap();
        data.push(Self::CMD_SEND_JOB).unwrap();
        data.push(22 + (midstates.len() * 32) as u8).unwrap();
        data.push(job_id << if core_small_core_cnt > 5 { 3 } else { 2 })
            .unwrap();
        data.push(midstates.len() as u8).unwrap();
        data.extend_from_slice(&0u32.to_le_bytes()).unwrap(); // starting_nonce ?
        data.extend_from_slice(&n_bits.to_le_bytes()).unwrap();
        data.extend_from_slice(&n_time.to_le_bytes()).unwrap();
        data.extend_from_slice(&merkle_root_end.to_le_bytes())
            .unwrap();
        for ms in midstates.iter() {
            data.extend_from_slice(ms).unwrap();
        }
        let crc = crc16(&data[2..data.len()]);
        data.extend_from_slice(&crc.to_be_bytes()).unwrap();
        data
    }

    /// # Job with Header (for Hardware Version Rolling) Command
    ///
    /// ## Example
    /// ```
    /// use bm13xx_protocol::command::Command;
    ///
    /// let merkle_root = [
    ///         0x74, 0x75, 0x19, 0x2d, 0x46, 0x21, 0x63, 0x66, 0x7e, 0x7a, 0x71, 0xb8,
    ///         0x35, 0xec, 0x83, 0xfe, 0xa4, 0xf3, 0x96, 0xc0, 0xda, 0x86, 0xd8, 0xc0,
    ///         0x2e, 0x70, 0x0e, 0xa8, 0x71, 0x96, 0xe9, 0xed];
    /// let prev_hash = [
    ///         0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x86, 0xff,
    ///         0x0e, 0xa5, 0xa4, 0x5b, 0xfc, 0x00, 0xd3, 0x55, 0x56, 0xd5, 0x0e, 0xae,
    ///         0x1a, 0xd8, 0x76, 0xd7, 0x1f, 0x99, 0xe1, 0x38];
    /// let header = Command::job_header(21, 0x1704_2450, 0x6570_de83, merkle_root, prev_hash, 0x2000_0000);
    /// assert_eq!(
    ///     header,
    ///     [
    ///         0x55, 0xaa, 0x21, 0x36, 0xa8, 0x01, 0x00, 0x00, 0x00, 0x00, 0x50, 0x24, 0x04, 0x17,
    ///         0x83, 0xde, 0x70, 0x65, 0x2d, 0x19, 0x75, 0x74, 0x66, 0x63, 0x21, 0x46, 0xb8, 0x71,
    ///         0x7a, 0x7e, 0xfe, 0x83, 0xec, 0x35, 0xc0, 0x96, 0xf3, 0xa4, 0xc0, 0xd8, 0x86, 0xda,
    ///         0xa8, 0x0e, 0x70, 0x2e, 0xed, 0xe9, 0x96, 0x71, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ///         0x00, 0x00, 0xff, 0x86, 0x02, 0x00, 0x5b, 0xa4, 0xa5, 0x0e, 0x55, 0xd3, 0x00, 0xfc,
    ///         0xae, 0x0e, 0xd5, 0x56, 0xd7, 0x76, 0xd8, 0x1a, 0x38, 0xe1, 0x99, 0x1f, 0x00, 0x00,
    ///         0x00, 0x20, 0x30, 0xb9,
    ///     ]);
    /// ```
    pub fn job_header(
        job_id: u8,
        n_bits: u32,
        n_time: u32,
        mut full_merkle_root: [u8; 32],
        mut prev_block_header_hash: [u8; 32],
        version: u32,
    ) -> [u8; 88] {
        let mut data = [0; 88];
        data[0] = 0x55;
        data[1] = 0xAA;
        data[2] = Self::CMD_SEND_JOB;
        // data[3] = 54;
        data[3] = data.len() as u8 - 32 - 2;
        data[4] = job_id << 3;
        data[5] = 1;
        // data[6..].clone_from_slice(&0u32.to_le_bytes()); // starting_nonce ?
        data[10..14].clone_from_slice(&n_bits.to_le_bytes());
        data[14..18].clone_from_slice(&n_time.to_le_bytes());
        full_merkle_root.chunks_exact_mut(4).for_each(|chunk| {
            chunk.reverse();
        });
        data[18..50].clone_from_slice(&full_merkle_root);
        prev_block_header_hash
            .chunks_exact_mut(4)
            .for_each(|chunk| {
                chunk.reverse();
            });
        data[50..82].clone_from_slice(&prev_block_header_hash);
        data[82..86].clone_from_slice(&version.to_le_bytes());
        let crc = crc16(&data[2..86]);
        data[86..88].clone_from_slice(&crc.to_be_bytes());
        data
    }

    /// Bytes of a job frame with the block header.
    const JOB_HEADER_LEN: usize = 88;
    /// Most midstates a job frame carries on the line.
    const JOB_MIDSTATE_MAX: usize = 8;

    /// # Length of a Command frame
    ///
    /// The number of bytes of the frame `data` begins with, for a receiver to cut the frames out
    /// of the bytes of the CI signal. A job frame with one midstate and one with the block header
    /// begin alike: `job_format` tells which the chip takes.
    ///
    /// A job with midstates is as long as its midstate count says, up to 8 midstates.
    ///
    /// ## Return
    /// - `Err(CommandError::InvalidPreamble)` if its first 2 bytes are not `[0x55, 0xAA]`.
    /// - `Err(CommandError::UnknownCommand)` if the header byte names no command.
    /// - `Err(CommandError::InvalidLength)` if the length byte is not the command's.
    /// - `Ok(None)` while `data` is too short to tell.
    /// - `Ok(Some(len))` with the length of the frame.
    ///
    /// ## Example
    /// ```
    /// use bm13xx_protocol::command::{Command, Destination, JobFormat};
    /// use bm13xx_protocol::CommandError;
    ///
    /// let cmd = Command::write_reg(0x14, 0x0000_00ff, Destination::All);
    /// assert_eq!(Command::frame_len(&cmd, JobFormat::Header), Ok(Some(11)));
    /// assert_eq!(Command::frame_len(&cmd[..4], JobFormat::Header), Ok(Some(11)));
    /// assert_eq!(Command::frame_len(&cmd[..3], JobFormat::Header), Ok(None));
    /// assert_eq!(Command::frame_len(&Command::chain_inactive(), JobFormat::Header), Ok(Some(7)));
    ///
    /// // the header job and the job with one midstate begin with the same bytes
    /// let job = [0x55, 0xAA, 0x21, 0x36, 0xA8, 0x01];
    /// assert_eq!(Command::frame_len(&job, JobFormat::Header), Ok(Some(88)));
    /// assert_eq!(Command::frame_len(&job, JobFormat::Midstate), Ok(Some(56)));
    /// // the header job with its true length
    /// assert_eq!(Command::frame_len(&[0x55, 0xAA, 0x21, 0x56], JobFormat::Header), Ok(Some(88)));
    /// // 4 midstates
    /// let job = [0x55, 0xAA, 0x21, 0x96, 0x00, 0x04];
    /// assert_eq!(Command::frame_len(&job[..5], JobFormat::Midstate), Ok(None));
    /// assert_eq!(Command::frame_len(&job, JobFormat::Midstate), Ok(Some(152)));
    /// // 8 midstates
    /// let job = [0x55, 0xAA, 0x21, 0xFF, 0x00, 0x08];
    /// assert_eq!(Command::frame_len(&job, JobFormat::Midstate), Ok(Some(280)));
    ///
    /// assert_eq!(Command::frame_len(&[0x55, 0x00], JobFormat::Header), Err(CommandError::InvalidPreamble));
    /// assert_eq!(Command::frame_len(&[0xAA], JobFormat::Header), Err(CommandError::InvalidPreamble));
    /// assert_eq!(
    ///     Command::frame_len(&[0x55, 0xAA, 0x47, 0x05], JobFormat::Header),
    ///     Err(CommandError::UnknownCommand(0x47))
    /// );
    /// assert_eq!(
    ///     Command::frame_len(&[0x55, 0xAA, 0x41, 0x05], JobFormat::Header),
    ///     Err(CommandError::InvalidLength)
    /// );
    /// ```
    pub fn frame_len(data: &[u8], job_format: JobFormat) -> Result<Option<usize>, CommandError> {
        if data.first().is_some_and(|&b| b != 0x55) || data.get(1).is_some_and(|&b| b != 0xAA) {
            return Err(CommandError::InvalidPreamble);
        }
        let (Some(&header), Some(&len)) = (data.get(2), data.get(3)) else {
            return Ok(None);
        };
        let expected_len = match header {
            Self::CMD_SEND_JOB => match job_format {
                JobFormat::Header => {
                    // the length byte counts either the bytes after the preamble, or these less
                    // the previous block header hash
                    if usize::from(len) != Self::JOB_HEADER_LEN - 2
                        && usize::from(len) != Self::JOB_HEADER_LEN - 2 - 32
                    {
                        return Err(CommandError::InvalidLength);
                    }
                    return Ok(Some(Self::JOB_HEADER_LEN));
                }
                JobFormat::Midstate => {
                    let Some(&cnt) = data.get(5) else {
                        return Ok(None);
                    };
                    let cnt = usize::from(cnt);
                    if cnt == 0 || cnt > Self::JOB_MIDSTATE_MAX {
                        return Err(CommandError::InvalidLength);
                    }
                    // the length byte holds at most 255
                    if usize::from(len) != (22 + 32 * cnt).min(0xFF) {
                        return Err(CommandError::InvalidLength);
                    }
                    return Ok(Some(24 + 32 * cnt));
                }
            },
            Self::CMD_SET_CHIP_ADDR => 5,
            h if h == Self::CMD_CHAIN_INACTIVE + Self::CMD_ALL_CHIP => 5,
            h if h & !Self::CMD_ALL_CHIP == Self::CMD_READ_REGISTER => 5,
            h if h & !Self::CMD_ALL_CHIP == Self::CMD_WRITE_REGISTER => 9,
            h => return Err(CommandError::UnknownCommand(h)),
        };
        if len != expected_len {
            return Err(CommandError::InvalidLength);
        }
        Ok(Some(usize::from(len) + 2))
    }

    /// # Parse Command
    ///
    /// Parse the raw bytes of one frame from the CI signal of a BM13xx: what a chip does with the
    /// frames the other functions here build.
    ///
    /// `data` must be the whole frame, as long as [`Command::frame_len`] says. `job_format` tells
    /// which job frame the chip takes, and `core_small_core_cnt` how a job with midstates carries
    /// its job ID.
    ///
    /// ## Return
    /// - `Err(CommandError::InvalidPreamble)` if its first 2 bytes are not `[0x55, 0xAA]`.
    /// - `Err(CommandError::UnknownCommand)` if the header byte names no command.
    /// - `Err(CommandError::InvalidLength)` if the frame is not as long as its command.
    /// - `Err(CommandError::InvalidCrc)` if the CRC5 of a command is not valid.
    /// - `Err(CommandError::InvalidCrc16)` if the CRC16 of a job is not valid.
    /// - `Err(CommandError::UnsupportedMidstateCnt)` if a job has more than 4 midstates.
    /// - `Ok(command)` with the [`CommandType`].
    ///
    /// ## Example
    /// ```
    /// use bm13xx_protocol::command::{Command, CommandType, Destination, HeaderJob, JobFormat};
    /// use bm13xx_protocol::CommandError;
    /// use heapless::Vec;
    ///
    /// let parse = |data: &[u8]| Command::parse(data, JobFormat::Header, 8);
    ///
    /// assert_eq!(parse(&Command::chain_inactive()), Ok(CommandType::ChainInactive));
    /// assert_eq!(parse(&Command::set_chip_addr(0x04)), Ok(CommandType::SetChipAddr(0x04)));
    /// assert_eq!(
    ///     parse(&Command::read_reg(0x00, Destination::All)),
    ///     Ok(CommandType::ReadReg { reg_addr: 0x00, dest: Destination::All })
    /// );
    /// assert_eq!(
    ///     parse(&Command::write_reg(0x08, 0x40A0_0241, Destination::Chip(0x40))),
    ///     Ok(CommandType::WriteReg {
    ///         reg_addr: 0x08,
    ///         reg_val: 0x40A0_0241,
    ///         dest: Destination::Chip(0x40)
    ///     })
    /// );
    ///
    /// let job = HeaderJob {
    ///     job_id: 21,
    ///     n_bits: 0x1704_2450,
    ///     n_time: 0x6570_de83,
    ///     full_merkle_root: [0x74; 32],
    ///     prev_block_header_hash: [0x38; 32],
    ///     version: 0x2000_0000,
    /// };
    /// let frame = Command::job_header(
    ///     job.job_id,
    ///     job.n_bits,
    ///     job.n_time,
    ///     job.full_merkle_root,
    ///     job.prev_block_header_hash,
    ///     job.version,
    /// );
    /// assert_eq!(parse(&frame), Ok(CommandType::JobHeader(job)));
    ///
    /// let mut midstates: Vec<[u8; 32], 4> = Vec::new();
    /// midstates.push([0xDE; 32]);
    /// midstates.push([0xAE; 32]);
    /// let frame = Command::job_midstate(5, 0x1707_9E15, 0x638E_3275, 0x706A_B3A2, midstates.clone(), 4);
    /// match Command::parse(&frame, JobFormat::Midstate, 4) {
    ///     Ok(CommandType::JobMidstate(job)) => {
    ///         assert_eq!(job.job_id, 5);
    ///         assert_eq!(job.n_bits, 0x1707_9E15);
    ///         assert_eq!(job.n_time, 0x638E_3275);
    ///         assert_eq!(job.merkle_root_end, 0x706A_B3A2);
    ///         assert_eq!(job.midstates, midstates);
    ///     }
    ///     _ => panic!(),
    /// }
    ///
    /// // CommandError::InvalidCrc
    /// let mut cmd = Command::set_chip_addr(0x04);
    /// cmd[6] ^= 0x01;
    /// assert!(matches!(parse(&cmd), Err(CommandError::InvalidCrc { .. })));
    /// // CommandError::InvalidCrc16
    /// let mut frame = Command::job_header(1, 0, 0, [0; 32], [0; 32], 0);
    /// frame[87] ^= 0x01;
    /// assert!(matches!(parse(&frame), Err(CommandError::InvalidCrc16 { .. })));
    /// // CommandError::InvalidLength
    /// assert_eq!(parse(&Command::chain_inactive()[..6]), Err(CommandError::InvalidLength));
    /// ```
    pub fn parse(
        data: &[u8],
        job_format: JobFormat,
        core_small_core_cnt: usize,
    ) -> Result<CommandType, CommandError> {
        if Self::frame_len(data, job_format)? != Some(data.len()) {
            return Err(CommandError::InvalidLength);
        }
        let header = data[2];
        if header == Self::CMD_SEND_JOB {
            let (payload, crc) = data.split_at(data.len() - 2);
            let expected = crc16(&payload[2..]);
            let actual = u16::from_be_bytes([crc[0], crc[1]]);
            if expected != actual {
                return Err(CommandError::InvalidCrc16 { expected, actual });
            }
            let word = |pos: usize| u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
            return Ok(match job_format {
                JobFormat::Header => {
                    let mut full_merkle_root: [u8; 32] = data[18..50].try_into().unwrap();
                    full_merkle_root.chunks_exact_mut(4).for_each(|chunk| {
                        chunk.reverse();
                    });
                    let mut prev_block_header_hash: [u8; 32] = data[50..82].try_into().unwrap();
                    prev_block_header_hash
                        .chunks_exact_mut(4)
                        .for_each(|chunk| {
                            chunk.reverse();
                        });
                    CommandType::JobHeader(HeaderJob {
                        job_id: data[4] >> 3,
                        n_bits: word(10),
                        n_time: word(14),
                        full_merkle_root,
                        prev_block_header_hash,
                        version: word(82),
                    })
                }
                JobFormat::Midstate => {
                    let mut midstates = Vec::new();
                    for midstate in payload[22..].chunks_exact(32) {
                        midstates
                            .push(midstate.try_into().unwrap())
                            .map_err(|_| CommandError::UnsupportedMidstateCnt)?;
                    }
                    CommandType::JobMidstate(MidstateJob {
                        job_id: data[4] >> if core_small_core_cnt > 5 { 3 } else { 2 },
                        n_bits: word(10),
                        n_time: word(14),
                        merkle_root_end: word(18),
                        midstates,
                    })
                }
            });
        }
        let expected = crc5(&data[2..data.len() - 1]);
        let actual = data[data.len() - 1];
        if expected != actual {
            return Err(CommandError::InvalidCrc { expected, actual });
        }
        let dest = if header & Self::CMD_ALL_CHIP != 0 {
            Destination::All
        } else {
            Destination::Chip(data[4])
        };
        Ok(match header & !Self::CMD_ALL_CHIP {
            Self::CMD_SET_CHIP_ADDR => CommandType::SetChipAddr(data[4]),
            Self::CMD_READ_REGISTER => CommandType::ReadReg {
                reg_addr: data[5],
                dest,
            },
            Self::CMD_WRITE_REGISTER => CommandType::WriteReg {
                reg_addr: data[5],
                reg_val: u32::from_be_bytes(data[6..10].try_into().unwrap()),
                dest,
            },
            _ => CommandType::ChainInactive,
        })
    }
}
