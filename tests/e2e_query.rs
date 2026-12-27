use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use gobln_syntax::stdlib::GOB_STDLIB_DIR_ENV;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn workspace_root() -> PathBuf {
  PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn gob_binary() -> &'static PathBuf {
  GOB_BIN.get_or_init(|| {
    let status = Command::new("cargo")
      .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
      .current_dir(workspace_root())
      .status()
      .expect("failed to build gob");
    assert!(status.success(), "building gob failed");
    workspace_root().join("target/debug/gob")
  })
}

fn fresh_temp_dir(label: &str) -> PathBuf {
  let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
  let dir = std::env::temp_dir().join(format!("gobln_e2e_query_{label}_{}_{id}", std::process::id()));
  let _ = fs::remove_dir_all(&dir);
  fs::create_dir_all(&dir).expect("create temp dir");
  dir
}

#[test]
fn query_single_multi_partial_and_ambiguous_symbols() {
  let gob = gob_binary();

  // Single symbol: no separator, concise line count.
  let single = Command::new(gob)
    .args(["query", "vec::sort_by_key"])
    .current_dir(workspace_root())
    .output()
    .expect("run gob query vec::sort_by_key");
  assert!(single.status.success(), "stderr={}", String::from_utf8_lossy(&single.stderr));
  let s_out = String::from_utf8(single.stdout).expect("utf8");
  assert!(s_out.contains("std::collections::vec::sort_by_key"));
  assert!(s_out.contains("dot: x.sort_by_key(key)"), "expected accurate dot hint:\n{s_out}");
  assert!(!s_out.contains("\n---\n"));
  let line_count = s_out.lines().count();
  assert!((3..=12).contains(&line_count), "expected concise output, got {line_count} lines:\n{s_out}");

  // Multi-symbol: separated by `---`.
  let multi = Command::new(gob)
    .args(["query", "vec::set", "std::math::PI"])
    .current_dir(workspace_root())
    .output()
    .expect("run multi query");
  assert!(multi.status.success(), "stderr={}", String::from_utf8_lossy(&multi.stderr));
  let m_out = String::from_utf8(multi.stdout).expect("utf8");
  assert!(m_out.contains("\n---\n"), "expected separator:\n{m_out}");
  assert!(m_out.contains("std::collections::vec::set"));
  assert!(m_out.contains("std::math::PI: f64"));

  // Partial hit: prints ok hit + not_found + suggestions, exits 1.
  let partial = Command::new(gob)
    .args(["query", "map::update", "no_such_symbol_xyz"])
    .current_dir(workspace_root())
    .output()
    .expect("run partial query");
  assert_eq!(partial.status.code(), Some(1));
  let p_out = String::from_utf8(partial.stdout).expect("utf8");
  assert!(p_out.contains("std::collections::map::update"));
  assert!(p_out.contains("no_such_symbol_xyz: not found"));

  // Ambiguous unqualified symbol: exits 1 and lists bytewise sorted FQN candidates.
  let ambig = Command::new(gob)
    .args(["query", "update"])
    .current_dir(workspace_root())
    .output()
    .expect("run ambiguous query");
  assert_eq!(ambig.status.code(), Some(1));
  let a_out = String::from_utf8(ambig.stdout).expect("utf8");
  assert!(a_out.contains("update: ambiguous"));
  assert!(a_out.contains("std::collections::map::update"));
  assert!(a_out.contains("std::collections::vec::update"));
}

#[test]
fn query_traits_types_modules_and_full_mode() {
  let gob = gob_binary();

  // Built-in traits (`Parse` mentions `String` + `no trimming`, `Show` mentions `round-half-to-even`).
  let parse = Command::new(gob).args(["query", "Parse"]).current_dir(workspace_root()).output().unwrap();
  assert!(parse.status.success());
  let p_out = String::from_utf8(parse.stdout).unwrap();
  assert!(p_out.contains("String"), "Parse must note String:\n{p_out}");
  assert!(p_out.contains("no trimming"), "Parse must note no trimming:\n{p_out}");

  let show = Command::new(gob).args(["query", "Show"]).current_dir(workspace_root()).output().unwrap();
  assert!(show.status.success());
  let sh_out = String::from_utf8(show.stdout).unwrap();
  assert!(sh_out.contains("round-half-to-even"), "Show must note round-half-to-even:\n{sh_out}");

  // Trait method lookup.
  let pm = Command::new(gob).args(["query", "Parse::parse"]).current_dir(workspace_root()).output().unwrap();
  assert!(pm.status.success());
  assert!(String::from_utf8(pm.stdout).unwrap().contains("fn Parse::parse(s: String)"));

  // Built-in type `Vec` default vs `--full`.
  let v_def = Command::new(gob).args(["query", "Vec"]).current_dir(workspace_root()).output().unwrap();
  assert!(v_def.status.success());
  let v_out = String::from_utf8(v_def.stdout).unwrap();
  assert!(v_out.contains("v[i]"), "Vec must note indexing:\n{v_out}");
  assert!(v_out.contains("v.len()"), "Vec must note .len():\n{v_out}");
  assert!(v_out.contains("sort_by_key"), "Vec must list ADL methods:\n{v_out}");
  assert!(v_out.lines().count() <= 12, "default Vec view too tall:\n{v_out}");

  let v_full = Command::new(gob).args(["query", "--full", "Vec"]).current_dir(workspace_root()).output().unwrap();
  assert!(v_full.status.success());
  let vf_out = String::from_utf8(v_full.stdout).unwrap();
  assert!(vf_out.contains("sort_by_key[T, K: Ord]"), "full Vec must include signatures:\n{vf_out}");

  // Module lookup + `--full` `file:line:col` check on `Ord`.
  let m = Command::new(gob).args(["query", "std::math"]).current_dir(workspace_root()).output().unwrap();
  assert!(m.status.success());
  assert!(String::from_utf8(m.stdout).unwrap().contains("module std::math"));

  let ord_full = Command::new(gob).args(["query", "--full", "Ord"]).current_dir(workspace_root()).output().unwrap();
  assert!(ord_full.status.success());
  let of_out = String::from_utf8(ord_full.stdout).unwrap();
  assert!(of_out.contains("example [1]:"), "full Ord must expand numbered examples:\n{of_out}");
  assert!(of_out.contains("stdlib/traits.gob:"), "full Ord must include location:\n{of_out}");
}

#[test]
fn query_search_json_list_parity_and_exit_codes() {
  let gob = gob_binary();

  // Search notes + AND priority + limit + 0 hits exit 1.
  let s1 = Command::new(gob).args(["query", "--search", "round-half-to-even"]).current_dir(workspace_root()).output().unwrap();
  assert!(s1.status.success());
  assert!(String::from_utf8(s1.stdout).unwrap().contains("Show"));

  let s2 = Command::new(gob).args(["query", "--search", "no trimming"]).current_dir(workspace_root()).output().unwrap();
  assert!(s2.status.success());
  assert!(String::from_utf8(s2.stdout).unwrap().contains("Parse"));

  let s3 = Command::new(gob).args(["query", "--search", "parse", "--limit", "2"]).current_dir(workspace_root()).output().unwrap();
  assert!(s3.status.success());
  let s3_out = String::from_utf8(s3.stdout).unwrap();
  assert_eq!(s3_out.lines().count(), 3, "header + 2 results:\n{s3_out}");

  let s0 = Command::new(gob).args(["query", "--search", "qqqq_xyzz_wvwv"]).current_dir(workspace_root()).output().unwrap();
  assert_eq!(s0.status.code(), Some(1));
  assert!(String::from_utf8(s0.stdout).unwrap().contains("(0 hits)"));

  // JSON schema v1 across query, search, list, not_found, ambiguous.
  let j_q = Command::new(gob)
    .args(["query", "--json", "std::math::PI", "update", "qqqq_xyzz_wvwv"])
    .current_dir(workspace_root())
    .output()
    .unwrap();
  assert_eq!(j_q.status.code(), Some(1));
  let jq: serde_json::Value = serde_json::from_slice(&j_q.stdout).expect("valid JSON");
  assert_eq!(jq["schema_version"], 1);
  assert_eq!(jq["mode"], "query");
  assert_eq!(jq["results"][0]["status"], "ok");
  assert_eq!(jq["results"][0]["signature"], "PI: f64");
  assert_eq!(jq["results"][1]["status"], "ambiguous");
  assert_eq!(jq["results"][2]["status"], "not_found");

  let j_s = Command::new(gob).args(["query", "--search", "parse", "--json"]).current_dir(workspace_root()).output().unwrap();
  assert!(j_s.status.success());
  let js: serde_json::Value = serde_json::from_slice(&j_s.stdout).expect("valid JSON");
  assert_eq!(js["schema_version"], 1);
  assert_eq!(js["mode"], "search");

  let j_l = Command::new(gob).args(["query", "--list", "--json"]).current_dir(workspace_root()).output().unwrap();
  assert!(j_l.status.success());
  let jl: serde_json::Value = serde_json::from_slice(&j_l.stdout).expect("valid JSON");
  assert_eq!(jl["schema_version"], 1);
  assert_eq!(jl["mode"], "list");
  assert_eq!(jl["results"].as_array().unwrap().len(), 400);

  // Byte-for-byte TSV parity directly against `gobln_doc::render_list`, and confirm removed flag exits 2.
  let (root, files) = gobln::gobln_doc::load_stdlib_sources(None).expect("load stdlib");
  let stdlib = gobln::gobln_doc::extract_stdlib(&root, &files).expect("extract stdlib");
  let expected_tsv = gobln::gobln_doc::render_list(&stdlib);
  let query_list = Command::new(gob).args(["query", "--list"]).current_dir(workspace_root()).output().unwrap();
  assert!(query_list.status.success());
  let query_tsv = String::from_utf8(query_list.stdout).unwrap();
  assert_eq!(query_tsv, expected_tsv, "TSV parity mismatch vs gobln_doc::render_list");
  assert_eq!(query_tsv.lines().count(), 400);

  let removed = Command::new(gob).args(["doc", "--format", "list"]).current_dir(workspace_root()).output().unwrap();
  assert_eq!(removed.status.code(), Some(2), "`gob doc --format list` must fail with exit 2");

  // Exit code 2 on invalid / conflicting flags.
  for bad_args in [
    vec!["query"],
    vec!["query", "--list", "foo"],
    vec!["query", "--search", "a", "foo"],
    vec!["query", "--search", "a", "--limit", "0"],
    vec!["query", "--limit", "5", "vec::set"],
    vec!["query", "--full", "--search", "a"],
  ] {
    let out = Command::new(gob).args(&bad_args).current_dir(workspace_root()).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "expected exit 2 for {bad_args:?}, got {:?}", out.status.code());
  }
}

#[test]
fn query_honors_stdlib_dir_flag_and_env_override() {
  let gob = gob_binary();
  let tmp = fresh_temp_dir("override");
  fs::write(
    tmp.join("demo.gob"),
    "//! Demo override module.\n\n/// Unique override marker fn.\nfn custom_override_sentinel(x: i64) -> i64 { x }\n",
  )
  .unwrap();

  let via_flag = Command::new(gob)
    .args(["query", "--stdlib-dir", tmp.to_str().unwrap(), "demo::custom_override_sentinel"])
    .current_dir(workspace_root())
    .output()
    .unwrap();
  assert!(via_flag.status.success(), "stderr={}", String::from_utf8_lossy(&via_flag.stderr));
  assert!(String::from_utf8(via_flag.stdout).unwrap().contains("custom_override_sentinel"));

  let via_env = Command::new(gob)
    .env(GOB_STDLIB_DIR_ENV, &tmp)
    .args(["query", "demo::custom_override_sentinel"])
    .current_dir(workspace_root())
    .output()
    .unwrap();
  assert!(via_env.status.success(), "stderr={}", String::from_utf8_lossy(&via_env.stderr));
  assert!(String::from_utf8(via_env.stdout).unwrap().contains("custom_override_sentinel"));

  let _ = fs::remove_dir_all(&tmp);
}
