//! `kind = "web-fullstack"` project orchestration: RPC boundary validation,
//! client effect guard, Wasm client compilation, `target/web/` bootstrap, and server launch.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use gobln_ir::{lower_program, lower_program_for_reactor};
use gobln_llvm::{EmitMode, OptLevel};
use gobln_rt_web::{
    MSGPACK_CONTENT_TYPE, RpcError, RpcRegistry, RpcResponse, ServerConfig, Value, WebServer,
    decode, encode_into, write_bootstrap_assets,
};
use gobln_syntax::ast::{
    EnumDecl, FnDecl, Item, PrimType, Program, TypeDecl, TypeExpr, TypeExprKind, UseItem, UseKind,
};
use gobln_syntax::stdlib::stdlib_module_path_for_file;
use gobln_syntax::{parse_source, parse_stdlib_source};
use gobln_typeck::check_program;
use gobln_wasm::{emit_wasm, emit_wasm_reactor};

use crate::config::ResolvedConfig;
use crate::native::build_native_executable;
use crate::{ErrorFormat, print_diagnostics};

/// Maximum framed RPC payload size (16 MiB) enforced on both host and worker.
const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

/// Effects disallowed inside `src/client/` Wasm bundles.
const SERVER_ONLY_EFFECTS: &[&str] = &["Fs", "Db", "Shell", "Io", "Sys"];

/// Unserializable host/runtime types disallowed on RPC boundaries.
const UNSERIALIZABLE_TYPES: &[&str] = &[
    "Fs",
    "Db",
    "Shell",
    "Console",
    "Sys",
    "Io",
    "Clock",
    "Async",
    "Regex",
    "BigInt",
    "RawPtr",
    "File",
    "Path",
];

/// MVP MessagePack argument/return types supported directly by the generated RPC dispatcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MvpRpcType {
    Unit,
    Bool,
    I64,
    F64,
    String,
    Bytes,
    Unsupported(String),
}

impl MvpRpcType {
    fn from_type_expr(ty: &TypeExpr) -> Self {
        match &ty.kind {
            TypeExprKind::Unit => Self::Unit,
            TypeExprKind::Prim(PrimType::Bool) => Self::Bool,
            TypeExprKind::Prim(PrimType::I64) => Self::I64,
            TypeExprKind::Prim(PrimType::F64) => Self::F64,
            TypeExprKind::Prim(PrimType::String) => Self::String,
            TypeExprKind::Named { name, args }
                if name.rsplit("::").next().unwrap_or(name.as_str()) == "String"
                    && args.is_empty() =>
            {
                Self::String
            }
            TypeExprKind::Named { name, args }
                if name.rsplit("::").next().unwrap_or(name.as_str()) == "Vec"
                    && args.len() == 1
                    && matches!(args[0].kind, TypeExprKind::Prim(PrimType::U8)) =>
            {
                Self::Bytes
            }
            _ => Self::Unsupported(ty.display_raw()),
        }
    }
}

/// Validated candidate RPC endpoint discovered under `src/server/*.gob`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcExport {
    pub module: String,
    pub func: String,
    pub file: PathBuf,
    pub param_types: Vec<MvpRpcType>,
    pub ret_type: MvpRpcType,
}

/// Output paths produced by [`build_web_fullstack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebBuildArtifacts {
    pub dist_dir: PathBuf,
    pub client_wasm: PathBuf,
    pub index_html: PathBuf,
    pub app_js: PathBuf,
    pub rpc_dispatch_gob: PathBuf,
    pub rpc_server_bin: PathBuf,
    pub rpc_exports: Vec<RpcExport>,
}

fn collect_gob_files_sorted(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries = fs::read_dir(dir)
        .with_context(|| format!("failed to read server directory `{}`", dir.display()))?;
    let mut paths: Vec<PathBuf> = entries
        .map(|e| e.map(|de| de.path()))
        .collect::<std::io::Result<_>>()
        .with_context(|| format!("failed to list `{}`", dir.display()))?;
    paths.sort();
    for p in paths {
        if p.is_dir() {
            collect_gob_files_sorted(&p, out)?;
        } else if p.extension().and_then(|e| e.to_str()) == Some("gob") {
            out.push(p);
        }
    }
    Ok(())
}

fn rpc_module_name(server_dir: &Path, file: &Path) -> Result<String> {
    let rel = file.strip_prefix(server_dir).unwrap_or(file);
    let stem = rel.with_extension("");
    let parts: Vec<String> = stem
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.is_empty() {
        bail!("invalid server module path `{}`", file.display());
    }
    Ok(parts.join("_"))
}

/// Discovers and validates all public (`!name.starts_with('_')`) top-level functions under `server_dir`.
pub fn collect_rpc_exports(server_dir: &Path) -> Result<Vec<RpcExport>> {
    if !server_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    collect_gob_files_sorted(server_dir, &mut files)?;

    let mut exports = Vec::new();
    for file in files {
        let file_name = file.display().to_string();
        let source = fs::read_to_string(&file)
            .with_context(|| format!("failed to read server module `{file_name}`"))?;
        let ast = parse_source(&file_name, &source).map_err(|diags| {
            let rendered: String = diags.iter().map(|d| d.format_human()).collect();
            anyhow::anyhow!("failed to parse server module `{file_name}`:\n{rendered}")
        })?;
        let mod_name = rpc_module_name(server_dir, &file)?;

        let mut types: BTreeMap<String, &TypeDecl> = BTreeMap::new();
        let mut enums: BTreeMap<String, &EnumDecl> = BTreeMap::new();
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

        for item in &ast.items {
            let Item::Fn(f) = item else {
                continue;
            };
            if f.name.starts_with('_') || mod_name.starts_with('_') {
                continue;
            }
            validate_rpc_fn_signature(&file_name, &mod_name, f, &types, &enums)?;
            exports.push(RpcExport {
                module: mod_name.clone(),
                func: f.name.clone(),
                file: file.clone(),
                param_types: f
                    .params
                    .iter()
                    .map(|p| MvpRpcType::from_type_expr(&p.ty))
                    .collect(),
                ret_type: MvpRpcType::from_type_expr(&f.ret_type),
            });
        }
    }
    Ok(exports)
}

fn validate_rpc_fn_signature(
    file_name: &str,
    mod_name: &str,
    f: &FnDecl,
    types: &BTreeMap<String, &TypeDecl>,
    enums: &BTreeMap<String, &EnumDecl>,
) -> Result<()> {
    for param in &f.params {
        let mut visiting = BTreeSet::new();
        validate_msgpack_type_expr(&param.ty, types, enums, &mut visiting).with_context(|| {
            format!(
                "{file_name}: RPC endpoint `/{mod_name}/{}` parameter `{}` is not MessagePack-serializable",
                f.name, param.name
            )
        })?;
    }
    let mut visiting = BTreeSet::new();
    validate_msgpack_type_expr(&f.ret_type, types, enums, &mut visiting).with_context(|| {
        format!(
            "{file_name}: RPC endpoint `/{mod_name}/{}` return type is not MessagePack-serializable",
            f.name
        )
    })?;
    Ok(())
}

fn validate_msgpack_type_expr(
    ty: &TypeExpr,
    types: &BTreeMap<String, &TypeDecl>,
    enums: &BTreeMap<String, &EnumDecl>,
    visiting: &mut BTreeSet<String>,
) -> Result<()> {
    match &ty.kind {
        TypeExprKind::Unit | TypeExprKind::Prim(_) | TypeExprKind::ConstInt(_) => Ok(()),
        TypeExprKind::Never => bail!("diverging type `!` is not serializable"),
        TypeExprKind::Fn { .. } => {
            bail!("function/closure type `{}` is not serializable over RPC", ty.display_raw())
        }
        TypeExprKind::Tuple(elems) => {
            for elem in elems {
                validate_msgpack_type_expr(elem, types, enums, visiting)?;
            }
            Ok(())
        }
        TypeExprKind::Named { name, args } => {
            let short = name.rsplit("::").next().unwrap_or(name.as_str());
            if UNSERIALIZABLE_TYPES.contains(&short) {
                bail!("type `{name}` is not serializable over RPC");
            }
            match short {
                "Vec" if args.len() == 1 => {
                    validate_msgpack_type_expr(&args[0], types, enums, visiting)
                }
                "Array" if args.len() == 2 => {
                    validate_msgpack_type_expr(&args[0], types, enums, visiting)
                }
                "Option" if args.len() == 1 => {
                    validate_msgpack_type_expr(&args[0], types, enums, visiting)
                }
                "Result" if args.len() == 2 => {
                    validate_msgpack_type_expr(&args[0], types, enums, visiting)?;
                    let err_name = match &args[1].kind {
                        TypeExprKind::Named { name, args } if args.is_empty() => {
                            name.rsplit("::").next().unwrap_or(name.as_str())
                        }
                        _ => "",
                    };
                    if err_name == "RpcError" {
                        return Ok(());
                    }
                    validate_msgpack_type_expr(&args[1], types, enums, visiting)
                }
                "String" | "RpcError" => Ok(()),
                _ => {
                    if let Some(td) = types.get(short) {
                        if !visiting.insert(short.to_string()) {
                            return Ok(());
                        }
                        for field in &td.fields {
                            validate_msgpack_type_expr(&field.ty, types, enums, visiting)?;
                        }
                        for arg in args {
                            validate_msgpack_type_expr(arg, types, enums, visiting)?;
                        }
                        visiting.remove(short);
                        return Ok(());
                    }
                    if let Some(en) = enums.get(short) {
                        if !visiting.insert(short.to_string()) {
                            return Ok(());
                        }
                        for var in &en.variants {
                            for pf in &var.payloads {
                                validate_msgpack_type_expr(&pf.ty, types, enums, visiting)?;
                            }
                        }
                        for arg in args {
                            validate_msgpack_type_expr(arg, types, enums, visiting)?;
                        }
                        visiting.remove(short);
                        return Ok(());
                    }
                    for arg in args {
                        validate_msgpack_type_expr(arg, types, enums, visiting)?;
                    }
                    Ok(())
                }
            }
        }
    }
}

/// Rejects direct server-only effect imports or `with(...)` references inside a client module.
pub fn check_client_no_server_effects(client_entry: &Path, ast: &Program) -> Result<()> {
    let file_name = client_entry.display().to_string();
    for item in &ast.items {
        match item {
            Item::Use(u) => {
                match &u.kind {
                    UseKind::Qualified { .. } => {
                        if let Some(last) = u.path.last()
                            && SERVER_ONLY_EFFECTS.contains(&last.as_str())
                        {
                            bail!(
                                "{file_name}: server-only effect `{last}` cannot be imported in client code (`use {}`); call a server RPC endpoint via `/_rpc/<mod>/<fn>` instead",
                                u.path.join("::")
                            );
                        }
                    }
                    UseKind::Selective(items) => {
                        for it in items {
                            if let UseItem::Named { name, .. } = it
                                && SERVER_ONLY_EFFECTS.contains(&name.as_str())
                            {
                                bail!(
                                    "{file_name}: server-only effect `{name}` cannot be imported in client code (`use {}`); call a server RPC endpoint via `/_rpc/<mod>/<fn>` instead",
                                    u.path.join("::")
                                );
                            }
                        }
                    }
                }
            }
            Item::Fn(f) => {
                for eff in &f.effects {
                    let short = eff.name.rsplit("::").next().unwrap_or(eff.name.as_str());
                    if SERVER_ONLY_EFFECTS.contains(&short) {
                        bail!(
                            "{file_name}: function `{}` uses server-only effect `{}` inside client code; call a server RPC endpoint via `/_rpc/<mod>/<fn>` instead",
                            f.name,
                            eff.display_name()
                        );
                    }
                }
            }
            Item::EffectAlias(ea) => {
                for eff in &ea.members {
                    let short = eff.name.rsplit("::").next().unwrap_or(eff.name.as_str());
                    if SERVER_ONLY_EFFECTS.contains(&short) {
                        bail!(
                            "{file_name}: effect alias `{}` references server-only effect `{}` inside client code",
                            ea.name,
                            eff.display_name()
                        );
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Generates deterministic pure-Gobln `<dist_dir>/__rpc_dispatch.gob` source for `exports`.
fn generate_rpc_dispatch_source(exports: &[RpcExport]) -> Result<String> {
    let mut mod_sources: BTreeMap<String, String> = BTreeMap::new();
    for exp in exports {
        if !mod_sources.contains_key(&exp.module) {
            let raw = fs::read_to_string(&exp.file)
                .with_context(|| format!("failed to read server module `{}`", exp.file.display()))?;
            mod_sources.insert(exp.module.clone(), raw);
        }
    }

    let mut out = String::new();
    out.push_str("// Auto-generated RPC dispatcher — do not edit.\n");
    out.push_str("use std::string;\n");
    out.push_str("use std::sys::Sys;\n\n");

    for (mod_name, raw) in &mod_sources {
        out.push_str(&format!("mod {mod_name} {{\n"));
        for line in raw.lines() {
            if line.trim_start().starts_with("//!") {
                continue;
            }
            if line.is_empty() {
                out.push('\n');
            } else {
                out.push_str("  ");
                out.push_str(line);
                out.push('\n');
            }
        }
        out.push_str("}\n\n");
    }

    out.push_str(MSGPACK_GOB_HELPERS);
    out.push_str("\nfn _dispatch(route: String, body: Vec[u8], args_start: usize) -> Result[Vec[u8], String] with(Io, Sys) {\n");
    out.push_str("  match route {\n");
    for exp in exports {
        let route = format!("{}/{}", exp.module, exp.func);
        let unsupported = exp
            .param_types
            .iter()
            .chain(std::iter::once(&exp.ret_type))
            .find_map(|t| match t {
                MvpRpcType::Unsupported(s) => Some(s.as_str()),
                _ => None,
            });
        if let Some(bad_ty) = unsupported {
            out.push_str(&format!(
                "    \"{route}\" -> Err(\"unsupported RPC type `{bad_ty}` in MVP dispatcher\"),\n"
            ));
            continue;
        }
        out.push_str(&format!("    \"{route}\" -> {{\n"));
        out.push_str(&format!(
            "      match _mp_expect_array_len(body, args_start, {}usize) {{\n",
            exp.param_types.len()
        ));
        out.push_str("        Err(e) -> Err(e),\n");
        out.push_str("        Ok(p0) -> {\n");
        let mut arg_names = Vec::with_capacity(exp.param_types.len());
        let mut indent = "          ".to_string();
        for (idx, pty) in exp.param_types.iter().enumerate() {
            let next_p = idx + 1;
            let arg_name = format!("arg{idx}");
            let dec_call = match pty {
                MvpRpcType::Unit => "_mp_dec_unit",
                MvpRpcType::Bool => "_mp_dec_bool",
                MvpRpcType::I64 => "_mp_dec_i64",
                MvpRpcType::F64 => "_mp_dec_f64",
                MvpRpcType::String => "_mp_dec_string",
                MvpRpcType::Bytes => "_mp_dec_bytes",
                MvpRpcType::Unsupported(_) => unreachable!(),
            };
            out.push_str(&format!(
                "{indent}match {dec_call}(body, p{idx}) {{\n"
            ));
            out.push_str(&format!("{indent}  Err(e) -> Err(e),\n"));
            out.push_str(&format!("{indent}  Ok(({arg_name}, p{next_p})) -> {{\n"));
            indent.push_str("    ");
            arg_names.push(arg_name);
        }
        out.push_str(&format!(
            "{indent}if p{} != len(body) {{\n{indent}  Err(\"trailing bytes in RPC payload\")\n{indent}}} else {{\n",
            exp.param_types.len()
        ));
        out.push_str(&format!(
            "{indent}  let res = {}::{}({});\n",
            exp.module,
            exp.func,
            arg_names.join(", ")
        ));
        out.push_str(&format!("{indent}  let header: Vec[u8] = [0x92u8, 0x00u8];\n"));
        let enc_call = match exp.ret_type {
            MvpRpcType::Unit => "_mp_enc_unit",
            MvpRpcType::Bool => "_mp_enc_bool",
            MvpRpcType::I64 => "_mp_enc_i64",
            MvpRpcType::F64 => "_mp_enc_f64",
            MvpRpcType::String => "_mp_enc_string",
            MvpRpcType::Bytes => "_mp_enc_bytes",
            MvpRpcType::Unsupported(_) => unreachable!(),
        };
        out.push_str(&format!("{indent}  Ok({enc_call}(header, res))\n"));
        out.push_str(&format!("{indent}}}\n"));
        for _ in 0..exp.param_types.len() {
            indent.truncate(indent.len() - 4);
            out.push_str(&format!("{indent}  }},\n{indent}}}\n"));
        }
        out.push_str("        },\n");
        out.push_str("      }\n");
        out.push_str("    },\n");
    }
    out.push_str("    _ -> Err(\"unknown RPC route\"),\n");
    out.push_str("  }\n");
    out.push_str("}\n\n");
    out.push_str(
        r#"fn _read_exact(need: usize) -> Option[Vec[u8]] with(Console, Diverge) {
  let init: Vec[u8] = vec::with_capacity[u8](need);
  let out = event_loop(init, |buf| {
    let rem = need - len(buf);
    if rem == 0usize {
      Stop(buf)
    } else {
      let chunk = Console::read_bytes(rem);
      if len(chunk) == 0usize {
        Stop(buf)
      } else {
        Continue(buf.append(chunk))
      }
    }
  });
  if len(out) == need {
    Some(out)
  } else {
    None
  }
}

fn _read_u32_le(hdr: Vec[u8]) -> usize {
  widen[usize](hdr[0usize])
    | (widen[usize](hdr[1usize]) << 8usize)
    | (widen[usize](hdr[2usize]) << 16usize)
    | (widen[usize](hdr[3usize]) << 24usize)
}

fn _write_frame(payload: Vec[u8]) -> Result[(), String] with(Fs) {
  let n = len(payload);
  let hdr: Vec[u8] = [
    (n & 0xffusize) as u8,
    ((n >> 8usize) & 0xffusize) as u8,
    ((n >> 16usize) & 0xffusize) as u8,
    ((n >> 24usize) & 0xffusize) as u8,
  ];
  let framed = hdr.append(payload);
  match Fs::append("/dev/stdout", framed) {
    Ok(_) -> Ok(()),
    Err(err) -> Err(err.message),
  }
}

fn _encode_protocol_err(msg: String) -> Vec[u8] {
  let header: Vec[u8] = [0x92u8, 0x02u8];
  _mp_enc_string(header, msg)
}

fn main() with(Io, Sys, Diverge) {
  let max_frame = 16777216usize;
  let exit_code = event_loop(0i32, |_state| {
    match _read_exact(4usize) {
      None -> Stop(0i32),
      Some(hdr) -> {
        let frame_len = _read_u32_le(hdr);
        if frame_len > max_frame {
          Console::eprintln("RPC request frame exceeds 16 MiB limit");
          Stop(1i32)
        } else {
          match _read_exact(frame_len) {
            None -> {
              Console::eprintln("unexpected EOF reading RPC request frame");
              Stop(1i32)
            },
            Some(frame) -> {
              let resp_bytes = match _mp_expect_array_len(frame, 0usize, 2usize) {
                Err(msg) -> _encode_protocol_err(msg),
                Ok(p0) -> match _mp_dec_string(frame, p0) {
                  Err(msg) -> _encode_protocol_err(msg),
                  Ok((route, args_start)) -> match _dispatch(route, frame, args_start) {
                    Ok(ok_bytes) -> ok_bytes,
                    Err(msg) -> _encode_protocol_err(msg),
                  },
                },
              };
              match _write_frame(resp_bytes) {
                Ok(_) -> Continue(0i32),
                Err(msg) -> {
                  Console::eprintln(msg);
                  Stop(1i32)
                },
              }
            },
          }
        }
      },
    }
  });
  if exit_code != 0i32 {
    Sys::exit(exit_code);
  }
}
"#,
    );
    Ok(out)
}

const MSGPACK_GOB_HELPERS: &str = r#"fn _mp_read_be_u16(bs: Vec[u8], pos: usize) -> Result[(u64, usize), String] {
  if pos + 2usize > len(bs) {
    return Err("unexpected EOF reading u16");
  }
  let v = (widen[u64](bs[pos]) << 8u64) | widen[u64](bs[pos + 1usize]);
  Ok((v, pos + 2usize))
}

fn _mp_read_be_u32(bs: Vec[u8], pos: usize) -> Result[(u64, usize), String] {
  if pos + 4usize > len(bs) {
    return Err("unexpected EOF reading u32");
  }
  let v = (widen[u64](bs[pos]) << 24u64)
    | (widen[u64](bs[pos + 1usize]) << 16u64)
    | (widen[u64](bs[pos + 2usize]) << 8u64)
    | widen[u64](bs[pos + 3usize]);
  Ok((v, pos + 4usize))
}

fn _mp_read_be_u64(bs: Vec[u8], pos: usize) -> Result[(u64, usize), String] {
  if pos + 8usize > len(bs) {
    return Err("unexpected EOF reading u64");
  }
  let v = (widen[u64](bs[pos]) << 56u64)
    | (widen[u64](bs[pos + 1usize]) << 48u64)
    | (widen[u64](bs[pos + 2usize]) << 40u64)
    | (widen[u64](bs[pos + 3usize]) << 32u64)
    | (widen[u64](bs[pos + 4usize]) << 24u64)
    | (widen[u64](bs[pos + 5usize]) << 16u64)
    | (widen[u64](bs[pos + 6usize]) << 8u64)
    | widen[u64](bs[pos + 7usize]);
  Ok((v, pos + 8usize))
}

fn _mp_push_be_u16(out: Vec[u8], v: u64) -> Vec[u8] {
  out
    .push(((v >> 8u64) & 0xffu64) as u8)
    .push((v & 0xffu64) as u8)
}

fn _mp_push_be_u32(out: Vec[u8], v: u64) -> Vec[u8] {
  out
    .push(((v >> 24u64) & 0xffu64) as u8)
    .push(((v >> 16u64) & 0xffu64) as u8)
    .push(((v >> 8u64) & 0xffu64) as u8)
    .push((v & 0xffu64) as u8)
}

fn _mp_push_be_u64(out: Vec[u8], v: u64) -> Vec[u8] {
  out
    .push(((v >> 56u64) & 0xffu64) as u8)
    .push(((v >> 48u64) & 0xffu64) as u8)
    .push(((v >> 40u64) & 0xffu64) as u8)
    .push(((v >> 32u64) & 0xffu64) as u8)
    .push(((v >> 24u64) & 0xffu64) as u8)
    .push(((v >> 16u64) & 0xffu64) as u8)
    .push(((v >> 8u64) & 0xffu64) as u8)
    .push((v & 0xffu64) as u8)
}

fn _mp_expect_array_len(bs: Vec[u8], pos: usize, expected: usize) -> Result[usize, String] {
  if pos >= len(bs) {
    return Err("unexpected EOF reading array header");
  }
  let tag = bs[pos];
  let res = if tag >= 0x90u8 && tag <= 0x9fu8 {
    Ok((widen[usize](tag & 0x0fu8), pos + 1usize))
  } else if tag == 0xdcu8 {
    match _mp_read_be_u16(bs, pos + 1usize) {
      Ok((n, p)) -> Ok((n as usize, p)),
      Err(e) -> Err(e),
    }
  } else if tag == 0xddu8 {
    match _mp_read_be_u32(bs, pos + 1usize) {
      Ok((n, p)) -> Ok((n as usize, p)),
      Err(e) -> Err(e),
    }
  } else {
    Err("expected MessagePack array")
  };
  match res {
    Err(e) -> Err(e),
    Ok((count, next_pos)) -> {
      if count != expected {
        Err("RPC argument arity mismatch")
      } else {
        Ok(next_pos)
      }
    },
  }
}

fn _mp_dec_unit(bs: Vec[u8], pos: usize) -> Result[((), usize), String] {
  if pos >= len(bs) || bs[pos] != 0xc0u8 {
    return Err("expected nil for ()");
  }
  Ok(((), pos + 1usize))
}

fn _mp_dec_bool(bs: Vec[u8], pos: usize) -> Result[(bool, usize), String] {
  if pos >= len(bs) {
    return Err("unexpected EOF reading bool");
  }
  match bs[pos] {
    0xc2u8 -> Ok((false, pos + 1usize)),
    0xc3u8 -> Ok((true, pos + 1usize)),
    _ -> Err("expected bool"),
  }
}

fn _mp_dec_i64(bs: Vec[u8], pos: usize) -> Result[(i64, usize), String] {
  if pos >= len(bs) {
    return Err("unexpected EOF reading i64");
  }
  let tag = bs[pos];
  if tag <= 0x7fu8 {
    return Ok((widen[i64](tag), pos + 1usize));
  }
  if tag >= 0xe0u8 {
    let u = widen[u64](tag) | 0xffffffffffffff00u64;
    return Ok((bitcast[i64](u), pos + 1usize));
  }
  match tag {
    0xccu8 -> {
      if pos + 2usize > len(bs) { return Err("unexpected EOF reading uint8"); }
      Ok((widen[i64](bs[pos + 1usize]), pos + 2usize))
    },
    0xcdu8 -> match _mp_read_be_u16(bs, pos + 1usize) {
      Ok((v, p)) -> Ok((bitcast[i64](v), p)),
      Err(e) -> Err(e),
    },
    0xceu8 -> match _mp_read_be_u32(bs, pos + 1usize) {
      Ok((v, p)) -> Ok((bitcast[i64](v), p)),
      Err(e) -> Err(e),
    },
    0xcfu8 -> match _mp_read_be_u64(bs, pos + 1usize) {
      Ok((v, p)) -> Ok((bitcast[i64](v), p)),
      Err(e) -> Err(e),
    },
    0xd0u8 -> {
      if pos + 2usize > len(bs) { return Err("unexpected EOF reading int8"); }
      let b = bs[pos + 1usize];
      let u = if b >= 0x80u8 { widen[u64](b) | 0xffffffffffffff00u64 } else { widen[u64](b) };
      Ok((bitcast[i64](u), pos + 2usize))
    },
    0xd1u8 -> match _mp_read_be_u16(bs, pos + 1usize) {
      Ok((v, p)) -> {
        let u = if (v & 0x8000u64) != 0u64 { v | 0xffffffffffff0000u64 } else { v };
        Ok((bitcast[i64](u), p))
      },
      Err(e) -> Err(e),
    },
    0xd2u8 -> match _mp_read_be_u32(bs, pos + 1usize) {
      Ok((v, p)) -> {
        let u = if (v & 0x80000000u64) != 0u64 { v | 0xffffffff00000000u64 } else { v };
        Ok((bitcast[i64](u), p))
      },
      Err(e) -> Err(e),
    },
    0xd3u8 -> match _mp_read_be_u64(bs, pos + 1usize) {
      Ok((v, p)) -> Ok((bitcast[i64](v), p)),
      Err(e) -> Err(e),
    },
    _ -> Err("expected integer"),
  }
}

fn _mp_dec_f64(bs: Vec[u8], pos: usize) -> Result[(f64, usize), String] {
  if pos >= len(bs) || bs[pos] != 0xcbu8 {
    return Err("expected float64");
  }
  match _mp_read_be_u64(bs, pos + 1usize) {
    Ok((bits, p)) -> Ok((bitcast[f64](bits), p)),
    Err(e) -> Err(e),
  }
}

fn _mp_dec_bytes_inner(bs: Vec[u8], start: usize, count: usize) -> Result[(Vec[u8], usize), String] {
  if start + count > len(bs) {
    return Err("unexpected EOF reading bytes");
  }
  let init: Vec[u8] = vec::with_capacity[u8](count);
  let out = (start..(start + count)).fold(init, |acc, i| acc.push(bs[i]));
  Ok((out, start + count))
}

fn _mp_dec_bytes(bs: Vec[u8], pos: usize) -> Result[(Vec[u8], usize), String] {
  if pos >= len(bs) {
    return Err("unexpected EOF reading bin");
  }
  match bs[pos] {
    0xc4u8 -> {
      if pos + 2usize > len(bs) { return Err("unexpected EOF reading bin8"); }
      _mp_dec_bytes_inner(bs, pos + 2usize, widen[usize](bs[pos + 1usize]))
    },
    0xc5u8 -> match _mp_read_be_u16(bs, pos + 1usize) {
      Ok((n, p)) -> _mp_dec_bytes_inner(bs, p, n as usize),
      Err(e) -> Err(e),
    },
    0xc6u8 -> match _mp_read_be_u32(bs, pos + 1usize) {
      Ok((n, p)) -> _mp_dec_bytes_inner(bs, p, n as usize),
      Err(e) -> Err(e),
    },
    _ -> Err("expected MessagePack bin"),
  }
}

fn _mp_dec_string(bs: Vec[u8], pos: usize) -> Result[(String, usize), String] {
  if pos >= len(bs) {
    return Err("unexpected EOF reading string");
  }
  let tag = bs[pos];
  let raw_res = if tag >= 0xa0u8 && tag <= 0xbfu8 {
    _mp_dec_bytes_inner(bs, pos + 1usize, widen[usize](tag & 0x1fu8))
  } else if tag == 0xd9u8 {
    if pos + 2usize > len(bs) {
      Err("unexpected EOF reading str8")
    } else {
      _mp_dec_bytes_inner(bs, pos + 2usize, widen[usize](bs[pos + 1usize]))
    }
  } else if tag == 0xdau8 {
    match _mp_read_be_u16(bs, pos + 1usize) {
      Ok((n, p)) -> _mp_dec_bytes_inner(bs, p, n as usize),
      Err(e) -> Err(e),
    }
  } else if tag == 0xdbu8 {
    match _mp_read_be_u32(bs, pos + 1usize) {
      Ok((n, p)) -> _mp_dec_bytes_inner(bs, p, n as usize),
      Err(e) -> Err(e),
    }
  } else {
    Err("expected MessagePack string")
  };
  match raw_res {
    Err(e) -> Err(e),
    Ok((raw, next_pos)) -> match string::from_bytes(raw) {
      Ok(s) -> Ok((s, next_pos)),
      Err(_) -> Err("invalid UTF-8 in MessagePack string"),
    },
  }
}

fn _mp_enc_unit(out: Vec[u8], _v: ()) -> Vec[u8] {
  out.push(0xc0u8)
}

fn _mp_enc_bool(out: Vec[u8], v: bool) -> Vec[u8] {
  if v { out.push(0xc3u8) } else { out.push(0xc2u8) }
}

fn _mp_enc_i64(out: Vec[u8], v: i64) -> Vec[u8] {
  if v >= 0 && v <= 127 {
    out.push(v as u8)
  } else if v >= -32 && v < 0 {
    out.push((bitcast[u64](v) & 0xffu64) as u8)
  } else if v >= -128 && v < -32 {
    out.push(0xd0u8).push((bitcast[u64](v) & 0xffu64) as u8)
  } else if v >= -32768 && v < 0 {
    _mp_push_be_u16(out.push(0xd1u8), bitcast[u64](v) & 0xffffu64)
  } else if v >= -2147483648 && v < 0 {
    _mp_push_be_u32(out.push(0xd2u8), bitcast[u64](v) & 0xffffffffu64)
  } else if v >= 128 && v <= 255 {
    out.push(0xccu8).push(v as u8)
  } else if v >= 256 && v <= 65535 {
    _mp_push_be_u16(out.push(0xcdu8), bitcast[u64](v))
  } else if v >= 65536 && v <= 4294967295 {
    _mp_push_be_u32(out.push(0xceu8), bitcast[u64](v))
  } else {
    _mp_push_be_u64(out.push(0xd3u8), bitcast[u64](v))
  }
}

fn _mp_enc_f64(out: Vec[u8], v: f64) -> Vec[u8] {
  _mp_push_be_u64(out.push(0xcbu8), bitcast[u64](v))
}

fn _mp_enc_bytes(out: Vec[u8], bs: Vec[u8]) -> Vec[u8] {
  let n = len(bs);
  let with_hdr = if n <= 255usize {
    out.push(0xc4u8).push(n as u8)
  } else if n <= 65535usize {
    _mp_push_be_u16(out.push(0xc5u8), widen[u64](n))
  } else {
    _mp_push_be_u32(out.push(0xc6u8), widen[u64](n))
  };
  with_hdr.append(bs)
}

fn _mp_enc_string(out: Vec[u8], s: String) -> Vec[u8] {
  let bs = s.bytes();
  let n = len(bs);
  let with_hdr = if n <= 31usize {
    out.push((0xa0u64 | widen[u64](n)) as u8)
  } else if n <= 255usize {
    out.push(0xd9u8).push(n as u8)
  } else if n <= 65535usize {
    _mp_push_be_u16(out.push(0xdau8), widen[u64](n))
  } else {
    _mp_push_be_u32(out.push(0xdbu8), widen[u64](n))
  };
  with_hdr.append(bs)
}
"#;

fn read_frame(reader: &mut impl Read) -> Result<Vec<u8>, String> {
    let mut hdr = [0u8; 4];
    reader
        .read_exact(&mut hdr)
        .map_err(|e| format!("failed to read RPC response header: {e}"))?;
    let len = u32::from_le_bytes(hdr) as usize;
    if len > MAX_FRAME_LEN {
        return Err(format!(
            "RPC frame length {len} bytes exceeds limit {MAX_FRAME_LEN} bytes"
        ));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        reader
            .read_exact(&mut payload)
            .map_err(|e| format!("failed to read RPC response payload: {e}"))?;
    }
    Ok(payload)
}

fn write_frame(writer: &mut impl Write, payload: &[u8]) -> Result<(), String> {
    let len = u32::try_from(payload.len())
        .map_err(|_| "RPC request frame exceeds u32 length".to_string())?;
    if payload.len() > MAX_FRAME_LEN {
        return Err(format!(
            "RPC request frame length {} bytes exceeds limit {MAX_FRAME_LEN} bytes",
            payload.len()
        ));
    }
    writer
        .write_all(&len.to_le_bytes())
        .map_err(|e| format!("failed to write RPC request header: {e}"))?;
    writer
        .write_all(payload)
        .map_err(|e| format!("failed to write RPC request payload: {e}"))?;
    writer
        .flush()
        .map_err(|e| format!("failed to flush RPC worker stdin: {e}"))
}

/// Persistent resident RPC worker communicating via 4-byte LE length-prefixed MessagePack frames.
struct RpcWorker {
    bin_path: PathBuf,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: Option<BufReader<ChildStdout>>,
}

impl RpcWorker {
    fn new(bin_path: PathBuf) -> Self {
        Self {
            bin_path,
            child: None,
            stdin: None,
            stdout: None,
        }
    }

    fn reset(&mut self) {
        self.stdin.take();
        self.stdout.take();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn ensure_started(&mut self) -> Result<(), String> {
        let needs_spawn = match self.child.as_mut() {
            None => true,
            Some(child) => match child.try_wait() {
                Ok(None) => false,
                Ok(Some(_)) | Err(_) => true,
            },
        };
        if !needs_spawn {
            return Ok(());
        }
        self.reset();
        let mut child = Command::new(&self.bin_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("failed to spawn `{}`: {e}", self.bin_path.display()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "failed to open RPC worker stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "failed to open RPC worker stdout".to_string())?;
        self.stdin = Some(stdin);
        self.stdout = Some(BufReader::new(stdout));
        self.child = Some(child);
        Ok(())
    }

    fn call(&mut self, route: &str, args_msgpack: &[u8]) -> Result<Vec<u8>, RpcError> {
        self.ensure_started().map_err(RpcError::Internal)?;
        // Encode 2-element MessagePack array `[route, args]` without re-encoding validated args.
        let mut payload = Vec::with_capacity(1 + 5 + route.len() + args_msgpack.len());
        payload.push(0x92u8);
        encode_into(&Value::Str(route.to_string()), &mut payload);
        payload.extend_from_slice(args_msgpack);

        let res = (|| -> Result<Vec<u8>, String> {
            let stdin = self
                .stdin
                .as_mut()
                .ok_or_else(|| "RPC worker stdin missing".to_string())?;
            write_frame(stdin, &payload)?;
            let stdout = self
                .stdout
                .as_mut()
                .ok_or_else(|| "RPC worker stdout missing".to_string())?;
            read_frame(stdout)
        })();

        match res {
            Ok(resp) => Ok(resp),
            Err(err) => {
                self.reset();
                Err(RpcError::Internal(err))
            }
        }
    }
}

impl Drop for RpcWorker {
    fn drop(&mut self) {
        // Close stdin first so the worker exits cleanly on EOF.
        self.stdin.take();
        self.stdout.take();
        if let Some(mut child) = self.child.take() {
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.wait();
            }
        }
    }
}

/// Builds a [`RpcRegistry`] backed by a persistent `<dist_dir>/rpc_server` worker process.
pub fn build_rpc_registry(artifacts: &WebBuildArtifacts) -> Result<RpcRegistry> {
    let worker = Arc::new(Mutex::new(RpcWorker::new(artifacts.rpc_server_bin.clone())));
    let mut registry = RpcRegistry::new();
    for exp in &artifacts.rpc_exports {
        let route = format!("{}/{}", exp.module, exp.func);
        let expected_arity = exp.param_types.len();
        let worker_handle = Arc::clone(&worker);
        registry
            .register(&exp.module, &exp.func, move |body, content_type| {
                if content_type != Some(MSGPACK_CONTENT_TYPE) {
                    return Err(RpcError::BadRequest(
                        "expected application/msgpack".to_string(),
                    ));
                }
                let val = decode(body).map_err(|e| RpcError::BadRequest(e.to_string()))?;
                let Value::Array(args) = val else {
                    return Err(RpcError::BadRequest(
                        "expected MessagePack array for RPC arguments".to_string(),
                    ));
                };
                if args.len() != expected_arity {
                    return Err(RpcError::BadRequest(format!(
                        "RPC `{route}` expects {expected_arity} argument(s), got {}",
                        args.len()
                    )));
                }
                let resp = {
                    let mut guard = worker_handle
                        .lock()
                        .map_err(|_| RpcError::Internal("RPC worker mutex poisoned".to_string()))?;
                    guard.call(&route, body)?
                };
                if let Ok(Value::Array(items)) = decode(&resp)
                    && items.len() == 2
                    && matches!(items[0], Value::Int(2))
                {
                    let msg = match &items[1] {
                        Value::Str(s) => s.clone(),
                        other => format!("{other:?}"),
                    };
                    return Err(RpcError::Internal(msg));
                }
                Ok(RpcResponse {
                    content_type: MSGPACK_CONTENT_TYPE,
                    body: resp,
                })
            })
            .map_err(|e| anyhow::anyhow!(e))?;
    }
    Ok(registry)
}

/// Validates server RPC boundaries, compiles `client_entry` to `<dist_dir>/client.wasm`,
/// writes deterministic bootstrap `index.html` + `app.js`, and compiles `<dist_dir>/rpc_server`.
pub fn build_web_fullstack(
    project_root: &Path,
    resolved: &ResolvedConfig,
    error_format: ErrorFormat,
) -> Result<WebBuildArtifacts> {
    let server_dir = project_root.join(&resolved.web.server_dir);
    let client_entry = project_root.join(&resolved.web.client_entry);
    let dist_dir = project_root.join(&resolved.web.dist_dir);

    let rpc_exports = collect_rpc_exports(&server_dir)?;

    let client_name = client_entry.display().to_string();
    let client_src = fs::read_to_string(&client_entry)
        .with_context(|| format!("failed to read client entry `{client_name}`"))?;
    let ast = match if stdlib_module_path_for_file(&client_name).is_some() {
        parse_stdlib_source(&client_name, &client_src)
    } else {
        parse_source(&client_name, &client_src)
    } {
        Ok(p) => p,
        Err(diags) => {
            print_diagnostics(&diags, error_format);
            bail!("client parse failed for `{client_name}`");
        }
    };

    check_client_no_server_effects(&client_entry, &ast)?;

    let typed = match check_program(&client_name, &client_src, &ast) {
        Ok(t) => t,
        Err(diags) => {
            print_diagnostics(&diags, error_format);
            bail!("client typecheck failed for `{client_name}`");
        }
    };

    let has_main = ast.items.iter().any(|it| matches!(it, Item::Fn(f) if f.name == "main"));
    let wasm = if has_main {
        let ir = lower_program(&typed);
        emit_wasm(&ir)
    } else {
        let ir = lower_program_for_reactor(&typed, &[]).map_err(|errs| {
            anyhow::anyhow!("failed to lower client reactor `{client_name}`: {}", errs.join("; "))
        })?;
        emit_wasm_reactor(&ir)
    };

    let pkg_name = resolved.package.name.as_deref().unwrap_or("Gobln App");
    write_bootstrap_assets(&dist_dir, pkg_name)
        .with_context(|| format!("failed to write bootstrap assets to `{}`", dist_dir.display()))?;
    let client_wasm = dist_dir.join("client.wasm");
    fs::write(&client_wasm, wasm)
        .with_context(|| format!("failed to write `{}`", client_wasm.display()))?;

    let rpc_dispatch_gob = dist_dir.join("__rpc_dispatch.gob");
    let rpc_src = generate_rpc_dispatch_source(&rpc_exports)?;
    fs::write(&rpc_dispatch_gob, &rpc_src)
        .with_context(|| format!("failed to write `{}`", rpc_dispatch_gob.display()))?;

    let rpc_file_name = rpc_dispatch_gob.display().to_string();
    let rpc_ast = match parse_source(&rpc_file_name, &rpc_src) {
        Ok(p) => p,
        Err(diags) => {
            print_diagnostics(&diags, error_format);
            bail!("failed to parse generated RPC dispatcher `{rpc_file_name}`");
        }
    };
    let rpc_typed = match check_program(&rpc_file_name, &rpc_src, &rpc_ast) {
        Ok(t) => t,
        Err(diags) => {
            print_diagnostics(&diags, error_format);
            bail!("failed to typecheck generated RPC dispatcher `{rpc_file_name}`");
        }
    };
    let rpc_ir = lower_program(&rpc_typed);
    let rpc_server_bin = dist_dir.join("rpc_server");
    build_native_executable(
        &rpc_ir,
        EmitMode::Executable,
        OptLevel::O2,
        &resolved.ffi,
        project_root,
        &rpc_server_bin,
    )
    .with_context(|| {
        format!(
            "failed to compile generated RPC dispatcher `{rpc_file_name}` to `{}`",
            rpc_server_bin.display()
        )
    })?;

    Ok(WebBuildArtifacts {
        index_html: dist_dir.join("index.html"),
        app_js: dist_dir.join("app.js"),
        client_wasm,
        rpc_dispatch_gob,
        rpc_server_bin,
        dist_dir,
        rpc_exports,
    })
}

/// Builds a `web-fullstack` project and starts `gobln_rt_web::WebServer` on `[web].bind`.
pub fn run_web_fullstack(
    project_root: &Path,
    resolved: &ResolvedConfig,
    error_format: ErrorFormat,
) -> Result<()> {
    let artifacts = build_web_fullstack(project_root, resolved, error_format)?;
    let registry = build_rpc_registry(&artifacts)?;

    let server = WebServer::new(
        ServerConfig {
            bind_addr: resolved.web.bind.clone(),
            static_dir: artifacts.dist_dir.clone(),
            ..ServerConfig::default()
        },
        registry,
    );
    println!(
        "Serving `{}` on http://{} ({} RPC route(s) validated)",
        artifacts.dist_dir.display(),
        resolved.web.bind,
        artifacts.rpc_exports.len()
    );
    server
        .serve_forever()
        .with_context(|| format!("web server failed on `{}`", resolved.web.bind))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let id = TMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "gobln_cli_web_fullstack_{tag}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir temp");
        dir
    }

    #[test]
    fn collects_public_rpc_endpoints_and_excludes_underscore_private() {
        let server = temp_dir("rpc_ok");
        fs::write(
            server.join("counter.gob"),
            r#"
type CountReply = (value: i64, label: String);

fn _secret(x: i64) -> i64 {
  x
}

fn increment(current: i64, note: Option[String]) -> Result[CountReply, RpcError] {
  let _ = note;
  Ok(CountReply(value: current + 1, label: "ok"))
}
"#,
        )
        .expect("write counter.gob");

        let exports = collect_rpc_exports(&server).expect("valid RPC exports");
        assert_eq!(exports.len(), 1);
        assert_eq!(exports[0].module, "counter");
        assert_eq!(exports[0].func, "increment");

        let _ = fs::remove_dir_all(&server);
    }

    #[test]
    fn rejects_closure_parameter_on_rpc_boundary() {
        let server = temp_dir("rpc_closure");
        fs::write(
            server.join("bad.gob"),
            r#"
fn apply(cb: fn(i64) -> i64) -> i64 {
  cb(1)
}
"#,
        )
        .expect("write bad.gob");

        let err = collect_rpc_exports(&server)
            .expect_err("closure parameter must fail")
            .to_string();
        assert!(err.contains("not MessagePack-serializable"), "{err}");

        let _ = fs::remove_dir_all(&server);
    }

    #[test]
    fn rejects_server_only_effects_in_client_code() {
        let src = r#"
use std::io::Fs;

fn main() with(Fs) {
  let _ = Fs::exists("a");
}
"#;
        let ast = parse_source("src/client/app.gob", src).expect("parse ok");
        let err = check_client_no_server_effects(Path::new("src/client/app.gob"), &ast)
            .expect_err("server-only effect must fail")
            .to_string();
        assert!(err.contains("server-only effect `Fs`"), "{err}");
    }

    #[test]
    fn read_frame_rejects_oversized_length_without_allocating() {
        let too_big = ((MAX_FRAME_LEN + 1) as u32).to_le_bytes();
        let err = read_frame(&mut &too_big[..]).expect_err("oversized frame must fail");
        assert!(err.contains("exceeds limit"), "{err}");
    }
}
