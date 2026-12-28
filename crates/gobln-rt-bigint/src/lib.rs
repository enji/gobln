//! Optional arbitrary-precision integer runtime (`libgobln_rt_bigint.a`) for Gobln.
//!
//! Linked **only** when `"bigint"` appears in post-DCE `IrModule.required_runtime_features`,
//! keeping core `gobln-runtime` completely free of `num-bigint`.
//!
//! Works with `no_std + alloc` so the same algorithms compile cleanly for both native and Wasm targets.

#![cfg_attr(not(any(feature = "std", test)), no_std)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::ToString as _;
use core::cmp::Ordering;

use num_bigint::{BigInt, Sign};
use num_integer::Integer as _;
use num_traits::{Signed as _, ToPrimitive as _, Zero as _};

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[cfg(not(test))]
unsafe extern "C" {
    fn gob_alloc(size: usize) -> *mut u8;
    fn gob_str_from_utf8_raw(ptr: *const u8, len: usize) -> *mut u8;
    fn gob_str_raw_data(s: *const u8, out_len: *mut usize) -> *const u8;
    fn gob_contract_trap(msg_ptr: *const u8, msg_len: i64) -> !;
}

#[cfg(test)]
unsafe fn gob_alloc(size: usize) -> *mut u8 {
    let layout = alloc::alloc::Layout::from_size_align(size.max(16), 16).unwrap();
    unsafe { alloc::alloc::alloc_zeroed(layout) }
}

#[cfg(test)]
unsafe fn gob_str_from_utf8_raw(ptr: *const u8, len: usize) -> *mut u8 {
    let _ = (ptr, len);
    core::ptr::null_mut()
}

#[cfg(test)]
unsafe fn gob_str_raw_data(s: *const u8, out_len: *mut usize) -> *const u8 {
    unsafe {
        *out_len = 0;
    }
    s
}

#[cfg(test)]
unsafe fn gob_contract_trap(msg_ptr: *const u8, msg_len: i64) -> ! {
    let bytes = unsafe { core::slice::from_raw_parts(msg_ptr, msg_len.max(0) as usize) };
    let msg = core::str::from_utf8(bytes).unwrap_or("trap");
    panic!("{msg}");
}

/// RC-managed `BigInt` handle allocated via `gob_alloc` so `gob_get_live_allocs()` tracks it
/// and `gob_rc_dec(ptr, 8)` invokes `drop_fn(payload)` before calling `gob_free(ptr)`.
#[repr(C)]
struct GobBigInt {
    rc: i64,
    _pad: i64,
    payload: *mut BigInt,
    drop_fn: extern "C" fn(*mut u8),
}

extern "C" fn gob_bigint_drop_payload(raw: *mut u8) {
    if !raw.is_null() {
        unsafe {
            drop(Box::from_raw(raw as *mut BigInt));
        }
    }
}

fn trap(msg: &str) -> ! {
    unsafe { gob_contract_trap(msg.as_ptr(), msg.len() as i64) }
}

fn box_bigint(val: BigInt) -> *mut u8 {
    let hdr = unsafe { gob_alloc(core::mem::size_of::<GobBigInt>()) as *mut GobBigInt };
    let payload = Box::into_raw(Box::new(val));
    unsafe {
        (*hdr).rc = 1;
        (*hdr)._pad = 0;
        (*hdr).payload = payload;
        (*hdr).drop_fn = gob_bigint_drop_payload;
    }
    hdr as *mut u8
}

#[inline]
unsafe fn borrow_bigint<'a>(ptr: *const u8) -> &'a BigInt {
    if ptr.is_null() {
        trap("gobln runtime trap: null BigInt handle\n");
    }
    unsafe {
        let hdr = ptr as *const GobBigInt;
        &*(*hdr).payload
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_from_i64(n: i64) -> *mut u8 {
    box_bigint(BigInt::from(n))
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_from_u64(n: u64) -> *mut u8 {
    box_bigint(BigInt::from(n))
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_to_i64(n: *const u8, out_val: *mut i64) -> i32 {
    let bi = unsafe { borrow_bigint(n) };
    match bi.to_i64() {
        Some(v) => {
            unsafe {
                *out_val = v;
            }
            1
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_to_u64(n: *const u8, out_val: *mut u64) -> i32 {
    let bi = unsafe { borrow_bigint(n) };
    match bi.to_u64() {
        Some(v) => {
            unsafe {
                *out_val = v;
            }
            1
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_to_f64(n: *const u8) -> f64 {
    let bi = unsafe { borrow_bigint(n) };
    match bi.to_f64() {
        Some(v) => v,
        None => {
            if bi.is_negative() {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_add(a: *const u8, b: *const u8) -> *mut u8 {
    let ba = unsafe { borrow_bigint(a) };
    let bb = unsafe { borrow_bigint(b) };
    box_bigint(ba + bb)
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_sub(a: *const u8, b: *const u8) -> *mut u8 {
    let ba = unsafe { borrow_bigint(a) };
    let bb = unsafe { borrow_bigint(b) };
    box_bigint(ba - bb)
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_mul(a: *const u8, b: *const u8) -> *mut u8 {
    let ba = unsafe { borrow_bigint(a) };
    let bb = unsafe { borrow_bigint(b) };
    box_bigint(ba * bb)
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_div(a: *const u8, b: *const u8) -> *mut u8 {
    let ba = unsafe { borrow_bigint(a) };
    let bb = unsafe { borrow_bigint(b) };
    if bb.is_zero() {
        trap("gobln runtime trap: BigInt division by zero\n");
    }
    box_bigint(ba / bb)
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_rem(a: *const u8, b: *const u8) -> *mut u8 {
    let ba = unsafe { borrow_bigint(a) };
    let bb = unsafe { borrow_bigint(b) };
    if bb.is_zero() {
        trap("gobln runtime trap: BigInt remainder by zero\n");
    }
    box_bigint(ba % bb)
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_neg(a: *const u8) -> *mut u8 {
    let ba = unsafe { borrow_bigint(a) };
    box_bigint(-ba)
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_abs(a: *const u8) -> *mut u8 {
    let ba = unsafe { borrow_bigint(a) };
    box_bigint(ba.abs())
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_pow(base: *const u8, exp: u32) -> *mut u8 {
    let bb = unsafe { borrow_bigint(base) };
    box_bigint(bb.pow(exp))
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_gcd(a: *const u8, b: *const u8) -> *mut u8 {
    let ba = unsafe { borrow_bigint(a) };
    let bb = unsafe { borrow_bigint(b) };
    box_bigint(ba.gcd(bb))
}

/// Computes `base^exp mod modulus` in `[0, modulus)`.
/// Traps if `exp < 0` or `modulus <= 0`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_mod_pow(
    base: *const u8,
    exp: *const u8,
    modulus: *const u8,
) -> *mut u8 {
    let b = unsafe { borrow_bigint(base) };
    let e = unsafe { borrow_bigint(exp) };
    let m = unsafe { borrow_bigint(modulus) };
    if e.is_negative() {
        trap("gobln runtime trap: BigInt.mod_pow exponent must be non-negative\n");
    }
    if !m.is_positive() {
        trap("gobln runtime trap: BigInt.mod_pow modulus must be positive\n");
    }
    let mut b_norm = b % m;
    if b_norm.is_negative() {
        b_norm += m;
    }
    box_bigint(b_norm.modpow(e, m))
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_bit_len(n: *const u8) -> u64 {
    let bi = unsafe { borrow_bigint(n) };
    bi.bits()
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_signum(n: *const u8) -> i32 {
    let bi = unsafe { borrow_bigint(n) };
    match bi.sign() {
        Sign::Minus => -1,
        Sign::NoSign => 0,
        Sign::Plus => 1,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_is_zero(n: *const u8) -> i32 {
    let bi = unsafe { borrow_bigint(n) };
    i32::from(bi.is_zero())
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_eq(a: *const u8, b: *const u8) -> i32 {
    let ba = unsafe { borrow_bigint(a) };
    let bb = unsafe { borrow_bigint(b) };
    i32::from(ba == bb)
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_cmp(a: *const u8, b: *const u8) -> i64 {
    let ba = unsafe { borrow_bigint(a) };
    let bb = unsafe { borrow_bigint(b) };
    match ba.cmp(bb) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// Deterministic canonical FNV-1a hash over `(sign_tag, little-endian u32 limbs)`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_hash(n: *const u8) -> u64 {
    let bi = unsafe { borrow_bigint(n) };
    let (sign, digits) = bi.to_u32_digits();
    let mut h = FNV_OFFSET;
    let sign_byte: u8 = match sign {
        Sign::Minus => 2,
        Sign::NoSign => 0,
        Sign::Plus => 1,
    };
    h ^= u64::from(sign_byte);
    h = h.wrapping_mul(FNV_PRIME);
    for d in digits {
        for b in d.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(FNV_PRIME);
        }
    }
    h
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_to_string(n: *const u8) -> *mut u8 {
    let bi = unsafe { borrow_bigint(n) };
    let s = bi.to_string();
    unsafe { gob_str_from_utf8_raw(s.as_ptr(), s.len()) }
}

/// Strict radix parser matching Gobln `Parse` / `ParseRadix` rules (no whitespace trimming, no `_`).
/// Returns `-1` on success (writing new `*mut u8` handle to `*out_val`), or a `ParseError` tag:
/// `0 = Empty`, `1 = InvalidDigit`, `3 = InvalidRadix`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_bigint_parse_radix(s: *const u8, radix: u32, out_val: *mut *mut u8) -> i32 {
    if !(2..=36).contains(&radix) {
        return 3; // ParseError.InvalidRadix
    }
    let mut len: usize = 0;
    let data = unsafe { gob_str_raw_data(s, &mut len) };
    let bytes = if data.is_null() || len == 0 {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(data, len) }
    };
    match parse_strict_bigint(bytes, radix) {
        Ok(v) => {
            unsafe {
                *out_val = box_bigint(v);
            }
            -1
        }
        Err(code) => code,
    }
}

fn parse_strict_bigint(bytes: &[u8], radix: u32) -> Result<BigInt, i32> {
    if !(2..=36).contains(&radix) {
        return Err(3);
    }
    if bytes.is_empty() {
        return Err(0);
    }
    let mut start = 0usize;
    if bytes[0] == b'+' || bytes[0] == b'-' {
        start = 1;
        if start == bytes.len() {
            return Err(1);
        }
    }
    for &b in &bytes[start..] {
        let d = match b {
            b'0'..=b'9' => u32::from(b - b'0'),
            b'a'..=b'z' => u32::from(b - b'a') + 10,
            b'A'..=b'Z' => u32::from(b - b'A') + 10,
            _ => return Err(1),
        };
        if d >= radix {
            return Err(1);
        }
    }
    BigInt::parse_bytes(bytes, radix).ok_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_parsing_matches_gobln_rules() {
        assert_eq!(parse_strict_bigint(b"", 10), Err(0));
        assert_eq!(parse_strict_bigint(b"10", 1), Err(3));
        assert_eq!(parse_strict_bigint(b"10", 37), Err(3));
        assert_eq!(parse_strict_bigint(b" 10", 10), Err(1));
        assert_eq!(parse_strict_bigint(b"1_000", 10), Err(1));
        assert_eq!(parse_strict_bigint(b"+", 10), Err(1));
        assert_eq!(parse_strict_bigint(b"-", 10), Err(1));
        assert_eq!(parse_strict_bigint(b"2", 2), Err(1));
        assert_eq!(parse_strict_bigint(b"-0", 10), Ok(BigInt::from(0)));
        assert_eq!(parse_strict_bigint(b"+ff", 16), Ok(BigInt::from(255)));
        assert_eq!(parse_strict_bigint(b"zz", 36), Ok(BigInt::from(1295)));
    }

    #[test]
    fn mod_pow_and_to_f64_behavior() {
        let huge = BigInt::from(2).pow(2048);
        assert_eq!(huge.to_f64(), Some(f64::INFINITY));
        let neg_huge = -huge;
        assert_eq!(neg_huge.to_f64(), Some(f64::NEG_INFINITY));
        // Normalized negative base modpow: (-2)^3 mod 5 == -8 mod 5 == 2
        let b = BigInt::from(-2);
        let e = BigInt::from(3);
        let m = BigInt::from(5);
        let mut bn = &b % &m;
        if bn.is_negative() {
            bn += &m;
        }
        assert_eq!(bn.modpow(&e, &m), BigInt::from(2));
    }
}
