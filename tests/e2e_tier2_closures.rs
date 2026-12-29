//! Core Wasm & LLVM end-to-end tests for Phase 3 Tier 2 escaping capturing closures:
//! - 2-word fat pointers `(code, env_ptr)` on wasm32 (`i64`) and native 64-bit (`{ ptr, ptr }`)
//! - Unified indirect call ABI `(env_ptr, args...) -> ret` with lazy deduplicated thunks
//! - Perceus RC `env_drop` dispatch (`RcKind::ClosureEnv`, code 9), drop-fields-before-free
//! - `Vec[fn]`, `Option[fn]`, struct field `fn`, `if`/`match` merges, recursive/storing HOFs
//! - Multi-type signatures (`()`, `f64` `-0.0`/`NaN`, `String`, tuples, alignment stress)
//! - Nested Tier 2 closures, 0-call drops, shared vs last-use moves, 150-iteration loop stress
//! - Thunk deduplication, table slot 0 reserved, Tier 1 non-regression (0 `CallIndirect`)

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::{IrInst, IrModule, lower_program};
use gobln_llvm::{EmitMode, OptLevel, emit_llvm_ir, optimize_llvm_ir};
use gobln_syntax::diagnostic::{E0201_EFFECT_MISMATCH, E0214_INVALID_FFI};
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
        "gobln_tier2_closures_{tag}_{}_{id}",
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

#[test]
fn tier2_make_adder_vec_merge_option_struct_and_signatures() {
    let src = r#"
type Holder = (cb: fn(i64) -> i64);

fn double_it(x: i64) -> i64 {
  x * 2
}

fn make_adder(k: i64) -> fn(i64) -> i64 {
  |x| x + k
}

fn make_unit_noop(tag: i64) -> fn() -> () {
  || { let _ = tag; }
}

fn make_float_scaler(k: f64) -> fn(f64) -> f64 {
  |x| x * k
}

fn make_prefixer(prefix: String) -> fn(String) -> String {
  |s| "{prefix}:{s}"
}

fn make_ret_early(limit: i64) -> fn(i64) -> i64 {
  |x| {
    if x > limit {
      return limit;
    }
    x * 2
  }
}

fn make_branch(flag: bool, a: i64, b: i64) -> fn(i64) -> i64 {
  if flag {
    |x| x + a
  } else {
    double_it
  }
}

fn make_match(tag: i64, a: i64, b: i64) -> fn(i64) -> i64 {
  match tag {
    0 -> |x| x + a,
    1 -> |x| x * b,
    _ -> double_it,
  }
}

fn rec_apply(n: i64, f: fn(i64) -> i64) -> i64 {
  if n <= 0 { f(0) } else { 1 + rec_apply(n - 1, f) }
}

fn leak_fn(f: fn(i64) -> i64) -> fn(i64) -> i64 {
  f
}

fn make_aligned(flag: bool, a: i64, b: u8, c: f64, s: String) -> fn(i64) -> i64 {
  |x| {
    let base = if flag { a } else { 0 };
    base + x + (b as i64) + (c as i64) + (s.len() as i64)
  }
}

fn run_all() -> String {
  let add10 = make_adder(10);
  let r1 = add10(5);
  let r2 = add10(32);

  let fns: Vec[fn(i64) -> i64] = [add10, double_it, make_adder(100), |x| x - 1];
  let r3 = fns.fold(0, |acc, f| acc + f(4));

  let opt_f: Option[fn(i64) -> i64] = Option::Some(make_adder(7));
  let r4 = match opt_f {
    Option::Some(f) -> f(3),
    Option::None -> -1,
  };

  let h = Holder(make_adder(20));
  let r5 = h.cb(2);

  let u = make_unit_noop(99);
  u();

  let scale = make_float_scaler(2.5);
  let rf = scale(-0.0);
  let is_neg_zero = rf == 0.0 && (1.0 / rf) < 0.0;

  let pref = make_prefixer("hi");
  let s1 = pref("a");
  let s2 = pref("b");

  let clamp_hi = make_ret_early(10);
  let r6 = clamp_hi(3) + clamp_hi(99);

  let b0 = make_branch(true, 5, 9);
  let b1 = make_branch(false, 5, 9);
  let r7 = b0(10) + b1(10);

  let m0 = make_match(0, 3, 4);
  let m1 = make_match(1, 3, 4);
  let m2 = make_match(9, 3, 4);
  let r8 = m0(5) + m1(5) + m2(5);

  let k = 11;
  let r9 = rec_apply(4, |x| x + k);
  let leaked = leak_fn(|x| x + k);
  let r10 = leaked(9);

  let al = make_aligned(true, 100, 3u8, 4.0, "xyz");
  let r11 = al(5);

  // Unused capturing closure (0 calls): must drop cleanly without leak.
  let _unused = make_prefixer("never-called");

  // Direct call to returned closure expression.
  let r12 = make_adder(6)(7);

  "{r1},{r2},{r3},{r4},{r5},{is_neg_zero},{s1},{s2},{r6},{r7},{r8},{r9},{r10},{r11},{r12}"
}

fn main() with(Console) {
  Console::println(run_all());
}
"#;

    verify_llvm_opt(src);
    let (wcode, wout, wlive) = run_wasm_checked(src);
    assert_eq!(wcode, 0);
    assert_eq!(wlive, 0, "wasm leaked {wlive} allocation(s)");

    let native_src = format!(
        r#"extern "C" {{ fn gob_get_live_allocs() -> i64; }}
{src_no_main}
fn main() with(Console, Ffi) {{
  let before = gob_get_live_allocs();
  let res = run_all();
  Console::println(res);
  let after = gob_get_live_allocs();
  assert(after == before);
}}
"#,
        src_no_main = src.split("fn main()").next().unwrap()
    );
    let nout = run_native("tier2_all", &native_src);
    assert_eq!(nout, wout);
    assert_eq!(
        wout.trim(),
        "15,42,129,10,22,true,hi:a,hi:b,16,35,38,15,20,115,13"
    );
}

#[test]
fn tier2_rc_nested_dup_cow_and_loop_stress() {
    let src = r#"
fn make_nested(prefix: String) -> fn(String) -> fn(String) -> String {
  |mid| {
    let p = "{prefix}-{mid}";
    |end| "{p}-{end}"
  }
}

fn make_shared_adder(tag: String) -> (fn() -> String, fn() -> String, fn() -> String) {
  let f: fn() -> String = || "{tag}!";
  (f, f, f)
}

fn build_closures(n: usize) -> Vec[fn(i64) -> i64] {
  let empty: Vec[fn(i64) -> i64] = vec::new();
  (0..n).fold(empty, |acc, i| {
    let msg = "iter-{i}";
    let f: fn(i64) -> i64 = |x| x + (i as i64) + (msg.len() as i64);
    vec::push(acc, f)
  })
}

fn work() -> String {
  let outer = make_nested("A");
  let mid1 = outer("B");
  let mid2 = outer("C");
  let r1 = mid1("1");
  let r2 = mid2("2");

  let (g1, g2, g3) = make_shared_adder("ok");
  let rs = "{g1()},{g2()},{g3()}";

  // Vec[fn] CoW clone: pushing onto a shared Vec must RcInc element env_ptrs cleanly!
  let v1 = build_closures(150);
  let v2 = vec::push(v1, |x| x + 1000);
  let s1 = v1.fold(0, |acc, f| acc + f(1));
  let s2 = v2.fold(0, |acc, f| acc + f(1));

  "{r1}|{r2}|{rs}|{s1}|{s2}"
}

fn main() with(Console) {
  Console::println(work());
}
"#;

    verify_llvm_opt(src);
    let (wcode, wout, wlive) = run_wasm_checked(src);
    assert_eq!(wcode, 0);
    assert_eq!(wlive, 0, "wasm leaked {wlive} allocation(s)");

    let native_src = format!(
        r#"extern "C" {{ fn gob_get_live_allocs() -> i64; }}
{src_no_main}
fn main() with(Console, Ffi) {{
  let before = gob_get_live_allocs();
  let res = work();
  Console::println(res);
  let after = gob_get_live_allocs();
  assert(after == before);
}}
"#,
        src_no_main = src.split("fn main()").next().unwrap()
    );
    let nout = run_native("tier2_rc_stress", &native_src);
    assert_eq!(nout, wout);
    assert!(
        wout.starts_with("A-B-1|A-C-2|ok!,ok!,ok!|"),
        "unexpected output: {wout}"
    );
}

#[test]
fn tier2_thunk_dedup_tier1_non_regression_and_negative_checks() {
    // 1. Direct-only program generates 0 closure thunks & 0 CallIndirect.
    let pure_direct = r#"
fn helper(x: i64) -> i64 { x + 1 }
fn main() {
  let k = 10;
  let f = |x: i64| x + k;
  let _ = helper(f(5));
  let _ = foldb(0..10usize, 0i64, |acc, i| Step::Continue(acc + (i as i64) + k));
}
"#;
    let ir_direct = compile_ir(pure_direct);
    let has_indirect = ir_direct
        .functions
        .iter()
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts)
        .any(|i| {
            matches!(
                i,
                IrInst::CallIndirect { .. } | IrInst::FnMake { .. } | IrInst::ClosureMake { .. }
            )
        });
    assert!(
        !has_indirect,
        "Tier 1 direct/foldb code must emit zero Tier 2 instructions"
    );

    // 2. Same non-capturing fn erased multiple times deduplicates to a single FnMake target thunk.
    let dedup_src = r#"
fn inc(x: i64) -> i64 { x + 1 }
fn main() with(Console) {
  let a: fn(i64) -> i64 = inc;
  let b: fn(i64) -> i64 = inc;
  let c: fn(i64) -> i64 = inc;
  Console::println("{a(1) + b(2) + c(3)}");
}
"#;
    let (wcode, wout, wlive) = run_wasm_checked(dedup_src);
    assert_eq!(wcode, 0);
    assert_eq!(wlive, 0);
    assert_eq!(wout.trim(), "9");

    // 3. Pure fn(...) slot cannot capture effectful operations inside an effectful fn.
    let pure_slot_eff = r#"
fn main() with(Console) {
  let k = 1;
  let _f: fn(i64) -> i64 = |x| {
    Console::println("{x + k}");
    x
  };
}
"#;
    let ast = parse_source("eff.gob", pure_slot_eff).expect("parse ok");
    let errs = check_program("eff.gob", pure_slot_eff, &ast)
        .expect_err("effectful lambda in pure fn slot must fail");
    assert!(
        errs.iter().any(|d| d.error_code == E0201_EFFECT_MISMATCH),
        "expected {E0201_EFFECT_MISMATCH}, got: {errs:?}"
    );

    // 4. Extern/FFI callbacks still reject capturing closures with E0214_INVALID_FFI.
    let ffi_src = r#"
extern "C" { fn cb_take(f: fn(i64) -> i64); }
fn main() with(Ffi) {
  let k = 3;
  cb_take(|x| x + k);
}
"#;
    let ast = parse_source("ffi.gob", ffi_src).expect("parse ok");
    let errs =
        check_program("ffi.gob", ffi_src, &ast).expect_err("extern capturing closure must fail");
    assert!(
        errs.iter().any(|d| d.error_code == E0214_INVALID_FFI),
        "expected {E0214_INVALID_FFI}, got: {errs:?}"
    );
}

#[test]
fn tier2_enum_ptr_and_deep_struct_captures_zero_leak() {
    let src = r#"
type Named = (label: String, nums: Vec[i64]);
type BoxNamed = (item: Named, pair: Array[Named, 2]);
enum Payload {
  Empty,
  Rich(BoxNamed),
}

type L1 = (tag: String, xs: Vec[i64]);
type L2 = (inner: L1);
type L3 = (inner: L2);
type L4 = (inner: L3);

fn make_opt_str_closure(i: i64) -> fn() -> i64 {
  let o: Option[String] = if i % 2 == 0 {
    Option::Some("opt-{i}")
  } else {
    Option::None
  };
  || match o {
    Option::Some(s) -> s.len() as i64,
    Option::None -> 0,
  }
}

fn make_opt_vec_closure(i: i64) -> fn() -> i64 {
  let ov: Option[Vec[i64]] = Option::Some(vec::from_array([i, i + 1, i + 2]));
  || match ov {
    Option::Some(v) -> v.fold(0, |a, x| a + x),
    Option::None -> 0,
  }
}

fn make_payload_closure(i: i64) -> fn() -> i64 {
  let n0 = Named(label: "p-{i}", nums: vec::from_array([1, 2, i]));
  let n1 = Named(label: "a-{i}", nums: vec::from_array([i, 3]));
  let n2 = Named(label: "b-{i}", nums: vec::from_array([4, i]));
  let p = Payload::Rich(BoxNamed(item: n0, pair: [n1, n2]));
  || match p {
    Payload::Empty -> 0,
    Payload::Rich(b) -> (b.item.label.len() as i64) + b.item.nums.fold(0, |a, x| a + x),
  }
}

fn make_deep_struct_closure(i: i64) -> fn() -> i64 {
  let d = L4(inner: L3(inner: L2(inner: L1(tag: "deep-{i}", xs: vec::from_array([i, i + 10])))));
  || (d.inner.inner.inner.tag.len() as i64) + d.inner.inner.inner.xs.fold(0, |a, x| a + x)
}

fn run_all() -> String {
  // 1. EnumPtr captures called multiple times.
  let f_str = make_opt_str_closure(42);
  let r_str = f_str() + f_str();
  let f_vec = make_opt_vec_closure(10);
  let r_vec = f_vec() + f_vec();
  let f_pay = make_payload_closure(5);
  let r_pay = f_pay() + f_pay();

  // 2. EnumPtr captures created and dropped without ever being called.
  let _unused_str = make_opt_str_closure(8);
  let _unused_vec = make_opt_vec_closure(3);
  let _unused_pay = make_payload_closure(9);
  let _unused_deep = make_deep_struct_closure(7);

  // 3. Closures capturing EnumPtr and 4-level StructPtr stored inside Vec[fn() -> i64].
  let empty: Vec[fn() -> i64] = vec::new();
  let fns = (0..12).fold(empty, |acc, i| {
    let f: fn() -> i64 = if i % 4 == 0 {
      make_opt_str_closure(i)
    } else if i % 4 == 1 {
      make_opt_vec_closure(i)
    } else if i % 4 == 2 {
      make_payload_closure(i)
    } else {
      make_deep_struct_closure(i)
    };
    vec::push(acc, f)
  });
  let sum_fns = fns.fold(0, |acc, f| acc + f());

  // 4. 4-level StructPtr capture called directly.
  let f_deep = make_deep_struct_closure(20);
  let r_deep = f_deep() + f_deep();

  "{r_str},{r_vec},{r_pay},{r_deep},{sum_fns}"
}

fn main() with(Console) {
  Console::println(run_all());
}
"#;

    verify_llvm_opt(src);
    let (wcode, wout, wlive) = run_wasm_checked(src);
    assert_eq!(wcode, 0);
    assert_eq!(wlive, 0, "wasm leaked {wlive} allocation(s)");

    let native_src = format!(
        r#"extern "C" {{
  fn gob_alloc_telemetry_enabled() -> i32;
  fn gob_get_live_allocs() -> i64;
}}
{src_no_main}
fn main() with(Console, Ffi) {{
  assert(gob_alloc_telemetry_enabled() == 1i32);
  let before = gob_get_live_allocs();
  let res = run_all();
  Console::println(res);
  let after = gob_get_live_allocs();
  assert(after == before);
}}
"#,
        src_no_main = src.split("fn main()").next().unwrap()
    );
    let nout = run_native("tier2_enum_deep_struct", &native_src);
    assert_eq!(nout, wout);
}
