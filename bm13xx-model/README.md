# `bm13xx-model`

[![Crate](https://img.shields.io/crates/v/bm13xx-model.svg)](https://crates.io/crates/bm13xx-model)
[![Docs](https://docs.rs/bm13xx-model/badge.svg)](https://docs.rs/bm13xx-model)
[![License](https://img.shields.io/crates/l/bm13xx-model.svg)](#license)
[![CI](https://github.com/GPTechinno/bm13xx-rs/actions/workflows/rust-ci.yml/badge.svg)](https://github.com/GPTechinno/bm13xx-rs/actions/workflows/rust-ci.yml)
![MSRV](https://img.shields.io/badge/rustc-1.87+-blue.svg)

Model of a chain of Bitmain BM13xx Bitcoin mining ASICs, for emulators and driver tests, `no_std`
with `alloc`.

The crate knows no chip. It holds what a chain is whatever its chips are:

- the reset and busy signals, the serial line at the rate of the chips, command frames checked
  and passed along the chain, addresses, responses paced as a real line carries them;
- time, which only passes when told (`Chain::advance`): the conversions of the sensors, the hash
  counters, the seconds of the chips;
- the search for nonces (`Chain::search`): as many hashes as the host is given to compute, spread
  over the chips, their cores and small cores, with an easier target or work known to be solved
  for a short search to find something.

What a chip does with its registers, how fast it talks and hashes and where its nonces come from
is its `Model`, which each chip crate implements behind its `model` feature:
[`bm1362`](https://crates.io/crates/bm1362), [`bm1366`](https://crates.io/crates/bm1366),
[`bm1368`](https://crates.io/crates/bm1368), [`bm1370`](https://crates.io/crates/bm1370),
[`bm1372`](https://crates.io/crates/bm1372) (BM1372 and BM1373),
[`bm1397`](https://crates.io/crates/bm1397).

```rust,ignore
use bm13xx_model::Chain;
use bm13xx_protocol::command::{Command, Destination};

// two BM1370, as `bm1370 = { version = "0.6", features = ["model"] }` gives them
let mut chain = Chain::new(bm1370::model::Bm1370, 2);
chain.set_nrst(true);
chain.receive(&Command::read_reg(0x00, Destination::All));
chain.advance(10_000_000);
let mut responses = [0; 18];
assert_eq!(chain.read(&mut responses), 18);
```

The tests of [`bm13xx-chain`](https://crates.io/crates/bm13xx-chain) run the driver against these
models.

Part of the [`bm13xx-rs`](https://github.com/GPTechinno/bm13xx-rs) workspace.

## License

Licensed under the [GNU General Public License, version 3](https://github.com/GPTechinno/bm13xx-rs/blob/main/LICENSE)
or (at your option) any later version (`GPL-3.0-or-later`).
