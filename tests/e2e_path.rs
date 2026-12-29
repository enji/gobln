//! Unit and end-to-end tests for `std.path` (`Path`), closed built-in trait `AsPath`,
//! and `Fs` operations accepting any `P: AsPath` with a `Path`-typed effect ABI.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_doc::{extract_stdlib, render_ai_markdown};
use gobln_syntax::diagnostic::{
    E0202_TYPE_MISMATCH, E0303_UNSATISFIED_TRAIT_BOUND, E0306_BUILTIN_IMPL_TARGET,
};
use gobln_syntax::stdlib::load_all_stdlib_sources;

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("gobln_path_{tag}_{}_{id}", std::process::id()));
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
fn e2e_path_helpers_as_path_generics_fs_and_handle_wasm_and_llvm() {
    let dir = fresh_temp_dir("main");
    let file = dir.join("path_test.gob");
    let data_root = dir.join("fs_data");
    fs::create_dir_all(&data_root).expect("create fs_data dir");
    let data_root_str = data_root.to_str().unwrap().replace('\\', "/");

    let src = format!(
        r#"
use std::io::path;
use std::path;
use std::collections::map::{{self, Map}};
use std::collections::set::{{self, Set}};
use std::testing::{{assert, assert_eq}};

fn inner_as_path[P: AsPath](p: P) -> Path {{
  p.as_path()
}}

fn outer_as_path[Q: AsPath](q: Q) -> Path {{
  inner_as_path(q)
}}

fn load_file[P: AsPath](p: P) -> Result[String, IoError] with(Fs) {{
  Fs::read_to_string(p)
}}

fn read_via_handler[P: AsPath](p: P) -> Result[String, IoError] with(Fs) {{
  Fs::read_to_string(p)
}}

test "Path basics, Eq/Ord/Hash/Show, Map/Set keys, and pure helpers" {{
  let p = path::new("a/b.txt");
  assert_eq(p.to_string(), "a/b.txt");
  assert_eq(p, path::new("a/b.txt"));
  assert(p < path::new("a/c.txt"));
  assert(Show::show(p).contains("a/b.txt"));

  let m0: Map[Path, i64] = map::new();
  let m1 = m0.insert(p, 7).insert(path::new("x/y"), 9);
  assert_eq(m1.get(path::new("a/b.txt")), Some(7));
  assert_eq(m1.get(path::new("x/y")), Some(9));

  let s0: Set[Path] = set::new();
  let s1 = s0.insert(p).insert(path::new("a/b.txt"));
  assert_eq(s1.len(), 1usize);
  assert(s1.contains(p));

  // join
  assert_eq(p.join("c.txt").to_string(), "a/b.txt/c.txt");
  assert_eq(path::new("/var/log").join(path::new("sub/x.log")).to_string(), "/var/log/sub/x.log");
  assert_eq(path::new("/var/log").join("/abs").to_string(), "/abs");
  assert_eq(path::new("a/").join("b").to_string(), "a/b");
  assert_eq(path::new("").join("b").to_string(), "b");

  // is_absolute
  assert(path::new("/a").is_absolute());
  assert(!path::new("a/b").is_absolute());
  assert(!path::new("").is_absolute());

  // parent
  assert_eq(path::new("/a/b/c").parent(), Some(path::new("/a/b")));
  assert_eq(path::new("/a").parent(), Some(path::new("/")));
  assert_eq(path::new("/").parent(), None);
  assert_eq(path::new("a/b").parent(), Some(path::new("a")));
  assert_eq(path::new("a").parent(), None);
  assert_eq(path::new("").parent(), None);

  // file_name
  assert_eq(path::new("/a/b.txt").file_name(), Some("b.txt"));
  assert_eq(path::new("/a/b/").file_name(), Some("b"));
  assert_eq(path::new("/").file_name(), None);
  assert_eq(path::new(".").file_name(), None);
  assert_eq(path::new("..").file_name(), None);
  assert_eq(path::new("").file_name(), None);

  // extension
  assert_eq(path::new("foo.gob").extension(), Some("gob"));
  assert_eq(path::new("foo.tar.gz").extension(), Some("gz"));
  assert_eq(path::new(".bashrc").extension(), None);
  assert_eq(path::new(".foo.bar").extension(), Some("bar"));
  assert_eq(path::new("dir.d/file").extension(), None);
  assert_eq(path::new("").extension(), None);

  // normalize
  assert_eq(path::new("a//b/./c/../d").normalize().to_string(), "a/b/d");
  assert_eq(path::new("/../a").normalize().to_string(), "/a");
  assert_eq(path::new("../../a").normalize().to_string(), "../../a");
  assert_eq(path::new(".").normalize().to_string(), ".");
  assert_eq(path::new("").normalize().to_string(), ".");
  assert_eq(path::new("/").normalize().to_string(), "/");
}}

test "AsPath trait, nested generic forwarding, and RC reuse" {{
  let s = "hello/world".append("");
  let p = path::new(s);
  assert_eq(AsPath::as_path(s), p);
  assert_eq(s.as_path(), p);
  assert_eq(AsPath::as_path(p), p);
  assert_eq(p.as_path(), p);
  assert_eq(outer_as_path(s), p);
  assert_eq(outer_as_path(p), p);
  // Reuse both s and p to confirm zero double-drop / leak
  assert_eq(s.as_path().to_string(), "hello/world");
  assert_eq(p.as_path().to_string(), "hello/world");
}}

test "Fs ops with String, Path, mixed two-path copy/rename, and Prelude path(entry)" {{
  let root = path::new("{data_root_str}");
  let f1_str = root.join("one.txt").to_string();
  let f2_path = root.join("two.txt");
  let f3_str = root.join("three.txt").to_string();

  assert(match Fs::write_string(f1_str, "payload-ok") {{ Ok(_) -> true, Err(_) -> false }});
  assert_eq(load_file(f1_str), Ok("payload-ok"));
  assert_eq(load_file(path::new(f1_str)), Ok("payload-ok"));

  // Mixed (String, Path) and (Path, String) on two-path ops
  assert(match Fs::copy(f1_str, f2_path) {{ Ok(n) -> n == 10u64, Err(_) -> false }});
  assert(match Fs::rename(f2_path, f3_str) {{ Ok(_) -> true, Err(_) -> false }});
  assert_eq(Fs::read_to_string(f3_str), Ok("payload-ok"));
  assert_eq(Fs::exists(f2_path), Ok(false));

  // Verify explicit `std::io::path(entry)` coexists cleanly with `use std::path;`
  match Fs::read_dir(root) {{
    Ok(entries) -> {{
      assert(entries.len() >= 1usize);
      match entries.get(0usize) {{
        Some(e0) -> assert(path(e0).len() > 0usize),
        None -> assert(false),
      }}
    }},
    Err(_) -> assert(false),
  }};

  assert(match Fs::remove_file(f1_str) {{ Ok(_) -> true, Err(_) -> false }});
  assert(match Fs::remove_file(path::new(f3_str)) {{ Ok(_) -> true, Err(_) -> false }});
}}

test "handle block receives Path even when caller passes String" {{
  let got_from_str = handle {{
    read_via_handler("/virtual/a.txt")
  }} {{
    Fs::read_to_string(p) -> resume(Ok("seen:{{p.raw}}")),
    Fs::read(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::write(_, _) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::write_string(_, _) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::copy(_, _) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::rename(_, _) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::remove_file(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::exists(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::create_dir(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::create_dir_all(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::remove_dir(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::remove_dir_all(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::read_dir(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::metadata(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::append(_, _) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::append_string(_, _) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
  }};
  assert_eq(got_from_str, Ok("seen:/virtual/a.txt"));

  let got_from_path = handle {{
    read_via_handler(path::new("/virtual/b.txt"))
  }} {{
    Fs::read_to_string(p) -> resume(Ok("seen:{{p.to_string()}}")),
    Fs::read(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::write(_, _) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::write_string(_, _) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::copy(_, _) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::rename(_, _) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::remove_file(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::exists(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::create_dir(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::create_dir_all(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::remove_dir(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::remove_dir_all(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::read_dir(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::metadata(_) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::append(_, _) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
    Fs::append_string(_, _) -> resume(Err(IoError(ErrorKind::Io, "unused"))),
  }};
  assert_eq(got_from_path, Ok("seen:/virtual/b.txt"));
}}
"#
    );
    fs::write(&file, src).expect("write path_test.gob");

    for target in ["wasi", "native"] {
        let out = Command::new(gob_binary())
            .args(["test", file.to_str().unwrap(), "--target", target])
            .output()
            .expect("run gob test");
        assert!(
            out.status.success(),
            "gob test --target {target} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn fs_string_still_works_without_use_std_path() {
    let src = r#"
fn load() -> Result[String, IoError] with(Fs) {
  Fs::read_to_string("some/file.txt")
}
"#;
    let ast = parse_source("no_import.gob", src).expect("parse ok");
    assert!(
        check_program("no_import.gob", src, &ast).is_ok(),
        "Fs::read_to_string with String must work without use std::path"
    );
}

#[test]
fn as_path_and_path_negative_diagnostics() {
    // 1. Non-AsPath passed to Fs, user generic, and path.join
    let bad_fs = r#"
fn bad() -> Result[String, IoError] with(Fs) {
  Fs::read_to_string(42)
}
"#;
    let ast1 = parse_source("bad_fs.gob", bad_fs).expect("parse ok");
    let errs1 =
        check_program("bad_fs.gob", bad_fs, &ast1).expect_err("Fs::read_to_string(42) must fail");
    assert!(
        errs1
            .iter()
            .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
        "expected E0303_UNSATISFIED_TRAIT_BOUND, got {errs1:?}"
    );

    let bad_gen = r#"
fn load[P: AsPath](p: P) -> Path { p.as_path() }
fn bad() -> Path { load(42) }
"#;
    let ast2 = parse_source("bad_gen.gob", bad_gen).expect("parse ok");
    let errs2 = check_program("bad_gen.gob", bad_gen, &ast2).expect_err("load(42) must fail");
    assert!(
        errs2
            .iter()
            .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
        "expected E0303_UNSATISFIED_TRAIT_BOUND, got {errs2:?}"
    );

    let bad_join = r#"
use std::path;
fn bad() -> Path { path::join(path::new("a"), 42) }
"#;
    let ast3 = parse_source("bad_join.gob", bad_join).expect("parse ok");
    let errs3 =
        check_program("bad_join.gob", bad_join, &ast3).expect_err("path::join with 42 must fail");
    assert!(
        errs3
            .iter()
            .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND),
        "expected E0303_UNSATISFIED_TRAIT_BOUND, got {errs3:?}"
    );

    // 2. derive(AsPath) rejected
    let bad_derive = "type Foo = (x: i64) derive(AsPath);";
    let ast4 = parse_source("bad_derive.gob", bad_derive).expect("parse ok");
    let errs4 =
        check_program("bad_derive.gob", bad_derive, &ast4).expect_err("derive(AsPath) must fail");
    assert!(!errs4.is_empty(), "derive(AsPath) must emit error");

    // 3. Manual impl AsPath rejected
    let bad_impl = r#"
type Foo = (x: i64);
impl AsPath for Foo {
  fn as_path(f: Foo) -> Path { Path(raw: "x") }
}
"#;
    let ast5 = parse_source("bad_impl.gob", bad_impl).expect("parse ok");
    let errs5 =
        check_program("bad_impl.gob", bad_impl, &ast5).expect_err("manual impl AsPath must fail");
    assert!(
        errs5
            .iter()
            .any(|e| e.error_code == E0306_BUILTIN_IMPL_TARGET),
        "expected E0306_BUILTIN_IMPL_TARGET, got {errs5:?}"
    );

    // 4. No implicit coercion outside AsPath-bounded params
    let bad_coerce = r#"
fn take_path(p: Path) -> Path { p }
fn bad() -> Path { take_path("a") }
"#;
    let ast6 = parse_source("bad_coerce.gob", bad_coerce).expect("parse ok");
    let errs6 = check_program("bad_coerce.gob", bad_coerce, &ast6)
        .expect_err("String must not coerce to Path");
    assert!(
        errs6.iter().any(|e| e.error_code == E0202_TYPE_MISMATCH),
        "expected E0202_TYPE_MISMATCH, got {errs6:?}"
    );
}

#[test]
fn gob_doc_includes_std_path_and_as_path() {
    let (root, sources) = load_all_stdlib_sources(None).expect("load stdlib");
    let files: Vec<gobln_doc::SourceFile> = sources
        .into_iter()
        .map(|s| gobln_doc::SourceFile {
            path: s.display_path,
            rel: s.rel_path,
            source: s.source,
        })
        .collect();
    let stdlib = extract_stdlib(&root, &files).expect("extract_stdlib ok");
    assert!(
        stdlib.module("std::path").is_some(),
        "std::path must be embedded in stdlib"
    );

    let md = render_ai_markdown(&stdlib);
    assert!(md.contains("closed set of first-order built-in traits"));
    assert!(md.contains("`AsPath`"));
    assert!(md.contains("## `std::path`"));
}
