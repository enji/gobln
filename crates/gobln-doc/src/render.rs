//! Canonical signature and Markdown rendering for `gob doc`.

use std::collections::BTreeMap;

use gobln_syntax::LineIndex;
use gobln_syntax::ast::{
    EffectRef, EnumDecl, GenericParam, Param, TraitBound, TypeDecl, TypeExpr, TypeExprKind,
};

use crate::{DocItem, DocItemKind, DocModule, Stdlib, doc_summary};

/// Generic-parameter renaming used for alpha-equivalent signature comparison.
pub(crate) type Subst = BTreeMap<String, String>;

pub(crate) fn render_type_with(t: &TypeExpr, subst: &Subst) -> String {
    match &t.kind {
        TypeExprKind::Unit => "()".to_string(),
        TypeExprKind::Never => "!".to_string(),
        TypeExprKind::Prim(p) => p.as_str().to_string(),
        TypeExprKind::ConstInt(n) => n.to_string(),
        TypeExprKind::Named { name, args } => {
            let head = subst.get(name).cloned().unwrap_or_else(|| name.clone());
            if args.is_empty() {
                head
            } else {
                let rendered: Vec<_> = args.iter().map(|a| render_type_with(a, subst)).collect();
                format!("{head}[{}]", rendered.join(", "))
            }
        }
        TypeExprKind::Tuple(elems) => {
            let rendered: Vec<_> = elems.iter().map(|e| render_type_with(e, subst)).collect();
            if rendered.len() == 1 {
                format!("({},)", rendered[0])
            } else {
                format!("({})", rendered.join(", "))
            }
        }
        TypeExprKind::Fn {
            params,
            ret,
            effects,
        } => {
            let ps: Vec<_> = params.iter().map(|p| render_type_with(p, subst)).collect();
            // Inside function types the unit return is written explicitly (`fn(T) -> ()`).
            let mut out = format!("fn({}) -> {}", ps.join(", "), render_type_with(ret, subst));
            if !effects.is_empty() {
                let es: Vec<_> = effects
                    .iter()
                    .map(|e| render_effect_ref_with(e, subst))
                    .collect();
                out.push_str(&format!(" with({})", es.join(", ")));
            }
            out
        }
    }
}

/// Renders a type expression canonically (`[]` generics, `.` paths).
pub fn render_type_expr(t: &TypeExpr) -> String {
    render_type_with(t, &Subst::new())
}

pub(crate) fn render_effect_ref_with(e: &EffectRef, subst: &Subst) -> String {
    if e.args.is_empty() {
        e.name.clone()
    } else {
        let args: Vec<_> = e.args.iter().map(|a| render_type_with(a, subst)).collect();
        format!("{}[{}]", e.name, args.join(", "))
    }
}

pub(crate) fn render_effect_ref(e: &EffectRef) -> String {
    render_effect_ref_with(e, &Subst::new())
}

pub(crate) fn render_bound_with(b: &TraitBound, subst: &Subst) -> String {
    if b.args.is_empty() {
        b.name.clone()
    } else {
        let args: Vec<_> = b.args.iter().map(|a| render_type_with(a, subst)).collect();
        format!("{}[{}]", b.name, args.join(", "))
    }
}

/// Renders generic parameters (`[T: Eq + Show, U]`), or `""` when there are none.
pub fn render_generics(params: &[GenericParam]) -> String {
    if params.is_empty() {
        return String::new();
    }
    let subst = Subst::new();
    let rendered: Vec<_> = params
        .iter()
        .map(|g| {
            if g.bounds.is_empty() {
                g.name.clone()
            } else {
                let bs: Vec<_> = g
                    .bounds
                    .iter()
                    .map(|b| render_bound_with(b, &subst))
                    .collect();
                format!("{}: {}", g.name, bs.join(" + "))
            }
        })
        .collect();
    format!("[{}]", rendered.join(", "))
}

/// Renders a canonical function signature without the `fn` keyword:
/// `-> ()` is omitted for unit returns and `with(...)` is omitted when pure.
pub fn render_fn_signature(
    name: &str,
    type_params: &[GenericParam],
    params: &[Param],
    ret: &TypeExpr,
    effects: &[EffectRef],
) -> String {
    let ps: Vec<_> = params
        .iter()
        .map(|p| format!("{}: {}", p.name, render_type_expr(&p.ty)))
        .collect();
    let mut out = format!("{name}{}({})", render_generics(type_params), ps.join(", "));
    if ret.kind != TypeExprKind::Unit {
        out.push_str(&format!(" -> {}", render_type_expr(ret)));
    }
    if !effects.is_empty() {
        let es: Vec<_> = effects.iter().map(render_effect_ref).collect();
        out.push_str(&format!(" with({})", es.join(", ")));
    }
    out
}

fn render_derives(derives: &[String]) -> String {
    if derives.is_empty() {
        String::new()
    } else {
        format!(" derive({})", derives.join(", "))
    }
}

pub(crate) fn render_type_decl(t: &TypeDecl) -> String {
    let fields: Vec<_> = t
        .fields
        .iter()
        .map(|f| {
            let base = format!("{}: {}", f.name, render_type_expr(&f.ty));
            if f.default.is_some() {
                format!("{base} = ...")
            } else {
                base
            }
        })
        .collect();
    format!(
        "{}{} = ({}){}",
        t.name,
        render_generics(&t.type_params),
        fields.join(", "),
        render_derives(&t.derives)
    )
}

pub(crate) fn render_enum_decl(e: &EnumDecl) -> String {
    let variants: Vec<_> = e
        .variants
        .iter()
        .map(|v| {
            if v.payloads.is_empty() {
                v.name.clone()
            } else {
                let ps: Vec<_> = v
                    .payloads
                    .iter()
                    .map(|p| match &p.name {
                        Some(n) => format!("{n}: {}", render_type_expr(&p.ty)),
                        None => render_type_expr(&p.ty),
                    })
                    .collect();
                format!("{}({})", v.name, ps.join(", "))
            }
        })
        .collect();
    format!(
        "{}{}{} {{ {} }}",
        e.name,
        render_generics(&e.type_params),
        render_derives(&e.derives),
        variants.join(", ")
    )
}

/// User-facing declaration line (retaining `builtin fn` to distinguish compiler stubs from pure `.gob` functions).
pub(crate) fn display_decl(it: &DocItem) -> String {
    format!("{} {}", it.kind.keyword(), it.signature)
}

/// Escapes characters that would break a Markdown table-free bullet summary (none needed today,
/// but keep summaries on a single line).
pub(crate) fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Extracts the prose lines under `# Notes` (stopping at the next heading or fence), flattened to one line.
pub(crate) fn doc_notes(doc: &str) -> Option<String> {
    let mut in_notes = false;
    let mut in_fence = false;
    let mut lines = Vec::new();
    for line in doc.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            if in_notes {
                break;
            }
            continue;
        }
        if !in_fence && trimmed.starts_with('#') {
            if in_notes {
                break;
            }
            in_notes = trimmed == "# Notes";
            continue;
        }
        if in_notes && !trimmed.is_empty() {
            lines.push(trimmed);
        }
    }
    if lines.is_empty() {
        None
    } else {
        Some(lines.join(" "))
    }
}

/// Extracts fenced code block contents under `# Examples` (without the surrounding fences).
pub(crate) fn doc_examples(doc: &str) -> Vec<String> {
    let mut in_examples = false;
    let mut in_fence = false;
    let mut cur = Vec::new();
    let mut out = Vec::new();
    for line in doc.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            if in_fence {
                if in_examples && !cur.is_empty() {
                    out.push(cur.join("\n"));
                }
                cur.clear();
                in_fence = false;
            } else {
                in_fence = true;
            }
            continue;
        }
        if in_fence {
            if in_examples {
                cur.push(line.to_string());
            }
            continue;
        }
        if trimmed.starts_with('#') {
            in_examples = trimmed == "# Examples";
        }
    }
    out
}

/// Extracts prose sections under `# Heading` other than `# Notes` and `# Examples` (for `--full`).
pub(crate) fn doc_extra_sections(doc: &str) -> Vec<(String, String)> {
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut current: Option<(String, Vec<String>)> = None;
    let mut in_fence = false;
    for line in doc.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            if let Some((_, ref mut body)) = current {
                body.push(line.to_string());
            }
            continue;
        }
        if !in_fence && let Some(heading) = trimmed.strip_prefix("# ") {
            if let Some((h, body)) = current.take() {
                let text = body.join("\n").trim().to_string();
                if !text.is_empty() {
                    sections.push((h, text));
                }
            }
            let h = heading.trim();
            if h != "Notes" && h != "Examples" {
                current = Some((h.to_string(), Vec::new()));
            }
            continue;
        }
        if let Some((_, ref mut body)) = current {
            body.push(line.to_string());
        }
    }
    if let Some((h, body)) = current {
        let text = body.join("\n").trim().to_string();
        if !text.is_empty() {
            sections.push((h, text));
        }
    }
    sections
}

const AI_MD_HEADER: &str = "# Gobln Standard Library Reference\n";

/// Renders the compact AI reference (`doc/ai/stdlib.md`): signatures + first-line summaries,
/// with Prelude items (from `library/std/prelude.gob`) marked.
pub fn render_ai_markdown(stdlib: &Stdlib) -> String {
    let mut out = String::new();
    out.push_str(AI_MD_HEADER);
    out.push('\n');
    out.push_str(&format!(
    "> Generated by `gob doc --format ai-md -o doc/ai/stdlib.md` from `{root}/`. Do not edit by hand: update the `///` doc comments in `{root}/*.gob` and run `gob doc --format ai-md -o doc/ai/stdlib.md`.\n",
    root = stdlib.root
  ));
    out.push_str("> Signatures use canonical form: `[]` generics, `::` paths, no `-> ()` on unit returns, no `with(...)` when pure.\n");
    out.push_str("> Items marked *(prelude)* are in scope in every module without `use`.\n\n");

    // Prelude overview grouped by module, in `library/std/prelude.gob` order.
    if let Some(prelude) = &stdlib.prelude {
        out.push_str("## Prelude\n\n");
        let mut groups: Vec<(String, Vec<String>)> = Vec::new();
        for e in &prelude.entries {
            match groups.iter_mut().find(|(m, _)| *m == e.module) {
                Some((_, names)) => names.push(format!("`{}`", e.name)),
                None => groups.push((e.module.clone(), vec![format!("`{}`", e.name)])),
            }
        }
        for (module, names) in groups {
            out.push_str(&format!("- `{module}`: {}\n", names.join(", ")));
        }
        out.push('\n');
    }

    out.push_str("## Built-in Traits\n\n");
    out.push_str("Gobln has a closed set of first-order built-in traits (no user-defined `trait` or inherent `impl Type { ... }` blocks). Custom `impl Trait for Type` is allowed on user-defined nominal types in their defining module with pure methods and no duplicate/`derive` conflicts (except `AsPath`, `Float`, and `Signed`, which are built-in only):\n\n");
    if let Some(td) = &stdlib.traits {
        for tr in &td.traits {
            let summary = tr
                .doc
                .as_deref()
                .and_then(doc_summary)
                .map(one_line)
                .unwrap_or_default();
            let notes = tr.doc.as_deref().and_then(doc_notes).unwrap_or_default();
            let body = match (summary.is_empty(), notes.is_empty()) {
                (true, true) => String::new(),
                (false, true) => format!(" — {summary}"),
                (true, false) => format!(" — {notes}"),
                (false, false) => format!(" — {summary} {notes}"),
            };
            out.push_str(&format!("- `{}`{body}\n", tr.name));
        }
    }
    out.push_str("- Derive-only markers (not generic bounds): `derive(Discriminant)` on `enum`, `derive(CRepr)` on `type` records.\n\n");

    for m in &stdlib.modules {
        render_ai_module(m, &mut out);
    }
    while out.ends_with("\n\n") {
        out.pop();
    }
    out
}

fn render_ai_module(m: &DocModule, out: &mut String) {
    out.push_str(&format!("## `{}`\n\n", m.path));
    if let Some(doc) = &m.module_doc {
        out.push_str(doc.trim_end());
        out.push_str("\n\n");
    }
    if m.items.is_empty() {
        out.push_str("_No documented declarations._\n\n");
        return;
    }
    for it in &m.items {
        let summary = it
            .doc
            .as_deref()
            .and_then(doc_summary)
            .map(one_line)
            .unwrap_or_default();
        let prelude = if it.prelude { " *(prelude)*" } else { "" };
        let sep = if summary.is_empty() { "" } else { " — " };
        out.push_str(&format!(
            "- `{}`{prelude}{sep}{summary}\n",
            display_decl(it)
        ));
        for member in &it.members {
            let msummary = member
                .doc
                .as_deref()
                .and_then(doc_summary)
                .map(one_line)
                .unwrap_or_default();
            let msep = if msummary.is_empty() { "" } else { " — " };
            out.push_str(&format!(
                "  - `{}::{}`{msep}{msummary}\n",
                it.name, member.signature
            ));
        }
    }
    out.push('\n');
}

/// Demotes `# Heading` lines in a `///` body (outside code fences) by `levels` so they nest
/// under the item heading in human-readable pages.
fn demote_headings(doc: &str, levels: usize) -> String {
    let mut in_fence = false;
    let prefix = "#".repeat(levels);
    let mut out = String::new();
    for line in doc.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
        }
        if !in_fence && trimmed.starts_with('#') {
            out.push_str(&prefix);
            out.push_str(trimmed);
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// Renders full human-readable Markdown pages (`--format md`): one `<module>.md` per module with
/// complete `///` bodies, plus an `index.md`. Returns `(relative file name, content)` pairs.
pub fn render_module_markdown(stdlib: &Stdlib) -> Vec<(String, String)> {
    let mut pages = Vec::new();
    let mut index = String::from("# Gobln Standard Library API\n\n");
    index.push_str(&format!(
        "> Generated by `gob doc --format md` from `{}/`. Do not edit by hand.\n\n",
        stdlib.root
    ));
    for m in &stdlib.modules {
        let file_name = format!("{}.md", m.path.replace("::", "."));
        let summary = m
            .module_doc
            .as_deref()
            .and_then(doc_summary)
            .map(one_line)
            .unwrap_or_default();
        let sep = if summary.is_empty() { "" } else { " — " };
        index.push_str(&format!("- [`{}`]({file_name}){sep}{summary}\n", m.path));

        let mut page = format!("# `{}`\n\n", m.path);
        if let Some(doc) = &m.module_doc {
            page.push_str(doc.trim_end());
            page.push_str("\n\n");
        }
        for it in &m.items {
            page.push_str(&format!("## `{}`\n\n", it.name));
            let decl = match it.kind {
                DocItemKind::BuiltinFn => format!("builtin fn {};", it.signature),
                DocItemKind::Fn => format!("fn {}", it.signature),
                DocItemKind::Effect => {
                    let mut s = format!("{} {} {{\n", it.kind.keyword(), it.signature);
                    for member in &it.members {
                        s.push_str(&format!("  fn {};\n", member.signature));
                    }
                    s.push('}');
                    s
                }
                other => format!("{} {};", other.keyword(), it.signature),
            };
            page.push_str(&format!("```gobln\n{decl}\n```\n\n"));
            if it.prelude {
                page.push_str("*In the Prelude (no `use` required).*\n\n");
            }
            if let Some(doc) = &it.doc {
                page.push_str(demote_headings(doc, 2).trim_end());
                page.push_str("\n\n");
            }
            for member in it.members.iter().filter(|mb| mb.doc.is_some()) {
                page.push_str(&format!("### `{}::{}`\n\n", it.name, member.name));
                if let Some(doc) = &member.doc {
                    page.push_str(demote_headings(doc, 3).trim_end());
                    page.push_str("\n\n");
                }
            }
        }
        while page.ends_with("\n\n") {
            page.pop();
        }
        pages.push((file_name, page));
    }
    pages.push(("index.md".to_string(), index));
    pages.sort_by(|a, b| a.0.cmp(&b.0));
    pages
}

pub(crate) fn list_origin_and_kind(kind: DocItemKind) -> (&'static str, &'static str) {
    match kind {
        DocItemKind::BuiltinFn => ("builtin", "fn"),
        DocItemKind::Fn => ("stdlib", "fn"),
        DocItemKind::Type => ("stdlib", "type"),
        DocItemKind::Enum => ("stdlib", "enum"),
        DocItemKind::Effect | DocItemKind::EffectAlias => ("stdlib", "effect"),
        DocItemKind::Const => ("stdlib", "const"),
    }
}

/// Renders a deterministic, headerless, single-line-per-symbol TSV table (`gob query --list`).
///
/// Columns (7, tab-separated, LF-terminated, trailing newline when non-empty):
/// `origin\tkind\tmodule\tname\tsignature\tlocation\tsummary`
///
/// Sorted bytewise (UTF-8) by `(origin, module, kind, name, signature)` — excluding `location`
/// line numbers from the sort key.
pub fn render_list(stdlib: &Stdlib) -> String {
    let mut line_indices: BTreeMap<&str, LineIndex> = BTreeMap::new();
    let mut rows: Vec<(
        &'static str,
        &'static str,
        String,
        String,
        String,
        String,
        String,
    )> = Vec::new();

    for m in &stdlib.modules {
        for it in &m.items {
            let (origin, kind) = list_origin_and_kind(it.kind);
            let module = one_line(&m.path);
            let name = one_line(&it.name);
            let signature = one_line(&it.signature);
            let location = if m.file.is_empty() {
                "-".to_string()
            } else {
                match stdlib.sources.get(&m.file) {
                    Some(src) => {
                        let idx = line_indices
                            .entry(m.file.as_str())
                            .or_insert_with(|| LineIndex::new(src));
                        let (line, _) = idx.line_col(it.span.start);
                        one_line(&format!("{}:{line}", m.file))
                    }
                    None => "-".to_string(),
                }
            };
            let summary = it
                .doc
                .as_deref()
                .and_then(doc_summary)
                .map(one_line)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "-".to_string());
            rows.push((origin, kind, module, name, signature, location, summary));
            if it.kind == DocItemKind::Effect {
                for mb in &it.members {
                    let op_name = one_line(&format!("{}::{}", it.name, mb.name));
                    let op_sig = one_line(&mb.signature);
                    let op_loc = if m.file.is_empty() {
                        "-".to_string()
                    } else {
                        match stdlib.sources.get(&m.file) {
                            Some(src) => {
                                let idx = line_indices
                                    .entry(m.file.as_str())
                                    .or_insert_with(|| LineIndex::new(src));
                                let (line, _) = idx.line_col(mb.span.start);
                                one_line(&format!("{}:{line}", m.file))
                            }
                            None => "-".to_string(),
                        }
                    };
                    let op_sum = mb
                        .doc
                        .as_deref()
                        .and_then(doc_summary)
                        .map(one_line)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "-".to_string());
                    rows.push((
                        origin,
                        "effect_op",
                        one_line(&m.path),
                        op_name,
                        op_sig,
                        op_loc,
                        op_sum,
                    ));
                }
            }
        }
    }

    rows.sort_by(|a, b| (&a.0, &a.2, &a.1, &a.3, &a.4).cmp(&(&b.0, &b.2, &b.1, &b.3, &b.4)));

    let mut out = String::new();
    for (origin, kind, module, name, signature, location, summary) in rows {
        out.push_str(origin);
        out.push('\t');
        out.push_str(kind);
        out.push('\t');
        out.push_str(&module);
        out.push('\t');
        out.push_str(&name);
        out.push('\t');
        out.push_str(&signature);
        out.push('\t');
        out.push_str(&location);
        out.push('\t');
        out.push_str(&summary);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use gobln_syntax::Span;

    use super::*;
    use crate::{DocItem, DocItemKind, DocModule, Stdlib};

    fn mk_item(
        kind: DocItemKind,
        name: &str,
        signature: &str,
        doc: Option<&str>,
        start: usize,
    ) -> DocItem {
        DocItem {
            kind,
            name: name.to_string(),
            signature: signature.to_string(),
            doc: doc.map(str::to_string),
            members: Vec::new(),
            span: Span::new(start, start + 1),
            prelude: false,
        }
    }

    #[test]
    fn render_list_sanitizes_delimiters_and_sorts_deterministically() {
        let alpha_src = "line1\nline2\nline3\nline4\n";
        let zeta_src = "z1\nz2\n";
        let mut sources = BTreeMap::new();
        sources.insert("library/std/alpha.gob".to_string(), alpha_src.to_string());
        sources.insert("library/std/zeta.gob".to_string(), zeta_src.to_string());

        let stdlib = Stdlib {
            modules: vec![
                DocModule {
                    path: "std::zeta".to_string(),
                    file: "library/std/zeta.gob".to_string(),
                    module_doc: None,
                    items: vec![
                        mk_item(
                            DocItemKind::Fn,
                            "zap",
                            "zap(a: i64,\tb: i64)\r\n-> i64",
                            Some("Summary\twith   extra\rspaces.\nSecond line ignored."),
                            3, // line 2
                        ),
                        mk_item(DocItemKind::BuiltinFn, "raw", "raw(x: i64) -> i64", None, 0),
                    ],
                },
                DocModule {
                    path: "std::alpha".to_string(),
                    file: "library/std/alpha.gob".to_string(),
                    module_doc: None,
                    items: vec![
                        mk_item(
                            DocItemKind::Const,
                            "PI",
                            "PI: f64",
                            Some("  Circle constant  "),
                            18,
                        ), // line 4
                        mk_item(DocItemKind::Effect, "Io", "Io", Some("Combined effect."), 6), // line 2
                        mk_item(
                            DocItemKind::EffectAlias,
                            "AllIo",
                            "AllIo = Io",
                            Some("Alias."),
                            12,
                        ), // line 3
                        mk_item(
                            DocItemKind::Enum,
                            "Opt",
                            "Opt { A, B }",
                            Some("Enum doc."),
                            0,
                        ), // line 1
                        mk_item(
                            DocItemKind::Type,
                            "Pair",
                            "Pair = (a: i64)",
                            Some("Type doc."),
                            6,
                        ), // line 2
                        mk_item(
                            DocItemKind::BuiltinFn,
                            "b_two",
                            "b_two() -> i64",
                            Some("Builtin."),
                            12,
                        ), // line 3
                        mk_item(
                            DocItemKind::Fn,
                            "a_fn",
                            "a_fn(x: i64) -> i64",
                            Some("   \t  "),
                            6,
                        ), // line 2
                    ],
                },
                DocModule {
                    path: "std::noloc".to_string(),
                    file: "library/std/missing.gob".to_string(),
                    module_doc: None,
                    items: vec![mk_item(
                        DocItemKind::Fn,
                        "ghost",
                        "ghost()",
                        Some("No source."),
                        0,
                    )],
                },
            ],
            stubs: Vec::new(),
            prelude: None,
            traits: None,
            root: "library/std".to_string(),
            sources,
        };

        let tsv = render_list(&stdlib);
        assert!(!tsv.contains('\r'));
        assert!(tsv.ends_with('\n'));

        let lines: Vec<&str> = tsv.lines().collect();
        assert_eq!(lines.len(), 10);
        for line in &lines {
            assert_eq!(
                line.matches('\t').count(),
                6,
                "expected 7 columns in: {line:?}"
            );
        }

        let expected = [
            "builtin\tfn\tstd::alpha\tb_two\tb_two() -> i64\tlibrary/std/alpha.gob:3\tBuiltin.",
            "builtin\tfn\tstd::zeta\traw\traw(x: i64) -> i64\tlibrary/std/zeta.gob:1\t-",
            "stdlib\tconst\tstd::alpha\tPI\tPI: f64\tlibrary/std/alpha.gob:4\tCircle constant",
            "stdlib\teffect\tstd::alpha\tAllIo\tAllIo = Io\tlibrary/std/alpha.gob:3\tAlias.",
            "stdlib\teffect\tstd::alpha\tIo\tIo\tlibrary/std/alpha.gob:2\tCombined effect.",
            "stdlib\tenum\tstd::alpha\tOpt\tOpt { A, B }\tlibrary/std/alpha.gob:1\tEnum doc.",
            "stdlib\tfn\tstd::alpha\ta_fn\ta_fn(x: i64) -> i64\tlibrary/std/alpha.gob:2\t-",
            "stdlib\ttype\tstd::alpha\tPair\tPair = (a: i64)\tlibrary/std/alpha.gob:2\tType doc.",
            "stdlib\tfn\tstd::noloc\tghost\tghost()\t-\tNo source.",
            "stdlib\tfn\tstd::zeta\tzap\tzap(a: i64, b: i64) -> i64\tlibrary/std/zeta.gob:2\tSummary with extra spaces.",
        ];
        assert_eq!(lines, expected);

        // Changing span line numbers must not alter sort order.
        let mut moved = stdlib.clone();
        moved.modules[1].items[0].span = Span::new(0, 1);
        moved.modules[1].items[5].span = Span::new(18, 19);
        let moved_tsv = render_list(&moved);
        let strip_loc = |s: &str| {
            s.lines()
                .map(|l| {
                    let mut cols: Vec<&str> = l.split('\t').collect();
                    cols[5] = "-";
                    cols.join("\t")
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(strip_loc(&tsv), strip_loc(&moved_tsv));
    }
}
