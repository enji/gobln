use std::io::{Read as _, Write as _};
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fmt, fs};

use anyhow::{Result, bail};
use gobln_ir::{lower_program, lower_program_for_tests};
use gobln_syntax::stdlib::stdlib_module_path_for_file;
use gobln_syntax::{Diagnostic, LineIndex, Span, parse_source, parse_stdlib_source};
use gobln_typeck::check_program;
use gobln_wasm::emit_wasm;
use wasmtime::error::Context as _;
use wasmtime::{Caller, Config, Engine, Linker, Module, Store, WasmBacktraceDetails};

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

#[derive(Default)]
struct WasiState {
    /// When `Some`, captures WASI fd_write output instead of writing directly to process stdout/stderr.
    captured_stderr: Option<Vec<u8>>,
    captured_stdout: Option<Vec<u8>>,
    /// WASI Preview 1 command-line arguments (`argv[0..argc]`).
    args: Vec<String>,
}

/// Deterministic 128-bit FNV-1a hash of `(target, source)` for fast `gob run` caching.
pub fn source_cache_key(target: Target, source: &str) -> String {
    const FNV_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const FNV_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = FNV_OFFSET;
    for &b in b"wasi-abi-v3" {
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
    if ir.required_runtime_features.contains("regex") {
        let li = LineIndex::new(source);
        return Err(vec![Diagnostic::new(
            "E0700_UNSUPPORTED_TARGET",
            "`std::regex` is not yet supported on WebAssembly targets (PR 2 will add `gobln_host::regex_*`).",
            file_name,
            Span::new(0, 0),
            &li,
            "target",
        )]);
    }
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
        let state = WasiState {
            captured_stderr: Some(Vec::new()),
            captured_stdout: Some(Vec::new()),
            args: Vec::new(),
        };
        exec_wasi_module(&self.engine, &self.linker, &module, state)
    }

    /// Executes `wasm_bytes` inside a fresh `Store` with fresh memory and stdout/stderr capture buffers.
    #[cfg(test)]
    pub fn run_captured(&self, wasm_bytes: &[u8]) -> Result<i32> {
        self.run_captured_cached(wasm_bytes, None)
    }
}

/// Executes a WASI Preview 1 `.wasm` binary in-memory via `wasmtime` with CLI `args` and returns its exit code.
pub fn run_wasi_wasm_with_args(wasm_bytes: &[u8], args: &[String]) -> Result<i32> {
    let state = WasiState {
        captured_stderr: None,
        captured_stdout: None,
        args: args.to_vec(),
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
    if ir.required_runtime_features.contains("regex") {
        let li = LineIndex::new(source);
        return Err(vec![Diagnostic::new(
            "E0700_UNSUPPORTED_TARGET",
            "`std::regex` is not yet supported on WebAssembly targets (PR 2 will add `gobln_host::regex_*`).",
            file_name,
            Span::new(0, 0),
            &li,
            "target",
        )]);
    }
    let wasm_bytes = emit_wasm(&ir);

    let engine = wasi_engine().expect("create Wasmtime engine");
    let module =
        Module::new(&engine, &wasm_bytes).expect("generated Wasm module must load in wasmtime");
    let mut linker = Linker::new(&engine);
    register_wasi_and_host_bindings(&mut linker).expect("register WASI + host bindings");

    let mut outcomes = Vec::with_capacity(ir.tests.len());
    for (idx, test_meta) in ir.tests.iter().enumerate() {
        let state = WasiState {
            captured_stderr: Some(Vec::new()),
            captured_stdout: None,
            args: Vec::new(),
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
