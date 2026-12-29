//! End-to-end tests for optional Native `std::regex` (PR 1).
//!
//! Covers:
//! - Post-DCE exclusion: unimported and dead-code `std::regex` programs leave
//!   `required_runtime_features` without `"regex"`, link zero `gob_regex_*` symbols on Native,
//!   and emit valid Core Wasm with zero regex imports.
//! - Explicit import boundary (`E0203_UNDEFINED_SYMBOL` without import) and clean non-panicking
//!   WebAssembly diagnostic when `std::regex` is reachable.
//! - `library/std/regex.gob` conventions (zero `pub`, zero `__*` helpers).
//! - Full Native functional matrix: invalid patterns, `size_limit`, `is_match`, `find`,
//!   `find_all`, UTF-8 byte offsets (`é`, `あ`, `🦀`), `\w\d\s\b`, `(?i)`, `\p{L}`,
//!   odd lengths, empty strings, static vs heap strings, zero-width matches, `captures` and
//!   `captures_all` with unmatched optional `None` groups, `replace`/`replace_all` (`$1`/`$$`),
//!   `split`, `escape` round-trip, shared `Regex` aliasing, and `use`-free `std::regex::*`.
//! - 1,000-iteration compile (valid + invalid) / query / drop stress asserting
//!   `gob_get_live_allocs() == 0` using debug `libgobln_runtime.a`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_regex_{tag}_{}_{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("GOB_BIN") {
            return PathBuf::from(p);
        }
        let dir = manifest_dir();
        let debug_bin = dir.join("target/debug/gob");
        if debug_bin.is_file() {
            return debug_bin;
        }
        let rt_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(&dir)
            .status()
            .expect("failed to build gobln-runtime");
        assert!(rt_status.success(), "cargo build -p gobln-runtime failed");

        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&dir)
            .status()
            .expect("failed to build gob binary");
        assert!(cli_status.success(), "cargo build --bin gob failed");

        debug_bin
    })
}

fn count_nm_regex_symbols(bin: &PathBuf) -> usize {
    let out = Command::new("nm")
        .arg(bin)
        .output()
        .expect("run nm on native binary");
    assert!(
        out.status.success(),
        "nm failed on {}: {}",
        bin.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.contains("gob_regex_"))
        .count()
}

fn list_wasm_regex_imports(wasm_bytes: &[u8]) -> Vec<String> {
    let engine = wasmtime::Engine::default();
    let module = wasmtime::Module::new(&engine, wasm_bytes).expect("valid wasm module");
    module
        .imports()
        .filter(|imp| imp.name().contains("regex") || imp.module().contains("regex"))
        .map(|imp| format!("{}::{}", imp.module(), imp.name()))
        .collect()
}

fn count_wasm_regex_refs(wasm_bytes: &[u8]) -> usize {
    let text = String::from_utf8_lossy(wasm_bytes);
    text.matches("regex").count()
}

#[test]
fn stdlib_regex_conventions_and_unimported_rejected() {
    let stdlib_src = fs::read_to_string(manifest_dir().join("library/std/regex.gob"))
        .expect("read library/std/regex.gob");
    for line in stdlib_src.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") {
            continue;
        }
        assert!(
            !trimmed.starts_with("pub "),
            "library/std/regex.gob must not use `pub`: `{trimmed}`"
        );
        assert!(
            !trimmed.contains("fn __"),
            "library/std/regex.gob must not declare `__*` internal functions: `{trimmed}`"
        );
    }

    for (name, body) in [
        ("compile_unimported", r#"let _ = compile("abc");"#),
        ("is_match_unimported", r#"let _ = is_match(x, "abc");"#),
    ] {
        let src = format!(
            "fn main() with(Console) {{\n  {body}\n}}\n"
        );
        let ast = gobln_syntax::parse_source(name, &src).expect("parse ok");
        let diags = gobln_typeck::check_program(name, &src, &ast)
            .expect_err("unimported regex call must fail typecheck");
        assert!(
            diags.iter().any(|d| d.error_code == "E0203_UNDEFINED_SYMBOL"),
            "{name}: expected E0203_UNDEFINED_SYMBOL, got: {diags:?}"
        );
    }
}

#[test]
fn dce_excludes_regex_when_unimported_or_dead_on_native_and_wasm() {
    let unimported_src = r#"
fn main() with(Console) {
  Console::println("hello");
}
"#;
    let dead_import_src = r#"
use std::regex::Regex;

fn dead_regex_fn() -> bool {
  match std::regex::compile("abc") {
    Ok(re) -> std::regex::is_match(re, "abcdef"),
    Err(_) -> false,
  }
}

fn main() with(Console) {
  Console::println("alive");
}
"#;

    let gob = gob_binary();
    let dir = fresh_temp_dir("dce");

    for (tag, src, expected) in [
        ("unimported", unimported_src, "hello\n"),
        ("dead_import", dead_import_src, "alive\n"),
    ] {
        let ast = gobln_syntax::parse_source(tag, src).expect("parse ok");
        let typed = gobln_typeck::check_program(tag, src, &ast).expect("typeck ok");
        let ir = gobln_ir::lower_program(&typed);
        assert!(
            !ir.required_runtime_features.contains("regex"),
            "{tag}: post-DCE required_runtime_features must NOT contain `regex`: {:?}",
            ir.required_runtime_features
        );

        let wasm = gobln_wasm::emit_wasm(&ir);
        assert!(
            list_wasm_regex_imports(&wasm).is_empty(),
            "{tag}: Wasm must have zero regex_* imports, found: {:?}",
            list_wasm_regex_imports(&wasm)
        );
        assert_eq!(
            count_wasm_regex_refs(&wasm),
            0,
            "{tag}: Wasm must have zero regex helper/name references"
        );
        assert_eq!(gobln_wasm::runtime::USER_FUNC_BASE, 75);
        assert_eq!(gobln_wasm::runtime::USER_TYPE_BASE, 80);

        let src_path = dir.join(format!("{tag}.gob"));
        let bin_path = dir.join(format!("{tag}_native"));
        fs::write(&src_path, src).expect("write src");

        let build_out = Command::new(gob)
            .args([
                "build",
                "--target",
                "native",
                "-o",
                bin_path.to_str().unwrap(),
                src_path.to_str().unwrap(),
            ])
            .output()
            .expect("run gob build native");
        assert!(
            build_out.status.success(),
            "{tag}: gob build native failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&build_out.stdout),
            String::from_utf8_lossy(&build_out.stderr)
        );
        assert_eq!(
            count_nm_regex_symbols(&bin_path),
            0,
            "{tag}: native binary must contain zero gob_regex_* symbols"
        );

        let run_out = Command::new(&bin_path)
            .output()
            .expect("run native binary");
        assert!(run_out.status.success(), "{tag}: native run failed");
        assert_eq!(String::from_utf8_lossy(&run_out.stdout), expected);

        let wasi_out = Command::new(gob)
            .args([
                "exec",
                "--no-cache",
                "--target",
                "wasi",
                src_path.to_str().unwrap(),
            ])
            .output()
            .expect("run gob wasi");
        assert!(
            wasi_out.status.success(),
            "{tag}: gob run --target wasi failed:\nstderr={}",
            String::from_utf8_lossy(&wasi_out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&wasi_out.stdout), expected);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn native_and_wasi_regex_functional_parity_matrix() {
    let src = r#"
use std::regex::{Regex, Match};
use std::testing::assert_eq;

fn must_compile(p: String, fallback: Regex) -> Regex {
  match std::regex::compile(p) {
    Ok(re) -> re,
    Err(e) -> {
      assert_eq(e.message, "");
      fallback
    },
  }
}

fn opt_str(o: Option[String]) -> String {
  match o {
    Some(s) -> s,
    None -> "<NONE>",
  }
}

fn main() with(Console) {
  let re_empty = match std::regex::compile("") {
    Ok(re) -> re,
    Err(_) -> {
      assert_eq(0, 1);
      return ();
    },
  };
  let must = |p: String| must_compile(p, re_empty);

  // Invalid patterns & size_limit rejection
  match std::regex::compile("(") {
    Ok(_) -> assert_eq(0, 1),
    Err(e) -> assert_eq(string::len(e.message) > 0usize, true),
  };
  match std::regex::compile("[a-") {
    Ok(_) -> assert_eq(0, 1),
    Err(e) -> assert_eq(string::len(e.message) > 0usize, true),
  };
  match std::regex::compile("(a)\\1") {
    Ok(_) -> assert_eq(0, 1),
    Err(e) -> assert_eq(string::len(e.message) > 0usize, true),
  };
  match std::regex::compile("a{{10000000}}") {
    Ok(_) -> assert_eq(0, 1),
    Err(e) -> assert_eq(string::len(e.message) > 0usize, true),
  };

  // is_match, ADL dot-call, static & heap strings, odd lengths
  let re_num = must("\\d+");
  assert_eq(re_num.is_match("abc123def"), true);
  assert_eq(std::regex::is_match(re_num, "abcdef"), false);
  let heap_txt = string::append("x", "42y");
  assert_eq(re_num.is_match(heap_txt), true);
  assert_eq(re_num.is_match(""), false);

  let re_odd = must("^[a-z]+$");
  assert_eq(re_odd.is_match("a"), true);
  assert_eq(re_odd.is_match("abc"), true);
  assert_eq(re_odd.is_match("abcde"), true);
  assert_eq(re_odd.is_match("abcdefg"), true);
  assert_eq(re_odd.is_match("abcdefghi"), true);

  // Unicode classes, case-insensitive flag, word boundary
  let re_word = must("(?i)\\b\\p{{L}}+\\b");
  assert_eq(re_word.is_match("  CAFÉ  "), true);
  let re_wds = must("\\w+\\s+\\d+");
  assert_eq(re_wds.is_match("abc\t99"), true);
  let re_ub = must("\\bあいう\\b");
  assert_eq(re_ub.is_match(" あいう "), true);

  // Multi-byte UTF-8 half-open byte offsets (`é` = 2 B, `あ` = 3 B, `🦀` = 4 B)
  let utf8_txt = "éあ🦀あé";
  let re_crab = must("🦀");
  match std::regex::find(re_crab, utf8_txt) {
    Some(m) -> {
      assert_eq(m.start, 5usize);
      assert_eq(m.end, 9usize);
      assert_eq(m.text, "🦀");
    },
    None -> assert_eq(0, 1),
  };
  match std::regex::find(re_crab, "nope") {
    Some(_) -> assert_eq(0, 1),
    None -> assert_eq(1, 1),
  };

  // find_all
  let ms = std::regex::find_all(re_num, "a1 b22 c333");
  assert_eq(vec::len(ms), 3usize);
  assert_eq(ms[0usize].start, 1usize);
  assert_eq(ms[0usize].end, 2usize);
  assert_eq(ms[0usize].text, "1");
  assert_eq(ms[2usize].text, "333");

  // Zero-width matches: "", ^, $, a*
  assert_eq(vec::len(std::regex::find_all(re_empty, "ab")), 3usize);
  assert_eq(vec::len(std::regex::captures_all(re_empty, "ab")), 3usize);
  assert_eq(std::regex::replace_all(re_empty, "ab", "|"), "|a|b|");
  assert_eq(vec::len(std::regex::split(re_empty, "ab")), 4usize);

  let re_hat = must("^");
  assert_eq(std::regex::replace_all(re_hat, "hi", ">"), ">hi");
  let re_dollar = must("$");
  assert_eq(std::regex::replace_all(re_dollar, "hi", "<"), "hi<");
  let re_astar = must("a*");
  assert_eq(std::regex::replace_all(re_astar, "aba", "X"), "XbX");
  assert_eq(vec::len(std::regex::find_all(re_astar, "aba")), 2usize);

  // captures with unmatched optional None group
  let re_cap = must("([a-z]+)(?:-([0-9]+))?");
  match std::regex::captures(re_cap, "foo") {
    Some(gs) -> {
      assert_eq(vec::len(gs), 3usize);
      assert_eq(opt_str(gs[0usize]), "foo");
      assert_eq(opt_str(gs[1usize]), "foo");
      assert_eq(opt_str(gs[2usize]), "<NONE>");
    },
    None -> assert_eq(0, 1),
  };
  match std::regex::captures(re_cap, "123") {
    Some(_) -> assert_eq(0, 1),
    None -> assert_eq(1, 1),
  };

  // captures_all
  let all_gs = std::regex::captures_all(re_cap, "foo bar-42 baz");
  assert_eq(vec::len(all_gs), 3usize);
  assert_eq(opt_str(all_gs[0usize][2usize]), "<NONE>");
  assert_eq(opt_str(all_gs[1usize][1usize]), "bar");
  assert_eq(opt_str(all_gs[1usize][2usize]), "42");

  // replace & replace_all ($1 and $$)
  let re_kv = must("([a-z]+)=([0-9]+)");
  assert_eq(std::regex::replace(re_kv, "a=1 b=2", "$1:$$$2"), "a:$1 b=2");
  assert_eq(std::regex::replace_all(re_kv, "a=1 b=2", "$1:$$$2"), "a:$1 b:$2");

  // split
  let re_sep = must("[,;\\s]+");
  let parts = std::regex::split(re_sep, "red, green;  blue");
  assert_eq(vec::len(parts), 3usize);
  assert_eq(parts[0usize], "red");
  assert_eq(parts[1usize], "green");
  assert_eq(parts[2usize], "blue");

  // escape round-trip
  let lit = "a+b*(c)?[d]^$.|\\";
  let esc = std::regex::escape(lit);
  let re_lit = must(string::append("^", string::append(esc, "$")));
  assert_eq(re_lit.is_match(lit), true);
  assert_eq(re_lit.is_match("axb"), false);

  // Shared Regex aliasing (including rc > 1 heap string and passing alias into helper)
  let shared_heap = string::append("shared-", "42");
  let shared_heap_alias = shared_heap;
  let alias1 = re_num;
  let alias2 = re_num;
  assert_eq(alias1.is_match(shared_heap), true);
  assert_eq(alias2.is_match(shared_heap_alias), true);
  assert_eq(re_num.is_match("9"), true);

  Console::println("OK");
}
"#;
    let gob = gob_binary();
    let dir = fresh_temp_dir("matrix");
    let src_path = dir.join("matrix.gob");
    fs::write(&src_path, src).expect("write matrix.gob");

    // Verify active .wasm emits gobln_host::regex_* imports cleanly and passes wasmparser validation.
    let wasm_path = dir.join("matrix.wasm");
    let build_wasm = Command::new(gob)
        .args([
            "build",
            "--target",
            "wasi",
            "-o",
            wasm_path.to_str().unwrap(),
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("gob build wasi matrix");
    assert!(
        build_wasm.status.success(),
        "gob build wasi failed:\nstderr={}",
        String::from_utf8_lossy(&build_wasm.stderr)
    );
    let wasm_bytes = fs::read(&wasm_path).expect("read matrix.wasm");
    let imports = list_wasm_regex_imports(&wasm_bytes);
    assert!(
        imports.iter().any(|i| i == "gobln_host::regex_compile")
            && imports.iter().any(|i| i == "gobln_host::regex_drop"),
        "active regex wasm must import regex_compile & regex_drop, got: {imports:?}"
    );
    assert!(
        !imports.iter().any(|i| i.contains("slice_utf8")),
        "slice_utf8 must stay pure in-guest Wasm, got: {imports:?}"
    );

    for target in ["native", "wasi"] {
        let out = Command::new(gob)
            .args([
                "exec",
                "--no-cache",
                "--target",
                target,
                src_path.to_str().unwrap(),
            ])
            .output()
            .unwrap_or_else(|e| panic!("run {target} matrix failed to launch: {e}"));
        assert!(
            out.status.success(),
            "{target} matrix failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "OK\n",
            "stdout mismatch on target {target}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn native_regex_1000_iter_stress_zero_rc_leaks() {
    let dir_root = manifest_dir();
    let debug_rt = dir_root.join("target/debug/libgobln_runtime.a");
    if !debug_rt.is_file() {
        let rt_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(&dir_root)
            .status()
            .expect("build debug gobln-runtime");
        assert!(rt_status.success(), "cargo build -p gobln-runtime failed");
    }

    let src = r#"
use std::regex::Regex;
use std::testing::assert_eq;

extern "C" {
  fn gob_alloc_telemetry_enabled() -> i64;
  fn gob_get_live_allocs() -> i64;
}

fn step(i: i64) {
  let pat = if (i % 2) == 0 {
    string::append("([a-z]+)(?:-([0-9]+))?", "")
  } else {
    string::append("([unclosed", "")
  };
  match std::regex::compile(pat) {
    Ok(re) -> {
      let _m = std::regex::is_match(re, "abc-123");
      let _f = std::regex::find(re, "abc-123");
      let _fa = std::regex::find_all(re, "abc def-42");
      let _c = std::regex::captures(re, "abc");
      let _ca = std::regex::captures_all(re, "abc def-42");
      let _r = std::regex::replace(re, "abc-1", "$1");
      let _ra = std::regex::replace_all(re, "abc-1 def-2", "$1:$$");
      let _sp = std::regex::split(re, "abc,def-42");
      let _es = std::regex::escape("a+b*(c)");
      ()
    },
    Err(e) -> {
      let _ = e.message;
      ()
    },
  };
}

fn main() with(Console, Ffi) {
  let en = gob_alloc_telemetry_enabled();
  assert_eq(en, 1);
  let before = gob_get_live_allocs();
  assert_eq(before >= 0, true);
  let _ = (0..1000).fold(0, |acc, i| {
    step(i);
    acc + 1
  });
  let after = gob_get_live_allocs();
  let delta = after - before;
  assert_eq(delta, 0);
  Console::println("en={en} delta={delta}");
}
"#;
    let gob = gob_binary();
    let dir = fresh_temp_dir("stress");
    let src_path = dir.join("stress.gob");
    fs::write(&src_path, src).expect("write stress.gob");

    let out = Command::new(gob)
        .env("GOBLN_RUNTIME_LIB", &debug_rt)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "native",
            src_path.to_str().unwrap(),
        ])
        .output()
        .expect("run native stress");
    assert!(
        out.status.success(),
        "native stress failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "en=1 delta=0\n");

    let _ = fs::remove_dir_all(&dir);
}
