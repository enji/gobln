//! Optional regular expression runtime (`libgobln_rt_regex.a`) for Gobln (`std::regex`).
//!
//! Linked **only** when `"regex"` appears in post-DCE `IrModule.required_runtime_features`,
//! keeping core `gobln-runtime` completely free of `regex`.
//!
//! Also exposes pure Rust helpers (`compile_regex`, `REGEX_SIZE_LIMIT`, `REGEX_DFA_SIZE_LIMIT`)
//! via `rlib` so future WASI `gobln_host::regex_*` bindings share identical semantics.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use regex::RegexBuilder;
pub use regex::Regex;

/// Maximum compiled NFA/bytecode size accepted by `std::regex::compile`.
pub const REGEX_SIZE_LIMIT: usize = 10 * 1024 * 1024;
/// Maximum compiled DFA cache size accepted by `std::regex::compile`.
pub const REGEX_DFA_SIZE_LIMIT: usize = 2 * 1024 * 1024;

/// Compiles `pattern` using the shared trimmed `regex` builder limits.
pub fn compile_regex(pattern: &str) -> Result<Regex, String> {
    RegexBuilder::new(pattern)
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(REGEX_DFA_SIZE_LIMIT)
        .build()
        .map_err(|e| e.to_string())
}

/// Returns flat half-open byte-offset pairs `[s0, e0, s1, e1, ...]` for all non-overlapping matches.
pub fn regex_find_all_pairs(re: &Regex, text: &str) -> Vec<i64> {
    let mut out = Vec::new();
    for m in re.find_iter(text) {
        out.push(m.start() as i64);
        out.push(m.end() as i64);
    }
    out
}

/// Returns flat `[s0, e0, s1, e1, ...]` (`-1, -1` for unmatched groups), or empty if no match.
pub fn regex_captures_flat(re: &Regex, text: &str) -> Vec<i64> {
    let Some(caps) = re.captures(text) else {
        return Vec::new();
    };
    let n = caps.len();
    let mut out = Vec::with_capacity(n * 2);
    for i in 0..n {
        match caps.get(i) {
            Some(m) => {
                out.push(m.start() as i64);
                out.push(m.end() as i64);
            }
            None => {
                out.push(-1);
                out.push(-1);
            }
        }
    }
    out
}

/// Returns `(groups, flat_pairs)` across all non-overlapping matches (`-1, -1` for unmatched groups).
pub fn regex_captures_all_flat(re: &Regex, text: &str) -> (usize, Vec<i64>) {
    let n = re.captures_len();
    let mut out = Vec::new();
    for caps in re.captures_iter(text) {
        for i in 0..n {
            match caps.get(i) {
                Some(m) => {
                    out.push(m.start() as i64);
                    out.push(m.end() as i64);
                }
                None => {
                    out.push(-1);
                    out.push(-1);
                }
            }
        }
    }
    (n, out)
}

/// Splits `text` on non-overlapping matches of `re`.
pub fn regex_split<'a>(re: &Regex, text: &'a str) -> Vec<&'a str> {
    re.split(text).collect()
}

/// Escapes all regex metacharacters in `text`.
pub fn regex_escape(text: &str) -> String {
    regex::escape(text)
}

#[cfg(not(test))]
unsafe extern "C" {
    fn gob_alloc(size: usize) -> *mut u8;
    fn gob_str_from_utf8_raw(ptr: *const u8, len: usize) -> *mut u8;
    fn gob_str_raw_data(s: *const u8, out_len: *mut usize) -> *const u8;
    fn gob_vec_new(elem_size: i64, cap: i64) -> *mut u8;
    fn gob_vec_push64(v: *mut u8, val: i64) -> *mut u8;
    fn gob_contract_trap(msg_ptr: *const u8, msg_len: i64) -> !;
}

#[cfg(test)]
unsafe fn gob_alloc(size: usize) -> *mut u8 {
    let layout = std::alloc::Layout::from_size_align(size.max(16), 16).unwrap();
    unsafe { std::alloc::alloc_zeroed(layout) }
}

#[cfg(test)]
unsafe fn gob_str_from_utf8_raw(ptr: *const u8, len: usize) -> *mut u8 {
    let _ = (ptr, len);
    std::ptr::null_mut()
}

#[cfg(test)]
unsafe fn gob_str_raw_data(s: *const u8, out_len: *mut usize) -> *const u8 {
    unsafe {
        *out_len = 0;
    }
    s
}

#[cfg(test)]
unsafe fn gob_vec_new(_elem_size: i64, _cap: i64) -> *mut u8 {
    std::ptr::null_mut()
}

#[cfg(test)]
unsafe fn gob_vec_push64(v: *mut u8, _val: i64) -> *mut u8 {
    v
}

#[cfg(test)]
unsafe fn gob_contract_trap(msg_ptr: *const u8, msg_len: i64) -> ! {
    let bytes = unsafe { std::slice::from_raw_parts(msg_ptr, msg_len.max(0) as usize) };
    let msg = std::str::from_utf8(bytes).unwrap_or("trap");
    panic!("{msg}");
}

/// RC-managed `Regex` handle matching `GobBigInt` layout so `gob_rc_dec(ptr, 12)` invokes
/// `drop_fn(payload)` indirectly before freeing `ptr` (zero `regex` coupling in `gobln-runtime`).
#[repr(C)]
struct GobRegex {
    rc: i64,
    _pad: i64,
    payload: *mut Regex,
    drop_fn: extern "C" fn(*mut u8),
}

extern "C" fn gob_regex_drop_payload(raw: *mut u8) {
    if !raw.is_null() {
        unsafe {
            drop(Box::from_raw(raw as *mut Regex));
        }
    }
}

fn trap(msg: &str) -> ! {
    unsafe { gob_contract_trap(msg.as_ptr(), msg.len() as i64) }
}

fn box_regex(re: Regex) -> *mut u8 {
    let hdr = unsafe { gob_alloc(std::mem::size_of::<GobRegex>()) as *mut GobRegex };
    let payload = Box::into_raw(Box::new(re));
    unsafe {
        (*hdr).rc = 1;
        (*hdr)._pad = 0;
        (*hdr).payload = payload;
        (*hdr).drop_fn = gob_regex_drop_payload;
    }
    hdr as *mut u8
}

#[inline]
unsafe fn borrow_regex<'a>(ptr: *const u8) -> &'a Regex {
    if ptr.is_null() {
        trap("gobln runtime trap: null Regex handle\n");
    }
    unsafe {
        let hdr = ptr as *const GobRegex;
        &*(*hdr).payload
    }
}

#[inline]
unsafe fn read_gob_str<'a>(s: *const u8) -> &'a str {
    if s.is_null() {
        return "";
    }
    let mut len: usize = 0;
    let ptr = unsafe { gob_str_raw_data(s, &mut len) };
    if ptr.is_null() || len == 0 {
        return "";
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes).unwrap_or_else(|_| {
        trap("gobln runtime trap: invalid UTF-8 in GobString passed to std::regex\n")
    })
}

#[inline]
fn make_gob_str(s: &str) -> *mut u8 {
    unsafe { gob_str_from_utf8_raw(s.as_ptr(), s.len()) }
}

/// Compiles `pattern` into a `GobRegex` handle.
/// Returns non-null handle on success; returns `null` and writes an owned `String` to `*out_err` on failure.
#[unsafe(no_mangle)]
pub extern "C" fn gob_regex_compile(pattern: *const u8, out_err: *mut *mut u8) -> *mut u8 {
    let pat = unsafe { read_gob_str(pattern) };
    match compile_regex(pat) {
        Ok(re) => box_regex(re),
        Err(msg) => {
            if !out_err.is_null() {
                unsafe {
                    *out_err = make_gob_str(&msg);
                }
            }
            std::ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_regex_is_match(re: *const u8, text: *const u8) -> i32 {
    let r = unsafe { borrow_regex(re) };
    let hay = unsafe { read_gob_str(text) };
    i32::from(r.is_match(hay))
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_regex_find(
    re: *const u8,
    text: *const u8,
    out_start: *mut usize,
    out_end: *mut usize,
) -> i32 {
    let r = unsafe { borrow_regex(re) };
    let hay = unsafe { read_gob_str(text) };
    match r.find(hay) {
        Some(m) => {
            unsafe {
                if !out_start.is_null() {
                    *out_start = m.start();
                }
                if !out_end.is_null() {
                    *out_end = m.end();
                }
            }
            1
        }
        None => 0,
    }
}

/// Returns a `Vec[usize]` of flat half-open byte-offset pairs `[s0, e0, s1, e1, ...]`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_regex_find_all_pairs(re: *const u8, text: *const u8) -> *mut u8 {
    let r = unsafe { borrow_regex(re) };
    let hay = unsafe { read_gob_str(text) };
    let pairs = regex_find_all_pairs(r, hay);
    let mut v = unsafe { gob_vec_new(8, pairs.len() as i64) };
    for off in pairs {
        v = unsafe { gob_vec_push64(v, off) };
    }
    v
}

/// Returns a `Vec[i64]` of `[s0, e0, s1, e1, ...]` (`-1, -1` for unmatched `None` groups).
/// Empty `Vec` means no match.
#[unsafe(no_mangle)]
pub extern "C" fn gob_regex_captures_flat(re: *const u8, text: *const u8) -> *mut u8 {
    let r = unsafe { borrow_regex(re) };
    let hay = unsafe { read_gob_str(text) };
    let flat = regex_captures_flat(r, hay);
    let mut v = unsafe { gob_vec_new(8, flat.len() as i64) };
    for off in flat {
        v = unsafe { gob_vec_push64(v, off) };
    }
    v
}

/// Returns a flat `Vec[i64]` across all matches (`matches * groups * 2`), storing `groups`
/// (`re.captures_len()`) into `*out_groups`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_regex_captures_all_flat(
    re: *const u8,
    text: *const u8,
    out_groups: *mut usize,
) -> *mut u8 {
    let r = unsafe { borrow_regex(re) };
    let hay = unsafe { read_gob_str(text) };
    let (n, flat) = regex_captures_all_flat(r, hay);
    if !out_groups.is_null() {
        unsafe {
            *out_groups = n;
        }
    }
    let mut v = unsafe { gob_vec_new(8, flat.len() as i64) };
    for off in flat {
        v = unsafe { gob_vec_push64(v, off) };
    }
    v
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_regex_replace(re: *const u8, text: *const u8, rep: *const u8) -> *mut u8 {
    let r = unsafe { borrow_regex(re) };
    let hay = unsafe { read_gob_str(text) };
    let replacement = unsafe { read_gob_str(rep) };
    let out = r.replace(hay, replacement);
    make_gob_str(out.as_ref())
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_regex_replace_all(re: *const u8, text: *const u8, rep: *const u8) -> *mut u8 {
    let r = unsafe { borrow_regex(re) };
    let hay = unsafe { read_gob_str(text) };
    let replacement = unsafe { read_gob_str(rep) };
    let out = r.replace_all(hay, replacement);
    make_gob_str(out.as_ref())
}

/// Splits `text` on non-overlapping matches of `re`, returning a `Vec[String]`.
/// Matches `gob_str_lines` element metadata: `elem_size = 8 | ((3 + 1) << 32)` (`RcKind::WithDataAt12`).
#[unsafe(no_mangle)]
pub extern "C" fn gob_regex_split(re: *const u8, text: *const u8) -> *mut u8 {
    let r = unsafe { borrow_regex(re) };
    let hay = unsafe { read_gob_str(text) };
    let mut v = unsafe { gob_vec_new(8 | ((3i64 + 1) << 32), 0) };
    for part in regex_split(r, hay) {
        let s = make_gob_str(part);
        v = unsafe { gob_vec_push64(v, s as usize as i64) };
    }
    v
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_regex_escape(text: *const u8) -> *mut u8 {
    let hay = unsafe { read_gob_str(text) };
    let escaped = regex_escape(hay);
    make_gob_str(&escaped)
}

/// Slices UTF-8 `text[start..end]` (half-open byte offsets guaranteed by `regex` to lie on
/// valid UTF-8 code-point boundaries) into a new owned `String`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_regex_slice_utf8(text: *const u8, start: usize, end: usize) -> *mut u8 {
    let hay = unsafe { read_gob_str(text) };
    match hay.get(start..end) {
        Some(slice) => make_gob_str(slice),
        None => trap("gobln runtime trap: invalid regex slice bounds\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_respects_size_limit_and_unicode_word_boundary() {
        assert!(compile_regex(r"\bword\b").unwrap().is_match("a word b"));
        assert!(compile_regex(r"\bあいう\b").unwrap().is_match(" あいう "));
        assert!(compile_regex("(").is_err());
        assert!(compile_regex(r"(a)\1").is_err());
        assert!(compile_regex("a{10000000}").is_err());
    }
}
