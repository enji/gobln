//! Auto-generates `target/web/__client_entry.gob` for TEA client apps that omit
//! manual `gob_mount`, `gob_dispatch`, and `gob_on_rpc` reactor entrypoints.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use gobln_syntax::ast::{EnumDecl, Item, PrimType, Program, TypeDecl, TypeExpr, TypeExprKind};

const MANUAL_ENTRYPOINTS: &[&str] = &["gob_mount", "gob_dispatch", "gob_on_rpc"];

/// Returns `true` if `ast` already defines any manual reactor lifecycle function.
pub fn has_manual_client_entrypoints(ast: &Program) -> bool {
    ast.items
        .iter()
        .any(|it| matches!(it, Item::Fn(f) if MANUAL_ENTRYPOINTS.contains(&f.name.as_str())))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CodecType {
    I64,
    Bool,
    String,
    Vec(Box<CodecType>),
    NamedTuple(String),
    UnitEnum(String),
}

impl CodecType {
    fn key(&self) -> String {
        match self {
            Self::I64 => "i64".to_string(),
            Self::Bool => "bool".to_string(),
            Self::String => "String".to_string(),
            Self::Vec(inner) => format!("vec_{}", inner.key()),
            Self::NamedTuple(name) | Self::UnitEnum(name) => name.clone(),
        }
    }

    fn gob_name(&self) -> String {
        match self {
            Self::I64 => "i64".to_string(),
            Self::Bool => "bool".to_string(),
            Self::String => "String".to_string(),
            Self::Vec(inner) => format!("Vec[{}]", inner.gob_name()),
            Self::NamedTuple(name) | Self::UnitEnum(name) => name.clone(),
        }
    }
}

struct ClientCodecGen<'a> {
    types: BTreeMap<String, &'a TypeDecl>,
    enums: BTreeMap<String, &'a EnumDecl>,
    emitted: BTreeMap<String, String>,
    visiting: BTreeSet<String>,
}

impl<'a> ClientCodecGen<'a> {
    fn new(ast: &'a Program) -> Self {
        let mut types = BTreeMap::new();
        let mut enums = BTreeMap::new();
        for item in &ast.items {
            match item {
                Item::Type(td) => {
                    types.insert(td.name.clone(), td);
                }
                Item::Enum(en) => {
                    enums.insert(en.name.clone(), en);
                }
                _ => {}
            }
        }
        Self {
            types,
            enums,
            emitted: BTreeMap::new(),
            visiting: BTreeSet::new(),
        }
    }

    fn resolve(&self, ty: &TypeExpr) -> Result<CodecType> {
        match &ty.kind {
            TypeExprKind::Prim(PrimType::I64) => Ok(CodecType::I64),
            TypeExprKind::Prim(PrimType::Bool) => Ok(CodecType::Bool),
            TypeExprKind::Prim(PrimType::String) => Ok(CodecType::String),
            TypeExprKind::Named { name, args } => {
                if name == "String" && args.is_empty() {
                    return Ok(CodecType::String);
                }
                if name == "Vec" && args.len() == 1 {
                    return Ok(CodecType::Vec(Box::new(self.resolve(&args[0])?)));
                }
                if args.is_empty() {
                    if self.types.contains_key(name) {
                        return Ok(CodecType::NamedTuple(name.clone()));
                    }
                    if let Some(en) = self.enums.get(name) {
                        if en.variants.iter().any(|v| !v.payloads.is_empty()) {
                            bail!("unsupported type in Model codec generation: {name}");
                        }
                        return Ok(CodecType::UnitEnum(name.clone()));
                    }
                }
                bail!(
                    "unsupported type in Model codec generation: {}",
                    ty.display_raw()
                )
            }
            _ => bail!(
                "unsupported type in Model codec generation: {}",
                ty.display_raw()
            ),
        }
    }

    fn ensure(&mut self, cty: &CodecType) -> Result<String> {
        let key = cty.key();
        if self.emitted.contains_key(&key) {
            return Ok(key);
        }
        if !self.visiting.insert(key.clone()) {
            return Ok(key);
        }
        let gty = cty.gob_name();
        let code = match cty {
            CodecType::I64 => format!(
                "fn __gob_encode_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n  __gob_mp::push_i64(out, v)\n}}\n\nfn __gob_decode_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n  __gob_mp::read_i64(bs, pos)\n}}\n"
            ),
            CodecType::Bool => format!(
                "fn __gob_encode_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n  __gob_mp::push_bool(out, v)\n}}\n\nfn __gob_decode_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n  __gob_mp::read_bool(bs, pos)\n}}\n"
            ),
            CodecType::String => format!(
                "fn __gob_encode_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n  __gob_mp::push_str(out, v)\n}}\n\nfn __gob_decode_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n  __gob_mp::read_str(bs, pos)\n}}\n"
            ),
            CodecType::Vec(inner) => {
                let ik = self.ensure(inner)?;
                let igty = inner.gob_name();
                format!(
                    r#"fn __gob_encode_{key}(out: Vec[u8], vs: {gty}) -> Vec[u8] {{
  let hdr = __gob_mp::push_array_len(out, len(vs));
  vs.fold(hdr, |acc, item| __gob_encode_{ik}(acc, item))
}}

fn __gob_decode_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{
  match __gob_mp::read_array_len(bs, pos) {{
    Err(e) -> Err(e),
    Ok((count, p0)) -> {{
      if count > len(bs) - p0 {{
        Err("array length exceeds remaining bytes")
      }} else {{
        let init_vec: Vec[{igty}] = vec::with_capacity[{igty}](count);
        let init_res: Result[Vec[{igty}], String] = Ok(init_vec);
        let done = (0usize..count).fold((init_res, p0), |st, _i| {{
          let (acc_res, cur) = st;
          match acc_res {{
            Err(e) -> (Err(e), cur),
            Ok(acc) -> match __gob_decode_{ik}(bs, cur) {{
              Err(e) -> (Err(e), cur),
              Ok((item, next_p)) -> (Ok(acc.push(item)), next_p),
            }},
          }}
        }});
        let (res, end_p) = done;
        match res {{
          Err(e) -> Err(e),
          Ok(vs) -> Ok((vs, end_p)),
        }}
      }}
    }},
  }}
}}
"#
                )
            }
            CodecType::NamedTuple(name) => {
                let td = self.types[name];
                let mut fields = Vec::with_capacity(td.fields.len());
                for f in &td.fields {
                    let fty = self.resolve(&f.ty)?;
                    let fk = self.ensure(&fty)?;
                    fields.push((f.name.clone(), fk));
                }
                let n = fields.len();
                let mut enc_body = format!("  let b0 = __gob_mp::push_array_len(out, {n}usize);\n");
                for (i, (fname, fk)) in fields.iter().enumerate() {
                    let next = i + 1;
                    enc_body.push_str(&format!(
                        "  let b{next} = __gob_encode_{fk}(b{i}, v.{fname});\n"
                    ));
                }
                enc_body.push_str(&format!("  b{n}\n"));

                let mut dec_body = format!(
                    "  match __gob_mp::read_array_len(bs, pos) {{\n    Err(e) -> Err(e),\n    Ok((count, p0)) -> {{\n      if count != {n}usize {{\n        Err(\"expected {n}-element {name}\")\n      }} else {{\n"
                );
                let mut indent = "        ".to_string();
                let mut ctor_args = Vec::with_capacity(n);
                for (i, (fname, fk)) in fields.iter().enumerate() {
                    let next = i + 1;
                    dec_body.push_str(&format!("{indent}match __gob_decode_{fk}(bs, p{i}) {{\n"));
                    dec_body.push_str(&format!("{indent}  Err(e) -> Err(e),\n"));
                    dec_body.push_str(&format!("{indent}  Ok((f{i}, p{next})) -> {{\n"));
                    indent.push_str("    ");
                    ctor_args.push(format!("{fname}: f{i}"));
                }
                dec_body.push_str(&format!(
                    "{indent}Ok(({name}({}), p{n}))\n",
                    ctor_args.join(", ")
                ));
                for _ in 0..n {
                    indent.truncate(indent.len() - 4);
                    dec_body.push_str(&format!("{indent}  }},\n{indent}}}\n"));
                }
                dec_body.push_str("      }\n    },\n  }\n");

                format!(
                    "fn __gob_encode_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n{enc_body}}}\n\nfn __gob_decode_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n{dec_body}}}\n"
                )
            }
            CodecType::UnitEnum(name) => {
                let en = self.enums[name];
                let mut enc_arms = String::new();
                let mut dec_arms = String::new();
                for (tag, var) in en.variants.iter().enumerate() {
                    enc_arms.push_str(&format!(
                        "    {name}::{} -> __gob_mp::push_i64(out, {tag}),\n",
                        var.name
                    ));
                    dec_arms.push_str(&format!(
                        "      {tag} -> Ok(({name}::{}, next_p)),\n",
                        var.name
                    ));
                }
                format!(
                    "fn __gob_encode_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n  match v {{\n{enc_arms}  }}\n}}\n\nfn __gob_decode_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n  match __gob_mp::read_i64(bs, pos) {{\n    Err(e) -> Err(e),\n    Ok((tag, next_p)) -> match tag {{\n{dec_arms}      _ -> Err(\"invalid enum tag for {name}\"),\n    }},\n  }}\n}}\n"
                )
            }
        };
        self.visiting.remove(&key);
        self.emitted.insert(key.clone(), code);
        Ok(key)
    }
}

/// Validates the minimal TEA contract and emits complete source for `target/web/__client_entry.gob`.
pub fn generate_client_entry_source(source: &str, ast: &Program) -> Result<String> {
    let has_model = ast
        .items
        .iter()
        .any(|it| matches!(it, Item::Type(td) if td.name == "Model") || matches!(it, Item::Enum(en) if en.name == "Model"));
    if !has_model {
        bail!("client entrypoint missing required `type Model` (or unit-only `enum Model`)");
    }
    for req_fn in ["init", "update", "view"] {
        if !ast
            .items
            .iter()
            .any(|it| matches!(it, Item::Fn(f) if f.name == req_fn))
        {
            bail!("client entrypoint missing required `fn {req_fn}`");
        }
    }
    let has_parse_msg = ast
        .items
        .iter()
        .any(|it| matches!(it, Item::Fn(f) if f.name == "parse_msg"));
    let has_on_rpc = ast
        .items
        .iter()
        .any(|it| matches!(it, Item::Fn(f) if f.name == "on_rpc"));

    let mut codec_gen = ClientCodecGen::new(ast);
    let model_cty = if codec_gen.types.contains_key("Model") {
        CodecType::NamedTuple("Model".to_string())
    } else {
        let en = codec_gen.enums["Model"];
        if en.variants.iter().any(|v| !v.payloads.is_empty()) {
            bail!("unsupported type in Model codec generation: Model");
        }
        CodecType::UnitEnum("Model".to_string())
    };
    let model_key = codec_gen.ensure(&model_cty)?;

    // Keep all `use` statements at the top of the generated file (required by Gobln grammar).
    let mut use_lines = String::new();
    let mut body_lines = String::new();
    let mut in_header = true;
    for line in source.lines() {
        let trimmed = line.trim_start();
        if in_header && (trimmed.is_empty() || trimmed.starts_with("//!") || trimmed.starts_with("//") || trimmed.starts_with("use ")) {
            if !trimmed.starts_with("//!") {
                use_lines.push_str(line);
                use_lines.push('\n');
            }
            if trimmed.starts_with("use ") && !trimmed.contains(';') {
                // Multi-line `use { ... };` stays in header until `;`.
                continue;
            }
        } else if in_header && !trimmed.contains("fn ") && !trimmed.contains("type ") && !trimmed.contains("enum ") && !trimmed.contains("const ") {
            use_lines.push_str(line);
            use_lines.push('\n');
        } else {
            in_header = false;
            body_lines.push_str(line);
            body_lines.push('\n');
        }
    }

    let mut out = String::new();
    out.push_str("// Auto-generated TEA client entry — do not edit.\n");
    out.push_str("use encoding::msgpack as __gob_mp;\n");
    out.push_str("use web::tea as __gob_tea;\n");
    out.push_str(&use_lines);
    out.push('\n');
    out.push_str(&body_lines);
    out.push('\n');
    for code in codec_gen.emitted.values() {
        out.push_str(code);
        out.push('\n');
    }

    out.push_str(&format!(
        r#"fn __gob_decode_model_or_init(state: Vec[u8]) -> Model {{
  match __gob_decode_{model_key}(state, 0usize) {{
    Ok((model, _)) -> model,
    Err(_) -> {{
      let (m0, _) = init();
      m0
    }},
  }}
}}

fn gob_mount() -> Vec[u8] {{
  let (next_model, cmds) = init();
  let state_bytes = __gob_encode_{model_key}(vec::new[u8](), next_model);
  __gob_tea::encode_tea_result(state_bytes, cmds)
}}
"#
    ));

    if has_parse_msg {
        out.push_str(&format!(
            r#"
fn gob_dispatch(state: Vec[u8], ev: Vec[u8]) -> Vec[u8] {{
  let model = __gob_decode_model_or_init(state);
  let (next_model, cmds) = match std::string::from_bytes(ev) {{
    Err(_) -> {{
      let empty_cmds: Vec[__gob_tea::Cmd] = vec::new[__gob_tea::Cmd]();
      (model, empty_cmds)
    }},
    Ok(s) -> match parse_msg(s) {{
      Some(msg) -> update(msg, model),
      None -> {{
        let empty_cmds: Vec[__gob_tea::Cmd] = vec::new[__gob_tea::Cmd]();
        (model, empty_cmds)
      }},
    }},
  }};
  let state_bytes = __gob_encode_{model_key}(vec::new[u8](), next_model);
  __gob_tea::encode_tea_result(state_bytes, cmds)
}}
"#
        ));
    } else {
        out.push_str(&format!(
            r#"
fn gob_dispatch(state: Vec[u8], ev: Vec[u8]) -> Vec[u8] {{
  let _ = ev;
  let model = __gob_decode_model_or_init(state);
  let empty_cmds: Vec[__gob_tea::Cmd] = vec::new[__gob_tea::Cmd]();
  let state_bytes = __gob_encode_{model_key}(vec::new[u8](), model);
  __gob_tea::encode_tea_result(state_bytes, empty_cmds)
}}
"#
        ));
    }

    if has_on_rpc {
        out.push_str(&format!(
            r#"
fn gob_on_rpc(req_id: i32, status: i32, state: Vec[u8], body: Vec[u8]) -> Vec[u8] {{
  let model = __gob_decode_model_or_init(state);
  let (next_model, cmds) = on_rpc(widen[i64](req_id), widen[i64](status), body, model);
  let state_bytes = __gob_encode_{model_key}(vec::new[u8](), next_model);
  __gob_tea::encode_tea_result(state_bytes, cmds)
}}
"#
        ));
    } else {
        out.push_str(&format!(
            r#"
fn gob_on_rpc(req_id: i32, status: i32, state: Vec[u8], body: Vec[u8]) -> Vec[u8] {{
  let _ = req_id;
  let _ = status;
  let _ = body;
  let model = __gob_decode_model_or_init(state);
  let empty_cmds: Vec[__gob_tea::Cmd] = vec::new[__gob_tea::Cmd]();
  let state_bytes = __gob_encode_{model_key}(vec::new[u8](), model);
  __gob_tea::encode_tea_result(state_bytes, empty_cmds)
}}
"#
        ));
    }

    Ok(out)
}
