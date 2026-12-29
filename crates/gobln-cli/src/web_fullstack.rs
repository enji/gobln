//! `kind = "web-fullstack"` project orchestration: RPC boundary validation,
//! client effect guard, Wasm client compilation, `target/web/` bootstrap, and server launch.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use gobln_ir::{lower_program, lower_program_for_reactor};
use gobln_rt_web::{RpcError, RpcRegistry, ServerConfig, WebServer, write_bootstrap_assets};
use gobln_syntax::ast::{
    EnumDecl, FnDecl, Item, Program, TypeDecl, TypeExpr, TypeExprKind, UseItem, UseKind,
};
use gobln_syntax::{parse_source, parse_stdlib_source};
use gobln_syntax::stdlib::stdlib_module_path_for_file;
use gobln_typeck::check_program;
use gobln_wasm::{emit_wasm, emit_wasm_reactor};

use crate::config::ResolvedConfig;
use crate::{ErrorFormat, print_diagnostics};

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

/// Validated candidate RPC endpoint discovered under `src/server/*.gob`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcExport {
    pub module: String,
    pub func: String,
    pub file: PathBuf,
}

/// Output paths produced by [`build_web_fullstack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebBuildArtifacts {
    pub dist_dir: PathBuf,
    pub client_wasm: PathBuf,
    pub index_html: PathBuf,
    pub app_js: PathBuf,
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

/// Validates server RPC boundaries, compiles `client_entry` to `<dist_dir>/client.wasm`,
/// and writes deterministic bootstrap `index.html` + `app.js` assets.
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

    Ok(WebBuildArtifacts {
        index_html: dist_dir.join("index.html"),
        app_js: dist_dir.join("app.js"),
        client_wasm,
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
    let mut registry = RpcRegistry::new();
    for exp in &artifacts.rpc_exports {
        let endpoint = format!("/_rpc/{}/{}", exp.module, exp.func);
        registry
            .register(&exp.module, &exp.func, move |_, _| {
                Err(RpcError::Internal(format!(
                    "server RPC endpoint `{endpoint}` runtime dispatch is not yet wired"
                )))
            })
            .map_err(|e| anyhow::anyhow!(e))?;
    }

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
}
