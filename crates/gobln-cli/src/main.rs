mod client_entry;
mod config;
mod doc;
mod fmt;
mod native;
mod query;
mod repl;
mod runner;
mod scaffold;
mod web_fullstack;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use config::{ProjectKind, Target, find_gob_toml, resolve_config};
use doc::{DocArgs, DocFormat, run_doc_command};
use fmt::{FmtArgs, run_fmt_command};
use gobln_ir::{lower_program, lower_program_for_reactor};
use gobln_llvm::{EmitMode, OptLevel};
use gobln_syntax::stdlib::{stdlib_dir_override, stdlib_module_path_for_file};
use gobln_syntax::{Diagnostic, format_diagnostics_json, parse_source, parse_stdlib_source};
use gobln_typeck::check_program;
use gobln_wasm::{emit_wasm, emit_wasm_reactor};
use native::{
    NativeCompileError, build_native_executable, compile_native_cached,
    run_native_binary_with_args, run_native_tests,
};
use query::{QueryArgs, run_query_command};
use repl::run_repl_command;
use runner::{
    ArtifactKind, compile_cached, detect_artifact_kind, run_wasi_artifact_with_args,
    run_wasi_tests, run_wasi_wasm_with_args,
};
use scaffold::{scaffold_init, scaffold_new};

#[derive(Parser)]
#[command(
    name = "gob",
    version,
    about = "Gobln AI-native functional language compiler & runner"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum ErrorFormat {
    Human,
    Json,
}

/// Native LLVM optimization level for `--target native` (`--opt-level`).
#[derive(Clone, Copy, ValueEnum)]
enum OptLevelArg {
    #[value(name = "O0", alias = "0", alias = "o0")]
    O0,
    #[value(name = "O1", alias = "1", alias = "o1")]
    O1,
    #[value(name = "O2", alias = "2", alias = "o2")]
    O2,
    #[value(name = "O3", alias = "3", alias = "o3")]
    O3,
}

impl OptLevelArg {
    fn to_opt_level(self) -> OptLevel {
        match self {
            Self::O0 => OptLevel::O0,
            Self::O1 => OptLevel::O1,
            Self::O2 => OptLevel::O2,
            Self::O3 => OptLevel::O3,
        }
    }
}

#[derive(Subcommand)]
enum Command {
    /// Create a new gobln project directory with manifest, starter `src/main.gob`, and AI docs.
    New {
        /// Directory path for the new project.
        path: PathBuf,
        /// Optional package name (defaults to directory basename).
        #[arg(long)]
        name: Option<String>,
    },
    /// Initialize a gobln project in the current working directory.
    Init {
        /// Optional package name (defaults to current directory name).
        #[arg(long)]
        name: Option<String>,
        /// Overwrite an existing `gob.toml` and AI docs (never overwrites `src/main.gob`).
        #[arg(long)]
        force: bool,
    },
    /// Compile a `.gob` file or project for the resolved target (`llvm` by default).
    Build {
        /// Input `.gob` source file (optional inside a project with `gob.toml` + `src/main.gob`).
        input: Option<PathBuf>,
        /// Output binary path (defaults to `<input_stem>.wasm` / `<input_stem>`, or `target/<pkg>` in project mode).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Build target (`llvm`, `native`, `wasi`, or `web`; defaults to `gob.toml` or `llvm`).
        #[arg(long, value_enum)]
        target: Option<Target>,
        /// Diagnostic output format.
        #[arg(long, value_enum, default_value_t = ErrorFormat::Human)]
        error_format: ErrorFormat,
        /// Print lowered Typed IR to stdout.
        #[arg(long)]
        emit_ir: bool,
        /// Print optimized LLVM IR to stdout (for `--target native`).
        #[arg(long)]
        emit_llvm: bool,
        /// Emit a Core Wasm Reactor module (does not require `fn main()`).
        #[arg(long)]
        reactor: bool,
        /// Monomorphic top-level function name(s) to export in Reactor mode (comma-separated or repeated).
        #[arg(long, value_delimiter = ',')]
        export: Vec<String>,
        /// Native LLVM optimization level (`--target native` only; default `O2`).
        #[arg(long, value_enum, default_value_t = OptLevelArg::O2)]
        opt_level: OptLevelArg,
        /// Native LLVM CPU target (`--target native` only, e.g. `native`, `x86-64`, `znver3`; forwarded as `-mcpu=<cpu>` to `opt` and `llc`). Omit to keep the default x86-64 baseline.
        #[arg(long)]
        target_cpu: Option<String>,
    },
    /// Execute a Gobln project directory (defaults to `.`); use `gob exec <file>` for single files.
    Run {
        /// Optional project directory (defaults to `.`).
        dir: Option<PathBuf>,
        /// Execution target (`llvm`, `native`, `wasi`, or `web`; defaults to `gob.toml` or `llvm`). Compile-only; rejected for `.wasm`/`.cwasm`.
        #[arg(long, value_enum)]
        target: Option<Target>,
        /// Diagnostic output format.
        #[arg(long, value_enum, default_value_t = ErrorFormat::Human)]
        error_format: ErrorFormat,
        /// Bypass the on-disk source-hash artifact cache. Compile-only; rejected for `.wasm`/`.cwasm`.
        #[arg(long)]
        no_cache: bool,
        /// Allow unsafe deserialization of a locally built, trusted Wasmtime `.cwasm` precompiled module.
        #[arg(long)]
        allow_precompiled: bool,
        /// Arguments forwarded to the executed Gobln program (`Sys.args()`).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Execute a single `.gob` source file, `.wasm` binary, or trusted `.cwasm` artifact.
    ///
    /// Direct `.wasm`/`.cwasm` execution grants `gobln_host` capabilities with current-user OS permissions for any imported ops.
    /// `--allow-precompiled` is only for locally built, trusted Wasmtime `.cwasm` files.
    Exec {
        /// Path to a `.gob` source file, `.wasm` binary, or `.cwasm` precompiled module.
        input: PathBuf,
        /// Execution target (`llvm`, `native`, `wasi`, or `web`; defaults to `gob.toml` or `llvm`). Compile-only; rejected for `.wasm`/`.cwasm`.
        #[arg(long, value_enum)]
        target: Option<Target>,
        /// Diagnostic output format.
        #[arg(long, value_enum, default_value_t = ErrorFormat::Human)]
        error_format: ErrorFormat,
        /// Bypass the on-disk source-hash artifact cache. Compile-only; rejected for `.wasm`/`.cwasm`.
        #[arg(long)]
        no_cache: bool,
        /// Allow unsafe deserialization of a locally built, trusted Wasmtime `.cwasm` precompiled module.
        #[arg(long)]
        allow_precompiled: bool,
        /// Arguments forwarded to the executed Gobln program (`Sys.args()`).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Parse and type-check a `.gob` file or project without emitting a binary.
    Check {
        /// Input `.gob` source file (optional inside a project with `gob.toml` + `src/main.gob`).
        input: Option<PathBuf>,
        /// Diagnostic output format.
        #[arg(long, value_enum, default_value_t = ErrorFormat::Human)]
        error_format: ErrorFormat,
    },
    /// Run in-file `test "..." { ... }` unit tests for a `.gob` file or directory.
    Test {
        /// Optional `.gob` file or directory to search recursively (defaults to project root or current directory).
        path: Option<PathBuf>,
        /// Execution target (`llvm`, `native`, `wasi`, or `web`; defaults to `gob.toml` or `llvm`).
        #[arg(long, value_enum)]
        target: Option<Target>,
        /// Report / diagnostic output format.
        #[arg(long, value_enum, default_value_t = ErrorFormat::Human)]
        error_format: ErrorFormat,
    },
    /// Build offline HTML docs for a project (`target/doc/`), or generate/verify stdlib docs.
    Doc {
        /// Output format (`html` for offline HTML site, `ai-md` for `doc/ai/stdlib.md`, `md` for per-module Markdown).
        #[arg(long, value_enum)]
        format: Option<DocFormat>,
        /// Output file (`--format ai-md`) or directory (`--format html` / `--format md`).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Standard library source directory (defaults to `stdlib`).
        #[arg(long)]
        stdlib_dir: Option<PathBuf>,
        /// Include stdlib docs in HTML mode (allows HTML generation outside a `gob.toml` project), or run stdlib doctests with `--test`.
        #[arg(long)]
        stdlib: bool,
        /// Omit stdlib docs in HTML mode (project-only HTML; requires `gob.toml`).
        #[arg(long)]
        no_stdlib: bool,
        /// Open generated `index.html` in the default browser (HTML mode only; `BROWSER` env overrides).
        #[arg(long)]
        open: bool,
        /// Validate the compiler repository's stdlib docs (`doc/ai/stdlib.md`), doctests, and sync gates without modifying files. For user projects (e.g., `gob new`), run `gob doc` to build HTML docs.
        #[arg(long)]
        check: bool,
        /// Compile and run `# Examples` doctests (project `src/` inside a `gob.toml` project, or stdlib outside / with `--stdlib`).
        #[arg(long)]
        test: bool,
        /// Skip Gate 4 doctest execution when running `--check` (for fast drift/sync checks).
        #[arg(long)]
        skip_doctests: bool,
        /// Diagnostic output format.
        #[arg(long, value_enum, default_value_t = ErrorFormat::Human)]
        error_format: ErrorFormat,
    },
    /// Remove the current project's `target/` directory safely (resolved via `gob.toml`).
    Clean {
        /// Print what would be removed without deleting anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Look up stdlib symbols, built-in traits/types, modules, or search docs (read-only).
    Query {
        /// One or more symbol, trait, type, or module names to inspect.
        symbols: Vec<String>,
        /// Show full notes, extra sections, all examples, `file:line:col`, and full method signatures.
        #[arg(long)]
        full: bool,
        /// Emit structured JSON output (schema version 1).
        #[arg(long)]
        json: bool,
        /// Deterministic weighted keyword search across stdlib docs, traits, and built-in types.
        #[arg(long)]
        search: Option<String>,
        /// Maximum number of search results to show (requires `--search`, default 8).
        #[arg(long)]
        limit: Option<usize>,
        /// Emit deterministic 7-column TSV symbol table (or JSON array with `--json`).
        #[arg(long)]
        list: bool,
        /// Standard library source directory (defaults to `library/std` / `GOB_LIBRARY_DIR` / `GOB_STDLIB_DIR`).
        #[arg(long)]
        stdlib_dir: Option<PathBuf>,
        /// Disable `gob.toml` project auto-detection and query stdlib only.
        #[arg(long)]
        stdlib_only: bool,
    },
    /// Format `.gob` source files in place (lossless gap-preserving token formatter).
    Fmt {
        /// Check formatting without modifying files (exit 1 if changes are needed).
        #[arg(long)]
        check: bool,
        /// Read source from stdin and write formatted output to stdout (or check only with `--check`).
        #[arg(long)]
        stdin: bool,
        /// Optional `.gob` files or directories to format.
        paths: Vec<PathBuf>,
    },
    /// Start an interactive Gobln REPL session (3-layer buffer with atomic rollback).
    Repl,
}

fn print_diagnostics(diags: &[Diagnostic], format: ErrorFormat) {
    match format {
        ErrorFormat::Json => {
            eprintln!("{}", format_diagnostics_json(diags));
        }
        ErrorFormat::Human => {
            for d in diags {
                eprint!("{}", d.format_human());
            }
        }
    }
}

fn resolve_start_dir(input: &Path) -> PathBuf {
    input
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn parse_simple_toml_string(raw: &str, manifest: &Path, line_no: usize, key: &str) -> Result<String> {
    let trimmed = raw.trim();
    let quote = trimmed.chars().next().filter(|&c| c == '"' || c == '\'').ok_or_else(|| {
        anyhow::anyhow!(
            "{}:{}: `{key}` must be a quoted string path",
            manifest.display(),
            line_no
        )
    })?;
    let rest = &trimmed[quote.len_utf8()..];
    let Some(end) = rest.find(quote) else {
        bail!(
            "{}:{}: unterminated string for `{key}`",
            manifest.display(),
            line_no
        );
    };
    let trailing = rest[end + quote.len_utf8()..].trim();
    if !trailing.is_empty() && !trailing.starts_with('#') {
        bail!(
            "{}:{}: unexpected trailing text after `{key}` string",
            manifest.display(),
            line_no
        );
    }
    Ok(rest[..end].to_string())
}

fn parse_gobln_toml_entry(manifest: &Path, project_dir: &Path) -> Result<Option<PathBuf>> {
    let content = fs::read_to_string(manifest)
        .with_context(|| format!("failed to read `{}`", manifest.display()))?;
    for (idx, line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
            continue;
        }
        let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        if !matches!(key, "entry" | "main") {
            continue;
        }
        let val = parse_simple_toml_string(raw_val, manifest, line_no, key)?;
        if val.trim().is_empty() {
            bail!(
                "{}:{}: `{key}` path must not be empty",
                manifest.display(),
                line_no
            );
        }
        let entry_path = project_dir.join(val.trim());
        if !entry_path.is_file() {
            bail!(
                "{}:{}: `{key}` entry point `{}` does not exist",
                manifest.display(),
                line_no,
                entry_path.display()
            );
        }
        return Ok(Some(entry_path));
    }
    Ok(None)
}

/// Resolves the project entry point for `gob run [dir]` in deterministic order:
/// 1. `<dir>/gobln.toml` (`entry = "..."` or `main = "..."`)
/// 2. `<dir>/src/main.gob`
/// 3. `<dir>/main.gob`
fn resolve_project_dir_entry(dir: &Path) -> Result<PathBuf> {
    if dir.is_file() {
        bail!(
            "`{}` is a file, not a project directory; use `gob exec {}` to execute a single file",
            dir.display(),
            dir.display()
        );
    }
    if !dir.is_dir() {
        bail!("`{}` is not a directory", dir.display());
    }

    let manifest = dir.join("gobln.toml");
    if manifest.is_file()
        && let Some(entry) = parse_gobln_toml_entry(&manifest, dir)?
    {
        return Ok(entry);
    }

    let src_main = dir.join("src/main.gob");
    if src_main.is_file() {
        return Ok(src_main);
    }

    let root_main = dir.join("main.gob");
    if root_main.is_file() {
        return Ok(root_main);
    }

    bail!(
        "no entry point found in '{}'\n  expected: gobln.toml, src/main.gob, or main.gob",
        dir.display()
    )
}

fn resolve_entry_input(input: Option<PathBuf>) -> Result<(PathBuf, bool)> {
    if let Some(path) = input {
        return Ok((path, false));
    }
    let cwd = std::env::current_dir().context("failed to read current working directory")?;
    let Some(toml_path) = find_gob_toml(&cwd) else {
        bail!(
            "no input `.gob` file specified and no `gob.toml` found in current or parent directories (pass a file path or run `gob init`)"
        );
    };
    let root = toml_path.parent().unwrap_or(&cwd);
    let main_gob = root.join("src/main.gob");
    if main_gob.is_file() {
        Ok((main_gob, true))
    } else {
        bail!(
            "found `{}` but `{}` does not exist (pass an explicit `.gob` file path)",
            toml_path.display(),
            main_gob.display()
        );
    }
}

fn default_cache_dir(start_dir: &Path) -> PathBuf {
    if let Some(toml_path) = find_gob_toml(start_dir)
        && let Some(root) = toml_path.parent()
    {
        return root.join(".gob-cache");
    }
    std::env::temp_dir().join("gob-cache")
}

fn clean_project_target(cwd: &Path, dry_run: bool) -> Result<()> {
    let Some(toml_path) = find_gob_toml(cwd) else {
        bail!("no `gob.toml` found in current or parent directories");
    };
    let project_root = toml_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("cannot determine project root for `{}`", toml_path.display()))?;
    let target_dir = project_root.join("target");

    let meta = match fs::symlink_metadata(&target_dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("nothing to clean (`{}` does not exist)", target_dir.display());
            return Ok(());
        }
        Err(e) => {
            return Err(e).with_context(|| format!("failed to inspect `{}`", target_dir.display()));
        }
    };
    if meta.file_type().is_symlink() {
        bail!("refusing to delete symlink `{}`", target_dir.display());
    }
    if !meta.is_dir() {
        bail!("refusing to delete non-directory `{}`", target_dir.display());
    }

    let canon_root = fs::canonicalize(project_root)
        .with_context(|| format!("failed to canonicalize `{}`", project_root.display()))?;
    let canon_target = fs::canonicalize(&target_dir)
        .with_context(|| format!("failed to canonicalize `{}`", target_dir.display()))?;
    if !canon_target.starts_with(&canon_root) || canon_target == canon_root {
        bail!(
            "refusing to delete `{}`: resolved path is not strictly inside project root `{}`",
            canon_target.display(),
            canon_root.display()
        );
    }
    if canon_target == Path::new("/") {
        bail!("refusing to delete `/`");
    }
    if let Some(home_os) = std::env::var_os("HOME")
        && let Ok(canon_home) = fs::canonicalize(Path::new(&home_os))
        && canon_target == canon_home
    {
        bail!("refusing to delete home directory `{}`", canon_home.display());
    }

    if dry_run {
        println!("would remove `{}`", canon_target.display());
        return Ok(());
    }
    fs::remove_dir_all(&canon_target)
        .with_context(|| format!("failed to remove `{}`", canon_target.display()))?;
    println!("removed `{}`", canon_target.display());
    Ok(())
}

fn execute_input(
    input: PathBuf,
    target: Option<Target>,
    error_format: ErrorFormat,
    no_cache: bool,
    allow_precompiled: bool,
    args: &[String],
) -> ExitCode {
    let file_name = input.display().to_string();
    let raw_bytes = match fs::read(&input) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("failed to read `{file_name}`: {e}");
            return ExitCode::FAILURE;
        }
    };
    let prog_args: &[String] = if args.first().map(String::as_str) == Some("--") {
        &args[1..]
    } else {
        args
    };

    let artifact_kind = detect_artifact_kind(&raw_bytes);
    if artifact_kind != ArtifactKind::NotWasm {
        if target.is_some() {
            eprintln!(
                "error: `--target` is compile-only and cannot be used with a prebuilt `.wasm`/`.cwasm` artifact"
            );
            return ExitCode::FAILURE;
        }
        if no_cache {
            eprintln!(
                "error: `--no-cache` is compile-only and cannot be used with a prebuilt `.wasm`/`.cwasm` artifact"
            );
            return ExitCode::FAILURE;
        }
        match artifact_kind {
            ArtifactKind::Wasm if allow_precompiled => {
                eprintln!(
                    "error: `--allow-precompiled` is only for trusted Wasmtime `.cwasm` files (`.wasm` modules are validated safely without it)"
                );
                return ExitCode::FAILURE;
            }
            ArtifactKind::PrecompiledModule if !allow_precompiled => {
                eprintln!(
                    "error: refusing to load precompiled `.cwasm` module `{file_name}` without `--allow-precompiled`; pass `--allow-precompiled` only for locally built, trusted `.cwasm` files"
                );
                return ExitCode::FAILURE;
            }
            ArtifactKind::PrecompiledComponent => {
                eprintln!("error: WebAssembly Component binaries are not supported by `gob exec`");
                return ExitCode::FAILURE;
            }
            _ => {}
        }
        let mut wasi_args = Vec::with_capacity(1 + prog_args.len());
        wasi_args.push(file_name);
        wasi_args.extend(prog_args.iter().cloned());
        return match run_wasi_artifact_with_args(&raw_bytes, &wasi_args, allow_precompiled) {
            Ok(code) => ExitCode::from((code & 0xff) as u8),
            Err(e) => {
                eprintln!("runtime error: {e:#}");
                ExitCode::FAILURE
            }
        };
    }

    let is_binary_ext = input
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("wasm") || e.eq_ignore_ascii_case("cwasm"));
    if is_binary_ext {
        eprintln!(
            "error: `{file_name}` is neither a valid WebAssembly binary (`\\0asm`) nor a Wasmtime precompiled `.cwasm` module"
        );
        return ExitCode::FAILURE;
    }
    if allow_precompiled {
        eprintln!(
            "error: `--allow-precompiled` is only valid for trusted Wasmtime `.cwasm` files, not `.gob` source"
        );
        return ExitCode::FAILURE;
    }

    let source = match String::from_utf8(raw_bytes) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("failed to read `{file_name}` as UTF-8: {e}");
            return ExitCode::FAILURE;
        }
    };
    let start_dir = resolve_start_dir(&input);
    let resolved = match resolve_config(target, &start_dir) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let cache_path =
        (!no_cache && stdlib_dir_override().is_none()).then(|| default_cache_dir(&start_dir));

    match resolved.target {
        Target::Wasi => {
            let wasm = match compile_cached(
                &file_name,
                &source,
                resolved.target,
                cache_path.as_deref(),
            ) {
                Ok(bytes) => bytes,
                Err(diags) => {
                    print_diagnostics(&diags, error_format);
                    return ExitCode::FAILURE;
                }
            };

            let mut wasi_args = Vec::with_capacity(1 + prog_args.len());
            wasi_args.push(file_name.clone());
            wasi_args.extend(prog_args.iter().cloned());
            match run_wasi_wasm_with_args(&wasm, &wasi_args) {
                Ok(code) => ExitCode::from((code & 0xff) as u8),
                Err(e) => {
                    eprintln!("runtime error: {e:#}");
                    ExitCode::FAILURE
                }
            }
        }
        Target::Native => {
            let base_dir = resolved.config_dir.as_deref().unwrap_or(&start_dir);
            let (bin_path, is_temp) = match compile_native_cached(
                &file_name,
                &source,
                &resolved.ffi,
                base_dir,
                cache_path.as_deref(),
                OptLevel::O2,
                None,
            ) {
                Ok(res) => res,
                Err(NativeCompileError::Diagnostics(diags)) => {
                    print_diagnostics(&diags, error_format);
                    return ExitCode::FAILURE;
                }
                Err(NativeCompileError::Toolchain(e)) => {
                    eprintln!("error: {e:#}");
                    return ExitCode::FAILURE;
                }
            };
            let run_res = run_native_binary_with_args(&bin_path, prog_args);
            if is_temp {
                let _ = fs::remove_file(&bin_path);
            }
            match run_res {
                Ok(code) => ExitCode::from((code & 0xff) as u8),
                Err(e) => {
                    eprintln!("runtime error: {e:#}");
                    ExitCode::FAILURE
                }
            }
        }
        Target::Web => {
            eprintln!(
                "error: `gob exec` / `gob run` execute `--target llvm` (`native`) or `--target wasi` directly (resolved target: `{}`).",
                resolved.target.as_str()
            );
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::New { path, name } => match scaffold_new(&path, name.as_deref()) {
            Ok(pkg_name) => {
                println!("Created gobln package `{pkg_name}` at {}", path.display());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        },
        Command::Init { name, force } => {
            let cwd = match std::env::current_dir() {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("error: failed to read current working directory: {e}");
                    return ExitCode::FAILURE;
                }
            };
            match scaffold_init(&cwd, name.as_deref(), force) {
                Ok(pkg_name) => {
                    println!(
                        "Initialized gobln package `{pkg_name}` in {}",
                        cwd.display()
                    );
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Build {
            input,
            output,
            target,
            error_format,
            emit_ir,
            emit_llvm,
            reactor,
            export,
            opt_level,
            target_cpu,
        } => {
            if input.is_none()
                && let Ok(cwd) = std::env::current_dir()
                && let Ok(resolved) = resolve_config(target, &cwd)
                && matches!(
                    resolved.package.kind,
                    ProjectKind::WebFullstack | ProjectKind::WebFrontend
                )
                && let Some(project_root) = resolved.config_dir.as_deref()
            {
                let frontend_only = resolved.package.kind == ProjectKind::WebFrontend;
                return match web_fullstack::build_web_app(
                    project_root,
                    &resolved,
                    error_format,
                    frontend_only,
                ) {
                    Ok(artifacts) => {
                        if frontend_only {
                            println!("Built web-frontend app: {}", artifacts.dist_dir.display());
                        } else {
                            println!(
                                "Built web-fullstack app: {} ({} RPC endpoint(s))",
                                artifacts.dist_dir.display(),
                                artifacts.rpc_exports.len()
                            );
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("error: {e}");
                        ExitCode::FAILURE
                    }
                };
            }
            let (input, from_project) = match resolve_entry_input(input) {
                Ok(res) => res,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let start_dir = resolve_start_dir(&input);
            let resolved = match resolve_config(target, &start_dir) {
                Ok(cfg) => cfg,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::FAILURE;
                }
            };

            let file_name = input.display().to_string();
            let source = match fs::read_to_string(&input) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("failed to read `{file_name}`: {e}");
                    return ExitCode::FAILURE;
                }
            };

            let ast = match if stdlib_module_path_for_file(&file_name).is_some() {
                parse_stdlib_source(&file_name, &source)
            } else {
                parse_source(&file_name, &source)
            } {
                Ok(p) => p,
                Err(diags) => {
                    print_diagnostics(&diags, error_format);
                    return ExitCode::FAILURE;
                }
            };

            let typed = match check_program(&file_name, &source, &ast) {
                Ok(t) => t,
                Err(diags) => {
                    print_diagnostics(&diags, error_format);
                    return ExitCode::FAILURE;
                }
            };

            let is_reactor = reactor || !export.is_empty();
            if is_reactor && resolved.target == Target::Native {
                eprintln!(
                    "error: Reactor mode (`--reactor` / `--export`) is supported only for Wasm targets (`--target wasi` or `--target web`)"
                );
                return ExitCode::FAILURE;
            }

            let ir = if is_reactor {
                match lower_program_for_reactor(&typed, &export) {
                    Ok(m) => m,
                    Err(errs) => {
                        for e in errs {
                            eprintln!("error: {e}");
                        }
                        return ExitCode::FAILURE;
                    }
                }
            } else {
                lower_program(&typed)
            };
            if emit_ir {
                println!("{}", ir.dump());
            }

            let default_out_path = |ext: Option<&str>| -> PathBuf {
                if from_project && let Some(root) = resolved.config_dir.as_deref() {
                    let target_dir = root.join("target");
                    let _ = fs::create_dir_all(&target_dir);
                    let stem = resolved.package.name.as_deref().unwrap_or("main");
                    return match ext {
                        Some(e) => target_dir.join(format!("{stem}.{e}")),
                        None => target_dir.join(stem),
                    };
                }
                match ext {
                    Some(e) => input.with_extension(e),
                    None => input.with_extension(""),
                }
            };

            if resolved.target == Target::Native {
                let base_dir = resolved.config_dir.as_deref().unwrap_or(&start_dir);
                let out_path = output.unwrap_or_else(|| default_out_path(None));
                match build_native_executable(
                    &ir,
                    EmitMode::Executable,
                    opt_level.to_opt_level(),
                    target_cpu.as_deref(),
                    &resolved.ffi,
                    base_dir,
                    &out_path,
                ) {
                    Ok(opt_ll) => {
                        if emit_llvm {
                            println!("{opt_ll}");
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        eprintln!("error: {e}");
                        ExitCode::FAILURE
                    }
                }
            } else {
                if target_cpu.is_some() {
                    eprintln!(
                        "warning: `--target-cpu` only applies to `--target native`; ignoring for target `{}`",
                        resolved.target.as_str()
                    );
                }
                let wasm = if is_reactor {
                    emit_wasm_reactor(&ir)
                } else {
                    emit_wasm(&ir)
                };
                let out_path = output.unwrap_or_else(|| default_out_path(Some("wasm")));
                if let Err(e) = fs::write(&out_path, wasm) {
                    eprintln!("failed to write `{}`: {e}", out_path.display());
                    return ExitCode::FAILURE;
                }
                ExitCode::SUCCESS
            }
        }
        Command::Run {
            dir,
            target,
            error_format,
            no_cache,
            allow_precompiled,
            args,
        } => {
            let explicit_dir = dir.is_some();
            let target_dir = dir.unwrap_or_else(|| PathBuf::from("."));

            if target_dir.is_dir()
                && let Ok(resolved) = resolve_config(target, &target_dir)
                && matches!(
                    resolved.package.kind,
                    ProjectKind::WebFullstack | ProjectKind::WebFrontend
                )
                && let Some(project_root) = resolved.config_dir.as_deref()
            {
                let frontend_only = resolved.package.kind == ProjectKind::WebFrontend;
                return match web_fullstack::run_web_app(
                    project_root,
                    &resolved,
                    error_format,
                    frontend_only,
                ) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(e) => {
                        eprintln!("error: {e}");
                        ExitCode::FAILURE
                    }
                };
            }

            let entry = match resolve_project_dir_entry(&target_dir) {
                Ok(path) => path,
                Err(err) => {
                    // When invoked without an explicit directory, keep ancestor `gob.toml`
                    // discovery working for nested subdirectories of a `gob new` project.
                    if !explicit_dir
                        && let Ok((ancestor_main, true)) = resolve_entry_input(None)
                    {
                        ancestor_main
                    } else {
                        eprintln!("error: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            };
            execute_input(
                entry,
                target,
                error_format,
                no_cache,
                allow_precompiled,
                &args,
            )
        }
        Command::Exec {
            input,
            target,
            error_format,
            no_cache,
            allow_precompiled,
            args,
        } => execute_input(input, target, error_format, no_cache, allow_precompiled, &args),
        Command::Check {
            input,
            error_format,
        } => {
            let (input, _) = match resolve_entry_input(input) {
                Ok(res) => res,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let file_name = input.display().to_string();
            let source = match fs::read_to_string(&input) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("failed to read `{file_name}`: {e}");
                    return ExitCode::FAILURE;
                }
            };

            let ast = match if stdlib_module_path_for_file(&file_name).is_some() {
                parse_stdlib_source(&file_name, &source)
            } else {
                parse_source(&file_name, &source)
            } {
                Ok(p) => p,
                Err(diags) => {
                    print_diagnostics(&diags, error_format);
                    return ExitCode::FAILURE;
                }
            };

            if let Err(diags) = check_program(&file_name, &source, &ast) {
                print_diagnostics(&diags, error_format);
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Command::Test {
            path,
            target,
            error_format,
        } => {
            let target_path = path.unwrap_or_else(|| {
                let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                if let Some(toml_path) = find_gob_toml(&cwd)
                    && let Some(root) = toml_path.parent()
                    && root.join("src").is_dir()
                {
                    return root.to_path_buf();
                }
                PathBuf::from(".")
            });
            let start_dir = if target_path.is_dir() {
                target_path.clone()
            } else {
                resolve_start_dir(&target_path)
            };
            let resolved = match resolve_config(target, &start_dir) {
                Ok(cfg) => cfg,
                Err(e) => {
                    eprintln!("error: {e}");
                    return ExitCode::FAILURE;
                }
            };
            if resolved.target == Target::Web {
                eprintln!(
                    "error: `gob test` executes `--target wasi` or `--target native` directly (resolved target: `{}`).",
                    resolved.target.as_str()
                );
                return ExitCode::FAILURE;
            }

            let mut files = Vec::new();
            if target_path.is_file() {
                files.push(target_path);
            } else if target_path.is_dir() {
                collect_gob_files(&target_path, &mut files);
                files.sort();
            } else {
                eprintln!("failed to find `{}`", target_path.display());
                return ExitCode::FAILURE;
            }

            let base_dir = resolved.config_dir.as_deref().unwrap_or(&start_dir);
            let mut all_outcomes = Vec::new();
            let mut all_diags = Vec::new();
            for file in files {
                let file_name = file.display().to_string();
                let source = match fs::read_to_string(&file) {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("failed to read `{file_name}`: {e}");
                        return ExitCode::FAILURE;
                    }
                };
                match resolved.target {
                    Target::Wasi => match run_wasi_tests(&file_name, &source) {
                        Ok(outcomes) => all_outcomes.extend(outcomes),
                        Err(diags) => all_diags.extend(diags),
                    },
                    Target::Native => {
                        match run_native_tests(&file_name, &source, &resolved.ffi, base_dir) {
                            Ok(outcomes) => all_outcomes.extend(outcomes),
                            Err(NativeCompileError::Diagnostics(diags)) => all_diags.extend(diags),
                            Err(NativeCompileError::Toolchain(e)) => {
                                eprintln!("error: {e:#}");
                                return ExitCode::FAILURE;
                            }
                        }
                    }
                    Target::Web => unreachable!(),
                }
            }

            if !all_diags.is_empty() {
                print_diagnostics(&all_diags, error_format);
                return ExitCode::FAILURE;
            }

            let passed = all_outcomes.iter().filter(|o| o.passed).count();
            let failed = all_outcomes.len() - passed;

            match error_format {
                ErrorFormat::Json => {
                    let results: Vec<_> = all_outcomes
                        .iter()
                        .map(|o| {
                            serde_json::json!({
                              "file": o.file,
                              "name": o.name,
                              "status": if o.passed { "ok" } else { "failed" },
                              "error": o.error,
                            })
                        })
                        .collect();
                    let report = serde_json::json!({
                      "target": resolved.target.as_str(),
                      "passed": passed,
                      "failed": failed,
                      "results": results,
                    });
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&report).unwrap_or_default()
                    );
                }
                ErrorFormat::Human => {
                    for o in &all_outcomes {
                        if o.passed {
                            println!("test {} :: \"{}\" ... ok", o.file, o.name);
                        } else {
                            println!("test {} :: \"{}\" ... FAILED", o.file, o.name);
                            if let Some(err) = &o.error {
                                eprintln!("  {err}");
                            }
                        }
                    }
                    println!("\ntest result: {} passed; {} failed", passed, failed);
                }
            }

            if failed == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Command::Doc {
            format,
            output,
            stdlib_dir,
            stdlib,
            no_stdlib,
            open,
            check,
            test,
            skip_doctests,
            error_format,
        } => run_doc_command(DocArgs {
            format,
            output,
            stdlib_dir,
            stdlib,
            no_stdlib,
            open,
            check,
            test,
            skip_doctests,
            error_format,
        }),
        Command::Clean { dry_run } => {
            let cwd = match std::env::current_dir() {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("error: failed to read current working directory: {e}");
                    return ExitCode::FAILURE;
                }
            };
            match clean_project_target(&cwd, dry_run) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Query {
            symbols,
            full,
            json,
            search,
            limit,
            list,
            stdlib_dir,
            stdlib_only,
        } => run_query_command(QueryArgs {
            symbols,
            full,
            json,
            search,
            limit,
            list,
            stdlib_dir,
            stdlib_only,
        }),
        Command::Fmt {
            check,
            stdin,
            paths,
        } => run_fmt_command(FmtArgs {
            check,
            stdin,
            paths,
        }),
        Command::Repl => run_repl_command(),
    }
}

fn collect_gob_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "target" | ".git" | ".gob-cache" | "library" | "stdlib") {
                continue;
            }
            collect_gob_files(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("gob") {
            out.push(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let id = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "gobln_cli_run_dir_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir temp dir");
        dir
    }

    #[test]
    fn src_main_takes_precedence_over_root_main() {
        let dir = temp_dir("precedence");
        fs::create_dir_all(dir.join("src")).expect("mkdir src");
        fs::write(dir.join("src/main.gob"), "fn main() {}\n").expect("write src/main.gob");
        fs::write(dir.join("main.gob"), "fn main() {}\n").expect("write main.gob");

        let resolved = resolve_project_dir_entry(&dir).expect("resolve src/main.gob");
        assert_eq!(resolved, dir.join("src/main.gob"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn root_main_selected_when_src_main_absent() {
        let dir = temp_dir("root_main");
        fs::write(dir.join("main.gob"), "fn main() {}\n").expect("write main.gob");

        let resolved = resolve_project_dir_entry(&dir).expect("resolve main.gob");
        assert_eq!(resolved, dir.join("main.gob"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gobln_toml_entry_overrides_defaults_and_rejects_bad_paths() {
        let dir = temp_dir("gobln_toml");
        fs::create_dir_all(dir.join("src")).expect("mkdir src");
        fs::write(dir.join("src/main.gob"), "fn main() {}\n").expect("write src/main.gob");
        fs::write(dir.join("main.gob"), "fn main() {}\n").expect("write main.gob");
        fs::write(dir.join("custom.gob"), "fn main() {}\n").expect("write custom.gob");

        fs::write(
            dir.join("gobln.toml"),
            "[package]\nname = \"demo\"\nentry = \"custom.gob\"\n",
        )
        .expect("write gobln.toml entry");
        let resolved = resolve_project_dir_entry(&dir).expect("resolve entry from gobln.toml");
        assert_eq!(resolved, dir.join("custom.gob"));

        fs::write(dir.join("gobln.toml"), "main = \"custom.gob\"\n").expect("write main key");
        let resolved_main = resolve_project_dir_entry(&dir).expect("resolve main from gobln.toml");
        assert_eq!(resolved_main, dir.join("custom.gob"));

        fs::write(dir.join("gobln.toml"), "entry = \"\"\n").expect("write empty entry");
        let empty_err = resolve_project_dir_entry(&dir).expect_err("empty entry must fail");
        assert!(empty_err.to_string().contains("must not be empty"), "{empty_err}");

        fs::write(dir.join("gobln.toml"), "entry = \"missing.gob\"\n")
            .expect("write missing entry");
        let missing_err = resolve_project_dir_entry(&dir).expect_err("missing entry must fail");
        assert!(missing_err.to_string().contains("does not exist"), "{missing_err}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_dir_returns_explicit_error_listing_candidates() {
        let dir = temp_dir("empty");
        fs::write(dir.join("other.gob"), "fn main() {}\n").expect("write unrelated gob");

        let err = resolve_project_dir_entry(&dir)
            .expect_err("empty project must fail")
            .to_string();
        assert!(err.contains("no entry point found"), "{err}");
        assert!(err.contains("gobln.toml"), "{err}");
        assert!(err.contains("src/main.gob"), "{err}");
        assert!(err.contains("main.gob"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_path_returns_error_suggesting_gob_exec() {
        let dir = temp_dir("file_err");
        let file = dir.join("single.gob");
        fs::write(&file, "fn main() {}\n").expect("write single.gob");

        let err = resolve_project_dir_entry(&file)
            .expect_err("file path must be rejected")
            .to_string();
        assert!(err.contains("gob exec"), "{err}");
        assert!(err.contains("not a project directory"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_defaults_to_o2_without_target_cpu() {
        let cli = Cli::try_parse_from(["gob", "build", "--target", "native", "main.gob"])
            .expect("default build args must parse");
        let Command::Build {
            opt_level,
            target_cpu,
            ..
        } = cli.command
        else {
            panic!("expected Build command");
        };
        assert!(matches!(opt_level, OptLevelArg::O2));
        assert_eq!(opt_level.to_opt_level(), OptLevel::O2);
        assert!(target_cpu.is_none(), "default must omit --target-cpu");
        // Default opt/llc argument lists omit `-mcpu`.
        assert!(!target_cpu.is_some_and(|_| true));
    }

    #[test]
    fn build_parses_opt_level_and_target_cpu() {
        for (arg, want) in [
            ("O0", OptLevel::O0),
            ("0", OptLevel::O0),
            ("O1", OptLevel::O1),
            ("O2", OptLevel::O2),
            ("O3", OptLevel::O3),
            ("3", OptLevel::O3),
            ("o3", OptLevel::O3),
        ] {
            let cli = Cli::try_parse_from([
                "gob",
                "build",
                "--target",
                "native",
                "--opt-level",
                arg,
                "main.gob",
            ])
            .unwrap_or_else(|e| panic!("--opt-level {arg} must parse: {e}"));
            let Command::Build { opt_level, .. } = cli.command else {
                panic!("expected Build command");
            };
            assert_eq!(opt_level.to_opt_level(), want, "--opt-level {arg}");
        }

        let cli = Cli::try_parse_from([
            "gob",
            "build",
            "--target",
            "native",
            "--opt-level",
            "O3",
            "--target-cpu",
            "native",
            "main.gob",
        ])
        .expect("--target-cpu native must parse");
        let Command::Build {
            opt_level,
            target_cpu,
            ..
        } = cli.command
        else {
            panic!("expected Build command");
        };
        assert!(matches!(opt_level, OptLevelArg::O3));
        assert_eq!(target_cpu.as_deref(), Some("native"));

        // Named CPU targets forward verbatim.
        for cpu in ["x86-64", "znver3"] {
            let cli = Cli::try_parse_from([
                "gob",
                "build",
                "--target",
                "native",
                "--target-cpu",
                cpu,
                "main.gob",
            ])
            .expect("named CPU must parse");
            let Command::Build { target_cpu, .. } = cli.command else {
                panic!("expected Build command");
            };
            assert_eq!(target_cpu.as_deref(), Some(cpu));
        }
    }

    #[test]
    fn build_rejects_invalid_opt_level_loudly() {
        let err = match Cli::try_parse_from([
            "gob",
            "build",
            "--target",
            "native",
            "--opt-level",
            "O9",
            "main.gob",
        ]) {
            Ok(_) => panic!("--opt-level O9 must fail loudly"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("invalid value"), "{err}");
        assert!(err.contains("O9"), "{err}");
    }
}
