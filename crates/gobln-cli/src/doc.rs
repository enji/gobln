use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::UNIX_EPOCH;

use clap::ValueEnum;
use gobln_doc::{
  DEFAULT_AI_MD_OUTPUT, DEFAULT_MD_OUTPUT_DIR, DocTest, SourceFile, Stdlib, check_stdlib, compare_generated,
  extract_doctests, extract_stdlib, load_stdlib_sources, render_ai_markdown, render_list, render_md_outputs,
};
use gobln_syntax::Diagnostic;
use gobln_syntax::diagnostic::E0607_DOCTEST_FAILED;

use crate::config::Target;
use crate::runner::{WasiCapturedRunner, compile_cached, source_cache_key};
use crate::{ErrorFormat, print_diagnostics};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum DocFormat {
  /// Compact AI reference (signatures + first-line summaries; marks Prelude items).
  #[value(name = "ai-md")]
  AiMd,
  /// Full human-readable Markdown pages (one per stdlib module + `index.md`).
  #[value(name = "md")]
  Md,
  /// Deterministic single-line TSV symbol table (`origin\tkind\tmodule\tname\tsignature\tlocation\tsummary`).
  #[value(name = "list")]
  List,
}

pub struct DocArgs {
  pub format: Option<DocFormat>,
  pub output: Option<PathBuf>,
  pub stdlib_dir: Option<PathBuf>,
  pub check: bool,
  pub test: bool,
  pub skip_doctests: bool,
  pub error_format: ErrorFormat,
}

pub fn run_doc_command(args: DocArgs) -> ExitCode {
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
      DocFormat::List => {
        if let Some(out_path) = &args.output {
          check_single_file(out_path, &render_list(&stdlib), &mut diags);
        }
      }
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
    DocFormat::List => {
      let content = render_list(&stdlib);
      match args.output {
        Some(out_path) => {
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
        }
        None => print!("{content}"),
      }
    }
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

fn execute_doctests(stdlib: &Stdlib, doctests: &[DocTest], cache_dir: Option<&Path>) -> Vec<Diagnostic> {
  if doctests.is_empty() {
    return Vec::new();
  }
  let runner = match WasiCapturedRunner::new() {
    Ok(r) => r,
    Err(err) => {
      return vec![
        stdlib
          .diag(
            E0607_DOCTEST_FAILED,
            format!("failed to initialize Wasmtime runner for doctests: {err}"),
            &stdlib.root,
            gobln_syntax::Span::new(0, 0),
            "doctest:init",
          )
          .with_hint("Ensure Wasmtime can initialize in this environment."),
      ];
    }
  };

  let run_one = |dt: &DocTest| -> Option<Diagnostic> {
    let virtual_file = format!("{}#{}[{}]", dt.file, dt.item, dt.index);
    match compile_cached(&virtual_file, &dt.program, Target::Wasi, cache_dir) {
      Err(compile_diags) => {
        let first = compile_diags
          .first()
          .map(|d| format!("[{}] {}", d.error_code, d.message))
          .unwrap_or_else(|| "compilation failed".to_string());
        Some(
          stdlib
            .diag(
              E0607_DOCTEST_FAILED,
              format!("doctest #{} for `{}` failed to compile: {first}", dt.index, dt.item),
              &dt.file,
              dt.span,
              &format!("doctest:{}:{}", dt.item, dt.index),
            )
            .with_hint("Fix the ` ```gobln ` example inside this `///` comment so it typechecks cleanly."),
        )
      }
      Ok(wasm) => {
        let cwasm_path = cache_dir.map(|d| d.join(format!("{}.cwasm", source_cache_key(Target::Wasi, &dt.program))));
        match runner.run_captured_cached(&wasm, cwasm_path.as_deref()) {
          Ok(0) => None,
          Ok(code) => Some(
            stdlib
              .diag(
                E0607_DOCTEST_FAILED,
                format!("doctest #{} for `{}` exited with non-zero status {code}", dt.index, dt.item),
                &dt.file,
                dt.span,
                &format!("doctest:{}:{}", dt.item, dt.index),
              )
              .with_hint("Ensure the doctest completes cleanly with exit code 0."),
          ),
          Err(err) => Some(
            stdlib
              .diag(
                E0607_DOCTEST_FAILED,
                format!("doctest #{} for `{}` trapped at runtime: {err}", dt.index, dt.item),
                &dt.file,
                dt.span,
                &format!("doctest:{}:{}", dt.item, dt.index),
              )
              .with_hint("Fix the assertion or runtime error in this ` ```gobln ` example."),
          ),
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
        scope.spawn(|| {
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
      })
      .collect();
    handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
  });
  indexed_diags.sort_by_key(|(idx, _)| *idx);
  indexed_diags.into_iter().map(|(_, d)| d).collect()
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
