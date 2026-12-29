//! IR-level unit tests and Core Wasm / LLVM end-to-end tests for Phase 2 pre-RC SROA (unboxing):
//! - Non-escaping `StructNew` (tuples, plain structs, unit fields, branch merges, self-swaps)
//! - Non-escaping `EnumNew` (`Option`, `Result`, `Step`, straight-line and dynamic merges)
//! - Nested non-RC aggregates (`Option[(i64, i64)]`, `((a, b), c)`) without dummy heap allocs
//! - Phase 1 inliner + Phase 2 SROA synergy (`FnEffectFlags::ALLOCATES` cleared)
//! - `count_divisors` / `strip_factor` (`playground/euler.gob` p12)
//! - Negative escape, limit, `handle` boundary, and dynamic-tag RC-payload safety tests
//! - Perceus RC leak/double-drop/UAF verification and Wasm/LLVM parity across scalar widths & floats

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::{
    FnEffectFlags, IrInst, IrModule, OptOptions, lower_program, lower_program_raw, optimize_pre_rc,
};
use gobln_llvm::{EmitMode, OptLevel, emit_llvm_ir, optimize_llvm_ir};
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
    let dir = std::env::temp_dir().join(format!("gobln_ir_sroa_{tag}_{}_{id}", std::process::id()));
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

fn count_struct_new(f: &gobln_ir::IrFunction) -> usize {
    f.blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| matches!(i, IrInst::StructNew { .. }))
        .count()
}

fn count_enum_new(f: &gobln_ir::IrFunction) -> usize {
    f.blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| matches!(i, IrInst::EnumNew { .. }))
        .count()
}

fn count_calls(f: &gobln_ir::IrFunction) -> usize {
    f.blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| matches!(i, IrInst::Call { .. }))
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
    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(c)) => *c,
            None => panic!("wasmtime trapped unexpectedly: {err:?}"),
        },
    };
    let live = live_fn.call(&mut store, ()).expect("live_allocs");
    let text = String::from_utf8(store.into_data()).expect("utf8 stdout");
    (exit_code, text, live)
}

fn verify_llvm_opt(src: &str) {
    let ast = parse_source("test.gob", src).expect("parse ok");
    let typed = check_program("test.gob", src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let _opt_ll = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("LLVM opt -O2 verifier must pass");
}

fn run_native(tag: &str, src: &str) -> (i32, String) {
    let bin = gob_binary();
    let dir = fresh_temp_dir(tag);
    let file = dir.join(format!("{tag}.gob"));
    fs::write(&file, src).expect("write source");
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .output()
        .expect("run gob native");
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        code == 0,
        "native run `{tag}` failed (code={code}):\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let _ = fs::remove_dir_all(&dir);
    (code, stdout)
}

#[test]
fn sroa_tuples_structs_unit_merges_and_effect_preservation() {
    let src = r#"
type Point = (x: i64, y: i64);

fn bump() -> i64 with(Console) {
  Console::println("bump");
  7
}

fn local_tuple(x: i64, y: i64) -> i64 {
  let (a, b) = (x + 1, y + 2);
  a + b
}

fn local_struct(x: i64, y: i64) -> i64 {
  let p = Point(x: x, y: y);
  p.x * 3 + p.y
}

fn branch_tuple(c: bool, x: i64, y: i64) -> i64 {
  let p = if c { (x, y) } else { (y, x) };
  p.0 * 10 + p.1
}

fn swap_loop(x: i64, y: i64, n: i64) -> i64 {
  let (a, b) = foldb(0..n, (x, y), |p, _| Step::Continue((p.1, p.0)));
  a * 10 + b
}

fn unit_tuple(x: i64) -> i64 {
  let (a, _) = (x + 5, ());
  a
}

fn effect_tuple(x: i64) -> i64 with(Console) {
  let (a, _) = (x, bump());
  a
}

fn main() with(Console) {
  let r1 = local_tuple(10, 20);
  let r2 = local_struct(4, 5);
  let r3 = branch_tuple(false, 2, 9);
  let r4 = swap_loop(1, 3, 5);
  let r5 = unit_tuple(7);
  let r6 = effect_tuple(42);
  Console::println("{r1},{r2},{r3},{r4},{r5},{r6}");
}
"#;

    let no_sroa = OptOptions {
        sroa: false,
        ..OptOptions::default()
    };
    let with_sroa = OptOptions::default();
    let ir_before = opt_ir(src, &no_sroa);
    let ir_after = opt_ir(src, &with_sroa);

    for name in [
        "local_tuple",
        "local_struct",
        "branch_tuple",
        "swap_loop",
        "unit_tuple",
        "effect_tuple",
    ] {
        let before = count_struct_new(find_fn(&ir_before, name));
        let after = count_struct_new(find_fn(&ir_after, name));
        eprintln!("[SROA {name}] StructNew: {before} -> {after}");
        assert!(
            before >= 1,
            "{name} should construct a StructNew when sroa=false"
        );
        assert_eq!(after, 0, "{name} should have 0 StructNew when sroa=true");
    }

    // `local_tuple`, `local_struct`, `branch_tuple`, `swap_loop`, `unit_tuple` must lose ALLOCATES!
    for name in [
        "local_tuple",
        "local_struct",
        "branch_tuple",
        "swap_loop",
        "unit_tuple",
    ] {
        assert!(
            !find_fn(&ir_after, name)
                .effects
                .contains(FnEffectFlags::ALLOCATES),
            "{name} should no longer carry ALLOCATES after SROA"
        );
    }

    // Wasm + LLVM + native execution check (verifying `bump` still runs once!).
    let (wcode, wout, wlive) = run_wasm_checked(src);
    assert_eq!(wcode, 0);
    assert_eq!(wlive, 0);
    assert_eq!(wout, "bump\n33,17,92,31,12,42\n");
    verify_llvm_opt(src);
    let (_, nout) = run_native("sroa_structs", src);
    assert_eq!(nout, wout);
}

#[test]
fn sroa_option_result_nested_inline_synergy_and_euler_p12() {
    let src = r#"
fn helper_pair(a: i64, b: i64) -> (i64, i64) {
  (a + b, a - b)
}

fn helper_opt(x: i64) -> Option[i64] {
  if x > 0 { Option::Some(x * 2) } else { Option::None }
}

fn opt_known(x: i64) -> i64 {
  match Option::Some(x + 1) {
    Option::Some(v) -> v * 3,
    Option::None -> -1,
  }
}

fn opt_dynamic(c: bool, x: i64) -> i64 {
  let o = if c { Option::Some(x) } else { Option::None };
  match o {
    Option::Some(v) -> v + 10,
    Option::None -> 0,
  }
}

fn result_dynamic(c: bool, x: i64) -> i64 {
  let r: Result[i64, i64] = if c { Result::Ok(x) } else { Result::Err(x + 100) };
  match r {
    Result::Ok(v) -> v,
    Result::Err(e) -> e,
  }
}

fn nested_tuple(a: i64, b: i64, c: i64) -> i64 {
  let t = ((a, b), c);
  let inner = t.0;
  inner.0 + inner.1 + t.1
}

fn opt_nested_pair(c: bool, x: i64, y: i64) -> i64 {
  let o: Option[(i64, i64)] = if c { Option::Some((x, y)) } else { Option::None };
  match o {
    Option::Some((a, b)) -> a * 100 + b,
    Option::None -> -1,
  }
}

fn inline_pair_caller(a: i64, b: i64) -> i64 {
  let (s, d) = helper_pair(a, b);
  s * d
}

fn inline_opt_caller(x: i64) -> i64 {
  match helper_opt(x) {
    Option::Some(v) -> v + 1,
    Option::None -> 0,
  }
}

fn strip_factor(n: i64, factor: i64) -> (i64, i64) {
  let (rem, exp, _) = foldb(0.., (n, 0, factor), |(rem, exp, f), _| {
    if rem % f == 0 {
      Step::Continue((rem / f, exp + 1, f))
    } else {
      Step::Stop((rem, exp, f))
    }
  });
  (rem, exp)
}

fn count_divisors(n: i64) -> i64 {
  if n <= 0 { return 0; }
  let (odd_part, exp_two) = strip_factor(n, 2);
  let (_, _, total) = foldb(0.., (odd_part, 3, exp_two + 1), |(rem, divisor, total), _| {
    if rem / divisor >= divisor {
      if rem % divisor == 0 {
        let (next_rem, exp) = strip_factor(rem, divisor);
        Step::Continue((next_rem, divisor + 2, total * (exp + 1)))
      } else {
        Step::Continue((rem, divisor + 2, total))
      }
    } else if rem > 1 {
      Step::Stop((rem, divisor, total * 2))
    } else {
      Step::Stop((rem, divisor, total))
    }
  });
  total
}

fn main() with(Console) {
  let a = opt_known(5);
  let b = opt_dynamic(true, 7) + opt_dynamic(false, 7);
  let c = result_dynamic(true, 3) + result_dynamic(false, 4);
  let d = nested_tuple(1, 2, 3);
  let e = opt_nested_pair(true, 4, 5) + opt_nested_pair(false, 4, 5);
  let f = inline_pair_caller(9, 4);
  let g = inline_opt_caller(6) + inline_opt_caller(-1);
  let h = count_divisors(28) + count_divisors(360);
  Console::println("{a},{b},{c},{d},{e},{f},{g},{h}");
}
"#;

    let no_sroa = OptOptions {
        sroa: false,
        ..OptOptions::default()
    };
    let with_sroa = OptOptions::default();
    let ir_before = opt_ir(src, &no_sroa);
    let ir_after = opt_ir(src, &with_sroa);

    for name in [
        "opt_known",
        "opt_dynamic",
        "result_dynamic",
        "nested_tuple",
        "opt_nested_pair",
        "inline_pair_caller",
        "inline_opt_caller",
        "count_divisors",
    ] {
        let fb = find_fn(&ir_before, name);
        let fa = find_fn(&ir_after, name);
        eprintln!(
            "[SROA {name}] StructNew: {} -> {}, EnumNew: {} -> {}, calls: {} -> {}",
            count_struct_new(fb),
            count_struct_new(fa),
            count_enum_new(fb),
            count_enum_new(fa),
            count_calls(fb),
            count_calls(fa),
        );
        assert_eq!(
            count_struct_new(fa),
            0,
            "{name} must have 0 StructNew after SROA"
        );
        assert_eq!(
            count_enum_new(fa),
            0,
            "{name} must have 0 EnumNew after SROA"
        );
        assert!(
            !fa.effects.contains(FnEffectFlags::ALLOCATES),
            "{name} must clear ALLOCATES after SROA"
        );
    }

    // Verify constant-tag branch folding eliminated the dead None arm in `opt_known`.
    assert_eq!(find_fn(&ir_after, "opt_known").blocks.len(), 1);
    assert_eq!(count_calls(find_fn(&ir_after, "inline_pair_caller")), 0);
    assert_eq!(count_calls(find_fn(&ir_after, "inline_opt_caller")), 0);
    assert_eq!(count_calls(find_fn(&ir_after, "count_divisors")), 0);

    let (wcode, wout, wlive) = run_wasm_checked(src);
    assert_eq!(wcode, 0);
    assert_eq!(wlive, 0);
    // a=18, b=17, c=107, d=6, e=404, f=65, g=13, h=6+24=30
    assert_eq!(wout, "18,17,107,6,404,65,13,30\n");
    verify_llvm_opt(src);
    let (_, nout) = run_native("sroa_enums_p12", src);
    assert_eq!(nout, wout);
}

#[test]
fn sroa_negative_escape_limits_and_handle_boundary() {
    let src = r#"
type Big9 = (a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64, h: i64, i: i64);

effect Ask {
  fn get() -> i64;
}

fn ret_tuple(x: i64, y: i64) -> (i64, i64) {
  (x, y)
}

fn ret_triple(x: i64, y: i64, z: i64) -> (i64, i64, i64) {
  (x, y, z)
}

fn ret_opt(c: bool, x: i64) -> Option[i64] {
  if c { Option::Some(x) } else { Option::None }
}

fn consume_pair_rec(p: (i64, i64), n: i64) -> i64 {
  if n <= 0 { p.0 + p.1 } else { consume_pair_rec((p.0 + 1, p.1), n - 1) }
}

fn pass_to_rec(x: i64) -> i64 {
  let p = (x, 2);
  consume_pair_rec(p, 3)
}

fn store_in_vec(x: i64) -> i64 {
  let p = (x, x + 1);
  let v: Vec[(i64, i64)] = [p];
  v[0].0 + v[0].1
}

fn ret_opt_rec(c: bool, x: i64, n: i64) -> Option[i64] {
  if n > 0 { ret_opt_rec(c, x + 1, n - 1) } else if c { Option::Some(x) } else { Option::None }
}

fn merge_with_call(c: bool, x: i64) -> i64 {
  let o = if c { Option::Some(x) } else { ret_opt_rec(true, 99, 1) };
  match o {
    Option::Some(v) -> v,
    Option::None -> 0,
  }
}

fn over_field_limit(x: i64) -> i64 {
  let b = Big9(a: x, b: 1, c: 2, d: 3, e: 4, f: 5, g: 6, h: 7, i: 8);
  b.a + b.i
}

fn cross_handle(x: i64) -> i64 {
  let p = (x, x + 10);
  handle {
    let a = Ask::get();
    a + p.0 + p.1
  } {
    Ask::get() -> resume(p.0 * 2)
  }
}

fn main() with(Console) {
  let t = ret_tuple(3, 4);
  let t3 = ret_triple(1, 2, 3);
  let o = ret_opt(true, 11).get_or(0);
  let r1 = pass_to_rec(10);
  let r2 = store_in_vec(5);
  let r3 = merge_with_call(false, 7);
  let r4 = over_field_limit(2);
  let r5 = cross_handle(6);
  Console::println("{t.0 + t.1},{o},{r1},{r2},{r3},{r4},{r5},{t3.0 + t3.1 + t3.2}");
}
"#;

    let with_sroa = OptOptions::default();
    let ir = opt_ir(src, &with_sroa);

    // Direct-call 2..=4-tuple returns are legitimately unboxed by `unbox_direct_2tuple_returns`
    // after `run_sroa` finishes inside `optimize_pre_rc`.
    let rt = find_fn(&ir, "ret_tuple");
    assert!(
        rt.ret_multi_types(&ir.structs).is_some(),
        "direct-call 2-tuple return should use multi-value ABI"
    );
    assert_eq!(
        count_struct_new(rt),
        0,
        "unboxed direct-call 2-tuple return must have 0 StructNew"
    );
    let rt3 = find_fn(&ir, "ret_triple");
    assert_eq!(
        rt3.ret_multi_types(&ir.structs).map(|v| v.len()),
        Some(3),
        "direct-call 3-tuple return should use multi-value ABI"
    );
    assert_eq!(
        count_struct_new(rt3),
        0,
        "unboxed direct-call 3-tuple return must have 0 StructNew"
    );
    assert!(
        count_enum_new(find_fn(&ir, "ret_opt")) >= 1,
        "returned Option must stay boxed"
    );
    assert!(
        count_struct_new(find_fn(&ir, "pass_to_rec")) >= 1,
        "tuple passed to recursive un-inlined call must stay boxed"
    );
    assert!(
        count_struct_new(find_fn(&ir, "store_in_vec")) >= 1,
        "tuple stored in escaping Vec must stay boxed"
    );
    assert!(
        count_enum_new(find_fn(&ir, "merge_with_call")) >= 1,
        "Option merged with call result must stay boxed"
    );
    assert!(
        count_struct_new(find_fn(&ir, "over_field_limit")) >= 1,
        "struct exceeding sroa_max_fields (8) must stay boxed"
    );

    // Also check `sroa_max_variants` / `sroa_max_payload_slots` limits explicitly.
    let tight_limits = OptOptions {
        sroa_max_variants: 1,
        sroa_max_payload_slots: 1,
        ..OptOptions::default()
    };
    let opt_limit_src = r#"
fn opt_dyn(c: bool, x: i64) -> i64 {
  let o = if c { Option::Some(x) } else { Option::None };
  match o { Option::Some(v) -> v, Option::None -> 0 }
}
fn opt_pair(c: bool, x: i64, y: i64) -> i64 {
  let o: Option[(i64, i64)] = if c { Option::Some((x, y)) } else { Option::None };
  match o { Option::Some((a, b)) -> a + b, Option::None -> 0 }
}
fn main() {
  let _ = opt_dyn(true, 1) + opt_pair(true, 2, 3);
}
"#;
    let ir_tight = opt_ir(opt_limit_src, &tight_limits);
    assert!(
        count_enum_new(find_fn(&ir_tight, "opt_dyn")) >= 1,
        "enum exceeding sroa_max_variants must stay boxed"
    );
    assert!(
        count_enum_new(find_fn(&ir_tight, "opt_pair")) >= 1,
        "enum exceeding sroa_max_payload_slots must stay boxed"
    );

    let (wcode, wout, wlive) = run_wasm_checked(src);
    assert_eq!(wcode, 0);
    // Both `Vec[StructPtr]` (`store_in_vec`) and `EffectDict` captured `env_ptr` (`cross_handle`)
    // are now freed recursively with zero leaked allocations.
    assert_eq!(wlive, 0);
    // t=7, o=11, r1=15, r2=11, r3=100, r4=10, r5=12+6+16=34, t3=6
    assert_eq!(wout, "7,11,15,11,100,10,34,6\n");
    verify_llvm_opt(src);
    let (_, nout) = run_native("sroa_negative", src);
    assert_eq!(nout, wout);
}

#[test]
fn sroa_scalar_widths_float_sign_nan_and_perceus_rc_safety() {
    let src = r#"
use std::testing::assert;

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn scalar_mix(c: bool) -> i64 {
  let p = (true, 7u8, 42u32, 9usize, 123i64, -0.0f64, 0.0f32 / 0.0f32);
  let o: Option[f64] = if c { Option::Some(p.5) } else { Option::None };
  let bits = match o {
    Option::Some(f) -> bitcast[u64](f),
    Option::None -> 0u64,
  };
  let is_neg_zero = bits == 9223372036854775808u64;
  // In Gobln's unified total order, NaN == NaN; verify NaN exponent bits via bitcast[u32].
  let nan_bits = bitcast[u32](p.6);
  let nan_ok = p.6 == p.6 && (nan_bits & 2139095040u32) == 2139095040u32;
  if p.0 && is_neg_zero && nan_ok {
    (p.1 as i64) + (p.2 as i64) + (p.3 as i64) + p.4
  } else {
    -1
  }
}

fn rc_work() -> i64 {
  // 1. Non-escaping tuple with String + i64 (both used AND unused String drop!)
  let s1 = "hello_sroa_1";
  let t1 = (s1, 10);
  let v1 = (len(t1.0) as i64) + t1.1;

  let s2 = "drop_me_unused_string";
  let t2 = (s2, 20);
  let v2 = t2.1;

  // 2. Non-escaping tuple with String + Vec[i64]
  let sv: Vec[i64] = [1, 2, 3];
  let t3 = ("vec_owner", sv);
  let v3 = (len(t3.0) as i64) + (len(t3.1) as i64);

  // 3. Straight-line known-tag Option[String]
  let o_known = Option::Some("single_tag_owned");
  let v4 = match o_known {
    Option::Some(s) -> len(s) as i64,
    Option::None -> 0,
  };

  // 4. Dynamic-tag Option[String] & Result[String, String] across 150 iterations
  //    (conservatively kept boxed because rc.rs has no tag-guarded drops).
  let v5 = fold(0..150, 0, |acc, i| {
    let o: Option[String] = if i % 2 == 0 {
      Option::Some("even:{i}")
    } else {
      Option::None
    };
    let r: Result[String, String] = if i % 3 == 0 {
      Result::Ok("ok:{i}")
    } else {
      Result::Err("err:{i}")
    };
    let lo = match o {
      Option::Some(s) -> len(s) as i64,
      Option::None -> 0,
    };
    let lr = match r {
      Result::Ok(s) -> len(s) as i64,
      Result::Err(e) -> len(e) as i64,
    };
    acc + (if lo > 0 { 1 } else { 0 }) + (if lr > 0 { 1 } else { 0 })
  });

  // 5. foldb loop (150 iterations) with tuple state mixing i64 and String (full + early Stop).
  let (c1, st1) = foldb(0..150, (0, "init"), |(cnt, s), i| {
    let next_s = if i % 2 == 0 { "a:{i}" } else { s };
    Step::Continue((cnt + 1, next_s))
  });
  let (c2, st2) = foldb(0..150, (0, "start"), |(cnt, s), i| {
    if i == 50 {
      Step::Stop((cnt, s))
    } else {
      Step::Continue((cnt + 1, "b:{i}"))
    }
  });

  v1 + v2 + v3 + v4 + v5 + c1 + (if len(st1) > 0usize { 1 } else { 0 }) + c2 + (if len(st2) > 0usize { 1 } else { 0 })
}

fn main() with(Ffi, Console) {
  let before = gob_get_live_allocs();
  let sc = scalar_mix(true);
  let rc = rc_work();
  let after = gob_get_live_allocs();
  assert(after == before);
  Console::println("sroa-rc-ok:{sc}:{rc}");
}
"#;

    // Verify dynamic-tag Option[String] stays boxed conservatively (rc.rs contract).
    let rc_only_src = r#"
fn dyn_opt_str(c: bool, s: String) -> usize {
  let o: Option[String] = if c { Option::Some(s) } else { Option::None };
  match o {
    Option::Some(v) -> len(v),
    Option::None -> 0usize,
  }
}
fn main() {
  let _ = dyn_opt_str(true, "hi");
}
"#;
    let ir_rc = opt_ir(rc_only_src, &OptOptions::default());
    assert!(
        count_enum_new(find_fn(&ir_rc, "dyn_opt_str")) >= 1,
        "dynamic-tag Option[String] must stay boxed conservatively because rc.rs lacks tag-guarded drops"
    );

    // Verify LLVM IR passes `opt -O2` and native binary executes with `gob_get_live_allocs() == before`.
    verify_llvm_opt(src);
    let (_, nout) = run_native("sroa_rc", src);
    // sc = 7 + 42 + 9 + 123 = 181
    // rc = (12+10) + 20 + (9+3) + 16 + (75+150) + 150 + 1 + 50 + 1 = 497
    assert_eq!(nout, "sroa-rc-ok:181:497\n");

    // Also run pure-Gobln version (no extern FFI) on Core Wasm + validate + check __gob_live_allocs == 0!
    let wasm_src = src
        .replace(
            r#"extern "C" {
  fn gob_get_live_allocs() -> i64;
}

"#,
            "",
        )
        .replace(
            r#"fn main() with(Ffi, Console) {
  let before = gob_get_live_allocs();
  let sc = scalar_mix(true);
  let rc = rc_work();
  let after = gob_get_live_allocs();
  assert(after == before);
  Console::println("sroa-rc-ok:{sc}:{rc}");
}"#,
            r#"fn main() with(Console) {
  let sc = scalar_mix(true);
  let rc = rc_work();
  Console::println("sroa-rc-ok:{sc}:{rc}");
}"#,
        );
    let (wcode, wout, wlive) = run_wasm_checked(&wasm_src);
    assert_eq!(wcode, 0);
    assert_eq!(wlive, 0);
    assert_eq!(wout, nout);
}
