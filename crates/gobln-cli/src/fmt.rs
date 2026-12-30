//! Minimal, lossless, gap-preserving token-stream formatter for `.gob` source files.
//!
//! Guarantees:
//! - Syntax is gated by `parse_source` / `parse_stdlib_source` before formatting.
//! - Every token slice (`&src[tok.span.start..tok.span.end]`) is emitted verbatim
//!   (strings, raw strings, multiline strings, interpolation, numeric literals).
//! - Lines containing multiline string tokens (`"""..."""` / `r"""..."""`) keep their
//!   original leading indentation so closing-delimiter dedent semantics never shift.
//! - Every byte gap (`prev_end..tok.span.start`) preserves `#!` shebangs and `//`
//!   comments verbatim and in exact order.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gobln_syntax::lexer::Lexer;
use gobln_syntax::stdlib::stdlib_module_path_for_file;
use gobln_syntax::token::{Token, TokenKind};
use gobln_syntax::{Diagnostic, LineIndex, parse_source, parse_stdlib_source};

use crate::config::find_gob_toml;

pub struct FmtArgs {
    pub check: bool,
    pub stdin: bool,
    pub paths: Vec<PathBuf>,
}

pub fn run_fmt_command(args: FmtArgs) -> ExitCode {
    if args.stdin {
        if !args.paths.is_empty() {
            eprintln!("error: `--stdin` cannot be combined with explicit file paths");
            return ExitCode::from(2);
        }
        return run_fmt_stdin(args.check);
    }

    let files = match collect_target_files(&args.paths) {
        Ok(f) => f,
        Err(msg) => {
            eprintln!("error: {msg}");
            return ExitCode::from(2);
        }
    };

    let mut had_diff = false;
    let mut had_error = false;
    for file in files {
        let file_name = file.display().to_string();
        let src = match fs::read_to_string(&file) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: failed to read `{file_name}`: {e}");
                had_error = true;
                continue;
            }
        };
        let is_stdlib = stdlib_module_path_for_file(&file_name).is_some();
        let formatted = match format_source(&file_name, &src, is_stdlib) {
            Ok(out) => out,
            Err(diags) => {
                for d in &diags {
                    eprint!("{}", d.format_human());
                }
                had_error = true;
                continue;
            }
        };
        if formatted != src {
            if args.check {
                eprintln!("{file_name}");
                had_diff = true;
            } else if let Err(e) = fs::write(&file, formatted) {
                eprintln!("error: failed to write `{file_name}`: {e}");
                had_error = true;
            }
        }
    }

    if had_error {
        ExitCode::from(2)
    } else if had_diff {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn run_fmt_stdin(check: bool) -> ExitCode {
    let mut src = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut src) {
        eprintln!("error: failed to read stdin: {e}");
        return ExitCode::from(2);
    }
    let formatted = match format_source("<stdin>", &src, false) {
        Ok(out) => out,
        Err(diags) => {
            for d in &diags {
                eprint!("{}", d.format_human());
            }
            return ExitCode::from(2);
        }
    };
    if check {
        if formatted != src {
            eprintln!("<stdin>");
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    if let Err(e) = std::io::stdout().write_all(formatted.as_bytes()) {
        eprintln!("error: failed to write stdout: {e}");
        return ExitCode::from(2);
    }
    ExitCode::SUCCESS
}

fn collect_target_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    if !paths.is_empty() {
        for p in paths {
            if p.is_file() {
                files.push(p.clone());
            } else if p.is_dir() {
                // Explicit directory paths must NOT skip `library/` or `stdlib/`.
                collect_gob_files_in_dir(p, false, &mut files);
            } else {
                return Err(format!("path `{}` does not exist", p.display()));
            }
        }
    } else {
        let cwd = std::env::current_dir()
            .map_err(|e| format!("failed to read current working directory: {e}"))?;
        if let Some(toml_path) = find_gob_toml(&cwd)
            && let Some(root) = toml_path.parent()
        {
            let src_dir = root.join("src");
            if src_dir.is_dir() {
                collect_gob_files_in_dir(&src_dir, false, &mut files);
            }
            let tests_dir = root.join("tests");
            if tests_dir.is_dir() {
                collect_gob_files_in_dir(&tests_dir, false, &mut files);
            }
        } else {
            collect_gob_files_in_dir(&cwd, true, &mut files);
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn collect_gob_files_in_dir(dir: &Path, skip_libraries: bool, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "target" | ".git" | ".gob-cache") {
                continue;
            }
            if skip_libraries && matches!(name, "library" | "stdlib") {
                continue;
            }
            collect_gob_files_in_dir(&p, skip_libraries, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("gob") {
            out.push(p);
        }
    }
}

/// Validates and formats Gobln source code using a gap-preserving token-stream pass.
pub fn format_source(file_name: &str, src: &str, is_stdlib: bool) -> Result<String, Vec<Diagnostic>> {
    // 1. Parse gate: reject invalid syntax before formatting.
    if is_stdlib {
        parse_stdlib_source(file_name, src)?;
    } else {
        parse_source(file_name, src)?;
    }

    // 2. Lex to obtain exact raw token spans.
    let line_index = LineIndex::new(src);
    let (tokens, lex_diags) = Lexer::new(file_name, src, &line_index).tokenize();
    if !lex_diags.is_empty() {
        return Err(lex_diags);
    }

    Ok(format_tokens(src, &tokens))
}

#[derive(Debug, Clone)]
struct Gap<'a> {
    shebang: Option<&'a str>,
    trailing_comment: Option<&'a str>,
    /// Standalone comment lines with the number of blank lines that immediately preceded them.
    standalone_comments: Vec<(usize, &'a str)>,
    /// Whether at least one newline appeared in the gap.
    has_newline: bool,
    /// Blank lines after the last comment (or total blank lines if no comments).
    trailing_blank_lines: usize,
}

fn parse_gap<'a>(raw_gap: &'a str, allow_shebang: bool) -> Gap<'a> {
    let mut shebang: Option<&'a str> = None;
    let mut trailing_comment: Option<&'a str> = None;
    let mut standalone_comments: Vec<(usize, &'a str)> = Vec::new();

    let mut pos = 0usize;
    let bytes = raw_gap.as_bytes();
    if allow_shebang && bytes.starts_with(b"#!") {
        let mut end = 2;
        while end < bytes.len() && bytes[end] != b'\n' && bytes[end] != b'\r' {
            end += 1;
        }
        shebang = Some(raw_gap[..end].trim_end_matches([' ', '\t']));
        pos = end;
        if pos < bytes.len() && bytes[pos] == b'\r' {
            pos += 1;
        }
        if pos < bytes.len() && bytes[pos] == b'\n' {
            pos += 1;
        }
    }

    let rest = &raw_gap[pos..];
    let mut has_newline = shebang.is_some();
    let mut line_idx = 0usize;
    let mut blank_run = 0usize;
    let mut saw_any_nl = false;

    for seg in split_lines_lossless(rest) {
        let (content, ended_with_nl) = seg;
        let trimmed = content.trim_matches([' ', '\t']);
        if trimmed.starts_with("//") {
            let clean = content
                .trim_start_matches([' ', '\t'])
                .trim_end_matches([' ', '\t']);
            if line_idx == 0 && !saw_any_nl && shebang.is_none() {
                trailing_comment = Some(clean);
            } else {
                // `blank_run` counts empty lines *before* this comment since the previous item/comment.
                standalone_comments.push((blank_run, clean));
                blank_run = 0;
            }
        } else if trimmed.is_empty() {
            if ended_with_nl && (saw_any_nl || line_idx > 0 || shebang.is_some()) {
                blank_run += 1;
            }
        }
        if ended_with_nl {
            has_newline = true;
            saw_any_nl = true;
            line_idx += 1;
        }
    }

    Gap {
        shebang,
        trailing_comment,
        standalone_comments,
        has_newline,
        trailing_blank_lines: blank_run,
    }
}

/// Splits `s` on `\r\n`, `\n`, or `\r`, returning `(line_without_eol, ended_with_newline)`.
fn split_lines_lossless(s: &str) -> Vec<(&str, bool)> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push((&s[start..i], true));
            i += 1;
            if i < bytes.len() && bytes[i] == b'\n' {
                i += 1;
            }
            start = i;
        } else if bytes[i] == b'\n' {
            out.push((&s[start..i], true));
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        out.push((&s[start..], false));
    }
    out
}

fn is_multiline_str_raw(raw: &str) -> bool {
    raw.starts_with("\"\"\"") || raw.starts_with("r\"\"\"")
}

fn is_doc_comment(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::DocComment(_) | TokenKind::ModuleDocComment(_))
}

fn is_open_delim(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::LBrace | TokenKind::LBracket | TokenKind::LParen)
}

fn is_close_delim(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::RBrace | TokenKind::RBracket | TokenKind::RParen)
}

/// True if `kind` can end an expression/value (distinguishes binary `-`/`|`/`||` and postfix `?`
/// from unary `-`, lambda `|`/`||`, and typed hole `?`).
fn is_value_end(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::LowerIdent(_)
            | TokenKind::UpperIdent(_)
            | TokenKind::Underscore
            | TokenKind::IntLit(_, _)
            | TokenKind::FloatLit(_, _)
            | TokenKind::CharLit(_)
            | TokenKind::ByteLit(_)
            | TokenKind::StringLit(_)
            | TokenKind::InterpString(_)
            | TokenKind::True
            | TokenKind::False
            | TokenKind::Hole(_)
            | TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::RBrace
    )
}

fn is_binary_op(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Plus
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
}

fn is_continuation_trigger(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::Eq | TokenKind::Arrow) || is_binary_op(kind)
}

fn is_continuation_start(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::Dot) || is_binary_op(kind)
}

/// Returns the leading horizontal whitespace (` `, `\t`) on the line containing byte offset `pos`.
fn orig_leading_ws<'a>(src: &'a str, pos: usize) -> &'a str {
    let before = &src[..pos];
    let line_start = before
        .rfind(['\n', '\r'])
        .map(|i| i + 1)
        .unwrap_or(0);
    let slice = &src[line_start..pos];
    let mut end = 0usize;
    for b in slice.bytes() {
        if b == b' ' || b == b'\t' {
            end += 1;
        } else {
            break;
        }
    }
    &slice[..end]
}

/// Pre-scans whether the current source line (starting at token `idx`) contains a multiline string.
fn line_has_multiline_str(src: &str, tokens: &[Token], start_idx: usize) -> bool {
    let mut i = start_idx;
    while i < tokens.len() {
        let tok = &tokens[i];
        if tok.kind == TokenKind::Eof {
            break;
        }
        let raw = &src[tok.span.start..tok.span.end];
        if is_multiline_str_raw(raw) {
            return true;
        }
        if i + 1 < tokens.len() && tokens[i + 1].kind != TokenKind::Eof {
            let gap = &src[tok.span.end..tokens[i + 1].span.start];
            if gap.contains('\n') || gap.contains('\r') {
                break;
            }
        }
        i += 1;
    }
    false
}

fn push_indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokRole {
    Normal,
    LambdaOpen,
    LambdaClose,
    ZeroArgLambda,
    UnaryOp,
    PostfixTry,
}

fn classify_token(
    kind: &TokenKind,
    prev_kind: Option<&TokenKind>,
    in_lambda_params: bool,
) -> TokRole {
    match kind {
        TokenKind::Pipe => {
            if in_lambda_params {
                TokRole::LambdaClose
            } else if prev_kind.is_some_and(is_value_end) {
                TokRole::Normal
            } else {
                TokRole::LambdaOpen
            }
        }
        TokenKind::PipePipe => {
            if prev_kind.is_some_and(is_value_end) {
                TokRole::Normal
            } else {
                TokRole::ZeroArgLambda
            }
        }
        TokenKind::Minus => {
            if prev_kind.is_some_and(is_value_end) {
                TokRole::Normal
            } else {
                TokRole::UnaryOp
            }
        }
        TokenKind::Bang => {
            if matches!(prev_kind, Some(TokenKind::Arrow)) {
                TokRole::Normal
            } else {
                TokRole::UnaryOp
            }
        }
        TokenKind::Tilde => TokRole::UnaryOp,
        TokenKind::Hole(None) => {
            if prev_kind.is_some_and(is_value_end) {
                TokRole::PostfixTry
            } else {
                TokRole::Normal
            }
        }
        _ => TokRole::Normal,
    }
}

fn needs_space_between(
    prev: &TokenKind,
    prev_role: TokRole,
    cur: &TokenKind,
    cur_role: TokRole,
    in_use_stmt: bool,
) -> bool {
    // Hard no-space-after tokens.
    if matches!(
        prev,
        TokenKind::LParen
            | TokenKind::LBracket
            | TokenKind::ColonColon
            | TokenKind::Dot
            | TokenKind::DotDot
            | TokenKind::DotDotEq
    ) || matches!(prev_role, TokRole::LambdaOpen | TokRole::UnaryOp)
    {
        return false;
    }

    // Hard no-space-before tokens.
    if matches!(
        cur,
        TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::Comma
            | TokenKind::Semi
            | TokenKind::Colon
            | TokenKind::ColonColon
            | TokenKind::Dot
            | TokenKind::DotDot
            | TokenKind::DotDotEq
    ) || matches!(cur_role, TokRole::LambdaClose | TokRole::PostfixTry)
    {
        return false;
    }

    // Inside `use path::{a, b};`, omit spaces inside `{` / `}`.
    if in_use_stmt && (matches!(prev, TokenKind::LBrace) || matches!(cur, TokenKind::RBrace)) {
        return false;
    }

    // Empty `{}` has no space inside.
    if matches!(prev, TokenKind::LBrace) && matches!(cur, TokenKind::RBrace) {
        return false;
    }

    // No space before `{` in `use path::{...}` or immediately after `(`.
    if matches!(cur, TokenKind::LBrace) && in_use_stmt {
        return false;
    }

    // Function/call/type-arg/index opening delimiters attach directly to preceding token.
    if matches!(cur, TokenKind::LParen) {
        return !matches!(
            prev,
            TokenKind::LowerIdent(_)
                | TokenKind::UpperIdent(_)
                | TokenKind::With
                | TokenKind::Derive
                | TokenKind::Fn
                | TokenKind::RParen
                | TokenKind::RBracket
                | TokenKind::RBrace
                | TokenKind::Hole(None)
        );
    }

    if matches!(cur, TokenKind::LBracket) {
        return !matches!(
            prev,
            TokenKind::LowerIdent(_)
                | TokenKind::UpperIdent(_)
                | TokenKind::RParen
                | TokenKind::RBracket
                | TokenKind::RBrace
                | TokenKind::Hole(None)
        );
    }

    // Doc comments start a line; never emit horizontal space before them.
    if is_doc_comment(cur) {
        return false;
    }

    // Space after comma, semicolon, colon, `=`, `->`, `{`, lambda close, `||`.
    if matches!(
        prev,
        TokenKind::Comma
            | TokenKind::Semi
            | TokenKind::Colon
            | TokenKind::Eq
            | TokenKind::Arrow
            | TokenKind::LBrace
    ) || matches!(prev_role, TokRole::LambdaClose | TokRole::ZeroArgLambda)
    {
        return true;
    }

    // Space around binary operators, `=`, `->`, `{`, `}`.
    if matches!(cur, TokenKind::Eq | TokenKind::Arrow | TokenKind::LBrace | TokenKind::RBrace)
        || matches!(prev, TokenKind::RBrace)
    {
        return true;
    }

    if (is_binary_op(prev) && prev_role == TokRole::Normal)
        || (is_binary_op(cur) && cur_role == TokRole::Normal)
    {
        return true;
    }

    // Default: separate adjacent words/keywords/literals/identifiers with a single space.
    true
}

fn format_tokens(src: &str, tokens: &[Token]) -> String {
    let mut out = String::with_capacity(src.len());
    // Stack of body indentation levels contributed by currently open `{`, `[`, `(` delimiters.
    // Storing `cur_line_depth + 1` ensures multiple openers on the same line (e.g. `foo(|x| {`)
    // only indent the body by a single 2-space step.
    let mut delim_stack: Vec<usize> = Vec::new();
    // Active `fn` declaration header: `(base_stack_len, base_line_depth)` until its opening `{` or `;`.
    let mut fn_header: Option<(usize, usize)> = None;
    let mut cur_line_depth = 0usize;
    let mut in_lambda_params = false;
    let mut in_use_stmt = false;
    let mut prev_tok: Option<(&TokenKind, TokRole, usize)> = None;
    let mut at_line_start = true;
    let mut prev_end = 0usize;
    let mut emitted_anything = false;
    let mut last_was_lbrace = false;
    let mut last_was_outer_doc = false;

    for (idx, tok) in tokens.iter().enumerate() {
        let is_eof = tok.kind == TokenKind::Eof;
        let gap_end = if is_eof { src.len() } else { tok.span.start };
        let gap = parse_gap(&src[prev_end..gap_end], idx == 0);
        let body_depth = delim_stack.last().copied().unwrap_or(0);

        // Emit shebang at very top of file.
        if let Some(sb) = gap.shebang {
            out.push_str(sb);
            out.push('\n');
            emitted_anything = true;
            at_line_start = true;
        }

        // Emit trailing comment belonging to the previous line.
        if let Some(tc) = gap.trailing_comment {
            if !at_line_start {
                out.push(' ');
            } else {
                push_indent(&mut out, body_depth);
            }
            out.push_str(tc);
            out.push('\n');
            emitted_anything = true;
            at_line_start = true;
        }

        // Emit standalone comment lines.
        let mut had_standalone_comment = false;
        for (blanks_before, comment) in &gap.standalone_comments {
            if !at_line_start {
                out.push('\n');
            }
            if emitted_anything && !last_was_lbrace && !last_was_outer_doc && *blanks_before >= 1 {
                out.push('\n');
            }
            // Match indentation of the block containing the comment.
            let c_depth = if is_eof { 0 } else { body_depth };
            push_indent(&mut out, c_depth);
            out.push_str(comment);
            out.push('\n');
            emitted_anything = true;
            at_line_start = true;
            last_was_lbrace = false;
            last_was_outer_doc = false;
            had_standalone_comment = true;
        }

        if is_eof {
            break;
        }

        // Determine if token starts on a new line.
        let start_new_line = at_line_start
            || gap.has_newline
            || had_standalone_comment
            || is_doc_comment(&tok.kind)
            || prev_tok.is_some_and(|(pk, _, _)| is_doc_comment(pk));

        let cur_role = classify_token(&tok.kind, prev_tok.map(|(k, _, _)| k), in_lambda_params);
        let in_fn_header_top = fn_header.is_some_and(|(base_len, _)| delim_stack.len() == base_len);

        if start_new_line {
            if !at_line_start {
                out.push('\n');
            }
            // Collapse 2+ blank lines to 1; strip leading blank lines at file start or after `{`.
            let blanks = gap.trailing_blank_lines;
            if emitted_anything
                && !last_was_lbrace
                && !last_was_outer_doc
                && !is_close_delim(&tok.kind)
                && blanks >= 1
            {
                out.push('\n');
            }

            let mut line_depth = if is_close_delim(&tok.kind) {
                body_depth.saturating_sub(1)
            } else if in_fn_header_top && matches!(tok.kind, TokenKind::LBrace) {
                fn_header.map(|(_, base_depth)| base_depth).unwrap_or(body_depth)
            } else if in_fn_header_top
                || matches!(tok.kind, TokenKind::Requires | TokenKind::Ensures)
            {
                fn_header
                    .map(|(_, base_depth)| base_depth + 1)
                    .unwrap_or(body_depth + 1)
            } else {
                body_depth
            };

            if !is_close_delim(&tok.kind)
                && !is_doc_comment(&tok.kind)
                && !in_fn_header_top
                && !matches!(tok.kind, TokenKind::Requires | TokenKind::Ensures)
                && (is_continuation_start(&tok.kind)
                    || prev_tok.is_some_and(|(pk, pr, _)| {
                        is_continuation_trigger(pk)
                            && !matches!(pr, TokRole::UnaryOp)
                            && !matches!(tok.kind, TokenKind::LBrace)
                    }))
            {
                line_depth += 1;
            }
            cur_line_depth = line_depth;

            if line_has_multiline_str(src, tokens, idx) {
                out.push_str(orig_leading_ws(src, tok.span.start));
            } else {
                push_indent(&mut out, line_depth);
            }
        } else if let Some((pk, pr, _)) = prev_tok {
            if needs_space_between(pk, pr, &tok.kind, cur_role, in_use_stmt) {
                out.push(' ');
            }
        }

        // Emit raw token text verbatim (trimming trailing spaces/tabs on doc comments only).
        let raw = &src[tok.span.start..tok.span.end];
        if is_doc_comment(&tok.kind) {
            out.push_str(raw.trim_end_matches([' ', '\t']));
        } else {
            out.push_str(raw);
        }

        // Update state after emitting token.
        if tok.kind == TokenKind::Use {
            in_use_stmt = true;
        } else if tok.kind == TokenKind::Semi {
            in_use_stmt = false;
        }

        if tok.kind == TokenKind::Fn
            && matches!(tokens.get(idx + 1).map(|t| &t.kind), Some(TokenKind::LowerIdent(_)))
        {
            fn_header = Some((delim_stack.len(), cur_line_depth));
        } else if in_fn_header_top && matches!(tok.kind, TokenKind::LBrace | TokenKind::Semi) {
            fn_header = None;
        }

        match cur_role {
            TokRole::LambdaOpen => in_lambda_params = true,
            TokRole::LambdaClose => in_lambda_params = false,
            _ => {}
        }

        if is_open_delim(&tok.kind) {
            delim_stack.push(cur_line_depth + 1);
        } else if is_close_delim(&tok.kind) {
            delim_stack.pop();
        }

        last_was_lbrace = matches!(tok.kind, TokenKind::LBrace);
        last_was_outer_doc = matches!(tok.kind, TokenKind::DocComment(_));
        prev_tok = Some((&tok.kind, cur_role, idx));
        prev_end = tok.span.end;
        emitted_anything = true;
        at_line_start = false;
    }

    if emitted_anything && !out.ends_with('\n') {
        out.push('\n');
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extract_comments(src: &str, tokens: &[Token]) -> Vec<String> {
        let mut out = Vec::new();
        let mut prev_end = 0usize;
        for (idx, tok) in tokens.iter().enumerate() {
            let end = if tok.kind == TokenKind::Eof {
                src.len()
            } else {
                tok.span.start
            };
            let gap = parse_gap(&src[prev_end..end], idx == 0);
            if let Some(sb) = gap.shebang {
                out.push(sb.to_string());
            }
            if let Some(tc) = gap.trailing_comment {
                out.push(tc.to_string());
            }
            for (_, c) in gap.standalone_comments {
                out.push(c.to_string());
            }
            prev_end = tok.span.end;
        }
        out
    }

    fn assert_fmt_invariants(src: &str, is_stdlib: bool) -> String {
        let once = format_source("test.gob", src, is_stdlib).expect("format pass 1");
        let twice = format_source("test.gob", &once, is_stdlib).expect("format pass 2");
        assert_eq!(once, twice, "formatter is not idempotent!\n--- once ---\n{once}\n--- twice ---\n{twice}");

        // Losslessness: every non-comment token slice and every comment must match verbatim.
        let li1 = LineIndex::new(src);
        let (toks1, d1) = Lexer::new("test.gob", src, &li1).tokenize();
        assert!(d1.is_empty());
        let li2 = LineIndex::new(&once);
        let (toks2, d2) = Lexer::new("test.gob", &once, &li2).tokenize();
        assert!(d2.is_empty());

        let slices1: Vec<String> = toks1
            .iter()
            .filter(|t| t.kind != TokenKind::Eof)
            .map(|t| {
                let s = &src[t.span.start..t.span.end];
                if is_doc_comment(&t.kind) {
                    s.trim_end_matches([' ', '\t']).to_string()
                } else {
                    s.to_string()
                }
            })
            .collect();
        let slices2: Vec<String> = toks2
            .iter()
            .filter(|t| t.kind != TokenKind::Eof)
            .map(|t| src_slice(&once, t))
            .collect();
        assert_eq!(slices1, slices2, "token slices changed during formatting");

        let comments1 = extract_comments(src, &toks1);
        let comments2 = extract_comments(&once, &toks2);
        assert_eq!(comments1, comments2, "comments changed during formatting");

        once
    }

    fn src_slice(src: &str, t: &Token) -> String {
        src[t.span.start..t.span.end].to_string()
    }

    #[test]
    fn formats_indentation_crlf_whitespace_blank_lines_and_trailing_nl() {
        let src = "\n\nfn   add( a :i64,b:i64 ) ->i64{\r\n\r\n\r\n    let x=a+b;   \r\n\r\n\r\n    x\r\n}\r\n\r\n";
        let got = assert_fmt_invariants(src, false);
        assert_eq!(got, "fn add(a: i64, b: i64) -> i64 {\n  let x = a + b;\n\n  x\n}\n");
    }

    #[test]
    fn preserves_shebang_module_docs_doc_adjacency_and_comments() {
        let src = "#!/usr/bin/env -S gob exec   \n//! Module doc.  \n//! Line 2.\n\nuse std::io::{  Console ,  Fs  };\n\n// Standalone note.  \n/// Adds two numbers.  \n/// Returns sum.\nfn add(a: i64, b: i64) -> i64 {\n  // Inside comment\n  a+b   // trailing comment  \n}\n//// Four-slash comment\n";
        let got = assert_fmt_invariants(src, false);
        let expected = "\
#!/usr/bin/env -S gob exec
//! Module doc.
//! Line 2.

use std::io::{Console, Fs};

// Standalone note.
/// Adds two numbers.
/// Returns sum.
fn add(a: i64, b: i64) -> i64 {
  // Inside comment
  a + b // trailing comment
}
//// Four-slash comment
";
        assert_eq!(got, expected);
    }

    #[test]
    fn preserves_multiline_strings_and_closing_indent_verbatim() {
        let src = "fn demo() -> String {\n    let s = \"\"\"\n        hello\n        world\n        \"\"\";\n    s\n}\n";
        let got = assert_fmt_invariants(src, false);
        assert!(
            got.contains("    let s = \"\"\"\n        hello\n        world\n        \"\"\";\n"),
            "multiline string line indent shifted:\n{got}"
        );
        assert!(got.ends_with("  s\n}\n"), "following lines should still format:\n{got}");

        let raw_src = "fn raw_demo() -> String {\n      let s = r\"\"\"\n          line\\n1\n          \"\"\";\n  s\n}\n";
        let got_raw = assert_fmt_invariants(raw_src, false);
        assert!(
            got_raw.contains("      let s = r\"\"\"\n          line\\n1\n          \"\"\";\n"),
            "raw multiline string shifted:\n{got_raw}"
        );
    }

    #[test]
    fn preserves_interp_strings_literals_lambdas_unary_and_postfix_try() {
        let src = r#"
fn test_ops(xs: Vec[i64], a: i64, b: i64, res: Result[i64, String]) -> i64 with(Failed[String]) {
  let msg = "val={a+b}, quote=\"ok\", brace={{x}}";
  let byte: u8 = 0x92u8;
  let big: i64 = 1_000;
  let bits = a|b;
  let flag = a==1||b==2;
  let neg = -a;
  let diff = a-b;
  let kept = xs.filter( | x | x>0&&x|1==1 );
  let lazy = Failed::catch( || res ? );
  let ok = res ?;
  let r = 0..10;
  let r2 = 0..=10;
  let _ = (msg, byte, big, bits, flag, neg, diff, kept, lazy, r, r2);
  ok
}
"#;
        let got = assert_fmt_invariants(src, false);
        assert!(got.contains("let msg = \"val={a+b}, quote=\\\"ok\\\", brace={{x}}\";"), "{got}");
        assert!(got.contains("let byte: u8 = 0x92u8;"), "{got}");
        assert!(got.contains("let big: i64 = 1_000;"), "{got}");
        assert!(got.contains("let bits = a | b;"), "{got}");
        assert!(got.contains("let flag = a == 1 || b == 2;"), "{got}");
        assert!(got.contains("let neg = -a;"), "{got}");
        assert!(got.contains("let diff = a - b;"), "{got}");
        assert!(got.contains("let kept = xs.filter(|x| x > 0 && x | 1 == 1);"), "{got}");
        assert!(got.contains("let lazy = Failed::catch(|| res?);"), "{got}");
        assert!(got.contains("let ok = res?;"), "{got}");
        assert!(got.contains("let r = 0..10;"), "{got}");
        assert!(got.contains("let r2 = 0..=10;"), "{got}");
    }

    #[test]
    fn preserves_match_arrows_and_dot_call_continuations() {
        let src = r#"
fn step(x: i64, xs: Vec[i64]) -> i64 {
  let y = match x {
      0 -> 1,
      _ -> -1,
  };
  let ys = xs
    .filter(|n| n > 0)
    .map(|n| n + y)
    .collect();
  len(ys) as i64
}
"#;
        let got = assert_fmt_invariants(src, false);
        let expected = "\
fn step(x: i64, xs: Vec[i64]) -> i64 {
  let y = match x {
    0 -> 1,
    _ -> -1,
  };
  let ys = xs
    .filter(|n| n > 0)
    .map(|n| n + y)
    .collect();
  len(ys) as i64
}
";
        assert_eq!(got, expected);
    }

    #[test]
    fn rejects_invalid_syntax_without_mutating() {
        let bad = "fn broken( { {\n";
        let err = format_source("bad.gob", bad, false).expect_err("must fail parse gate");
        assert!(!err.is_empty());
    }

    #[test]
    fn formats_never_type_space_before_with() {
        let src = "fn exit(code: i32) -> !with(Sys) {\n  Sys::__exit(code)\n}\nfn abort() -> !{\n  exit(1i32)\n}\nfn not_flag(a: bool) -> bool { !a }\n";
        let got = assert_fmt_invariants(src, false);
        let expected = "\
fn exit(code: i32) -> ! with(Sys) {
  Sys::__exit(code)
}
fn abort() -> ! {
  exit(1i32)
}
fn not_flag(a: bool) -> bool { !a }
";
        assert_eq!(got, expected);
    }

    #[test]
    fn indents_contract_clauses_and_multiline_fn_signatures() {
        let src = "\
fn get(n: i64) -> i64
requires n >= 0
ensures n >= 0
{
  n
}

fn multi
(
  a: i64,
  b: i64,
)
-> i64
{
  a + b
}
";
        let got = assert_fmt_invariants(src, false);
        let expected = "\
fn get(n: i64) -> i64
  requires n >= 0
  ensures n >= 0
{
  n
}

fn multi
  (
    a: i64,
    b: i64,
  )
  -> i64
{
  a + b
}
";
        assert_eq!(got, expected);
    }

    #[test]
    fn avoids_double_indent_for_nested_closure_arguments() {
        let src = "\
fn fold_demo(xs: Vec[i64]) -> i64 {
  xs.fold(0, |acc, x| {
    let next = if x > 0 {
      acc + x
    } else {
      acc
    };
    next
  })
}
";
        let got = assert_fmt_invariants(src, false);
        assert_eq!(got, src);
    }

    #[test]
    fn library_gob_files_format_idempotently_in_memory() {
        let lib_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../library");
        let mut files = Vec::new();
        collect_gob_files_in_dir(&lib_dir, false, &mut files);
        files.sort();
        assert!(!files.is_empty(), "expected library/*.gob files");
        for f in files {
            let name = f.display().to_string();
            let src = fs::read_to_string(&f).expect("read library file");
            let once = assert_fmt_invariants(&src, true);
            assert!(!once.is_empty() || src.trim().is_empty(), "empty output for `{name}`");
        }
    }
}
