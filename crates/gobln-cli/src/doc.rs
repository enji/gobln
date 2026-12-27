use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::UNIX_EPOCH;

use clap::ValueEnum;
use gobln_doc::html::{HtmlOptions, render_html_site};
use gobln_doc::project::{ProjectExtractOptions, extract_project};
use gobln_doc::{
  DEFAULT_AI_MD_OUTPUT, DEFAULT_MD_OUTPUT_DIR, DocCorpus, DocTest, ProjectDocs, SourceFile, Stdlib, check_stdlib,
  compare_generated, extract_doctests, extract_project_doctests, extract_stdlib, load_stdlib_sources,
  render_ai_markdown, render_md_outputs,
};
use gobln_syntax::diagnostic::E0607_DOCTEST_FAILED;
use gobln_syntax::{Diagnostic, LineIndex};

use crate::config::{Target, find_gob_toml, parse_gob_toml};
use crate::runner::{WasiCapturedRunner, compile_cached, source_cache_key};
use crate::{ErrorFormat, print_diagnostics};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum DocFormat {
  /// Offline `file://`-safe HTML documentation site (`target/doc/` by default).
  #[value(name = "html")]
  Html,
  /// Compact AI reference (signatures + first-line summaries; marks Prelude items).
  #[value(name = "ai-md")]
  AiMd,
  /// Full human-readable Markdown pages (one per stdlib module + `index.md`).
  #[value(name = "md")]
  Md,
}

pub struct DocArgs {
  pub format: Option<DocFormat>,
  pub output: Option<PathBuf>,
  pub stdlib_dir: Option<PathBuf>,
  pub stdlib: bool,
  pub no_stdlib: bool,
  pub open: bool,
  pub check: bool,
  pub test: bool,
  pub skip_doctests: bool,
  pub error_format: ErrorFormat,
}

fn exit_usage(msg: &str) -> ExitCode {
  eprintln!("error: {msg}");
  ExitCode::from(2)
}

/// Builds the browser-launch command for `gob doc --open` (pure helper for testing).
fn build_open_command(path: &Path, browser_override: Option<&OsStr>) -> Command {
  if let Some(browser) = browser_override
    && !browser.is_empty()
  {
    let mut cmd = Command::new(browser);
    cmd.arg(path);
    return cmd;
  }
  #[cfg(target_os = "macos")]
  {
    let mut cmd = Command::new("open");
    cmd.arg(path);
    cmd
  }
  #[cfg(target_os = "windows")]
  {
    let mut cmd = Command::new("cmd");
    cmd.args(["/C", "start", ""]).arg(path);
    cmd
  }
  #[cfg(not(any(target_os = "macos", target_os = "windows")))]
  {
    let mut cmd = Command::new("xdg-open");
    cmd.arg(path);
    cmd
  }
}

fn run_html_mode(args: DocArgs) -> ExitCode {
  let cwd = match std::env::current_dir() {
    Ok(d) => d,
    Err(e) => {
      eprintln!("error: failed to determine current directory: {e}");
      return ExitCode::FAILURE;
    }
  };
  let found_toml = find_gob_toml(&cwd);

  if args.no_stdlib && found_toml.is_none() {
    return exit_usage("`--no-stdlib` requires a Gobln project with `gob.toml`.");
  }
  if found_toml.is_none() && !args.stdlib {
    eprintln!(
      "error: no `gob.toml` found in the current directory or its ancestors.\n\
       usage:\n  \
       gob doc --stdlib [-o <dir>]                  # build offline HTML docs for stdlib\n  \
       gob doc --format ai-md -o doc/ai/stdlib.md   # generate compact AI reference\n  \
       gob doc --format md [-o <dir>]               # generate per-module Markdown\n  \
       gob doc --check [--skip-doctests]            # verify stdlib docs and sync gates"
    );
    return ExitCode::from(2);
  }

  let (project, default_out) = if let Some(toml_path) = found_toml {
    let root = match toml_path.parent() {
      Some(p) => p.to_path_buf(),
      None => {
        eprintln!("error: invalid manifest path `{}`", toml_path.display());
        return ExitCode::FAILURE;
      }
    };
    let content = match fs::read_to_string(&toml_path) {
      Ok(s) => s,
      Err(e) => {
        eprintln!("error: failed to read `{}`: {e}", toml_path.display());
        return ExitCode::FAILURE;
      }
    };
    let cfg = match parse_gob_toml(&content) {
      Ok(c) => c,
      Err(e) => {
        eprintln!("error: failed to parse `{}`: {e}", toml_path.display());
        return ExitCode::FAILURE;
      }
    };
    let pkg_name = cfg
      .package
      .name
      .filter(|n| !n.trim().is_empty())
      .unwrap_or_else(|| {
        root
          .file_name()
          .and_then(|n| n.to_str())
          .filter(|s| !s.is_empty())
          .unwrap_or("project")
          .to_string()
      });
    let proj = extract_project(&root, &pkg_name, ProjectExtractOptions::default());
    for w in &proj.warnings {
      eprintln!("warning: {}: {}", w.file, w.message);
    }
    let out = root.join("target").join("doc");
    (Some(proj), out)
  } else {
    (None, PathBuf::from("target/doc"))
  };

  let stdlib = if args.no_stdlib {
    match extract_stdlib("stdlib", &[]) {
      Ok(s) => s,
      Err(diags) => {
        print_diagnostics(&diags, args.error_format);
        return ExitCode::FAILURE;
      }
    }
  } else {
    let (root_display, files) = match load_stdlib_sources(args.stdlib_dir.as_deref()) {
      Ok(res) => res,
      Err(e) => {
        eprintln!("error: {e}");
        return ExitCode::FAILURE;
      }
    };
    match extract_stdlib(&root_display, &files) {
      Ok(s) => s,
      Err(diags) => {
        print_diagnostics(&diags, args.error_format);
        return ExitCode::FAILURE;
      }
    }
  };

  let corpus = match project {
    Some(proj) => DocCorpus::with_project(stdlib, proj),
    None => DocCorpus::from_stdlib(stdlib),
  };
  let out_dir = args.output.unwrap_or(default_out);
  let options = HtmlOptions {
    include_stdlib: !args.no_stdlib,
  };
  match render_html_site(&corpus, &out_dir, options) {
    Ok(stats) => {
      println!(
        "Generated HTML docs: {}/index.html ({} project, {} stdlib modules)",
        out_dir.display(),
        stats.project_modules,
        stats.stdlib_modules
      );
      if args.open {
        let index_path = out_dir.join("index.html");
        let browser = std::env::var_os("BROWSER");
        let mut cmd = build_open_command(&index_path, browser.as_deref());
        if let Err(e) = cmd.spawn() {
          eprintln!("error: failed to open `{}`: {e}", index_path.display());
          return ExitCode::FAILURE;
        }
      }
      ExitCode::SUCCESS
    }
    Err(e) => {
      eprintln!("error: failed to write HTML docs to `{}`: {e}", out_dir.display());
      ExitCode::FAILURE
    }
  }
}

pub fn run_doc_command(args: DocArgs) -> ExitCode {
  // Validate mutually exclusive / mode-restricted flags before loading any sources.
  if args.stdlib && args.no_stdlib {
    return exit_usage("`--stdlib` and `--no-stdlib` cannot be combined.");
  }
  if args.skip_doctests && !args.check {
    return exit_usage("`--skip-doctests` requires `--check`.");
  }
  if args.open && (args.check || args.test || matches!(args.format, Some(DocFormat::AiMd | DocFormat::Md))) {
    return exit_usage("`--open` is only valid in HTML documentation mode.");
  }
  if args.no_stdlib && args.test {
    return exit_usage("`--no-stdlib` cannot be combined with `--test`.");
  }
  if (args.stdlib || args.no_stdlib) && (args.check || matches!(args.format, Some(DocFormat::AiMd | DocFormat::Md))) {
    return exit_usage("`--stdlib` and `--no-stdlib` are only valid in HTML documentation mode (or `--test --stdlib`).");
  }
  if (args.check || args.test) && args.format == Some(DocFormat::Html) {
    return exit_usage("`--format html` cannot be combined with `--check` or `--test`.");
  }

  let is_html_mode = args.format == Some(DocFormat::Html) || (args.format.is_none() && !args.check && !args.test);
  if is_html_mode {
    return run_html_mode(args);
  }

  // Inside a `gob.toml` project, `gob doc --test` runs project `src/` doctests unless `--stdlib` is given.
  if args.test && !args.check && !args.stdlib {
    if let Ok(cwd) = std::env::current_dir()
      && let Some(toml_path) = find_gob_toml(&cwd)
    {
      return run_project_doctests(&toml_path, args.stdlib_dir.as_deref(), args.error_format);
    }
  }

  let (root_display, files) = match load_stdlib_sources(args.stdlib_dir.as_deref()) {
    Ok(res) => res,
    Err(e) => {
      eprintln!("error: {e}");
      return ExitCode::FAILURE;
    }
  };
  let stdlib = match extract_stdlib(&root_display, &files) {
    Ok(s) => s,
    Err(diags) => {
      print_diagnostics(&diags, args.error_format);
      return ExitCode::FAILURE;
    }
  };
  let cache_dir = doctest_cache_dir(&files);

  if args.test && !args.check {
    return run_doctests_only(&stdlib, cache_dir.as_deref(), args.error_format);
  }

  let mut diags = check_stdlib(&stdlib);

  if args.check {
    // Gate 4: run every ` ```gobln ` doctest extracted from `///` comments.
    // Short-circuit when Gates 1–3 (`E0601`–`E0605`) already failed or `--skip-doctests` is set.
    let mut doctests_ran = 0usize;
    if !args.skip_doctests && diags.is_empty() {
      let doctests = extract_doctests(&stdlib);
      doctests_ran = doctests.len();
      diags.extend(execute_doctests(&stdlib, &doctests, cache_dir.as_deref()));
    }

    // Gate 5: compare generated outputs against files on disk without modifying anything.
    let explicit_format = args.format;
    let format = explicit_format.unwrap_or(DocFormat::AiMd);
    match format {
      DocFormat::AiMd => {
        let out_path = args.output.clone().unwrap_or_else(|| PathBuf::from(DEFAULT_AI_MD_OUTPUT));
        check_single_file(&out_path, &render_ai_markdown(&stdlib), &mut diags);

        // When invoked as plain `gob doc --check`, also verify `docs/api/stdlib/*.md` if that directory exists.
        if explicit_format.is_none() && args.output.is_none() {
          let md_dir = Path::new(DEFAULT_MD_OUTPUT_DIR);
          if md_dir.is_dir() {
            check_md_directory(md_dir, &stdlib, &mut diags);
          }
        }
      }
      DocFormat::Md => {
        let out_dir = args.output.clone().unwrap_or_else(|| PathBuf::from(DEFAULT_MD_OUTPUT_DIR));
        check_md_directory(&out_dir, &stdlib, &mut diags);
      }
      DocFormat::Html => unreachable!("validated before stdlib check"),
    }

    if !diags.is_empty() {
      print_diagnostics(&diags, args.error_format);
      return ExitCode::FAILURE;
    }
    if matches!(args.error_format, ErrorFormat::Human) {
      if args.skip_doctests {
        println!(
          "OK: {} stdlib modules, {} builtin stubs verified (doctests skipped)",
          stdlib.modules.len(),
          stdlib.stubs.len()
        );
      } else {
        println!(
          "OK: {} stdlib modules, {} builtin stubs, {} doctests verified",
          stdlib.modules.len(),
          stdlib.stubs.len(),
          doctests_ran
        );
      }
    }
    return ExitCode::SUCCESS;
  }

  // Generation mode: refuse to write output if stdlib doc/sync validation fails.
  if !diags.is_empty() {
    print_diagnostics(&diags, args.error_format);
    return ExitCode::FAILURE;
  }

  let format = args.format.unwrap_or(DocFormat::AiMd);
  match format {
    DocFormat::AiMd => {
      let out_path = args.output.unwrap_or_else(|| PathBuf::from(DEFAULT_AI_MD_OUTPUT));
      let content = render_ai_markdown(&stdlib);
      if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = fs::create_dir_all(parent)
      {
        eprintln!("failed to create `{}`: {e}", parent.display());
        return ExitCode::FAILURE;
      }
      if let Err(e) = fs::write(&out_path, content) {
        eprintln!("failed to write `{}`: {e}", out_path.display());
        return ExitCode::FAILURE;
      }
      println!("generated: {}", out_path.display());
    }
    DocFormat::Md => {
      let out_dir = args.output.unwrap_or_else(|| PathBuf::from(DEFAULT_MD_OUTPUT_DIR));
      if let Err(e) = fs::create_dir_all(&out_dir) {
        eprintln!("failed to create `{}`: {e}", out_dir.display());
        return ExitCode::FAILURE;
      }
      let pages = render_md_outputs(&stdlib);
      for (name, content) in &pages {
        let path = out_dir.join(name);
        if let Err(e) = fs::write(&path, content) {
          eprintln!("failed to write `{}`: {e}", path.display());
          return ExitCode::FAILURE;
        }
      }
      println!("generated: {} ({} files)", out_dir.display(), pages.len());
    }
    DocFormat::Html => unreachable!("dispatched before stdlib generation"),
  }
  ExitCode::SUCCESS
}

fn check_single_file(path: &Path, expected: &str, diags: &mut Vec<Diagnostic>) {
  let actual = fs::read_to_string(path).ok();
  if let Some(d) = compare_generated(&path.display().to_string(), expected, actual.as_deref()) {
    diags.push(d);
  }
}

fn check_md_directory(out_dir: &Path, stdlib: &Stdlib, diags: &mut Vec<Diagnostic>) {
  let pages = render_md_outputs(stdlib);
  for (name, expected) in pages {
    check_single_file(&out_dir.join(name), &expected, diags);
  }
}

/// Deterministic 128-bit FNV-1a fingerprint scoping doctest Wasm caching to:
/// compiler version + binary identity (size/mtime) + every loaded stdlib `(path, source)`.
fn doctest_cache_fingerprint(files: &[SourceFile]) -> String {
  const FNV_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
  const FNV_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
  let feed = |h: &mut u128, bytes: &[u8]| {
    for &b in bytes {
      *h ^= u128::from(b);
      *h = h.wrapping_mul(FNV_PRIME);
    }
    *h ^= 0xff;
    *h = h.wrapping_mul(FNV_PRIME);
  };

  let mut hash = FNV_OFFSET;
  feed(&mut hash, b"doctest-cache-v1");
  feed(&mut hash, env!("CARGO_PKG_VERSION").as_bytes());
  if let Ok(exe) = std::env::current_exe()
    && let Ok(meta) = fs::metadata(&exe)
  {
    feed(&mut hash, &meta.len().to_le_bytes());
    if let Ok(mtime) = meta.modified()
      && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
    {
      feed(&mut hash, &dur.as_nanos().to_le_bytes());
    }
  }
  for f in files {
    feed(&mut hash, f.path.as_bytes());
    feed(&mut hash, f.source.as_bytes());
  }
  format!("{hash:032x}")
}

fn doctest_cache_dir(files: &[SourceFile]) -> Option<PathBuf> {
  Some(std::env::temp_dir().join("gobln-doctest-cache").join(doctest_cache_fingerprint(files)))
}

/// Distinct 128-bit FNV-1a fingerprint for project doctests covering compiler identity,
/// package manifest, every sorted project source `(rel_path, source)`, and every stdlib source.
fn project_doctest_cache_fingerprint(
  pkg_name: &str,
  raw_toml: &str,
  project: &ProjectDocs,
  stdlib_files: &[SourceFile],
) -> String {
  const FNV_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
  const FNV_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
  let feed = |h: &mut u128, bytes: &[u8]| {
    for &b in bytes {
      *h ^= u128::from(b);
      *h = h.wrapping_mul(FNV_PRIME);
    }
    *h ^= 0xff;
    *h = h.wrapping_mul(FNV_PRIME);
  };

  let mut hash = FNV_OFFSET;
  feed(&mut hash, b"project-doctest-cache-v1");
  feed(&mut hash, env!("CARGO_PKG_VERSION").as_bytes());
  if let Ok(exe) = std::env::current_exe()
    && let Ok(meta) = fs::metadata(&exe)
  {
    feed(&mut hash, &meta.len().to_le_bytes());
    if let Ok(mtime) = meta.modified()
      && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
    {
      feed(&mut hash, &dur.as_nanos().to_le_bytes());
    }
  }
  feed(&mut hash, pkg_name.as_bytes());
  feed(&mut hash, raw_toml.as_bytes());
  for (rel_path, source) in project.sources() {
    feed(&mut hash, rel_path.as_bytes());
    feed(&mut hash, source.as_bytes());
  }
  for f in stdlib_files {
    feed(&mut hash, f.path.as_bytes());
    feed(&mut hash, f.source.as_bytes());
  }
  format!("{hash:032x}")
}

fn execute_doctests_with(
  doctests: &[DocTest],
  cache_dir: Option<&Path>,
  init_diag: impl Fn(String) -> Diagnostic,
  virtual_file_fn: impl Fn(&DocTest) -> String + Sync,
  make_diag: impl Fn(&DocTest, String, &'static str) -> Diagnostic + Sync,
) -> Vec<Diagnostic> {
  if doctests.is_empty() {
    return Vec::new();
  }
  let runner = match WasiCapturedRunner::new() {
    Ok(r) => r,
    Err(err) => {
      return vec![init_diag(format!("failed to initialize Wasmtime runner for doctests: {err}"))];
    }
  };

  let run_one = |dt: &DocTest| -> Option<Diagnostic> {
    let virtual_file = virtual_file_fn(dt);
    match compile_cached(&virtual_file, &dt.program, Target::Wasi, cache_dir) {
      Err(compile_diags) => {
        let first = compile_diags
          .first()
          .map(|d| format!("[{}] {}", d.error_code, d.message))
          .unwrap_or_else(|| "compilation failed".to_string());
        Some(make_diag(
          dt,
          format!("doctest #{} for `{}` failed to compile: {first}", dt.index, dt.item),
          "Fix the ` ```gobln ` example inside this `///` comment so it typechecks cleanly.",
        ))
      }
      Ok(wasm) => {
        let cwasm_path = cache_dir.map(|d| d.join(format!("{}.cwasm", source_cache_key(Target::Wasi, &dt.program))));
        match runner.run_captured_cached(&wasm, cwasm_path.as_deref()) {
          Ok(0) => None,
          Ok(code) => Some(make_diag(
            dt,
            format!("doctest #{} for `{}` exited with non-zero status {code}", dt.index, dt.item),
            "Ensure the doctest completes cleanly with exit code 0.",
          )),
          Err(err) => Some(make_diag(
            dt,
            format!("doctest #{} for `{}` trapped at runtime: {err}", dt.index, dt.item),
            "Fix the assertion or runtime error in this ` ```gobln ` example.",
          )),
        }
      }
    }
  };

  let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(doctests.len());
  if workers <= 1 {
    return doctests.iter().filter_map(run_one).collect();
  }
  let next_idx = std::sync::atomic::AtomicUsize::new(0);
  let mut indexed_diags: Vec<(usize, Diagnostic)> = std::thread::scope(|scope| {
    let handles: Vec<_> = (0..workers)
      .map(|_| {
        std::thread::Builder::new()
          .stack_size(8 * 1024 * 1024)
          .spawn_scoped(scope, || {
            let mut local = Vec::new();
            loop {
              let idx = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
              if idx >= doctests.len() {
                break;
              }
              if let Some(d) = run_one(&doctests[idx]) {
                local.push((idx, d));
              }
            }
            local
          })
          .expect("spawn doctest worker thread")
      })
      .collect();
    handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
  });
  indexed_diags.sort_by_key(|(idx, _)| *idx);
  indexed_diags.into_iter().map(|(_, d)| d).collect()
}

fn execute_doctests(stdlib: &Stdlib, doctests: &[DocTest], cache_dir: Option<&Path>) -> Vec<Diagnostic> {
  execute_doctests_with(
    doctests,
    cache_dir,
    |msg| {
      stdlib
        .diag(E0607_DOCTEST_FAILED, msg, &stdlib.root, gobln_syntax::Span::new(0, 0), "doctest:init")
        .with_hint("Ensure Wasmtime can initialize in this environment.")
    },
    |dt| format!("{}#{}[{}]", dt.file, dt.item, dt.index),
    |dt, msg, hint| {
      stdlib
        .diag(E0607_DOCTEST_FAILED, msg, &dt.file, dt.span, &format!("doctest:{}:{}", dt.item, dt.index))
        .with_hint(hint)
    },
  )
}

fn run_project_doctests(toml_path: &Path, stdlib_dir: Option<&Path>, error_format: ErrorFormat) -> ExitCode {
  let Some(root) = toml_path.parent() else {
    eprintln!("error: invalid manifest path `{}`", toml_path.display());
    return ExitCode::FAILURE;
  };
  let raw_toml = match fs::read_to_string(toml_path) {
    Ok(s) => s,
    Err(e) => {
      eprintln!("error: failed to read `{}`: {e}", toml_path.display());
      return ExitCode::FAILURE;
    }
  };
  let cfg = match parse_gob_toml(&raw_toml) {
    Ok(c) => c,
    Err(e) => {
      eprintln!("error: failed to parse `{}`: {e}", toml_path.display());
      return ExitCode::FAILURE;
    }
  };
  let pkg_name = cfg
    .package
    .name
    .filter(|n| !n.trim().is_empty())
    .unwrap_or_else(|| {
      root
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("project")
        .to_string()
    });
  let proj = extract_project(root, &pkg_name, ProjectExtractOptions::default());
  for w in &proj.warnings {
    eprintln!("warning: {}: {}", w.file, w.message);
  }
  let doctests = extract_project_doctests(&proj);
  if doctests.is_empty() {
    match error_format {
      ErrorFormat::Json => {
        let report = serde_json::json!({ "passed": 0, "failed": 0, "total": 0 });
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
      }
      ErrorFormat::Human => {
        println!("OK: 0 project doctests verified");
      }
    }
    return ExitCode::SUCCESS;
  }

  let (_root_display, stdlib_files) = match load_stdlib_sources(stdlib_dir) {
    Ok(res) => res,
    Err(e) => {
      eprintln!("error: {e}");
      return ExitCode::FAILURE;
    }
  };
  let fp = project_doctest_cache_fingerprint(&pkg_name, &raw_toml, &proj, &stdlib_files);
  let cache_dir = std::env::temp_dir().join("gobln-doctest-cache").join(fp);
  let empty_li = LineIndex::new("");
  let diags = execute_doctests_with(
    &doctests,
    Some(&cache_dir),
    |msg| {
      Diagnostic::new(E0607_DOCTEST_FAILED, msg, "gob.toml", gobln_syntax::Span::new(0, 0), &empty_li, "doctest:init")
        .with_hint("Ensure Wasmtime can initialize in this environment.")
    },
    |dt| root.join(format!("{}#{}[{}]", dt.file, dt.item, dt.index)).to_string_lossy().into_owned(),
    |dt, msg, hint| {
      let li = proj.sources().get(&dt.file).map(|s| LineIndex::new(s));
      let idx_ref = li.as_ref().unwrap_or(&empty_li);
      Diagnostic::new(
        E0607_DOCTEST_FAILED,
        msg,
        &dt.file,
        dt.span,
        idx_ref,
        &format!("doctest:{}:{}", dt.item, dt.index),
      )
      .with_hint(hint)
    },
  );
  let failed = diags.len();
  let passed = doctests.len().saturating_sub(failed);
  if !diags.is_empty() {
    print_diagnostics(&diags, error_format);
  }
  match error_format {
    ErrorFormat::Json => {
      if diags.is_empty() {
        let report = serde_json::json!({
          "passed": passed,
          "failed": failed,
          "total": doctests.len(),
        });
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
      }
    }
    ErrorFormat::Human => {
      println!("doctest result: {passed} passed; {failed} failed");
    }
  }
  if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn run_doctests_only(stdlib: &Stdlib, cache_dir: Option<&Path>, error_format: ErrorFormat) -> ExitCode {
  let doctests = extract_doctests(stdlib);
  let diags = execute_doctests(stdlib, &doctests, cache_dir);
  let failed = diags.len();
  let passed = doctests.len().saturating_sub(failed);

  if !diags.is_empty() {
    print_diagnostics(&diags, error_format);
  }
  match error_format {
    ErrorFormat::Json => {
      if diags.is_empty() {
        let report = serde_json::json!({
          "passed": passed,
          "failed": failed,
          "total": doctests.len(),
        });
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
      }
    }
    ErrorFormat::Human => {
      println!("doctest result: {passed} passed; {failed} failed");
    }
  }

  if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn build_open_command_honors_browser_override_and_os_default() {
    let target = Path::new("/tmp/doc/index.html");
    let custom = build_open_command(target, Some(OsStr::new("my-browser")));
    assert_eq!(custom.get_program(), OsStr::new("my-browser"));
    let custom_args: Vec<_> = custom.get_args().collect();
    assert_eq!(custom_args, vec![target.as_os_str()]);

    let empty = build_open_command(target, Some(OsStr::new("")));
    let def = build_open_command(target, None);
    assert_eq!(empty.get_program(), def.get_program());
    #[cfg(target_os = "macos")]
    assert_eq!(def.get_program(), OsStr::new("open"));
    #[cfg(target_os = "windows")]
    assert_eq!(def.get_program(), OsStr::new("cmd"));
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    assert_eq!(def.get_program(), OsStr::new("xdg-open"));
  }

  #[test]
  fn doctest_cache_fingerprint_changes_on_stdlib_mutation() {
    let f1 = vec![SourceFile::new("stdlib/demo.gob", "demo.gob", "fn a() -> i64 { 1 }")];
    let f2 = vec![SourceFile::new("stdlib/demo.gob", "demo.gob", "fn a() -> i64 { 2 }")];
    assert_eq!(doctest_cache_fingerprint(&f1), doctest_cache_fingerprint(&f1));
    assert_ne!(doctest_cache_fingerprint(&f1), doctest_cache_fingerprint(&f2));
  }

  #[test]
  fn wasi_captured_runner_isolates_repeated_invocations() {
    let runner = WasiCapturedRunner::new().expect("create runner");
    let ok_wasm = compile_cached("ok.gob", "fn main() with(Console) { println(\"hi\"); }", Target::Wasi, None)
      .expect("compile ok");
    let fail_wasm = compile_cached("fail.gob", "fn main() { assert(false); }", Target::Wasi, None)
      .expect("compile fail");
    assert_eq!(runner.run_captured(&ok_wasm).expect("run ok 1"), 0);
    assert!(runner.run_captured(&fail_wasm).is_err());
    assert_eq!(runner.run_captured(&ok_wasm).expect("run ok 2"), 0);
  }
}
