use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow, bail};
use gobln_ir::{IrModule, lower_program, lower_program_for_tests};
use gobln_llvm::{
    EmitMode, OptLevel, emit_native_object_with_cpu, find_feature_spec, resolve_runtime_feature_libs,
};
use gobln_syntax::stdlib::stdlib_module_path_for_file;
use gobln_syntax::{Diagnostic, parse_source, parse_stdlib_source};
use gobln_typeck::check_program;

use crate::config::FfiConfig;
use crate::runner::TestCaseOutcome;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_tmp_path(prefix: &str, ext: &str) -> PathBuf {
    let pid = std::process::id();
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    if ext.is_empty() {
        std::env::temp_dir().join(format!("gob_{prefix}_{pid}_{seq}"))
    } else {
        std::env::temp_dir().join(format!("gob_{prefix}_{pid}_{seq}.{ext}"))
    }
}

/// Locates `libgobln_runtime.a`, building it via `cargo build --offline -p gobln-runtime` if needed.
pub fn find_or_build_runtime_lib() -> Result<PathBuf> {
    if let Ok(p) = std::env::var("GOBLN_RUNTIME_LIB") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Ok(pb);
        }
    }

    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        candidates.push(exe_dir.join("libgobln_runtime.a"));
        if let Some(parent) = exe_dir.parent() {
            candidates.push(parent.join("libgobln_runtime.a"));
            candidates.push(parent.join("debug").join("libgobln_runtime.a"));
            candidates.push(parent.join("release").join("libgobln_runtime.a"));
        }
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(ws_root) = manifest_dir.parent().and_then(Path::parent) {
        candidates.push(
            ws_root
                .join("target")
                .join("debug")
                .join("libgobln_runtime.a"),
        );
        candidates.push(
            ws_root
                .join("target")
                .join("release")
                .join("libgobln_runtime.a"),
        );
    }

    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("target").join("debug").join("libgobln_runtime.a"));
        candidates.push(
            cwd.join("target")
                .join("release")
                .join("libgobln_runtime.a"),
        );
    }

    for c in &candidates {
        if c.is_file() {
            return Ok(c.clone());
        }
    }

    // Fallback: build `gobln-runtime` staticlib in the workspace root.
    if let Some(ws_root) = manifest_dir.parent().and_then(Path::parent) {
        let status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(ws_root)
            .status()
            .context("failed to build `gobln-runtime`")?;
        if status.success() {
            let built = ws_root
                .join("target")
                .join("debug")
                .join("libgobln_runtime.a");
            if built.is_file() {
                return Ok(built);
            }
        }
    }

    bail!(
        "could not locate `libgobln_runtime.a` (run `cargo build -p gobln-runtime` or set `GOBLN_RUNTIME_LIB`)"
    )
}

/// Deterministic 128-bit FNV-1a hash of native source + `[ffi]` config + C source contents
/// + native codegen options (`opt` level, target CPU), so cached binaries are never reused
/// across different option settings.
pub fn native_cache_key(
    source: &str,
    ffi: &FfiConfig,
    base_dir: &Path,
    opt: OptLevel,
    target_cpu: Option<&str>,
) -> String {
    const FNV_OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const FNV_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = FNV_OFFSET;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u128::from(b);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(FNV_PRIME);
    };

    feed(b"native-v2");
    feed(source.as_bytes());
    feed(match opt {
        OptLevel::O0 => b"opt:O0",
        OptLevel::O1 => b"opt:O1",
        OptLevel::O2 => b"opt:O2",
        OptLevel::O3 => b"opt:O3",
    });
    if let Some(cpu) = target_cpu {
        feed(b"cpu:");
        feed(cpu.as_bytes());
    }
    for l in &ffi.links {
        feed(l.as_bytes());
    }
    for sp in &ffi.search_paths {
        feed(sp.as_bytes());
    }
    for cs in &ffi.c_sources {
        feed(cs.as_bytes());
        let resolved = resolve_ffi_path(base_dir, cs);
        if let Ok(bytes) = fs::read(&resolved) {
            feed(&bytes);
        }
    }
    format!("{hash:032x}")
}

fn resolve_ffi_path(base_dir: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    }
}

/// Lowers `IrModule` -> LLVM IR -> optimized `.o`, compiles any `[ffi].c_sources`, and links with
/// `libgobln_runtime.a` + `[ffi].links`/`search_paths` into a native executable.
pub fn build_native_executable(
    ir: &IrModule,
    mode: EmitMode,
    opt: OptLevel,
    target_cpu: Option<&str>,
    ffi: &FfiConfig,
    base_dir: &Path,
    out_path: &Path,
) -> Result<String> {
    let runtime_lib = find_or_build_runtime_lib()?;
    let feature_libs =
        resolve_runtime_feature_libs(&ir.required_runtime_features).map_err(|e| anyhow!(e))?;
    let main_obj = unique_tmp_path("main", "o");
    let opt_ll = emit_native_object_with_cpu(ir, mode, opt, target_cpu, &main_obj)
        .map_err(|e| anyhow!(e))?;

    let mut temp_objs = vec![main_obj.clone()];
    for (idx, c_src) in ffi.c_sources.iter().enumerate() {
        let src_path = resolve_ffi_path(base_dir, c_src);
        let c_obj = unique_tmp_path(&format!("ffi_{idx}"), "o");
        let output = Command::new("clang")
            .args(["-c", "-O2", "-fPIC"])
            .arg(&src_path)
            .arg("-o")
            .arg(&c_obj)
            .output()
            .with_context(|| format!("failed to invoke `clang` for `{}`", src_path.display()))?;
        if !output.status.success() {
            for o in &temp_objs {
                let _ = fs::remove_file(o);
            }
            bail!(
                "failed to compile C source `{}`:\n{}",
                src_path.display(),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        temp_objs.push(c_obj);
    }

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = fs::create_dir_all(parent);
    }

    let mut link_cmd = Command::new("clang");
    for o in &temp_objs {
        link_cmd.arg(o);
    }
    for flib in &feature_libs {
        link_cmd.arg(flib);
    }
    link_cmd.arg(&runtime_lib);
    let hob_headless = std::env::var("GOBLN_RT_HOB_HEADLESS")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    for feat in &ir.required_runtime_features {
        if feat == "hob" && hob_headless {
            continue;
        }
        if let Some(spec) = find_feature_spec(feat) {
            for sys_lib in spec.sys_libs {
                link_cmd.arg(format!("-l{sys_lib}"));
            }
        }
    }
    for sp in &ffi.search_paths {
        let resolved = resolve_ffi_path(base_dir, sp);
        link_cmd.arg(format!("-L{}", resolved.display()));
    }
    for lib in &ffi.links {
        link_cmd.arg(format!("-l{lib}"));
    }
    link_cmd.args(["-lpthread", "-ldl", "-lm"]);
    link_cmd.arg("-o").arg(out_path);

    let link_out = link_cmd
        .output()
        .context("failed to invoke `clang` linker")?;

    for o in &temp_objs {
        let _ = fs::remove_file(o);
    }

    if !link_out.status.success() {
        bail!(
            "native link failed:\n{}",
            String::from_utf8_lossy(&link_out.stderr)
        );
    }

    Ok(opt_ll)
}

pub enum NativeCompileError {
    Diagnostics(Vec<Diagnostic>),
    Toolchain(anyhow::Error),
}

/// Compiles `.gob` source to a native executable, optionally using a source-hash binary cache.
pub fn compile_native_cached(
    file_name: &str,
    source: &str,
    ffi: &FfiConfig,
    base_dir: &Path,
    cache_dir: Option<&Path>,
    opt: OptLevel,
    target_cpu: Option<&str>,
) -> Result<(PathBuf, bool), NativeCompileError> {
    if let Some(dir) = cache_dir {
        let key = native_cache_key(source, ffi, base_dir, opt, target_cpu);
        let cached_bin = dir.join(format!("{key}.bin"));
        if cached_bin.is_file() {
            return Ok((cached_bin, false));
        }
        let ast = if stdlib_module_path_for_file(file_name).is_some() {
            parse_stdlib_source(file_name, source)
        } else {
            parse_source(file_name, source)
        }
        .map_err(NativeCompileError::Diagnostics)?;
        let typed =
            check_program(file_name, source, &ast).map_err(NativeCompileError::Diagnostics)?;
        let ir = lower_program(&typed);
        let _ = fs::create_dir_all(dir);
        let staging = dir.join(format!("{key}.{}.tmp", std::process::id()));
        build_native_executable(
            &ir,
            EmitMode::Executable,
            opt,
            target_cpu,
            ffi,
            base_dir,
            &staging,
        )
            .map_err(NativeCompileError::Toolchain)?;
        let _ = fs::rename(&staging, &cached_bin);
        return Ok((cached_bin, false));
    }

    let ast = if stdlib_module_path_for_file(file_name).is_some() {
        parse_stdlib_source(file_name, source)
    } else {
        parse_source(file_name, source)
    }
    .map_err(NativeCompileError::Diagnostics)?;
    let typed = check_program(file_name, source, &ast).map_err(NativeCompileError::Diagnostics)?;
    let ir = lower_program(&typed);
    let temp_bin = unique_tmp_path("run", "bin");
    build_native_executable(
        &ir,
        EmitMode::Executable,
        opt,
        target_cpu,
        ffi,
        base_dir,
        &temp_bin,
    )
        .map_err(NativeCompileError::Toolchain)?;
    Ok((temp_bin, true))
}

pub fn run_native_binary_with_args(bin_path: &Path, args: &[String]) -> Result<i32> {
    let status = Command::new(bin_path)
        .args(args)
        .status()
        .with_context(|| format!("failed to execute `{}`", bin_path.display()))?;
    if let Some(code) = status.code() {
        Ok(code)
    } else {
        bail!("native binary terminated abnormally: {status}")
    }
}

/// Compiles and runs all in-file `test "..." { ... }` blocks natively via LLVM + `gobln-runtime`.
pub fn run_native_tests(
    file_name: &str,
    source: &str,
    ffi: &FfiConfig,
    base_dir: &Path,
) -> Result<Vec<TestCaseOutcome>, NativeCompileError> {
    let ast = if stdlib_module_path_for_file(file_name).is_some() {
        parse_stdlib_source(file_name, source)
    } else {
        parse_source(file_name, source)
    }
    .map_err(NativeCompileError::Diagnostics)?;
    let typed = check_program(file_name, source, &ast).map_err(NativeCompileError::Diagnostics)?;
    let ir = lower_program_for_tests(&typed);
    if ir.tests.is_empty() {
        return Ok(Vec::new());
    }

    let runner_bin = unique_tmp_path("test_runner", "bin");
    build_native_executable(
        &ir,
        EmitMode::TestRunner,
        OptLevel::O2,
        None,
        ffi,
        base_dir,
        &runner_bin,
    )
    .map_err(NativeCompileError::Toolchain)?;

    let mut outcomes = Vec::with_capacity(ir.tests.len());
    for (idx, tc) in ir.tests.iter().enumerate() {
        match Command::new(&runner_bin).arg(idx.to_string()).output() {
            Ok(out) if out.status.success() => {
                outcomes.push(TestCaseOutcome {
                    file: file_name.to_string(),
                    name: tc.name.clone(),
                    passed: true,
                    error: None,
                });
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let err = if stderr.is_empty() {
                    format!("exited with status {}", out.status)
                } else {
                    stderr
                };
                outcomes.push(TestCaseOutcome {
                    file: file_name.to_string(),
                    name: tc.name.clone(),
                    passed: false,
                    error: Some(err),
                });
            }
            Err(e) => {
                outcomes.push(TestCaseOutcome {
                    file: file_name.to_string(),
                    name: tc.name.clone(),
                    passed: false,
                    error: Some(format!("failed to execute native test binary: {e}")),
                });
            }
        }
    }

    let _ = fs::remove_file(&runner_bin);
    Ok(outcomes)
}
