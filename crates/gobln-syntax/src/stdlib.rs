//! Build-time auto-embedded Gobln standard library sources and unified loader.
//!
//! `build.rs` scans `stdlib/**/*.gob` deterministically and generates:
//! - [`STDLIB_PRELUDE`]: contents of `stdlib/prelude.gob`
//! - [`STDLIB_TRAITS`]: contents of `stdlib/traits.gob`
//! - [`STDLIB_MODULES`]: lexicographically sorted `("std::<module>", source)` table
//!
//! All compiler stages (`gobln-typeck`, `gobln-doc`, `gobln-cli`) load standard
//! library sources through [`load_prelude_source`], [`load_traits_source`],
//! [`load_stdlib_module_source`], and [`load_all_stdlib_sources`], honoring the
//! optional `GOB_STDLIB_DIR` environment variable for development overrides
//! without rebuilding the compiler.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

include!(concat!(env!("OUT_DIR"), "/stdlib_generated.rs"));

/// Environment variable overriding embedded stdlib `.gob` sources from disk.
pub const GOB_STDLIB_DIR_ENV: &str = "GOB_STDLIB_DIR";

/// A discovered standard library `.gob` source entry used by `gob doc` and tooling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdlibSource {
    /// Display path used in diagnostics (e.g. `stdlib/iter.gob` or `<GOB_STDLIB_DIR>/iter.gob`).
    pub display_path: String,
    /// Path relative to the stdlib root using `/` separators (e.g. `iter.gob`, `net/http.gob`).
    pub rel_path: String,
    /// Canonical module path (`None` for `prelude.gob`, `Some("std::<...>")` otherwise).
    pub module_path: Option<String>,
    pub source: String,
}

/// Returns the non-empty `GOB_STDLIB_DIR` override path, if configured.
pub fn stdlib_dir_override() -> Option<PathBuf> {
    let val = std::env::var_os(GOB_STDLIB_DIR_ENV)?;
    if val.is_empty() {
        return None;
    }
    Some(PathBuf::from(val))
}

/// Maps a canonical stdlib module path (`"prelude"` or `"std::a::b"`) to its
/// stdlib-relative Unix file path (`"prelude.gob"` or `"a/b.gob"`).
pub fn stdlib_rel_path_for_module(module_path: &str) -> Option<String> {
    if module_path == "prelude" || module_path == "std::prelude" {
        return Some("prelude.gob".to_string());
    }
    if module_path == "traits" || module_path == "std::traits" {
        return None;
    }
    let rest = module_path.strip_prefix("std::")?;
    if rest.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for seg in rest.split("::") {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('/') || seg.contains('\\') {
            return None;
        }
        parts.push(seg);
    }
    Some(format!("{}.gob", parts.join("/")))
}

/// Maps a stdlib-relative Unix path (`"iter.gob"`, `"net/http.gob"`) to its
/// canonical module path (`"std::iter"`, `"std::net::http"`).
pub fn stdlib_module_path_for_rel(rel_unix: &str) -> String {
    let stem = rel_unix.strip_suffix(".gob").unwrap_or(rel_unix);
    let stem = stem.strip_prefix("std/").unwrap_or(stem);
    format!("std::{}", stem.replace('/', "::"))
}

/// If `file_path` refers to a `.gob` file inside `GOB_STDLIB_DIR` or a `stdlib/`
/// directory, returns its canonical stdlib module path (`"prelude"` or `"std::<...>"`).
pub fn stdlib_module_path_for_file(file_path: &str) -> Option<String> {
    let p = Path::new(file_path);
    if p.extension().and_then(|e| e.to_str()) != Some("gob") {
        return None;
    }
    if let Some(override_dir) = stdlib_dir_override()
        && let (Ok(canon_file), Ok(canon_dir)) =
            (fs::canonicalize(p), fs::canonicalize(&override_dir))
        && let Ok(rel) = canon_file.strip_prefix(&canon_dir)
    {
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let rel_unix = parts.join("/");
        return if rel_unix == "prelude.gob" || rel_unix == "std/prelude.gob" {
            Some("prelude".to_string())
        } else {
            Some(stdlib_module_path_for_rel(&rel_unix))
        };
    }
    let norm = file_path.replace('\\', "/");
    let rel = norm
        .strip_prefix("stdlib/")
        .or_else(|| norm.rsplit_once("/stdlib/").map(|(_, r)| r))?;
    if rel == "prelude.gob" || rel == "std/prelude.gob" {
        Some("prelude".to_string())
    } else {
        Some(stdlib_module_path_for_rel(rel))
    }
}

/// Display path used in diagnostics for a canonical stdlib module path.
pub fn stdlib_display_path_for_module(module_path: &str) -> String {
    let rel =
        stdlib_rel_path_for_module(module_path).unwrap_or_else(|| format!("{module_path}.gob"));
    if let Some(dir) = stdlib_dir_override() {
        let candidate = dir.join(&rel);
        if candidate.is_file() {
            return candidate.display().to_string();
        }
    }
    format!("stdlib/{rel}")
}

/// Loads `prelude.gob` from `GOB_STDLIB_DIR` (if set and present on disk) or
/// falls back to the build-time embedded [`STDLIB_PRELUDE`].
pub fn load_prelude_source() -> Result<String, String> {
    if let Some(dir) = stdlib_dir_override() {
        let path = dir.join("prelude.gob");
        match fs::read_to_string(&path) {
            Ok(src) => return Ok(src),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "failed to read stdlib prelude `{}`: {e}",
                    path.display()
                ));
            }
        }
    }
    Ok(STDLIB_PRELUDE.to_string())
}

/// Loads `traits.gob` from `GOB_STDLIB_DIR` (if set and present on disk) or
/// falls back to the build-time embedded [`STDLIB_TRAITS`].
pub fn load_traits_source() -> Result<String, String> {
    if let Some(dir) = stdlib_dir_override() {
        let path = dir.join("traits.gob");
        match fs::read_to_string(&path) {
            Ok(src) => return Ok(src),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("failed to read `{}`: {e}", path.display())),
        }
    }
    Ok(STDLIB_TRAITS.to_string())
}

/// Resolves the longest valid `std::...` module prefix from `segments` against
/// `GOB_STDLIB_DIR` (if set and non-empty) and the sorted embedded [`STDLIB_MODULES`].
///
/// - When `allow_full_module` is `false` (value/type/pattern positions), checks prefix lengths
///   from `segments.len() - 1` down to `2` so at least one item segment remains.
/// - When `allow_full_module` is `true` (`use` positions), starts at `segments.len()`.
/// - Returns `Ok(Some((canonical_mod_path, prefix_len)))` on the first hit, `Ok(None)` if no
///   prefix matches, or `Err(msg)` if a matching `GOB_STDLIB_DIR` file exists on disk with an
///   I/O or metadata error (never silently swallowed).
pub fn resolve_std_module_prefix(
    segments: &[String],
    allow_full_module: bool,
) -> Result<Option<(String, usize)>, String> {
    if segments.is_empty() || segments[0] != "std" {
        return Ok(None);
    }
    let max_len = if allow_full_module {
        segments.len()
    } else {
        segments.len().saturating_sub(1)
    };
    if max_len < 2 {
        return Ok(None);
    }
    let override_dir = stdlib_dir_override();
    for m in (2..=max_len).rev() {
        let cand = segments[..m].join("::");
        if cand == "std::prelude" || cand == "std::traits" {
            continue;
        }
        let Some(rel) = stdlib_rel_path_for_module(&cand) else {
            continue;
        };
        if let Some(ref dir) = override_dir {
            let path = dir.join(&rel);
            match fs::metadata(&path) {
                Ok(meta) if meta.is_file() => return Ok(Some((cand, m))),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(format!(
                        "failed to stat stdlib module `{cand}` at `{}`: {e}",
                        path.display()
                    ));
                }
            }
        }
        if STDLIB_MODULES
            .binary_search_by_key(&cand.as_str(), |&(p, _)| p)
            .is_ok()
        {
            return Ok(Some((cand, m)));
        }
    }
    Ok(None)
}

/// Loads a `std::*` module source by canonical module path (e.g. `"std::cmdopt"`, `"std::a::b"`).
///
/// Resolution priority:
/// 1. If `GOB_STDLIB_DIR` is set and non-empty, checks `<GOB_STDLIB_DIR>/<rel>.gob` on disk,
///    surfacing any I/O or UTF-8 decoding errors and falling back to [`STDLIB_MODULES`] only if
///    the file does not exist on disk.
/// 2. Otherwise looks up `module_path` via binary search in the sorted embedded [`STDLIB_MODULES`].
pub fn load_stdlib_module_source(module_path: &str) -> Result<Option<String>, String> {
    if module_path == "prelude" || module_path == "std::prelude" {
        return load_prelude_source().map(Some);
    }
    if module_path == "traits" || module_path == "std::traits" {
        return Ok(None);
    }
    let Some(rel) = stdlib_rel_path_for_module(module_path) else {
        return Ok(None);
    };
    if let Some(dir) = stdlib_dir_override() {
        let path = dir.join(&rel);
        match fs::read_to_string(&path) {
            Ok(src) => return Ok(Some(src)),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "failed to read stdlib module `{module_path}` from `{}`: {e}",
                    path.display()
                ));
            }
        }
    }
    match STDLIB_MODULES.binary_search_by_key(&module_path, |&(p, _)| p) {
        Ok(idx) => Ok(Some(STDLIB_MODULES[idx].1.to_string())),
        Err(_) => Ok(None),
    }
}

fn collect_disk_gob_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|e| format!("failed to read `{}`: {e}", dir.display()))?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_disk_gob_files(root, &p, out)?;
        } else if p.extension().and_then(|e| e.to_str()) == Some("gob")
            && let Ok(rel) = p.strip_prefix(root)
        {
            let parts: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            out.push(parts.join("/"));
        }
    }
    Ok(())
}

/// Loads all stdlib `.gob` sources (`prelude.gob` plus every `std.*` module) in
/// deterministic lexicographical order.
///
/// - When `explicit_dir` is `Some(dir)` (e.g. `gob doc --stdlib-dir <dir>`), loads exclusively from `dir`.
/// - Otherwise, starts from the embedded [`STDLIB_PRELUDE`] + [`STDLIB_MODULES`] registry and,
///   if `GOB_STDLIB_DIR` is set and non-empty, overlays any `.gob` files found in that directory.
pub fn load_all_stdlib_sources(
    explicit_dir: Option<&Path>,
) -> Result<(String, Vec<StdlibSource>), String> {
    if let Some(dir) = explicit_dir {
        if !dir.is_dir() {
            return Err(format!(
                "stdlib directory `{}` does not exist",
                dir.display()
            ));
        }
        let mut rels = Vec::new();
        collect_disk_gob_files(dir, dir, &mut rels)?;
        let root = dir.display().to_string();
        let root = root.trim_end_matches('/').to_string();
        let mut by_key: BTreeMap<(u8, String), StdlibSource> = BTreeMap::new();
        for rel in rels {
            let full = dir.join(&rel);
            let source = fs::read_to_string(&full)
                .map_err(|e| format!("failed to read `{}`: {e}", full.display()))?;
            let is_prelude = rel == "prelude.gob" || rel == "std/prelude.gob";
            let is_traits = rel == "traits.gob" || rel == "std/traits.gob";
            let mod_path = if is_prelude || is_traits {
                None
            } else {
                Some(stdlib_module_path_for_rel(&rel))
            };
            let sort_key = if is_prelude {
                (0u8, String::new())
            } else if is_traits {
                (0u8, "traits".to_string())
            } else {
                (1u8, mod_path.clone().unwrap_or_default())
            };
            by_key.insert(
                sort_key,
                StdlibSource {
                    display_path: format!("{root}/{rel}"),
                    rel_path: rel,
                    module_path: mod_path,
                    source,
                },
            );
        }
        return Ok((root, by_key.into_values().collect()));
    }

    let mut by_key: BTreeMap<(u8, String), StdlibSource> = BTreeMap::new();
    by_key.insert(
        (0u8, String::new()),
        StdlibSource {
            display_path: "stdlib/prelude.gob".to_string(),
            rel_path: "prelude.gob".to_string(),
            module_path: None,
            source: STDLIB_PRELUDE.to_string(),
        },
    );
    by_key.insert(
        (0u8, "traits".to_string()),
        StdlibSource {
            display_path: "stdlib/traits.gob".to_string(),
            rel_path: "traits.gob".to_string(),
            module_path: None,
            source: STDLIB_TRAITS.to_string(),
        },
    );
    for &(mod_path, source) in STDLIB_MODULES {
        let rel_path =
            stdlib_rel_path_for_module(mod_path).unwrap_or_else(|| format!("{mod_path}.gob"));
        by_key.insert(
            (1u8, mod_path.to_string()),
            StdlibSource {
                display_path: format!("stdlib/{rel_path}"),
                rel_path,
                module_path: Some(mod_path.to_string()),
                source: source.to_string(),
            },
        );
    }

    let mut root_display = "stdlib".to_string();
    if let Some(dir) = stdlib_dir_override() {
        if !dir.is_dir() {
            return Err(format!(
                "{GOB_STDLIB_DIR_ENV} directory `{}` does not exist",
                dir.display()
            ));
        }
        let dir_str = dir.display().to_string();
        let dir_clean = dir_str.trim_end_matches('/');
        root_display = dir_clean.to_string();
        let mut rels = Vec::new();
        collect_disk_gob_files(&dir, &dir, &mut rels)?;
        for rel in rels {
            let full = dir.join(&rel);
            let source = fs::read_to_string(&full)
                .map_err(|e| format!("failed to read `{}`: {e}", full.display()))?;
            let is_prelude = rel == "prelude.gob" || rel == "std/prelude.gob";
            let is_traits = rel == "traits.gob" || rel == "std/traits.gob";
            let mod_path = if is_prelude || is_traits {
                None
            } else {
                Some(stdlib_module_path_for_rel(&rel))
            };
            let sort_key = if is_prelude {
                (0u8, String::new())
            } else if is_traits {
                (0u8, "traits".to_string())
            } else {
                (1u8, mod_path.clone().unwrap_or_default())
            };
            by_key.insert(
                sort_key,
                StdlibSource {
                    display_path: format!("{dir_clean}/{rel}"),
                    rel_path: rel,
                    module_path: mod_path,
                    source,
                },
            );
        }
    }

    Ok((root_display, by_key.into_values().collect()))
}
