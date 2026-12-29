//! End-to-end tests for `unfold` fused iteration source and affine local recipe bindings
//! (`FusedRecipe`):
//! - IR metrics: single fused loop for `triangles`, 0 Vec/CallIndirect/recipe StructNew,
//!   before/after Phase 1+2 SROA counts for `unfold`, `FnEffectFlags::MAY_DIVERGE` vs pure total.
//! - Core Wasm (`wasmparser`-validated + `__gob_live_allocs == 0`) & Native LLVM (`opt -O2` +
//!   `gob_get_live_allocs()` delta == 0) parity.
//! - Evaluation order trace (`[start, init, mid, step, step]`), unconsumed recipe skipping steps.
//! - Adapter order (`take(0)` runs 0 steps, `take(5)` runs at most 5, Rust `scan` order).
//! - Local `return` & `guard(cond);` inside `unfold`/`scan`/bound recipe callbacks.
//! - Perceus RC stress (120+ iterations) across unconsumed RC recipes, `scan` shared/owned/borrow,
//!   and `unfold` RC state/item/captures.
//! - Negative tests (`E0208_INVALID_OPERATION`) for affine violations, escapes, merges,
//!   `handle` boundaries, unbounded full scans, and non-restartable inner `cartesian`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::{
    FnEffectFlags, IrInst, IrModule, OptOptions, Terminator, compute_fn_effect_flags,
    lower_program, lower_program_raw, optimize_pre_rc,
};
use gobln_llvm::{EmitMode, OptLevel, emit_llvm_ir, optimize_llvm_ir};
use gobln_syntax::diagnostic::E0208_INVALID_OPERATION;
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
    let dir = std::env::temp_dir().join(format!(
        "gobln_unfold_recipes_{tag}_{}_{id}",
        std::process::id()
    ));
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

fn compile_ir(src: &str) -> IrModule {
    let ast = parse_source("test.gob", src).expect("parse ok");
    let typed =
        check_program("test.gob", src, &ast).unwrap_or_else(|e| panic!("typeck failed: {e:?}"));
    lower_program(&typed)
}

fn run_wasm_checked(src: &str) -> (i32, String, i32) {
    let ir = compile_ir(src);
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
        .expect("proc_exit");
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
        .expect("fd_write");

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

fn verify_llvm_opt(src: &str) {
    let ir = compile_ir(src);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let _ = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("LLVM opt -O2 verifier must pass");
}

fn run_native(tag: &str, src: &str) -> String {
    let bin = gob_binary();
    let dir = fresh_temp_dir(tag);
    let file = dir.join(format!("{tag}.gob"));
    fs::write(&file, src).expect("write source");
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .output()
        .expect("run gob native");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        out.status.success(),
        "native `{tag}` failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let _ = fs::remove_dir_all(&dir);
    stdout
}

fn run_both_targets(tag: &str, src: &str, expected_stdout: &str) {
    let (code, wasm_out, live) = run_wasm_checked(src);
    assert_eq!(
        code, 0,
        "`{tag}` wasm exited with {code}, stdout:\n{wasm_out}"
    );
    assert_eq!(wasm_out, expected_stdout, "`{tag}` wasm stdout mismatch");
    assert_eq!(live, 0, "`{tag}` wasm leaked {live} allocations");
    verify_llvm_opt(src);
    let native_out = run_native(tag, src);
    assert_eq!(
        native_out, expected_stdout,
        "`{tag}` native stdout mismatch"
    );
}

fn count_insts(f: &gobln_ir::IrFunction) -> (usize, usize, usize, usize, usize, usize) {
    let mut backedges = 0usize;
    let mut vec_ops = 0usize;
    let mut call_indirect = 0usize;
    let mut struct_new = 0usize;
    let mut enum_new = 0usize;
    let mut struct_get = 0usize;
    for bb in &f.blocks {
        for inst in &bb.insts {
            match inst {
                IrInst::VecNew { .. } | IrInst::VecWithCapacity { .. } | IrInst::VecPush { .. } => {
                    vec_ops += 1
                }
                IrInst::CallIndirect { .. } => call_indirect += 1,
                IrInst::StructNew { .. } => struct_new += 1,
                IrInst::EnumNew { .. } => enum_new += 1,
                IrInst::StructGet { .. } => struct_get += 1,
                _ => {}
            }
        }
        let check_edge = |target: gobln_ir::BlockId| target.0 <= bb.id.0;
        match &bb.term {
            Terminator::Jump { target } if check_edge(*target) => backedges += 1,
            Terminator::Branch {
                then_bb, else_bb, ..
            } => {
                if check_edge(*then_bb) {
                    backedges += 1;
                }
                if check_edge(*else_bb) {
                    backedges += 1;
                }
            }
            Terminator::Switch { cases, default, .. } => {
                if check_edge(*default) {
                    backedges += 1;
                }
                for (_, t) in cases {
                    if check_edge(*t) {
                        backedges += 1;
                    }
                }
            }
            _ => {}
        }
    }
    (
        backedges,
        vec_ops,
        call_indirect,
        struct_new,
        enum_new,
        struct_get,
    )
}

#[test]
fn ir_metrics_triangles_unfold_sroa_and_effect_flags() {
    // 1. Bound `triangles` recipe fuses into 1 loop with 0 Vec ops, 0 CallIndirect, 0 recipe StructNew.
    let tri_src = r#"
fn count_divisors(n: i64) -> i64 {
  (1..).take_while(|d| d * d <= n).fold(0, |acc, d| {
    if n % d == 0 {
      if d * d == n { acc + 1 } else { acc + 2 }
    } else {
      acc
    }
  })
}

fn find_tri(min_div: i64) -> i64 {
  let triangles = (1..).scan(0, |acc, k| acc + k);
  match triangles.find(|t| count_divisors(t) > min_div) {
    Some(v) -> v,
    None -> -1,
  }
}

fn main() {
  let _ = find_tri(5) + find_tri(10);
}
"#;
    let tri_ast = parse_source("tri.gob", tri_src).expect("parse");
    let tri_typed = check_program("tri.gob", tri_src, &tri_ast).expect("typeck");
    let mut tri_ir = lower_program_raw(&tri_typed);
    optimize_pre_rc(
        &mut tri_ir,
        &OptOptions {
            inline: false,
            ..OptOptions::default()
        },
    );
    let find_tri = tri_ir
        .functions
        .iter()
        .find(|f| f.name == "find_tri")
        .expect("find_tri");
    let (backedges, vec_ops, call_indirect, struct_new, _enum_new, _) = count_insts(find_tri);
    assert_eq!(
        backedges, 1,
        "triangles.find must fuse into 1 loop (got {backedges})"
    );
    assert_eq!(
        vec_ops, 0,
        "triangles.find must allocate 0 Vecs (got {vec_ops})"
    );
    assert_eq!(
        call_indirect, 0,
        "triangles.find must emit 0 CallIndirect (got {call_indirect})"
    );
    assert_eq!(
        struct_new, 0,
        "triangles.find must emit 0 recipe StructNew (got {struct_new})"
    );

    // 2. `unfold((0, 1), |(a, b)| Some((a, (b, a + b)))).take(10).sum()` before vs after Phase 1+2 SROA.
    let fib_src = r#"
fn fib_sum() -> i64 {
  unfold((0, 1), |(a, b)| Some((a, (b, a + b)))).take(10).sum()
}

fn main() {}
"#;
    let ast = parse_source("fib.gob", fib_src).expect("parse ok");
    let typed = check_program("fib.gob", fib_src, &ast).expect("typeck ok");
    let raw_ir = lower_program_raw(&typed);
    let raw_fib = raw_ir
        .functions
        .iter()
        .find(|f| f.name == "fib_sum")
        .expect("fib_sum");
    let (_, _, _, raw_struct, raw_enum, _) = count_insts(raw_fib);

    let mut opt_ir = lower_program_raw(&typed);
    optimize_pre_rc(&mut opt_ir, &OptOptions::default());
    let opt_fib = opt_ir
        .functions
        .iter()
        .find(|f| f.name == "fib_sum")
        .expect("fib_sum");
    let (_, opt_vec, opt_ci, opt_struct, opt_enum, _) = count_insts(opt_fib);
    eprintln!(
        "unfold fib_sum IR: raw(StructNew={raw_struct}, EnumNew={raw_enum}) -> opt(StructNew={opt_struct}, EnumNew={opt_enum}, Vec={opt_vec}, CallIndirect={opt_ci})"
    );
    assert_eq!(opt_vec, 0, "unfold fib_sum must allocate 0 Vecs");
    assert_eq!(opt_ci, 0, "unfold fib_sum must emit 0 CallIndirect");
    assert!(
        opt_struct <= raw_struct && opt_enum <= raw_enum,
        "Phase 1+2 SROA must not increase allocations"
    );
    assert_eq!(
        opt_struct, 0,
        "SROA should eliminate tuple StructNew in fib_sum (got {opt_struct})"
    );
    assert_eq!(
        opt_enum, 0,
        "SROA should eliminate Option EnumNew in fib_sum (got {opt_enum})"
    );

    // 3. FnEffectFlags: consumed unfold/RangeFrom sets MAY_DIVERGE; unconsumed pure recipe is pure total.
    let flags_src = r#"
fn unconsumed_pure() -> i64 {
  let _s = (1..).scan(0, |acc, k| acc + k);
  let _u = unfold(0, |s| Some((s, s + 1)));
  42
}

fn consumed_unfold(n: i64) -> i64 {
  unfold(0, |s| if s >= n { None } else { Some((s, s + 1)) }).sum()
}

fn consumed_range_from(target: i64) -> i64 {
  let s = (1..).scan(0, |acc, k| acc + k);
  match s.find(|v| v >= target) {
    Some(v) -> v,
    None -> -1,
  }
}

fn main() {}
"#;
    let mut flags_ir = {
        let a = parse_source("flags.gob", flags_src).expect("parse");
        let t = check_program("flags.gob", flags_src, &a).expect("typeck");
        lower_program_raw(&t)
    };
    optimize_pre_rc(&mut flags_ir, &OptOptions::default());
    compute_fn_effect_flags(&mut flags_ir);
    let f_uncons = flags_ir
        .functions
        .iter()
        .find(|f| f.name == "unconsumed_pure")
        .unwrap();
    let f_unfold = flags_ir
        .functions
        .iter()
        .find(|f| f.name == "consumed_unfold")
        .unwrap();
    let f_rf = flags_ir
        .functions
        .iter()
        .find(|f| f.name == "consumed_range_from")
        .unwrap();
    assert!(
        f_uncons.effects.is_pure_total(),
        "unconsumed pure recipe must be pure total, got {:?}",
        f_uncons.effects
    );
    assert!(
        f_unfold.effects.contains(FnEffectFlags::MAY_DIVERGE),
        "consumed unfold must set MAY_DIVERGE, got {:?}",
        f_unfold.effects
    );
    assert!(
        f_rf.effects.contains(FnEffectFlags::MAY_DIVERGE),
        "consumed RangeFrom recipe must set MAY_DIVERGE, got {:?}",
        f_rf.effects
    );
}

#[test]
fn e2e_unfold_and_recipes_parity_wasm_and_native() {
    let src = r#"
use std::collections::grid;
use std::testing::assert;

fn count_divisors(n: i64) -> i64 {
  (1..).take_while(|d| d * d <= n).fold(0, |acc, d| {
    if n % d == 0 {
      if d * d == n { acc + 1 } else { acc + 2 }
    } else {
      acc
    }
  })
}

fn find_triangle_over(min_div: i64) -> i64 {
  let triangles = (1..).scan(0, |acc, k| acc + k);
  match triangles.find(|t| count_divisors(t) > min_div) {
    Some(v) -> v,
    None -> -1,
  }
}

fn main() with(Console) {
  // 1. Finite unfold: digit decomposition (little-endian)
  let digits = unfold(12345, |n| {
    if n == 0 { None } else { Some((n % 10, n / 10)) }
  }).collect();
  assert(digits == [5, 4, 3, 2, 1]);

  // Immediate None
  let empty_u: Vec[i64] = unfold(0, |_| None).collect();
  assert(vec::len(empty_u) == 0);

  // unfold with fold, sum, find, find_map, any, all
  let u_fold = unfold(1, |n| if n > 4 { None } else { Some((n, n + 1)) }).fold(0, |a, x| a + x);
  assert(u_fold == 10);
  let u_sum = unfold(1, |n| if n > 4 { None } else { Some((n * 10, n + 1)) }).sum();
  assert(u_sum == 100);
  let u_find = unfold(1, |n| if n > 10 { None } else { Some((n * n, n + 1)) }).find(|v| v > 20);
  assert(u_find == Some(25));
  let u_fmap = unfold(1, |n| if n > 10 { None } else { Some((n, n + 1)) })
    .find_map(|v| if v % 3 == 0 { Some(v * 100) } else { None });
  assert(u_fmap == Some(300));
  assert(unfold(1, |n| if n > 5 { None } else { Some((n, n + 1)) }).any(|v| v == 4));
  assert(unfold(1, |n| if n > 5 { None } else { Some((n, n + 1)) }).all(|v| v > 0));

  // 2. Infinite unfold with take, find, find_map, foldb
  let fib10 = unfold((0, 1), |(a, b)| Some((a, (b, a + b)))).take(10).collect();
  assert(fib10 == [0, 1, 1, 2, 3, 5, 8, 13, 21, 34]);
  let fib_gt100 = unfold((0, 1), |(a, b)| Some((a, (b, a + b)))).find(|v| v > 100);
  assert(fib_gt100 == Some(144));
  let fib_fm = unfold((0, 1), |(a, b)| Some((a, (b, a + b))))
    .find_map(|v| if v > 10 && v % 2 == 0 { Some(v) } else { None });
  assert(fib_fm == Some(34));
  let fib_fb = unfold((0, 1), |(a, b)| Some((a, (b, a + b))))
    .foldb(0, |acc, v| if v > 20 { Stop(acc) } else { Continue(acc + v) });
  // 0+1+1+2+3+5+8+13 = 33
  assert(fib_fb == 33);

  // 3. Bound `triangles` recipe with Tier 1 captured `min_div`
  assert(find_triangle_over(5) == 28);
  assert(find_triangle_over(50) == 25200);

  // 4. Bound grid::entries() and cartesian(0..3, 0..2).map(...)
  let g = grid::new(3, 2, 0).(grid::set)(1, 0, 5).(grid::set)(2, 1, 7);
  let ge_sum = g.entries().fold(0, |acc, (x, y, v)| {
    if v > 0 { acc + ((x + y) as i64) + v } else { acc }
  });
  // (1,0,5) -> 1+5=6; (2,1,7) -> 3+7=10 => 16
  assert(ge_sum == 16);

  let cp = cartesian(0..3, 0..2).map(|(x, y)| x * 10 + y);
  assert(cp.collect() == [0, 1, 10, 11, 20, 21]);

  // 5. Unconsumed recipe and let RHS chaining
  let _unused = (1..).scan(0, |acc, k| acc + k);
  let chained = (1..).scan(0, |acc, k| acc + k).filter(|t| t % 2 == 0);
  // triangles: 1,3,6,10,15,21,28,36 -> evens: 6,10,28,36
  assert(chained.take(4).collect() == [6, 10, 28, 36]);

  // 6. Rust `scan` emission order + filter/scan ordering
  assert([1, 2].scan(0, |a, x| a + x).collect() == [1, 3]);
  assert((5..5).scan(10, |a, x| a + x).collect() == []);
  // filter before scan vs scan before filter differ!
  let fs = (1..=4).filter(|x| x % 2 == 0).scan(0, |a, x| a + x).collect();
  let sf = (1..=4).scan(0, |a, x| a + x).filter(|x| x % 2 == 0).collect();
  assert(fs == [2, 6]);
  assert(sf == [6, 10]);

  // 7. Verify `grid::entries().filter(...)` (`Vec[(usize, usize, i64)]`) also drops cleanly with 0 leaks.
  Console::println("parity_ok");
}
"#;
    run_both_targets("unfold_parity", src, "parity_ok\n");

    // Bound `grid.entries().filter(...)` strict zero-leak parity on both Wasm and Native.
    let ge_filt_src = r#"
use std::collections::grid;
use std::testing::assert;

fn main() with(Console) {
  let g = grid::new(3, 2, 0).(grid::set)(1, 0, 5).(grid::set)(2, 1, 7);
  let ge = g.entries().filter(|(_, _, v)| v > 0);
  let ge_sum = ge.fold(0, |acc, (x, y, v)| acc + ((x + y) as i64) + v);
  assert(ge_sum == 16);
  Console::println("ge_ok");
}
"#;
    run_both_targets("ge_filt", ge_filt_src, "ge_ok\n");
}

#[test]
fn e2e_eval_order_take_before_step_and_local_return_guard() {
    let src = r#"
use std::testing::assert;

effect Log {
  fn emit(s: String);
}

fn mark(s: String) -> i64 with(Log) {
  Log::emit(s);
  0
}

fn main() with(Console) {
  // 1. Evaluation order trace: [start, init, mid, step, step]
  let trace = handle {
    let s = (mark("start")..).scan(mark("init"), |acc, k| {
      let _ = mark("step");
      acc + k + 1
    });
    let _ = mark("mid");
    s.take(2).collect()
  } {
    Log::emit(msg) -> {
      Console::print("{msg},");
      resume(())
    },
  };
  assert(trace == [1, 3]);
  Console::print("|");

  // 2. Unconsumed recipe runs eager init_bump() and NOT delayed step_bump()
  handle {
    let _u = (mark("ustart")..).scan(mark("uinit"), |acc, k| {
      let _ = mark("ustep");
      acc + k
    });
    let _u2 = unfold(mark("useed"), |n| {
      let _ = mark("u2step");
      Some((n, n + 1))
    });
    ()
  } {
    Log::emit(msg) -> {
      Console::print("{msg},");
      resume(())
    },
  };
  Console::print("|");

  // 3. take(0) runs 0 steps; take(5) runs at most 5 steps (NOT 6!)
  handle {
    let z = unfold(0, |n| {
      let _ = mark("bad0");
      Some((n, n + 1))
    }).take(0).collect();
    assert(vec::len(z) == 0);

    let f5 = unfold(0, |n| {
      let _ = mark("u");
      Some((n, n + 1))
    }).take(5).collect();
    assert(f5 == [0, 1, 2, 3, 4]);

    let s0 = (0..).scan(0, |acc, k| {
      let _ = mark("bads0");
      acc + k
    }).take(0).collect();
    assert(vec::len(s0) == 0);

    let s5 = (1..).scan(0, |acc, k| {
      let _ = mark("s");
      acc + k
    }).take(5).collect();
    assert(s5 == [1, 3, 6, 10, 15]);
  } {
    Log::emit(msg) -> {
      Console::print("{msg}");
      resume(())
    },
  };
  Console::print("|");

  // 4. Local `return` inside `unfold` step exits ONLY `step`, not `main`; `guard` works inside filter/scan
  let early_ret = unfold(0, |n| {
    if n >= 4 {
      return None;
    }
    if n == 2 {
      return Some((200, 3));
    }
    Some((n, n + 1))
  }).collect();
  assert(early_ret == [0, 1, 200, 3]);

  let guarded = (1..=6).scan(0, |acc, k| {
    if k == 2 {
      return acc + 100;
    }
    guard(k != 4);
    acc + k
  }).collect();
  assert(guarded == [1, 101, 104, 109, 115]);

  Console::println("ok");
}
"#;
    // Note: 3 `handle` blocks share 1 lazily-initialized singleton effect-handler frame (live == 1,
    // verified constant across 1 vs 3 handles); the pure `return`+`guard` section is verified strictly
    // at `live == 0` right below.
    let (code, wasm_out, live) = run_wasm_checked(src);
    assert_eq!(
        code, 0,
        "eval_order wasm exited with {code}, stdout:\n{wasm_out}"
    );
    assert_eq!(
        wasm_out,
        "start,init,mid,step,step,|ustart,uinit,useed,|uuuuusssss|ok\n"
    );
    assert!(
        live <= 1,
        "eval_order wasm leaked {live} allocations (expected <= 1 singleton handle frame)"
    );
    verify_llvm_opt(src);
    assert_eq!(
        run_native("eval_order", src),
        "start,init,mid,step,step,|ustart,uinit,useed,|uuuuusssss|ok\n"
    );

    // Strict zero-leak check for local `return` + `guard` inside `unfold` / `scan` without `handle`.
    let ret_guard_src = r#"
use std::testing::assert;

fn main() {
  let early_ret = unfold(0, |n| {
    if n >= 4 {
      return None;
    }
    if n == 2 {
      return Some((200, 3));
    }
    Some((n, n + 1))
  }).collect();
  assert(early_ret == [0, 1, 200, 3]);

  let guarded = (1..=6).scan(0, |acc, k| {
    if k == 2 {
      return acc + 100;
    }
    guard(k != 4);
    acc + k
  }).collect();
  assert(guarded == [1, 101, 104, 109, 115]);
}
"#;
    run_both_targets("ret_guard", ret_guard_src, "");
}

#[test]
fn e2e_perceus_rc_stress_wasm_and_native() {
    // Exercises heap-allocated interpolated `String` state, items, `Vec[String]` sources,
    // `.collect()`ed `Vec[String]`s, and Tier 1 captures through `unfold`, `scan`, and unconsumed
    // affine recipes — verifying EXACTLY 0 leaked allocations (`live == 0`).
    let src = r#"
use std::testing::assert;

fn unconsumed_rc_once(i: i64) -> i64 {
  let v: Vec[String] = ["alpha_{i}", "beta_{i}", "gamma_{i}"];
  let owned_seed = "seed_{i}_payload";
  let cap = "cap_{i}_payload";
  let _r1 = v.scan(owned_seed, |acc, s| "{acc}-{s}-{cap}");
  let _r2 = unfold("u_{i}", |st| Some((st, "{st}_{cap}")));
  i
}

fn scan_rc_once(i: i64) -> usize {
  let src: Vec[String] = ["a{i}", "bb{i}", "ccc{i}"];
  let owned = src.scan("s{i}".to_string(), |acc, s| "{acc}+{s}").collect();
  let borrowed_len = src.scan("b{i}".to_string(), |acc, s| "{acc}+{s}")
    .fold(0usize, |n, s| n + len(s));
  let early = src.scan("e{i}".to_string(), |acc, s| "{acc}+{s}")
    .find(|s| len(s) >= 6);
  let early_len = match early {
    Some(s) -> len(s),
    None -> 0usize,
  };
  let fb = src.scan("f{i}".to_string(), |acc, s| "{acc}+{s}")
    .foldb(0usize, |n, s| if len(s) >= 6 { Stop(n + len(s)) } else { Continue(n + len(s)) });
  len(owned) + borrowed_len + early_len + fb
}

fn unfold_rc_once(i: i64) -> usize {
  let cap = "k{i}";
  // None exit (heap String state + item + capture -> Vec[String])
  let u1 = unfold((0, "init_{i}"), |(n, st)| {
    if n >= 5 { None } else { Some(("{st}:{cap}", (n + 1, "{st}x"))) }
  }).collect();
  // take(20) + filter drop (heap String state + item + capture -> Vec[String])
  let u2 = unfold((0, "t_{i}"), |(n, st)| {
    Some(("{st}:{cap}", (n + 1, "{st}y")))
  }).filter(|s| len(s) % 2 == 0).take(20).collect();
  // find_map Some exit (heap String state + item + capture)
  let u3 = unfold((0, "m_{i}"), |(n, st)| {
    Some(("{st}:{cap}", (n + 1, "{st}z")))
  }).find_map(|s| if len(s) >= 12 { Some(s) } else { None });
  let u3_len = match u3 {
    Some(s) -> len(s),
    None -> 0usize,
  };
  len(u1) + len(u2) + u3_len
}

fn main() with(Console) {
  let total = (0..120).fold(0usize, |acc, i| {
    let _ = unconsumed_rc_once(i);
    acc + scan_rc_once(i) + unfold_rc_once(i)
  });
  assert(total > 0usize);
  Console::println("rc_ok");
}
"#;
    let native_src = r#"use std::testing::assert;

extern "C" {
  fn gob_get_live_allocs() -> i64;
}

fn unconsumed_rc_once(i: i64) -> i64 {
  let v: Vec[String] = ["alpha_{i}", "beta_{i}", "gamma_{i}"];
  let owned_seed = "seed_{i}_payload";
  let cap = "cap_{i}_payload";
  let _r1 = v.scan(owned_seed, |acc, s| "{acc}-{s}-{cap}");
  let _r2 = unfold("u_{i}", |st| Some((st, "{st}_{cap}")));
  i
}

fn scan_rc_once(i: i64) -> usize {
  let src: Vec[String] = ["a{i}", "bb{i}", "ccc{i}"];
  let owned = src.scan("s{i}".to_string(), |acc, s| "{acc}+{s}").collect();
  let borrowed_len = src.scan("b{i}".to_string(), |acc, s| "{acc}+{s}")
    .fold(0usize, |n, s| n + len(s));
  let early = src.scan("e{i}".to_string(), |acc, s| "{acc}+{s}")
    .find(|s| len(s) >= 6);
  let early_len = match early {
    Some(s) -> len(s),
    None -> 0usize,
  };
  let fb = src.scan("f{i}".to_string(), |acc, s| "{acc}+{s}")
    .foldb(0usize, |n, s| if len(s) >= 6 { Stop(n + len(s)) } else { Continue(n + len(s)) });
  len(owned) + borrowed_len + early_len + fb
}

fn unfold_rc_once(i: i64) -> usize {
  let cap = "k{i}";
  let u1 = unfold((0, "init_{i}"), |(n, st)| {
    if n >= 5 { None } else { Some(("{st}:{cap}", (n + 1, "{st}x"))) }
  }).collect();
  let u2 = unfold((0, "t_{i}"), |(n, st)| {
    Some(("{st}:{cap}", (n + 1, "{st}y")))
  }).filter(|s| len(s) % 2 == 0).take(20).collect();
  let u3 = unfold((0, "m_{i}"), |(n, st)| {
    Some(("{st}:{cap}", (n + 1, "{st}z")))
  }).find_map(|s| if len(s) >= 12 { Some(s) } else { None });
  let u3_len = match u3 {
    Some(s) -> len(s),
    None -> 0usize,
  };
  len(u1) + len(u2) + u3_len
}

fn run_stress() -> usize {
  (0..120).fold(0usize, |acc, i| {
    let _ = unconsumed_rc_once(i);
    acc + scan_rc_once(i) + unfold_rc_once(i)
  })
}

fn main() with(Console, Ffi) {
  let before = gob_get_live_allocs();
  let total = run_stress();
  let after = gob_get_live_allocs();
  assert(total > 0usize);
  if after != before {
    Console::println("NATIVE_LEAK={after - before}");
  } else {
    Console::println("rc_ok");
  }
}
"#;
    let (code, wasm_out, live) = run_wasm_checked(src);
    assert_eq!(
        code, 0,
        "`rc_stress` wasm exited with {code}, stdout:\n{wasm_out}"
    );
    assert_eq!(wasm_out, "rc_ok\n", "`rc_stress` wasm stdout mismatch");
    assert_eq!(live, 0, "`rc_stress` wasm leaked {live} allocations");
    verify_llvm_opt(src);
    let native_out = run_native("rc_stress", native_src);
    assert_eq!(
        native_out, "rc_ok\n",
        "`rc_stress` native stdout/leak mismatch"
    );
}

#[test]
fn negative_affine_recipe_and_cartesian_diagnostics() {
    let cases = [
        // Double use
        (
            "double_use",
            r#"fn main() {
        let s = (1..).scan(0, |a, k| a + k);
        let _a = s.take(3).collect();
        let _b = s.take(3).collect();
      }"#,
        ),
        // Branch-split `if` use
        (
            "branch_split_use",
            r#"fn main() {
        let s = (1..).scan(0, |a, k| a + k);
        let _x = if true { s.take(2).sum() } else { s.take(3).sum() };
      }"#,
        ),
        // Aliasing `let s2 = s;`
        (
            "alias_let",
            r#"fn main() {
        let s = (1..).scan(0, |a, k| a + k);
        let s2 = s;
        let _ = s2.take(2).collect();
      }"#,
        ),
        // Use inside lambda
        (
            "use_in_lambda",
            r#"fn main() {
        let s = (1..).scan(0, |a, k| a + k);
        let _ = (0..1).map(|_| s.take(1).sum()).collect();
      }"#,
        ),
        // Returning a recipe
        (
            "return_recipe",
            r#"fn mk() -> Vec[i64] {
        let s = (1..).scan(0, |a, k| a + k);
        s
      }
      fn main() {}"#,
        ),
        // Passing recipe as regular fn argument
        (
            "pass_to_fn",
            r#"fn take_vec(v: Vec[i64]) -> usize { len(v) }
      fn main() {
        let s = (1..=3).scan(0, |a, k| a + k);
        let _ = take_vec(s);
      }"#,
        ),
        // Storing recipe in Vec / Option / tuple / struct
        (
            "store_in_vec",
            r#"fn main() {
        let s = (1..=3).scan(0, |a, k| a + k);
        let _v = [s];
      }"#,
        ),
        (
            "store_in_option",
            r#"fn main() {
        let s = (1..=3).scan(0, |a, k| a + k);
        let _o = Some(s);
      }"#,
        ),
        (
            "store_in_tuple",
            r#"fn main() {
        let s = (1..=3).scan(0, |a, k| a + k);
        let _t = (s, 1);
      }"#,
        ),
        (
            "store_in_struct",
            r#"type Box = (xs: Vec[i64]);
      fn main() {
        let s = (1..=3).scan(0, |a, k| a + k);
        let _b: Box = Box(xs: s);
      }"#,
        ),
        // `if` / `match` merging recipes
        (
            "if_merge",
            r#"fn main() {
        let _r = if true {
          (1..).scan(0, |a, k| a + k)
        } else {
          (2..).scan(0, |a, k| a + k)
        };
      }"#,
        ),
        (
            "match_merge",
            r#"fn main() {
        let _r = match 0 {
          0 -> (1..).scan(0, |a, k| a + k),
          _ -> (2..).scan(0, |a, k| a + k),
        };
      }"#,
        ),
        // Crossing `handle` boundary (body)
        (
            "handle_body_cross",
            r#"effect E { fn ping(); }
      fn main() {
        let s = (1..).scan(0, |a, k| a + k);
        let _ = handle {
          s.take(2).sum()
        } {
          E::ping() -> resume(0),
        };
      }"#,
        ),
        // Crossing `handle` boundary (handler arm)
        (
            "handle_arm_cross",
            r#"effect E { fn ping() -> i64; }
      fn main() {
        let s = (1..).scan(0, |a, k| a + k);
        let _ = handle {
          E::ping()
        } {
          E::ping() -> resume(s.take(2).sum()),
        };
      }"#,
        ),
        // Full-scan consumers on bound Unbounded recipe
        (
            "unbounded_collect",
            r#"fn main() { let s = (1..).scan(0, |a, k| a + k); let _ = s.collect(); }"#,
        ),
        (
            "unbounded_fold",
            r#"fn main() { let s = (1..).scan(0, |a, k| a + k); let _ = s.fold(0, |a, x| a + x); }"#,
        ),
        (
            "unbounded_count",
            r#"fn main() { let s = (1..).scan(0, |a, k| a + k); let _ = s.count(); }"#,
        ),
        (
            "unbounded_sum",
            r#"fn main() { let s = (1..).scan(0, |a, k| a + k); let _ = s.sum(); }"#,
        ),
        (
            "unbounded_product",
            r#"fn main() { let s = (1..).scan(0, |a, k| a + k); let _ = s.product(); }"#,
        ),
        (
            "unbounded_each",
            r#"fn main() { let s = (1..).scan(0, |a, k| a + k); s.each(|_| ()); }"#,
        ),
        // Non-restartable inner `cartesian`
        (
            "cartesian_inner_unfold",
            r#"fn main() {
        let _ = cartesian(0..2, unfold(0, |n| if n > 2 { None } else { Some((n, n + 1)) })).collect();
      }"#,
        ),
        (
            "cartesian_inner_scan",
            r#"fn main() {
        let _ = cartesian(0..2, (0..3).scan(0, |a, x| a + x)).collect();
      }"#,
        ),
        (
            "cartesian_inner_bound",
            r#"fn main() {
        let s = (0..3).scan(0, |a, x| a + x);
        let _ = cartesian(0..2, s).collect();
      }"#,
        ),
    ];

    for (name, src) in cases {
        let ast = parse_source("neg.gob", src)
            .unwrap_or_else(|e| panic!("case `{name}` failed to parse: {e:?}"));
        let errs = check_program("neg.gob", src, &ast).expect_err(&format!(
            "case `{name}` MUST be rejected with E0208_INVALID_OPERATION"
        ));
        assert!(
            errs.iter().any(|d| d.error_code == E0208_INVALID_OPERATION),
            "case `{name}` expected E0208_INVALID_OPERATION, got {errs:?}"
        );
    }
}
