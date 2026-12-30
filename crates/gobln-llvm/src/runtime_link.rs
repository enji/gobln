//! Conditional runtime archive resolution and cached on-demand building (`libgobln_rt_<feature>.a`).
//!
//! Optional Rust-backed runtime crates (such as `gobln-rt-bigint`) are kept out of the core
//! `gobln-runtime` crate and linked **only** when their feature name appears in the post-DCE
//! `IrModule.required_runtime_features`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

/// Static registry mapping a runtime feature tag to its workspace runtime crate and archive name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeFeatureSpec {
    pub feature: &'static str,
    pub crate_name: &'static str,
    pub archive_name: &'static str,
    pub env_override: &'static str,
    pub sys_libs: &'static [&'static str],
}

pub const RUNTIME_FEATURE_SPECS: &[RuntimeFeatureSpec] = &[
    RuntimeFeatureSpec {
        feature: "bigint",
        crate_name: "gobln-rt-bigint",
        archive_name: "libgobln_rt_bigint.a",
        env_override: "GOBLN_RT_BIGINT_LIB",
        sys_libs: &[],
    },
    RuntimeFeatureSpec {
        feature: "regex",
        crate_name: "gobln-rt-regex",
        archive_name: "libgobln_rt_regex.a",
        env_override: "GOBLN_RT_REGEX_LIB",
        sys_libs: &[],
    },
    RuntimeFeatureSpec {
        feature: "sqlite",
        crate_name: "gobln-rt-sqlite",
        archive_name: "libgobln_rt_sqlite.a",
        env_override: "GOBLN_RT_SQLITE_LIB",
        sys_libs: &["sqlite3"],
    },
    RuntimeFeatureSpec {
        feature: "postgres",
        crate_name: "gobln-rt-postgres",
        archive_name: "libgobln_rt_postgres.a",
        env_override: "GOBLN_RT_POSTGRES_LIB",
        sys_libs: &[],
    },
    RuntimeFeatureSpec {
        feature: "hob",
        crate_name: "gobln-rt-hob-backend",
        archive_name: "libgobln_rt_hob_backend.a",
        env_override: "GOBLN_RT_HOB_LIB",
        #[cfg(target_os = "linux")]
        sys_libs: &[
            "wayland-client",
            "xkbcommon",
            "pangocairo-1.0",
            "pango-1.0",
            "cairo-gobject",
            "cairo",
            "harfbuzz",
            "gio-2.0",
            "gobject-2.0",
            "glib-2.0",
        ],
        #[cfg(not(target_os = "linux"))]
        sys_libs: &[],
    },
];

pub fn find_feature_spec(feature: &str) -> Option<&'static RuntimeFeatureSpec> {
    RUNTIME_FEATURE_SPECS.iter().find(|s| s.feature == feature)
}

fn workspace_root() -> Option<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
}

fn newest_mtime_in_dir(dir: &Path) -> Option<SystemTime> {
    let mut newest: Option<SystemTime> = None;
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        let t = if p.is_dir() {
            newest_mtime_in_dir(&p)
        } else {
            fs::metadata(&p).ok().and_then(|m| m.modified().ok())
        };
        if let Some(ts) = t {
            newest = Some(match newest {
                Some(prev) if prev >= ts => prev,
                _ => ts,
            });
        }
    }
    newest
}

/// Returns `true` if `archive` is strictly up to date relative to the feature crate's
/// `Cargo.toml` and `src/` directory (or if the crate source directory is not present, e.g. in a
/// standalone installed toolchain).
fn is_archive_fresh(archive: &Path, ws_root: Option<&Path>, crate_name: &str) -> bool {
    let Ok(arch_meta) = fs::metadata(archive) else {
        return false;
    };
    let Ok(arch_mtime) = arch_meta.modified() else {
        return true;
    };
    let Some(root) = ws_root else {
        return true;
    };
    let crate_dir = root.join("crates").join(crate_name);
    if !crate_dir.is_dir() {
        return true;
    }
    let toml_mtime = fs::metadata(crate_dir.join("Cargo.toml"))
        .ok()
        .and_then(|m| m.modified().ok());
    if let Some(tm) = toml_mtime
        && tm > arch_mtime
    {
        return false;
    }
    let src_mtime = newest_mtime_in_dir(&crate_dir.join("src"));
    if let Some(sm) = src_mtime
        && sm > arch_mtime
    {
        return false;
    }
    true
}

/// Locates or builds the cached static archive (`libgobln_rt_<feature>.a`) for an optional runtime
/// feature, automatically rebuilding it if the crate's `Cargo.toml` or `src/` files changed.
pub fn find_or_build_feature_runtime_lib(feature: &str) -> Result<PathBuf, String> {
    let Some(spec) = find_feature_spec(feature) else {
        return Err(format!("unknown runtime feature `{feature}`"));
    };

    if let Ok(p) = std::env::var(spec.env_override) {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Ok(pb);
        }
    }

    let ws_root = workspace_root();
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        candidates.push(exe_dir.join(spec.archive_name));
        if let Some(parent) = exe_dir.parent() {
            candidates.push(parent.join(spec.archive_name));
            candidates.push(parent.join("debug").join(spec.archive_name));
            candidates.push(parent.join("release").join(spec.archive_name));
        }
    }
    if let Some(ref root) = ws_root {
        candidates.push(root.join("target").join("debug").join(spec.archive_name));
        candidates.push(root.join("target").join("release").join(spec.archive_name));
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("target").join("debug").join(spec.archive_name));
        candidates.push(cwd.join("target").join("release").join(spec.archive_name));
    }

    for c in &candidates {
        if c.is_file() && is_archive_fresh(c, ws_root.as_deref(), spec.crate_name) {
            return Ok(c.clone());
        }
    }

    // On-demand cached build of the feature staticlib crate in the workspace root.
    if let Some(ref root) = ws_root {
        let status = Command::new("cargo")
            .args(["build", "--offline", "-p", spec.crate_name])
            .current_dir(root)
            .status()
            .map_err(|e| format!("failed to build `{}`: {e}", spec.crate_name))?;
        if status.success() {
            let built = root.join("target").join("debug").join(spec.archive_name);
            if built.is_file() {
                return Ok(built);
            }
        }
    }

    Err(format!(
        "could not locate `{}` for runtime feature `{feature}` (run `cargo build -p {}` or set `{}`)",
        spec.archive_name, spec.crate_name, spec.env_override
    ))
}

/// Resolves all required optional runtime static archives for the given post-DCE feature set.
/// Returns an empty list without touching disk or invoking Cargo when `features` is empty.
pub fn resolve_runtime_feature_libs(features: &BTreeSet<String>) -> Result<Vec<PathBuf>, String> {
    let mut libs = Vec::with_capacity(features.len());
    for feat in features {
        libs.push(find_or_build_feature_runtime_lib(feat)?);
    }
    Ok(libs)
}
