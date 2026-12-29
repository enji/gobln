//! Offline `file://`-safe HTML documentation generator over [`DocCorpus`].
//!
//! Pure-Rust, zero extra dependencies (no `serde`, no Markdown crate, no template engine).
//! Produces static HTML + `style.css` + `search.js` + `search-index.js` (`window.GOB_SEARCH_INDEX`)
//! so every page and search result works directly over `file://` without CORS or `fetch()`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use gobln_typeck::checker::builtin_adl_methods;

use crate::render::{display_decl, list_origin_and_kind, one_line};
use crate::{
    BuiltinTraitDoc, DocCorpus, DocItem, DocItemKind, DocModule, ProjectDocs, Stdlib, doc_summary,
};

const BUILTIN_ADL_TYPES: &[&str] = &[
    "Vec",
    "Slice",
    "Map",
    "Set",
    "SortedMap",
    "Deque",
    "Heap",
    "Grid",
    "NonEmpty",
    "Arena",
    "BitSet",
    "Array",
    "String",
    "BigInt",
    "f32",
    "f64",
    "Option",
    "Result",
    "Hasher",
];

/// Options controlling offline HTML site generation.
#[derive(Debug, Clone, Copy)]
pub struct HtmlOptions {
    /// When `false` (`--no-stdlib`), omits `std/` pages, `traits.html`, and links to them.
    pub include_stdlib: bool,
}

impl Default for HtmlOptions {
    fn default() -> Self {
        Self {
            include_stdlib: true,
        }
    }
}

/// Summary statistics returned by [`render_html_site`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlStats {
    pub project_modules: usize,
    pub stdlib_modules: usize,
    pub files_written: usize,
    pub has_traits: bool,
}

struct SearchEntry {
    origin: &'static str,
    kind: &'static str,
    name: String,
    fqn: String,
    module: String,
    signature: String,
    summary: String,
    href: String,
}

struct PageItem<'a> {
    file: String,
    line: Option<usize>,
    item: &'a DocItem,
    anchor: String,
    dot_call: Option<String>,
    origin: &'static str,
}

struct ModuleGroup<'a> {
    path: String,
    rel_html: String,
    origin: &'static str,
    module_docs: Vec<(String, String)>,
    items: Vec<PageItem<'a>>,
}

struct SidebarData {
    project_name: Option<String>,
    project_links: Vec<(String, String)>,
    stdlib_links: Vec<(String, String)>,
    has_traits: bool,
}

/// Generates a complete offline HTML documentation site under `out_dir`.
///
/// Creates needed subdirectories and overwrites generated files without blindly deleting
/// unrelated files in `out_dir`.
pub fn render_html_site(
    corpus: &DocCorpus,
    out_dir: &Path,
    options: HtmlOptions,
) -> io::Result<HtmlStats> {
    let include_stdlib = options.include_stdlib;
    let stdlib = &corpus.stdlib;
    let proj_groups = corpus
        .project
        .as_ref()
        .map(build_project_groups)
        .unwrap_or_default();
    let std_groups = if include_stdlib {
        build_stdlib_groups(stdlib)
    } else {
        Vec::new()
    };
    let has_traits = include_stdlib && stdlib.traits.is_some();

    let sidebar = SidebarData {
        project_name: corpus.project.as_ref().map(|p| p.name.clone()),
        project_links: proj_groups
            .iter()
            .map(|g| (g.path.clone(), g.rel_html.clone()))
            .collect(),
        stdlib_links: std_groups
            .iter()
            .map(|g| (g.path.clone(), g.rel_html.clone()))
            .collect(),
        has_traits,
    };

    let mut search_entries: Vec<SearchEntry> = Vec::new();
    let mut files_written = 0usize;

    fs::create_dir_all(out_dir)?;

    // Write static assets.
    write_rel(out_dir, "style.css", STYLE_CSS)?;
    write_rel(out_dir, "search.js", SEARCH_JS)?;
    files_written += 2;

    // Render project module pages.
    for g in &proj_groups {
        for it in &g.items {
            let summary = it
                .item
                .doc
                .as_deref()
                .and_then(doc_summary)
                .map(sanitize_summary_for_index)
                .unwrap_or_default();
            search_entries.push(SearchEntry {
                origin: "project",
                kind: item_kind_label(it.item.kind),
                name: it.item.name.clone(),
                fqn: format!("{}::{}", g.path, it.item.name),
                module: g.path.clone(),
                signature: it.item.signature.clone(),
                summary,
                href: format!("{}#{}", g.rel_html, it.anchor),
            });
        }
        search_entries.push(SearchEntry {
            origin: "project",
            kind: "module",
            name: short_mod_name(&g.path).to_string(),
            fqn: g.path.clone(),
            module: g.path.clone(),
            signature: g.path.clone(),
            summary: g
                .module_docs
                .first()
                .and_then(|(_, d)| doc_summary(d))
                .map(sanitize_summary_for_index)
                .unwrap_or_default(),
            href: g.rel_html.clone(),
        });
        let html = render_module_page(&sidebar, g);
        write_rel(out_dir, &g.rel_html, &html)?;
        files_written += 1;
    }

    // Render stdlib module pages.
    for g in &std_groups {
        for it in &g.items {
            let (origin, kind) = list_origin_and_kind(it.item.kind);
            let summary = it
                .item
                .doc
                .as_deref()
                .and_then(doc_summary)
                .map(sanitize_summary_for_index)
                .unwrap_or_default();
            search_entries.push(SearchEntry {
                origin,
                kind,
                name: it.item.name.clone(),
                fqn: format!("{}::{}", g.path, it.item.name),
                module: g.path.clone(),
                signature: it.item.signature.clone(),
                summary,
                href: format!("{}#{}", g.rel_html, it.anchor),
            });
        }
        search_entries.push(SearchEntry {
            origin: "stdlib",
            kind: "module",
            name: short_mod_name(&g.path).to_string(),
            fqn: g.path.clone(),
            module: g.path.clone(),
            signature: g.path.clone(),
            summary: g
                .module_docs
                .first()
                .and_then(|(_, d)| doc_summary(d))
                .map(sanitize_summary_for_index)
                .unwrap_or_default(),
            href: g.rel_html.clone(),
        });
        let html = render_module_page(&sidebar, g);
        write_rel(out_dir, &g.rel_html, &html)?;
        files_written += 1;
    }

    // Render built-in traits page.
    if has_traits && let Some(td) = &stdlib.traits {
        let display_file = display_source_path(&td.file, true, &stdlib.root);
        let mut used_anchors: BTreeMap<String, usize> = BTreeMap::new();
        let trait_anchors: Vec<(String, &BuiltinTraitDoc)> = td
            .traits
            .iter()
            .map(|tr| (alloc_anchor(&mut used_anchors, "trait", &tr.name), tr))
            .collect();
        for (anchor, tr) in &trait_anchors {
            let sum = tr
                .doc
                .as_deref()
                .and_then(doc_summary)
                .map(sanitize_summary_for_index)
                .unwrap_or_default();
            search_entries.push(SearchEntry {
                origin: "builtin",
                kind: "trait",
                name: tr.name.clone(),
                fqn: tr.name.clone(),
                module: "std::traits".to_string(),
                signature: tr.name.clone(),
                summary: sum,
                href: format!("traits.html#{anchor}"),
            });
            for mb in &tr.methods {
                let m_anchor = alloc_anchor(
                    &mut used_anchors,
                    "method",
                    &format!("{}-{}", tr.name, mb.name),
                );
                let m_sum = mb
                    .doc
                    .as_deref()
                    .and_then(doc_summary)
                    .map(sanitize_summary_for_index)
                    .unwrap_or_default();
                search_entries.push(SearchEntry {
                    origin: "builtin",
                    kind: "method",
                    name: mb.name.clone(),
                    fqn: format!("{}::{}", tr.name, mb.name),
                    module: tr.name.clone(),
                    signature: mb.signature.clone(),
                    summary: m_sum,
                    href: format!("traits.html#{m_anchor}"),
                });
            }
        }
        let html = render_traits_page(
            &sidebar,
            stdlib,
            &display_file,
            td.module_doc.as_deref(),
            &td.traits,
        );
        write_rel(out_dir, "traits.html", &html)?;
        files_written += 1;
    }

    // Sort search index deterministically.
    search_entries.sort_by(|a, b| {
        (origin_rank(a.origin), &a.fqn, a.kind, &a.href).cmp(&(
            origin_rank(b.origin),
            &b.fqn,
            b.kind,
            &b.href,
        ))
    });
    let search_js_data = render_search_index_js(&search_entries);
    write_rel(out_dir, "search-index.js", &search_js_data)?;
    files_written += 1;

    // Render index.html.
    let index_html = render_index_page(&sidebar, &proj_groups, &std_groups);
    write_rel(out_dir, "index.html", &index_html)?;
    files_written += 1;

    Ok(HtmlStats {
        project_modules: proj_groups.len(),
        stdlib_modules: std_groups.len(),
        files_written,
        has_traits,
    })
}

fn origin_rank(origin: &str) -> u8 {
    match origin {
        "project" => 0,
        "stdlib" => 1,
        _ => 2,
    }
}

fn write_rel(out_dir: &Path, rel: &str, content: &str) -> io::Result<()> {
    let full = out_dir.join(rel);
    if let Some(parent) = full.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(full, content)
}

fn short_mod_name(mod_path: &str) -> &str {
    mod_path.rsplit("::").next().unwrap_or(mod_path)
}

fn mod_path_to_rel_html(mod_path: &str) -> String {
    format!("{}.html", mod_path.replace("::", "/"))
}

fn root_prefix_for(rel_html: &str) -> String {
    let depth = rel_html.bytes().filter(|&b| b == b'/').count();
    "../".repeat(depth)
}

fn item_kind_label(kind: DocItemKind) -> &'static str {
    list_origin_and_kind(kind).1
}

fn anchor_kind(kind: DocItemKind) -> &'static str {
    match kind {
        DocItemKind::Fn | DocItemKind::BuiltinFn => "fn",
        DocItemKind::Type => "type",
        DocItemKind::Enum => "enum",
        DocItemKind::Effect => "effect",
        DocItemKind::EffectAlias => "effect",
        DocItemKind::Const => "const",
    }
}

fn slugify(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    if out.is_empty() {
        "item".to_string()
    } else {
        out
    }
}

fn alloc_anchor(used: &mut BTreeMap<String, usize>, prefix: &str, name: &str) -> String {
    let base = format!("{prefix}-{}", slugify(name));
    let count = used.entry(base.clone()).or_insert(0);
    *count += 1;
    if *count == 1 {
        base
    } else {
        format!("{base}-{}", *count)
    }
}

/// Normalizes displayed source paths so host absolute prefixes (e.g., `/home/.../library/std/io.gob`)
/// never leak into generated HTML or `search-index.js`.
pub(crate) fn display_source_path(file: &str, is_stdlib: bool, stdlib_root: &str) -> String {
    let norm = file.replace('\\', "/");
    if !is_stdlib {
        return norm;
    }
    let root_norm = stdlib_root.replace('\\', "/");
    let root_trimmed = root_norm.trim_end_matches('/');
    if !root_trimmed.is_empty()
        && let Some(rest) = norm.strip_prefix(root_trimmed)
    {
        let rest = rest.trim_start_matches('/');
        if !rest.is_empty() {
            if root_trimmed.ends_with("/library") || root_trimmed == "library" {
                return format!("library/{rest}");
            }
            return format!("library/std/{rest}");
        }
    }
    if let Some(pos) = norm.find("/library/") {
        return norm[pos + 1..].to_string();
    }
    if norm.starts_with("library/") {
        return norm;
    }
    if Path::new(&norm).is_absolute() {
        if let Some(name) = Path::new(&norm).file_name().and_then(|n| n.to_str()) {
            return format!("library/std/{name}");
        }
    }
    norm
}

fn is_adl_method(stdlib_mod: &str, fn_name: &str) -> Option<&'static str> {
    for &ty_name in BUILTIN_ADL_TYPES {
        if let Some((m, _prefix, methods)) = builtin_adl_methods(ty_name)
            && m == stdlib_mod
            && methods.contains(&fn_name)
        {
            return Some(ty_name);
        }
    }
    None
}

fn parse_non_receiver_param_names(signature: &str) -> Vec<String> {
    let Some(open) = signature.find('(') else {
        return Vec::new();
    };
    let mut depth = 0usize;
    let mut close = None;
    for (off, ch) in signature[open..].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + off);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close else {
        return Vec::new();
    };
    let params_str = &signature[open + 1..close];
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    for ch in params_str.chars() {
        match ch {
            '(' => {
                paren += 1;
                cur.push(ch);
            }
            ')' => {
                paren = paren.saturating_sub(1);
                cur.push(ch);
            }
            '[' => {
                bracket += 1;
                cur.push(ch);
            }
            ']' => {
                bracket = bracket.saturating_sub(1);
                cur.push(ch);
            }
            ',' if paren == 0 && bracket == 0 => {
                parts.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    let tail = cur.trim();
    if !tail.is_empty() {
        parts.push(tail.to_string());
    }
    parts
        .into_iter()
        .skip(1)
        .filter_map(|p| {
            let pname = p.split_once(':')?.0.trim();
            if pname.is_empty() {
                None
            } else {
                Some(pname.to_string())
            }
        })
        .collect()
}

fn format_dot_call(name: &str, signature: &str, receiver_ty: &str) -> String {
    let rest = parse_non_receiver_param_names(signature);
    format!("x.{name}({})  (receiver: {receiver_ty})", rest.join(", "))
}

fn build_project_groups(proj: &ProjectDocs) -> Vec<ModuleGroup<'_>> {
    let mut grouped: BTreeMap<String, Vec<&DocModule>> = BTreeMap::new();
    for m in &proj.modules {
        grouped.entry(m.path.clone()).or_default().push(m);
    }
    grouped
        .into_iter()
        .map(|(path, mods)| {
            let mut module_docs = Vec::new();
            let mut raw_items: Vec<(String, Option<usize>, &DocItem)> = Vec::new();
            for m in mods {
                let file = display_source_path(&m.file, false, "");
                if let Some(d) = &m.module_doc {
                    module_docs.push((file.clone(), d.clone()));
                }
                for it in &m.items {
                    let line = proj.location_for(&m.file, it.span).map(|(l, _)| l);
                    raw_items.push((file.clone(), line, it));
                }
            }
            module_docs.sort_by(|a, b| a.0.cmp(&b.0));
            raw_items.sort_by(|a, b| (&a.2.name, &a.0, a.1).cmp(&(&b.2.name, &b.0, b.1)));

            let mut used: BTreeMap<String, usize> = BTreeMap::new();
            let items = raw_items
                .into_iter()
                .map(|(file, line, item)| {
                    let anchor = alloc_anchor(&mut used, anchor_kind(item.kind), &item.name);
                    PageItem {
                        file,
                        line,
                        item,
                        anchor,
                        dot_call: None,
                        origin: "project",
                    }
                })
                .collect();
            let rel_html = mod_path_to_rel_html(&path);
            ModuleGroup {
                path,
                rel_html,
                origin: "project",
                module_docs,
                items,
            }
        })
        .collect()
}

fn build_stdlib_groups(stdlib: &Stdlib) -> Vec<ModuleGroup<'_>> {
    let mut grouped: BTreeMap<String, Vec<&DocModule>> = BTreeMap::new();
    for m in &stdlib.modules {
        grouped.entry(m.path.clone()).or_default().push(m);
    }
    grouped
        .into_iter()
        .map(|(path, mods)| {
            let mut module_docs = Vec::new();
            let mut raw_items: Vec<(String, Option<usize>, &DocItem)> = Vec::new();
            for m in mods {
                let file = display_source_path(&m.file, true, &stdlib.root);
                if let Some(d) = &m.module_doc {
                    module_docs.push((file.clone(), d.clone()));
                }
                for it in &m.items {
                    let line = stdlib.location_for(&m.file, it.span).map(|(l, _)| l);
                    raw_items.push((file.clone(), line, it));
                }
            }
            module_docs.sort_by(|a, b| a.0.cmp(&b.0));
            raw_items.sort_by(|a, b| (&a.2.name, &a.0, a.1).cmp(&(&b.2.name, &b.0, b.1)));

            let mut used: BTreeMap<String, usize> = BTreeMap::new();
            let items = raw_items
                .into_iter()
                .map(|(file, line, item)| {
                    let anchor = alloc_anchor(&mut used, anchor_kind(item.kind), &item.name);
                    let dot_call = if matches!(item.kind, DocItemKind::Fn | DocItemKind::BuiltinFn)
                    {
                        is_adl_method(&path, &item.name)
                            .map(|ty| format_dot_call(&item.name, &item.signature, ty))
                    } else {
                        None
                    };
                    let (origin, _) = list_origin_and_kind(item.kind);
                    PageItem {
                        file,
                        line,
                        item,
                        anchor,
                        dot_call,
                        origin,
                    }
                })
                .collect();
            let rel_html = mod_path_to_rel_html(&path);
            ModuleGroup {
                path,
                rel_html,
                origin: "stdlib",
                module_docs,
                items,
            }
        })
        .collect()
}

/// Escapes all HTML-significant characters (`&`, `<`, `>`, `"`, `'`).
pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Escapes a string as a JSON string literal safe to embed inside `<script>`.
/// Escapes `<` as `\u003c`, `>` as `\u003e`, and `\u2028`/`\u2029` to prevent `</script>` breakouts.
pub fn escape_json_for_script(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn render_search_index_js(entries: &[SearchEntry]) -> String {
    let mut out = String::from("window.GOB_SEARCH_INDEX = [\n");
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            out.push_str(",\n");
        }
        out.push_str("  {\"origin\":");
        out.push_str(&escape_json_for_script(e.origin));
        out.push_str(",\"kind\":");
        out.push_str(&escape_json_for_script(e.kind));
        out.push_str(",\"name\":");
        out.push_str(&escape_json_for_script(&e.name));
        out.push_str(",\"fqn\":");
        out.push_str(&escape_json_for_script(&e.fqn));
        out.push_str(",\"module\":");
        out.push_str(&escape_json_for_script(&e.module));
        out.push_str(",\"signature\":");
        out.push_str(&escape_json_for_script(&e.signature));
        out.push_str(",\"summary\":");
        out.push_str(&escape_json_for_script(&e.summary));
        out.push_str(",\"href\":");
        out.push_str(&escape_json_for_script(&e.href));
        out.push('}');
    }
    out.push_str("\n];\n");
    out
}

/// Allowlists relative paths, `#anchor`, `http://`, and `https://` only.
/// Blocks `javascript:`, `data:`, `vbscript:`, control-char obfuscation, and unknown schemes.
fn is_safe_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Reject ASCII control characters / embedded whitespace inside URL schemes.
    if trimmed
        .chars()
        .any(|c| (c as u32) <= 0x20 || c as u32 == 0x7f)
    {
        return false;
    }
    if trimmed.starts_with('#') {
        return true;
    }
    if trimmed.starts_with("//") {
        return false;
    }
    let lc = trimmed.to_ascii_lowercase();
    if lc.starts_with("http://") || lc.starts_with("https://") {
        return true;
    }
    // Any colon before the first `/`, `?`, or `#` denotes a URL scheme (block unknown/dangerous schemes).
    let before_delim = trimmed.split(['/', '?', '#']).next().unwrap_or(trimmed);
    if before_delim.contains(':') {
        return false;
    }
    true
}

/// Replaces blocked Markdown links `[label](bad:...)` with `label` in single-line search summaries.
fn sanitize_summary_for_index(raw: &str) -> String {
    let line = one_line(raw);
    let mut out = String::with_capacity(line.len());
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'['
            && let Some(close_br) = line[i + 1..].find(']')
        {
            let label_end = i + 1 + close_br;
            if bytes.get(label_end + 1) == Some(&b'(')
                && let Some(close_pa) = line[label_end + 2..].find(')')
            {
                let url_end = label_end + 2 + close_pa;
                let label = &line[i + 1..label_end];
                let url = &line[label_end + 2..url_end];
                if is_safe_url(url) {
                    out.push_str(&line[i..=url_end]);
                } else {
                    out.push_str(label);
                }
                i = url_end + 1;
                continue;
            }
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn render_inline_md(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let bytes = input.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'`' {
            if let Some(rel_end) = input[i + 1..].find('`') {
                let code = &input[i + 1..i + 1 + rel_end];
                out.push_str("<code>");
                out.push_str(&escape_html(code));
                out.push_str("</code>");
                i += 1 + rel_end + 1;
                continue;
            }
            out.push('`');
            i += 1;
            continue;
        }
        if bytes[i] == b'['
            && let Some(rel_br) = input[i + 1..].find(']')
        {
            let label_end = i + 1 + rel_br;
            if bytes.get(label_end + 1) == Some(&b'(')
                && let Some(rel_pa) = input[label_end + 2..].find(')')
            {
                let url_end = label_end + 2 + rel_pa;
                let label = &input[i + 1..label_end];
                let url = &input[label_end + 2..url_end];
                if is_safe_url(url) {
                    out.push_str("<a href=\"");
                    out.push_str(&escape_html(url.trim()));
                    out.push_str("\">");
                    out.push_str(&render_inline_md(label));
                    out.push_str("</a>");
                } else {
                    out.push_str(&escape_html(label));
                }
                i = url_end + 1;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
        i += ch.len_utf8();
    }
    out
}

fn ordered_list_item(line: &str) -> Option<&str> {
    let dot = line.find(". ")?;
    if dot == 0 || !line[..dot].bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(line[dot + 2..].trim_start())
}

/// Renders the minimal safe Markdown subset used in Gobln `///` / `//!` docs.
/// `heading_level` is typically `"h4"` for items and `"h3"` for module docs.
pub fn render_markdown_subset(md: &str, heading_tag: &str) -> String {
    let mut out = String::new();
    let mut lines = md.lines().peekable();
    while let Some(raw_line) = lines.next() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(fence_rest) = trimmed.strip_prefix("```") {
            let lang: String = fence_rest
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            let mut code = Vec::new();
            for inner in lines.by_ref() {
                if inner.trim().starts_with("```") {
                    break;
                }
                code.push(inner);
            }
            if lang.is_empty() {
                out.push_str("<pre><code>");
            } else {
                out.push_str(&format!("<pre><code class=\"language-{lang}\">"));
            }
            out.push_str(&escape_html(&code.join("\n")));
            out.push_str("</code></pre>\n");
            continue;
        }
        if let Some(h) = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("## "))
            .or_else(|| trimmed.strip_prefix("# "))
        {
            out.push_str(&format!(
                "<{heading_tag}>{}</{heading_tag}>\n",
                render_inline_md(h.trim())
            ));
            continue;
        }
        if let Some(first) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            out.push_str("<ul>\n");
            out.push_str(&format!("<li>{}</li>\n", render_inline_md(first.trim())));
            while let Some(&next) = lines.peek() {
                let nt = next.trim();
                if let Some(item) = nt.strip_prefix("- ").or_else(|| nt.strip_prefix("* ")) {
                    lines.next();
                    out.push_str(&format!("<li>{}</li>\n", render_inline_md(item.trim())));
                } else {
                    break;
                }
            }
            out.push_str("</ul>\n");
            continue;
        }
        if let Some(first) = ordered_list_item(trimmed) {
            out.push_str("<ol>\n");
            out.push_str(&format!("<li>{}</li>\n", render_inline_md(first)));
            while let Some(&next) = lines.peek() {
                let nt = next.trim();
                if let Some(item) = ordered_list_item(nt) {
                    lines.next();
                    out.push_str(&format!("<li>{}</li>\n", render_inline_md(item)));
                } else {
                    break;
                }
            }
            out.push_str("</ol>\n");
            continue;
        }
        let mut para = vec![trimmed];
        while let Some(&next) = lines.peek() {
            let nt = next.trim();
            if nt.is_empty()
                || nt.starts_with("```")
                || nt.starts_with("# ")
                || nt.starts_with("## ")
                || nt.starts_with("### ")
                || nt.starts_with("- ")
                || nt.starts_with("* ")
                || ordered_list_item(nt).is_some()
            {
                break;
            }
            para.push(nt);
            lines.next();
        }
        out.push_str(&format!("<p>{}</p>\n", render_inline_md(&para.join(" "))));
    }
    out
}

fn render_layout(
    title: &str,
    page_rel_html: &str,
    sidebar: &SidebarData,
    active_rel: Option<&str>,
    body: &str,
) -> String {
    let root = root_prefix_for(page_rel_html);
    let mut nav = String::new();
    nav.push_str(&format!(
        "<div class=\"brand\"><a href=\"{root}index.html\">"
    ));
    if let Some(pkg) = &sidebar.project_name {
        nav.push_str(&escape_html(pkg));
    } else {
        nav.push_str("gobln stdlib");
    }
    nav.push_str("</a></div>\n");

    if !sidebar.project_links.is_empty() {
        nav.push_str("<h2>Project</h2>\n<ul>\n");
        for (mpath, rel) in &sidebar.project_links {
            let cls = if active_rel == Some(rel.as_str()) {
                " class=\"active\""
            } else {
                ""
            };
            nav.push_str(&format!(
                "<li><a{cls} href=\"{root}{}\">{}</a></li>\n",
                escape_html(rel),
                escape_html(mpath)
            ));
        }
        nav.push_str("</ul>\n");
    }

    if sidebar.has_traits || !sidebar.stdlib_links.is_empty() {
        nav.push_str("<h2>Standard Library</h2>\n<ul>\n");
        if sidebar.has_traits {
            let cls = if active_rel == Some("traits.html") {
                " class=\"active\""
            } else {
                ""
            };
            nav.push_str(&format!(
                "<li><a{cls} href=\"{root}traits.html\">Built-in Traits</a></li>\n"
            ));
        }
        for (mpath, rel) in &sidebar.stdlib_links {
            let cls = if active_rel == Some(rel.as_str()) {
                " class=\"active\""
            } else {
                ""
            };
            nav.push_str(&format!(
                "<li><a{cls} href=\"{root}{}\">{}</a></li>\n",
                escape_html(rel),
                escape_html(mpath)
            ));
        }
        nav.push_str("</ul>\n");
    }

    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{}</title>\n<link rel=\"stylesheet\" href=\"{root}style.css\">\n</head>\n<body data-root=\"{root}\">\n<div class=\"layout\">\n<nav class=\"sidebar\">\n{nav}</nav>\n<main class=\"content\">\n<div class=\"search-bar\">\n<input id=\"search-input\" type=\"search\" placeholder=\"Search symbols, modules, traits...\" autocomplete=\"off\" aria-label=\"Search documentation\">\n<div id=\"search-results\" class=\"search-results\" hidden></div>\n</div>\n{body}</main>\n</div>\n<script src=\"{root}search-index.js\"></script>\n<script src=\"{root}search.js\"></script>\n</body>\n</html>\n",
        escape_html(title)
    )
}

fn render_index_page(
    sidebar: &SidebarData,
    proj_groups: &[ModuleGroup<'_>],
    std_groups: &[ModuleGroup<'_>],
) -> String {
    let heading = sidebar
        .project_name
        .as_deref()
        .map(|p| format!("{p} Documentation"))
        .unwrap_or_else(|| "Gobln Standard Library".to_string());
    let mut body = format!("<h1>{}</h1>\n", escape_html(&heading));
    if !proj_groups.is_empty() {
        body.push_str("<h2>Project Modules</h2>\n<table class=\"summary-table\">\n<tbody>\n");
        for g in proj_groups {
            let sum = g
                .module_docs
                .first()
                .and_then(|(_, d)| doc_summary(d))
                .map(one_line)
                .unwrap_or_default();
            body.push_str(&format!(
                "<tr><td class=\"mod-name\"><a href=\"{}\">{}</a></td><td>{}</td></tr>\n",
                escape_html(&g.rel_html),
                escape_html(&g.path),
                render_inline_md(&sum)
            ));
        }
        body.push_str("</tbody>\n</table>\n");
    }
    if sidebar.has_traits || !std_groups.is_empty() {
        body.push_str("<h2>Standard Library</h2>\n<table class=\"summary-table\">\n<tbody>\n");
        if sidebar.has_traits {
            body.push_str(
        "<tr><td class=\"mod-name\"><a href=\"traits.html\">Built-in Traits</a></td><td>Closed first-order built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath`, `Float`, `Signed`).</td></tr>\n",
      );
        }
        for g in std_groups {
            let sum = g
                .module_docs
                .first()
                .and_then(|(_, d)| doc_summary(d))
                .map(one_line)
                .unwrap_or_default();
            body.push_str(&format!(
                "<tr><td class=\"mod-name\"><a href=\"{}\">{}</a></td><td>{}</td></tr>\n",
                escape_html(&g.rel_html),
                escape_html(&g.path),
                render_inline_md(&sum)
            ));
        }
        body.push_str("</tbody>\n</table>\n");
    }
    render_layout(&heading, "index.html", sidebar, Some("index.html"), &body)
}

fn render_module_page(sidebar: &SidebarData, group: &ModuleGroup<'_>) -> String {
    let badge = if group.origin == "project" {
        "project"
    } else {
        "stdlib"
    };
    let mut body = format!(
        "<h1>module {} <span class=\"badge\">{badge}</span></h1>\n",
        escape_html(&group.path)
    );
    for (file, doc) in &group.module_docs {
        if group.module_docs.len() > 1 {
            body.push_str(&format!("<p class=\"src-loc\">{}</p>\n", escape_html(file)));
        }
        body.push_str(&format!(
            "<div class=\"doc-body\">\n{}</div>\n",
            render_markdown_subset(doc, "h3")
        ));
    }

    if !group.items.is_empty() {
        body.push_str("<h2>Summary</h2>\n<table class=\"summary-table\">\n<tbody>\n");
        for it in &group.items {
            let kind = item_kind_label(it.item.kind);
            let sum = it
                .item
                .doc
                .as_deref()
                .and_then(doc_summary)
                .map(one_line)
                .unwrap_or_default();
            body.push_str(&format!(
        "<tr><td class=\"item-kind\">{kind}</td><td class=\"item-name\"><a href=\"#{}\">{}</a></td><td>{}</td></tr>\n",
        escape_html(&it.anchor),
        escape_html(&it.item.name),
        render_inline_md(&sum)
      ));
        }
        body.push_str("</tbody>\n</table>\n");

        body.push_str("<h2>Declarations</h2>\n");
        for it in &group.items {
            let kind = item_kind_label(it.item.kind);
            body.push_str(&format!(
        "<section class=\"item\" id=\"{}\">\n<div class=\"item-head\">\n<pre class=\"sig\"><code>{}</code></pre>\n<div class=\"meta\">",
        escape_html(&it.anchor),
        escape_html(&display_decl(it.item))
      ));
            body.push_str(&format!("<span class=\"badge\">{kind}</span>"));
            if it.origin == "project" {
                body.push_str(" <span class=\"badge\">project</span>");
            }
            if it.item.prelude {
                body.push_str(" <span class=\"badge prelude\">prelude</span>");
            }
            if let Some(line) = it.line {
                body.push_str(&format!(
                    " <span class=\"src-loc\">{}:{line}</span>",
                    escape_html(&it.file)
                ));
            } else {
                body.push_str(&format!(
                    " <span class=\"src-loc\">{}</span>",
                    escape_html(&it.file)
                ));
            }
            body.push_str(&format!(
                " <a class=\"anchor-link\" href=\"#{}\">#</a></div>\n</div>\n",
                escape_html(&it.anchor)
            ));
            if let Some(dot) = &it.dot_call {
                body.push_str(&format!(
                    "<p class=\"dot-call\">dot call: <code>{}</code></p>\n",
                    escape_html(dot)
                ));
            }
            if let Some(doc) = &it.item.doc {
                body.push_str(&format!(
                    "<div class=\"doc-body\">\n{}</div>\n",
                    render_markdown_subset(doc, "h4")
                ));
            }
            if !it.item.members.is_empty() {
                body.push_str("<ul class=\"members\">\n");
                for mb in &it.item.members {
                    let msum = mb
                        .doc
                        .as_deref()
                        .and_then(doc_summary)
                        .map(one_line)
                        .unwrap_or_default();
                    if msum.is_empty() {
                        body.push_str(&format!(
                            "<li><code>{}</code></li>\n",
                            escape_html(&mb.signature)
                        ));
                    } else {
                        body.push_str(&format!(
                            "<li><code>{}</code> — {}</li>\n",
                            escape_html(&mb.signature),
                            render_inline_md(&msum)
                        ));
                    }
                }
                body.push_str("</ul>\n");
            }
            body.push_str("</section>\n");
        }
    }

    render_layout(
        &group.path,
        &group.rel_html,
        sidebar,
        Some(&group.rel_html),
        &body,
    )
}

fn render_traits_page(
    sidebar: &SidebarData,
    stdlib: &Stdlib,
    display_file: &str,
    module_doc: Option<&str>,
    traits: &[BuiltinTraitDoc],
) -> String {
    let mut body = String::from("<h1>Built-in Traits <span class=\"badge\">builtin</span></h1>\n");
    if let Some(doc) = module_doc {
        body.push_str(&format!(
            "<div class=\"doc-body\">\n{}</div>\n",
            render_markdown_subset(doc, "h3")
        ));
    }
    let mut used: BTreeMap<String, usize> = BTreeMap::new();
    let trait_anchors: Vec<(String, &BuiltinTraitDoc)> = traits
        .iter()
        .map(|tr| (alloc_anchor(&mut used, "trait", &tr.name), tr))
        .collect();

    body.push_str("<h2>Summary</h2>\n<table class=\"summary-table\">\n<tbody>\n");
    for (anchor, tr) in &trait_anchors {
        let sum = tr
            .doc
            .as_deref()
            .and_then(doc_summary)
            .map(one_line)
            .unwrap_or_default();
        body.push_str(&format!(
      "<tr><td class=\"item-kind\">trait</td><td class=\"item-name\"><a href=\"#{}\">{}</a></td><td>{}</td></tr>\n",
      escape_html(anchor),
      escape_html(&tr.name),
      render_inline_md(&sum)
    ));
    }
    body.push_str("</tbody>\n</table>\n");

    for (anchor, tr) in &trait_anchors {
        let line = stdlib
            .traits
            .as_ref()
            .and_then(|td| stdlib.location_for(&td.file, tr.span))
            .map(|(l, _)| l);
        body.push_str(&format!(
      "<section class=\"item\" id=\"{}\">\n<div class=\"item-head\">\n<pre class=\"sig\"><code>builtin trait {}</code></pre>\n<div class=\"meta\"><span class=\"badge\">trait</span>",
      escape_html(anchor),
      escape_html(&tr.name)
    ));
        if let Some(l) = line {
            body.push_str(&format!(
                " <span class=\"src-loc\">{}:{l}</span>",
                escape_html(display_file)
            ));
        }
        body.push_str(&format!(
            " <a class=\"anchor-link\" href=\"#{}\">#</a></div>\n</div>\n",
            escape_html(anchor)
        ));
        if let Some(doc) = &tr.doc {
            body.push_str(&format!(
                "<div class=\"doc-body\">\n{}</div>\n",
                render_markdown_subset(doc, "h4")
            ));
        }
        if !tr.methods.is_empty() {
            body.push_str("<h4>Methods</h4>\n<ul class=\"members\">\n");
            for mb in &tr.methods {
                let m_anchor =
                    alloc_anchor(&mut used, "method", &format!("{}-{}", tr.name, mb.name));
                body.push_str(&format!(
                    "<li id=\"{}\"><code>fn {}</code>",
                    escape_html(&m_anchor),
                    escape_html(&mb.signature)
                ));
                if let Some(mdoc) = &mb.doc {
                    let msum = doc_summary(mdoc).map(one_line).unwrap_or_default();
                    if !msum.is_empty() {
                        body.push_str(&format!(" — {}", render_inline_md(&msum)));
                    }
                }
                body.push_str("</li>\n");
            }
            body.push_str("</ul>\n");
        }
        body.push_str("</section>\n");
    }

    render_layout(
        "Built-in Traits",
        "traits.html",
        sidebar,
        Some("traits.html"),
        &body,
    )
}

const STYLE_CSS: &str = r#":root {
  --bg: #ffffff;
  --fg: #1b222c;
  --muted: #5a6573;
  --border: #d8dee6;
  --sidebar-bg: #f6f8fa;
  --code-bg: #f1f4f8;
  --accent: #0b57d0;
  --badge-bg: #e7eef8;
  --prelude-bg: #e3f4e8;
}
@media (prefers-color-scheme: dark) {
  :root {
    --bg: #11161d;
    --fg: #e2e8f0;
    --muted: #94a3b8;
    --border: #2a3441;
    --sidebar-bg: #161d26;
    --code-bg: #1c2430;
    --accent: #7cb3ff;
    --badge-bg: #223044;
    --prelude-bg: #1b3a28;
  }
}
* { box-sizing: border-box; }
body { margin: 0; font: 15px/1.55 system-ui, -apple-system, sans-serif; background: var(--bg); color: var(--fg); }
a { color: var(--accent); text-decoration: none; }
a:hover { text-decoration: underline; }
.layout { display: grid; grid-template-columns: 260px minmax(0, 1fr); min-height: 100vh; }
.sidebar { background: var(--sidebar-bg); border-right: 1px solid var(--border); padding: 16px; overflow-y: auto; }
.sidebar .brand { font-weight: 700; font-size: 1.05rem; margin-bottom: 12px; }
.sidebar h2 { font-size: 0.78rem; text-transform: uppercase; letter-spacing: 0.04em; color: var(--muted); margin: 16px 0 6px; }
.sidebar ul { list-style: none; margin: 0; padding: 0; }
.sidebar li a { display: block; padding: 3px 6px; border-radius: 4px; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.85rem; }
.sidebar li a.active { background: var(--badge-bg); font-weight: 600; }
.content { padding: 20px 32px 48px; max-width: 980px; }
.search-bar { position: relative; margin-bottom: 20px; }
#search-input { width: 100%; padding: 8px 12px; border: 1px solid var(--border); border-radius: 6px; background: var(--bg); color: var(--fg); font: inherit; }
.search-results { position: absolute; left: 0; right: 0; top: 100%; z-index: 20; background: var(--bg); border: 1px solid var(--border); border-radius: 6px; margin-top: 4px; max-height: 360px; overflow-y: auto; box-shadow: 0 8px 24px rgba(0,0,0,0.18); }
.search-results a { display: block; padding: 8px 12px; border-bottom: 1px solid var(--border); color: var(--fg); }
.search-results a:hover { background: var(--sidebar-bg); text-decoration: none; }
.search-results .sr-fqn { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-weight: 600; }
.search-results .sr-sum { color: var(--muted); font-size: 0.88rem; }
.summary-table { width: 100%; border-collapse: collapse; margin: 8px 0 24px; }
.summary-table td { border-bottom: 1px solid var(--border); padding: 6px 8px; vertical-align: top; }
.item-kind { color: var(--muted); font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.82rem; width: 72px; }
.item-name, .mod-name { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; white-space: nowrap; }
.item { border-top: 1px solid var(--border); padding: 16px 0; }
.sig { background: var(--code-bg); border: 1px solid var(--border); border-radius: 6px; padding: 10px 12px; overflow-x: auto; margin: 0 0 6px; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.92rem; }
code { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; background: var(--code-bg); padding: 1px 4px; border-radius: 3px; font-size: 0.9em; }
pre code { background: transparent; padding: 0; }
pre { background: var(--code-bg); border: 1px solid var(--border); border-radius: 6px; padding: 10px 12px; overflow-x: auto; }
.meta { font-size: 0.82rem; color: var(--muted); margin-bottom: 8px; }
.badge { background: var(--badge-bg); color: var(--fg); padding: 1px 6px; border-radius: 4px; font-size: 0.78rem; }
.badge.prelude { background: var(--prelude-bg); }
.src-loc { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; color: var(--muted); font-size: 0.82rem; }
.dot-call { margin: 4px 0 8px; font-size: 0.9rem; color: var(--muted); }
.anchor-link { color: var(--muted); margin-left: 6px; }
.members { padding-left: 20px; }
@media (max-width: 760px) { .layout { grid-template-columns: 1fr; } .sidebar { border-right: none; border-bottom: 1px solid var(--border); } .content { padding: 16px; } }
"#;

const SEARCH_JS: &str = r#"(function () {
  var input = document.getElementById("search-input");
  var box = document.getElementById("search-results");
  if (!input || !box || !Array.isArray(window.GOB_SEARCH_INDEX)) return;
  var root = document.body.getAttribute("data-root") || "";
  var index = window.GOB_SEARCH_INDEX;

  function render(query) {
    var q = query.trim().toLowerCase();
    while (box.firstChild) box.removeChild(box.firstChild);
    if (!q) {
      box.hidden = true;
      return;
    }
    var tokens = q.split(/\s+/).filter(Boolean);
    var hits = [];
    for (var i = 0; i < index.length; i++) {
      var e = index[i];
      var hay = (e.fqn + " " + e.name + " " + e.signature + " " + e.summary + " " + e.kind).toLowerCase();
      var ok = true;
      for (var t = 0; t < tokens.length; t++) {
        if (hay.indexOf(tokens[t]) === -1) { ok = false; break; }
      }
      if (!ok) continue;
      var score = e.name.toLowerCase() === q ? 100 : (e.fqn.toLowerCase().indexOf(q) !== -1 ? 50 : 10);
      if (e.origin === "project") score += 20;
      hits.push({ entry: e, score: score });
    }
    hits.sort(function (a, b) {
      return b.score - a.score || a.entry.fqn.localeCompare(b.entry.fqn);
    });
    var shown = hits.slice(0, 20);
    if (shown.length === 0) {
      var empty = document.createElement("div");
      empty.style.padding = "8px 12px";
      empty.textContent = "No matching symbols.";
      box.appendChild(empty);
    } else {
      for (var j = 0; j < shown.length; j++) {
        var it = shown[j].entry;
        var a = document.createElement("a");
        a.href = root + it.href;
        var top = document.createElement("div");
        top.className = "sr-fqn";
        top.textContent = it.kind + " " + it.fqn + (it.origin === "project" ? " [project]" : "");
        a.appendChild(top);
        if (it.summary) {
          var sub = document.createElement("div");
          sub.className = "sr-sum";
          sub.textContent = it.summary;
          a.appendChild(sub);
        }
        box.appendChild(a);
      }
    }
    box.hidden = false;
  }

  input.addEventListener("input", function () { render(input.value); });
  input.addEventListener("keydown", function (ev) {
    if (ev.key === "Escape") { box.hidden = true; input.blur(); }
  });
})();
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_html_and_json_script_breakouts() {
        let payload = "</script><script>alert(1)</script>\" onerror='x'\n\u{2028}";
        let h = escape_html(payload);
        assert!(!h.contains("<script>"));
        assert!(h.contains("&lt;/script&gt;&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(h.contains("&quot;"));
        assert!(h.contains("&#x27;"));

        let j = escape_json_for_script(payload);
        assert!(!j.contains("</script>"));
        assert!(!j.contains("<script>"));
        assert!(j.contains("\\u003c/script\\u003e"));
        assert!(j.contains("\\u2028"));
    }

    #[test]
    fn markdown_subset_blocks_dangerous_schemes_and_allows_safe_links() {
        let md = "# Notes\n\nSafe [ext](https://example.com) and [rel](index.html) and [bad](javascript:alert(1)) and [data](data:text/html,hi).\n\n- one\n- two\n\n1. first\n2. second\n\n```gobln\nlet x = \"<tag>\";\n```\n";
        let html = render_markdown_subset(md, "h4");
        assert!(html.contains("<h4>Notes</h4>"));
        assert!(html.contains("<a href=\"https://example.com\">ext</a>"));
        assert!(html.contains("<a href=\"index.html\">rel</a>"));
        assert!(!html.contains("javascript:"));
        assert!(!html.contains("data:"));
        assert!(html.contains("bad"));
        assert!(html.contains("<ul>"));
        assert!(html.contains("<ol>"));
        assert!(html.contains("&lt;tag&gt;"));
    }

    #[test]
    fn display_source_path_strips_host_prefix_for_stdlib() {
        assert_eq!(
            display_source_path(
                "/work/gobln/library/std/io.gob",
                true,
                "/work/gobln/library/std"
            ),
            "library/std/io.gob"
        );
        assert_eq!(
            display_source_path(
                "/tmp/custom_std/collections/vec.gob",
                true,
                "/tmp/custom_std"
            ),
            "library/std/collections/vec.gob"
        );
        assert_eq!(display_source_path("src/lib.gob", false, ""), "src/lib.gob");
    }

    #[test]
    fn root_prefix_and_anchor_dedup() {
        assert_eq!(root_prefix_for("index.html"), "");
        assert_eq!(root_prefix_for("std/math.html"), "../");
        assert_eq!(root_prefix_for("std/collections/vec.html"), "../../");

        let mut used = BTreeMap::new();
        assert_eq!(alloc_anchor(&mut used, "fn", "run"), "fn-run");
        assert_eq!(alloc_anchor(&mut used, "fn", "run"), "fn-run-2");
        assert_eq!(alloc_anchor(&mut used, "fn", "run"), "fn-run-3");
    }
}
