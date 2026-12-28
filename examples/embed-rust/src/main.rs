//! Sandboxed Lua-like Rust embedding sample for Gobln Core Wasm Reactor modules.
//!
//! Demonstrates:
//! - Least-privilege imports (`wasi_snapshot_preview1::{proc_exit, fd_write}` only).
//! - Memory caps via `wasmtime::StoreLimits` (`ResourceLimiter`).
//! - Execution budgets via `Config::consume_fuel(true)`.
//! - Repeated Reactor calls across scalar and Perceus `String` boundaries with zero leaks.
//! - Clean isolation of `Sys.exit(code)` and out-of-fuel traps.

use std::path::PathBuf;
use std::{env, fmt, fs};

use wasmtime::error::Context as _;
use wasmtime::{
    Caller, Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, Trap,
};

const MAX_MEMORY_BYTES: usize = 4 * 1024 * 1024; // 4 MiB hard cap
const NORMAL_FUEL: u64 = 500_000;
const RUNAWAY_FUEL: u64 = 20_000;

#[derive(Debug)]
struct PluginExit(i32);

impl fmt::Display for PluginExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "plugin exited with code {}", self.0)
    }
}

impl std::error::Error for PluginExit {}

struct HostState {
    limits: StoreLimits,
    logs: Vec<String>,
}

fn main() -> wasmtime::Result<()> {
    let wasm_path = env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("examples/embed-rust/plugin.wasm"));
    let wasm_bytes = fs::read(&wasm_path).with_context(|| {
        format!(
            "failed to read `{}` (build it first with `gob build --reactor`)",
            wasm_path.display()
        )
    })?;

    let mut config = Config::new();
    config.consume_fuel(true);
    let engine = Engine::new(&config).context("create wasmtime engine")?;
    let module = Module::new(&engine, &wasm_bytes).context("compile plugin.wasm")?;

    // Verify the plugin asks for zero privileged CLI/host imports.
    let imports: Vec<String> = module
        .imports()
        .map(|imp| format!("{}::{}", imp.module(), imp.name()))
        .collect();
    println!("plugin imports: {imports:?}");
    assert!(
        !imports.iter().any(|i| i.starts_with("gobln_host::")),
        "sandboxed plugin must not import gobln_host: {imports:?}"
    );
    assert!(
        !imports
            .iter()
            .any(|i| i == "wasi_snapshot_preview1::fd_read"),
        "sandboxed plugin must not import blocking fd_read: {imports:?}"
    );

    // Least-privilege linker: register only proc_exit + fd_write.
    let mut linker = Linker::new(&engine);
    linker.func_wrap(
        "wasi_snapshot_preview1",
        "proc_exit",
        |_caller: Caller<'_, HostState>, code: i32| -> wasmtime::Result<()> {
            Err(wasmtime::Error::new(PluginExit(code)))
        },
    )?;
    linker.func_wrap(
        "wasi_snapshot_preview1",
        "fd_write",
        |mut caller: Caller<'_, HostState>,
         fd: i32,
         iovs: i32,
         iovs_len: i32,
         nwritten: i32|
         -> i32 {
            let mem = match caller.get_export("memory").and_then(|e| e.into_memory()) {
                Some(m) => m,
                None => return 1,
            };
            let mut out = Vec::new();
            let mut total = 0usize;
            {
                let data = mem.data(&caller);
                for i in 0..iovs_len as usize {
                    let base = iovs as usize + i * 8;
                    let ptr = u32::from_le_bytes(data[base..base + 4].try_into().unwrap()) as usize;
                    let len =
                        u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap()) as usize;
                    if fd == 1 || fd == 2 {
                        out.extend_from_slice(&data[ptr..ptr + len]);
                    }
                    total += len;
                }
            }
            mem.data_mut(&mut caller)[nwritten as usize..nwritten as usize + 4]
                .copy_from_slice(&(total as u32).to_le_bytes());
            if !out.is_empty() {
                let text = String::from_utf8_lossy(&out).into_owned();
                caller.data_mut().logs.push(text);
            }
            0
        },
    )?;

    let state = HostState {
        limits: StoreLimitsBuilder::new()
            .memory_size(MAX_MEMORY_BYTES)
            .build(),
        logs: Vec::new(),
    };
    let mut store = Store::new(&engine, state);
    store.limiter(|s| &mut s.limits);
    store.set_fuel(NORMAL_FUEL)?;

    let instance = linker
        .instantiate(&mut store, &module)
        .context("instantiate plugin")?;
    let memory = instance
        .get_memory(&mut store, "memory")
        .context("missing `memory` export")?;
    let gob_init = instance.get_typed_func::<(), ()>(&mut store, "gob_init")?;
    let gob_alloc = instance.get_typed_func::<(i32, i32), i32>(&mut store, "gob_alloc")?;
    let gob_free = instance.get_typed_func::<(i32, i32, i32), ()>(&mut store, "gob_free")?;
    let gob_string_new =
        instance.get_typed_func::<(i32, i32), i32>(&mut store, "gob_string_new")?;
    let gob_string_ptr = instance.get_typed_func::<i32, i32>(&mut store, "gob_string_ptr")?;
    let gob_string_len = instance.get_typed_func::<i32, i32>(&mut store, "gob_string_len")?;
    let gob_drop = instance.get_typed_func::<i32, ()>(&mut store, "gob_drop")?;
    let live_allocs = instance.get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")?;
    let score = instance.get_typed_func::<(i64, i64), i64>(&mut store, "score")?;
    let handle_event = instance.get_typed_func::<i32, i32>(&mut store, "handle_event")?;
    let check_code = instance.get_typed_func::<i32, i32>(&mut store, "check_code")?;
    let burn_cpu = instance.get_typed_func::<i64, i64>(&mut store, "burn_cpu")?;

    gob_init.call(&mut store, ())?;

    let call_string = |store: &mut Store<HostState>, s: &str| -> wasmtime::Result<String> {
        let bytes = s.as_bytes();
        let len = bytes.len() as i32;
        let tmp = gob_alloc.call(&mut *store, (len, 1))?;
        if !bytes.is_empty() {
            memory.data_mut(&mut *store)[tmp as usize..tmp as usize + bytes.len()]
                .copy_from_slice(bytes);
        }
        let arg = gob_string_new.call(&mut *store, (tmp, len));
        gob_free.call(&mut *store, (tmp, len, 1))?;
        let arg = arg?;
        let ret = handle_event.call(&mut *store, arg);
        let out = match ret {
            Ok(ret_h) => {
                let ptr = gob_string_ptr.call(&mut *store, ret_h)? as usize;
                let out_len = gob_string_len.call(&mut *store, ret_h)? as usize;
                let text = String::from_utf8(memory.data(&*store)[ptr..ptr + out_len].to_vec())
                    .context("invalid UTF-8 returned from plugin")?;
                gob_drop.call(&mut *store, ret_h)?;
                Ok(text)
            }
            Err(e) => Err(e),
        };
        gob_drop.call(&mut *store, arg)?;
        out
    };

    // 1. Repeated scalar + String -> String Reactor invocations with stable memory and zero leaks.
    let pages_before = memory.size(&store);
    let mut last_score = 0;
    for i in 0..200 {
        store.set_fuel(NORMAL_FUEL)?;
        last_score = score.call(&mut store, (10, i % 5))?;
        let input = format!("  tick-{i}-世界  ");
        let ack = call_string(&mut store, &input)?;
        assert_eq!(ack, format!("ack:tick-{i}-世界"));
    }
    assert_eq!(last_score, 30); // tick 199: 199 % 5 == 4 -> 10 + 2*(1+2+3+4) = 30
    assert_eq!(
        memory.size(&store),
        pages_before,
        "memory must not grow across 200 calls"
    );
    assert_eq!(live_allocs.call(&mut store, ())?, 0, "zero Perceus leaks");
    assert_eq!(store.data().logs.len(), 200);
    assert_eq!(store.data().logs[0], "plugin saw: tick-0-世界\n");
    println!(
        "repeated 200 calls ok (pages={pages_before}, live_allocs=0, last_score={last_score})"
    );

    // 2. Fuel exhaustion trap on runaway script.
    store.set_fuel(RUNAWAY_FUEL)?;
    let fuel_err = burn_cpu
        .call(&mut store, 1_000_000)
        .expect_err("runaway must exhaust fuel");
    assert_eq!(
        fuel_err.downcast_ref::<Trap>(),
        Some(&Trap::OutOfFuel),
        "expected Trap::OutOfFuel, got: {fuel_err:?}"
    );
    println!("out-of-fuel trap caught cleanly");

    // 3. Sys.exit(code) caught cleanly without terminating the host process.
    store.set_fuel(NORMAL_FUEL)?;
    assert_eq!(check_code.call(&mut store, 0)?, 0);
    let exit_err = check_code
        .call(&mut store, 42)
        .expect_err("check_code(42) must unwind");
    assert_eq!(
        exit_err.downcast_ref::<PluginExit>().map(|e| e.0),
        Some(42),
        "expected PluginExit(42), got: {exit_err:?}"
    );
    println!("Sys.exit(42) trap caught cleanly");

    Ok(())
}
