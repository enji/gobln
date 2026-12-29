//! IR-level unit tests and Core Wasm / LLVM end-to-end tests for Phase 1 IR optimization:
//! - Function purity / effect flags (`FnEffectFlags`)
//! - Pre-RC bounded inliner (single-eval, fresh IDs, SCC recursion guard, depth/size limits)
//! - Copy propagation & constant folding (exact width/signedness, `usize` portability, IEEE 754 floats)
//! - Pre-RC intra-procedural DCE (cascading pure dead code, unreachable blocks, preserving effects/traps)

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::{
    FnEffectFlags, IrBinOp, IrInst, IrModule, OptOptions, compute_fn_effect_flags, lower_program,
    lower_program_raw, optimize_pre_rc, total_ir_ops,
};
use gobln_llvm::{OptLevel, emit_llvm_ir, optimize_llvm_ir};
use gobln_wasm::emit_wasm;
use wasmtime::{Caller, Engine, Linker, Module, Store};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

#[derive(Debug)]
struct ProcExit(i32);

impl std::fmt::Display for ProcExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}

impl std::error::Error for ProcExit {}

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_ir_opt1_{tag}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let rt_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(&manifest_dir)
            .status()
            .expect("build gobln-runtime");
        assert!(rt_status.success());
        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("build gob");
        assert!(cli_status.success());
        manifest_dir.join("target/debug/gob")
    })
}

fn raw_ir(src: &str) -> IrModule {
    let ast = parse_source("test.gob", src).expect("parse ok");
    let typed = check_program("test.gob", src, &ast).expect("typeck ok");
    let mut ir = lower_program_raw(&typed);
    let _ = compute_fn_effect_flags(&mut ir);
    ir
}

fn opt_ir(src: &str, opts: &OptOptions) -> IrModule {
    let ast = parse_source("test.gob", src).expect("parse ok");
    let typed = check_program("test.gob", src, &ast).expect("typeck ok");
    let mut ir = lower_program_raw(&typed);
    optimize_pre_rc(&mut ir, opts);
    ir
}

fn find_fn<'a>(ir: &'a IrModule, name: &str) -> &'a gobln_ir::IrFunction {
    ir.functions
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("function `{name}` not found"))
}

fn count_insts(func: &gobln_ir::IrFunction, pred: impl Fn(&IrInst) -> bool) -> usize {
    func.blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| pred(i))
        .count()
}

fn run_wasm_checked(src: &str) -> (i32, String, i32) {
    let ast = parse_source("test.gob", src).expect("parse ok");
    let typed = check_program("test.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let wasm_bytes = emit_wasm(&ir);
    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("emitted .wasm must pass wasmparser validation");

    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).expect("wasmtime load");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, Vec<u8>>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("register proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, Vec<u8>>,
             _fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten: i32|
             -> i32 {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
                let mut total = 0u32;
                for i in 0..iovs_len {
                    let base = (iovs + i * 8) as usize;
                    let mut buf = [0u8; 8];
                    mem.read(&caller, base, &mut buf).unwrap();
                    let ptr = u32::from_le_bytes(buf[0..4].try_into().unwrap()) as usize;
                    let len = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as usize;
                    let mut data = vec![0u8; len];
                    mem.read(&caller, ptr, &mut data).unwrap();
                    caller.data_mut().extend_from_slice(&data);
                    total += len as u32;
                }
                mem.write(&mut caller, nwritten as usize, &total.to_le_bytes())
                    .unwrap();
                0
            },
        )
        .expect("register fd_write");

    let mut store = Store::new(&engine, Vec::new());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let live_fn = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");
    let code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(c)) => *c,
            None => panic!("wasmtime trapped unexpectedly: {err:?}"),
        },
    };
    let live = live_fn.call(&mut store, ()).expect("live_allocs");
    let stdout = String::from_utf8(store.into_data()).expect("utf8 stdout");
    (code, stdout, live)
}

#[test]
fn ir_fn_effect_flags_classification_and_propagation() {
    let src = r#"
use std::float;
use std::io::Console;

type Pair = (a: i64, b: i64);

fn pure_leaf(x: i64, y: i64) -> i64 {
  x * 2 + y
}

fn pure_caller(x: i64) -> i64 {
  pure_leaf(x, 3) + 1
}

fn may_div(a: i64, b: i64) -> i64 {
  a / b
}

fn self_rec(n: i64) -> i64 with(Diverge) {
  if n <= 0 { 0 } else { self_rec(n - 1) }
}

fn mut_a(n: i64) -> i64 with(Diverge) {
  if n <= 0 { 0 } else { mut_b(n - 1) }
}

fn mut_b(n: i64) -> i64 with(Diverge) {
  if n <= 0 { 1 } else { mut_a(n - 1) }
}

fn io_leaf() with(Console) {
  Console::println("hi");
}

fn io_caller() with(Console) {
  io_leaf();
}

fn alloc_pure(x: i64) -> Pair {
  Pair(x, x + 1)
}
"#;
    let ir = raw_ir(src);

    assert!(find_fn(&ir, "pure_leaf").effects.is_pure_total());
    assert!(find_fn(&ir, "pure_caller").effects.is_pure_total());

    let div_fx = find_fn(&ir, "may_div").effects;
    assert!(div_fx.contains(FnEffectFlags::MAY_TRAP));
    assert!(!div_fx.is_pure_total());

    assert!(
        find_fn(&ir, "self_rec")
            .effects
            .contains(FnEffectFlags::MAY_DIVERGE)
    );
    assert!(
        find_fn(&ir, "mut_a")
            .effects
            .contains(FnEffectFlags::MAY_DIVERGE)
    );
    assert!(
        find_fn(&ir, "mut_b")
            .effects
            .contains(FnEffectFlags::MAY_DIVERGE)
    );

    let io_fx = find_fn(&ir, "io_leaf").effects;
    assert!(io_fx.contains(FnEffectFlags::HAS_SIDE_EFFECT));
    assert!(
        find_fn(&ir, "io_caller")
            .effects
            .contains(FnEffectFlags::HAS_SIDE_EFFECT)
    );

    let alloc_fx = find_fn(&ir, "alloc_pure").effects;
    assert!(alloc_fx.contains(FnEffectFlags::ALLOCATES));
    assert!(!alloc_fx.contains(FnEffectFlags::HAS_SIDE_EFFECT));
    assert!(alloc_fx.is_pure_total());
}

#[test]
fn ir_bounded_inliner_respects_limits_recursion_effects_and_fresh_ids() {
    // 1. Small helper inlined twice into one caller (0 calls left, distinct fresh IDs).
    let twice_src = r#"
fn add1(x: i64) -> i64 {
  x + 1
}

fn caller(a: i64, b: i64) -> i64 {
  add1(a) + add1(b)
}
"#;
    let before = raw_ir(twice_src);
    let after = opt_ir(twice_src, &OptOptions::default());
    let b_caller = find_fn(&before, "caller");
    let a_caller = find_fn(&after, "caller");
    assert_eq!(
        count_insts(b_caller, |i| matches!(i, IrInst::Call { .. })),
        2
    );
    assert_eq!(
        count_insts(a_caller, |i| matches!(i, IrInst::Call { .. })),
        0
    );
    eprintln!(
        "ir delta [inliner caller]: {} -> {} ops",
        total_ir_ops(b_caller),
        total_ir_ops(a_caller)
    );

    // 2. Large callee exceeding `inline_max_ops` stays a direct call.
    let big_src = r#"
fn big(x: i64) -> i64 {
  let a = x + 1;
  let b = a * 2;
  let c = b + 3;
  let d = c * 4;
  let e = d + 5;
  let f = e * 6;
  let g = f + 7;
  let h = g * 8;
  h + x
}

fn call_big(x: i64) -> i64 {
  big(x)
}
"#;
    let small_budget = OptOptions {
        inline_max_ops: 4,
        ..OptOptions::default()
    };
    let big_after = opt_ir(big_src, &small_budget);
    assert_eq!(
        count_insts(find_fn(&big_after, "call_big"), |i| matches!(
            i,
            IrInst::Call { .. }
        )),
        1,
        "callee exceeding inline_max_ops must NOT be inlined"
    );

    // 3. Depth cap: chain f -> g -> h with max_depth=1 only inlines 1 level per round.
    let chain_src = r#"
fn h(x: i64) -> i64 { x + 1 }
fn g(x: i64) -> i64 { h(x) + 2 }
fn f(x: i64) -> i64 { g(x) + 3 }
"#;
    let depth1 = OptOptions {
        max_rounds: 1,
        inline_max_depth: 1,
        ..OptOptions::default()
    };
    let chain_after = opt_ir(chain_src, &depth1);
    assert_eq!(
        count_insts(find_fn(&chain_after, "f"), |i| matches!(
            i,
            IrInst::Call { .. }
        )),
        1,
        "inline_max_depth=1 in 1 round must leave inner call to h"
    );

    // 4. Direct self-recursion and mutual recursion are NOT inlined.
    let rec_src = r#"
fn self_r(n: i64) -> i64 with(Diverge) {
  if n <= 0 { 0 } else { self_r(n - 1) }
}
fn m1(n: i64) -> i64 with(Diverge) {
  if n <= 0 { 0 } else { m2(n - 1) }
}
fn m2(n: i64) -> i64 with(Diverge) {
  if n <= 0 { 1 } else { m1(n - 1) }
}
"#;
    let rec_after = opt_ir(rec_src, &OptOptions::default());
    assert!(
        count_insts(find_fn(&rec_after, "self_r"), |i| matches!(
            i,
            IrInst::Call { .. }
        )) >= 1
    );
    assert!(
        count_insts(find_fn(&rec_after, "m1"), |i| matches!(
            i,
            IrInst::Call { .. }
        )) >= 1
    );
    assert!(
        count_insts(find_fn(&rec_after, "m2"), |i| matches!(
            i,
            IrInst::Call { .. }
        )) >= 1
    );

    // 5. Effectful callee (`Console.println` / `EffectCall`) is NOT inlined.
    let eff_src = r#"
use std::float;
use std::io::Console;
fn eff_fn() with(Console) {
  Console::println("x");
}
fn call_eff() with(Console) {
  eff_fn();
}
"#;
    let eff_after = opt_ir(eff_src, &OptOptions::default());
    assert_eq!(
        count_insts(find_fn(&eff_after, "call_eff"), |i| matches!(
            i,
            IrInst::Call { .. }
        )),
        1,
        "effectful callee must NOT be inlined"
    );
}

#[test]
fn ir_const_fold_copy_prop_and_dce_deltas_and_safety() {
    // 1. Folding + copy prop + dead pure chain + dead pure call collapse cleanly.
    let fold_src = r#"
fn helper(x: i64) -> i64 {
  x * 3 + 4
}

fn folded(x: i64) -> i64 {
  let a = 2 + 3;
  let b = a * 4;
  let c = b;
  let dead1 = x + 1;
  let dead2 = dead1 * 2;
  let _ = helper(x);
  let _ = dead2;
  if true { c + 10 } else { 999 }
}
"#;
    let before = raw_ir(fold_src);
    let after = opt_ir(fold_src, &OptOptions::default());
    let bf = find_fn(&before, "folded");
    let af = find_fn(&after, "folded");
    assert!(total_ir_ops(af) < total_ir_ops(bf), "expected IR shrinkage");
    assert_eq!(af.blocks.len(), 1, "dead else branch must be pruned");
    assert_eq!(count_insts(af, |i| matches!(i, IrInst::Call { .. })), 0);
    assert_eq!(count_insts(af, |i| matches!(i, IrInst::BinOp { .. })), 0);
    assert!(count_insts(af, |i| matches!(i, IrInst::ConstI64 { val: 30, .. })) >= 1);
    eprintln!(
        "ir delta [folded]: {} -> {} ops ({} -> {} blocks)",
        total_ir_ops(bf),
        total_ir_ops(af),
        bf.blocks.len(),
        af.blocks.len()
    );

    // 2. Non-foldable dangerous ops & side-effect/trap preservation in DCE.
    let keep_src = r#"
use std::float;
use std::io::Console;

fn div_zero() -> i64 {
  1 / 0
}

fn rem_zero() -> i64 {
  1 % 0
}

fn min_div() -> i64 {
  (-9223372036854775807 - 1) / -1
}

fn min_rem() -> i64 {
  (-9223372036854775807 - 1) % -1
}

fn big_shift() -> i64 {
  1 << 64
}

fn dead_effects_and_traps(x: i64, y: i64) with(Console) {
  let _ = x / y;
  Console::println("keep");
}

fn usize_wide() -> usize {
  4294967296usize + 1usize
}
"#;
    let k_after = opt_ir(keep_src, &OptOptions::default());
    assert_eq!(
        count_insts(find_fn(&k_after, "div_zero"), |i| matches!(
            i,
            IrInst::BinOp {
                op: IrBinOp::Div,
                ..
            }
        )),
        1
    );
    assert_eq!(
        count_insts(find_fn(&k_after, "rem_zero"), |i| matches!(
            i,
            IrInst::BinOp {
                op: IrBinOp::Rem,
                ..
            }
        )),
        1
    );
    assert_eq!(
        count_insts(find_fn(&k_after, "min_div"), |i| matches!(
            i,
            IrInst::BinOp {
                op: IrBinOp::Div,
                ..
            }
        )),
        1
    );
    assert_eq!(
        count_insts(find_fn(&k_after, "min_rem"), |i| matches!(
            i,
            IrInst::BinOp {
                op: IrBinOp::Rem,
                ..
            }
        )),
        1
    );
    assert_eq!(
        count_insts(find_fn(&k_after, "big_shift"), |i| matches!(
            i,
            IrInst::BinOp {
                op: IrBinOp::Shl,
                ..
            }
        )),
        1
    );
    assert_eq!(
        count_insts(find_fn(&k_after, "usize_wide"), |i| matches!(
            i,
            IrInst::BinOp {
                op: IrBinOp::Add,
                ..
            }
        )),
        1,
        "width-sensitive usize arithmetic above u32::MAX must NOT fold"
    );
    let de = find_fn(&k_after, "dead_effects_and_traps");
    assert_eq!(
        count_insts(de, |i| matches!(
            i,
            IrInst::BinOp {
                op: IrBinOp::Div,
                ..
            }
        )),
        1
    );
    assert_eq!(
        count_insts(de, |i| matches!(i, IrInst::EffectCall { .. })),
        1
    );

    // 3. Inlined + folded + DCE'd chain representative op-count delta
    let pipe_src = r#"
fn double(x: i64) -> i64 { x * 2 }
fn bump(x: i64) -> i64 { x + 3 }
fn compute(x: i64) -> i64 {
  let unused_pair = (x, x + 1);
  let _ = unused_pair;
  bump(double(5)) + x
}
"#;
    let pb = raw_ir(pipe_src);
    let pa = opt_ir(pipe_src, &OptOptions::default());
    eprintln!(
        "ir delta [compute]: {} -> {} ops",
        total_ir_ops(find_fn(&pb, "compute")),
        total_ir_ops(find_fn(&pa, "compute"))
    );
    assert!(total_ir_ops(find_fn(&pa, "compute")) < total_ir_ops(find_fn(&pb, "compute")));
    assert_eq!(
        count_insts(find_fn(&pa, "compute"), |i| matches!(
            i,
            IrInst::StructNew { .. }
        )),
        0
    );
}

#[test]
fn e2e_phase1_semantics_rc_parity_wasm_and_llvm() {
    let src = r#"
use std::float;
use std::io::Console;

fn dup_use(x: i64) -> i64 {
  x + x
}

fn emit_and_get(v: i64) -> i64 with(Console) {
  Console::println("bump");
  v
}

fn make_pair_and_drop(x: i64) -> i64 {
  let dead = (x, x + 1, "unused".append("-str"));
  let _ = dead;
  x + 10
}

fn greet(s: String) -> String {
  s.append("!")
}

fn loop_inline_rc(n: i64) -> usize {
  (0..n).fold(0usize, |acc, i| {
    let base = "hi-{i}";
    let g1 = greet(base);
    let g2 = greet("ok");
    let _ = make_pair_and_drop(i);
    acc + g1.len() + g2.len()
  })
}

fn main() with(Console, Diverge) {
  // Single-evaluation check: `emit_and_get(7)` prints "bump" EXACTLY ONCE even though `dup_use` reads `x + x`.
  let single = dup_use(emit_and_get(7));

  // Branch-folded dead trap does NOT fire.
  let safe_branch = if true { 42 } else { 1 / 0 };

  // IEEE 754 float edge cases preserved.
  let neg_zero = -0.0;
  let sum_zero = neg_zero + 0.0;
  let nan_val = 0.0 / 0.0;
  let nan_eq = nan_val == nan_val;
  let zero_inf = 0.0 * (1.0 / 0.0);
  let zero_inf_nan = float::is_nan(zero_inf);

  // Cast truncation preserved.
  let cast_v = (300i32 as u8) as i64;

  // Loop-carried accumulator NOT mis-propagated.
  let loop_sum = (0..10).fold(0, |acc, i| acc + i);

  // Inlined RC helpers over 120 iterations (zero leaks on Wasm and LLVM).
  let rc_len = loop_inline_rc(120);

  // Recursion check.
  fn fact(k: i64) -> i64 with(Diverge) {
    if k <= 1 { 1 } else { k * fact(k - 1) }
  }
  let f5 = fact(5);

  Console::println("{single},{safe_branch},{sum_zero},{nan_eq},{zero_inf_nan},{cast_v},{loop_sum},{rc_len},{f5}");
}
"#;
    // Note: Gobln uses unified total order on floats (`NaN == NaN` is true).
    let ast = parse_source("test.gob", src).expect("parse ok");
    let typed = check_program("test.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, gobln_llvm::EmitMode::Executable);
    let opt_ll =
        optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("LLVM IR must verify cleanly at O2");
    assert!(!opt_ll.is_empty());

    // 1. Core Wasm (validated + exact output + zero RC leaks)
    let (code, wasm_out, live) = run_wasm_checked(src);
    assert_eq!(code, 0);
    assert_eq!(live, 0, "expected zero Wasm Perceus RC leaks, found {live}");

    // 2. Native LLVM (`gob run --target native`)
    let dir = fresh_temp_dir("parity");
    let file = dir.join("parity.gob");
    fs::write(&file, src).expect("write parity.gob");
    let out = Command::new(gob_binary())
        .args(["exec", "--target", "native", file.to_str().unwrap()])
        .output()
        .expect("run native");
    assert!(
        out.status.success(),
        "native run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let native_out = String::from_utf8_lossy(&out.stdout).to_string();
    assert_eq!(
        wasm_out, native_out,
        "Core Wasm and LLVM outputs must match identically"
    );
    // "bump" must appear EXACTLY once!
    assert_eq!(
        wasm_out.matches("bump").count(),
        1,
        "side-effecting arg must evaluate exactly once:\n{wasm_out}"
    );
    assert!(
        wasm_out.contains("14,42,"),
        "unexpected output:\n{wasm_out}"
    );
    assert!(
        wasm_out.ends_with(",44,45,1090,120\n"),
        "unexpected tail output:\n{wasm_out}"
    );

    // 3. Explicit native `gob_get_live_allocs()` delta == 0 for 120-iteration inlined RC loop + dead alloc DCE
    let rc_native = r#"
use std::float;
use std::io::Console;
use std::testing::assert;

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn make_pair_and_drop(x: i64) -> i64 {
  let dead = (x, x + 1, "unused".append("-str"));
  let _ = dead;
  x + 10
}

fn greet(s: String) -> String {
  s.append("!")
}

fn work() -> usize {
  (0..120).fold(0usize, |acc, i| {
    let base = "hi-{i}";
    let g1 = greet(base);
    let g2 = greet("ok");
    let _ = make_pair_and_drop(i);
    acc + g1.len() + g2.len()
  })
}

fn main() with(Ffi, Console) {
  let before = gob_get_live_allocs();
  let r = work();
  let after = gob_get_live_allocs();
  assert(after == before);
  Console::println("{r}");
}
"#;
    let rc_file = dir.join("rc_native.gob");
    fs::write(&rc_file, rc_native).expect("write rc_native.gob");
    let rc_out = Command::new(gob_binary())
        .args(["exec", "--target", "native", rc_file.to_str().unwrap()])
        .output()
        .expect("run rc_native");
    assert!(
        rc_out.status.success(),
        "native RC check failed: {}",
        String::from_utf8_lossy(&rc_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&rc_out.stdout), "1090\n");

    let _ = fs::remove_dir_all(&dir);
}
