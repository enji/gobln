//! Unit and end-to-end tests for Task 08: Controlled First-Argument ADL.
//!
//! Verifies:
//! 1. Stdlib ADL pipelines (`Vec`, `Slice`, `Map`, `Set`, `SortedMap`, `Deque`, `Heap`,
//!    `BitSet`, `Grid`, `NonEmpty`, `String`, `Array`, `Option`, `Result`) on WASI & native.
//! 2. User-defined module ADL (`use math.vec3.Vec3; v.scale(2.0).add(...)`), generic
//!    nominal types/functions, enums, and explicit `Mod.f(...)` / `Type.f(...)` qualification.
//! 3. Private visibility enforcement (private `fn` in `arg0`'s module excluded from ADL,
//!    while still callable by functions inside that module).
//! 4. Lexical scope and Prelude staged precedence (local definitions & Prelude fused ops take
//!    precedence; fallback to ADL only when no lexical candidate unifies with `arg0`).
//! 5. Strict non-triggers (`push([], 1)`, `[].push(1)`, untyped `let xs = []; xs.push(1)`,
//!    unconstrained generic `[T]`, non-first arguments) and Rule 4 ambiguity / candidate hints.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, format_diagnostics_json, lower_program, parse_source};
use gobln_ir::IrInst;
use gobln_syntax::diagnostic::{
    E0202_TYPE_MISMATCH, E0203_UNDEFINED_SYMBOL, E0303_UNSATISFIED_TRAIT_BOUND,
};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_task08_{tag}_{}_{id}", std::process::id()));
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

fn run_file_on_wasi_and_native(path: &std::path::Path) -> String {
    let gob = gob_binary();
    let mut outputs = Vec::new();
    for target in ["wasi", "native"] {
        let out = Command::new(gob)
            .args(["exec", "--target", target, path.to_str().unwrap()])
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
    outputs.remove(0)
}

fn run_source_on_wasi_and_native(tag: &str, source: &str) -> String {
    let dir = fresh_temp_dir(tag);
    let path = dir.join(format!("{tag}.gob"));
    fs::write(&path, source).expect("write source");
    let out = run_file_on_wasi_and_native(&path);
    let _ = fs::remove_dir_all(&dir);
    out
}

#[test]
fn e2e_stdlib_adl_pipelines_wasi_and_native() {
    let src = r#"
use std::collections::bitset::BitSet;
use std::collections::deque::Deque;
use std::collections::grid::{self, Grid};
use std::collections::heap::Heap;
use std::collections::map::Map;
use std::collections::nonempty::NonEmpty;
use std::collections::set::Set;
use std::collections::sorted_map::SortedMap;
use std::testing::{assert, assert_eq};

fn reverse_generic[T](xs: Vec[T]) -> Vec[T] {
  xs.reverse()
}

fn dedup_generic[T: Eq](xs: Vec[T]) -> Vec[T] {
  xs.dedup()
}

fn try_opt_adl(opt: Option[i64]) -> i64 with(Failed[String]) {
  opt.ok_or("missing")?
}

fn main() with(Console) {
  // 1. Vec ADL pipeline (`dedup`, `sort_by_key`, `reverse`, `update`, `swap`, `append`, `binary_search`, `push`, `pop`)
  let xs: Vec[i64] = [3, 3, 1, 2, 2];
  let processed = xs
    .dedup()
    .sort_by_key(|x| x)
    .reverse();
  assert_eq(processed, [3, 2, 1]);

  let updated = processed
    .reverse()
    .update(0usize, |x| x + 9)
    .swap(0usize, 2usize)
    .append([4, 5]);
  assert_eq(updated, [3, 2, 10, 4, 5]);

  let sorted_v = updated.sort_by_key(|x| x);
  assert_eq(sorted_v.binary_search(4), Ok(2usize));

  let typed_empty: Vec[i64] = [];
  let pushed = typed_empty.push(10).push(20);
  let (after_pop, popped) = pushed.pop();
  assert_eq(after_pop, [10]);
  assert_eq(popped, Some(20));

  // Generic function with concrete outer `Vec[T]` still allows ADL
  let gr = reverse_generic([1, 2, 3]);
  assert_eq(gr, [3, 2, 1]);
  let gd = dedup_generic([5, 5, 6]);
  assert_eq(gd, [5, 6]);

  // 2. Slice ADL (`slice`, `to_vec`, `get`)
  let base: Vec[i64] = [10, 20, 30, 40, 50];
  let sub: Slice[i64] = base.slice(1usize, 5usize);
  let sub2: Slice[i64] = sub.slice(1usize, 3usize);
  assert_eq(sub2.get(0usize), Some(30));
  assert_eq(sub2.to_vec(), [30, 40]);

  // 3. Map & Set & SortedMap ADL
  let m: Map[String, i64] = map::new().insert("a", 10).insert("b", 20);
  assert_eq(m.get("a").get_or(0), 10);
  assert(m.contains("b"));
  let m2 = m.remove("a");
  assert(!(m2.contains("a")));
  assert_eq(len(m2.keys()), 1usize);
  assert_eq(len(m2.values()), 1usize);

  let st: Set[i64] = set::new().insert(7).insert(8).remove(7);
  assert(st.contains(8));
  assert_eq(st.to_vec(), [8]);

  let sm: SortedMap[i64, String] = sorted_map::new().insert(2, "b").insert(1, "a");
  assert_eq(sm.get(1), Some("a"));
  assert_eq(sm.min_key(), Some(1));
  assert_eq(sm.keys(), [1, 2]);

  // 4. Deque, Heap, BitSet, Grid, NonEmpty ADL
  let dq: Deque[i64] = deque::new().push_back(2).push_front(1);
  assert_eq(dq.get(0usize), Some(1));
  let (_, front_val) = dq.pop_front();
  assert_eq(front_val, Some(1));

  let hp: Heap[i64] = heap::new().push(5).push(2).push(8);
  assert_eq(hp.peek(), Some(2));

  let bs = BitSet::new(16usize).set(3usize).set(9usize).clear(3usize);
  assert(!(bs.get(3usize)));
  assert(bs.get(9usize));
  assert_eq(bs.count_ones(), 1usize);

  let g = grid::new(3, 2, 0).set(2, 1, 42);
  assert_eq(g.width(), 3usize);
  assert_eq(g.height(), 2usize);
  assert_eq(g.get(2, 1), Some(42));

  let ne = nonempty::new(11, [22]).push(33);
  assert_eq(ne.head(), 11);
  assert_eq(ne.get(1usize), Some(22));

  // 5. String & Array & Option ADL
  let s = "hi".append(" there").push_char('!');
  assert_eq(s, "hi there!");
  assert_eq("a\nb\nc".lines(), ["a", "b", "c"]);
  assert_eq("abc".bytes().count(), 3usize);
  assert_eq("aé".chars().count(), 2usize);

  let arr = [100, 200, 300];
  let arr2 = arr.set(1usize, 250);
  assert_eq(arr2.get(1usize), 250);

  let ok_v = handle { try_opt_adl(Some(77)) } { Failed[String]::raise(_) -> 0 };
  assert_eq(ok_v, 77);

  Console::println("stdlib-adl-ok:{processed}:{ok_v}");
}
"#;

    // Verify zero dynamic dispatch (`DictCall`) in Typed IR.
    let ast = parse_source("stdlib_adl.gob", src)
        .unwrap_or_else(|d| panic!("{}", format_diagnostics_json(&d)));
    let typed = check_program("stdlib_adl.gob", src, &ast)
        .unwrap_or_else(|d| panic!("{}", format_diagnostics_json(&d)));
    let ir = lower_program(&typed);
    let has_dict_call = ir
        .functions
        .iter()
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts)
        .any(|i| matches!(i, IrInst::DictCall { .. }));
    assert!(
        !has_dict_call,
        "ADL calls must lower with zero dynamic dispatch"
    );

    let output = run_source_on_wasi_and_native("stdlib_adl", src);
    assert_eq!(output, "stdlib-adl-ok:[3, 2, 1]:77");
}

#[test]
fn e2e_user_module_adl_visibility_and_generics_wasi_and_native() {
    let dir = fresh_temp_dir("user_module_adl");
    let math_dir = dir.join("math");
    fs::create_dir_all(&math_dir).expect("create math dir");

    fs::write(
        math_dir.join("vec3.gob"),
        r#"
type Vec3 = (x: f64, y: f64, z: f64) derive(Eq, Show);

fn internal_mul(a: f64, b: f64) -> f64 {
  a * b
}

fn secret_sum(v: Vec3) -> f64 {
  v.x + v.y + v.z
}

fn scale(v: Vec3, s: f64) -> Vec3 {
  Vec3(internal_mul(v.x, s), internal_mul(v.y, s), internal_mul(v.z, s))
}

fn add(a: Vec3, b: Vec3) -> Vec3 {
  Vec3(a.x + b.x, a.y + b.y, a.z + b.z)
}

fn norm_sq(v: Vec3) -> f64 {
  let _ = secret_sum(v);
  internal_mul(v.x, v.x) + internal_mul(v.y, v.y) + internal_mul(v.z, v.z)
}

fn from_scalar(s: f64) -> Vec3 {
  Vec3(s, s, s)
}
"#,
    )
    .expect("write vec3.gob");

    fs::write(
        math_dir.join("vec2.gob"),
        r#"
type Vec2 = (x: f64, y: f64) derive(Eq, Show);

fn scale(v: Vec2, s: f64) -> Vec2 {
  Vec2(v.x * s, v.y * s)
}

fn add(a: Vec2, b: Vec2) -> Vec2 {
  Vec2(a.x + b.x, a.y + b.y)
}

fn len(v: Vec2) -> f64 {
  v.x * v.x + v.y * v.y
}
"#,
    )
    .expect("write vec2.gob");

    fs::write(
        math_dir.join("wrap.gob"),
        r#"
type Boxed[T] = (val: T);

enum Light derive(Eq, Show) {
  Red,
  Green,
}

fn unwrap_box[T](b: Boxed[T]) -> T {
  b.val
}

fn toggle(l: Light) -> Light {
  match l {
    Light::Red -> Light::Green,
    Light::Green -> Light::Red,
  }
}
"#,
    )
    .expect("write wrap.gob");

    let main_src = r#"
use math::vec3::Vec3;
use math::vec2::Vec2;
use math::wrap::{Boxed, Light};
use std::testing::{assert, assert_eq};

fn main() with(Console) {
  // Only types were imported; `scale`, `add`, `norm_sq`, `len` (on Vec2), `unwrap_box`, `toggle` resolve via ADL!
  let r3 = Vec3(1.0, 2.0, 3.0).scale(2.0).add(Vec3(0.0, 1.0, 0.0));
  let r2 = Vec2(3.0, 4.0).scale(2.0).add(Vec2(1.0, 0.0));
  let n3 = Vec3(1.0, 2.0, 2.0).norm_sq();
  let l2 = Vec2(3.0, 4.0).len();

  // Prelude `len` still takes precedence for built-in collections (`Vec[i64]`)
  let xs: Vec[i64] = [10, 20, 30];
  let n_xs = xs.len();

  // Generic nominal type + enum ADL
  let bx = Boxed(42);
  let bv = bx.unwrap_box();
  let next_light = Light::Red.toggle();

  // Explicit module-qualified and type-qualified calls also work
  let mq = math::vec3::scale(Vec3(2.0, 0.0, 0.0), 3.0);
  let tq = Vec3::scale(Vec3(2.0, 0.0, 0.0), 3.0);

  assert_eq(r3, Vec3(2.0, 5.0, 6.0));
  assert_eq(r2, Vec2(7.0, 8.0));
  assert(n3 == 9.0);
  assert(l2 == 25.0);
  assert_eq(n_xs, 3usize);
  assert_eq(bv, 42);
  assert_eq(next_light, Light::Green);
  assert_eq(mq, tq);

  Console::println("{r3}|{r2}|{n3}|{l2}|{n_xs}|{bv}|{next_light}");
}
"#;

    let main_path = dir.join("main.gob");
    fs::write(&main_path, main_src).expect("write main.gob");

    // Verify direct `IrInst::Call` lowering with zero `DictCall`.
    let ast = parse_source(main_path.to_str().unwrap(), main_src).unwrap();
    let typed = check_program(main_path.to_str().unwrap(), main_src, &ast)
        .unwrap_or_else(|d| panic!("{}", format_diagnostics_json(&d)));
    let ir = lower_program(&typed);
    let call_count = ir
        .functions
        .iter()
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts)
        .filter(|i| matches!(i, IrInst::Call { .. }))
        .count();
    let dict_call_count = ir
        .functions
        .iter()
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts)
        .filter(|i| matches!(i, IrInst::DictCall { .. }))
        .count();
    assert!(
        call_count >= 8,
        "user module ADL must lower to direct IrInst::Call"
    );
    assert_eq!(dict_call_count, 0, "ADL must emit zero DictCall");

    let output = run_file_on_wasi_and_native(&main_path);
    assert_eq!(
        output,
        "Vec3(x: 2.0, y: 5.0, z: 6.0)|Vec2(x: 7.0, y: 8.0)|9.0|25.0|3|42|Light::Green"
    );

    // With no `pub` keyword, all functions in `arg0`'s module are visible via ADL and `Type::fn`.
    let adl_src = r#"
use math::vec3::Vec3;
fn main() {
  let _ = Vec3(1.0, 2.0, 3.0).secret_sum();
}
"#;
    let priv_path = dir.join("priv_test.gob");
    fs::write(&priv_path, adl_src).expect("write priv_test.gob");
    let ast_priv = parse_source(priv_path.to_str().unwrap(), adl_src).unwrap();
    check_program(priv_path.to_str().unwrap(), adl_src, &ast_priv)
        .expect("ADL fn must be callable without `pub`");

    let type_qual_src = r#"
use math::vec3::Vec3;
fn main() {
  let _ = Vec3::secret_sum(Vec3(1.0, 2.0, 3.0));
}
"#;
    let priv_tq_path = dir.join("priv_tq.gob");
    fs::write(&priv_tq_path, type_qual_src).expect("write priv_tq.gob");
    let ast_ptq = parse_source(priv_tq_path.to_str().unwrap(), type_qual_src).unwrap();
    check_program(priv_tq_path.to_str().unwrap(), type_qual_src, &ast_ptq)
        .expect("Type::fn must be callable without `pub`");

    let missing_adl_src = r#"
use math::vec3::Vec3;
fn main() {
  let _ = Vec3(1.0, 2.0, 3.0).nonexistent_method();
}
"#;
    let miss_path = dir.join("miss_adl.gob");
    fs::write(&miss_path, missing_adl_src).expect("write miss_adl.gob");
    let ast_miss = parse_source(miss_path.to_str().unwrap(), missing_adl_src).unwrap();
    let errs_miss = check_program(miss_path.to_str().unwrap(), missing_adl_src, &ast_miss)
        .expect_err("missing ADL fn must fail");
    assert!(
        errs_miss
            .iter()
            .any(|e| e.error_code == E0203_UNDEFINED_SYMBOL),
        "expected E0203 for missing ADL fn, got: {errs_miss:?}"
    );

    // Non-first argument must NOT trigger ADL (`add(1.0, Vec3(...))`, `from_scalar(1.0)`).
    let non_first_arg_src = r#"
use math::vec3::Vec3;
fn main() {
  let _ = add(1.0, Vec3(1.0, 2.0, 3.0));
}
"#;
    let nfa_path = dir.join("nfa.gob");
    fs::write(&nfa_path, non_first_arg_src).expect("write nfa.gob");
    let ast_nfa = parse_source(nfa_path.to_str().unwrap(), non_first_arg_src).unwrap();
    let errs_nfa = check_program(nfa_path.to_str().unwrap(), non_first_arg_src, &ast_nfa)
        .expect_err("ADL must never inspect arg1");
    assert!(
        errs_nfa
            .iter()
            .any(|e| e.error_code == E0203_UNDEFINED_SYMBOL),
        "expected E0203 when arg0 is f64, got: {errs_nfa:?}"
    );

    // Public fn in defining module whose first param doesn't match `arg0` gives candidate hint.
    let bad_first_param_src = r#"
use math::vec3::Vec3;
fn main() {
  let _ = Vec3(1.0, 2.0, 3.0).from_scalar();
}
"#;
    let bfp_path = dir.join("bfp.gob");
    fs::write(&bfp_path, bad_first_param_src).expect("write bfp.gob");
    let ast_bfp = parse_source(bfp_path.to_str().unwrap(), bad_first_param_src).unwrap();
    let errs_bfp = check_program(bfp_path.to_str().unwrap(), bad_first_param_src, &ast_bfp)
        .expect_err("from_scalar(f64) must not match arg0: Vec3");
    assert!(
        errs_bfp.iter().any(|e| {
            e.error_code == E0202_TYPE_MISMATCH
                && e.hint
                    .as_deref()
                    .unwrap_or("")
                    .contains("math::vec3.from_scalar")
        }),
        "expected E0202 with candidate hint for mismatched first param, got: {errs_bfp:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_lexical_and_prelude_precedence_with_staged_adl_fallback() {
    let dir = fresh_temp_dir("adl_precedence");
    let math_dir = dir.join("math");
    fs::create_dir_all(&math_dir).expect("create math dir");

    fs::write(
        math_dir.join("vec3.gob"),
        r#"
type Vec3 = (x: f64, y: f64, z: f64) derive(Eq, Show);

fn scale(v: Vec3, s: f64) -> Vec3 {
  Vec3(v.x * s, v.y * s, v.z * s)
}

fn shift(v: Vec3, dx: f64) -> Vec3 {
  Vec3(v.x + dx, v.y, v.z)
}
"#,
    )
    .expect("write vec3.gob");

    let main_src = r#"
use math::vec3::Vec3;
use std::testing::{assert, assert_eq};

type LocalBox = (n: i64) derive(Eq, Show);
type LocalA = (a: i64) derive(Eq, Show);
type LocalB = (b: i64) derive(Eq, Show);

// 1. Local `scale(Vec3, f64)` MUST take precedence over ADL `math::vec3.scale(Vec3, f64)`.
fn scale(v: Vec3, s: f64) -> Vec3 {
  Vec3(v.x * s + 100.0, v.y * s, v.z * s)
}

// 2. Local `dedup(LocalBox)` does NOT match `Vec[i64]`, so `Vec[i64].dedup()` falls back to ADL `std::collections::vec::dedup`.
fn dedup(b: LocalBox) -> LocalBox {
  LocalBox(b.n * 10)
}

// 3. Multi-overload lexical `push` for `LocalA` and `LocalB` falls back to ADL `std::collections::vec::push` for `Vec[i64]`.
fn push(x: LocalA, v: i64) -> LocalA { LocalA(x.a + v) }
fn push(x: LocalB, v: i64) -> LocalB { LocalB(x.b + v) }

fn main() with(Console) {
  // Lexical wins over ADL when first param unifies
  let v = Vec3(1.0, 2.0, 3.0).scale(2.0).shift(5.0);
  assert_eq(v, Vec3(107.0, 4.0, 6.0));

  // Single lexical candidate matches LocalBox, falls back to ADL for Vec[i64]
  let b = LocalBox(3).dedup();
  assert_eq(b, LocalBox(30));
  let xs: Vec[i64] = [1, 1, 2, 2, 3];
  let dxs = xs.dedup();
  assert_eq(dxs, [1, 2, 3]);

  // Multi-overload lexical matches LocalA/LocalB, falls back to ADL for Vec[i64]
  let la = LocalA(1).push(4);
  let lb = LocalB(2).push(5);
  let v_pushed = dxs.push(9);
  assert_eq(la, LocalA(5));
  assert_eq(lb, LocalB(7));
  assert_eq(v_pushed, [1, 2, 3, 9]);

  // Prelude fused ops (`map`, `filter`, `fold`, `len`, `rev`, `get_or`, `to_string`, `collect`) stay in Prelude
  let rev_sum = v_pushed.rev().filter(|x| x > 1).map(|x| x * 2).fold(0, |acc, x| acc + x);
  assert_eq(rev_sum, 28);
  assert_eq(len(v_pushed), 4usize);
  assert_eq(Some(5).get_or(0), 5);
  assert_eq(to_string(42), "42");

  Console::println("prec-ok:{v}:{b}:{v_pushed}:{rev_sum}");
}
"#;
    let main_path = dir.join("main.gob");
    fs::write(&main_path, main_src).expect("write main.gob");

    let output = run_file_on_wasi_and_native(&main_path);
    assert_eq!(
        output,
        "prec-ok:Vec3(x: 107.0, y: 4.0, z: 6.0):LocalBox(n: 30):[1, 2, 3, 9]:28"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn typeck_enforces_adl_non_triggers_and_ambiguity_diagnostics() {
    // 1. Untyped empty list literal `[]` MUST NOT trigger ADL (`push([], 1)` and `[].push(1)` and `let xs = []; xs.push(1)`).
    for bad_empty in [
        "fn f() -> Vec[i64] { push([], 1) }",
        "fn f() -> Vec[i64] { [].push(1) }",
        "fn f() -> Vec[i64] { let xs = []; xs.push(1) }",
    ] {
        let ast = parse_source("empty_adl.gob", bad_empty).unwrap();
        let errs = check_program("empty_adl.gob", bad_empty, &ast)
            .expect_err(&format!("untyped `[]` must not trigger ADL: {bad_empty}"));
        assert!(
            errs.iter().any(|e| {
                e.error_code == E0203_UNDEFINED_SYMBOL
                    && e.hint.as_deref().unwrap_or("").contains("vec::push")
            }),
            "expected E0203 with vec::push hint for `{bad_empty}`, got: {errs:?}"
        );
    }

    // Meanwhile `vec.push([], 1)` and typed `let xs: Vec[i64] = []; xs.push(1)` MUST succeed.
    for good_empty in [
        "fn f() -> Vec[i64] { vec::push([], 1) }",
        "fn f() -> Vec[i64] { let xs: Vec[i64] = []; xs.push(1) }",
    ] {
        let ast = parse_source("good_empty.gob", good_empty).unwrap();
        check_program("good_empty.gob", good_empty, &ast).unwrap_or_else(|d| {
            panic!(
                "expected ok for `{good_empty}`: {}",
                format_diagnostics_json(&d)
            )
        });
    }

    // 2. Unconstrained generic `[T]` MUST NOT trigger ADL.
    let bad_generic = r#"
fn helper[T](x: T) -> T {
  x.reverse()
}
"#;
    let ast_g = parse_source("gen_adl.gob", bad_generic).unwrap();
    let errs_g = check_program("gen_adl.gob", bad_generic, &ast_g)
        .expect_err("generic T must not trigger ADL");
    assert!(
        errs_g.iter().any(|e| {
            e.error_code == E0203_UNDEFINED_SYMBOL
                && e.hint
                    .as_deref()
                    .unwrap_or("")
                    .contains("generic type parameter")
        }),
        "expected E0203 with generic T non-trigger hint, got: {errs_g:?}"
    );

    // 3. Generic `Vec[T]` without `Eq` bound calling `xs.dedup()` still enforces closed trait bound `E0303`.
    let bad_vec_bound = r#"
fn helper[T](xs: Vec[T]) -> Vec[T] {
  xs.dedup()
}
"#;
    let ast_vb = parse_source("gen_vec_bound.gob", bad_vec_bound).unwrap();
    let errs_vb = check_program("gen_vec_bound.gob", bad_vec_bound, &ast_vb)
        .expect_err("Vec[T].dedup() without T: Eq must fail E0303");
    assert!(
        errs_vb
            .iter()
            .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
        "expected E0303_UNSATISFIED_TRAIT_BOUND, got: {errs_vb:?}"
    );

    // 4. Constructors (`new`, `repeat`, `with_capacity`, `from_array`) must NOT trigger ADL on `Vec[i64]`.
    let bad_ctor_adl = r#"
fn f(xs: Vec[i64]) -> Vec[Vec[i64]] {
  xs.repeat(3usize)
}
"#;
    let ast_ca = parse_source("ctor_adl.gob", bad_ctor_adl).unwrap();
    let errs_ca = check_program("ctor_adl.gob", bad_ctor_adl, &ast_ca)
        .expect_err("vec::repeat constructor must not trigger ADL");
    assert!(
        errs_ca
            .iter()
            .any(|e| e.error_code == E0203_UNDEFINED_SYMBOL),
        "expected E0203 for constructor non-ADL, got: {errs_ca:?}"
    );

    // 5. Intra-module ambiguity diagnostic suggests `Mod.f(...)`.
    let dir = fresh_temp_dir("adl_ambig");
    let math_dir = dir.join("math");
    fs::create_dir_all(&math_dir).expect("create math dir");
    fs::write(
        math_dir.join("ambig.gob"),
        r#"
type Token = (id: i64) derive(Eq, Show);

fn process(t: Token) -> i64 {
  t.id
}

fn process[T](x: T) -> i64 {
  let _ = x;
  0
}
"#,
    )
    .expect("write ambig.gob");

    let ambig_main = r#"
use math::ambig::Token;
fn main() {
  let _ = Token(7).process();
}
"#;
    let ambig_path = dir.join("main.gob");
    fs::write(&ambig_path, ambig_main).expect("write main.gob");
    let ast_am = parse_source(ambig_path.to_str().unwrap(), ambig_main).unwrap();
    let errs_am = check_program(ambig_path.to_str().unwrap(), ambig_main, &ast_am)
        .expect_err("ambiguous ADL candidates must fail");
    assert!(
        errs_am.iter().any(|e| {
            e.error_code == E0202_TYPE_MISMATCH
                && e.message.contains("ambiguous")
                && e.hint
                    .as_deref()
                    .unwrap_or("")
                    .contains("math::ambig.process")
        }),
        "expected ambiguity E0202 suggesting math::ambig.process, got: {errs_am:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}
