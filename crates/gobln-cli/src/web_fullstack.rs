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
use gobln_wasm::emit_wasm_reactor;

use crate::client_entry::{
    RpcEndpointAst, generate_client_entry_source, has_manual_client_entrypoints,
};
use crate::config::ResolvedConfig;
use crate::native::build_native_executable;
use crate::{ErrorFormat, print_diagnostics};

/// Maximum framed RPC payload size (16 MiB) enforced on both host and worker.
const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

/// Lifecycle functions exported automatically when present in a reactor-mode client module.
const CLIENT_REACTOR_EXPORTS: &[&str] = &["gob_mount", "gob_dispatch", "gob_on_rpc"];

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

/// MessagePack argument/return types supported by the generated RPC dispatcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MvpRpcType {
    Unit,
    Bool,
    I64,
    F64,
    String,
    Bytes,
    Option(Box<MvpRpcType>),
    Result(Box<MvpRpcType>, Box<MvpRpcType>),
    Vec(Box<MvpRpcType>),
    Tuple(Vec<MvpRpcType>),
    NamedType { module: String, name: String },
    NamedEnum { module: String, name: String },
    Unsupported(String),
}

impl MvpRpcType {
    fn from_type_expr(
        ty: &TypeExpr,
        module: &str,
        types: &BTreeMap<String, &TypeDecl>,
        enums: &BTreeMap<String, &EnumDecl>,
    ) -> Self {
        match &ty.kind {
            TypeExprKind::Unit => Self::Unit,
            TypeExprKind::Prim(PrimType::Bool) => Self::Bool,
            TypeExprKind::Prim(PrimType::I64) => Self::I64,
            TypeExprKind::Prim(PrimType::F64) => Self::F64,
            TypeExprKind::Prim(PrimType::String) => Self::String,
            TypeExprKind::Tuple(elems) => Self::Tuple(
                elems
                    .iter()
                    .map(|e| Self::from_type_expr(e, module, types, enums))
                    .collect(),
            ),
            TypeExprKind::Named { name, args } => {
                let short = name.rsplit("::").next().unwrap_or(name.as_str());
                if short == "String" && args.is_empty() {
                    return Self::String;
                }
                if short == "Vec" && args.len() == 1 {
                    if matches!(args[0].kind, TypeExprKind::Prim(PrimType::U8)) {
                        return Self::Bytes;
                    }
                    return Self::Vec(Box::new(Self::from_type_expr(
                        &args[0], module, types, enums,
                    )));
                }
                if short == "Option" && args.len() == 1 {
                    return Self::Option(Box::new(Self::from_type_expr(
                        &args[0], module, types, enums,
                    )));
                }
                if short == "Result" && args.len() == 2 {
                    return Self::Result(
                        Box::new(Self::from_type_expr(&args[0], module, types, enums)),
                        Box::new(Self::from_type_expr(&args[1], module, types, enums)),
                    );
                }
                if args.is_empty() {
                    if types.contains_key(short) {
                        return Self::NamedType {
                            module: module.to_string(),
                            name: short.to_string(),
                        };
                    }
                    if enums.contains_key(short) {
                        return Self::NamedEnum {
                            module: module.to_string(),
                            name: short.to_string(),
                        };
                    }
                }
                Self::Unsupported(ty.display_raw())
            }
            _ => Self::Unsupported(ty.display_raw()),
        }
    }

    fn gob_type_name(&self) -> String {
        match self {
            Self::Unit => "()".to_string(),
            Self::Bool => "bool".to_string(),
            Self::I64 => "i64".to_string(),
            Self::F64 => "f64".to_string(),
            Self::String => "String".to_string(),
            Self::Bytes => "Vec[u8]".to_string(),
            Self::Option(inner) => format!("Option[{}]", inner.gob_type_name()),
            Self::Result(ok, err) => {
                format!("Result[{}, {}]", ok.gob_type_name(), err.gob_type_name())
            }
            Self::Vec(elem) => format!("Vec[{}]", elem.gob_type_name()),
            Self::Tuple(elems) => {
                let parts: Vec<String> = elems.iter().map(Self::gob_type_name).collect();
                format!("({})", parts.join(", "))
            }
            Self::NamedType { module, name } | Self::NamedEnum { module, name } => {
                format!("{module}::{name}")
            }
            Self::Unsupported(raw) => raw.clone(),
        }
    }

    fn codec_key(&self) -> String {
        match self {
            Self::Unit => "unit".to_string(),
            Self::Bool => "bool".to_string(),
            Self::I64 => "i64".to_string(),
            Self::F64 => "f64".to_string(),
            Self::String => "string".to_string(),
            Self::Bytes => "bytes".to_string(),
            Self::Option(inner) => format!("opt_{}", inner.codec_key()),
            Self::Result(ok, err) => format!("res_{}_{}", ok.codec_key(), err.codec_key()),
            Self::Vec(elem) => format!("vec_{}", elem.codec_key()),
            Self::Tuple(elems) => {
                let parts: Vec<String> = elems.iter().map(Self::codec_key).collect();
                format!("tup_{}_{}", elems.len(), parts.join("_"))
            }
            Self::NamedType { module, name } => format!("ty_{module}_{name}"),
            Self::NamedEnum { module, name } => format!("en_{module}_{name}"),
            Self::Unsupported(_) => "unsupported".to_string(),
        }
    }

    fn find_unsupported(&self) -> Option<&str> {
        match self {
            Self::Unit | Self::Bool | Self::I64 | Self::F64 | Self::String | Self::Bytes => None,
            Self::NamedType { .. } | Self::NamedEnum { .. } => None,
            Self::Option(inner) | Self::Vec(inner) => inner.find_unsupported(),
            Self::Result(ok, err) => ok.find_unsupported().or_else(|| err.find_unsupported()),
            Self::Tuple(elems) => elems.iter().find_map(Self::find_unsupported),
            Self::Unsupported(raw) => Some(raw.as_str()),
        }
    }
}

/// Supported startup `init()` signature forms in `src/server/*.gob`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RpcInitKind {
    Unit,
    ResultUnitString,
    FailedString,
}

/// Discovered startup `init()` hook in a server module (never exposed as an RPC route).
#[derive(Debug, Clone, PartialEq, Eq)]
struct RpcInitHook {
    module: String,
    file: PathBuf,
    kind: RpcInitKind,
}

/// Validated candidate RPC endpoint discovered under `src/server/*.gob`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcExport {
    pub module: String,
    pub func: String,
    pub file: PathBuf,
    pub param_types: Vec<MvpRpcType>,
    pub ret_type: MvpRpcType,
    /// Optional `E` when the endpoint declares `with(Failed[E])` instead of returning `Result[T, E]`.
    pub failed_err_type: Option<MvpRpcType>,
}

/// Output paths produced by [`build_web_app`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebBuildArtifacts {
    pub dist_dir: PathBuf,
    pub client_wasm: PathBuf,
    pub index_html: PathBuf,
    pub app_js: PathBuf,
    pub rpc_dispatch_gob: Option<PathBuf>,
    pub rpc_server_bin: Option<PathBuf>,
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
/// Excludes `init()` hooks (which run once at worker startup instead of being exposed as RPC routes).
#[cfg(test)]
pub fn collect_rpc_exports(server_dir: &Path) -> Result<Vec<RpcExport>> {
    Ok(collect_rpc_exports_and_inits(server_dir)?.0)
}

fn is_string_type_expr(ty: &TypeExpr) -> bool {
    match &ty.kind {
        TypeExprKind::Prim(PrimType::String) => true,
        TypeExprKind::Named { name, args } => {
            name.rsplit("::").next().unwrap_or(name.as_str()) == "String" && args.is_empty()
        }
        _ => false,
    }
}

fn validate_rpc_init_hook(file_name: &str, mod_name: &str, f: &FnDecl) -> Result<RpcInitKind> {
    if !f.params.is_empty() {
        bail!(
            "{file_name}: startup hook `{mod_name}::init` must take 0 parameters, found {}",
            f.params.len()
        );
    }
    let mut has_failed_string = false;
    for eff in &f.effects {
        let short = eff.name.rsplit("::").next().unwrap_or(eff.name.as_str());
        match short {
            "Console" | "Fs" | "Io" | "Sys" => {}
            "Failed" => {
                if has_failed_string {
                    bail!(
                        "{file_name}: startup hook `{mod_name}::init` declares multiple `Failed[...]` effects"
                    );
                }
                let is_string_err = eff.args.len() == 1 && is_string_type_expr(&eff.args[0]);
                if !is_string_err {
                    bail!(
                        "{file_name}: startup hook `{mod_name}::init` only supports `with(Failed[String])`"
                    );
                }
                has_failed_string = true;
            }
            other => {
                bail!(
                    "{file_name}: startup hook `{mod_name}::init` effect `{other}` is not allowed (allowed subset of `Io`, `Sys`, `Failed[String]`)"
                );
            }
        }
    }
    let is_unit_ret = matches!(f.ret_type.kind, TypeExprKind::Unit);
    let is_result_unit_string = match &f.ret_type.kind {
        TypeExprKind::Named { name, args }
            if name.rsplit("::").next().unwrap_or(name.as_str()) == "Result"
                && args.len() == 2 =>
        {
            matches!(args[0].kind, TypeExprKind::Unit) && is_string_type_expr(&args[1])
        }
        _ => false,
    };
    if has_failed_string {
        if !is_unit_ret {
            bail!(
                "{file_name}: startup hook `{mod_name}::init` with `Failed[String]` must return `()`"
            );
        }
        Ok(RpcInitKind::FailedString)
    } else if is_result_unit_string {
        Ok(RpcInitKind::ResultUnitString)
    } else if is_unit_ret {
        Ok(RpcInitKind::Unit)
    } else {
        bail!(
            "{file_name}: startup hook `{mod_name}::init` has unsupported return type `{}` (expected `()` or `Result[(), String]`)",
            f.ret_type.display_raw()
        )
    }
}

fn collect_rpc_exports_and_inits(server_dir: &Path) -> Result<(Vec<RpcExport>, Vec<RpcInitHook>)> {
    if !server_dir.is_dir() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut files = Vec::new();
    collect_gob_files_sorted(server_dir, &mut files)?;

    let mut exports = Vec::new();
    let mut init_hooks = Vec::new();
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
            if f.name == "init" {
                let kind = validate_rpc_init_hook(&file_name, &mod_name, f)?;
                init_hooks.push(RpcInitHook {
                    module: mod_name.clone(),
                    file: file.clone(),
                    kind,
                });
                continue;
            }
            let failed_err_ty =
                validate_rpc_fn_signature(&file_name, &mod_name, f, &types, &enums)?;
            exports.push(RpcExport {
                module: mod_name.clone(),
                func: f.name.clone(),
                file: file.clone(),
                param_types: f
                    .params
                    .iter()
                    .map(|p| MvpRpcType::from_type_expr(&p.ty, &mod_name, &types, &enums))
                    .collect(),
                ret_type: MvpRpcType::from_type_expr(&f.ret_type, &mod_name, &types, &enums),
                failed_err_type: failed_err_ty
                    .as_ref()
                    .map(|te| MvpRpcType::from_type_expr(te, &mod_name, &types, &enums)),
            });
        }
    }
    init_hooks.sort_by(|a, b| a.module.cmp(&b.module));
    Ok((exports, init_hooks))
}

fn validate_rpc_fn_signature<'a>(
    file_name: &str,
    mod_name: &str,
    f: &'a FnDecl,
    types: &BTreeMap<String, &TypeDecl>,
    enums: &BTreeMap<String, &EnumDecl>,
) -> Result<Option<&'a TypeExpr>> {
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
    let mut failed_err_ty: Option<&'a TypeExpr> = None;
    for eff in &f.effects {
        let short = eff.name.rsplit("::").next().unwrap_or(eff.name.as_str());
        if short != "Failed" {
            continue;
        }
        if eff.args.len() != 1 {
            bail!(
                "{file_name}: RPC endpoint `/{mod_name}/{}` effect `Failed` must specify exactly one error type (`with(Failed[E])`)",
                f.name
            );
        }
        if failed_err_ty.is_some() {
            bail!(
                "{file_name}: RPC endpoint `/{mod_name}/{}` declares multiple `Failed[...]` effects (only one is supported at RPC boundary)",
                f.name
            );
        }
        if let TypeExprKind::Named { name, args } = &f.ret_type.kind
            && name.rsplit("::").next().unwrap_or(name.as_str()) == "Result"
            && args.len() == 2
        {
            bail!(
                "{file_name}: RPC endpoint `/{mod_name}/{}` cannot combine `Result[T, E]` return type with `with(Failed[E])` (use one or the other)",
                f.name
            );
        }
        let mut err_visiting = BTreeSet::new();
        validate_msgpack_type_expr(&eff.args[0], types, enums, &mut err_visiting).with_context(
            || {
                format!(
                    "{file_name}: RPC endpoint `/{mod_name}/{}` `Failed` error type is not MessagePack-serializable",
                    f.name
                )
            },
        )?;
        failed_err_ty = Some(&eff.args[0]);
    }
    Ok(failed_err_ty)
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

struct CodecGen {
    type_decls: BTreeMap<(String, String), TypeDecl>,
    enum_decls: BTreeMap<(String, String), EnumDecl>,
    emitted: BTreeMap<String, String>,
    mod_helpers: BTreeMap<String, Vec<String>>,
}

impl CodecGen {
    fn new(mod_sources: &BTreeMap<String, String>) -> Result<Self> {
        let mut type_decls = BTreeMap::new();
        let mut enum_decls = BTreeMap::new();
        for (mod_name, raw) in mod_sources {
            let ast = parse_source(mod_name, raw).map_err(|diags| {
                let rendered: String = diags.iter().map(|d| d.format_human()).collect();
                anyhow::anyhow!("failed to parse server module `{mod_name}`:\n{rendered}")
            })?;
            for item in ast.items {
                match item {
                    Item::Type(td) => {
                        type_decls.insert((mod_name.clone(), td.name.clone()), td);
                    }
                    Item::Enum(en) => {
                        enum_decls.insert((mod_name.clone(), en.name.clone()), en);
                    }
                    _ => {}
                }
            }
        }
        Ok(Self {
            type_decls,
            enum_decls,
            emitted: BTreeMap::new(),
            mod_helpers: BTreeMap::new(),
        })
    }

    fn resolve_nested_ty(&self, module: &str, ty: &TypeExpr) -> MvpRpcType {
        let mut types = BTreeMap::new();
        let mut enums = BTreeMap::new();
        for ((m, n), td) in &self.type_decls {
            if m == module {
                types.insert(n.clone(), td);
            }
        }
        for ((m, n), en) in &self.enum_decls {
            if m == module {
                enums.insert(n.clone(), en);
            }
        }
        MvpRpcType::from_type_expr(ty, module, &types, &enums)
    }

    fn ensure_codec(&mut self, ty: &MvpRpcType) -> Result<String> {
        if let Some(bad) = ty.find_unsupported() {
            bail!("unsupported RPC type `{bad}`");
        }
        let key = ty.codec_key();
        if matches!(
            ty,
            MvpRpcType::Unit
                | MvpRpcType::Bool
                | MvpRpcType::I64
                | MvpRpcType::F64
                | MvpRpcType::String
                | MvpRpcType::Bytes
        ) || self.emitted.contains_key(&key)
        {
            return Ok(key);
        }
        // Insert placeholder first so recursive types terminate cleanly.
        self.emitted.insert(key.clone(), String::new());
        let gty = ty.gob_type_name();

        let code = match ty {
            MvpRpcType::Option(inner) => {
                let ik = self.ensure_codec(inner)?;
                if matches!(inner.as_ref(), MvpRpcType::Option(_)) {
                    format!(
                        r#"fn _mp_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{
  if pos >= len(bs) {{ return Err("unexpected EOF reading Option"); }}
  if bs[pos] == 0xc0u8 {{
    Ok((None, pos + 1usize))
  }} else {{
    match _mp_expect_array_len(bs, pos, 1usize) {{
      Err(e) -> Err(e),
      Ok(p0) -> match _mp_dec_{ik}(bs, p0) {{
        Err(e) -> Err(e),
        Ok((v, p1)) -> Ok((Some(v), p1)),
      }},
    }}
  }}
}}

fn _mp_enc_{key}(out: Vec[u8], opt: {gty}) -> Vec[u8] {{
  match opt {{
    None -> out.push(0xc0u8),
    Some(v) -> _mp_enc_{ik}(out.push(0x91u8), v),
  }}
}}
"#
                    )
                } else {
                    format!(
                        r#"fn _mp_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{
  if pos >= len(bs) {{ return Err("unexpected EOF reading Option"); }}
  if bs[pos] == 0xc0u8 {{
    Ok((None, pos + 1usize))
  }} else {{
    match _mp_dec_{ik}(bs, pos) {{
      Err(e) -> Err(e),
      Ok((v, p1)) -> Ok((Some(v), p1)),
    }}
  }}
}}

fn _mp_enc_{key}(out: Vec[u8], opt: {gty}) -> Vec[u8] {{
  match opt {{
    None -> out.push(0xc0u8),
    Some(v) -> _mp_enc_{ik}(out, v),
  }}
}}
"#
                    )
                }
            }
            MvpRpcType::Result(ok_ty, err_ty) => {
                let ok_k = self.ensure_codec(ok_ty)?;
                let err_k = self.ensure_codec(err_ty)?;
                format!(
                    r#"fn _mp_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{
  match _mp_expect_array_len(bs, pos, 2usize) {{
    Err(e) -> Err(e),
    Ok(p0) -> match _mp_dec_i64(bs, p0) {{
      Err(e) -> Err(e),
      Ok((tag, p1)) -> match tag {{
        0 -> match _mp_dec_{ok_k}(bs, p1) {{
          Err(e) -> Err(e),
          Ok((v, p2)) -> Ok((Ok(v), p2)),
        }},
        1 -> match _mp_dec_{err_k}(bs, p1) {{
          Err(e) -> Err(e),
          Ok((e_val, p2)) -> Ok((Err(e_val), p2)),
        }},
        _ -> Err("invalid Result tag"),
      }},
    }},
  }}
}}

fn _mp_enc_{key}(out: Vec[u8], r: {gty}) -> Vec[u8] {{
  match r {{
    Ok(v) -> _mp_enc_{ok_k}(out.push(0x92u8).push(0x00u8), v),
    Err(e_val) -> _mp_enc_{err_k}(out.push(0x92u8).push(0x01u8), e_val),
  }}
}}
"#
                )
            }
            MvpRpcType::Vec(elem) => {
                let ek = self.ensure_codec(elem)?;
                let egty = elem.gob_type_name();
                format!(
                    r#"fn _mp_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{
  match _mp_read_array_len(bs, pos) {{
    Err(e) -> Err(e),
    Ok((count, p0)) -> {{
      if count > len(bs) - p0 {{
        Err("array length exceeds remaining input")
      }} else {{
        let init_vec: Vec[{egty}] = vec::with_capacity[{egty}](count);
        let init_res: Result[Vec[{egty}], String] = Ok(init_vec);
        let final_st = (0usize..count).fold((init_res, p0), |st, _i| {{
          let (acc_res, cur_p) = st;
          match acc_res {{
            Err(e) -> (Err(e), cur_p),
            Ok(acc) -> match _mp_dec_{ek}(bs, cur_p) {{
              Err(e) -> (Err(e), cur_p),
              Ok((item, next_p)) -> (Ok(acc.push(item)), next_p),
            }},
          }}
        }});
        let (res_vec, end_p) = final_st;
        match res_vec {{
          Ok(xs) -> Ok((xs, end_p)),
          Err(e) -> Err(e),
        }}
      }}
    }},
  }}
}}

fn _mp_enc_{key}(out: Vec[u8], xs: {gty}) -> Vec[u8] {{
  let with_hdr = _mp_push_array_len(out, len(xs));
  xs.fold(with_hdr, |acc, elem| _mp_enc_{ek}(acc, elem))
}}
"#
                )
            }
            MvpRpcType::Tuple(elems) => {
                let mut elem_keys = Vec::with_capacity(elems.len());
                for elem in elems {
                    elem_keys.push(self.ensure_codec(elem)?);
                }
                let mut dec_body = format!(
                    "  match _mp_expect_array_len(bs, pos, {}usize) {{\n    Err(e) -> Err(e),\n    Ok(p0) -> {{\n",
                    elems.len()
                );
                let mut indent = "      ".to_string();
                let mut names = Vec::with_capacity(elems.len());
                for (i, ek) in elem_keys.iter().enumerate() {
                    let np = i + 1;
                    dec_body.push_str(&format!("{indent}match _mp_dec_{ek}(bs, p{i}) {{\n"));
                    dec_body.push_str(&format!("{indent}  Err(e) -> Err(e),\n"));
                    dec_body.push_str(&format!("{indent}  Ok((f{i}, p{np})) -> {{\n"));
                    indent.push_str("    ");
                    names.push(format!("f{i}"));
                }
                dec_body.push_str(&format!(
                    "{indent}Ok((({}), p{}))\n",
                    names.join(", "),
                    elems.len()
                ));
                for _ in 0..elems.len() {
                    indent.truncate(indent.len() - 4);
                    dec_body.push_str(&format!("{indent}  }},\n{indent}}}\n"));
                }
                dec_body.push_str("    },\n  }\n");

                let pat = names.join(", ");
                let mut enc_body = format!(
                    "  let ({pat}) = v;\n  let o0 = _mp_push_array_len(out, {}usize);\n",
                    elems.len()
                );
                for (i, ek) in elem_keys.iter().enumerate() {
                    let ni = i + 1;
                    enc_body.push_str(&format!("  let o{ni} = _mp_enc_{ek}(o{i}, f{i});\n"));
                }
                enc_body.push_str(&format!("  o{}\n", elems.len()));

                format!(
                    "fn _mp_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n{dec_body}}}\n\nfn _mp_enc_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n{enc_body}}}\n"
                )
            }
            MvpRpcType::NamedType { module, name } => {
                let td = self
                    .type_decls
                    .get(&(module.clone(), name.clone()))
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("missing type definition `{module}::{name}`"))?;
                let mut fields = Vec::with_capacity(td.fields.len());
                for f in &td.fields {
                    let fty = self.resolve_nested_ty(module, &f.ty);
                    let fk = self.ensure_codec(&fty)?;
                    fields.push((f.name.clone(), f.ty.display_raw(), fk));
                }
                // Emit nominal record constructor inside `mod <module>` where `<name>` is in scope.
                let ctor_params: Vec<String> = fields
                    .iter()
                    .enumerate()
                    .map(|(i, (_, raw_ty, _))| format!("f{i}: {raw_ty}"))
                    .collect();
                let ctor_args: Vec<String> = fields
                    .iter()
                    .enumerate()
                    .map(|(i, (fname, _, _))| format!("{fname}: f{i}"))
                    .collect();
                self.mod_helpers
                    .entry(module.clone())
                    .or_default()
                    .push(format!(
                        "fn _mp_ctor_{name}({}) -> {name} {{\n  {name}({})\n}}",
                        ctor_params.join(", "),
                        ctor_args.join(", ")
                    ));

                let mut dec_body = format!(
                    "  match _mp_expect_array_len(bs, pos, {}usize) {{\n    Err(e) -> Err(e),\n    Ok(p0) -> {{\n",
                    fields.len()
                );
                let mut indent = "      ".to_string();
                let mut call_args = Vec::with_capacity(fields.len());
                for (i, (_, _, fk)) in fields.iter().enumerate() {
                    let np = i + 1;
                    dec_body.push_str(&format!("{indent}match _mp_dec_{fk}(bs, p{i}) {{\n"));
                    dec_body.push_str(&format!("{indent}  Err(e) -> Err(e),\n"));
                    dec_body.push_str(&format!("{indent}  Ok((f{i}, p{np})) -> {{\n"));
                    indent.push_str("    ");
                    call_args.push(format!("f{i}"));
                }
                dec_body.push_str(&format!(
                    "{indent}Ok(({module}::_mp_ctor_{name}({}), p{}))\n",
                    call_args.join(", "),
                    fields.len()
                ));
                for _ in 0..fields.len() {
                    indent.truncate(indent.len() - 4);
                    dec_body.push_str(&format!("{indent}  }},\n{indent}}}\n"));
                }
                dec_body.push_str("    },\n  }\n");

                let mut enc_body = format!(
                    "  let o0 = _mp_push_array_len(out, {}usize);\n",
                    fields.len()
                );
                for (i, (fname, _, fk)) in fields.iter().enumerate() {
                    let ni = i + 1;
                    enc_body.push_str(&format!("  let o{ni} = _mp_enc_{fk}(o{i}, v.{fname});\n"));
                }
                enc_body.push_str(&format!("  o{}\n", fields.len()));

                format!(
                    "fn _mp_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{\n{dec_body}}}\n\nfn _mp_enc_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{\n{enc_body}}}\n"
                )
            }
            MvpRpcType::NamedEnum { module, name } => {
                let en = self
                    .enum_decls
                    .get(&(module.clone(), name.clone()))
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("missing enum definition `{module}::{name}`"))?;
                let mut dec_arms = String::new();
                let mut enc_arms = String::new();
                let mut tag_arms = String::new();
                let mut helper_fns = Vec::new();
                let mut var_payload_infos = Vec::new();

                for (tag, var) in en.variants.iter().enumerate() {
                    let mut pinfo = Vec::with_capacity(var.payloads.len());
                    for pf in &var.payloads {
                        let pty = self.resolve_nested_ty(module, &pf.ty);
                        let pk = self.ensure_codec(&pty)?;
                        pinfo.push((pf.name.clone(), pf.ty.display_raw(), pk));
                    }
                    if pinfo.is_empty() {
                        helper_fns.push(format!(
                            "fn _mp_ctor_{name}_{tag}() -> {name} {{\n  {name}::{}\n}}",
                            var.name
                        ));
                        tag_arms.push_str(&format!("    {name}::{} -> {tag},\n", var.name));
                    } else {
                        let params: Vec<String> = pinfo
                            .iter()
                            .enumerate()
                            .map(|(i, (_, raw_ty, _))| format!("f{i}: {raw_ty}"))
                            .collect();
                        let ctor_args: Vec<String> = pinfo
                            .iter()
                            .enumerate()
                            .map(|(i, (opt_n, _, _))| match opt_n {
                                Some(n) => format!("{n}: f{i}"),
                                None => format!("f{i}"),
                            })
                            .collect();
                        helper_fns.push(format!(
                            "fn _mp_ctor_{name}_{tag}({}) -> {name} {{\n  {name}::{}({})\n}}",
                            params.join(", "),
                            var.name,
                            ctor_args.join(", ")
                        ));
                        let wild: Vec<&str> = (0..pinfo.len()).map(|_| "_").collect();
                        tag_arms.push_str(&format!(
                            "    {name}::{}({}) -> {tag},\n",
                            var.name,
                            wild.join(", ")
                        ));
                        let ret_tys: Vec<String> =
                            pinfo.iter().map(|(_, raw_ty, _)| raw_ty.clone()).collect();
                        let names: Vec<String> = (0..pinfo.len()).map(|i| format!("f{i}")).collect();
                        let tup_ret = if ret_tys.len() == 1 {
                            ret_tys[0].clone()
                        } else {
                            format!("({})", ret_tys.join(", "))
                        };
                        let tup_val = if names.len() == 1 {
                            names[0].clone()
                        } else {
                            format!("({})", names.join(", "))
                        };
                        let catch_all = if en.variants.len() > 1 {
                            "\n    _ -> None,"
                        } else {
                            ""
                        };
                        helper_fns.push(format!(
                            "fn _mp_get_{name}_{tag}(v: {name}) -> Option[{tup_ret}] {{\n  match v {{\n    {name}::{}({}) -> Some({tup_val}),{catch_all}\n  }}\n}}",
                            var.name,
                            names.join(", ")
                        ));
                    }
                    var_payload_infos.push((tag, var.name.clone(), pinfo));
                }
                helper_fns.push(format!(
                    "fn _mp_tag_{name}(v: {name}) -> i64 {{\n  match v {{\n{tag_arms}  }}\n}}"
                ));
                self.mod_helpers
                    .entry(module.clone())
                    .or_default()
                    .extend(helper_fns);

                for (tag, _vname, pinfo) in var_payload_infos {
                    let expected_len = 1 + pinfo.len();
                    if pinfo.is_empty() {
                        dec_arms.push_str(&format!(
                            "        {tag} -> if count != 1usize {{ Err(\"invalid variant arity\") }} else {{ Ok(({module}::_mp_ctor_{name}_{tag}(), p1)) }},\n"
                        ));
                        enc_arms.push_str(&format!(
                            "    {tag} -> _mp_enc_i64(_mp_push_array_len(out, 1usize), {tag}),\n"
                        ));
                    } else {
                        dec_arms.push_str(&format!(
                            "        {tag} -> if count != {expected_len}usize {{\n          Err(\"invalid variant arity\")\n        }} else {{\n"
                        ));
                        let mut indent = "          ".to_string();
                        let mut names = Vec::with_capacity(pinfo.len());
                        for (i, (_, _, pk)) in pinfo.iter().enumerate() {
                            let prev_p = i + 1;
                            let next_p = i + 2;
                            dec_arms.push_str(&format!(
                                "{indent}match _mp_dec_{pk}(bs, p{prev_p}) {{\n"
                            ));
                            dec_arms.push_str(&format!("{indent}  Err(e) -> Err(e),\n"));
                            dec_arms.push_str(&format!("{indent}  Ok((f{i}, p{next_p})) -> {{\n"));
                            indent.push_str("    ");
                            names.push(format!("f{i}"));
                        }
                        dec_arms.push_str(&format!(
                            "{indent}Ok(({module}::_mp_ctor_{name}_{tag}({}), p{}))\n",
                            names.join(", "),
                            pinfo.len() + 1
                        ));
                        for _ in 0..pinfo.len() {
                            indent.truncate(indent.len() - 4);
                            dec_arms.push_str(&format!("{indent}  }},\n{indent}}}\n"));
                        }
                        dec_arms.push_str("        },\n");

                        let pat = if names.len() == 1 {
                            names[0].clone()
                        } else {
                            format!("({})", names.join(", "))
                        };
                        enc_arms.push_str(&format!(
                            "    {tag} -> match {module}::_mp_get_{name}_{tag}(v) {{\n      Some({pat}) -> {{\n        let o0 = _mp_enc_i64(_mp_push_array_len(out, {expected_len}usize), {tag});\n"
                        ));
                        for (i, (_, _, pk)) in pinfo.iter().enumerate() {
                            let ni = i + 1;
                            enc_arms.push_str(&format!(
                                "        let o{ni} = _mp_enc_{pk}(o{i}, f{i});\n"
                            ));
                        }
                        enc_arms.push_str(&format!(
                            "        o{}\n      }},\n      None -> out,\n    }},\n",
                            pinfo.len()
                        ));
                    }
                }
                format!(
                    r#"fn _mp_dec_{key}(bs: Vec[u8], pos: usize) -> Result[({gty}, usize), String] {{
  match _mp_read_array_len(bs, pos) {{
    Err(e) -> Err(e),
    Ok((count, p0)) -> if count < 1usize {{
      Err("empty enum variant array")
    }} else {{
      match _mp_dec_i64(bs, p0) {{
        Err(e) -> Err(e),
        Ok((tag, p1)) -> match tag {{
{dec_arms}          _ -> Err("unknown enum variant tag"),
        }},
      }}
    }},
  }}
}}

fn _mp_enc_{key}(out: Vec[u8], v: {gty}) -> Vec[u8] {{
  match {module}::_mp_tag_{name}(v) {{
{enc_arms}    _ -> out,
  }}
}}
"#
                )
            }
            _ => unreachable!(),
        };

        self.emitted.insert(key.clone(), code);
        Ok(key)
    }
}

/// Generates deterministic pure-Gobln `<dist_dir>/__rpc_dispatch.gob` source for `exports` and startup `init_hooks`.
fn generate_rpc_dispatch_source(exports: &[RpcExport], init_hooks: &[RpcInitHook]) -> Result<String> {
    let mut mod_sources: BTreeMap<String, String> = BTreeMap::new();
    for exp in exports {
        if !mod_sources.contains_key(&exp.module) {
            let raw = fs::read_to_string(&exp.file)
                .with_context(|| format!("failed to read server module `{}`", exp.file.display()))?;
            mod_sources.insert(exp.module.clone(), raw);
        }
    }
    for hook in init_hooks {
        if !mod_sources.contains_key(&hook.module) {
            let raw = fs::read_to_string(&hook.file)
                .with_context(|| format!("failed to read server module `{}`", hook.file.display()))?;
            mod_sources.insert(hook.module.clone(), raw);
        }
    }

    let mut codec_gen = CodecGen::new(&mod_sources)?;
    let mut dispatch_arms = String::new();
    for exp in exports {
        let route = format!("{}/{}", exp.module, exp.func);
        let unsupported = exp
            .param_types
            .iter()
            .chain(std::iter::once(&exp.ret_type))
            .find_map(MvpRpcType::find_unsupported);
        if let Some(bad_ty) = unsupported {
            dispatch_arms.push_str(&format!(
                "    \"{route}\" -> Err(\"RPC `{route}` uses unsupported type `{bad_ty}`\"),\n"
            ));
            continue;
        }
        let mut pkeys = Vec::with_capacity(exp.param_types.len());
        for pty in &exp.param_types {
            pkeys.push(codec_gen.ensure_codec(pty)?);
        }
        let (encode_ty, is_result_envelope) = if let Some(ref err_ty) = exp.failed_err_type {
            (
                MvpRpcType::Result(Box::new(exp.ret_type.clone()), Box::new(err_ty.clone())),
                true,
            )
        } else {
            (
                exp.ret_type.clone(),
                matches!(exp.ret_type, MvpRpcType::Result(_, _)),
            )
        };
        let ret_key = codec_gen.ensure_codec(&encode_ty)?;

        dispatch_arms.push_str(&format!("    \"{route}\" -> {{\n"));
        dispatch_arms.push_str(&format!(
            "      match _mp_expect_array_len(body, args_start, {}usize) {{\n",
            exp.param_types.len()
        ));
        dispatch_arms.push_str("        Err(e) -> Err(e),\n");
        dispatch_arms.push_str("        Ok(p0) -> {\n");
        let mut arg_names = Vec::with_capacity(exp.param_types.len());
        let mut indent = "          ".to_string();
        for (idx, pkey) in pkeys.iter().enumerate() {
            let next_p = idx + 1;
            let arg_name = format!("arg{idx}");
            dispatch_arms.push_str(&format!("{indent}match _mp_dec_{pkey}(body, p{idx}) {{\n"));
            dispatch_arms.push_str(&format!("{indent}  Err(e) -> Err(e),\n"));
            dispatch_arms.push_str(&format!("{indent}  Ok(({arg_name}, p{next_p})) -> {{\n"));
            indent.push_str("    ");
            arg_names.push(arg_name);
        }
        dispatch_arms.push_str(&format!(
            "{indent}if p{} != len(body) {{\n{indent}  Err(\"trailing bytes in RPC payload\")\n{indent}}} else {{\n",
            exp.param_types.len()
        ));
        if let Some(ref err_ty) = exp.failed_err_type {
            let res_gty = MvpRpcType::Result(
                Box::new(exp.ret_type.clone()),
                Box::new(err_ty.clone()),
            )
            .gob_type_name();
            dispatch_arms.push_str(&format!(
                "{indent}  let res: {res_gty} = Failed::catch(|| {}::{}({}));\n",
                exp.module,
                exp.func,
                arg_names.join(", ")
            ));
        } else {
            dispatch_arms.push_str(&format!(
                "{indent}  let res = {}::{}({});\n",
                exp.module,
                exp.func,
                arg_names.join(", ")
            ));
        }
        if is_result_envelope {
            // Return Result[T, E] envelope directly (`[0, v]` / `[1, e]`) without double-wrapping.
            dispatch_arms.push_str(&format!(
                "{indent}  let empty_hdr: Vec[u8] = vec::new[u8]();\n"
            ));
            dispatch_arms.push_str(&format!(
                "{indent}  Ok(_mp_enc_{ret_key}(empty_hdr, res))\n"
            ));
        } else {
            dispatch_arms.push_str(&format!(
                "{indent}  let header: Vec[u8] = [0x92u8, 0x00u8];\n"
            ));
            dispatch_arms.push_str(&format!(
                "{indent}  Ok(_mp_enc_{ret_key}(header, res))\n"
            ));
        }
        dispatch_arms.push_str(&format!("{indent}}}\n"));
        for _ in 0..exp.param_types.len() {
            indent.truncate(indent.len() - 4);
            dispatch_arms.push_str(&format!("{indent}  }},\n{indent}}}\n"));
        }
        dispatch_arms.push_str("        },\n");
        dispatch_arms.push_str("      }\n");
        dispatch_arms.push_str("    },\n");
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
        if let Some(helpers) = codec_gen.mod_helpers.get(mod_name) {
            out.push('\n');
            for h in helpers {
                for line in h.lines() {
                    out.push_str("  ");
                    out.push_str(line);
                    out.push('\n');
                }
                out.push('\n');
            }
        }
        out.push_str("}\n\n");
    }

    out.push_str(MSGPACK_GOB_HELPERS);
    for code in codec_gen.emitted.values() {
        out.push('\n');
        out.push_str(code);
    }
    out.push_str("\nfn _dispatch(route: String, body: Vec[u8], args_start: usize) -> Result[Vec[u8], String] with(Io, Sys) {\n");
    out.push_str("  match route {\n");
    out.push_str(&dispatch_arms);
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
"#,
    );
    for hook in init_hooks {
        let m = &hook.module;
        match hook.kind {
            RpcInitKind::Unit => {
                out.push_str(&format!("  {m}::init();\n"));
            }
            RpcInitKind::ResultUnitString => {
                out.push_str(&format!(
                    r#"  match {m}::init() {{
    Ok(_) -> (),
    Err(msg) -> {{
      Console::eprintln("[rpc] init failed: {{msg}}");
      Sys::exit(1i32);
    }},
  }};
"#
                ));
            }
            RpcInitKind::FailedString => {
                out.push_str(&format!(
                    r#"  match Failed::catch(|| {m}::init()) {{
    Ok(_) -> (),
    Err(msg) -> {{
      Console::eprintln("[rpc] init failed: {{msg}}");
      Sys::exit(1i32);
    }},
  }};
"#
                ));
            }
        }
    }
    out.push_str(
        r#"  let max_frame = 16777216usize;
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
                Err(msg) -> {
                  Console::eprintln("[rpc] frame decode error: {msg}");
                  _encode_protocol_err(msg)
                },
                Ok(p0) -> match _mp_dec_string(frame, p0) {
                  Err(msg) -> {
                    Console::eprintln("[rpc] route decode error: {msg}");
                    _encode_protocol_err(msg)
                  },
                  Ok((route, args_start)) -> match _dispatch(route, frame, args_start) {
                    Ok(ok_bytes) -> ok_bytes,
                    Err(msg) -> {
                      Console::eprintln("[rpc] {route}: {msg}");
                      _encode_protocol_err(msg)
                    },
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

fn _mp_read_array_len(bs: Vec[u8], pos: usize) -> Result[(usize, usize), String] {
  if pos >= len(bs) {
    return Err("unexpected EOF reading array header");
  }
  let tag = bs[pos];
  if tag >= 0x90u8 && tag <= 0x9fu8 {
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
  }
}

fn _mp_push_array_len(out: Vec[u8], count: usize) -> Vec[u8] {
  if count <= 15usize {
    out.push((0x90u64 | widen[u64](count)) as u8)
  } else if count <= 65535usize {
    _mp_push_be_u16(out.push(0xdcu8), widen[u64](count))
  } else {
    _mp_push_be_u32(out.push(0xddu8), widen[u64](count))
  }
}

fn _mp_expect_array_len(bs: Vec[u8], pos: usize, expected: usize) -> Result[usize, String] {
  match _mp_read_array_len(bs, pos) {
    Err(e) -> Err(e),
    Ok((count, next_pos)) -> if count != expected {
      Err("RPC argument arity mismatch")
    } else {
      Ok(next_pos)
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
        // Close stdin first so the worker exits cleanly on EOF, with a bounded fallback kill.
        self.stdin.take();
        self.stdout.take();
        if let Some(mut child) = self.child.take() {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => break,
                    Ok(None) => {
                        if std::time::Instant::now() >= deadline {
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
            }
        }
    }
}

/// Builds a [`RpcRegistry`] backed by a persistent `<dist_dir>/rpc_server` worker process.
pub fn build_rpc_registry(artifacts: &WebBuildArtifacts) -> Result<RpcRegistry> {
    let Some(rpc_server_bin) = artifacts.rpc_server_bin.as_ref() else {
        return Ok(RpcRegistry::new());
    };
    let worker = Arc::new(Mutex::new(RpcWorker::new(rpc_server_bin.clone())));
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

fn resolve_client_entry(
    project_root: &Path,
    resolved: &ResolvedConfig,
    frontend_only: bool,
) -> Result<PathBuf> {
    if !frontend_only || resolved.web.client_entry != "src/client/app.gob" {
        return Ok(project_root.join(&resolved.web.client_entry));
    }
    let primary = project_root.join("src/app.gob");
    if primary.is_file() {
        return Ok(primary);
    }
    let fallback = project_root.join("src/client/app.gob");
    if fallback.is_file() {
        return Ok(fallback);
    }
    bail!(
        "web-frontend project missing client entrypoint (expected `src/app.gob` or `src/client/app.gob`)"
    )
}

/// Validates boundaries, compiles the reactor client to `<dist_dir>/client.wasm`, writes
/// bootstrap `index.html` + `app.js`, and (unless `frontend_only`) compiles `<dist_dir>/rpc_server`.
pub fn build_web_app(
    project_root: &Path,
    resolved: &ResolvedConfig,
    error_format: ErrorFormat,
    frontend_only: bool,
) -> Result<WebBuildArtifacts> {
    let server_dir = project_root.join(&resolved.web.server_dir);
    let client_entry = resolve_client_entry(project_root, resolved, frontend_only)?;
    let dist_dir = project_root.join(&resolved.web.dist_dir);

    let (rpc_exports, rpc_inits) = if frontend_only {
        if server_dir.is_dir() {
            let mut server_files = Vec::new();
            collect_gob_files_sorted(&server_dir, &mut server_files)?;
            if !server_files.is_empty() {
                bail!(
                    "kind = \"web-frontend\" does not support server RPC endpoints under `{}` (use `kind = \"web-fullstack\"` instead)",
                    resolved.web.server_dir
                );
            }
        }
        (Vec::new(), Vec::new())
    } else {
        collect_rpc_exports_and_inits(&server_dir)?
    };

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

    let has_main = ast
        .items
        .iter()
        .any(|it| matches!(it, Item::Fn(f) if f.name == "main"));
    if has_main {
        let kind_label = if frontend_only {
            "web-frontend"
        } else {
            "web-fullstack"
        };
        bail!(
            "{kind_label} client `{client_name}` must use reactor mode (omit `fn main()` and export `gob_mount`, `gob_dispatch`, and `gob_on_rpc`)"
        );
    }

    let (compile_name, compile_src, compile_ast) = if has_manual_client_entrypoints(&ast) {
        (client_name.clone(), client_src, ast)
    } else {
        let mut parsed_server_asts: BTreeMap<PathBuf, Program> = BTreeMap::new();
        for exp in &rpc_exports {
            if !parsed_server_asts.contains_key(&exp.file) {
                let sname = exp.file.display().to_string();
                let ssrc = fs::read_to_string(&exp.file)
                    .with_context(|| format!("failed to read server module `{sname}`"))?;
                let sast = parse_source(&sname, &ssrc).map_err(|diags| {
                    let rendered: String = diags.iter().map(|d| d.format_human()).collect();
                    anyhow::anyhow!("failed to parse server module `{sname}`:\n{rendered}")
                })?;
                parsed_server_asts.insert(exp.file.clone(), sast);
            }
        }
        let mut rpc_specs: Vec<RpcEndpointAst<'_>> = Vec::with_capacity(rpc_exports.len());
        for exp in &rpc_exports {
            let sast = &parsed_server_asts[&exp.file];
            let Some(fn_decl) = sast.items.iter().find_map(|it| match it {
                Item::Fn(f) if f.name == exp.func => Some(f),
                _ => None,
            }) else {
                bail!(
                    "RPC endpoint `{}/{}` missing from `{}`",
                    exp.module,
                    exp.func,
                    exp.file.display()
                );
            };
            rpc_specs.push(RpcEndpointAst {
                module: &exp.module,
                func: &exp.func,
                ast: sast,
                fn_decl,
            });
        }
        let gen_src = generate_client_entry_source(&client_src, &ast, &rpc_specs)?;
        fs::create_dir_all(&dist_dir)
            .with_context(|| format!("failed to create `{}`", dist_dir.display()))?;
        let gen_path = dist_dir.join("__client_entry.gob");
        fs::write(&gen_path, &gen_src)
            .with_context(|| format!("failed to write `{}`", gen_path.display()))?;
        let gen_name = gen_path.display().to_string();
        let gen_ast = match parse_source(&gen_name, &gen_src) {
            Ok(p) => p,
            Err(diags) => {
                print_diagnostics(&diags, error_format);
                bail!("failed to parse generated client entry `{gen_name}`");
            }
        };
        (gen_name, gen_src, gen_ast)
    };

    let typed = match check_program(&compile_name, &compile_src, &compile_ast) {
        Ok(t) => t,
        Err(diags) => {
            print_diagnostics(&diags, error_format);
            bail!("client typecheck failed for `{compile_name}`");
        }
    };
    let export_names: Vec<String> = CLIENT_REACTOR_EXPORTS
        .iter()
        .filter(|&&name| typed.functions.iter().any(|f| f.name == name))
        .map(|&name| name.to_string())
        .collect();
    let ir = lower_program_for_reactor(&typed, &export_names).map_err(|errs| {
        anyhow::anyhow!("failed to lower client reactor `{compile_name}`: {}", errs.join("; "))
    })?;
    let wasm = emit_wasm_reactor(&ir);

    let pkg_name = resolved.package.name.as_deref().unwrap_or("Gobln App");
    write_bootstrap_assets(&dist_dir, pkg_name)
        .with_context(|| format!("failed to write bootstrap assets to `{}`", dist_dir.display()))?;
    let client_wasm = dist_dir.join("client.wasm");
    fs::write(&client_wasm, wasm)
        .with_context(|| format!("failed to write `{}`", client_wasm.display()))?;

    let (rpc_dispatch_gob, rpc_server_bin) = if frontend_only {
        (None, None)
    } else {
        let rpc_dispatch_gob = dist_dir.join("__rpc_dispatch.gob");
        let rpc_src = generate_rpc_dispatch_source(&rpc_exports, &rpc_inits)?;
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
            None,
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
        (Some(rpc_dispatch_gob), Some(rpc_server_bin))
    };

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

/// Builds a `web-fullstack` or `web-frontend` project and starts `gobln_rt_web::WebServer` on `[web].bind`.
pub fn run_web_app(
    project_root: &Path,
    resolved: &ResolvedConfig,
    error_format: ErrorFormat,
    frontend_only: bool,
) -> Result<()> {
    let artifacts = build_web_app(project_root, resolved, error_format, frontend_only)?;
    let registry = if frontend_only {
        RpcRegistry::new()
    } else {
        build_rpc_registry(&artifacts)?
    };

    let server = WebServer::new(
        ServerConfig {
            bind_addr: resolved.web.bind.clone(),
            static_dir: artifacts.dist_dir.clone(),
            ..ServerConfig::default()
        },
        registry,
    );
    if frontend_only {
        println!(
            "Serving `{}` on http://{} (frontend-only)",
            artifacts.dist_dir.display(),
            resolved.web.bind,
        );
    } else {
        println!(
            "Serving `{}` on http://{} ({} RPC route(s) validated)",
            artifacts.dist_dir.display(),
            resolved.web.bind,
            artifacts.rpc_exports.len()
        );
    }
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
