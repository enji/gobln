//! Canonical signature and Markdown rendering for `gob doc`.

use std::collections::BTreeMap;

use gobln_syntax::ast::{EffectRef, EnumDecl, GenericParam, Param, TraitBound, TypeDecl, TypeExpr, TypeExprKind};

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
      if rendered.len() == 1 { format!("({},)", rendered[0]) } else { format!("({})", rendered.join(", ")) }
    }
    TypeExprKind::Fn { params, ret, effects } => {
      let ps: Vec<_> = params.iter().map(|p| render_type_with(p, subst)).collect();
      // Inside function types the unit return is written explicitly (`fn(T) -> ()`).
      let mut out = format!("fn({}) -> {}", ps.join(", "), render_type_with(ret, subst));
      if !effects.is_empty() {
        let es: Vec<_> = effects.iter().map(|e| render_effect_ref_with(e, subst)).collect();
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
        let bs: Vec<_> = g.bounds.iter().map(|b| render_bound_with(b, &subst)).collect();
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
  let ps: Vec<_> = params.iter().map(|p| format!("{}: {}", p.name, render_type_expr(&p.ty))).collect();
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
  if derives.is_empty() { String::new() } else { format!(" derive({})", derives.join(", ")) }
}

pub(crate) fn render_type_decl(t: &TypeDecl) -> String {
  let fields: Vec<_> = t
    .fields
    .iter()
    .map(|f| {
      let base = format!("{}: {}", f.name, render_type_expr(&f.ty));
      if f.default.is_some() { format!("{base} = ...") } else { base }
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

/// User-facing declaration line (`builtin fn` is shown as `fn`: call sites are identical).
fn display_decl(it: &DocItem) -> String {
  let kw = match it.kind {
    DocItemKind::BuiltinFn => "fn",
    other => other.keyword(),
  };
  format!("{kw} {}", it.signature)
}

/// Escapes characters that would break a Markdown table-free bullet summary (none needed today,
/// but keep summaries on a single line).
fn one_line(s: &str) -> String {
  s.split_whitespace().collect::<Vec<_>>().join(" ")
}

const AI_MD_HEADER: &str = "# Gobln Standard Library Reference\n";

/// Renders the compact AI reference (`doc/ai/stdlib.md`): signatures + first-line summaries,
/// with Prelude items (from `stdlib/prelude.gob`) marked.
pub fn render_ai_markdown(stdlib: &Stdlib) -> String {
  let mut out = String::new();
  out.push_str(AI_MD_HEADER);
  out.push('\n');
  out.push_str(&format!(
    "> Generated by `gob doc` from `{root}/`. Do not edit by hand: update the `///` doc comments in `{root}/*.gob` and run `gob doc`.\n",
    root = stdlib.root
  ));
  out.push_str("> Signatures use canonical form: `[]` generics, `.` paths, no `-> ()` on unit returns, no `with(...)` when pure.\n");
  out.push_str("> Items marked *(prelude)* are in scope in every module without `use`.\n\n");

  // Prelude overview grouped by module, in `stdlib/prelude.gob` order.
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
  out.push_str("Gobln has a closed set of 8 first-order built-in traits (no user-defined `trait` or inherent `impl Type { ... }` blocks). Custom `impl Trait for Type` is allowed on user-defined nominal types in their defining module with pure methods and no duplicate/`derive` conflicts (except `AsPath`, which is built-in only):\n\n");
  out.push_str("- `Eq` — total equality (`==`, `!=`, `Eq.eq`); derivable via `derive(Eq)`.\n");
  out.push_str("- `Ord` — total ordering (`<`, `<=`, `>`, `>=`, `Ord.cmp -> Ordering`, `Ord.max`, `Ord.min`, `Ord.clamp`, requires `Eq`); derivable via `derive(Ord)`.\n");
  out.push_str("- `Hash` — deterministic streaming hashing for `Map[K, V]` / `Set[T]` keys (`Hash.hash_into(x, h) -> Hasher`; 1-arg `Hash.hash(x) -> u64` delegates to `hash_into(x, hasher.new()).finish()`); derivable via `derive(Hash)`.\n");
  out.push_str("- `Show` — string formatting via `to_string(x)` and string interpolation `\"{x}\"`; derivable via `derive(Show)`.\n");
  out.push_str("- `Numeric` — built-in numeric types (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, `BigInt`) or manual `impl` (no `derive`, no defaults; all 8 methods required).\n");
  out.push_str("- `Parse` — strict string parsing via `string.parse[T](s)` or `s.parse[T]()` (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, `bool`, `BigInt`) or manual `impl` (no `derive`).\n");
  out.push_str("- `ParseRadix` — radix string parsing (`2..=36`) via `string.parse_radix[T](s, radix)` or `s.parse_radix[T](radix)` (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `BigInt`) or manual `impl` (no `derive`).\n");
  out.push_str("- `AsPath` — zero-copy path normalization via `AsPath.as_path(p) -> Path` / `p.as_path()`; built-in only for `Path` (identity) and `String` (UTF-8 wrap into `Path`; no `derive`, no manual `impl`).\n");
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
    let summary = it.doc.as_deref().and_then(doc_summary).map(one_line).unwrap_or_default();
    let prelude = if it.prelude { " *(prelude)*" } else { "" };
    let sep = if summary.is_empty() { "" } else { " — " };
    out.push_str(&format!("- `{}`{prelude}{sep}{summary}\n", display_decl(it)));
    for member in &it.members {
      let msummary = member.doc.as_deref().and_then(doc_summary).map(one_line).unwrap_or_default();
      let msep = if msummary.is_empty() { "" } else { " — " };
      out.push_str(&format!("  - `{}.{}`{msep}{msummary}\n", it.name, member.signature));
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
  index.push_str(&format!("> Generated by `gob doc --format md` from `{}/`. Do not edit by hand.\n\n", stdlib.root));
  for m in &stdlib.modules {
    let file_name = format!("{}.md", m.path);
    let summary = m.module_doc.as_deref().and_then(doc_summary).map(one_line).unwrap_or_default();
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
        page.push_str(&format!("### `{}.{}`\n\n", it.name, member.name));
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
