//! Dual-backend (LLVM Native + WASI) parity tests for `Option[T]` and `Result[T, E]` combinators.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_opt_res_comb_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("GOB_BIN") {
            return PathBuf::from(p);
        }
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let release = dir.join("target/release/gob");
        if release.is_file() {
            return release;
        }
        dir.join("target/debug/gob")
    })
}

fn run_exec(src: &PathBuf, target: &str) -> std::process::Output {
    Command::new(gob_binary())
        .args(["exec", "--no-cache", "--target", target, src.to_str().unwrap()])
        .output()
        .expect("run gob exec")
}

#[test]
fn option_and_result_combinators_parity() {
    let dir = fresh_temp_dir("parity");
    let src = dir.join("combinators.gob");
    fs::write(
        &src,
        r#"
enum Msg derive(Eq, Show) {
  Draft(String),
  Toggle(i64),
  Remove(i64),
}

fn parse_msg(s: String) -> Option[Msg] {
  s.strip_prefix("draft:").map(|d| Msg::Draft(d))
    .or_else(|| s.strip_prefix("toggle:").and_then(|raw| raw.parse[i64]().ok()).map(|tid| Msg::Toggle(tid)))
    .or_else(|| s.strip_prefix("remove:").and_then(|raw| raw.parse[i64]().ok()).map(|tid| Msg::Remove(tid)))
}

fn parse_flag_pair(ok: bool) -> Result[(bool, usize), String] {
  if ok { Ok((true, 4usize)) } else { Err("nope") }
}

fn main() with(Console) {
  let some_i: Option[i64] = Some(21);
  let none_i: Option[i64] = None;
  assert(some_i.is_some());
  assert(!some_i.is_none());
  assert(none_i.is_none());
  assert(!none_i.is_some());
  assert(Option::is_some(some_i));
  assert(Option::is_none(none_i));

  assert_eq(some_i.map(|x| x * 2), Some(42));
  assert_eq(none_i.map(|x| x * 2), None);
  assert_eq(map(some_i, |x| x + 1), Some(22));
  assert_eq(Option::map(some_i, |x| {
    if x < 0 { return 0; }
    x + 9
  }), Some(30));
  assert_eq(some_i.and_then(|x| if x > 0 { Some(x * 2) } else { None }), Some(42));
  assert_eq(some_i.or_else(|| Some(99)), Some(21));
  assert_eq(none_i.or_else(|| Some(99)), Some(99));
  assert_eq(or_else(none_i, || Some(77)), Some(77));
  assert_eq(none_i.or_else(|| {
    if true { return Some(55); }
    None
  }), Some(55));
  assert_eq(some_i.get_or(0), 21);
  assert_eq(none_i.get_or(7), 7);
  assert_eq(none_i.get_or_else(|| 10 + 5), 15);
  assert_eq(none_i.ok_or("missing"), Err("missing"));

  let ok_r: Result[i64, String] = Ok(10);
  let err_r: Result[i64, String] = Err("bad");
  assert(ok_r.is_ok());
  assert(!ok_r.is_err());
  assert(err_r.is_err());
  assert(!err_r.is_ok());
  assert(Result::is_ok(ok_r));
  assert(Result::is_err(err_r));

  assert_eq(ok_r.ok(), Some(10));
  assert_eq(err_r.ok(), None);
  assert_eq(ok_r.err(), None);
  assert_eq(err_r.err(), Some("bad"));
  assert_eq(ok(ok_r), Some(10));
  assert_eq(err(err_r), Some("bad"));

  assert_eq(ok_r.map(|x| x * 3), Ok(30));
  assert_eq(err_r.map(|x| x * 3), Err("bad"));
  assert_eq(map(ok_r, |x| x + 2), Ok(12));
  assert_eq(Result::map(ok_r, |x| {
    if x == 10 { return 100; }
    x
  }), Ok(100));

  assert_eq(err_r.map_err(|e| "err:{e}"), Err("err:bad"));
  assert_eq(map_err(err_r, |e| "wrap:{e}"), Err("wrap:bad"));
  assert_eq(ok_r.map_err(|e| "err:{e}"), Ok(10));

  assert_eq(ok_r.and_then(|x| Ok(x + 5)), Ok(15));
  assert_eq(err_r.and_then(|x| Ok(x + 5)), Err("bad"));

  assert_eq(ok_r.or_else(|_e| Ok(99)), Ok(10));
  assert_eq(err_r.or_else(|e| Err(len(e))), Err(3usize));
  assert_eq(or_else(err_r, |_e| Ok(42)), Ok(42));
  assert_eq(err_r.or_else(|_e| {
    if true { return Ok(88); }
    Err("still bad")
  }), Ok(88));

  assert_eq(ok_r.get_or(0), 10);
  assert_eq(err_r.get_or(7), 7);
  assert_eq(err_r.get_or_else(|e| len(e) as i64), 3);

  // Chained Result.map on tuple payload (matches web_todomvc_fullstack pattern).
  let pair_ok = parse_flag_pair(true).map(|(flag, p)| (if flag { 1 } else { 0 }, p));
  assert_eq(pair_ok, Ok((1, 4usize)));
  let pair_err = parse_flag_pair(false).map(|(flag, p)| (if flag { 1 } else { 0 }, p));
  assert_eq(pair_err, Err("nope"));

  // Chained strip_prefix / map / or_else / and_then / ok (matches web_todomvc_fullstack pattern).
  assert_eq(parse_msg("draft:hi"), Some(Msg::Draft("hi")));
  assert_eq(parse_msg("toggle:42"), Some(Msg::Toggle(42)));
  assert_eq(parse_msg("remove:7"), Some(Msg::Remove(7)));
  assert_eq(parse_msg("toggle:nope"), None);
  assert_eq(parse_msg("unknown"), None);

  // Unit payloads
  let u_ok: Result[(), String] = Ok(());
  let u_err: Result[i64, ()] = Err(());
  assert_eq(u_ok.ok(), Some(()));
  assert_eq(u_err.err(), Some(()));
  assert_eq(u_ok.map(|_u| 5), Ok(5));

  // RC String payloads across combinators
  let s_some: Option[String] = Some("hello");
  let s_mapped = s_some.map(|s| "{s} world");
  assert_eq(s_mapped, Some("hello world"));
  let s_res: Result[String, String] = Err("oops");
  let s_rec = s_res.or_else(|e| Ok("fixed:{e}"));
  assert_eq(s_rec, Ok("fixed:oops"));

  Console::println("ok");
}
"#,
    )
    .unwrap();

    for tgt in ["llvm", "wasi"] {
        let out = run_exec(&src, tgt);
        assert!(
            out.status.success(),
            "target={tgt} failed:\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unwrap_or_remains_rejected_with_get_or_hint() {
    let dir = fresh_temp_dir("no_unwrap_or");
    let src = dir.join("unwrap.gob");
    fs::write(
        &src,
        r#"
fn main() {
  let x: Option[i64] = Some(1);
  let _y = x.unwrap_or(0);
}
"#,
    )
    .unwrap();

    let out = Command::new(gob_binary())
        .args(["check", src.to_str().unwrap()])
        .output()
        .expect("run gob check");
    assert!(!out.status.success(), "unwrap_or should remain rejected");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("get_or"),
        "expected get_or hint in stderr, got:\n{stderr}"
    );
    let _ = fs::remove_dir_all(&dir);
}
