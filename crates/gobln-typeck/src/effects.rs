use std::collections::{HashMap, HashSet};

use gobln_syntax::Span;
use gobln_syntax::ast::{
    EffectAliasDecl, EffectDecl, EffectRef, Expr, ExprKind, ExternBlock, HandleArm, Pattern,
    PatternKind, Stmt, TypeExpr,
};
use gobln_syntax::diagnostic::{
    E0201_EFFECT_MISMATCH, E0202_TYPE_MISMATCH, E0203_UNDEFINED_SYMBOL, E0204_DUPLICATE_DEFINITION,
    E0206_ARITY_MISMATCH, E0208_INVALID_OPERATION, E0211_INVALID_CONTINUATION,
    E0213_INVALID_CONTRACT, E0214_INVALID_FFI,
};

use crate::checker::{ReturnScope, TypeChecker, TypeSymbol};
use crate::typed_ast::{
    TypedBlock, TypedContract, TypedEffectHandler, TypedEffectOpArm, TypedExpr, TypedExprKind,
    TypedFailedHandler, TypedFn, TypedMatchArm, TypedPattern, TypedPatternKind,
};
use crate::types::{
    EffectDef, EffectId, EffectOpSig, ExternFnDef, ExternFnId, FnId, FnSig, Ty, TypeId,
};

/// Active `Failed[E]` capture scope introduced by `handle Failed[E].raise`, `context(...)`, or `catch`.
#[derive(Debug, Clone)]
pub(crate) enum FailedCaptureScope {
    /// Captures any `Failed[E]` and records all concrete `E` encountered inside the block.
    Any(Vec<Ty>),
    /// Captures only `Failed[target]`.
    Specific(Ty),
}

/// Standard non-parameterized built-in effects that can be used directly or via `std.io` / `std.shell` / `std.sys` / `std.async`.
pub const STANDARD_HOST_EFFECTS: &[&str] = &["Console", "Fs", "Clock", "Shell", "Sys", "Async"];

impl<'a> TypeChecker<'a> {
    pub(crate) fn is_c_repr_ty(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Unit
            | Ty::I32
            | Ty::I64
            | Ty::U8
            | Ty::U16
            | Ty::U32
            | Ty::U64
            | Ty::Usize
            | Ty::F32
            | Ty::F64
            | Ty::Bool
            | Ty::RawPtr => true,
            Ty::OutBuf(inner) => self.is_c_repr_ty(inner),
            Ty::Struct(id) => self.structs.get(id.0).is_some_and(|s| s.is_c_repr),
            Ty::Enum(id) => self.enums.get(id.0).is_some_and(|e| {
                e.variants
                    .iter()
                    .all(|v| v.payloads.iter().all(|p| matches!(p, Ty::Unit)))
            }),
            _ => false,
        }
    }

    /// Registers a user or stdlib `effect Name { fn op(...) -> ...; }` declaration.
    pub(crate) fn register_effect_decl(&mut self, ed: &EffectDecl, is_builtin: bool) {
        if self.effect_names.contains_key(&ed.name) || self.effect_aliases.contains_key(&ed.name) {
            if !is_builtin {
                self.diagnostics.push(self.diag(
                    E0204_DUPLICATE_DEFINITION,
                    format!("duplicate effect definition `{}`", ed.name),
                    ed.span,
                ));
            }
            return;
        }
        let id = EffectId(self.effects.len());
        self.ast_path.push(format!("effect:{}", ed.name));
        let mut ops = Vec::new();
        let mut seen_ops = HashSet::new();
        for sig in &ed.ops {
            if !seen_ops.insert(sig.name.clone()) {
                self.diagnostics.push(self.diag(
                    E0204_DUPLICATE_DEFINITION,
                    format!("duplicate operation `{}` in effect `{}`", sig.name, ed.name),
                    sig.span,
                ));
            }
            let params = sig
                .params
                .iter()
                .map(|p| (p.name.clone(), self.resolve_type_expr(&p.ty)))
                .collect();
            let ret = self.resolve_type_expr(&sig.ret_type);
            ops.push(EffectOpSig {
                name: sig.name.clone(),
                params,
                ret,
                span: sig.span,
            });
        }
        self.ast_path.pop();
        self.effect_names.insert(ed.name.clone(), id);
        self.effects.push(EffectDef {
            id,
            name: ed.name.clone(),
            is_builtin,
            ops,
            span: ed.span,
        });
    }

    /// Registers a user or stdlib effect composition alias `effect Alias = A + B;`.
    pub(crate) fn register_effect_alias_decl(&mut self, ea: &EffectAliasDecl, is_builtin: bool) {
        if self.effect_names.contains_key(&ea.name) || self.effect_aliases.contains_key(&ea.name) {
            if !is_builtin {
                self.diagnostics.push(self.diag(
                    E0204_DUPLICATE_DEFINITION,
                    format!("duplicate effect definition `{}`", ea.name),
                    ea.span,
                ));
            }
            return;
        }
        self.effect_aliases.insert(ea.name.clone(), ea.clone());
    }

    /// Validates and recursively flattens all registered effect aliases into deduplicated primitive effect sets.
    /// Detects cyclic definitions (`effect A = B; effect B = A;`) and undefined member effects.
    pub(crate) fn resolve_all_effect_aliases(&mut self) {
        let mut alias_names: Vec<String> = self.effect_aliases.keys().cloned().collect();
        alias_names.sort();
        let mut cycle_reported: HashSet<String> = HashSet::new();
        for name in alias_names {
            if !self.expanded_effect_aliases.contains_key(&name) {
                let mut visiting = Vec::new();
                let expanded =
                    self.expand_effect_alias_dfs(&name, &mut visiting, &mut cycle_reported);
                self.expanded_effect_aliases.insert(name, expanded);
            }
        }
    }

    fn expand_effect_alias_dfs(
        &mut self,
        name: &str,
        visiting: &mut Vec<String>,
        cycle_reported: &mut HashSet<String>,
    ) -> Vec<String> {
        if let Some(cached) = self.expanded_effect_aliases.get(name) {
            return cached.clone();
        }
        let Some(decl) = self.effect_aliases.get(name).cloned() else {
            return Vec::new();
        };
        visiting.push(name.to_string());
        let mut flat = Vec::new();
        for member in &decl.members {
            if member.name == "Failed" {
                flat.push(self.resolve_effect_ref(member));
            } else if matches!(member.name.as_str(), "Diverge" | "Ffi" | "Sys") {
                if !member.args.is_empty() {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "effect `{}` expects 0 type arguments, found {}",
                                member.name,
                                member.args.len()
                            ),
                            member.span,
                        )
                        .with_expected("0")
                        .with_actual(member.args.len().to_string()),
                    );
                }
                flat.push(member.name.clone());
            } else if self.effect_names.contains_key(&member.name) {
                flat.push(self.resolve_effect_ref(member));
            } else if self.effect_aliases.contains_key(&member.name) {
                if !member.args.is_empty() {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "effect alias `{}` expects 0 type arguments, found {}",
                                member.name,
                                member.args.len()
                            ),
                            member.span,
                        )
                        .with_expected("0")
                        .with_actual(member.args.len().to_string()),
                    );
                }
                if let Some(pos) = visiting.iter().position(|v| v == &member.name) {
                    if cycle_reported.insert(name.to_string()) {
                        let mut cycle_chain: Vec<String> = visiting[pos..].to_vec();
                        cycle_chain.push(member.name.clone());
                        self.diagnostics.push(
              self
                .diag(
                  E0201_EFFECT_MISMATCH,
                  format!("cyclic effect alias definition: {}", cycle_chain.join(" -> ")),
                  decl.span,
                )
                .with_hint("Break the cycle so effect aliases compose acyclic primitive effects."),
            );
                    }
                } else {
                    let sub = self.expand_effect_alias_dfs(&member.name, visiting, cycle_reported);
                    flat.extend(sub);
                }
            } else {
                self.diagnostics.push(
          self
            .diag(
              E0203_UNDEFINED_SYMBOL,
              format!("undefined effect `{}` in effect alias `{}`", member.name, decl.name),
              member.span,
            )
            .with_hint("Declare the effect or import it from a module before composing it in an effect alias."),
        );
            }
        }
        visiting.pop();
        flat.sort();
        flat.dedup();
        self.expanded_effect_aliases
            .insert(name.to_string(), flat.clone());
        flat
    }

    /// Resolves and flattens a `with(...)` list of `EffectRef`s into a canonical, deduplicated
    /// list of primitive effect strings (erasing all effect aliases).
    pub(crate) fn resolve_effect_list(&mut self, refs: &[EffectRef]) -> Vec<String> {
        let mut flat = Vec::new();
        for er in refs {
            let canon = self
                .type_aliases
                .get(&er.name)
                .cloned()
                .unwrap_or_else(|| er.name.clone());
            if er.args.is_empty()
                && let Some(expanded) = self.expanded_effect_aliases.get(&canon).cloned()
            {
                flat.extend(expanded);
            } else {
                flat.push(self.resolve_effect_ref(er));
            }
        }
        flat.sort();
        flat.dedup();
        flat
    }

    /// Registers an `extern "C" { fn ...; }` block with mandatory `with(Ffi)` effect isolation
    /// and C-ABI (`CRepr` / primitive) type checks.
    pub(crate) fn register_extern_block(&mut self, ext: &ExternBlock) {
        if ext.abi != "C" {
            self.diagnostics.push(
                self.diag(
                    E0214_INVALID_FFI,
                    format!(
                        "unsupported extern ABI `\"{}\"` (only `extern \"C\"` is supported)",
                        ext.abi
                    ),
                    ext.span,
                )
                .with_expected("`extern \"C\"`")
                .with_actual(format!("`extern \"{}\"`", ext.abi)),
            );
        }
        for sig in &ext.fns {
            if self.extern_fn_names.contains_key(&sig.name)
                || self.fn_overloads.contains_key(&sig.name)
            {
                self.diagnostics.push(self.diag(
                    E0204_DUPLICATE_DEFINITION,
                    format!("duplicate extern function definition `{}`", sig.name),
                    sig.span,
                ));
                continue;
            }
            let mut params = Vec::new();
            for p in &sig.params {
                let pty = self.resolve_type_expr(&p.ty);
                if pty != Ty::Error && !self.is_c_repr_ty(&pty) {
                    self.diagnostics.push(
            self
              .diag(
                E0214_INVALID_FFI,
                format!(
                  "parameter `{}` of `extern \"C\"` function `{}` has non-FFI-safe type `{}`",
                  p.name,
                  sig.name,
                  self.ty_str(&pty)
                ),
                p.span,
              )
              .with_hint("Use a C primitive (`i32`, `i64`, `u64`, `f32`, `f64`, `bool`) or a `type` with `derive(CRepr)`."),
          );
                }
                params.push((p.name.clone(), pty));
            }
            let ret = self.resolve_type_expr(&sig.ret_type);
            if ret != Ty::Error && !self.is_c_repr_ty(&ret) {
                self.diagnostics.push(
                    self.diag(
                        E0214_INVALID_FFI,
                        format!(
                            "return type `{}` of `extern \"C\"` function `{}` is not FFI-safe",
                            self.ty_str(&ret),
                            sig.name
                        ),
                        sig.span,
                    )
                    .with_hint("Use `()`, a C primitive, or a `type` with `derive(CRepr)`."),
                );
            }
            let id = ExternFnId(self.extern_fns.len());
            self.extern_fn_names.insert(sig.name.clone(), id);
            self.extern_fns.push(ExternFnDef {
                id,
                abi: ext.abi.clone(),
                name: sig.name.clone(),
                params,
                ret,
                span: sig.span,
            });
        }
    }

    /// Validates that all fields of a `derive(CRepr)` struct are C-ABI compatible.
    pub(crate) fn validate_c_repr_struct(&mut self, sid: TypeId, span: Span) {
        let sdef = self.structs[sid.0].clone();
        for (fname, fty) in &sdef.fields {
            if *fty != Ty::Error && !self.is_c_repr_ty(fty) {
                self.diagnostics.push(
          self
            .diag(
              E0214_INVALID_FFI,
              format!(
                "`derive(CRepr)` on `{}` requires C-ABI-compatible fields, but field `{fname}` has type `{}`",
                sdef.name,
                self.ty_str(fty)
              ),
              span,
            )
            .with_hint("Use C primitives (`i32`, `i64`, `u64`, `f32`, `f64`, `bool`) or nested `derive(CRepr)` types."),
        );
            }
        }
    }

    /// Resolves an `EffectRef` into its canonical effect string (and records `Failed[E]` inner type).
    pub(crate) fn resolve_effect_ref(&mut self, er: &EffectRef) -> String {
        if er.name == "Failed" {
            if er.args.len() != 1 {
                self.diagnostics.push(
                    self.diag(
                        E0206_ARITY_MISMATCH,
                        format!(
                            "`Failed[E]` expects 1 type argument, found {}",
                            er.args.len()
                        ),
                        er.span,
                    )
                    .with_expected("1")
                    .with_actual(er.args.len().to_string()),
                );
                return "Failed[<error>]".to_string();
            }
            let err_ty = self.resolve_type_expr(&er.args[0]);
            let key = self.failed_effect_key(&err_ty);
            self.failed_effect_tys.insert(key.clone(), err_ty);
            return key;
        }
        if !er.args.is_empty() {
            let mut resolved_args = Vec::with_capacity(er.args.len());
            for a in &er.args {
                let t = self.resolve_type_expr(a);
                resolved_args.push(self.ty_str(&t));
            }
            return format!("{}[{}]", er.name, resolved_args.join(", "));
        }
        er.name.clone()
    }

    pub(crate) fn failed_effect_key(&self, err_ty: &Ty) -> String {
        format!("Failed[{}]", self.ty_str(err_ty))
    }

    /// Checks that `eff` is available in the active effect set (or captured by an enclosing `handle`/`context`/`catch`).
    pub(crate) fn require_effect(&mut self, eff: &str, callee_desc: &str, span: Span) {
        self.require_effect_with_actual(eff, None, callee_desc, span);
    }

    pub(crate) fn require_effect_with_actual(
        &mut self,
        eff: &str,
        callee_effects: Option<&[String]>,
        callee_desc: &str,
        span: Span,
    ) {
        if self.in_pure_contract {
            self.diagnostics.push(
        self
          .diag(
            E0213_INVALID_CONTRACT,
            format!(
              "contract expression (`requires`/`ensures`) must be pure, cannot invoke `{callee_desc}` with effect `{eff}`"
            ),
            span,
          )
          .with_expected("pure boolean expression")
          .with_actual(format!("with({eff})")),
      );
            return;
        }

        // If `eff` is `Failed[E]`, check active `Failed` capture scopes (`handle`, `context`, `catch`).
        if let Some(err_ty) = self.failed_effect_tys.get(eff).cloned()
            && self.try_capture_failed(&err_ty)
        {
            return;
        }

        if !self.current_effects.contains(eff) {
            let mut caller_effs: Vec<_> = self.current_effects.iter().cloned().collect();
            caller_effs.sort();
            let exp_effs = if caller_effs.is_empty() {
                "pure (no effects)".to_string()
            } else {
                format!("with({})", caller_effs.join(", "))
            };
            let act_effs = match callee_effects {
                Some(all) if !all.is_empty() => format!("with({})", all.join(", ")),
                _ => format!("with({eff})"),
            };
            self.diagnostics.push(
        self
          .diag(
            E0201_EFFECT_MISMATCH,
            format!("cannot invoke `{callee_desc}` which requires effect `{eff}`"),
            span,
          )
          .with_expected(exp_effs)
          .with_actual(act_effs)
          .with_hint(format!(
            "Add `{eff}` to the enclosing function's `with(...)` clause or handle it with `handle`."
          )),
      );
            return;
        }

        for used in &mut self.used_effects_stack {
            used.insert(eff.to_string());
        }
    }

    /// Attempts to satisfy `Failed[err_ty]` via an enclosing `handle Failed`, `context(...)`, or `catch` scope.
    fn try_capture_failed(&mut self, err_ty: &Ty) -> bool {
        for scope in self.failed_capture_stack.iter_mut().rev() {
            match scope {
                FailedCaptureScope::Specific(target) => {
                    if target == err_ty {
                        return true;
                    }
                }
                FailedCaptureScope::Any(captured) => {
                    if !captured.contains(err_ty) {
                        captured.push(err_ty.clone());
                    }
                    return true;
                }
            }
        }
        false
    }

    pub(crate) fn require_failed_ty(&mut self, err_ty: &Ty, callee_desc: &str, span: Span) {
        let key = self.failed_effect_key(err_ty);
        self.failed_effect_tys.insert(key.clone(), err_ty.clone());
        self.require_effect(&key, callee_desc, span);
    }

    /// Checks postfix `expr?` (Try / Propagate) and `Result.or_fail(expr)`, promoting `Result[T, E]` to `T with(Failed[E])`.
    pub(crate) fn check_try_expr(
        &mut self,
        inner: &Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        self.check_result_propagate(inner, expected, "postfix `?`", true, span)
    }

    fn infer_ambient_failed_err_ty(&self) -> Option<Ty> {
        for scope in self.failed_capture_stack.iter().rev() {
            if let FailedCaptureScope::Specific(t) = scope {
                return Some(t.clone());
            }
        }
        let mut active: Vec<(&String, &Ty)> = self
            .current_effects
            .iter()
            .filter_map(|e| self.failed_effect_tys.get(e).map(|t| (e, t)))
            .collect();
        active.sort_by(|a, b| a.0.cmp(b.0));
        if active.len() == 1 {
            Some(active[0].1.clone())
        } else {
            None
        }
    }

    fn check_result_propagate(
        &mut self,
        inner: &Expr,
        expected: Option<&Ty>,
        desc: &str,
        is_try_op: bool,
        span: Span,
    ) -> TypedExpr {
        let exp_ok = expected.cloned().unwrap_or(Ty::Unknown);
        let exp_err = self.infer_ambient_failed_err_ty().unwrap_or(Ty::Unknown);
        let expected_res = if exp_ok != Ty::Unknown || exp_err != Ty::Unknown {
            Some(Ty::Result(Box::new(exp_ok), Box::new(exp_err)))
        } else {
            None
        };

        let mut typed_res = self.check_expr(inner, expected_res.as_ref());
        let resolved = self.resolve_ty(&typed_res.ty);
        match resolved {
            Ty::Result(ok_ty, err_ty) => {
                let ok_ty = *ok_ty;
                let mut err_ty = *err_ty;
                if err_ty == Ty::Unknown
                    && let Some(amb) = self.infer_ambient_failed_err_ty()
                {
                    err_ty = amb;
                    typed_res.ty = Ty::Result(Box::new(ok_ty.clone()), Box::new(err_ty.clone()));
                }
                self.require_failed_ty(&err_ty, desc, span);
                TypedExpr {
                    kind: TypedExprKind::ResultOrFail {
                        res: Box::new(typed_res),
                        ok_ty: ok_ty.clone(),
                        err_ty,
                    },
                    ty: ok_ty,
                    span,
                }
            }
            Ty::Option(inner_ty) if is_try_op => {
                let actual_str = self.ty_str(&Ty::Option(inner_ty));
                self.diagnostics.push(
          self
            .diag(
              E0202_TYPE_MISMATCH,
              "`Option[T]` には直接 `?` を適用できません。`Option::ok_or(opt, err)?` でエラー型を指定してください",
              typed_res.span,
            )
            .with_expected("Result[T, E]")
            .with_actual(actual_str)
            .with_hint(
              "Use `Option::ok_or(opt, err)?` or `opt.(Option::ok_or)(err)?` to convert `Option[T]` to `Result[T, E]` first.",
            ),
        );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
            Ty::Error => TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            },
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "{desc} expects `Result[T, E]`, found `{}`",
                            self.ty_str(&other)
                        ),
                        typed_res.span,
                    )
                    .with_expected("Result[T, E]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    /// Checks Phase 4 special calls:
    /// - `Failed.raise(err)`
    /// - `Result.or_fail(res)`
    /// - `context("msg") { ... }`
    /// - `catch { ... }`
    /// - `Async.all(a, b)`, `Async.race(a, b)`, `Async.timeout(ms) { -> ... }`
    /// - Effect operation calls `Eff.op(args)`
    /// - `extern "C"` FFI calls (requiring `with(Ffi)`)
    pub(crate) fn try_check_phase4_call(
        &mut self,
        fn_name: &str,
        type_args: &[gobln_syntax::ast::TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        // 1. `Failed.raise(err)` / `Failed.fail(err)`
        if fn_name == "Failed::raise" || fn_name == "Failed::fail" {
            if args.len() != 1 {
                self.diagnostics.push(
                    self.diag(
                        E0206_ARITY_MISMATCH,
                        format!("`{fn_name}` expects 1 argument, found {}", args.len()),
                        span,
                    )
                    .with_expected("1")
                    .with_actual(args.len().to_string()),
                );
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: expected.cloned().unwrap_or(Ty::Error),
                    span,
                });
            }
            let typed_err = self.check_expr(&args[0], None);
            let err_ty = typed_err.ty.clone();
            if err_ty != Ty::Error {
                self.require_failed_ty(&err_ty, fn_name, span);
            }
            // `Failed.raise` / `Failed.fail` diverges into early return (bottom type `!`),
            // coercing cleanly into any expected branch or return type.
            return Some(TypedExpr {
                kind: TypedExprKind::FailedRaise {
                    err: Box::new(typed_err),
                    err_ty,
                },
                ty: Ty::Never,
                span,
            });
        }

        // 1b. `error.new(kind: ErrorKind, message: String) -> Error` and `error.other(message: String) -> Error`
        if fn_name == "error::new" || fn_name == "error::other" {
            let Some(&TypeSymbol::Struct(err_sid)) = self.type_names.get("Error") else {
                return None;
            };
            let Some(&TypeSymbol::Enum(kind_eid)) = self.type_names.get("ErrorKind") else {
                return None;
            };
            let kind_ty = Ty::Enum(kind_eid);
            let err_ty = Ty::Struct(err_sid);
            let (kind_expr, msg_expr) = if fn_name == "error::new" {
                if args.len() != 2 {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`error::new` expects 2 arguments `(kind, message)`, found {}",
                                args.len()
                            ),
                            span,
                        )
                        .with_expected("2")
                        .with_actual(args.len().to_string()),
                    );
                    return Some(TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: err_ty,
                        span,
                    });
                }
                let k = self.check_expr(&args[0], Some(&kind_ty));
                self.expect_ty_match(&kind_ty, &k.ty, k.span, "first argument to `error::new`");
                let m = self.check_expr(&args[1], Some(&Ty::String));
                self.expect_ty_match(
                    &Ty::String,
                    &m.ty,
                    m.span,
                    "second argument to `error::new`",
                );
                (k, m)
            } else {
                if args.len() != 1 {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`error::other` expects 1 argument `(message)`, found {}",
                                args.len()
                            ),
                            span,
                        )
                        .with_expected("1")
                        .with_actual(args.len().to_string()),
                    );
                    return Some(TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: err_ty,
                        span,
                    });
                }
                let other_tag = self.enums[kind_eid.0]
                    .variants
                    .iter()
                    .find(|v| v.name == "Other")
                    .map(|v| v.tag)
                    .unwrap_or(10);
                let k = TypedExpr {
                    kind: TypedExprKind::EnumCtor {
                        enum_id: kind_eid,
                        tag: other_tag,
                        args: Vec::new(),
                    },
                    ty: kind_ty,
                    span,
                };
                let m = self.check_expr(&args[0], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &m.ty, m.span, "argument to `error::other`");
                (k, m)
            };
            let none_cause = TypedExpr {
                kind: TypedExprKind::OptionNone,
                ty: Ty::Option(Box::new(Ty::String)),
                span,
            };
            return Some(TypedExpr {
                kind: TypedExprKind::NominalTuple {
                    type_id: err_sid,
                    fields: vec![kind_expr, msg_expr, none_cause],
                },
                ty: err_ty,
                span,
            });
        }

        // 2. `Result.or_fail(res)`
        if fn_name == "Result::or_fail" {
            if args.len() != 1 {
                self.diagnostics.push(
                    self.diag(
                        E0206_ARITY_MISMATCH,
                        format!("`Result::or_fail` expects 1 argument, found {}", args.len()),
                        span,
                    )
                    .with_expected("1")
                    .with_actual(args.len().to_string()),
                );
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            return Some(self.check_result_propagate(
                &args[0],
                expected,
                "Result::or_fail",
                false,
                span,
            ));
        }

        // 2b. `Option.ok_or(opt, err) -> Result[T, E]`
        if fn_name == "Option::ok_or" {
            if args.len() != 2 {
                self.diagnostics.push(
                    self.diag(
                        E0206_ARITY_MISMATCH,
                        format!(
                            "`Option::ok_or` expects 2 arguments `(opt, err)`, found {}",
                            args.len()
                        ),
                        span,
                    )
                    .with_expected("2")
                    .with_actual(args.len().to_string()),
                );
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let (exp_opt, exp_err) = match expected {
                Some(Ty::Result(t, e)) => (
                    (t.as_ref() != &Ty::Unknown).then(|| Ty::Option(t.clone())),
                    (e.as_ref() != &Ty::Unknown).then_some(e.as_ref()),
                ),
                _ => (None, None),
            };
            let typed_opt = self.check_expr(&args[0], exp_opt.as_ref());
            let typed_err = self.check_expr(&args[1], exp_err);
            let resolved_opt_ty = self.resolve_ty(&typed_opt.ty);
            let err_ty = self.resolve_ty(&typed_err.ty);
            match resolved_opt_ty {
                Ty::Option(ok_ty) => {
                    let ok_ty = *ok_ty;
                    return Some(TypedExpr {
                        kind: TypedExprKind::OptionOkOr {
                            opt: Box::new(typed_opt),
                            err: Box::new(typed_err),
                            ok_ty: ok_ty.clone(),
                            err_ty: err_ty.clone(),
                        },
                        ty: Ty::Result(Box::new(ok_ty), Box::new(err_ty)),
                        span,
                    });
                }
                Ty::Error => {
                    return Some(TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: Ty::Error,
                        span,
                    });
                }
                other => {
                    self.diagnostics.push(
                        self.diag(
                            E0202_TYPE_MISMATCH,
                            format!(
                                "`Option::ok_or` expects `Option[T]` as first argument, found `{}`",
                                self.ty_str(&other)
                            ),
                            typed_opt.span,
                        )
                        .with_expected("Option[T]")
                        .with_actual(self.ty_str(&other)),
                    );
                    return Some(TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: Ty::Error,
                        span,
                    });
                }
            }
        }

        // 2c. Type-directed static dispatch for `Option` / `Result` combinators:
        //     `Option.{get_or,get_or_else,and_then,or_else,map,is_some,is_none}`,
        //     `Result.{get_or,get_or_else,and_then,or_else,map,map_err,ok,err,is_ok,is_err}`,
        //     and unqualified prelude equivalents (note `map` is shared with `std::iter`).
        if let Some(res) = self.try_check_get_or_dispatch(fn_name, type_args, args, expected, span)
        {
            return Some(res);
        }

        // 3. `context("message", || { ... })`
        if fn_name == "context" {
            if args.len() != 2 {
                self.diagnostics.push(
          self
            .diag(
              E0206_ARITY_MISMATCH,
              "`context(message, || { ... })` expects 2 arguments (message and zero-parameter lambda)",
              span,
            )
            .with_hint("Write `context(\"message\", || { ... })`."),
        );
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let ExprKind::Lambda(tb) = &args[1].kind else {
                self.diagnostics.push(
          self
            .diag(
              E0202_TYPE_MISMATCH,
              "`context(message, || { ... })` expects a zero-parameter lambda as its second argument",
              args[1].span,
            )
            .with_hint("Write `context(\"message\", || { ... })`."),
        );
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            };
            if !tb.params.is_empty() {
                self.diagnostics.push(self.diag(
                    E0206_ARITY_MISMATCH,
                    "`context(message, || { ... })` expects a zero-parameter lambda",
                    tb.span,
                ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let typed_msg = self.check_expr(&args[0], Some(&Ty::String));
            self.expect_ty_match(
                &Ty::String,
                &typed_msg.ty,
                typed_msg.span,
                "`context` message",
            );

            // Resolve `Error` struct type (auto-loaded from `std.error`).
            let error_sid = match self.type_names.get("Error").copied() {
                Some(TypeSymbol::Struct(sid)) => sid,
                _ => {
                    self.diagnostics.push(
                        self.diag(
                            E0203_UNDEFINED_SYMBOL,
                            "`context(...)` requires `std::error::Error` to be in scope",
                            span,
                        )
                        .with_hint(
                            "Add `use std::error.{Error, context};` at the top of the file.",
                        ),
                    );
                    return Some(TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: Ty::Error,
                        span,
                    });
                }
            };

            let error_ty = Ty::Struct(error_sid);
            self.require_failed_ty(&error_ty, "context", span);

            // Capture all heterogeneous `Failed[E]` raised inside the body block.
            self.failed_capture_stack
                .push(FailedCaptureScope::Any(Vec::new()));
            let typed_body = self.check_block(&tb.body, expected);
            let captured_tys = match self.failed_capture_stack.pop() {
                Some(FailedCaptureScope::Any(v)) => v,
                _ => Vec::new(),
            };

            // Verify `E: Show` for every captured error type and synthesize a show helper fn for each.
            let mut captured_errs = Vec::new();
            for err_ty in captured_tys {
                let show_fn = self.synthesize_context_show_fn(&err_ty, span);
                captured_errs.push((err_ty, show_fn));
            }

            let body_ty = typed_body.ty.clone();
            return Some(TypedExpr {
                kind: TypedExprKind::ContextBlock {
                    message: Box::new(typed_msg),
                    body: typed_body,
                    error_struct_id: error_sid,
                    captured_errs,
                },
                ty: body_ty,
                span,
            });
        }

        // 4. `catch(|| { ... })` / `Failed.catch(|| { ... })`
        if fn_name == "catch" || fn_name == "Failed::catch" {
            if args.len() != 1 {
                self.diagnostics.push(
                    self.diag(
                        E0206_ARITY_MISMATCH,
                        "`catch(|| { ... })` expects 1 zero-parameter lambda argument",
                        span,
                    )
                    .with_hint("Write `catch(|| { ... })`."),
                );
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let ExprKind::Lambda(tb) = &args[0].kind else {
                self.diagnostics.push(self.diag(
                    E0202_TYPE_MISMATCH,
                    "`catch(|| { ... })` expects a zero-parameter lambda argument",
                    args[0].span,
                ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            };
            if !tb.params.is_empty() {
                self.diagnostics.push(self.diag(
                    E0206_ARITY_MISMATCH,
                    "`catch(|| { ... })` expects a zero-parameter lambda",
                    tb.span,
                ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }

            let (exp_ok, exp_err) = match expected {
                Some(Ty::Result(ok, err)) => (Some(ok.as_ref()), Some((**err).clone())),
                _ => (None, None),
            };

            self.failed_capture_stack
                .push(FailedCaptureScope::Any(Vec::new()));
            let typed_body = self.check_block(&tb.body, exp_ok);
            let captured_tys = match self.failed_capture_stack.pop() {
                Some(FailedCaptureScope::Any(v)) => v,
                _ => Vec::new(),
            };

            let err_ty = if captured_tys.len() > 1 {
                self.diagnostics.push(
          self
            .diag(
              E0202_TYPE_MISMATCH,
              format!(
                "`catch` block raises multiple distinct error types ({})",
                captured_tys.iter().map(|t| self.ty_str(t)).collect::<Vec<_>>().join(", ")
              ),
              span,
            )
            .with_hint("Wrap heterogeneous errors with `context(\"...\") { ... }` to unify them into `Failed[Error]` first."),
        );
                captured_tys[0].clone()
            } else if let Some(first) = captured_tys.first() {
                if let Some(ref ee) = exp_err
                    && *ee != Ty::Unknown
                {
                    self.expect_ty_match(ee, first, span, "`catch` error type");
                }
                first.clone()
            } else {
                exp_err.unwrap_or(Ty::Unknown)
            };

            let ok_ty = if typed_body.ty == Ty::Unknown {
                exp_ok.cloned().unwrap_or(Ty::Unit)
            } else {
                typed_body.ty.clone()
            };
            let res_ty = Ty::Result(Box::new(ok_ty.clone()), Box::new(err_ty.clone()));
            return Some(TypedExpr {
                kind: TypedExprKind::CatchBlock {
                    body: typed_body,
                    ok_ty,
                    err_ty,
                },
                ty: res_ty,
                span,
            });
        }

        // 5. Structured concurrency combinators under `with(Async)`:
        //    `Async.all(task_a, task_b)`, `Async.race(task_a, task_b)`, `Async.timeout(ms, || { ... })`
        if fn_name == "Async::all" {
            self.require_effect("Async", "Async::all", span);
            if args.len() != 2 {
                self.diagnostics.push(self.diag(
                    E0206_ARITY_MISMATCH,
                    "`Async::all(task_a, task_b)` expects 2 zero-argument function references",
                    span,
                ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let (fa, ty_a) = self.check_async_task_ref(&args[0], "Async::all");
            let (fb, ty_b) = self.check_async_task_ref(&args[1], "Async::all");
            if let (Some(task_a), Some(task_b)) = (fa, fb) {
                return Some(TypedExpr {
                    kind: TypedExprKind::AsyncAll {
                        task_a,
                        task_b,
                        ty_a: ty_a.clone(),
                        ty_b: ty_b.clone(),
                    },
                    ty: Ty::Tuple(vec![ty_a, ty_b]),
                    span,
                });
            }
            return Some(TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            });
        }

        if fn_name == "Async::race" {
            self.require_effect("Async", "Async::race", span);
            if args.len() != 2 {
                self.diagnostics.push(self.diag(
                    E0206_ARITY_MISMATCH,
                    "`Async::race(task_a, task_b)` expects 2 zero-argument function references",
                    span,
                ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let (fa, ty_a) = self.check_async_task_ref(&args[0], "Async::race");
            let (fb, ty_b) = self.check_async_task_ref(&args[1], "Async::race");
            if let (Some(task_a), Some(task_b)) = (fa, fb) {
                self.expect_ty_match(&ty_a, &ty_b, span, "`Async::race` branch types");
                return Some(TypedExpr {
                    kind: TypedExprKind::AsyncRace { task_a, task_b },
                    ty: ty_a,
                    span,
                });
            }
            return Some(TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            });
        }

        if fn_name == "Async::timeout" {
            self.require_effect("Async", "Async::timeout", span);
            if args.len() != 2 {
                self.diagnostics.push(self.diag(
          E0206_ARITY_MISMATCH,
          "`Async::timeout(ms, || { ... })` expects 1 `i64` duration argument and a zero-parameter lambda",
          span,
        ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let ExprKind::Lambda(tb) = &args[1].kind else {
                self.diagnostics.push(self.diag(
          E0202_TYPE_MISMATCH,
          "`Async::timeout(ms, || { ... })` requires a zero-argument lambda as its second argument",
          args[1].span,
        ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            };
            if !tb.params.is_empty() {
                self.diagnostics.push(self.diag(
                    E0206_ARITY_MISMATCH,
                    "`Async::timeout(ms, || { ... })` expects a zero-parameter lambda",
                    tb.span,
                ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let typed_ms = self.check_expr(&args[0], Some(&Ty::I64));
            self.expect_ty_match(
                &Ty::I64,
                &typed_ms.ty,
                typed_ms.span,
                "`Async::timeout` duration",
            );
            let exp_inner = match expected {
                Some(Ty::Option(inner)) => Some(inner.as_ref()),
                _ => None,
            };
            let typed_body = self.check_block(&tb.body, exp_inner);
            let inner_ty = typed_body.ty.clone();
            return Some(TypedExpr {
                kind: TypedExprKind::AsyncTimeout {
                    ms: Box::new(typed_ms),
                    body: typed_body,
                },
                ty: Ty::Option(Box::new(inner_ty)),
                span,
            });
        }

        if fn_name == "Async::offload" {
            self.require_effect("Async", "Async::offload", span);
            if args.len() != 1 {
                self.diagnostics.push(self.diag(
          E0206_ARITY_MISMATCH,
          "`Async::offload` expects 1 argument (zero-argument lambda `|| { ... }` or function reference)",
          span,
        ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            if let ExprKind::Lambda(tb) = &args[0].kind {
                if !tb.params.is_empty() {
                    self.diagnostics.push(self.diag(
                        E0206_ARITY_MISMATCH,
                        "`Async::offload(|| { ... })` expects a zero-parameter lambda",
                        tb.span,
                    ));
                    return Some(TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: Ty::Error,
                        span,
                    });
                }
                let typed_body = self.check_block(&tb.body, expected);
                let ty = typed_body.ty.clone();
                return Some(TypedExpr {
                    kind: TypedExprKind::AsyncOffload {
                        task_fn: None,
                        body: Some(typed_body),
                    },
                    ty,
                    span,
                });
            }
            let (fopt, rty) = self.check_async_task_ref(&args[0], "Async::offload");
            if let Some(fid) = fopt {
                return Some(TypedExpr {
                    kind: TypedExprKind::AsyncOffload {
                        task_fn: Some(fid),
                        body: None,
                    },
                    ty: rty,
                    span,
                });
            }
            return Some(TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            });
        }

        // 5b. `std.ffi` safe C ABI primitives (all require `with(Ffi)`).
        if fn_name == "Ffi::with_c_str" {
            self.require_effect("Ffi", "Ffi::with_c_str", span);
            if args.len() != 2 {
                self.diagnostics.push(self.diag(
          E0206_ARITY_MISMATCH,
          "`Ffi::with_c_str(s, |ptr| { ... })` expects 2 arguments (`String` and 1-parameter lambda)",
          span,
        ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let ExprKind::Lambda(tb) = &args[1].kind else {
                self.diagnostics.push(self.diag(
          E0202_TYPE_MISMATCH,
          "`Ffi::with_c_str(s, |ptr| { ... })` requires a 1-parameter lambda as its second argument",
          args[1].span,
        ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            };
            if tb.params.len() != 1 {
                self.diagnostics.push(self.diag(
                    E0206_ARITY_MISMATCH,
                    "`Ffi::with_c_str(s, |ptr| { ... })` expects a 1-parameter lambda",
                    tb.span,
                ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let ts = self.check_expr(&args[0], Some(&Ty::String));
            self.expect_ty_match(&Ty::String, &ts.ty, ts.span, "`Ffi::with_c_str` string");
            let ptr_param = tb.params[0].clone();
            self.push_scope();
            if ptr_param != "_" {
                self.define_var(ptr_param.clone(), Ty::RawPtr);
            }
            let body = self.check_block(&tb.body, expected);
            self.pop_scope();
            let ty = body.ty.clone();
            return Some(TypedExpr {
                kind: TypedExprKind::FfiWithCStr {
                    s: Box::new(ts),
                    ptr_param,
                    body,
                },
                ty,
                span,
            });
        }

        if fn_name == "Ffi::with_slice" {
            self.require_effect("Ffi", "Ffi::with_slice", span);
            if args.len() != 2 {
                self.diagnostics.push(self.diag(
          E0206_ARITY_MISMATCH,
          "`Ffi::with_slice(v, |ptr, len| { ... })` expects 2 arguments (`Vec[T]` and 2-parameter lambda)",
          span,
        ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let ExprKind::Lambda(tb) = &args[1].kind else {
                self.diagnostics.push(self.diag(
          E0202_TYPE_MISMATCH,
          "`Ffi::with_slice(v, |ptr, len| { ... })` requires a 2-parameter lambda as its second argument",
          args[1].span,
        ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            };
            if tb.params.len() != 2 {
                self.diagnostics.push(self.diag(
          E0206_ARITY_MISMATCH,
          "`Ffi::with_slice(v, |ptr, len| { ... })` expects a 2-parameter lambda `(ptr, len)`",
          tb.span,
        ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let tv = self.check_expr(&args[0], None);
            let elem_ty = match &tv.ty {
                Ty::Vec(inner) => (**inner).clone(),
                Ty::Error => Ty::Error,
                other => {
                    self.diagnostics.push(self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`Ffi::with_slice` expects `Vec[T]`, found `{}`",
                            self.ty_str(other)
                        ),
                        tv.span,
                    ));
                    Ty::Error
                }
            };
            let ptr_param = tb.params[0].clone();
            let len_param = tb.params[1].clone();
            self.push_scope();
            if ptr_param != "_" {
                self.define_var(ptr_param.clone(), Ty::RawPtr);
            }
            if len_param != "_" {
                self.define_var(len_param.clone(), Ty::I64);
            }
            let body = self.check_block(&tb.body, expected);
            self.pop_scope();
            let ty = body.ty.clone();
            return Some(TypedExpr {
                kind: TypedExprKind::FfiWithSlice {
                    vec: Box::new(tv),
                    elem_ty,
                    ptr_param,
                    len_param,
                    body,
                },
                ty,
                span,
            });
        }

        if fn_name == "Ffi::out_ptr" {
            self.require_effect("Ffi", "Ffi::out_ptr", span);
            if !args.is_empty() {
                self.diagnostics.push(self.diag(
                    E0206_ARITY_MISMATCH,
                    "`Ffi::out_ptr[T]()` takes 0 value arguments",
                    span,
                ));
            }
            let elem_ty = if type_args.len() == 1 {
                self.resolve_type_expr(&type_args[0])
            } else if let Some(Ty::OutBuf(inner)) = expected {
                (**inner).clone()
            } else {
                self.diagnostics.push(self.diag(
          E0202_TYPE_MISMATCH,
          "`Ffi::out_ptr[T]()` requires a type argument `[T]` or `OutBuf[T]` type annotation",
          span,
        ));
                Ty::Error
            };
            if elem_ty != Ty::Error && !self.is_c_repr_ty(&elem_ty) {
                self.diagnostics.push(self.diag(
                    E0214_INVALID_FFI,
                    format!(
                        "`Ffi::out_ptr` element type `{}` is not C-ABI compatible",
                        self.ty_str(&elem_ty)
                    ),
                    span,
                ));
            }
            return Some(TypedExpr {
                kind: TypedExprKind::FfiOutPtr {
                    elem_ty: elem_ty.clone(),
                },
                ty: Ty::OutBuf(Box::new(elem_ty)),
                span,
            });
        }

        if fn_name == "Ffi::read_out" {
            self.require_effect("Ffi", "Ffi::read_out", span);
            if args.len() != 1 {
                self.diagnostics.push(self.diag(
                    E0206_ARITY_MISMATCH,
                    "`Ffi::read_out(buf)` expects 1 `OutBuf[T]` argument",
                    span,
                ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let tb = self.check_expr(&args[0], None);
            let elem_ty = match &tb.ty {
                Ty::OutBuf(inner) => (**inner).clone(),
                Ty::Error => Ty::Error,
                other => {
                    self.diagnostics.push(self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`Ffi::read_out` expects `OutBuf[T]`, found `{}`",
                            self.ty_str(other)
                        ),
                        tb.span,
                    ));
                    Ty::Error
                }
            };
            return Some(TypedExpr {
                kind: TypedExprKind::FfiReadOut {
                    buf: Box::new(tb),
                    elem_ty: elem_ty.clone(),
                },
                ty: elem_ty,
                span,
            });
        }

        if fn_name == "Ffi::manage" {
            self.require_effect("Ffi", "Ffi::manage", span);
            if args.len() != 2 {
                self.diagnostics.push(self.diag(
                    E0206_ARITY_MISMATCH,
                    "`Ffi::manage(raw_ptr, free_fn)` expects 2 arguments",
                    span,
                ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let traw = self.check_expr(&args[0], Some(&Ty::RawPtr));
            self.expect_ty_match(
                &Ty::RawPtr,
                &traw.ty,
                traw.span,
                "`Ffi::manage` raw pointer",
            );
            let ExprKind::Var(free_name) = &args[1].kind else {
                self.diagnostics.push(self.diag(
          E0214_INVALID_FFI,
          "`Ffi::manage` second argument must be an `extern \"C\"` destructor function name",
          args[1].span,
        ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            };
            let Some(&free_extern_id) = self.extern_fn_names.get(free_name) else {
                self.diagnostics.push(self.diag(
          E0203_UNDEFINED_SYMBOL,
          format!("undefined `extern \"C\"` destructor function `{free_name}` in `Ffi::manage`"),
          args[1].span,
        ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            };
            let fdef = &self.extern_fns[free_extern_id.0];
            if fdef.params.len() != 1 || fdef.params[0].1 != Ty::RawPtr || fdef.ret != Ty::Unit {
                self.diagnostics.push(self.diag(
          E0214_INVALID_FFI,
          format!("destructor `{free_name}` in `Ffi::manage` must have signature `fn(RawPtr) -> ()`"),
          args[1].span,
        ));
            }
            return Some(TypedExpr {
                kind: TypedExprKind::FfiManage {
                    raw_ptr: Box::new(traw),
                    free_extern_id,
                },
                ty: Ty::ManagedPtr,
                span,
            });
        }

        if fn_name == "Ffi::managed_raw" {
            self.require_effect("Ffi", "Ffi::managed_raw", span);
            if args.len() != 1 {
                self.diagnostics.push(self.diag(
                    E0206_ARITY_MISMATCH,
                    "`Ffi::managed_raw(m)` expects 1 `ManagedPtr` argument",
                    span,
                ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let tm = self.check_expr(&args[0], Some(&Ty::ManagedPtr));
            self.expect_ty_match(
                &Ty::ManagedPtr,
                &tm.ty,
                tm.span,
                "`Ffi::managed_raw` argument",
            );
            return Some(TypedExpr {
                kind: TypedExprKind::FfiManagedRaw {
                    managed: Box::new(tm),
                },
                ty: Ty::RawPtr,
                span,
            });
        }

        if fn_name == "Ffi::ptr_is_null" {
            self.require_effect("Ffi", "Ffi::ptr_is_null", span);
            if args.len() != 1 {
                self.diagnostics.push(self.diag(
                    E0206_ARITY_MISMATCH,
                    "`Ffi::ptr_is_null(p)` expects 1 `RawPtr` argument",
                    span,
                ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let tp = self.check_expr(&args[0], Some(&Ty::RawPtr));
            self.expect_ty_match(&Ty::RawPtr, &tp.ty, tp.span, "`Ffi::ptr_is_null` argument");
            return Some(TypedExpr {
                kind: TypedExprKind::FfiPtrIsNull { ptr: Box::new(tp) },
                ty: Ty::Bool,
                span,
            });
        }

        // 5b. Qualified `DirEntry.path(entry)` / `DirEntry.file_name(entry)` helpers.
        if matches!(fn_name, "DirEntry::path" | "DirEntry::file_name")
            && let Some(&TypeSymbol::Struct(sid)) = self.type_names.get("DirEntry")
        {
            let field_idx = if fn_name == "DirEntry::path" { 0 } else { 1 };
            if args.len() != 1 {
                self.diagnostics.push(
                    self.diag(
                        E0206_ARITY_MISMATCH,
                        format!(
                            "`{fn_name}(entry)` expects 1 `DirEntry` argument, found {}",
                            args.len()
                        ),
                        span,
                    )
                    .with_expected("1")
                    .with_actual(args.len().to_string()),
                );
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            }
            let expected_ty = Ty::Struct(sid);
            let targ = self.check_expr(&args[0], Some(&expected_ty));
            self.expect_ty_match(
                &expected_ty,
                &targ.ty,
                targ.span,
                &format!("argument of `{fn_name}`"),
            );
            return Some(TypedExpr {
                kind: TypedExprKind::FieldAccess {
                    base: Box::new(targ),
                    type_id: sid,
                    field_idx,
                },
                ty: Ty::String,
                span,
            });
        }

        // 6. Effect operation calls (`EffectName.op_name(args)`)
        if let Some((eff_name, op_name)) = fn_name.split_once("::")
            && let Some(&effect_id) = self.effect_names.get(eff_name)
            && (!self.effects[effect_id.0].ops.is_empty()
                || !self
                    .qualified_module_fns
                    .contains_key(&(eff_name.to_string(), op_name.to_string())))
        {
            let edef = self.effects[effect_id.0].clone();
            let Some((op_idx, op_sig)) =
                edef.ops.iter().enumerate().find(|(_, o)| o.name == op_name)
            else {
                self.diagnostics.push(self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!("effect `{eff_name}` has no operation `{op_name}`"),
                    span,
                ));
                return Some(TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                });
            };
            self.require_effect(&edef.name, fn_name, span);
            if args.len() != op_sig.params.len() {
                self.diagnostics.push(
                    self.diag(
                        E0206_ARITY_MISMATCH,
                        format!(
                            "effect operation `{fn_name}` expects {} argument(s), found {}",
                            op_sig.params.len(),
                            args.len()
                        ),
                        span,
                    )
                    .with_expected(op_sig.params.len().to_string())
                    .with_actual(args.len().to_string()),
                );
            }
            let mut typed_args = Vec::with_capacity(args.len());
            for (i, a) in args.iter().enumerate() {
                let exp = op_sig.params.get(i).map(|(_, t)| t);
                if edef.name == "Fs"
                    && let Some(exp_ty) = exp
                    && self.is_path_ty(exp_ty)
                {
                    let ta = self.check_expr(a, None);
                    let normalized = self.build_as_path_expr(
                        ta,
                        a.span,
                        &format!("argument {} of `{fn_name}`", i + 1),
                    );
                    typed_args.push(normalized);
                } else {
                    let ta = self.check_expr(a, exp);
                    if let Some(exp_ty) = exp {
                        self.expect_ty_match(
                            exp_ty,
                            &ta.ty,
                            ta.span,
                            &format!("argument {} of `{fn_name}`", i + 1),
                        );
                    }
                    typed_args.push(ta);
                }
            }
            return Some(TypedExpr {
                kind: TypedExprKind::EffectOpCall {
                    effect_id,
                    effect_name: edef.name,
                    op_idx,
                    op_name: op_sig.name.clone(),
                    args: typed_args,
                },
                ty: op_sig.ret.clone(),
                span,
            });
        }

        // 7. `extern "C"` FFI call (implicitly requires `with(Ffi)`)
        if let Some(&extern_id) = self.extern_fn_names.get(fn_name) {
            self.require_effect("Ffi", fn_name, span);
            let edef = self.extern_fns[extern_id.0].clone();
            if args.len() != edef.params.len() {
                self.diagnostics.push(
                    self.diag(
                        E0206_ARITY_MISMATCH,
                        format!(
                            "extern function `{fn_name}` expects {} argument(s), found {}",
                            edef.params.len(),
                            args.len()
                        ),
                        span,
                    )
                    .with_expected(edef.params.len().to_string())
                    .with_actual(args.len().to_string()),
                );
            }
            let mut typed_args = Vec::with_capacity(args.len());
            for (i, a) in args.iter().enumerate() {
                let exp = edef.params.get(i).map(|(_, t)| t);
                let ta = self.check_expr(a, exp);
                if matches!(ta.ty, Ty::Closure(_))
                    || matches!(ta.kind, TypedExprKind::ClosureErase { .. })
                    || matches!(exp, Some(Ty::Fn { .. }))
                {
                    self.diagnostics.push(
            self
              .diag(
                E0214_INVALID_FFI,
                format!(
                  "capturing closure cannot be passed as argument {} of `extern \"C\"` function `{fn_name}`",
                  i + 1
                ),
                ta.span,
              )
              .with_hint("Extern/FFI callbacks must be non-capturing functions."),
          );
                }
                if let Some(exp_ty) = exp {
                    self.expect_ty_match(
                        exp_ty,
                        &ta.ty,
                        ta.span,
                        &format!("argument {} of extern `{fn_name}`", i + 1),
                    );
                }
                typed_args.push(ta);
            }
            return Some(TypedExpr {
                kind: TypedExprKind::ExternCall {
                    extern_id,
                    args: typed_args,
                },
                ty: edef.ret,
                span,
            });
        }

        None
    }

    fn check_async_task_ref(&mut self, arg: &Expr, combinator: &str) -> (Option<FnId>, Ty) {
        let ExprKind::Var(name) = &arg.kind else {
            self.diagnostics.push(self.diag(
                E0208_INVALID_OPERATION,
                format!("`{combinator}` expects a zero-argument function name"),
                arg.span,
            ));
            return (None, Ty::Error);
        };
        let Some(fn_id) = self.fn_overloads.get(name).and_then(|ids| {
            ids.iter()
                .copied()
                .find(|id| self.fn_sigs[id.0].params.is_empty())
                .or_else(|| ids.first().copied())
        }) else {
            self.diagnostics.push(self.diag(
                E0203_UNDEFINED_SYMBOL,
                format!("undefined task function `{name}` passed to `{combinator}`"),
                arg.span,
            ));
            return (None, Ty::Error);
        };
        let sig = self.fn_sigs[fn_id.0].clone();
        if !sig.params.is_empty() {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!("task function `{name}` passed to `{combinator}` must take 0 parameters"),
                arg.span,
            ));
        }
        for eff in &sig.effects {
            self.require_effect(eff, name, arg.span);
        }
        (Some(fn_id), sig.ret)
    }

    fn synthesize_context_show_fn(&mut self, err_ty: &Ty, span: Span) -> FnId {
        let fn_id = FnId(self.fn_sigs.len());
        let fn_name = format!("__ctx_show_{}", fn_id.0);
        self.fn_sigs.push(FnSig {
            id: fn_id,
            name: fn_name.clone(),
            params: vec![("e".to_string(), err_ty.clone())],
            ret: Ty::String,
            effects: vec![],
            span,
        });
        let var_expr = TypedExpr {
            kind: TypedExprKind::Var("e".to_string()),
            ty: err_ty.clone(),
            span,
        };
        let shown = self.build_show_expr(var_expr, span);
        self.generated_fns.push(TypedFn {
            id: fn_id,
            name: fn_name,
            params: vec![("e".to_string(), err_ty.clone())],
            ret_ty: Ty::String,
            effects: vec![],
            failed_err_tys: vec![],
            requires: vec![],
            ensures: vec![],
            body: TypedBlock {
                stmts: vec![],
                tail: Some(Box::new(shown)),
                ty: Ty::String,
                span,
            },
            span,
        });
        fn_id
    }

    /// Type-checks `handle expr { Effect.op(args) -> resume(val), Failed[E].raise(e) -> fallback }`.
    pub(crate) fn check_handle_expr(
        &mut self,
        body: &Expr,
        arms: &[HandleArm],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        self.ast_path.push("handle".to_string());
        let mut general_arm_groups: HashMap<String, Vec<&HandleArm>> = HashMap::new();
        let mut general_order: Vec<String> = Vec::new();
        let mut failed_arms: Vec<&HandleArm> = Vec::new();

        for arm in arms {
            if arm.effect_name == "Failed" {
                if arm.op_name != "raise" {
                    self.diagnostics.push(self.diag(
                        E0203_UNDEFINED_SYMBOL,
                        format!(
                            "`Failed` only defines operation `raise`, found `{}`",
                            arm.op_name
                        ),
                        arm.span,
                    ));
                    continue;
                }
                if arm.params.len() != 1 {
                    self.diagnostics.push(self.diag(
                        E0206_ARITY_MISMATCH,
                        format!(
                            "`Failed::raise` handler expects 1 parameter, found {}",
                            arm.params.len()
                        ),
                        arm.span,
                    ));
                    continue;
                }
                failed_arms.push(arm);
            } else {
                if !general_arm_groups.contains_key(&arm.effect_name) {
                    general_order.push(arm.effect_name.clone());
                }
                general_arm_groups
                    .entry(arm.effect_name.clone())
                    .or_default()
                    .push(arm);
            }
        }

        // 1. Check general effect handler arms (in the OUTER effect context!) and verify single-shot tail-resumptive `resume`.
        let outer_effects_snapshot: Vec<String> = {
            let mut v: Vec<String> = self
                .current_effects
                .iter()
                .filter(|e| {
                    !e.starts_with("Failed[") && *e != "Diverge" && *e != "Ffi" && *e != "Sys"
                })
                .cloned()
                .collect();
            v.sort();
            v
        };

        let mut typed_effect_handlers = Vec::new();
        let mut handled_general_effects = Vec::new();
        for eff_name in &general_order {
            let group = &general_arm_groups[eff_name];
            let Some(&effect_id) = self.effect_names.get(eff_name) else {
                self.diagnostics.push(self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!("undefined effect `{eff_name}` in `handle`"),
                    group[0].span,
                ));
                continue;
            };
            handled_general_effects.push(eff_name.clone());
            let edef = self.effects[effect_id.0].clone();
            let mut handled_op_map: HashMap<usize, TypedEffectOpArm> = HashMap::new();
            let mut all_free_vars: HashSet<String> = HashSet::new();

            for arm in group {
                let Some((op_idx, op_sig)) = edef
                    .ops
                    .iter()
                    .enumerate()
                    .find(|(_, o)| o.name == arm.op_name)
                else {
                    self.diagnostics.push(self.diag(
                        E0203_UNDEFINED_SYMBOL,
                        format!("effect `{eff_name}` has no operation `{}`", arm.op_name),
                        arm.span,
                    ));
                    continue;
                };
                if handled_op_map.contains_key(&op_idx) {
                    self.diagnostics.push(self.diag(
                        E0204_DUPLICATE_DEFINITION,
                        format!("duplicate handler arm for `{eff_name}::{}`", arm.op_name),
                        arm.span,
                    ));
                    continue;
                }
                if arm.params.len() != op_sig.params.len() {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "handler arm for `{eff_name}.{}` expects {} parameter(s), found {}",
                                arm.op_name,
                                op_sig.params.len(),
                                arm.params.len()
                            ),
                            arm.span,
                        )
                        .with_expected(op_sig.params.len().to_string())
                        .with_actual(arm.params.len().to_string()),
                    );
                    continue;
                }

                // Strict single-shot / tail-resumptive validation on raw arm body AST,
                // and strip tail `resume(val)` calls to obtain the value-producing AST of type `op_sig.ret`.
                let stripped_body =
                    self.validate_and_strip_tail_resume(&arm.body, eff_name, &arm.op_name);

                // Collect free variables captured from enclosing local scopes.
                let mut bound: HashSet<String> = arm.params.iter().cloned().collect();
                bound.insert("resume".to_string());
                collect_free_vars_expr(&stripped_body, &bound, &mut all_free_vars);

                // Type-check stripped arm body with params bound, expecting `op_sig.ret`.
                self.push_scope();
                let mut typed_params = Vec::with_capacity(arm.params.len());
                for (pname, (_, pty)) in arm.params.iter().zip(op_sig.params.iter()) {
                    if pname != "_" {
                        self.define_var(pname.clone(), pty.clone());
                    }
                    typed_params.push((pname.clone(), pty.clone()));
                }
                let prev_arm_effects = self.current_effects.clone();
                self.current_effects.retain(|e| !e.starts_with("Failed["));
                let prev_failed_capture = std::mem::take(&mut self.failed_capture_stack);
                self.return_scopes.push(ReturnScope::HandleArm);
                let typed_arm_body = self.check_expr(&stripped_body, Some(&op_sig.ret));
                self.return_scopes.pop();
                self.failed_capture_stack = prev_failed_capture;
                self.current_effects = prev_arm_effects;
                self.expect_ty_match(
                    &op_sig.ret,
                    &typed_arm_body.ty,
                    typed_arm_body.span,
                    &format!(
                        "`resume(...)` argument in `{eff_name}::{}` handler",
                        arm.op_name
                    ),
                );
                self.pop_scope();

                handled_op_map.insert(
                    op_idx,
                    TypedEffectOpArm {
                        op_idx,
                        op_name: op_sig.name.clone(),
                        params: typed_params,
                        body: typed_arm_body,
                        span: arm.span,
                    },
                );
            }

            // Verify all operations of `edef` are handled.
            let mut op_arms = Vec::with_capacity(edef.ops.len());
            for (op_idx, op_sig) in edef.ops.iter().enumerate() {
                if let Some(arm) = handled_op_map.remove(&op_idx) {
                    op_arms.push(arm);
                } else {
                    self.diagnostics.push(
            self
              .diag(
                E0201_EFFECT_MISMATCH,
                format!(
                  "incomplete `handle` for effect `{eff_name}`: missing operation `{}`",
                  op_sig.name
                ),
                span,
              )
              .with_hint(format!("Add a handler arm `{eff_name}::{}(...) -> resume(...)`.", op_sig.name)),
          );
                }
            }

            // Resolve captured local variables that exist in the enclosing local scopes.
            let mut captures: Vec<(String, Ty)> = all_free_vars
                .into_iter()
                .filter_map(|v| self.lookup_var(&v).map(|ty| (v, ty)))
                .collect();
            captures.sort_by(|a, b| a.0.cmp(&b.0));

            typed_effect_handlers.push(TypedEffectHandler {
                effect_id,
                effect_name: eff_name.clone(),
                captures,
                outer_effects: outer_effects_snapshot.clone(),
                op_arms,
                span,
            });
        }

        // 2. Prepare `Failed[E]` capture scopes (specific `Failed[E].raise` or inferred `Failed.raise`).
        let mut specific_failed_specs: Vec<(Option<Ty>, &HandleArm)> = Vec::new();
        let mut pushed_scopes = 0usize;
        for arm in &failed_arms {
            if arm.effect_args.is_empty() {
                specific_failed_specs.push((None, arm));
                self.failed_capture_stack
                    .push(FailedCaptureScope::Any(Vec::new()));
                pushed_scopes += 1;
            } else if arm.effect_args.len() == 1 {
                let ety = self.resolve_type_expr(&arm.effect_args[0]);
                specific_failed_specs.push((Some(ety.clone()), arm));
                self.failed_capture_stack
                    .push(FailedCaptureScope::Specific(ety));
                pushed_scopes += 1;
            } else {
                self.diagnostics.push(self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "`Failed[E]` expects 1 type argument, found {}",
                        arm.effect_args.len()
                    ),
                    arm.span,
                ));
            }
        }

        // 3. Check the handled `body` expression with general handled effects added to `current_effects`.
        let prev_effects = self.current_effects.clone();
        for eff in &handled_general_effects {
            self.current_effects.insert(eff.clone());
        }
        self.return_scopes.push(ReturnScope::HandleBody);
        let typed_body = self.check_expr(body, expected);
        self.return_scopes.pop();
        self.current_effects = prev_effects;

        // Pop `Failed` capture scopes in reverse order to gather any inferred `Failed[E]` types.
        let mut popped_scopes = Vec::with_capacity(pushed_scopes);
        for _ in 0..pushed_scopes {
            if let Some(sc) = self.failed_capture_stack.pop() {
                popped_scopes.push(sc);
            }
        }
        popped_scopes.reverse();

        // 4. Check `Failed.raise` fallback arms against the result type of `body` (no `resume` allowed in `Failed.raise`!).
        let mut result_ty = typed_body.ty.clone();
        if result_ty == Ty::Unknown {
            result_ty = expected.cloned().unwrap_or(Ty::Unknown);
        }
        let mut typed_failed_handlers = Vec::new();
        for ((spec_ty, arm), scope) in specific_failed_specs.into_iter().zip(popped_scopes) {
            // Ensure `resume` is NOT used inside an abortive `Failed.raise` arm.
            self.forbid_resume_in_expr(&arm.body, "Failed::raise");

            let err_ty = match spec_ty {
                Some(t) => t,
                None => match scope {
                    FailedCaptureScope::Any(ref captured) if captured.len() == 1 => {
                        captured[0].clone()
                    }
                    FailedCaptureScope::Any(ref captured) if captured.len() > 1 => {
                        self.diagnostics.push(
              self
                .diag(
                  E0202_TYPE_MISMATCH,
                  format!(
                    "ambiguous untyped `Failed::raise` handler: body raises multiple error types ({})",
                    captured.iter().map(|t| self.ty_str(t)).collect::<Vec<_>>().join(", ")
                  ),
                  arm.span,
                )
                .with_hint("Specify the error type explicitly, e.g. `Failed[MyError].raise(e) -> ...`."),
            );
                        captured[0].clone()
                    }
                    _ => Ty::Error,
                },
            };

            self.push_scope();
            let pname = arm.params[0].clone();
            if pname != "_" {
                self.define_var(pname.clone(), err_ty.clone());
            }
            let arm_exp = if result_ty == Ty::Unknown {
                None
            } else {
                Some(&result_ty)
            };
            self.return_scopes.push(ReturnScope::HandleArm);
            let typed_fallback = self.check_expr(&arm.body, arm_exp);
            self.return_scopes.pop();
            self.pop_scope();

            if result_ty == Ty::Unknown {
                result_ty = typed_fallback.ty.clone();
            } else {
                self.expect_ty_match(
                    &result_ty,
                    &typed_fallback.ty,
                    typed_fallback.span,
                    "`Failed::raise` handler arm",
                );
            }

            typed_failed_handlers.push(TypedFailedHandler {
                err_ty,
                err_param: pname,
                body: typed_fallback,
                span: arm.span,
            });
        }

        self.ast_path.pop();
        TypedExpr {
            kind: TypedExprKind::Handle {
                body: Box::new(typed_body),
                effect_handlers: typed_effect_handlers,
                failed_handlers: typed_failed_handlers,
            },
            ty: if result_ty == Ty::Unknown {
                Ty::Unit
            } else {
                result_ty
            },
            span,
        }
    }

    /// Validates that `expr` is strictly Single-Shot & Tail-Resumptive:
    /// - Every path ends in exactly one `resume(val)` in tail position.
    /// - `resume` is NEVER called more than once, NEVER called in non-tail position,
    ///   NEVER used as a first-class value, and NEVER captured inside a lambda.
    ///
    /// Returns a rewritten `Expr` where tail `resume(val)` is replaced by `val`.
    fn validate_and_strip_tail_resume(
        &mut self,
        expr: &Expr,
        eff_name: &str,
        op_name: &str,
    ) -> Expr {
        self.strip_tail_resume_rec(expr, true, eff_name, op_name)
    }

    fn strip_tail_resume_rec(
        &mut self,
        expr: &Expr,
        in_tail: bool,
        eff_name: &str,
        op_name: &str,
    ) -> Expr {
        match &expr.kind {
            ExprKind::Call {
                callee,
                type_args,
                args,
                ..
            } if matches!(&callee.kind, ExprKind::Var(n) if n == "resume") => {
                if !in_tail {
                    self.diagnostics.push(
            self
              .diag(
                E0211_INVALID_CONTINUATION,
                format!("`resume` in `{eff_name}::{op_name}` handler must be called in tail position (single-shot / tail-resumptive only)"),
                expr.span,
              )
              .with_hint("Move `resume(...)` to the tail position of the handler arm; multi-shot and non-tail continuations are forbidden."),
          );
                    return expr.clone();
                }
                if !type_args.is_empty() || args.len() != 1 {
                    self.diagnostics.push(self.diag(
                        E0206_ARITY_MISMATCH,
                        format!("`resume` expects 1 argument, found {}", args.len()),
                        expr.span,
                    ));
                    return expr.clone();
                }
                // Check that the argument to `resume(...)` does NOT itself call or reference `resume`!
                self.forbid_resume_in_expr(&args[0], &format!("{eff_name}::{op_name}"));
                args[0].clone()
            }
            ExprKind::Var(n) if n == "resume" => {
                self.diagnostics.push(
          self
            .diag(
              E0211_INVALID_CONTINUATION,
              format!("continuation `resume` cannot escape `{eff_name}::{op_name}` handler as a first-class value"),
              expr.span,
            )
            .with_hint("Call `resume(value)` directly in tail position."),
        );
                expr.clone()
            }
            ExprKind::Block(b) => {
                for s in &b.stmts {
                    match s {
                        Stmt::Let { value, .. } => {
                            self.forbid_resume_in_expr(value, &format!("{eff_name}::{op_name}"))
                        }
                        Stmt::Guard { cond, .. } => {
                            self.forbid_resume_in_expr(cond, &format!("{eff_name}.{op_name}"))
                        }
                        Stmt::Fn(_) => {}
                        Stmt::Expr { expr: e, .. } => {
                            self.forbid_resume_in_expr(e, &format!("{eff_name}.{op_name}"))
                        }
                    }
                }
                let new_tail = if let Some(t) = &b.tail {
                    Some(Box::new(
                        self.strip_tail_resume_rec(t, in_tail, eff_name, op_name),
                    ))
                } else {
                    if in_tail {
                        self.diagnostics.push(
              self
                .diag(
                  E0211_INVALID_CONTINUATION,
                  format!("handler arm for `{eff_name}::{op_name}` must end with `resume(value)` in tail position"),
                  b.span,
                )
                .with_hint("Add `resume(...)` as the tail expression of this handler arm."),
            );
                    }
                    None
                };
                Expr {
                    kind: ExprKind::Block(gobln_syntax::ast::Block {
                        stmts: b.stmts.clone(),
                        tail: new_tail,
                        span: b.span,
                    }),
                    span: expr.span,
                }
            }
            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.forbid_resume_in_expr(cond, &format!("{eff_name}.{op_name}"));
                let then_as_expr = Expr {
                    kind: ExprKind::Block(then_branch.clone()),
                    span: then_branch.span,
                };
                let stripped_then =
                    self.strip_tail_resume_rec(&then_as_expr, in_tail, eff_name, op_name);
                let new_then = match stripped_then.kind {
                    ExprKind::Block(b) => b,
                    _ => then_branch.clone(),
                };
                let new_else = self.strip_tail_resume_rec(else_branch, in_tail, eff_name, op_name);
                Expr {
                    kind: ExprKind::If {
                        cond: cond.clone(),
                        then_branch: new_then,
                        else_branch: Box::new(new_else),
                    },
                    span: expr.span,
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.forbid_resume_in_expr(scrutinee, &format!("{eff_name}.{op_name}"));
                let mut new_arms = Vec::with_capacity(arms.len());
                for arm in arms {
                    let new_body =
                        self.strip_tail_resume_rec(&arm.body, in_tail, eff_name, op_name);
                    new_arms.push(gobln_syntax::ast::MatchArm {
                        pattern: arm.pattern.clone(),
                        guard: arm.guard.clone(),
                        body: new_body,
                        span: arm.span,
                    });
                }
                Expr {
                    kind: ExprKind::Match {
                        scrutinee: scrutinee.clone(),
                        arms: new_arms,
                    },
                    span: expr.span,
                }
            }
            _ => {
                // Non-tail or missing `resume`! First check if `resume` appears nested (e.g. `resume(1) + resume(2)` or `1 + resume(2)`).
                let before = self.diagnostics.len();
                self.forbid_resume_in_expr(expr, &format!("{eff_name}.{op_name}"));
                if in_tail && self.diagnostics.len() == before {
                    self.diagnostics.push(
            self
              .diag(
                E0211_INVALID_CONTINUATION,
                format!("handler arm for `{eff_name}::{op_name}` must end with tail `resume(value)`"),
                expr.span,
              )
              .with_hint("Return a value to the effect caller via `resume(expr)` in tail position."),
          );
                }
                expr.clone()
            }
        }
    }

    /// Reports `E0211_INVALID_CONTINUATION` if `resume` appears anywhere inside `expr`
    /// (catches multi-shot calls, non-tail calls, closure captures, and first-class escapes).
    fn forbid_resume_in_expr(&mut self, expr: &Expr, ctx: &str) {
        match &expr.kind {
            ExprKind::Var(n) if n == "resume" => {
                self.diagnostics.push(
          self
            .diag(
              E0211_INVALID_CONTINUATION,
              format!(
                "invalid continuation use of `resume` inside `{ctx}` (multi-shot, non-tail, or escaping `resume` is forbidden)"
              ),
              expr.span,
            )
            .with_hint("`resume` may only be called once in tail position of a non-`Failed` handler arm."),
        );
            }
            ExprKind::Call { callee, args, .. } => {
                if matches!(&callee.kind, ExprKind::Var(n) if n == "resume") {
                    self.diagnostics.push(
            self
              .diag(
                E0211_INVALID_CONTINUATION,
                format!("invalid `resume(...)` call inside `{ctx}` (multi-shot or non-tail continuation is forbidden)"),
                expr.span,
              )
              .with_hint("`resume` may only be called once in tail position of a non-`Failed` handler arm."),
          );
                } else {
                    self.forbid_resume_in_expr(callee, ctx);
                }
                for a in args {
                    self.forbid_resume_in_expr(a, ctx);
                }
            }
            ExprKind::Lambda(lam) => self.forbid_resume_in_block(&lam.body, ctx),
            ExprKind::Block(b) => self.forbid_resume_in_block(b, ctx),
            ExprKind::Return(Some(val)) => self.forbid_resume_in_expr(val, ctx),
            ExprKind::Return(None) => {}
            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.forbid_resume_in_expr(cond, ctx);
                self.forbid_resume_in_block(then_branch, ctx);
                self.forbid_resume_in_expr(else_branch, ctx);
            }
            ExprKind::Match { scrutinee, arms } => {
                self.forbid_resume_in_expr(scrutinee, ctx);
                for arm in arms {
                    self.forbid_resume_in_expr(&arm.body, ctx);
                }
            }
            ExprKind::Handle { body, arms } => {
                self.forbid_resume_in_expr(body, ctx);
                for arm in arms {
                    // Inner `handle` introduces its own `resume`, so we do not inspect inner arms for outer `resume`.
                    let _ = arm;
                }
            }
            ExprKind::Unary { operand, .. } => self.forbid_resume_in_expr(operand, ctx),
            ExprKind::Binary { lhs, rhs, .. } => {
                self.forbid_resume_in_expr(lhs, ctx);
                self.forbid_resume_in_expr(rhs, ctx);
            }
            ExprKind::Range { start, end, .. } => {
                self.forbid_resume_in_expr(start, ctx);
                self.forbid_resume_in_expr(end, ctx);
            }
            ExprKind::RangeFrom { start } => self.forbid_resume_in_expr(start, ctx),
            ExprKind::Tuple(es)
            | ExprKind::ArrayLit(es)
            | ExprKind::EnumCtor { args: es, .. }
            | ExprKind::TypeCtor { args: es, .. } => {
                for e in es {
                    self.forbid_resume_in_expr(e, ctx);
                }
            }
            ExprKind::StringInterp(parts) => {
                for p in parts {
                    if let gobln_syntax::ast::InterpPart::Expr(e) = p {
                        self.forbid_resume_in_expr(e, ctx);
                    }
                }
            }
            ExprKind::Conv { expr: inner, .. }
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Try(inner)
            | ExprKind::FieldAccess { base: inner, .. }
            | ExprKind::TupleIndex { base: inner, .. } => {
                self.forbid_resume_in_expr(inner, ctx);
            }
            ExprKind::Index { base, index } => {
                self.forbid_resume_in_expr(base, ctx);
                self.forbid_resume_in_expr(index, ctx);
            }
            ExprKind::IntLit(_, _)
            | ExprKind::FloatLit(_, _)
            | ExprKind::CharLit(_)
            | ExprKind::BoolLit(_)
            | ExprKind::StringLit(_)
            | ExprKind::UnitLit
            | ExprKind::Hole(_)
            | ExprKind::Var(_)
            | ExprKind::Path(_) => {}
        }
    }

    fn forbid_resume_in_block(&mut self, b: &gobln_syntax::ast::Block, ctx: &str) {
        for s in &b.stmts {
            match s {
                Stmt::Let { value, .. } => self.forbid_resume_in_expr(value, ctx),
                Stmt::Guard { cond, .. } => self.forbid_resume_in_expr(cond, ctx),
                Stmt::Fn(_) => {}
                Stmt::Expr { expr, .. } => self.forbid_resume_in_expr(expr, ctx),
            }
        }
        if let Some(t) = &b.tail {
            self.forbid_resume_in_expr(t, ctx);
        }
    }

    /// Type-checks `requires` and `ensures` contracts on a function (pure `bool` expressions only).
    pub(crate) fn check_fn_contracts(
        &mut self,
        fn_name: &str,
        params: &[(String, Ty)],
        ret_ty: &Ty,
        requires: &[Expr],
        ensures: &[Expr],
    ) -> (Vec<TypedContract>, Vec<TypedContract>) {
        let prev_effects = std::mem::take(&mut self.current_effects);
        let prev_capture = std::mem::take(&mut self.failed_capture_stack);
        let prev_pure = self.in_pure_contract;
        self.in_pure_contract = true;

        let mut typed_reqs = Vec::with_capacity(requires.len());
        self.push_scope();
        for (pname, pty) in params {
            if pname != "_" {
                self.define_var(pname.clone(), pty.clone());
            }
        }
        for req in requires {
            let typed = self.check_expr(req, Some(&Ty::Bool));
            if typed.ty != Ty::Bool && typed.ty != Ty::Error {
                self.diagnostics.push(
                    self.diag(
                        E0213_INVALID_CONTRACT,
                        format!(
                            "`requires` contract on `{fn_name}` must have type `bool`, found `{}`",
                            self.ty_str(&typed.ty)
                        ),
                        req.span,
                    )
                    .with_expected("bool")
                    .with_actual(self.ty_str(&typed.ty)),
                );
            }
            let (line, col) = self.line_index.line_col(req.span.start);
            let snippet = self
                .source
                .get(req.span.start..req.span.end)
                .unwrap_or("<expr>")
                .trim();
            let message = format!(
                "contract violation: `requires {snippet}` failed in `{fn_name}` at {}:{line}:{col}\n",
                self.file
            );
            typed_reqs.push(TypedContract {
                cond: typed,
                message,
                span: req.span,
            });
        }
        self.pop_scope();

        let mut typed_enss = Vec::with_capacity(ensures.len());
        self.push_scope();
        for (pname, pty) in params {
            if pname != "_" {
                self.define_var(pname.clone(), pty.clone());
            }
        }
        self.define_var("result".to_string(), ret_ty.clone());
        for ens in ensures {
            let typed = self.check_expr(ens, Some(&Ty::Bool));
            if typed.ty != Ty::Bool && typed.ty != Ty::Error {
                self.diagnostics.push(
                    self.diag(
                        E0213_INVALID_CONTRACT,
                        format!(
                            "`ensures` contract on `{fn_name}` must have type `bool`, found `{}`",
                            self.ty_str(&typed.ty)
                        ),
                        ens.span,
                    )
                    .with_expected("bool")
                    .with_actual(self.ty_str(&typed.ty)),
                );
            }
            let (line, col) = self.line_index.line_col(ens.span.start);
            let snippet = self
                .source
                .get(ens.span.start..ens.span.end)
                .unwrap_or("<expr>")
                .trim();
            let message = format!(
                "contract violation: `ensures {snippet}` failed in `{fn_name}` at {}:{line}:{col}\n",
                self.file
            );
            typed_enss.push(TypedContract {
                cond: typed,
                message,
                span: ens.span,
            });
        }
        self.pop_scope();

        self.in_pure_contract = prev_pure;
        self.current_effects = prev_effects;
        self.failed_capture_stack = prev_capture;

        (typed_reqs, typed_enss)
    }
}

fn collect_pattern_bindings(pat: &Pattern, bound: &mut HashSet<String>) {
    match &pat.kind {
        PatternKind::Var(name) => {
            bound.insert(name.clone());
        }
        PatternKind::Tuple(ps) | PatternKind::Enum { args: ps, .. } => {
            for p in ps {
                collect_pattern_bindings(p, bound);
            }
        }
        _ => {}
    }
}

fn collect_free_vars_block(
    b: &gobln_syntax::ast::Block,
    bound: &HashSet<String>,
    out: &mut HashSet<String>,
) {
    let mut local_bound = bound.clone();
    for s in &b.stmts {
        match s {
            Stmt::Let { pattern, value, .. } => {
                collect_free_vars_expr(value, &local_bound, out);
                collect_pattern_bindings(pattern, &mut local_bound);
            }
            Stmt::Guard { cond, .. } => collect_free_vars_expr(cond, &local_bound, out),
            Stmt::Fn(_) => {}
            Stmt::Expr { expr, .. } => collect_free_vars_expr(expr, &local_bound, out),
        }
    }
    if let Some(t) = &b.tail {
        collect_free_vars_expr(t, &local_bound, out);
    }
}

fn collect_free_vars_expr(expr: &Expr, bound: &HashSet<String>, out: &mut HashSet<String>) {
    match &expr.kind {
        ExprKind::Var(name) => {
            if !name.contains('.') && !bound.contains(name) {
                out.insert(name.clone());
            }
        }
        ExprKind::Call { callee, args, .. } => {
            collect_free_vars_expr(callee, bound, out);
            for a in args {
                collect_free_vars_expr(a, bound, out);
            }
        }
        ExprKind::Lambda(lam) => {
            let mut inner_bound = bound.clone();
            for p in &lam.params {
                inner_bound.insert(p.clone());
            }
            collect_free_vars_block(&lam.body, &inner_bound, out);
        }
        ExprKind::Block(b) => collect_free_vars_block(b, bound, out),
        ExprKind::Return(Some(val)) => collect_free_vars_expr(val, bound, out),
        ExprKind::Return(None) => {}
        ExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_free_vars_expr(cond, bound, out);
            collect_free_vars_block(then_branch, bound, out);
            collect_free_vars_expr(else_branch, bound, out);
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_free_vars_expr(scrutinee, bound, out);
            for arm in arms {
                let mut arm_bound = bound.clone();
                collect_pattern_bindings(&arm.pattern, &mut arm_bound);
                collect_free_vars_expr(&arm.body, &arm_bound, out);
            }
        }
        ExprKind::Handle { body, arms } => {
            collect_free_vars_expr(body, bound, out);
            for arm in arms {
                let mut arm_bound = bound.clone();
                for p in &arm.params {
                    arm_bound.insert(p.clone());
                }
                arm_bound.insert("resume".to_string());
                collect_free_vars_expr(&arm.body, &arm_bound, out);
            }
        }
        ExprKind::Unary { operand, .. } => collect_free_vars_expr(operand, bound, out),
        ExprKind::Binary { lhs, rhs, .. } => {
            collect_free_vars_expr(lhs, bound, out);
            collect_free_vars_expr(rhs, bound, out);
        }
        ExprKind::Range { start, end, .. } => {
            collect_free_vars_expr(start, bound, out);
            collect_free_vars_expr(end, bound, out);
        }
        ExprKind::RangeFrom { start } => collect_free_vars_expr(start, bound, out),
        ExprKind::Tuple(es)
        | ExprKind::ArrayLit(es)
        | ExprKind::EnumCtor { args: es, .. }
        | ExprKind::TypeCtor { args: es, .. } => {
            for e in es {
                collect_free_vars_expr(e, bound, out);
            }
        }
        ExprKind::StringInterp(parts) => {
            for p in parts {
                if let gobln_syntax::ast::InterpPart::Expr(e) = p {
                    collect_free_vars_expr(e, bound, out);
                }
            }
        }
        ExprKind::Conv { expr: inner, .. }
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::Try(inner)
        | ExprKind::FieldAccess { base: inner, .. }
        | ExprKind::TupleIndex { base: inner, .. } => collect_free_vars_expr(inner, bound, out),
        ExprKind::Index { base, index } => {
            collect_free_vars_expr(base, bound, out);
            collect_free_vars_expr(index, bound, out);
        }
        ExprKind::IntLit(_, _)
        | ExprKind::FloatLit(_, _)
        | ExprKind::CharLit(_)
        | ExprKind::BoolLit(_)
        | ExprKind::StringLit(_)
        | ExprKind::UnitLit
        | ExprKind::Hole(_)
        | ExprKind::Path(_) => {}
    }
}

/// Cleanly isolated static dispatch for `Option` / `Result` `get_or` and `get_or_else`
/// (both qualified `Option.*` / `Result.*` and unqualified prelude `get_or` / `get_or_else`).
/// Designed so generalized type-directed static dispatch can absorb it cleanly.
impl<'a> TypeChecker<'a> {
    pub(crate) fn try_check_get_or_dispatch(
        &mut self,
        fn_name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if matches!(
            fn_name,
            "get_or"
                | "get_or_else"
                | "and_then"
                | "map_err"
                | "or_else"
                | "ok"
                | "err"
                | "is_some"
                | "is_none"
                | "is_ok"
                | "is_err"
        ) && !args.is_empty()
            && self.should_defer_prelude_to_user_or_adl(fn_name, &args[0], false)
        {
            return None;
        }

        match fn_name {
            "Option::and_then" | "Result::and_then" | "and_then" => {
                return Some(self.check_and_then_dispatch(fn_name, type_args, args, expected, span));
            }
            "Option::map" | "Result::map" => {
                return Some(self.check_option_or_result_map(fn_name, args, expected, span));
            }
            "Result::map_err" | "map_err" => {
                return Some(self.check_result_map_err(args, expected, span));
            }
            "Option::or_else" | "Result::or_else" | "or_else" => {
                return Some(self.check_or_else_dispatch(fn_name, type_args, args, expected, span));
            }
            "Result::ok" | "ok" => {
                return Some(self.check_result_to_option(fn_name, args, expected, false, span));
            }
            "Result::err" | "err" => {
                return Some(self.check_result_to_option(fn_name, args, expected, true, span));
            }
            "Option::is_some" | "is_some" => {
                return Some(self.check_option_is_variant(fn_name, args, true, span));
            }
            "Option::is_none" | "is_none" => {
                return Some(self.check_option_is_variant(fn_name, args, false, span));
            }
            "Result::is_ok" | "is_ok" => {
                return Some(self.check_result_is_variant(fn_name, args, true, span));
            }
            "Result::is_err" | "is_err" => {
                return Some(self.check_result_is_variant(fn_name, args, false, span));
            }
            _ => {}
        }

        let is_else = match fn_name {
            "Option::get_or" | "Result::get_or" | "get_or" => false,
            "Option::get_or_else" | "Result::get_or_else" | "get_or_else" => true,
            _ => return None,
        };

        if args.len() != 2 {
            let sig_hint = if is_else {
                "(container, fallback)"
            } else {
                "(container, default)"
            };
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "`{fn_name}` expects 2 arguments {sig_hint}, found {}",
                        args.len()
                    ),
                    span,
                )
                .with_expected("2")
                .with_actual(args.len().to_string()),
            );
            return Some(TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            });
        }

        let known_expected = expected
            .filter(|t| !matches!(t, Ty::Unknown | Ty::Error))
            .cloned();

        match fn_name {
            "Option::get_or" | "Option::get_or_else" => {
                let explicit_t = if type_args.is_empty() {
                    None
                } else if type_args.len() == 1 {
                    Some(self.resolve_type_expr(&type_args[0]))
                } else {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`{fn_name}` expects 0 or 1 type argument `[T]`, found {}",
                                type_args.len()
                            ),
                            span,
                        )
                        .with_expected("1")
                        .with_actual(type_args.len().to_string()),
                    );
                    None
                };
                let target_t = explicit_t.or(known_expected);
                let exp_opt = target_t.as_ref().map(|t| Ty::Option(Box::new(t.clone())));
                let mut typed_opt = self.check_expr(&args[0], exp_opt.as_ref());
                let resolved_opt_ty = self.resolve_ty(&typed_opt.ty);
                match resolved_opt_ty {
                    Ty::Option(inner_ty) => Some(self.finish_option_get_or(
                        fn_name,
                        is_else,
                        &mut typed_opt,
                        *inner_ty,
                        args,
                        target_t.as_ref(),
                        span,
                    )),
                    Ty::Error => Some(TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: Ty::Error,
                        span,
                    }),
                    other => {
                        self.diagnostics.push(
                            self.diag(
                                E0202_TYPE_MISMATCH,
                                format!(
                                    "`{fn_name}` expects `Option[T]` as first argument, found `{}`",
                                    self.ty_str(&other)
                                ),
                                typed_opt.span,
                            )
                            .with_expected("Option[T]")
                            .with_actual(self.ty_str(&other)),
                        );
                        Some(TypedExpr {
                            kind: TypedExprKind::Error,
                            ty: Ty::Error,
                            span,
                        })
                    }
                }
            }
            "Result::get_or" | "Result::get_or_else" => {
                let (explicit_t, explicit_e) = if type_args.is_empty() {
                    (None, None)
                } else if type_args.len() == 2 {
                    (
                        Some(self.resolve_type_expr(&type_args[0])),
                        Some(self.resolve_type_expr(&type_args[1])),
                    )
                } else {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`{fn_name}` expects 0 or 2 type arguments `[T, E]`, found {}",
                                type_args.len()
                            ),
                            span,
                        )
                        .with_expected("2")
                        .with_actual(type_args.len().to_string()),
                    );
                    (None, None)
                };
                let target_t = explicit_t.or(known_expected);
                let exp_res = match (&target_t, &explicit_e) {
                    (Some(t), Some(e)) => {
                        Some(Ty::Result(Box::new(t.clone()), Box::new(e.clone())))
                    }
                    (Some(t), None) => Some(Ty::Result(Box::new(t.clone()), Box::new(Ty::Unknown))),
                    (None, Some(e)) => Some(Ty::Result(Box::new(Ty::Unknown), Box::new(e.clone()))),
                    (None, None) => None,
                };
                let mut typed_res = self.check_expr(&args[0], exp_res.as_ref());
                let resolved_res_ty = self.resolve_ty(&typed_res.ty);
                match resolved_res_ty {
                    Ty::Result(ok_ty, err_ty) => Some(self.finish_result_get_or(
                        fn_name,
                        is_else,
                        &mut typed_res,
                        *ok_ty,
                        *err_ty,
                        args,
                        target_t.as_ref(),
                        span,
                    )),
                    Ty::Error => Some(TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: Ty::Error,
                        span,
                    }),
                    other => {
                        self.diagnostics.push(
              self
                .diag(
                  E0202_TYPE_MISMATCH,
                  format!(
                    "`{fn_name}` expects `Result[T, E]` as first argument, found `{}`",
                    self.ty_str(&other)
                  ),
                  typed_res.span,
                )
                .with_expected("Result[T, E]")
                .with_actual(self.ty_str(&other)),
            );
                        Some(TypedExpr {
                            kind: TypedExprKind::Error,
                            ty: Ty::Error,
                            span,
                        })
                    }
                }
            }
            "get_or" | "get_or_else" => {
                if !type_args.is_empty() {
                    self.diagnostics.push(
            self
              .diag(
                E0206_ARITY_MISMATCH,
                format!(
                  "unqualified `{fn_name}` infers types from its arguments; use `Option.{fn_name}[T]` or `Result.{fn_name}[T, E]` for explicit type arguments"
                ),
                span,
              )
              .with_expected("0")
              .with_actual(type_args.len().to_string()),
          );
                }
                // Dispatch statically on the first argument's type (`Option[T]` vs `Result[T, E]`).
                let mut typed_first = self.check_expr(&args[0], None);
                let resolved_first_ty = self.resolve_ty(&typed_first.ty);
                match resolved_first_ty {
                    Ty::Option(inner_ty) => Some(self.finish_option_get_or(
                        fn_name,
                        is_else,
                        &mut typed_first,
                        *inner_ty,
                        args,
                        known_expected.as_ref(),
                        span,
                    )),
                    Ty::Result(ok_ty, err_ty) => Some(self.finish_result_get_or(
                        fn_name,
                        is_else,
                        &mut typed_first,
                        *ok_ty,
                        *err_ty,
                        args,
                        known_expected.as_ref(),
                        span,
                    )),
                    Ty::Error => Some(TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: Ty::Error,
                        span,
                    }),
                    other => {
                        self.diagnostics.push(
              self
                .diag(
                  E0202_TYPE_MISMATCH,
                  format!(
                    "`{fn_name}` expects `Option[T]` or `Result[T, E]` as first argument, found `{}`",
                    self.ty_str(&other)
                  ),
                  typed_first.span,
                )
                .with_expected("Option[T] or Result[T, E]")
                .with_actual(self.ty_str(&other)),
            );
                        Some(TypedExpr {
                            kind: TypedExprKind::Error,
                            ty: Ty::Error,
                            span,
                        })
                    }
                }
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_option_get_or(
        &mut self,
        fn_name: &str,
        is_else: bool,
        typed_opt: &mut TypedExpr,
        inner: Ty,
        args: &[Expr],
        expected_t: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let inner_res = self.resolve_ty(&inner);
        let inner_known = !matches!(inner_res, Ty::Unknown | Ty::Error | Ty::Var(_));
        let val_exp = if inner_known {
            Some(&inner_res)
        } else {
            expected_t
        };

        if !is_else {
            let typed_default = self.check_expr(&args[1], val_exp);
            let res_ty = if inner_res == Ty::Unknown {
                self.resolve_ty(&typed_default.ty)
            } else {
                self.expect_ty_match(
                    &inner,
                    &typed_default.ty,
                    typed_default.span,
                    &format!("`{fn_name}` default value"),
                );
                self.resolve_ty(&inner)
            };
            if inner_res == Ty::Unknown && res_ty != Ty::Unknown && res_ty != Ty::Error {
                typed_opt.ty = Ty::Option(Box::new(res_ty.clone()));
            }
            TypedExpr {
                kind: TypedExprKind::OptionGetOr {
                    opt: Box::new(typed_opt.clone()),
                    default: Box::new(typed_default),
                    inner_ty: res_ty.clone(),
                },
                ty: res_ty,
                span,
            }
        } else {
            let Some(fallback) =
                self.resolve_traversal_callback(args, 1, vec![], val_exp, false, fn_name, span)
            else {
                return TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                };
            };
            let res_ty = if inner_res == Ty::Unknown {
                self.resolve_ty(&fallback.body.ty)
            } else {
                self.expect_ty_match(
                    &inner,
                    &fallback.body.ty,
                    fallback.body.span,
                    &format!("`{fn_name}` fallback return value"),
                );
                self.resolve_ty(&inner)
            };
            if inner_res == Ty::Unknown && res_ty != Ty::Unknown && res_ty != Ty::Error {
                typed_opt.ty = Ty::Option(Box::new(res_ty.clone()));
            }
            TypedExpr {
                kind: TypedExprKind::OptionGetOrElse {
                    opt: Box::new(typed_opt.clone()),
                    fallback: Box::new(fallback),
                    inner_ty: res_ty.clone(),
                },
                ty: res_ty,
                span,
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_result_get_or(
        &mut self,
        fn_name: &str,
        is_else: bool,
        typed_res: &mut TypedExpr,
        ok: Ty,
        err: Ty,
        args: &[Expr],
        expected_t: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let ok_res = self.resolve_ty(&ok);
        let mut err_res = self.resolve_ty(&err);
        let ok_known = !matches!(ok_res, Ty::Unknown | Ty::Error | Ty::Var(_));
        let val_exp = if ok_known { Some(&ok_res) } else { expected_t };

        if !is_else {
            let typed_default = self.check_expr(&args[1], val_exp);
            let final_ok = if ok_res == Ty::Unknown {
                self.resolve_ty(&typed_default.ty)
            } else {
                self.expect_ty_match(
                    &ok,
                    &typed_default.ty,
                    typed_default.span,
                    &format!("`{fn_name}` default value"),
                );
                self.resolve_ty(&ok)
            };
            if err_res == Ty::Unknown {
                err_res = Ty::Unit;
            }
            typed_res.ty = Ty::Result(Box::new(final_ok.clone()), Box::new(err_res.clone()));
            TypedExpr {
                kind: TypedExprKind::ResultGetOr {
                    res: Box::new(typed_res.clone()),
                    default: Box::new(typed_default),
                    ok_ty: final_ok.clone(),
                    err_ty: err_res,
                },
                ty: final_ok,
                span,
            }
        } else {
            let Some(mut fallback) = self.resolve_traversal_callback(
                args,
                1,
                vec![err_res.clone()],
                val_exp,
                false,
                fn_name,
                span,
            ) else {
                return TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                };
            };
            if err_res == Ty::Unknown {
                err_res = fallback
                    .params
                    .first()
                    .map(|(_, t)| self.resolve_ty(t))
                    .filter(|t| !matches!(t, Ty::Unknown | Ty::Error))
                    .unwrap_or(Ty::Unit);
                if let Some((_, pty)) = fallback.params.first_mut()
                    && *pty == Ty::Unknown
                {
                    *pty = err_res.clone();
                }
            }
            let final_ok = if ok_res == Ty::Unknown {
                self.resolve_ty(&fallback.body.ty)
            } else {
                self.expect_ty_match(
                    &ok,
                    &fallback.body.ty,
                    fallback.body.span,
                    &format!("`{fn_name}` fallback return value"),
                );
                self.resolve_ty(&ok)
            };
            typed_res.ty = Ty::Result(Box::new(final_ok.clone()), Box::new(err_res.clone()));
            TypedExpr {
                kind: TypedExprKind::ResultGetOrElse {
                    res: Box::new(typed_res.clone()),
                    fallback: Box::new(fallback),
                    ok_ty: final_ok.clone(),
                    err_ty: err_res,
                },
                ty: final_ok,
                span,
            }
        }
    }

    fn check_and_then_dispatch(
        &mut self,
        fn_name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        if args.len() != 2 {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "`{fn_name}` expects 2 arguments (container, callback), found {}",
                        args.len()
                    ),
                    span,
                )
                .with_expected("2")
                .with_actual(args.len().to_string()),
            );
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        }
        if !type_args.is_empty() && fn_name == "and_then" {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    "unqualified `and_then` infers types from its arguments".to_string(),
                    span,
                )
                .with_expected("0")
                .with_actual(type_args.len().to_string()),
            );
        }

        let mut typed_first = self.check_expr(&args[0], None);
        let resolved_first = self.resolve_ty(&typed_first.ty);
        match (fn_name, resolved_first) {
            ("Option::and_then" | "and_then", Ty::Option(inner)) => {
                self.finish_option_and_then(fn_name, &mut typed_first, *inner, args, expected, span)
            }
            ("Result::and_then" | "and_then", Ty::Result(ok, err)) => self.finish_result_and_then(
                fn_name,
                &mut typed_first,
                *ok,
                *err,
                args,
                expected,
                span,
            ),
            (_, Ty::Error) => TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            },
            ("Option::and_then", other) => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`Option::and_then` expects `Option[T]` as first argument, found `{}`",
                            self.ty_str(&other)
                        ),
                        typed_first.span,
                    )
                    .with_expected("Option[T]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
            ("Result::and_then", other) => {
                self.diagnostics.push(
          self
            .diag(
              E0202_TYPE_MISMATCH,
              format!(
                "`Result::and_then` expects `Result[T, E]` as first argument, found `{}`",
                self.ty_str(&other)
              ),
              typed_first.span,
            )
            .with_expected("Result[T, E]")
            .with_actual(self.ty_str(&other)),
        );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
            (_, other) => {
                self.diagnostics.push(
          self
            .diag(
              E0202_TYPE_MISMATCH,
              format!(
                "`and_then` expects `Option[T]` or `Result[T, E]` as first argument, found `{}`",
                self.ty_str(&other)
              ),
              typed_first.span,
            )
            .with_expected("Option[T] or Result[T, E]")
            .with_actual(self.ty_str(&other)),
        );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    fn finish_option_and_then(
        &mut self,
        fn_name: &str,
        typed_opt: &mut TypedExpr,
        inner: Ty,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let mut inner_res = self.resolve_ty(&inner);
        let exp_ret = expected.filter(|t| matches!(t, Ty::Option(_)));
        let Some(mut f) = self.resolve_traversal_callback(
            args,
            1,
            vec![inner_res.clone()],
            exp_ret,
            false,
            fn_name,
            span,
        ) else {
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        };
        if inner_res == Ty::Unknown {
            inner_res = f
                .params
                .first()
                .map(|(_, t)| self.resolve_ty(t))
                .filter(|t| !matches!(t, Ty::Unknown | Ty::Error))
                .unwrap_or(Ty::Unit);
            if let Some((_, pty)) = f.params.first_mut()
                && *pty == Ty::Unknown
            {
                *pty = inner_res.clone();
            }
            typed_opt.ty = Ty::Option(Box::new(inner_res));
        }
        let body_ty = self.resolve_ty(&f.body.ty);
        match body_ty {
            Ty::Option(out_inner) => {
                let mut out_ty = self.resolve_ty(&out_inner);
                if out_ty == Ty::Unknown
                    && let Some(Ty::Option(exp_inner)) = expected
                {
                    out_ty = self.resolve_ty(exp_inner);
                    f.body.ty = Ty::Option(Box::new(out_ty.clone()));
                    if let Some(tail) = f.body.tail.as_mut()
                        && matches!(tail.ty, Ty::Option(_))
                    {
                        tail.ty = Ty::Option(Box::new(out_ty.clone()));
                    }
                }
                TypedExpr {
                    kind: TypedExprKind::OptionAndThen {
                        opt: Box::new(typed_opt.clone()),
                        f: Box::new(f),
                        out_ty: out_ty.clone(),
                    },
                    ty: Ty::Option(Box::new(out_ty)),
                    span,
                }
            }
            Ty::Error => TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            },
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`{fn_name}` callback must return `Option[U]`, found `{}`",
                            self.ty_str(&other)
                        ),
                        f.body.span,
                    )
                    .with_expected("Option[U]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    fn finish_result_and_then(
        &mut self,
        fn_name: &str,
        typed_res: &mut TypedExpr,
        ok: Ty,
        err: Ty,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let mut ok_res = self.resolve_ty(&ok);
        let mut err_res = self.resolve_ty(&err);
        let exp_ret = match expected {
            Some(Ty::Result(eok, eerr)) => Some(Ty::Result(eok.clone(), eerr.clone())),
            _ if err_res != Ty::Unknown && err_res != Ty::Error => {
                Some(Ty::Result(Box::new(Ty::Unknown), Box::new(err_res.clone())))
            }
            _ => None,
        };
        let Some(mut f) = self.resolve_traversal_callback(
            args,
            1,
            vec![ok_res.clone()],
            exp_ret.as_ref(),
            false,
            fn_name,
            span,
        ) else {
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        };
        if ok_res == Ty::Unknown {
            ok_res = f
                .params
                .first()
                .map(|(_, t)| self.resolve_ty(t))
                .filter(|t| !matches!(t, Ty::Unknown | Ty::Error))
                .unwrap_or(Ty::Unit);
            if let Some((_, pty)) = f.params.first_mut()
                && *pty == Ty::Unknown
            {
                *pty = ok_res.clone();
            }
        }
        let body_ty = self.resolve_ty(&f.body.ty);
        match body_ty {
            Ty::Result(out_ok, f_err) => {
                let mut out_ok_ty = self.resolve_ty(&out_ok);
                let f_err_res = self.resolve_ty(&f_err);
                if err_res == Ty::Unknown && f_err_res != Ty::Unknown {
                    err_res = f_err_res.clone();
                } else if err_res != Ty::Unknown && f_err_res != Ty::Unknown {
                    self.expect_ty_match(
                        &err_res,
                        &f_err_res,
                        f.body.span,
                        &format!("`{fn_name}` callback error type"),
                    );
                }
                if err_res == Ty::Unknown {
                    err_res = match expected {
                        Some(Ty::Result(_, eerr)) if !matches!(**eerr, Ty::Unknown | Ty::Error) => {
                            self.resolve_ty(eerr)
                        }
                        _ => Ty::Unit,
                    };
                }
                if out_ok_ty == Ty::Unknown
                    && let Some(Ty::Result(eok, _)) = expected
                {
                    out_ok_ty = self.resolve_ty(eok);
                }
                typed_res.ty = Ty::Result(Box::new(ok_res), Box::new(err_res.clone()));
                let full_out = Ty::Result(Box::new(out_ok_ty.clone()), Box::new(err_res.clone()));
                f.body.ty = full_out.clone();
                if let Some(tail) = f.body.tail.as_mut()
                    && matches!(tail.ty, Ty::Result(_, _))
                {
                    tail.ty = full_out.clone();
                }
                TypedExpr {
                    kind: TypedExprKind::ResultAndThen {
                        res: Box::new(typed_res.clone()),
                        f: Box::new(f),
                        out_ok_ty,
                        err_ty: err_res,
                    },
                    ty: full_out,
                    span,
                }
            }
            Ty::Error => TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            },
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`{fn_name}` callback must return `Result[U, E]`, found `{}`",
                            self.ty_str(&other)
                        ),
                        f.body.span,
                    )
                    .with_expected("Result[U, E]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    /// Checks `Result.map_err[T, E, F](r: Result[T, E], f: fn(E) -> F) -> Result[T, F]`.
    fn check_result_map_err(
        &mut self,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        if args.len() != 2 {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "`Result::map_err` expects 2 arguments `(res, f)`, found {}",
                        args.len()
                    ),
                    span,
                )
                .with_expected("2")
                .with_actual(args.len().to_string()),
            );
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        }
        let exp_in_res = match expected {
            Some(Ty::Result(eok, _)) => Some(Ty::Result(eok.clone(), Box::new(Ty::Unknown))),
            _ => None,
        };
        let mut typed_res = self.check_expr(&args[0], exp_in_res.as_ref());
        let res_ty = self.resolve_ty(&typed_res.ty);
        let (ok_raw, err_raw) = match res_ty {
            Ty::Result(ok, err) => (*ok, *err),
            Ty::Error => {
                return TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                };
            }
            other => {
                self.diagnostics.push(
          self
            .diag(
              E0202_TYPE_MISMATCH,
              format!(
                "`Result::map_err` expects `Result[T, E]` as first argument, found `{}`",
                self.ty_str(&other)
              ),
              typed_res.span,
            )
            .with_expected("Result[T, E]")
            .with_actual(self.ty_str(&other)),
        );
                return TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                };
            }
        };
        let mut ok_ty = self.resolve_ty(&ok_raw);
        let mut err_ty = self.resolve_ty(&err_raw);
        let exp_f_ret = match expected {
            Some(Ty::Result(_, eerr)) if !matches!(**eerr, Ty::Unknown | Ty::Error) => {
                Some((**eerr).clone())
            }
            _ => None,
        };
        let Some(mut f) = self.resolve_traversal_callback(
            args,
            1,
            vec![err_ty.clone()],
            exp_f_ret.as_ref(),
            false,
            "Result::map_err",
            span,
        ) else {
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        };
        if err_ty == Ty::Unknown {
            err_ty = f
                .params
                .first()
                .map(|(_, t)| self.resolve_ty(t))
                .filter(|t| !matches!(t, Ty::Unknown | Ty::Error))
                .unwrap_or(Ty::Unit);
            if let Some((_, pty)) = f.params.first_mut()
                && *pty == Ty::Unknown
            {
                *pty = err_ty.clone();
            }
        }
        if ok_ty == Ty::Unknown
            && let Some(Ty::Result(eok, _)) = expected
            && !matches!(**eok, Ty::Unknown | Ty::Error)
        {
            ok_ty = self.resolve_ty(eok);
        }
        let out_err_ty = self.resolve_ty(&f.body.ty);
        typed_res.ty = Ty::Result(Box::new(ok_ty.clone()), Box::new(err_ty));
        let full_out = Ty::Result(Box::new(ok_ty.clone()), Box::new(out_err_ty.clone()));
        TypedExpr {
            kind: TypedExprKind::ResultMapErr {
                res: Box::new(typed_res),
                f: Box::new(f),
                ok_ty,
                out_err_ty,
            },
            ty: full_out,
            span,
        }
    }

    /// Checks `Option::map(opt, f)` / `Result::map(res, f)` / `map(opt|res, f)`.
    pub(crate) fn check_option_or_result_map(
        &mut self,
        fn_name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        if args.len() != 2 {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "`{fn_name}` expects 2 arguments (container, f), found {}",
                        args.len()
                    ),
                    span,
                )
                .with_expected("2")
                .with_actual(args.len().to_string()),
            );
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        }
        let exp_in = match (fn_name, expected) {
            ("Result::map", Some(Ty::Result(_, eerr)))
                if !matches!(**eerr, Ty::Unknown | Ty::Error) =>
            {
                Some(Ty::Result(Box::new(Ty::Unknown), eerr.clone()))
            }
            ("map", Some(Ty::Result(_, eerr))) if !matches!(**eerr, Ty::Unknown | Ty::Error) => {
                Some(Ty::Result(Box::new(Ty::Unknown), eerr.clone()))
            }
            _ => None,
        };
        let mut typed_first = self.check_expr(&args[0], exp_in.as_ref());
        let resolved_first = self.resolve_ty(&typed_first.ty);
        match (fn_name, resolved_first) {
            ("Option::map" | "map", Ty::Option(inner)) => {
                self.finish_option_map(fn_name, &mut typed_first, *inner, args, expected, span)
            }
            ("Result::map" | "map", Ty::Result(ok, err)) => {
                self.finish_result_map(fn_name, &mut typed_first, *ok, *err, args, expected, span)
            }
            (_, Ty::Error) => TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            },
            ("Option::map", other) => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`Option::map` expects `Option[T]` as first argument, found `{}`",
                            self.ty_str(&other)
                        ),
                        typed_first.span,
                    )
                    .with_expected("Option[T]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
            ("Result::map", other) => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`Result::map` expects `Result[T, E]` as first argument, found `{}`",
                            self.ty_str(&other)
                        ),
                        typed_first.span,
                    )
                    .with_expected("Result[T, E]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
            (_, other) => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`map` expects `Option[T]` or `Result[T, E]` as first argument, found `{}`",
                            self.ty_str(&other)
                        ),
                        typed_first.span,
                    )
                    .with_expected("Option[T] or Result[T, E]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    fn finish_option_map(
        &mut self,
        fn_name: &str,
        typed_opt: &mut TypedExpr,
        inner: Ty,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let mut inner_res = self.resolve_ty(&inner);
        let exp_ret = match expected {
            Some(Ty::Option(einner)) if !matches!(**einner, Ty::Unknown | Ty::Error) => {
                Some((**einner).clone())
            }
            _ => None,
        };
        let Some(mut f) = self.resolve_traversal_callback(
            args,
            1,
            vec![inner_res.clone()],
            exp_ret.as_ref(),
            false,
            fn_name,
            span,
        ) else {
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        };
        if inner_res == Ty::Unknown {
            inner_res = f
                .params
                .first()
                .map(|(_, t)| self.resolve_ty(t))
                .filter(|t| !matches!(t, Ty::Unknown | Ty::Error))
                .unwrap_or(Ty::Unit);
            if let Some((_, pty)) = f.params.first_mut()
                && *pty == Ty::Unknown
            {
                *pty = inner_res.clone();
            }
            typed_opt.ty = Ty::Option(Box::new(inner_res));
        }
        let mut out_ty = self.resolve_ty(&f.body.ty);
        if out_ty == Ty::Unknown
            && let Some(Ty::Option(einner)) = expected
            && !matches!(**einner, Ty::Unknown | Ty::Error)
        {
            out_ty = self.resolve_ty(einner);
        }
        TypedExpr {
            kind: TypedExprKind::OptionMap {
                opt: Box::new(typed_opt.clone()),
                f: Box::new(f),
                out_ty: out_ty.clone(),
            },
            ty: Ty::Option(Box::new(out_ty)),
            span,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_result_map(
        &mut self,
        fn_name: &str,
        typed_res: &mut TypedExpr,
        ok: Ty,
        err: Ty,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let mut ok_res = self.resolve_ty(&ok);
        let mut err_res = self.resolve_ty(&err);
        let exp_ret = match expected {
            Some(Ty::Result(eok, _)) if !matches!(**eok, Ty::Unknown | Ty::Error) => {
                Some((**eok).clone())
            }
            _ => None,
        };
        let Some(mut f) = self.resolve_traversal_callback(
            args,
            1,
            vec![ok_res.clone()],
            exp_ret.as_ref(),
            false,
            fn_name,
            span,
        ) else {
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        };
        if ok_res == Ty::Unknown {
            ok_res = f
                .params
                .first()
                .map(|(_, t)| self.resolve_ty(t))
                .filter(|t| !matches!(t, Ty::Unknown | Ty::Error))
                .unwrap_or(Ty::Unit);
            if let Some((_, pty)) = f.params.first_mut()
                && *pty == Ty::Unknown
            {
                *pty = ok_res.clone();
            }
        }
        if err_res == Ty::Unknown {
            err_res = match expected {
                Some(Ty::Result(_, eerr)) if !matches!(**eerr, Ty::Unknown | Ty::Error) => {
                    self.resolve_ty(eerr)
                }
                _ => Ty::Unit,
            };
        }
        let mut out_ok_ty = self.resolve_ty(&f.body.ty);
        if out_ok_ty == Ty::Unknown
            && let Some(Ty::Result(eok, _)) = expected
            && !matches!(**eok, Ty::Unknown | Ty::Error)
        {
            out_ok_ty = self.resolve_ty(eok);
        }
        typed_res.ty = Ty::Result(Box::new(ok_res), Box::new(err_res.clone()));
        let full_out = Ty::Result(Box::new(out_ok_ty.clone()), Box::new(err_res.clone()));
        TypedExpr {
            kind: TypedExprKind::ResultMap {
                res: Box::new(typed_res.clone()),
                f: Box::new(f),
                out_ok_ty,
                err_ty: err_res,
            },
            ty: full_out,
            span,
        }
    }

    fn check_or_else_dispatch(
        &mut self,
        fn_name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        if args.len() != 2 {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "`{fn_name}` expects 2 arguments (container, fallback), found {}",
                        args.len()
                    ),
                    span,
                )
                .with_expected("2")
                .with_actual(args.len().to_string()),
            );
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        }
        if !type_args.is_empty() && fn_name == "or_else" {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    "unqualified `or_else` infers types from its arguments".to_string(),
                    span,
                )
                .with_expected("0")
                .with_actual(type_args.len().to_string()),
            );
        }

        let mut typed_first = self.check_expr(&args[0], None);
        let resolved_first = self.resolve_ty(&typed_first.ty);
        match (fn_name, resolved_first) {
            ("Option::or_else" | "or_else", Ty::Option(inner)) => {
                self.finish_option_or_else(fn_name, &mut typed_first, *inner, args, expected, span)
            }
            ("Result::or_else" | "or_else", Ty::Result(ok, err)) => self.finish_result_or_else(
                fn_name,
                &mut typed_first,
                *ok,
                *err,
                args,
                expected,
                span,
            ),
            (_, Ty::Error) => TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            },
            ("Option::or_else", other) => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`Option::or_else` expects `Option[T]` as first argument, found `{}`",
                            self.ty_str(&other)
                        ),
                        typed_first.span,
                    )
                    .with_expected("Option[T]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
            ("Result::or_else", other) => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`Result::or_else` expects `Result[T, E]` as first argument, found `{}`",
                            self.ty_str(&other)
                        ),
                        typed_first.span,
                    )
                    .with_expected("Result[T, E]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
            (_, other) => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`or_else` expects `Option[T]` or `Result[T, E]` as first argument, found `{}`",
                            self.ty_str(&other)
                        ),
                        typed_first.span,
                    )
                    .with_expected("Option[T] or Result[T, E]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    fn finish_option_or_else(
        &mut self,
        fn_name: &str,
        typed_opt: &mut TypedExpr,
        inner: Ty,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let mut inner_res = self.resolve_ty(&inner);
        let exp_ret = if inner_res != Ty::Unknown && inner_res != Ty::Error {
            Some(Ty::Option(Box::new(inner_res.clone())))
        } else {
            expected.filter(|t| matches!(t, Ty::Option(_))).cloned()
        };
        let Some(mut fallback) = self.resolve_traversal_callback(
            args,
            1,
            vec![],
            exp_ret.as_ref(),
            false,
            fn_name,
            span,
        ) else {
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        };
        let body_ty = self.resolve_ty(&fallback.body.ty);
        match body_ty {
            Ty::Option(fb_inner) => {
                let fb_inner_res = self.resolve_ty(&fb_inner);
                if inner_res == Ty::Unknown && fb_inner_res != Ty::Unknown {
                    inner_res = fb_inner_res.clone();
                } else if inner_res != Ty::Unknown && fb_inner_res != Ty::Unknown {
                    self.expect_ty_match(
                        &inner_res,
                        &fb_inner_res,
                        fallback.body.span,
                        &format!("`{fn_name}` fallback return value"),
                    );
                }
                if inner_res == Ty::Unknown {
                    inner_res = match expected {
                        Some(Ty::Option(ei)) if !matches!(**ei, Ty::Unknown | Ty::Error) => {
                            self.resolve_ty(ei)
                        }
                        _ => Ty::Unit,
                    };
                }
                let full_opt = Ty::Option(Box::new(inner_res.clone()));
                typed_opt.ty = full_opt.clone();
                fallback.body.ty = full_opt.clone();
                if let Some(tail) = fallback.body.tail.as_mut()
                    && matches!(tail.ty, Ty::Option(_))
                {
                    tail.ty = full_opt.clone();
                }
                TypedExpr {
                    kind: TypedExprKind::OptionOrElse {
                        opt: Box::new(typed_opt.clone()),
                        fallback: Box::new(fallback),
                        inner_ty: inner_res,
                    },
                    ty: full_opt,
                    span,
                }
            }
            Ty::Error => TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            },
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`{fn_name}` fallback must return `Option[T]`, found `{}`",
                            self.ty_str(&other)
                        ),
                        fallback.body.span,
                    )
                    .with_expected("Option[T]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_result_or_else(
        &mut self,
        fn_name: &str,
        typed_res: &mut TypedExpr,
        ok: Ty,
        err: Ty,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let mut ok_res = self.resolve_ty(&ok);
        let mut err_res = self.resolve_ty(&err);
        let exp_ret = match expected {
            Some(Ty::Result(eok, eerr)) => Some(Ty::Result(eok.clone(), eerr.clone())),
            _ if ok_res != Ty::Unknown && ok_res != Ty::Error => {
                Some(Ty::Result(Box::new(ok_res.clone()), Box::new(Ty::Unknown)))
            }
            _ => None,
        };
        let Some(mut fallback) = self.resolve_traversal_callback(
            args,
            1,
            vec![err_res.clone()],
            exp_ret.as_ref(),
            false,
            fn_name,
            span,
        ) else {
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        };
        if err_res == Ty::Unknown {
            err_res = fallback
                .params
                .first()
                .map(|(_, t)| self.resolve_ty(t))
                .filter(|t| !matches!(t, Ty::Unknown | Ty::Error))
                .unwrap_or(Ty::Unit);
            if let Some((_, pty)) = fallback.params.first_mut()
                && *pty == Ty::Unknown
            {
                *pty = err_res.clone();
            }
        }
        let body_ty = self.resolve_ty(&fallback.body.ty);
        match body_ty {
            Ty::Result(fb_ok, fb_err) => {
                let fb_ok_res = self.resolve_ty(&fb_ok);
                let mut out_err_ty = self.resolve_ty(&fb_err);
                if ok_res == Ty::Unknown && fb_ok_res != Ty::Unknown {
                    ok_res = fb_ok_res.clone();
                } else if ok_res != Ty::Unknown && fb_ok_res != Ty::Unknown {
                    self.expect_ty_match(
                        &ok_res,
                        &fb_ok_res,
                        fallback.body.span,
                        &format!("`{fn_name}` fallback ok type"),
                    );
                }
                if ok_res == Ty::Unknown {
                    ok_res = match expected {
                        Some(Ty::Result(eok, _)) if !matches!(**eok, Ty::Unknown | Ty::Error) => {
                            self.resolve_ty(eok)
                        }
                        _ => Ty::Unit,
                    };
                }
                if out_err_ty == Ty::Unknown {
                    out_err_ty = match expected {
                        Some(Ty::Result(_, eerr)) if !matches!(**eerr, Ty::Unknown | Ty::Error) => {
                            self.resolve_ty(eerr)
                        }
                        _ => Ty::Unit,
                    };
                }
                typed_res.ty = Ty::Result(Box::new(ok_res.clone()), Box::new(err_res));
                let full_out = Ty::Result(Box::new(ok_res.clone()), Box::new(out_err_ty.clone()));
                fallback.body.ty = full_out.clone();
                if let Some(tail) = fallback.body.tail.as_mut()
                    && matches!(tail.ty, Ty::Result(_, _))
                {
                    tail.ty = full_out.clone();
                }
                TypedExpr {
                    kind: TypedExprKind::ResultOrElse {
                        res: Box::new(typed_res.clone()),
                        fallback: Box::new(fallback),
                        ok_ty: ok_res,
                        out_err_ty,
                    },
                    ty: full_out,
                    span,
                }
            }
            Ty::Error => TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            },
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`{fn_name}` fallback must return `Result[T, F]`, found `{}`",
                            self.ty_str(&other)
                        ),
                        fallback.body.span,
                    )
                    .with_expected("Result[T, F]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    fn check_result_to_option(
        &mut self,
        fn_name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        extract_err: bool,
        span: Span,
    ) -> TypedExpr {
        if args.len() != 1 {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!("`{fn_name}` expects 1 argument (res), found {}", args.len()),
                    span,
                )
                .with_expected("1")
                .with_actual(args.len().to_string()),
            );
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        }
        let exp_res = match expected {
            Some(Ty::Option(t)) if !matches!(**t, Ty::Unknown | Ty::Error) => {
                if extract_err {
                    Some(Ty::Result(Box::new(Ty::Unknown), t.clone()))
                } else {
                    Some(Ty::Result(t.clone(), Box::new(Ty::Unknown)))
                }
            }
            _ => None,
        };
        let mut typed_res = self.check_expr(&args[0], exp_res.as_ref());
        let res_ty = self.resolve_ty(&typed_res.ty);
        let (ok_raw, err_raw) = match res_ty {
            Ty::Result(ok, err) => (*ok, *err),
            Ty::Error => {
                return TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                };
            }
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`{fn_name}` expects `Result[T, E]` as argument, found `{}`",
                            self.ty_str(&other)
                        ),
                        typed_res.span,
                    )
                    .with_expected("Result[T, E]")
                    .with_actual(self.ty_str(&other)),
                );
                return TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                };
            }
        };
        let mut ok_ty = self.resolve_ty(&ok_raw);
        let mut err_ty = self.resolve_ty(&err_raw);
        if extract_err && err_ty == Ty::Unknown {
            err_ty = match expected {
                Some(Ty::Option(t)) if !matches!(**t, Ty::Unknown | Ty::Error) => {
                    self.resolve_ty(t)
                }
                _ => Ty::Unit,
            };
        }
        if !extract_err && ok_ty == Ty::Unknown {
            ok_ty = match expected {
                Some(Ty::Option(t)) if !matches!(**t, Ty::Unknown | Ty::Error) => {
                    self.resolve_ty(t)
                }
                _ => Ty::Unit,
            };
        }
        let full_res_ty = Ty::Result(Box::new(ok_ty.clone()), Box::new(err_ty.clone()));
        typed_res.ty = full_res_ty.clone();
        let target_ty = if extract_err { err_ty } else { ok_ty };
        let opt_ty = Ty::Option(Box::new(target_ty.clone()));
        let wild_pat = TypedPattern {
            kind: TypedPatternKind::Wildcard,
            ty: Ty::Unknown,
            span,
        };
        let (some_pat, some_body) = if target_ty == Ty::Unit {
            (
                TypedPattern {
                    kind: TypedPatternKind::Wildcard,
                    ty: Ty::Unit,
                    span,
                },
                TypedExpr {
                    kind: TypedExprKind::OptionSome(Box::new(TypedExpr {
                        kind: TypedExprKind::UnitLit,
                        ty: Ty::Unit,
                        span,
                    })),
                    ty: opt_ty.clone(),
                    span,
                },
            )
        } else {
            let bind = if extract_err { "__gob_err" } else { "__gob_ok" };
            (
                TypedPattern {
                    kind: TypedPatternKind::Var(bind.to_string()),
                    ty: target_ty.clone(),
                    span,
                },
                TypedExpr {
                    kind: TypedExprKind::OptionSome(Box::new(TypedExpr {
                        kind: TypedExprKind::Var(bind.to_string()),
                        ty: target_ty,
                        span,
                    })),
                    ty: opt_ty.clone(),
                    span,
                },
            )
        };
        let none_body = TypedExpr {
            kind: TypedExprKind::OptionNone,
            ty: opt_ty.clone(),
            span,
        };
        let arms = if extract_err {
            vec![
                TypedMatchArm {
                    pattern: TypedPattern {
                        kind: TypedPatternKind::ResultOk(Box::new(wild_pat)),
                        ty: full_res_ty.clone(),
                        span,
                    },
                    body: none_body,
                    span,
                },
                TypedMatchArm {
                    pattern: TypedPattern {
                        kind: TypedPatternKind::ResultErr(Box::new(some_pat)),
                        ty: full_res_ty,
                        span,
                    },
                    body: some_body,
                    span,
                },
            ]
        } else {
            vec![
                TypedMatchArm {
                    pattern: TypedPattern {
                        kind: TypedPatternKind::ResultOk(Box::new(some_pat)),
                        ty: full_res_ty.clone(),
                        span,
                    },
                    body: some_body,
                    span,
                },
                TypedMatchArm {
                    pattern: TypedPattern {
                        kind: TypedPatternKind::ResultErr(Box::new(wild_pat)),
                        ty: full_res_ty,
                        span,
                    },
                    body: none_body,
                    span,
                },
            ]
        };
        TypedExpr {
            kind: TypedExprKind::Match {
                scrutinee: Box::new(typed_res),
                arms,
            },
            ty: opt_ty,
            span,
        }
    }

    fn check_option_is_variant(
        &mut self,
        fn_name: &str,
        args: &[Expr],
        expect_some: bool,
        span: Span,
    ) -> TypedExpr {
        if args.len() != 1 {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!("`{fn_name}` expects 1 argument (opt), found {}", args.len()),
                    span,
                )
                .with_expected("1")
                .with_actual(args.len().to_string()),
            );
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        }
        let typed_opt = self.check_expr(&args[0], None);
        let opt_ty = self.resolve_ty(&typed_opt.ty);
        match opt_ty {
            Ty::Option(_) => {
                let arms = vec![
                    TypedMatchArm {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::OptionSome(Box::new(TypedPattern {
                                kind: TypedPatternKind::Wildcard,
                                ty: Ty::Unknown,
                                span,
                            })),
                            ty: opt_ty.clone(),
                            span,
                        },
                        body: TypedExpr {
                            kind: TypedExprKind::BoolLit(expect_some),
                            ty: Ty::Bool,
                            span,
                        },
                        span,
                    },
                    TypedMatchArm {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::OptionNone,
                            ty: opt_ty,
                            span,
                        },
                        body: TypedExpr {
                            kind: TypedExprKind::BoolLit(!expect_some),
                            ty: Ty::Bool,
                            span,
                        },
                        span,
                    },
                ];
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(typed_opt),
                        arms,
                    },
                    ty: Ty::Bool,
                    span,
                }
            }
            Ty::Error => TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            },
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`{fn_name}` expects `Option[T]` as argument, found `{}`",
                            self.ty_str(&other)
                        ),
                        typed_opt.span,
                    )
                    .with_expected("Option[T]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    fn check_result_is_variant(
        &mut self,
        fn_name: &str,
        args: &[Expr],
        expect_ok: bool,
        span: Span,
    ) -> TypedExpr {
        if args.len() != 1 {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!("`{fn_name}` expects 1 argument (res), found {}", args.len()),
                    span,
                )
                .with_expected("1")
                .with_actual(args.len().to_string()),
            );
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        }
        let typed_res = self.check_expr(&args[0], None);
        let res_ty = self.resolve_ty(&typed_res.ty);
        match res_ty {
            Ty::Result(_, _) => {
                let arms = vec![
                    TypedMatchArm {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::ResultOk(Box::new(TypedPattern {
                                kind: TypedPatternKind::Wildcard,
                                ty: Ty::Unknown,
                                span,
                            })),
                            ty: res_ty.clone(),
                            span,
                        },
                        body: TypedExpr {
                            kind: TypedExprKind::BoolLit(expect_ok),
                            ty: Ty::Bool,
                            span,
                        },
                        span,
                    },
                    TypedMatchArm {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::ResultErr(Box::new(TypedPattern {
                                kind: TypedPatternKind::Wildcard,
                                ty: Ty::Unknown,
                                span,
                            })),
                            ty: res_ty,
                            span,
                        },
                        body: TypedExpr {
                            kind: TypedExprKind::BoolLit(!expect_ok),
                            ty: Ty::Bool,
                            span,
                        },
                        span,
                    },
                ];
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(typed_res),
                        arms,
                    },
                    ty: Ty::Bool,
                    span,
                }
            }
            Ty::Error => TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            },
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`{fn_name}` expects `Result[T, E]` as argument, found `{}`",
                            self.ty_str(&other)
                        ),
                        typed_res.span,
                    )
                    .with_expected("Result[T, E]")
                    .with_actual(self.ty_str(&other)),
                );
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }
}
