//! The work the chips hash, and the hashing itself.

use alloc::vec::Vec;

use bm13xx_protocol::command::{HeaderJob, MidstateJob};
use sha2::digest::generic_array::GenericArray;

/// The SHA-256 state before any block.
const IV: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    sha2::compress256(
        state,
        core::slice::from_ref(GenericArray::from_slice(block)),
    );
}

/// The SHA-256 state after the first 64 bytes of a block header.
pub(crate) fn midstate(first: &[u8; 64]) -> [u32; 8] {
    let mut state = IV;
    compress(&mut state, first);
    state
}

/// The double SHA-256 of a block header, from the state after its first 64 bytes and its last
/// 16: the words of the hash, as SHA-256 gives them.
pub(crate) fn hash(midstate: &[u32; 8], tail: &[u8; 16]) -> [u32; 8] {
    let mut block = [0u8; 64];
    block[..16].copy_from_slice(tail);
    block[16] = 0x80;
    // 80 bytes
    block[62..].copy_from_slice(&640u16.to_be_bytes());
    let mut first = *midstate;
    compress(&mut first, &block);

    let mut block = [0u8; 64];
    for (bytes, word) in block.chunks_exact_mut(4).zip(first) {
        bytes.copy_from_slice(&word.to_be_bytes());
    }
    block[32] = 0x80;
    // 32 bytes
    block[62..].copy_from_slice(&256u16.to_be_bytes());
    let mut second = IV;
    compress(&mut second, &block);
    second
}

/// The zero bits a hash starts with, read as the number Bitcoin compares to its target.
pub(crate) fn zero_bits(hash: &[u32; 8]) -> u32 {
    let mut zeros = 0;
    for word in hash.iter().rev() {
        let word = word.swap_bytes();
        if word != 0 {
            return zeros + word.leading_zeros();
        }
        zeros += 32;
    }
    zeros
}

/// The hash meets difficulty 1 and has a zero bit wherever the ticket mask has a one, in the 32
/// bits below those of difficulty 1.
pub(crate) fn meets_ticket(hash: &[u32; 8], ticket_mask: u32) -> bool {
    hash[7] == 0 && hash[6] & ticket_mask == 0
}

/// `bits` spread over the set bits of `mask`, lowest first.
pub(crate) fn deposit(mut bits: u32, mask: u32) -> u32 {
    let mut out = 0;
    let mut left = mask;
    while left != 0 && bits != 0 {
        let low = left & left.wrapping_neg();
        if bits & 1 != 0 {
            out |= low;
        }
        bits >>= 1;
        left &= left - 1;
    }
    out
}

/// The bits `value` has at the set bits of `mask`, the lowest first: what [`deposit`] spread.
pub(crate) fn extract(value: u32, mask: u32) -> u32 {
    let mut out = 0;
    let mut left = mask;
    let mut bit = 0;
    while left != 0 {
        let low = left & left.wrapping_neg();
        if value & low != 0 {
            out |= 1 << bit;
        }
        bit += 1;
        left &= left - 1;
    }
    out
}

/// What a job gives the chips to hash.
pub(crate) enum Work {
    /// A block header, its nonce left at zero: the chips roll its version.
    Header([u8; 80]),
    /// The state after the first 64 bytes of each header, and the 12 bytes between them and the
    /// nonce.
    Midstates {
        states: Vec<[u32; 8]>,
        tail: [u8; 12],
    },
}

pub(crate) struct Job {
    pub id: u8,
    pub work: Work,
    /// When the chips took it.
    pub start_ns: u64,
    /// Which job of the chain it is, from 1.
    pub serial: u64,
    /// A solved header of this work, its nonce not returned yet, and the midstate it is of.
    pub solution: Option<([u8; 80], usize)>,
    /// The state after the first 64 bytes of the header with the version each small core
    /// hashed last.
    cache: [Option<(u32, [u32; 8])>; 16],
}

impl Job {
    pub fn header(job: &HeaderJob, start_ns: u64, serial: u64) -> Self {
        let mut header = [0u8; 80];
        header[0..4].copy_from_slice(&job.version.to_le_bytes());
        header[4..36].copy_from_slice(&job.prev_block_header_hash);
        header[4..36].reverse();
        header[36..68].copy_from_slice(&job.full_merkle_root);
        header[36..68].reverse();
        header[68..72].copy_from_slice(&job.n_time.to_le_bytes());
        header[72..76].copy_from_slice(&job.n_bits.to_le_bytes());
        Job {
            id: job.job_id,
            work: Work::Header(header),
            start_ns,
            serial,
            solution: None,
            cache: [None; 16],
        }
    }

    pub fn midstates(job: &MidstateJob, start_ns: u64, serial: u64) -> Self {
        // a midstate comes with its last word first, each word big endian
        let states = job
            .midstates
            .iter()
            .map(|midstate| {
                let mut state = [0u32; 8];
                for (word, bytes) in state.iter_mut().rev().zip(midstate.chunks_exact(4)) {
                    *word = u32::from_be_bytes(bytes.try_into().unwrap());
                }
                state
            })
            .collect();
        let mut tail = [0u8; 12];
        tail[0..4].copy_from_slice(&job.merkle_root_end.to_le_bytes());
        tail[4..8].copy_from_slice(&job.n_time.to_le_bytes());
        tail[8..12].copy_from_slice(&job.n_bits.to_le_bytes());
        Job {
            id: job.job_id,
            work: Work::Midstates { states, tail },
            start_ns,
            serial,
            solution: None,
            cache: [None; 16],
        }
    }

    /// The hash of the header job with `version` and the nonce bytes `nonce`, for small core
    /// `small_core`.
    pub fn hash_header(&mut self, version: u32, nonce: [u8; 4], small_core: usize) -> [u32; 8] {
        let Work::Header(header) = &self.work else {
            return [u32::MAX; 8];
        };
        let slot = &mut self.cache[small_core % 16];
        let state = match slot {
            Some((cached, state)) if *cached == version => *state,
            _ => {
                let mut first: [u8; 64] = header[..64].try_into().unwrap();
                first[0..4].copy_from_slice(&version.to_le_bytes());
                let state = midstate(&first);
                *slot = Some((version, state));
                state
            }
        };
        let mut tail = [0u8; 16];
        tail[..12].copy_from_slice(&header[64..76]);
        tail[12..].copy_from_slice(&nonce);
        hash(&state, &tail)
    }

    /// The hash of midstate `index` of the midstate job with the nonce bytes `nonce`.
    pub fn hash_midstate(&self, index: usize, nonce: [u8; 4]) -> [u32; 8] {
        let Work::Midstates { states, tail } = &self.work else {
            return [u32::MAX; 8];
        };
        let Some(state) = states.get(index) else {
            return [u32::MAX; 8];
        };
        let mut last = [0u8; 16];
        last[..12].copy_from_slice(tail);
        last[12..].copy_from_slice(&nonce);
        hash(state, &last)
    }

    /// The version of the header of a header job.
    pub fn version(&self) -> Option<u32> {
        match &self.work {
            Work::Header(header) => Some(u32::from_le_bytes(header[0..4].try_into().unwrap())),
            Work::Midstates { .. } => None,
        }
    }

    /// The midstates of a midstate job (0 for a header job).
    pub fn midstate_count(&self) -> usize {
        match &self.work {
            Work::Header(_) => 0,
            Work::Midstates { states, .. } => states.len(),
        }
    }

    /// Whether `solved`, a solved block header, is this work: for a header job, the same header
    /// but for the nonce and the version bits of `version_mask`; for a midstate job, one of its
    /// midstates, whose index is returned.
    pub fn solved_by(&self, solved: &[u8; 80], version_mask: u32) -> Option<usize> {
        match &self.work {
            Work::Header(header) => {
                let version =
                    |h: &[u8; 80]| u32::from_le_bytes(h[0..4].try_into().unwrap()) & !version_mask;
                (header[4..76] == solved[4..76] && version(header) == version(solved)).then_some(0)
            }
            Work::Midstates { states, tail } => {
                if solved[64..76] != tail[..] {
                    return None;
                }
                let state = midstate(solved[..64].try_into().unwrap());
                states.iter().position(|s| *s == state)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The header of Bitcoin's first block.
    pub(crate) fn genesis() -> [u8; 80] {
        let mut header = [0u8; 80];
        header[0] = 1;
        let merkle_root = [
            0x4a, 0x5e, 0x1e, 0x4b, 0xaa, 0xb8, 0x9f, 0x3a, 0x32, 0x51, 0x8a, 0x88, 0xc3, 0x1b,
            0xc8, 0x7f, 0x61, 0x8f, 0x76, 0x67, 0x3e, 0x2c, 0xc7, 0x7a, 0xb2, 0x12, 0x7b, 0x7a,
            0xfd, 0xed, 0xa3, 0x3b,
        ];
        header[36..68].copy_from_slice(&merkle_root);
        header[36..68].reverse();
        header[68..72].copy_from_slice(&1_231_006_505u32.to_le_bytes());
        header[72..76].copy_from_slice(&0x1d00_ffffu32.to_le_bytes());
        header[76..80].copy_from_slice(&2_083_236_893u32.to_le_bytes());
        header
    }

    #[test]
    fn hashes_the_first_block() {
        let header = genesis();
        let state = midstate(header[..64].try_into().unwrap());
        let hash = hash(&state, header[64..].try_into().unwrap());
        // 000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f
        assert_eq!(hash[7], 0);
        assert_eq!(hash[6].swap_bytes(), 0x0019_d668);
        assert_eq!(hash[0].to_be_bytes(), [0x6f, 0xe2, 0x8c, 0x0a]);
        assert_eq!(zero_bits(&hash), 43);
        assert!(meets_ticket(&hash, 0x0000_00ff));
        // the next bits of the hash are 0001 1001
        assert!(meets_ticket(&hash, 0x0000_e0ff));
        assert!(!meets_ticket(&hash, 0x0000_10ff));
    }

    #[test]
    fn deposits_bits_into_a_mask() {
        assert_eq!(deposit(0b101, 0xffff), 0b101);
        assert_eq!(deposit(0b101, 0b1_1010), 0b1_0010);
        assert_eq!(deposit(0xffff, 0x00f0), 0x00f0);
        assert_eq!(deposit(1, 0), 0);
        assert_eq!(extract(0b1_0010, 0b1_1010), 0b101);
        assert_eq!(extract(deposit(0x2b, 0x1ffe), 0x1ffe), 0x2b);
    }

    #[test]
    fn a_midstate_job_hashes_as_its_header() {
        let header = genesis();
        let state = midstate(header[..64].try_into().unwrap());
        let mut bytes = [0u8; 32];
        for (chunk, word) in bytes.chunks_exact_mut(4).zip(state.iter().rev()) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        let mut midstates = bm13xx_protocol::command::MidstateJob {
            job_id: 1,
            n_bits: 0x1d00_ffff,
            n_time: 1_231_006_505,
            merkle_root_end: u32::from_le_bytes(header[64..68].try_into().unwrap()),
            midstates: Default::default(),
        };
        midstates.midstates.push([0; 32]).unwrap();
        midstates.midstates.push(bytes).unwrap();
        let job = Job::midstates(&midstates, 0, 1);
        let hash = job.hash_midstate(1, header[76..].try_into().unwrap());
        assert_eq!(zero_bits(&hash), 43);
        assert_eq!(job.solved_by(&header, 0), Some(1));
        let mut other = header;
        other[70] ^= 1;
        assert_eq!(job.solved_by(&other, 0), None);
    }
}
