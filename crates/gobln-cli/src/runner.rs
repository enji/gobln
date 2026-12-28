use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::process::Command;
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fmt, fs};

use anyhow::{Result, bail};
use gobln_ir::{lower_program, lower_program_for_tests};
use gobln_rt_regex::{
    Regex, compile_regex, regex_captures_all_flat, regex_captures_flat, regex_escape,
    regex_find_all_pairs, regex_split,
};
use gobln_syntax::stdlib::stdlib_module_path_for_file;
use gobln_syntax::{Diagnostic, parse_source, parse_stdlib_source};
use gobln_typeck::check_program;
use gobln_wasm::emit_wasm;
use wasmtime::error::Context as _;
use wasmtime::{Caller, Config, Engine, Linker, Module, Precompiled, Store, WasmBacktraceDetails};

use crate::config::Target;

static MONOTONIC_EPOCH: OnceLock<Instant> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct TestCaseOutcome {
    pub file: String,
    pub name: String,
    pub passed: bool,
    pub error: Option<String>,
}

#[derive(Debug)]
struct ProcExit(i32);

impl fmt::Display for ProcExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}

impl std::error::Error for ProcExit {}

struct WasiState {
    /// When `Some`, captures WASI fd_write output instead of writing directly to process stdout/stderr.
    captured_stderr: Option<Vec<u8>>,
    captured_stdout: Option<Vec<u8>>,
    /// WASI Preview 1 command-line arguments (`argv[0..argc]`).
    args: Vec<String>,
    /// Per-instance host handle table for compiled `std::regex::Regex` values.
    /// Handle ID `0` is reserved invalid; IDs advance monotonically without reuse.
    regex_handles: HashMap<u32, Regex>,
    next_regex_id: u32,
    /// Per-instance host handle table for active `Shell::stream` subprocesses.
    /// Handle ID `0` is reserved invalid; `Drop` kills/waits any surviving child.
    shell_handles: HashMap<u32, WasiShellStream>,
    next_shell_id: u32,
}

enum WasiShellMsg {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    PipeErr(i32, String),
    PipeEof,
}

struct WasiShellStream {
    child: std::process::Child,
    rx: Option<mpsc::Receiver<WasiShellMsg>>,
    readers: Vec<std::thread::JoinHandle<()>>,
    stdin_writer: Option<std::thread::JoinHandle<()>>,
    open_pipes: u8,
}

impl WasiShellStream {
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

impl Drop for WasiState {
    fn drop(&mut self) {
        for (_, stream) in self.shell_handles.drain() {
            stream.stop_and_reap();
        }
    }
}

impl Default for WasiState {
    fn default() -> Self {
        Self {
            captured_stderr: None,
            captured_stdout: None,
            args: Vec::new(),
            regex_handles: HashMap::new(),
            next_regex_id: 1,
            shell_handles: HashMap::new(),
            next_shell_id: 1,
        }
    }
}

impl WasiState {
    fn insert_shell_stream(&mut self, s: WasiShellStream) -> Result<u32, wasmtime::Error> {
        let id = self.next_shell_id;
        let next = id
            .checked_add(1)
            .ok_or_else(|| wasmtime::Error::msg("shell stream handle table exhausted"))?;
        self.next_shell_id = next;
        self.shell_handles.insert(id, s);
        Ok(id)
    }

    fn stop_shell_stream(&mut self, handle: i64) {
        if let Ok(id) = u32::try_from(handle)
            && id > 0
            && let Some(s) = self.shell_handles.remove(&id)
        {
            s.stop_and_reap();
        }
    }
    fn insert_regex(&mut self, re: Regex) -> Result<u32, wasmtime::Error> {
        let id = self.next_regex_id;
        let next = id
            .checked_add(1)
            .ok_or_else(|| wasmtime::Error::msg("regex handle table exhausted"))?;
        self.next_regex_id = next;
        self.regex_handles.insert(id, re);
        Ok(id)
    }

    fn get_regex(&self, handle: i32) -> Result<&Regex, wasmtime::Error> {
        if handle <= 0 {
            return Err(wasmtime::Error::msg(format!(
                "invalid regex handle `{handle}`"
            )));
        }
        self.regex_handles
            .get(&(handle as u32))
            .ok_or_else(|| wasmtime::Error::msg(format!("unknown or dropped regex handle `{handle}`")))
    }

    fn drop_regex(&mut self, handle: i32) {
        if handle > 0 {
            self.regex_handles.remove(&(handle as u32));
        }
    }

    #[cfg(test)]
    pub(crate) fn live_regex_handles(&self) -> usize {
        self.regex_handles.len()
    }
}

pub(crate) const WASI_ABI_TAG: &[u8] = b"wasi-abi-v4";

/// Content-based classification of an input artifact passed to `gob run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactKind {
    Wasm,
    PrecompiledModule,
    PrecompiledComponent,
    NotWasm,
}

/// Classifies raw input bytes by magic header (never trusting file extension alone).
pub fn detect_artifact_kind(bytes: &[u8]) -> ArtifactKind {
    if bytes.starts_with(b"\0asm\x01\x00\x00\x00") {
        return ArtifactKind::Wasm;
    }
    match Engine::detect_precompiled(bytes) {
        Some(Precompiled::Module) => ArtifactKind::PrecompiledModule,
        Some(Precompiled::Component) => ArtifactKind::PrecompiledComponent,
        None => ArtifactKind::NotWasm,
    }
}

fn read_leb_u32(bytes: &[u8], pos: &mut usize) -> Option<u32> {
    let mut result = 0u32;
    let mut shift = 0u32;
    loop {
        let &b = bytes.get(*pos)?;
        *pos += 1;
        let low = u32::from(b & 0x7f);
        if shift >= 32 || (shift == 28 && low > 0x0f) {
            return None;
        }
        result |= low << shift;
        if b & 0x80 == 0 {
            return Some(result);
        }
        shift += 7;
    }
}

/// Scans a Core Wasm binary for the first custom section matching `target_name`.
fn find_wasm_custom_section<'a>(bytes: &'a [u8], target_name: &str) -> Option<&'a [u8]> {
    if !bytes.starts_with(b"\0asm\x01\x00\x00\x00") {
        return None;
    }
    let mut pos = 8usize;
    while pos < bytes.len() {
        let section_id = *bytes.get(pos)?;
        pos += 1;
        let section_size = read_leb_u32(bytes, &mut pos)? as usize;
        let section_end = pos.checked_add(section_size)?;
        let payload = bytes.get(pos..section_end)?;
        if section_id == 0 {
            let mut inner = 0usize;
            let name_len = read_leb_u32(payload, &mut inner)? as usize;
            let name_end = inner.checked_add(name_len)?;
            let name = payload.get(inner..name_end)?;
            if name == target_name.as_bytes() {
                return payload.get(name_end..);
            }
        }
        pos = section_end;
    }
    None
}

/// Deterministic 128-bit FNV-1a hash of `(target, source)` for fast `gob run` caching.
pub fn source_cache_key(target: Target, source: &str) -> String {
    const FNV_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const FNV_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = FNV_OFFSET;
    for &b in WASI_ABI_TAG {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash ^= 0xff;
    hash = hash.wrapping_mul(FNV_PRIME);
    for &b in target.as_str().as_bytes() {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash ^= 0xff;
    hash = hash.wrapping_mul(FNV_PRIME);
    for &b in source.as_bytes() {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    format!("{hash:032x}")
}

/// Writes `bytes` to `path` with owner-only (`0600`) permissions on Unix (even under `umask 0000`).
pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)?;
        drop(f);
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes)
    }
}

/// Compiles `.gob` source in-memory to `.wasm`, optionally using a source-hash disk cache.
pub fn compile_cached(
    file_name: &str,
    source: &str,
    target: Target,
    cache_dir: Option<&Path>,
) -> Result<Vec<u8>, Vec<Diagnostic>> {
    let cache_file =
        cache_dir.map(|dir| dir.join(format!("{}.wasm", source_cache_key(target, source))));
    if let Some(ref path) = cache_file
        && let Ok(bytes) = fs::read(path)
    {
        return Ok(bytes);
    }

    let ast = parse_source(file_name, source)?;
    let typed = check_program(file_name, source, &ast)?;
    let ir = lower_program(&typed);
    let wasm = emit_wasm(&ir);

    if let Some(ref path) = cache_file {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = write_private_file(path, &wasm);
    }
    Ok(wasm)
}

fn read_guest_bytes(
    caller: &mut Caller<'_, WasiState>,
    ptr: i32,
    len: i32,
) -> Result<Vec<u8>, wasmtime::Error> {
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `memory` export"))?;
    let start = ptr as usize;
    let end = start + (len.max(0) as usize);
    let data = mem.data(&caller);
    if end > data.len() {
        return Err(wasmtime::Error::msg("guest pointer out of bounds"));
    }
    Ok(data[start..end].to_vec())
}

fn read_guest_gobln_string(data: &[u8], s_ptr: i32) -> Result<String, wasmtime::Error> {
    let p = s_ptr as usize;
    if p + 8 > data.len() {
        return Err(wasmtime::Error::msg("string header out of bounds"));
    }
    let rc = i32::from_le_bytes(data[p..p + 4].try_into().unwrap());
    let len = i32::from_le_bytes(data[p + 4..p + 8].try_into().unwrap()).max(0) as usize;
    let data_ptr = if rc < 0 {
        p + 8
    } else {
        if p + 16 > data.len() {
            return Err(wasmtime::Error::msg("dynamic string header out of bounds"));
        }
        i32::from_le_bytes(data[p + 12..p + 16].try_into().unwrap()) as usize
    };
    if data_ptr + len > data.len() {
        return Err(wasmtime::Error::msg("string bytes out of bounds"));
    }
    Ok(String::from_utf8_lossy(&data[data_ptr..data_ptr + len]).into_owned())
}

fn read_guest_utf8_strict(
    caller: &mut Caller<'_, WasiState>,
    ptr: i32,
    len: i32,
) -> Result<String, wasmtime::Error> {
    if ptr < 0 || len < 0 {
        return Err(wasmtime::Error::msg(format!(
            "regex guest pointer/length negative (ptr={ptr}, len={len})"
        )));
    }
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `memory` export"))?;
    let start = ptr as usize;
    let byte_len = len as usize;
    let end = start
        .checked_add(byte_len)
        .ok_or_else(|| wasmtime::Error::msg("regex guest pointer range overflow"))?;
    let data = mem.data(&caller);
    if end > data.len() {
        return Err(wasmtime::Error::msg("regex guest pointer out of bounds"));
    }
    let s = std::str::from_utf8(&data[start..end])
        .map_err(|e| wasmtime::Error::msg(format!("invalid UTF-8 in regex guest string: {e}")))?;
    Ok(s.to_owned())
}

fn write_guest_i32_checked(
    caller: &mut Caller<'_, WasiState>,
    ptr: i32,
    val: i32,
) -> Result<(), wasmtime::Error> {
    if ptr < 0 {
        return Err(wasmtime::Error::msg("write_guest_i32 negative pointer"));
    }
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `memory` export"))?;
    let p = ptr as usize;
    let end = p
        .checked_add(4)
        .ok_or_else(|| wasmtime::Error::msg("write_guest_i32 pointer overflow"))?;
    let data = mem.data_mut(caller);
    if end > data.len() {
        return Err(wasmtime::Error::msg("write_guest_i32 out of bounds"));
    }
    data[p..end].copy_from_slice(&val.to_le_bytes());
    Ok(())
}

fn write_guest_i64_checked(
    caller: &mut Caller<'_, WasiState>,
    ptr: i32,
    val: i64,
) -> Result<(), wasmtime::Error> {
    if ptr < 0 {
        return Err(wasmtime::Error::msg("write_guest_i64 negative pointer"));
    }
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `memory` export"))?;
    let p = ptr as usize;
    let end = p
        .checked_add(8)
        .ok_or_else(|| wasmtime::Error::msg("write_guest_i64 pointer overflow"))?;
    let data = mem.data_mut(caller);
    if end > data.len() {
        return Err(wasmtime::Error::msg("write_guest_i64 out of bounds"));
    }
    data[p..end].copy_from_slice(&val.to_le_bytes());
    Ok(())
}

fn alloc_guest_i64_vec(
    caller: &mut Caller<'_, WasiState>,
    elems: &[i64],
) -> Result<i32, wasmtime::Error> {
    let alloc_fn = caller
        .get_export("__gob_alloc")
        .and_then(|e| e.into_func())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `__gob_alloc` export"))?
        .typed::<i32, i32>(&caller)?;

    let len = i32::try_from(elems.len())
        .map_err(|_| wasmtime::Error::msg("regex result vector length overflow"))?;
    let byte_len = len
        .checked_mul(8)
        .ok_or_else(|| wasmtime::Error::msg("regex result vector byte size overflow"))?;
    let hdr_ptr = alloc_fn.call(&mut *caller, 24)?;
    let data_ptr = if elems.is_empty() {
        0
    } else {
        alloc_fn.call(&mut *caller, byte_len)?
    };

    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `memory` export"))?;
    let mem_data = mem.data_mut(caller);
    let hp = hdr_ptr as usize;
    mem_data[hp..hp + 4].copy_from_slice(&1i32.to_le_bytes());
    mem_data[hp + 4..hp + 8].copy_from_slice(&len.to_le_bytes());
    mem_data[hp + 8..hp + 12].copy_from_slice(&len.to_le_bytes());
    mem_data[hp + 12..hp + 16].copy_from_slice(&8i32.to_le_bytes());
    mem_data[hp + 16..hp + 20].copy_from_slice(&data_ptr.to_le_bytes());
    mem_data[hp + 20..hp + 24].copy_from_slice(&0i32.to_le_bytes());
    if !elems.is_empty() {
        let dp = data_ptr as usize;
        let end = dp
            .checked_add(byte_len as usize)
            .filter(|&e| e <= mem_data.len())
            .ok_or_else(|| wasmtime::Error::msg("regex result vector buffer out of bounds"))?;
        let mut off = dp;
        for &val in elems {
            mem_data[off..off + 8].copy_from_slice(&val.to_le_bytes());
            off += 8;
        }
        debug_assert_eq!(off, end);
    }
    Ok(hdr_ptr)
}

fn alloc_guest_string(
    caller: &mut Caller<'_, WasiState>,
    text: &str,
) -> Result<i32, wasmtime::Error> {
    let alloc_fn = caller
        .get_export("__gob_alloc")
        .and_then(|e| e.into_func())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `__gob_alloc` export"))?
        .typed::<i32, i32>(&caller)?;

    let bytes = text.as_bytes();
    let cap = bytes.len().max(1) as i32;
    let hdr_ptr = alloc_fn.call(&mut *caller, 16)?;
    let data_ptr = alloc_fn.call(&mut *caller, cap)?;

    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `memory` export"))?;
    let mem_data = mem.data_mut(caller);
    let hp = hdr_ptr as usize;
    let dp = data_ptr as usize;
    mem_data[hp..hp + 4].copy_from_slice(&1i32.to_le_bytes());
    mem_data[hp + 4..hp + 8].copy_from_slice(&(bytes.len() as i32).to_le_bytes());
    mem_data[hp + 8..hp + 12].copy_from_slice(&cap.to_le_bytes());
    mem_data[hp + 12..hp + 16].copy_from_slice(&data_ptr.to_le_bytes());
    mem_data[dp..dp + bytes.len()].copy_from_slice(bytes);
    Ok(hdr_ptr)
}

fn write_guest_i32(
    caller: &mut Caller<'_, WasiState>,
    ptr: i32,
    val: i32,
) -> Result<(), wasmtime::Error> {
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `memory` export"))?;
    let p = ptr as usize;
    let data = mem.data_mut(caller);
    if p + 4 > data.len() {
        return Err(wasmtime::Error::msg("write_guest_i32 out of bounds"));
    }
    data[p..p + 4].copy_from_slice(&val.to_le_bytes());
    Ok(())
}

fn write_guest_u64(
    caller: &mut Caller<'_, WasiState>,
    ptr: i32,
    val: u64,
) -> Result<(), wasmtime::Error> {
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `memory` export"))?;
    let p = ptr as usize;
    let data = mem.data_mut(caller);
    if p + 8 > data.len() {
        return Err(wasmtime::Error::msg("write_guest_u64 out of bounds"));
    }
    data[p..p + 8].copy_from_slice(&val.to_le_bytes());
    Ok(())
}

fn alloc_guest_i32_vec(
    caller: &mut Caller<'_, WasiState>,
    elems: &[i32],
    elem_rc_tag: i32,
) -> Result<i32, wasmtime::Error> {
    let alloc_fn = caller
        .get_export("__gob_alloc")
        .and_then(|e| e.into_func())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `__gob_alloc` export"))?
        .typed::<i32, i32>(&caller)?;

    let cap = elems.len().max(1) as i32;
    let hdr_ptr = alloc_fn.call(&mut *caller, 24)?;
    let data_ptr = alloc_fn.call(&mut *caller, cap * 4)?;

    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `memory` export"))?;
    let mem_data = mem.data_mut(caller);
    let hp = hdr_ptr as usize;
    let dp = data_ptr as usize;
    mem_data[hp..hp + 4].copy_from_slice(&1i32.to_le_bytes());
    mem_data[hp + 4..hp + 8].copy_from_slice(&(elems.len() as i32).to_le_bytes());
    mem_data[hp + 8..hp + 12].copy_from_slice(&cap.to_le_bytes());
    mem_data[hp + 12..hp + 16].copy_from_slice(&4i32.to_le_bytes());
    mem_data[hp + 16..hp + 20].copy_from_slice(&data_ptr.to_le_bytes());
    mem_data[hp + 20..hp + 24].copy_from_slice(&elem_rc_tag.to_le_bytes());
    for (i, &val) in elems.iter().enumerate() {
        let off = dp + i * 4;
        mem_data[off..off + 4].copy_from_slice(&val.to_le_bytes());
    }
    Ok(hdr_ptr)
}

fn alloc_guest_u8_vec(
    caller: &mut Caller<'_, WasiState>,
    bytes: &[u8],
) -> Result<i32, wasmtime::Error> {
    let alloc_fn = caller
        .get_export("__gob_alloc")
        .and_then(|e| e.into_func())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `__gob_alloc` export"))?
        .typed::<i32, i32>(&caller)?;

    let len = bytes.len() as i32;
    let hdr_ptr = alloc_fn.call(&mut *caller, 24)?;
    let data_ptr = if bytes.is_empty() {
        0
    } else {
        alloc_fn.call(&mut *caller, len)?
    };

    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("missing guest `memory` export"))?;
    let mem_data = mem.data_mut(caller);
    let hp = hdr_ptr as usize;
    mem_data[hp..hp + 4].copy_from_slice(&1i32.to_le_bytes());
    mem_data[hp + 4..hp + 8].copy_from_slice(&len.to_le_bytes());
    mem_data[hp + 8..hp + 12].copy_from_slice(&len.to_le_bytes());
    mem_data[hp + 12..hp + 16].copy_from_slice(&1i32.to_le_bytes());
    mem_data[hp + 16..hp + 20].copy_from_slice(&data_ptr.to_le_bytes());
    mem_data[hp + 20..hp + 24].copy_from_slice(&0i32.to_le_bytes());
    if !bytes.is_empty() {
        let dp = data_ptr as usize;
        let end = dp
            .checked_add(bytes.len())
            .filter(|&e| e <= mem_data.len())
            .ok_or_else(|| wasmtime::Error::msg("fs_read guest buffer out of bounds"))?;
        mem_data[dp..end].copy_from_slice(bytes);
    }
    Ok(hdr_ptr)
}

fn read_guest_u8_vec(
    caller: &mut Caller<'_, WasiState>,
    vec_ptr: i32,
) -> Result<Vec<u8>, wasmtime::Error> {
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("missing guest memory"))?;
    let data = mem.data(&caller);
    let vp = vec_ptr as usize;
    if vp + 20 > data.len() {
        return Err(wasmtime::Error::msg("fs_write vec header out of bounds"));
    }
    let len = i32::from_le_bytes(data[vp + 4..vp + 8].try_into().unwrap()).max(0) as usize;
    if len == 0 {
        return Ok(Vec::new());
    }
    let elem_size = i32::from_le_bytes(data[vp + 12..vp + 16].try_into().unwrap());
    if elem_size != 1 {
        return Err(wasmtime::Error::msg(format!(
            "fs_write expected packed Vec[u8] (elem_size=1), got {elem_size}"
        )));
    }
    let data_ptr = i32::from_le_bytes(data[vp + 16..vp + 20].try_into().unwrap()) as usize;
    let end = data_ptr
        .checked_add(len)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| wasmtime::Error::msg("fs_write vec data out of bounds"))?;
    Ok(data[data_ptr..end].to_vec())
}

/// Registers WASI Preview 1 (`proc_exit`, `fd_write`, `clock_time_get`) and Gobln direct-style host bindings
/// (`Console`, `Fs`, `Clock`, `Shell`, `Async`) on the given Wasmtime `Linker`.
fn register_wasi_and_host_bindings(linker: &mut Linker<WasiState>) -> Result<()> {
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, WasiState>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .context("failed to register proc_exit")?;

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "args_sizes_get",
            |mut caller: Caller<'_, WasiState>,
             argc_ptr: i32,
             buf_size_ptr: i32|
             -> Result<i32, wasmtime::Error> {
                let (argc, buf_size) = {
                    let args = &caller.data().args;
                    let total: usize = args.iter().map(|a| a.len() + 1).sum();
                    (args.len() as i32, total as i32)
                };
                write_guest_i32(&mut caller, argc_ptr, argc)?;
                write_guest_i32(&mut caller, buf_size_ptr, buf_size)?;
                Ok(0)
            },
        )
        .context("failed to register args_sizes_get")?;

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "args_get",
            |mut caller: Caller<'_, WasiState>,
             argv_ptr: i32,
             argv_buf_ptr: i32|
             -> Result<i32, wasmtime::Error> {
                let args = caller.data().args.clone();
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .ok_or_else(|| wasmtime::Error::msg("missing guest memory"))?;
                let data = mem.data_mut(&mut caller);
                let mut cursor = argv_buf_ptr as usize;
                for (i, arg) in args.iter().enumerate() {
                    let slot = (argv_ptr as usize) + i * 4;
                    let bytes = arg.as_bytes();
                    if slot + 4 > data.len() || cursor + bytes.len() + 1 > data.len() {
                        return Err(wasmtime::Error::msg("args_get buffer out of bounds"));
                    }
                    data[slot..slot + 4].copy_from_slice(&(cursor as i32).to_le_bytes());
                    data[cursor..cursor + bytes.len()].copy_from_slice(bytes);
                    data[cursor + bytes.len()] = 0;
                    cursor += bytes.len() + 1;
                }
                Ok(0)
            },
        )
        .context("failed to register args_get")?;

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "environ_sizes_get",
            |mut caller: Caller<'_, WasiState>,
             count_ptr: i32,
             buf_size_ptr: i32|
             -> Result<i32, wasmtime::Error> {
                let entries: Vec<String> = std::env::vars_os()
                    .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy()))
                    .collect();
                let count = entries.len() as i32;
                let total: usize = entries.iter().map(|e| e.len() + 1).sum();
                write_guest_i32(&mut caller, count_ptr, count)?;
                write_guest_i32(&mut caller, buf_size_ptr, total as i32)?;
                Ok(0)
            },
        )
        .context("failed to register environ_sizes_get")?;

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "environ_get",
            |mut caller: Caller<'_, WasiState>,
             environ_ptr: i32,
             environ_buf_ptr: i32|
             -> Result<i32, wasmtime::Error> {
                let entries: Vec<String> = std::env::vars_os()
                    .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy()))
                    .collect();
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .ok_or_else(|| wasmtime::Error::msg("missing guest memory"))?;
                let data = mem.data_mut(&mut caller);
                let mut cursor = environ_buf_ptr as usize;
                for (i, entry) in entries.iter().enumerate() {
                    let slot = (environ_ptr as usize) + i * 4;
                    let bytes = entry.as_bytes();
                    if slot + 4 > data.len() || cursor + bytes.len() + 1 > data.len() {
                        return Err(wasmtime::Error::msg("environ_get buffer out of bounds"));
                    }
                    data[slot..slot + 4].copy_from_slice(&(cursor as i32).to_le_bytes());
                    data[cursor..cursor + bytes.len()].copy_from_slice(bytes);
                    data[cursor + bytes.len()] = 0;
                    cursor += bytes.len() + 1;
                }
                Ok(0)
            },
        )
        .context("failed to register environ_get")?;

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_read",
            |mut caller: Caller<'_, WasiState>,
             fd: i32,
             iovs_ptr: i32,
             iovs_len: i32,
             nread_ptr: i32|
             -> Result<i32, wasmtime::Error> {
                if fd != 0 {
                    return Ok(8); // EBADF
                }
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .ok_or_else(|| wasmtime::Error::msg("missing guest memory"))?;
                let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(iovs_len.max(0) as usize);
                {
                    let data = mem.data(&caller);
                    for i in 0..iovs_len.max(0) as usize {
                        let off = iovs_ptr as usize + i * 8;
                        if off + 8 > data.len() {
                            return Err(wasmtime::Error::msg("fd_read iov out of bounds"));
                        }
                        let buf_ptr =
                            u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize;
                        let buf_len =
                            u32::from_le_bytes(data[off + 4..off + 8].try_into().unwrap()) as usize;
                        if buf_ptr + buf_len > data.len() {
                            return Err(wasmtime::Error::msg("fd_read buffer out of bounds"));
                        }
                        ranges.push((buf_ptr, buf_len));
                    }
                }
                let mut total = 0u32;
                let mut stdin = std::io::stdin().lock();
                for (buf_ptr, buf_len) in ranges {
                    if buf_len == 0 {
                        continue;
                    }
                    let mut tmp = vec![0u8; buf_len];
                    match stdin.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => {
                            mem.data_mut(&mut caller)[buf_ptr..buf_ptr + n]
                                .copy_from_slice(&tmp[..n]);
                            total = total.saturating_add(n as u32);
                            if n < buf_len {
                                break;
                            }
                        }
                        Err(_) => return Ok(29), // EIO / ESPIPE fallback
                    }
                }
                write_guest_i32(&mut caller, nread_ptr, total as i32)?;
                Ok(0)
            },
        )
        .context("failed to register fd_read")?;

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, WasiState>,
             fd: i32,
             iovs_ptr: i32,
             iovs_len: i32,
             nwritten_ptr: i32|
             -> Result<i32, wasmtime::Error> {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .ok_or_else(|| wasmtime::Error::msg("missing guest memory"))?;
                let mut chunks: Vec<Vec<u8>> = Vec::with_capacity(iovs_len.max(0) as usize);
                {
                    let data = mem.data(&caller);
                    for i in 0..iovs_len.max(0) as usize {
                        let off = iovs_ptr as usize + i * 8;
                        if off + 8 > data.len() {
                            return Err(wasmtime::Error::msg("fd_write iov out of bounds"));
                        }
                        let buf_ptr =
                            u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize;
                        let buf_len =
                            u32::from_le_bytes(data[off + 4..off + 8].try_into().unwrap()) as usize;
                        if buf_ptr + buf_len > data.len() {
                            return Err(wasmtime::Error::msg("fd_write buffer out of bounds"));
                        }
                        chunks.push(data[buf_ptr..buf_ptr + buf_len].to_vec());
                    }
                }
                let mut total = 0u32;
                for chunk in chunks {
                    total = total.saturating_add(chunk.len() as u32);
                    if fd == 2 {
                        if let Some(buf) = caller.data_mut().captured_stderr.as_mut() {
                            buf.extend_from_slice(&chunk);
                        } else {
                            let mut err = std::io::stderr().lock();
                            let _ = err.write_all(&chunk);
                            let _ = err.flush();
                        }
                    } else if let Some(buf) = caller.data_mut().captured_stdout.as_mut() {
                        buf.extend_from_slice(&chunk);
                    } else {
                        let mut out = std::io::stdout().lock();
                        let _ = out.write_all(&chunk);
                        let _ = out.flush();
                    }
                }
                write_guest_i32(&mut caller, nwritten_ptr, total as i32)?;
                Ok(0)
            },
        )
        .context("failed to register fd_write")?;

    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "clock_time_get",
            |mut caller: Caller<'_, WasiState>,
             clock_id: i32,
             _precision: i64,
             time_ptr: i32|
             -> Result<i32, wasmtime::Error> {
                let nanos: u64 = if clock_id == 0 {
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos() as u64
                } else {
                    let epoch = MONOTONIC_EPOCH.get_or_init(Instant::now);
                    epoch.elapsed().as_nanos() as u64
                };
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .ok_or_else(|| wasmtime::Error::msg("missing guest memory"))?;
                let p = time_ptr as usize;
                let data = mem.data_mut(&mut caller);
                if p + 8 > data.len() {
                    return Err(wasmtime::Error::msg("clock_time_get out of bounds"));
                }
                data[p..p + 8].copy_from_slice(&nanos.to_le_bytes());
                Ok(0)
            },
        )
        .context("failed to register clock_time_get")?;

    linker
        .func_wrap(
            "gobln_host",
            "sleep_ms",
            |_caller: Caller<'_, WasiState>, ms: i64| {
                if ms > 0 {
                    std::thread::sleep(Duration::from_millis(ms as u64));
                }
            },
        )
        .context("failed to register sleep_ms")?;

    linker
        .func_wrap(
            "gobln_host",
            "async_yield",
            |_caller: Caller<'_, WasiState>| {
                std::thread::yield_now();
            },
        )
        .context("failed to register async_yield")?;

    fn write_guest_io_err(
        caller: &mut Caller<'_, WasiState>,
        out_slot: i32,
        err: &std::io::Error,
    ) -> Result<(), wasmtime::Error> {
        let kind_tag = match err.kind() {
            std::io::ErrorKind::NotFound => 0,
            std::io::ErrorKind::PermissionDenied => 1,
            std::io::ErrorKind::AlreadyExists => 2,
            std::io::ErrorKind::InvalidInput => 3,
            std::io::ErrorKind::InvalidData => 4,
            std::io::ErrorKind::UnexpectedEof => 5,
            std::io::ErrorKind::TimedOut => 6,
            std::io::ErrorKind::Interrupted => 7,
            std::io::ErrorKind::Unsupported => 8,
            std::io::ErrorKind::Other => 10,
            _ => 9, // ErrorKind::Io
        };
        let e_ptr = alloc_guest_string(caller, &err.to_string())?;
        write_guest_i32(caller, out_slot, kind_tag)?;
        write_guest_i32(caller, out_slot + 4, e_ptr)?;
        Ok(())
    }

    linker
        .func_wrap(
            "gobln_host",
            "fs_read_to_string",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  out_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let path = String::from_utf8_lossy(&bytes).into_owned();
                match fs::read_to_string(&path) {
                    Ok(content) => {
                        let s_ptr = alloc_guest_string(&mut caller, &content)?;
                        write_guest_i32(&mut caller, out_slot, s_ptr)?;
                        Ok(0)
                    }
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_read_to_string")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_read",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  out_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let path = String::from_utf8_lossy(&bytes).into_owned();
                match fs::read(&path) {
                    Ok(content) => {
                        let v_ptr = alloc_guest_u8_vec(&mut caller, &content)?;
                        write_guest_i32(&mut caller, out_slot, v_ptr)?;
                        Ok(0)
                    }
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_read")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_write",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  vec_ptr: i32,
                  out_err_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let path_bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let content_bytes = read_guest_u8_vec(&mut caller, vec_ptr)?;
                let path = String::from_utf8_lossy(&path_bytes).into_owned();
                match fs::write(&path, &content_bytes) {
                    Ok(()) => Ok(0),
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_err_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_write")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_write_string",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  content_ptr: i32,
                  content_len: i32,
                  out_err_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let path_bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let content_bytes = read_guest_bytes(&mut caller, content_ptr, content_len)?;
                let path = String::from_utf8_lossy(&path_bytes).into_owned();
                match fs::write(&path, &content_bytes) {
                    Ok(()) => Ok(0),
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_err_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_write_string")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_append",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  vec_ptr: i32,
                  out_err_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                use std::io::Write;
                let path_bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let content_bytes = read_guest_u8_vec(&mut caller, vec_ptr)?;
                let path = String::from_utf8_lossy(&path_bytes).into_owned();
                let res = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .and_then(|mut f| f.write_all(&content_bytes));
                match res {
                    Ok(()) => Ok(0),
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_err_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_append")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_append_string",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  content_ptr: i32,
                  content_len: i32,
                  out_err_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                use std::io::Write;
                let path_bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let content_bytes = read_guest_bytes(&mut caller, content_ptr, content_len)?;
                let path = String::from_utf8_lossy(&path_bytes).into_owned();
                let res = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&path)
                    .and_then(|mut f| f.write_all(&content_bytes));
                match res {
                    Ok(()) => Ok(0),
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_err_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_append_string")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_copy",
            move |mut caller: Caller<'_, WasiState>,
                  from_ptr: i32,
                  from_len: i32,
                  to_ptr: i32,
                  to_len: i32,
                  out_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let from_bytes = read_guest_bytes(&mut caller, from_ptr, from_len)?;
                let to_bytes = read_guest_bytes(&mut caller, to_ptr, to_len)?;
                let from = String::from_utf8_lossy(&from_bytes).into_owned();
                let to = String::from_utf8_lossy(&to_bytes).into_owned();
                match fs::copy(&from, &to) {
                    Ok(n) => {
                        write_guest_u64(&mut caller, out_slot, n)?;
                        Ok(0)
                    }
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_copy")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_rename",
            move |mut caller: Caller<'_, WasiState>,
                  from_ptr: i32,
                  from_len: i32,
                  to_ptr: i32,
                  to_len: i32,
                  out_err_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let from_bytes = read_guest_bytes(&mut caller, from_ptr, from_len)?;
                let to_bytes = read_guest_bytes(&mut caller, to_ptr, to_len)?;
                let from = String::from_utf8_lossy(&from_bytes).into_owned();
                let to = String::from_utf8_lossy(&to_bytes).into_owned();
                match fs::rename(&from, &to) {
                    Ok(()) => Ok(0),
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_err_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_rename")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_remove_file",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  out_err_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let path = String::from_utf8_lossy(&bytes).into_owned();
                match fs::remove_file(&path) {
                    Ok(()) => Ok(0),
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_err_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_remove_file")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_exists",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  out_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let path = String::from_utf8_lossy(&bytes).into_owned();
                match fs::exists(&path) {
                    Ok(b) => {
                        write_guest_i32(&mut caller, out_slot, i32::from(b))?;
                        Ok(0)
                    }
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_exists")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_create_dir",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  out_err_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let path = String::from_utf8_lossy(&bytes).into_owned();
                match fs::create_dir(&path) {
                    Ok(()) => Ok(0),
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_err_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_create_dir")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_create_dir_all",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  out_err_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let path = String::from_utf8_lossy(&bytes).into_owned();
                match fs::create_dir_all(&path) {
                    Ok(()) => Ok(0),
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_err_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_create_dir_all")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_remove_dir",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  out_err_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let path = String::from_utf8_lossy(&bytes).into_owned();
                match fs::remove_dir(&path) {
                    Ok(()) => Ok(0),
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_err_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_remove_dir")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_remove_dir_all",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  out_err_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let path = String::from_utf8_lossy(&bytes).into_owned();
                match fs::remove_dir_all(&path) {
                    Ok(()) => Ok(0),
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_err_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_remove_dir_all")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_metadata",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  out_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let path = String::from_utf8_lossy(&bytes).into_owned();
                match fs::metadata(&path) {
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
                        write_guest_i32(&mut caller, out_slot, ft_tag)?;
                        write_guest_i32(&mut caller, out_slot + 4, has_mtime)?;
                        write_guest_u64(&mut caller, out_slot + 8, meta.len())?;
                        write_guest_u64(&mut caller, out_slot + 16, mtime_ms as u64)?;
                        Ok(0)
                    }
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_metadata")?;

    linker
        .func_wrap(
            "gobln_host",
            "fs_read_dir",
            move |mut caller: Caller<'_, WasiState>,
                  path_ptr: i32,
                  path_len: i32,
                  out_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let bytes = read_guest_bytes(&mut caller, path_ptr, path_len)?;
                let path = String::from_utf8_lossy(&bytes).into_owned();
                match fs::read_dir(&path) {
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
                                    write_guest_io_err(&mut caller, out_slot, &err)?;
                                    return Ok(1);
                                }
                            }
                        }
                        entries.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
                        let mut ptrs = Vec::with_capacity(entries.len() * 3);
                        for (full, fname, ftype) in entries {
                            ptrs.push(alloc_guest_string(&mut caller, &full)?);
                            ptrs.push(alloc_guest_string(&mut caller, &fname)?);
                            ptrs.push(alloc_guest_string(&mut caller, ftype)?);
                        }
                        let v_ptr = alloc_guest_i32_vec(&mut caller, &ptrs, 4)?;
                        write_guest_i32(&mut caller, out_slot, v_ptr)?;
                        Ok(0)
                    }
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register fs_read_dir")?;

    fn read_guest_string_vec(
        caller: &mut Caller<'_, WasiState>,
        vec_ptr: i32,
        ctx: &str,
    ) -> Result<Vec<String>, wasmtime::Error> {
        let mem = caller
            .get_export("memory")
            .and_then(|e| e.into_memory())
            .ok_or_else(|| wasmtime::Error::msg("missing guest memory"))?;
        let data = mem.data(&*caller);
        let vp = vec_ptr as usize;
        if vp + 20 > data.len() {
            return Err(wasmtime::Error::msg(format!(
                "{ctx} vec header out of bounds"
            )));
        }
        let len = i32::from_le_bytes(data[vp + 4..vp + 8].try_into().unwrap()).max(0) as usize;
        let elem_size =
            i32::from_le_bytes(data[vp + 12..vp + 16].try_into().unwrap()).max(4) as usize;
        let data_ptr = i32::from_le_bytes(data[vp + 16..vp + 20].try_into().unwrap()) as usize;
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            let elem_off = data_ptr + i * elem_size;
            if elem_off + 4 > data.len() {
                return Err(wasmtime::Error::msg(format!(
                    "{ctx} vec elem out of bounds"
                )));
            }
            let s_ptr = i32::from_le_bytes(data[elem_off..elem_off + 4].try_into().unwrap());
            out.push(read_guest_gobln_string(data, s_ptr)?);
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_guest_shell(
        caller: &mut Caller<'_, WasiState>,
        prog: &str,
        args: &[String],
        cwd: Option<&str>,
        env_keys: &[String],
        env_vals: &[String],
        env_remove: &[String],
        stdin_bytes: Option<&[u8]>,
        out_slot: i32,
    ) -> Result<i32, wasmtime::Error> {
        use std::process::Stdio;
        let mut cmd = Command::new(prog);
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
            Some(input) => cmd
                .stdin(Stdio::piped())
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
                }),
        };
        match res {
            Ok(out) => {
                let (has_code, code) = match out.status.code() {
                    Some(c) => (1, c),
                    None => (0, 0),
                };
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                let out_ptr = alloc_guest_string(caller, &stdout)?;
                let err_ptr = alloc_guest_string(caller, &stderr)?;
                write_guest_i32(caller, out_slot, has_code)?;
                write_guest_i32(caller, out_slot + 4, code)?;
                write_guest_i32(caller, out_slot + 8, out_ptr)?;
                write_guest_i32(caller, out_slot + 12, err_ptr)?;
                Ok(0)
            }
            Err(err) => {
                write_guest_io_err(caller, out_slot, &err)?;
                Ok(1)
            }
        }
    }

    linker
        .func_wrap(
            "gobln_host",
            "shell_run",
            move |mut caller: Caller<'_, WasiState>,
                  prog_ptr: i32,
                  prog_len: i32,
                  args_vec_ptr: i32,
                  out_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let prog_bytes = read_guest_bytes(&mut caller, prog_ptr, prog_len)?;
                let prog = String::from_utf8_lossy(&prog_bytes).into_owned();
                let args = read_guest_string_vec(&mut caller, args_vec_ptr, "shell_run args")?;
                exec_guest_shell(
                    &mut caller,
                    &prog,
                    &args,
                    None,
                    &[],
                    &[],
                    &[],
                    None,
                    out_slot,
                )
            },
        )
        .context("failed to register shell_run")?;

    linker
        .func_wrap(
            "gobln_host",
            "shell_run_with",
            move |mut caller: Caller<'_, WasiState>,
                  prog_ptr: i32,
                  prog_len: i32,
                  args_vec_ptr: i32,
                  has_cwd: i32,
                  cwd_ptr: i32,
                  cwd_len: i32,
                  env_keys_vec: i32,
                  env_vals_vec: i32,
                  env_remove_vec: i32,
                  has_stdin: i32,
                  stdin_ptr: i32,
                  stdin_len: i32,
                  out_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let prog_bytes = read_guest_bytes(&mut caller, prog_ptr, prog_len)?;
                let prog = String::from_utf8_lossy(&prog_bytes).into_owned();
                let args = read_guest_string_vec(&mut caller, args_vec_ptr, "shell_run_with args")?;
                let cwd_owned = if has_cwd != 0 {
                    let cb = read_guest_bytes(&mut caller, cwd_ptr, cwd_len)?;
                    Some(String::from_utf8_lossy(&cb).into_owned())
                } else {
                    None
                };
                let env_keys =
                    read_guest_string_vec(&mut caller, env_keys_vec, "shell_run_with env_keys")?;
                let env_vals =
                    read_guest_string_vec(&mut caller, env_vals_vec, "shell_run_with env_vals")?;
                let env_remove = read_guest_string_vec(
                    &mut caller,
                    env_remove_vec,
                    "shell_run_with env_remove",
                )?;
                let stdin_bytes = if has_stdin != 0 {
                    Some(read_guest_bytes(&mut caller, stdin_ptr, stdin_len)?)
                } else {
                    None
                };
                exec_guest_shell(
                    &mut caller,
                    &prog,
                    &args,
                    cwd_owned.as_deref(),
                    &env_keys,
                    &env_vals,
                    &env_remove,
                    stdin_bytes.as_deref(),
                    out_slot,
                )
            },
        )
        .context("failed to register shell_run_with")?;

    fn io_err_kind_tag(kind: std::io::ErrorKind) -> i32 {
        match kind {
            std::io::ErrorKind::NotFound => 0,
            std::io::ErrorKind::PermissionDenied => 1,
            std::io::ErrorKind::AlreadyExists => 2,
            std::io::ErrorKind::InvalidInput => 3,
            std::io::ErrorKind::InvalidData => 4,
            std::io::ErrorKind::UnexpectedEof => 5,
            std::io::ErrorKind::TimedOut => 6,
            std::io::ErrorKind::Interrupted => 7,
            std::io::ErrorKind::Unsupported => 8,
            std::io::ErrorKind::Other => 10,
            _ => 9,
        }
    }

    fn spawn_wasi_pipe_reader<R: std::io::Read + Send + 'static>(
        mut pipe: R,
        is_stderr: bool,
        tx: mpsc::SyncSender<WasiShellMsg>,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            loop {
                match pipe.read(&mut buf) {
                    Ok(0) => {
                        let _ = tx.send(WasiShellMsg::PipeEof);
                        break;
                    }
                    Ok(n) => {
                        let chunk = buf[..n].to_vec();
                        let msg = if is_stderr {
                            WasiShellMsg::Stderr(chunk)
                        } else {
                            WasiShellMsg::Stdout(chunk)
                        };
                        if tx.send(msg).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let _ = tx.send(WasiShellMsg::PipeErr(
                            io_err_kind_tag(e.kind()),
                            e.to_string(),
                        ));
                        let _ = tx.send(WasiShellMsg::PipeEof);
                        break;
                    }
                }
            }
        })
    }

    linker
        .func_wrap(
            "gobln_host",
            "shell_stream_spawn",
            move |mut caller: Caller<'_, WasiState>,
                  prog_ptr: i32,
                  prog_len: i32,
                  args_vec_ptr: i32,
                  has_cwd: i32,
                  cwd_ptr: i32,
                  cwd_len: i32,
                  env_keys_vec: i32,
                  env_vals_vec: i32,
                  env_remove_vec: i32,
                  has_stdin: i32,
                  stdin_ptr: i32,
                  stdin_len: i32,
                  out_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                use std::process::Stdio;
                let prog_bytes = read_guest_bytes(&mut caller, prog_ptr, prog_len)?;
                let prog = String::from_utf8_lossy(&prog_bytes).into_owned();
                let args =
                    read_guest_string_vec(&mut caller, args_vec_ptr, "shell_stream_spawn args")?;
                let cwd_owned = if has_cwd != 0 {
                    let cb = read_guest_bytes(&mut caller, cwd_ptr, cwd_len)?;
                    Some(String::from_utf8_lossy(&cb).into_owned())
                } else {
                    None
                };
                let env_keys = read_guest_string_vec(
                    &mut caller,
                    env_keys_vec,
                    "shell_stream_spawn env_keys",
                )?;
                let env_vals = read_guest_string_vec(
                    &mut caller,
                    env_vals_vec,
                    "shell_stream_spawn env_vals",
                )?;
                let env_remove = read_guest_string_vec(
                    &mut caller,
                    env_remove_vec,
                    "shell_stream_spawn env_remove",
                )?;
                let stdin_bytes = if has_stdin != 0 {
                    Some(read_guest_bytes(&mut caller, stdin_ptr, stdin_len)?)
                } else {
                    None
                };
                let mut cmd = Command::new(&prog);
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
                        let (tx, rx) = mpsc::sync_channel::<WasiShellMsg>(16);
                        let mut readers = Vec::with_capacity(2);
                        let mut open_pipes = 0u8;
                        if let Some(so) = child.stdout.take() {
                            readers.push(spawn_wasi_pipe_reader(so, false, tx.clone()));
                            open_pipes += 1;
                        }
                        if let Some(se) = child.stderr.take() {
                            readers.push(spawn_wasi_pipe_reader(se, true, tx.clone()));
                            open_pipes += 1;
                        }
                        drop(tx);
                        let id = caller.data_mut().insert_shell_stream(WasiShellStream {
                            child,
                            rx: Some(rx),
                            readers,
                            stdin_writer,
                            open_pipes,
                        })?;
                        write_guest_i64_checked(&mut caller, out_slot, id as i64)?;
                        Ok(0)
                    }
                    Err(err) => {
                        write_guest_io_err(&mut caller, out_slot, &err)?;
                        Ok(1)
                    }
                }
            },
        )
        .context("failed to register shell_stream_spawn")?;

    linker
        .func_wrap(
            "gobln_host",
            "shell_stream_poll",
            move |mut caller: Caller<'_, WasiState>,
                  handle: i64,
                  out_slot: i32|
                  -> Result<i32, wasmtime::Error> {
                let id_opt = u32::try_from(handle).ok().filter(|&v| v > 0);
                enum PollOut {
                    Chunk(bool, Vec<u8>),
                    Eof(i32, i32),
                    Err(i32, String),
                }
                let outcome = match id_opt.and_then(|id| {
                    caller
                        .data_mut()
                        .shell_handles
                        .remove(&id)
                        .map(|s| (id, s))
                }) {
                    None => PollOut::Err(
                        io_err_kind_tag(std::io::ErrorKind::InvalidInput),
                        "invalid or closed shell stream handle".to_string(),
                    ),
                    Some((id, mut stream)) => loop {
                        if stream.open_pipes == 0 {
                            break match stream.finish_and_wait() {
                                Ok(status) => {
                                    let (hc, c) = match status.code() {
                                        Some(code) => (1, code),
                                        None => (0, 0),
                                    };
                                    PollOut::Eof(hc, c)
                                }
                                Err(err) => {
                                    PollOut::Err(io_err_kind_tag(err.kind()), err.to_string())
                                }
                            };
                        }
                        let next = match stream.rx.as_ref() {
                            Some(rx) => rx.recv(),
                            None => Err(mpsc::RecvError),
                        };
                        match next {
                            Ok(WasiShellMsg::Stdout(bytes)) => {
                                caller.data_mut().shell_handles.insert(id, stream);
                                break PollOut::Chunk(false, bytes);
                            }
                            Ok(WasiShellMsg::Stderr(bytes)) => {
                                caller.data_mut().shell_handles.insert(id, stream);
                                break PollOut::Chunk(true, bytes);
                            }
                            Ok(WasiShellMsg::PipeEof) => {
                                stream.open_pipes = stream.open_pipes.saturating_sub(1);
                            }
                            Ok(WasiShellMsg::PipeErr(kind, msg)) => {
                                stream.stop_and_reap();
                                break PollOut::Err(kind, msg);
                            }
                            Err(_) => {
                                stream.open_pipes = 0;
                            }
                        }
                    },
                };
                match outcome {
                    PollOut::Chunk(is_stderr, bytes) => {
                        let v_ptr = alloc_guest_u8_vec(&mut caller, &bytes)?;
                        write_guest_i32_checked(&mut caller, out_slot, v_ptr)?;
                        Ok(i32::from(is_stderr))
                    }
                    PollOut::Eof(hc, code) => {
                        write_guest_i32_checked(&mut caller, out_slot, hc)?;
                        write_guest_i32_checked(&mut caller, out_slot + 4, code)?;
                        Ok(2)
                    }
                    PollOut::Err(kind, msg) => {
                        let e_ptr = alloc_guest_string(&mut caller, &msg)?;
                        write_guest_i32_checked(&mut caller, out_slot, kind)?;
                        write_guest_i32_checked(&mut caller, out_slot + 4, e_ptr)?;
                        Ok(3)
                    }
                }
            },
        )
        .context("failed to register shell_stream_poll")?;

    linker
        .func_wrap(
            "gobln_host",
            "shell_stream_stop",
            |mut caller: Caller<'_, WasiState>, handle: i64| {
                caller.data_mut().stop_shell_stream(handle);
            },
        )
        .context("failed to register shell_stream_stop")?;

    linker
        .func_wrap(
            "gobln_host",
            "regex_drop",
            |mut caller: Caller<'_, WasiState>, handle: i32| {
                caller.data_mut().drop_regex(handle);
            },
        )
        .context("failed to register regex_drop")?;

    linker
        .func_wrap(
            "gobln_host",
            "regex_compile",
            |mut caller: Caller<'_, WasiState>,
             pat_ptr: i32,
             pat_len: i32,
             out_slot: i32|
             -> Result<i32, wasmtime::Error> {
                let pat = read_guest_utf8_strict(&mut caller, pat_ptr, pat_len)?;
                match compile_regex(&pat) {
                    Ok(re) => {
                        let id = caller.data_mut().insert_regex(re)?;
                        write_guest_i32_checked(&mut caller, out_slot, id as i32)?;
                        Ok(1)
                    }
                    Err(msg) => {
                        let err_ptr = alloc_guest_string(&mut caller, &msg)?;
                        write_guest_i32_checked(&mut caller, out_slot, err_ptr)?;
                        Ok(0)
                    }
                }
            },
        )
        .context("failed to register regex_compile")?;

    linker
        .func_wrap(
            "gobln_host",
            "regex_is_match",
            |mut caller: Caller<'_, WasiState>,
             handle: i32,
             txt_ptr: i32,
             txt_len: i32|
             -> Result<i32, wasmtime::Error> {
                let text = read_guest_utf8_strict(&mut caller, txt_ptr, txt_len)?;
                let matched = caller.data().get_regex(handle)?.is_match(&text);
                Ok(i32::from(matched))
            },
        )
        .context("failed to register regex_is_match")?;

    linker
        .func_wrap(
            "gobln_host",
            "regex_find",
            |mut caller: Caller<'_, WasiState>,
             handle: i32,
             txt_ptr: i32,
             txt_len: i32,
             out_slot: i32|
             -> Result<i32, wasmtime::Error> {
                let text = read_guest_utf8_strict(&mut caller, txt_ptr, txt_len)?;
                let found = caller
                    .data()
                    .get_regex(handle)?
                    .find(&text)
                    .map(|m| (m.start() as i64, m.end() as i64));
                match found {
                    Some((s, e)) => {
                        write_guest_i64_checked(&mut caller, out_slot, s)?;
                        write_guest_i64_checked(&mut caller, out_slot + 8, e)?;
                        Ok(1)
                    }
                    None => {
                        write_guest_i64_checked(&mut caller, out_slot, 0)?;
                        write_guest_i64_checked(&mut caller, out_slot + 8, 0)?;
                        Ok(0)
                    }
                }
            },
        )
        .context("failed to register regex_find")?;

    linker
        .func_wrap(
            "gobln_host",
            "regex_find_all_pairs",
            |mut caller: Caller<'_, WasiState>,
             handle: i32,
             txt_ptr: i32,
             txt_len: i32|
             -> Result<i32, wasmtime::Error> {
                let text = read_guest_utf8_strict(&mut caller, txt_ptr, txt_len)?;
                let pairs = regex_find_all_pairs(caller.data().get_regex(handle)?, &text);
                alloc_guest_i64_vec(&mut caller, &pairs)
            },
        )
        .context("failed to register regex_find_all_pairs")?;

    linker
        .func_wrap(
            "gobln_host",
            "regex_captures_flat",
            |mut caller: Caller<'_, WasiState>,
             handle: i32,
             txt_ptr: i32,
             txt_len: i32|
             -> Result<i32, wasmtime::Error> {
                let text = read_guest_utf8_strict(&mut caller, txt_ptr, txt_len)?;
                let flat = regex_captures_flat(caller.data().get_regex(handle)?, &text);
                alloc_guest_i64_vec(&mut caller, &flat)
            },
        )
        .context("failed to register regex_captures_flat")?;

    linker
        .func_wrap(
            "gobln_host",
            "regex_captures_all_flat",
            |mut caller: Caller<'_, WasiState>,
             handle: i32,
             txt_ptr: i32,
             txt_len: i32,
             out_slot: i32|
             -> Result<i32, wasmtime::Error> {
                let text = read_guest_utf8_strict(&mut caller, txt_ptr, txt_len)?;
                let (groups, flat) =
                    regex_captures_all_flat(caller.data().get_regex(handle)?, &text);
                let vec_ptr = alloc_guest_i64_vec(&mut caller, &flat)?;
                write_guest_i64_checked(&mut caller, out_slot, groups as i64)?;
                Ok(vec_ptr)
            },
        )
        .context("failed to register regex_captures_all_flat")?;

    linker
        .func_wrap(
            "gobln_host",
            "regex_replace",
            |mut caller: Caller<'_, WasiState>,
             handle: i32,
             txt_ptr: i32,
             txt_len: i32,
             rep_ptr: i32,
             rep_len: i32|
             -> Result<i32, wasmtime::Error> {
                let text = read_guest_utf8_strict(&mut caller, txt_ptr, txt_len)?;
                let rep = read_guest_utf8_strict(&mut caller, rep_ptr, rep_len)?;
                let out = caller
                    .data()
                    .get_regex(handle)?
                    .replace(&text, rep.as_str())
                    .into_owned();
                alloc_guest_string(&mut caller, &out)
            },
        )
        .context("failed to register regex_replace")?;

    linker
        .func_wrap(
            "gobln_host",
            "regex_replace_all",
            |mut caller: Caller<'_, WasiState>,
             handle: i32,
             txt_ptr: i32,
             txt_len: i32,
             rep_ptr: i32,
             rep_len: i32|
             -> Result<i32, wasmtime::Error> {
                let text = read_guest_utf8_strict(&mut caller, txt_ptr, txt_len)?;
                let rep = read_guest_utf8_strict(&mut caller, rep_ptr, rep_len)?;
                let out = caller
                    .data()
                    .get_regex(handle)?
                    .replace_all(&text, rep.as_str())
                    .into_owned();
                alloc_guest_string(&mut caller, &out)
            },
        )
        .context("failed to register regex_replace_all")?;

    linker
        .func_wrap(
            "gobln_host",
            "regex_split",
            |mut caller: Caller<'_, WasiState>,
             handle: i32,
             txt_ptr: i32,
             txt_len: i32|
             -> Result<i32, wasmtime::Error> {
                let text = read_guest_utf8_strict(&mut caller, txt_ptr, txt_len)?;
                let parts: Vec<String> = {
                    let re = caller.data().get_regex(handle)?;
                    regex_split(re, &text).into_iter().map(str::to_owned).collect()
                };
                let mut ptrs = Vec::with_capacity(parts.len());
                for part in &parts {
                    ptrs.push(alloc_guest_string(&mut caller, part)?);
                }
                alloc_guest_i32_vec(&mut caller, &ptrs, 4)
            },
        )
        .context("failed to register regex_split")?;

    linker
        .func_wrap(
            "gobln_host",
            "regex_escape",
            |mut caller: Caller<'_, WasiState>,
             txt_ptr: i32,
             txt_len: i32|
             -> Result<i32, wasmtime::Error> {
                let text = read_guest_utf8_strict(&mut caller, txt_ptr, txt_len)?;
                let escaped = regex_escape(&text);
                alloc_guest_string(&mut caller, &escaped)
            },
        )
        .context("failed to register regex_escape")?;

    Ok(())
}

fn wasi_engine() -> Result<Engine> {
    let mut config = Config::new();
    config.wasm_backtrace_details(WasmBacktraceDetails::Enable);
    Engine::new(&config)
        .context("failed to create Wasmtime engine")
        .map_err(anyhow::Error::from)
}

/// Reusable Wasmtime `Engine` + `Linker` for executing many isolated captured WASI modules
/// (such as `gob doc` doctests) without paying per-invocation engine/linker setup cost.
pub struct WasiCapturedRunner {
    engine: Engine,
    linker: Linker<WasiState>,
}

impl WasiCapturedRunner {
    pub fn new() -> Result<Self> {
        let engine = wasi_engine()?;
        let mut linker = Linker::new(&engine);
        register_wasi_and_host_bindings(&mut linker)?;
        Ok(Self { engine, linker })
    }

    /// Compiles `wasm_bytes` into a Wasmtime `Module`, optionally caching serialized `.cwasm` bytes
    /// at `cwasm_cache_path` (caller MUST scope the path to the exact compiler/stdlib fingerprint).
    pub fn run_captured_cached(
        &self,
        wasm_bytes: &[u8],
        cwasm_cache_path: Option<&Path>,
    ) -> Result<i32> {
        let module = if let Some(path) = cwasm_cache_path
            && path.is_file()
            && let Ok(module) = unsafe { Module::deserialize_file(&self.engine, path) }
        {
            module
        } else {
            let module =
                Module::new(&self.engine, wasm_bytes).context("failed to load Wasm module")?;
            if let Some(path) = cwasm_cache_path
                && let Ok(serialized) = module.serialize()
            {
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let tmp = path.with_extension(format!(
                    "cwasm.{}.{:?}.tmp",
                    std::process::id(),
                    std::thread::current().id()
                ));
                if write_private_file(&tmp, &serialized).is_ok() {
                    let _ = fs::rename(&tmp, path);
                }
                let _ = fs::remove_file(&tmp);
            }
            module
        };
        let state = {
            let mut s = WasiState::default();
            s.captured_stderr = Some(Vec::new());
            s.captured_stdout = Some(Vec::new());
            s.args = Vec::new();
            s
        };
        exec_wasi_module(&self.engine, &self.linker, &module, state)
    }

    /// Executes `wasm_bytes` inside a fresh `Store` with fresh memory and stdout/stderr capture buffers.
    #[cfg(test)]
    pub fn run_captured(&self, wasm_bytes: &[u8]) -> Result<i32> {
        self.run_captured_cached(wasm_bytes, None)
    }
}

/// Executes a prebuilt Core Wasm module or (only when `allow_precompiled` is `true`)
/// a trusted Wasmtime `.cwasm` artifact, forwarding `args` to `Sys::args()`.
pub fn run_wasi_artifact_with_args(
    bytes: &[u8],
    args: &[String],
    allow_precompiled: bool,
) -> Result<i32> {
    let kind = detect_artifact_kind(bytes);
    let runner = WasiCapturedRunner::new()?;
    let module = match kind {
        ArtifactKind::Wasm => {
            match find_wasm_custom_section(bytes, "gobln_abi") {
                Some(tag) if tag != WASI_ABI_TAG => {
                    let found = String::from_utf8_lossy(tag);
                    let expected = String::from_utf8_lossy(WASI_ABI_TAG);
                    bail!(
                        "incompatible `gobln_abi` version `{found}` (expected `{expected}`); rebuild the `.wasm` artifact with the current `gob` compiler"
                    );
                }
                None => {
                    eprintln!(
                        "warning: `.wasm` module has no `gobln_abi` custom section; proceeding with Wasmtime validation"
                    );
                }
                Some(_) => {}
            }
            Module::new(&runner.engine, bytes).context("failed to load Wasm module")?
        }
        ArtifactKind::PrecompiledModule => {
            if !allow_precompiled {
                bail!(
                    "refusing to load precompiled `.cwasm` module without `--allow-precompiled`; pass `--allow-precompiled` only for locally built, trusted `.cwasm` files"
                );
            }
            // SAFETY: user explicitly opted in via `--allow-precompiled`, and we deserialize from
            // the already-read byte slice to avoid any TOCTOU swap between check and load.
            unsafe { Module::deserialize(&runner.engine, bytes) }
                .context("failed to deserialize precompiled `.cwasm` module")?
        }
        ArtifactKind::PrecompiledComponent => {
            bail!("WebAssembly Component binaries are not supported by `gob run`");
        }
        ArtifactKind::NotWasm => {
            bail!("input is neither a valid WebAssembly binary nor a Wasmtime precompiled `.cwasm`");
        }
    };
    let state = {
        let mut s = WasiState::default();
        s.captured_stderr = None;
        s.captured_stdout = None;
        s.args = args.to_vec();
        s
    };
    exec_wasi_module(&runner.engine, &runner.linker, &module, state)
}

/// Executes a WASI Preview 1 `.wasm` binary in-memory via `wasmtime` with CLI `args` and returns its exit code.
pub fn run_wasi_wasm_with_args(wasm_bytes: &[u8], args: &[String]) -> Result<i32> {
    let state = {
        let mut s = WasiState::default();
        s.captured_stderr = None;
        s.captured_stdout = None;
        s.args = args.to_vec();
        s
    };
    let runner = WasiCapturedRunner::new()?;
    let module = Module::new(&runner.engine, wasm_bytes).context("failed to load Wasm module")?;
    exec_wasi_module(&runner.engine, &runner.linker, &module, state)
}

fn exec_wasi_module(
    engine: &Engine,
    linker: &Linker<WasiState>,
    module: &Module,
    state: WasiState,
) -> Result<i32> {
    let mut store = Store::new(engine, state);
    let instance = linker
        .instantiate(&mut store, &module)
        .context("failed to instantiate Wasm module")?;
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .context("module is missing `_start` export")?;

    match start.call(&mut store, ()) {
        Ok(()) => Ok(0),
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(code)) => Ok(*code),
            None => {
                let stderr_note = store
                    .data()
                    .captured_stderr
                    .as_deref()
                    .map(|b| String::from_utf8_lossy(b).trim().to_string())
                    .filter(|t| !t.is_empty());
                match stderr_note {
                    Some(msg) => bail!("{msg} ({err})"),
                    None => bail!("Wasm execution trapped: {err:?}"),
                }
            }
        },
    }
}

/// Compiles and executes all `test "..." { ... }` blocks in a `.gob` file in isolated Wasm instances.
pub fn run_wasi_tests(
    file_name: &str,
    source: &str,
) -> Result<Vec<TestCaseOutcome>, Vec<Diagnostic>> {
    let ast = if stdlib_module_path_for_file(file_name).is_some() {
        parse_stdlib_source(file_name, source)?
    } else {
        parse_source(file_name, source)?
    };
    let typed = check_program(file_name, source, &ast)?;
    let ir = lower_program_for_tests(&typed);
    if ir.tests.is_empty() {
        return Ok(Vec::new());
    }
    let wasm_bytes = emit_wasm(&ir);

    let engine = wasi_engine().expect("create Wasmtime engine");
    let module =
        Module::new(&engine, &wasm_bytes).expect("generated Wasm module must load in wasmtime");
    let mut linker = Linker::new(&engine);
    register_wasi_and_host_bindings(&mut linker).expect("register WASI + host bindings");

    let mut outcomes = Vec::with_capacity(ir.tests.len());
    for (idx, test_meta) in ir.tests.iter().enumerate() {
        let state = {
            let mut s = WasiState::default();
            s.captured_stderr = Some(Vec::new());
            s.captured_stdout = None;
            s.args = Vec::new();
            s
        };
        let mut store = Store::new(&engine, state);
        let instance = match linker.instantiate(&mut store, &module) {
            Ok(inst) => inst,
            Err(e) => {
                outcomes.push(TestCaseOutcome {
                    file: file_name.to_string(),
                    name: test_meta.name.clone(),
                    passed: false,
                    error: Some(format!("instantiation failed: {e}")),
                });
                continue;
            }
        };
        let export_name = format!("__gob_test_{idx}");
        let func = match instance.get_typed_func::<(), ()>(&mut store, &export_name) {
            Ok(f) => f,
            Err(e) => {
                outcomes.push(TestCaseOutcome {
                    file: file_name.to_string(),
                    name: test_meta.name.clone(),
                    passed: false,
                    error: Some(format!("missing test export `{export_name}`: {e}")),
                });
                continue;
            }
        };
        match func.call(&mut store, ()) {
            Ok(()) => outcomes.push(TestCaseOutcome {
                file: file_name.to_string(),
                name: test_meta.name.clone(),
                passed: true,
                error: None,
            }),
            Err(err) => {
                let stderr_note = store
                    .data()
                    .captured_stderr
                    .as_deref()
                    .map(|b| String::from_utf8_lossy(b).trim().to_string())
                    .filter(|t| !t.is_empty());
                let error = match stderr_note {
                    Some(msg) => format!("{msg} ({err})"),
                    None => format!("assertion failed / trapped: {err:?}"),
                };
                outcomes.push(TestCaseOutcome {
                    file: file_name.to_string(),
                    name: test_meta.name.clone(),
                    passed: false,
                    error: Some(error),
                });
            }
        }
    }
    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regex_host_defensive_boundaries_and_handle_cleanup() {
        // 1. Handle table: invalid/stale IDs, double-drop, monotonic allocation.
        let mut st = WasiState::default();
        assert_eq!(st.live_regex_handles(), 0);
        assert!(st.get_regex(0).is_err());
        assert!(st.get_regex(-1).is_err());
        assert!(st.get_regex(999_999).is_err());
        st.drop_regex(0);
        st.drop_regex(999_999);
        let id = st.insert_regex(compile_regex("a+").unwrap()).unwrap();
        assert_eq!(id, 1);
        assert_eq!(st.live_regex_handles(), 1);
        assert!(st.get_regex(id as i32).unwrap().is_match("aaa"));
        st.drop_regex(id as i32);
        st.drop_regex(id as i32);
        assert_eq!(st.live_regex_handles(), 0);
        assert!(st.get_regex(id as i32).is_err());

        // 2. Host boundary checks via raw Wasm calls (OOB, overflow, invalid UTF-8, stale handle).
        // Equivalent WAT (assembled via `wasm-tools parse`):
        // (module
        //   (import "gobln_host" "regex_is_match" (func $rm (param i32 i32 i32) (result i32)))
        //   (import "gobln_host" "regex_drop" (func $rd (param i32)))
        //   (memory (export "memory") 1)
        //   (data (i32.const 16) "\ff\fe")
        //   (func (export "call_match") (param i32 i32 i32) (result i32)
        //     (call $rm (local.get 0) (local.get 1) (local.get 2)))
        //   (func (export "call_drop") (param i32)
        //     (call $rd (local.get 0))))
        const PROBE_WASM: &[u8] = &[
            0, 97, 115, 109, 1, 0, 0, 0, 1, 12, 2, 96, 3, 127, 127, 127, 1, 127, 96, 1, 127, 0, 2,
            53, 2, 10, 103, 111, 98, 108, 110, 95, 104, 111, 115, 116, 14, 114, 101, 103, 101, 120,
            95, 105, 115, 95, 109, 97, 116, 99, 104, 0, 0, 10, 103, 111, 98, 108, 110, 95, 104,
            111, 115, 116, 10, 114, 101, 103, 101, 120, 95, 100, 114, 111, 112, 0, 1, 3, 3, 2, 0,
            1, 5, 3, 1, 0, 1, 7, 35, 3, 6, 109, 101, 109, 111, 114, 121, 2, 0, 10, 99, 97, 108,
            108, 95, 109, 97, 116, 99, 104, 0, 2, 9, 99, 97, 108, 108, 95, 100, 114, 111, 112, 0,
            3, 10, 19, 2, 10, 0, 32, 0, 32, 1, 32, 2, 16, 0, 11, 6, 0, 32, 0, 16, 1, 11, 11, 8, 1,
            0, 65, 16, 11, 2, 255, 254, 0, 16, 4, 110, 97, 109, 101, 1, 9, 2, 0, 2, 114, 109, 1,
            2, 114, 100,
        ];
        let engine = wasi_engine().unwrap();
        let mut linker = Linker::new(&engine);
        register_wasi_and_host_bindings(&mut linker).unwrap();
        let module = Module::new(&engine, PROBE_WASM).unwrap();
        let mut store = Store::new(&engine, WasiState::default());
        let inst = linker.instantiate(&mut store, &module).unwrap();
        let call_match = inst
            .get_typed_func::<(i32, i32, i32), i32>(&mut store, "call_match")
            .unwrap();
        let call_drop = inst
            .get_typed_func::<i32, ()>(&mut store, "call_drop")
            .unwrap();

        // Stale/zero handle, negative ptr/len, OOB, ptr+len overflow, invalid UTF-8.
        assert!(call_match.call(&mut store, (0, 0, 0)).is_err());
        assert!(call_match.call(&mut store, (999_999, 0, 0)).is_err());
        assert!(call_match.call(&mut store, (1, -1, 1)).is_err());
        assert!(call_match.call(&mut store, (1, 0, -5)).is_err());
        assert!(call_match.call(&mut store, (1, 65535, 10)).is_err());
        assert!(call_match.call(&mut store, (1, i32::MAX, 16)).is_err());
        assert!(call_match.call(&mut store, (1, 16, 2)).is_err());
        call_drop.call(&mut store, 0).unwrap();
        call_drop.call(&mut store, 999_999).unwrap();
        assert_eq!(store.data().live_regex_handles(), 0);
    }

    #[test]
    fn regex_wasi_1000_iter_stress_zero_allocs_and_zero_host_handles() {
        let src = r#"
use std::regex::Regex;
use std::testing::assert_eq;

fn step(i: i64) {
  let pat = if (i % 2) == 0 {
    string::append("([a-z]+)(?:-([0-9]+))?", "")
  } else if (i % 3) == 0 {
    string::append("a{{10000000}}", "")
  } else {
    string::append("([unclosed", "")
  };
  match std::regex::compile(pat) {
    Ok(re) -> {
      let r2 = re;
      let _m1 = re.is_match("abc-123");
      let _m2 = r2.is_match("xyz");
      let _f = std::regex::find(re, "abc-123");
      let _fa = std::regex::find_all(r2, "abc def-42");
      let _c = std::regex::captures(re, "abc");
      let _ca = std::regex::captures_all(r2, "abc def-42");
      let _r = std::regex::replace(re, "abc-1", "$1");
      let _ra = std::regex::replace_all(r2, "abc-1 def-2", "$1:$$");
      let _sp = std::regex::split(re, "abc,def-42");
      let _es = std::regex::escape("a+b*(c)");
      ()
    },
    Err(e) -> {
      let _ = e.message;
      ()
    },
  };
}

fn main() {
  let _ = (0..1000).fold(0, |acc, i| {
    step(i);
    acc + 1
  });
  assert_eq(1, 1);
}
"#;
        let wasm = compile_cached("stress_regex.gob", src, Target::Wasi, None)
            .expect("compile stress_regex.gob");
        let engine = wasi_engine().unwrap();
        let module = Module::new(&engine, &wasm).unwrap();
        let mut linker = Linker::new(&engine);
        register_wasi_and_host_bindings(&mut linker).unwrap();
        let mut store = Store::new(&engine, WasiState::default());
        let inst = linker.instantiate(&mut store, &module).unwrap();
        let start = inst.get_typed_func::<(), ()>(&mut store, "_start").unwrap();
        match start.call(&mut store, ()) {
            Ok(()) => {}
            Err(err) => match err.downcast_ref::<ProcExit>() {
                Some(ProcExit(0)) => {}
                _ => panic!("unexpected Wasm error in stress_regex _start: {err:?}"),
            },
        }
        let live_allocs = inst
            .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
            .unwrap()
            .call(&mut store, ())
            .unwrap();
        assert_eq!(live_allocs, 0, "Wasm leaked {live_allocs} allocations");
        assert_eq!(
            store.data().live_regex_handles(),
            0,
            "Host leaked {} regex handles",
            store.data().live_regex_handles()
        );
    }
}
