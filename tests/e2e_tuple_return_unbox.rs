//! Dual-backend tests for pre-RC direct-call 2-tuple return unboxing (`unbox_tuple_ret`).
//!
//! Verifies on BOTH Core Wasm (`__gob_live_allocs == 0`, valid multi-value module) and Native LLVM
//! (`gob_alloc_telemetry_enabled() == 1`, `gob_get_live_allocs()` delta `== 0`):
//! 1. `(i64, i64)` recursive 2-tuple return with `if`/`match` `Copy -> Return` merge.
//! 2. `(Arena[Node], Id[Node])` & `(Vec[i64], i64)` asserting zero `__Tuple` `StructNew` / allocs in IR & `.ll`.
//! 3. `(String, Vec[i64])` `(RC, RC)` return + caller mutates returned `Vec`.
//! 4. `(x, x)` aliased RC return (no double-free; mutate/drop one while reading the other).
//! 5. Duplicate field read (`t.0` twice) + unused-field destructuring (`let (_, id) = ...`).
//! 6. Ignored RC return (`let _ = make_pair(...)`).
//! 7. Early return / cold `assert` / `with(Diverge)` / `with(Failed[E])` + mixed `(Bool, i64)` & `(f64, String)`.
//! 8. Disqualified boundaries still work: address-taken / closure calling 2-tuple-returning fn,
//!    `Option[(i64, i64)]`, `Vec[(String, i64)]`, `assert_eq(pair_fn(), pair_fn())`, 3-tuple `(i64, i64, i64)`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::{IrInst, OptOptions, Terminator, lower_program, lower_program_raw, optimize_pre_rc};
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
    let dir =
        std::env::temp_dir().join(format!("gobln_tuple_ret_{tag}_{}_{id}", std::process::id()));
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

fn run_wasm_checked(src: &str) -> (i32, String, i32) {
    let owned = src.to_string();
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let ast = parse_source("tuple_ret.gob", &owned).expect("parse ok");
            let typed = check_program("tuple_ret.gob", &owned, &ast).expect("typeck ok");
            let ir = lower_program(&typed);
            let wasm = emit_wasm(&ir);
            wasmparser::Validator::new()
                .validate_all(&wasm)
                .expect("valid wasm");

            let engine = Engine::default();
            let module = Module::new(&engine, &wasm).expect("load wasm");
            let mut linker = Linker::new(&engine);
            linker
                .func_wrap(
                    "wasi_snapshot_preview1",
                    "fd_write",
                    |mut caller: Caller<'_, Vec<u8>>,
                     fd: i32,
                     iovs: i32,
                     iovs_len: i32,
                     nwritten: i32|
                     -> i32 {
                        if fd != 1 && fd != 2 {
                            return 8;
                        }
                        let mem = caller.get_export("memory").unwrap().into_memory().unwrap();
                        let mut total = 0u32;
                        for i in 0..iovs_len {
                            let base = (iovs + i * 8) as usize;
                            let ptr = u32::from_le_bytes(
                                mem.data(&caller)[base..base + 4].try_into().unwrap(),
                            ) as usize;
                            let len = u32::from_le_bytes(
                                mem.data(&caller)[base + 4..base + 8].try_into().unwrap(),
                            ) as usize;
                            if fd == 1 {
                                let bytes = mem.data(&caller)[ptr..ptr + len].to_vec();
                                caller.data_mut().extend_from_slice(&bytes);
                            }
                            total += len as u32;
                        }
                        mem.data_mut(&mut caller)[nwritten as usize..nwritten as usize + 4]
                            .copy_from_slice(&total.to_le_bytes());
                        0
                    },
                )
                .unwrap();
            linker
                .func_wrap(
                    "wasi_snapshot_preview1",
                    "proc_exit",
                    |_caller: Caller<'_, Vec<u8>>, code: i32| -> Result<(), wasmtime::Error> {
                        Err(wasmtime::Error::new(ProcExit(code)))
                    },
                )
                .unwrap();

            let mut store = Store::new(&engine, Vec::new());
            let instance = linker
                .instantiate(&mut store, &module)
                .expect("instantiate");
            let start = instance
                .get_typed_func::<(), ()>(&mut store, "_start")
                .unwrap();
            let live_fn = instance
                .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
                .unwrap();
            let code = match start.call(&mut store, ()) {
                Ok(()) => 0,
                Err(err) => err
                    .downcast_ref::<ProcExit>()
                    .map(|p| p.0)
                    .unwrap_or_else(|| panic!("trap: {err}")),
            };
            let live = live_fn.call(&mut store, ()).unwrap();
            let out = String::from_utf8(store.into_data()).unwrap();
            (code, out, live)
        })
        .unwrap()
        .join()
        .unwrap()
}

fn assert_dual_backend_zero_leak(tag: &str, imports: &str, body: &str, expected: &str) {
    let wasm_src =
        format!("{imports}\n{body}\nfn main() with(Console, Diverge) {{ run_all(); }}\n");
    let (wcode, wout, wlive) = run_wasm_checked(&wasm_src);
    assert_eq!(wcode, 0, "[{tag}] wasm exit code != 0");
    assert_eq!(wout, expected, "[{tag}] wasm stdout mismatch");
    assert_eq!(wlive, 0, "[{tag}] wasm leaked {wlive} allocations");

    let ast = parse_source("tuple_ret.gob", &wasm_src).expect("parse ok");
    let typed = check_program("tuple_ret.gob", &wasm_src, &ast).expect("typeck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let _ = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("LLVM opt -O2 must pass");

    let native_src = format!(
        r#"{imports}
extern "C" {{
  fn gob_alloc_telemetry_enabled() -> i32;
  fn gob_get_live_allocs() -> i64;
}}
{body}
fn main() with(Console, Diverge, Ffi) {{
  assert(gob_alloc_telemetry_enabled() == 1i32);
  let before = gob_get_live_allocs();
  run_all();
  let after = gob_get_live_allocs();
  assert(after == before);
}}
"#
    );
    let bin = gob_binary();
    let dir = fresh_temp_dir(tag);
    let file = dir.join(format!("{tag}.gob"));
    fs::write(&file, native_src).unwrap();
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "[{tag}] native failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "[{tag}] native stdout mismatch"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn scalar_recursive_2tuple_with_branch_and_match_merges() {
    let body = r#"
fn fib_pair(n: i64) -> (i64, i64) with(Diverge) {
  if n <= 0 {
    (0, 1)
  } else {
    let (a, b) = fib_pair(n - 1);
    (b, a + b)
  }
}

fn classify_pair(k: i64) -> (i64, i64) {
  match k {
    0 -> (10, 20),
    1 -> (30, 40),
    _ -> (k, k * 2),
  }
}

fn run_all() with(Console, Diverge) {
  let (f10, f11) = fib_pair(10);
  let (c0a, c0b) = classify_pair(0);
  let (c1a, c1b) = classify_pair(1);
  let (c5a, c5b) = classify_pair(5);
  println("{f10},{f11},{c0a},{c0b},{c1a},{c1b},{c5a},{c5b}");
}
"#;
    assert_dual_backend_zero_leak("scalar_rec", "", body, "55,89,10,20,30,40,5,10\n");

    let src = format!("{body}\nfn main() with(Console, Diverge) {{ run_all(); }}\n");
    let ast = parse_source("scalar_rec.gob", &src).expect("parse ok");
    let typed = check_program("scalar_rec.gob", &src, &ast).expect("typeck ok");
    let mut ir = lower_program_raw(&typed);
    optimize_pre_rc(
        &mut ir,
        &OptOptions {
            inline: false,
            ..OptOptions::default()
        },
    );
    for fname in ["fib_pair", "classify_pair"] {
        let f = ir.functions.iter().find(|f| f.name == fname).expect(fname);
        assert!(
            f.ret_multi_types(&ir.structs).is_some(),
            "{fname} must be unboxed to multi-value return"
        );
        assert!(
            f.blocks
                .iter()
                .any(|b| matches!(b.term, Terminator::ReturnMulti { .. })),
            "{fname} must emit ReturnMulti"
        );
    }
}

#[test]
fn arena_and_vec_2tuple_returns_have_zero_tuple_allocs_in_ir_and_ll() {
    let imports = "use std::collections::arena;\nuse std::collections::vec;\n";
    let body = r#"
enum Node {
  Leaf,
  Branch(Id[Node], Id[Node]),
}

fn make_tree(a: Arena[Node], d: i64) -> (Arena[Node], Id[Node]) with(Diverge) {
  if d <= 0 {
    arena::alloc(a, Node::Leaf)
  } else {
    let (a1, l) = make_tree(a, d - 1);
    let (a2, r) = make_tree(a1, d - 1);
    arena::alloc(a2, Node::Branch(l, r))
  }
}

fn check_tree(a: Arena[Node], id: Id[Node]) -> i64 with(Diverge) {
  match arena::get(a, id) {
    Node::Branch(l, r) -> 1 + check_tree(a, l) + check_tree(a, r),
    Node::Leaf -> 1,
  }
}

fn push_and_len(xs: Vec[i64], v: i64) -> (Vec[i64], i64) {
  let ys = vec::push(xs, v);
  let n = vec::len(ys) as i64;
  (ys, n)
}

fn run_all() with(Console, Diverge) {
  let a0: Arena[Node] = arena::new();
  let (a1, root) = make_tree(a0, 4);
  let cnt = check_tree(a1, root);
  let v0: Vec[i64] = vec::new();
  let (v1, n1) = push_and_len(v0, 42);
  let (v2, n2) = push_and_len(v1, 99);
  let l = vec::len(v2);
  println("{cnt},{n1},{n2},{l}");
}
"#;
    assert_dual_backend_zero_leak("arena_vec_unbox", imports, body, "31,1,2,2\n");

    let src = format!("{imports}\n{body}\nfn main() with(Console, Diverge) {{ run_all(); }}\n");
    let ast = parse_source("arena_vec_unbox.gob", &src).expect("parse ok");
    let typed = check_program("arena_vec_unbox.gob", &src, &ast).expect("typeck ok");
    let mut ir_no_inline = lower_program_raw(&typed);
    optimize_pre_rc(
        &mut ir_no_inline,
        &OptOptions {
            inline: false,
            ..OptOptions::default()
        },
    );
    let pn = ir_no_inline
        .functions
        .iter()
        .find(|f| f.name == "push_and_len")
        .expect("push_and_len");
    assert!(
        pn.ret_multi_types(&ir_no_inline.structs).is_some(),
        "push_and_len must have ret_multi_types when not inlined"
    );

    let ir = lower_program(&typed);
    for fname in ["make_tree"] {
        let f = ir.functions.iter().find(|f| f.name == fname).expect(fname);
        assert!(
            f.ret_multi_types(&ir.structs).is_some(),
            "{fname} must have ret_multi_types"
        );
        for bb in &f.blocks {
            for inst in &bb.insts {
                if let IrInst::StructNew { struct_id, .. } = inst {
                    let sname = &ir.structs[struct_id.0 as usize].name;
                    assert!(
                        !sname.starts_with("__Tuple"),
                        "{fname} must not allocate {sname}, found {inst:?}"
                    );
                }
                assert!(
                    !matches!(inst, IrInst::RcInc { .. } | IrInst::RcDec { .. }),
                    "{fname} must have zero wrapper RC ops, found {inst:?}"
                );
            }
        }
    }

    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let opt_ll = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("opt -O2 ok");
    let make_tree_ll = opt_ll
        .split("define ")
        .find(|s| s.contains("@__gob_fn_") && s.contains("_make_tree("))
        .expect("make_tree in opt_ll");
    assert!(
        make_tree_ll.starts_with("internal fastcc { ptr, i64 }"),
        "expected LLVM signature `internal fastcc {{ ptr, i64 }}`, got:\n{}",
        make_tree_ll.lines().next().unwrap_or("")
    );
    let alloc_calls = make_tree_ll.matches("gob_alloc_uninit(").count();
    assert_eq!(
        alloc_calls, 1,
        "make_tree must have only 1 gob_alloc_uninit (for Node::Branch), not __Tuple4 wrappers:\n{make_tree_ll}"
    );
    assert!(
        !make_tree_ll.contains("gob_rc_dec") && !make_tree_ll.contains("gob_free"),
        "make_tree must have zero gob_rc_dec / gob_free calls:\n{make_tree_ll}"
    );
}

#[test]
fn rc_rc_pair_and_caller_mutation() {
    let imports = "use std::collections::vec;\n";
    let body = r#"
fn make_pair(label: String, x: i64) -> (String, Vec[i64]) {
  let s = "{label}:{x}";
  let xs: Vec[i64] = [x, x + 1, x + 2];
  (s, xs)
}

fn run_all() with(Console) {
  let (s, xs) = make_pair("item", 10);
  let ys = vec::push(xs, 99);
  let z = match vec::get(ys, 3) {
    Option::Some(v) -> v,
    Option::None -> -1,
  };
  let l = vec::len(ys);
  println("{s},{l},{z}");
}
"#;
    assert_dual_backend_zero_leak("rc_rc_pair", imports, body, "item:10,4,99\n");
}

#[test]
fn aliased_rc_return_x_x_no_double_free() {
    let imports = "use std::collections::vec;\n";
    let body = r#"
fn dup_vec(x: i64) -> (Vec[i64], Vec[i64]) {
  let xs: Vec[i64] = [x, x + 1];
  (xs, xs)
}

fn dup_str(tag: String) -> (String, String) {
  let s = "hello-{tag}";
  (s, s)
}

fn run_all() with(Console) {
  let (a, b) = dup_vec(7);
  let a2 = vec::push(a, 100);
  let (s1, s2) = dup_str("gobln");
  let la = vec::len(a2);
  let lb = vec::len(b);
  println("{la},{lb},{s1},{s2}");
}
"#;
    assert_dual_backend_zero_leak(
        "aliased_x_x",
        imports,
        body,
        "3,2,hello-gobln,hello-gobln\n",
    );
}

#[test]
fn duplicate_field_read_and_unused_field_destructuring() {
    let imports = "use std::collections::vec;\n";
    let body = r#"
fn make_info(n: i64) -> (Vec[i64], String) {
  ([n, n + 10], "msg-{n}")
}

fn run_all() with(Console) {
  let t = make_info(5);
  let len1 = vec::len(t.0);
  let len2 = vec::len(t.0);
  let (_, only_msg) = make_info(9);
  let (only_vec, _) = make_info(12);
  let l = vec::len(only_vec);
  println("{len1},{len2},{only_msg},{l}");
}
"#;
    assert_dual_backend_zero_leak("dup_and_unused", imports, body, "2,2,msg-9,2\n");
}

#[test]
fn ignored_rc_return_drops_both_fields() {
    let imports = "use std::collections::vec;\n";
    let body = r#"
fn make_garbage(n: i64) -> (Vec[i64], String) {
  ([n, n + 1, n + 2], "tmp-{n}")
}

fn run_all() with(Console) {
  let _ = make_garbage(1);
  let _ = make_garbage(2);
  let _ = make_garbage(3);
  println("ok");
}
"#;
    assert_dual_backend_zero_leak("ignored_rc_ret", imports, body, "ok\n");
}

#[test]
fn early_return_effects_and_mixed_bool_f64_pairs() {
    let imports = "use std::float;\n";
    let body = r#"
fn checked_div(a: i64, b: i64) -> (bool, i64) {
  if b == 0 {
    return (false, 0);
  }
  assert(b != 0);
  (true, a / b)
}

fn parse_like(n: i64) -> (f64, String) with(Failed[String]) {
  if n < 0 {
    Failed::raise("neg");
  }
  (n as f64 + 0.5, "v-{n}")
}

fn run_all() with(Console) {
  let (ok1, q1) = checked_div(20, 4);
  let (ok2, q2) = checked_div(20, 0);
  let r1 = handle { parse_like(3) } {
    Failed[String]::raise(_) -> (-1.0, "err"),
  };
  let r2 = handle { parse_like(-1) } {
    Failed[String]::raise(m) -> (-2.0, m),
  };
  let f1 = float::format_fixed(r1.0, 1);
  let s1 = r1.1;
  let f2 = float::format_fixed(r2.0, 1);
  let s2 = r2.1;
  println("{ok1},{q1},{ok2},{q2},{f1},{s1},{f2},{s2}");
}
"#;
    assert_dual_backend_zero_leak(
        "early_ret_mixed",
        imports,
        body,
        "true,5,false,0,3.5,v-3,-2.0,neg\n",
    );
}

#[test]
fn disqualified_boundaries_still_work_with_zero_leaks() {
    let imports = "use std::collections::vec;\n";
    let body = r#"
fn addr_pair(x: i64) -> (i64, i64) {
  (x, x + 1)
}

fn apply_fn(f: fn(i64) -> (i64, i64), x: i64) -> (i64, i64) {
  f(x)
}

fn opt_pair(flag: bool) -> Option[(i64, i64)] {
  if flag {
    Option::Some((3, 4))
  } else {
    Option::None
  }
}

fn vec_pairs() -> Vec[(String, i64)] {
  [("a", 1), ("b", 2)]
}

fn triple(x: i64) -> (i64, i64, i64) {
  (x, x + 1, x + 2)
}

fn make_eq_pair(n: i64) -> (String, i64) {
  ("k-{n}", n)
}

fn run_all() with(Console) {
  let (a, b) = apply_fn(addr_pair, 10);
  let op = match opt_pair(true) {
    Option::Some((x, y)) -> x + y,
    Option::None -> 0,
  };
  let vp = vec_pairs();
  let (t0, t1, t2) = triple(1);
  assert_eq(make_eq_pair(4), make_eq_pair(4));
  let s = match vec::get(vp, 1) {
    Option::Some((k, v)) -> "{k}:{v}",
    Option::None -> "none",
  };
  println("{a},{b},{op},{s},{t0},{t1},{t2}");
}
"#;
    assert_dual_backend_zero_leak("disqualified_bounds", imports, body, "10,11,7,b:2,1,2,3\n");
}

#[test]
fn generalizes_to_3_and_4_tuples_and_handles_duplicate_and_unused_rc_slots() {
    let imports = "use std::collections::vec;\n";
    let body = r#"
fn make_3tuple(n: i64) -> (Vec[i32], String, f64) {
  let v: Vec[i32] = vec::repeat(n as i32, 3);
  (v, "s-{n}", (n as f64) * 1.5)
}

fn make_4tuple(n: usize) -> (Vec[i32], String, usize, bool) {
  let v: Vec[i32] = vec::repeat((n + 1) as i32, 2);
  (v, "t-{n}", n * 10, n % 2 == 0)
}

fn dup_rc_4tuple(x: Vec[i32]) -> (Vec[i32], Vec[i32], usize, bool) {
  (x, x, 0usize, true)
}

fn rec_3tuple(d: i64) -> (i64, i64, bool) with(Diverge) {
  if d <= 0 {
    (0, 1, true)
  } else {
    let (a, b, f) = rec_3tuple(d - 1);
    (b, a + b, !f)
  }
}

fn make_5tuple(x: i64) -> (i64, i64, i64, i64, i64) {
  (x, x + 1, x + 2, x + 3, x + 4)
}

fn make_4tuple_fnptr(x: i64) -> (fn(i64) -> i64, i64, usize, bool) {
  (|v| v + x, x, 1usize, false)
}

fn run_all() with(Console, Diverge) {
  let (v3, s3, f3) = make_3tuple(4);
  let (v4, s4, u4, b4) = make_4tuple(3);

  // Duplicate RC field return: CoW mutation on one alias must leave the other intact.
  let base: Vec[i32] = vec::repeat(9i32, 2);
  let (d1, d2, du, db) = dup_rc_4tuple(base);
  let d1_mut = d1.set(0, 77i32);

  // Unused RC return slots must still drop with zero leaks.
  let (_, only_s, _, _) = make_4tuple(5);
  let (only_v, _, _, _) = make_4tuple(6);

  // Recursive 3-tuple return.
  let (ra, rb, rf) = rec_3tuple(6);

  // 5-tuple and FnPtr-containing 4-tuple must remain boxed and work identically.
  let (p0, p1, p2, p3, p4) = make_5tuple(10);
  let (fp, fx, fu, fb) = make_4tuple_fnptr(2);
  let fval = fp(40);

  println(
    "{v3[0]},{s3},{f3}|{v4[0]},{s4},{u4},{b4}|{d1_mut[0]},{d2[0]},{du},{db}|{only_s},{only_v[0]}|{ra},{rb},{rf}|{p0},{p4}|{fval},{fx},{fu},{fb}",
  );
}
"#;
    assert_dual_backend_zero_leak(
        "tuple3_4_rc_corners",
        imports,
        body,
        "4,s-4,6.0|4,t-3,30,false|77,9,0,true|t-5,7|8,13,true|10,14|42,2,1,false\n",
    );

    let src = format!("{imports}\n{body}\nfn main() with(Console, Diverge) {{ run_all(); }}\n");
    let ast = parse_source("tuple3_4_rc_corners.gob", &src).expect("parse ok");
    let typed = check_program("tuple3_4_rc_corners.gob", &src, &ast).expect("typeck ok");
    let mut ir = lower_program_raw(&typed);
    optimize_pre_rc(
        &mut ir,
        &OptOptions {
            inline: false,
            ..OptOptions::default()
        },
    );
    for (fname, expected_arity) in [
        ("make_3tuple", 3usize),
        ("make_4tuple", 4usize),
        ("dup_rc_4tuple", 4usize),
        ("rec_3tuple", 3usize),
    ] {
        let f = ir.functions.iter().find(|f| f.name == fname).expect(fname);
        let tys = f
            .ret_multi_types(&ir.structs)
            .unwrap_or_else(|| panic!("{fname} must be unboxed"));
        assert_eq!(tys.len(), expected_arity, "{fname} arity");
    }
    for boxed_name in ["make_5tuple", "make_4tuple_fnptr"] {
        let f = ir
            .functions
            .iter()
            .find(|f| f.name == boxed_name)
            .expect(boxed_name);
        assert!(
            f.ret_multi_types(&ir.structs).is_none(),
            "{boxed_name} must remain boxed"
        );
    }

    // Verify fannkuch_redux next_perm is unboxed end-to-end (IR, LLVM, zero alloc/free).
    let fk_src = fs::read_to_string("bench/gob/fannkuch_redux.gob").expect("read fannkuch");
    let fk_ast = parse_source("fannkuch_redux.gob", &fk_src).expect("parse ok");
    let fk_typed = check_program("fannkuch_redux.gob", &fk_src, &fk_ast).expect("typeck ok");
    let fk_ir = gobln::lower_program(&fk_typed);
    let np = fk_ir
        .functions
        .iter()
        .find(|f| f.name == "next_perm")
        .expect("next_perm");
    assert_eq!(
        np.ret_multi_types(&fk_ir.structs).map(|v| v.len()),
        Some(4),
        "next_perm must unbox 4-tuple return"
    );
    let raw_ll = gobln::emit_llvm_ir(&fk_ir, gobln::EmitMode::Executable);
    let opt_ll = gobln::optimize_llvm_ir(&raw_ll, gobln::OptLevel::O2).expect("opt O2 ok");
    assert!(
        raw_ll.contains("define internal fastcc { ptr, ptr, i64, i1 } @__gob_fn_1_next_perm("),
        "next_perm raw LLVM signature must be internal fastcc 4-field aggregate"
    );
    assert!(
        opt_ll.contains("define internal fastcc { ptr, ptr, i64, i1 } @__gob_fn_1_next_perm(")
            || !opt_ll.contains("@__gob_fn_1_next_perm("),
        "next_perm must either keep internal fastcc 4-field aggregate signature or be fully inlined"
    );
    assert!(
        !opt_ll.contains("gob_alloc_uninit") && !opt_ll.contains("gob_free"),
        "fannkuch_redux LLVM IR must have zero gob_alloc_uninit/gob_free after unboxing"
    );
}
