use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use gobln_doc::project::{ProjectExtractOptions, extract_project};
use gobln_doc::query::{
    QueryOutcome, corpus_list_rows, format_query_text, format_search_text, project_list_rows,
    resolve_corpus_queries, search_corpus,
};
use gobln_doc::{DocCorpus, ProjectDocWarning, extract_stdlib, load_stdlib_sources, render_list};
use serde_json::{Value, json};

use crate::config::{find_gob_toml, parse_gob_toml};
use crate::{ErrorFormat, print_diagnostics};

pub struct QueryArgs {
    pub symbols: Vec<String>,
    pub full: bool,
    pub json: bool,
    pub search: Option<String>,
    pub limit: Option<usize>,
    pub list: bool,
    pub stdlib_dir: Option<PathBuf>,
    pub stdlib_only: bool,
}

fn load_corpus(args: &QueryArgs, stdlib: gobln_doc::Stdlib) -> (DocCorpus, Vec<ProjectDocWarning>) {
    if args.stdlib_only {
        return (DocCorpus::from_stdlib(stdlib), Vec::new());
    }
    let Ok(cwd) = std::env::current_dir() else {
        return (DocCorpus::from_stdlib(stdlib), Vec::new());
    };
    let Some(toml_path) = find_gob_toml(&cwd) else {
        return (DocCorpus::from_stdlib(stdlib), Vec::new());
    };
    let Some(root) = toml_path.parent() else {
        return (DocCorpus::from_stdlib(stdlib), Vec::new());
    };
    let content = match fs::read_to_string(&toml_path) {
        Ok(s) => s,
        Err(err) => {
            return (
                DocCorpus::from_stdlib(stdlib),
                vec![ProjectDocWarning {
                    file: "gob.toml".to_string(),
                    message: format!("failed to read manifest: {err}"),
                }],
            );
        }
    };
    let cfg = match parse_gob_toml(&content) {
        Ok(c) => c,
        Err(err) => {
            return (
                DocCorpus::from_stdlib(stdlib),
                vec![ProjectDocWarning {
                    file: "gob.toml".to_string(),
                    message: format!("failed to parse manifest: {err}"),
                }],
            );
        }
    };
    let pkg_name = cfg
        .package
        .name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| {
            root.file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("project")
                .to_string()
        });
    let project = extract_project(root, &pkg_name, ProjectExtractOptions::default());
    let warnings = project.warnings.clone();
    (DocCorpus::with_project(stdlib, project), warnings)
}

fn warnings_json(warnings: &[ProjectDocWarning]) -> Value {
    Value::Array(
        warnings
            .iter()
            .map(|w| json!({ "file": w.file, "message": w.message }))
            .collect(),
    )
}

fn emit_text_warnings(warnings: &[ProjectDocWarning]) {
    for w in warnings {
        eprintln!("warning: {}: {}", w.file, w.message);
    }
}

pub fn run_query_command(args: QueryArgs) -> ExitCode {
    // Argument validation (exit code 2 on invalid or conflicting flags).
    let has_symbols = !args.symbols.is_empty();
    let has_search = args.search.is_some();

    if args.list {
        if has_symbols || has_search || args.limit.is_some() || args.full {
            eprintln!(
                "error: `--list` cannot be combined with symbols, `--search`, `--limit`, or `--full`"
            );
            return ExitCode::from(2);
        }
    } else if has_search {
        if has_symbols {
            eprintln!("error: `--search` cannot be combined with positional symbol arguments");
            return ExitCode::from(2);
        }
        if args.full {
            eprintln!("error: `--full` cannot be combined with `--search`");
            return ExitCode::from(2);
        }
        if args.limit == Some(0) {
            eprintln!("error: `--limit` must be >= 1");
            return ExitCode::from(2);
        }
    } else {
        if args.limit.is_some() {
            eprintln!("error: `--limit` requires `--search`");
            return ExitCode::from(2);
        }
        if !has_symbols {
            eprintln!("error: provide one or more symbols, `--search <TERMS>`, or `--list`");
            return ExitCode::from(2);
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
            print_diagnostics(
                &diags,
                if args.json {
                    ErrorFormat::Json
                } else {
                    ErrorFormat::Human
                },
            );
            return ExitCode::FAILURE;
        }
    };

    let (corpus, warnings) = load_corpus(&args, stdlib);
    if !args.json {
        emit_text_warnings(&warnings);
    }

    if args.list {
        if args.json {
            let rows = corpus_list_rows(&corpus);
            let results: Vec<Value> = rows
                .into_iter()
                .map(|r| {
                    json!({
                      "origin": r.origin,
                      "kind": r.kind,
                      "module": r.module,
                      "name": r.name,
                      "signature": r.signature,
                      "location": r.location,
                      "summary": r.summary,
                    })
                })
                .collect();
            let mut payload = json!({
              "schema_version": 1,
              "mode": "list",
              "results": results,
            });
            if !warnings.is_empty() {
                payload
                    .as_object_mut()
                    .unwrap()
                    .insert("warnings".into(), warnings_json(&warnings));
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            );
        } else {
            if let Some(proj) = &corpus.project {
                for r in project_list_rows(proj) {
                    println!(
                        "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                        r.origin, r.kind, r.module, r.name, r.signature, r.location, r.summary
                    );
                }
            }
            // Render canonical 7-column stdlib/builtin TSV unchanged via `gobln_doc::render_list`.
            print!("{}", render_list(&corpus.stdlib));
        }
        return ExitCode::SUCCESS;
    }

    if let Some(terms) = args.search {
        let limit = args.limit.unwrap_or(8);
        let report = search_corpus(&corpus, &terms, limit);
        let ok = report.total > 0;
        if args.json {
            let results: Vec<Value> = report
                .results
                .iter()
                .map(|h| {
                    let mut obj = json!({
                      "fqn": h.fqn,
                      "kind": h.kind,
                      "signature": h.signature,
                      "location": h.location,
                      "summary": h.summary,
                      "score": h.score,
                    });
                    if h.origin == "project" {
                        obj.as_object_mut()
                            .unwrap()
                            .insert("origin".into(), json!("project"));
                    }
                    obj
                })
                .collect();
            let mut payload = json!({
              "schema_version": 1,
              "mode": "search",
              "query": report.query,
              "total": report.total,
              "results": results,
            });
            if !warnings.is_empty() {
                payload
                    .as_object_mut()
                    .unwrap()
                    .insert("warnings".into(), warnings_json(&warnings));
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).unwrap_or_default()
            );
        } else {
            print!("{}", format_search_text(&report));
        }
        return if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    let entries = resolve_corpus_queries(&corpus, &args.symbols, args.full);
    let all_ok = entries
        .iter()
        .all(|e| matches!(e.result, QueryOutcome::Ok(_)));
    if args.json {
        let results: Vec<Value> = entries
      .iter()
      .map(|e| match &e.result {
        QueryOutcome::Ok(it) => {
          let mut obj = json!({
            "status": "ok",
            "input": e.input,
            "origin": it.origin,
            "kind": it.kind,
            "module": it.module,
            "name": it.name,
            "fqn": it.fqn,
            "signature": it.signature,
            "display_decl": it.display_decl,
            "prelude": it.prelude,
            "dot_call": it.dot_call,
            "receiver": it.receiver,
            "location": it.location,
            "summary": it.summary,
            "notes": it.notes,
            "examples": it.examples,
            "truncated_examples": it.truncated_examples,
          });
          let map = obj.as_object_mut().unwrap();
          if !it.syntax.is_empty() {
            map.insert("syntax".into(), json!(it.syntax));
          }
          if let Some(tr) = &it.traits {
            map.insert("traits".into(), json!(tr));
          }
          if !it.members.is_empty() {
            let ms: Vec<Value> = it
              .members
              .iter()
              .map(|m| json!({ "name": m.name, "signature": m.signature, "summary": m.summary }))
              .collect();
            map.insert("members".into(), Value::Array(ms));
          }
          if !it.methods.is_empty() {
            let ms: Vec<Value> = it
              .methods
              .iter()
              .map(|m| json!({ "name": m.name, "signature": m.signature, "summary": m.summary }))
              .collect();
            map.insert("methods".into(), Value::Array(ms));
          }
          if !it.adl_methods.is_empty() {
            let ms: Vec<Value> = it
              .adl_methods
              .iter()
              .map(|m| json!({ "name": m.name, "fqn": m.fqn, "signature": m.signature, "summary": m.summary }))
              .collect();
            map.insert("adl_methods".into(), Value::Array(ms));
          }
          obj
        }
        QueryOutcome::NotFound { suggestions } => {
          let sg: Vec<Value> = suggestions
            .iter()
            .map(|s| json!({ "fqn": s.fqn, "kind": s.kind, "signature": s.signature, "summary": s.summary }))
            .collect();
          json!({
            "status": "not_found",
            "input": e.input,
            "suggestions": sg,
          })
        }
        QueryOutcome::Ambiguous { candidates } => {
          let cs: Vec<Value> = candidates
            .iter()
            .map(|c| {
              let mut obj = json!({ "fqn": c.fqn, "kind": c.kind, "signature": c.signature, "summary": c.summary });
              if let Some(loc) = &c.location {
                obj.as_object_mut().unwrap().insert("location".into(), json!(loc));
              }
              obj
            })
            .collect();
          json!({
            "status": "ambiguous",
            "input": e.input,
            "candidates": cs,
          })
        }
      })
      .collect();
        let mut payload = json!({
          "schema_version": 1,
          "mode": "query",
          "full": args.full,
          "results": results,
        });
        if !warnings.is_empty() {
            payload
                .as_object_mut()
                .unwrap()
                .insert("warnings".into(), warnings_json(&warnings));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
    } else {
        print!("{}", format_query_text(&entries, args.full));
    }
    if all_ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
