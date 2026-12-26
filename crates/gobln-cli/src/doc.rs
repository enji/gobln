use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::ValueEnum;
use gobln_doc::{
  DEFAULT_AI_MD_OUTPUT, DEFAULT_MD_OUTPUT_DIR, DocTest, Stdlib, check_stdlib, compare_generated, extract_doctests,
  extract_stdlib, load_stdlib_sources, render_ai_markdown, render_list, render_md_outputs,
};
use gobln_syntax::Diagnostic;
use gobln_syntax::diagnostic::E0607_DOCTEST_FAILED;

use crate::config::Target;
use crate::runner::{compile_cached, run_wasi_wasm_captured};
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

  if args.test && !args.check {
    return run_doctests_only(&stdlib, args.error_format);
  }

  let mut diags = check_stdlib(&stdlib);

  if args.check {
    // Gate 4: run every ` ```gobln ` doctest extracted from `///` comments.
    let doctests = extract_doctests(&stdlib);
    diags.extend(execute_doctests(&stdlib, &doctests));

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
      println!(
        "OK: {} stdlib modules, {} builtin stubs, {} doctests verified",
        stdlib.modules.len(),
        stdlib.stubs.len(),
        doctests.len()
      );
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

fn execute_doctests(stdlib: &Stdlib, doctests: &[DocTest]) -> Vec<Diagnostic> {
  let mut diags = Vec::new();
  for dt in doctests {
    let virtual_file = format!("{}#{}[{}]", dt.file, dt.item, dt.index);
    match compile_cached(&virtual_file, &dt.program, Target::Wasi, None) {
      Err(compile_diags) => {
        let first = compile_diags
          .first()
          .map(|d| format!("[{}] {}", d.error_code, d.message))
          .unwrap_or_else(|| "compilation failed".to_string());
        diags.push(
          stdlib
            .diag(
              E0607_DOCTEST_FAILED,
              format!("doctest #{} for `{}` failed to compile: {first}", dt.index, dt.item),
              &dt.file,
              dt.span,
              &format!("doctest:{}:{}", dt.item, dt.index),
            )
            .with_hint("Fix the ` ```gobln ` example inside this `///` comment so it typechecks cleanly."),
        );
      }
      Ok(wasm) => match run_wasi_wasm_captured(&wasm) {
        Ok(0) => {}
        Ok(code) => {
          diags.push(
            stdlib
              .diag(
                E0607_DOCTEST_FAILED,
                format!("doctest #{} for `{}` exited with non-zero status {code}", dt.index, dt.item),
                &dt.file,
                dt.span,
                &format!("doctest:{}:{}", dt.item, dt.index),
              )
              .with_hint("Ensure the doctest completes cleanly with exit code 0."),
          );
        }
        Err(err) => {
          diags.push(
            stdlib
              .diag(
                E0607_DOCTEST_FAILED,
                format!("doctest #{} for `{}` trapped at runtime: {err}", dt.index, dt.item),
                &dt.file,
                dt.span,
                &format!("doctest:{}:{}", dt.item, dt.index),
              )
              .with_hint("Fix the assertion or runtime error in this ` ```gobln ` example."),
          );
        }
      },
    }
  }
  diags
}

fn run_doctests_only(stdlib: &Stdlib, error_format: ErrorFormat) -> ExitCode {
  let doctests = extract_doctests(stdlib);
  let diags = execute_doctests(stdlib, &doctests);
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
