//! The parameter register of a PLL, as every chip lays it out: `LOCKED` in bit 31, `PLLEN` in
//! bit 30, a bypass in bit 29, `FBDIV` in bits 27:16, `REFDIV` in bits 13:8, `POSTDIV1` in bits
//! 6:4 and `POSTDIV2` in bits 2:0.

/// The crystal every clock of a chip comes from.
pub const CRYSTAL_HZ: u64 = 25_000_000;

const LOCKED: u32 = 1 << 31;
const ENABLE: u32 = 1 << 30;
const BYPASS: u32 = 1 << 29;

/// `FBDIV`.
pub const fn fb_div(param: u32) -> u64 {
    ((param >> 16) & 0xfff) as u64
}

/// `REFDIV`, a divider of 0 taken as 1.
pub const fn ref_div(param: u32) -> u64 {
    let div = ((param >> 8) & 0x3f) as u64;
    if div == 0 {
        1
    } else {
        div
    }
}

/// `POSTDIV1` and `POSTDIV2`, as written.
pub const fn post_divs(param: u32) -> (u64, u64) {
    (((param >> 4) & 7) as u64, (param & 7) as u64)
}

/// The PLL is enabled.
pub const fn enabled(param: u32) -> bool {
    param & ENABLE != 0
}

/// The frequency of the PLL's oscillator: the crystal's times `FBDIV / REFDIV`.
///
/// ```
/// assert_eq!(bm13xx_model::pll::vco_hz(0x5060_0111), 2_400_000_000);
/// ```
pub const fn vco_hz(param: u32) -> u64 {
    CRYSTAL_HZ * fb_div(param) / ref_div(param)
}

/// The frequency a PLL gives where each post divider divides by its value plus one: the
/// crystal's when bypassed, none when disabled.
///
/// ```
/// use bm13xx_model::pll::output_hz;
///
/// assert_eq!(output_hz(0xC054_0165), 50_000_000);
/// assert_eq!(output_hz(0x0054_0165), 0);
/// assert_eq!(output_hz(0x2050_0174), 25_000_000);
/// ```
pub const fn output_hz(param: u32) -> u64 {
    if param & BYPASS != 0 {
        return CRYSTAL_HZ;
    }
    if !enabled(param) {
        return 0;
    }
    let (post1, post2) = post_divs(param);
    vco_hz(param) / ((post1 + 1) * (post2 + 1))
}

/// A value written, as the register then reads: `LOCKED` follows `PLLEN`.
///
/// ```
/// use bm13xx_model::pll::stored;
///
/// assert_eq!(stored(0x4054_0165), 0xC054_0165);
/// assert_eq!(stored(0x8054_0165), 0x0054_0165);
/// ```
pub const fn stored(value: u32) -> u32 {
    if enabled(value) {
        value | LOCKED
    } else {
        value & !LOCKED
    }
}
