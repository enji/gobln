use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// User-facing AI docs scaffolded as `doc/ai/gobln-<name>.md`.
const AI_DOCS: [&str; 5] = [
    "cautions",
    "language",
    "stdlib",
    "idioms",
    "coding-standard",
];

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let status = Command::new("cargo")
            .args([
                "build",
                "--offline",
                "-p",
                "gobln-runtime",
                "-p",
                "gobln-cli",
            ])
            .current_dir(workspace_root())
            .status()
            .expect("failed to build gobln-runtime and gobln-cli");
        assert!(status.success(), "building gobln-cli failed");
        workspace_root().join("target/debug/gob")
    })
}

fn fresh_temp_dir(label: &str) -> PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "gobln_scaffold_{label}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn extract_fenced_gobln_blocks(md: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut in_block = false;
    let mut cur = String::new();
    for line in md.lines() {
        if !in_block {
            let trimmed = line.trim();
            if trimmed == "```gobln" || trimmed == "```gob" {
                in_block = true;
                cur.clear();
            }
        } else if line.trim() == "```" {
            in_block = false;
            blocks.push(std::mem::take(&mut cur));
        } else {
            cur.push_str(line);
            cur.push('\n');
        }
    }
    blocks
}

#[test]
fn e2e_gob_new_scaffolding_check_build_and_run_wasi_and_native() {
    let root = fresh_temp_dir("new");
    let proj_dir = root.join("hello_gob");
    let gob = gob_binary();

    // 1. `gob new <path>`
    let out = Command::new(gob)
        .args(["new", proj_dir.to_str().unwrap()])
        .output()
        .expect("run gob new");
    assert!(
        out.status.success(),
        "gob new failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Verify all scaffolded files exist with expected contents.
    let manifest = fs::read_to_string(proj_dir.join("gob.toml")).expect("gob.toml");
    assert!(manifest.contains("[package]"));
    assert!(manifest.contains("name = \"hello_gob\""));
    assert!(manifest.contains("version = \"0.1.0\""));
    assert!(manifest.contains("edition = \"2026\""));

    let gitignore = fs::read_to_string(proj_dir.join(".gitignore")).expect(".gitignore");
    assert!(gitignore.contains("target"));

    let main_gob = fs::read_to_string(proj_dir.join("src/main.gob")).expect("src/main.gob");
    assert!(main_gob.contains("Hello, gobln!"));

    let agents_md = fs::read_to_string(proj_dir.join("AGENTS.md")).expect("AGENTS.md");
    assert!(agents_md.starts_with("# Project AI Agent Guidelines"));
    assert_eq!(
        fs::read_to_string(proj_dir.join("CLAUDE.md"))
            .expect("CLAUDE.md")
            .trim(),
        "@AGENTS.md"
    );
    for doc in AI_DOCS {
        assert!(
            proj_dir.join(format!("doc/ai/gobln-{doc}.md")).is_file(),
            "missing doc/ai/gobln-{doc}.md"
        );
    }

    // 2. Reject `gob new` on an existing non-empty directory.
    let dup = Command::new(gob)
        .args(["new", proj_dir.to_str().unwrap()])
        .output()
        .expect("run duplicate gob new");
    assert!(
        !dup.status.success(),
        "gob new must fail on non-empty existing directory"
    );

    // 3. `gob check` and `gob run` (no file argument!) from project root AND `src/` subdir on both targets.
    for workdir in [proj_dir.as_path(), proj_dir.join("src").as_path()] {
        let chk = Command::new(gob)
            .arg("check")
            .current_dir(workdir)
            .output()
            .expect("run gob check");
        assert!(
            chk.status.success(),
            "gob check failed in {}:\nstderr={}",
            workdir.display(),
            String::from_utf8_lossy(&chk.stderr)
        );
    }

    for target in ["wasi", "native"] {
        let run = Command::new(gob)
            .args(["run", "--target", target, "--no-cache"])
            .current_dir(&proj_dir)
            .output()
            .expect("run gob run");
        assert_eq!(
            run.status.code(),
            Some(0),
            "gob run --target {target} failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "Hello, gobln!");

        let bld = Command::new(gob)
            .args(["build", "--target", target])
            .current_dir(&proj_dir)
            .output()
            .expect("run gob build");
        assert!(
            bld.status.success(),
            "gob build --target {target} failed:\nstderr={}",
            String::from_utf8_lossy(&bld.stderr)
        );
    }
    assert!(proj_dir.join("target/hello_gob.wasm").is_file());
    assert!(proj_dir.join("target/hello_gob").is_file());

    // 4. `gob new <path> --name <custom>`
    let custom_dir = root.join("dir_with_custom_name");
    let custom = Command::new(gob)
        .args([
            "new",
            custom_dir.to_str().unwrap(),
            "--name",
            "my-custom_pkg",
        ])
        .output()
        .expect("run gob new --name");
    assert!(custom.status.success());
    let custom_toml = fs::read_to_string(custom_dir.join("gob.toml")).expect("custom gob.toml");
    assert!(custom_toml.contains("name = \"my-custom_pkg\""));

    // 5. Reject invalid package name.
    let bad_dir = root.join("bad_pkg_dir");
    let bad = Command::new(gob)
        .args(["new", bad_dir.to_str().unwrap(), "--name", "123-bad"])
        .output()
        .expect("run bad gob new");
    assert!(!bad.status.success(), "invalid package name must fail");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn e2e_gob_init_non_destructive_and_force() {
    let root = fresh_temp_dir("init");
    let proj_dir = root.join("existing_proj");
    fs::create_dir_all(proj_dir.join("src")).unwrap();

    let custom_main = r#"fn main() with(Console) {
  Console::println("custom-main-preserved");
}
"#;
    fs::write(proj_dir.join("src/main.gob"), custom_main).unwrap();

    let gob = gob_binary();

    // 1. Initial `gob init` creates missing manifest + AI docs while preserving `src/main.gob`.
    let init1 = Command::new(gob)
        .arg("init")
        .current_dir(&proj_dir)
        .output()
        .expect("run gob init");
    assert!(
        init1.status.success(),
        "gob init failed:\nstderr={}",
        String::from_utf8_lossy(&init1.stderr)
    );
    assert_eq!(
        fs::read_to_string(proj_dir.join("src/main.gob")).unwrap(),
        custom_main
    );
    assert!(
        fs::read_to_string(proj_dir.join("gob.toml"))
            .unwrap()
            .contains("name = \"existing_proj\"")
    );
    assert!(proj_dir.join("AGENTS.md").is_file());
    assert!(proj_dir.join("CLAUDE.md").is_file());
    for doc in AI_DOCS {
        assert!(
            proj_dir.join(format!("doc/ai/gobln-{doc}.md")).is_file(),
            "missing doc/ai/gobln-{doc}.md"
        );
    }

    let run = Command::new(gob)
        .args(["run", "--no-cache"])
        .current_dir(&proj_dir)
        .output()
        .expect("run gob run");
    assert!(run.status.success());
    assert_eq!(
        String::from_utf8_lossy(&run.stdout).trim(),
        "custom-main-preserved"
    );

    // 2. Duplicate `gob init` without `--force` MUST fail.
    fs::write(proj_dir.join("AGENTS.md"), "stale-agents-doc\n").unwrap();
    let init2 = Command::new(gob)
        .arg("init")
        .current_dir(&proj_dir)
        .output()
        .expect("run duplicate gob init");
    assert!(
        !init2.status.success(),
        "duplicate gob init without --force must fail"
    );
    assert_eq!(
        fs::read_to_string(proj_dir.join("AGENTS.md")).unwrap(),
        "stale-agents-doc\n"
    );

    // 3. `gob init --name renamed_app --force` overwrites `gob.toml` + AI docs, NEVER overwrites `src/main.gob`.
    let init3 = Command::new(gob)
        .args(["init", "--name", "renamed_app", "--force"])
        .current_dir(&proj_dir)
        .output()
        .expect("run gob init --force");
    assert!(
        init3.status.success(),
        "gob init --force failed:\nstderr={}",
        String::from_utf8_lossy(&init3.stderr)
    );
    assert_eq!(
        fs::read_to_string(proj_dir.join("src/main.gob")).unwrap(),
        custom_main
    );
    assert!(
        fs::read_to_string(proj_dir.join("gob.toml"))
            .unwrap()
            .contains("name = \"renamed_app\"")
    );
    assert!(
        fs::read_to_string(proj_dir.join("AGENTS.md"))
            .unwrap()
            .starts_with("# Project AI Agent Guidelines")
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn e2e_ai_docs_code_blocks_compile_and_scope_separation() {
    let ws = workspace_root();

    // 1. Scope banner in root AGENTS.md
    let root_agents = fs::read_to_string(ws.join("AGENTS.md")).expect("root AGENTS.md");
    assert_eq!(
        root_agents.lines().next().unwrap_or(""),
        "> Scope: Internal compiler and runtime development in Rust. Do NOT apply these Rust rules to `.gob` source files."
    );

    // 2. `examples/AGENTS.md` stays synced with `templates/project/AGENTS.md`
    let template_agents =
        fs::read_to_string(ws.join("templates/project/AGENTS.md")).expect("template AGENTS.md");
    let examples_agents =
        fs::read_to_string(ws.join("examples/AGENTS.md")).expect("examples/AGENTS.md");
    assert_eq!(
        examples_agents, template_agents,
        "examples/AGENTS.md must match templates/project/AGENTS.md"
    );

    // 3. Root `llms.txt` indexes ONLY user-facing template AI docs
    let llms = fs::read_to_string(ws.join("llms.txt")).expect("llms.txt");
    assert!(
        llms.contains("templates/project/AGENTS.md"),
        "llms.txt must reference templates/project/AGENTS.md"
    );
    for doc in AI_DOCS {
        let expected_path = format!("templates/project/doc/ai/gobln-{doc}.md");
        assert!(
            llms.contains(&expected_path),
            "llms.txt must reference {expected_path}"
        );
    }
    assert!(
        !llms.contains("crates/"),
        "llms.txt must not expose internal Rust compiler crates"
    );

    // 4. Extract every fenced `.gob` / `gobln` code block from `idioms.md` and `language.md` and verify `gob check` passes!
    let gob = gob_binary();
    let tmp = fresh_temp_dir("ai_docs_check");

    for rel in [
        "templates/project/doc/ai/gobln-idioms.md",
        "templates/project/doc/ai/gobln-language.md",
    ] {
        let md = fs::read_to_string(ws.join(rel))
            .unwrap_or_else(|e| panic!("failed to read {rel}: {e}"));
        let blocks = extract_fenced_gobln_blocks(&md);
        assert!(
            !blocks.is_empty(),
            "{rel} must contain at least one compilable ```gobln block"
        );

        for (idx, code) in blocks.iter().enumerate() {
            let file = tmp.join(format!(
                "{}_{idx}.gob",
                Path::new(rel).file_stem().unwrap().to_str().unwrap()
            ));
            fs::write(&file, code).unwrap();
            let out = Command::new(gob)
                .args(["check", file.to_str().unwrap()])
                .output()
                .expect("run gob check on doc block");
            assert!(
                out.status.success(),
                "AI doc block #{idx} in `{rel}` failed `gob check`!\n--- CODE ---\n{code}\n--- STDERR ---\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    let _ = fs::remove_dir_all(&tmp);
}
