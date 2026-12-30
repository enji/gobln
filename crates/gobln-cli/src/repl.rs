//! Minimal interactive REPL (`gob repl`) using a 3-layer virtual source buffer
//! (`preamble` / `items` / `bindings`), append-and-recompile via the existing
//! WASI pipeline (`runner::compile_cached` + `runner::run_wasi_wasm_with_args`),
//! delimiter-balanced multiline input, and atomic rollback on error.
//!
//! Note: in this MVP, previously accepted `bindings` are re-evaluated inside
//! `fn main()` on every subsequent turn.

use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln_syntax::diagnostic::{E0102_UNTERMINATED_STRING, E0303_UNSATISFIED_TRAIT_BOUND};
use gobln_syntax::lexer::Lexer;
use gobln_syntax::token::TokenKind;
use gobln_syntax::{Diagnostic, LineIndex, parse_source};
use gobln_typeck::check_program;
use gobln_typeck::typed_ast::TypedStmt;
use gobln_typeck::types::Ty;
use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;

use crate::config::Target;
use crate::query::{QueryArgs, run_query_command};
use crate::runner::{compile_cached, run_wasi_wasm_with_args};

static REPL_TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetTarget {
    All,
    Imports,
    Items,
    Bindings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetaCommand {
    Quit,
    Reset(String),
    Help,
    History,
    Type(String),
    Query(String),
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputKind {
    Empty,
    Meta(MetaCommand),
    Preamble,
    Item,
    Binding,
    /// Bare expression (evaluated and printed once; not persisted to `bindings`).
    Expr,
    /// Statement with trailing `;` (evaluated once; not persisted to `bindings`).
    Stmt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalOutcome {
    Empty,
    Ok,
    Quit,
}

#[derive(Debug)]
pub enum ReplError {
    Diagnostics(Vec<Diagnostic>),
    Runtime(String),
    Message(String),
}

impl ReplError {
    pub fn print(&self) {
        match self {
            Self::Diagnostics(diags) => {
                for d in diags {
                    eprint!("{}", d.format_human());
                }
            }
            Self::Runtime(msg) => eprintln!("runtime error: {msg}"),
            Self::Message(msg) => eprintln!("error: {msg}"),
        }
    }
}

pub struct ReplSession {
    preamble: Vec<String>,
    items: Vec<String>,
    bindings: Vec<String>,
    history: Vec<String>,
    temp_dir: PathBuf,
    eval_counter: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExprPlan {
    is_unit: bool,
    showable: bool,
    type_str: String,
}

impl ReplSession {
    pub fn new() -> io::Result<Self> {
        let id = REPL_TMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let temp_dir =
            std::env::temp_dir().join(format!("gobln_repl_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir)?;
        Ok(Self {
            preamble: Vec::new(),
            items: Vec::new(),
            bindings: Vec::new(),
            history: Vec::new(),
            temp_dir,
            eval_counter: 0,
        })
    }

    pub fn reset(&mut self) {
        self.preamble.clear();
        self.items.clear();
        self.bindings.clear();
        self.history.clear();
    }

    /// Clears all or one buffer layer, returning an optional dependency warning for stderr.
    /// Partial resets leave `:history` untouched as a session log; `All` clears everything.
    pub fn reset_target(&mut self, target: ResetTarget) -> Option<&'static str> {
        match target {
            ResetTarget::All => {
                self.reset();
                None
            }
            ResetTarget::Bindings => {
                self.bindings.clear();
                None
            }
            ResetTarget::Items => {
                self.items.clear();
                if !self.bindings.is_empty() {
                    Some("warning: cleared items; existing bindings may fail to compile")
                } else {
                    None
                }
            }
            ResetTarget::Imports => {
                self.preamble.clear();
                if !self.items.is_empty() || !self.bindings.is_empty() {
                    Some("warning: cleared imports; existing items/bindings may fail to compile")
                } else {
                    None
                }
            }
        }
    }

    #[cfg(test)]
    pub fn history(&self) -> &[String] {
        &self.history
    }

    /// Synthesizes the complete 3-layer virtual `.gob` source buffer.
    pub fn synthesize_source(
        preamble: &[String],
        items: &[String],
        bindings: &[String],
        current: Option<&str>,
    ) -> String {
        let mut src = String::new();
        for p in preamble {
            src.push_str(p);
            if !p.ends_with('\n') {
                src.push('\n');
            }
        }
        if !preamble.is_empty() && !items.is_empty() {
            src.push('\n');
        }
        for it in items {
            src.push_str(it);
            if !it.ends_with('\n') {
                src.push('\n');
            }
            src.push('\n');
        }
        if !preamble.is_empty() && items.is_empty() {
            src.push('\n');
        }
        src.push_str("fn main() with(Io, Sys) {\n");
        for b in bindings {
            for line in b.lines() {
                src.push_str("  ");
                src.push_str(line);
                src.push('\n');
            }
        }
        if let Some(cur) = current {
            for line in cur.lines() {
                src.push_str("  ");
                src.push_str(line);
                src.push('\n');
            }
        }
        src.push_str("}\n");
        src
    }

    fn compile_and_run(&mut self, source: &str) -> Result<(), ReplError> {
        self.eval_counter += 1;
        let path = self.temp_dir.join(format!("turn_{}.gob", self.eval_counter));
        let file_name = path.display().to_string();
        fs::write(&path, source)
            .map_err(|e| ReplError::Message(format!("failed to write temp source: {e}")))?;

        let wasm = compile_cached(&file_name, source, Target::Wasi, None)
            .map_err(ReplError::Diagnostics)?;
        let res = run_wasi_wasm_with_args(&wasm, &[file_name]);
        let _ = fs::remove_file(&path);
        match res {
            Ok(0) => Ok(()),
            Ok(code) => Err(ReplError::Runtime(format!("exited with status {code}"))),
            Err(e) => Err(ReplError::Runtime(format!("{e:#}"))),
        }
    }

    fn infer_expr_type(&self, expr_src: &str) -> Result<String, ReplError> {
        let trimmed = expr_src.trim().trim_end_matches(';').trim();
        if trimmed.is_empty() {
            return Err(ReplError::Message("usage: :type <expr>".to_string()));
        }
        Ok(self.check_expr_info(trimmed)?.1)
    }

    /// Type-checks `<expr>` once inside the provided candidate context, returning `(is_unit, display_type)`.
    fn check_expr_info_in(
        preamble: &[String],
        items: &[String],
        bindings: &[String],
        prefix_stmts: &[String],
        expr_src: &str,
    ) -> Result<(bool, String), ReplError> {
        let mut current = String::new();
        for s in prefix_stmts {
            current.push_str(s);
            current.push('\n');
        }
        current.push_str(&format!("let __repl_val = {expr_src};"));
        let source = Self::synthesize_source(preamble, items, bindings, Some(&current));
        let file_name = "<repl>";
        let ast = parse_source(file_name, &source).map_err(ReplError::Diagnostics)?;
        let typed = check_program(file_name, &source, &ast).map_err(ReplError::Diagnostics)?;
        let main_fn = typed
            .functions
            .iter()
            .find(|f| f.name == "main")
            .ok_or_else(|| ReplError::Message("internal error: missing REPL main".to_string()))?;
        for stmt in main_fn.body.stmts.iter().rev() {
            if let TypedStmt::Let { value, .. } = stmt {
                let is_unit = matches!(value.ty, Ty::Unit);
                let type_str = value.ty.display(&typed.structs, &typed.enums);
                return Ok((is_unit, type_str));
            }
        }
        Err(ReplError::Message(
            "could not determine expression type".to_string(),
        ))
    }

    fn check_expr_info(&self, expr_src: &str) -> Result<(bool, String), ReplError> {
        Self::check_expr_info_in(&self.preamble, &self.items, &self.bindings, &[], expr_src)
    }

    /// Plans how to evaluate and display a bare expression inside a candidate context:
    /// 1. `Unit` (`()`): execute silently.
    /// 2. `Show` implemented (`to_string(__repl_val)` type-checks): print via `to_string`.
    /// 3. `Show` unavailable (`E0303_UNSATISFIED_TRAIT_BOUND`): execute silently and print `<val: T>`.
    fn plan_expr_in(
        preamble: &[String],
        items: &[String],
        bindings: &[String],
        prefix_stmts: &[String],
        expr_src: &str,
    ) -> Result<ExprPlan, ReplError> {
        let (is_unit, type_str) =
            Self::check_expr_info_in(preamble, items, bindings, prefix_stmts, expr_src)?;
        if is_unit {
            return Ok(ExprPlan {
                is_unit: true,
                showable: false,
                type_str,
            });
        }
        let mut show_stmt = String::new();
        for s in prefix_stmts {
            show_stmt.push_str(s);
            show_stmt.push('\n');
        }
        show_stmt.push_str(&format!(
            "let __repl_val = {expr_src};\nprintln(to_string(__repl_val));"
        ));
        let show_src = Self::synthesize_source(preamble, items, bindings, Some(&show_stmt));
        let ast = parse_source("<repl>", &show_src).map_err(ReplError::Diagnostics)?;
        match check_program("<repl>", &show_src, &ast) {
            Ok(_) => Ok(ExprPlan {
                is_unit: false,
                showable: true,
                type_str,
            }),
            Err(diags)
                if !diags.is_empty()
                    && diags
                        .iter()
                        .all(|d| d.error_code == E0303_UNSATISFIED_TRAIT_BOUND) =>
            {
                Ok(ExprPlan {
                    is_unit: false,
                    showable: false,
                    type_str,
                })
            }
            Err(diags) => Err(ReplError::Diagnostics(diags)),
        }
    }

    #[cfg(test)]
    fn plan_expr(&self, expr_src: &str) -> Result<ExprPlan, ReplError> {
        Self::plan_expr_in(&self.preamble, &self.items, &self.bindings, &[], expr_src)
    }

    /// Evaluates a GHCi-style `:{ ... :}` block atomically:
    /// splits top-level chunks into candidate `preamble`, `items`, `bindings`, and `main` body,
    /// compiles and executes once, and commits all additions only on success.
    pub fn eval_explicit_block(&mut self, body: &str) -> Result<EvalOutcome, ReplError> {
        if body.trim().is_empty() {
            return Ok(EvalOutcome::Empty);
        }
        let chunks = split_explicit_block(body)?;
        if chunks.is_empty() {
            return Ok(EvalOutcome::Empty);
        }

        let mut cand_preamble = self.preamble.clone();
        let mut cand_items = self.items.clone();
        let mut cand_bindings = self.bindings.clone();
        let mut stmts: Vec<String> = Vec::new();
        let mut final_expr: Option<String> = None;
        let mut accepted_history: Vec<String> = Vec::new();

        for chunk in chunks {
            let trimmed = chunk.trim();
            match classify_input(trimmed) {
                InputKind::Empty => continue,
                InputKind::Meta(_) => {
                    return Err(ReplError::Message(
                        "meta-commands are not allowed inside `:{ ... :}` blocks".to_string(),
                    ));
                }
                InputKind::Preamble => {
                    if let Some(prev) = final_expr.take() {
                        stmts.push(format!("let __repl_tmp_{} = {prev};", stmts.len()));
                    }
                    cand_preamble.push(ensure_trailing_semi(trimmed));
                    accepted_history.push(trimmed.to_string());
                }
                InputKind::Item => {
                    if let Some(prev) = final_expr.take() {
                        stmts.push(format!("let __repl_tmp_{} = {prev};", stmts.len()));
                    }
                    cand_items.push(trimmed.to_string());
                    accepted_history.push(trimmed.to_string());
                }
                InputKind::Binding => {
                    if let Some(prev) = final_expr.take() {
                        stmts.push(format!("let __repl_tmp_{} = {prev};", stmts.len()));
                    }
                    cand_bindings.push(ensure_trailing_semi(trimmed));
                    accepted_history.push(trimmed.to_string());
                }
                InputKind::Stmt => {
                    if let Some(prev) = final_expr.take() {
                        stmts.push(format!("let __repl_tmp_{} = {prev};", stmts.len()));
                    }
                    stmts.push(ensure_trailing_semi(trimmed));
                    accepted_history.push(trimmed.to_string());
                }
                InputKind::Expr => {
                    if let Some(prev) = final_expr.take() {
                        stmts.push(format!("let __repl_tmp_{} = {prev};", stmts.len()));
                    }
                    final_expr = Some(trimmed.to_string());
                    accepted_history.push(trimmed.to_string());
                }
            }
        }

        if accepted_history.is_empty() {
            return Ok(EvalOutcome::Empty);
        }

        let plan_opt = if let Some(ref expr) = final_expr {
            Some(Self::plan_expr_in(
                &cand_preamble,
                &cand_items,
                &cand_bindings,
                &stmts,
                expr,
            )?)
        } else {
            None
        };

        let mut current_body = String::new();
        for s in &stmts {
            current_body.push_str(s);
            current_body.push('\n');
        }
        if let (Some(expr), Some(plan)) = (&final_expr, &plan_opt) {
            if plan.showable {
                current_body.push_str(&format!(
                    "let __repl_val = {expr};\nprintln(to_string(__repl_val));"
                ));
            } else {
                current_body.push_str(&format!("let __repl_val = {expr};"));
            }
        }

        let current_opt = (!current_body.trim().is_empty()).then_some(current_body.as_str());
        let src = Self::synthesize_source(&cand_preamble, &cand_items, &cand_bindings, current_opt);
        self.compile_and_run(&src)?;

        if let Some(plan) = plan_opt
            && !plan.is_unit
            && !plan.showable
        {
            println!("<val: {}>", plan.type_str);
        }

        self.preamble = cand_preamble;
        self.items = cand_items;
        self.bindings = cand_bindings;
        self.history.extend(accepted_history);
        Ok(EvalOutcome::Ok)
    }

    /// Evaluates one complete input block atomically.
    /// On any compile or runtime error, `preamble`, `items`, `bindings`, and `history` remain unchanged.
    pub fn eval(&mut self, input: &str) -> Result<EvalOutcome, ReplError> {
        let trimmed = input.trim();
        match classify_input(trimmed) {
            InputKind::Empty => Ok(EvalOutcome::Empty),
            InputKind::Meta(cmd) => self.handle_meta(cmd),
            InputKind::Preamble => {
                let entry = ensure_trailing_semi(trimmed);
                let mut cand = self.preamble.clone();
                cand.push(entry.clone());
                let src = Self::synthesize_source(&cand, &self.items, &self.bindings, None);
                self.compile_and_run(&src)?;
                self.preamble.push(entry);
                self.history.push(trimmed.to_string());
                Ok(EvalOutcome::Ok)
            }
            InputKind::Item => {
                let mut cand = self.items.clone();
                cand.push(trimmed.to_string());
                let src = Self::synthesize_source(&self.preamble, &cand, &self.bindings, None);
                self.compile_and_run(&src)?;
                self.items.push(trimmed.to_string());
                self.history.push(trimmed.to_string());
                Ok(EvalOutcome::Ok)
            }
            InputKind::Binding => {
                let entry = ensure_trailing_semi(trimmed);
                let mut cand = self.bindings.clone();
                cand.push(entry.clone());
                let src = Self::synthesize_source(&self.preamble, &self.items, &cand, None);
                self.compile_and_run(&src)?;
                self.bindings.push(entry);
                self.history.push(trimmed.to_string());
                Ok(EvalOutcome::Ok)
            }
            InputKind::Stmt => {
                let entry = ensure_trailing_semi(trimmed);
                let src = Self::synthesize_source(
                    &self.preamble,
                    &self.items,
                    &self.bindings,
                    Some(&entry),
                );
                self.compile_and_run(&src)?;
                self.history.push(trimmed.to_string());
                Ok(EvalOutcome::Ok)
            }
            InputKind::Expr => {
                let plan =
                    Self::plan_expr_in(&self.preamble, &self.items, &self.bindings, &[], trimmed)?;
                let current = if plan.showable {
                    format!("let __repl_val = {trimmed};\nprintln(to_string(__repl_val));")
                } else {
                    format!("let __repl_val = {trimmed};")
                };
                let src = Self::synthesize_source(
                    &self.preamble,
                    &self.items,
                    &self.bindings,
                    Some(&current),
                );
                self.compile_and_run(&src)?;
                if !plan.is_unit && !plan.showable {
                    println!("<val: {}>", plan.type_str);
                }
                self.history.push(trimmed.to_string());
                Ok(EvalOutcome::Ok)
            }
        }
    }

    fn handle_meta(&mut self, cmd: MetaCommand) -> Result<EvalOutcome, ReplError> {
        match cmd {
            MetaCommand::Quit => Ok(EvalOutcome::Quit),
            MetaCommand::Reset(raw) => {
                let target = parse_reset_target(&raw)?;
                if let Some(warn) = self.reset_target(target) {
                    eprintln!("{warn}");
                }
                Ok(EvalOutcome::Ok)
            }
            MetaCommand::Help => {
                println!(
                    "\
gob repl commands:
  :help, :h         Show this help message
  :history          List accepted entries with line numbers
  :reset [all|imports|items|bindings]
                    Clear all or one buffer layer (default: all)
  :type <expr>      Show the inferred type of <expr>
  :query <args...>  Run gob query in-process (alias :?)
  :{{ ... :}}         Explicit multiline block (multiple items/bindings or dot-call chains)
  :quit, :q         Exit the REPL (also Ctrl-D)

Note: In this MVP, previously accepted `let` bindings are re-evaluated on each turn."
                );
                Ok(EvalOutcome::Ok)
            }
            MetaCommand::History => {
                for (idx, entry) in self.history.iter().enumerate() {
                    println!("{}: {}", idx + 1, entry.replace('\n', "\n   "));
                }
                Ok(EvalOutcome::Ok)
            }
            MetaCommand::Type(expr) => {
                let ty = self.infer_expr_type(&expr)?;
                println!("{ty}");
                Ok(EvalOutcome::Ok)
            }
            MetaCommand::Query(raw) => {
                match parse_query_args(&raw)? {
                    Some(qargs) => {
                        // In-process read-only call: never mutates session state or `:history`.
                        let _ = run_query_command(qargs);
                    }
                    None => {
                        println!(
                            "usage: :query [OPTIONS] [SYMBOLS...]  (alias `:?`)\n  \
                             --full, --json, --search <TERMS>, --limit <N>, --list, --stdlib-dir <DIR>, --stdlib-only"
                        );
                    }
                }
                Ok(EvalOutcome::Ok)
            }
            MetaCommand::Unknown(raw) => Err(ReplError::Message(format!(
                "unknown REPL command `{raw}` (try `:help`)"
            ))),
        }
    }
}

impl Drop for ReplSession {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.temp_dir);
    }
}

fn split_query_tokens(raw: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut chars = raw.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        let mut tok = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() {
                break;
            }
            match c {
                '\'' => {
                    chars.next();
                    let mut closed = false;
                    for qc in chars.by_ref() {
                        if qc == '\'' {
                            closed = true;
                            break;
                        }
                        tok.push(qc);
                    }
                    if !closed {
                        return Err("unterminated single-quoted argument in `:query`".to_string());
                    }
                }
                '"' => {
                    chars.next();
                    let mut closed = false;
                    while let Some(qc) = chars.next() {
                        match qc {
                            '"' => {
                                closed = true;
                                break;
                            }
                            '\\' => {
                                if let Some(esc) = chars.next() {
                                    tok.push(esc);
                                } else {
                                    return Err(
                                        "unterminated escape sequence in `:query`".to_string()
                                    );
                                }
                            }
                            other => tok.push(other),
                        }
                    }
                    if !closed {
                        return Err("unterminated double-quoted argument in `:query`".to_string());
                    }
                }
                _ => {
                    chars.next();
                    tok.push(c);
                }
            }
        }
        tokens.push(tok);
    }
    Ok(tokens)
}

/// Parses arguments for `:query` / `:?` without invoking `std::process::exit`.
/// Returns `Ok(None)` when `-h` / `--help` is requested.
fn parse_query_args(raw: &str) -> Result<Option<QueryArgs>, ReplError> {
    let tokens = split_query_tokens(raw).map_err(ReplError::Message)?;
    let mut symbols = Vec::new();
    let mut full = false;
    let mut json = false;
    let mut search: Option<String> = None;
    let mut limit: Option<usize> = None;
    let mut list = false;
    let mut stdlib_dir: Option<PathBuf> = None;
    let mut stdlib_only = false;
    let mut after_double_dash = false;

    let mut i = 0usize;
    while i < tokens.len() {
        let tok = &tokens[i];
        if !after_double_dash {
            match tok.as_str() {
                "--" => {
                    after_double_dash = true;
                    i += 1;
                    continue;
                }
                "-h" | "--help" => return Ok(None),
                "--full" => {
                    full = true;
                    i += 1;
                    continue;
                }
                "--json" => {
                    json = true;
                    i += 1;
                    continue;
                }
                "--list" => {
                    list = true;
                    i += 1;
                    continue;
                }
                "--stdlib-only" => {
                    stdlib_only = true;
                    i += 1;
                    continue;
                }
                "--search" => {
                    i += 1;
                    let val = tokens.get(i).ok_or_else(|| {
                        ReplError::Message("`--search` requires a value".to_string())
                    })?;
                    search = Some(val.clone());
                    i += 1;
                    continue;
                }
                "--limit" => {
                    i += 1;
                    let val = tokens.get(i).ok_or_else(|| {
                        ReplError::Message("`--limit` requires a positive integer".to_string())
                    })?;
                    let parsed = val.parse::<usize>().map_err(|_| {
                        ReplError::Message(format!("invalid `--limit` value `{val}`"))
                    })?;
                    limit = Some(parsed);
                    i += 1;
                    continue;
                }
                "--stdlib-dir" => {
                    i += 1;
                    let val = tokens.get(i).ok_or_else(|| {
                        ReplError::Message("`--stdlib-dir` requires a path".to_string())
                    })?;
                    stdlib_dir = Some(PathBuf::from(val));
                    i += 1;
                    continue;
                }
                s if s.starts_with("--search=") => {
                    search = Some(s["--search=".len()..].to_string());
                    i += 1;
                    continue;
                }
                s if s.starts_with("--limit=") => {
                    let val = &s["--limit=".len()..];
                    let parsed = val.parse::<usize>().map_err(|_| {
                        ReplError::Message(format!("invalid `--limit` value `{val}`"))
                    })?;
                    limit = Some(parsed);
                    i += 1;
                    continue;
                }
                s if s.starts_with("--stdlib-dir=") => {
                    stdlib_dir = Some(PathBuf::from(&s["--stdlib-dir=".len()..]));
                    i += 1;
                    continue;
                }
                s if s.starts_with('-') && s.len() > 1 => {
                    return Err(ReplError::Message(format!(
                        "unknown `:query` flag `{s}` (try `:query --help`)"
                    )));
                }
                _ => {}
            }
        }
        symbols.push(tok.clone());
        i += 1;
    }

    Ok(Some(QueryArgs {
        symbols,
        full,
        json,
        search,
        limit,
        list,
        stdlib_dir,
        stdlib_only,
    }))
}

fn parse_reset_target(raw: &str) -> Result<ResetTarget, ReplError> {
    let mut parts = raw.split_ascii_whitespace();
    match (parts.next(), parts.next()) {
        (None, _) => Ok(ResetTarget::All),
        (Some("all"), None) => Ok(ResetTarget::All),
        (Some("imports"), None) => Ok(ResetTarget::Imports),
        (Some("items"), None) => Ok(ResetTarget::Items),
        (Some("bindings"), None) => Ok(ResetTarget::Bindings),
        _ => Err(ReplError::Message(
            "usage: :reset [all|imports|items|bindings]".to_string(),
        )),
    }
}

fn ensure_trailing_semi(s: &str) -> String {
    let trimmed = s.trim_end();
    if trimmed.ends_with(';') {
        trimmed.to_string()
    } else {
        format!("{trimmed};")
    }
}

pub fn classify_input(input: &str) -> InputKind {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return InputKind::Empty;
    }
    if trimmed.starts_with(':') {
        let (cmd, rest) = match trimmed.split_once(char::is_whitespace) {
            Some((c, r)) => (c, r.trim()),
            None => (trimmed, ""),
        };
        let meta = match cmd {
            ":quit" | ":q" => MetaCommand::Quit,
            ":reset" => MetaCommand::Reset(rest.to_string()),
            ":help" | ":h" => MetaCommand::Help,
            ":history" => MetaCommand::History,
            ":type" => MetaCommand::Type(rest.to_string()),
            ":query" | ":?" => MetaCommand::Query(rest.to_string()),
            other => MetaCommand::Unknown(other.to_string()),
        };
        return InputKind::Meta(meta);
    }

    let line_index = LineIndex::new(trimmed);
    let (tokens, _) = Lexer::new("<repl>", trimmed, &line_index).tokenize();
    let first_non_doc = tokens.iter().find(|t| {
        !matches!(
            t.kind,
            TokenKind::DocComment(_) | TokenKind::ModuleDocComment(_)
        )
    });
    let Some(first) = first_non_doc else {
        return InputKind::Empty;
    };

    match &first.kind {
        TokenKind::Eof => InputKind::Empty,
        TokenKind::Use => InputKind::Preamble,
        TokenKind::Fn
        | TokenKind::Type
        | TokenKind::Enum
        | TokenKind::Effect
        | TokenKind::Const
        | TokenKind::Mod
        | TokenKind::Impl
        | TokenKind::Extern
        | TokenKind::Test => InputKind::Item,
        TokenKind::LowerIdent(s) if s == "struct" => InputKind::Item,
        TokenKind::Let => InputKind::Binding,
        _ => {
            if trimmed.ends_with(';') {
                InputKind::Stmt
            } else {
                InputKind::Expr
            }
        }
    }
}

/// Returns the net open delimiter balance (`()`, `[]`, `{}`) for `src`, ignoring
/// delimiters inside strings and comments via the existing Gobln lexer.
/// Also returns `> 0` if a multiline string (`"""` / `r"""`) is still unterminated.
pub fn delimiter_balance(src: &str) -> i64 {
    let line_index = LineIndex::new(src);
    let (tokens, diags) = Lexer::new("<repl>", src, &line_index).tokenize();
    if diags.iter().any(|d| {
        d.error_code == E0102_UNTERMINATED_STRING
            && (d.message.contains("multi-line") || d.message.contains("\"\"\""))
    }) {
        return 1;
    }
    let mut balance = 0i64;
    for tok in &tokens {
        match tok.kind {
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => balance += 1,
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => balance -= 1,
            _ => {}
        }
    }
    balance.max(0)
}

pub fn run_repl_command() -> ExitCode {
    let mut session = match ReplSession::new() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: failed to initialize REPL session: {e}");
            return ExitCode::FAILURE;
        }
    };

    if io::stdin().is_terminal() {
        run_repl_tty(&mut session)
    } else {
        run_repl_piped(&mut session)
    }
}

/// Splits a `:{ ... :}` block body into top-level chunks at delimiter depth `0`.
/// Keeps `///` / `//!` doc comments attached to the following declaration and keeps
/// leading-`.` dot-call continuations attached to the preceding expression.
fn split_explicit_block(body: &str) -> Result<Vec<String>, ReplError> {
    if delimiter_balance(body) > 0 {
        return Err(ReplError::Message(
            "unclosed delimiter or multiline string inside `:{ ... :}` block".to_string(),
        ));
    }

    let line_index = LineIndex::new(body);
    let (tokens, diags) = Lexer::new("<repl>", body, &line_index).tokenize();
    // Reject meta-commands appearing at the start of a line inside `:{ ... :}`.
    if diags.is_empty() {
        let mut depth_check = 0usize;
        for (i, line) in body.lines().enumerate() {
            let trimmed = line.trim();
            if depth_check == 0 && trimmed.starts_with(':') {
                return Err(ReplError::Message(format!(
                    "line {}: meta-commands are not allowed inside `:{{ ... :}}` blocks",
                    i + 1
                )));
            }
            // Approximate depth only for lines that don't start with `:`.
            let li = LineIndex::new(line);
            let (ltoks, _) = Lexer::new("<repl>", line, &li).tokenize();
            for t in ltoks {
                match t.kind {
                    TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => {
                        depth_check += 1
                    }
                    TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                        depth_check = depth_check.saturating_sub(1)
                    }
                    _ => {}
                }
            }
        }
    }

    let mut chunks: Vec<String> = Vec::new();
    let mut depth = 0usize;
    let mut chunk_start: Option<usize> = None;
    let mut chunk_first_non_doc: Option<TokenKind> = None;

    let is_item_opener = |k: &TokenKind| {
        matches!(
            k,
            TokenKind::Fn
                | TokenKind::Enum
                | TokenKind::Effect
                | TokenKind::Mod
                | TokenKind::Impl
                | TokenKind::Extern
                | TokenKind::Test
        )
    };
    let is_chunk_opener = |k: &TokenKind| {
        matches!(
            k,
            TokenKind::Use
                | TokenKind::Let
                | TokenKind::Fn
                | TokenKind::Type
                | TokenKind::Enum
                | TokenKind::Effect
                | TokenKind::Const
                | TokenKind::Mod
                | TokenKind::Impl
                | TokenKind::Extern
                | TokenKind::Test
                | TokenKind::DocComment(_)
                | TokenKind::ModuleDocComment(_)
        )
    };
    let is_continuation_prev = |k: &TokenKind| {
        matches!(
            k,
            TokenKind::Eq
                | TokenKind::Arrow
                | TokenKind::Dot
                | TokenKind::ColonColon
                | TokenKind::Plus
                | TokenKind::Minus
                | TokenKind::Star
                | TokenKind::Slash
                | TokenKind::Percent
                | TokenKind::EqEq
                | TokenKind::BangEq
                | TokenKind::Lt
                | TokenKind::LtEq
                | TokenKind::Gt
                | TokenKind::GtEq
                | TokenKind::Amp
                | TokenKind::AmpAmp
                | TokenKind::Pipe
                | TokenKind::PipePipe
                | TokenKind::Caret
                | TokenKind::Shl
                | TokenKind::Shr
                | TokenKind::Else
                | TokenKind::If
                | TokenKind::Match
                | TokenKind::Handle
                | TokenKind::Return
                | TokenKind::Comma
                | TokenKind::With
                | TokenKind::Requires
                | TokenKind::Ensures
        )
    };
    let is_continuation_next = |k: &TokenKind| {
        matches!(
            k,
            TokenKind::Dot
                | TokenKind::Else
                | TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::Hole(None)
                | TokenKind::Plus
                | TokenKind::Minus
                | TokenKind::Star
                | TokenKind::Slash
                | TokenKind::Percent
                | TokenKind::EqEq
                | TokenKind::BangEq
                | TokenKind::Lt
                | TokenKind::LtEq
                | TokenKind::Gt
                | TokenKind::GtEq
                | TokenKind::Amp
                | TokenKind::AmpAmp
                | TokenKind::Pipe
                | TokenKind::PipePipe
                | TokenKind::Caret
                | TokenKind::Shl
                | TokenKind::Shr
        )
    };

    let mut prev_tok: Option<&gobln_syntax::token::Token> = None;
    for tok in &tokens {
        if tok.kind == TokenKind::Eof {
            break;
        }

        // Before accepting this token into the current chunk at depth 0, check if a new chunk starts.
        if depth == 0
            && let Some(cs) = chunk_start
            && let Some(pt) = prev_tok
        {
            let gap_has_nl = body[pt.span.end..tok.span.start].contains('\n');
            let prev_is_doc = matches!(
                pt.kind,
                TokenKind::DocComment(_) | TokenKind::ModuleDocComment(_)
            );
            if gap_has_nl
                && !prev_is_doc
                && !is_continuation_prev(&pt.kind)
                && !is_continuation_next(&tok.kind)
                && is_chunk_opener(&tok.kind)
            {
                let piece = body[cs..pt.span.end].trim();
                if !piece.is_empty() {
                    chunks.push(piece.to_string());
                }
                chunk_start = None;
                chunk_first_non_doc = None;
            }
        }

        if chunk_start.is_none() {
            chunk_start = Some(tok.span.start);
        }
        if chunk_first_non_doc.is_none()
            && !matches!(
                tok.kind,
                TokenKind::DocComment(_) | TokenKind::ModuleDocComment(_)
            )
        {
            chunk_first_non_doc = Some(tok.kind.clone());
        }

        match tok.kind {
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                depth = depth.saturating_sub(1);
                if depth == 0
                    && tok.kind == TokenKind::RBrace
                    && chunk_first_non_doc.as_ref().is_some_and(is_item_opener)
                    && let Some(cs) = chunk_start.take()
                {
                    let piece = body[cs..tok.span.end].trim();
                    if !piece.is_empty() {
                        chunks.push(piece.to_string());
                    }
                    chunk_first_non_doc = None;
                }
            }
            TokenKind::Semi if depth == 0 => {
                if let Some(cs) = chunk_start.take() {
                    let piece = body[cs..tok.span.end].trim();
                    if !piece.is_empty() {
                        chunks.push(piece.to_string());
                    }
                    chunk_first_non_doc = None;
                }
            }
            _ => {}
        }

        prev_tok = Some(tok);
    }

    if let (Some(cs), Some(pt)) = (chunk_start, prev_tok) {
        let piece = body[cs..pt.span.end].trim();
        if !piece.is_empty() {
            chunks.push(piece.to_string());
        }
    }

    Ok(chunks)
}

fn run_repl_tty(session: &mut ReplSession) -> ExitCode {
    let mut editor = match DefaultEditor::new() {
        Ok(ed) => ed,
        Err(e) => {
            eprintln!("error: failed to initialize line editor: {e}");
            return ExitCode::FAILURE;
        }
    };

    println!("gob repl (MVP) — type `:help` for commands, `:quit` or Ctrl-D to exit");
    let mut buf = String::new();
    let mut in_explicit_block = false;

    loop {
        let prompt = if in_explicit_block || !buf.is_empty() {
            "... "
        } else {
            "gob> "
        };
        let line = match editor.readline(prompt) {
            Ok(l) => l,
            Err(ReadlineError::Interrupted) => {
                if in_explicit_block || !buf.is_empty() {
                    buf.clear();
                    in_explicit_block = false;
                    eprintln!("^C (multiline input cleared)");
                }
                continue;
            }
            Err(ReadlineError::Eof) => {
                if in_explicit_block {
                    eprintln!("warning: unclosed `:{{` block discarded on EOF");
                }
                break;
            }
            Err(e) => {
                eprintln!("error: failed to read input: {e}");
                return ExitCode::FAILURE;
            }
        };

        if !in_explicit_block && buf.is_empty() && line.trim() == ":{" {
            in_explicit_block = true;
            continue;
        }

        if in_explicit_block {
            if line.trim() == ":}" {
                in_explicit_block = false;
                let body = std::mem::take(&mut buf);
                let _ = editor.add_history_entry(if body.is_empty() {
                    ":{\n:}".to_string()
                } else {
                    format!(":{{\n{body}:}}")
                });
                match session.eval_explicit_block(&body) {
                    Ok(EvalOutcome::Empty | EvalOutcome::Ok) => {
                        let _ = io::stdout().flush();
                    }
                    Ok(EvalOutcome::Quit) => break,
                    Err(err) => err.print(),
                }
                continue;
            }
            buf.push_str(&line);
            buf.push('\n');
            continue;
        }

        buf.push_str(&line);
        buf.push('\n');
        if delimiter_balance(&buf) > 0 {
            continue;
        }

        let input = std::mem::take(&mut buf);
        let trimmed = input.trim_end();
        if !trimmed.is_empty() {
            let _ = editor.add_history_entry(trimmed);
        }
        match session.eval(&input) {
            Ok(EvalOutcome::Quit) => break,
            Ok(EvalOutcome::Empty | EvalOutcome::Ok) => {
                let _ = io::stdout().flush();
            }
            Err(err) => {
                err.print();
            }
        }
    }

    ExitCode::SUCCESS
}

fn run_repl_piped(session: &mut ReplSession) -> ExitCode {
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut buf = String::new();
    let mut line = String::new();
    let mut in_explicit_block = false;

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => {
                if in_explicit_block {
                    eprintln!("warning: unclosed `:{{` block discarded on EOF");
                } else if !buf.trim().is_empty()
                    && let Err(err) = session.eval(&buf)
                {
                    err.print();
                }
                break;
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("error: failed to read stdin: {e}");
                return ExitCode::FAILURE;
            }
        }

        if !in_explicit_block && buf.is_empty() && line.trim() == ":{" {
            in_explicit_block = true;
            continue;
        }

        if in_explicit_block {
            if line.trim() == ":}" {
                in_explicit_block = false;
                let body = std::mem::take(&mut buf);
                match session.eval_explicit_block(&body) {
                    Ok(EvalOutcome::Empty | EvalOutcome::Ok) => {
                        let _ = io::stdout().flush();
                    }
                    Ok(EvalOutcome::Quit) => break,
                    Err(err) => err.print(),
                }
                continue;
            }
            buf.push_str(&line);
            continue;
        }

        buf.push_str(&line);
        if delimiter_balance(&buf) > 0 {
            continue;
        }

        let input = std::mem::take(&mut buf);
        match session.eval(&input) {
            Ok(EvalOutcome::Quit) => break,
            Ok(EvalOutcome::Empty | EvalOutcome::Ok) => {
                let _ = io::stdout().flush();
            }
            Err(err) => {
                err.print();
            }
        }
    }

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_meta_preamble_items_bindings_stmts_and_exprs() {
        assert_eq!(classify_input(""), InputKind::Empty);
        assert_eq!(classify_input("   // comment only"), InputKind::Empty);
        assert_eq!(classify_input(":quit"), InputKind::Meta(MetaCommand::Quit));
        assert_eq!(classify_input(":q"), InputKind::Meta(MetaCommand::Quit));
        assert_eq!(
            classify_input(":reset"),
            InputKind::Meta(MetaCommand::Reset(String::new()))
        );
        assert_eq!(
            classify_input(":reset bindings"),
            InputKind::Meta(MetaCommand::Reset("bindings".to_string()))
        );
        assert_eq!(classify_input(":help"), InputKind::Meta(MetaCommand::Help));
        assert_eq!(classify_input(":h"), InputKind::Meta(MetaCommand::Help));
        assert_eq!(classify_input(":history"), InputKind::Meta(MetaCommand::History));
        assert_eq!(
            classify_input(":type 1 + 2"),
            InputKind::Meta(MetaCommand::Type("1 + 2".to_string()))
        );
        assert_eq!(
            classify_input(":query Option Result"),
            InputKind::Meta(MetaCommand::Query("Option Result".to_string()))
        );
        assert_eq!(
            classify_input(":? --search \"map\""),
            InputKind::Meta(MetaCommand::Query("--search \"map\"".to_string()))
        );
        assert_eq!(
            classify_input(":query"),
            InputKind::Meta(MetaCommand::Query(String::new()))
        );
        assert_eq!(
            classify_input(":?"),
            InputKind::Meta(MetaCommand::Query(String::new()))
        );
        assert_eq!(
            classify_input(":bogus"),
            InputKind::Meta(MetaCommand::Unknown(":bogus".to_string()))
        );

        assert_eq!(classify_input("use std::math::gcd;"), InputKind::Preamble);
        assert_eq!(classify_input("fn add(a: i64, b: i64) -> i64 { a + b }"), InputKind::Item);
        assert_eq!(classify_input("/// Doc\nfn id(x: i64) -> i64 { x }"), InputKind::Item);
        assert_eq!(classify_input("type Point = (x: i64, y: i64);"), InputKind::Item);
        assert_eq!(classify_input("enum Color { Red, Blue }"), InputKind::Item);
        assert_eq!(classify_input("struct Foo { x: i64 }"), InputKind::Item);
        assert_eq!(classify_input("let x = 10;"), InputKind::Binding);
        assert_eq!(classify_input("let y = 20"), InputKind::Binding);
        assert_eq!(classify_input("x + 5"), InputKind::Expr);
        assert_eq!(classify_input("println(\"hi\");"), InputKind::Stmt);
    }

    #[test]
    fn tracks_delimiter_balance_ignoring_strings_and_comments() {
        assert_eq!(delimiter_balance("let x = 1;"), 0);
        assert_eq!(delimiter_balance("fn add(a: i64) -> i64 {"), 1);
        assert_eq!(delimiter_balance("fn add(a: i64) -> i64 {\n  a\n}"), 0);
        assert_eq!(delimiter_balance("let s = \"([{\"; // ((( {{{"), 0);
        assert_eq!(delimiter_balance("match x {\n  1 -> \"(\","), 1);
        assert_eq!(delimiter_balance("match x {\n  1 -> \"(\",\n}"), 0);
        assert_eq!(delimiter_balance("let m = \"\"\"\nhello"), 1);
        assert_eq!(delimiter_balance("let m = \"\"\"\nhello\n\"\"\";"), 0);
        assert_eq!(delimiter_balance("}"), 0);
    }

    #[test]
    fn synthesizes_three_layers_in_order() {
        let src = ReplSession::synthesize_source(
            &["use std::math::gcd;".to_string()],
            &["fn dbl(x: i64) -> i64 { x * 2 }".to_string()],
            &["let a = 21;".to_string()],
            Some("let __repl_val = dbl(a);\nprintln(to_string(__repl_val));"),
        );
        let expected = "\
use std::math::gcd;

fn dbl(x: i64) -> i64 { x * 2 }

fn main() with(Io, Sys) {
  let a = 21;
  let __repl_val = dbl(a);
  println(to_string(__repl_val));
}
";
        assert_eq!(src, expected);
    }

    #[test]
    fn rolls_back_atomically_on_compile_or_runtime_error() {
        let mut session = ReplSession::new().expect("repl session");
        assert_eq!(session.eval("let x = 10;").unwrap(), EvalOutcome::Ok);
        assert!(session.eval("let y: i64 = \"bad\";").is_err());
        assert!(session.eval("fn broken( { }").is_err());
        assert!(session.eval("use no::such::mod;").is_err());
        assert!(session.eval("assert(false)").is_err());
        assert!(session.eval(":unknown").is_err());

        assert_eq!(session.preamble.len(), 0);
        assert_eq!(session.items.len(), 0);
        assert_eq!(session.bindings, vec!["let x = 10;".to_string()]);
        assert_eq!(session.history(), &["let x = 10;".to_string()]);

        // Prior binding still evaluates cleanly after errors.
        assert_eq!(session.eval("x + 5").unwrap(), EvalOutcome::Ok);
        assert_eq!(
            session.infer_expr_type("x + 5").unwrap(),
            "i64"
        );
    }

    #[test]
    fn plans_unit_show_and_unshowable_fallback_expressions() {
        let mut session = ReplSession::new().expect("repl session");
        assert_eq!(session.eval("type NoShow = (x: i64);").unwrap(), EvalOutcome::Ok);

        // Unit: silent.
        assert_eq!(
            session.plan_expr("()").unwrap(),
            ExprPlan {
                is_unit: true,
                showable: false,
                type_str: "()".to_string(),
            }
        );
        assert_eq!(
            session.plan_expr("println(\"hi\")").unwrap(),
            ExprPlan {
                is_unit: true,
                showable: false,
                type_str: "()".to_string(),
            }
        );

        // Show implemented.
        assert_eq!(
            session.plan_expr("1 + 2").unwrap(),
            ExprPlan {
                is_unit: false,
                showable: true,
                type_str: "i64".to_string(),
            }
        );
        assert_eq!(
            session.plan_expr("[1, 2]").unwrap(),
            ExprPlan {
                is_unit: false,
                showable: true,
                type_str: "Array[i64, 2]".to_string(),
            }
        );

        // Unshowable nominal record (no `derive(Show)`).
        assert_eq!(
            session.plan_expr("NoShow(x: 1)").unwrap(),
            ExprPlan {
                is_unit: false,
                showable: false,
                type_str: "NoShow".to_string(),
            }
        );

        // Unshowable closure.
        assert_eq!(
            session.plan_expr("|x: i64| x + 1").unwrap(),
            ExprPlan {
                is_unit: false,
                showable: false,
                type_str: "fn(i64) -> i64".to_string(),
            }
        );

        // Invalid expression still errors instead of falling back to `<val: ...>`.
        assert!(session.plan_expr("1 + \"bad\"").is_err());
        assert!(session.eval("1 + \"bad\"").is_err());
        assert_eq!(session.history(), &["type NoShow = (x: i64);".to_string()]);
    }

    #[test]
    fn splits_and_parses_query_args() {
        assert_eq!(
            split_query_tokens("--search \"fold map\" --limit '3'").unwrap(),
            vec!["--search", "fold map", "--limit", "3"]
        );
        assert_eq!(
            split_query_tokens("\"a\\\"b\" c").unwrap(),
            vec!["a\"b", "c"]
        );
        assert!(split_query_tokens("--search \"unterminated").is_err());
        assert!(split_query_tokens("--search 'unterminated").is_err());

        let q = parse_query_args("--full --json --stdlib-only Option Result")
            .unwrap()
            .expect("not help");
        assert!(q.full && q.json && q.stdlib_only);
        assert_eq!(q.symbols, vec!["Option", "Result"]);

        let s = parse_query_args("--search=\"fold map\" --limit=2")
            .unwrap()
            .expect("not help");
        assert_eq!(s.search.as_deref(), Some("fold map"));
        assert_eq!(s.limit, Some(2));

        assert!(parse_query_args("--help").unwrap().is_none());
        assert!(parse_query_args("--unknown").is_err());
        assert!(parse_query_args("--limit abc").is_err());
    }

    #[test]
    fn partial_reset_targets_isolation_and_warnings() {
        assert_eq!(parse_reset_target("").unwrap(), ResetTarget::All);
        assert_eq!(parse_reset_target("  all  ").unwrap(), ResetTarget::All);
        assert_eq!(parse_reset_target("imports").unwrap(), ResetTarget::Imports);
        assert_eq!(parse_reset_target("items").unwrap(), ResetTarget::Items);
        assert_eq!(parse_reset_target("bindings").unwrap(), ResetTarget::Bindings);
        assert!(parse_reset_target("foo").is_err());
        assert!(parse_reset_target("imports items").is_err());

        let mut s = ReplSession::new().expect("repl session");
        s.preamble.push("use std::math::gcd;".to_string());
        s.items.push("fn dbl(x: i64) -> i64 { x * 2 }".to_string());
        s.bindings.push("let a = 1;".to_string());
        s.history.push("let a = 1;".to_string());

        // Invalid `:reset` leaves state untouched.
        assert!(s.eval(":reset foo").is_err());
        assert!(s.eval(":reset imports items").is_err());
        assert_eq!(s.preamble.len(), 1);
        assert_eq!(s.items.len(), 1);
        assert_eq!(s.bindings.len(), 1);

        // `:reset imports` warns when items/bindings exist and preserves them + history.
        assert_eq!(
            s.reset_target(ResetTarget::Imports),
            Some("warning: cleared imports; existing items/bindings may fail to compile")
        );
        assert!(s.preamble.is_empty());
        assert_eq!(s.items.len(), 1);
        assert_eq!(s.bindings.len(), 1);
        assert_eq!(s.history.len(), 1);

        // `:reset items` warns when bindings exist and preserves bindings + history.
        assert_eq!(
            s.reset_target(ResetTarget::Items),
            Some("warning: cleared items; existing bindings may fail to compile")
        );
        assert!(s.items.is_empty());
        assert_eq!(s.bindings.len(), 1);
        assert_eq!(s.history.len(), 1);

        // `:reset bindings` never warns and preserves history.
        assert_eq!(s.reset_target(ResetTarget::Bindings), None);
        assert!(s.bindings.is_empty());
        assert_eq!(s.history.len(), 1);

        // Empty lower layers -> no warnings.
        assert_eq!(s.reset_target(ResetTarget::Items), None);
        assert_eq!(s.reset_target(ResetTarget::Imports), None);

        // `:reset all` clears all 3 layers and history.
        s.preamble.push("use std::math::gcd;".to_string());
        s.items.push("fn f() -> i64 { 1 }".to_string());
        s.bindings.push("let b = 2;".to_string());
        assert_eq!(s.reset_target(ResetTarget::All), None);
        assert!(s.preamble.is_empty());
        assert!(s.items.is_empty());
        assert!(s.bindings.is_empty());
        assert!(s.history.is_empty());
    }

    #[test]
    fn explicit_block_splits_chains_docs_and_rolls_back_atomically() {
        // Leading-`.` dot-call chain stays a single expression chunk.
        let chain = "\
[1, 2, 3]
  // double elements
  .map(|x| x * 2)
  .sum()
";
        let chain_chunks = split_explicit_block(chain).unwrap();
        assert_eq!(chain_chunks.len(), 1, "{chain_chunks:?}");
        assert_eq!(classify_input(&chain_chunks[0]), InputKind::Expr);

        // Multi-entry block preserves blank lines, comments, and `///` doc attachment.
        let multi = "\
// leading comment
use std::math::gcd;

/// Doubles a u64.
fn dbl(n: u64) -> u64 { n * 2u64 }

let a = gcd(12u64, 18u64);

a
  .dbl()
";
        let multi_chunks = split_explicit_block(multi).unwrap();
        assert_eq!(multi_chunks.len(), 4, "{multi_chunks:?}");
        assert_eq!(classify_input(&multi_chunks[0]), InputKind::Preamble);
        assert_eq!(classify_input(&multi_chunks[1]), InputKind::Item);
        assert!(multi_chunks[1].starts_with("/// Doubles a u64.\nfn dbl"));
        assert_eq!(classify_input(&multi_chunks[2]), InputKind::Binding);
        assert_eq!(classify_input(&multi_chunks[3]), InputKind::Expr);

        // Rejects meta-commands inside `:{ ... :}`.
        assert!(split_explicit_block("let x = 1;\n:reset\n").is_err());

        // Atomic rollback: failing second line must not commit the first `let` or `fn`.
        let mut session = ReplSession::new().expect("repl session");
        let bad_block = "\
fn ok_fn(x: i64) -> i64 { x + 1 }
let first = 10;
let bad: i64 = \"nope\";
";
        assert!(session.eval_explicit_block(bad_block).is_err());
        assert!(session.items.is_empty());
        assert!(session.bindings.is_empty());
        assert!(session.history.is_empty());
    }
}
