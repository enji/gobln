//! End-to-end and unit tests for build.rs stdlib auto-discovery, lazy loading,
//! cycle detection, `GOB_STDLIB_DIR` overrides, and unified `gob doc` generation.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, format_diagnostics_json, lower_program, parse_source};
use gobln_syntax::diagnostic::{E0203_UNDEFINED_SYMBOL, E0208_INVALID_OPERATION};
use gobln_syntax::stdlib::{GOB_STDLIB_DIR_ENV, STDLIB_MODULES, STDLIB_PRELUDE, load_stdlib_module_source};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn workspace_root() -> PathBuf {
  PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fresh_temp_dir(tag: &str) -> PathBuf {
  let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
  let dir = std::env::temp_dir().join(format!("gobln_stdlib_auto_{tag}_{}_{id}", std::process::id()));
  let _ = fs::remove_dir_all(&dir);
  fs::create_dir_all(&dir).expect("create temp dir");
  dir
}

fn gob_binary() -> &'static PathBuf {
  GOB_BIN.get_or_init(|| {
    let ws = workspace_root();
    let rt_status = Command::new("cargo")
      .args(["build", "--offline", "-p", "gobln-runtime"])
      .current_dir(&ws)
      .status()
      .expect("failed to build gobln-runtime");
    assert!(rt_status.success(), "cargo build -p gobln-runtime failed");

    let cli_status = Command::new("cargo")
      .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
      .current_dir(&ws)
      .status()
      .expect("failed to build gob binary");
    assert!(cli_status.success(), "cargo build --bin gob failed");

    ws.join("target/debug/gob")
  })
}

#[test]
fn embedded_stdlib_registry_is_sorted_and_discovers_cmdopt() {
  assert!(!STDLIB_PRELUDE.is_empty(), "STDLIB_PRELUDE must be embedded");
  assert!(
    STDLIB_MODULES.windows(2).all(|w| w[0].0 < w[1].0),
    "STDLIB_MODULES must be strictly sorted lexicographically"
  );
  assert!(
    STDLIB_MODULES.iter().any(|&(p, _)| p == "std::cmdopt"),
    "stdlib/cmdopt.gob must be auto-discovered as std::cmdopt"
  );
  assert!(
    STDLIB_MODULES.iter().all(|&(p, _)| p != "prelude" && p != "std::prelude"),
    "prelude.gob must be separated into STDLIB_PRELUDE, not STDLIB_MODULES"
  );
  assert!(
    load_stdlib_module_source("std::cmdopt")
      .expect("load std::cmdopt")
      .is_some()
  );
  assert!(
    load_stdlib_module_source("std::nonexistent")
      .expect("load std::nonexistent")
      .is_none()
  );
}

#[test]
fn e2e_pure_gob_stdlib_cmdopt_imports_dce_and_self_test_wasi_and_native() {
  let dir = fresh_temp_dir("cmdopt_use");
  let gob = gob_binary();

  let src = r#"
use std::cmdopt;
use std::cmdopt as cli;
use std::cmdopt::{command, flag, opt, pos, parse_argv, require_opt};
use std::io;
use std::testing::{assert, assert_eq};

fn main() with(Io) {
  let app = command("demo")
    .(cmdopt::version)("1.2.3")
    .(cli::add_flag)(flag("verbose").(cmdopt::short)('v'))
    .(cli::add_opt)(opt("port").(cmdopt::short)('p').(cmdopt::default_val)("8080"))
    .(cli::add_pos)(pos("file").(cmdopt::required)());

  let argv: Vec[String] = ["demo", "-v", "--port=9090", "input.gob"];
  match parse_argv(app, argv) {
    Err(e) -> {
      io::eprintln(cmdopt::format_cli_error(e));
      assert(false);
    },
    Ok(m) -> {
      assert(cmdopt::has_flag(m, "verbose"));
      let port = require_opt[u16](m, "port");
      let file = cli::require_pos[String](m, "file");
      assert_eq(port, Ok(9090u16));
      assert_eq(file, Ok("input.gob"));
      io::println("cmdopt-ok:{port}:{file}");
    },
  }
}
"#;

  let main_path = dir.join("use_cmdopt.gob");
  fs::write(&main_path, src).expect("write use_cmdopt.gob");

  // Verify post-Typed-IR DCE eliminates unused helpers from `std.cmdopt` (e.g. `_test_cli`, `render_help`).
  let ast = parse_source(main_path.to_str().unwrap(), src)
    .unwrap_or_else(|d| panic!("parse failed:\n{}", format_diagnostics_json(&d)));
  let typed = check_program(main_path.to_str().unwrap(), src, &ast)
    .unwrap_or_else(|d| panic!("typeck failed:\n{}", format_diagnostics_json(&d)));
  let ir = lower_program(&typed);
  assert!(
    !ir.functions.iter().any(|f| f.name.contains("_test_cli") || f.name.contains("render_help")),
    "unused functions from std::cmdopt must be eliminated by post-IR DCE"
  );

  for target in ["wasi", "native"] {
    let out = Command::new(gob)
      .args(["run", "--target", target, main_path.to_str().unwrap()])
      .output()
      .unwrap_or_else(|e| panic!("gob run --target {target} failed: {e}"));
    assert!(
      out.status.success(),
      "gob run --target {target} failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&out.stdout),
      String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
      String::from_utf8_lossy(&out.stdout).trim(),
      "cmdopt-ok:Result::Ok(9090):Result::Ok(input.gob)"
    );
  }

  // Verify `gob test stdlib/cmdopt.gob` works cleanly without duplicate symbol errors on WASI & native.
  let cmdopt_path = workspace_root().join("stdlib/cmdopt.gob");
  for target in ["wasi", "native"] {
    let out = Command::new(gob)
      .args(["test", "--target", target, cmdopt_path.to_str().unwrap()])
      .output()
      .unwrap_or_else(|e| panic!("gob test --target {target} stdlib/cmdopt.gob failed: {e}"));
    assert!(
      out.status.success(),
      "gob test --target {target} stdlib/cmdopt.gob failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&out.stdout),
      String::from_utf8_lossy(&out.stderr)
    );
  }

  let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_unknown_std_module_with_e0203() {
  for src in [
    "use std::nonexistent;\nfn main() {}\n",
    "use std::nonexistent::{foo};\nfn main() {}\n",
    "use std::nonexistent::Foo;\nfn main() {}\n",
  ] {
    let ast = parse_source("unknown_std.gob", src).expect("parse");
    let errs = check_program("unknown_std.gob", src, &ast).expect_err("unknown std module must fail");
    assert!(
      errs
        .iter()
        .any(|d| d.error_code == E0203_UNDEFINED_SYMBOL && d.message.contains("std::nonexistent")),
      "expected E0203 for unknown std module `{src}`, got: {errs:?}"
    );
  }
}

#[test]
fn e2e_gob_stdlib_dir_override_nested_module_cycle_and_doc() {
  let dir = fresh_temp_dir("override");
  let stdlib_override = dir.join("custom_stdlib");
  let nested_dir = stdlib_override.join("extra");
  let coll_dir = stdlib_override.join("collections");
  fs::create_dir_all(&nested_dir).expect("create custom_stdlib/extra");
  fs::create_dir_all(&coll_dir).expect("create custom_stdlib/collections");

  // 1. Override an existing embedded stdlib module (`std.collections.array`), keeping its builtin stubs.
  let base_array =
    fs::read_to_string(workspace_root().join("stdlib/collections/array.gob")).expect("read stdlib/collections/array.gob");
  fs::write(
    coll_dir.join("array.gob"),
    format!(
      "{base_array}\n/// Overridden helper returning `x + 700` to verify `GOB_STDLIB_DIR`.\nfn array_override_magic(x: i64) -> i64 {{\n  x + 700\n}}\n"
    ),
  )
  .expect("write overridden collections/array.gob");

  // 2. Add a brand-new nested stdlib module (`stdlib/extra/helper.gob` -> `std.extra.helper`).
  fs::write(
    nested_dir.join("helper.gob"),
    r#"//! Extra nested stdlib helper module.

use std::collections::array::array_override_magic;

/// Applies the overridden `std::collections::array` helper and adds `offset`.
fn compute(x: i64, offset: i64) -> i64 {
  array_override_magic(x) + offset
}
"#,
  )
  .expect("write extra/helper.gob");

  let app_path = dir.join("app.gob");
  fs::write(
    &app_path,
    r#"
use std::extra::helper;
use std::extra::helper as eh;
use std::io;

fn main() with(Io) {
  let a = std::extra::helper::compute(20, 3);
  let b = eh::compute(10, 5);
  io::println("override={a}:{b}");
}
"#,
  )
  .expect("write app.gob");

  let gob = gob_binary();
  for target in ["wasi", "native"] {
    let out = Command::new(gob)
      .env(GOB_STDLIB_DIR_ENV, &stdlib_override)
      .args(["run", "--target", target, app_path.to_str().unwrap()])
      .output()
      .unwrap_or_else(|e| panic!("gob run --target {target} with GOB_STDLIB_DIR failed: {e}"));
    assert!(
      out.status.success(),
      "gob run --target {target} with GOB_STDLIB_DIR failed:\nstdout={}\nstderr={}",
      String::from_utf8_lossy(&out.stdout),
      String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "override=723:715");
  }

  // 3. Verify `gob doc` honors `GOB_STDLIB_DIR` and orders modules deterministically.
  let doc_out = dir.join("generated_stdlib.md");
  let doc_res = Command::new(gob)
    .env(GOB_STDLIB_DIR_ENV, &stdlib_override)
    .args(["doc", "--format", "ai-md", "--output", doc_out.to_str().unwrap()])
    .output()
    .expect("run gob doc with GOB_STDLIB_DIR");
  assert!(
    doc_res.status.success(),
    "gob doc with GOB_STDLIB_DIR failed:\nstdout={}\nstderr={}",
    String::from_utf8_lossy(&doc_res.stdout),
    String::from_utf8_lossy(&doc_res.stderr)
  );
  let generated_md = fs::read_to_string(&doc_out).expect("read generated_stdlib.md");
  let pos_cmdopt = generated_md.find("## `std::cmdopt`").expect("must contain std::cmdopt");
  let pos_array = generated_md
    .find("## `std::collections::array`")
    .expect("must contain std::collections::array");
  let pos_error = generated_md.find("## `std::error`").expect("must contain std::error");
  let pos_extra = generated_md
    .find("## `std::extra::helper`")
    .expect("must contain std::extra::helper");
  let pos_ffi = generated_md.find("## `std::ffi`").expect("must contain std::ffi");
  assert!(
    pos_cmdopt < pos_array && pos_array < pos_error && pos_error < pos_extra && pos_extra < pos_ffi,
    "gob doc sections must follow deterministic sorted order of STDLIB_MODULES"
  );
  assert!(
    generated_md.contains("array_override_magic"),
    "gob doc with GOB_STDLIB_DIR must reflect overridden stdlib/collections/array.gob"
  );

  // 4. Verify cyclic `std.*` import detection.
  let cyc_dir = dir.join("cycle_stdlib");
  fs::create_dir_all(&cyc_dir).expect("create cycle_stdlib");
  fs::write(cyc_dir.join("cycle_a.gob"), "use std::cycle_b;\nfn a() -> i64 { 1 }\n").expect("write cycle_a");
  fs::write(cyc_dir.join("cycle_b.gob"), "use std::cycle_a;\nfn b() -> i64 { 2 }\n").expect("write cycle_b");
  let cyc_app = dir.join("cyc_app.gob");
  fs::write(&cyc_app, "use std::cycle_a;\nfn main() {}\n").expect("write cyc_app");

  let cyc_res = Command::new(gob)
    .env(GOB_STDLIB_DIR_ENV, &cyc_dir)
    .args(["check", "--error-format=json", cyc_app.to_str().unwrap()])
    .output()
    .expect("run gob check on cyclic stdlib");
  assert!(!cyc_res.status.success(), "cyclic stdlib import must fail");
  let cyc_stderr = String::from_utf8_lossy(&cyc_res.stderr);
  assert!(
    cyc_stderr.contains(E0208_INVALID_OPERATION) && cyc_stderr.contains("std::cycle_a -> std::cycle_b -> std::cycle_a"),
    "expected cyclic import diagnostic ({E0208_INVALID_OPERATION}), got:\n{cyc_stderr}"
  );

  let _ = fs::remove_dir_all(&dir);
}
