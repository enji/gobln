//! Build-time auto-embedded Gobln bundled library sources (`library/<pkg>/`) and unified loader.
//!
//! `build.rs` scans `library/**/*.gob` deterministically and generates:
//! - [`STDLIB_PRELUDE`]: contents of `library/std/prelude.gob` (the only auto-loaded prelude)
//! - [`STDLIB_TRAITS`]: contents of `library/std/traits.gob`
//! - [`BUNDLED_PACKAGES`]: lexicographically sorted top-level package names under `library/`
//! - [`BUNDLED_LIBS`]: lexicographically sorted `("<pkg>::<module>", source)` table
//! - [`STDLIB_MODULES`]: lexicographically sorted `("std::<module>", source)` subset
//!
//! All compiler stages (`gobln-typeck`, `gobln-doc`, `gobln-cli`) load bundled
//! library sources through [`load_prelude_source`], [`load_traits_source`],
//! [`load_stdlib_module_source`], and [`load_all_stdlib_sources`], honoring:
//! 1. `GOB_LIBRARY_DIR/<pkg>/...` override (when set and non-empty)
//! 2. `GOB_STDLIB_DIR/...` backward-compatible fallback (only when `GOB_LIBRARY_DIR` is unset and root is `std`)
//! 3. Embedded [`BUNDLED_LIBS`] when [`is_bundled_root`] is true

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

include!(concat!(env!("OUT_DIR"), "/stdlib_generated.rs"));

/// Environment variable overriding embedded bundled libraries under `library/<pkg>/` from disk.
pub const GOB_LIBRARY_DIR_ENV: &str = "GOB_LIBRARY_DIR";
/// Backward-compatible environment variable overriding embedded `library/std/` sources from disk
/// when `GOB_LIBRARY_DIR` is unset.
pub const GOB_STDLIB_DIR_ENV: &str = "GOB_STDLIB_DIR";

/// A discovered bundled library `.gob` source entry used by `gob doc` and tooling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdlibSource {
    /// Display path used in diagnostics (e.g. `library/std/iter.gob` or `<GOB_STDLIB_DIR>/iter.gob`).
    pub display_path: String,
    /// Path relative to the package root using `/` separators (e.g. `iter.gob`, `collections/vec.gob`).
    pub rel_path: String,
    /// Canonical module path (`None` for `prelude.gob` / `traits.gob`, `Some("<pkg>::<...>")` otherwise).
    pub module_path: Option<String>,
    pub source: String,
}

/// Returns the sorted list of top-level bundled package names discovered under `library/`.
pub fn bundled_packages() -> &'static [&'static str] {
    BUNDLED_PACKAGES
}

/// Returns whether `root` is a bundled library package name discovered under `library/`.
pub fn is_bundled_root(root: &str) -> bool {
    BUNDLED_PACKAGES.binary_search(&root).is_ok()
}

/// Returns the non-empty `GOB_LIBRARY_DIR` override path, if configured.
pub fn library_dir_override() -> Option<PathBuf> {
    let val = std::env::var_os(GOB_LIBRARY_DIR_ENV)?;
    if val.is_empty() {
        return None;
    }
    Some(PathBuf::from(val))
}

/// Returns the non-empty `GOB_STDLIB_DIR` override path, if configured.
pub fn stdlib_dir_override() -> Option<PathBuf> {
    let val = std::env::var_os(GOB_STDLIB_DIR_ENV)?;
    if val.is_empty() {
        return None;
    }
    Some(PathBuf::from(val))
}

/// Returns the active disk override root directory and package-relative path for `pkg`:
/// - `GOB_LIBRARY_DIR/<pkg>` when `GOB_LIBRARY_DIR` is set and non-empty
/// - `GOB_STDLIB_DIR` when `GOB_LIBRARY_DIR` is unset and `pkg == "std"`
fn override_dir_for_package(pkg: &str) -> Option<PathBuf> {
    if let Some(lib_dir) = library_dir_override() {
        return Some(if pkg.is_empty() {
            lib_dir
        } else {
            lib_dir.join(pkg)
        });
    }
    if pkg == "std" {
        return stdlib_dir_override();
    }
    None
}

/// Splits a canonical module path (`"<pkg>"` or `"<pkg>::<rest>"`) into `("<pkg>", "<rel>.gob")`.
/// For single-file top-level packages (`"bigint"`), returns `("", "bigint.gob")`.
fn bundled_pkg_and_rel_for_module(module_path: &str) -> Option<(&str, String)> {
    if module_path.is_empty()
        || module_path == "."
        || module_path == ".."
        || module_path.contains('/')
        || module_path.contains('\\')
    {
        return None;
    }
    let Some((pkg, rest)) = module_path.split_once("::") else {
        return Some(("", format!("{module_path}.gob")));
    };
    if pkg.is_empty() || pkg == "." || pkg == ".." || pkg.contains('/') || pkg.contains('\\') {
        return None;
    }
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
    Some((pkg, format!("{}.gob", parts.join("/"))))
}

/// Maps a canonical bundled module path (`"std::a::b"`, `"web::http"`, `"bigint"`) to its
/// `library/`-relative Unix file path (`"std/a/b.gob"`, `"web/http.gob"`, `"bigint.gob"`).
pub fn bundled_rel_path_for_module(module_path: &str) -> Option<String> {
    if module_path == "prelude" || module_path == "std::prelude" {
        return Some("std/prelude.gob".to_string());
    }
    if module_path == "traits" || module_path == "std::traits" {
        return None;
    }
    let (pkg, rel) = bundled_pkg_and_rel_for_module(module_path)?;
    if pkg.is_empty() {
        Some(rel)
    } else {
        Some(format!("{pkg}/{rel}"))
    }
}

/// Maps a canonical stdlib module path (`"prelude"` or `"std::a::b"`) to its
/// `library/std/`-relative Unix file path (`"prelude.gob"` or `"a/b.gob"`).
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

/// Maps a `library/`-relative Unix path (`"std/iter.gob"`, `"web/http.gob"`, `"bigint.gob"`) to its
/// canonical module path (`"std::iter"`, `"web::http"`, `"bigint"`).
pub fn library_module_path_for_rel(rel_unix: &str) -> Option<String> {
    let stem = rel_unix.strip_suffix(".gob").unwrap_or(rel_unix);
    let Some((pkg, rest)) = stem.split_once('/') else {
        return (!stem.is_empty()).then(|| stem.to_string());
    };
    if pkg.is_empty() || rest.is_empty() {
        return None;
    }
    Some(format!("{pkg}::{}", rest.replace('/', "::")))
}

/// Maps a `library/std/`-relative Unix path (`"iter.gob"`, `"collections/vec.gob"`) or a
/// `library/`-relative path (`"std/iter.gob"`, `"web/http.gob"`, `"bigint.gob"`) to its canonical module path.
pub fn stdlib_module_path_for_rel(rel_unix: &str) -> String {
    let stem = rel_unix.strip_suffix(".gob").unwrap_or(rel_unix);
    if let Some((pkg, rest)) = stem.split_once('/')
        && is_bundled_root(pkg)
    {
        return format!("{pkg}::{}", rest.replace('/', "::"));
    }
    if !stem.contains('/') && is_bundled_root(stem) {
        return stem.to_string();
    }
    let stem = stem.strip_prefix("std/").unwrap_or(stem);
    format!("std::{}", stem.replace('/', "::"))
}

/// Returns whether a disk override directory or single-file package exists under
/// `GOB_LIBRARY_DIR/<pkg>` or `GOB_LIBRARY_DIR/<pkg>.gob` (when `GOB_LIBRARY_DIR` is set and non-empty).
pub fn has_library_override_package(pkg: &str) -> bool {
    library_dir_override()
        .is_some_and(|dir| dir.join(pkg).is_dir() || dir.join(format!("{pkg}.gob")).is_file())
}

/// If `file_path` refers to a `.gob` file inside `GOB_LIBRARY_DIR`, `GOB_STDLIB_DIR` (when
/// `GOB_LIBRARY_DIR` is unset), or a `library/<pkg>/` directory, returns its canonical module path
/// (`"prelude"` or `"<pkg>::<...>"`).
pub fn stdlib_module_path_for_file(file_path: &str) -> Option<String> {
    let p = Path::new(file_path);
    if p.extension().and_then(|e| e.to_str()) != Some("gob") {
        return None;
    }
    if let Some(lib_dir) = library_dir_override() {
        if let (Ok(canon_file), Ok(canon_dir)) = (fs::canonicalize(p), fs::canonicalize(&lib_dir))
            && let Ok(rel) = canon_file.strip_prefix(&canon_dir)
        {
            let parts: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            let rel_unix = parts.join("/");
            return if rel_unix == "std/prelude.gob" {
                Some("prelude".to_string())
            } else {
                library_module_path_for_rel(&rel_unix)
            };
        }
    } else if let Some(override_dir) = stdlib_dir_override()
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
    if let Some(rel) = norm
        .strip_prefix("library/")
        .or_else(|| norm.rsplit_once("/library/").map(|(_, r)| r))
    {
        if rel == "std/prelude.gob" {
            return Some("prelude".to_string());
        }
        return library_module_path_for_rel(rel);
    }
    None
}

/// Display path used in diagnostics for a canonical bundled library module path.
pub fn stdlib_display_path_for_module(module_path: &str) -> String {
    if module_path == "prelude" || module_path == "std::prelude" {
        if let Some(dir) = override_dir_for_package("std") {
            let candidate = dir.join("prelude.gob");
            if candidate.is_file() {
                return candidate.display().to_string();
            }
        }
        return "library/std/prelude.gob".to_string();
    }
    if let Some((pkg, rel)) = bundled_pkg_and_rel_for_module(module_path) {
        if let Some(dir) = override_dir_for_package(pkg) {
            let candidate = dir.join(&rel);
            if candidate.is_file() {
                return candidate.display().to_string();
            }
        }
        return if pkg.is_empty() {
            format!("library/{rel}")
        } else {
            format!("library/{pkg}/{rel}")
        };
    }
    let rel =
        stdlib_rel_path_for_module(module_path).unwrap_or_else(|| format!("{module_path}.gob"));
    format!("library/std/{rel}")
}

/// Loads `library/std/prelude.gob` from `GOB_LIBRARY_DIR/std/prelude.gob` (if set),
/// else `GOB_STDLIB_DIR/prelude.gob` (if set), or falls back to embedded [`STDLIB_PRELUDE`].
pub fn load_prelude_source() -> Result<String, String> {
    if let Some(dir) = override_dir_for_package("std") {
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

/// Loads `library/std/traits.gob` from `GOB_LIBRARY_DIR/std/traits.gob` (if set),
/// else `GOB_STDLIB_DIR/traits.gob` (if set), or falls back to embedded [`STDLIB_TRAITS`].
pub fn load_traits_source() -> Result<String, String> {
    if let Some(dir) = override_dir_for_package("std") {
        let path = dir.join("traits.gob");
        match fs::read_to_string(&path) {
            Ok(src) => return Ok(src),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("failed to read `{}`: {e}", path.display())),
        }
    }
    Ok(STDLIB_TRAITS.to_string())
}

/// Resolves the longest valid bundled `<pkg>::...` module prefix from `segments` against
/// `GOB_LIBRARY_DIR/<pkg>/...`, `GOB_STDLIB_DIR/...` (when `GOB_LIBRARY_DIR` is unset and root is
/// `std`), and the sorted embedded [`BUNDLED_LIBS`].
pub fn resolve_bundled_module_prefix(
    segments: &[String],
    allow_full_module: bool,
) -> Result<Option<(String, usize)>, String> {
    let Some(first) = segments.first().map(String::as_str) else {
        return Ok(None);
    };
    let max_len = if allow_full_module {
        segments.len()
    } else {
        segments.len().saturating_sub(1)
    };
    if max_len < 1 {
        return Ok(None);
    }
    let override_dir = override_dir_for_package(first);
    let lib_override_dir = library_dir_override();
    let embedded_root = is_bundled_root(first);
    if override_dir.is_none() && lib_override_dir.is_none() && !embedded_root {
        return Ok(None);
    }
    for m in (1..=max_len).rev() {
        let cand = segments[..m].join("::");
        if cand == "std::prelude" || cand == "std::traits" {
            continue;
        }
        let Some((pkg, rel)) = bundled_pkg_and_rel_for_module(&cand) else {
            continue;
        };
        let check_dir = if pkg.is_empty() {
            lib_override_dir.as_ref()
        } else {
            override_dir.as_ref()
        };
        if let Some(dir) = check_dir {
            let path = dir.join(&rel);
            match fs::metadata(&path) {
                Ok(meta) if meta.is_file() => return Ok(Some((cand, m))),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(format!(
                        "failed to stat library module `{cand}` at `{}`: {e}",
                        path.display()
                    ));
                }
            }
        }
        if embedded_root
            && BUNDLED_LIBS
                .binary_search_by_key(&cand.as_str(), |&(p, _)| p)
                .is_ok()
        {
            return Ok(Some((cand, m)));
        }
    }
    Ok(None)
}

/// Resolves the longest valid `std::...` module prefix from `segments` against
/// `GOB_LIBRARY_DIR/std/`, `GOB_STDLIB_DIR/` (when `GOB_LIBRARY_DIR` is unset), and the
/// sorted embedded [`STDLIB_MODULES`].
///
/// - When `allow_full_module` is `false` (value/type/pattern positions), checks prefix lengths
///   from `segments.len() - 1` down to `2` so at least one item segment remains.
/// - When `allow_full_module` is `true` (`use` positions), starts at `segments.len()`.
/// - Returns `Ok(Some((canonical_mod_path, prefix_len)))` on the first hit, `Ok(None)` if no
///   prefix matches, or `Err(msg)` if a matching override file exists on disk with an
///   I/O or metadata error (never silently swallowed).
pub fn resolve_std_module_prefix(
    segments: &[String],
    allow_full_module: bool,
) -> Result<Option<(String, usize)>, String> {
    if segments.is_empty() || segments[0] != "std" {
        return Ok(None);
    }
    resolve_bundled_module_prefix(segments, allow_full_module)
}

/// Loads a bundled library module source by canonical module path (e.g. `"std::cmdopt"`,
/// `"std::collections::vec"`, or `"web::http"`).
///
/// Resolution priority:
/// 1. If `GOB_LIBRARY_DIR` is set and non-empty, checks `<GOB_LIBRARY_DIR>/<pkg>/<rel>.gob`.
/// 2. Else if root is `std` and `GOB_STDLIB_DIR` is set and non-empty, checks `<GOB_STDLIB_DIR>/<rel>.gob`.
/// 3. Falls back to binary search in the sorted embedded [`BUNDLED_LIBS`] when [`is_bundled_root`] is true.
pub fn load_stdlib_module_source(module_path: &str) -> Result<Option<String>, String> {
    if module_path == "prelude" || module_path == "std::prelude" {
        return load_prelude_source().map(Some);
    }
    if module_path == "traits" || module_path == "std::traits" {
        return Ok(None);
    }
    let Some((pkg, rel)) = bundled_pkg_and_rel_for_module(module_path) else {
        return Ok(None);
    };
    if let Some(dir) = override_dir_for_package(pkg) {
        let path = dir.join(&rel);
        match fs::read_to_string(&path) {
            Ok(src) => return Ok(Some(src)),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "failed to read library module `{module_path}` from `{}`: {e}",
                    path.display()
                ));
            }
        }
    }
    if !is_bundled_root(if pkg.is_empty() { module_path } else { pkg }) {
        return Ok(None);
    }
    match BUNDLED_LIBS.binary_search_by_key(&module_path, |&(p, _)| p) {
        Ok(idx) => Ok(Some(BUNDLED_LIBS[idx].1.to_string())),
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

/// Loads all bundled library `.gob` sources (`library/std/prelude.gob`, `library/std/traits.gob`,
/// and every `<pkg>::*` module) in deterministic lexicographical order.
///
/// - When `explicit_dir` is `Some(dir)` (e.g. `gob doc --stdlib-dir <dir>`), loads exclusively from `dir`.
/// - Otherwise, starts from embedded [`STDLIB_PRELUDE`] + [`STDLIB_TRAITS`] + [`BUNDLED_LIBS`] and overlays
///   `.gob` files from `GOB_LIBRARY_DIR` (when set) or `GOB_STDLIB_DIR` (when `GOB_LIBRARY_DIR` is unset).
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
            display_path: "library/std/prelude.gob".to_string(),
            rel_path: "prelude.gob".to_string(),
            module_path: None,
            source: STDLIB_PRELUDE.to_string(),
        },
    );
    by_key.insert(
        (0u8, "traits".to_string()),
        StdlibSource {
            display_path: "library/std/traits.gob".to_string(),
            rel_path: "traits.gob".to_string(),
            module_path: None,
            source: STDLIB_TRAITS.to_string(),
        },
    );
    for &(mod_path, source) in BUNDLED_LIBS {
        let full_rel =
            bundled_rel_path_for_module(mod_path).unwrap_or_else(|| format!("{mod_path}.gob"));
        let rel_path = full_rel
            .strip_prefix("std/")
            .map(str::to_string)
            .unwrap_or_else(|| full_rel.clone());
        by_key.insert(
            (1u8, mod_path.to_string()),
            StdlibSource {
                display_path: format!("library/{full_rel}"),
                rel_path,
                module_path: Some(mod_path.to_string()),
                source: source.to_string(),
            },
        );
    }

    let mut root_display = "library/std".to_string();
    if let Some(lib_dir) = library_dir_override() {
        if !lib_dir.is_dir() {
            return Err(format!(
                "{GOB_LIBRARY_DIR_ENV} directory `{}` does not exist",
                lib_dir.display()
            ));
        }
        let dir_str = lib_dir.display().to_string();
        let dir_clean = dir_str.trim_end_matches('/');
        root_display = dir_clean.to_string();
        let mut rels = Vec::new();
        collect_disk_gob_files(&lib_dir, &lib_dir, &mut rels)?;
        for rel in rels {
            let full = lib_dir.join(&rel);
            let source = fs::read_to_string(&full)
                .map_err(|e| format!("failed to read `{}`: {e}", full.display()))?;
            let is_prelude = rel == "std/prelude.gob";
            let is_traits = rel == "std/traits.gob";
            let mod_path = if is_prelude || is_traits {
                None
            } else {
                library_module_path_for_rel(&rel)
            };
            if !is_prelude && !is_traits && mod_path.is_none() {
                continue;
            }
            let sort_key = if is_prelude {
                (0u8, String::new())
            } else if is_traits {
                (0u8, "traits".to_string())
            } else {
                (1u8, mod_path.clone().unwrap_or_default())
            };
            let rel_path = rel
                .strip_prefix("std/")
                .map(str::to_string)
                .unwrap_or_else(|| rel.clone());
            by_key.insert(
                sort_key,
                StdlibSource {
                    display_path: format!("{dir_clean}/{rel}"),
                    rel_path,
                    module_path: mod_path,
                    source,
                },
            );
        }
    } else if let Some(dir) = stdlib_dir_override() {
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
