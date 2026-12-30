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

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gobln_syntax::lexer::Lexer;
use gobln_syntax::stdlib::stdlib_module_path_for_file;
use gobln_syntax::token::{Token, TokenKind};
use gobln_syntax::{Diagnostic, LineIndex, parse_source, parse_stdlib_source};

use crate::config::{find_gob_toml, parse_gob_toml};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LambdaBodyIndent {
    /// `"block"` (default): parent line + 2 spaces.
    Block,
    /// `"param_align"`: align relative to the `|...|` line column + 2 spaces.
    ParamAlign,
}

impl LambdaBodyIndent {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "block" => Ok(Self::Block),
            "param_align" => Ok(Self::ParamAlign),
            other => Err(format!(
                "invalid `lambda_body_indent` value `{other}` (expected `\"block\"` or `\"param_align\"`)"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LambdaClosing {
    /// `"same_line"` (default): `})`.
    SameLine,
    /// `"split"`: `}\n)`.
    Split,
}

impl LambdaClosing {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "same_line" => Ok(Self::SameLine),
            "split" => Ok(Self::Split),
            other => Err(format!(
                "invalid `lambda_closing` value `{other}` (expected `\"same_line\"` or `\"split\"`)"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LambdaDelimIndent {
    /// `"grouped"` (default): +2 spaces when `(` and `{` open on the same line.
    Grouped,
    /// `"per_delim"`: +2 spaces per delimiter (+4 total for `(` + `{`).
    PerDelim,
}

impl LambdaDelimIndent {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "grouped" => Ok(Self::Grouped),
            "per_delim" => Ok(Self::PerDelim),
            other => Err(format!(
                "invalid `lambda_delim_indent` value `{other}` (expected `\"grouped\"` or `\"per_delim\"`)"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FnParamLayout {
    /// `"tall"` (default): one parameter per line when wrapped.
    Tall,
    /// `"compact"`: pack parameters up to `max_line_width`.
    Compact,
}

impl FnParamLayout {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "tall" => Ok(Self::Tall),
            "compact" => Ok(Self::Compact),
            other => Err(format!(
                "invalid `fn_param_layout` value `{other}` (expected `\"tall\"` or `\"compact\"`)"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrailingComma {
    /// `"multiline"` (default).
    Multiline,
    /// `"always"`.
    Always,
    /// `"never"`.
    Never,
}

impl TrailingComma {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "multiline" => Ok(Self::Multiline),
            "always" => Ok(Self::Always),
            "never" => Ok(Self::Never),
            other => Err(format!(
                "invalid `trailing_comma` value `{other}` (expected `\"multiline\"`, `\"always\"`, or `\"never\"`)"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FmtConfig {
    /// Target line width threshold for wrapping (default: 120).
    pub max_line_width: usize,

    /// Emit a space after `:` in type annotations and named fields (default: true).
    /// `true`: `a: i64` | `false`: `a:i64`. `::` is always tight.
    pub colon_space_after: bool,

    // --- Dot-call chains (independent of `max_line_width`) ---
    /// Maximum number of `.call()` segments allowed on a single line.
    /// `0` preserves existing line breaks unless over `max_line_width`.
    pub chain_max_calls_per_line: usize,

    /// When a dot-call chain wraps to 2+ lines, keep the first `.call()` on the
    /// receiver's line (style 2: `xs.map(...)\n  .filter(...)`) if the first line
    /// fits within this width; otherwise break before the first `.` (style 1:
    /// `xs\n  .map(...)\n  .filter(...)`). `0` always selects style 1.
    pub chain_first_line_max_width: usize,

    // --- Lambda indentation & closing (no lambda spacing options) ---
    pub lambda_body_indent: LambdaBodyIndent,
    pub lambda_closing: LambdaClosing,
    pub lambda_delim_indent: LambdaDelimIndent,

    // --- Long function parameter lists ---
    pub fn_param_layout: FnParamLayout,
    pub trailing_comma: TrailingComma,
}

impl Default for FmtConfig {
    fn default() -> Self {
        Self {
            max_line_width: 120,
            colon_space_after: true,
            chain_max_calls_per_line: 2,
            chain_first_line_max_width: 60,
            lambda_body_indent: LambdaBodyIndent::Block,
            lambda_closing: LambdaClosing::SameLine,
            lambda_delim_indent: LambdaDelimIndent::Grouped,
            fn_param_layout: FnParamLayout::Tall,
            trailing_comma: TrailingComma::Multiline,
        }
    }
}

pub struct FmtArgs {
    pub check: bool,
    pub stdin: bool,
    pub paths: Vec<PathBuf>,
}

fn load_fmt_config_cached(
    start_dir: &Path,
    cache: &mut BTreeMap<PathBuf, FmtConfig>,
) -> Result<FmtConfig, String> {
    let Some(toml_path) = find_gob_toml(start_dir) else {
        return Ok(FmtConfig::default());
    };
    if let Some(cfg) = cache.get(&toml_path) {
        return Ok(cfg.clone());
    }
    let content = fs::read_to_string(&toml_path)
        .map_err(|e| format!("failed to read `{}`: {e}", toml_path.display()))?;
    let parsed = parse_gob_toml(&content)
        .map_err(|e| format!("invalid `{}`: {e}", toml_path.display()))?;
    cache.insert(toml_path, parsed.fmt.clone());
    Ok(parsed.fmt)
}

pub fn run_fmt_command(args: FmtArgs) -> ExitCode {
    let mut cfg_cache: BTreeMap<PathBuf, FmtConfig> = BTreeMap::new();

    if args.stdin {
        if !args.paths.is_empty() {
            eprintln!("error: `--stdin` cannot be combined with explicit file paths");
            return ExitCode::from(2);
        }
        let cwd = match std::env::current_dir() {
            Ok(d) => d,
            Err(e) => {
                eprintln!("error: failed to read current working directory: {e}");
                return ExitCode::from(2);
            }
        };
        let cfg = match load_fmt_config_cached(&cwd, &mut cfg_cache) {
            Ok(c) => c,
            Err(msg) => {
                eprintln!("error: {msg}");
                return ExitCode::from(2);
            }
        };
        return run_fmt_stdin(args.check, &cfg);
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
        let start_dir = file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let cfg = match load_fmt_config_cached(start_dir, &mut cfg_cache) {
            Ok(c) => c,
            Err(msg) => {
                eprintln!("error: {msg}");
                return ExitCode::from(2);
            }
        };
        let src = match fs::read_to_string(&file) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: failed to read `{file_name}`: {e}");
                had_error = true;
                continue;
            }
        };
        let is_stdlib = stdlib_module_path_for_file(&file_name).is_some();
        let formatted = match format_source_with_config(&file_name, &src, is_stdlib, &cfg) {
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

fn run_fmt_stdin(check: bool, config: &FmtConfig) -> ExitCode {
    let mut src = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut src) {
        eprintln!("error: failed to read stdin: {e}");
        return ExitCode::from(2);
    }
    let formatted = match format_source_with_config("<stdin>", &src, false, config) {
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

/// Validates and formats Gobln source code using default formatting configuration.
#[allow(dead_code)]
pub fn format_source(file_name: &str, src: &str, is_stdlib: bool) -> Result<String, Vec<Diagnostic>> {
    format_source_with_config(file_name, src, is_stdlib, &FmtConfig::default())
}

/// Validates and formats Gobln source code using a gap-preserving token-stream pass.
pub fn format_source_with_config(
    file_name: &str,
    src: &str,
    is_stdlib: bool,
    config: &FmtConfig,
) -> Result<String, Vec<Diagnostic>> {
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

    // Pass 1: gap-preserving token spacing, comments, and delimiter/lambda indentation.
    let mut out = format_tokens(src, &tokens, config);

    // Pass 2: dot-call chain wrapping (independent of `max_line_width`).
    // If a chain header was collapsed or re-split before a trailing closure block,
    // re-run `format_tokens` so the closure body and `})` align with the new header line.
    let (chained, chain_changed) = wrap_dot_chains(file_name, &out, config);
    out = if chain_changed {
        let li2 = LineIndex::new(&chained);
        let (toks2, d2) = Lexer::new(file_name, &chained, &li2).tokenize();
        if d2.is_empty() {
            format_tokens(&chained, &toks2, config)
        } else {
            chained
        }
    } else {
        chained
    };

    // Pass 3: function parameter list layout and trailing commas.
    out = format_fn_params(file_name, &out, config);

    Ok(out)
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
    let line_start = before.rfind(['\n', '\r']).map(|i| i + 1).unwrap_or(0);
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

fn current_output_col(out: &str) -> usize {
    let line_start = out.rfind('\n').map(|i| i + 1).unwrap_or(0);
    out[line_start..].chars().count()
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

fn push_spaces(out: &mut String, count: usize) {
    for _ in 0..count {
        out.push(' ');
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
    config: &FmtConfig,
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

    // No space before `{` in `use path::{...}`.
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

    // Configurable spacing after `:`. `::` is always tight (handled above).
    if matches!(prev, TokenKind::Colon) {
        return config.colon_space_after;
    }

    // Space after comma, semicolon, `=`, `->`, `{`, lambda close, `||`.
    if matches!(
        prev,
        TokenKind::Comma
            | TokenKind::Semi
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

#[derive(Debug, Clone, Copy)]
struct DelimFrame {
    body_spaces: usize,
    close_spaces: usize,
    is_lambda_block: bool,
}

fn format_tokens(src: &str, tokens: &[Token], config: &FmtConfig) -> String {
    let mut out = String::with_capacity(src.len());
    let mut delim_stack: Vec<DelimFrame> = Vec::new();
    // Active `fn` declaration header: `(base_stack_len, base_line_spaces)` until opening `{` or `;`.
    let mut fn_header: Option<(usize, usize)> = None;
    let mut cur_line_spaces = 0usize;
    let mut in_lambda_params = false;
    let mut last_lambda_pipe_col: Option<usize> = None;
    let mut last_closed_lambda_brace = false;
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
        let body_spaces = delim_stack.last().map(|f| f.body_spaces).unwrap_or(0);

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
                push_spaces(&mut out, body_spaces);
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
            let c_spaces = if is_eof { 0 } else { body_spaces };
            push_spaces(&mut out, c_spaces);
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

        let force_split_lambda_close = config.lambda_closing == LambdaClosing::Split
            && last_closed_lambda_brace
            && tok.kind == TokenKind::RParen;

        // Determine if token starts on a new line.
        let start_new_line = at_line_start
            || gap.has_newline
            || had_standalone_comment
            || force_split_lambda_close
            || is_doc_comment(&tok.kind)
            || prev_tok.is_some_and(|(pk, _, _)| is_doc_comment(pk));

        let cur_role = classify_token(&tok.kind, prev_tok.map(|(k, _, _)| k), in_lambda_params);
        let in_fn_header_top = fn_header.is_some_and(|(base_len, _)| delim_stack.len() == base_len);

        if start_new_line {
            if !at_line_start {
                out.push('\n');
            }
            let blanks = gap.trailing_blank_lines;
            if emitted_anything
                && !last_was_lbrace
                && !last_was_outer_doc
                && !is_close_delim(&tok.kind)
                && blanks >= 1
            {
                out.push('\n');
            }

            let mut line_spaces = if is_close_delim(&tok.kind) {
                delim_stack.last().map(|f| f.close_spaces).unwrap_or(0)
            } else if in_fn_header_top && matches!(tok.kind, TokenKind::LBrace) {
                fn_header.map(|(_, base)| base).unwrap_or(body_spaces)
            } else if in_fn_header_top
                || matches!(tok.kind, TokenKind::Requires | TokenKind::Ensures)
            {
                fn_header
                    .map(|(_, base)| base + 2)
                    .unwrap_or(body_spaces + 2)
            } else {
                body_spaces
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
                line_spaces += 2;
            }
            cur_line_spaces = line_spaces;

            if line_has_multiline_str(src, tokens, idx) {
                out.push_str(orig_leading_ws(src, tok.span.start));
            } else {
                push_spaces(&mut out, line_spaces);
            }
        } else if let Some((pk, pr, _)) = prev_tok {
            if needs_space_between(pk, pr, &tok.kind, cur_role, in_use_stmt, config) {
                out.push(' ');
            }
        }

        // Record column of opening `|` / `||` for `LambdaBodyIndent::ParamAlign`.
        if matches!(cur_role, TokRole::LambdaOpen | TokRole::ZeroArgLambda) {
            last_lambda_pipe_col = Some(current_output_col(&out));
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
            fn_header = Some((delim_stack.len(), cur_line_spaces));
        } else if in_fn_header_top && matches!(tok.kind, TokenKind::LBrace | TokenKind::Semi) {
            fn_header = None;
        }

        match cur_role {
            TokRole::LambdaOpen => in_lambda_params = true,
            TokRole::LambdaClose => in_lambda_params = false,
            _ => {}
        }

        let is_lambda_block_open = matches!(tok.kind, TokenKind::LBrace)
            && prev_tok.is_some_and(|(_, pr, _)| {
                matches!(pr, TokRole::LambdaClose | TokRole::ZeroArgLambda)
            });

        last_closed_lambda_brace = false;
        if is_open_delim(&tok.kind) {
            let frame = if is_lambda_block_open
                && config.lambda_body_indent == LambdaBodyIndent::ParamAlign
            {
                let anchor = last_lambda_pipe_col.unwrap_or(cur_line_spaces);
                DelimFrame {
                    body_spaces: anchor + 2,
                    close_spaces: anchor,
                    is_lambda_block: true,
                }
            } else {
                let (body, close) = match config.lambda_delim_indent {
                    LambdaDelimIndent::Grouped => (cur_line_spaces + 2, cur_line_spaces),
                    LambdaDelimIndent::PerDelim => (body_spaces + 2, body_spaces),
                };
                DelimFrame {
                    body_spaces: body,
                    close_spaces: close,
                    is_lambda_block: is_lambda_block_open,
                }
            };
            delim_stack.push(frame);
        } else if is_close_delim(&tok.kind) {
            if let Some(popped) = delim_stack.pop() {
                last_closed_lambda_brace =
                    matches!(tok.kind, TokenKind::RBrace) && popped.is_lambda_block;
            }
        }

        if is_lambda_block_open {
            last_lambda_pipe_col = None;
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

/// Finds the matching closing delimiter index starting from an opening `(`, `[`, or `{`.
fn find_matching_close(tokens: &[Token], open_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, tok) in tokens.iter().enumerate().skip(open_idx) {
        if is_open_delim(&tok.kind) {
            depth += 1;
        } else if is_close_delim(&tok.kind) {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

fn gap_has_comment(src: &str, start: usize, end: usize) -> bool {
    src[start..end].contains("//")
}

fn slice_has_multiline_str(src: &str, tokens: &[Token]) -> bool {
    tokens
        .iter()
        .any(|t| t.kind != TokenKind::Eof && is_multiline_str_raw(&src[t.span.start..t.span.end]))
}

/// Pass 2: wraps/collapses dot-call chains according to `chain_max_calls_per_line`,
/// `chain_first_line_max_width`, and `max_line_width`.
///
/// Supports chains whose **final** segment ends with a multi-line closure block (`{ ... }`):
/// - Case A (header through `{` fits within `chain_max_calls_per_line`, `chain_first_line_max_width`,
///   and `max_line_width`): collapse chain header onto one line.
/// - Case B (header too long, `receiver.first_call()` fits within `chain_first_line_max_width`):
///   keep `receiver.first_call()` on line 1 and break before the second `.call()`.
/// - Case C (even `receiver.first_call()` exceeds `chain_first_line_max_width`):
///   break before the first `.call()` (style 1).
///
/// Backs off cleanly when a chain header contains inline `//` comments, multiline
/// string tokens, or multiline non-final segments.
fn wrap_dot_chains(file_name: &str, src: &str, config: &FmtConfig) -> (String, bool) {
    let line_index = LineIndex::new(src);
    let (tokens, diags) = Lexer::new(file_name, src, &line_index).tokenize();
    if !diags.is_empty() {
        return (src.to_string(), false);
    }

    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i].kind == TokenKind::Eof {
            break;
        }
        if !matches!(
            tokens[i].kind,
            TokenKind::LowerIdent(_)
                | TokenKind::UpperIdent(_)
                | TokenKind::LParen
                | TokenKind::LBracket
                | TokenKind::IntLit(_, _)
                | TokenKind::FloatLit(_, _)
                | TokenKind::StringLit(_)
                | TokenKind::InterpString(_)
        ) {
            i += 1;
            continue;
        }

        let recv_start_tok = i;
        let Some(mut cur) = consume_chain_receiver(&tokens, i) else {
            i += 1;
            continue;
        };

        // Collect consecutive `.method[...](...)` call segments.
        let mut segments: Vec<(usize, usize)> = Vec::new();
        while cur + 2 < tokens.len() && tokens[cur].kind == TokenKind::Dot {
            let dot_idx = cur;
            let name_idx = cur + 1;
            if !matches!(tokens[name_idx].kind, TokenKind::LowerIdent(_)) {
                break;
            }
            let mut after_name = name_idx + 1;
            if after_name < tokens.len() && tokens[after_name].kind == TokenKind::LBracket {
                if let Some(close_br) = find_matching_close(&tokens, after_name) {
                    after_name = close_br + 1;
                } else {
                    break;
                }
            }
            if after_name < tokens.len() && tokens[after_name].kind == TokenKind::LParen {
                if let Some(close_p) = find_matching_close(&tokens, after_name) {
                    segments.push((dot_idx, close_p));
                    cur = close_p + 1;
                    continue;
                }
            }
            break;
        }

        if segments.len() < 2 {
            i = recv_start_tok + 1;
            continue;
        }

        let chain_start_byte = tokens[recv_start_tok].span.start;
        let last_seg = *segments.last().unwrap();
        let recv_end_tok = segments[0].0 - 1;
        let recv_slice = &src[chain_start_byte..tokens[recv_end_tok].span.end];
        if recv_slice.contains('\n') {
            i = last_seg.1 + 1;
            continue;
        }

        // All non-final segments must be single-line.
        let non_final_multiline = segments[..segments.len() - 1]
            .iter()
            .any(|&(ds, de)| src[tokens[ds].span.start..tokens[de].span.end].contains('\n'));
        if non_final_multiline {
            i = last_seg.1 + 1;
            continue;
        }

        // Check whether the final segment is a trailing multi-line closure (`... { \n ... }`).
        let last_raw = &src[tokens[last_seg.0].span.start..tokens[last_seg.1].span.end];
        let last_is_multiline = last_raw.contains('\n');
        let (last_header_end_byte, last_header_tok_idx) = if last_is_multiline {
            let Some(brace_idx) = find_trailing_closure_open_brace(&tokens, last_seg.0, last_seg.1)
            else {
                i = last_seg.1 + 1;
                continue;
            };
            let brace_end = tokens[brace_idx].span.end;
            let hdr_slice = &src[tokens[last_seg.0].span.start..brace_end];
            if hdr_slice.contains('\n') {
                i = last_seg.1 + 1;
                continue;
            }
            (brace_end, brace_idx)
        } else {
            (tokens[last_seg.1].span.end, last_seg.1)
        };

        // Safe back-off: comments or multiline strings anywhere inside the chain header.
        let header_toks = &tokens[recv_start_tok..=last_header_tok_idx];
        if gap_has_comment(src, chain_start_byte, last_header_end_byte)
            || slice_has_multiline_str(src, header_toks)
        {
            i = last_seg.1 + 1;
            continue;
        }

        let line_start = src[..chain_start_byte]
            .rfind('\n')
            .map(|p| p + 1)
            .unwrap_or(0);
        let line_prefix = &src[line_start..chain_start_byte];
        let recv_indent = orig_leading_ws(src, chain_start_byte);
        let seg_indent = format!("{recv_indent}  ");

        let raw_header = &src[chain_start_byte..last_header_end_byte];
        let header_already_multiline = raw_header.contains('\n');

        let seg_header_text = |idx: usize| -> &str {
            let (ds, de) = segments[idx];
            if idx + 1 == segments.len() {
                &src[tokens[ds].span.start..last_header_end_byte]
            } else {
                &src[tokens[ds].span.start..tokens[de].span.end]
            }
        };

        let first_seg_text = seg_header_text(0);
        let first_line_width = line_prefix.chars().count()
            + recv_slice.chars().count()
            + first_seg_text.chars().count();
        let full_header_width = line_prefix.chars().count()
            + recv_slice.chars().count()
            + (0..segments.len())
                .map(|k| seg_header_text(k).chars().count())
                .sum::<usize>();

        let calls_exceed = config.chain_max_calls_per_line > 0
            && segments.len() > config.chain_max_calls_per_line;
        let width_exceed =
            config.max_line_width > 0 && full_header_width > config.max_line_width;
        let first_line_fits = config.chain_first_line_max_width > 0
            && first_line_width <= config.chain_first_line_max_width;
        let full_fits_first_line = config.chain_first_line_max_width == 0
            || full_header_width <= config.chain_first_line_max_width;

        let replacement = if !last_is_multiline {
            if !header_already_multiline && !calls_exceed && !width_exceed {
                i = last_seg.1 + 1;
                continue;
            }
            let mut r = String::from(recv_slice);
            for k in 0..segments.len() {
                let txt = seg_header_text(k);
                if k == 0 && first_line_fits {
                    r.push_str(txt);
                } else {
                    r.push('\n');
                    r.push_str(&seg_indent);
                    r.push_str(txt);
                }
            }
            r
        } else if !calls_exceed && !width_exceed && full_fits_first_line {
            // Case A: collapse entire chain header through `{` onto one line.
            let mut r = String::from(recv_slice);
            for k in 0..segments.len() {
                r.push_str(seg_header_text(k));
            }
            r
        } else if first_line_fits {
            // Case B: keep `receiver.first_call()` on line 1; break subsequent calls.
            let mut r = String::from(recv_slice);
            r.push_str(first_seg_text);
            for k in 1..segments.len() {
                r.push('\n');
                r.push_str(&seg_indent);
                r.push_str(seg_header_text(k));
            }
            r
        } else {
            // Case C: break before first `.call()` (style 1).
            let mut r = String::from(recv_slice);
            for k in 0..segments.len() {
                r.push('\n');
                r.push_str(&seg_indent);
                r.push_str(seg_header_text(k));
            }
            r
        };

        if replacement != raw_header {
            edits.push((chain_start_byte, last_header_end_byte, replacement));
        }

        i = last_seg.1 + 1;
    }

    let changed = !edits.is_empty();
    (apply_byte_edits(src, edits), changed)
}

/// Finds the opening `{` of a trailing closure block inside `tokens[seg_start..=seg_end]`
/// (where `seg_end` is the closing `)` of the `.call(...)` segment).
fn find_trailing_closure_open_brace(
    tokens: &[Token],
    seg_start: usize,
    seg_end: usize,
) -> Option<usize> {
    // Expect `})` at the end of the call segment (last token is `)`, token before is `}`).
    if seg_end < seg_start + 2 || tokens[seg_end].kind != TokenKind::RParen {
        return None;
    }
    if tokens[seg_end - 1].kind != TokenKind::RBrace {
        return None;
    }
    // Walk backwards from `seg_end - 1` to locate its matching `{`.
    let mut depth = 0usize;
    for idx in (seg_start..seg_end).rev() {
        let k = &tokens[idx].kind;
        if is_close_delim(k) {
            depth += 1;
        } else if is_open_delim(k) {
            depth = depth.saturating_sub(1);
            if depth == 0 && *k == TokenKind::LBrace {
                return Some(idx);
            }
        }
    }
    None
}

fn consume_chain_receiver(tokens: &[Token], start: usize) -> Option<usize> {
    let mut cur = match tokens[start].kind {
        TokenKind::LowerIdent(_) | TokenKind::UpperIdent(_) => {
            let mut p = start + 1;
            while p + 1 < tokens.len()
                && tokens[p].kind == TokenKind::ColonColon
                && matches!(
                    tokens[p + 1].kind,
                    TokenKind::LowerIdent(_) | TokenKind::UpperIdent(_)
                )
            {
                p += 2;
            }
            p
        }
        TokenKind::LParen | TokenKind::LBracket => find_matching_close(tokens, start)? + 1,
        TokenKind::IntLit(_, _)
        | TokenKind::FloatLit(_, _)
        | TokenKind::StringLit(_)
        | TokenKind::InterpString(_) => start + 1,
        _ => return None,
    };

    // Allow trailing call/index directly on receiver (e.g., `foo(a).bar().baz()`).
    while cur < tokens.len() {
        if tokens[cur].kind == TokenKind::LParen {
            cur = find_matching_close(tokens, cur)? + 1;
        } else if tokens[cur].kind == TokenKind::LBracket {
            cur = find_matching_close(tokens, cur)? + 1;
        } else {
            break;
        }
    }
    Some(cur)
}

/// Pass 3: formats `fn` declaration headers progressively:
/// 1. Single line (`fn name(params) -> Ret with(...) {`) when fitting within `max_line_width`.
/// 2. Break `with(...)` and `-> Ret` (+2 spaces) before breaking the parameter list.
/// 3. Wrap `(...)` using `fn_param_layout` / `trailing_comma` when `fn name(params)` still exceeds `max_line_width`.
/// 4. Place opening `{` on its own line aligned with `fn` whenever the signature spans 2+ lines.
///
/// Backs off cleanly when the header contains inline `//` comments or multiline string literals.
fn format_fn_params(file_name: &str, src: &str, config: &FmtConfig) -> String {
    let line_index = LineIndex::new(src);
    let (tokens, diags) = Lexer::new(file_name, src, &line_index).tokenize();
    if !diags.is_empty() {
        return src.to_string();
    }

    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i].kind != TokenKind::Fn {
            i += 1;
            continue;
        }
        // Only match `fn` declarations (`fn name...`), never `fn(...)` types.
        if !matches!(tokens.get(i + 1).map(|t| &t.kind), Some(TokenKind::LowerIdent(_))) {
            i += 1;
            continue;
        }
        let fn_tok_start = tokens[i].span.start;
        let mut cur = i + 2;
        if cur < tokens.len() && tokens[cur].kind == TokenKind::LBracket {
            if let Some(close_br) = find_matching_close(&tokens, cur) {
                cur = close_br + 1;
            } else {
                i += 1;
                continue;
            }
        }
        if cur >= tokens.len() || tokens[cur].kind != TokenKind::LParen {
            i += 1;
            continue;
        }
        let lparen = cur;
        let Some(rparen) = find_matching_close(&tokens, lparen) else {
            i += 1;
            continue;
        };

        let open_byte = tokens[lparen].span.start;
        let inner_toks = &tokens[lparen + 1..rparen];

        // Scan optional `-> Ret`, `with(...)`, and `requires`/`ensures` up to `{` or `;`.
        let mut scan = rparen + 1;
        let mut ret_single_opt: Option<String> = None;
        if tokens.get(scan).map(|t| &t.kind) == Some(&TokenKind::Arrow) {
            let r_start = tokens[scan].span.start;
            scan += 1;
            let mut nested_r = 0usize;
            while scan < tokens.len() && tokens[scan].kind != TokenKind::Eof {
                let k = &tokens[scan].kind;
                if nested_r == 0
                    && matches!(
                        k,
                        TokenKind::With
                            | TokenKind::Requires
                            | TokenKind::Ensures
                            | TokenKind::LBrace
                            | TokenKind::Semi
                    )
                {
                    break;
                }
                if is_open_delim(k) {
                    nested_r += 1;
                } else if is_close_delim(k) {
                    nested_r = nested_r.saturating_sub(1);
                }
                scan += 1;
            }
            if scan > 0 && tokens[scan - 1].span.end > r_start {
                let r_end = tokens[scan - 1].span.end;
                ret_single_opt = Some(normalize_inline_ws(src[r_start..r_end].trim()));
            }
        }

        let mut with_single_opt: Option<String> = None;
        if tokens.get(scan).map(|t| &t.kind) == Some(&TokenKind::With) {
            let w_start = tokens[scan].span.start;
            if tokens.get(scan + 1).map(|t| &t.kind) == Some(&TokenKind::LParen) {
                if let Some(close_w) = find_matching_close(&tokens, scan + 1) {
                    let w_end = tokens[close_w].span.end;
                    with_single_opt = Some(normalize_inline_ws(src[w_start..w_end].trim()));
                    scan = close_w + 1;
                } else {
                    i += 1;
                    continue;
                }
            } else {
                i += 1;
                continue;
            }
        }

        let mut contracts: Vec<String> = Vec::new();
        while matches!(
            tokens.get(scan).map(|t| &t.kind),
            Some(TokenKind::Requires | TokenKind::Ensures)
        ) {
            let c_start = tokens[scan].span.start;
            scan += 1;
            let mut nested_c = 0usize;
            while scan < tokens.len() && tokens[scan].kind != TokenKind::Eof {
                let k = &tokens[scan].kind;
                if nested_c == 0
                    && matches!(
                        k,
                        TokenKind::Requires | TokenKind::Ensures | TokenKind::LBrace | TokenKind::Semi
                    )
                {
                    break;
                }
                if is_open_delim(k) {
                    nested_c += 1;
                } else if is_close_delim(k) {
                    nested_c = nested_c.saturating_sub(1);
                }
                scan += 1;
            }
            if scan > 0 && tokens[scan - 1].span.end > c_start {
                let c_end = tokens[scan - 1].span.end;
                contracts.push(normalize_inline_ws(src[c_start..c_end].trim()));
            }
        }

        let tail_tok_opt = tokens.get(scan).map(|t| &t.kind);
        let (header_end_byte, tail_is_brace) = match tail_tok_opt {
            Some(TokenKind::LBrace) => (tokens[scan].span.end, true),
            Some(TokenKind::Semi) => (tokens[scan].span.end, false),
            _ => {
                i += 1;
                continue;
            }
        };

        let header_toks = &tokens[i..=scan];
        if gap_has_comment(src, fn_tok_start, header_end_byte)
            || slice_has_multiline_str(src, header_toks)
            || slice_has_multiline_str(src, inner_toks)
        {
            i = scan + 1;
            continue;
        }

        // Split top-level comma-separated parameters.
        let mut params: Vec<String> = Vec::new();
        if rparen > lparen + 1 {
            let mut p_start = lparen + 1;
            let mut nested = 0usize;
            for (idx, tok) in tokens.iter().enumerate().take(rparen).skip(lparen + 1) {
                if is_open_delim(&tok.kind) {
                    nested += 1;
                } else if is_close_delim(&tok.kind) {
                    nested = nested.saturating_sub(1);
                } else if nested == 0 && tok.kind == TokenKind::Comma {
                    if idx > p_start {
                        let s = src[tokens[p_start].span.start..tokens[idx - 1].span.end].trim();
                        params.push(normalize_inline_ws(s));
                    }
                    p_start = idx + 1;
                }
            }
            if p_start < rparen {
                let s = src[tokens[p_start].span.start..tokens[rparen - 1].span.end].trim();
                if !s.is_empty() {
                    params.push(normalize_inline_ws(s));
                }
            }
        }

        let line_start = src[..fn_tok_start].rfind('\n').map(|p| p + 1).unwrap_or(0);
        let line_prefix = &src[line_start..fn_tok_start];
        let prefix_len = line_prefix.chars().count();
        let fn_indent = orig_leading_ws(src, fn_tok_start);
        let cont_indent = format!("{fn_indent}  ");

        let fn_prefix = normalize_inline_ws(src[fn_tok_start..open_byte].trim());
        let tail_single = if tail_is_brace { " {" } else { ";" };
        let tail_multiline = if tail_is_brace {
            format!("\n{fn_indent}{{")
        } else {
            ";".to_string()
        };

        let single_params = if params.is_empty() {
            "()".to_string()
        } else if config.trailing_comma == TrailingComma::Always {
            format!("({},)", params.join(", "))
        } else {
            format!("({})", params.join(", "))
        };
        let ret_part = ret_single_opt
            .as_deref()
            .map(|r| format!(" {r}"))
            .unwrap_or_default();
        let with_part = with_single_opt
            .as_deref()
            .map(|w| format!(" {w}"))
            .unwrap_or_default();

        let full_single = format!("{fn_prefix}{single_params}{ret_part}{with_part}{tail_single}");
        let raw_header = &src[fn_tok_start..header_end_byte];
        let max_w = config.max_line_width;
        let fits = |len: usize| max_w == 0 || len <= max_w;

        let replacement = if contracts.is_empty() && fits(prefix_len + full_single.chars().count()) {
            // Tier 1: entire signature fits on one line.
            full_single
        } else if params.is_empty() || fits(prefix_len + fn_prefix.chars().count() + single_params.chars().count()) {
            // Tier 2: keep `fn name(params)` on one line; break `-> Ret` and/or `with(...)` before `(...)`.
            let mut out = format!("{fn_prefix}{single_params}");
            let mut line_len = prefix_len + out.chars().count();
            let mut used_multiline = false;
            if let Some(ref r) = ret_single_opt {
                if fits(line_len + 1 + r.chars().count()) {
                    out.push(' ');
                    out.push_str(r);
                    line_len += 1 + r.chars().count();
                } else {
                    out.push('\n');
                    out.push_str(&cont_indent);
                    out.push_str(r);
                    line_len = cont_indent.chars().count() + r.chars().count();
                    used_multiline = true;
                }
            }
            if let Some(ref w) = with_single_opt {
                if fits(line_len + 1 + w.chars().count()) {
                    out.push(' ');
                    out.push_str(w);
                } else {
                    out.push('\n');
                    out.push_str(&cont_indent);
                    out.push_str(w);
                    used_multiline = true;
                }
            }
            for c in &contracts {
                out.push('\n');
                out.push_str(&cont_indent);
                out.push_str(c);
                used_multiline = true;
            }
            if used_multiline {
                out.push_str(&tail_multiline);
            } else {
                out.push_str(tail_single);
            }
            out
        } else {
            // Tier 3: wrap parameter list too, keeping `-> Ret` / `with(...)` / contracts indented +2,
            // and placing `{` on its own line aligned with `fn`.
            let add_trailing = config.trailing_comma != TrailingComma::Never;
            let mut out = format!("{fn_prefix}(\n");
            match config.fn_param_layout {
                FnParamLayout::Tall => {
                    for (idx, p) in params.iter().enumerate() {
                        out.push_str(&cont_indent);
                        out.push_str(p);
                        if idx + 1 < params.len() || add_trailing {
                            out.push(',');
                        }
                        out.push('\n');
                    }
                }
                FnParamLayout::Compact => {
                    let mut cur_line = cont_indent.clone();
                    for (idx, p) in params.iter().enumerate() {
                        let is_last = idx + 1 == params.len();
                        let piece_len = p.chars().count() + usize::from(!is_last || add_trailing);
                        let line_is_empty = cur_line.len() == cont_indent.len();
                        if !line_is_empty
                            && max_w > 0
                            && cur_line.chars().count() + 1 + piece_len > max_w
                        {
                            out.push_str(&cur_line);
                            out.push('\n');
                            cur_line.clear();
                            cur_line.push_str(&cont_indent);
                        } else if !line_is_empty {
                            cur_line.push(' ');
                        }
                        cur_line.push_str(p);
                        if !is_last || add_trailing {
                            cur_line.push(',');
                        }
                    }
                    if cur_line.len() > cont_indent.len() {
                        out.push_str(&cur_line);
                        out.push('\n');
                    }
                }
            }
            out.push_str(fn_indent);
            out.push(')');
            if let Some(ref r) = ret_single_opt {
                out.push('\n');
                out.push_str(&cont_indent);
                out.push_str(r);
            }
            if let Some(ref w) = with_single_opt {
                if ret_single_opt.is_some()
                    && fits(
                        cont_indent.chars().count()
                            + ret_single_opt.as_deref().unwrap_or("").chars().count()
                            + 1
                            + w.chars().count(),
                    )
                {
                    out.push(' ');
                    out.push_str(w);
                } else {
                    out.push('\n');
                    out.push_str(&cont_indent);
                    out.push_str(w);
                }
            }
            for c in &contracts {
                out.push('\n');
                out.push_str(&cont_indent);
                out.push_str(c);
            }
            out.push_str(&tail_multiline);
            out
        };

        if replacement != raw_header {
            edits.push((fn_tok_start, header_end_byte, replacement));
        }

        i = scan + 1;
    }

    apply_byte_edits(src, edits)
}

fn normalize_inline_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if matches!(ch, ' ' | '\t' | '\n' | '\r') {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn apply_byte_edits(src: &str, mut edits: Vec<(usize, usize, String)>) -> String {
    if edits.is_empty() {
        return src.to_string();
    }
    edits.sort_by_key(|(start, _, _)| *start);
    let mut out = String::with_capacity(src.len());
    let mut cursor = 0usize;
    for (start, end, repl) in edits {
        if start < cursor {
            continue;
        }
        out.push_str(&src[cursor..start]);
        out.push_str(&repl);
        cursor = end;
    }
    out.push_str(&src[cursor..]);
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

    fn assert_fmt_invariants_with(src: &str, is_stdlib: bool, config: &FmtConfig) -> String {
        let once = format_source_with_config("test.gob", src, is_stdlib, config)
            .expect("format pass 1");
        let twice = format_source_with_config("test.gob", &once, is_stdlib, config)
            .expect("format pass 2");
        assert_eq!(
            once, twice,
            "formatter is not idempotent!\n--- once ---\n{once}\n--- twice ---\n{twice}"
        );

        let li1 = LineIndex::new(src);
        let (toks1, d1) = Lexer::new("test.gob", src, &li1).tokenize();
        assert!(d1.is_empty());
        let li2 = LineIndex::new(&once);
        let (toks2, d2) = Lexer::new("test.gob", &once, &li2).tokenize();
        assert!(d2.is_empty());

        // Compare non-comma token slices (commas may change per `trailing_comma`).
        let slices1: Vec<String> = toks1
            .iter()
            .filter(|t| t.kind != TokenKind::Eof && t.kind != TokenKind::Comma)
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
            .filter(|t| t.kind != TokenKind::Eof && t.kind != TokenKind::Comma)
            .map(|t| once[t.span.start..t.span.end].to_string())
            .collect();
        assert_eq!(slices1, slices2, "token slices changed during formatting");

        let comments1 = extract_comments(src, &toks1);
        let comments2 = extract_comments(&once, &toks2);
        assert_eq!(comments1, comments2, "comments changed during formatting");

        once
    }

    fn assert_fmt_invariants(src: &str, is_stdlib: bool) -> String {
        assert_fmt_invariants_with(src, is_stdlib, &FmtConfig::default())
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
  let ys = xs.filter(|n| n > 0)
    .map(|n| n + y)
    .collect();
  len(ys) as i64
}
";
        assert_eq!(got, expected);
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
    fn indents_contract_clauses_and_collapses_short_multiline_fn_signatures() {
        let src = "\
fn get(n: i64) -> i64
requires n >= 0
ensures n >= 0
{
  n
}

fn _resolve_frame_positionals
  (
    specs: Vec[PosSpec],
    raw: Vec[String],
  )
  -> Result[Map[String, Vec[String]], CliError]
{
  let _ = (specs, raw);
  Err(CliError::MissingSubcommand(\"\"))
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

fn _resolve_frame_positionals(specs: Vec[PosSpec], raw: Vec[String]) -> Result[Map[String, Vec[String]], CliError] {
  let _ = (specs, raw);
  Err(CliError::MissingSubcommand(\"\"))
}
";
        assert_eq!(got, expected);

        // Tier 2: break `-> Ret` before breaking `(...)`, with `{` on a new line aligned with `fn`.
        let tier2_src = "\
fn _resolve_frame_opts
  (
    opts: Vec[OptSpec],
    parsed: Map[String, Vec[String]],
    env_vars: Map[String, String],
  )
  -> Result[Map[String, Vec[String]], CliError]
{
  let _ = (opts, parsed, env_vars);
  Err(CliError::MissingSubcommand(\"\"))
}
";
        assert_eq!(
            assert_fmt_invariants(tier2_src, false),
            "\
fn _resolve_frame_opts(opts: Vec[OptSpec], parsed: Map[String, Vec[String]], env_vars: Map[String, String])
  -> Result[Map[String, Vec[String]], CliError]
{
  let _ = (opts, parsed, env_vars);
  Err(CliError::MissingSubcommand(\"\"))
}
"
        );

        // Tier 2 with `with(...)`: keep `fn name(...) -> Ret` on line 1, wrap `with(...)`, `{` on new line.
        let tier2_with_src = "fn do_work(alpha: i64, beta: i64) -> i64 with(Console, Fs, Sys) {\n  alpha + beta\n}\n";
        let mid_w = FmtConfig {
            max_line_width: 45,
            ..FmtConfig::default()
        };
        assert_eq!(
            assert_fmt_invariants_with(tier2_with_src, false, &mid_w),
            "fn do_work(alpha: i64, beta: i64) -> i64\n  with(Console, Fs, Sys)\n{\n  alpha + beta\n}\n"
        );

        // Tier 3: very long signature wraps `(...)` too, keeping `-> Ret` indented +2 and `{` on new line.
        let long_src = "\
fn very_long_fn
  (
    alpha_param: i64,
    beta_param: i64,
  )
  -> Result[i64, String]
{
  Ok(alpha_param + beta_param)
}
";
        let narrow = FmtConfig {
            max_line_width: 40,
            ..FmtConfig::default()
        };
        assert_eq!(
            assert_fmt_invariants_with(long_src, false, &narrow),
            "\
fn very_long_fn(
  alpha_param: i64,
  beta_param: i64,
)
  -> Result[i64, String]
{
  Ok(alpha_param + beta_param)
}
"
        );
    }

    #[test]
    fn keeps_short_dot_chains_and_fold_blocks_attached() {
        let src = "\
fn _resolve_command_path(root: Command, path: Vec[String]) -> Command {
  path.drop(1usize).fold(root, |curr, seg| {
    match curr.subcommands.find(|sub| sub.name == seg) {
      Some(sub) -> _effective_command(curr, sub),
      None -> curr,
    }
  })
}

fn _bundle(c_len: usize, init_bundle: i64) -> i64 {
  let res = (0usize..c_len).foldb(init_bundle, |bst, ci| {
    let _ = ci;
    Continue(bst)
  });
  res
}
";
        let got = assert_fmt_invariants(src, false);
        assert_eq!(got, src);

        // Default chain_first_line_max_width = 60 keeps short first call on line 1 (style 2).
        let long_chain = "fn f(xs: Vec[i64]) -> Vec[i64] {\n  xs.map(|x| x + 1).filter(|x| x > 0).collect()\n}\n";
        assert_eq!(
            assert_fmt_invariants(long_chain, false),
            "fn f(xs: Vec[i64]) -> Vec[i64] {\n  xs.map(|x| x + 1)\n    .filter(|x| x > 0)\n    .collect()\n}\n"
        );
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
    fn rejects_invalid_syntax_without_mutating() {
        let bad = "fn broken( { {\n";
        let err = format_source("bad.gob", bad, false).expect_err("must fail parse gate");
        assert!(!err.is_empty());
    }

    #[test]
    fn colon_space_after_false_keeps_double_colon_tight() {
        let cfg = FmtConfig {
            colon_space_after: false,
            ..FmtConfig::default()
        };
        let src = "use std::io::Console;\nfn add(a: i64, b: i64) -> i64 {\n  a + b\n}\n";
        let got = assert_fmt_invariants_with(src, false, &cfg);
        assert_eq!(
            got,
            "use std::io::Console;\nfn add(a:i64, b:i64) -> i64 {\n  a + b\n}\n"
        );
    }

    #[test]
    fn dot_chain_wrapping_modes_and_idempotence() {
        let src = "fn f(xs: Vec[i64]) -> Vec[i64] {\n  xs.map(|x| x + 1).filter(|x| x > 0).collect()\n}\n";

        // Within chain_max_calls_per_line -> stays single line.
        let keep = FmtConfig {
            chain_max_calls_per_line: 3,
            ..FmtConfig::default()
        };
        assert_eq!(assert_fmt_invariants_with(src, false, &keep), src);

        // Exceeds chain_max_calls_per_line -> wraps ALL calls (style 1 when first_line_max_width == 0).
        let style1 = FmtConfig {
            chain_max_calls_per_line: 2,
            chain_first_line_max_width: 0,
            ..FmtConfig::default()
        };
        assert_eq!(
            assert_fmt_invariants_with(src, false, &style1),
            "fn f(xs: Vec[i64]) -> Vec[i64] {\n  xs\n    .map(|x| x + 1)\n    .filter(|x| x > 0)\n    .collect()\n}\n"
        );

        // Style 2 when first line fits within chain_first_line_max_width.
        let style2 = FmtConfig {
            chain_max_calls_per_line: 2,
            chain_first_line_max_width: 30,
            ..FmtConfig::default()
        };
        assert_eq!(
            assert_fmt_invariants_with(src, false, &style2),
            "fn f(xs: Vec[i64]) -> Vec[i64] {\n  xs.map(|x| x + 1)\n    .filter(|x| x > 0)\n    .collect()\n}\n"
        );

        // Too tight chain_first_line_max_width falls back to style 1.
        let style1_fallback = FmtConfig {
            chain_max_calls_per_line: 2,
            chain_first_line_max_width: 10,
            ..FmtConfig::default()
        };
        assert_eq!(
            assert_fmt_invariants_with(src, false, &style1_fallback),
            "fn f(xs: Vec[i64]) -> Vec[i64] {\n  xs\n    .map(|x| x + 1)\n    .filter(|x| x > 0)\n    .collect()\n}\n"
        );
    }

    #[test]
    fn lambda_config_combinations_and_idempotence() {
        let src = "fn demo(xs: Vec[i64]) -> Vec[i64] {\n  xs.map(|x| {\n    x + 1\n  })\n}\n";

        let per_delim = FmtConfig {
            lambda_delim_indent: LambdaDelimIndent::PerDelim,
            ..FmtConfig::default()
        };
        assert_eq!(
            assert_fmt_invariants_with(src, false, &per_delim),
            "fn demo(xs: Vec[i64]) -> Vec[i64] {\n  xs.map(|x| {\n      x + 1\n    })\n}\n"
        );

        let split = FmtConfig {
            lambda_closing: LambdaClosing::Split,
            ..FmtConfig::default()
        };
        assert_eq!(
            assert_fmt_invariants_with(src, false, &split),
            "fn demo(xs: Vec[i64]) -> Vec[i64] {\n  xs.map(|x| {\n    x + 1\n  }\n  )\n}\n"
        );

        let param_align = FmtConfig {
            lambda_body_indent: LambdaBodyIndent::ParamAlign,
            ..FmtConfig::default()
        };
        assert_eq!(
            assert_fmt_invariants_with(src, false, &param_align),
            "fn demo(xs: Vec[i64]) -> Vec[i64] {\n  xs.map(|x| {\n           x + 1\n         })\n}\n"
        );
    }

    #[test]
    fn fn_param_layout_and_trailing_comma_modes() {
        let src = "fn compute(alpha: i64, beta: i64, gamma: i64, delta: i64) -> i64 {\n  alpha + beta + gamma + delta\n}\n";

        let tall = FmtConfig {
            max_line_width: 45,
            fn_param_layout: FnParamLayout::Tall,
            trailing_comma: TrailingComma::Multiline,
            ..FmtConfig::default()
        };
        assert_eq!(
            assert_fmt_invariants_with(src, false, &tall),
            "fn compute(\n  alpha: i64,\n  beta: i64,\n  gamma: i64,\n  delta: i64,\n)\n  -> i64\n{\n  alpha + beta + gamma + delta\n}\n"
        );

        let compact = FmtConfig {
            max_line_width: 30,
            fn_param_layout: FnParamLayout::Compact,
            trailing_comma: TrailingComma::Never,
            ..FmtConfig::default()
        };
        assert_eq!(
            assert_fmt_invariants_with(src, false, &compact),
            "fn compute(\n  alpha: i64, beta: i64,\n  gamma: i64, delta: i64\n)\n  -> i64\n{\n  alpha + beta + gamma + delta\n}\n"
        );

        let always = FmtConfig {
            trailing_comma: TrailingComma::Always,
            ..FmtConfig::default()
        };
        let short_src = "fn add(a: i64, b: i64) -> i64 {\n  a + b\n}\n";
        assert_eq!(
            assert_fmt_invariants_with(short_src, false, &always),
            "fn add(a: i64, b: i64,) -> i64 {\n  a + b\n}\n"
        );
    }

    #[test]
    fn parses_fmt_toml_partial_and_rejects_invalid_keys_and_values() {
        // Missing [fmt] -> defaults
        let cfg_none = parse_gob_toml("[package]\nname = \"app\"\n").unwrap().fmt;
        assert_eq!(cfg_none, FmtConfig::default());

        // Partial [fmt] overrides only specified keys
        let cfg_part = parse_gob_toml(
            "[fmt]\ncolon_space_after = false\nchain_max_calls_per_line = 2\nlambda_closing = \"split\"\n",
        )
        .unwrap()
        .fmt;
        assert!(!cfg_part.colon_space_after);
        assert_eq!(cfg_part.chain_max_calls_per_line, 2);
        assert_eq!(cfg_part.lambda_closing, LambdaClosing::Split);
        assert_eq!(cfg_part.max_line_width, 120);
        assert_eq!(cfg_part.lambda_delim_indent, LambdaDelimIndent::Grouped);

        // Unknown key rejected
        let err_key = parse_gob_toml("[fmt]\nbogus_key = true\n").unwrap_err().to_string();
        assert!(err_key.contains("unknown key `bogus_key`"), "{err_key}");

        // Invalid enum value rejected
        let err_enum = parse_gob_toml("[fmt]\ntrailing_comma = \"sometimes\"\n")
            .unwrap_err()
            .to_string();
        assert!(err_enum.contains("invalid `trailing_comma`"), "{err_enum}");

        // Invalid integer type rejected
        let err_int = parse_gob_toml("[fmt]\nmax_line_width = -5\n")
            .unwrap_err()
            .to_string();
        assert!(err_int.contains("non-negative integer"), "{err_int}");

        // Invalid bool type rejected
        let err_bool = parse_gob_toml("[fmt]\ncolon_space_after = \"yes\"\n")
            .unwrap_err()
            .to_string();
        assert!(err_bool.contains("boolean"), "{err_bool}");
    }

    #[test]
    fn trailing_closure_chains_collapse_or_wrap_cases_a_b_c() {
        // Case A: split chain whose header fits within 60 chars collapses onto 1 line.
        let case_a_in = "\
fn _resolve_command_path(root: Command, path: Vec[String]) -> Command {
  path
    .drop(1usize)
    .fold(root, |curr, seg| {
      match curr.subcommands.find(|sub| sub.name == seg) {
        Some(sub) -> _effective_command(curr, sub),
        None -> curr,
      }
    })
}
";
        assert_eq!(
            assert_fmt_invariants(case_a_in, false),
            "\
fn _resolve_command_path(root: Command, path: Vec[String]) -> Command {
  path.drop(1usize).fold(root, |curr, seg| {
    match curr.subcommands.find(|sub| sub.name == seg) {
      Some(sub) -> _effective_command(curr, sub),
      None -> curr,
    }
  })
}
"
        );

        // Case B: longer `.fold(...)` header keeps `path.drop(1usize)` on line 1, wraps before `.fold`.
        let case_b_in = "\
fn _long_fold(root: Command, path: Vec[String]) -> Command {
  path.drop(1usize).fold(very_long_initial_accumulator_state, |curr, seg| {
    let _ = seg;
    curr
  })
}
";
        assert_eq!(
            assert_fmt_invariants(case_b_in, false),
            "\
fn _long_fold(root: Command, path: Vec[String]) -> Command {
  path.drop(1usize)
    .fold(very_long_initial_accumulator_state, |curr, seg| {
      let _ = seg;
      curr
    })
}
"
        );

        // Case C: when even `receiver.first_call()` exceeds `chain_first_line_max_width`, break before first `.`.
        let case_c_cfg = FmtConfig {
            chain_first_line_max_width: 12,
            ..FmtConfig::default()
        };
        assert_eq!(
            assert_fmt_invariants_with(case_a_in, false, &case_c_cfg),
            "\
fn _resolve_command_path(root: Command, path: Vec[String]) -> Command {
  path
    .drop(1usize)
    .fold(root, |curr, seg| {
      match curr.subcommands.find(|sub| sub.name == seg) {
        Some(sub) -> _effective_command(curr, sub),
        None -> curr,
      }
    })
}
"
        );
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
