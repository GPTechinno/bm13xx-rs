//! Model of a chain of Bitmain BM13xx Bitcoin mining ASICs, for emulators and driver tests.
//!
//! This crate knows no chip. It holds what a chain of them is whatever they are: the serial
//! line and its frames, how the chips pass commands on and take their addresses, and the
//! search for nonces. What a chip does with its registers, how fast it talks and hashes and
//! where its nonces come from is its [`Model`], which each chip crate (`bm1366`, `bm1370`, …)
//! implements behind its `model` feature.
//!
//! ```ignore
//! use bm13xx_model::Chain;
//! use bm13xx_protocol::command::{Command, Destination};
//!
//! let mut chain = Chain::new(bm1370::model::Bm1370, 2);
//! chain.set_nrst(true);
//! chain.receive(&Command::read_reg(0x00, Destination::All));
//! chain.advance(10_000_000);
//! let mut responses = [0; 18];
//! assert_eq!(chain.read(&mut responses), 18);
//! ```
//!
//! # A chain
//!
//! - **Signals.** [`Chain::set_nrst`] and [`Chain::set_busy`] drive the two signals of a chain
//!   beside its serial line. A chain is made in reset.
//! - **Serial line.** [`Chain::receive`] takes the bytes a host sends, [`Chain::receive_at`]
//!   those sent at a given rate, which the chips take only when it is their own.
//!   [`Chain::read`] gives the responses, each byte when a real line would have carried it
//!   ([`Chain::set_paced`]).
//! - **Time.** Nothing happens by itself: [`Chain::advance`] makes time pass, for the
//!   responses on the line, the conversions of the sensors and the counters of the chips.
//! - **Hashing.** A chip hashes far more than a host can compute. [`Chain::search`] computes
//!   as many hashes as it is told, spread over the chips, their cores and the nonces they go
//!   through, and returns those that meet the ticket mask. [`Chain::set_easy_bits`] lowers
//!   what a hash must meet, and [`Chain::add_solution`] gives the nonce of work known to be
//!   solved, for a search of few hashes to find something.
//! - **Surroundings.** [`Chain::set_die_temperature`] and [`Chain::set_supply_voltage`] set
//!   what the sensors of a chip read. The supply of the chips and what they draw from it are
//!   not this crate's.
//!
//! # What the chain assumes
//!
//! - A chip passes commands on to the next one from its reset until the chain is made
//!   inactive, then again once it has taken an address. Before any address, every chip
//!   answers at address 0.
//! - The rate of the line is the first chip's, for every chip.
//! - While the busy signal is high the chips hold their responses.
//! - A chip that rolls the version of a block header gives each of its small cores a version
//!   of its own, and moves every small core on to the next ones at each sweep
//!   ([`Model::sweep_ns`]); the versions are numbered through the bits of the mask, the
//!   lowest first.
//! - A hash of difficulty 1 counts once in the hash counters, on average: they advance with
//!   the hash rate, not with what a search finds.
//!
//! # Not modelled
//!
//! The delay of a response through the chips before it, the lock time of a PLL, hardware
//! errors, the starting nonce a job gives, and any device behind a chip's I2C controller.

#![no_std]

extern crate alloc;

mod chain;
mod chip;
mod model;
pub mod pll;
mod work;

pub use bm13xx_protocol::command::JobFormat;

pub use self::chain::{Chain, Stats};
pub use self::chip::Chip;
pub use self::model::{CoreCommand, Model, NonceFields};
