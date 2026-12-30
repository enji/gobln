//! Auto-generates `target/web/__client_entry.gob` for TEA client apps that omit
//! manual `gob_mount`, `gob_dispatch`, and `gob_on_rpc` reactor entrypoints.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, bail};
use gobln_syntax::ast::{EnumDecl, FnDecl, Item, PrimType, Program, TypeDecl, TypeExpr, TypeExprKind};

const MANUAL_ENTRYPOINTS: &[&str] = &["gob_mount", "gob_dispatch", "gob_on_rpc"];

/// Returns `true` if `ast` already defines any manual reactor lifecycle function.
pub fn has_manual_client_entrypoints(ast: &Program) -> bool {
    ast.items
        .iter()
        .any(|it| matches!(it, Item::Fn(f) if MANUAL_ENTRYPOINTS.contains(&f.name.as_str())))
}

/// Parsed server RPC endpoint metadata passed into client entrypoint code generation.
pub struct RpcEndpointAst<'a> {
    pub module: &'a str,
    pub func: &'a str,
    pub ast: &'a Program,
    pub fn_decl: &'a FnDecl,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CodecType {
    I64,
    I32,
    U8,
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
            Self::I32 => "i32".to_string(),
            Self::U8 => "u8".to_string(),
            Self::Bool => "bool".to_string(),
            Self::String => "String".to_string(),
            Self::Vec(inner) => format!("vec_{}", inner.key()),
            Self::NamedTuple(name) | Self::UnitEnum(name) => name.clone(),
        }
    }

    fn gob_name(&self) -> String {
        match self {
            Self::I64 => "i64".to_string(),
            Self::I32 => "i32".to_string(),
            Self::U8 => "u8".to_string(),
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
            TypeExprKind::Prim(PrimType::I32) => Ok(CodecType::I32),
            TypeExprKind::Prim(PrimType::U8) => Ok(CodecType::U8),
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
            CodecType::I32 => format!(
                "fn __gob_encode_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n  __gob_mp::push_i64(out, widen[i64](v))\n}}\n\nfn __gob_decode_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n  __gob_mp::read_i64(bs, pos).and_then(|(v, next_p)| if v < -2147483648 || v > 2147483647 {{ Err(\"i32 out of range\") }} else {{ Ok((v as i32, next_p)) }})\n}}\n"
            ),
            CodecType::U8 => format!(
                "fn __gob_encode_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n  __gob_mp::push_i64(out, widen[i64](v))\n}}\n\nfn __gob_decode_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n  __gob_mp::read_i64(bs, pos).and_then(|(v, next_p)| if v < 0 || v > 255 {{ Err(\"u8 out of range\") }} else {{ Ok((v as u8, next_p)) }})\n}}\n"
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

/// Phase 3 RPC MessagePack type supported by auto-generated client codecs:
/// primitives (`i64`, `i32`, `u8`, `bool`, `String`), non-generic named-tuple `type`s,
/// non-generic non-recursive `enum`s, `Vec[T]`, `Option[T]`, and positional tuples `(T0, T1, ...)`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RpcDecType {
    I64,
    I32,
    U8,
    Bool,
    String,
    Vec(Box<RpcDecType>),
    Option(Box<RpcDecType>),
    Result(Box<RpcDecType>, Box<RpcDecType>),
    Tuple(Vec<RpcDecType>),
    Struct(String),
    Enum(String),
}

impl RpcDecType {
    fn key(&self) -> String {
        match self {
            Self::I64 => "i64".to_string(),
            Self::I32 => "i32".to_string(),
            Self::U8 => "u8".to_string(),
            Self::Bool => "bool".to_string(),
            Self::String => "String".to_string(),
            Self::Vec(inner) => format!("vec_{}", inner.key()),
            Self::Option(inner) => format!("opt_{}", inner.key()),
            Self::Result(ok, err) => format!("res_{}_{}", ok.key(), err.key()),
            Self::Tuple(elems) => {
                let parts: Vec<String> = elems.iter().map(Self::key).collect();
                format!("tup{}_{}", elems.len(), parts.join("_"))
            }
            Self::Struct(name) | Self::Enum(name) => name.clone(),
        }
    }

    fn gob_name(&self) -> String {
        match self {
            Self::I64 => "i64".to_string(),
            Self::I32 => "i32".to_string(),
            Self::U8 => "u8".to_string(),
            Self::Bool => "bool".to_string(),
            Self::String => "String".to_string(),
            Self::Vec(inner) => format!("Vec[{}]", inner.gob_name()),
            Self::Option(inner) => format!("Option[{}]", inner.gob_name()),
            Self::Result(ok, err) => format!("Result[{}, {}]", ok.gob_name(), err.gob_name()),
            Self::Tuple(elems) => {
                let parts: Vec<String> = elems.iter().map(Self::gob_name).collect();
                format!("({})", parts.join(", "))
            }
            Self::Struct(name) | Self::Enum(name) => name.clone(),
        }
    }

    fn to_codec_type(&self) -> Option<CodecType> {
        match self {
            Self::I64 => Some(CodecType::I64),
            Self::I32 => Some(CodecType::I32),
            Self::U8 => Some(CodecType::U8),
            Self::Bool => Some(CodecType::Bool),
            Self::String => Some(CodecType::String),
            Self::Vec(inner) => Some(CodecType::Vec(Box::new(inner.to_codec_type()?))),
            Self::Struct(name) => Some(CodecType::NamedTuple(name.clone())),
            Self::Option(_) | Self::Result(_, _) | Self::Tuple(_) | Self::Enum(_) => None,
        }
    }
}

struct RpcDecoderGen {
    emitted: BTreeMap<String, String>,
    emitted_enc: BTreeMap<String, String>,
    visiting: BTreeSet<String>,
    visiting_enc: BTreeSet<String>,
    wrappers: Vec<String>,
}

impl RpcDecoderGen {
    fn new() -> Self {
        Self {
            emitted: BTreeMap::new(),
            emitted_enc: BTreeMap::new(),
            visiting: BTreeSet::new(),
            visiting_enc: BTreeSet::new(),
            wrappers: Vec::new(),
        }
    }

    fn resolve(
        ty: &TypeExpr,
        route: &str,
        types: &BTreeMap<String, &TypeDecl>,
        enums: &BTreeMap<String, &EnumDecl>,
    ) -> Result<RpcDecType> {
        match &ty.kind {
            TypeExprKind::Prim(PrimType::I64) => Ok(RpcDecType::I64),
            TypeExprKind::Prim(PrimType::I32) => Ok(RpcDecType::I32),
            TypeExprKind::Prim(PrimType::U8) => Ok(RpcDecType::U8),
            TypeExprKind::Prim(PrimType::Bool) => Ok(RpcDecType::Bool),
            TypeExprKind::Prim(PrimType::String) => Ok(RpcDecType::String),
            TypeExprKind::Tuple(elems) => {
                if elems.len() < 2 {
                    bail!(
                        "unsupported tuple arity {} in RPC codec generation (endpoint `{route}`)",
                        elems.len()
                    );
                }
                let mut resolved = Vec::with_capacity(elems.len());
                for elem in elems {
                    resolved.push(Self::resolve(elem, route, types, enums)?);
                }
                Ok(RpcDecType::Tuple(resolved))
            }
            TypeExprKind::Named { name, args } => {
                let short = name.rsplit("::").next().unwrap_or(name.as_str());
                if short == "String" && args.is_empty() {
                    return Ok(RpcDecType::String);
                }
                if short == "Vec" && args.len() == 1 {
                    return Ok(RpcDecType::Vec(Box::new(Self::resolve(
                        &args[0], route, types, enums,
                    )?)));
                }
                if short == "Option" && args.len() == 1 {
                    return Ok(RpcDecType::Option(Box::new(Self::resolve(
                        &args[0], route, types, enums,
                    )?)));
                }
                if short == "Result" && args.len() == 2 {
                    return Ok(RpcDecType::Result(
                        Box::new(Self::resolve(&args[0], route, types, enums)?),
                        Box::new(Self::resolve(&args[1], route, types, enums)?),
                    ));
                }
                if let Some(td) = types.get(short) {
                    if !td.type_params.is_empty() || !args.is_empty() {
                        bail!(
                            "generic type `{}` is not supported in RPC codec generation (endpoint `{route}`)",
                            ty.display_raw()
                        );
                    }
                    return Ok(RpcDecType::Struct(short.to_string()));
                }
                if let Some(en) = enums.get(short) {
                    if !en.type_params.is_empty() || !args.is_empty() {
                        bail!(
                            "generic enum `{}` is not supported in RPC codec generation (endpoint `{route}`)",
                            ty.display_raw()
                        );
                    }
                    return Ok(RpcDecType::Enum(short.to_string()));
                }
                bail!(
                    "unsupported type `{}` in RPC codec generation (endpoint `{route}`)",
                    ty.display_raw()
                )
            }
            _ => bail!(
                "unsupported type `{}` in RPC codec generation (endpoint `{route}`)",
                ty.display_raw()
            ),
        }
    }

    fn ensure_enc(
        &mut self,
        rty: &RpcDecType,
        route: &str,
        types: &BTreeMap<String, &TypeDecl>,
        enums: &BTreeMap<String, &EnumDecl>,
    ) -> Result<String> {
        let key = rty.key();
        if self.emitted_enc.contains_key(&key) {
            return Ok(key);
        }
        if !self.visiting_enc.insert(key.clone()) {
            bail!(
                "cyclic recursive type `{}` is not supported in RPC codec generation (endpoint `{route}`)",
                rty.gob_name()
            );
        }
        let gty = rty.gob_name();
        let code = match rty {
            RpcDecType::I64 => format!(
                "fn _rpc_enc_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n  __gob_mp::push_i64(out, v)\n}}\n"
            ),
            RpcDecType::I32 | RpcDecType::U8 => format!(
                "fn _rpc_enc_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n  __gob_mp::push_i64(out, widen[i64](v))\n}}\n"
            ),
            RpcDecType::Bool => format!(
                "fn _rpc_enc_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n  __gob_mp::push_bool(out, v)\n}}\n"
            ),
            RpcDecType::String => format!(
                "fn _rpc_enc_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n  __gob_mp::push_str(out, v)\n}}\n"
            ),
            RpcDecType::Vec(inner) => {
                let ik = self.ensure_enc(inner, route, types, enums)?;
                format!(
                    "fn _rpc_enc_{key}(out: Vec[u8], vs: {gty}) -> Vec[u8] {{\n  let hdr = __gob_mp::push_array_len(out, len(vs));\n  vs.fold(hdr, |acc, item| _rpc_enc_{ik}(acc, item))\n}}\n"
                )
            }
            RpcDecType::Option(inner) => {
                let ik = self.ensure_enc(inner, route, types, enums)?;
                format!(
                    "fn _rpc_enc_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n  match v {{\n    None -> out.push(0xc0u8),\n    Some(inner) -> _rpc_enc_{ik}(out, inner),\n  }}\n}}\n"
                )
            }
            RpcDecType::Result(ok_ty, err_ty) => {
                let ok_k = self.ensure_enc(ok_ty, route, types, enums)?;
                let err_k = self.ensure_enc(err_ty, route, types, enums)?;
                format!(
                    "fn _rpc_enc_{key}(out: Vec[u8], r: {gty}) -> Vec[u8] {{\n  match r {{\n    Ok(v) -> _rpc_enc_{ok_k}(out.push(0x92u8).push(0x00u8), v),\n    Err(e) -> _rpc_enc_{err_k}(out.push(0x92u8).push(0x01u8), e),\n  }}\n}}\n"
                )
            }
            RpcDecType::Tuple(elems) => {
                let mut elem_keys = Vec::with_capacity(elems.len());
                for elem in elems {
                    elem_keys.push(self.ensure_enc(elem, route, types, enums)?);
                }
                let n = elems.len();
                let bindings: Vec<String> = (0..n).map(|i| format!("e{i}")).collect();
                let mut body = format!(
                    "  let ({}) = v;\n  let b0 = __gob_mp::push_array_len(out, {n}usize);\n",
                    bindings.join(", ")
                );
                for (i, ek) in elem_keys.iter().enumerate() {
                    let next = i + 1;
                    body.push_str(&format!("  let b{next} = _rpc_enc_{ek}(b{i}, e{i});\n"));
                }
                body.push_str(&format!("  b{n}\n"));
                format!("fn _rpc_enc_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n{body}}}\n")
            }
            RpcDecType::Struct(name) => {
                let td = types[name];
                if !td.type_params.is_empty() {
                    bail!(
                        "generic type `{name}` is not supported in RPC codec generation (endpoint `{route}`)"
                    );
                }
                let mut fields = Vec::with_capacity(td.fields.len());
                for f in &td.fields {
                    let fty = Self::resolve(&f.ty, route, types, enums)?;
                    let fk = self.ensure_enc(&fty, route, types, enums)?;
                    fields.push((f.name.clone(), fk));
                }
                let n = fields.len();
                let mut body = format!("  let b0 = __gob_mp::push_array_len(out, {n}usize);\n");
                for (i, (fname, fk)) in fields.iter().enumerate() {
                    let next = i + 1;
                    body.push_str(&format!(
                        "  let b{next} = _rpc_enc_{fk}(b{i}, v.{fname});\n"
                    ));
                }
                body.push_str(&format!("  b{n}\n"));
                format!("fn _rpc_enc_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n{body}}}\n")
            }
            RpcDecType::Enum(name) => {
                let en = enums[name];
                if !en.type_params.is_empty() {
                    bail!(
                        "generic enum `{name}` is not supported in RPC codec generation (endpoint `{route}`)"
                    );
                }
                self.ensure_enc(&RpcDecType::I64, route, types, enums)?;
                let mut arms = String::new();
                for (tag, var) in en.variants.iter().enumerate() {
                    let vname = &var.name;
                    let total_len = 1 + var.payloads.len();
                    if var.payloads.is_empty() {
                        arms.push_str(&format!(
                            "    {name}::{vname} -> {{\n      let b0 = __gob_mp::push_array_len(out, 1usize);\n      _rpc_enc_i64(b0, {tag})\n    }},\n"
                        ));
                    } else {
                        let mut pkeys = Vec::with_capacity(var.payloads.len());
                        for pf in &var.payloads {
                            let pty = Self::resolve(&pf.ty, route, types, enums)?;
                            pkeys.push(self.ensure_enc(&pty, route, types, enums)?);
                        }
                        let pat_vars: Vec<String> =
                            (0..pkeys.len()).map(|i| format!("f{i}")).collect();
                        arms.push_str(&format!(
                            "    {name}::{vname}({}) -> {{\n      let b0 = __gob_mp::push_array_len(out, {total_len}usize);\n      let b1 = _rpc_enc_i64(b0, {tag});\n",
                            pat_vars.join(", ")
                        ));
                        for (i, pk) in pkeys.iter().enumerate() {
                            let prev = i + 1;
                            let next = i + 2;
                            if i + 1 == pkeys.len() {
                                arms.push_str(&format!("      _rpc_enc_{pk}(b{prev}, f{i})\n"));
                            } else {
                                arms.push_str(&format!(
                                    "      let b{next} = _rpc_enc_{pk}(b{prev}, f{i});\n"
                                ));
                            }
                        }
                        arms.push_str("    },\n");
                    }
                }
                format!(
                    "fn _rpc_enc_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n  match v {{\n{arms}  }}\n}}\n"
                )
            }
        };
        self.visiting_enc.remove(&key);
        self.emitted_enc.insert(key.clone(), code);
        Ok(key)
    }

    fn ensure(
        &mut self,
        rty: &RpcDecType,
        route: &str,
        types: &BTreeMap<String, &TypeDecl>,
        enums: &BTreeMap<String, &EnumDecl>,
    ) -> Result<String> {
        let key = rty.key();
        if self.emitted.contains_key(&key) {
            return Ok(key);
        }
        if !self.visiting.insert(key.clone()) {
            bail!(
                "cyclic recursive type `{}` is not supported in RPC codec generation (endpoint `{route}`)",
                rty.gob_name()
            );
        }
        let gty = rty.gob_name();
        let code = match rty {
            RpcDecType::I64 => format!(
                "fn _rpc_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n  __gob_mp::read_i64(bs, pos)\n}}\n"
            ),
            RpcDecType::I32 => format!(
                "fn _rpc_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n  __gob_mp::read_i64(bs, pos).and_then(|(v, next_p)| if v < -2147483648 || v > 2147483647 {{ Err(\"i32 out of range\") }} else {{ Ok((v as i32, next_p)) }})\n}}\n"
            ),
            RpcDecType::U8 => format!(
                "fn _rpc_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n  __gob_mp::read_i64(bs, pos).and_then(|(v, next_p)| if v < 0 || v > 255 {{ Err(\"u8 out of range\") }} else {{ Ok((v as u8, next_p)) }})\n}}\n"
            ),
            RpcDecType::Bool => format!(
                "fn _rpc_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n  __gob_mp::read_bool(bs, pos)\n}}\n"
            ),
            RpcDecType::String => format!(
                "fn _rpc_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n  __gob_mp::read_str(bs, pos)\n}}\n"
            ),
            RpcDecType::Vec(inner) => {
                let ik = self.ensure(inner, route, types, enums)?;
                let igty = inner.gob_name();
                format!(
                    r#"fn _rpc_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{
  __gob_mp::read_array_len(bs, pos)
    .and_then(|(count, p0)| {{
      if count > len(bs) - p0 {{
        Err("array length exceeds remaining bytes")
      }} else {{
        Ok((count, p0))
      }}
    }})
    .and_then(|(count, p0)| {{
      let init: Result[(Vec[{igty}], usize), String] = Ok((vec::with_capacity[{igty}](count), p0));
      (0usize..count).fold(init, |st, _i| {{
        st.and_then(|(acc, cur)| {{
          _rpc_dec_{ik}(bs, cur).map(|(item, next_p)| (acc.push(item), next_p))
        }})
      }})
    }})
}}
"#
                )
            }
            RpcDecType::Option(inner) => {
                let ik = self.ensure(inner, route, types, enums)?;
                self.ensure_enc(rty, route, types, enums)?;
                format!(
                    r#"fn _rpc_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{
  match bs.get(pos) {{
    None -> Err("unexpected EOF while reading Option"),
    Some(b) -> if b == 0xc0u8 {{
      Ok((None, pos + 1usize))
    }} else {{
      _rpc_dec_{ik}(bs, pos).map(|(v, next_p)| (Some(v), next_p))
    }},
  }}
}}
"#
                )
            }
            RpcDecType::Result(ok_ty, err_ty) => {
                self.ensure(&RpcDecType::I64, route, types, enums)?;
                let ok_k = self.ensure(ok_ty, route, types, enums)?;
                let err_k = self.ensure(err_ty, route, types, enums)?;
                format!(
                    r#"fn _rpc_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{
  __gob_mp::read_array_len(bs, pos).and_then(|(n, p0)| {{
    if n != 2usize {{
      Err("expected 2-element Result envelope")
    }} else {{
      _rpc_dec_i64(bs, p0).and_then(|(tag, p1)| {{
        match tag {{
          0 -> _rpc_dec_{ok_k}(bs, p1).map(|(v, p2)| (Ok(v), p2)),
          1 -> _rpc_dec_{err_k}(bs, p1).map(|(e, p2)| (Err(e), p2)),
          _ -> Err("invalid Result tag"),
        }}
      }})
    }}
  }})
}}
"#
                )
            }
            RpcDecType::Tuple(elems) => {
                let mut elem_keys = Vec::with_capacity(elems.len());
                for elem in elems {
                    elem_keys.push(self.ensure(elem, route, types, enums)?);
                }
                self.ensure_enc(rty, route, types, enums)?;
                let n = elem_keys.len();
                let tuple_expr: String = (0..n)
                    .map(|i| format!("e{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let mut chain = format!(
                    "  __gob_mp::read_array_len(bs, pos)\n    .and_then(|(n, p0)| if n != {n}usize {{ Err(\"expected {n}-element tuple\") }} else {{ Ok(p0) }})\n    .and_then(|p0| _rpc_dec_{}(bs, p0))\n",
                    elem_keys[0]
                );
                let mut indent = "      ".to_string();
                chain.push_str("    .and_then(|(e0, p1)| {\n");
                for i in 1..n - 1 {
                    let next = i + 1;
                    chain.push_str(&format!(
                        "{indent}_rpc_dec_{}(bs, p{i}).and_then(|(e{i}, p{next})| {{\n",
                        elem_keys[i]
                    ));
                    indent.push_str("  ");
                }
                let last = n - 1;
                chain.push_str(&format!(
                    "{indent}_rpc_dec_{}(bs, p{last}).map(|(e{last}, p{n})| (({tuple_expr}), p{n}))\n",
                    elem_keys[last]
                ));
                for _ in 1..n - 1 {
                    indent.truncate(indent.len() - 2);
                    chain.push_str(&format!("{indent}}})\n"));
                }
                chain.push_str("    })\n");
                format!(
                    "fn _rpc_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n{chain}}}\n"
                )
            }
            RpcDecType::Struct(name) => {
                let td = types[name];
                if !td.type_params.is_empty() {
                    bail!(
                        "generic type `{name}` is not supported in RPC codec generation (endpoint `{route}`)"
                    );
                }
                let mut fields = Vec::with_capacity(td.fields.len());
                for f in &td.fields {
                    let fty = Self::resolve(&f.ty, route, types, enums)?;
                    let fk = self.ensure(&fty, route, types, enums)?;
                    fields.push((f.name.clone(), fk));
                }
                let n = fields.len();
                let body = if n == 0 {
                    format!(
                        "  __gob_mp::read_array_len(bs, pos)\n    .and_then(|(n, p0)| if n != 0usize {{ Err(\"expected 0-element {name}\") }} else {{ Ok(({name}(), p0)) }})\n"
                    )
                } else if n == 1 {
                    let (fname, fk) = &fields[0];
                    format!(
                        "  __gob_mp::read_array_len(bs, pos)\n    .and_then(|(n, p0)| if n != 1usize {{ Err(\"expected 1-element {name}\") }} else {{ Ok(p0) }})\n    .and_then(|p0| _rpc_dec_{fk}(bs, p0))\n    .map(|(f0, p1)| ({name}({fname}: f0), p1))\n"
                    )
                } else {
                    let ctor_args: Vec<String> = fields
                        .iter()
                        .enumerate()
                        .map(|(i, (fname, _))| format!("{fname}: f{i}"))
                        .collect();
                    let mut chain = format!(
                        "  __gob_mp::read_array_len(bs, pos)\n    .and_then(|(n, p0)| if n != {n}usize {{ Err(\"expected {n}-element {name}\") }} else {{ Ok(p0) }})\n    .and_then(|p0| _rpc_dec_{}(bs, p0))\n",
                        fields[0].1
                    );
                    let mut indent = "      ".to_string();
                    chain.push_str("    .and_then(|(f0, p1)| {\n");
                    for i in 1..n - 1 {
                        let next = i + 1;
                        chain.push_str(&format!(
                            "{indent}_rpc_dec_{}(bs, p{i}).and_then(|(f{i}, p{next})| {{\n",
                            fields[i].1
                        ));
                        indent.push_str("  ");
                    }
                    let last = n - 1;
                    chain.push_str(&format!(
                        "{indent}_rpc_dec_{}(bs, p{last}).map(|(f{last}, p{n})| ({name}({}), p{n}))\n",
                        fields[last].1,
                        ctor_args.join(", ")
                    ));
                    for _ in 1..n - 1 {
                        indent.truncate(indent.len() - 2);
                        chain.push_str(&format!("{indent}}})\n"));
                    }
                    chain.push_str("    })\n");
                    chain
                };
                format!(
                    "fn _rpc_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n{body}}}\n"
                )
            }
            RpcDecType::Enum(name) => {
                let en = enums[name];
                if !en.type_params.is_empty() {
                    bail!(
                        "generic enum `{name}` is not supported in RPC codec generation (endpoint `{route}`)"
                    );
                }
                self.ensure(&RpcDecType::I64, route, types, enums)?;
                let mut arms = String::new();
                for (tag, var) in en.variants.iter().enumerate() {
                    let vname = &var.name;
                    let total_len = 1 + var.payloads.len();
                    if var.payloads.is_empty() {
                        arms.push_str(&format!(
                            "          {tag} -> if n != 1usize {{ Err(\"expected 1-element {name}::{vname}\") }} else {{ Ok(({name}::{vname}, p1)) }},\n"
                        ));
                    } else {
                        let mut pinfo = Vec::with_capacity(var.payloads.len());
                        for pf in &var.payloads {
                            let pty = Self::resolve(&pf.ty, route, types, enums)?;
                            let pk = self.ensure(&pty, route, types, enums)?;
                            pinfo.push((pf.name.clone(), pk));
                        }
                        let ctor_args: Vec<String> = pinfo
                            .iter()
                            .enumerate()
                            .map(|(i, (opt_n, _))| match opt_n {
                                Some(fn_name) => format!("{fn_name}: f{i}"),
                                None => format!("f{i}"),
                            })
                            .collect();
                        let arm_body = if pinfo.len() == 1 {
                            format!(
                                "_rpc_dec_{}(bs, p1).map(|(f0, p2)| ({name}::{vname}({}), p2))",
                                pinfo[0].1,
                                ctor_args.join(", ")
                            )
                        } else {
                            let mut chain = String::new();
                            for (i, (_, pk)) in pinfo.iter().enumerate() {
                                let prev = i + 1;
                                let next = i + 2;
                                if i + 1 == pinfo.len() {
                                    chain.push_str(&format!(
                                        "_rpc_dec_{pk}(bs, p{prev}).map(|(f{i}, p{next})| ({name}::{vname}({}), p{next}))",
                                        ctor_args.join(", ")
                                    ));
                                } else {
                                    chain.push_str(&format!(
                                        "_rpc_dec_{pk}(bs, p{prev}).and_then(|(f{i}, p{next})| "
                                    ));
                                }
                            }
                            for _ in 0..pinfo.len() - 1 {
                                chain.push(')');
                            }
                            chain
                        };
                        arms.push_str(&format!(
                            "          {tag} -> if n != {total_len}usize {{\n            Err(\"expected {total_len}-element {name}::{vname}\")\n          }} else {{\n            {arm_body}\n          }},\n"
                        ));
                    }
                }
                self.ensure_enc(rty, route, types, enums)?;
                format!(
                    r#"fn _rpc_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{
  __gob_mp::read_array_len(bs, pos).and_then(|(n, p0)| {{
    if n < 1usize {{
      Err("expected tagged enum array for {name}")
    }} else {{
      _rpc_dec_i64(bs, p0).and_then(|(tag, p1)| {{
        match tag {{
{arms}          _ -> Err("unknown {name} enum tag"),
        }}
      }})
    }}
  }})
}}
"#
                )
            }
        };
        self.visiting.remove(&key);
        self.emitted.insert(key.clone(), code);
        Ok(key)
    }

    fn emit_endpoint(
        &mut self,
        ep: &RpcEndpointAst<'_>,
        codec_gen: &mut ClientCodecGen<'_>,
    ) -> Result<()> {
        let route = format!("{}/{}", ep.module, ep.func);
        let mut types: BTreeMap<String, &TypeDecl> = BTreeMap::new();
        let mut enums: BTreeMap<String, &EnumDecl> = BTreeMap::new();
        for item in &ep.ast.items {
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

        let ret_ty = Self::resolve(&ep.fn_decl.ret_type, &route, &types, &enums)?;
        let failed_err_ty = ep.fn_decl.effects.iter().find_map(|eff| {
            let short = eff.name.rsplit("::").next().unwrap_or(eff.name.as_str());
            if short == "Failed" && eff.args.len() == 1 {
                Some(&eff.args[0])
            } else {
                None
            }
        });
        let result_pair: Option<(RpcDecType, RpcDecType)> = match (&ret_ty, failed_err_ty) {
            (RpcDecType::Result(ok_ty, err_ty), None) => {
                Some(((**ok_ty).clone(), (**err_ty).clone()))
            }
            (ok_ty, Some(err_expr)) => {
                let err_ty = Self::resolve(err_expr, &route, &types, &enums)?;
                Some((ok_ty.clone(), err_ty))
            }
            _ => None,
        };
        if let Some((ok_ty, err_ty)) = result_pair {
            let ok_key = self.ensure(&ok_ty, &route, &types, &enums)?;
            let err_key = self.ensure(&err_ty, &route, &types, &enums)?;
            self.ensure(&RpcDecType::I64, &route, &types, &enums)?;
            self.ensure(&RpcDecType::String, &route, &types, &enums)?;
            let ok_gty = ok_ty.gob_name();
            let err_gty = err_ty.gob_name();
            self.wrappers.push(format!(
                r#"fn _rpc_dec_resp_{}_{}(bytes: Vec[u8]) -> Result[Result[{ok_gty}, {err_gty}], String] {{
  if len(bytes) < 3usize || bytes[0] != 0x92u8 {{
    Err("expected 2-element RPC response envelope")
  }} else {{
    _rpc_dec_i64(bytes, 1usize).and_then(|(tag, p1)| {{
      match tag {{
        0 -> _rpc_dec_{ok_key}(bytes, p1).and_then(|(v, p2)| if p2 != len(bytes) {{ Err("trailing bytes in RPC response") }} else {{ Ok(Ok(v)) }}),
        1 -> _rpc_dec_{err_key}(bytes, p1).and_then(|(e, p2)| if p2 != len(bytes) {{ Err("trailing bytes in RPC response") }} else {{ Ok(Err(e)) }}),
        2 -> _rpc_dec_String(bytes, p1).and_then(|(msg, p2)| if p2 != len(bytes) {{ Err("trailing bytes in RPC response") }} else {{ Err(msg) }}),
        _ -> Err("unexpected RPC envelope tag"),
      }}
    }})
  }}
}}
"#,
                ep.module, ep.func
            ));
        } else {
            let ret_key = self.ensure(&ret_ty, &route, &types, &enums)?;
            let ret_gty = ret_ty.gob_name();
            self.wrappers.push(format!(
                "fn _rpc_dec_resp_{}_{}(bytes: Vec[u8]) -> Result[{ret_gty}, String] {{\n  __gob_rpc::decode_response(bytes, |bs: Vec[u8], pos: usize| _rpc_dec_{ret_key}(bs, pos))\n}}\n",
                ep.module, ep.func
            ));
        }

        // Emit positional MessagePack argument encoder when all parameter types are supported.
        let mut param_sigs = Vec::with_capacity(ep.fn_decl.params.len());
        let mut param_calls = Vec::with_capacity(ep.fn_decl.params.len());
        let mut enc_ok = true;
        for (idx, p) in ep.fn_decl.params.iter().enumerate() {
            let Ok(pty) = Self::resolve(&p.ty, &route, &types, &enums) else {
                enc_ok = false;
                break;
            };
            if let Some(cty) = pty.to_codec_type() {
                if let CodecType::NamedTuple(ref sname) = cty
                    && !codec_gen.types.contains_key(sname)
                {
                    enc_ok = false;
                    break;
                }
                let Ok(pk) = codec_gen.ensure(&cty) else {
                    enc_ok = false;
                    break;
                };
                param_calls.push((idx, format!("__gob_encode_{pk}")));
            } else {
                let Ok(pk) = self.ensure_enc(&pty, &route, &types, &enums) else {
                    enc_ok = false;
                    break;
                };
                param_calls.push((idx, format!("_rpc_enc_{pk}")));
            }
            param_sigs.push(format!("p{idx}: {}", pty.gob_name()));
        }
        if enc_ok {
            let n = param_calls.len();
            let mut enc_body = format!("  let b0 = __gob_mp::push_array_len(vec::new[u8](), {n}usize);\n");
            for (idx, enc_fn) in param_calls {
                let next = idx + 1;
                enc_body.push_str(&format!("  let b{next} = {enc_fn}(b{idx}, p{idx});\n"));
            }
            enc_body.push_str(&format!("  b{n}\n"));
            self.wrappers.push(format!(
                "fn _rpc_enc_{}_{}({}) -> Vec[u8] {{\n{enc_body}}}\n",
                ep.module,
                ep.func,
                param_sigs.join(", ")
            ));
        }
        Ok(())
    }
}

/// Validates the minimal TEA contract and emits complete source for `target/web/__client_entry.gob`.
pub fn generate_client_entry_source(
    source: &str,
    ast: &Program,
    rpc_endpoints: &[RpcEndpointAst<'_>],
) -> Result<String> {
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

    let mut rpc_dec_gen = RpcDecoderGen::new();
    for ep in rpc_endpoints {
        rpc_dec_gen.emit_endpoint(ep, &mut codec_gen)?;
    }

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
    if !rpc_endpoints.is_empty() {
        out.push_str("// Generated RPC helpers:\n");
        out.push_str("//   _rpc_dec_<Type>(bs, pos) -> Result[(<Type>, usize), String]\n");
        out.push_str("//   _rpc_dec_vec_<Elem>(bs, pos) -> Result[(Vec[<Elem>], usize), String]\n");
        out.push_str("//   _rpc_dec_opt_<Elem>(bs, pos) -> Result[(Option[<Elem>], usize), String]\n");
        out.push_str("//   _rpc_dec_tup<N>_<T0>_...(bs, pos) -> Result[((<T0>, ...), usize), String]\n");
        out.push_str("//   _rpc_enc_opt_<Elem>(out, v) -> Vec[u8]\n");
        out.push_str("//   _rpc_enc_tup<N>_<T0>_...(out, v) -> Vec[u8]\n");
        out.push_str("//   _rpc_dec_resp_<mod>_<fn>(bytes) -> Result[<Ret>, String]\n");
        out.push_str("//   _rpc_enc_<mod>_<fn>(args...) -> Vec[u8]\n");
    }
    out.push_str("use encoding::msgpack as __gob_mp;\n");
    if !rpc_endpoints.is_empty() {
        out.push_str("use web::rpc as __gob_rpc;\n");
    }
    out.push_str("use web::tea as __gob_tea;\n");
    out.push_str(&use_lines);
    out.push('\n');
    out.push_str(&body_lines);
    out.push('\n');
    for code in codec_gen.emitted.values() {
        out.push_str(code);
        out.push('\n');
    }
    for code in rpc_dec_gen.emitted.values() {
        out.push_str(code);
        out.push('\n');
    }
    for code in rpc_dec_gen.emitted_enc.values() {
        out.push_str(code);
        out.push('\n');
    }
    for code in &rpc_dec_gen.wrappers {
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

#[cfg(test)]
mod tests {
    use super::*;
    use gobln_syntax::parse_source;

    fn sample_client() -> (&'static str, Program) {
        let src = r#"
use web::tea::Cmd;

type Todo = (id: i64, title: String, done: bool);
type Model = (todos: Vec[Todo]);

fn init() -> (Model, Vec[Cmd]) {
  let empty: Vec[Todo] = vec::new[Todo]();
  let cmds: Vec[Cmd] = vec::new[Cmd]();
  (Model(todos: empty), cmds)
}

fn update(_msg: String, m: Model) -> (Model, Vec[Cmd]) {
  let cmds: Vec[Cmd] = vec::new[Cmd]();
  (m, cmds)
}

fn view(_m: Model) -> String {
  ""
}
"#;
        let ast = parse_source("client.gob", src).expect("parse client");
        (src, ast)
    }

    #[test]
    fn generates_decoders_for_primitives_named_tuple_and_vec() {
        let (client_src, client_ast) = sample_client();
        let server_src = r#"
type Todo = (id: i64, title: String, done: bool);

fn list(todos: Vec[Todo]) -> Vec[Todo] {
  todos
}

fn count_u8(x: i32) -> u8 {
  let _ = x;
  1u8
}
"#;
        let server_ast = parse_source("todos.gob", server_src).expect("parse server");
        let list_fn = server_ast
            .items
            .iter()
            .find_map(|it| match it {
                Item::Fn(f) if f.name == "list" => Some(f),
                _ => None,
            })
            .expect("list fn");
        let count_fn = server_ast
            .items
            .iter()
            .find_map(|it| match it {
                Item::Fn(f) if f.name == "count_u8" => Some(f),
                _ => None,
            })
            .expect("count_u8 fn");
        let endpoints = [
            RpcEndpointAst {
                module: "todos",
                func: "list",
                ast: &server_ast,
                fn_decl: list_fn,
            },
            RpcEndpointAst {
                module: "todos",
                func: "count_u8",
                ast: &server_ast,
                fn_decl: count_fn,
            },
        ];

        let out = generate_client_entry_source(client_src, &client_ast, &endpoints)
            .expect("generate client entry");
        assert!(out.contains("use web::rpc as __gob_rpc;"), "{out}");
        assert!(
            out.contains("fn _rpc_dec_Todo(bs: Vec[u8], pos: usize) -> Result[(Todo, usize), String]"),
            "{out}"
        );
        assert!(
            out.contains("Err(\"expected 3-element Todo\")"),
            "{out}"
        );
        assert!(
            out.contains("fn _rpc_dec_vec_Todo(bs: Vec[u8], pos: usize) -> Result[(Vec[Todo], usize), String]"),
            "{out}"
        );
        assert!(
            out.contains("fn _rpc_dec_resp_todos_list(bytes: Vec[u8]) -> Result[Vec[Todo], String]"),
            "{out}"
        );
        assert!(
            out.contains("fn _rpc_enc_todos_list(p0: Vec[Todo]) -> Vec[u8]"),
            "{out}"
        );
        assert!(
            out.contains("fn _rpc_dec_u8(bs: Vec[u8], pos: usize) -> Result[(u8, usize), String]"),
            "{out}"
        );
        assert!(
            out.contains("fn _rpc_enc_todos_count_u8(p0: i32) -> Vec[u8]"),
            "{out}"
        );
    }

    #[test]
    fn rejects_generic_cyclic_and_unsupported_rpc_types() {
        let (client_src, client_ast) = sample_client();

        // Generic type
        let gen_src = r#"
type Wrap[T] = (val: T);
fn get() -> Wrap[i64] { Wrap(val: 1) }
"#;
        let gen_ast = parse_source("gen.gob", gen_src).expect("parse gen");
        let gen_fn = gen_ast
            .items
            .iter()
            .find_map(|it| match it {
                Item::Fn(f) if f.name == "get" => Some(f),
                _ => None,
            })
            .unwrap();
        let err = generate_client_entry_source(
            client_src,
            &client_ast,
            &[RpcEndpointAst {
                module: "gen",
                func: "get",
                ast: &gen_ast,
                fn_decl: gen_fn,
            }],
        )
        .expect_err("generic type must fail")
        .to_string();
        assert!(err.contains("Wrap") && err.contains("gen/get"), "{err}");

        // Cyclic recursive type
        let cyc_src = r#"
type Node = (val: i64, next: Vec[Node]);
fn tree() -> Node { Node(val: 1, next: vec::new[Node]()) }
"#;
        let cyc_ast = parse_source("cyc.gob", cyc_src).expect("parse cyc");
        let cyc_fn = cyc_ast
            .items
            .iter()
            .find_map(|it| match it {
                Item::Fn(f) if f.name == "tree" => Some(f),
                _ => None,
            })
            .unwrap();
        let err = generate_client_entry_source(
            client_src,
            &client_ast,
            &[RpcEndpointAst {
                module: "cyc",
                func: "tree",
                ast: &cyc_ast,
                fn_decl: cyc_fn,
            }],
        )
        .expect_err("cyclic type must fail")
        .to_string();
        assert!(err.contains("cyclic") && err.contains("Node") && err.contains("cyc/tree"), "{err}");

        // Typed Result[T, String] RPC responses are now supported (3-tag envelope).
        let res_src = r#"
fn maybe() -> Result[i64, String] { Err("nope") }
"#;
        let res_ast = parse_source("res.gob", res_src).expect("parse res");
        let res_fn = res_ast
            .items
            .iter()
            .find_map(|it| match it {
                Item::Fn(f) if f.name == "maybe" => Some(f),
                _ => None,
            })
            .unwrap();
        let res_out = generate_client_entry_source(
            client_src,
            &client_ast,
            &[RpcEndpointAst {
                module: "res",
                func: "maybe",
                ast: &res_ast,
                fn_decl: res_fn,
            }],
        )
        .expect("Result[i64, String] RPC response should succeed");
        assert!(
            res_out.contains("fn _rpc_dec_resp_res_maybe(bytes: Vec[u8]) -> Result[Result[i64, String], String]"),
            "{res_out}"
        );
        assert!(res_out.contains("Ok(Ok(v))") && res_out.contains("Ok(Err(e))"), "{res_out}");

        // Unsupported type (Map)
        let map_src = r#"
fn bad_map() -> Map[String, i64] { map::new[String, i64]() }
"#;
        let map_ast = parse_source("map.gob", map_src).expect("parse map");
        let map_fn = map_ast
            .items
            .iter()
            .find_map(|it| match it {
                Item::Fn(f) if f.name == "bad_map" => Some(f),
                _ => None,
            })
            .unwrap();
        let err = generate_client_entry_source(
            client_src,
            &client_ast,
            &[RpcEndpointAst {
                module: "m",
                func: "bad_map",
                ast: &map_ast,
                fn_decl: map_fn,
            }],
        )
        .expect_err("Map must fail")
        .to_string();
        assert!(err.contains("Map[String, i64]") && err.contains("m/bad_map"), "{err}");
    }

    #[test]
    fn generates_option_and_tuple_codecs_with_nesting_and_dedup() {
        let (client_src, client_ast) = sample_client();
        let server_src = r#"
type Todo = (id: i64, title: String, done: bool);

fn find_todo(id: i64) -> Option[Todo] {
  let _ = id;
  None
}

fn find_id(s: String) -> Option[i64] {
  let _ = s;
  None
}

fn find_name(id: i64) -> Option[String] {
  let _ = id;
  None
}

fn pair_info(p: (i64, String)) -> (i64, String) {
  p
}

fn nested_one() -> Option[(i64, Vec[Todo])] {
  None
}

fn nested_dup() -> Option[(i64, Vec[Todo])] {
  None
}

fn opt_strings() -> Vec[Option[String]] {
  vec::new[Option[String]]()
}
"#;
        let server_ast = parse_source("srv.gob", server_src).expect("parse server");
        let endpoints: Vec<RpcEndpointAst<'_>> = server_ast
            .items
            .iter()
            .filter_map(|it| match it {
                Item::Fn(f) => Some(RpcEndpointAst {
                    module: "srv",
                    func: &f.name,
                    ast: &server_ast,
                    fn_decl: f,
                }),
                _ => None,
            })
            .collect();

        let out = generate_client_entry_source(client_src, &client_ast, &endpoints)
            .expect("generate Phase 2 client entry");

        // Option decoders & encoders use bs.get(pos) and 0xc0u8 (no bs[pos]).
        assert!(
            out.contains("fn _rpc_dec_opt_i64(bs: Vec[u8], pos: usize) -> Result[(Option[i64], usize), String]"),
            "{out}"
        );
        assert!(
            out.contains("fn _rpc_enc_opt_i64(out: Vec[u8], v: Option[i64]) -> Vec[u8]"),
            "{out}"
        );
        assert!(
            out.contains("fn _rpc_dec_opt_String(bs: Vec[u8], pos: usize) -> Result[(Option[String], usize), String]"),
            "{out}"
        );
        assert!(
            out.contains("fn _rpc_dec_opt_Todo(bs: Vec[u8], pos: usize) -> Result[(Option[Todo], usize), String]"),
            "{out}"
        );
        assert!(out.contains("match bs.get(pos)"), "{out}");
        assert!(out.contains("0xc0u8"), "{out}");
        assert!(!out.contains("bs[pos]"), "Option decoder must not use bs[pos]:\n{out}");

        // Tuple and nested codecs.
        assert!(
            out.contains("fn _rpc_dec_tup2_i64_String(bs: Vec[u8], pos: usize) -> Result[((i64, String), usize), String]"),
            "{out}"
        );
        assert!(
            out.contains("fn _rpc_enc_tup2_i64_String(out: Vec[u8], v: (i64, String)) -> Vec[u8]"),
            "{out}"
        );
        assert!(
            out.contains("Err(\"expected 2-element tuple\")"),
            "{out}"
        );
        assert!(
            out.contains("fn _rpc_dec_opt_tup2_i64_vec_Todo(bs: Vec[u8], pos: usize) -> Result[(Option[(i64, Vec[Todo])], usize), String]"),
            "{out}"
        );
        assert!(
            out.contains("fn _rpc_enc_opt_tup2_i64_vec_Todo(out: Vec[u8], v: Option[(i64, Vec[Todo])]) -> Vec[u8]"),
            "{out}"
        );
        assert!(
            out.contains("fn _rpc_dec_vec_opt_String(bs: Vec[u8], pos: usize) -> Result[(Vec[Option[String]], usize), String]"),
            "{out}"
        );

        // Deduplicated across multiple endpoints.
        assert_eq!(
            out.matches("fn _rpc_dec_opt_tup2_i64_vec_Todo(").count(),
            1,
            "duplicate decoder emitted:\n{out}"
        );
        assert_eq!(
            out.matches("fn _rpc_enc_opt_tup2_i64_vec_Todo(").count(),
            1,
            "duplicate encoder emitted:\n{out}"
        );

        // Generated code must parse AND typecheck cleanly through gobln-syntax + gobln-typeck.
        let gen_ast = parse_source("__client_entry.gob", &out).expect("generated code parses");
        gobln_typeck::check_program("__client_entry.gob", &out, &gen_ast)
            .expect("generated code typechecks");
    }

    #[test]
    fn generates_enum_codecs_with_all_variant_kinds_nesting_and_dedup() {
        let client_src = r#"
use web::tea::Cmd;

enum Filter {
  All,
  ById(i64),
  Range(i64, i64),
  Named(code: i64, label: String),
}
type Model = (filter: i64);

fn init() -> (Model, Vec[Cmd]) {
  let cmds: Vec[Cmd] = vec::new[Cmd]();
  (Model(filter: 0), cmds)
}

fn update(_msg: String, m: Model) -> (Model, Vec[Cmd]) {
  let cmds: Vec[Cmd] = vec::new[Cmd]();
  (m, cmds)
}

fn view(_m: Model) -> String {
  ""
}
"#;
        let client_ast = parse_source("client.gob", client_src).expect("parse client");
        let server_src = r#"
enum Filter {
  All,
  ById(i64),
  Range(i64, i64),
  Named(code: i64, label: String),
}

fn one(f: Filter) -> Filter {
  f
}

fn list() -> Vec[Filter] {
  vec::new[Filter]()
}

fn maybe() -> Option[Filter] {
  None
}

fn tagged() -> (i64, Filter) {
  (0, Filter::All)
}
"#;
        let server_ast = parse_source("srv.gob", server_src).expect("parse server");
        let endpoints: Vec<RpcEndpointAst<'_>> = server_ast
            .items
            .iter()
            .filter_map(|it| match it {
                Item::Fn(f) => Some(RpcEndpointAst {
                    module: "srv",
                    func: &f.name,
                    ast: &server_ast,
                    fn_decl: f,
                }),
                _ => None,
            })
            .collect();

        let out = generate_client_entry_source(client_src, &client_ast, &endpoints)
            .expect("generate Phase 3 client entry");

        assert!(
            out.contains("fn _rpc_dec_Filter(bs: Vec[u8], pos: usize) -> Result[(Filter, usize), String]"),
            "{out}"
        );
        assert!(
            out.contains("fn _rpc_enc_Filter(out: Vec[u8], v: Filter) -> Vec[u8]"),
            "{out}"
        );
        assert!(out.contains("Err(\"expected tagged enum array for Filter\")"), "{out}");
        assert!(out.contains("Err(\"expected 1-element Filter::All\")"), "{out}");
        assert!(out.contains("Err(\"expected 2-element Filter::ById\")"), "{out}");
        assert!(out.contains("Err(\"expected 3-element Filter::Range\")"), "{out}");
        assert!(out.contains("Err(\"expected 3-element Filter::Named\")"), "{out}");
        assert!(out.contains("Filter::Named(code: f0, label: f1)"), "{out}");
        assert!(out.contains("Err(\"unknown Filter enum tag\")"), "{out}");
        assert!(out.contains("fn _rpc_dec_vec_Filter("), "{out}");
        assert!(out.contains("fn _rpc_dec_opt_Filter("), "{out}");
        assert!(out.contains("fn _rpc_dec_tup2_i64_Filter("), "{out}");
        assert_eq!(out.matches("fn _rpc_dec_Filter(").count(), 1, "{out}");
        assert_eq!(out.matches("fn _rpc_enc_Filter(").count(), 1, "{out}");

        // Generated code must parse AND typecheck cleanly through gobln-syntax + gobln-typeck.
        let gen_ast = parse_source("__client_entry.gob", &out).expect("generated code parses");
        gobln_typeck::check_program("__client_entry.gob", &out, &gen_ast)
            .expect("generated enum code typechecks");
    }

    #[test]
    fn rejects_generic_direct_recursive_and_mutually_recursive_enums() {
        let (client_src, client_ast) = sample_client();

        // Generic enum (non-Option)
        let gen_src = r#"
enum Boxed[T] {
  Val(T),
}
fn get() -> Boxed[i64] { Boxed::Val(1) }
"#;
        let gen_ast = parse_source("gen_en.gob", gen_src).expect("parse gen enum");
        let gen_fn = gen_ast
            .items
            .iter()
            .find_map(|it| match it {
                Item::Fn(f) if f.name == "get" => Some(f),
                _ => None,
            })
            .unwrap();
        let err = generate_client_entry_source(
            client_src,
            &client_ast,
            &[RpcEndpointAst {
                module: "gen_en",
                func: "get",
                ast: &gen_ast,
                fn_decl: gen_fn,
            }],
        )
        .expect_err("generic enum must fail")
        .to_string();
        assert!(err.contains("Boxed") && err.contains("gen_en/get"), "{err}");

        // Direct recursive enum
        let rec_src = r#"
enum Expr {
  Lit(i64),
  List(Vec[Expr]),
}
fn eval() -> Expr { Expr::Lit(1) }
"#;
        let rec_ast = parse_source("rec_en.gob", rec_src).expect("parse rec enum");
        let rec_fn = rec_ast
            .items
            .iter()
            .find_map(|it| match it {
                Item::Fn(f) if f.name == "eval" => Some(f),
                _ => None,
            })
            .unwrap();
        let err = generate_client_entry_source(
            client_src,
            &client_ast,
            &[RpcEndpointAst {
                module: "rec_en",
                func: "eval",
                ast: &rec_ast,
                fn_decl: rec_fn,
            }],
        )
        .expect_err("direct recursive enum must fail")
        .to_string();
        assert!(err.contains("cyclic") && err.contains("Expr") && err.contains("rec_en/eval"), "{err}");

        // Indirect mutual recursion: struct A -> enum B -> struct A
        let mut_src = r#"
type A = (b: B);
enum B {
  Empty,
  Wrap(A),
}
fn mutual() -> A { A(b: B::Empty) }
"#;
        let mut_ast = parse_source("mut_en.gob", mut_src).expect("parse mutual");
        let mut_fn = mut_ast
            .items
            .iter()
            .find_map(|it| match it {
                Item::Fn(f) if f.name == "mutual" => Some(f),
                _ => None,
            })
            .unwrap();
        let err = generate_client_entry_source(
            client_src,
            &client_ast,
            &[RpcEndpointAst {
                module: "mut_en",
                func: "mutual",
                ast: &mut_ast,
                fn_decl: mut_fn,
            }],
        )
        .expect_err("mutually recursive struct/enum must fail")
        .to_string();
        assert!(err.contains("cyclic") && err.contains("A") && err.contains("mut_en/mutual"), "{err}");
    }
}
