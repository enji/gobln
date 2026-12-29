//! End-to-end and unit tests for build.rs stdlib auto-discovery, lazy loading,
//! cycle detection, `GOB_STDLIB_DIR` overrides, and unified `gob doc` generation.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, format_diagnostics_json, lower_program, parse_source};
use gobln_syntax::diagnostic::{E0203_UNDEFINED_SYMBOL, E0208_INVALID_OPERATION};
use gobln_syntax::stdlib::{
    BUNDLED_LIBS, GOB_LIBRARY_DIR_ENV, GOB_STDLIB_DIR_ENV, STDLIB_MODULES, STDLIB_PRELUDE,
    bundled_packages, is_bundled_root, load_stdlib_module_source,
};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_stdlib_auto_{tag}_{}_{id}",
        std::process::id()
    ));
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
    assert!(
        !STDLIB_PRELUDE.is_empty(),
        "STDLIB_PRELUDE must be embedded"
    );
    assert!(
        STDLIB_MODULES.windows(2).all(|w| w[0].0 < w[1].0),
        "STDLIB_MODULES must be strictly sorted lexicographically"
    );
    assert!(
        STDLIB_MODULES.iter().any(|&(p, _)| p == "std::cmdopt"),
        "library/std/cmdopt.gob must be auto-discovered as std::cmdopt"
    );
    assert!(
        STDLIB_MODULES
            .iter()
            .all(|&(p, _)| p != "prelude" && p != "std::prelude"),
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
    assert!(bundled_packages().contains(&"std"));
    assert!(is_bundled_root("std"));
    assert!(!is_bundled_root("nonexistent"));
    assert!(BUNDLED_LIBS.windows(2).all(|w| w[0].0 < w[1].0));
    assert!(BUNDLED_LIBS.len() >= STDLIB_MODULES.len());
    assert!(bundled_packages().contains(&"web"));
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
        !ir.functions
            .iter()
            .any(|f| f.name.contains("_test_cli") || f.name.contains("render_help")),
        "unused functions from std::cmdopt must be eliminated by post-IR DCE"
    );

    for target in ["wasi", "native"] {
        let out = Command::new(gob)
            .args(["exec", "--target", target, main_path.to_str().unwrap()])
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

    // Verify `gob test library/std/cmdopt.gob` works cleanly without duplicate symbol errors on WASI & native.
    let cmdopt_path = workspace_root().join("library/std/cmdopt.gob");
    for target in ["wasi", "native"] {
        let out = Command::new(gob)
            .args(["test", "--target", target, cmdopt_path.to_str().unwrap()])
            .output()
            .unwrap_or_else(|e| panic!("gob test --target {target} library/std/cmdopt.gob failed: {e}"));
        assert!(
            out.status.success(),
            "gob test --target {target} library/std/cmdopt.gob failed:\nstdout={}\nstderr={}",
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
        let errs =
            check_program("unknown_std.gob", src, &ast).expect_err("unknown std module must fail");
        assert!(
            errs.iter().any(|d| d.error_code == E0203_UNDEFINED_SYMBOL
                && d.message.contains("std::nonexistent")),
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
    let base_array = fs::read_to_string(workspace_root().join("library/std/collections/array.gob"))
        .expect("read library/std/collections/array.gob");
    fs::write(
    coll_dir.join("array.gob"),
    format!(
      "{base_array}\n/// Overridden helper returning `x + 700` to verify `GOB_STDLIB_DIR`.\nfn array_override_magic(x: i64) -> i64 {{\n  x + 700\n}}\n"
    ),
  )
  .expect("write overridden collections/array.gob");

    // 2. Add a brand-new nested stdlib module (`library/std/extra/helper.gob` -> `std.extra.helper`).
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
            .args(["exec", "--target", target, app_path.to_str().unwrap()])
            .output()
            .unwrap_or_else(|e| {
                panic!("gob run --target {target} with GOB_STDLIB_DIR failed: {e}")
            });
        assert!(
            out.status.success(),
            "gob run --target {target} with GOB_STDLIB_DIR failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "override=723:715"
        );
    }

    // 3. Verify `gob doc` honors `GOB_STDLIB_DIR` and orders modules deterministically.
    let doc_out = dir.join("generated_stdlib.md");
    let doc_res = Command::new(gob)
        .env(GOB_STDLIB_DIR_ENV, &stdlib_override)
        .args([
            "doc",
            "--format",
            "ai-md",
            "--output",
            doc_out.to_str().unwrap(),
        ])
        .output()
        .expect("run gob doc with GOB_STDLIB_DIR");
    assert!(
        doc_res.status.success(),
        "gob doc with GOB_STDLIB_DIR failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&doc_res.stdout),
        String::from_utf8_lossy(&doc_res.stderr)
    );
    let generated_md = fs::read_to_string(&doc_out).expect("read generated_stdlib.md");
    let pos_cmdopt = generated_md
        .find("## `std::cmdopt`")
        .expect("must contain std::cmdopt");
    let pos_array = generated_md
        .find("## `std::collections::array`")
        .expect("must contain std::collections::array");
    let pos_error = generated_md
        .find("## `std::error`")
        .expect("must contain std::error");
    let pos_extra = generated_md
        .find("## `std::extra::helper`")
        .expect("must contain std::extra::helper");
    let pos_ffi = generated_md
        .find("## `std::ffi`")
        .expect("must contain std::ffi");
    assert!(
        pos_cmdopt < pos_array
            && pos_array < pos_error
            && pos_error < pos_extra
            && pos_extra < pos_ffi,
        "gob doc sections must follow deterministic sorted order of STDLIB_MODULES"
    );
    assert!(
        generated_md.contains("array_override_magic"),
        "gob doc with GOB_STDLIB_DIR must reflect overridden library/std/collections/array.gob"
    );

    // 4. Verify cyclic `std.*` import detection.
    let cyc_dir = dir.join("cycle_stdlib");
    fs::create_dir_all(&cyc_dir).expect("create cycle_stdlib");
    fs::write(
        cyc_dir.join("cycle_a.gob"),
        "use std::cycle_b;\nfn a() -> i64 { 1 }\n",
    )
    .expect("write cycle_a");
    fs::write(
        cyc_dir.join("cycle_b.gob"),
        "use std::cycle_a;\nfn b() -> i64 { 2 }\n",
    )
    .expect("write cycle_b");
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
        cyc_stderr.contains(E0208_INVALID_OPERATION)
            && cyc_stderr.contains("std::cycle_a -> std::cycle_b -> std::cycle_a"),
        "expected cyclic import diagnostic ({E0208_INVALID_OPERATION}), got:\n{cyc_stderr}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_option_b_use_free_std_direct_calls_and_adl_wasi_and_native() {
    let dir = fresh_temp_dir("optb_direct");
    let gob = gob_binary();
    let src = r#"
type Node = (val: i64);

fn check_ord(o: std::iter::Ordering) -> i64 {
  match o {
    std::iter::Ordering::Less -> 10,
    std::iter::Ordering::Equal -> 20,
    std::iter::Ordering::Greater -> 30,
  }
}

fn check_opt(o: Option[i64]) -> i64 {
  match o {
    Some(v) -> v,
    None -> 0,
  }
}

fn main() with(Console) {
  let sq = std::math::sqrt(9.0);
  let pi_ok = std::math::PI > 3.14;
  let pipe_sq = 16.0.(std::math::sqrt)();
  let nan_chk = std::float::is_nan(sq);
  let slen = std::string::len("hi");
  let dq = std::collections::deque::new[i64]();
  let dlen = std::collections::deque::len(dq);
  let pq = std::collections::priority_queue::new[i64]();
  let pq2 = pq.push(7);
  let pqlen = pq2.len();

  // Nested submodule + type annotation + constructor + ADL dot-call without `use`
  let a0: std::collections::arena::Arena[Node] = std::collections::arena::new[Node]();
  let (a1, id1) = a0.alloc(Node(val: 42));
  let node_val = a1.get(id1).val;

  // Higher-order callbacks: intrinsic (`std::math::sqrt`) and pure-Gobln (`std::math::lerp`)
  let roots = [4.0, 25.0].map(std::math::sqrt);
  let r0 = roots[0];
  let r1 = roots[1];
  let gcd_val = std::math::gcd(12u64, 18u64);

  // Qualified enum variant in expression & match pattern without `use`
  let ord_score = check_ord(std::iter::Ordering::Greater);
  let opt_score = check_opt(Some(5));

  Console::println("{sq},{pi_ok},{pipe_sq},{nan_chk},{slen},{dlen},{pqlen},{node_val},{r0},{r1},{gcd_val},{ord_score},{opt_score}");
}
"#;
    let path = dir.join("optb_main.gob");
    fs::write(&path, src).expect("write optb_main.gob");

    for target in ["wasi", "native"] {
        let out = Command::new(gob)
            .args(["exec", "--target", target, path.to_str().unwrap()])
            .output()
            .unwrap_or_else(|e| panic!("gob run --target {target} failed: {e}"));
        assert!(
            out.status.success(),
            "Option B run failed on {target}:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "3.0,true,4.0,false,2,0,1,42,2.0,5.0,6,30,5"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn option_b_no_injection_shadowing_local_boundary_and_effects() {
    // 1. Non-injection: calling `std::math::sqrt` must NOT expose `sqrt`, `math::sqrt`, `PI`, or `sin`.
    for (label, src) in [
        (
            "unqualified sqrt",
            "fn main() { let _ = std::math::sqrt(9.0); let _ = sqrt(4.0); }",
        ),
        (
            "short math::sqrt",
            "fn main() { let _ = std::math::sqrt(9.0); let _ = math::sqrt(4.0); }",
        ),
        (
            "unqualified sibling sin",
            "fn main() { let _ = std::math::sqrt(9.0); let _ = sin(0.0); }",
        ),
        (
            "unqualified PriorityQueue type",
            "fn main() { let _ = std::collections::priority_queue::new[i64](); let _: PriorityQueue[i64] = std::collections::priority_queue::new[i64](); }",
        ),
        (
            "short priority_queue::PriorityQueue type",
            "fn main() { let _ = std::collections::priority_queue::new[i64](); let _: priority_queue::PriorityQueue[i64] = std::collections::priority_queue::new[i64](); }",
        ),
        (
            "short arena::Arena type",
            "fn main() { let _: std::collections::arena::Arena[i64] = std::collections::arena::new[i64](); let _: arena::Arena[i64] = std::collections::arena::new[i64](); }",
        ),
        (
            "short float::is_nan",
            "fn main() { let _ = std::float::is_nan(1.0); let _ = float::is_nan(1.0); }",
        ),
        (
            "unqualified PI",
            "fn main() { let _ = std::math::PI; let _ = PI; }",
        ),
        (
            "short math::PI",
            "fn main() { let _ = std::math::PI; let _ = math::PI; }",
        ),
        ("bare std::math value", "fn main() { let _ = std::math; }"),
        (
            "unknown std module",
            "fn main() { let _ = std::mth::sqrt(9.0); }",
        ),
        (
            "unknown std item",
            "fn main() { let _ = std::math::sqtr(9.0); }",
        ),
    ] {
        let ast = parse_source("neg.gob", src).expect(label);
        let errs = check_program("neg.gob", src, &ast).expect_err(&format!("{label} must fail"));
        assert!(
            errs.iter().any(|d| d.error_code == E0203_UNDEFINED_SYMBOL),
            "{label}: expected E0203, got {errs:?}"
        );
    }

    // 1b. Bare `std::math` in type position is rejected cleanly at parse time (`E0101`).
    let bare_ty_errs = parse_source("bare_ty.gob", "fn f(x: std::math) {} fn main() {}")
        .expect_err("bare std::math type must fail");
    assert!(
        bare_ty_errs
            .iter()
            .any(|d| d.message.contains("PascalCase")),
        "expected PascalCase type path error for bare std::math, got {bare_ty_errs:?}"
    );

    // 2. Leading `_` is a naming convention only (no `pub` visibility keyword), so qualified
    //    `std::math::_add_mod_u64` resolves while unqualified `_add_mod_u64` still fails with E0203.
    let priv_src = "fn main() { let _ = std::math::_add_mod_u64(1u64, 2u64, 5u64); }";
    let priv_ast = parse_source("priv.gob", priv_src).expect("parse priv");
    check_program("priv.gob", priv_src, &priv_ast)
        .expect("qualified `_`-prefixed std item must be accessible under convention-only visibility");

    let unqual_src = "fn main() { let _ = _add_mod_u64(1u64, 2u64, 5u64); }";
    let unqual_ast = parse_source("unqual.gob", unqual_src).expect("parse unqual");
    let unqual_errs =
        check_program("unqual.gob", unqual_src, &unqual_ast).expect_err("unqualified item must fail");
    assert!(
        unqual_errs
            .iter()
            .any(|d| d.error_code == E0203_UNDEFINED_SYMBOL),
        "expected E0203 for unqualified item, got {unqual_errs:?}"
    );

    // 3. `std` shadowing rejected across bindings, params, fns, mods, and aliases.
    for (label, src) in [
        ("let std", "fn main() { let std = 1; let _ = std; }"),
        (
            "fn std",
            "fn std() -> i64 { 1 } fn main() { let _ = std(); }",
        ),
        (
            "param std",
            "fn f(std: i64) -> i64 { std } fn main() { let _ = f(1); }",
        ),
        ("mod std", "mod std { fn x() -> i64 { 1 } } fn main() {}"),
        ("use as std", "use std::math as std; fn main() {}"),
        (
            "pattern std",
            "fn main() { let _ = match 1 { std -> std }; }",
        ),
    ] {
        let ast = parse_source("shadow.gob", src).expect(label);
        let errs = check_program("shadow.gob", src, &ast).expect_err(&format!("{label} must fail"));
        assert!(
            errs.iter()
                .any(|d| d.message.contains("reserved root namespace `std`")),
            "{label}: expected reserved root namespace `std` error, got {errs:?}"
        );
    }

    // 4. Local module without `use` stays rejected with a `use` hint (even when file exists on disk).
    let dir = fresh_temp_dir("optb_local");
    fs::create_dir_all(dir.join("foo")).expect("create foo");
    fs::write(dir.join("foo/bar.gob"), "fn baz() -> i64 { 123 }\n").expect("write foo/bar.gob");
    let local_path = dir.join("main.gob");
    let local_src = "fn main() { let _ = foo::bar::baz(); }\n";
    fs::write(&local_path, local_src).expect("write main.gob");
    let local_ast = parse_source(local_path.to_str().unwrap(), local_src).expect("parse local");
    let local_errs = check_program(local_path.to_str().unwrap(), local_src, &local_ast)
        .expect_err("un-used local path must stay rejected");
    assert!(
        local_errs
            .iter()
            .any(|d| d.error_code == E0203_UNDEFINED_SYMBOL
                && d.hint
                    .as_deref()
                    .is_some_and(|h| h.contains("use foo::bar;"))),
        "expected E0203 with `use foo::bar;` hint, got {local_errs:?}"
    );

    // 5. Effect preservation: calling effectful `std::sys::args()` without `with(Sys)` fails; with `with(Sys)` passes.
    let no_eff = "fn main() { let _ = std::sys::args(); }";
    let no_eff_ast = parse_source("eff.gob", no_eff).expect("parse no_eff");
    assert!(
        check_program("eff.gob", no_eff, &no_eff_ast).is_err(),
        "std::sys::args() without with(Sys) must fail"
    );
    let with_eff = "fn main() with(Sys) { let _ = std::sys::args(); }";
    let with_eff_ast = parse_source("eff.gob", with_eff).expect("parse with_eff");
    check_program("eff.gob", with_eff, &with_eff_ast)
        .expect("std::sys::args() with with(Sys) must pass");

    // 6. Coexistence with explicit `use std::math;`.
    let both = "use std::math;\nfn main() with(Console) { let a = std::math::sqrt(9.0); let b = math::sqrt(16.0); Console::println(\"{a},{b}\"); }";
    let both_ast = parse_source("both.gob", both).expect("parse both");
    check_program("both.gob", both, &both_ast)
        .expect("coexistence of use and std:: direct call must pass");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_option_b_override_dce_parity_and_test_isolation() {
    let dir = fresh_temp_dir("optb_override_dce");
    let gob = gob_binary();

    // 1. GOB_STDLIB_DIR override works without `use`.
    let custom = dir.join("stdlib_ovr");
    fs::create_dir_all(custom.join("extra")).expect("mkdir extra");
    fs::write(
        custom.join("extra/calc.gob"),
        "/// Adds two integers.\nfn add(a: i64, b: i64) -> i64 { a + b }\n",
    )
    .expect("write calc.gob");
    let ovr_app = dir.join("ovr_app.gob");
    fs::write(
        &ovr_app,
        "fn main() with(Console) { Console::println(\"{std::extra::calc::add(20, 22)}\"); }\n",
    )
    .expect("write ovr_app.gob");
    let ovr_out = Command::new(gob)
        .env(GOB_STDLIB_DIR_ENV, &custom)
        .args(["exec", "--target", "wasi", ovr_app.to_str().unwrap()])
        .output()
        .expect("run override without use");
    assert!(
        ovr_out.status.success(),
        "override without use failed:\nstderr={}",
        String::from_utf8_lossy(&ovr_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&ovr_out.stdout).trim(), "42");

    // 1b. GOB_LIBRARY_DIR takes precedence over GOB_STDLIB_DIR and supports arbitrary `<pkg>` dirs.
    let lib_ovr = dir.join("lib_ovr");
    fs::create_dir_all(lib_ovr.join("std/extra")).expect("mkdir lib_ovr/std/extra");
    fs::write(
        lib_ovr.join("std/extra/calc.gob"),
        "/// Library override adds 100.\nfn add(a: i64, b: i64) -> i64 { a + b + 100 }\n",
    )
    .expect("write lib_ovr std/extra/calc.gob");
    fs::create_dir_all(lib_ovr.join("demo")).expect("mkdir lib_ovr/demo");
    fs::write(
        lib_ovr.join("demo/greet.gob"),
        "/// Returns a greeting from a non-std package.\nfn hello() -> String { \"hi-lib\" }\n",
    )
    .expect("write lib_ovr demo/greet.gob");
    let lib_app = dir.join("lib_app.gob");
    fs::write(
        &lib_app,
        "use demo::greet;\nfn main() with(Console) { Console::println(\"{std::extra::calc::add(20, 22)}:{greet::hello()}\"); }\n",
    )
    .expect("write lib_app.gob");
    let lib_out = Command::new(gob)
        .env(GOB_LIBRARY_DIR_ENV, &lib_ovr)
        .env(GOB_STDLIB_DIR_ENV, &custom)
        .args(["exec", "--target", "wasi", lib_app.to_str().unwrap()])
        .output()
        .expect("run GOB_LIBRARY_DIR precedence test");
    assert!(
        lib_out.status.success(),
        "GOB_LIBRARY_DIR precedence failed:\nstderr={}",
        String::from_utf8_lossy(&lib_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&lib_out.stdout).trim(), "142:hi-lib");

    // 2. DCE parity: `.wasm` size with `use std::math;` vs `use`-free `std::math::sqrt(9.0)` is identical.
    let dir_a = dir.join("a");
    let dir_b = dir.join("b");
    fs::create_dir_all(&dir_a).expect("mkdir a");
    fs::create_dir_all(&dir_b).expect("mkdir b");
    let with_use = dir_a.join("main.gob");
    let no_use = dir_b.join("main.gob");
    fs::write(
        &with_use,
        "use std::math;\nfn main() with(Console) { Console::println(\"{math::sqrt(9.0)}\"); }\n",
    )
    .expect("write with_use");
    fs::write(
        &no_use,
        "fn main() with(Console) { Console::println(\"{std::math::sqrt(9.0)}\"); }\n",
    )
    .expect("write no_use");
    let w1 = dir.join("with_use.wasm");
    let w2 = dir.join("no_use.wasm");
    for (src_p, out_p) in [(&with_use, &w1), (&no_use, &w2)] {
        let st = Command::new(gob)
            .args([
                "build",
                "--target",
                "wasi",
                "-o",
                out_p.to_str().unwrap(),
                src_p.to_str().unwrap(),
            ])
            .status()
            .expect("build wasm");
        assert!(st.success());
    }
    assert_eq!(
        fs::metadata(&w1).unwrap().len(),
        fs::metadata(&w2).unwrap().len(),
        "use-free std::math::sqrt must produce identical .wasm size to `use std::math;`"
    );

    // 3. `gob test` isolation: referencing `std::cmdopt` directly runs ONLY user test (0 stdlib tests).
    let test_file = dir.join("user_test.gob");
    fs::write(
        &test_file,
        r#"
use std::testing::assert_eq;

test "user_only" {
  assert_eq(std::math::gcd(12u64, 18u64), 6u64);
  let app = std::cmdopt::command("x");
  let _ = app;
}
"#,
    )
    .expect("write user_test.gob");
    let test_out = Command::new(gob)
        .args(["test", "--target", "wasi", test_file.to_str().unwrap()])
        .output()
        .expect("run gob test");
    assert!(
        test_out.status.success(),
        "gob test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&test_out.stdout),
        String::from_utf8_lossy(&test_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&test_out.stdout);
    assert!(
        stdout.contains("1 passed")
            || stdout.contains("passed: 1")
            || stdout
                .lines()
                .filter(|l| l.contains("PASS") || l.contains("ok"))
                .count()
                == 1,
        "expected strictly 1 user test to run (no stdlib tests), got:\n{stdout}"
    );

    let _ = fs::remove_dir_all(&dir);
}
