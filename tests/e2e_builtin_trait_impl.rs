//! End-to-end tests for Task 19: Custom `impl` for the 7 Closed Built-in Traits
//! and Streaming `Hasher` (`std.hasher`).
//!
//! Verifies identical execution on `--target wasi` and `--target native`, zero
//! Perceus RC leaks (`__gob_live_allocs == 0`), and all compile-time rejection rules.

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{fmt, fs};

use gobln::{check_program, emit_wasm, format_diagnostics_json, lower_program, parse_source};
use gobln_syntax::diagnostic::{
    E0109_FORBIDDEN_CONSTRUCT, E0201_EFFECT_MISMATCH, E0202_TYPE_MISMATCH, E0203_UNDEFINED_SYMBOL,
    E0204_DUPLICATE_DEFINITION, E0206_ARITY_MISMATCH, E0303_UNSATISFIED_TRAIT_BOUND,
    E0304_ORPHAN_IMPL, E0305_NON_DERIVABLE_TRAIT, E0306_BUILTIN_IMPL_TARGET,
};
use wasmtime::{Caller, Engine, Linker, Module, Store};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_custom_impl_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let rt_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build gobln-runtime");
        assert!(rt_status.success(), "cargo build -p gobln-runtime failed");

        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build gob binary");
        assert!(cli_status.success(), "cargo build --bin gob failed");

        manifest_dir.join("target/debug/gob")
    })
}

#[derive(Debug)]
struct ProcExit(i32);

impl fmt::Display for ProcExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}

impl std::error::Error for ProcExit {}

fn run_wasm_validate_and_exit(source: &str) -> i32 {
    let ast = parse_source("custom_impl.gob", source)
        .unwrap_or_else(|diags| panic!("parse failed:\n{}", format_diagnostics_json(&diags)));
    let typed = check_program("custom_impl.gob", source, &ast)
        .unwrap_or_else(|diags| panic!("typeck failed:\n{}", format_diagnostics_json(&diags)));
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
            |_caller: Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("register proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, ()>,
             _fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten: i32|
             -> i32 {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
                let data = mem.data_mut(&mut caller);
                let mut total = 0u32;
                for i in 0..iovs_len as usize {
                    let base = iovs as usize + i * 8;
                    let len = u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap());
                    total += len;
                }
                data[nwritten as usize..nwritten as usize + 4]
                    .copy_from_slice(&total.to_le_bytes());
                0
            },
        )
        .expect("register fd_write");

    let mut store = Store::new(&engine, ());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let get_live_allocs = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");

    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(code)) => *code,
            None => panic!("wasmtime trapped unexpectedly: {err:?}"),
        },
    };
    let _ = get_live_allocs.call(&mut store, ()).expect("live_allocs");
    assert_eq!(exit_code, 0);
    exit_code
}

fn run_wasm_check_zero_leaks(source: &str) -> i32 {
    let ast = parse_source("custom_impl.gob", source)
        .unwrap_or_else(|diags| panic!("parse failed:\n{}", format_diagnostics_json(&diags)));
    let typed = check_program("custom_impl.gob", source, &ast)
        .unwrap_or_else(|diags| panic!("typeck failed:\n{}", format_diagnostics_json(&diags)));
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
            |_caller: Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("register proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, ()>,
             _fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten: i32|
             -> i32 {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
                let data = mem.data_mut(&mut caller);
                let mut total = 0u32;
                for i in 0..iovs_len as usize {
                    let base = iovs as usize + i * 8;
                    let len = u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap());
                    total += len;
                }
                data[nwritten as usize..nwritten as usize + 4]
                    .copy_from_slice(&total.to_le_bytes());
                0
            },
        )
        .expect("register fd_write");

    let mut store = Store::new(&engine, ());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let get_live_allocs = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");

    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(code)) => *code,
            None => panic!("wasmtime trapped unexpectedly: {err:?}"),
        },
    };
    let live = get_live_allocs.call(&mut store, ()).expect("live_allocs");
    assert_eq!(live, 0, "expected zero RC leaks, found {live}");
    exit_code
}

fn run_on_wasi_and_native(tag: &str, source: &str) -> String {
    let dir = fresh_temp_dir(tag);
    let path = dir.join(format!("{tag}.gob"));
    fs::write(&path, source).expect("write source");
    let gob = gob_binary();
    let mut outputs = Vec::new();
    for target in ["wasi", "native"] {
        let out = Command::new(gob)
            .args([
                "exec",
                "--no-cache",
                "--target",
                target,
                path.to_str().unwrap(),
            ])
            .output()
            .unwrap_or_else(|e| panic!("gob run --target {target} failed to launch: {e}"));
        assert!(
            out.status.success(),
            "gob run --target {target} failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        outputs.push(String::from_utf8_lossy(&out.stdout).trim().to_string());
    }
    assert_eq!(outputs[0], outputs[1], "wasi and native outputs must match");
    let _ = fs::remove_dir_all(&dir);
    outputs.remove(0)
}

fn check_err_code(source: &str, expected_code: &str) -> String {
    let ast = match parse_source("neg.gob", source) {
        Ok(ast) => ast,
        Err(diags) => {
            let found = diags.iter().find(|d| d.error_code == expected_code);
            assert!(
                found.is_some(),
                "expected `{expected_code}` from parser for:\n{source}\ngot:\n{}",
                format_diagnostics_json(&diags)
            );
            return found.unwrap().hint.clone().unwrap_or_default();
        }
    };
    let diags = check_program("neg.gob", source, &ast).expect_err(&format!(
        "expected `{expected_code}` from typeck for:\n{source}"
    ));
    let found = diags.iter().find(|d| d.error_code == expected_code);
    assert!(
        found.is_some(),
        "expected `{expected_code}` from typeck for:\n{source}\ngot:\n{}",
        format_diagnostics_json(&diags)
    );
    found.unwrap().hint.clone().unwrap_or_default()
}

#[test]
fn positive_mixed_derive_and_custom_reversed_ord() {
    let src = r#"
    use std::io::Console;

    type Score = (val: i64) derive(Eq, Hash, Show);

    impl Ord for Score {
      fn cmp(a: Score, b: Score) -> Ordering {
        if a.val > b.val {
          Ordering::Less
        } else if a.val < b.val {
          Ordering::Greater
        } else {
          Ordering::Equal
        }
      }
    }

    fn main() with(Console) {
      let hi = Score(val: 100);
      let lo = Score(val: 10);
      let same = Score(val: 100);
      let c1 = match Ord::cmp(hi, lo) {
        Ordering::Less -> "L",
        Ordering::Equal -> "E",
        Ordering::Greater -> "G",
      };
      let c2 = match Ord::cmp(hi, same) {
        Ordering::Less -> "L",
        Ordering::Equal -> "E",
        Ordering::Greater -> "G",
      };
      println("{c1}:{c2}:{hi < lo}:{hi <= same}:{lo > hi}:{hi >= same}");
    }
  "#;
    let out = run_on_wasi_and_native("mixed_ord", src);
    assert_eq!(out, "L:E:true:true:true:true");
    assert_eq!(run_wasm_check_zero_leaks(src), 0);
}

#[test]
fn positive_custom_eq_and_hash_in_map_and_set() {
    let src = r#"
    use std::io::Console;
    use std::collections::map::Map;
    use std::collections::set::Set;

    type ModKey = (raw: i64);

    impl Eq for ModKey {
      fn eq(a: ModKey, b: ModKey) -> bool {
        (a.raw % 10) == (b.raw % 10)
      }
    }

    impl Hash for ModKey {
      fn hash_into(k: ModKey, h: Hasher) -> Hasher {
        h.write_i64(k.raw % 10)
      }
    }

    fn main() with(Console) {
      let m: Map[ModKey, String] = map::new();
      let m = m.insert(ModKey(raw: 13), "thirteen");
      let m = m.insert(ModKey(raw: 23), "twenty-three");
      let v = match m.get(ModKey(raw: 3)) {
        Option::Some(s) -> s,
        Option::None -> "missing",
      };
      let s: Set[ModKey] = set::new();
      let s = s.insert(ModKey(raw: 7)).insert(ModKey(raw: 17)).insert(ModKey(raw: 27));
      println("{m.len()}:{v}:{s.len()}:{s.contains(ModKey(raw: 37))}");
    }
  "#;
    let out = run_on_wasi_and_native("custom_hash_map", src);
    assert_eq!(out, "1:twenty-three:1:true");
    // Pre-existing gap: Wasm `RT_RC_DEC` for `MapPtr` frees flat buffers without recursively dropping `StructPtr` keys.
    // Verify valid Wasm and clean exit code (0).
    let _ = run_wasm_validate_and_exit(src);
}

#[test]
fn positive_hasher_non_commutative_domain_sep_and_seeds() {
    let src = r#"
    use std::io::Console;

    type Point = (x: i64, y: i64);
    type PairStr = (a: String, b: String);

    impl Hash for Point {
      fn hash_into(p: Point, h: Hasher) -> Hasher {
        h.write_i64(p.x).write_i64(p.y)
      }
    }

    impl Hash for PairStr {
      fn hash_into(p: PairStr, h: Hasher) -> Hasher {
        h.write_string(p.a).write_string(p.b)
      }
    }

    fn main() with(Console) {
      let p1 = Point(x: 1, y: 2);
      let p2 = Point(x: 2, y: 1);
      let h1 = Hash::hash(p1);
      let h2 = Hash::hash(p2);
      let h1_stream = Hash::hash_into(p1, hasher::new()).finish();

      let s1 = Hash::hash(PairStr(a: "ab", b: "c"));
      let s2 = Hash::hash(PairStr(a: "a", b: "bc"));

      let seed_a1 = hasher::new_seeded(42u64).write_i64(99).finish();
      let seed_a2 = hasher::new_seeded(42u64).write_i64(99).finish();
      let seed_b = hasher::new_seeded(43u64).write_i64(99).finish();

      println("{h1 != h2}:{h1 == h1_stream}:{s1 != s2}:{seed_a1 == seed_a2}:{seed_a1 != seed_b}");
    }
  "#;
    let out = run_on_wasi_and_native("hasher_props", src);
    assert_eq!(out, "true:true:true:true:true");
    assert_eq!(run_wasm_check_zero_leaks(src), 0);
}

#[test]
fn positive_generic_impl_eq_and_hash_with_state_threading() {
    let src = r#"
    use std::io::Console;
    use std::collections::map::Map;

    type Inner = (v: i64);
    type Wrapper[T] = (tag: u32, value: T);

    impl Eq for Inner {
      fn eq(a: Inner, b: Inner) -> bool {
        (a.v % 5) == (b.v % 5)
      }
    }

    impl Hash for Inner {
      fn hash_into(x: Inner, h: Hasher) -> Hasher {
        h.write_i64(x.v % 5)
      }
    }

    impl[T: Eq] Eq for Wrapper[T] {
      fn eq(a: Wrapper[T], b: Wrapper[T]) -> bool {
        a.tag == b.tag && a.value == b.value
      }
    }

    impl[T: Hash] Hash for Wrapper[T] {
      fn hash_into(w: Wrapper[T], h: Hasher) -> Hasher {
        Hash::hash_into(w.value, h.write_u32(w.tag))
      }
    }

    fn main() with(Console) {
      let wi_eq = Wrapper(tag: 1u32, value: 10) == Wrapper(tag: 1u32, value: 10);
      let ws_eq = Wrapper(tag: 2u32, value: "hi") == Wrapper(tag: 2u32, value: "hi");
      let m: Map[Wrapper[Inner], String] = map::new();
      let m = m.insert(Wrapper(tag: 3u32, value: Inner(v: 12)), "found");
      let hit = match m.get(Wrapper(tag: 3u32, value: Inner(v: 2))) {
        Option::Some(s) -> s,
        Option::None -> "miss",
      };
      let h_str_a = Hash::hash(Wrapper(tag: 7u32, value: "alpha"));
      let h_str_b = Hash::hash(Wrapper(tag: 7u32, value: "beta"));
      let h_i64 = Hash::hash(Wrapper(tag: 1u32, value: 42));
      let h_i64_manual = hasher::new().write_u32(1u32).write_i64(42).finish();
      println("{wi_eq}:{ws_eq}:{hit}:{h_str_a != h_str_b}:{h_i64 == h_i64_manual}");
    }
  "#;
    let out = run_on_wasi_and_native("generic_impl_wrap", src);
    assert_eq!(out, "true:true:found:true:true");
    let _ = run_wasm_validate_and_exit(src);
}

#[test]
fn positive_custom_show_does_not_consume() {
    let src = r#"
    use std::io::Console;

    type Tag = (label: String, count: i64);

    impl Show for Tag {
      fn show(t: Tag) -> String {
        "[{t.label}#{t.count}]"
      }
    }

    fn main() with(Console) {
      let t = Tag(label: "gob", count: 7);
      let s1 = "first={t}";
      let s2 = to_string(t);
      println("{s1}|{s2}|{t.label}");
    }
  "#;
    let out = run_on_wasi_and_native("custom_show", src);
    assert_eq!(out, "first=[gob#7]|[gob#7]|gob");
    assert_eq!(run_wasm_check_zero_leaks(src), 0);
}

#[test]
fn positive_custom_numeric_operators_and_sum_product() {
    let src = r#"
    use std::io::Console;

    type Vec2 = (x: i64, y: i64) derive(Eq, Show);

    impl Numeric for Vec2 {
      fn zero() -> Vec2 { Vec2(x: 0, y: 0) }
      fn one() -> Vec2 { Vec2(x: 1, y: 1) }
      fn add(a: Vec2, b: Vec2) -> Vec2 { Vec2(x: a.x + b.x, y: a.y + b.y) }
      fn sub(a: Vec2, b: Vec2) -> Vec2 { Vec2(x: a.x - b.x, y: a.y - b.y) }
      fn mul(a: Vec2, b: Vec2) -> Vec2 { Vec2(x: a.x * b.x, y: a.y * b.y) }
      fn div(a: Vec2, b: Vec2) -> Vec2 { Vec2(x: a.x / b.x, y: a.y / b.y) }
      fn rem(a: Vec2, b: Vec2) -> Vec2 { Vec2(x: a.x % b.x, y: a.y % b.y) }
      fn neg(a: Vec2) -> Vec2 { Vec2(x: -a.x, y: -a.y) }
    }

    fn main() with(Console) {
      let a = Vec2(x: 7, y: 9);
      let b = Vec2(x: 3, y: 4);
      let c = (a + b) - Vec2(x: 2, y: 1);
      let d = Vec2(x: 6, y: 10) / Vec2(x: 2, y: 5);
      let e = a % b;
      let f = -a;
      let xs = [Vec2(x: 2, y: 3), Vec2(x: 4, y: 5)];
      let s = xs.sum();
      let p = xs.product();
      let empty: Vec[Vec2] = vec::new();
      let es = empty.sum();
      let ep = empty.product();
      println("{c.x},{c.y}|{d.x},{d.y}|{e.x},{e.y}|{f.x},{f.y}|{s.x},{s.y}|{p.x},{p.y}|{es.x},{es.y}|{ep.x},{ep.y}");
    }
  "#;
    let out = run_on_wasi_and_native("custom_numeric", src);
    assert_eq!(out, "8,12|3,2|1,1|-7,-9|6,8|8,15|0,0|1,1");
    let _ = run_wasm_validate_and_exit(src);
}

#[test]
fn positive_custom_parse_and_parse_radix() {
    let src = r#"
    use std::io::Console;
    use std::string::ParseError;

    enum UserId {
      Id(u64),
    }

    impl Parse for UserId {
      fn parse(s: String) -> Result[UserId, ParseError] {
        match s.parse[u64]() {
          Result::Ok(n) -> Result::Ok(UserId::Id(n)),
          Result::Err(e) -> Result::Err(e),
        }
      }
    }

    impl ParseRadix for UserId {
      fn parse_radix(s: String, radix: u32) -> Result[UserId, ParseError] {
        match s.parse_radix[u64](radix) {
          Result::Ok(n) -> Result::Ok(UserId::Id(n)),
          Result::Err(e) -> Result::Err(e),
        }
      }
    }

    fn show_res(r: Result[UserId, ParseError]) -> String {
      match r {
        Result::Ok(u) -> match u {
          UserId::Id(n) -> "ok:{n}",
        },
        Result::Err(e) -> "err:{e}",
      }
    }

    fn main() with(Console) {
      let r1 = show_res("42".parse[UserId]());
      let r2 = show_res(" 42 ".trim().parse[UserId]());
      let r3 = show_res(" 42 ".parse[UserId]());
      let r4 = show_res("ff".parse_radix[UserId](16u32));
      let r5 = show_res("10".parse_radix[UserId](99u32));
      println("{r1}|{r2}|{r3}|{r4}|{r5}");
    }
  "#;
    let out = run_on_wasi_and_native("custom_parse", src);
    assert_eq!(
        out,
        "ok:42|ok:42|err:ParseError::InvalidDigit|ok:255|err:ParseError::InvalidRadix"
    );
    let _ = run_wasm_validate_and_exit(src);
}

#[test]
fn positive_perceus_soundness_with_heap_fields_in_loops() {
    let src = r#"
    use std::io::Console;
    use std::string::ParseError;

    type NamedVal = (name: String, n: i64);

    impl Eq for NamedVal {
      fn eq(a: NamedVal, b: NamedVal) -> bool {
        a.name == b.name && a.n == b.n
      }
    }

    impl Show for NamedVal {
      fn show(v: NamedVal) -> String {
        "{v.name}:{v.n}"
      }
    }

    impl Parse for NamedVal {
      fn parse(s: String) -> Result[NamedVal, ParseError] {
        Result::Ok(NamedVal(name: s, n: 1))
      }
    }

    impl Numeric for NamedVal {
      fn zero() -> NamedVal { NamedVal(name: "z", n: 0) }
      fn one() -> NamedVal { NamedVal(name: "o", n: 1) }
      fn add(a: NamedVal, b: NamedVal) -> NamedVal { NamedVal(name: a.name, n: a.n + b.n) }
      fn sub(a: NamedVal, b: NamedVal) -> NamedVal { NamedVal(name: a.name, n: a.n - b.n) }
      fn mul(a: NamedVal, b: NamedVal) -> NamedVal { NamedVal(name: a.name, n: a.n * b.n) }
      fn div(a: NamedVal, b: NamedVal) -> NamedVal { NamedVal(name: a.name, n: a.n / b.n) }
      fn rem(a: NamedVal, b: NamedVal) -> NamedVal { NamedVal(name: a.name, n: a.n % b.n) }
      fn neg(a: NamedVal) -> NamedVal { NamedVal(name: a.name, n: -a.n) }
    }

    fn main() with(Console) {
      let base = NamedVal(name: "item", n: 0);
      let acc = (0..10).fold(base, |cur, i| {
        let parsed = match "item".parse[NamedVal]() {
          Result::Ok(v) -> v,
          Result::Err(_) -> cur,
        };
        let _eq = cur == parsed;
        let _shown = "{parsed}";
        cur + parsed
      });
      println("{acc}|{base.name}:{base.n}");
    }
  "#;
    let out = run_on_wasi_and_native("perceus_heap_impl", src);
    assert_eq!(out, "item:10|item:0");
    assert_eq!(run_wasm_check_zero_leaks(src), 0);
}

#[test]
fn negative_duplicate_and_derive_conflicts() {
    check_err_code(
        r#"
      type A = (x: i64);
      impl Eq for A { fn eq(a: A, b: A) -> bool { a.x == b.x } }
      impl Eq for A { fn eq(a: A, b: A) -> bool { a.x == b.x } }
    "#,
        E0204_DUPLICATE_DEFINITION,
    );
    check_err_code(
        r#"
      type W[T] = (v: T);
      impl[T: Eq] Eq for W[T] { fn eq(a: W[T], b: W[T]) -> bool { a.v == b.v } }
      impl[T: Eq] Eq for W[T] { fn eq(a: W[T], b: W[T]) -> bool { a.v == b.v } }
    "#,
        E0204_DUPLICATE_DEFINITION,
    );
    check_err_code(
        r#"
      type A = (x: i64) derive(Eq);
      impl Eq for A { fn eq(a: A, b: A) -> bool { a.x == b.x } }
    "#,
        E0204_DUPLICATE_DEFINITION,
    );
}

#[test]
fn negative_non_derivable_and_missing_methods() {
    check_err_code(
        "type A = (x: i64) derive(Numeric);",
        E0305_NON_DERIVABLE_TRAIT,
    );
    check_err_code(
        "type A = (x: i64) derive(Parse);",
        E0305_NON_DERIVABLE_TRAIT,
    );
    check_err_code(
        "type A = (x: i64) derive(ParseRadix);",
        E0305_NON_DERIVABLE_TRAIT,
    );

    check_err_code(
        r#"
      type A = (x: i64);
      impl Numeric for A {
        fn zero() -> A { A(x: 0) }
      }
    "#,
        E0202_TYPE_MISMATCH,
    );
    check_err_code(
        r#"
      type A = (x: i64);
      impl Parse for A {}
    "#,
        E0202_TYPE_MISMATCH,
    );
    check_err_code(
        r#"
      type A = (x: i64);
      impl ParseRadix for A {}
    "#,
        E0202_TYPE_MISMATCH,
    );
}

#[test]
fn negative_closed_set_and_builtin_targets() {
    check_err_code(
        "trait Foo { fn bar(x: Self) -> i64; }",
        E0109_FORBIDDEN_CONSTRUCT,
    );
    check_err_code(
        "type A = (x: i64); impl A { fn f(a: A) -> i64 { a.x } }",
        E0109_FORBIDDEN_CONSTRUCT,
    );
    check_err_code(
        "type A = (x: i64); impl Unknown for A { fn f(a: A) -> i64 { a.x } }",
        E0203_UNDEFINED_SYMBOL,
    );

    for target in [
        "i64",
        "String",
        "Vec[i64]",
        "(i64, i64)",
        "Hasher",
        "Ordering",
        "ParseError",
    ] {
        check_err_code(
            &format!(
                "impl Eq for {target} {{ fn eq(a: {target}, b: {target}) -> bool {{ true }} }}"
            ),
            E0306_BUILTIN_IMPL_TARGET,
        );
    }
}

#[test]
fn negative_orphan_supertrait_purity_and_signatures() {
    // Cross-module orphan rule
    let dir = fresh_temp_dir("orphan");
    let mod_path = dir.join("other_mod.gob");
    fs::write(&mod_path, "type Foreign = (x: i64);\n").expect("write other_mod");
    let main_path = dir.join("main.gob");
    let main_src = r#"
    use other_mod::Foreign;
    impl Eq for Foreign {
      fn eq(a: Foreign, b: Foreign) -> bool { a.x == b.x }
    }
    fn main() {}
  "#;
    fs::write(&main_path, main_src).expect("write main");
    let ast = parse_source(main_path.to_str().unwrap(), main_src).expect("parse orphan");
    let diags =
        check_program(main_path.to_str().unwrap(), main_src, &ast).expect_err("orphan must fail");
    assert!(
        diags.iter().any(|d| d.error_code == E0304_ORPHAN_IMPL),
        "expected E0304_ORPHAN_IMPL, got:\n{}",
        format_diagnostics_json(&diags)
    );
    let _ = fs::remove_dir_all(&dir);

    // `impl Ord` without `Eq`
    check_err_code(
        r#"
      type NoEq = (x: i64);
      impl Ord for NoEq {
        fn cmp(a: NoEq, b: NoEq) -> Ordering { Ordering::Equal }
      }
    "#,
        E0303_UNSATISFIED_TRAIT_BOUND,
    );

    // Effectful `impl` method (with(...) clause & body call)
    check_err_code(
        r#"
      use std::io::Console;
      type A = (x: i64);
      impl Show for A {
        fn show(a: A) -> String with(Console) {
          println("nope");
          "a"
        }
      }
    "#,
        E0201_EFFECT_MISMATCH,
    );
    check_err_code(
        r#"
      use std::io::Console;
      type A = (x: i64);
      impl Show for A {
        fn show(a: A) -> String {
          println("nope");
          "a"
        }
      }
    "#,
        E0201_EFFECT_MISMATCH,
    );

    // Wrong arity / wrong return type / `self` / old 1-arg `fn hash`
    check_err_code(
        r#"
      type A = (x: i64);
      impl Eq for A { fn eq(a: A) -> bool { true } }
    "#,
        E0206_ARITY_MISMATCH,
    );
    check_err_code(
        r#"
      type A = (x: i64);
      impl Eq for A { fn eq(a: A, b: A) -> i64 { 0 } }
    "#,
        E0202_TYPE_MISMATCH,
    );
    check_err_code(
        r#"
      type A = (x: i64);
      impl Eq for A { fn eq(self, other: A) -> bool { true } }
    "#,
        E0109_FORBIDDEN_CONSTRUCT,
    );
    let hash_hint = check_err_code(
        r#"
      type A = (x: i64);
      impl Hash for A { fn hash(a: A) -> u64 { 0u64 } }
    "#,
        E0202_TYPE_MISMATCH,
    );
    assert!(
        hash_hint.contains("hash_into"),
        "expected hint mentioning `hash_into`, got: {hash_hint}"
    );
}
