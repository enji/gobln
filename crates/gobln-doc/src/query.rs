//! Deterministic symbol, type, trait, module, and keyword query engine over [`Stdlib`].
//!
//! Pure-Rust, zero extra dependencies (no `serde`). `gobln-cli` serializes the returned structs
//! directly for `--json` and uses the text formatters for human / agent CLI output.

use std::collections::{BTreeMap, BTreeSet};

use gobln_typeck::checker::builtin_adl_methods;

use crate::render::{doc_examples, doc_extra_sections, doc_notes, list_origin_and_kind, one_line};
use crate::{DocCorpus, DocItem, DocItemKind, DocModule, ProjectDocs, Stdlib, doc_summary};

const DEFAULT_EXAMPLE_MAX_LINES: usize = 6;
const DEFAULT_WRAP_WIDTH: usize = 78;
const DEFAULT_MAX_SUGGESTIONS: usize = 5;
const DEFAULT_TYPE_METHOD_LINES: usize = 4;

/// Built-in receiver types surfaced by `gob query <Type>` (ADL types + core collection types).
const BUILTIN_QUERY_TYPES: &[&str] = &[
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryBrief {
    pub fqn: String,
    pub kind: &'static str,
    pub signature: String,
    pub summary: String,
    pub location: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryMember {
    pub name: String,
    pub signature: String,
    pub summary: String,
    pub ops: Vec<QueryMember>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryAdlMethod {
    pub name: String,
    pub fqn: String,
    pub signature: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryItem {
    pub origin: &'static str,
    pub kind: &'static str,
    pub module: String,
    pub name: String,
    pub fqn: String,
    /// Keyword-free canonical signature matching `DocItem.signature` (e.g. `PI: f64`).
    pub signature: String,
    pub display_decl: String,
    pub prelude: bool,
    pub dot_call: Option<String>,
    pub receiver: Option<String>,
    pub syntax: Vec<String>,
    pub traits: Option<String>,
    pub location: Option<String>,
    pub summary: String,
    pub notes: Option<String>,
    pub extra_sections: Vec<(String, String)>,
    pub examples: Vec<String>,
    pub truncated_examples: usize,
    pub members: Vec<QueryMember>,
    pub methods: Vec<QueryMember>,
    pub adl_methods: Vec<QueryAdlMethod>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryOutcome {
    Ok(QueryItem),
    NotFound { suggestions: Vec<QueryBrief> },
    Ambiguous { candidates: Vec<QueryBrief> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryEntry {
    pub input: String,
    pub result: QueryOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub origin: &'static str,
    pub fqn: String,
    pub kind: &'static str,
    pub signature: String,
    pub location: Option<String>,
    pub summary: String,
    pub score: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchReport {
    pub query: String,
    pub total: usize,
    pub results: Vec<SearchHit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRow {
    pub origin: &'static str,
    pub kind: &'static str,
    pub module: String,
    pub name: String,
    pub signature: String,
    pub location: String,
    pub summary: String,
}

struct SearchDoc {
    origin: &'static str,
    fqn: String,
    kind: &'static str,
    signature: String,
    location: Option<String>,
    summary: String,
    name_lc: String,
    fqn_lc: String,
    module_lc: String,
    sig_lc: String,
    summary_lc: String,
    notes_lc: String,
    adl_lc: String,
}

fn fmt_location_opt(loc: Option<(usize, usize)>, file: &str, full: bool) -> Option<String> {
    if file.is_empty() {
        return None;
    }
    let (line, col) = loc?;
    if full {
        Some(format!("{file}:{line}:{col}"))
    } else {
        Some(format!("{file}:{line}"))
    }
}

fn fmt_location(
    stdlib: &Stdlib,
    file: &str,
    span: gobln_syntax::Span,
    full: bool,
) -> Option<String> {
    if file.is_empty() {
        return None;
    }
    let (line, col) = stdlib.location_for(file, span)?;
    if full {
        Some(format!("{file}:{line}:{col}"))
    } else {
        Some(format!("{file}:{line}"))
    }
}

fn short_mod_name(mod_path: &str) -> &str {
    mod_path.rsplit("::").next().unwrap_or(mod_path)
}

fn is_adl_method(stdlib_mod: &str, fn_name: &str) -> Option<&'static str> {
    for &ty_name in BUILTIN_QUERY_TYPES {
        if let Some((m, _prefix, methods)) = builtin_adl_methods(ty_name)
            && m == stdlib_mod
            && methods.contains(&fn_name)
        {
            return Some(ty_name);
        }
    }
    None
}

fn type_metadata(ty_name: &str) -> (bool, Vec<String>, Option<&'static str>) {
    match ty_name {
        "Vec" => (
            true,
            vec![
                "v[i] -> T (read-only, i: usize)".into(),
                "v.len() -> usize".into(),
            ],
            Some("Eq, Ord, Hash, Show (when element T implements them)"),
        ),
        "Slice" => (
            false,
            vec![
                "s[i] -> T (read-only, i: usize)".into(),
                "s.len() -> usize".into(),
            ],
            None,
        ),
        "Array" => (
            false,
            vec![
                "a[i] -> T (read-only, i: usize)".into(),
                "a.len() -> usize".into(),
            ],
            Some("Eq, Ord, Hash, Show (when element T implements them)"),
        ),
        "String" => (
            true,
            vec!["s.len() -> usize (UTF-8 byte length)".into()],
            Some("Eq, Ord, Hash, Show, Parse, AsPath"),
        ),
        "Map" => (
            true,
            vec!["m.len() -> usize".into()],
            Some("Eq (when K: Eq + Hash, V: Eq)"),
        ),
        "Set" => (
            true,
            vec!["s.len() -> usize".into()],
            Some("Eq (when T: Eq + Hash)"),
        ),
        "SortedMap" => (false, vec!["m.len() -> usize".into()], None),
        "Deque" => (false, vec!["d.len() -> usize".into()], None),
        "Heap" => (false, vec!["h.len() -> usize".into()], None),
        "Grid" => (
            false,
            vec!["g.len() -> usize (width * height)".into()],
            None,
        ),
        "NonEmpty" => (false, vec!["xs.len() -> usize".into()], None),
        "Arena" => (false, vec!["a.len() -> usize".into()], None),
        "BitSet" => (false, vec!["bs.len() -> usize".into()], None),
        "Option" => (
            true,
            vec!["Option::Some(v) | Option::None".into()],
            Some("Eq, Ord, Hash, Show (when T implements them)"),
        ),
        "Result" => (
            true,
            vec!["Result::Ok(v) | Result::Err(e)".into()],
            Some("Eq, Ord, Hash, Show (when T, E implement them)"),
        ),
        "i32" | "i64" => (
            true,
            vec![],
            Some("Eq, Ord, Hash, Show, Numeric, Parse, ParseRadix, Signed"),
        ),
        "f32" | "f64" => (
            true,
            vec![],
            Some("Eq, Ord, Hash, Show, Numeric, Parse, Float"),
        ),
        "BigInt" => (
            false,
            vec![],
            Some("Eq, Ord, Hash, Show, Numeric, Parse, ParseRadix, Signed"),
        ),
        "Hasher" => (false, vec![], None),
        _ => (false, vec![], None),
    }
}

fn type_display_decl(ty_name: &str) -> String {
    match ty_name {
        "Vec" => "type Vec[T]  (builtin, prelude)".into(),
        "Slice" => "type Slice[T]  (builtin)".into(),
        "Map" => "type Map[K, V]  (builtin, prelude)".into(),
        "Set" => "type Set[T]  (builtin, prelude)".into(),
        "SortedMap" => "type SortedMap[K, V]  (builtin)".into(),
        "Deque" => "type Deque[T]  (builtin)".into(),
        "Heap" => "type Heap[T]  (builtin)".into(),
        "Grid" => "type Grid[T]  (builtin)".into(),
        "NonEmpty" => "type NonEmpty[T]  (builtin)".into(),
        "Arena" => "type Arena[T]  (builtin)".into(),
        "BitSet" => "type BitSet  (builtin)".into(),
        "Array" => "type Array[T, N]  (builtin)".into(),
        "String" => "type String  (builtin, prelude)".into(),
        "BigInt" => "type BigInt  (builtin)".into(),
        "f32" => "type f32  (builtin, prelude)".into(),
        "f64" => "type f64  (builtin, prelude)".into(),
        "Option" => "enum Option[T]  (builtin, prelude)".into(),
        "Result" => "enum Result[T, E]  (builtin, prelude)".into(),
        "Hasher" => "type Hasher  (builtin)".into(),
        other => format!("type {other}  (builtin)"),
    }
}

fn type_module_for(ty_name: &str) -> &'static str {
    if let Some((m, _, _)) = builtin_adl_methods(ty_name) {
        return m;
    }
    match ty_name {
        "BitSet" => "std::collections::bitset",
        _ => "std",
    }
}

/// Parses the top-level parameter list of a canonical `fn` signature, drops the first (receiver)
/// parameter, and returns the remaining parameter names (respecting nested `()`, `[]`, `{}`).
fn parse_non_receiver_param_names(signature: &str) -> Vec<String> {
    let mut bracket_depth = 0usize;
    let mut open_idx = None;
    for (i, ch) in signature.char_indices() {
        match ch {
            '[' => bracket_depth += 1,
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            '(' if bracket_depth == 0 => {
                open_idx = Some(i);
                break;
            }
            _ => {}
        }
    }
    let Some(open) = open_idx else {
        return Vec::new();
    };
    let mut paren_depth = 0usize;
    let mut close_idx = None;
    for (i, ch) in signature[open..].char_indices() {
        match ch {
            '(' => paren_depth += 1,
            ')' => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    close_idx = Some(open + i);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close_idx else {
        return Vec::new();
    };
    let inner = signature[open + 1..close].trim();
    if inner.is_empty() {
        return Vec::new();
    }
    let mut params = Vec::new();
    let mut start = 0usize;
    let (mut p_depth, mut b_depth, mut c_depth) = (0usize, 0usize, 0usize);
    for (i, ch) in inner.char_indices() {
        match ch {
            '(' => p_depth += 1,
            ')' => p_depth = p_depth.saturating_sub(1),
            '[' => b_depth += 1,
            ']' => b_depth = b_depth.saturating_sub(1),
            '{' => c_depth += 1,
            '}' => c_depth = c_depth.saturating_sub(1),
            ',' if p_depth == 0 && b_depth == 0 && c_depth == 0 => {
                params.push(inner[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    params.push(inner[start..].trim());
    params
        .into_iter()
        .skip(1)
        .filter_map(|p| {
            let pname = p.split(':').next()?.trim();
            if pname.is_empty() {
                None
            } else {
                Some(pname.to_string())
            }
        })
        .collect()
}

struct DotCallHint {
    call: String,
    receiver: String,
}

fn dot_call_hint(name: &str, signature: &str, receiver_ty: &str) -> DotCallHint {
    let rest = parse_non_receiver_param_names(signature);
    DotCallHint {
        call: format!("x.{name}({})", rest.join(", ")),
        receiver: receiver_ty.to_string(),
    }
}

fn build_item_query(stdlib: &Stdlib, m: &DocModule, it: &DocItem, full: bool) -> QueryItem {
    let (origin, kind) = list_origin_and_kind(it.kind);
    let fqn = format!("{}::{}", m.path, it.name);
    let summary = it
        .doc
        .as_deref()
        .and_then(doc_summary)
        .map(one_line)
        .unwrap_or_default();
    let notes = it.doc.as_deref().and_then(doc_notes);
    let extra_sections = if full {
        it.doc
            .as_deref()
            .map(doc_extra_sections)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let all_examples = it.doc.as_deref().map(doc_examples).unwrap_or_default();
    let (examples, truncated_examples) = if full {
        (all_examples, 0)
    } else if all_examples.len() > 1 {
        (all_examples[..1].to_vec(), all_examples.len() - 1)
    } else {
        (all_examples, 0)
    };
    let (dot_call, receiver) = if matches!(it.kind, DocItemKind::Fn | DocItemKind::BuiltinFn) {
        match is_adl_method(&m.path, &it.name) {
            Some(ty) => {
                let hint = dot_call_hint(&it.name, &it.signature, ty);
                (Some(hint.call), Some(hint.receiver))
            }
            None => (None, None),
        }
    } else {
        (None, None)
    };
    let members = it
        .members
        .iter()
        .map(|mb| QueryMember {
            name: mb.name.clone(),
            signature: mb.signature.clone(),
            summary: mb
                .doc
                .as_deref()
                .and_then(doc_summary)
                .map(one_line)
                .unwrap_or_default(),
            ops: Vec::new(),
        })
        .collect();
    let display_decl = format!("{} {}::{}", it.kind.keyword(), m.path, it.signature);

    QueryItem {
        origin,
        kind,
        module: m.path.clone(),
        name: it.name.clone(),
        fqn,
        signature: it.signature.clone(),
        display_decl,
        prelude: it.prelude,
        dot_call,
        receiver,
        syntax: Vec::new(),
        traits: None,
        location: fmt_location(stdlib, &m.file, it.span, full),
        summary,
        notes,
        extra_sections,
        examples,
        truncated_examples,
        members,
        methods: Vec::new(),
        adl_methods: Vec::new(),
    }
}

fn build_trait_query(
    stdlib: &Stdlib,
    file: &str,
    tr: &crate::BuiltinTraitDoc,
    full: bool,
) -> QueryItem {
    let summary = tr
        .doc
        .as_deref()
        .and_then(doc_summary)
        .map(one_line)
        .unwrap_or_default();
    let notes = tr.doc.as_deref().and_then(doc_notes);
    let extra_sections = if full {
        tr.doc
            .as_deref()
            .map(doc_extra_sections)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let all_examples = tr.doc.as_deref().map(doc_examples).unwrap_or_default();
    let (examples, truncated_examples) = if full {
        (all_examples, 0)
    } else if all_examples.len() > 1 {
        (all_examples[..1].to_vec(), all_examples.len() - 1)
    } else {
        (all_examples, 0)
    };
    let methods = tr
        .methods
        .iter()
        .map(|mb| QueryMember {
            name: mb.name.clone(),
            signature: mb.signature.clone(),
            summary: mb
                .doc
                .as_deref()
                .and_then(doc_summary)
                .map(one_line)
                .unwrap_or_default(),
            ops: Vec::new(),
        })
        .collect();
    QueryItem {
        origin: "builtin",
        kind: "trait",
        module: "std::traits".into(),
        name: tr.name.clone(),
        fqn: tr.name.clone(),
        signature: tr.name.clone(),
        display_decl: format!("trait {}  (builtin, closed)", tr.name),
        prelude: true,
        dot_call: None,
        receiver: None,
        syntax: Vec::new(),
        traits: None,
        location: fmt_location(stdlib, file, tr.span, full),
        summary,
        notes,
        extra_sections,
        examples,
        truncated_examples,
        members: Vec::new(),
        methods,
        adl_methods: Vec::new(),
    }
}

fn build_effect_op_query(
    origin: &'static str,
    location: Option<String>,
    m: &DocModule,
    eff: &DocItem,
    mb: &crate::DocMember,
    full: bool,
) -> QueryItem {
    let summary = mb
        .doc
        .as_deref()
        .and_then(doc_summary)
        .map(one_line)
        .unwrap_or_default();
    let notes = mb.doc.as_deref().and_then(doc_notes);
    let extra_sections = if full {
        mb.doc
            .as_deref()
            .map(doc_extra_sections)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let all_examples = mb.doc.as_deref().map(doc_examples).unwrap_or_default();
    let (examples, truncated_examples) = if full {
        (all_examples, 0)
    } else if all_examples.len() > 1 {
        (all_examples[..1].to_vec(), all_examples.len() - 1)
    } else {
        (all_examples, 0)
    };
    QueryItem {
        origin,
        kind: "effect_op",
        module: m.path.clone(),
        name: format!("{}::{}", eff.name, mb.name),
        fqn: format!("{}::{}::{}", m.path, eff.name, mb.name),
        signature: mb.signature.clone(),
        display_decl: format!("{}::{}", eff.name, mb.signature),
        prelude: eff.prelude,
        dot_call: None,
        receiver: None,
        syntax: Vec::new(),
        traits: None,
        location,
        summary,
        notes,
        extra_sections,
        examples,
        truncated_examples,
        members: Vec::new(),
        methods: Vec::new(),
        adl_methods: Vec::new(),
    }
}

fn build_trait_method_query(
    stdlib: &Stdlib,
    file: &str,
    tr: &crate::BuiltinTraitDoc,
    mb: &crate::DocMember,
    full: bool,
) -> QueryItem {
    let summary = mb
        .doc
        .as_deref()
        .and_then(doc_summary)
        .map(one_line)
        .unwrap_or_default();
    let notes = mb.doc.as_deref().and_then(doc_notes);
    let extra_sections = if full {
        mb.doc
            .as_deref()
            .map(doc_extra_sections)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let all_examples = mb.doc.as_deref().map(doc_examples).unwrap_or_default();
    let (examples, truncated_examples) = if full {
        (all_examples, 0)
    } else if all_examples.len() > 1 {
        (all_examples[..1].to_vec(), all_examples.len() - 1)
    } else {
        (all_examples, 0)
    };
    QueryItem {
        origin: "builtin",
        kind: "method",
        module: tr.name.clone(),
        name: mb.name.clone(),
        fqn: format!("{}::{}", tr.name, mb.name),
        signature: mb.signature.clone(),
        display_decl: format!("fn {}::{}", tr.name, mb.signature),
        prelude: true,
        dot_call: None,
        receiver: None,
        syntax: Vec::new(),
        traits: None,
        location: fmt_location(stdlib, file, mb.span, full),
        summary,
        notes,
        extra_sections,
        examples,
        truncated_examples,
        members: Vec::new(),
        methods: Vec::new(),
        adl_methods: Vec::new(),
    }
}

fn build_project_item_query(
    proj: &ProjectDocs,
    m: &DocModule,
    it: &DocItem,
    full: bool,
) -> QueryItem {
    let (_, kind) = list_origin_and_kind(it.kind);
    let fqn = format!("{}::{}", m.path, it.name);
    let summary = it
        .doc
        .as_deref()
        .and_then(doc_summary)
        .map(one_line)
        .unwrap_or_default();
    let notes = it.doc.as_deref().and_then(doc_notes);
    let extra_sections = if full {
        it.doc
            .as_deref()
            .map(doc_extra_sections)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let all_examples = it.doc.as_deref().map(doc_examples).unwrap_or_default();
    let (examples, truncated_examples) = if full {
        (all_examples, 0)
    } else if all_examples.len() > 1 {
        (all_examples[..1].to_vec(), all_examples.len() - 1)
    } else {
        (all_examples, 0)
    };
    let members = it
        .members
        .iter()
        .map(|mb| QueryMember {
            name: mb.name.clone(),
            signature: mb.signature.clone(),
            summary: mb
                .doc
                .as_deref()
                .and_then(doc_summary)
                .map(one_line)
                .unwrap_or_default(),
            ops: Vec::new(),
        })
        .collect();
    let display_decl = format!("{} {}::{}", it.kind.keyword(), m.path, it.signature);

    QueryItem {
        origin: "project",
        kind,
        module: m.path.clone(),
        name: it.name.clone(),
        fqn,
        signature: it.signature.clone(),
        display_decl,
        prelude: false,
        dot_call: None,
        receiver: None,
        syntax: Vec::new(),
        traits: None,
        location: fmt_location_opt(proj.location_for(&m.file, it.span), &m.file, full),
        summary,
        notes,
        extra_sections,
        examples,
        truncated_examples,
        members,
        methods: Vec::new(),
        adl_methods: Vec::new(),
    }
}

fn build_module_query(m: &DocModule, origin: &'static str, _full: bool) -> QueryItem {
    let summary = m
        .module_doc
        .as_deref()
        .and_then(doc_summary)
        .map(one_line)
        .unwrap_or_default();
    let notes = m.module_doc.as_deref().and_then(doc_notes);
    let members = m
        .items
        .iter()
        .map(|it| {
            let ops = if it.kind == crate::DocItemKind::Effect {
                it.members
                    .iter()
                    .map(|mb| QueryMember {
                        name: mb.name.clone(),
                        signature: mb.signature.clone(),
                        summary: mb
                            .doc
                            .as_deref()
                            .and_then(doc_summary)
                            .map(one_line)
                            .unwrap_or_default(),
                        ops: Vec::new(),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            QueryMember {
                name: it.name.clone(),
                signature: it.signature.clone(),
                summary: it
                    .doc
                    .as_deref()
                    .and_then(doc_summary)
                    .map(one_line)
                    .unwrap_or_default(),
                ops,
            }
        })
        .collect();
    let display_decl = if origin == "project" {
        format!("module {}  (project)", m.path)
    } else {
        format!("module {}", m.path)
    };
    QueryItem {
        origin,
        kind: "module",
        module: m.path.clone(),
        name: short_mod_name(&m.path).to_string(),
        fqn: m.path.clone(),
        signature: m.path.clone(),
        display_decl,
        prelude: false,
        dot_call: None,
        receiver: None,
        syntax: Vec::new(),
        traits: None,
        location: if m.file.is_empty() {
            None
        } else {
            Some(m.file.clone())
        },
        summary,
        notes,
        extra_sections: Vec::new(),
        examples: Vec::new(),
        truncated_examples: 0,
        members,
        methods: Vec::new(),
        adl_methods: Vec::new(),
    }
}

fn builtin_enum_summary(ty_name: &str) -> Option<&'static str> {
    match ty_name {
        "Option" => {
            Some("Optional value (Some(v) or None); convert with ok_or(err) and propagate via ?.")
        }
        "Result" => {
            Some("Fallible value (Ok(v) or Err(e)); propagate errors with postfix ? or or_fail().")
        }
        _ => None,
    }
}

fn find_stdlib_item<'a>(stdlib: &'a Stdlib, mod_path: &str, name: &str) -> Option<&'a DocItem> {
    stdlib
        .modules
        .iter()
        .find(|m| m.path == mod_path)
        .and_then(|m| m.items.iter().find(|it| it.name == name))
}

fn item_summary(it: Option<&DocItem>, fallback: &str) -> String {
    it.and_then(|x| x.doc.as_deref())
        .and_then(doc_summary)
        .map(one_line)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

fn first_param_ty_matches(signature: &str, ty_name: &str) -> bool {
    let Some(open) = signature.find('(') else {
        return false;
    };
    let rest = &signature[open + 1..];
    let first_param = rest.split(',').next().unwrap_or("");
    let Some((_, ty)) = first_param.split_once(':') else {
        return false;
    };
    let ty = ty.trim();
    ty.strip_prefix(ty_name)
        .is_some_and(|after| after.starts_with('[') || after.is_empty())
}

fn build_builtin_enum_combinators(stdlib: &Stdlib, ty_name: &str) -> Vec<QueryAdlMethod> {
    // Explicit specialized signatures for polymorphic / intrinsic Option & Result combinators
    // (mirrors `library/std/error.gob` and `crates/gobln-typeck/src/checker.rs`).
    let specs: &[(&str, &str, &str, &str)] = match ty_name {
        "Option" => &[
            (
                "and_then",
                "std::error::and_then",
                "and_then[T, U](opt: Option[T], f: fn(T) -> Option[U]) -> Option[U]",
                "Chains an optional computation on Some(v), short-circuiting on None.",
            ),
            (
                "get_or",
                "std::error::get_or",
                "get_or[T](opt: Option[T], default: T) -> T",
                "Extracts the Some payload or returns default.",
            ),
            (
                "get_or_else",
                "std::error::get_or_else",
                "get_or_else[T](opt: Option[T], fallback: fn() -> T) -> T",
                "Extracts the Some payload or lazily evaluates fallback on None.",
            ),
            (
                "is_none",
                "std::error::is_none",
                "is_none[T](opt: Option[T]) -> bool",
                "Returns true if opt is None.",
            ),
            (
                "is_some",
                "std::error::is_some",
                "is_some[T](opt: Option[T]) -> bool",
                "Returns true if opt is Some(_).",
            ),
            (
                "map",
                "std::iter::map",
                "map[T, U](opt: Option[T], f: fn(T) -> U) -> Option[U]",
                "Transforms the Some payload with f, leaving None unchanged.",
            ),
            (
                "ok_or",
                "Option::ok_or",
                "ok_or[T, E](opt: Option[T], err: E) -> Result[T, E]",
                "Converts Option[T] to Result[T, E], returning Err(err) on None.",
            ),
            (
                "or_else",
                "std::error::or_else",
                "or_else[T](opt: Option[T], fallback: fn() -> Option[T]) -> Option[T]",
                "Returns opt if Some, or lazily calls fallback on None.",
            ),
        ],
        "Result" => &[
            (
                "and_then",
                "std::error::and_then",
                "and_then[T, U, E](res: Result[T, E], f: fn(T) -> Result[U, E]) -> Result[U, E]",
                "Chains a fallible computation on Ok(v), short-circuiting on Err(e).",
            ),
            (
                "err",
                "std::error::err",
                "err[T, E](res: Result[T, E]) -> Option[E]",
                "Converts Result[T, E] to Option[E], discarding any Ok payload.",
            ),
            (
                "get_or",
                "std::error::get_or",
                "get_or[T, E](res: Result[T, E], default: T) -> T",
                "Extracts the Ok payload or returns default.",
            ),
            (
                "get_or_else",
                "std::error::get_or_else",
                "get_or_else[T, E](res: Result[T, E], fallback: fn(E) -> T) -> T",
                "Extracts the Ok payload or lazily evaluates fallback(e) on Err(e).",
            ),
            (
                "is_err",
                "std::error::is_err",
                "is_err[T, E](res: Result[T, E]) -> bool",
                "Returns true if res is Err(_).",
            ),
            (
                "is_ok",
                "std::error::is_ok",
                "is_ok[T, E](res: Result[T, E]) -> bool",
                "Returns true if res is Ok(_).",
            ),
            (
                "map",
                "std::iter::map",
                "map[T, U, E](res: Result[T, E], f: fn(T) -> U) -> Result[U, E]",
                "Transforms the Ok payload with f, leaving Err(e) unchanged.",
            ),
            (
                "map_err",
                "std::error::map_err",
                "map_err[T, E, F](res: Result[T, E], f: fn(E) -> F) -> Result[T, F]",
                "Transforms the Err payload of Result[T, E], leaving Ok(v) unchanged.",
            ),
            (
                "ok",
                "std::error::ok",
                "ok[T, E](res: Result[T, E]) -> Option[T]",
                "Converts Result[T, E] to Option[T], discarding any Err payload.",
            ),
            (
                "or_else",
                "std::error::or_else",
                "or_else[T, E, F](res: Result[T, E], fallback: fn(E) -> Result[T, F]) -> Result[T, F]",
                "Returns res if Ok, or lazily calls fallback(e) on Err(e).",
            ),
            (
                "or_fail",
                "Result::or_fail",
                "or_fail[T, E](res: Result[T, E]) -> T with(Failed[E])",
                "Unwraps Ok(v) or raises Failed[E] on Err(e) (same as postfix ?).",
            ),
        ],
        _ => return Vec::new(),
    };

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for &(name, fqn, sig, fallback_sum) in specs {
        let doc_item = fqn
            .rsplit_once("::")
            .filter(|(m, _)| m.starts_with("std::"))
            .and_then(|(m, n)| find_stdlib_item(stdlib, m, n));
        let summary = if name == "map" {
            fallback_sum.to_string()
        } else {
            item_summary(doc_item, fallback_sum)
        };
        seen.insert(name.to_string());
        out.push(QueryAdlMethod {
            name: name.to_string(),
            fqn: fqn.to_string(),
            signature: sig.to_string(),
            summary,
        });
    }

    // Also pick up any additional std::error / prelude functions whose first param is Option/Result.
    for m in &stdlib.modules {
        if m.path != "std::error" {
            continue;
        }
        for it in &m.items {
            if matches!(it.kind, DocItemKind::Fn | DocItemKind::BuiltinFn)
                && !seen.contains(&it.name)
                && first_param_ty_matches(&it.signature, ty_name)
            {
                seen.insert(it.name.clone());
                out.push(QueryAdlMethod {
                    name: it.name.clone(),
                    fqn: format!("{}::{}", m.path, it.name),
                    signature: it.signature.clone(),
                    summary: item_summary(Some(it), ""),
                });
            }
        }
    }
    if let Some(prelude) = &stdlib.prelude {
        for entry in &prelude.entries {
            if seen.contains(&entry.name) {
                continue;
            }
            if let Some(it) = find_stdlib_item(stdlib, &entry.module, &entry.name)
                && matches!(it.kind, DocItemKind::Fn | DocItemKind::BuiltinFn)
                && first_param_ty_matches(&it.signature, ty_name)
            {
                seen.insert(entry.name.clone());
                out.push(QueryAdlMethod {
                    name: entry.name.clone(),
                    fqn: format!("{}::{}", entry.module, entry.name),
                    signature: it.signature.clone(),
                    summary: item_summary(Some(it), ""),
                });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.fqn.cmp(&b.fqn)));
    out
}

fn adl_method_origin_tag(m: &QueryAdlMethod) -> &'static str {
    if m.fqn == "Option::ok_or" {
        "Option::ok_or"
    } else if m.fqn == "Result::or_fail" {
        "Result::or_fail"
    } else if m.fqn.starts_with("std::iter::") {
        "std::iter, prelude"
    } else if m.fqn.starts_with("std::error::") {
        "std::error, prelude"
    } else {
        ""
    }
}

fn build_type_query(stdlib: &Stdlib, ty_name: &str) -> QueryItem {
    let mod_path = type_module_for(ty_name);
    let (prelude, syntax, traits) = type_metadata(ty_name);
    let doc_mod = stdlib.modules.iter().find(|m| m.path == mod_path);
    let summary = builtin_enum_summary(ty_name)
        .map(str::to_string)
        .or_else(|| {
            doc_mod
                .and_then(|m| m.module_doc.as_deref())
                .and_then(doc_summary)
                .map(one_line)
        })
        .unwrap_or_default();
    let adl_methods = if matches!(ty_name, "Option" | "Result") {
        build_builtin_enum_combinators(stdlib, ty_name)
    } else {
        let mut list = Vec::new();
        if let Some((_m, _prefix, names)) = builtin_adl_methods(ty_name) {
            for &mname in names {
                let found = doc_mod.and_then(|m| m.items.iter().find(|it| it.name == mname));
                let (sig, msum) = match found {
                    Some(it) => (
                        it.signature.clone(),
                        it.doc
                            .as_deref()
                            .and_then(doc_summary)
                            .map(one_line)
                            .unwrap_or_default(),
                    ),
                    None => (format!("{mname}(...)"), String::new()),
                };
                list.push(QueryAdlMethod {
                    name: mname.to_string(),
                    fqn: format!("{mod_path}::{mname}"),
                    signature: sig,
                    summary: msum,
                });
            }
        }
        list
    };
    QueryItem {
        origin: "builtin",
        kind: if matches!(ty_name, "Option" | "Result") {
            "enum"
        } else {
            "type"
        },
        module: mod_path.to_string(),
        name: ty_name.to_string(),
        fqn: ty_name.to_string(),
        signature: ty_name.to_string(),
        display_decl: type_display_decl(ty_name),
        prelude,
        dot_call: None,
        receiver: None,
        syntax,
        traits: traits.map(str::to_string),
        location: doc_mod.map(|m| m.file.clone()).filter(|f| !f.is_empty()),
        summary,
        notes: None,
        extra_sections: Vec::new(),
        examples: Vec::new(),
        truncated_examples: 0,
        members: Vec::new(),
        methods: Vec::new(),
        adl_methods,
    }
}

fn item_brief(m: &DocModule, it: &DocItem, location: Option<String>) -> QueryBrief {
    let (_, kind) = list_origin_and_kind(it.kind);
    QueryBrief {
        fqn: format!("{}::{}", m.path, it.name),
        kind,
        signature: it.signature.clone(),
        summary: it
            .doc
            .as_deref()
            .and_then(doc_summary)
            .map(one_line)
            .unwrap_or_default(),
        location,
    }
}

fn build_search_index(corpus: &DocCorpus) -> Vec<SearchDoc> {
    let mut docs = Vec::new();
    if let Some(proj) = &corpus.project {
        for m in &proj.modules {
            let msum = m
                .module_doc
                .as_deref()
                .and_then(doc_summary)
                .map(one_line)
                .unwrap_or_default();
            let mnotes = m
                .module_doc
                .as_deref()
                .and_then(doc_notes)
                .unwrap_or_default();
            docs.push(SearchDoc {
                origin: "project",
                fqn: m.path.clone(),
                kind: "module",
                signature: m.path.clone(),
                location: if m.file.is_empty() {
                    None
                } else {
                    Some(m.file.clone())
                },
                summary_lc: msum.to_ascii_lowercase(),
                notes_lc: mnotes.to_ascii_lowercase(),
                name_lc: short_mod_name(&m.path).to_ascii_lowercase(),
                fqn_lc: m.path.to_ascii_lowercase(),
                module_lc: m.path.to_ascii_lowercase(),
                sig_lc: m.path.to_ascii_lowercase(),
                adl_lc: String::new(),
                summary: msum,
            });
            for it in &m.items {
                let (_, kind) = list_origin_and_kind(it.kind);
                let fqn = format!("{}::{}", m.path, it.name);
                let sum = it
                    .doc
                    .as_deref()
                    .and_then(doc_summary)
                    .map(one_line)
                    .unwrap_or_default();
                let notes = it.doc.as_deref().and_then(doc_notes).unwrap_or_default();
                docs.push(SearchDoc {
                    origin: "project",
                    name_lc: it.name.to_ascii_lowercase(),
                    fqn_lc: fqn.to_ascii_lowercase(),
                    module_lc: m.path.to_ascii_lowercase(),
                    sig_lc: it.signature.to_ascii_lowercase(),
                    summary_lc: sum.to_ascii_lowercase(),
                    notes_lc: notes.to_ascii_lowercase(),
                    adl_lc: String::new(),
                    fqn,
                    kind,
                    signature: it.signature.clone(),
                    location: fmt_location_opt(proj.location_for(&m.file, it.span), &m.file, false),
                    summary: sum,
                });
                if it.kind == crate::DocItemKind::Effect {
                    for mb in &it.members {
                        let op_fqn = format!("{}::{}::{}", m.path, it.name, mb.name);
                        let op_name = format!("{}::{}", it.name, mb.name);
                        let op_sum = mb
                            .doc
                            .as_deref()
                            .and_then(doc_summary)
                            .map(one_line)
                            .unwrap_or_default();
                        let op_notes = mb.doc.as_deref().and_then(doc_notes).unwrap_or_default();
                        docs.push(SearchDoc {
                            origin: "project",
                            name_lc: op_name.to_ascii_lowercase(),
                            fqn_lc: op_fqn.to_ascii_lowercase(),
                            module_lc: m.path.to_ascii_lowercase(),
                            sig_lc: mb.signature.to_ascii_lowercase(),
                            summary_lc: op_sum.to_ascii_lowercase(),
                            notes_lc: op_notes.to_ascii_lowercase(),
                            adl_lc: String::new(),
                            fqn: op_fqn,
                            kind: "effect_op",
                            signature: mb.signature.clone(),
                            location: fmt_location_opt(
                                proj.location_for(&m.file, mb.span),
                                &m.file,
                                false,
                            ),
                            summary: op_sum,
                        });
                    }
                }
            }
        }
    }
    let stdlib = &corpus.stdlib;
    for m in &stdlib.modules {
        let msum = m
            .module_doc
            .as_deref()
            .and_then(doc_summary)
            .map(one_line)
            .unwrap_or_default();
        let mnotes = m
            .module_doc
            .as_deref()
            .and_then(doc_notes)
            .unwrap_or_default();
        docs.push(SearchDoc {
            origin: "stdlib",
            fqn: m.path.clone(),
            kind: "module",
            signature: m.path.clone(),
            location: if m.file.is_empty() {
                None
            } else {
                Some(m.file.clone())
            },
            summary_lc: msum.to_ascii_lowercase(),
            notes_lc: mnotes.to_ascii_lowercase(),
            name_lc: short_mod_name(&m.path).to_ascii_lowercase(),
            fqn_lc: m.path.to_ascii_lowercase(),
            module_lc: m.path.to_ascii_lowercase(),
            sig_lc: m.path.to_ascii_lowercase(),
            adl_lc: String::new(),
            summary: msum,
        });
        for it in &m.items {
            let (origin, kind) = list_origin_and_kind(it.kind);
            let fqn = format!("{}::{}", m.path, it.name);
            let sum = it
                .doc
                .as_deref()
                .and_then(doc_summary)
                .map(one_line)
                .unwrap_or_default();
            let notes = it.doc.as_deref().and_then(doc_notes).unwrap_or_default();
            let adl_lc = is_adl_method(&m.path, &it.name)
                .unwrap_or("")
                .to_ascii_lowercase();
            docs.push(SearchDoc {
                origin,
                name_lc: it.name.to_ascii_lowercase(),
                fqn_lc: fqn.to_ascii_lowercase(),
                module_lc: m.path.to_ascii_lowercase(),
                sig_lc: it.signature.to_ascii_lowercase(),
                summary_lc: sum.to_ascii_lowercase(),
                notes_lc: notes.to_ascii_lowercase(),
                adl_lc,
                fqn,
                kind,
                signature: it.signature.clone(),
                location: fmt_location(stdlib, &m.file, it.span, false),
                summary: sum,
            });
            if it.kind == crate::DocItemKind::Effect {
                for mb in &it.members {
                    let op_fqn = format!("{}::{}::{}", m.path, it.name, mb.name);
                    let op_name = format!("{}::{}", it.name, mb.name);
                    let op_sum = mb
                        .doc
                        .as_deref()
                        .and_then(doc_summary)
                        .map(one_line)
                        .unwrap_or_default();
                    let op_notes = mb.doc.as_deref().and_then(doc_notes).unwrap_or_default();
                    docs.push(SearchDoc {
                        origin,
                        name_lc: op_name.to_ascii_lowercase(),
                        fqn_lc: op_fqn.to_ascii_lowercase(),
                        module_lc: m.path.to_ascii_lowercase(),
                        sig_lc: mb.signature.to_ascii_lowercase(),
                        summary_lc: op_sum.to_ascii_lowercase(),
                        notes_lc: op_notes.to_ascii_lowercase(),
                        adl_lc: String::new(),
                        fqn: op_fqn,
                        kind: "effect_op",
                        signature: mb.signature.clone(),
                        location: fmt_location(stdlib, &m.file, mb.span, false),
                        summary: op_sum,
                    });
                }
            }
        }
    }
    if let Some(td) = &stdlib.traits {
        for tr in &td.traits {
            let sum = tr
                .doc
                .as_deref()
                .and_then(doc_summary)
                .map(one_line)
                .unwrap_or_default();
            let notes = tr.doc.as_deref().and_then(doc_notes).unwrap_or_default();
            docs.push(SearchDoc {
                origin: "builtin",
                name_lc: tr.name.to_ascii_lowercase(),
                fqn_lc: tr.name.to_ascii_lowercase(),
                module_lc: "std::traits".into(),
                sig_lc: tr.name.to_ascii_lowercase(),
                summary_lc: sum.to_ascii_lowercase(),
                notes_lc: notes.to_ascii_lowercase(),
                adl_lc: String::new(),
                fqn: tr.name.clone(),
                kind: "trait",
                signature: tr.name.clone(),
                location: fmt_location(stdlib, &td.file, tr.span, false),
                summary: sum,
            });
            for mb in &tr.methods {
                let fqn = format!("{}::{}", tr.name, mb.name);
                let msum = mb
                    .doc
                    .as_deref()
                    .and_then(doc_summary)
                    .map(one_line)
                    .unwrap_or_default();
                let mnotes = mb.doc.as_deref().and_then(doc_notes).unwrap_or_default();
                docs.push(SearchDoc {
                    origin: "builtin",
                    name_lc: mb.name.to_ascii_lowercase(),
                    fqn_lc: fqn.to_ascii_lowercase(),
                    module_lc: tr.name.to_ascii_lowercase(),
                    sig_lc: mb.signature.to_ascii_lowercase(),
                    summary_lc: msum.to_ascii_lowercase(),
                    notes_lc: mnotes.to_ascii_lowercase(),
                    adl_lc: String::new(),
                    fqn,
                    kind: "method",
                    signature: mb.signature.clone(),
                    location: fmt_location(stdlib, &td.file, mb.span, false),
                    summary: msum,
                });
            }
        }
    }
    for &ty_name in BUILTIN_QUERY_TYPES {
        let mod_path = type_module_for(ty_name);
        let (_p, _s, traits) = type_metadata(ty_name);
        let notes = traits.unwrap_or("").to_string();
        let sum = format!("Built-in type `{ty_name}` ({mod_path})");
        docs.push(SearchDoc {
            origin: "builtin",
            name_lc: ty_name.to_ascii_lowercase(),
            fqn_lc: ty_name.to_ascii_lowercase(),
            module_lc: mod_path.to_ascii_lowercase(),
            sig_lc: ty_name.to_ascii_lowercase(),
            summary_lc: sum.to_ascii_lowercase(),
            notes_lc: notes.to_ascii_lowercase(),
            adl_lc: ty_name.to_ascii_lowercase(),
            fqn: ty_name.to_string(),
            kind: if matches!(ty_name, "Option" | "Result") {
                "enum"
            } else {
                "type"
            },
            signature: ty_name.to_string(),
            location: None,
            summary: sum,
        });
    }
    docs
}

fn tokenize_query(raw: &str) -> Vec<String> {
    let lc = raw.to_ascii_lowercase();
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for tok in lc.split(|c: char| c.is_whitespace() || c == ':' || c == '.' || c == '_') {
        if !tok.is_empty() && seen.insert(tok.to_string()) {
            out.push(tok.to_string());
        }
    }
    out
}

fn score_token(doc: &SearchDoc, tok: &str, full_lc: &str) -> u32 {
    let mut s = 0u32;
    if doc.name_lc == tok || doc.name_lc == full_lc || doc.fqn_lc == full_lc {
        s += 100;
    } else if doc.name_lc.starts_with(tok) {
        s += 40;
    } else if doc.name_lc.contains(tok) {
        s += 25;
    }
    if doc.module_lc.contains(tok) || (!doc.adl_lc.is_empty() && doc.adl_lc.contains(tok)) {
        s += 15;
    }
    if doc.sig_lc.contains(tok) {
        s += 12;
    }
    if doc.summary_lc.contains(tok) {
        s += 8;
    }
    if doc.notes_lc.contains(tok) {
        s += 5;
    }
    s
}

fn token_matches(doc: &SearchDoc, tok: &str) -> bool {
    doc.name_lc.contains(tok)
        || doc.fqn_lc.contains(tok)
        || doc.module_lc.contains(tok)
        || doc.adl_lc.contains(tok)
        || doc.sig_lc.contains(tok)
        || doc.summary_lc.contains(tok)
        || doc.notes_lc.contains(tok)
}

fn origin_rank(origin: &str) -> u8 {
    if origin == "project" { 0 } else { 1 }
}

/// Deterministic weighted keyword search across a [`DocCorpus`] (project + stdlib + built-in types).
pub fn search_corpus(corpus: &DocCorpus, query: &str, limit: usize) -> SearchReport {
    let full_lc = query.trim().to_ascii_lowercase();
    let tokens = tokenize_query(query);
    if tokens.is_empty() {
        return SearchReport {
            query: query.to_string(),
            total: 0,
            results: Vec::new(),
        };
    }
    let docs = build_search_index(corpus);
    let mut and_hits: Vec<SearchHit> = Vec::new();
    let mut or_hits: Vec<SearchHit> = Vec::new();

    for doc in &docs {
        let matched_count = tokens.iter().filter(|t| token_matches(doc, t)).count();
        if matched_count == 0 {
            continue;
        }
        let mut score: u32 = tokens.iter().map(|t| score_token(doc, t, &full_lc)).sum();
        if doc.fqn_lc == full_lc || doc.name_lc == full_lc {
            score += 100;
        } else if doc.notes_lc.contains(&full_lc) && full_lc.len() >= 4 {
            score += 15;
        } else if doc.summary_lc.contains(&full_lc) && full_lc.len() >= 4 {
            score += 20;
        }
        let hit = SearchHit {
            origin: doc.origin,
            fqn: doc.fqn.clone(),
            kind: doc.kind,
            signature: doc.signature.clone(),
            location: doc.location.clone(),
            summary: doc.summary.clone(),
            score,
        };
        if matched_count == tokens.len() {
            and_hits.push(hit);
        } else {
            or_hits.push(hit);
        }
    }

    let mut pool = if !and_hits.is_empty() {
        and_hits
    } else {
        or_hits
    };
    pool.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| origin_rank(a.origin).cmp(&origin_rank(b.origin)))
            .then_with(|| a.fqn.cmp(&b.fqn))
            .then_with(|| a.kind.cmp(b.kind))
    });
    let total = pool.len();
    pool.truncate(limit);
    SearchReport {
        query: query.to_string(),
        total,
        results: pool,
    }
}

/// Deterministic weighted keyword search across all `Stdlib` items, traits, modules, and built-in types.
pub fn search_stdlib(stdlib: &Stdlib, query: &str, limit: usize) -> SearchReport {
    search_corpus(&DocCorpus::from_stdlib(stdlib.clone()), query, limit)
}

fn suggest_for(corpus: &DocCorpus, q: &str) -> Vec<QueryBrief> {
    search_corpus(corpus, q, DEFAULT_MAX_SUGGESTIONS)
        .results
        .into_iter()
        .map(|h| QueryBrief {
            fqn: h.fqn,
            kind: h.kind,
            signature: h.signature,
            summary: h.summary,
            location: None,
        })
        .collect()
}

fn resolve_one(corpus: &DocCorpus, q: &str, full: bool) -> QueryOutcome {
    let stdlib = &corpus.stdlib;

    // 1. Exact project FQN (handles duplicate `<pkg>` modules from `src/main.gob` + `src/lib.gob`).
    if let Some(proj) = &corpus.project {
        let mut p_matches: Vec<(&DocModule, &DocItem)> = Vec::new();
        for m in &proj.modules {
            for it in &m.items {
                if format!("{}::{}", m.path, it.name) == q {
                    p_matches.push((m, it));
                }
            }
        }
        if p_matches.len() == 1 {
            return QueryOutcome::Ok(build_project_item_query(
                proj,
                p_matches[0].0,
                p_matches[0].1,
                full,
            ));
        }
        if p_matches.len() > 1 {
            let mut candidates: Vec<QueryBrief> = p_matches
                .into_iter()
                .map(|(m, it)| {
                    item_brief(
                        m,
                        it,
                        fmt_location_opt(proj.location_for(&m.file, it.span), &m.file, full),
                    )
                })
                .collect();
            candidates.sort_by(|a, b| (&a.fqn, &a.location).cmp(&(&b.fqn, &b.location)));
            return QueryOutcome::Ambiguous { candidates };
        }

        // 2. Project short module-qualified match (`parser::parse_expr`).
        if q.contains("::") {
            let suffix = format!("::{q}");
            let mut s_matches: Vec<(&DocModule, &DocItem)> = Vec::new();
            for m in &proj.modules {
                for it in &m.items {
                    if format!("{}::{}", m.path, it.name).ends_with(&suffix) {
                        s_matches.push((m, it));
                    }
                }
            }
            if s_matches.len() == 1 {
                return QueryOutcome::Ok(build_project_item_query(
                    proj,
                    s_matches[0].0,
                    s_matches[0].1,
                    full,
                ));
            }
            if s_matches.len() > 1 {
                let mut candidates: Vec<QueryBrief> = s_matches
                    .into_iter()
                    .map(|(m, it)| {
                        item_brief(
                            m,
                            it,
                            fmt_location_opt(proj.location_for(&m.file, it.span), &m.file, full),
                        )
                    })
                    .collect();
                candidates.sort_by(|a, b| (&a.fqn, &a.location).cmp(&(&b.fqn, &b.location)));
                return QueryOutcome::Ambiguous { candidates };
            }
        }
    }

    // 3. Exact stdlib FQN (`std::collections::vec::sort_by_key`, `std::math::PI`, `std::shell::Shell::run`, `Ord::cmp`).
    for m in &stdlib.modules {
        for it in &m.items {
            if format!("{}::{}", m.path, it.name) == q {
                return QueryOutcome::Ok(build_item_query(stdlib, m, it, full));
            }
            if it.kind == crate::DocItemKind::Effect {
                for mb in &it.members {
                    if format!("{}::{}::{}", m.path, it.name, mb.name) == q {
                        return QueryOutcome::Ok(build_effect_op_query(
                            "stdlib",
                            fmt_location(stdlib, &m.file, mb.span, full),
                            m,
                            it,
                            mb,
                            full,
                        ));
                    }
                }
            }
        }
    }
    if let Some((tr_name, m_name)) = q.split_once("::")
        && let Some(td) = &stdlib.traits
        && let Some(tr) = td.traits.iter().find(|t| t.name == tr_name)
        && let Some(mb) = tr.methods.iter().find(|mb| mb.name == m_name)
    {
        return QueryOutcome::Ok(build_trait_method_query(stdlib, &td.file, tr, mb, full));
    }

    // 4. Stdlib short module- or effect-qualified match (`vec::sort_by_key`, `Shell::run`, `Fs::read_to_string`).
    if q.contains("::") {
        let mut matches: Vec<(&DocModule, &DocItem)> = Vec::new();
        let mut op_matches: Vec<(&DocModule, &DocItem, &crate::DocMember)> = Vec::new();
        let suffix = format!("::{q}");
        for m in &stdlib.modules {
            for it in &m.items {
                let fqn = format!("{}::{}", m.path, it.name);
                if fqn.ends_with(&suffix) {
                    matches.push((m, it));
                }
                if it.kind == crate::DocItemKind::Effect {
                    for mb in &it.members {
                        let op_fqn = format!("{}::{}::{}", m.path, it.name, mb.name);
                        if op_fqn.ends_with(&suffix) {
                            op_matches.push((m, it, mb));
                        }
                    }
                }
            }
        }
        if matches.len() == 1 && op_matches.is_empty() {
            return QueryOutcome::Ok(build_item_query(stdlib, matches[0].0, matches[0].1, full));
        }
        if op_matches.len() == 1 && matches.is_empty() {
            let (m, eff, mb) = op_matches[0];
            return QueryOutcome::Ok(build_effect_op_query(
                "stdlib",
                fmt_location(stdlib, &m.file, mb.span, full),
                m,
                eff,
                mb,
                full,
            ));
        }
        if matches.len() + op_matches.len() > 1 {
            let mut candidates: Vec<QueryBrief> = matches
                .into_iter()
                .map(|(m, it)| item_brief(m, it, None))
                .collect();
            for (m, eff, mb) in op_matches {
                candidates.push(QueryBrief {
                    fqn: format!("{}::{}::{}", m.path, eff.name, mb.name),
                    kind: "effect_op",
                    signature: mb.signature.clone(),
                    location: None,
                    summary: mb
                        .doc
                        .as_deref()
                        .and_then(doc_summary)
                        .map(one_line)
                        .unwrap_or_default(),
                });
            }
            candidates.sort_by(|a, b| a.fqn.cmp(&b.fqn));
            return QueryOutcome::Ambiguous { candidates };
        }
    }

    // 5. Exact project module (wins over colliding stdlib short module name like `math`).
    if let Some(proj) = &corpus.project {
        if let Some(m) = proj.modules.iter().find(|m| m.path == q) {
            return QueryOutcome::Ok(build_module_query(m, "project", full));
        }
        let p_short: Vec<&DocModule> = proj
            .modules
            .iter()
            .filter(|m| short_mod_name(&m.path) == q)
            .collect();
        if p_short.len() == 1 {
            return QueryOutcome::Ok(build_module_query(p_short[0], "project", full));
        }
    }

    // 6. Exact stdlib module (`std::math`, `math`).
    if let Some(m) = stdlib.modules.iter().find(|m| m.path == q) {
        return QueryOutcome::Ok(build_module_query(m, "stdlib", full));
    }
    let mod_short_matches: Vec<&DocModule> = stdlib
        .modules
        .iter()
        .filter(|m| short_mod_name(&m.path) == q)
        .collect();
    if mod_short_matches.len() == 1 {
        return QueryOutcome::Ok(build_module_query(mod_short_matches[0], "stdlib", full));
    }

    // 7. Exact built-in trait or built-in type (`Vec`, `String`, ...).
    if let Some(td) = &stdlib.traits
        && let Some(tr) = td.traits.iter().find(|t| t.name == q)
    {
        return QueryOutcome::Ok(build_trait_query(stdlib, &td.file, tr, full));
    }
    if BUILTIN_QUERY_TYPES.contains(&q) {
        return QueryOutcome::Ok(build_type_query(stdlib, q));
    }

    // 8. Unique unqualified project item name (project wins over Prelude/stdlib).
    if let Some(proj) = &corpus.project {
        let mut p_uniq: Vec<(&DocModule, &DocItem)> = Vec::new();
        for m in &proj.modules {
            for it in &m.items {
                if it.name == q {
                    p_uniq.push((m, it));
                }
            }
        }
        if p_uniq.len() == 1 {
            return QueryOutcome::Ok(build_project_item_query(
                proj,
                p_uniq[0].0,
                p_uniq[0].1,
                full,
            ));
        }
        if p_uniq.len() > 1 {
            let mut candidates: Vec<QueryBrief> = p_uniq
                .into_iter()
                .map(|(m, it)| {
                    item_brief(
                        m,
                        it,
                        fmt_location_opt(proj.location_for(&m.file, it.span), &m.file, full),
                    )
                })
                .collect();
            candidates.sort_by(|a, b| (&a.fqn, &a.location).cmp(&(&b.fqn, &b.location)));
            return QueryOutcome::Ambiguous { candidates };
        }
    }

    // 9. Exact Prelude symbol (`println`, `len`, `to_string`, ...).
    if let Some(prelude) = &stdlib.prelude
        && let Some(pe) = prelude.entries.iter().find(|e| e.name == q)
        && let Some(m) = stdlib.modules.iter().find(|m| m.path == pe.module)
        && let Some(it) = m.items.iter().find(|it| it.name == pe.name)
    {
        return QueryOutcome::Ok(build_item_query(stdlib, m, it, full));
    }

    // 10. Unique unqualified stdlib item name across all modules (otherwise Ambiguous).
    let mut uniq: BTreeMap<String, (&DocModule, &DocItem)> = BTreeMap::new();
    for m in &stdlib.modules {
        for it in &m.items {
            if it.name == q {
                uniq.entry(format!("{}::{}", m.path, it.name))
                    .or_insert((m, it));
            }
        }
    }
    if uniq.len() == 1 {
        let (m, it) = uniq.into_values().next().unwrap();
        return QueryOutcome::Ok(build_item_query(stdlib, m, it, full));
    }
    if uniq.len() > 1 {
        let candidates = uniq
            .into_values()
            .map(|(m, it)| item_brief(m, it, None))
            .collect();
        return QueryOutcome::Ambiguous { candidates };
    }

    // 11. Not found with top ranked suggestions across the full corpus.
    QueryOutcome::NotFound {
        suggestions: suggest_for(corpus, q),
    }
}

/// Resolves one or more symbols against `corpus` in input order.
pub fn resolve_corpus_queries(
    corpus: &DocCorpus,
    symbols: &[String],
    full: bool,
) -> Vec<QueryEntry> {
    symbols
        .iter()
        .map(|s| QueryEntry {
            input: s.clone(),
            result: resolve_one(corpus, s, full),
        })
        .collect()
}

/// Resolves one or more symbols against `stdlib` in input order.
pub fn resolve_queries(stdlib: &Stdlib, symbols: &[String], full: bool) -> Vec<QueryEntry> {
    resolve_corpus_queries(&DocCorpus::from_stdlib(stdlib.clone()), symbols, full)
}

/// Deterministic sorted rows for project items (sorted by `(module, kind, name, signature, location)`).
pub fn project_list_rows(proj: &ProjectDocs) -> Vec<ListRow> {
    let mut rows: Vec<ListRow> = Vec::new();
    for m in &proj.modules {
        for it in &m.items {
            let (_, kind) = list_origin_and_kind(it.kind);
            let location = if m.file.is_empty() {
                "-".to_string()
            } else {
                match proj.location_for(&m.file, it.span) {
                    Some((line, _)) => one_line(&format!("{}:{line}", m.file)),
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
            rows.push(ListRow {
                origin: "project",
                kind,
                module: one_line(&m.path),
                name: one_line(&it.name),
                signature: one_line(&it.signature),
                location,
                summary,
            });
            if it.kind == DocItemKind::Effect {
                for op in &it.members {
                    let op_loc = if m.file.is_empty() {
                        "-".to_string()
                    } else {
                        match proj.location_for(&m.file, op.span) {
                            Some((line, _)) => one_line(&format!("{}:{line}", m.file)),
                            None => "-".to_string(),
                        }
                    };
                    let op_summary = op
                        .doc
                        .as_deref()
                        .and_then(doc_summary)
                        .map(one_line)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "-".to_string());
                    rows.push(ListRow {
                        origin: "project",
                        kind: "effect_op",
                        module: one_line(&m.path),
                        name: one_line(&format!("{}::{}", it.name, op.name)),
                        signature: one_line(&op.signature),
                        location: op_loc,
                        summary: op_summary,
                    });
                }
            }
        }
    }
    rows.sort_by(|a, b| {
        (&a.module, a.kind, &a.name, &a.signature, &a.location).cmp(&(
            &b.module,
            b.kind,
            &b.name,
            &b.signature,
            &b.location,
        ))
    });
    rows
}

/// Deterministic rows across a [`DocCorpus`]: sorted project rows first, then unchanged stdlib/builtin rows.
pub fn corpus_list_rows(corpus: &DocCorpus) -> Vec<ListRow> {
    let mut rows = corpus
        .project
        .as_ref()
        .map(project_list_rows)
        .unwrap_or_default();
    rows.extend(list_rows(&corpus.stdlib));
    rows
}

/// Deterministic sorted rows matching `render_list(&stdlib)` byte-for-byte.
pub fn list_rows(stdlib: &Stdlib) -> Vec<ListRow> {
    let mut rows: Vec<ListRow> = Vec::new();
    for m in &stdlib.modules {
        for it in &m.items {
            let (origin, kind) = list_origin_and_kind(it.kind);
            let location = if m.file.is_empty() {
                "-".to_string()
            } else {
                match stdlib.location_for(&m.file, it.span) {
                    Some((line, _)) => one_line(&format!("{}:{line}", m.file)),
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
            rows.push(ListRow {
                origin,
                kind,
                module: one_line(&m.path),
                name: one_line(&it.name),
                signature: one_line(&it.signature),
                location,
                summary,
            });
            if it.kind == crate::DocItemKind::Effect {
                for mb in &it.members {
                    let op_loc = if m.file.is_empty() {
                        "-".to_string()
                    } else {
                        match stdlib.location_for(&m.file, mb.span) {
                            Some((line, _)) => one_line(&format!("{}:{line}", m.file)),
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
                    rows.push(ListRow {
                        origin,
                        kind: "effect_op",
                        module: one_line(&m.path),
                        name: one_line(&format!("{}::{}", it.name, mb.name)),
                        signature: one_line(&mb.signature),
                        location: op_loc,
                        summary: op_sum,
                    });
                }
            }
        }
    }
    rows.sort_by(|a, b| {
        (a.origin, &a.module, a.kind, &a.name, &a.signature).cmp(&(
            b.origin,
            &b.module,
            b.kind,
            &b.name,
            &b.signature,
        ))
    });
    rows
}

fn wrap_names(names: &[String], max_width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for name in names {
        let add_len = if cur.is_empty() {
            name.len()
        } else {
            2 + name.len()
        };
        if !cur.is_empty() && cur.len() + add_len > max_width {
            lines.push(cur);
            cur = name.clone();
        } else if cur.is_empty() {
            cur = name.clone();
        } else {
            cur.push_str(", ");
            cur.push_str(name);
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

fn format_item_text(it: &QueryItem, full: bool) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(it.display_decl.clone());

    // Built-in type view
    if !it.adl_methods.is_empty() || !it.syntax.is_empty() || it.traits.is_some() {
        let mut meta = Vec::new();
        if let Some(loc) = &it.location {
            meta.push(format!("at: {loc}"));
        }
        meta.push(format!("module: {}", it.module));
        if it.prelude {
            meta.push("prelude: yes".into());
        }
        lines.push(meta.join("  |  "));
        if !it.summary.is_empty() && matches!(it.name.as_str(), "Option" | "Result") {
            lines.push(format!("summary: {}", it.summary));
        }
        if !it.syntax.is_empty() {
            lines.push(format!("syntax: {}", it.syntax.join("  |  ")));
        }
        if let Some(tr) = &it.traits {
            lines.push(format!("traits: {tr}"));
        }
        if !it.adl_methods.is_empty() {
            let short_mod = short_mod_name(&it.module);
            if matches!(it.name.as_str(), "Option" | "Result") {
                lines.push(format!(
                    "dot methods (std::error, std::prelude, {} total):",
                    it.adl_methods.len()
                ));
                if full {
                    for m in &it.adl_methods {
                        if m.summary.is_empty() {
                            lines.push(format!("  {}  [{}]", m.signature, m.fqn));
                        } else {
                            lines.push(format!("  {}  — {}", m.signature, m.summary));
                        }
                    }
                } else {
                    for m in &it.adl_methods {
                        let tag = adl_method_origin_tag(m);
                        if tag.is_empty() {
                            lines.push(format!("  {}", m.signature));
                        } else {
                            lines.push(format!("  {}  [{tag}]", m.signature));
                        }
                    }
                    lines.push(format!(
                        "tip: gob query {short_mod}::<name> for details | gob query --full {}",
                        it.name
                    ));
                }
            } else {
                lines.push(format!(
                    "dot methods ({}, {} total):",
                    it.module,
                    it.adl_methods.len()
                ));
                if full {
                    for m in &it.adl_methods {
                        if m.summary.is_empty() {
                            lines.push(format!("  {}  [{}]", m.signature, m.fqn));
                        } else {
                            lines.push(format!("  {}  — {}", m.signature, m.summary));
                        }
                    }
                } else {
                    let names: Vec<String> = it.adl_methods.iter().map(|m| m.name.clone()).collect();
                    let wrapped = wrap_names(&names, DEFAULT_WRAP_WIDTH.saturating_sub(2));
                    let shown = wrapped.len().min(DEFAULT_TYPE_METHOD_LINES);
                    for w in &wrapped[..shown] {
                        lines.push(format!("  {w}"));
                    }
                    if wrapped.len() > shown {
                        let shown_count: usize =
                            wrapped[..shown].iter().map(|w| w.split(", ").count()).sum();
                        let rem = names.len().saturating_sub(shown_count);
                        lines.push(format!("  ... (+{rem} more, use --full)"));
                    }
                    lines.push(format!(
                        "tip: gob query {short_mod}::<name> for signatures | gob query --full {}",
                        it.name
                    ));
                }
            }
        }
        return lines.join("\n") + "\n";
    }

    // Module view
    if it.kind == "module" {
        let mut meta = Vec::new();
        if let Some(loc) = &it.location {
            meta.push(format!("at: {loc}"));
        }
        meta.push(format!("{} items", it.members.len()));
        lines.push(meta.join("  |  "));
        if !it.summary.is_empty() {
            lines.push(format!("summary: {}", it.summary));
        }
        if full {
            if let Some(notes) = &it.notes {
                lines.push(format!("notes: {notes}"));
            }
            for mb in &it.members {
                if mb.summary.is_empty() {
                    lines.push(format!("  {}", mb.signature));
                } else {
                    lines.push(format!("  {}  — {}", mb.signature, mb.summary));
                }
                for op in &mb.ops {
                    if op.summary.is_empty() {
                        lines.push(format!("    fn {}", op.signature));
                    } else {
                        lines.push(format!("    fn {}  — {}", op.signature, op.summary));
                    }
                }
            }
        } else if !it.members.is_empty() {
            let names: Vec<String> = it.members.iter().map(|m| m.name.clone()).collect();
            let wrapped = wrap_names(&names, DEFAULT_WRAP_WIDTH.saturating_sub(2));
            let shown = wrapped.len().min(6);
            for w in &wrapped[..shown] {
                lines.push(format!("  {w}"));
            }
            if wrapped.len() > shown {
                lines.push("  ... (use --full)".into());
            }
            lines.push(format!(
                "tip: gob query --full {} for all signatures",
                it.fqn
            ));
        }
        return lines.join("\n") + "\n";
    }

    // Standard item / trait / trait method view
    let mut meta = Vec::new();
    if let Some(loc) = &it.location {
        meta.push(format!("at: {loc}"));
    }
    if it.origin == "project" {
        meta.push("origin: project".into());
    }
    if let Some(dot) = &it.dot_call {
        if let Some(recv) = &it.receiver {
            meta.push(format!("dot: {dot}  (receiver: {recv})"));
        } else {
            meta.push(format!("dot: {dot}"));
        }
    }
    meta.push(format!(
        "prelude: {}",
        if it.prelude { "yes" } else { "no" }
    ));
    lines.push(meta.join("  |  "));

    if !it.methods.is_empty() {
        if it.methods.len() == 1 {
            lines.push(format!("method: fn {}", it.methods[0].signature));
        } else if full {
            lines.push("methods:".into());
            for m in &it.methods {
                if m.summary.is_empty() {
                    lines.push(format!("  fn {}", m.signature));
                } else {
                    lines.push(format!("  fn {}  — {}", m.signature, m.summary));
                }
            }
        } else {
            let sigs: Vec<String> = it.methods.iter().map(|m| m.name.clone()).collect();
            lines.push(format!(
                "methods ({}): {}",
                it.methods.len(),
                sigs.join(", ")
            ));
        }
    }
    if !it.members.is_empty() && it.kind == "effect" {
        if full {
            lines.push("ops:".into());
            for m in &it.members {
                lines.push(format!("  fn {}  — {}", m.signature, m.summary));
            }
        } else {
            let ops: Vec<String> = it.members.iter().map(|m| m.name.clone()).collect();
            lines.push(format!("ops ({}): {}", ops.len(), ops.join(", ")));
        }
    }
    if !it.summary.is_empty() {
        lines.push(format!("summary: {}", it.summary));
    }
    if let Some(notes) = &it.notes {
        if full {
            lines.push(format!("notes: {notes}"));
        } else if notes.chars().count() > 260 {
            let truncated: String = notes.chars().take(257).collect();
            lines.push(format!("notes: {truncated}... (use --full)"));
        } else {
            lines.push(format!("notes: {notes}"));
        }
    }
    if full {
        for (h, body) in &it.extra_sections {
            lines.push(format!("{}:", h.to_ascii_lowercase()));
            for bl in body.lines() {
                lines.push(format!("  {bl}"));
            }
        }
        for (idx, ex) in it.examples.iter().enumerate() {
            lines.push(format!("example [{}]:", idx + 1));
            for el in ex.lines() {
                lines.push(format!("  {el}"));
            }
        }
    } else if let Some(ex) = it.examples.first() {
        let ex_lines: Vec<&str> = ex.lines().collect();
        let max_ex = DEFAULT_EXAMPLE_MAX_LINES.min(12usize.saturating_sub(lines.len() + 1));
        if max_ex > 0 {
            lines.push("example:".into());
            for el in &ex_lines[..ex_lines.len().min(max_ex)] {
                lines.push(format!("  {el}"));
            }
            if ex_lines.len() > max_ex {
                lines.push("  ... (use --full)".into());
            }
        }
        if it.truncated_examples > 0 {
            lines.push(format!(
                "more: +{} example(s) (use --full)",
                it.truncated_examples
            ));
        }
    }
    lines.join("\n") + "\n"
}

/// Formats resolved query entries as concise plain text (with `---` between 2+ entries).
pub fn format_query_text(entries: &[QueryEntry], full: bool) -> String {
    let mut blocks = Vec::with_capacity(entries.len());
    for entry in entries {
        let block = match &entry.result {
            QueryOutcome::Ok(item) => format_item_text(item, full),
            QueryOutcome::NotFound { suggestions } => {
                let mut s = format!("{}: not found\n", entry.input);
                for sg in suggestions {
                    if sg.summary.is_empty() {
                        s.push_str(&format!("  {}  {}\n", sg.kind, sg.fqn));
                    } else {
                        s.push_str(&format!("  {}  {}  — {}\n", sg.kind, sg.fqn, sg.summary));
                    }
                }
                s
            }
            QueryOutcome::Ambiguous { candidates } => {
                let mut s = format!(
                    "{}: ambiguous ({} matches)\n",
                    entry.input,
                    candidates.len()
                );
                for c in candidates {
                    let loc_suffix = c
                        .location
                        .as_deref()
                        .map(|l| format!("  ({l})"))
                        .unwrap_or_default();
                    if c.summary.is_empty() {
                        s.push_str(&format!("  {}  {}{loc_suffix}\n", c.kind, c.fqn));
                    } else {
                        s.push_str(&format!(
                            "  {}  {}{loc_suffix}  — {}\n",
                            c.kind, c.fqn, c.summary
                        ));
                    }
                }
                s
            }
        };
        blocks.push(block.trim_end_matches('\n').to_string());
    }
    blocks.join("\n\n---\n\n") + "\n"
}

/// Formats a [`SearchReport`] as compact plain text.
pub fn format_search_text(report: &SearchReport) -> String {
    if report.total == 0 {
        return format!("search: \"{}\" (0 hits)\n", report.query);
    }
    let mut out = format!(
        "search: \"{}\" ({} hits, showing {})\n",
        report.query,
        report.total,
        report.results.len()
    );
    for h in &report.results {
        let origin_tag = if h.origin == "project" {
            "  [project]"
        } else {
            ""
        };
        if h.summary.is_empty() {
            out.push_str(&format!("  {}  {}{origin_tag}\n", h.kind, h.fqn));
        } else {
            out.push_str(&format!(
                "  {}  {}{origin_tag}  — {}\n",
                h.kind, h.fqn, h.summary
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SourceFile, extract_stdlib};

    fn demo_stdlib() -> Stdlib {
        extract_stdlib(
      "library/std",
      &[
        SourceFile::new(
          "library/std/prelude.gob",
          "prelude.gob",
          "//! Prelude.\nuse std::iter::len;\n",
        ),
        SourceFile::new(
          "library/std/iter.gob",
          "iter.gob",
          "//! Iterators.\n\n/// Returns the length of `xs`.\nbuiltin fn len[C](xs: C) -> usize;\n",
        ),
        SourceFile::new(
          "library/std/math.gob",
          "math.gob",
          "//! Math.\n\n/// Archimedes' constant.\nconst PI: f64 = 3.14159;\n",
        ),
        SourceFile::new(
          "library/std/collections/vec.gob",
          "collections/vec.gob",
          "//! Vec.\n\n/// Sets element at `idx`.\n///\n/// # Notes\n/// Uses FBIP in place when `rc == 1`.\n///\n/// # Examples\n/// ```gobln\n/// let xs = [1, 2];\n/// let ys = xs.set(0, 9);\n/// assert_eq(ys[0], 9);\n/// ```\nbuiltin fn set[T](xs: Vec[T], idx: usize, elem: T) -> Vec[T];\n",
        ),
        SourceFile::new(
          "library/std/collections/map.gob",
          "collections/map.gob",
          "//! Map.\n\n/// Inserts a key/value pair.\nbuiltin fn set[K, V](m: Map[K, V], k: K, v: V) -> Map[K, V];\n",
        ),
        SourceFile::new(
          "library/std/traits.gob",
          "traits.gob",
          "//! Traits.\n\n/// String formatting.\n///\n/// # Notes\n/// Exact midpoint ties round-half-to-even.\nbuiltin trait Show {\n  /// Formats `x`.\n  fn show(x: Self) -> String;\n}\n",
        ),
      ],
    )
    .expect("extract demo stdlib")
    }

    #[test]
    fn resolves_fqn_short_mod_ambiguous_trait_prelude_and_type() {
        let s = demo_stdlib();

        // Exact FQN const keeps keyword-free signature
        let r = resolve_queries(&s, &["std::math::PI".into()], false);
        match &r[0].result {
            QueryOutcome::Ok(it) => {
                assert_eq!(it.kind, "const");
                assert_eq!(it.signature, "PI: f64");
                assert_eq!(it.fqn, "std::math::PI");
            }
            other => panic!("expected Ok, got {other:?}"),
        }

        // Short module-qualified match
        let r2 = resolve_queries(&s, &["vec::set".into()], false);
        match &r2[0].result {
            QueryOutcome::Ok(it) => {
                assert_eq!(it.fqn, "std::collections::vec::set");
                assert_eq!(it.dot_call.as_deref(), Some("x.set(idx, elem)"));
                assert_eq!(it.receiver.as_deref(), Some("Vec"));
                assert_eq!(it.examples.len(), 1);
            }
            other => panic!("expected Ok, got {other:?}"),
        }

        // Ambiguous unqualified name
        let r3 = resolve_queries(&s, &["set".into()], false);
        match &r3[0].result {
            QueryOutcome::Ambiguous { candidates } => {
                let fqns: Vec<&str> = candidates.iter().map(|c| c.fqn.as_str()).collect();
                assert_eq!(
                    fqns,
                    vec!["std::collections::map::set", "std::collections::vec::set"]
                );
            }
            other => panic!("expected Ambiguous, got {other:?}"),
        }

        // Prelude wins over unqualified ambiguity
        let r4 = resolve_queries(&s, &["len".into()], false);
        assert!(
            matches!(&r4[0].result, QueryOutcome::Ok(it) if it.fqn == "std::iter::len" && it.prelude)
        );

        // Built-in trait + trait method
        let r5 = resolve_queries(&s, &["Show".into(), "Show::show".into()], false);
        assert!(
            matches!(&r5[0].result, QueryOutcome::Ok(it) if it.kind == "trait" && it.notes.as_deref().is_some_and(|n| n.contains("round-half-to-even")))
        );
        assert!(
            matches!(&r5[1].result, QueryOutcome::Ok(it) if it.kind == "method" && it.fqn == "Show::show")
        );

        // Built-in type
        let r6 = resolve_queries(&s, &["Vec".into()], false);
        assert!(
            matches!(&r6[0].result, QueryOutcome::Ok(it) if it.kind == "type" && it.adl_methods.len() >= 10)
        );
    }

    #[test]
    fn search_prefers_and_matches_and_indexes_notes() {
        let s = demo_stdlib();
        let hit = search_stdlib(&s, "round-half-to-even", 8);
        assert_eq!(hit.results.first().map(|h| h.fqn.as_str()), Some("Show"));

        let empty = search_stdlib(&s, "qqqq_xyzz_wvwv", 8);
        assert_eq!(empty.total, 0);
        assert!(empty.results.is_empty());
    }

    #[test]
    fn dot_call_hint_drops_receiver_and_preserves_remaining_param_names() {
        let h1 = dot_call_hint("reverse", "reverse[T](xs: Vec[T]) -> Vec[T]", "Vec");
        assert_eq!(h1.call, "x.reverse()");
        assert_eq!(h1.receiver, "Vec");

        let h2 = dot_call_hint(
            "sort_by_key",
            "sort_by_key[T, K: Ord](xs: Vec[T], key: fn(T) -> K) -> Vec[T]",
            "Vec",
        );
        assert_eq!(h2.call, "x.sort_by_key(key)");
        assert_eq!(h2.receiver, "Vec");

        let h3 = dot_call_hint(
            "zip_cb",
            "zip_cb[T, U](xs: Vec[T], cb: fn(T, U) -> Result[T, U], n: usize) -> Vec[T]",
            "Vec",
        );
        assert_eq!(h3.call, "x.zip_cb(cb, n)");
        assert_eq!(h3.receiver, "Vec");

        let h4 = dot_call_hint(
            "set",
            "set[T](xs: Vec[T], idx: usize, elem: T) -> Vec[T]",
            "Vec",
        );
        assert_eq!(h4.call, "x.set(idx, elem)");
        assert_eq!(h4.receiver, "Vec");
    }

    fn write_file(path: &std::path::Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dirs");
        }
        std::fs::write(path, content).expect("write file");
    }

    struct TempProject {
        dir: std::path::PathBuf,
    }

    impl TempProject {
        fn new(label: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "gobln_query_unit_{label}_{}_{nanos}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self { dir }
        }

        fn write(&self, rel: &str, content: &str) {
            write_file(&self.dir.join(rel), content);
        }
    }

    impl Drop for TempProject {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn corpus_project_first_resolution_and_project_collisions() {
        use crate::project::{ProjectExtractOptions, extract_project};

        let tmp = TempProject::new("proj_first");
        tmp.write(
      "src/math.gob",
      "//! Project math module.\n\n/// Project `len` shadows prelude `len`.\nfn len(x: i64) -> i64 { x }\n",
    );
        tmp.write(
            "src/a.gob",
            "/// Helper from module a.\nfn dup_helper(x: i64) -> i64 { x }\n",
        );
        tmp.write(
            "src/b.gob",
            "/// Helper from module b.\nfn dup_helper(x: i64) -> i64 { x }\n",
        );

        let proj = extract_project(&tmp.dir, "demo", ProjectExtractOptions::default());
        let corpus = DocCorpus::with_project(demo_stdlib(), proj);

        // Unqualified item `len` resolves to project before prelude.
        let res = resolve_corpus_queries(&corpus, &["len".into()], false);
        match &res[0].result {
            QueryOutcome::Ok(it) => {
                assert_eq!(it.origin, "project");
                assert_eq!(it.fqn, "demo::math::len");
            }
            other => panic!("expected project Ok, got {other:?}"),
        }

        // Short module `math` resolves to project module; `std::math` reaches stdlib.
        let m_res = resolve_corpus_queries(&corpus, &["math".into(), "std::math".into()], false);
        assert!(
            matches!(&m_res[0].result, QueryOutcome::Ok(it) if it.origin == "project" && it.fqn == "demo::math")
        );
        assert!(
            matches!(&m_res[1].result, QueryOutcome::Ok(it) if it.origin == "stdlib" && it.fqn == "std::math")
        );

        // Two project modules defining `dup_helper` return Ambiguous with sorted FQNs and file:line.
        let amb = resolve_corpus_queries(&corpus, &["dup_helper".into()], false);
        match &amb[0].result {
            QueryOutcome::Ambiguous { candidates } => {
                let fqns: Vec<&str> = candidates.iter().map(|c| c.fqn.as_str()).collect();
                assert_eq!(fqns, vec!["demo::a::dup_helper", "demo::b::dup_helper"]);
                assert!(
                    candidates[0]
                        .location
                        .as_deref()
                        .is_some_and(|l| l.starts_with("src/a.gob:"))
                );
                assert!(
                    candidates[1]
                        .location
                        .as_deref()
                        .is_some_and(|l| l.starts_with("src/b.gob:"))
                );
            }
            other => panic!("expected Ambiguous, got {other:?}"),
        }
    }

    #[test]
    fn corpus_duplicate_root_modules_resolve_unique_and_flag_collisions() {
        use crate::project::{ProjectExtractOptions, extract_project};

        let tmp = TempProject::new("dup_root");
        tmp.write(
      "src/lib.gob",
      "/// Only in lib.\nfn lib_only() -> i64 { 1 }\n\n/// Shared name.\nfn shared() -> i64 { 1 }\n",
    );
        tmp.write(
      "src/main.gob",
      "/// Only in main.\nfn main_only() -> i64 { 2 }\n\n/// Shared name.\nfn shared() -> i64 { 2 }\n",
    );

        let proj = extract_project(&tmp.dir, "pkg", ProjectExtractOptions::default());
        assert!(
            proj.warnings
                .iter()
                .any(|w| w.message.contains("duplicate") || w.message.contains("module")),
            "expected duplicate root warning, got {:?}",
            proj.warnings
        );
        let corpus = DocCorpus::with_project(demo_stdlib(), proj);

        let uniq = resolve_corpus_queries(
            &corpus,
            &["pkg::lib_only".into(), "pkg::main_only".into()],
            false,
        );
        assert!(
            matches!(&uniq[0].result, QueryOutcome::Ok(it) if it.location.as_deref().is_some_and(|l| l.starts_with("src/lib.gob:")))
        );
        assert!(
            matches!(&uniq[1].result, QueryOutcome::Ok(it) if it.location.as_deref().is_some_and(|l| l.starts_with("src/main.gob:")))
        );

        let col = resolve_corpus_queries(&corpus, &["pkg::shared".into()], false);
        match &col[0].result {
            QueryOutcome::Ambiguous { candidates } => {
                let locs: Vec<&str> = candidates
                    .iter()
                    .filter_map(|c| c.location.as_deref())
                    .collect();
                assert_eq!(locs.len(), 2);
                assert!(locs[0].starts_with("src/lib.gob:"));
                assert!(locs[1].starts_with("src/main.gob:"));
            }
            other => panic!("expected Ambiguous, got {other:?}"),
        }
    }

    #[test]
    fn search_corpus_tie_breaks_project_first_and_corpus_list_rows_orders_project_first() {
        use crate::project::{ProjectExtractOptions, extract_project};

        let tmp = TempProject::new("search_list");
        tmp.write(
      "src/math.gob",
      "/// Exact PI constant shadow.\nconst PI: f64 = 3.0;\n\nfn undoc_fn(x: i64) -> i64 { x }\n",
    );
        let proj = extract_project(&tmp.dir, "demo", ProjectExtractOptions::default());
        let stdlib = demo_stdlib();
        let corpus = DocCorpus::with_project(stdlib.clone(), proj);

        // Identical name/score: project `demo::math::PI` sorts before stdlib `std::math::PI`.
        let report = search_corpus(&corpus, "PI", 10);
        let pi_hits: Vec<(&str, &str)> = report
            .results
            .iter()
            .filter(|h| h.fqn.ends_with("::PI"))
            .map(|h| (h.origin, h.fqn.as_str()))
            .collect();
        assert_eq!(
            pi_hits,
            vec![("project", "demo::math::PI"), ("stdlib", "std::math::PI")]
        );

        let rows = corpus_list_rows(&corpus);
        let stdlib_rows = list_rows(&stdlib);
        assert_eq!(rows.len(), 2 + stdlib_rows.len());
        assert_eq!(rows[0].origin, "project");
        assert_eq!(rows[1].origin, "project");
        assert_eq!(rows[0].name, "PI");
        assert_eq!(rows[1].name, "undoc_fn");
        assert_eq!(rows[1].summary, "-");
        assert_eq!(&rows[2..], stdlib_rows.as_slice());
    }

    #[test]
    fn full_module_query_includes_effect_ops_and_keeps_list_compact() {
        let (root, files) = crate::load_stdlib_sources(None).expect("load stdlib sources");
        let stdlib = crate::extract_stdlib(&root, &files).expect("extract stdlib");

        let io_full = format_query_text(&resolve_queries(&stdlib, &["std::io".into()], true), true);
        assert!(
            io_full.contains("    fn read_line() -> String"),
            "got:\n{io_full}"
        );
        assert!(
            io_full.contains("    fn read_all() -> String"),
            "got:\n{io_full}"
        );
        assert!(
            io_full.contains("    fn read_to_string(path: Path) -> Result[String, IoError]"),
            "got:\n{io_full}"
        );
        assert!(
            io_full.contains("    fn read_dir(path: Path) -> Result[Vec[DirEntry], IoError]"),
            "got:\n{io_full}"
        );
        assert!(
            io_full.contains("    fn now_ms() -> i64"),
            "got:\n{io_full}"
        );
        assert!(
            io_full.contains("    fn monotonic_ns() -> i64"),
            "got:\n{io_full}"
        );
        assert!(
            io_full.contains("    fn sleep_ms(ms: i64)"),
            "got:\n{io_full}"
        );

        let shell_full = format_query_text(
            &resolve_queries(&stdlib, &["std::shell".into()], true),
            true,
        );
        assert!(
            shell_full.contains(
                "    fn run(program: String, args: Vec[String]) -> Result[CmdOutput, IoError]"
            ),
            "got:\n{shell_full}"
        );
        assert!(
      shell_full.contains("    fn run_with(program: String, args: Vec[String], opts: CmdOptions) -> Result[CmdOutput, IoError]"),
      "got:\n{shell_full}"
    );

        // Non-full module query stays compact without op signatures.
        let io_short =
            format_query_text(&resolve_queries(&stdlib, &["std::io".into()], false), false);
        assert!(!io_short.contains("    fn read_line()"), "got:\n{io_short}");

        // List rows stay strictly 1-line-per-symbol (no expanded effect ops).
        let list_lines = crate::render::render_list(&stdlib);
        assert!(
            list_lines.lines().all(|l| !l.contains("    fn ")),
            "render_list must stay compact 1-line TSV"
        );
    }

    #[test]
    fn option_and_result_queries_include_summaries_all_combinators_and_signatures() {
        let (_, files) = crate::load_stdlib_sources(None).expect("load stdlib");
        let stdlib = crate::extract_stdlib("library/std", &files).expect("extract stdlib");

        let opt_text = format_query_text(&resolve_queries(&stdlib, &["Option".into()], false), false);
        assert!(opt_text.contains("summary: "), "Option missing summary:\n{opt_text}");
        assert!(opt_text.contains("ok_or"), "Option missing ok_or:\n{opt_text}");
        assert!(opt_text.contains("?"), "Option summary should mention `?`:\n{opt_text}");
        for expected in [
            "and_then[T, U](opt: Option[T], f: fn(T) -> Option[U]) -> Option[U]",
            "get_or[T](opt: Option[T], default: T) -> T",
            "get_or_else[T](opt: Option[T], fallback: fn() -> T) -> T",
            "is_none[T](opt: Option[T]) -> bool",
            "is_some[T](opt: Option[T]) -> bool",
            "map[T, U](opt: Option[T], f: fn(T) -> U) -> Option[U]",
            "ok_or[T, E](opt: Option[T], err: E) -> Result[T, E]",
            "or_else[T](opt: Option[T], fallback: fn() -> Option[T]) -> Option[T]",
            "[std::error, prelude]",
            "[std::iter, prelude]",
        ] {
            assert!(
                opt_text.contains(expected),
                "Option output missing `{expected}`:\n{opt_text}"
            );
        }

        let res_text = format_query_text(&resolve_queries(&stdlib, &["Result".into()], false), false);
        assert!(res_text.contains("summary: "), "Result missing summary:\n{res_text}");
        assert!(res_text.contains("or_fail"), "Result missing or_fail:\n{res_text}");
        assert!(res_text.contains("?"), "Result summary should mention `?`:\n{res_text}");
        for expected in [
            "and_then[T, U, E](res: Result[T, E], f: fn(T) -> Result[U, E]) -> Result[U, E]",
            "err[T, E](res: Result[T, E]) -> Option[E]",
            "get_or[T, E](res: Result[T, E], default: T) -> T",
            "get_or_else[T, E](res: Result[T, E], fallback: fn(E) -> T) -> T",
            "is_err[T, E](res: Result[T, E]) -> bool",
            "is_ok[T, E](res: Result[T, E]) -> bool",
            "map[T, U, E](res: Result[T, E], f: fn(T) -> U) -> Result[U, E]",
            "map_err[T, E, F](res: Result[T, E], f: fn(E) -> F) -> Result[T, F]",
            "ok[T, E](res: Result[T, E]) -> Option[T]",
            "or_else[T, E, F](res: Result[T, E], fallback: fn(E) -> Result[T, F]) -> Result[T, F]",
            "or_fail[T, E](res: Result[T, E]) -> T with(Failed[E])",
            "[std::error, prelude]",
            "[std::iter, prelude]",
        ] {
            assert!(
                res_text.contains(expected),
                "Result output missing `{expected}`:\n{res_text}"
            );
        }

        // `--full` mode includes one-line summaries for combinators.
        let opt_full = format_query_text(&resolve_queries(&stdlib, &["Option".into()], true), true);
        assert!(opt_full.contains("summary: "), "Option --full missing summary:\n{opt_full}");
        assert!(opt_full.contains("  — "), "Option --full missing combinator summaries:\n{opt_full}");
        let res_full = format_query_text(&resolve_queries(&stdlib, &["Result".into()], true), true);
        assert!(res_full.contains("summary: "), "Result --full missing summary:\n{res_full}");
        assert!(res_full.contains("  — "), "Result --full missing combinator summaries:\n{res_full}");
    }
}
