//! Unit and end-to-end tests for imported module-qualified type paths (`mod.Type`).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, format_diagnostics_json, parse_source};
use gobln_syntax::diagnostic::{
    E0203_UNDEFINED_SYMBOL, E0304_ORPHAN_IMPL, E0306_BUILTIN_IMPL_TARGET,
};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_qual_types_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build gob binary");
        assert!(cli_status.success(), "cargo build --bin gob failed");
        manifest_dir.join("target/debug/gob")
    })
}

#[test]
fn e2e_qualified_types_in_all_positions_wasi_and_native() {
    let src = r#"
use std::collections::bitset;
use std::collections::bitset as bs_alias;
use std::collections::priority_queue;
use std::testing::{assert, assert_eq};

type Sieve = (bits: bitset::BitSet);

enum Holder {
  Pos(bitset::BitSet),
  Named(b: bitset::BitSet),
}

fn count_bits(b: bitset::BitSet) -> usize {
  b.count_ones()
}

fn maybe_bits(b: bitset::BitSet) -> Option[bitset::BitSet] {
  if b.count_ones() > 0usize {
    Some(b)
  } else {
    None
  }
}

fn sig_check(_pred: fn(bitset::BitSet) -> bool) -> bool {
  true
}

fn main() with(Io) {
  let b0: bitset::BitSet = bitset::new(16usize).set(3usize).set(9usize);
  let b_alias: bs_alias::BitSet = b0;
  let sieve: Sieve = Sieve(bits: b_alias);
  let h1 = Holder::Pos(sieve.bits);
  let h2 = Holder::Named(b: b_alias);

  let ok_res: Result[bitset::BitSet, Error] = Ok(b_alias);
  let _from_res = match ok_res {
    Ok(b) -> b.count_ones(),
    Err(_) -> 0usize,
  };
  let xs: Vec[bitset::BitSet] = [b_alias];
  assert_eq(xs.len(), 1usize);

  // Local value named `bitset` does not interfere with type-position `bitset::BitSet`.
  let bitset = 42;
  let b_shadow: bitset::BitSet = match maybe_bits(b_alias) {
    Some(inner) -> inner,
    None -> b_alias,
  };
  assert_eq(bitset, 42);
  assert_eq(count_bits(b_shadow), 2usize);

  let pred_ok = xs.any(|x: bitset::BitSet| -> bool { x.get(3usize) });
  assert(pred_ok && sig_check(|x: bitset::BitSet| -> bool { x.get(3usize) }));

  // Prelude module namespaces in type positions
  let _pv: vec::Vec[i64] = vec::new().push(10);
  let _pa: array::Array[i64, 2] = [1, 2];
  let _ps: slice::Slice[i64] = _pv.slice(0usize, 1usize);
  let _st: string::String = "ok";
  let _pq: priority_queue::PriorityQueue[i64] = priority_queue::new[i64]().push(7);

  let c1 = match h1 {
    Holder::Pos(b) -> b.count_ones(),
    Holder::Named(b) -> b.count_ones(),
  };
  let c2 = match h2 {
    Holder::Pos(b) -> b.count_ones(),
    Holder::Named(b) -> b.count_ones(),
  };
  println("qual-types-ok:{c1}:{c2}:{_pq.peek().get_or(0)}");
}
"#;

    let dir = fresh_temp_dir("exec");
    let path = dir.join("main.gob");
    fs::write(&path, src).expect("write main.gob");

    for target in ["wasi", "native"] {
        let out = Command::new(gob_binary())
            .args(["exec", "--target", target])
            .arg(&path)
            .output()
            .expect("run gob");
        assert!(
            out.status.success(),
            "target {target} failed:\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "qual-types-ok:2:2:7\n"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn typeck_diagnostics_for_unimported_missing_and_impl_qualified_types() {
    // 1. Under Option B, `use`-free `std::collections::bitset::BitSet` resolves directly,
    //    while short `bitset::BitSet` and unqualified `BitSet` stay rejected.
    let direct_std = r#"
type Sieve = (bits: std::collections::bitset::BitSet);
fn main() {}
"#;
    let ast = parse_source("direct_std.gob", direct_std).expect("parse ok");
    check_program("direct_std.gob", direct_std, &ast)
        .expect("use-free std::collections::bitset::BitSet must resolve under Option B");

    let short_unimp = r#"
type Sieve = (bits: bitset::BitSet);
fn main() {}
"#;
    let ast_su = parse_source("short_unimp.gob", short_unimp).expect("parse ok");
    let errs = check_program("short_unimp.gob", short_unimp, &ast_su)
        .expect_err("unimported short bitset::BitSet must fail");
    assert!(
        errs.iter().any(|e| {
            e.error_code == E0203_UNDEFINED_SYMBOL
                && !e.message.contains("unknown primitive type")
                && e.hint.as_deref().is_some_and(|h| {
                    h.contains("use bitset;")
                        && h.contains("bitset::BitSet")
                        && h.contains("use bitset::BitSet;")
                })
        }),
        "unexpected diagnostic for unimported qualified type: {}",
        format_diagnostics_json(&errs)
    );

    // 2. Unimported short module `foo.Bar`
    let unimp_short = "fn f(x: foo::Bar) {}\n";
    let ast_s = parse_source("unimp_short.gob", unimp_short).expect("parse ok");
    let errs_s =
        check_program("unimp_short.gob", unimp_short, &ast_s).expect_err("foo.Bar must fail");
    assert!(
        errs_s.iter().any(|e| {
            e.error_code == E0203_UNDEFINED_SYMBOL
                && e.hint
                    .as_deref()
                    .is_some_and(|h| h.contains("use foo;") && h.contains("use foo::Bar;"))
        }),
        "unexpected diagnostic for foo.Bar: {}",
        format_diagnostics_json(&errs_s)
    );

    // 3. Imported module, missing type
    let missing = r#"
use std::collections::bitset;
fn f(x: bitset::NoSuchType) {}
"#;
    let ast_m = parse_source("missing.gob", missing).expect("parse ok");
    let errs_m = check_program("missing.gob", missing, &ast_m).expect_err("missing type must fail");
    assert!(
        errs_m.iter().any(|e| {
            e.error_code == E0203_UNDEFINED_SYMBOL
                && e.message.contains("NoSuchType")
                && e.message.contains("std::collections::bitset")
        }),
        "unexpected diagnostic for bitset::NoSuchType: {}",
        format_diagnostics_json(&errs_m)
    );

    // 4. `impl Trait for mod.Type`: orphan rule for stdlib type and E0306 for built-in type.
    let orphan = r#"
use std::collections::bitset;
impl Eq for bitset::BitSet {
  fn eq(a: bitset::BitSet, b: bitset::BitSet) -> bool { true }
}
"#;
    let ast_o = parse_source("orphan.gob", orphan).expect("parse ok");
    let errs_o = check_program("orphan.gob", orphan, &ast_o).expect_err("orphan impl must fail");
    assert!(
        errs_o.iter().any(|e| e.error_code == E0304_ORPHAN_IMPL),
        "expected E0304_ORPHAN_IMPL, got: {}",
        format_diagnostics_json(&errs_o)
    );

    let builtin_impl = r#"
impl Eq for vec::Vec[i64] {
  fn eq(a: vec::Vec[i64], b: vec::Vec[i64]) -> bool { true }
}
"#;
    let ast_bi = parse_source("builtin_impl.gob", builtin_impl).expect("parse ok");
    let errs_bi = check_program("builtin_impl.gob", builtin_impl, &ast_bi)
        .expect_err("builtin impl must fail");
    assert!(
        errs_bi
            .iter()
            .any(|e| e.error_code == E0306_BUILTIN_IMPL_TARGET),
        "expected E0306_BUILTIN_IMPL_TARGET, got: {}",
        format_diagnostics_json(&errs_bi)
    );
}
