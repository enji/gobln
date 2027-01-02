//! Minimal native runtime (`libgobln_runtime.a`) for Gobln `--target native`.
//!
//! Provides:
//! - GC-free Perceus / FBIP precise reference counting over the system allocator
//! - In-place (`rc == 1`) vs Copy-on-Write (`rc > 1`) contiguous collections & FBIP strings
//! - Direct-style native I/O (`Console`, `Fs`, `Clock`, `Shell`)
//! - Multi-threaded structured concurrency (`Async.all`, `Async.race`, `Async.timeout`, `Async.offload`)
//! - C ABI FFI helpers (`Ffi.with_c_str`, `Ffi.manage` destructor invocation)

#![allow(clippy::not_unsafe_ptr_arg_deref)]

#[cfg(not(all(
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
)))]
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc, realloc};
#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
))]
use std::alloc::{Layout, alloc, dealloc};
use std::io::Write as _;
use std::process::Command;
#[cfg(any(feature = "alloc-telemetry", debug_assertions))]
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{ptr, thread};

#[cfg(any(feature = "alloc-telemetry", debug_assertions))]
static ALLOC_COUNT: AtomicI64 = AtomicI64::new(0);
#[cfg(any(feature = "alloc-telemetry", debug_assertions))]
static LIVE_ALLOCS: AtomicI64 = AtomicI64::new(0);

#[cfg(all(
    any(target_os = "linux", target_os = "macos"),
    target_pointer_width = "64"
))]
unsafe extern "C" {
    #[link_name = "malloc"]
    fn c_malloc(size: usize) -> *mut core::ffi::c_void;
    #[link_name = "calloc"]
    fn c_calloc(nmemb: usize, size: usize) -> *mut core::ffi::c_void;
    #[link_name = "realloc"]
    fn c_realloc(ptr: *mut core::ffi::c_void, size: usize) -> *mut core::ffi::c_void;
    #[link_name = "free"]
    fn c_free(ptr: *mut core::ffi::c_void);
    #[link_name = "posix_memalign"]
    fn c_posix_memalign(
        memptr: *mut *mut core::ffi::c_void,
        alignment: usize,
        size: usize,
    ) -> core::ffi::c_int;
}
static MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();
static SYS_ARGS: OnceLock<Vec<Vec<u8>>> = OnceLock::new();

const VEC_DROP_FN_TAG: i64 = 13;

#[inline]
fn vec_elem_size(raw: i64) -> usize {
    (raw & 0xFFFF) as usize
}

#[inline]
fn vec_elem_rc_kind(raw: i64) -> Option<i32> {
    let tag = raw >> 32;
    if tag > 0 && tag < VEC_DROP_FN_TAG {
        Some((tag - 1) as i32)
    } else {
        None
    }
}

#[inline]
fn vec_elem_has_rc(raw: i64) -> bool {
    (raw >> 32) > 0
}

#[inline]
unsafe fn drop_vec_elem_at(gv: *const GobVec, idx: usize) {
    unsafe {
        let meta = (*gv).elem_size;
        let tag = meta >> 32;
        if tag <= 0 {
            return;
        }
        let data = (*gv).data;
        if data.is_null() {
            return;
        }
        let es = vec_elem_size(meta);
        if tag == VEC_DROP_FN_TAG {
            let elem_ptr = if es == 8 {
                *(data.add(idx * 8) as *const *mut u8)
            } else {
                *(data.add(idx * es) as *const usize) as *mut u8
            };
            let drop_fn_raw = (*gv).drop_fn;
            if !elem_ptr.is_null() && drop_fn_raw != 0 {
                let drop_fn: extern "C" fn(*mut u8) = std::mem::transmute(drop_fn_raw);
                drop_fn(elem_ptr);
            }
        } else if let Some(elem_kind) = vec_elem_rc_kind(meta) {
            if es == 16 && elem_kind == 9 {
                let env_ptr = *(data.add(idx * 16 + 8) as *const *mut u8);
                gob_rc_dec(env_ptr, 9);
            } else {
                let elem_ptr = if es == 8 {
                    *(data.add(idx * 8) as *const *mut u8)
                } else {
                    *(data.add(idx * es) as *const usize) as *mut u8
                };
                gob_rc_dec(elem_ptr, elem_kind);
            }
        }
    }
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

// 16-byte hidden size header `[alloc_size: usize, _pad: usize]` used by non-Unix64 targets
// (so `std::alloc::{dealloc, realloc}` can reconstruct the exact `Layout`) and by `gob_ffi_*_cstr`.
// On 64-bit Linux/macOS, `malloc`/`calloc`/`realloc` return 16-byte aligned pointers and track
// allocation size internally, so `gob_alloc`/`gob_alloc_uninit`/`gob_free`/`gob_realloc_raw` omit it.
const META_HDR: usize = 16;

/// Sentinel returned by `gob_get_alloc_count()` / `gob_get_live_allocs()` when
/// allocation telemetry is disabled (release builds without `--features alloc-telemetry`).
pub const TELEMETRY_DISABLED_SENTINEL: i64 = -1;

/// Returns `1` when allocation telemetry is enabled (`debug_assertions` or `alloc-telemetry`), else `0`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_alloc_telemetry_enabled() -> i32 {
    if cfg!(any(feature = "alloc-telemetry", debug_assertions)) {
        1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_get_alloc_count() -> i64 {
    #[cfg(any(feature = "alloc-telemetry", debug_assertions))]
    {
        ALLOC_COUNT.load(Ordering::Relaxed)
    }
    #[cfg(not(any(feature = "alloc-telemetry", debug_assertions)))]
    {
        TELEMETRY_DISABLED_SENTINEL
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_get_live_allocs() -> i64 {
    #[cfg(any(feature = "alloc-telemetry", debug_assertions))]
    {
        LIVE_ALLOCS.load(Ordering::Relaxed)
    }
    #[cfg(not(any(feature = "alloc-telemetry", debug_assertions)))]
    {
        TELEMETRY_DISABLED_SENTINEL
    }
}

#[inline(always)]
fn telemetry_on_alloc() {
    #[cfg(any(feature = "alloc-telemetry", debug_assertions))]
    {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        LIVE_ALLOCS.fetch_add(1, Ordering::Relaxed);
    }
}

#[inline(always)]
fn telemetry_on_free() {
    #[cfg(any(feature = "alloc-telemetry", debug_assertions))]
    {
        LIVE_ALLOCS.fetch_sub(1, Ordering::Relaxed);
    }
}

fn alloc_raw(size: usize, zeroed: bool) -> *mut u8 {
    let req = size.max(16);
    let aligned = (req + 15) & !15;
    #[cfg(all(
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    ))]
    {
        let raw = unsafe {
            if zeroed {
                c_calloc(aligned, 1)
            } else {
                c_malloc(aligned)
            }
        }
        .cast::<u8>();
        if raw.is_null() {
            std::process::abort();
        }
        raw
    }
    #[cfg(not(all(
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    )))]
    {
        let total = META_HDR + aligned;
        let layout = Layout::from_size_align(total, 16).expect("valid alloc layout");
        let raw = unsafe {
            if zeroed {
                alloc_zeroed(layout)
            } else {
                alloc(layout)
            }
        };
        if raw.is_null() {
            std::process::abort();
        }
        unsafe {
            *(raw as *mut usize) = total;
            raw.add(META_HDR)
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_alloc(size: usize) -> *mut u8 {
    let ptr = alloc_raw(size, true);
    telemetry_on_alloc();
    ptr
}

/// Uninitialized counterpart to `gob_alloc` for sites (like `StructNew` and `EnumNew`) that
/// immediately overwrite `rc`, header metadata/tag, and every non-`Unit` field before any read
/// or escape. Paired with the exact same alignment, OOM abort, telemetry, and `gob_free` contract.
#[unsafe(no_mangle)]
pub extern "C" fn gob_alloc_uninit(size: usize) -> *mut u8 {
    let ptr = alloc_raw(size, false);
    telemetry_on_alloc();
    ptr
}

// 32-byte aligned allocation for `SoaVec[T]` column buffers (vectorizer wants `align 32`).
// On 64-bit Linux/macOS `posix_memalign` + `free`; elsewhere a 32-byte hidden size header
// (`[alloc_size: usize, pad: 3*usize]`) so `dealloc` can reconstruct the exact `Layout`.
#[inline(always)]
#[allow(dead_code)]
fn alloc32_size_header(_size: usize) -> usize {
    32
}

unsafe fn alloc32(size: usize, zeroed: bool) -> *mut u8 {
    let req = size.max(32);
    let aligned = (req + 31) & !31;
    #[cfg(all(
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    ))]
    {
        let mut raw: *mut core::ffi::c_void = ptr::null_mut();
        let rc = unsafe { c_posix_memalign(&mut raw, 32, aligned) };
        if rc != 0 || raw.is_null() {
            std::process::abort();
        }
        if zeroed {
            unsafe { ptr::write_bytes(raw as *mut u8, 0, aligned) };
        }
        raw as *mut u8
    }
    #[cfg(not(all(
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    )))]
    {
        let hdr = alloc32_size_header(size);
        let total = hdr + aligned;
        let layout = Layout::from_size_align(total, 32).expect("valid aligned alloc layout");
        let raw = unsafe {
            if zeroed {
                alloc_zeroed(layout)
            } else {
                alloc(layout)
            }
        };
        if raw.is_null() {
            std::process::abort();
        }
        unsafe {
            *(raw as *mut usize) = total;
            raw.add(hdr)
        }
    }
}

unsafe fn free32(ptr: *mut u8, _size: usize) {
    if ptr.is_null() {
        return;
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    ))]
    {
        unsafe { c_free(ptr.cast::<core::ffi::c_void>()) };
    }
    #[cfg(not(all(
        any(target_os = "linux", target_os = "macos"),
        target_pointer_width = "64"
    )))]
    {
        let hdr = alloc32_size_header(_size);
        unsafe {
            let raw = ptr.sub(hdr);
            let total = *(raw as *const usize);
            let layout = Layout::from_size_align(total, 32).expect("valid aligned free layout");
            dealloc(raw, layout);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_alloc_aligned32(size: usize) -> *mut u8 {
    let ptr = unsafe { alloc32(size, false) };
    telemetry_on_alloc();
    ptr
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_free_aligned32(ptr: *mut u8, size: usize) {
    unsafe { free32(ptr, size) };
    telemetry_on_free();
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_free(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        #[cfg(all(
            any(target_os = "linux", target_os = "macos"),
            target_pointer_width = "64"
        ))]
        {
            c_free(ptr.cast::<core::ffi::c_void>());
        }
        #[cfg(not(all(
            any(target_os = "linux", target_os = "macos"),
            target_pointer_width = "64"
        )))]
        {
            let raw = ptr.sub(META_HDR);
            let total = *(raw as *const usize);
            let layout = Layout::from_size_align(total, 16).expect("valid free layout");
            dealloc(raw, layout);
        }
    }
    telemetry_on_free();
}

unsafe fn gob_realloc_raw(ptr: *mut u8, new_size: usize) -> *mut u8 {
    if ptr.is_null() {
        return gob_alloc(new_size);
    }
    let req = new_size.max(16);
    let aligned = (req + 15) & !15;
    unsafe {
        #[cfg(all(
            any(target_os = "linux", target_os = "macos"),
            target_pointer_width = "64"
        ))]
        {
            let new_raw = c_realloc(ptr.cast::<core::ffi::c_void>(), aligned).cast::<u8>();
            if new_raw.is_null() {
                std::process::abort();
            }
            new_raw
        }
        #[cfg(not(all(
            any(target_os = "linux", target_os = "macos"),
            target_pointer_width = "64"
        )))]
        {
            let new_total = META_HDR + aligned;
            let old_raw = ptr.sub(META_HDR);
            let old_total = *(old_raw as *const usize);
            let old_layout = Layout::from_size_align(old_total, 16).expect("valid realloc layout");
            let new_raw = realloc(old_raw, old_layout, new_total);
            if new_raw.is_null() {
                std::process::abort();
            }
            *(new_raw as *mut usize) = new_total;
            new_raw.add(META_HDR)
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_rc_inc(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        let rc_ptr = ptr as *mut i64;
        if *rc_ptr > 0 {
            *rc_ptr += 1;
        }
    }
}

/// Perceus deterministic `RcDec` across all native heap object kinds:
/// 0 = Simple (Struct / Enum)
/// 1 = WithDataAt16 (Vec / Heap -> native `data` at offset +32)
/// 2 = WithDataAt20 (Deque -> native `data` at offset +40)
/// 3 = WithDataAt12 (String / SortedMap / BitSet -> native `data` at offset +24)
/// 4 = Map (entries at +32, buckets at +40)
/// 5 = EffectDict (env_ptr at +16)
/// 6 = ManagedPtr (raw_ptr at +16, free_fn at +24)
/// 11 = Grid (`GobGrid`: width*height elements with elem_size tag + drop_fn)
/// 12 = Regex (`GobRegex`: `[rc, pad, payload, drop_fn]`, indirect drop)
#[unsafe(no_mangle)]
pub extern "C" fn gob_rc_dec(ptr: *mut u8, kind: i32) {
    if ptr.is_null() {
        return;
    }
    unsafe {
        let rc_ptr = ptr as *mut i64;
        let rc = *rc_ptr;
        if rc <= 0 {
            return; // static immortal sentinel (-1) or already 0
        }
        let next = rc - 1;
        *rc_ptr = next;
        if next != 0 {
            return;
        }
        match kind {
            1 => {
                let gv = ptr as *const GobVec;
                let meta = (*gv).elem_size;
                let data = (*gv).data;
                if vec_elem_has_rc(meta) && !data.is_null() {
                    let len = (*gv).len.max(0) as usize;
                    for i in 0..len {
                        drop_vec_elem_at(gv, i);
                    }
                }
                gob_free(data);
            }
            2 => {
                let gd = ptr as *const GobDeque;
                let data = (*gd).data;
                let meta = (*gd).elem_size;
                let tag = meta >> 32;
                if tag > 0 && !data.is_null() {
                    let len = (*gd).len.max(0) as usize;
                    let cap = (*gd).cap.max(0) as usize;
                    let head = (*gd).head.max(0) as usize;
                    let es = vec_elem_size(meta);
                    if cap > 0 {
                        for i in 0..len {
                            let pos = (head + i) % cap;
                            let p = data.add(pos * es);
                            let val = if es == 8 {
                                *(p as *const i64)
                            } else {
                                (*(p as *const u32)) as i64
                            };
                            drop_tagged_i64(val, tag, (*gd).drop_fn);
                        }
                    }
                }
                gob_free(data);
            }
            3 => {
                let data = *(ptr.add(24) as *const *mut u8);
                gob_free(data);
            }
            4 => {
                let gm = ptr as *const GobMap;
                let entries = (*gm).entries;
                let buckets = (*gm).buckets;
                let used = (*gm).used_entries.max(0) as usize;
                let key_kind = (*gm).key_kind;
                let k_tag = map_key_rc_tag(key_kind);
                let v_tag = map_val_rc_tag(key_kind);
                if (k_tag > 0 || v_tag > 0) && !entries.is_null() {
                    for slot in 0..used {
                        let e = *entries.add(slot);
                        if e.live != 0 {
                            drop_tagged_i64(e.key, k_tag, (*gm).key_drop_fn);
                            drop_tagged_i64(e.val, v_tag, (*gm).val_drop_fn);
                        }
                    }
                }
                gob_free(entries as *mut u8);
                gob_free(buckets as *mut u8);
            }
            5 => {
                let env_ptr = *(ptr.add(16) as *const *mut u8);
                let drop_fn_raw = *(ptr.add(24) as *const usize);
                if !env_ptr.is_null() && drop_fn_raw != 0 {
                    let drop_fn: extern "C" fn(*mut u8) = std::mem::transmute(drop_fn_raw);
                    drop_fn(env_ptr);
                } else {
                    gob_rc_dec(env_ptr, 0);
                }
            }
            6 | 8 | 12 => {
                let raw = *(ptr.add(16) as *const *mut u8);
                let free_fn_raw = *(ptr.add(24) as *const usize);
                if !raw.is_null() && free_fn_raw != 0 {
                    let free_fn: extern "C" fn(*mut u8) = std::mem::transmute(free_fn_raw);
                    free_fn(raw);
                }
            }
            7 => {
                let backing_vec = *(ptr.add(8) as *const *mut u8);
                gob_rc_dec(backing_vec, 1);
            }
            9 => {
                // Tier 2 ClosureEnv: drop captured RC fields BEFORE freeing env block.
                let drop_fn_raw = *(ptr.add(8) as *const usize);
                if drop_fn_raw != 0 {
                    let drop_fn: extern "C" fn(*mut u8) = std::mem::transmute(drop_fn_raw);
                    drop_fn(ptr);
                }
            }
            10 => {
                // SortedMap: drop live keys/values in 0..len BEFORE freeing data buffer and header.
                let sm = ptr as *const GobSortedMap;
                let data = (*sm).data;
                let len = (*sm).len.max(0) as usize;
                let key_kind = (*sm).key_kind;
                let k_tag = map_key_rc_tag(key_kind);
                let v_tag = map_val_rc_tag(key_kind);
                if (k_tag > 0 || v_tag > 0) && !data.is_null() {
                    for i in 0..len {
                        let e = *data.add(i);
                        drop_tagged_i64(e.key, k_tag, (*sm).key_drop_fn);
                        drop_tagged_i64(e.val, v_tag, (*sm).val_drop_fn);
                    }
                }
                gob_free(data as *mut u8);
            }
            11 => {
                // Grid: drop width*height RC elements BEFORE freeing data buffer and header.
                let gg = ptr as *const GobGrid;
                let meta = (*gg).elem_size;
                let tag = meta >> 32;
                let data = (*gg).data;
                if tag > 0 && !data.is_null() {
                    let total = (*gg)
                        .width
                        .max(0)
                        .checked_mul((*gg).height.max(0))
                        .unwrap_or(0) as usize;
                    let es = vec_elem_size(meta);
                    let drop_fn = (*gg).drop_fn;
                    for i in 0..total {
                        let p = data.add(i * es);
                        let val = if es == 8 {
                            *(p as *const i64)
                        } else {
                            (*(p as *const u32)) as i64
                        };
                        drop_tagged_i64(val, tag, drop_fn);
                    }
                }
                gob_free(data);
            }
            13 => {
                // SoaVec: free every 32-byte aligned column buffer, then the header.
                let ncols = (*((ptr.add(24)) as *const i64)).max(0) as usize;
                let cap = (*((ptr.add(16)) as *const i64)).max(0) as usize;
                for c in 0..ncols {
                    let col_ptr = *(ptr.add(32 + 8 * c) as *const *mut u8);
                    let col_size =
                        (*((ptr.add(32 + 8 * ncols + 8 * c)) as *const i64)).max(0) as usize;
                    if !col_ptr.is_null() {
                        free32(col_ptr, cap.saturating_mul(col_size));
                    }
                }
            }
            _ => {}
        }
        gob_free(ptr);
    }
}

// ============================================================================
// SoaVec[T] (Phase 1): `[rc(+0), len(+8), cap(+16), ncols(+24), col_ptrs(+32), col_sizes(+32+8*ncols)]`
// Each column is a separate 32-byte aligned allocation shared by one len/cap.
// ============================================================================

#[inline]
unsafe fn soa_ncols(s: *const u8) -> usize {
    unsafe { (*((s.add(24)) as *const i64)).max(0) as usize }
}

#[inline]
unsafe fn soa_col_idx(s: *const u8, col: i64) -> usize {
    let n = unsafe { soa_ncols(s) };
    let c = col.max(0) as usize;
    if c >= n {
        let msg = "soa column index out of bounds";
        gob_contract_trap(msg.as_ptr(), msg.len() as i64);
    }
    c
}

#[inline]
unsafe fn soa_col_ptr_raw(s: *const u8, c: usize) -> *mut u8 {
    unsafe { *(s.add(32 + 8 * c) as *const *mut u8) }
}

#[inline]
unsafe fn soa_col_size_raw(s: *const u8, c: usize) -> usize {
    let n = unsafe { soa_ncols(s) };
    unsafe { (*((s.add(32 + 8 * n + 8 * c)) as *const i64)).max(0) as usize }
}

unsafe fn soa_write_elem(dst: *mut u8, size: usize, val: i64) {
    unsafe {
        match size {
            8 => *(dst as *mut i64) = val,
            4 => *(dst as *mut u32) = val as u32,
            2 => *(dst as *mut u16) = val as u16,
            1 => *dst = val as u8,
            _ => {
                let bytes = val.to_le_bytes();
                for i in 0..size.min(8) {
                    *dst.add(i) = bytes[i];
                }
            }
        }
    }
}

unsafe fn soa_read_elem(src: *const u8, size: usize) -> i64 {
    unsafe {
        match size {
            8 => *(src as *const i64),
            4 => (*(src as *const u32)) as i64,
            2 => (*(src as *const u16)) as i64,
            1 => (*src) as i64,
            _ => 0,
        }
    }
}

unsafe fn soa_copy_elem(dst: *mut u8, src: *const u8, size: usize) {
    unsafe {
        if dst != src as *mut u8 {
            ptr::copy_nonoverlapping(src, dst, size);
        }
    }
}

/// Clones a `SoaVec` header + all column buffers (used when `rc != 1`).
unsafe fn soa_clone(s: *mut u8) -> *mut u8 {
    unsafe {
        let ncols = soa_ncols(s);
        let len = (*((s.add(8)) as *const i64)).max(0) as usize;
        let cap = (*((s.add(16)) as *const i64)).max(0) as usize;
        let hdr = 32 + 16 * ncols;
        let n = gob_alloc(hdr);
        *(n as *mut i64) = 1;
        *(n.add(8) as *mut i64) = len as i64;
        *(n.add(16) as *mut i64) = cap as i64;
        *(n.add(24) as *mut i64) = ncols as i64;
        for c in 0..ncols {
            let size = soa_col_size_raw(s, c);
            *(n.add(32 + 8 * ncols + 8 * c) as *mut i64) = size as i64;
            let old_p = soa_col_ptr_raw(s, c);
            if old_p.is_null() || cap == 0 {
                *(n.add(32 + 8 * c) as *mut *mut u8) = ptr::null_mut();
            } else {
                let new_p = alloc32(cap * size, false);
                ptr::copy_nonoverlapping(old_p, new_p, len * size);
                *(n.add(32 + 8 * c) as *mut *mut u8) = new_p;
            }
        }
        gob_rc_dec(s, 13);
        n
    }
}

unsafe fn soa_ensure_unique(s: *mut u8) -> *mut u8 {
    unsafe {
        if *(s as *const i64) == 1 {
            s
        } else {
            soa_clone(s)
        }
    }
}

unsafe fn soa_ensure_cap(s: *mut u8, needed: usize) {
    unsafe {
        let cap = (*((s.add(16)) as *const i64)).max(0) as usize;
        if needed <= cap {
            return;
        }
        let ncols = soa_ncols(s);
        let mut new_cap = cap.max(4);
        while new_cap < needed {
            new_cap *= 2;
        }
        for c in 0..ncols {
            let size = soa_col_size_raw(s, c);
            let old_p = soa_col_ptr_raw(s, c);
            let new_p = alloc32(new_cap.saturating_mul(size), false);
            if !old_p.is_null() {
                let len = (*((s.add(8)) as *const i64)).max(0) as usize;
                ptr::copy_nonoverlapping(old_p, new_p, len * size);
                free32(old_p, cap.saturating_mul(size));
            }
            *(s.add(32 + 8 * c) as *mut *mut u8) = new_p;
        }
        *(s.add(16) as *mut i64) = new_cap as i64;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_soa_ensure_unique(s: *mut u8) -> *mut u8 {
    unsafe { soa_ensure_unique(s) }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_soa_new(ncols: i64, col_sizes: *const i64) -> *mut u8 {
    unsafe {
        let n = ncols.max(0) as usize;
        let hdr = 32 + 16 * n;
        let s = gob_alloc(hdr);
        *(s as *mut i64) = 1;
        *(s.add(8) as *mut i64) = 0;
        *(s.add(16) as *mut i64) = 0;
        *(s.add(24) as *mut i64) = n as i64;
        for c in 0..n {
            *(s.add(32 + 8 * c) as *mut *mut u8) = ptr::null_mut();
            let sz = if col_sizes.is_null() {
                8
            } else {
                *col_sizes.add(c)
            };
            *(s.add(32 + 8 * n + 8 * c) as *mut i64) = sz.max(1);
        }
        s
    }
}

/// Allocates an empty `SoaVec[T]` with pre-allocated 32-byte aligned column buffers
/// (`len = 0`, `cap = cap`), avoiding repeated doubling reallocs during initialization.
/// `cap < 0` traps (matching runtime conventions); `cap == 0` behaves like `gob_soa_new`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_soa_with_capacity(
    ncols: i64,
    col_sizes: *const i64,
    cap: i64,
) -> *mut u8 {
    unsafe {
        if cap < 0 {
            let msg = "with_capacity: capacity out of bounds";
            gob_contract_trap(msg.as_ptr(), msg.len() as i64);
        }
        let cap = cap as usize;
        let s = gob_soa_new(ncols, col_sizes);
        let n = soa_ncols(s);
        if cap == 0 {
            return s;
        }
        for c in 0..n {
            let size = soa_col_size_raw(s, c);
            let bytes = cap
                .checked_mul(size)
                .expect("soa with_capacity size overflow");
            let p = alloc32(bytes, false);
            *(s.add(32 + 8 * c) as *mut *mut u8) = p;
        }
        *(s.add(16) as *mut i64) = cap as i64;
        s
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_soa_len(s: *const u8) -> i64 {
    if s.is_null() {
        0
    } else {
        unsafe { *(s.add(8) as *const i64) }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_soa_col_ptr(s: *const u8, col: i64) -> *mut u8 {
    if s.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let c = soa_col_idx(s, col);
        soa_col_ptr_raw(s, c)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_soa_push_value(s: *mut u8, vals: *const i64) -> *mut u8 {
    unsafe {
        let s = soa_ensure_unique(s);
        let len = (*((s.add(8)) as *const i64)).max(0) as usize;
        soa_ensure_cap(s, len + 1);
        let ncols = soa_ncols(s);
        for c in 0..ncols {
            let size = soa_col_size_raw(s, c);
            let p = soa_col_ptr_raw(s, c).add(len * size);
            let v = if vals.is_null() { 0 } else { *vals.add(c) };
            soa_write_elem(p, size, v);
        }
        *(s.add(8) as *mut i64) = (len + 1) as i64;
        s
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_soa_swap_remove(s: *mut u8, idx: i64) -> *mut u8 {
    unsafe {
        let len = (*((s.add(8)) as *const i64)).max(0) as i64;
        if idx < 0 || idx >= len {
            let msg = "index out of bounds";
            gob_contract_trap(msg.as_ptr(), msg.len() as i64);
        }
        let s = soa_ensure_unique(s);
        let last = len - 1;
        if idx != last {
            let ncols = soa_ncols(s);
            for c in 0..ncols {
                let size = soa_col_size_raw(s, c);
                let base = soa_col_ptr_raw(s, c);
                let dst = base.add((idx as usize) * size);
                let src = base.add((last as usize) * size);
                soa_copy_elem(dst, src, size);
            }
        }
        *(s.add(8) as *mut i64) = last;
        s
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_soa_col_get(s: *const u8, col: i64, idx: i64) -> i64 {
    unsafe {
        let len = (*((s.add(8)) as *const i64)).max(0) as i64;
        if idx < 0 || idx >= len {
            let msg = "index out of bounds";
            gob_contract_trap(msg.as_ptr(), msg.len() as i64);
        }
        let c = soa_col_idx(s, col);
        let size = soa_col_size_raw(s, c);
        let p = soa_col_ptr_raw(s, c).add((idx as usize) * size);
        soa_read_elem(p, size)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_soa_col_set(s: *mut u8, col: i64, idx: i64, val: i64) -> *mut u8 {
    unsafe {
        let len = (*((s.add(8)) as *const i64)).max(0) as i64;
        if idx < 0 || idx >= len {
            let msg = "index out of bounds";
            gob_contract_trap(msg.as_ptr(), msg.len() as i64);
        }
        let s = soa_ensure_unique(s);
        let c = soa_col_idx(s, col);
        let size = soa_col_size_raw(s, c);
        let p = soa_col_ptr_raw(s, c).add((idx as usize) * size);
        soa_write_elem(p, size, val);
        s
    }
}

// ============================================================================
// FBIP Dynamic / Static UTF-8 Strings
// ============================================================================
// Static literal:  [rc: i64 = -1 (+0), len: i64 (+8), bytes (+16..)]
// Dynamic string:  [rc: i64 (+0), len: i64 (+8), cap: i64 (+16), data: *mut u8 (+24)]

#[repr(C)]
struct GobString {
    rc: i64,
    len: i64,
    cap: i64,
    data: *mut u8,
}

unsafe fn str_slice<'a>(s: *const u8) -> &'a [u8] {
    if s.is_null() {
        return &[];
    }
    unsafe {
        let rc = *(s as *const i64);
        let len = (*(s.add(8) as *const i64)).max(0) as usize;
        let data = if rc < 0 {
            s.add(16)
        } else {
            *(s.add(24) as *const *const u8)
        };
        if data.is_null() || len == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(data, len)
        }
    }
}

fn alloc_string_from_bytes(bytes: &[u8]) -> *mut u8 {
    let cap = bytes.len().max(16);
    let hdr = gob_alloc(std::mem::size_of::<GobString>()) as *mut GobString;
    let data = gob_alloc(cap);
    unsafe {
        if !bytes.is_empty() {
            ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        }
        (*hdr).rc = 1;
        (*hdr).len = bytes.len() as i64;
        (*hdr).cap = cap as i64;
        (*hdr).data = data;
    }
    hdr as *mut u8
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_from_utf8_raw(ptr: *const u8, len: usize) -> *mut u8 {
    let bytes = if ptr.is_null() || len == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    };
    alloc_string_from_bytes(bytes)
}

/// Converts a UTF-8-validated `Vec[u8]` (`elem_size = 1`) into a `String`, consuming `v`.
///
/// - `len == 0`: decrements `v` via `gob_rc_dec(v, 1)` (freeing any `cap > 0` data buffer)
///   and returns `STATIC_EMPTY_STR`.
/// - `rc == 1` (strictly) with non-null `data` and `elem_size == 1`: allocates only the
///   `GobString` header, steals `(len, cap, data)` in `O(1)`, and frees `v`'s header via
///   `gob_free(v)` directly (zero `memcpy`, zero net payload alloc/free).
/// - Otherwise (`rc >= 2`): allocates a fresh `String` via `alloc_string_from_bytes` (`O(N)`
///   `memcpy`) and calls `gob_rc_dec(v, 1)`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_str_from_u8_vec_unchecked(v: *mut u8) -> *mut u8 {
    if v.is_null() {
        return (&STATIC_EMPTY_STR as *const StaticEmptyStr) as *mut u8;
    }
    unsafe {
        let gv = v as *const GobVec;
        let len = (*gv).len;
        if len <= 0 {
            gob_rc_dec(v, 1);
            return (&STATIC_EMPTY_STR as *const StaticEmptyStr) as *mut u8;
        }
        let rc = (*gv).rc;
        let cap = (*gv).cap;
        let data = (*gv).data;
        let es = vec_elem_size((*gv).elem_size);
        if rc == 1 && !data.is_null() && es == 1 {
            let hdr = gob_alloc(std::mem::size_of::<GobString>()) as *mut GobString;
            (*hdr).rc = 1;
            (*hdr).len = len;
            (*hdr).cap = cap;
            (*hdr).data = data;
            gob_free(v);
            return hdr as *mut u8;
        }
        let bytes = if data.is_null() {
            &[][..]
        } else {
            debug_assert_eq!(es, 1, "gob_str_from_u8_vec_unchecked requires elem_size == 1");
            std::slice::from_raw_parts(data, len as usize)
        };
        let out = alloc_string_from_bytes(bytes);
        gob_rc_dec(v, 1);
        out
    }
}

/// Converts a `String` into a `Vec[u8]` (`elem_size = 1`), consuming `s`.
///
/// - `s.is_null()` or `len <= 0`: calls `gob_rc_dec(s, 3)` (safe no-op on immortal `rc == -1`,
///   frees `data` + header on heap `rc == 1 && cap > 0`) and returns a fresh empty `Vec[u8]`.
/// - `rc == 1` (strictly) with non-null `data` and `cap >= len`: allocates only the 48 B
///   `GobVec` header, steals `(len, cap, data)` in `O(1)`, and frees `s`'s 32 B header directly
///   via `gob_free(s)` (zero `memcpy`, zero net payload alloc/free).
/// - Otherwise (`rc == -1` static literal reading inline bytes at `s + 16`, or `rc >= 2` shared
///   heap reading `data` at `s + 24`): allocates a fresh `Vec[u8]` (`elem_size = 1`), copies
///   `len` bytes, and calls `gob_rc_dec(s, 3)`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_u8_vec_from_str(s: *mut u8) -> *mut u8 {
    if s.is_null() {
        return gob_vec_new(1, 0);
    }
    unsafe {
        let rc = *(s as *const i64);
        let len = *(s.add(8) as *const i64);
        if len <= 0 {
            gob_rc_dec(s, 3);
            return gob_vec_new(1, 0);
        }
        if rc == 1 {
            let cap = *(s.add(16) as *const i64);
            let data = *(s.add(24) as *const *mut u8);
            if !data.is_null() && cap >= len {
                let v = gob_alloc(std::mem::size_of::<GobVec>()) as *mut GobVec;
                (*v).rc = 1;
                (*v).len = len;
                (*v).cap = cap;
                (*v).elem_size = 1;
                (*v).data = data;
                (*v).drop_fn = 0;
                gob_free(s);
                return v as *mut u8;
            }
        }
        let src = str_slice(s);
        let v = gob_vec_new(1, src.len() as i64);
        let gv = v as *mut GobVec;
        if !src.is_empty() && !(*gv).data.is_null() {
            ptr::copy_nonoverlapping(src.as_ptr(), (*gv).data, src.len());
            (*gv).len = src.len() as i64;
        }
        gob_rc_dec(s, 3);
        v
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_raw_data(s: *const u8, out_len: *mut usize) -> *const u8 {
    let slice = unsafe { str_slice(s) };
    unsafe {
        if !out_len.is_null() {
            *out_len = slice.len();
        }
    }
    slice.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_len(s: *const u8) -> i64 {
    if s.is_null() {
        0
    } else {
        unsafe { *(s.add(8) as *const i64) }
    }
}

#[repr(C)]
struct StaticEmptyStr {
    rc: i64,
    len: i64,
    cap: i64,
    data: usize,
}

static STATIC_EMPTY_STR: StaticEmptyStr = StaticEmptyStr {
    rc: -1,
    len: 0,
    cap: 0,
    data: 0,
};

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_with_cap(cap: i64) -> *mut u8 {
    if cap <= 0 {
        return (&STATIC_EMPTY_STR as *const StaticEmptyStr) as *mut u8;
    }
    let c = (cap.max(16)) as usize;
    let hdr = gob_alloc(std::mem::size_of::<GobString>()) as *mut GobString;
    let data = gob_alloc(c);
    unsafe {
        (*hdr).rc = 1;
        (*hdr).len = 0;
        (*hdr).cap = c as i64;
        (*hdr).data = data;
    }
    hdr as *mut u8
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_eq(a: *const u8, b: *const u8) -> i32 {
    let sa = unsafe { str_slice(a) };
    let sb = unsafe { str_slice(b) };
    i32::from(sa == sb)
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_cmp(a: *const u8, b: *const u8) -> i64 {
    let sa = unsafe { str_slice(a) };
    let sb = unsafe { str_slice(b) };
    match sa.cmp(sb) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_concat(a: *const u8, b: *const u8) -> *mut u8 {
    let sa = unsafe { str_slice(a) };
    let sb = unsafe { str_slice(b) };
    let mut buf = Vec::with_capacity(sa.len() + sb.len());
    buf.extend_from_slice(sa);
    buf.extend_from_slice(sb);
    alloc_string_from_bytes(&buf)
}

/// FBIP in-place string append: mutates `base` in-place when `rc == 1`, CoW when `rc > 1` or static.
#[unsafe(no_mangle)]
pub extern "C" fn gob_str_append(base: *mut u8, suffix: *const u8) -> *mut u8 {
    let suf = unsafe { str_slice(suffix) };
    if base.is_null() {
        return alloc_string_from_bytes(suf);
    }
    unsafe {
        let rc = *(base as *const i64);
        if rc == 1 {
            let gs = base as *mut GobString;
            let cur_len = (*gs).len as usize;
            let new_len = cur_len + suf.len();
            if new_len > (*gs).cap as usize {
                let mut new_cap = ((*gs).cap as usize).max(16);
                while new_cap < new_len {
                    new_cap *= 2;
                }
                (*gs).data = gob_realloc_raw((*gs).data, new_cap);
                (*gs).cap = new_cap as i64;
            }
            if !suf.is_empty() {
                ptr::copy_nonoverlapping(suf.as_ptr(), (*gs).data.add(cur_len), suf.len());
            }
            (*gs).len = new_len as i64;
            return base;
        }
        let bs = str_slice(base);
        let mut out = Vec::with_capacity(bs.len() + suf.len());
        out.extend_from_slice(bs);
        out.extend_from_slice(suf);
        if rc > 1 {
            gob_rc_dec(base, 3);
        }
        alloc_string_from_bytes(&out)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_push_char(base: *mut u8, ch: i32) -> *mut u8 {
    let c = char::from_u32(ch as u32).unwrap_or('\u{FFFD}');
    let mut tmp = [0u8; 4];
    let encoded = c.encode_utf8(&mut tmp);
    let suf = alloc_string_from_bytes(encoded.as_bytes());
    let res = gob_str_append(base, suf);
    gob_rc_dec(suf, 3);
    res
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_join(vec_ptr: *const u8, sep: *const u8) -> *mut u8 {
    let sep_bytes = unsafe { str_slice(sep) };
    let len = gob_vec_len(vec_ptr) as usize;
    let mut out = Vec::new();
    for i in 0..len {
        if i > 0 {
            out.extend_from_slice(sep_bytes);
        }
        let elem = gob_vec_get_raw(vec_ptr, i as i64) as *const u8;
        out.extend_from_slice(unsafe { str_slice(elem) });
    }
    alloc_string_from_bytes(&out)
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_lines(s: *const u8) -> *mut u8 {
    let bytes = unsafe { str_slice(s) };
    let text = String::from_utf8_lossy(bytes);
    let mut v = gob_vec_new(8 | ((3i64 + 1) << 32), 4);
    for line in text.lines() {
        let line_ptr = alloc_string_from_bytes(line.as_bytes());
        v = gob_vec_push64(v, line_ptr as usize as i64);
    }
    v
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_byte_at(s: *const u8, index: i64) -> u8 {
    let bytes = unsafe { str_slice(s) };
    let i = index as usize;
    if i < bytes.len() { bytes[i] } else { 0 }
}

/// Validates strict Gobln float syntax (no whitespace, optional `+`/`-`, `inf`/`infinity`/`nan`
/// case-insensitive, or decimal significand with optional `.` and `(e|E)[+|-]digits`).
/// Returns `Ok(is_explicit_special)` or `Err(ParseError tag: 0=Empty, 1=InvalidDigit)`.
fn validate_float_syntax(bytes: &[u8]) -> Result<bool, i32> {
    if bytes.is_empty() {
        return Err(0);
    }
    let mut i = 0usize;
    if bytes[i] == b'+' || bytes[i] == b'-' {
        i += 1;
        if i == bytes.len() {
            return Err(1);
        }
    }
    let rest = &bytes[i..];
    if rest.eq_ignore_ascii_case(b"inf")
        || rest.eq_ignore_ascii_case(b"infinity")
        || rest.eq_ignore_ascii_case(b"nan")
    {
        return Ok(true);
    }
    let mut has_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
    }
    if !has_digit {
        return Err(1);
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let mut exp_digits = false;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            exp_digits = true;
            i += 1;
        }
        if !exp_digits {
            return Err(1);
        }
    }
    if i != bytes.len() {
        return Err(1);
    }
    Ok(false)
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_parse_f64(s: *const u8, out_val: *mut f64) -> i32 {
    let bytes = unsafe { str_slice(s) };
    let is_special = match validate_float_syntax(bytes) {
        Ok(sp) => sp,
        Err(code) => return code,
    };
    let Ok(txt) = std::str::from_utf8(bytes) else {
        return 1;
    };
    let Ok(val) = txt.parse::<f64>() else {
        return 1;
    };
    if !is_special && val.is_infinite() {
        return 2;
    }
    unsafe {
        *out_val = val;
    }
    -1
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_parse_f32(s: *const u8, out_val: *mut f32) -> i32 {
    let bytes = unsafe { str_slice(s) };
    let is_special = match validate_float_syntax(bytes) {
        Ok(sp) => sp,
        Err(code) => return code,
    };
    let Ok(txt) = std::str::from_utf8(bytes) else {
        return 1;
    };
    let Ok(val) = txt.parse::<f32>() else {
        return 1;
    };
    if !is_special && val.is_infinite() {
        return 2;
    }
    unsafe {
        *out_val = val;
    }
    -1
}

/// Decodes one UTF-8 scalar value at byte offset `pos`.
/// Returns packed `i64`: `(byte_len << 32) | (unicode_scalar_u32 as i64)`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_str_decode_char(s: *const u8, pos: i64) -> i64 {
    let bytes = unsafe { str_slice(s) };
    let i = pos as usize;
    if i >= bytes.len() {
        return (1i64 << 32) | 0xFFFD;
    }
    let b0 = bytes[i] as u32;
    let (cp, step): (u32, i64) = if b0 < 0x80 {
        (b0, 1)
    } else if (b0 & 0xE0) == 0xC0 && i + 1 < bytes.len() {
        let b1 = bytes[i + 1] as u32;
        (((b0 & 0x1F) << 6) | (b1 & 0x3F), 2)
    } else if (b0 & 0xF0) == 0xE0 && i + 2 < bytes.len() {
        let b1 = bytes[i + 1] as u32;
        let b2 = bytes[i + 2] as u32;
        (((b0 & 0x0F) << 12) | ((b1 & 0x3F) << 6) | (b2 & 0x3F), 3)
    } else if (b0 & 0xF8) == 0xF0 && i + 3 < bytes.len() {
        let b1 = bytes[i + 1] as u32;
        let b2 = bytes[i + 2] as u32;
        let b3 = bytes[i + 3] as u32;
        (
            ((b0 & 0x07) << 18) | ((b1 & 0x3F) << 12) | ((b2 & 0x3F) << 6) | (b3 & 0x3F),
            4,
        )
    } else {
        (0xFFFD, 1)
    };
    (step << 32) | (cp as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_from_i64(val: i64, is_unsigned: i32) -> *mut u8 {
    let s = if is_unsigned != 0 {
        (val as u64).to_string()
    } else {
        val.to_string()
    };
    alloc_string_from_bytes(s.as_bytes())
}

fn write_u64_decimal(mut v: u64, out: &mut [u8], mut pos: usize) -> usize {
    let mut tmp = [0u8; 20];
    let mut tlen = 0usize;
    if v == 0 {
        out[pos] = b'0';
        return pos + 1;
    }
    while v > 0 {
        tmp[tlen] = b'0' + (v % 10) as u8;
        v /= 10;
        tlen += 1;
    }
    for i in (0..tlen).rev() {
        out[pos] = tmp[i];
        pos += 1;
    }
    pos
}

/// Formats exact integer `m << e` (`e >= 0`, `f64` finite range) in base 10^9 into `out[int_end..]`.
fn write_exact_int_base1e9(m: u64, e: i32, out: &mut [u8], mut int_end: usize) -> usize {
    const BASE: u64 = 1_000_000_000;
    let mut limbs = [0u32; 35];
    limbs[0] = (m % BASE) as u32;
    let hi = m / BASE;
    let mut n_limbs = 1usize;
    if hi != 0 {
        limbs[1] = hi as u32;
        n_limbs = 2;
    }
    let mut rem_e = e;
    while rem_e > 0 {
        let s = rem_e.min(29);
        let mut carry = 0u64;
        for limb in &mut limbs[..n_limbs] {
            let total = ((*limb as u64) << s) + carry;
            *limb = (total % BASE) as u32;
            carry = total / BASE;
        }
        while carry > 0 {
            limbs[n_limbs] = (carry % BASE) as u32;
            carry /= BASE;
            n_limbs += 1;
        }
        rem_e -= s;
    }
    int_end = write_u64_decimal(limbs[n_limbs - 1] as u64, out, int_end);
    for li in (0..n_limbs - 1).rev() {
        let mut lv = limbs[li];
        for j in (0..9).rev() {
            out[int_end + j] = b'0' + (lv % 10) as u8;
            lv /= 10;
        }
        int_end += 9;
    }
    int_end
}

fn cmp_words_le(a: &[u32], b: &[u32]) -> std::cmp::Ordering {
    for i in (0..a.len()).rev() {
        match a[i].cmp(&b[i]) {
            std::cmp::Ordering::Equal => continue,
            ord => return ord,
        }
    }
    std::cmp::Ordering::Equal
}

/// Pure-Rust, table-free Dragon4 shortest round-trip decimal formatter for `f64`.
///
/// Matches Core Wasm `RT_STR_FROM_F64` (`math_rt.rs`), IEEE 754 default rounding,
/// `float::format_fixed`, and Python `dtoa`: breaks exact midpoint ties (`2 * r == s`)
/// via **round-half-to-even** (`digit += digit & 1`).
fn format_f64_shortest_into<'a>(val: f64, out: &'a mut [u8; 2 + 315 + 1 + 400]) -> &'a [u8] {
    let bits = val.to_bits();
    let sign = (bits >> 63) != 0;
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac_bits = bits & 0x000f_ffff_ffff_ffff;

    if exp_bits == 0x7ff {
        return if frac_bits != 0 {
            b"NaN"
        } else if sign {
            b"-inf"
        } else {
            b"inf"
        };
    }
    if exp_bits == 0 && frac_bits == 0 {
        return if sign { b"-0.0" } else { b"0.0" };
    }

    let (m, e, unequal): (u64, i32, bool) = if exp_bits == 0 {
        (frac_bits, -1074, false)
    } else {
        (
            (1u64 << 52) | frac_bits,
            exp_bits - 1075,
            exp_bits > 1 && frac_bits == 0,
        )
    };

    if e >= 0 {
        let int_end = write_exact_int_base1e9(m, e, out, 2);
        out[int_end] = b'.';
        out[int_end + 1] = b'0';
        let start = if sign {
            out[1] = b'-';
            1
        } else {
            2
        };
        return &out[start..int_end + 2];
    }

    let k = (-e) as u32; // 1..=1074
    let int_part = if k >= 53 { 0u64 } else { m >> k };
    let frac_m = if k >= 53 { m } else { m & ((1u64 << k) - 1) };
    let int_end = write_u64_decimal(int_part, out, 2);
    out[int_end] = b'.';
    let frac_start = int_end + 1;

    if frac_m == 0 {
        out[frac_start] = b'0';
        let start = if sign {
            out[1] = b'-';
            1
        } else {
            2
        };
        return &out[start..frac_start + 1];
    }

    let shift = if unequal { k + 2 } else { k + 1 }; // 2..=1075
    let r_init = if unequal { frac_m << 2 } else { frac_m << 1 };
    let mp_init: u32 = if unequal { 2 } else { 1 };
    let mm_init: u32 = 1;
    let even = (m & 1) == 0;

    let word_count = ((shift + 31) / 32) as usize; // 1..=34
    let last = word_count - 1;
    let top_bits = shift - 32 * (last as u32); // 1..=32
    let mask_top = if top_bits == 32 {
        u32::MAX
    } else {
        (1u32 << top_bits) - 1
    };

    let mut r = [0u32; 34];
    let mut m_plus = [0u32; 34];
    let mut m_minus = [0u32; 34];
    r[0] = r_init as u32;
    if word_count > 1 {
        r[1] = (r_init >> 32) as u32;
    }
    m_plus[0] = mp_init;
    m_minus[0] = mm_init;

    let mut mp_ge_s = false;
    let mut mm_ge_s = false;
    let mut frac_len = 0usize;
    let mut start = 2usize;

    loop {
        // 1. r *= 10, extracting digit above `top_bits`.
        let mut carry = 0u64;
        for w in &mut r[..last] {
            let prod = (*w as u64) * 10 + carry;
            *w = prod as u32;
            carry = prod >> 32;
        }
        let prod = (r[last] as u64) * 10 + carry;
        let mut digit = if top_bits == 32 {
            r[last] = prod as u32;
            (prod >> 32) as u32
        } else {
            r[last] = (prod as u32) & mask_top;
            (prod >> top_bits) as u32
        };

        // 2. m_plus *= 10 (saturated flag if >= 2^shift).
        if !mp_ge_s {
            let mut carry = 0u64;
            for w in &mut m_plus[..last] {
                let prod = (*w as u64) * 10 + carry;
                *w = prod as u32;
                carry = prod >> 32;
            }
            let prod = (m_plus[last] as u64) * 10 + carry;
            let overflow = if top_bits == 32 {
                m_plus[last] = prod as u32;
                prod >> 32
            } else {
                m_plus[last] = (prod as u32) & mask_top;
                prod >> top_bits
            };
            if overflow != 0 {
                mp_ge_s = true;
            }
        }

        // 3. m_minus *= 10 (saturated flag if >= 2^shift).
        if !mm_ge_s {
            let mut carry = 0u64;
            for w in &mut m_minus[..last] {
                let prod = (*w as u64) * 10 + carry;
                *w = prod as u32;
                carry = prod >> 32;
            }
            let prod = (m_minus[last] as u64) * 10 + carry;
            let overflow = if top_bits == 32 {
                m_minus[last] = prod as u32;
                prod >> 32
            } else {
                m_minus[last] = (prod as u32) & mask_top;
                prod >> top_bits
            };
            if overflow != 0 {
                mm_ge_s = true;
            }
        }

        // 4. low = (r < m_minus) || (even && r == m_minus)
        let low = if mm_ge_s {
            true
        } else {
            let c = cmp_words_le(&r[..word_count], &m_minus[..word_count]);
            c == std::cmp::Ordering::Less || (even && c == std::cmp::Ordering::Equal)
        };

        // 5. high = (r + m_plus > s) || (even && r + m_plus == s)
        let high = if mp_ge_s {
            true
        } else {
            let mut carry = 0u64;
            let mut low_nz = false;
            for j in 0..last {
                let s = (r[j] as u64) + (m_plus[j] as u64) + carry;
                if (s as u32) != 0 {
                    low_nz = true;
                }
                carry = s >> 32;
            }
            let top_sum = (r[last] as u64) + (m_plus[last] as u64) + carry;
            let (ov, rem_nz) = if top_bits == 32 {
                (top_sum >> 32, low_nz || ((top_sum as u32) != 0))
            } else {
                (
                    top_sum >> top_bits,
                    low_nz || (((top_sum as u32) & mask_top) != 0),
                )
            };
            ov > 1 || (ov == 1 && (rem_nz || even))
        };

        if !low && !high {
            out[frac_start + frac_len] = b'0' + (digit as u8);
            frac_len += 1;
            continue;
        }

        if low && high {
            let mut carry = 0u64;
            let mut low_nz = false;
            for j in 0..last {
                let s = ((r[j] as u64) << 1) + carry;
                if (s as u32) != 0 {
                    low_nz = true;
                }
                carry = s >> 32;
            }
            let top_2r = ((r[last] as u64) << 1) + carry;
            let (ov, rem_nz) = if top_bits == 32 {
                (top_2r >> 32, low_nz || ((top_2r as u32) != 0))
            } else {
                (
                    top_2r >> top_bits,
                    low_nz || (((top_2r as u32) & mask_top) != 0),
                )
            };
            if ov > 1 || (ov == 1 && rem_nz) {
                digit += 1;
            } else if ov == 1 {
                // Exact midpoint tie (2 * r == s): round-half-to-even.
                digit += digit & 1;
            }
        } else if high {
            digit += 1;
        }

        if digit == 10 {
            out[frac_start + frac_len] = b'0';
            let mut carry = true;
            let mut i = frac_len;
            while carry && i > 0 {
                i -= 1;
                if out[frac_start + i] < b'9' {
                    out[frac_start + i] += 1;
                    carry = false;
                } else {
                    out[frac_start + i] = b'0';
                }
            }
            let mut j = int_end;
            while carry && j > 2 {
                j -= 1;
                if out[j] < b'9' {
                    out[j] += 1;
                    carry = false;
                } else {
                    out[j] = b'0';
                }
            }
            if carry {
                out[1] = b'1';
                start = 1;
            }
        } else {
            out[frac_start + frac_len] = b'0' + (digit as u8);
        }
        frac_len += 1;
        break;
    }

    while frac_len > 1 && out[frac_start + frac_len - 1] == b'0' {
        frac_len -= 1;
    }
    if sign {
        start -= 1;
        out[start] = b'-';
    }
    &out[start..frac_start + frac_len]
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_from_f64(val: f64) -> *mut u8 {
    let mut out = [0u8; 2 + 315 + 1 + 400];
    let bytes = format_f64_shortest_into(val, &mut out);
    alloc_string_from_bytes(bytes)
}

const MAX_FIXED_DIGITS: usize = 1024;

/// Formats `val` in exact fixed-point decimal with `digits` fractional places (round-half-to-even).
///
/// Traps when `(digits as u64) > MAX_FIXED_DIGITS` (unsigned comparison).
/// Uses a division-free shift-and-multiply binary-to-decimal algorithm shared with Core Wasm's `math_rt.rs`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_str_format_fixed_f64(val: f64, digits: i64) -> *mut u8 {
    if (digits as u64) > (MAX_FIXED_DIGITS as u64) {
        let msg = b"float::format_fixed: digits exceeds maximum of 1024\n";
        gob_contract_trap(msg.as_ptr(), msg.len() as i64);
    }
    let p = digits as usize;
    let bits = val.to_bits();
    let sign = (bits >> 63) != 0;
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac_bits = bits & 0x000f_ffff_ffff_ffff;

    if exp_bits == 0x7ff {
        let s: &[u8] = if frac_bits != 0 {
            b"NaN"
        } else if sign {
            b"-inf"
        } else {
            b"inf"
        };
        return alloc_string_from_bytes(s);
    }

    // Output buffer: [0]='-' slot, [1]=carry '1' slot, [2..int_end]=int digits, [int_end]='.', [int_end+1..]=frac digits.
    let mut out = [0u8; 2 + 315 + 1 + MAX_FIXED_DIGITS];

    if exp_bits == 0 && frac_bits == 0 {
        let mut n = 0usize;
        if sign {
            out[n] = b'-';
            n += 1;
        }
        out[n] = b'0';
        n += 1;
        if p > 0 {
            out[n] = b'.';
            n += 1;
            out[n..n + p].fill(b'0');
            n += p;
        }
        return alloc_string_from_bytes(&out[..n]);
    }

    let (m, e): (u64, i32) = if exp_bits == 0 {
        (frac_bits, -1074)
    } else {
        ((1u64 << 52) | frac_bits, exp_bits - 1075)
    };

    let mut int_end = 2usize;
    let mut int_part_u64 = 0u64;

    if e >= 0 {
        int_end = write_exact_int_base1e9(m, e, &mut out, int_end);
        // Exact integer: fractional digits are all zero, no rounding needed.
        if p > 0 {
            out[int_end] = b'.';
            out[int_end + 1..int_end + 1 + p].fill(b'0');
        }
    } else {
        let k = (-e) as u32; // 1..=1074
        int_part_u64 = if k >= 53 { 0 } else { m >> k };
        int_end = write_u64_decimal(int_part_u64, &mut out, int_end);

        let frac_start = int_end + 1;
        if p > 0 {
            out[int_end] = b'.';
        }

        let word_count = ((k + 31) / 32) as usize; // 1..=34
        let last = word_count - 1;
        let top_bits = k - 32 * (last as u32); // 1..=32
        let mut rem = [0u32; 34];
        let init = if k >= 53 { m } else { m & ((1u64 << k) - 1) };
        rem[0] = init as u32;
        if word_count > 1 {
            rem[1] = (init >> 32) as u32;
        }

        for i in 0..p {
            let mut carry = 0u64;
            for word in &mut rem[..last] {
                let prod = (*word as u64) * 10 + carry;
                *word = prod as u32;
                carry = prod >> 32;
            }
            let prod = (rem[last] as u64) * 10 + carry;
            let digit = if top_bits == 32 {
                rem[last] = prod as u32;
                (prod >> 32) as u32
            } else {
                let mask = (1u32 << top_bits) - 1;
                rem[last] = (prod as u32) & mask;
                (prod >> top_bits) as u32
            };
            out[frac_start + i] = b'0' + (digit as u8);
        }

        // Round-half-to-even against 2^(k - 1).
        let half_bit = (k - 1) % 32;
        let half_mask = 1u32 << half_bit;
        let round_up = if (rem[last] & half_mask) != 0 {
            let mut greater = (rem[last] & (half_mask - 1)) != 0;
            if !greater {
                for &word in &rem[..last] {
                    if word != 0 {
                        greater = true;
                        break;
                    }
                }
            }
            let last_digit_odd = if p > 0 {
                ((out[frac_start + p - 1] - b'0') & 1) == 1
            } else {
                (int_part_u64 & 1) == 1
            };
            greater || last_digit_odd
        } else {
            false
        };

        if round_up {
            let mut carry = true;
            for i in (0..p).rev() {
                let idx = frac_start + i;
                if out[idx] < b'9' {
                    out[idx] += 1;
                    carry = false;
                    break;
                }
                out[idx] = b'0';
            }
            if carry {
                for idx in (2..int_end).rev() {
                    if out[idx] < b'9' {
                        out[idx] += 1;
                        carry = false;
                        break;
                    }
                    out[idx] = b'0';
                }
            }
            if carry {
                out[1] = b'1';
                let mut start = 1usize;
                if sign {
                    out[0] = b'-';
                    start = 0;
                }
                let end = if p > 0 { int_end + 1 + p } else { int_end };
                return alloc_string_from_bytes(&out[start..end]);
            }
        }
    }

    let _ = int_part_u64;
    let mut start = 2usize;
    if sign {
        out[1] = b'-';
        start = 1;
    }
    let end = if p > 0 { int_end + 1 + p } else { int_end };
    alloc_string_from_bytes(&out[start..end])
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_from_char(ch: i32) -> *mut u8 {
    let c = char::from_u32(ch as u32).unwrap_or('\u{FFFD}');
    let mut buf = [0u8; 4];
    alloc_string_from_bytes(c.encode_utf8(&mut buf).as_bytes())
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_str_try_parse_i64(s: *const u8, is_unsigned: i32, out_val: *mut i64) -> i32 {
    let bytes = unsafe { str_slice(s) };
    let Ok(txt) = std::str::from_utf8(bytes) else {
        return 0;
    };
    let trimmed = txt.trim();
    if is_unsigned != 0 {
        match trimmed.parse::<u64>() {
            Ok(v) => {
                unsafe { *out_val = v as i64 };
                1
            }
            Err(_) => 0,
        }
    } else {
        match trimmed.parse::<i64>() {
            Ok(v) => {
                unsafe { *out_val = v };
                1
            }
            Err(_) => 0,
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_hash_bytes(s: *const u8) -> u64 {
    let bytes = unsafe { str_slice(s) };
    let mut h = FNV_OFFSET;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_hash_i64(v: i64) -> u64 {
    let mut h = FNV_OFFSET;
    for b in v.to_le_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_hash_combine(h1: u64, h2: u64) -> u64 {
    h1.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ h2.wrapping_add(0x517c_c1b7_2722_0a95)
}

// ============================================================================
// FBIP Vec[T] (`[rc(+0), len(+8), cap(+16), elem_size(+24), data(+32)]`)
// ============================================================================

#[repr(C)]
struct GobVec {
    rc: i64,
    len: i64,
    cap: i64,
    elem_size: i64,
    data: *mut u8,
    drop_fn: usize,
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_set_drop_fn(v: *mut u8, drop_fn: usize) {
    if v.is_null() {
        return;
    }
    unsafe {
        (*(v as *mut GobVec)).drop_fn = drop_fn;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_new(elem_size: i64, cap: i64) -> *mut u8 {
    let raw_es = vec_elem_size(elem_size);
    let es = if raw_es == 1 { 1 } else { raw_es.max(4) };
    let c = cap.max(0) as usize;
    let v = gob_alloc(std::mem::size_of::<GobVec>()) as *mut GobVec;
    let data = if c > 0 {
        let bytes = c.checked_mul(es).unwrap_or_else(|| {
            let msg = "out of memory / capacity overflow";
            gob_contract_trap(msg.as_ptr(), msg.len() as i64);
        });
        gob_alloc(bytes)
    } else {
        ptr::null_mut()
    };
    unsafe {
        (*v).rc = 1;
        (*v).len = 0;
        (*v).cap = c as i64;
        (*v).elem_size = (es as i64) | (elem_size & !0xFFFF);
        (*v).data = data;
        (*v).drop_fn = 0;
    }
    v as *mut u8
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_len(v: *const u8) -> i64 {
    if v.is_null() {
        0
    } else {
        unsafe { (*(v as *const GobVec)).len }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_data_ptr(v: *const u8) -> *mut u8 {
    if v.is_null() {
        ptr::null_mut()
    } else {
        unsafe { (*(v as *const GobVec)).data }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_get_raw(v: *const u8, idx: i64) -> i64 {
    unsafe {
        let gv = v as *const GobVec;
        if idx < 0 || idx >= (*gv).len {
            let msg = "index out of bounds";
            gob_contract_trap(msg.as_ptr(), msg.len() as i64);
        }
        let es = vec_elem_size((*gv).elem_size);
        let p = (*gv).data.add((idx as usize) * es);
        if es == 8 {
            *(p as *const i64)
        } else if es == 1 {
            (*p) as i64
        } else {
            (*(p as *const u32)) as i64
        }
    }
}

// ============================================================================
// FBIP Slice[T] (`[rc(+0), backing_vec(+8), data_ptr(+16), len(+24)]`)
// ============================================================================

#[repr(C)]
struct GobSlice {
    rc: i64,
    backing_vec: *mut u8,
    data_ptr: *mut u8,
    len: i64,
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_slice_from_vec(vec: *mut u8, start: i64, end: i64) -> *mut u8 {
    if vec.is_null() {
        std::process::abort();
    }
    unsafe {
        let gv = vec as *const GobVec;
        let vlen = (*gv).len;
        if start < 0 || end < start || end > vlen {
            std::process::abort();
        }
        let es = vec_elem_size((*gv).elem_size);
        let s = gob_alloc(std::mem::size_of::<GobSlice>()) as *mut GobSlice;
        gob_rc_inc(vec);
        (*s).rc = 1;
        (*s).backing_vec = vec;
        (*s).data_ptr = (*gv).data.add((start as usize) * es);
        (*s).len = end - start;
        s as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_slice_from_slice(slice: *const u8, start: i64, end: i64) -> *mut u8 {
    if slice.is_null() {
        std::process::abort();
    }
    unsafe {
        let gs = slice as *const GobSlice;
        let slen = (*gs).len;
        if start < 0 || end < start || end > slen {
            std::process::abort();
        }
        let backing = (*gs).backing_vec;
        let es = vec_elem_size((*(backing as *const GobVec)).elem_size);
        let s = gob_alloc(std::mem::size_of::<GobSlice>()) as *mut GobSlice;
        gob_rc_inc(backing);
        (*s).rc = 1;
        (*s).backing_vec = backing;
        (*s).data_ptr = (*gs).data_ptr.add((start as usize) * es);
        (*s).len = end - start;
        s as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_slice_len(slice: *const u8) -> i64 {
    if slice.is_null() {
        0
    } else {
        unsafe { (*(slice as *const GobSlice)).len }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_slice_get_raw(slice: *const u8, idx: i64) -> i64 {
    if slice.is_null() {
        std::process::abort();
    }
    unsafe {
        let gs = slice as *const GobSlice;
        if idx < 0 || idx >= (*gs).len {
            std::process::abort();
        }
        let es = vec_elem_size((*((*gs).backing_vec as *const GobVec)).elem_size);
        let p = (*gs).data_ptr.add((idx as usize) * es);
        if es == 8 {
            *(p as *const i64)
        } else if es == 1 {
            (*p) as i64
        } else {
            (*(p as *const u32)) as i64
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_slice_to_vec(slice: *const u8, is_rc: i32) -> *mut u8 {
    if slice.is_null() {
        return gob_vec_new(8, 4);
    }
    unsafe {
        let gs = slice as *const GobSlice;
        let backing = (*gs).backing_vec as *const GobVec;
        let es = vec_elem_size((*backing).elem_size);
        let len = (*gs).len as usize;
        let out = gob_vec_new((*backing).elem_size, len.max(4) as i64) as *mut GobVec;
        (*out).drop_fn = (*backing).drop_fn;
        if len > 0 {
            ptr::copy_nonoverlapping((*gs).data_ptr, (*out).data, len * es);
            (*out).len = len as i64;
            if is_rc != 0 || vec_elem_has_rc((*backing).elem_size) {
                let is_fn_ptr = es == 16 && vec_elem_rc_kind((*backing).elem_size) == Some(9);
                for i in 0..len {
                    let elem = if is_fn_ptr {
                        *((*out).data.add(i * 16 + 8) as *const *mut u8)
                    } else if es == 8 {
                        *((*out).data.add(i * 8) as *const *mut u8)
                    } else {
                        *((*out).data.add(i * es) as *const usize) as *mut u8
                    };
                    gob_rc_inc(elem);
                }
            }
        }
        out as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_slice_view_set(
    view: *mut u8,
    src: *const u8,
    start: i64,
    len: i64,
    from_slice: i32,
) {
    unsafe {
        let dst = view as *mut GobSlice;
        if from_slice != 0 {
            let gs = src as *const GobSlice;
            let backing = (*gs).backing_vec;
            let es = vec_elem_size((*(backing as *const GobVec)).elem_size);
            (*dst).backing_vec = backing;
            (*dst).data_ptr = (*gs).data_ptr.add((start as usize) * es);
            (*dst).len = len;
        } else {
            let gv = src as *const GobVec;
            let es = vec_elem_size((*gv).elem_size);
            (*dst).backing_vec = src as *mut u8;
            (*dst).data_ptr = (*gv).data.add((start as usize) * es);
            (*dst).len = len;
        }
    }
}

unsafe fn vec_ensure_unique(v: *mut u8, needed_cap: usize) -> *mut GobVec {
    unsafe {
        let gv = v as *mut GobVec;
        let raw_es = (*gv).elem_size;
        let es = vec_elem_size(raw_es);
        if (*gv).rc == 1 {
            if needed_cap > (*gv).cap as usize {
                let mut new_cap = ((*gv).cap as usize).max(4);
                while new_cap < needed_cap {
                    new_cap *= 2;
                }
                (*gv).data = gob_realloc_raw((*gv).data, new_cap * es);
                (*gv).cap = new_cap as i64;
            }
            return gv;
        }
        let new_cap = ((*gv).cap as usize).max(needed_cap);
        let nv = gob_vec_new(es as i64, new_cap as i64) as *mut GobVec;
        (*nv).elem_size = raw_es;
        (*nv).drop_fn = (*gv).drop_fn;
        let len = (*gv).len as usize;
        if len > 0 {
            ptr::copy_nonoverlapping((*gv).data, (*nv).data, len * es);
            if vec_elem_has_rc(raw_es) {
                let is_fn_ptr = es == 16 && vec_elem_rc_kind(raw_es) == Some(9);
                for i in 0..len {
                    let elem_ptr = if is_fn_ptr {
                        *((*nv).data.add(i * 16 + 8) as *const *mut u8)
                    } else if es == 8 {
                        *((*nv).data.add(i * 8) as *const *mut u8)
                    } else {
                        *((*nv).data.add(i * es) as *const usize) as *mut u8
                    };
                    gob_rc_inc(elem_ptr);
                }
            }
        }
        (*nv).len = (*gv).len;
        gob_rc_dec(v, 1);
        nv
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_push64(v: *mut u8, val: i64) -> *mut u8 {
    unsafe {
        let len = (*(v as *const GobVec)).len as usize;
        let gv = vec_ensure_unique(v, len + 1);
        let es = vec_elem_size((*gv).elem_size);
        let p = (*gv).data.add(len * es);
        if es == 8 {
            *(p as *mut i64) = val;
        } else if es == 1 {
            *p = val as u8;
        } else {
            *(p as *mut u32) = val as u32;
        }
        (*gv).len = (len + 1) as i64;
        gv as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_set64(v: *mut u8, idx: i64, val: i64) -> *mut u8 {
    unsafe {
        let len_i64 = (*(v as *const GobVec)).len;
        if idx < 0 || idx >= len_i64 {
            let msg = "index out of bounds";
            gob_contract_trap(msg.as_ptr(), msg.len() as i64);
        }
        let len = len_i64 as usize;
        let gv = vec_ensure_unique(v, len);
        let i = idx as usize;
        drop_vec_elem_at(gv, i);
        let es = vec_elem_size((*gv).elem_size);
        let p = (*gv).data.add(i * es);
        if es == 8 {
            *(p as *mut i64) = val;
        } else if es == 1 {
            *p = val as u8;
        } else {
            *(p as *mut u32) = val as u32;
        }
        gv as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_push128(v: *mut u8, code: *mut u8, env: *mut u8) -> *mut u8 {
    unsafe {
        let len = (*(v as *const GobVec)).len as usize;
        let gv = vec_ensure_unique(v, len + 1);
        let p = (*gv).data.add(len * 16) as *mut *mut u8;
        *p = code;
        *p.add(1) = env;
        (*gv).len = (len + 1) as i64;
        gv as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_set128(v: *mut u8, idx: i64, code: *mut u8, env: *mut u8) -> *mut u8 {
    unsafe {
        let len_i64 = (*(v as *const GobVec)).len;
        if idx < 0 || idx >= len_i64 {
            let msg = "index out of bounds";
            gob_contract_trap(msg.as_ptr(), msg.len() as i64);
        }
        let len = len_i64 as usize;
        let gv = vec_ensure_unique(v, len);
        let i = idx as usize;
        drop_vec_elem_at(gv, i);
        let p = (*gv).data.add(i * 16) as *mut *mut u8;
        *p = code;
        *p.add(1) = env;
        gv as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_get128(
    v: *const u8,
    idx: i64,
    out_code: *mut *mut u8,
    out_env: *mut *mut u8,
) {
    unsafe {
        let gv = v as *const GobVec;
        let i = idx as usize;
        if i < (*gv).len as usize {
            let p = (*gv).data.add(i * 16) as *const *mut u8;
            *out_code = *p;
            *out_env = *p.add(1);
        } else {
            *out_code = ptr::null_mut();
            *out_env = ptr::null_mut();
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_pop64(v: *mut u8, out_val: *mut i64, out_has: *mut i32) -> *mut u8 {
    unsafe {
        let len = (*(v as *const GobVec)).len as usize;
        if len == 0 {
            *out_has = 0;
            *out_val = 0;
            return v;
        }
        let gv = vec_ensure_unique(v, len);
        let new_len = len - 1;
        let es = vec_elem_size((*gv).elem_size);
        let p = (*gv).data.add(new_len * es);
        *out_val = if es == 8 {
            *(p as *const i64)
        } else if es == 1 {
            (*p) as i64
        } else {
            (*(p as *const u32)) as i64
        };
        *out_has = 1;
        (*gv).len = new_len as i64;
        gv as *mut u8
    }
}

/// Swaps `es` bytes between `p_a` and `p_b` using fixed stack chunks (zero heap allocation).
#[inline]
unsafe fn swap_bytes_in_place(p_a: *mut u8, p_b: *mut u8, es: usize) {
    let mut buf = [0u8; 64];
    let mut off = 0usize;
    while off < es {
        let chunk = (es - off).min(buf.len());
        unsafe {
            ptr::copy_nonoverlapping(p_a.add(off), buf.as_mut_ptr(), chunk);
            ptr::copy_nonoverlapping(p_b.add(off), p_a.add(off), chunk);
            ptr::copy_nonoverlapping(buf.as_ptr(), p_b.add(off), chunk);
        }
        off += chunk;
    }
}

/// Appends one plain-bytes (`tag == 0`) element of stride `es` from `src` into `v`.
/// Safe even when `src` aliases inside `v.data` across grow or CoW reallocation.
#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_push_bytes(v: *mut u8, src: *const u8) -> *mut u8 {
    unsafe {
        let old_gv = v as *const GobVec;
        let raw_es = (*old_gv).elem_size;
        debug_assert!(
            !vec_elem_has_rc(raw_es),
            "gob_vec_push_bytes requires tag == 0"
        );
        let es = vec_elem_size(raw_es);
        let len = (*old_gv).len as usize;
        let old_data = (*old_gv).data;
        let src_addr = src as usize;
        let old_addr = old_data as usize;
        let src_in_old =
            !old_data.is_null() && src_addr >= old_addr && src_addr < old_addr + len * es;

        if src_in_old {
            let off = src_addr - old_addr;
            let gv = vec_ensure_unique(v, len + 1);
            // `vec_ensure_unique` preserves `0..len*es` in `(*gv).data`, so re-derive `src` after grow/CoW.
            let new_src = (*gv).data.add(off);
            ptr::copy(new_src, (*gv).data.add(len * es), es);
            (*gv).len = (len + 1) as i64;
            gv as *mut u8
        } else {
            let gv = vec_ensure_unique(v, len + 1);
            ptr::copy_nonoverlapping(src, (*gv).data.add(len * es), es);
            (*gv).len = (len + 1) as i64;
            gv as *mut u8
        }
    }
}

/// Overwrites element `idx` in a plain-bytes (`tag == 0`) vector with `es` bytes from `src`.
/// Overlap-safe when `src` points inside `v.data`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_set_bytes(v: *mut u8, idx: i64, src: *const u8) -> *mut u8 {
    unsafe {
        let old_gv = v as *const GobVec;
        let raw_es = (*old_gv).elem_size;
        debug_assert!(
            !vec_elem_has_rc(raw_es),
            "gob_vec_set_bytes requires tag == 0"
        );
        let len_i64 = (*old_gv).len;
        if idx < 0 || idx >= len_i64 {
            let msg = "index out of bounds";
            gob_contract_trap(msg.as_ptr(), msg.len() as i64);
        }
        let len = len_i64 as usize;
        let i = idx as usize;
        let es = vec_elem_size(raw_es);
        let old_data = (*old_gv).data;
        let src_addr = src as usize;
        let old_addr = old_data as usize;
        let src_in_old =
            !old_data.is_null() && src_addr >= old_addr && src_addr < old_addr + len * es;
        if src_in_old {
            let off = src_addr - old_addr;
            let gv = vec_ensure_unique(v, len);
            ptr::copy((*gv).data.add(off), (*gv).data.add(i * es), es);
            gv as *mut u8
        } else {
            let gv = vec_ensure_unique(v, len);
            ptr::copy_nonoverlapping(src, (*gv).data.add(i * es), es);
            gv as *mut u8
        }
    }
}

/// Pops one plain-bytes (`tag == 0`) element into `out`, matching `gob_vec_pop64` empty/CoW semantics.
#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_pop_bytes(v: *mut u8, out: *mut u8, out_has: *mut i32) -> *mut u8 {
    unsafe {
        let len = (*(v as *const GobVec)).len as usize;
        debug_assert!(
            !vec_elem_has_rc((*(v as *const GobVec)).elem_size),
            "gob_vec_pop_bytes requires tag == 0"
        );
        if len == 0 {
            *out_has = 0;
            return v;
        }
        let gv = vec_ensure_unique(v, len);
        let new_len = len - 1;
        let es = vec_elem_size((*gv).elem_size);
        ptr::copy_nonoverlapping((*gv).data.add(new_len * es), out, es);
        *out_has = 1;
        (*gv).len = new_len as i64;
        gv as *mut u8
    }
}

/// Reads element `idx` from a plain-bytes (`tag == 0`) vector into `out` (traps if OOB).
#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_get_bytes(v: *const u8, idx: i64, out: *mut u8) {
    unsafe {
        let gv = v as *const GobVec;
        let raw_es = (*gv).elem_size;
        debug_assert!(
            !vec_elem_has_rc(raw_es),
            "gob_vec_get_bytes requires tag == 0"
        );
        let len = (*gv).len;
        if idx < 0 || idx >= len {
            std::process::abort();
        }
        let es = vec_elem_size(raw_es);
        ptr::copy_nonoverlapping((*gv).data.add((idx as usize) * es), out, es);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_reverse(v: *mut u8) -> *mut u8 {
    unsafe {
        let len = (*(v as *const GobVec)).len as usize;
        if len <= 1 {
            return v;
        }
        let gv = vec_ensure_unique(v, len);
        let es = vec_elem_size((*gv).elem_size);
        let data = (*gv).data;
        let mut lo = 0usize;
        let mut hi = len - 1;
        while lo < hi {
            let p_lo = data.add(lo * es);
            let p_hi = data.add(hi * es);
            if es == 8 {
                let tmp = *(p_lo as *const i64);
                *(p_lo as *mut i64) = *(p_hi as *const i64);
                *(p_hi as *mut i64) = tmp;
            } else if es == 4 {
                let tmp = *(p_lo as *const u32);
                *(p_lo as *mut u32) = *(p_hi as *const u32);
                *(p_hi as *mut u32) = tmp;
            } else {
                swap_bytes_in_place(p_lo, p_hi, es);
            }
            lo += 1;
            hi -= 1;
        }
        gv as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_ensure_unique(v: *mut u8, extra_cap: i64) -> *mut u8 {
    unsafe {
        let len = (*(v as *const GobVec)).len as usize;
        let extra = extra_cap.max(0) as usize;
        vec_ensure_unique(v, len + extra) as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_swap(v: *mut u8, i: i64, j: i64) -> *mut u8 {
    unsafe {
        let len = (*(v as *const GobVec)).len;
        if i < 0 || i >= len || j < 0 || j >= len {
            std::process::abort();
        }
        if i == j {
            return v;
        }
        let gv = vec_ensure_unique(v, len as usize);
        let es = vec_elem_size((*gv).elem_size);
        let p_i = (*gv).data.add((i as usize) * es);
        let p_j = (*gv).data.add((j as usize) * es);
        if es == 8 {
            let tmp = *(p_i as *const i64);
            *(p_i as *mut i64) = *(p_j as *const i64);
            *(p_j as *mut i64) = tmp;
        } else if es == 4 {
            let tmp = *(p_i as *const u32);
            *(p_i as *mut u32) = *(p_j as *const u32);
            *(p_j as *mut u32) = tmp;
        } else {
            swap_bytes_in_place(p_i, p_j, es);
        }
        gv as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_append(xs: *mut u8, ys: *mut u8, is_rc: i32) -> *mut u8 {
    unsafe {
        let ys_gv = ys as *const GobVec;
        let ys_len = (*ys_gv).len as usize;
        if ys_len == 0 {
            gob_rc_dec(ys, 1);
            return xs;
        }
        let ys_shared = (*ys_gv).rc > 1;
        let xs_len = (*(xs as *const GobVec)).len as usize;
        let gv = vec_ensure_unique(xs, xs_len + ys_len);
        let es = vec_elem_size((*gv).elem_size);
        let ys_es = vec_elem_size((*ys_gv).elem_size);
        debug_assert_eq!(
            es, ys_es,
            "gob_vec_append elem_size mismatch: xs={es}, ys={ys_es}"
        );
        let ys_data = (*ys_gv).data;
        ptr::copy_nonoverlapping(ys_data, (*gv).data.add(xs_len * es), ys_len * es);
        if (is_rc != 0 || vec_elem_has_rc((*gv).elem_size)) && ys_shared {
            let is_fn_ptr = es == 16 && vec_elem_rc_kind((*gv).elem_size) == Some(9);
            for k in 0..ys_len {
                let elem = if is_fn_ptr {
                    *((*gv).data.add((xs_len + k) * 16 + 8) as *const *mut u8)
                } else if es == 8 {
                    *((*gv).data.add((xs_len + k) * 8) as *const *mut u8)
                } else {
                    *((*gv).data.add((xs_len + k) * es) as *const usize) as *mut u8
                };
                gob_rc_inc(elem);
            }
        }
        (*gv).len = (xs_len + ys_len) as i64;
        if !ys_shared {
            // Ownership of moved elements transferred into `gv`; clear `ys.len` so `gob_rc_dec(ys, 1)`
            // does not double-drop elements now owned by `gv`.
            (*(ys as *mut GobVec)).len = 0;
        }
        gob_rc_dec(ys, 1);
        gv as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_truncate(v: *mut u8, new_len: i64) -> *mut u8 {
    unsafe {
        let old_len = (*(v as *const GobVec)).len;
        let clamped = new_len.clamp(0, old_len);
        if clamped == old_len {
            return v;
        }
        let gv = vec_ensure_unique(v, clamped as usize);
        if vec_elem_has_rc((*gv).elem_size) {
            for i in (clamped as usize)..(old_len as usize) {
                drop_vec_elem_at(gv, i);
            }
        }
        (*gv).len = clamped;
        gv as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_vec_drop_elems(v: *mut u8, elem_kind: i32) {
    if v.is_null() {
        return;
    }
    unsafe {
        let gv = v as *mut GobVec;
        if (*gv).rc != 1 {
            return;
        }
        let len = (*gv).len.max(0) as usize;
        let es = vec_elem_size((*gv).elem_size);
        let data = (*gv).data;
        for i in 0..len {
            let elem_ptr = if es == 8 {
                *(data.add(i * 8) as *const *mut u8)
            } else {
                *(data.add(i * es) as *const usize) as *mut u8
            };
            gob_rc_dec(elem_ptr, elem_kind);
        }
        (*gv).len = 0;
    }
}

// ============================================================================
// FBIP Deque[T] (`[rc(+0), len(+8), cap(+16), head(+24), elem_size(+32), data(+40), drop_fn(+48)]`)
//   `elem_size` low 16 bits = byte size, high 32 bits = RC element tag (0=skip, 1..=12=rc_kind+1, 13=drop_fn)
// ============================================================================

#[repr(C)]
struct GobDeque {
    rc: i64,
    len: i64,
    cap: i64,
    head: i64,
    elem_size: i64,
    data: *mut u8,
    drop_fn: usize,
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_deque_set_drop_fn(d: *mut u8, drop_fn: usize) {
    if d.is_null() {
        return;
    }
    unsafe {
        (*(d as *mut GobDeque)).drop_fn = drop_fn;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_deque_new(elem_size: i64) -> *mut u8 {
    let raw_es = vec_elem_size(elem_size);
    let es = if raw_es == 1 { 1 } else { raw_es.max(4) };
    let cap = 8usize;
    let d = gob_alloc(std::mem::size_of::<GobDeque>()) as *mut GobDeque;
    let data = gob_alloc(cap * es);
    unsafe {
        (*d).rc = 1;
        (*d).len = 0;
        (*d).cap = cap as i64;
        (*d).head = 0;
        (*d).elem_size = (es as i64) | (elem_size & !0xFFFF);
        (*d).data = data;
        (*d).drop_fn = 0;
    }
    d as *mut u8
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_deque_len(d: *const u8) -> i64 {
    unsafe { (*(d as *const GobDeque)).len }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_deque_get_raw(d: *const u8, idx: i64) -> i64 {
    unsafe {
        let gd = d as *const GobDeque;
        if idx < 0 || idx >= (*gd).len {
            let msg = "index out of bounds";
            gob_contract_trap(msg.as_ptr(), msg.len() as i64);
        }
        let cap = (*gd).cap as usize;
        let pos = (((*gd).head as usize) + (idx as usize)) % cap;
        let es = vec_elem_size((*gd).elem_size);
        let p = (*gd).data.add(pos * es);
        if es == 8 {
            *(p as *const i64)
        } else if es == 1 {
            (*p) as i64
        } else {
            (*(p as *const u32)) as i64
        }
    }
}

unsafe fn deque_ensure_unique(d: *mut u8, needed_cap: usize) -> *mut GobDeque {
    unsafe {
        let gd = d as *mut GobDeque;
        let meta = (*gd).elem_size;
        let es = vec_elem_size(meta);
        let tag = meta >> 32;
        let len = (*gd).len as usize;
        let old_cap = (*gd).cap as usize;
        if (*gd).rc == 1 && needed_cap <= old_cap {
            return gd;
        }
        let mut new_cap = old_cap.max(8);
        while new_cap < needed_cap {
            new_cap *= 2;
        }
        let ndata = gob_alloc(new_cap * es);
        for i in 0..len {
            let src_pos = (((*gd).head as usize) + i) % old_cap;
            ptr::copy_nonoverlapping((*gd).data.add(src_pos * es), ndata.add(i * es), es);
        }
        if (*gd).rc == 1 {
            // Unique grow in-place: move element ownership into ndata without dropping moved slots.
            gob_free((*gd).data);
            (*gd).data = ndata;
            (*gd).cap = new_cap as i64;
            (*gd).head = 0;
            return gd;
        }
        // Shared CoW clone (rc > 1): retain live elements before decrementing old deque's rc.
        if tag > 0 {
            for i in 0..len {
                let p = ndata.add(i * es);
                let val = if es == 8 {
                    *(p as *const i64)
                } else {
                    (*(p as *const u32)) as i64
                };
                inc_tagged_i64(val, tag);
            }
        }
        let nd = gob_alloc(std::mem::size_of::<GobDeque>()) as *mut GobDeque;
        (*nd).rc = 1;
        (*nd).len = len as i64;
        (*nd).cap = new_cap as i64;
        (*nd).head = 0;
        (*nd).elem_size = meta;
        (*nd).data = ndata;
        (*nd).drop_fn = (*gd).drop_fn;
        gob_rc_dec(d, 2);
        nd
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_deque_push64(d: *mut u8, val: i64, front: i32) -> *mut u8 {
    unsafe {
        let len = (*(d as *const GobDeque)).len as usize;
        let gd = deque_ensure_unique(d, len + 1);
        let cap = (*gd).cap as usize;
        let es = vec_elem_size((*gd).elem_size);
        let pos = if front != 0 {
            let nh = ((*gd).head as usize + cap - 1) % cap;
            (*gd).head = nh as i64;
            nh
        } else {
            ((*gd).head as usize + len) % cap
        };
        let p = (*gd).data.add(pos * es);
        if es == 8 {
            *(p as *mut i64) = val;
        } else if es == 1 {
            *p = val as u8;
        } else {
            *(p as *mut u32) = val as u32;
        }
        (*gd).len = (len + 1) as i64;
        gd as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_deque_pop64(
    d: *mut u8,
    front: i32,
    out_val: *mut i64,
    out_has: *mut i32,
) -> *mut u8 {
    unsafe {
        let len = (*(d as *const GobDeque)).len as usize;
        if len == 0 {
            *out_has = 0;
            *out_val = 0;
            return d;
        }
        let gd = deque_ensure_unique(d, len);
        let cap = (*gd).cap as usize;
        let es = vec_elem_size((*gd).elem_size);
        let pos = if front != 0 {
            let p = (*gd).head as usize;
            (*gd).head = ((p + 1) % cap) as i64;
            p
        } else {
            ((*gd).head as usize + len - 1) % cap
        };
        let p = (*gd).data.add(pos * es);
        *out_val = if es == 8 {
            *(p as *const i64)
        } else if es == 1 {
            (*p) as i64
        } else {
            (*(p as *const u32)) as i64
        };
        if es == 8 {
            *(p as *mut i64) = 0;
        } else if es == 1 {
            *p = 0;
        } else {
            *(p as *mut u32) = 0;
        }
        *out_has = 1;
        (*gd).len = (len - 1) as i64;
        gd as *mut u8
    }
}

// ============================================================================
// Fixed-Seed Deterministic Flat Hash Map[K, V] / Set[T] (IndexMap layout)
// ============================================================================
// Header layout:
// +0:  rc: i64
// +8:  len: i64
// +16: used_entries: i64
// +24: entries_cap: i64
// +32: entries: *mut MapEntry
// +40: buckets: *mut i64
// +48: buckets_cap: i64
// +56: key_kind: i64 (0=int, 1=string, 2=custom)
// +64: hash_fn: usize (extern "C" fn(i64) -> u64)
// +72: eq_fn: usize   (extern "C" fn(i64, i64) -> i32)

#[repr(C)]
#[derive(Clone, Copy)]
struct MapEntry {
    key: i64,
    val: i64,
    live: i64,
}

#[repr(C)]
struct GobMap {
    rc: i64,
    len: i64,
    used_entries: i64,
    entries_cap: i64,
    entries: *mut MapEntry,
    buckets: *mut i64,
    buckets_cap: i64,
    key_kind: i64,
    hash_fn: usize,
    eq_fn: usize,
    key_drop_fn: usize,
    val_drop_fn: usize,
}

#[inline]
fn map_key_mode(key_kind: i64) -> i64 {
    key_kind & 0xFF
}

#[inline]
fn map_key_rc_tag(key_kind: i64) -> i64 {
    (key_kind >> 8) & 0xFF
}

#[inline]
fn map_val_rc_tag(key_kind: i64) -> i64 {
    (key_kind >> 16) & 0xFF
}

#[inline]
unsafe fn drop_tagged_i64(val: i64, tag: i64, drop_fn_raw: usize) {
    if tag <= 0 {
        return;
    }
    unsafe {
        let p = val as *mut u8;
        if tag == VEC_DROP_FN_TAG {
            if !p.is_null() && drop_fn_raw != 0 {
                let drop_fn: extern "C" fn(*mut u8) = std::mem::transmute(drop_fn_raw);
                drop_fn(p);
            }
        } else if tag > 0 && tag < VEC_DROP_FN_TAG {
            gob_rc_dec(p, (tag - 1) as i32);
        }
    }
}

#[inline]
fn inc_tagged_i64(val: i64, tag: i64) {
    if tag > 0 && tag != 10 {
        gob_rc_inc(val as *mut u8);
    }
}

fn map_hash_key(m: &GobMap, key: i64) -> u64 {
    match map_key_mode(m.key_kind) {
        1 => gob_hash_bytes(key as *const u8),
        2 if m.hash_fn != 0 => unsafe {
            let f: extern "C" fn(i64) -> u64 = std::mem::transmute(m.hash_fn);
            f(key)
        },
        _ => gob_hash_i64(key),
    }
}

fn map_keys_eq(m: &GobMap, a: i64, b: i64) -> bool {
    match map_key_mode(m.key_kind) {
        1 => gob_str_eq(a as *const u8, b as *const u8) != 0,
        2 if m.eq_fn != 0 => unsafe {
            let f: extern "C" fn(i64, i64) -> i32 = std::mem::transmute(m.eq_fn);
            f(a, b) != 0
        },
        _ => a == b,
    }
}

unsafe fn map_rehash(m: *mut GobMap, new_bcap: usize) {
    unsafe {
        let bcap = new_bcap.next_power_of_two().max(16);
        let buckets = gob_alloc(bcap * std::mem::size_of::<i64>()) as *mut i64;
        for i in 0..bcap {
            *buckets.add(i) = -1;
        }
        let mask = bcap - 1;
        for slot in 0..((*m).used_entries as usize) {
            let e = *(*m).entries.add(slot);
            if e.live == 0 {
                continue;
            }
            let mut idx = (map_hash_key(&*m, e.key) as usize) & mask;
            while *buckets.add(idx) >= 0 {
                idx = (idx + 1) & mask;
            }
            *buckets.add(idx) = slot as i64;
        }
        if !(*m).buckets.is_null() {
            gob_free((*m).buckets as *mut u8);
        }
        (*m).buckets = buckets;
        (*m).buckets_cap = bcap as i64;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_map_new(key_kind: i64, hash_fn: usize, eq_fn: usize) -> *mut u8 {
    let ecap = 8usize;
    let bcap = 16usize;
    let m = gob_alloc(std::mem::size_of::<GobMap>()) as *mut GobMap;
    let entries = gob_alloc(ecap * std::mem::size_of::<MapEntry>()) as *mut MapEntry;
    let buckets = gob_alloc(bcap * std::mem::size_of::<i64>()) as *mut i64;
    unsafe {
        for i in 0..bcap {
            *buckets.add(i) = -1;
        }
        (*m).rc = 1;
        (*m).len = 0;
        (*m).used_entries = 0;
        (*m).entries_cap = ecap as i64;
        (*m).entries = entries;
        (*m).buckets = buckets;
        (*m).buckets_cap = bcap as i64;
        (*m).key_kind = key_kind;
        (*m).hash_fn = hash_fn;
        (*m).eq_fn = eq_fn;
        (*m).key_drop_fn = 0;
        (*m).val_drop_fn = 0;
    }
    m as *mut u8
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_map_set_drop_fns(m: *mut u8, key_drop: usize, val_drop: usize) {
    if m.is_null() {
        return;
    }
    unsafe {
        let gm = m as *mut GobMap;
        (*gm).key_drop_fn = key_drop;
        (*gm).val_drop_fn = val_drop;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_map_len(m: *const u8) -> i64 {
    unsafe { (*(m as *const GobMap)).len }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_map_used_entries(m: *const u8) -> i64 {
    unsafe { (*(m as *const GobMap)).used_entries }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_map_entry_live(m: *const u8, slot: i64) -> i32 {
    unsafe {
        let gm = m as *const GobMap;
        i32::from((*(*gm).entries.add(slot as usize)).live != 0)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_map_entry_key(m: *const u8, slot: i64) -> i64 {
    unsafe { (*(*(m as *const GobMap)).entries.add(slot as usize)).key }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_map_entry_val(m: *const u8, slot: i64) -> i64 {
    unsafe { (*(*(m as *const GobMap)).entries.add(slot as usize)).val }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_map_find_slot(m: *const u8, key: i64) -> i64 {
    unsafe {
        let gm = m as *const GobMap;
        let bcap = (*gm).buckets_cap as usize;
        let mask = bcap - 1;
        let mut idx = (map_hash_key(&*gm, key) as usize) & mask;
        for _ in 0..bcap {
            let slot = *(*gm).buckets.add(idx);
            if slot == -1 {
                return -1;
            }
            if slot >= 0 {
                let e = *(*gm).entries.add(slot as usize);
                if e.live != 0 && map_keys_eq(&*gm, e.key, key) {
                    return slot;
                }
            }
            idx = (idx + 1) & mask;
        }
        -1
    }
}

unsafe fn map_ensure_unique(m: *mut u8) -> *mut GobMap {
    unsafe {
        let gm = m as *mut GobMap;
        if (*gm).rc == 1 {
            return gm;
        }
        let key_kind = (*gm).key_kind;
        let k_tag = map_key_rc_tag(key_kind);
        let v_tag = map_val_rc_tag(key_kind);
        let nm = gob_map_new(key_kind, (*gm).hash_fn, (*gm).eq_fn) as *mut GobMap;
        (*nm).key_drop_fn = (*gm).key_drop_fn;
        (*nm).val_drop_fn = (*gm).val_drop_fn;
        let used = (*gm).used_entries as usize;
        for slot in 0..used {
            let e = *(*gm).entries.add(slot);
            if e.live != 0 {
                inc_tagged_i64(e.key, k_tag);
                inc_tagged_i64(e.val, v_tag);
                gob_map_insert(nm as *mut u8, e.key, e.val);
            }
        }
        gob_rc_dec(m, 4);
        nm
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_map_insert(m: *mut u8, key: i64, val: i64) -> *mut u8 {
    unsafe {
        let gm = map_ensure_unique(m);
        let key_kind = (*gm).key_kind;
        let existing = gob_map_find_slot(gm as *const u8, key);
        if existing >= 0 {
            let entry = (*gm).entries.add(existing as usize);
            let k_tag = map_key_rc_tag(key_kind);
            let v_tag = map_val_rc_tag(key_kind);
            // Key already stored in entry; drop the newly passed duplicate owned key.
            drop_tagged_i64(key, k_tag, (*gm).key_drop_fn);
            // Store new val before dropping displaced old val (safe even under self-overwrite with rc >= 2).
            let old_val = (*entry).val;
            (*entry).val = val;
            drop_tagged_i64(old_val, v_tag, (*gm).val_drop_fn);
            return gm as *mut u8;
        }
        let used = (*gm).used_entries as usize;
        if used >= (*gm).entries_cap as usize {
            let new_ecap = ((*gm).entries_cap as usize * 2).max(8);
            (*gm).entries = gob_realloc_raw(
                (*gm).entries as *mut u8,
                new_ecap * std::mem::size_of::<MapEntry>(),
            ) as *mut MapEntry;
            (*gm).entries_cap = new_ecap as i64;
        }
        if (used + 1) * 4 >= (*gm).buckets_cap as usize * 3 {
            map_rehash(gm, (*gm).buckets_cap as usize * 2);
        }
        let slot = used;
        *(*gm).entries.add(slot) = MapEntry { key, val, live: 1 };
        (*gm).used_entries = (used + 1) as i64;
        (*gm).len += 1;

        let bcap = (*gm).buckets_cap as usize;
        let mask = bcap - 1;
        let mut idx = (map_hash_key(&*gm, key) as usize) & mask;
        while *(*gm).buckets.add(idx) >= 0 {
            idx = (idx + 1) & mask;
        }
        *(*gm).buckets.add(idx) = slot as i64;
        gm as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_map_remove(m: *mut u8, key: i64) -> *mut u8 {
    unsafe {
        let gm = map_ensure_unique(m);
        let key_kind = (*gm).key_kind;
        let bcap = (*gm).buckets_cap as usize;
        let mask = bcap - 1;
        let mut idx = (map_hash_key(&*gm, key) as usize) & mask;
        for _ in 0..bcap {
            let slot = *(*gm).buckets.add(idx);
            if slot == -1 {
                break;
            }
            if slot >= 0 {
                let e = (*gm).entries.add(slot as usize);
                if (*e).live != 0 && map_keys_eq(&*gm, (*e).key, key) {
                    let dead_key = (*e).key;
                    let dead_val = (*e).val;
                    (*e).live = 0;
                    *(*gm).buckets.add(idx) = -2; // tombstone
                    (*gm).len -= 1;
                    drop_tagged_i64(dead_key, map_key_rc_tag(key_kind), (*gm).key_drop_fn);
                    drop_tagged_i64(dead_val, map_val_rc_tag(key_kind), (*gm).val_drop_fn);
                    break;
                }
            }
            idx = (idx + 1) & mask;
        }
        gm as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_map_keys_or_vals(m: *const u8, take_vals: i32, elem_size: i64) -> *mut u8 {
    unsafe {
        let gm = m as *const GobMap;
        let passed_tag = elem_size >> 32;
        let (meta, inc_elem) = if passed_tag > 0 {
            (elem_size, passed_tag != 10)
        } else {
            let tag = if take_vals != 0 {
                map_val_rc_tag((*gm).key_kind)
            } else {
                map_key_rc_tag((*gm).key_kind)
            };
            if tag > 0 && tag < VEC_DROP_FN_TAG {
                ((vec_elem_size(elem_size) as i64) | (tag << 32), tag != 10)
            } else {
                (elem_size, false)
            }
        };
        let mut v = gob_vec_new(meta, (*gm).len.max(4));
        for slot in 0..((*gm).used_entries as usize) {
            let e = *(*gm).entries.add(slot);
            if e.live != 0 {
                let item = if take_vals != 0 { e.val } else { e.key };
                if inc_elem {
                    gob_rc_inc(item as *mut u8);
                }
                v = gob_vec_push64(v, item);
            }
        }
        v
    }
}

// ============================================================================
// SortedMap[K, V] (`[rc(+0), len(+8), cap(+16), data(+24), key_kind(+32), cmp_fn(+40)]`)
// ============================================================================

#[repr(C)]
#[derive(Clone, Copy)]
struct SMapPair {
    key: i64,
    val: i64,
}

#[repr(C)]
struct GobSortedMap {
    rc: i64,
    len: i64,
    cap: i64,
    data: *mut SMapPair,
    key_kind: i64,
    cmp_fn: usize,
    key_drop_fn: usize,
    val_drop_fn: usize,
}

fn smap_cmp(sm: &GobSortedMap, a: i64, b: i64) -> i64 {
    match map_key_mode(sm.key_kind) {
        1 => gob_str_cmp(a as *const u8, b as *const u8),
        2 if sm.cmp_fn != 0 => unsafe {
            let f: extern "C" fn(i64, i64) -> i64 = std::mem::transmute(sm.cmp_fn);
            f(a, b)
        },
        _ => a.cmp(&b) as i64,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_smap_new(key_kind: i64, cmp_fn: usize) -> *mut u8 {
    let cap = 8usize;
    let sm = gob_alloc(std::mem::size_of::<GobSortedMap>()) as *mut GobSortedMap;
    let data = gob_alloc(cap * std::mem::size_of::<SMapPair>()) as *mut SMapPair;
    unsafe {
        (*sm).rc = 1;
        (*sm).len = 0;
        (*sm).cap = cap as i64;
        (*sm).data = data;
        (*sm).key_kind = key_kind;
        (*sm).cmp_fn = cmp_fn;
        (*sm).key_drop_fn = 0;
        (*sm).val_drop_fn = 0;
    }
    sm as *mut u8
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_smap_set_drop_fns(m: *mut u8, key_drop: usize, val_drop: usize) {
    if m.is_null() {
        return;
    }
    unsafe {
        let sm = m as *mut GobSortedMap;
        (*sm).key_drop_fn = key_drop;
        (*sm).val_drop_fn = val_drop;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_smap_len(m: *const u8) -> i64 {
    unsafe { (*(m as *const GobSortedMap)).len }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_smap_bsearch(m: *const u8, key: i64) -> i64 {
    unsafe {
        let sm = m as *const GobSortedMap;
        let mut lo = 0usize;
        let mut hi = (*sm).len as usize;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let c = smap_cmp(&*sm, (*(*sm).data.add(mid)).key, key);
            if c == 0 {
                return mid as i64;
            } else if c < 0 {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        -(lo as i64) - 1
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_smap_entry_key(m: *const u8, idx: i64) -> i64 {
    unsafe { (*(*(m as *const GobSortedMap)).data.add(idx as usize)).key }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_smap_entry_val(m: *const u8, idx: i64) -> i64 {
    unsafe { (*(*(m as *const GobSortedMap)).data.add(idx as usize)).val }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_smap_insert(m: *mut u8, key: i64, val: i64) -> *mut u8 {
    unsafe {
        let old = m as *mut GobSortedMap;
        let len = (*old).len as usize;
        let sm = if (*old).rc == 1 {
            if len + 1 > (*old).cap as usize {
                let new_cap = ((*old).cap as usize * 2).max(8);
                (*old).data = gob_realloc_raw(
                    (*old).data as *mut u8,
                    new_cap * std::mem::size_of::<SMapPair>(),
                ) as *mut SMapPair;
                (*old).cap = new_cap as i64;
            }
            old
        } else {
            let new_cap = (len + 1).max(8);
            let ns = gob_alloc(std::mem::size_of::<GobSortedMap>()) as *mut GobSortedMap;
            let nd = gob_alloc(new_cap * std::mem::size_of::<SMapPair>()) as *mut SMapPair;
            let key_kind = (*old).key_kind;
            let k_tag = map_key_rc_tag(key_kind);
            let v_tag = map_val_rc_tag(key_kind);
            if len > 0 {
                ptr::copy_nonoverlapping((*old).data, nd, len);
                if k_tag > 0 || v_tag > 0 {
                    for i in 0..len {
                        let e = *nd.add(i);
                        inc_tagged_i64(e.key, k_tag);
                        inc_tagged_i64(e.val, v_tag);
                    }
                }
            }
            (*ns).rc = 1;
            (*ns).len = len as i64;
            (*ns).cap = new_cap as i64;
            (*ns).data = nd;
            (*ns).key_kind = key_kind;
            (*ns).cmp_fn = (*old).cmp_fn;
            (*ns).key_drop_fn = (*old).key_drop_fn;
            (*ns).val_drop_fn = (*old).val_drop_fn;
            gob_rc_dec(m, 10);
            ns
        };

        let pos = gob_smap_bsearch(sm as *const u8, key);
        if pos >= 0 {
            let key_kind = (*sm).key_kind;
            let k_tag = map_key_rc_tag(key_kind);
            let v_tag = map_val_rc_tag(key_kind);
            // Key already stored in entry; drop duplicate incoming owned key.
            drop_tagged_i64(key, k_tag, (*sm).key_drop_fn);
            let slot = (*sm).data.add(pos as usize);
            let old_val = (*slot).val;
            (*slot).val = val;
            drop_tagged_i64(old_val, v_tag, (*sm).val_drop_fn);
        } else {
            let ins = (-pos - 1) as usize;
            if ins < len {
                ptr::copy((*sm).data.add(ins), (*sm).data.add(ins + 1), len - ins);
            }
            *(*sm).data.add(ins) = SMapPair { key, val };
            (*sm).len = (len + 1) as i64;
        }
        sm as *mut u8
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_smap_keys(m: *const u8, elem_size: i64) -> *mut u8 {
    unsafe {
        let sm = m as *const GobSortedMap;
        let tag = elem_size >> 32;
        let inc_elem = tag > 0 && tag != 10;
        let mut v = gob_vec_new(elem_size, (*sm).len.max(4));
        for i in 0..((*sm).len as usize) {
            let key = (*(*sm).data.add(i)).key;
            if inc_elem {
                gob_rc_inc(key as *mut u8);
            }
            v = gob_vec_push64(v, key);
        }
        v
    }
}

// ============================================================================
// Binary Min-Heap Heap[T], Grid[T], BitSet
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn gob_heap_push(h: *mut u8, val: i64) -> *mut u8 {
    let nh = gob_vec_push64(h, val);
    unsafe {
        let gv = nh as *mut GobVec;
        let mut idx = ((*gv).len as usize) - 1;
        let data = (*gv).data as *mut i64;
        while idx > 0 {
            let parent = (idx - 1) / 2;
            if *data.add(idx) < *data.add(parent) {
                let tmp = *data.add(idx);
                *data.add(idx) = *data.add(parent);
                *data.add(parent) = tmp;
                idx = parent;
            } else {
                break;
            }
        }
    }
    nh
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_heap_pop(h: *mut u8, out_val: *mut i64, out_has: *mut i32) -> *mut u8 {
    unsafe {
        let len = (*(h as *const GobVec)).len as usize;
        if len == 0 {
            *out_has = 0;
            *out_val = 0;
            return h;
        }
        let gv = vec_ensure_unique(h, len);
        let data = (*gv).data as *mut i64;
        *out_val = *data;
        *out_has = 1;
        let new_len = len - 1;
        (*gv).len = new_len as i64;
        if new_len > 0 {
            *data = *data.add(new_len);
            let mut idx = 0usize;
            loop {
                let l = 2 * idx + 1;
                let r = 2 * idx + 2;
                let mut smallest = idx;
                if l < new_len && *data.add(l) < *data.add(smallest) {
                    smallest = l;
                }
                if r < new_len && *data.add(r) < *data.add(smallest) {
                    smallest = r;
                }
                if smallest != idx {
                    let tmp = *data.add(idx);
                    *data.add(idx) = *data.add(smallest);
                    *data.add(smallest) = tmp;
                    idx = smallest;
                } else {
                    break;
                }
            }
        }
        gv as *mut u8
    }
}

#[repr(C)]
struct GobGrid {
    rc: i64,
    width: i64,
    height: i64,
    elem_size: i64,
    data: *mut u8,
    drop_fn: usize,
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_grid_new(
    width: i64,
    height: i64,
    fill: i64,
    elem_meta: i64,
    drop_fn: usize,
) -> *mut u8 {
    if width < 0 || height < 0 {
        let msg = "grid dimensions must be non-negative";
        gob_contract_trap(msg.as_ptr(), msg.len() as i64);
    }
    let w = width as usize;
    let h = height as usize;
    let es = vec_elem_size(elem_meta).max(4);
    let tag = elem_meta >> 32;
    let total = w.checked_mul(h).unwrap_or_else(|| {
        let msg = "grid dimensions overflow usize";
        gob_contract_trap(msg.as_ptr(), msg.len() as i64)
    });
    let bytes = total.max(1).checked_mul(es).unwrap_or_else(|| {
        let msg = "grid allocation size overflows usize";
        gob_contract_trap(msg.as_ptr(), msg.len() as i64)
    });
    let g = gob_alloc(std::mem::size_of::<GobGrid>()) as *mut GobGrid;
    let data = gob_alloc(bytes);
    unsafe {
        if total == 0 {
            // `fill` is passed owned by `GridNew`; drop it cleanly when no cell stores it.
            if tag > 0 {
                drop_tagged_i64(fill, tag, drop_fn);
            }
        } else {
            for i in 0..total {
                if i > 0 && tag > 0 {
                    gob_rc_inc(fill as *mut u8);
                }
                let p = data.add(i * es);
                if es == 8 {
                    *(p as *mut i64) = fill;
                } else {
                    *(p as *mut u32) = fill as u32;
                }
            }
        }
        (*g).rc = 1;
        (*g).width = w as i64;
        (*g).height = h as i64;
        (*g).elem_size = elem_meta;
        (*g).data = data;
        (*g).drop_fn = drop_fn;
    }
    g as *mut u8
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_grid_width(g: *const u8) -> i64 {
    unsafe { (*(g as *const GobGrid)).width }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_grid_height(g: *const u8) -> i64 {
    unsafe { (*(g as *const GobGrid)).height }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_grid_get(g: *const u8, x: i64, y: i64, out_val: *mut i64) -> i32 {
    unsafe {
        let gg = g as *const GobGrid;
        let xu = x as u64;
        let yu = y as u64;
        if xu >= (*gg).width as u64 || yu >= (*gg).height as u64 {
            return 0;
        }
        // Row-major layout: index = y * width + x
        let idx = (yu * ((*gg).width as u64) + xu) as usize;
        let es = vec_elem_size((*gg).elem_size).max(4);
        let p = (*gg).data.add(idx * es);
        *out_val = if es == 8 {
            *(p as *const i64)
        } else {
            (*(p as *const u32)) as i64
        };
        1
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_grid_get_raw(g: *const u8, idx: i64) -> i64 {
    unsafe {
        let gg = g as *const GobGrid;
        let es = vec_elem_size((*gg).elem_size).max(4);
        let p = (*gg).data.add((idx as usize) * es);
        if es == 8 {
            *(p as *const i64)
        } else {
            (*(p as *const u32)) as i64
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_grid_set(g: *mut u8, x: i64, y: i64, val: i64) -> *mut u8 {
    unsafe {
        let old = g as *mut GobGrid;
        let xu = x as u64;
        let yu = y as u64;
        if xu >= (*old).width as u64 || yu >= (*old).height as u64 {
            let msg = "grid index out of bounds";
            gob_contract_trap(msg.as_ptr(), msg.len() as i64);
        }
        let meta = (*old).elem_size;
        let es = vec_elem_size(meta).max(4);
        let tag = meta >> 32;
        let drop_fn = (*old).drop_fn;
        let total = ((*old).width as u64 * (*old).height as u64) as usize;
        let shared = (*old).rc != 1;
        let gg = if !shared {
            old
        } else {
            let ng = gob_alloc(std::mem::size_of::<GobGrid>()) as *mut GobGrid;
            let nd = gob_alloc(total.max(1) * es);
            ptr::copy_nonoverlapping((*old).data, nd, total * es);
            if tag > 0 {
                for i in 0..total {
                    let p = nd.add(i * es);
                    let elem = if es == 8 {
                        *(p as *const i64)
                    } else {
                        (*(p as *const u32)) as i64
                    };
                    gob_rc_inc(elem as *mut u8);
                }
            }
            (*ng).rc = 1;
            (*ng).width = (*old).width;
            (*ng).height = (*old).height;
            (*ng).elem_size = meta;
            (*ng).data = nd;
            (*ng).drop_fn = drop_fn;
            ng
        };
        // Row-major layout: index = y * width + x
        let idx = (y * (*gg).width + x) as usize;
        let p = (*gg).data.add(idx * es);
        let old_val = if es == 8 {
            *(p as *const i64)
        } else {
            (*(p as *const u32)) as i64
        };
        // Store new value BEFORE dropping old value (safe on self-overwrite).
        if es == 8 {
            *(p as *mut i64) = val;
        } else {
            *(p as *mut u32) = val as u32;
        }
        if tag > 0 {
            drop_tagged_i64(old_val, tag, drop_fn);
        }
        if shared {
            gob_rc_dec(g, 11);
        }
        gg as *mut u8
    }
}

#[repr(C)]
struct GobBitSet {
    rc: i64,
    word_cap: i64,
    len: i64,
    words: *mut u64,
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bitset_new() -> *mut u8 {
    let bs = gob_alloc(std::mem::size_of::<GobBitSet>()) as *mut GobBitSet;
    let words = gob_alloc(4 * std::mem::size_of::<u64>()) as *mut u64;
    unsafe {
        (*bs).rc = 1;
        (*bs).word_cap = 4;
        (*bs).len = 0;
        (*bs).words = words;
    }
    bs as *mut u8
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bitset_len(bs: *const u8) -> i64 {
    unsafe { (*(bs as *const GobBitSet)).len }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bitset_contains(bs: *const u8, bit: i64) -> i32 {
    if bit < 0 {
        return 0;
    }
    unsafe {
        let g = bs as *const GobBitSet;
        let word = (bit as usize) / 64;
        if word >= (*g).word_cap as usize {
            return 0;
        }
        let mask = 1u64 << ((bit as usize) % 64);
        i32::from((*(*g).words.add(word) & mask) != 0)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_bitset_mutate(bs: *mut u8, bit: i64, set_on: i32) -> *mut u8 {
    if bit < 0 {
        return bs;
    }
    unsafe {
        let word = (bit as usize) / 64;
        let old = bs as *mut GobBitSet;
        let needed = word + 1;
        let g = if (*old).rc == 1 {
            if needed > (*old).word_cap as usize {
                let mut nc = (*old).word_cap as usize;
                while nc < needed {
                    nc *= 2;
                }
                let nw = gob_alloc(nc * std::mem::size_of::<u64>()) as *mut u64;
                ptr::copy_nonoverlapping((*old).words, nw, (*old).word_cap as usize);
                gob_free((*old).words as *mut u8);
                (*old).words = nw;
                (*old).word_cap = nc as i64;
            }
            old
        } else {
            let nc = ((*old).word_cap as usize).max(needed).next_power_of_two();
            let ng = gob_alloc(std::mem::size_of::<GobBitSet>()) as *mut GobBitSet;
            let nw = gob_alloc(nc * std::mem::size_of::<u64>()) as *mut u64;
            ptr::copy_nonoverlapping((*old).words, nw, (*old).word_cap as usize);
            (*ng).rc = 1;
            (*ng).word_cap = nc as i64;
            (*ng).len = (*old).len;
            (*ng).words = nw;
            gob_rc_dec(bs, 3);
            ng
        };
        let mask = 1u64 << ((bit as usize) % 64);
        let wp = (*g).words.add(word);
        let had = (*wp & mask) != 0;
        if set_on != 0 {
            if !had {
                *wp |= mask;
                (*g).len += 1;
            }
        } else if had {
            *wp &= !mask;
            (*g).len -= 1;
        }
        g as *mut u8
    }
}

// ============================================================================
// Assertions & Contract Violations
// ============================================================================

fn write_stderr_and_exit(msg_ptr: *const u8, msg_len: i64, code: i32) -> ! {
    if !msg_ptr.is_null() && msg_len > 0 {
        let bytes = unsafe { std::slice::from_raw_parts(msg_ptr, msg_len as usize) };
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(bytes);
        let _ = err.flush();
    }
    std::process::exit(code);
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_assert_fail() -> ! {
    let _ = std::io::stderr().write_all(b"assertion failed\n");
    std::process::exit(101);
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_assert_fail_msg(msg_ptr: *const u8, msg_len: i64) -> ! {
    write_stderr_and_exit(msg_ptr, msg_len, 101);
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_contract_trap(msg_ptr: *const u8, msg_len: i64) -> ! {
    write_stderr_and_exit(msg_ptr, msg_len, 102);
}

// ============================================================================
// Direct-Style Native I/O (`Console`, `Fs`, `Clock`, `Shell`)
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn gob_console_print(s: *const u8) {
    let bytes = unsafe { str_slice(s) };
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(bytes);
    let _ = out.flush();
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_console_println(s: *const u8) {
    let bytes = unsafe { str_slice(s) };
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(bytes);
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_console_eprint(s: *const u8) {
    let bytes = unsafe { str_slice(s) };
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(bytes);
    let _ = err.flush();
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_console_eprintln(s: *const u8) {
    let bytes = unsafe { str_slice(s) };
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(bytes);
    let _ = err.write_all(b"\n");
    let _ = err.flush();
}

fn read_line_raw_bytes(op_name: &str) -> Option<Vec<u8>> {
    use std::io::BufRead as _;
    let mut buf = Vec::new();
    match std::io::stdin().lock().read_until(b'\n', &mut buf) {
        Ok(0) => None,
        Ok(_) => {
            if buf.last() == Some(&b'\n') {
                buf.pop();
                if buf.last() == Some(&b'\r') {
                    buf.pop();
                }
            }
            if std::str::from_utf8(&buf).is_err() {
                drop(buf);
                let msg = format!("panic: invalid UTF-8 in {op_name}\n");
                write_stderr_and_exit(msg.as_ptr(), msg.len() as i64, 102);
            }
            Some(buf)
        }
        Err(err) => {
            let msg = format!("panic: I/O error in {op_name}: {err}\n");
            drop(buf);
            write_stderr_and_exit(msg.as_ptr(), msg.len() as i64, 102);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_console_read_line() -> *mut u8 {
    match read_line_raw_bytes("Console::read_line()") {
        Some(buf) => alloc_string_from_bytes(&buf),
        None => alloc_string_from_bytes(&[]),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_console_read_line_opt() -> *mut u8 {
    match read_line_raw_bytes("Console::read_line_opt()") {
        Some(buf) => alloc_string_from_bytes(&buf),
        None => ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_console_flush() {
    let _ = std::io::stdout().lock().flush();
}

fn read_all_raw_bytes(op_name: &str) -> Vec<u8> {
    use std::io::Read as _;
    let mut buf = Vec::new();
    if let Err(err) = std::io::stdin().lock().read_to_end(&mut buf) {
        let msg = format!("panic: I/O error in {op_name}: {err}\n");
        drop(buf);
        write_stderr_and_exit(msg.as_ptr(), msg.len() as i64, 102);
    }
    buf
}

fn vec_u8_from_bytes(bytes: &[u8]) -> *mut u8 {
    let v = gob_vec_new(1, bytes.len() as i64);
    if !bytes.is_empty() {
        unsafe {
            let gv = v as *mut GobVec;
            ptr::copy_nonoverlapping(bytes.as_ptr(), (*gv).data, bytes.len());
            (*gv).len = bytes.len() as i64;
        }
    }
    v
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_console_read_bytes(max: usize) -> *mut u8 {
    use std::io::Read as _;
    if max == 0 {
        return gob_vec_new(1, 0);
    }
    let mut buf = vec![0u8; max.min(65536)];
    let mut stdin = std::io::stdin().lock();
    let n = loop {
        match stdin.read(&mut buf) {
            Ok(n) => break n,
            Err(ref err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                let msg = format!("panic: I/O error in Console::read_bytes(): {err}\n");
                drop(buf);
                write_stderr_and_exit(msg.as_ptr(), msg.len() as i64, 102);
            }
        }
    };
    vec_u8_from_bytes(&buf[..n])
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_console_read_all_bytes() -> *mut u8 {
    let buf = read_all_raw_bytes("Console::read_all_bytes()");
    vec_u8_from_bytes(&buf)
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_console_read_all() -> *mut u8 {
    let buf = read_all_raw_bytes("Console::read_all()");
    if std::str::from_utf8(&buf).is_err() {
        drop(buf);
        let msg = b"panic: invalid UTF-8 in Console::read_all()\n";
        write_stderr_and_exit(msg.as_ptr(), msg.len() as i64, 102);
    }
    alloc_string_from_bytes(&buf)
}

fn io_error_kind_tag(kind: std::io::ErrorKind) -> i32 {
    use std::io::ErrorKind;
    match kind {
        ErrorKind::NotFound => 0,
        ErrorKind::PermissionDenied => 1,
        ErrorKind::AlreadyExists => 2,
        ErrorKind::InvalidInput => 3,
        ErrorKind::InvalidData => 4,
        ErrorKind::UnexpectedEof => 5,
        ErrorKind::TimedOut => 6,
        ErrorKind::Interrupted => 7,
        ErrorKind::Unsupported => 8,
        ErrorKind::Other => 10,
        _ => 9, // ErrorKind::Io
    }
}

unsafe fn vec_u8_slice<'a>(bytes_vec: *const u8) -> &'a [u8] {
    if bytes_vec.is_null() {
        return &[];
    }
    unsafe {
        let gv = bytes_vec as *const GobVec;
        let len = (*gv).len.max(0) as usize;
        if len == 0 || (*gv).data.is_null() {
            return &[];
        }
        let es = vec_elem_size((*gv).elem_size);
        assert_eq!(es, 1, "expected packed Vec[u8] (elem_size=1), got {es}");
        std::slice::from_raw_parts((*gv).data, len)
    }
}

fn write_io_err(out_err: *mut *mut u8, out_kind: *mut i32, err: &std::io::Error) {
    unsafe {
        *out_err = alloc_string_from_bytes(err.to_string().as_bytes());
        *out_kind = io_error_kind_tag(err.kind());
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_read_to_string(
    path: *const u8,
    out_ptr: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    match std::fs::read_to_string(&p) {
        Ok(content) => {
            unsafe { *out_ptr = alloc_string_from_bytes(content.as_bytes()) };
            0
        }
        Err(err) => {
            write_io_err(out_ptr, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_read(path: *const u8, out_ptr: *mut *mut u8, out_kind: *mut i32) -> i32 {
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    match std::fs::read(&p) {
        Ok(bytes) => {
            unsafe { *out_ptr = vec_u8_from_bytes(&bytes) };
            0
        }
        Err(err) => {
            write_io_err(out_ptr, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_write(
    path: *const u8,
    bytes_vec: *const u8,
    out_err: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    let buf = unsafe { vec_u8_slice(bytes_vec) };
    match std::fs::write(&p, buf) {
        Ok(()) => 0,
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_write_string(
    path: *const u8,
    content: *const u8,
    out_err: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    let bytes = unsafe { str_slice(content) };
    match std::fs::write(&p, bytes) {
        Ok(()) => 0,
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_append(
    path: *const u8,
    bytes_vec: *const u8,
    out_err: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    use std::io::Write;
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    let buf = unsafe { vec_u8_slice(bytes_vec) };
    let res = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
        .and_then(|mut f| f.write_all(buf));
    match res {
        Ok(()) => 0,
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_append_string(
    path: *const u8,
    content: *const u8,
    out_err: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    use std::io::Write;
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    let bytes = unsafe { str_slice(content) };
    let res = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
        .and_then(|mut f| f.write_all(bytes));
    match res {
        Ok(()) => 0,
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_copy(
    from: *const u8,
    to: *const u8,
    out_bytes: *mut u64,
    out_err: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    let f = String::from_utf8_lossy(unsafe { str_slice(from) }).into_owned();
    let t = String::from_utf8_lossy(unsafe { str_slice(to) }).into_owned();
    match std::fs::copy(&f, &t) {
        Ok(n) => {
            unsafe { *out_bytes = n };
            0
        }
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_rename(
    from: *const u8,
    to: *const u8,
    out_err: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    let f = String::from_utf8_lossy(unsafe { str_slice(from) }).into_owned();
    let t = String::from_utf8_lossy(unsafe { str_slice(to) }).into_owned();
    match std::fs::rename(&f, &t) {
        Ok(()) => 0,
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_remove_file(
    path: *const u8,
    out_err: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    match std::fs::remove_file(&p) {
        Ok(()) => 0,
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_exists(
    path: *const u8,
    out_bool: *mut i32,
    out_err: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    match std::fs::exists(&p) {
        Ok(b) => {
            unsafe { *out_bool = i32::from(b) };
            0
        }
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_create_dir(
    path: *const u8,
    out_err: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    match std::fs::create_dir(&p) {
        Ok(()) => 0,
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_create_dir_all(
    path: *const u8,
    out_err: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    match std::fs::create_dir_all(&p) {
        Ok(()) => 0,
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_remove_dir(
    path: *const u8,
    out_err: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    match std::fs::remove_dir(&p) {
        Ok(()) => 0,
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_remove_dir_all(
    path: *const u8,
    out_err: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    match std::fs::remove_dir_all(&p) {
        Ok(()) => 0,
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_metadata(
    path: *const u8,
    out_ft: *mut i32,
    out_len: *mut u64,
    out_has_mtime: *mut i32,
    out_mtime_ms: *mut i64,
    out_err: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    match std::fs::metadata(&p) {
        Ok(meta) => {
            let ft = meta.file_type();
            let ft_tag = if ft.is_file() {
                0
            } else if ft.is_dir() {
                1
            } else if ft.is_symlink() {
                2
            } else {
                3
            };
            let (has_mtime, mtime_ms) = match meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            {
                Some(dur) => (1, dur.as_millis() as i64),
                None => (0, 0),
            };
            unsafe {
                *out_ft = ft_tag;
                *out_len = meta.len();
                *out_has_mtime = has_mtime;
                *out_mtime_ms = mtime_ms;
            }
            0
        }
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_fs_read_dir(
    path: *const u8,
    out_ptr: *mut *mut u8,
    out_kind: *mut i32,
) -> i32 {
    let p = String::from_utf8_lossy(unsafe { str_slice(path) }).into_owned();
    match std::fs::read_dir(&p) {
        Ok(rd) => {
            let mut entries: Vec<(String, String, &'static str)> = Vec::new();
            for item in rd {
                match item {
                    Ok(ent) => {
                        let full = ent.path().to_string_lossy().into_owned();
                        let fname = ent.file_name().to_string_lossy().into_owned();
                        let ftype = match ent.file_type() {
                            Ok(ft) if ft.is_file() => "f",
                            Ok(ft) if ft.is_dir() => "d",
                            Ok(ft) if ft.is_symlink() => "l",
                            _ => "o",
                        };
                        entries.push((full, fname, ftype));
                    }
                    Err(err) => {
                        write_io_err(out_ptr, out_kind, &err);
                        return 1;
                    }
                }
            }
            entries.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            let mut v = gob_vec_new(8 | ((3i64 + 1) << 32), (entries.len() * 3).max(1) as i64);
            for (full, fname, ftype) in entries {
                let p_str = alloc_string_from_bytes(full.as_bytes());
                let f_str = alloc_string_from_bytes(fname.as_bytes());
                let t_str = alloc_string_from_bytes(ftype.as_bytes());
                v = gob_vec_push64(v, p_str as usize as i64);
                v = gob_vec_push64(v, f_str as usize as i64);
                v = gob_vec_push64(v, t_str as usize as i64);
            }
            unsafe { *out_ptr = v };
            0
        }
        Err(err) => {
            write_io_err(out_ptr, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_clock_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_clock_monotonic_ns() -> i64 {
    MONOTONIC_EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_nanos() as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_clock_sleep_ms(ms: i64) {
    if ms > 0 {
        thread::sleep(Duration::from_millis(ms as u64));
    }
}

fn read_vec_strings(vec_ptr: *const u8) -> Vec<String> {
    let n = gob_vec_len(vec_ptr) as usize;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let s_ptr = gob_vec_get_raw(vec_ptr, i as i64) as *const u8;
        out.push(String::from_utf8_lossy(unsafe { str_slice(s_ptr) }).into_owned());
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn run_shell_command(
    prog_str: &str,
    args: &[String],
    cwd: Option<&str>,
    env_keys: &[String],
    env_vals: &[String],
    env_remove: &[String],
    stdin_bytes: Option<&[u8]>,
    out_has_code: *mut i32,
    out_code: *mut i32,
    out_stdout: *mut *mut u8,
    out_stderr: *mut *mut u8,
    out_kind: *mut i32,
    out_err: *mut *mut u8,
) -> i32 {
    use std::process::Stdio;
    let mut cmd = Command::new(prog_str);
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for k in env_remove {
        cmd.env_remove(k);
    }
    for (k, v) in env_keys.iter().zip(env_vals.iter()) {
        cmd.env(k, v);
    }
    let res = match stdin_bytes {
        None => cmd.stdin(Stdio::null()).output(),
        Some(input) => {
            #[cfg(unix)]
            {
                // Bare Native binaries lack Rust `std::rt`'s default `SIG_IGN` on `SIGPIPE`, so writing
                // to an early-exiting child's stdin would kill the parent with signal 13 (exit 141).
                static IGNORE_SIGPIPE: OnceLock<()> = OnceLock::new();
                IGNORE_SIGPIPE.get_or_init(|| {
                    const SIGPIPE: i32 = 13;
                    const SIG_IGN: usize = 1;
                    unsafe extern "C" {
                        fn signal(sig: i32, handler: usize) -> usize;
                    }
                    unsafe {
                        signal(SIGPIPE, SIG_IGN);
                    }
                });
            }
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .and_then(|mut child| {
                    if let Some(mut child_stdin) = child.stdin.take()
                        && let Err(err) = child_stdin.write_all(input)
                        && err.kind() != std::io::ErrorKind::BrokenPipe
                    {
                        let _ = child.wait();
                        return Err(err);
                    }
                    child.wait_with_output()
                })
        }
    };
    match res {
        Ok(out) => {
            let (has_code, code) = match out.status.code() {
                Some(c) => (1, c),
                None => (0, 0),
            };
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            unsafe {
                *out_has_code = has_code;
                *out_code = code;
                *out_stdout = alloc_string_from_bytes(stdout.as_bytes());
                *out_stderr = alloc_string_from_bytes(stderr.as_bytes());
            }
            0
        }
        Err(err) => {
            write_io_err(out_err, out_kind, &err);
            1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_shell_run(
    prog: *const u8,
    args_vec: *const u8,
    out_has_code: *mut i32,
    out_code: *mut i32,
    out_stdout: *mut *mut u8,
    out_stderr: *mut *mut u8,
    out_kind: *mut i32,
    out_err: *mut *mut u8,
) -> i32 {
    let prog_str = String::from_utf8_lossy(unsafe { str_slice(prog) }).into_owned();
    let args = read_vec_strings(args_vec);
    run_shell_command(
        &prog_str,
        &args,
        None,
        &[],
        &[],
        &[],
        None,
        out_has_code,
        out_code,
        out_stdout,
        out_stderr,
        out_kind,
        out_err,
    )
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn gob_shell_run_with(
    prog: *const u8,
    args_vec: *const u8,
    has_cwd: i32,
    cwd: *const u8,
    env_keys_vec: *const u8,
    env_vals_vec: *const u8,
    env_remove_vec: *const u8,
    has_stdin: i32,
    stdin_ptr: *const u8,
    out_has_code: *mut i32,
    out_code: *mut i32,
    out_stdout: *mut *mut u8,
    out_stderr: *mut *mut u8,
    out_kind: *mut i32,
    out_err: *mut *mut u8,
) -> i32 {
    let prog_str = String::from_utf8_lossy(unsafe { str_slice(prog) }).into_owned();
    let args = read_vec_strings(args_vec);
    let cwd_owned = if has_cwd != 0 {
        Some(String::from_utf8_lossy(unsafe { str_slice(cwd) }).into_owned())
    } else {
        None
    };
    let env_keys = read_vec_strings(env_keys_vec);
    let env_vals = read_vec_strings(env_vals_vec);
    let env_remove = read_vec_strings(env_remove_vec);
    let stdin_slice = if has_stdin != 0 {
        Some(unsafe { str_slice(stdin_ptr) })
    } else {
        None
    };
    run_shell_command(
        &prog_str,
        &args,
        cwd_owned.as_deref(),
        &env_keys,
        &env_vals,
        &env_remove,
        stdin_slice,
        out_has_code,
        out_code,
        out_stdout,
        out_stderr,
        out_kind,
        out_err,
    )
}

enum ShellStreamMsg {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    PipeErr(i32, String),
    PipeEof,
}

struct GobShellStream {
    child: std::process::Child,
    rx: Option<mpsc::Receiver<ShellStreamMsg>>,
    readers: Vec<std::thread::JoinHandle<()>>,
    stdin_writer: Option<std::thread::JoinHandle<()>>,
    open_pipes: u8,
}

impl GobShellStream {
    fn stop_and_reap(mut self) {
        self.rx.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        for h in self.readers.drain(..) {
            let _ = h.join();
        }
        if let Some(w) = self.stdin_writer.take() {
            let _ = w.join();
        }
    }

    fn finish_and_wait(mut self) -> std::io::Result<std::process::ExitStatus> {
        self.rx.take();
        let status = self.child.wait();
        for h in self.readers.drain(..) {
            let _ = h.join();
        }
        if let Some(w) = self.stdin_writer.take() {
            let _ = w.join();
        }
        status
    }
}

fn spawn_pipe_reader<R: std::io::Read + Send + 'static>(
    mut pipe: R,
    is_stderr: bool,
    tx: mpsc::SyncSender<ShellStreamMsg>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match pipe.read(&mut buf) {
                Ok(0) => {
                    let _ = tx.send(ShellStreamMsg::PipeEof);
                    break;
                }
                Ok(n) => {
                    let chunk = buf[..n].to_vec();
                    let msg = if is_stderr {
                        ShellStreamMsg::Stderr(chunk)
                    } else {
                        ShellStreamMsg::Stdout(chunk)
                    };
                    if tx.send(msg).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let _ = tx.send(ShellStreamMsg::PipeErr(
                        io_error_kind_tag(e.kind()),
                        e.to_string(),
                    ));
                    let _ = tx.send(ShellStreamMsg::PipeEof);
                    break;
                }
            }
        }
    })
}

fn shell_stream_table() -> &'static std::sync::Mutex<std::collections::BTreeMap<i64, GobShellStream>> {
    static TABLE: OnceLock<std::sync::Mutex<std::collections::BTreeMap<i64, GobShellStream>>> =
        OnceLock::new();
    TABLE.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()))
}

fn next_shell_stream_id() -> Option<i64> {
    use std::sync::atomic::{AtomicI64, Ordering};
    static NEXT_ID: AtomicI64 = AtomicI64::new(1);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    if id <= 0 { None } else { Some(id) }
}

/// Spawns a subprocess with piped stdout/stderr and incremental bounded-channel reader threads.
/// Returns `0` (writing non-zero opaque handle to `*out_handle`) or `1` (writing `IoError`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn gob_shell_stream_spawn(
    prog: *const u8,
    args_vec: *const u8,
    has_cwd: i32,
    cwd: *const u8,
    env_keys_vec: *const u8,
    env_vals_vec: *const u8,
    env_remove_vec: *const u8,
    has_stdin: i32,
    stdin_ptr: *const u8,
    out_handle: *mut i64,
    out_kind: *mut i32,
    out_err: *mut *mut u8,
) -> i32 {
    use std::process::{Command, Stdio};
    let prog_str = String::from_utf8_lossy(unsafe { str_slice(prog) }).into_owned();
    let args = read_vec_strings(args_vec);
    let cwd_owned = if has_cwd != 0 {
        Some(String::from_utf8_lossy(unsafe { str_slice(cwd) }).into_owned())
    } else {
        None
    };
    let env_keys = read_vec_strings(env_keys_vec);
    let env_vals = read_vec_strings(env_vals_vec);
    let env_remove = read_vec_strings(env_remove_vec);
    let stdin_bytes = if has_stdin != 0 {
        Some(unsafe { str_slice(stdin_ptr) }.to_vec())
    } else {
        None
    };

    let mut cmd = Command::new(&prog_str);
    cmd.args(&args);
    if let Some(dir) = cwd_owned.as_deref() {
        cmd.current_dir(dir);
    }
    for k in &env_remove {
        cmd.env_remove(k);
    }
    for (k, v) in env_keys.iter().zip(env_vals.iter()) {
        cmd.env(k, v);
    }
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    match cmd.spawn() {
        Ok(mut child) => {
            let stdin_writer = stdin_bytes.and_then(|bytes| {
                child.stdin.take().map(|mut w| {
                    std::thread::spawn(move || {
                        let _ = w.write_all(&bytes);
                    })
                })
            });
            let (tx, rx) = mpsc::sync_channel::<ShellStreamMsg>(16);
            let mut readers = Vec::with_capacity(2);
            let mut open_pipes = 0u8;
            if let Some(so) = child.stdout.take() {
                readers.push(spawn_pipe_reader(so, false, tx.clone()));
                open_pipes += 1;
            }
            if let Some(se) = child.stderr.take() {
                readers.push(spawn_pipe_reader(se, true, tx.clone()));
                open_pipes += 1;
            }
            drop(tx);
            let stream = GobShellStream {
                child,
                rx: Some(rx),
                readers,
                stdin_writer,
                open_pipes,
            };
            let Some(id) = next_shell_stream_id() else {
                stream.stop_and_reap();
                let msg = "shell stream handle table exhausted";
                unsafe {
                    if !out_kind.is_null() {
                        *out_kind = io_error_kind_tag(std::io::ErrorKind::Other);
                    }
                    if !out_err.is_null() {
                        *out_err = alloc_string_from_bytes(msg.as_bytes());
                    }
                }
                return 1;
            };
            if let Ok(mut table) = shell_stream_table().lock() {
                table.insert(id, stream);
            } else {
                stream.stop_and_reap();
                return 1;
            }
            unsafe {
                if !out_handle.is_null() {
                    *out_handle = id;
                }
            }
            0
        }
        Err(err) => {
            let msg = err.to_string();
            unsafe {
                if !out_kind.is_null() {
                    *out_kind = io_error_kind_tag(err.kind());
                }
                if !out_err.is_null() {
                    *out_err = alloc_string_from_bytes(msg.as_bytes());
                }
            }
            1
        }
    }
}

/// Polls next incremental event from a `GobShellStream` handle.
/// Returns: `0` stdout (`*out_vec`), `1` stderr (`*out_vec`), `2` EOF (`*out_has_code`, `*out_code`; closes handle),
/// `3` pipe/wait/handle error (`*out_kind`, `*out_err`; closes handle if open).
#[unsafe(no_mangle)]
pub extern "C" fn gob_shell_stream_poll(
    handle: i64,
    out_vec: *mut *mut u8,
    out_has_code: *mut i32,
    out_code: *mut i32,
    out_kind: *mut i32,
    out_err: *mut *mut u8,
) -> i32 {
    let mut stream = if handle > 0 {
        shell_stream_table()
            .lock()
            .ok()
            .and_then(|mut table| table.remove(&handle))
    } else {
        None
    };
    let Some(mut s) = stream.take() else {
        let msg = "invalid or closed shell stream handle";
        unsafe {
            if !out_kind.is_null() {
                *out_kind = io_error_kind_tag(std::io::ErrorKind::InvalidInput);
            }
            if !out_err.is_null() {
                *out_err = alloc_string_from_bytes(msg.as_bytes());
            }
        }
        return 3;
    };
    // Poll without holding the global table lock so concurrent streams never deadlock.
    loop {
        if s.open_pipes == 0 {
            return match s.finish_and_wait() {
                Ok(status) => {
                    let (hc, c) = match status.code() {
                        Some(code) => (1, code),
                        None => (0, 0),
                    };
                    unsafe {
                        if !out_has_code.is_null() {
                            *out_has_code = hc;
                        }
                        if !out_code.is_null() {
                            *out_code = c;
                        }
                    }
                    2
                }
                Err(err) => {
                    let msg = err.to_string();
                    unsafe {
                        if !out_kind.is_null() {
                            *out_kind = io_error_kind_tag(err.kind());
                        }
                        if !out_err.is_null() {
                            *out_err = alloc_string_from_bytes(msg.as_bytes());
                        }
                    }
                    3
                }
            };
        }
        let next = match s.rx.as_ref() {
            Some(rx) => rx.recv(),
            None => Err(mpsc::RecvError),
        };
        match next {
            Ok(ShellStreamMsg::Stdout(bytes)) => {
                if let Ok(mut table) = shell_stream_table().lock() {
                    table.insert(handle, s);
                } else {
                    s.stop_and_reap();
                }
                unsafe {
                    if !out_vec.is_null() {
                        *out_vec = vec_u8_from_bytes(&bytes);
                    }
                }
                return 0;
            }
            Ok(ShellStreamMsg::Stderr(bytes)) => {
                if let Ok(mut table) = shell_stream_table().lock() {
                    table.insert(handle, s);
                } else {
                    s.stop_and_reap();
                }
                unsafe {
                    if !out_vec.is_null() {
                        *out_vec = vec_u8_from_bytes(&bytes);
                    }
                }
                return 1;
            }
            Ok(ShellStreamMsg::PipeEof) => {
                s.open_pipes = s.open_pipes.saturating_sub(1);
            }
            Ok(ShellStreamMsg::PipeErr(kind, msg)) => {
                s.stop_and_reap();
                unsafe {
                    if !out_kind.is_null() {
                        *out_kind = kind;
                    }
                    if !out_err.is_null() {
                        *out_err = alloc_string_from_bytes(msg.as_bytes());
                    }
                }
                return 3;
            }
            Err(_) => {
                s.open_pipes = 0;
            }
        }
    }
}

/// Kills and waits on a `GobShellStream` handle (idempotent no-op for `<= 0` or closed handles).
#[unsafe(no_mangle)]
pub extern "C" fn gob_shell_stream_stop(handle: i64) {
    if handle <= 0 {
        return;
    }
    let removed = shell_stream_table()
        .lock()
        .ok()
        .and_then(|mut table| table.remove(&handle));
    if let Some(owned) = removed {
        owned.stop_and_reap();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_system_exit(code: i32) -> ! {
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    std::process::exit(code);
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_sys_init_args(argc: i32, argv: *const *const u8) {
    let _ = SYS_ARGS.get_or_init(|| {
        let mut out = Vec::new();
        if argc > 0 && !argv.is_null() {
            for i in 0..(argc as usize) {
                unsafe {
                    let p = *argv.add(i);
                    if !p.is_null() {
                        let cstr = std::ffi::CStr::from_ptr(p as *const std::ffi::c_char);
                        out.push(cstr.to_bytes().to_vec());
                    }
                }
            }
        }
        out
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_sys_args() -> *mut u8 {
    let args_bytes: Vec<Vec<u8>> = if let Some(stored) = SYS_ARGS.get() {
        stored.clone()
    } else {
        std::env::args_os()
            .map(|a| a.to_string_lossy().into_owned().into_bytes())
            .collect()
    };
    let cap = args_bytes.len().max(4) as i64;
    let v = gob_vec_new(8, cap);
    unsafe {
        // Tag element RC kind = 3 (String) in high 32 bits so dropping Vec[String] frees all elements.
        (*(v as *mut GobVec)).elem_size = 8 | ((3i64 + 1) << 32);
    }
    let mut out = v;
    for arg in &args_bytes {
        let s = alloc_string_from_bytes(arg);
        out = gob_vec_push64(out, s as usize as i64);
    }
    out
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_sys_env(key: *const u8, out_val: *mut *mut u8) -> i32 {
    let key_bytes = unsafe { str_slice(key) };
    let key_str = String::from_utf8_lossy(key_bytes);
    match std::env::var(key_str.as_ref()) {
        Ok(val) => {
            unsafe {
                *out_val = alloc_string_from_bytes(val.as_bytes());
            }
            1
        }
        Err(_) => {
            unsafe {
                *out_val = ptr::null_mut();
            }
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_sys_cwd(out_str: *mut *mut u8) -> i32 {
    match std::env::current_dir() {
        Ok(path) => {
            let text = path.to_string_lossy();
            unsafe {
                *out_str = alloc_string_from_bytes(text.as_bytes());
            }
            0
        }
        Err(e) => {
            let msg = e.to_string();
            unsafe {
                *out_str = alloc_string_from_bytes(msg.as_bytes());
            }
            match e.kind() {
                std::io::ErrorKind::NotFound => 1,
                std::io::ErrorKind::PermissionDenied => 2,
                std::io::ErrorKind::Unsupported => 9,
                _ => 10,
            }
        }
    }
}

// ============================================================================
// Multi-Threaded Structured Concurrency (`Async`)
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn gob_async_yield() {
    thread::yield_now();
}

/// Runs `fn_a()` and `fn_b()` concurrently on OS worker threads and joins both results.
#[unsafe(no_mangle)]
pub extern "C" fn gob_async_all(fn_a: usize, fn_b: usize, out_a: *mut i64, out_b: *mut i64) {
    let handle_b = thread::spawn(move || unsafe {
        let f: extern "C" fn() -> i64 = std::mem::transmute(fn_b);
        f()
    });
    let res_a = unsafe {
        let f: extern "C" fn() -> i64 = std::mem::transmute(fn_a);
        f()
    };
    let res_b = handle_b.join().unwrap_or(0);
    unsafe {
        *out_a = res_a;
        *out_b = res_b;
    }
}

/// Races `fn_a()` and `fn_b()` concurrently on OS threads and returns the first completion.
#[unsafe(no_mangle)]
pub extern "C" fn gob_async_race(fn_a: usize, fn_b: usize) -> i64 {
    let (tx_a, rx) = mpsc::channel::<i64>();
    let tx_b = tx_a.clone();
    thread::spawn(move || {
        let v = unsafe {
            let f: extern "C" fn() -> i64 = std::mem::transmute(fn_a);
            f()
        };
        let _ = tx_a.send(v);
    });
    thread::spawn(move || {
        let v = unsafe {
            let f: extern "C" fn() -> i64 = std::mem::transmute(fn_b);
            f()
        };
        let _ = tx_b.send(v);
    });
    rx.recv().unwrap_or(0)
}

/// Executes `body_fn(env)` on a worker thread with a wall-clock timeout in milliseconds.
/// Returns `1` (writing `*out_val`) if completed in time, or `0` on timeout.
#[unsafe(no_mangle)]
pub extern "C" fn gob_async_timeout(ms: i64, body_fn: usize, env: usize, out_val: *mut i64) -> i32 {
    if ms <= 0 {
        return 0;
    }
    let (tx, rx) = mpsc::channel::<i64>();
    thread::spawn(move || {
        let v = unsafe {
            let f: extern "C" fn(usize) -> i64 = std::mem::transmute(body_fn);
            f(env)
        };
        let _ = tx.send(v);
    });
    match rx.recv_timeout(Duration::from_millis(ms as u64)) {
        Ok(v) => {
            unsafe { *out_val = v };
            1
        }
        Err(_) => 0,
    }
}

/// Offloads a CPU-bound computation onto a dedicated OS worker thread and joins its result.
#[unsafe(no_mangle)]
pub extern "C" fn gob_async_offload(body_fn: usize, env: usize) -> i64 {
    let handle = thread::spawn(move || unsafe {
        let f: extern "C" fn(usize) -> i64 = std::mem::transmute(body_fn);
        f(env)
    });
    handle.join().unwrap_or(0)
}

// ============================================================================
// C ABI FFI Helpers (`std.ffi`)
// ============================================================================

/// Allocates a NUL-terminated C string from a Gobln `String` (freed via `gob_ffi_free_cstr`).
#[unsafe(no_mangle)]
pub extern "C" fn gob_ffi_str_to_cstr(s: *const u8) -> *mut u8 {
    let bytes = unsafe { str_slice(s) };
    let total = bytes.len() + 1;
    let layout = Layout::from_size_align(META_HDR + total, 16).expect("valid cstr layout");
    let raw = unsafe { alloc(layout) };
    if raw.is_null() {
        std::process::abort();
    }
    unsafe {
        *(raw as *mut usize) = META_HDR + total;
        let out = raw.add(META_HDR);
        if !bytes.is_empty() {
            ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
        }
        *out.add(bytes.len()) = 0;
        out
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_ffi_free_cstr(p: *mut u8) {
    if p.is_null() {
        return;
    }
    unsafe {
        let raw = p.sub(META_HDR);
        let total = *(raw as *const usize);
        let layout = Layout::from_size_align(total, 16).expect("valid cstr free layout");
        dealloc(raw, layout);
    }
}

/// Allocates an FBIP RC-managed C handle `[rc=1, 0, raw_ptr, free_fn]`.
/// When its RC reaches 0, `gob_rc_dec(ptr, 6)` invokes `free_fn(raw_ptr)` automatically.
#[unsafe(no_mangle)]
pub extern "C" fn gob_ffi_manage(raw_ptr: *mut u8, free_fn: usize) -> *mut u8 {
    let p = gob_alloc(32);
    unsafe {
        *(p as *mut i64) = 1;
        *(p.add(8) as *mut i64) = 0;
        *(p.add(16) as *mut *mut u8) = raw_ptr;
        *(p.add(24) as *mut usize) = free_fn;
    }
    p
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_ffi_managed_raw(managed: *const u8) -> *mut u8 {
    if managed.is_null() {
        ptr::null_mut()
    } else {
        unsafe { *(managed.add(16) as *const *mut u8) }
    }
}

// ============================================================================
// Floating-Point Math Helpers (`std.math`)
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn gob_math_cbrt(x: f64) -> f64 {
    x.cbrt()
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_math_hypot(x: f64, y: f64) -> f64 {
    x.hypot(y)
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_math_ln(x: f64) -> f64 {
    x.ln()
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_math_log2(x: f64) -> f64 {
    x.log2()
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_math_log10(x: f64) -> f64 {
    x.log10()
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_math_exp(x: f64) -> f64 {
    x.exp()
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_math_sin(x: f64) -> f64 {
    x.sin()
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_math_cos(x: f64) -> f64 {
    x.cos()
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_math_tan(x: f64) -> f64 {
    x.tan()
}

#[unsafe(no_mangle)]
pub extern "C" fn gob_math_atan2(y: f64, x: f64) -> f64 {
    y.atan2(x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    // Serialize unit tests that assert exact deltas on process-global `LIVE_ALLOCS`.
    static LIVE_ALLOCS_GUARD: AtomicBool = AtomicBool::new(false);

    struct LiveAllocsLock;

    impl LiveAllocsLock {
        fn acquire() -> Self {
            while LIVE_ALLOCS_GUARD
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                std::thread::yield_now();
            }
            Self
        }
    }

    impl Drop for LiveAllocsLock {
        fn drop(&mut self) {
            LIVE_ALLOCS_GUARD.store(false, Ordering::Release);
        }
    }

    fn pattern(es: usize, seed: u8) -> Vec<u8> {
        (0..es)
            .map(|i| seed.wrapping_mul(31).wrapping_add(i as u8))
            .collect()
    }

    #[test]
    fn pod_vec_byte_stride_helpers_and_cow_zero_leak() {
        let _lock = LiveAllocsLock::acquire();
        assert_eq!(
            gob_alloc_telemetry_enabled(),
            1,
            "unit tests must run with telemetry active"
        );
        let before = gob_get_live_allocs();

        for es in [4usize, 8, 12, 24, 56, 128] {
            let mut v = gob_vec_new(es as i64, 1);
            unsafe {
                assert!(!vec_elem_has_rc((*(v as *const GobVec)).elem_size));
                assert_eq!(vec_elem_size((*(v as *const GobVec)).elem_size), es);
            }

            // Push 10 elements to trigger multiple grows (cap 1 -> 2 -> 4 -> 8 -> 16).
            for k in 0..10u8 {
                let p = pattern(es, k + 1);
                v = gob_vec_push_bytes(v, p.as_ptr());
            }
            assert_eq!(gob_vec_len(v), 10);

            // Overlap-safe push aliasing an element inside `v.data` (force grow to 16 -> 32!).
            let mut alias_v = gob_vec_new(es as i64, 2);
            alias_v = gob_vec_push_bytes(alias_v, pattern(es, 7).as_ptr());
            alias_v = gob_vec_push_bytes(alias_v, pattern(es, 9).as_ptr());
            let src_inside = unsafe { (*(alias_v as *const GobVec)).data };
            alias_v = gob_vec_push_bytes(alias_v, src_inside);
            let mut out = vec![0u8; es];
            gob_vec_get_bytes(alias_v, 2, out.as_mut_ptr());
            assert_eq!(out, pattern(es, 7), "alias push across grow es={es}");
            gob_rc_dec(alias_v, 1);

            // Overlap-safe set (elem[0] -> elem[3], plus self-set elem[2] -> elem[2]).
            let p0 = unsafe { (*(v as *const GobVec)).data };
            v = gob_vec_set_bytes(v, 3, p0);
            gob_vec_get_bytes(v, 3, out.as_mut_ptr());
            assert_eq!(out, pattern(es, 1), "alias set es={es}");
            let p2 = unsafe { (*(v as *const GobVec)).data.add(2 * es) };
            v = gob_vec_set_bytes(v, 2, p2);
            gob_vec_get_bytes(v, 2, out.as_mut_ptr());
            assert_eq!(out, pattern(es, 3), "self-set es={es}");

            // Swap (normal + self-swap i == j).
            v = gob_vec_swap(v, 1, 8);
            gob_vec_get_bytes(v, 1, out.as_mut_ptr());
            assert_eq!(out, pattern(es, 9), "swap es={es}");
            gob_vec_get_bytes(v, 8, out.as_mut_ptr());
            assert_eq!(out, pattern(es, 2), "swap es={es}");
            let same_ptr = gob_vec_swap(v, 4, 4);
            assert_eq!(same_ptr, v);

            // CoW clone checks on set/swap/reverse/pop (`rc == 2`).
            gob_rc_inc(v);
            let v_clone = gob_vec_reverse(v);
            assert_ne!(v_clone, v, "reverse must CoW when rc > 1");
            unsafe {
                assert!(!vec_elem_has_rc((*(v_clone as *const GobVec)).elem_size));
            }
            // Original untouched: elem[0] is still pattern(1), elem[9] is pattern(10).
            gob_vec_get_bytes(v, 0, out.as_mut_ptr());
            assert_eq!(out, pattern(es, 1));
            gob_vec_get_bytes(v_clone, 0, out.as_mut_ptr());
            assert_eq!(out, pattern(es, 10));

            // Pop on odd/even & empty.
            let mut has = 0i32;
            let mut vc = v_clone;
            vc = gob_vec_pop_bytes(vc, out.as_mut_ptr(), &mut has);
            assert_eq!(has, 1);
            assert_eq!(out, pattern(es, 1));
            assert_eq!(gob_vec_len(vc), 9);

            // Append onto original.
            let v2 = gob_vec_append(v, vc, 0);
            assert_eq!(gob_vec_len(v2), 19);

            // Empty pop & len 0/1 reverse.
            let mut empty = gob_vec_new(es as i64, 0);
            empty = gob_vec_pop_bytes(empty, out.as_mut_ptr(), &mut has);
            assert_eq!(has, 0);
            empty = gob_vec_reverse(empty);
            empty = gob_vec_push_bytes(empty, pattern(es, 42).as_ptr());
            empty = gob_vec_reverse(empty);
            gob_vec_get_bytes(empty, 0, out.as_mut_ptr());
            assert_eq!(out, pattern(es, 42));

            gob_rc_dec(empty, 1);
            gob_rc_dec(v2, 1);
        }

        let after = gob_get_live_allocs();
        assert_eq!(
            after - before,
            0,
            "byte-stride Vec helpers leaked {} allocations",
            after - before
        );
    }

    #[test]
    fn fs_read_uses_elem_size_1_u8_bytes_and_zero_leaks() {
        let _lock = LiveAllocsLock::acquire();
        let before = gob_get_live_allocs();

        let base = std::env::temp_dir().join(format!("gobln_rt_fs_read_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create temp dir");
        let data_path = base.join("data.bin");
        let empty_path = base.join("empty.bin");
        let payload: Vec<u8> = vec![0x00, 0x01, 0x2A, 0x7F, 0x80, 0xFE, 0xFF];
        std::fs::write(&data_path, &payload).expect("write data");
        std::fs::write(&empty_path, []).expect("write empty");

        let p_data = alloc_string_from_bytes(data_path.to_str().unwrap().as_bytes());
        let p_empty = alloc_string_from_bytes(empty_path.to_str().unwrap().as_bytes());

        unsafe {
            // Non-empty file: elem_size == 1, data_ptr holds packed u8 bytes.
            let mut out = ptr::null_mut();
            let mut kind = -1i32;
            assert_eq!(gob_fs_read(p_data, &mut out, &mut kind), 0);
            let gv = out as *const GobVec;
            assert_eq!(vec_elem_size((*gv).elem_size), 1);
            assert_eq!((*gv).len, payload.len() as i64);
            let dp = gob_vec_data_ptr(out) as *const u8;
            assert!(!dp.is_null());
            assert_eq!(std::slice::from_raw_parts(dp, payload.len()), payload.as_slice());

            // Append compatibility with es=1 Vec[u8].
            let tail = vec_u8_from_bytes(&[10, 20]);
            let appended = gob_vec_append(out, tail, 0);
            assert_eq!(gob_vec_len(appended), (payload.len() + 2) as i64);
            assert_eq!(gob_vec_get_raw(appended, payload.len() as i64), 10);
            assert_eq!(gob_vec_get_raw(appended, payload.len() as i64 + 1), 20);
            gob_rc_dec(appended, 1);

            // Empty file: Ok with len == 0, cap == 0, elem_size == 1, data == null.
            let mut empty_out = ptr::null_mut();
            let mut empty_kind = -1i32;
            assert_eq!(gob_fs_read(p_empty, &mut empty_out, &mut empty_kind), 0);
            let egv = empty_out as *const GobVec;
            assert_eq!(vec_elem_size((*egv).elem_size), 1);
            assert_eq!((*egv).len, 0);
            assert_eq!((*egv).cap, 0);
            assert!(gob_vec_data_ptr(empty_out).is_null());
            gob_rc_dec(empty_out, 1);

            gob_rc_dec(p_data, 3);
            gob_rc_dec(p_empty, 3);
        }

        let _ = std::fs::remove_dir_all(&base);
        let after = gob_get_live_allocs();
        assert_eq!(
            after - before,
            0,
            "gob_fs_read leaked {} allocations",
            after - before
        );
    }

    #[test]
    fn format_fixed_matches_rust_display_across_edge_cases() {
        let _lock = LiveAllocsLock::acquire();
        let before = gob_get_live_allocs();
        let vals: &[f64] = &[
            0.0,
            -0.0,
            -0.0001,
            f64::NAN,
            -f64::NAN,
            f64::from_bits(0xfff8_0000_0000_1234),
            f64::INFINITY,
            f64::NEG_INFINITY,
            3.14,
            -0.4,
            -0.5,
            0.5,
            1.5,
            2.5,
            -1.5,
            -2.5,
            0.15,
            1.005,
            9.999,
            99.999,
            0.009,
            1e308,
            f64::MAX,
            f64::MIN,
            f64::MIN_POSITIVE,
            f64::from_bits(1),                     // 5e-324
            f64::from_bits(0x000f_ffff_ffff_ffff), // largest subnormal
            (0.1f32) as f64,
            0.1f64,
            (-0.0f32) as f64,
            -0.1690751642,
            -0.1690599071,
            // Values exercising k = 1, 32, 33, 52, 53, 64, 1074
            1.5, // k=51
            1.0 + f64::EPSILON,
            f64::from_bits((1023 - 32) << 52 | 1), // k=84
            f64::from_bits((1023 + 20) << 52 | 1), // k=32 (exact boundary: top_bits == 32!)
            f64::from_bits((1023 + 19) << 52 | 1), // k=33 (exact boundary: top_bits == 1!)
            f64::from_bits((1023 + 51) << 52 | 1), // k=1
        ];
        let digits_list: &[usize] = &[0, 1, 2, 6, 9, 10, 16, 32, 52, 323, 324, 1024];

        for &v in vals {
            for &d in digits_list {
                let ptr = gob_str_format_fixed_f64(v, d as i64);
                let got = unsafe {
                    std::str::from_utf8(str_slice(ptr))
                        .expect("valid utf8")
                        .to_string()
                };
                gob_rc_dec(ptr, 3);
                let expected = format!("{v:.d$}");
                assert_eq!(
                    got,
                    expected,
                    "mismatch for v={v:?} (bits={:#x}) d={d}",
                    v.to_bits()
                );
            }
        }
        let after = gob_get_live_allocs();
        assert_eq!(
            after - before,
            0,
            "format_fixed leaked {} allocations",
            after - before
        );
    }

    fn format_f64_shortest(val: f64) -> String {
        let mut out = [0u8; 2 + 315 + 1 + 400];
        std::str::from_utf8(format_f64_shortest_into(val, &mut out))
            .expect("valid utf8")
            .to_string()
    }

    #[test]
    fn str_from_f64_dragon4_specials_boundaries_and_midpoint_ties() {
        // Specials & NaN payloads
        assert_eq!(format_f64_shortest(0.0), "0.0");
        assert_eq!(format_f64_shortest(-0.0), "-0.0");
        assert_eq!(format_f64_shortest(f64::INFINITY), "inf");
        assert_eq!(format_f64_shortest(f64::NEG_INFINITY), "-inf");
        for nan_bits in [
            0x7ff8_0000_0000_0000u64,
            0xfff8_0000_0000_0000u64,
            0xfff8_0000_0000_0001u64,
            0x7ff0_0000_0000_0001u64,
            0xfff0_0000_0000_0001u64,
            0x7fff_ffff_ffff_ffffu64,
            0xffff_ffff_ffff_ffffu64,
        ] {
            assert_eq!(
                format_f64_shortest(f64::from_bits(nan_bits)),
                "NaN",
                "nan_bits={nan_bits:#x}"
            );
        }

        // Subnormals, extremes, f32-widened, carries, top_bits == 32 & unequal margins
        assert_eq!(
            format_f64_shortest(f64::from_bits(1)),
            format!("{}", 5e-324f64)
        );
        assert_eq!(
            format_f64_shortest(f64::MIN_POSITIVE),
            format!("{}", f64::MIN_POSITIVE)
        );
        assert_eq!(format_f64_shortest(1e308), format!("{:.1}", 1e308f64));
        assert_eq!(format_f64_shortest(f64::MAX), format!("{:.1}", f64::MAX));
        assert_eq!(format_f64_shortest((0.1f32) as f64), "0.10000000149011612");
        assert_eq!(
            format_f64_shortest(0.9999999999999999),
            "0.9999999999999999"
        );
        assert_eq!(format_f64_shortest(99.99999999999999), "99.99999999999999");
        assert_eq!(
            format_f64_shortest(f64::from_bits((1023 + 20) << 52)),
            format!("{:.1}", f64::from_bits((1023 + 20) << 52))
        );
        assert_eq!(
            format_f64_shortest(f64::from_bits(((1023 + 20) << 52) | 1)),
            format!("{}", f64::from_bits(((1023 + 20) << 52) | 1))
        );

        // Exact midpoint ties: round-half-to-even (matching Core Wasm Dragon4 & Python dtoa)
        for (bits, expected) in [
            (0x4310_0000_0000_0001u64, "1125899906842624.2"),
            (0xc310_0000_0000_0001u64, "-1125899906842624.2"),
            (0x430c_6bf5_2634_0002u64, "1000000000000000.2"),
            (0xc30c_6bf5_2634_0002u64, "-1000000000000000.2"),
            (0xc087_1b72_a000_0000u64, "-739.4309692382812"),
            (0x4087_1b72_a000_0000u64, "739.4309692382812"),
            (0xc2e9_66ae_8e3b_f994u64, "-223430447325132.62"),
            (0x42a0_3e7a_49ac_aaa0u64, "8930262832725.312"),
            (0xc2d0_0000_0000_0008u64, "-70368744177664.12"),
        ] {
            assert_eq!(
                format_f64_shortest(f64::from_bits(bits)),
                expected,
                "bits={bits:#x}"
            );
        }

        // C ABI & zero leak delta
        let _lock = LiveAllocsLock::acquire();
        let before = gob_get_live_allocs();
        let ptr = gob_str_from_f64(f64::from_bits(0x4310_0000_0000_0001));
        let got = unsafe {
            std::str::from_utf8(str_slice(ptr))
                .expect("valid utf8")
                .to_string()
        };
        gob_rc_dec(ptr, 3);
        assert_eq!(got, "1125899906842624.2");
        assert_eq!(gob_get_live_allocs() - before, 0);
    }

    #[test]
    fn alloc_uninit_realloc_free_and_alignment() {
        let _lock = LiveAllocsLock::acquire();
        assert_eq!(
            gob_alloc_telemetry_enabled(),
            1,
            "unit tests must run with telemetry active"
        );
        let before = gob_get_live_allocs();
        let count_before = gob_get_alloc_count();

        // Freeing null must be a safe no-op with zero telemetry delta.
        gob_free(ptr::null_mut());
        assert_eq!(gob_get_live_allocs() - before, 0);

        // Zero-filled alloc (including size == 0 floored to 16 B) and 16-byte alignment.
        for sz in [0usize, 1, 16, 24, 32, 48, 128] {
            let p = gob_alloc(sz);
            assert!(!p.is_null());
            assert_eq!(
                p as usize % 16,
                0,
                "gob_alloc({sz}) must be 16-byte aligned"
            );
            let check_len = sz.max(16);
            let slice = unsafe { std::slice::from_raw_parts(p, check_len) };
            assert!(
                slice.iter().all(|&b| b == 0),
                "gob_alloc({sz}) must be zero-initialized"
            );
            gob_free(p);
        }

        // Uninit alloc -> write -> grow -> shrink -> free preserving prefix bytes.
        let p0 = gob_alloc_uninit(24);
        assert!(!p0.is_null());
        assert_eq!(p0 as usize % 16, 0);
        unsafe {
            for i in 0..24u8 {
                *p0.add(i as usize) = i.wrapping_mul(7).wrapping_add(3);
            }
            let p1 = gob_realloc_raw(p0, 96);
            assert!(!p1.is_null());
            assert_eq!(p1 as usize % 16, 0);
            for i in 0..24u8 {
                assert_eq!(*p1.add(i as usize), i.wrapping_mul(7).wrapping_add(3));
            }
            for i in 24..96u8 {
                *p1.add(i as usize) = i ^ 0xA5;
            }
            let p2 = gob_realloc_raw(p1, 32);
            assert!(!p2.is_null());
            assert_eq!(p2 as usize % 16, 0);
            for i in 0..24u8 {
                assert_eq!(*p2.add(i as usize), i.wrapping_mul(7).wrapping_add(3));
            }
            for i in 24..32u8 {
                assert_eq!(*p2.add(i as usize), i ^ 0xA5);
            }
            gob_free(p2);

            // realloc(null, sz) delegates to gob_alloc(sz).
            let p3 = gob_realloc_raw(ptr::null_mut(), 32);
            assert!(!p3.is_null());
            assert_eq!(p3 as usize % 16, 0);
            assert!(std::slice::from_raw_parts(p3, 32).iter().all(|&b| b == 0));
            gob_free(p3);
        }

        assert_eq!(gob_get_alloc_count() - count_before, 9);
        assert_eq!(gob_get_live_allocs() - before, 0);
    }

    #[test]
    fn deque_get_raw_traps_on_oob_and_negative_index() {
        if std::env::var_os("GOBLN_SUBPROC_DEQUE_OOB").is_some() {
            let d = gob_deque_new(8);
            let _ = gob_deque_get_raw(d, 0);
            return;
        }
        let exe = std::env::current_exe().expect("current_exe");
        let out = std::process::Command::new(exe)
            .args(["--exact", "tests::deque_get_raw_traps_on_oob_and_negative_index"])
            .env("GOBLN_SUBPROC_DEQUE_OOB", "1")
            .output()
            .expect("spawn subprocess");
        assert_eq!(
            out.status.code(),
            Some(102),
            "expected gob_contract_trap exit 102, got {:?}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("index out of bounds"),
            "missing trap message in stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn soa_vec_columns_are_32b_aligned_across_growths_and_swap_remove_works() {
        let _lock = LiveAllocsLock::acquire();
        let before = gob_get_live_allocs();
        let sizes: [i64; 2] = [4, 4];
        let mut s = gob_soa_new(2, sizes.as_ptr());
        assert_eq!(gob_soa_len(s), 0);
        // Push 9 elements to force several growths (cap 4 -> 8 -> 16).
        for k in 0..9i64 {
            let vals: [i64; 2] = [k * 10, k * 10 + 1];
            s = gob_soa_push_value(s, vals.as_ptr());
            for c in 0..2i64 {
                let p = gob_soa_col_ptr(s, c);
                assert!(!p.is_null(), "column {c} pointer must be non-null");
                assert_eq!(
                    p as usize % 32,
                    0,
                    "column {c} buffer must be 32-byte aligned after push {k}"
                );
            }
        }
        assert_eq!(gob_soa_len(s), 9);
        assert_eq!(gob_soa_col_get(s, 0, 8), 80);
        assert_eq!(gob_soa_col_get(s, 1, 8), 81);
        // swap_remove(1) moves the last element into slot 1 and shortens len.
        s = gob_soa_swap_remove(s, 1);
        assert_eq!(gob_soa_len(s), 8);
        assert_eq!(gob_soa_col_get(s, 0, 1), 80);
        assert_eq!(gob_soa_col_get(s, 1, 1), 81);
        // Column write parity.
        s = gob_soa_col_set(s, 1, 0, 99);
        assert_eq!(gob_soa_col_get(s, 1, 0), 99);
        gob_rc_dec(s, 13);
        assert_eq!(
            gob_get_live_allocs() - before,
            0,
            "soa vec leaked {} allocations",
            gob_get_live_allocs() - before
        );
    }

    #[test]
    fn soa_vec_swap_remove_traps_on_oob() {
        if std::env::var_os("GOBLN_SUBPROC_SOA_OOB").is_some() {
            let sizes: [i64; 1] = [4];
            let s = gob_soa_new(1, sizes.as_ptr());
            let _ = gob_soa_swap_remove(s, 0);
            return;
        }
        let exe = std::env::current_exe().expect("current_exe");
        let out = std::process::Command::new(exe)
            .args(["--exact", "tests::soa_vec_swap_remove_traps_on_oob"])
            .env("GOBLN_SUBPROC_SOA_OOB", "1")
            .output()
            .expect("spawn subprocess");
        assert_eq!(
            out.status.code(),
            Some(102),
            "expected gob_contract_trap exit 102, got {:?}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn soa_vec_with_capacity_preallocates_aligned_columns_without_realloc() {
        let _lock = LiveAllocsLock::acquire();
        let before = gob_get_live_allocs();
        let sizes: [i64; 2] = [4, 4];

        // cap = 0 behaves like gob_soa_new (empty header, null columns).
        let z = gob_soa_with_capacity(2, sizes.as_ptr(), 0);
        assert_eq!(gob_soa_len(z), 0);
        assert!(gob_soa_col_ptr(z, 0).is_null());
        assert!(gob_soa_col_ptr(z, 1).is_null());
        gob_rc_dec(z, 13);

        // cap = 1024: len = 0, cap = 1024, 32-byte aligned columns, no realloc up to cap.
        let mut s = gob_soa_with_capacity(2, sizes.as_ptr(), 1024);
        assert_eq!(gob_soa_len(s), 0);
        assert_eq!(unsafe { *((s.add(16)) as *const i64) }, 1024);
        let p0 = gob_soa_col_ptr(s, 0);
        let p1 = gob_soa_col_ptr(s, 1);
        assert_eq!(p0 as usize % 32, 0, "column 0 must be 32-byte aligned");
        assert_eq!(p1 as usize % 32, 0, "column 1 must be 32-byte aligned");
        assert!(!p0.is_null() && !p1.is_null());
        for k in 0..1024i64 {
            let vals: [i64; 2] = [k * 3, k * 3 + 1];
            s = gob_soa_push_value(s, vals.as_ptr());
        }
        assert_eq!(gob_soa_len(s), 1024);
        assert_eq!(
            gob_soa_col_ptr(s, 0),
            p0,
            "pushing up to cap must not reallocate column 0"
        );
        assert_eq!(
            gob_soa_col_ptr(s, 1),
            p1,
            "pushing up to cap must not reallocate column 1"
        );
        assert_eq!(gob_soa_col_get(s, 0, 1023), 1023 * 3);
        assert_eq!(gob_soa_col_get(s, 1, 1023), 1023 * 3 + 1);
        gob_rc_dec(s, 13);
        assert_eq!(
            gob_get_live_allocs() - before,
            0,
            "soa vec with_capacity leaked {} allocations",
            gob_get_live_allocs() - before
        );
    }
}
