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
    let dir = std::env::temp_dir().join(format!(
        "gobln_e2e_query_{label}_{}_{id}",
        std::process::id()
    ));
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
    assert!(
        single.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&single.stderr)
    );
    let s_out = String::from_utf8(single.stdout).expect("utf8");
    assert!(s_out.contains("std::collections::vec::sort_by_key"));
    assert!(
        s_out.contains("dot: x.sort_by_key(key)  (receiver: Vec)"),
        "expected accurate dot hint:\n{s_out}"
    );
    assert!(!s_out.contains("\n---\n"));
    let line_count = s_out.lines().count();
    assert!(
        (3..=12).contains(&line_count),
        "expected concise output, got {line_count} lines:\n{s_out}"
    );

    // Multi-symbol: separated by `---`.
    let multi = Command::new(gob)
        .args(["query", "vec::set", "std::math::PI"])
        .current_dir(workspace_root())
        .output()
        .expect("run multi query");
    assert!(
        multi.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&multi.stderr)
    );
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
    let parse = Command::new(gob)
        .args(["query", "Parse"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(parse.status.success());
    let p_out = String::from_utf8(parse.stdout).unwrap();
    assert!(p_out.contains("String"), "Parse must note String:\n{p_out}");
    assert!(
        p_out.contains("no trimming"),
        "Parse must note no trimming:\n{p_out}"
    );

    let show = Command::new(gob)
        .args(["query", "Show"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(show.status.success());
    let sh_out = String::from_utf8(show.stdout).unwrap();
    assert!(
        sh_out.contains("round-half-to-even"),
        "Show must note round-half-to-even:\n{sh_out}"
    );

    // Trait method lookup.
    let pm = Command::new(gob)
        .args(["query", "Parse::parse"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(pm.status.success());
    assert!(
        String::from_utf8(pm.stdout)
            .unwrap()
            .contains("fn Parse::parse(s: String)")
    );

    // Built-in type `Vec` default vs `--full`.
    let v_def = Command::new(gob)
        .args(["query", "Vec"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(v_def.status.success());
    let v_out = String::from_utf8(v_def.stdout).unwrap();
    assert!(v_out.contains("v[i]"), "Vec must note indexing:\n{v_out}");
    assert!(v_out.contains("v.len()"), "Vec must note .len():\n{v_out}");
    assert!(
        v_out.contains("sort_by_key"),
        "Vec must list ADL methods:\n{v_out}"
    );
    assert!(
        v_out.lines().count() <= 12,
        "default Vec view too tall:\n{v_out}"
    );

    let v_full = Command::new(gob)
        .args(["query", "--full", "Vec"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(v_full.status.success());
    let vf_out = String::from_utf8(v_full.stdout).unwrap();
    assert!(
        vf_out.contains("sort_by_key[T, K: Ord]"),
        "full Vec must include signatures:\n{vf_out}"
    );

    // Module lookup + `--full` `file:line:col` check on `Ord`.
    let m = Command::new(gob)
        .args(["query", "std::math"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(m.status.success());
    assert!(
        String::from_utf8(m.stdout)
            .unwrap()
            .contains("module std::math")
    );

    let ord_full = Command::new(gob)
        .args(["query", "--full", "Ord"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(ord_full.status.success());
    let of_out = String::from_utf8(ord_full.stdout).unwrap();
    assert!(
        of_out.contains("example [1]:"),
        "full Ord must expand numbered examples:\n{of_out}"
    );
    assert!(
        of_out.contains("library/std/traits.gob:"),
        "full Ord must include location:\n{of_out}"
    );
}

#[test]
fn query_search_json_list_parity_and_exit_codes() {
    let gob = gob_binary();

    // Search notes + AND priority + limit + 0 hits exit 1.
    let s1 = Command::new(gob)
        .args(["query", "--search", "round-half-to-even"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(s1.status.success());
    assert!(String::from_utf8(s1.stdout).unwrap().contains("Show"));

    let s2 = Command::new(gob)
        .args(["query", "--search", "no trimming"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(s2.status.success());
    assert!(String::from_utf8(s2.stdout).unwrap().contains("Parse"));

    let s3 = Command::new(gob)
        .args(["query", "--search", "parse", "--limit", "2"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(s3.status.success());
    let s3_out = String::from_utf8(s3.stdout).unwrap();
    assert_eq!(s3_out.lines().count(), 3, "header + 2 results:\n{s3_out}");

    let s0 = Command::new(gob)
        .args(["query", "--search", "qqqq_xyzz_wvwv"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert_eq!(s0.status.code(), Some(1));
    assert!(String::from_utf8(s0.stdout).unwrap().contains("(0 hits)"));

    // JSON schema v1 across query, search, list, not_found, ambiguous, and split dot_call/receiver.
    let j_q = Command::new(gob)
        .args([
            "query",
            "--json",
            "std::math::PI",
            "update",
            "qqqq_xyzz_wvwv",
            "vec::sort_by_key",
            "Parse",
        ])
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
    assert_eq!(jq["results"][3]["dot_call"], "x.sort_by_key(key)");
    assert_eq!(jq["results"][3]["receiver"], "Vec");
    assert!(jq["results"][4]["dot_call"].is_null());
    assert!(jq["results"][4]["receiver"].is_null());

    let j_s = Command::new(gob)
        .args(["query", "--search", "parse", "--json"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(j_s.status.success());
    let js: serde_json::Value = serde_json::from_slice(&j_s.stdout).expect("valid JSON");
    assert_eq!(js["schema_version"], 1);
    assert_eq!(js["mode"], "search");

    // Byte-for-byte TSV parity directly against `gobln_doc::render_list`, and confirm removed flag exits 2.
    let (root, files) = gobln::gobln_doc::load_stdlib_sources(None).expect("load stdlib");
    let stdlib = gobln::gobln_doc::extract_stdlib(&root, &files).expect("extract stdlib");
    let expected_tsv = gobln::gobln_doc::render_list(&stdlib);
    let expected_count = expected_tsv.lines().count();
    assert!(
        expected_count >= 400,
        "unexpected stdlib list shrink: {expected_count}"
    );

    let j_l = Command::new(gob)
        .args(["query", "--list", "--json"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(j_l.status.success());
    let jl: serde_json::Value = serde_json::from_slice(&j_l.stdout).expect("valid JSON");
    assert_eq!(jl["schema_version"], 1);
    assert_eq!(jl["mode"], "list");
    assert_eq!(jl["results"].as_array().unwrap().len(), expected_count);

    let query_list = Command::new(gob)
        .args(["query", "--list"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(query_list.status.success());
    let query_tsv = String::from_utf8(query_list.stdout).unwrap();
    assert_eq!(
        query_tsv, expected_tsv,
        "TSV parity mismatch vs gobln_doc::render_list"
    );
    assert_eq!(query_tsv.lines().count(), expected_count);

    let removed = Command::new(gob)
        .args(["doc", "--format", "list"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert_eq!(
        removed.status.code(),
        Some(2),
        "`gob doc --format list` must fail with exit 2"
    );

    // Exit code 2 on invalid / conflicting flags.
    for bad_args in [
        vec!["query"],
        vec!["query", "--list", "foo"],
        vec!["query", "--search", "a", "foo"],
        vec!["query", "--search", "a", "--limit", "0"],
        vec!["query", "--limit", "5", "vec::set"],
        vec!["query", "--full", "--search", "a"],
    ] {
        let out = Command::new(gob)
            .args(&bad_args)
            .current_dir(workspace_root())
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit 2 for {bad_args:?}, got {:?}",
            out.status.code()
        );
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
        .args([
            "query",
            "--stdlib-dir",
            tmp.to_str().unwrap(),
            "demo::custom_override_sentinel",
        ])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(
        via_flag.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&via_flag.stderr)
    );
    assert!(
        String::from_utf8(via_flag.stdout)
            .unwrap()
            .contains("custom_override_sentinel")
    );

    let via_env = Command::new(gob)
        .env(GOB_STDLIB_DIR_ENV, &tmp)
        .args(["query", "demo::custom_override_sentinel"])
        .current_dir(workspace_root())
        .output()
        .unwrap();
    assert!(
        via_env.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&via_env.stderr)
    );
    assert!(
        String::from_utf8(via_env.stdout)
            .unwrap()
            .contains("custom_override_sentinel")
    );

    let _ = fs::remove_dir_all(&tmp);
}

struct TempProject {
    dir: PathBuf,
}

impl TempProject {
    fn new(label: &str) -> Self {
        Self {
            dir: fresh_temp_dir(label),
        }
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&path, content).expect("write fixture file");
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn stdlib_dir_arg() -> PathBuf {
    workspace_root().join("library/std")
}

fn run_gob(cwd: &std::path::Path, args: &[&str]) -> std::process::Output {
    let stdlib_dir = stdlib_dir_arg();
    Command::new(gob_binary())
        .args(args)
        .env(GOB_STDLIB_DIR_ENV, &stdlib_dir)
        .current_dir(cwd)
        .output()
        .expect("run gob query")
}

#[test]
fn query_project_autodetect_privacy_undoc_and_cross_query() {
    let proj = TempProject::new("autodetect");
    proj.write(
        "gob.toml",
        "[package]\nname = \"myapp\"\nversion = \"0.1.0\"\n",
    );
    proj.write(
    "src/lib.gob",
    "//! App library.\n\n/// Adds two integers.\nfn add_pair(a: i64, b: i64) -> i64 { a + b }\n\nfn undoc_pub(x: i64) -> i64 { x }\n\n/// Private secret sentinel.\nfn _zxqvpriv(x: i64) -> i64 { x }\n",
  );
    proj.write(
        "src/sub/mod.gob",
        "/// Submodule helper.\nfn sub_fn() -> i64 { 42 }\n",
    );

    // Auto-detect from project root and nested `src/sub/`.
    for cwd in [proj.dir.clone(), proj.dir.join("src/sub")] {
        let out = run_gob(&cwd, &["query", "add_pair"]);
        assert!(
            out.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stderr.is_empty(),
            "unexpected stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let s = String::from_utf8(out.stdout).unwrap();
        assert!(s.contains("myapp::add_pair"), "got:\n{s}");
        assert!(s.contains("origin: project"), "got:\n{s}");
        assert!(s.contains("at: src/lib.gob:"), "got:\n{s}");
    }

    // Undocumented public fn resolves with signature + location and zero warnings.
    let undoc = run_gob(&proj.dir, &["query", "undoc_pub"]);
    assert!(undoc.status.success());
    assert!(
        undoc.stderr.is_empty(),
        "unexpected stderr={}",
        String::from_utf8_lossy(&undoc.stderr)
    );
    let u_out = String::from_utf8(undoc.stdout).unwrap();
    assert!(
        u_out.contains("fn myapp::undoc_pub(x: i64) -> i64"),
        "got:\n{u_out}"
    );
    assert!(u_out.contains("at: src/lib.gob:"), "got:\n{u_out}");

    // Leading-`_` private item is hidden from lookup, search, and list.
    let priv_q = run_gob(&proj.dir, &["query", "_zxqvpriv"]);
    assert_eq!(priv_q.status.code(), Some(1));
    assert!(
        String::from_utf8(priv_q.stdout)
            .unwrap()
            .contains("_zxqvpriv: not found")
    );

    let priv_s = run_gob(&proj.dir, &["query", "--search", "_zxqvpriv"]);
    assert_eq!(priv_s.status.code(), Some(1));
    assert!(
        String::from_utf8(priv_s.stdout)
            .unwrap()
            .contains("(0 hits)")
    );

    let list = run_gob(&proj.dir, &["query", "--list"]);
    assert!(list.status.success());
    let l_out = String::from_utf8(list.stdout).unwrap();
    assert!(
        !l_out.contains("_zxqvpriv"),
        "private item leaked into --list:\n{l_out}"
    );

    // Multi-symbol cross-query: project item + built-in trait + built-in type.
    let cross = run_gob(&proj.dir, &["query", "add_pair", "Parse", "Vec"]);
    assert!(
        cross.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&cross.stderr)
    );
    let c_out = String::from_utf8(cross.stdout).unwrap();
    assert!(c_out.contains("myapp::add_pair"));
    assert!(c_out.contains("trait Parse  (builtin, closed)"));
    assert!(c_out.contains("Vec"));
    assert_eq!(c_out.matches("\n---\n").count(), 2);
}

#[test]
fn query_project_first_stdlib_only_module_shadow_and_collision() {
    let proj = TempProject::new("precedence");
    proj.write("gob.toml", "[package]\nname = \"demo\"\n");
    proj.write(
    "src/math.gob",
    "//! Project math shadow.\n\n/// Project `println` shadows prelude.\nfn println(msg: String) -> String { msg }\n\n/// Project PI shadow.\nconst PI: f64 = 3.0;\n",
  );
    proj.write(
        "src/alpha.gob",
        "/// Collision A.\nfn collide() -> i64 { 1 }\n",
    );
    proj.write(
        "src/beta.gob",
        "/// Collision B.\nfn collide() -> i64 { 2 }\n",
    );

    // Unqualified `println` hits project; `std::io::println` reaches stdlib; `--stdlib-only` hits prelude.
    let p_hit = run_gob(&proj.dir, &["query", "println"]);
    assert!(p_hit.status.success());
    assert!(
        String::from_utf8(p_hit.stdout)
            .unwrap()
            .contains("demo::math::println")
    );

    let s_fqn = run_gob(&proj.dir, &["query", "std::io::println"]);
    assert!(s_fqn.status.success());
    assert!(
        String::from_utf8(s_fqn.stdout)
            .unwrap()
            .contains("std::io::println")
    );

    let s_only = run_gob(&proj.dir, &["query", "--stdlib-only", "println"]);
    assert!(s_only.status.success());
    let so_out = String::from_utf8(s_only.stdout).unwrap();
    assert!(so_out.contains("std::io::println"), "got:\n{so_out}");
    assert!(!so_out.contains("origin: project"), "got:\n{so_out}");

    // Project short module `math` beats `std::math`; `std::math` still hits stdlib.
    let m_proj = run_gob(&proj.dir, &["query", "math"]);
    assert!(m_proj.status.success());
    assert!(
        String::from_utf8(m_proj.stdout)
            .unwrap()
            .contains("module demo::math  (project)")
    );

    let m_std = run_gob(&proj.dir, &["query", "std::math"]);
    assert!(m_std.status.success());
    assert!(
        String::from_utf8(m_std.stdout)
            .unwrap()
            .contains("module std::math\n")
    );

    // Two project modules colliding return `ambiguous` with exit 1 and sorted FQNs + locations.
    let amb = run_gob(&proj.dir, &["query", "collide"]);
    assert_eq!(amb.status.code(), Some(1));
    let a_out = String::from_utf8(amb.stdout).unwrap();
    assert!(
        a_out.contains("collide: ambiguous (2 matches)"),
        "got:\n{a_out}"
    );
    let idx_a = a_out.find("demo::alpha::collide").expect("missing alpha");
    let idx_b = a_out.find("demo::beta::collide").expect("missing beta");
    assert!(idx_a < idx_b, "expected sorted order:\n{a_out}");
    assert!(
        a_out.contains("src/alpha.gob:") && a_out.contains("src/beta.gob:"),
        "got:\n{a_out}"
    );
}

#[test]
fn query_project_broken_files_malformed_toml_and_duplicate_root() {
    // 1. Broken syntax + disallowed `builtin fn` warn on stderr (text) / JSON `warnings` (empty stderr).
    let broken = TempProject::new("broken");
    broken.write("gob.toml", "[package]\nname = \"brk\"\n");
    broken.write("src/good.gob", "/// Good fn.\nfn ok_fn() -> i64 { 7 }\n");
    broken.write("src/bad_syntax.gob", "fn broken( { {\n");
    broken.write("src/bad_builtin.gob", "builtin fn nope() -> i64;\n");

    let txt = run_gob(&broken.dir, &["query", "ok_fn", "Parse"]);
    assert!(
        txt.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&txt.stderr)
    );
    let stderr = String::from_utf8(txt.stderr).unwrap();
    assert!(
        stderr.contains("warning: src/bad_syntax.gob:"),
        "stderr={stderr}"
    );
    assert!(
        stderr.contains("warning: src/bad_builtin.gob:"),
        "stderr={stderr}"
    );
    let stdout = String::from_utf8(txt.stdout).unwrap();
    assert!(
        !stdout.contains("warning:"),
        "warning leaked into stdout:\n{stdout}"
    );
    assert!(stdout.contains("brk::good::ok_fn"));
    assert!(stdout.contains("trait Parse  (builtin, closed)"));

    let js = run_gob(&broken.dir, &["query", "--json", "ok_fn"]);
    assert!(js.status.success());
    assert!(
        js.stderr.is_empty(),
        "expected empty stderr in --json mode, got: {}",
        String::from_utf8_lossy(&js.stderr)
    );
    let jv: serde_json::Value = serde_json::from_slice(&js.stdout).expect("valid JSON");
    let warnings = jv["warnings"].as_array().expect("warnings array");
    assert!(
        warnings
            .iter()
            .any(|w| w["file"] == "src/bad_syntax.gob" && w["message"].is_string())
    );
    assert!(
        warnings
            .iter()
            .any(|w| w["file"] == "src/bad_builtin.gob" && w["message"].is_string())
    );
    assert_eq!(jv["results"][0]["origin"], "project");

    // 2. Malformed gob.toml warns and falls back cleanly to stdlib-only.
    let bad_toml = TempProject::new("bad_toml");
    bad_toml.write("gob.toml", "[package]\nname = 123\n");
    bad_toml.write(
        "src/lib.gob",
        "/// Should not load.\nfn fallback_skip() -> i64 { 0 }\n",
    );
    let bt = run_gob(&bad_toml.dir, &["query", "Parse"]);
    assert!(bt.status.success());
    assert!(
        String::from_utf8(bt.stderr)
            .unwrap()
            .contains("warning: gob.toml:")
    );
    assert!(
        String::from_utf8(bt.stdout)
            .unwrap()
            .contains("trait Parse  (builtin, closed)")
    );

    // 3. Duplicate `<pkg>` root modules (`src/main.gob` + `src/lib.gob`).
    let dup_root = TempProject::new("dup_root");
    dup_root.write("gob.toml", "[package]\nname = \"dual\"\n");
    dup_root.write(
        "src/lib.gob",
        "/// Only lib.\nfn lib_item() -> i64 { 1 }\n\n/// Both.\nfn both() -> i64 { 1 }\n",
    );
    dup_root.write(
        "src/main.gob",
        "/// Only main.\nfn main_item() -> i64 { 2 }\n\n/// Both.\nfn both() -> i64 { 2 }\n",
    );

    let uniq = run_gob(
        &dup_root.dir,
        &["query", "dual::lib_item", "dual::main_item"],
    );
    assert!(uniq.status.success());
    assert!(String::from_utf8(uniq.stderr).unwrap().contains("warning:"));
    let u_out = String::from_utf8(uniq.stdout).unwrap();
    assert!(
        u_out.contains("src/lib.gob:") && u_out.contains("src/main.gob:"),
        "got:\n{u_out}"
    );

    let col = run_gob(&dup_root.dir, &["query", "dual::both"]);
    assert_eq!(col.status.code(), Some(1));
    let c_out = String::from_utf8(col.stdout).unwrap();
    assert!(
        c_out.contains("dual::both: ambiguous (2 matches)"),
        "got:\n{c_out}"
    );
    assert!(
        c_out.contains("src/lib.gob:") && c_out.contains("src/main.gob:"),
        "got:\n{c_out}"
    );
}

#[test]
fn query_project_list_search_and_json_modes() {
    let proj = TempProject::new("modes");
    proj.write("gob.toml", "[package]\nname = \"mproj\"\n");
    proj.write(
    "src/math.gob",
    "/// Project PI constant.\nconst PI: f64 = 3.0;\n\n/// Unique project widget.\nfn zxqwidget99() -> i64 { 1 }\n",
  );

    let (root, files) = gobln::gobln_doc::load_stdlib_sources(None).expect("load bundled libs");
    let stdlib = gobln::gobln_doc::extract_stdlib(&root, &files).expect("extract stdlib");
    let expected_stdlib_tsv = gobln::gobln_doc::render_list(&stdlib);
    let expected_stdlib_count = expected_stdlib_tsv.lines().count();
    assert!(
        expected_stdlib_count >= 400,
        "unexpected stdlib list shrink: {expected_stdlib_count}"
    );

    // `--stdlib-only --list` inside a project matches bundled library TSV byte-for-byte.
    let std_list = Command::new(gob_binary())
        .args(["query", "--stdlib-only", "--list"])
        .env_remove(GOB_STDLIB_DIR_ENV)
        .current_dir(&proj.dir)
        .output()
        .expect("run gob query --stdlib-only --list");
    assert!(std_list.status.success());
    assert!(std_list.stderr.is_empty());
    let sl_out = String::from_utf8(std_list.stdout).unwrap();
    assert_eq!(sl_out, expected_stdlib_tsv);
    assert_eq!(sl_out.lines().count(), expected_stdlib_count);

    // Default `--list` inside a project prepends 7-column `project` rows before stdlib/builtin rows.
    let full_list = Command::new(gob_binary())
        .args(["query", "--list"])
        .env_remove(GOB_STDLIB_DIR_ENV)
        .current_dir(&proj.dir)
        .output()
        .expect("run gob query --list");
    assert!(full_list.status.success());
    assert!(full_list.stderr.is_empty());
    let fl_out = String::from_utf8(full_list.stdout).unwrap();
    let fl_lines: Vec<&str> = fl_out.lines().collect();
    assert_eq!(
        fl_lines.len(),
        expected_stdlib_count + 2,
        "expected 2 project + {expected_stdlib_count} stdlib rows:\n{fl_out}"
    );
    assert!(
        fl_lines.iter().all(|l| l.matches('\t').count() == 6),
        "every TSV row must have 7 columns"
    );
    assert!(fl_lines[0].starts_with("project\t"));
    assert!(fl_lines[1].starts_with("project\t"));

    // `--list --json` inside a project includes project entries and omits `warnings` when clean.
    let list_json = run_gob(&proj.dir, &["query", "--list", "--json"]);
    assert!(list_json.status.success());
    let lj: serde_json::Value = serde_json::from_slice(&list_json.stdout).expect("valid JSON");
    assert_eq!(lj["schema_version"], 1);
    assert_eq!(lj["mode"], "list");
    assert!(lj.get("warnings").is_none());
    let l_results = lj["results"].as_array().unwrap();
    assert_eq!(l_results.len(), expected_stdlib_count + 2);
    assert_eq!(l_results[0]["origin"], "project");

    // `--search` finds project items, ranks project before stdlib on tie, and tags `[project]` / `"origin": "project"`.
    let s_pi = run_gob(&proj.dir, &["query", "--search", "PI", "--json"]);
    assert!(s_pi.status.success());
    let sp: serde_json::Value = serde_json::from_slice(&s_pi.stdout).expect("valid JSON");
    assert!(sp.get("warnings").is_none());
    let hits = sp["results"].as_array().unwrap();
    let pi_hits: Vec<&serde_json::Value> = hits
        .iter()
        .filter(|h| h["fqn"].as_str().is_some_and(|f| f.ends_with("::PI")))
        .collect();
    assert!(
        pi_hits.len() >= 2,
        "expected project and stdlib PI hits: {hits:?}"
    );
    assert_eq!(pi_hits[0]["fqn"], "mproj::math::PI");
    assert_eq!(pi_hits[0]["origin"], "project");
    assert!(
        pi_hits[1].get("origin").is_none(),
        "non-project search hits keep stdlib JSON shape"
    );

    let s_txt = run_gob(&proj.dir, &["query", "--search", "zxqwidget99"]);
    assert!(s_txt.status.success());
    assert!(
        String::from_utf8(s_txt.stdout)
            .unwrap()
            .contains("[project]")
    );

    // `--stdlib-only --search` excludes project items.
    let s_only = run_gob(
        &proj.dir,
        &["query", "--stdlib-only", "--search", "zxqwidget99"],
    );
    assert_eq!(s_only.status.code(), Some(1));
    assert!(
        String::from_utf8(s_only.stdout)
            .unwrap()
            .contains("(0 hits)")
    );
}
