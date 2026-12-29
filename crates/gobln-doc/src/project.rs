//! User project `src/**/*.gob` documentation extractor (`DocCorpus` foundation).
//!
//! Uses only `std::fs::read_dir` and [`gobln_syntax::parse_source`] (no `builtin fn` allowed).
//! Visibility follows Gobln's canonical rule (leading `_` = private; no `pub` keyword exists).
//! Missing `///` doc comments and per-file syntax errors are tolerated so partial/WIP projects
//! still produce docs with structured [`ProjectDocWarning`] entries.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use gobln_syntax::parse_source;

use crate::{DocModule, ProjectDocWarning, ProjectDocs, extract_module_recursive};

#[derive(Debug, Clone, Copy, Default)]
pub struct ProjectExtractOptions {
    /// When `false` (default), items whose name starts with `_` are excluded.
    pub include_private: bool,
}

/// Maps a `src/`-relative POSIX path to its canonical module path prefixed with `package_name`.
///
/// - `main.gob` / `lib.gob` -> `<package_name>`
/// - `foo.gob` / `foo/mod.gob` -> `<package_name>::foo`
/// - `foo/bar.gob` -> `<package_name>::foo::bar`
pub fn project_module_path_for(package_name: &str, rel_unix: &str) -> String {
    let stem = rel_unix.strip_suffix(".gob").unwrap_or(rel_unix);
    if matches!(stem, "main" | "lib") {
        return package_name.to_string();
    }
    if let Some(dir) = stem.strip_suffix("/mod") {
        if dir.is_empty() {
            package_name.to_string()
        } else {
            format!("{package_name}::{}", dir.replace('/', "::"))
        }
    } else {
        format!("{package_name}::{}", stem.replace('/', "::"))
    }
}

/// Extracts documentation from `<root>/src/**/*.gob` using `parse_source`.
///
/// Callers (e.g., `gobln-cli`) supply `package_name` from `gob.toml` (or directory basename)
/// so `gobln-doc` stays zero-new-dependency without duplicating TOML parsing.
pub fn extract_project(
    root: &Path,
    package_name: &str,
    options: ProjectExtractOptions,
) -> ProjectDocs {
    let src_dir = root.join("src");
    let mut modules: Vec<DocModule> = Vec::new();
    let mut warnings: Vec<ProjectDocWarning> = Vec::new();
    let mut sources: BTreeMap<String, String> = BTreeMap::new();

    if !src_dir.is_dir() {
        warnings.push(ProjectDocWarning {
            file: "src".to_string(),
            message: "source directory does not exist".to_string(),
        });
        return ProjectDocs {
            name: package_name.to_string(),
            root: root.to_path_buf(),
            modules,
            warnings,
            sources,
        };
    }

    let mut rel_files: Vec<(String, PathBuf)> = Vec::new();
    collect_gob_files(&src_dir, &src_dir, &mut rel_files, &mut warnings);
    rel_files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut seen_paths: BTreeSet<String> = BTreeSet::new();

    for (rel_unix, full_path) in rel_files {
        let display_path = format!("src/{rel_unix}");
        let source = match fs::read_to_string(&full_path) {
            Ok(s) => s,
            Err(err) => {
                warnings.push(ProjectDocWarning {
                    file: display_path,
                    message: format!("failed to read file: {err}"),
                });
                continue;
            }
        };

        let program = match parse_source(&display_path, &source) {
            Ok(p) => p,
            Err(diags) => {
                let msg = diags
                    .first()
                    .map(|d| format!("[{}] {}", d.error_code, d.message))
                    .unwrap_or_else(|| "parse failed".to_string());
                warnings.push(ProjectDocWarning {
                    file: display_path,
                    message: msg,
                });
                continue;
            }
        };

        sources.insert(display_path.clone(), source);
        let mod_path = project_module_path_for(package_name, &rel_unix);
        if !seen_paths.insert(mod_path.clone()) {
            warnings.push(ProjectDocWarning {
                file: display_path.clone(),
                message: format!("duplicate module path `{mod_path}`"),
            });
        }
        extract_module_recursive(
            &mod_path,
            &display_path,
            program.doc,
            &program.items,
            &mut modules,
            None,
            options.include_private,
        );
    }

    modules.sort_by(|a, b| (&a.path, &a.file).cmp(&(&b.path, &b.file)));
    warnings.sort_by(|a, b| (&a.file, &a.message).cmp(&(&b.file, &b.message)));

    ProjectDocs {
        name: package_name.to_string(),
        root: root.to_path_buf(),
        modules,
        warnings,
        sources,
    }
}

fn collect_gob_files(
    base: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
    warnings: &mut Vec<ProjectDocWarning>,
) {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) => {
            let rel = rel_posix(base, dir);
            warnings.push(ProjectDocWarning {
                file: if rel.is_empty() {
                    "src".into()
                } else {
                    format!("src/{rel}")
                },
                message: format!("failed to read directory: {err}"),
            });
            return;
        }
    };

    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort_by(|a, b| a.file_name().cmp(&b.file_name()));

    for p in paths {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with('.') {
            continue;
        }
        if p.is_dir() {
            collect_gob_files(base, &p, out, warnings);
        } else if p.extension().and_then(|e| e.to_str()) == Some("gob") {
            let rel = rel_posix(base, &p);
            out.push((rel, p));
        }
    }
}

fn rel_posix(base: &Path, target: &Path) -> String {
    let rel = target.strip_prefix(base).unwrap_or(target);
    rel.components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::{DocCorpus, DocOrigin, SourceFile, extract_stdlib};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "gobln_doc_project_{label}_{}_{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn write(&self, rel: &str, content: &str) {
            let full = self.0.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).expect("create parent");
            }
            fs::write(&full, content).expect("write fixture");
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn extracts_public_items_respects_underscore_privacy_and_tolerates_missing_docs() {
        let dir = TempDir::new("vis");
        dir.write(
            "src/main.gob",
            r#"//! App entry point.

/// Adds one.
fn inc(x: i64) -> i64 {
  x + 1
}

fn undocumented() -> i64 {
  42
}

fn _secret() -> i64 {
  0
}

type Point = (x: i64, y: i64);

enum Color {
  Red,
  Blue,
}

const LIMIT: usize = 10;

mod helper {
  /// Doubles `x`.
  fn dbl(x: i64) -> i64 {
    x * 2
  }
  fn _internal() -> i64 { 1 }
}
"#,
        );

        let pub_only = extract_project(&dir.0, "myapp", ProjectExtractOptions::default());
        assert!(
            pub_only.warnings.is_empty(),
            "unexpected warnings: {:?}",
            pub_only.warnings
        );
        assert_eq!(pub_only.modules.len(), 2);
        assert_eq!(pub_only.modules[0].path, "myapp");
        assert_eq!(pub_only.modules[1].path, "myapp::helper");

        let names: Vec<&str> = pub_only.modules[0]
            .items
            .iter()
            .map(|i| i.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["inc", "undocumented", "Point", "Color", "LIMIT"]
        );
        let undoc = pub_only.modules[0]
            .items
            .iter()
            .find(|i| i.name == "undocumented")
            .unwrap();
        assert_eq!(undoc.doc, None);
        assert!(!undoc.prelude);
        assert!(
            pub_only
                .location_for(&pub_only.modules[0].file, undoc.span)
                .is_some()
        );

        let h_names: Vec<&str> = pub_only.modules[1]
            .items
            .iter()
            .map(|i| i.name.as_str())
            .collect();
        assert_eq!(h_names, vec!["dbl"]);

        let with_priv = extract_project(
            &dir.0,
            "myapp",
            ProjectExtractOptions {
                include_private: true,
            },
        );
        let priv_names: Vec<&str> = with_priv.modules[0]
            .items
            .iter()
            .map(|i| i.name.as_str())
            .collect();
        assert!(priv_names.contains(&"_secret"));
        let h_priv: Vec<&str> = with_priv.modules[1]
            .items
            .iter()
            .map(|i| i.name.as_str())
            .collect();
        assert_eq!(h_priv, vec!["dbl", "_internal"]);
    }

    #[test]
    fn handles_nested_layout_determinism_syntax_errors_and_disallowed_builtin_fn() {
        let dir = TempDir::new("nested");
        dir.write("src/lib.gob", "fn root() -> i64 { 1 }\n");
        dir.write("src/parser/mod.gob", "fn parse_all() -> i64 { 2 }\n");
        dir.write("src/parser/expr.gob", "fn parse_expr() -> i64 { 3 }\n");
        dir.write("src/broken.gob", "fn oops( { // syntax error\n");
        dir.write("src/bad_builtin.gob", "builtin fn nope() -> i64;\n");
        dir.write("src/.hidden/skip.gob", "fn ignored() -> i64 { 0 }\n");
        dir.write("src/notes.txt", "not gobln\n");

        let p1 = extract_project(&dir.0, "demo", ProjectExtractOptions::default());
        let p2 = extract_project(&dir.0, "demo", ProjectExtractOptions::default());

        let paths1: Vec<&str> = p1.modules.iter().map(|m| m.path.as_str()).collect();
        let paths2: Vec<&str> = p2.modules.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(paths1, paths2);
        assert_eq!(paths1, vec!["demo", "demo::parser", "demo::parser::expr"]);
        assert!(p1.modules.iter().all(|m| !m.file.contains('\\')));

        let warn_files: Vec<&str> = p1.warnings.iter().map(|w| w.file.as_str()).collect();
        assert_eq!(warn_files, vec!["src/bad_builtin.gob", "src/broken.gob"]);
        assert!(p1.warnings[0].message.contains("E0109"));
    }

    #[test]
    fn missing_or_empty_src_does_not_panic() {
        let missing = TempDir::new("missing");
        let p_missing = extract_project(&missing.0, "empty_pkg", ProjectExtractOptions::default());
        assert!(p_missing.modules.is_empty());
        assert_eq!(p_missing.warnings.len(), 1);
        assert_eq!(p_missing.warnings[0].file, "src");

        let empty = TempDir::new("empty");
        fs::create_dir_all(empty.0.join("src")).unwrap();
        let p_empty = extract_project(&empty.0, "empty_pkg", ProjectExtractOptions::default());
        assert!(p_empty.modules.is_empty());
        assert!(p_empty.warnings.is_empty());
    }

    #[test]
    fn corpus_combines_stdlib_and_project_with_origin_aware_locations() {
        let dir = TempDir::new("corpus");
        dir.write("src/main.gob", "/// Entry.\nfn run() -> i64 { 1 }\n");
        let project = extract_project(&dir.0, "app", ProjectExtractOptions::default());
        let stdlib = extract_stdlib(
            "library/std",
            &[SourceFile::new(
                "library/std/demo.gob",
                "demo.gob",
                "/// Std.\nfn std_fn() -> i64 { 2 }\n",
            )],
        )
        .expect("stdlib");

        let only_std = DocCorpus::from_stdlib(stdlib.clone());
        assert_eq!(only_std.iter_modules().len(), 1);

        let corpus = DocCorpus::with_project(stdlib, project);
        let mods = corpus.iter_modules();
        assert_eq!(mods.len(), 2);
        assert_eq!(
            mods[0].0,
            DocOrigin::Project {
                package: "app".into()
            }
        );
        assert_eq!(mods[0].1.path, "app");
        assert_eq!(mods[1].0, DocOrigin::Stdlib);
        assert_eq!(mods[1].1.path, "std::demo");

        let p_it = &mods[0].1.items[0];
        assert_eq!(
            corpus.location_for(&mods[0].0, &mods[0].1.file, p_it.span),
            Some((2, 1))
        );
        let s_it = &mods[1].1.items[0];
        assert_eq!(
            corpus.location_for(&mods[1].0, &mods[1].1.file, s_it.span),
            Some((2, 1))
        );
    }
}
