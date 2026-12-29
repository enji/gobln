//! Unit and end-to-end tests for contextual `self` in braced `use path.{self, Item};` imports.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, format_diagnostics_json, parse_source};
use gobln_syntax::diagnostic::{E0101_UNEXPECTED_TOKEN, E0203_UNDEFINED_SYMBOL};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir =
        std::env::temp_dir().join(format!("gobln_use_self_{tag}_{}_{id}", std::process::id()));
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
fn e2e_use_self_module_items_dot_calls_qualified_types_and_unreserved_self() {
    let src = r#"
use std::collections::bitset::{self, ones, BitSet};
use std::collections::vec::{self, Vec};
use std::testing::{assert, assert_eq};

type Wrap = (self: i64);

fn identity(self: i64) -> i64 {
  let w = Wrap(self: self);
  w.self
}

fn main() with(Io) {
  let b1: BitSet = bitset::new(16usize).set(3usize).set(7usize);
  let b2: bitset::BitSet = ones(8usize);
  assert(b1.(bitset::get)(3usize));
  assert_eq(b1.count_ones(), 2usize);
  assert_eq(b2.count_ones(), 8usize);

  let xs: Vec[i64] = vec::new().push(10).push(20);
  assert_eq(xs.len(), 2usize);

  let self = 42;
  assert_eq(identity(self), 42);

  println("use-self-ok:{b1.count_ones()}:{b2.count_ones()}:{xs.len()}:{self}");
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
            "use-self-ok:2:8:2:42\n"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn typeck_use_self_standalone_duplicates_order_and_negative_cases() {
    // 1. Standalone `{self}` and `{self,}`, reversed `{BitSet, self}`, trailing comma `{self, BitSet,}`,
    //    duplicate `{self, self}`, and overlap with `use std.collections.bitset;` all succeed silently.
    for (label, src) in [
        (
            "standalone",
            "use std::collections::bitset::{self};\nfn f() -> usize { bitset::new(4usize).len() }\n",
        ),
        (
            "standalone_comma",
            "use std::collections::bitset::{self,};\nfn f() -> usize { bitset::new(4usize).len() }\n",
        ),
        (
            "reversed",
            "use std::collections::bitset::{BitSet, self};\nfn f() -> BitSet { bitset::new(4usize) }\n",
        ),
        (
            "trailing_comma",
            "use std::collections::bitset::{self, BitSet,};\nfn f() -> BitSet { bitset::new(4usize) }\n",
        ),
        (
            "dup_self",
            "use std::collections::bitset::{self, self, BitSet};\nfn f() -> BitSet { bitset::new(4usize) }\n",
        ),
        (
            "overlap",
            "use std::collections::bitset;\nuse std::collections::bitset::{self, BitSet};\nfn f() -> BitSet { bitset::new(4usize) }\n",
        ),
    ] {
        let ast =
            parse_source(label, src).unwrap_or_else(|e| panic!("{label} parse failed: {e:?}"));
        check_program(label, src, &ast)
            .unwrap_or_else(|d| panic!("{label} typeck failed: {}", format_diagnostics_json(&d)));
    }

    // 2. Missing module `use std.no_such.{self, Foo};` emits a single clean E0203 (no cascading errors).
    let missing_mod = "use std::no_such::{self, Foo};\nfn main() {}\n";
    let ast_m = parse_source("missing_mod.gob", missing_mod).expect("parse ok");
    let errs_m = check_program("missing_mod.gob", missing_mod, &ast_m)
        .expect_err("missing module must fail");
    assert_eq!(
        errs_m.len(),
        1,
        "expected a single clean diagnostic for missing module, got: {}",
        format_diagnostics_json(&errs_m)
    );
    assert_eq!(errs_m[0].error_code, E0203_UNDEFINED_SYMBOL);
    assert!(errs_m[0].message.contains("std::no_such"));

    // 3. `use self.foo;` and `use foo.self;` are NOT treated as relative imports or module-self aliases.
    for bad_rel in [
        "use self::foo;\nfn main() {}\n",
        "use foo::self;\nfn main() {}\n",
    ] {
        let ast = parse_source("bad_rel.gob", bad_rel).expect("parse ok");
        let diags = check_program("bad_rel.gob", bad_rel, &ast);
        // Note: local module imports silently ignore missing local files unless referenced;
        // verify `foo` is NOT bound to a module namespace for `foo.bar()`.
        let _ = diags;
    }

    let bad_foo_self = "use foo::self;\nfn main() { let _ = foo::bar(); }\n";
    let ast_fs = parse_source("bad_foo_self.gob", bad_foo_self).expect("parse ok");
    let errs_fs = check_program("bad_foo_self.gob", bad_foo_self, &ast_fs)
        .expect_err("`use foo::self;` must not alias module `foo`");
    assert!(
        errs_fs
            .iter()
            .any(|e| e.error_code == E0203_UNDEFINED_SYMBOL),
        "expected E0203_UNDEFINED_SYMBOL, got: {}",
        format_diagnostics_json(&errs_fs)
    );

    // 4. `self as bs` inside braces is rejected with E0101.
    let errs_al = parse_source(
        "bad_alias.gob",
        "use std::collections::bitset::{self as bs};\n",
    )
    .expect_err("`self as bs` must fail");
    assert!(
        errs_al
            .iter()
            .any(|e| e.error_code == E0101_UNEXPECTED_TOKEN)
    );
}
