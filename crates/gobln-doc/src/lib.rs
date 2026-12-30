//! Stdlib documentation generator and drift checker behind `gob doc` (`spec/docgen.md`).
//!
//! Pipeline: load `library/std/**/*.gob` -> parse with [`parse_stdlib_source`] (so `builtin fn`
//! stubs are accepted) -> extract public declarations and `///` / `//!` docs -> run the
//! quality gates (doc presence, summary length, allowed headings, `builtin fn` sync with
//! `gobln-typeck`, Prelude consistency) -> render canonical Markdown.

pub mod html;
pub mod project;
pub mod query;
mod render;
mod sync;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use gobln_syntax::ast::{FnSig, Item, UseItem, UseKind};
use gobln_syntax::diagnostic::{
    E0601_MISSING_DOC_COMMENT, E0602_INVALID_DOC_SUMMARY, E0603_UNKNOWN_DOC_HEADING,
    E0606_STALE_GENERATED_DOC,
};
use gobln_syntax::stdlib::load_all_stdlib_sources;
use gobln_syntax::{Diagnostic, LineIndex, Span, parse_stdlib_source};
use gobln_typeck::traits::CLOSED_BOUND_TRAITS;
use gobln_typeck::{BUILTIN_FNS, prelude_symbols};

pub use render::{
    render_ai_markdown, render_fn_signature, render_generics, render_list, render_module_markdown,
    render_type_expr,
};
pub use sync::{check_builtin_sync, check_prelude_sync, check_trait_sync};

/// Default stdlib source directory (relative to the repository root).
pub const DEFAULT_STDLIB_DIR: &str = "library/std";
/// Default output of `gob doc --format ai-md`.
pub const DEFAULT_AI_MD_OUTPUT: &str = "doc/ai/stdlib.md";
/// Default output directory of `gob doc --format md`.
pub const DEFAULT_MD_OUTPUT_DIR: &str = "docs/api/stdlib";
/// Prelude declaration file inside the stdlib directory.
pub const PRELUDE_FILE: &str = "prelude.gob";
/// Built-in trait stub declaration file inside the stdlib directory.
pub const TRAITS_FILE: &str = "traits.gob";
/// The only Markdown headings permitted inside `///` blocks.
pub const ALLOWED_DOC_HEADINGS: [&str; 5] = ["Complexity", "Traps", "FBIP", "Examples", "Notes"];
/// Maximum length (in characters) of the first-line summary of a `///` block.
pub const MAX_SUMMARY_CHARS: usize = 80;
/// `builtin fn` stubs allowed in `library/std/` before `gobln-typeck` registers them (incremental rollout).
pub const PLANNED_BUILTINS: &[&str] = &[];

/// A raw `.gob` file loaded from the stdlib directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    /// Display path used in diagnostics (e.g. `library/std/iter.gob`).
    pub path: String,
    /// Path relative to the stdlib directory, using `/` separators (e.g. `iter.gob`).
    pub rel: String,
    pub source: String,
}

impl SourceFile {
    pub fn new(path: impl Into<String>, rel: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            rel: rel.into(),
            source: source.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocItemKind {
    Fn,
    BuiltinFn,
    Type,
    Enum,
    Effect,
    EffectAlias,
    Const,
}

impl DocItemKind {
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Fn => "fn",
            Self::BuiltinFn => "builtin fn",
            Self::Type => "type",
            Self::Enum => "enum",
            Self::Effect | Self::EffectAlias => "effect",
            Self::Const => "const",
        }
    }
}

/// An effect operation listed under its parent declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct DocMember {
    pub name: String,
    /// Canonical signature without the `fn` keyword (e.g. `print(msg: String)`).
    pub signature: String,
    pub doc: Option<String>,
    pub span: Span,
}

/// A public top-level declaration of a stdlib module.
#[derive(Debug, Clone, PartialEq)]
pub struct DocItem {
    pub kind: DocItemKind,
    pub name: String,
    /// Canonical declaration signature without the keyword (e.g. `len[C](xs: C) -> usize`).
    pub signature: String,
    pub doc: Option<String>,
    pub members: Vec<DocMember>,
    pub span: Span,
    pub prelude: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DocModule {
    /// Canonical module path (e.g. `std.iter`).
    pub path: String,
    pub file: String,
    /// `//!` module documentation (verbatim Markdown).
    pub module_doc: Option<String>,
    pub items: Vec<DocItem>,
}

/// A `builtin fn` stub collected from a stdlib module.
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltinStub {
    pub module: String,
    pub file: String,
    pub sig: FnSig,
}

/// One `use std.module.{a, b};` entry of `library/std/prelude.gob`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreludeEntry {
    pub module: String,
    pub name: String,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreludeDecl {
    pub file: String,
    pub entries: Vec<PreludeEntry>,
}

/// A `builtin trait` stub extracted from `library/std/traits.gob`.
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltinTraitDoc {
    pub name: String,
    pub doc: Option<String>,
    pub methods: Vec<DocMember>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraitsDecl {
    pub file: String,
    pub module_doc: Option<String>,
    pub traits: Vec<BuiltinTraitDoc>,
}

/// Origin of a documented symbol or module across stdlib and user projects.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DocOrigin {
    Builtin,
    Stdlib,
    Project { package: String },
}

impl DocOrigin {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Stdlib => "stdlib",
            Self::Project { .. } => "project",
        }
    }
}

/// Non-fatal warning emitted when extracting documentation from a user project's `src/` tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDocWarning {
    /// POSIX-normalized project-relative path (e.g. `src/broken.gob`).
    pub file: String,
    pub message: String,
}

/// Extracted documentation model for a user project (`gob.toml` + `src/**/*.gob`).
#[derive(Debug, Clone)]
pub struct ProjectDocs {
    pub name: String,
    pub root: PathBuf,
    pub modules: Vec<DocModule>,
    pub warnings: Vec<ProjectDocWarning>,
    pub(crate) sources: BTreeMap<String, String>,
}

impl ProjectDocs {
    /// Returns the extracted source texts keyed by project-relative POSIX path.
    pub fn sources(&self) -> &BTreeMap<String, String> {
        &self.sources
    }

    /// Returns 1-indexed `(line, col)` for `span.start` within `file`, if source text is available.
    pub fn location_for(&self, file: &str, span: Span) -> Option<(usize, usize)> {
        let src = self.sources.get(file)?;
        Some(LineIndex::new(src).line_col(span.start))
    }
}

/// Unified documentation corpus spanning stdlib and an optional user project.
#[derive(Debug, Clone)]
pub struct DocCorpus {
    pub stdlib: Stdlib,
    pub project: Option<ProjectDocs>,
}

impl DocCorpus {
    pub fn from_stdlib(stdlib: Stdlib) -> Self {
        Self {
            stdlib,
            project: None,
        }
    }

    pub fn with_project(stdlib: Stdlib, project: ProjectDocs) -> Self {
        Self {
            stdlib,
            project: Some(project),
        }
    }

    /// Resolves 1-indexed `(line, col)` for `span.start` within `file` according to `origin`.
    pub fn location_for(
        &self,
        origin: &DocOrigin,
        file: &str,
        span: Span,
    ) -> Option<(usize, usize)> {
        match origin {
            DocOrigin::Builtin | DocOrigin::Stdlib => self.stdlib.location_for(file, span),
            DocOrigin::Project { .. } => self.project.as_ref()?.location_for(file, span),
        }
    }

    /// Yields `(origin, module)` pairs in deterministic order (project modules first, then stdlib).
    pub fn iter_modules(&self) -> Vec<(DocOrigin, &DocModule)> {
        let mut out = Vec::new();
        if let Some(proj) = &self.project {
            let origin = DocOrigin::Project {
                package: proj.name.clone(),
            };
            for m in &proj.modules {
                out.push((origin.clone(), m));
            }
        }
        for m in &self.stdlib.modules {
            out.push((DocOrigin::Stdlib, m));
        }
        out
    }
}

/// Fully extracted stdlib documentation model.
#[derive(Debug, Clone)]
pub struct Stdlib {
    pub modules: Vec<DocModule>,
    pub stubs: Vec<BuiltinStub>,
    pub prelude: Option<PreludeDecl>,
    pub traits: Option<TraitsDecl>,
    /// Root directory display name used in generated banners and diagnostics (e.g. `stdlib`).
    pub root: String,
    sources: BTreeMap<String, String>,
}

/// A ` ```gobln ` example extracted from a `///` block, wrapped into a runnable program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocTest {
    pub file: String,
    /// Qualified item name (e.g. `std.iter.fold`).
    pub item: String,
    /// Zero-based index of the example within the item's doc block.
    pub index: usize,
    pub span: Span,
    /// Complete program: hoisted `use` lines followed by `fn main() with(Io) { ... }`.
    pub program: String,
}

/// Loads all stdlib `.gob` sources from the canonical registry (`STDLIB_PRELUDE` +
/// sorted `STDLIB_MODULES`, honoring `GOB_STDLIB_DIR` when set), or exclusively from
/// `explicit_dir` when `--stdlib-dir` is provided.
pub fn load_stdlib_sources(
    explicit_dir: Option<&Path>,
) -> Result<(String, Vec<SourceFile>), String> {
    let (root, entries) = load_all_stdlib_sources(explicit_dir)?;
    let files = entries
        .into_iter()
        .map(|e| SourceFile::new(e.display_path, e.rel_path, e.source))
        .collect();
    Ok((root, files))
}

/// Recursively loads every `*.gob` file under `dir`, sorted deterministically by module path.
pub fn load_stdlib_dir(dir: &Path) -> Result<Vec<SourceFile>, String> {
    let (_, files) = load_stdlib_sources(Some(dir))?;
    Ok(files)
}

/// Maps a library-relative file path to its canonical module path:
/// `iter.gob` -> `std::iter`, `std/collections/bitset.gob` -> `std::collections::bitset`,
/// `web/dom.gob` -> `web::dom`, `bigint.gob` -> `bigint`.
pub fn module_path_for(rel: &str) -> String {
    let stem = rel.strip_suffix(".gob").unwrap_or(rel);
    if let Some((pkg, rest)) = stem.split_once('/')
        && gobln_syntax::stdlib::is_bundled_root(pkg)
    {
        return format!("{pkg}::{}", rest.replace('/', "::"));
    }
    if !stem.contains('/') && gobln_syntax::stdlib::is_bundled_root(stem) {
        return stem.to_string();
    }
    let stem = stem.strip_prefix("std/").unwrap_or(stem);
    format!("std::{}", stem.replace('/', "::"))
}

/// Extracts the leading `//!` module documentation block of `source` (after an optional shebang).
pub fn extract_module_doc(source: &str) -> Option<String> {
    let mut lines = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        if idx == 0 && line.starts_with("#!") {
            continue;
        }
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("//!") {
            lines.push(
                rest.strip_prefix(' ')
                    .unwrap_or(rest)
                    .trim_end()
                    .to_string(),
            );
        } else {
            break;
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

fn is_public(name: &str) -> bool {
    !name.starts_with('_')
}

/// Parses and extracts every stdlib module. Returns all parse diagnostics on failure.
pub fn extract_stdlib(root: &str, files: &[SourceFile]) -> Result<Stdlib, Vec<Diagnostic>> {
    let mut diags = Vec::new();
    let mut modules = Vec::new();
    let mut stubs = Vec::new();
    let mut prelude = None;
    let mut traits = None;
    let mut sources = BTreeMap::new();

    for file in files {
        sources.insert(file.path.clone(), file.source.clone());
        let program = match parse_stdlib_source(&file.path, &file.source) {
            Ok(p) => p,
            Err(d) => {
                diags.extend(d);
                continue;
            }
        };

        if file.rel == PRELUDE_FILE || file.rel == format!("std/{PRELUDE_FILE}") {
            let mut entries = Vec::new();
            for item in &program.items {
                if let Item::Use(u) = item {
                    let names: Vec<String> = match &u.kind {
                        UseKind::Selective(items) => items
                            .iter()
                            .filter_map(|it| match it {
                                UseItem::Named { name, .. } => Some(name.clone()),
                                UseItem::SelfModule { .. } => None,
                            })
                            .collect(),
                        UseKind::Qualified { .. } => u.path.last().cloned().into_iter().collect(),
                    };
                    let module_segments = match &u.kind {
                        UseKind::Selective(_) => &u.path[..],
                        UseKind::Qualified { .. } => &u.path[..u.path.len().saturating_sub(1)],
                    };
                    let module = module_segments.join("::");
                    for name in names {
                        entries.push(PreludeEntry {
                            module: module.clone(),
                            name,
                            span: u.span,
                        });
                    }
                }
            }
            prelude = Some(PreludeDecl {
                file: file.path.clone(),
                entries,
            });
            continue;
        }

        if file.rel == TRAITS_FILE || file.rel == format!("std/{TRAITS_FILE}") {
            let mut trait_docs = Vec::new();
            for item in &program.items {
                if let Item::BuiltinTrait(t) = item {
                    trait_docs.push(BuiltinTraitDoc {
                        name: t.name.clone(),
                        doc: t.doc.clone(),
                        methods: t.methods.iter().map(member_of).collect(),
                        span: t.span,
                    });
                }
            }
            traits = Some(TraitsDecl {
                file: file.path.clone(),
                module_doc: program.doc,
                traits: trait_docs,
            });
            continue;
        }

        let path = module_path_for(&file.rel);
        extract_module_recursive(
            &path,
            &file.path,
            program.doc,
            &program.items,
            &mut modules,
            Some(&mut stubs),
            false,
        );
    }

    if !diags.is_empty() {
        return Err(diags);
    }

    // Mark Prelude items directly from `prelude.gob` (`spec/docgen.md` §1.2).
    let prelude_set: BTreeSet<(String, String)> = prelude
        .as_ref()
        .map(|p| {
            p.entries
                .iter()
                .map(|e| (e.module.clone(), e.name.clone()))
                .collect()
        })
        .unwrap_or_default();
    for m in &mut modules {
        for it in &mut m.items {
            it.prelude = prelude_set.contains(&(m.path.clone(), it.name.clone()));
        }
    }

    modules.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Stdlib {
        modules,
        stubs,
        prelude,
        traits,
        root: root.trim_end_matches('/').to_string(),
        sources,
    })
}

pub(crate) fn extract_module_recursive(
    path: &str,
    file_path: &str,
    module_doc: Option<String>,
    raw_items: &[Item],
    modules: &mut Vec<DocModule>,
    mut stubs: Option<&mut Vec<BuiltinStub>>,
    include_private: bool,
) {
    let mut items = Vec::new();
    for item in raw_items {
        let extracted = match item {
            Item::Fn(f) => Some(DocItem {
                kind: DocItemKind::Fn,
                name: f.name.clone(),
                signature: render_fn_signature(
                    &f.name,
                    &f.type_params,
                    &f.params,
                    &f.ret_type,
                    &f.effects,
                ),
                doc: f.doc.clone(),
                members: Vec::new(),
                span: f.span,
                prelude: false,
            }),
            Item::BuiltinFn(sig) => {
                if let Some(stubs_out) = stubs.as_deref_mut() {
                    stubs_out.push(BuiltinStub {
                        module: path.to_string(),
                        file: file_path.to_string(),
                        sig: sig.clone(),
                    });
                }
                Some(DocItem {
                    kind: DocItemKind::BuiltinFn,
                    name: sig.name.clone(),
                    signature: render_fn_signature(
                        &sig.name,
                        &sig.type_params,
                        &sig.params,
                        &sig.ret_type,
                        &sig.effects,
                    ),
                    doc: sig.doc.clone(),
                    members: Vec::new(),
                    span: sig.span,
                    prelude: false,
                })
            }
            Item::Type(t) => Some(DocItem {
                kind: DocItemKind::Type,
                name: t.name.clone(),
                signature: render::render_type_decl(t),
                doc: t.doc.clone(),
                members: Vec::new(),
                span: t.span,
                prelude: false,
            }),
            Item::Enum(e) => Some(DocItem {
                kind: DocItemKind::Enum,
                name: e.name.clone(),
                signature: render::render_enum_decl(e),
                doc: e.doc.clone(),
                members: Vec::new(),
                span: e.span,
                prelude: false,
            }),
            Item::Effect(e) => Some(DocItem {
                kind: DocItemKind::Effect,
                name: e.name.clone(),
                signature: format!("{}{}", e.name, render_generics(&e.type_params)),
                doc: e.doc.clone(),
                members: e.ops.iter().map(member_of).collect(),
                span: e.span,
                prelude: false,
            }),
            Item::EffectAlias(a) => Some(DocItem {
                kind: DocItemKind::EffectAlias,
                name: a.name.clone(),
                signature: format!(
                    "{} = {}",
                    a.name,
                    a.members
                        .iter()
                        .map(render::render_effect_ref)
                        .collect::<Vec<_>>()
                        .join(" + ")
                ),
                doc: a.doc.clone(),
                members: Vec::new(),
                span: a.span,
                prelude: false,
            }),
            Item::Const(c) => Some(DocItem {
                kind: DocItemKind::Const,
                name: c.name.clone(),
                signature: format!("{}: {}", c.name, render_type_expr(&c.ty)),
                doc: c.doc.clone(),
                members: Vec::new(),
                span: c.span,
                prelude: false,
            }),
            Item::Mod(m) => {
                let child_path = format!("{path}::{}", m.name);
                let child_doc = m.inner_doc.clone().or_else(|| m.doc.clone());
                extract_module_recursive(
                    &child_path,
                    file_path,
                    child_doc,
                    &m.items,
                    modules,
                    stubs.as_deref_mut(),
                    include_private,
                );
                None
            }
            Item::Use(_)
            | Item::Extern(_)
            | Item::Test(_)
            | Item::Impl(_)
            | Item::BuiltinTrait(_) => None,
        };
        if let Some(it) = extracted
            && (include_private || is_public(&it.name))
        {
            items.push(it);
        }
    }
    modules.push(DocModule {
        path: path.to_string(),
        file: file_path.to_string(),
        module_doc,
        items,
    });
}

fn member_of(sig: &FnSig) -> DocMember {
    DocMember {
        name: sig.name.clone(),
        signature: render_fn_signature(
            &sig.name,
            &sig.type_params,
            &sig.params,
            &sig.ret_type,
            &sig.effects,
        ),
        doc: sig.doc.clone(),
        span: sig.span,
    }
}

impl Stdlib {
    /// Builds a diagnostic located in one of the loaded stdlib files.
    pub fn diag(
        &self,
        code: &str,
        message: impl Into<String>,
        file: &str,
        span: Span,
        ast_path: &str,
    ) -> Diagnostic {
        let source = self.sources.get(file).map(String::as_str).unwrap_or("");
        let line_index = LineIndex::new(source);
        Diagnostic::new(code, message, file, span, &line_index, ast_path)
    }

    /// Looks up the module that declares `path` (e.g. `std.iter`).
    pub fn module(&self, path: &str) -> Option<&DocModule> {
        self.modules.iter().find(|m| m.path == path)
    }

    /// Returns 1-indexed `(line, col)` for `span.start` within `file`, if source text is available.
    pub fn location_for(&self, file: &str, span: Span) -> Option<(usize, usize)> {
        let src = self.sources.get(file)?;
        Some(LineIndex::new(src).line_col(span.start))
    }

    /// Display path of the file that defines (or would define) `module`.
    pub fn file_for_module(&self, module: &str) -> String {
        self.module(module)
            .map(|m| m.file.clone())
            .unwrap_or_else(|| {
                format!(
                    "{}/{}.gob",
                    self.root,
                    module
                        .strip_prefix("std::")
                        .unwrap_or(module)
                        .replace("::", "/")
                )
            })
    }
}

/// Splits a `///` block into its first non-empty line (summary) and the full text.
pub fn doc_summary(doc: &str) -> Option<&str> {
    doc.lines().map(str::trim).find(|l| !l.is_empty())
}

/// Validates one doc block (summary length + allowed headings), pushing diagnostics.
fn check_doc_block(
    stdlib: &Stdlib,
    file: &str,
    span: Span,
    ast_path: &str,
    what: &str,
    doc: &str,
    out: &mut Vec<Diagnostic>,
) {
    match doc_summary(doc) {
        None => out.push(
            stdlib
                .diag(
                    E0602_INVALID_DOC_SUMMARY,
                    format!("doc comment of {what} has an empty summary line"),
                    file,
                    span,
                    ast_path,
                )
                .with_hint(
                    "Start the `///` block with a one-sentence summary (at most 80 characters).",
                ),
        ),
        Some(summary) => {
            let len = summary.chars().count();
            if len > MAX_SUMMARY_CHARS {
                out.push(
          stdlib
            .diag(
              E0602_INVALID_DOC_SUMMARY,
              format!("doc summary of {what} is {len} characters long (maximum {MAX_SUMMARY_CHARS})"),
              file,
              span,
              ast_path,
            )
            .with_expected(format!("at most {MAX_SUMMARY_CHARS} characters"))
            .with_actual(format!("{len} characters"))
            .with_hint("Shorten the first line and move details into the following paragraph or `# Notes`."),
        );
            }
        }
    }

    let mut in_fence = false;
    for line in doc.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || !trimmed.starts_with('#') {
            continue;
        }
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        let rest = &trimmed[hashes..];
        if !rest.starts_with(' ') {
            continue;
        }
        let title = rest.trim();
        if hashes != 1 || !ALLOWED_DOC_HEADINGS.contains(&title) {
            out.push(
                stdlib
                    .diag(
                        E0603_UNKNOWN_DOC_HEADING,
                        format!("doc comment of {what} uses unsupported heading `{trimmed}`"),
                        file,
                        span,
                        ast_path,
                    )
                    .with_expected(
                        "`# Complexity`, `# Traps`, `# FBIP`, `# Examples`, or `# Notes`",
                    )
                    .with_actual(format!("`{trimmed}`")),
            );
        }
    }
}

/// Doc-comment quality gates: every public declaration is documented, summaries are non-empty and
/// at most 80 characters, and only the five allowed `# Heading`s are used.
pub fn check_doc_comments(stdlib: &Stdlib) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for m in &stdlib.modules {
        for it in &m.items {
            let ast_path = format!("module/{}:{}", it.kind.keyword().replace(' ', "_"), it.name);
            let what = format!("`{}::{}`", m.path, it.name);
            match &it.doc {
        None => out.push(
          stdlib
            .diag(
              E0601_MISSING_DOC_COMMENT,
              format!("public {} {what} has no `///` doc comment", it.kind.keyword()),
              &m.file,
              it.span,
              &ast_path,
            )
            .with_hint("Add a `///` block directly above the declaration, or prefix the name with `_` to make it private."),
        ),
        Some(doc) => check_doc_block(stdlib, &m.file, it.span, &ast_path, &what, doc, &mut out),
      }
            for member in &it.members {
                if let Some(doc) = &member.doc {
                    let what = format!("`{}::{}`", it.name, member.name);
                    check_doc_block(
                        stdlib,
                        &m.file,
                        member.span,
                        &format!("{ast_path}/fn:{}", member.name),
                        &what,
                        doc,
                        &mut out,
                    );
                }
            }
        }
    }
    if let Some(td) = &stdlib.traits {
        for tr in &td.traits {
            let ast_path = format!("traits/trait:{}", tr.name);
            let what = format!("`{}`", tr.name);
            match &tr.doc {
                None => out.push(
                    stdlib
                        .diag(
                            E0601_MISSING_DOC_COMMENT,
                            format!("built-in trait {what} has no `///` doc comment"),
                            &td.file,
                            tr.span,
                            &ast_path,
                        )
                        .with_hint(
                            "Add a `///` block directly above the `builtin trait` declaration.",
                        ),
                ),
                Some(doc) => {
                    check_doc_block(stdlib, &td.file, tr.span, &ast_path, &what, doc, &mut out)
                }
            }
            for member in &tr.methods {
                if let Some(doc) = &member.doc {
                    let mwhat = format!("`{}::{}`", tr.name, member.name);
                    check_doc_block(
                        stdlib,
                        &td.file,
                        member.span,
                        &format!("{ast_path}/fn:{}", member.name),
                        &mwhat,
                        doc,
                        &mut out,
                    );
                }
            }
        }
    }
    out
}

/// Runs every static gate of `gob doc --check` against the compiler registries
/// (doc comments, `builtin fn` sync with `gobln-typeck`, `builtin trait` sync, Prelude consistency).
pub fn check_stdlib(stdlib: &Stdlib) -> Vec<Diagnostic> {
    let mut out = check_doc_comments(stdlib);
    out.extend(check_builtin_sync(stdlib, BUILTIN_FNS, PLANNED_BUILTINS));
    out.extend(check_trait_sync(stdlib, CLOSED_BOUND_TRAITS));
    out.extend(check_prelude_sync(stdlib, &prelude_symbols()));
    out
}

/// Extracts every ` ```gobln ` example from `///` blocks and wraps it into a runnable program:
/// `use` lines are hoisted to the top level and the rest becomes the body of `fn main() with(Io)`.
pub fn extract_doctests(stdlib: &Stdlib) -> Vec<DocTest> {
    let mut tests = Vec::new();
    if let Some(td) = &stdlib.traits {
        for tr in &td.traits {
            let mut docs: Vec<(String, &str, Span)> = Vec::new();
            if let Some(doc) = &tr.doc {
                docs.push((format!("traits::{}", tr.name), doc, tr.span));
            }
            for member in &tr.methods {
                if let Some(doc) = &member.doc {
                    docs.push((
                        format!("traits::{}::{}", tr.name, member.name),
                        doc,
                        member.span,
                    ));
                }
            }
            for (item, doc, span) in docs {
                for (index, code) in gobln_blocks(doc).into_iter().enumerate() {
                    tests.push(DocTest {
                        file: td.file.clone(),
                        item: item.clone(),
                        index,
                        span,
                        program: wrap_doctest(&code),
                    });
                }
            }
        }
    }
    for m in &stdlib.modules {
        for it in &m.items {
            let mut docs: Vec<(String, &str, Span)> = Vec::new();
            if let Some(doc) = &it.doc {
                docs.push((format!("{}.{}", m.path, it.name), doc, it.span));
            }
            for member in &it.members {
                if let Some(doc) = &member.doc {
                    docs.push((
                        format!("{}::{}::{}", m.path, it.name, member.name),
                        doc,
                        member.span,
                    ));
                }
            }
            for (item, doc, span) in docs {
                for (index, code) in gobln_blocks(doc).into_iter().enumerate() {
                    tests.push(DocTest {
                        file: m.file.clone(),
                        item: item.clone(),
                        index,
                        span,
                        program: wrap_doctest(&code),
                    });
                }
            }
        }
    }
    tests
}

/// Extracts every ` ```gobln ` example from public items (and module docs) in `project`,
/// reusing [`gobln_blocks`] and [`wrap_doctest`]. Leading-`_` private items are always skipped.
pub fn extract_project_doctests(project: &ProjectDocs) -> Vec<DocTest> {
    let mut tests = Vec::new();
    for m in &project.modules {
        if let Some(doc) = &m.module_doc {
            for (index, code) in gobln_blocks(doc).into_iter().enumerate() {
                tests.push(DocTest {
                    file: m.file.clone(),
                    item: m.path.clone(),
                    index,
                    span: Span::new(0, 0),
                    program: wrap_doctest(&code),
                });
            }
        }
        for it in &m.items {
            if it.name.starts_with('_') {
                continue;
            }
            let mut docs: Vec<(String, &str, Span)> = Vec::new();
            if let Some(doc) = &it.doc {
                docs.push((format!("{}::{}", m.path, it.name), doc, it.span));
            }
            for member in &it.members {
                if member.name.starts_with('_') {
                    continue;
                }
                if let Some(doc) = &member.doc {
                    docs.push((
                        format!("{}::{}::{}", m.path, it.name, member.name),
                        doc,
                        member.span,
                    ));
                }
            }
            for (item, doc, span) in docs {
                for (index, code) in gobln_blocks(doc).into_iter().enumerate() {
                    tests.push(DocTest {
                        file: m.file.clone(),
                        item: item.clone(),
                        index,
                        span,
                        program: wrap_doctest(&code),
                    });
                }
            }
        }
    }
    tests
}

fn gobln_blocks(doc: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in doc.lines() {
        let trimmed = line.trim();
        match current.as_mut() {
            None if trimmed == "```gobln" => current = Some(String::new()),
            None => {}
            Some(_) if trimmed == "```" => blocks.extend(current.take()),
            Some(buf) => {
                buf.push_str(line);
                buf.push('\n');
            }
        }
    }
    blocks
}

/// Wraps a doctest body into a complete program (see [`extract_doctests`]).
pub fn wrap_doctest(code: &str) -> String {
    if code.lines().any(|l| l.trim_start().starts_with("fn main(")) {
        return format!("{code}\n");
    }
    let mut uses = String::new();
    let mut body = String::new();
    for line in code.lines() {
        if line.trim_start().starts_with("use ") {
            uses.push_str(line.trim());
            uses.push('\n');
        } else if line.trim().is_empty() {
            body.push('\n');
        } else {
            body.push_str("  ");
            body.push_str(line);
            body.push('\n');
        }
    }
    let sep = if uses.is_empty() { "" } else { "\n" };
    format!("{uses}{sep}fn main() with(Io) {{\n{body}}}\n")
}

/// Compares freshly generated content with the file on disk (`None` = missing file).
/// Returns a [`E0606_STALE_GENERATED_DOC`] diagnostic pointing at the first differing line.
pub fn compare_generated(path: &str, expected: &str, actual: Option<&str>) -> Option<Diagnostic> {
    let empty_index = LineIndex::new("");
    match actual {
        None => Some(
            Diagnostic::new(
                E0606_STALE_GENERATED_DOC,
                format!("generated documentation `{path}` does not exist"),
                path,
                Span::new(0, 0),
                &empty_index,
                "doc",
            )
            .with_hint("If running inside the gobln compiler repo, run `gob doc --format ai-md -o doc/ai/stdlib.md` to generate it; in a user project (e.g., created with `gob new`), run `gob doc` to build HTML docs instead."),
        ),
        Some(actual) if actual == expected => None,
        Some(actual) => {
            let mut offset = 0;
            let mut line_no = 1;
            let mut exp_lines = expected.split_inclusive('\n');
            let mut act_lines = actual.split_inclusive('\n');
            let (exp_line, act_line) = loop {
                match (exp_lines.next(), act_lines.next()) {
                    (Some(e), Some(a)) if e == a => {
                        offset += a.len();
                        line_no += 1;
                    }
                    (e, a) => break (e.unwrap_or("<end of file>"), a.unwrap_or("<end of file>")),
                }
            };
            let index = LineIndex::new(actual);
            Some(
        Diagnostic::new(
          E0606_STALE_GENERATED_DOC,
          format!("generated documentation `{path}` is out of date (first difference at line {line_no})"),
          path,
          Span::new(offset, offset),
          &index,
          "doc",
        )
        .with_expected(format!("`{}`", exp_line.trim_end()))
        .with_actual(format!("`{}`", act_line.trim_end()))
        .with_hint("Run `gob doc --format ai-md -o doc/ai/stdlib.md` to regenerate it from `library/std/`, then sync templates with `rake docs:sync_templates`."),
      )
        }
    }
}

/// Renders the full set of generated outputs keyed by path relative to the output directory
/// for `--format md`.
pub fn render_md_outputs(stdlib: &Stdlib) -> Vec<(String, String)> {
    render_module_markdown(stdlib)
}

#[cfg(test)]
mod tests {
    use gobln_syntax::diagnostic::{
        E0601_MISSING_DOC_COMMENT, E0602_INVALID_DOC_SUMMARY, E0603_UNKNOWN_DOC_HEADING,
        E0604_BUILTIN_STUB_MISMATCH, E0605_PRELUDE_MISMATCH, E0606_STALE_GENERATED_DOC,
    };
    use gobln_typeck::{BuiltinFnSpec, PreludeKind, PreludeSymbol};

    use super::*;

    fn extract(files: &[(&str, &str)]) -> Stdlib {
        let sources: Vec<SourceFile> = files
            .iter()
            .map(|(rel, src)| SourceFile::new(format!("library/std/{rel}"), *rel, *src))
            .collect();
        extract_stdlib("library/std", &sources).expect("test stdlib sources must parse")
    }

    #[test]
    fn doc_comment_quality_gates_enforce_presence_summary_length_and_headings() {
        let long_summary = "a".repeat(81);
        let src = format!(
            r#"//! Demo module.

fn undocumented_pub(x: i64) -> i64 {{
  x
}}

fn _private_helper(x: i64) -> i64 {{
  x
}}

///
fn empty_summary(x: i64) -> i64 {{
  x
}}

/// {long_summary}
fn too_long_summary(x: i64) -> i64 {{
  x
}}

/// Valid summary.
///
/// # BadHeading
/// Not allowed.
fn bad_heading(x: i64) -> i64 {{
  x
}}

/// Valid summary with all allowed headings and code fence.
///
/// # Complexity
/// `O(1)`.
///
/// # Traps
/// None.
///
/// # FBIP
/// In-place when unique.
///
/// # Examples
/// ```gobln
/// // # NotAHeadingInsideFence
/// assert(true);
/// ```
///
/// # Notes
/// Extra notes.
fn good_fn(x: i64) -> i64 {{
  x
}}
"#
        );

        let stdlib = extract(&[("demo.gob", &src)]);
        let diags = check_doc_comments(&stdlib);

        // `_private_helper` and `good_fn` must produce zero errors.
        assert!(
            !diags.iter().any(|d| d.message.contains("_private_helper")),
            "private `_` item must be exempt: {diags:?}"
        );
        assert!(
            !diags.iter().any(|d| d.message.contains("good_fn")),
            "valid doc block must pass: {diags:?}"
        );

        assert!(
            diags
                .iter()
                .any(|d| d.error_code == E0601_MISSING_DOC_COMMENT
                    && d.message.contains("undocumented_pub"))
        );
        assert!(
            diags
                .iter()
                .any(|d| d.error_code == E0602_INVALID_DOC_SUMMARY
                    && d.message.contains("empty_summary"))
        );
        assert!(
            diags
                .iter()
                .any(|d| d.error_code == E0602_INVALID_DOC_SUMMARY
                    && d.message.contains("too_long_summary"))
        );
        assert!(diags.iter().any(
            |d| d.error_code == E0603_UNKNOWN_DOC_HEADING && d.message.contains("bad_heading")
        ));
    }

    #[test]
    fn builtin_sync_detects_missing_ghost_signature_and_effect_drift() {
        let registry = [
            BuiltinFnSpec {
                module: "std::iter",
                name: "fold",
                signature: "fold[T, A, C](xs: C, init: A, f: fn(A, T) -> A) -> A",
            },
            BuiltinFnSpec {
                module: "std::iter",
                name: "event_loop",
                signature: "event_loop[S](init: S, f: fn(S) -> Step[S]) -> S with(Diverge)",
            },
            BuiltinFnSpec {
                module: "std::iter",
                name: "missing_one",
                signature: "missing_one(x: i64) -> i64",
            },
        ];

        // 1. Alpha-equivalent generic names (`Acc` vs `A`) and matching effects pass when complete.
        let clean = extract(&[(
            "iter.gob",
            r#"//! Iter.

/// Folds left.
builtin fn fold[Elem, Acc, Coll](xs: Coll, init: Acc, f: fn(Acc, Elem) -> Acc) -> Acc;

/// Runs loop.
builtin fn event_loop[State](init: State, f: fn(State) -> Step[State]) -> State with(Diverge);

/// Present.
builtin fn missing_one(x: i64) -> i64;
"#,
        )]);
        assert!(check_builtin_sync(&clean, &registry, &[]).is_empty());

        // 2. Drift: wrong arity, missing `with(Diverge)`, missing stub, and ghost stub.
        let drifted = extract(&[(
            "iter.gob",
            r#"//! Iter.

/// Wrong parameter type and arity.
builtin fn fold[T, A, C](xs: C, init: A) -> A;

/// Missing Diverge effect.
builtin fn event_loop[S](init: S, f: fn(S) -> Step[S]) -> S;

/// Unregistered ghost stub.
builtin fn phantom(x: i64) -> i64;

/// Explicitly planned stub.
builtin fn future_op(x: i64) -> i64;
"#,
        )]);
        let diags = check_builtin_sync(&drifted, &registry, &["future_op"]);
        assert!(
            diags
                .iter()
                .all(|d| d.error_code == E0604_BUILTIN_STUB_MISMATCH)
        );
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("fold") && d.message.contains("parameter arity"))
        );
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("event_loop")
                    && d.message.contains("`with(...)` effects"))
        );
        assert!(diags.iter().any(
            |d| d.message.contains("missing_one") && d.message.contains("no `builtin fn` stub")
        ));
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("phantom") && d.message.contains("ghost stub"))
        );
        assert!(
            !diags.iter().any(|d| d.message.contains("future_op")),
            "planned stub must be allowed: {diags:?}"
        );
    }

    #[test]
    fn prelude_sync_detects_missing_extra_and_unresolved_symbols() {
        let expected = [
            PreludeSymbol {
                module: "std::demo",
                name: "alpha",
                kind: PreludeKind::Fn,
            },
            PreludeSymbol {
                module: "std::demo",
                name: "Beta",
                kind: PreludeKind::Type,
            },
        ];

        let ok = extract(&[
            (
                "demo.gob",
                "//! Demo.\n\n/// Alpha.\nfn alpha() {}\n\n/// Beta.\ntype Beta = (x: i64);\n",
            ),
            (
                "prelude.gob",
                "//! Prelude.\nuse std::demo::{Beta, alpha};\n",
            ),
        ]);
        assert!(check_prelude_sync(&ok, &expected).is_empty());
        assert!(ok.modules[0].items.iter().all(|i| i.prelude));

        let bad = extract(&[
            (
                "demo.gob",
                "//! Demo.\n\n/// Alpha.\nfn alpha() {}\n\n/// Beta.\ntype Beta = (x: i64);\n\n/// Gamma.\nfn gamma() {}\n",
            ),
            (
                "prelude.gob",
                "//! Prelude.\nuse std::demo::{alpha, gamma, does_not_exist};\n",
            ),
        ]);
        let diags = check_prelude_sync(&bad, &expected);
        assert!(diags.iter().all(|d| d.error_code == E0605_PRELUDE_MISMATCH));
        assert!(
            diags
                .iter()
                .any(|d| d.message.contains("std::demo::Beta") && d.message.contains("missing"))
        );
        assert!(diags.iter().any(|d| d.message.contains("std::demo::gamma")
            && d.message.contains("not a default Prelude")));
        assert!(diags.iter().any(
            |d| d.message.contains("does_not_exist") && d.message.contains("does not resolve")
        ));
    }

    #[test]
    fn renders_canonical_signatures_and_detects_stale_output() {
        let stdlib = extract(&[
            (
                "demo.gob",
                r#"//! Demo module.

/// Pure unit function (omits `-> ()` and `with(...)`).
builtin fn noop(x: i64);

/// Effectful generic function.
builtin fn run[T: Eq + Show](x: T) -> bool with(Diverge);

/// Circle constant.
const PI: f64 = 3.14;
"#,
            ),
            ("prelude.gob", "//! Prelude.\nuse std::demo::noop;\n"),
        ]);
        assert_eq!(DocItemKind::Const.keyword(), "const");
        let ai_md = render_ai_markdown(&stdlib);
        assert!(ai_md.contains("- `builtin fn noop(x: i64)` *(prelude)* — Pure unit function"));
        assert!(!ai_md.contains("noop(x: i64) -> ()"));
        assert!(ai_md.contains("- `builtin fn run[T: Eq + Show](x: T) -> bool with(Diverge)` — Effectful generic function."));
        assert!(ai_md.contains("- `const PI: f64` — Circle constant."));
        assert!(!ai_md.contains("let const PI"));
        assert!(!ai_md.contains("const const PI"));

        assert!(compare_generated("doc/ai/stdlib.md", &ai_md, Some(&ai_md)).is_none());
        let missing = compare_generated("doc/ai/stdlib.md", &ai_md, None)
            .expect("must detect missing file");
        assert_eq!(missing.error_code, E0606_STALE_GENERATED_DOC);
        let missing_hint = missing.hint.as_deref().unwrap_or("");
        assert!(
            missing_hint.contains("gob doc --format ai-md -o doc/ai/stdlib.md")
                && missing_hint.contains("user project")
                && missing_hint.contains("gob doc"),
            "unexpected missing-doc hint: {missing_hint}"
        );
        let stale = compare_generated("doc/ai/stdlib.md", &ai_md, Some("# Outdated\n"))
            .expect("must detect drift");
        assert_eq!(stale.error_code, E0606_STALE_GENERATED_DOC);

        let pages = render_md_outputs(&stdlib);
        assert_eq!(pages.len(), 2);
        assert!(
            pages
                .iter()
                .any(|(name, body)| name == "index.md" && body.contains("std::demo"))
        );
        assert!(
            pages
                .iter()
                .any(|(name, body)| name == "std.demo.md"
                    && body.contains("builtin fn noop(x: i64);"))
        );
        assert!(
            pages
                .iter()
                .any(|(name, body)| name == "std.demo.md" && body.contains("const PI: f64;"))
        );
    }

    #[test]
    fn trait_sync_detects_missing_extra_and_duplicate_traits() {
        let expected = ["Eq", "Ord"];

        let ok = extract(&[(
            "traits.gob",
            "//! Traits.\n\n/// Equality.\nbuiltin trait Eq {}\n\n/// Ordering.\nbuiltin trait Ord {}\n",
        )]);
        assert!(check_trait_sync(&ok, &expected).is_empty());

        let missing_and_extra = extract(&[(
            "traits.gob",
            "//! Traits.\n\n/// Equality.\nbuiltin trait Eq {}\n\n/// Extra.\nbuiltin trait Bogus {}\n",
        )]);
        let diags = check_trait_sync(&missing_and_extra, &expected);
        assert!(
            diags
                .iter()
                .all(|d| d.error_code == E0604_BUILTIN_STUB_MISMATCH)
        );
        assert!(diags.iter().any(|d| d.message.contains("Ord") && d.message.contains("no `builtin trait` stub")));
        assert!(
            diags.iter().any(|d| d.message.contains("Bogus")
                && d.message.contains("not in `CLOSED_BOUND_TRAITS`"))
        );

        let dup = extract(&[(
            "traits.gob",
            "//! Traits.\n\n/// Eq 1.\nbuiltin trait Eq {}\n\n/// Eq 2.\nbuiltin trait Eq {}\n\n/// Ord.\nbuiltin trait Ord {}\n",
        )]);
        let dup_diags = check_trait_sync(&dup, &expected);
        assert!(
            dup_diags
                .iter()
                .all(|d| d.error_code == E0604_BUILTIN_STUB_MISMATCH)
        );
        assert!(
            dup_diags
                .iter()
                .any(|d| d.message.contains("duplicate `builtin trait Eq`"))
        );

        let missing_file = extract(&[("demo.gob", "//! Demo.\n")]);
        let mf_diags = check_trait_sync(&missing_file, &expected);
        assert!(
            mf_diags
                .iter()
                .all(|d| d.error_code == E0604_BUILTIN_STUB_MISMATCH)
        );
        assert!(mf_diags.iter().any(|d| d.message.contains("traits.gob")));
    }

    #[test]
    fn extract_doctests_collects_trait_and_method_examples() {
        let stdlib = extract(&[(
            "traits.gob",
            "//! Traits.\n\n/// Equality.\n///\n/// # Examples\n/// ```gobln\n/// assert(1 == 1);\n/// ```\nbuiltin trait Eq {\n  /// Compare.\n  ///\n  /// # Examples\n  /// ```gobln\n  /// assert(Eq::eq(1, 1));\n  /// ```\n  fn eq(a: Self, b: Self) -> bool;\n}\n",
        )]);
        let dts = extract_doctests(&stdlib);
        assert_eq!(dts.len(), 2);
        assert_eq!(dts[0].item, "traits::Eq");
        assert_eq!(dts[1].item, "traits::Eq::eq");
    }
}
