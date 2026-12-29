//! Tier 1 (non-escaping) capturing lambdas:
//! - Deterministic free-variable capture analysis (first-appearance AST order, transitive
//!   across nested lambdas, excluding module `const`s, functions, types, effects, and modules).
//! - Unique nominal environment struct types (`__ClosureEnv_<id>`) kept strictly distinct
//!   from `Ty::Fn` so the erasure/coercion boundary can later evolve into Tier 2 boxing.
//! - Bounded specialization of user/stdlib/local higher-order functions taking `fn(...) -> ...`
//!   when invoked with concrete `Ty::Closure` arguments (direct lambda or local alias).
//! - Centralized `E0215_ESCAPING_CLOSURE` rejection at the Tier 1 escape boundary.

use std::collections::{HashMap, HashSet};

use gobln_syntax::Span;
use gobln_syntax::ast::{
    Block, Expr, ExprKind, FnDecl, InterpPart, Lambda, Pattern, PatternKind, Stmt, TypeExpr,
    TypeExprKind,
};
use gobln_syntax::diagnostic::{E0202_TYPE_MISMATCH, E0206_ARITY_MISMATCH, E0215_ESCAPING_CLOSURE};

use crate::checker::TypeChecker;
use crate::typed_ast::{
    TypedBlock, TypedExpr, TypedExprKind, TypedFn, TypedLambda, TypedPattern, TypedPatternKind,
    TypedStmt,
};
use crate::types::{FnId, FnSig, StructDef, Ty, TypeId};

/// Maximum recursion depth when specializing chained HOF calls for capturing lambdas.
pub(crate) const MAX_CLOSURE_SPEC_DEPTH: usize = 8;
/// Maximum total HOF specializations per compilation unit to prevent code blowup.
pub(crate) const MAX_CLOSURE_SPEC_COUNT: usize = 64;

/// Cache key for Tier 1 HOF specialization on concrete closure env types or fn-ref targets.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ClosureSpecKey {
    pub orig_fn: FnId,
    pub concrete_type_args: Vec<Ty>,
    /// Per-parameter optional `Closure.id` for parameters specialized to a capturing lambda.
    pub closure_param_ids: Vec<Option<u32>>,
    /// Per-parameter optional `FnId` for parameters specialized to a concrete non-capturing fn.
    pub fn_ref_param_ids: Vec<Option<FnId>>,
}

/// Returns `true` if `decl` declares any parameter whose type contains `fn(...) -> ...`.
pub(crate) fn fn_decl_has_fn_param(decl: &FnDecl) -> bool {
    decl.params.iter().any(|p| type_expr_has_fn(&p.ty))
}

fn type_expr_has_fn(te: &TypeExpr) -> bool {
    match &te.kind {
        TypeExprKind::Fn { .. } => true,
        _ => false,
    }
}

/// Collects all enclosing local value bindings referenced freely inside `lam`,
/// in **deterministic first-appearance AST order** (deduplicated).
///
/// Module `const`s, global/local `fn` items, types, effects, enum variants, and
/// module namespaces are excluded — only bindings in `checker.scopes` are captured.
/// Transitive captures through nested lambdas are collected automatically.
pub(crate) fn collect_lambda_free_vars(
    checker: &TypeChecker<'_>,
    lam: &Lambda,
) -> Vec<(String, Ty)> {
    let mut bound = HashSet::new();
    for p in &lam.params {
        if p != "_" {
            bound.insert(p.clone());
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    collect_block(checker, &lam.body, &bound, &mut seen, &mut out);
    out
}

fn maybe_capture(
    checker: &TypeChecker<'_>,
    name: &str,
    bound: &HashSet<String>,
    seen: &mut HashSet<String>,
    out: &mut Vec<(String, Ty)>,
) {
    if name == "_" || bound.contains(name) || seen.contains(name) {
        return;
    }
    if let Some(ty) = checker.lookup_var(name) {
        seen.insert(name.to_string());
        out.push((name.to_string(), ty));
    } else if let Some((head, _)) = name.split_once("::")
        && !bound.contains(head)
        && !seen.contains(head)
        && let Some(ty) = checker.lookup_var(head)
    {
        seen.insert(head.to_string());
        out.push((head.to_string(), ty));
    }
}

fn collect_pat_vars(pat: &Pattern, out: &mut HashSet<String>) {
    match &pat.kind {
        PatternKind::Var(name) => {
            if name != "_" {
                out.insert(name.clone());
            }
        }
        PatternKind::Tuple(elems) => {
            for e in elems {
                collect_pat_vars(e, out);
            }
        }
        PatternKind::Enum { args, .. } => {
            for a in args {
                collect_pat_vars(a, out);
            }
        }
        PatternKind::Wildcard
        | PatternKind::IntLit(_)
        | PatternKind::CharLit(_)
        | PatternKind::BoolLit(_)
        | PatternKind::StringLit(_)
        | PatternKind::Unit => {}
    }
}

fn collect_block(
    checker: &TypeChecker<'_>,
    block: &Block,
    bound: &HashSet<String>,
    seen: &mut HashSet<String>,
    out: &mut Vec<(String, Ty)>,
) {
    let mut inner = bound.clone();
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let { pattern, value, .. } => {
                collect_expr(checker, value, &inner, seen, out);
                collect_pat_vars(pattern, &mut inner);
            }
            Stmt::Guard { cond, .. } => collect_expr(checker, cond, &inner, seen, out),
            Stmt::Expr { expr, .. } => collect_expr(checker, expr, &inner, seen, out),
            // Named local `fn` items are permanently non-capturing, so they never introduce captures.
            Stmt::Fn(_) => {}
        }
    }
    if let Some(tail) = &block.tail {
        collect_expr(checker, tail, &inner, seen, out);
    }
}

fn collect_expr(
    checker: &TypeChecker<'_>,
    expr: &Expr,
    bound: &HashSet<String>,
    seen: &mut HashSet<String>,
    out: &mut Vec<(String, Ty)>,
) {
    match &expr.kind {
        ExprKind::IntLit(_, _)
        | ExprKind::FloatLit(_, _)
        | ExprKind::CharLit(_)
        | ExprKind::BoolLit(_)
        | ExprKind::StringLit(_)
        | ExprKind::UnitLit
        | ExprKind::Hole(_) => {}
        ExprKind::StringInterp(parts) => {
            for p in parts {
                if let InterpPart::Expr(e) = p {
                    collect_expr(checker, e, bound, seen, out);
                }
            }
        }
        ExprKind::Var(name) => maybe_capture(checker, name, bound, seen, out),
        ExprKind::Tuple(es) | ExprKind::ArrayLit(es) => {
            for e in es {
                collect_expr(checker, e, bound, seen, out);
            }
        }
        ExprKind::Lambda(inner_lam) => {
            let mut inner = bound.clone();
            for p in &inner_lam.params {
                if p != "_" {
                    inner.insert(p.clone());
                }
            }
            collect_block(checker, &inner_lam.body, &inner, seen, out);
        }
        ExprKind::EnumCtor { args, .. } | ExprKind::TypeCtor { args, .. } => {
            for a in args {
                collect_expr(checker, a, bound, seen, out);
            }
        }
        ExprKind::Conv { expr: inner, .. }
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::RangeFrom { start: inner }
        | ExprKind::Unary { operand: inner, .. }
        | ExprKind::FieldAccess { base: inner, .. }
        | ExprKind::TupleIndex { base: inner, .. }
        | ExprKind::Try(inner) => collect_expr(checker, inner, bound, seen, out),
        ExprKind::Path(_) => {}
        ExprKind::Range { start, end, .. } => {
            collect_expr(checker, start, bound, seen, out);
            collect_expr(checker, end, bound, seen, out);
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            collect_expr(checker, lhs, bound, seen, out);
            collect_expr(checker, rhs, bound, seen, out);
        }
        ExprKind::Call { callee, args, .. } => {
            collect_expr(checker, callee, bound, seen, out);
            for a in args {
                collect_expr(checker, a, bound, seen, out);
            }
        }
        ExprKind::Index { base, index } => {
            collect_expr(checker, base, bound, seen, out);
            collect_expr(checker, index, bound, seen, out);
        }
        ExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_expr(checker, cond, bound, seen, out);
            collect_block(checker, then_branch, bound, seen, out);
            collect_expr(checker, else_branch, bound, seen, out);
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_expr(checker, scrutinee, bound, seen, out);
            for arm in arms {
                let mut inner = bound.clone();
                collect_pat_vars(&arm.pattern, &mut inner);
                if let Some(g) = &arm.guard {
                    collect_expr(checker, g, &inner, seen, out);
                }
                collect_expr(checker, &arm.body, &inner, seen, out);
            }
        }
        ExprKind::Handle { body, arms } => {
            collect_expr(checker, body, bound, seen, out);
            for arm in arms {
                let mut inner = bound.clone();
                for p in &arm.params {
                    if p != "_" {
                        inner.insert(p.clone());
                    }
                }
                collect_expr(checker, &arm.body, &inner, seen, out);
            }
        }
        ExprKind::Block(b) => collect_block(checker, b, bound, seen, out),
        ExprKind::Return(opt) => {
            if let Some(e) = opt {
                collect_expr(checker, e, bound, seen, out);
            }
        }
    }
}

/// Centralized Tier 1 escape-boundary diagnostic (`E0215_ESCAPING_CLOSURE`).
/// Retained for diagnostic constant stability; Tier 2 fat-closure boxing handles escaping closures.
#[allow(dead_code)]
pub(crate) fn emit_escaping_closure_diag(checker: &mut TypeChecker<'_>, span: Span, context: &str) {
    checker.diagnostics.push(
    checker
      .diag(
        E0215_ESCAPING_CLOSURE,
        format!("capturing lambda cannot escape in {context}"),
        span,
      )
      .with_expected("non-capturing `fn(...)` or non-escaping Tier 1 call site")
      .with_actual("capturing lambda")
      .with_hint(
        "Capturing lambdas are currently Tier 1 (non-escaping) only: pass captured values as explicit parameters, use a non-capturing lambda or named `fn`, or keep the lambda at its local/HOF/fused-loop call site.",
      ),
  );
}

/// Converts a `TypedExpr` of type `Ty::Closure` into a Tier 2 2-word fat pointer `Ty::Fn`
/// wrapped in `TypedExprKind::ClosureErase`. Returns non-closure expressions unchanged.
pub(crate) fn erase_closure_to_fn(expr: TypedExpr) -> TypedExpr {
    let span = expr.span;
    let Ty::Closure(c) = expr.ty.clone() else {
        return expr;
    };
    let fn_ty = Ty::Fn {
        params: c.params,
        ret: Box::new(c.ret),
        effects: c.effects,
    };
    TypedExpr {
        kind: TypedExprKind::ClosureErase {
            env_type_id: c.env_ty_id,
            fn_id: c.fn_id,
            closure: Box::new(expr),
        },
        ty: fn_ty,
        span,
    }
}

/// Coerces `expr` from `Ty::Closure` to `Ty::Fn` when `expected` is a `Ty::Fn` slot.
pub(crate) fn coerce_closure_if_expected_fn(
    checker: &TypeChecker<'_>,
    expr: TypedExpr,
    expected: &Ty,
) -> TypedExpr {
    if matches!(checker.resolve_ty(&expr.ty), Ty::Closure(_))
        && matches!(checker.resolve_ty(expected), Ty::Fn { .. })
    {
        erase_closure_to_fn(expr)
    } else {
        expr
    }
}

/// Returns `true` if `a` and `b` represent compatible callable signatures (allowing
/// heterogeneous `Ty::Closure` + `Ty::Closure` or `Ty::Closure` + `Ty::Fn` to merge as `Ty::Fn`).
pub(crate) fn closure_fn_sig_of(
    checker: &TypeChecker<'_>,
    ty: &Ty,
) -> Option<(Vec<Ty>, Ty, Vec<String>)> {
    match checker.resolve_ty(ty) {
        Ty::Fn {
            params,
            ret,
            effects,
        } => Some((params, *ret, effects)),
        Ty::Closure(c) => Some((c.params, c.ret, c.effects)),
        _ => None,
    }
}

/// Rejects `ty` if it contains any `Ty::Closure` escaping into a return value, collection,
/// struct/enum field, or type-erased slot.
#[allow(dead_code)]
pub(crate) fn forbid_escaping_closure_ty(
    checker: &mut TypeChecker<'_>,
    ty: &Ty,
    span: Span,
    context: &str,
) -> bool {
    let r = checker.resolve_ty(ty);
    if matches!(r, Ty::Closure(_)) {
        emit_escaping_closure_diag(checker, span, context);
        true
    } else {
        false
    }
}

impl<'a> TypeChecker<'a> {
    pub(crate) fn record_fn_ref_alias(&mut self, name: String, fn_id: FnId) {
        if let Some(top) = self.fn_ref_alias_scopes.last_mut() {
            top.insert(name, fn_id);
        }
    }

    pub(crate) fn lookup_fn_ref_alias(&self, name: &str) -> Option<FnId> {
        for scope in self.fn_ref_alias_scopes.iter().rev() {
            if let Some(&fid) = scope.get(name) {
                return Some(fid);
            }
        }
        None
    }

    /// Builds a Tier 1 unique nominal closure (`ClosureEnv#<id>`) + static `TypedFn` whose
    /// leading parameter is the borrowed environment struct `__closure_env_<id>`.
    pub(crate) fn build_tier1_closure_expr(
        &mut self,
        lam: &Lambda,
        captures: Vec<(String, Ty)>,
        param_tys: Vec<Ty>,
        expected_ret: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let closure_id = self.next_closure_id;
        self.next_closure_id += 1;

        // 1. Register the unique nominal env struct with deterministic capture field order.
        let env_ty_id = TypeId(self.structs.len());
        let env_name = format!("__ClosureEnv_{closure_id}");
        self.structs.push(StructDef {
            id: env_ty_id,
            name: env_name.clone(),
            fields: captures.clone(),
            is_c_repr: false,
            span,
        });
        self.struct_defaults.push(vec![None; captures.len()]);

        // 2. Capture values from the enclosing scope (as `TypedExpr::Var`).
        let capture_exprs: Vec<TypedExpr> = captures
            .iter()
            .map(|(name, ty)| TypedExpr {
                kind: TypedExprKind::Var(name.clone()),
                ty: ty.clone(),
                span,
            })
            .collect();

        // 3. Check the lambda body while tracking the exact effects actually invoked inside it
        //    so a pure capturing lambda defined inside `main() with(Console)` stays pure!
        self.used_effects_stack.push(HashSet::new());
        let typed_lam = self.check_lambda(lam, param_tys, expected_ret, false);
        let used_effs_set = self.used_effects_stack.pop().unwrap_or_default();
        let mut used_effs: Vec<String> = used_effs_set.into_iter().collect();
        used_effs.sort();

        let user_param_tys: Vec<Ty> = typed_lam.params.iter().map(|(_, t)| t.clone()).collect();
        let ret_ty = typed_lam.body.ty.clone();

        // 4. Prepend `let <cap_i> = __closure_env_<id>.<cap_i>;` so `borrow.rs` marks env as
        //    `Borrowed`, `rc.rs` retains RC fields safely on extraction (no UAF on repeated calls
        //    or returns!), and Phase 1/2 inlining + SROA eliminate the env entirely.
        let env_param_name = format!("__closure_env_{closure_id}");
        let env_ty = Ty::Struct(env_ty_id);
        let mut stmts = Vec::with_capacity(captures.len() + typed_lam.body.stmts.len());
        for (field_idx, (cname, cty)) in captures.iter().enumerate() {
            stmts.push(TypedStmt::Let {
                pattern: TypedPattern {
                    kind: TypedPatternKind::Var(cname.clone()),
                    ty: cty.clone(),
                    span,
                },
                value: TypedExpr {
                    kind: TypedExprKind::FieldAccess {
                        base: Box::new(TypedExpr {
                            kind: TypedExprKind::Var(env_param_name.clone()),
                            ty: env_ty.clone(),
                            span,
                        }),
                        type_id: env_ty_id,
                        field_idx,
                    },
                    ty: cty.clone(),
                    span,
                },
                span,
            });
        }
        stmts.extend(typed_lam.body.stmts);

        let mut fn_params = Vec::with_capacity(typed_lam.params.len() + 1);
        fn_params.push((env_param_name, env_ty));
        fn_params.extend(typed_lam.params);

        let fn_id = FnId(self.fn_sigs.len());
        let fn_name = format!("__closure_{closure_id}");
        self.fn_sigs.push(FnSig {
            id: fn_id,
            name: fn_name.clone(),
            params: fn_params.clone(),
            ret: ret_ty.clone(),
            effects: used_effs.clone(),
            span,
        });
        self.generated_fns.push(TypedFn {
            id: fn_id,
            name: fn_name,
            params: fn_params,
            ret_ty: ret_ty.clone(),
            effects: used_effs.clone(),
            failed_err_tys: vec![],
            requires: vec![],
            ensures: vec![],
            body: TypedBlock {
                stmts,
                tail: typed_lam.body.tail,
                ty: ret_ty.clone(),
                span: typed_lam.body.span,
            },
            span,
        });

        TypedExpr {
            kind: TypedExprKind::ClosureNew {
                env_type_id: env_ty_id,
                fn_id,
                captures: capture_exprs,
            },
            ty: Ty::Closure(Box::new(crate::types::ClosureTy {
                id: closure_id,
                env_ty_id,
                fn_id,
                params: user_param_tys,
                ret: ret_ty,
                effects: used_effs,
            })),
            span,
        }
    }

    /// Checks a standalone lambda (`expected == None`) — non-capturing requires explicit
    /// type annotations if not inferred; capturing builds a unique Tier 1 `ClosureEnv#<id>`.
    pub(crate) fn check_standalone_lambda(&mut self, lam: &Lambda, span: Span) -> TypedExpr {
        let mut param_tys = Vec::with_capacity(lam.params.len());
        let mut all_annotated = true;
        for p_opt in &lam.param_tys {
            if let Some(te) = p_opt {
                param_tys.push(self.resolve_type_expr(te));
            } else {
                all_annotated = false;
                param_tys.push(Ty::Error);
            }
        }
        if !all_annotated {
            self.diagnostics.push(
        self
          .diag(
            E0202_TYPE_MISMATCH,
            "standalone lambda requires explicit parameter type annotations",
            span,
          )
          .with_hint("Annotate parameters (e.g. `let f = |x: i64| x + k;`) or pass the lambda directly to a traversal or higher-order call."),
      );
            return self.err_expr(span);
        }
        let expected_ret = lam.ret_type.as_ref().map(|rt| self.resolve_type_expr(rt));
        let captures = collect_lambda_free_vars(self, lam);
        if captures.is_empty() {
            let typed_lam = self.check_lambda(lam, param_tys.clone(), expected_ret.as_ref(), false);
            let ret_ty = typed_lam.body.ty.clone();
            let fn_id = FnId(self.fn_sigs.len());
            let fn_name = format!("__lambda_{}", fn_id.0);
            self.fn_sigs.push(FnSig {
                id: fn_id,
                name: fn_name.clone(),
                params: typed_lam.params.clone(),
                ret: ret_ty.clone(),
                effects: vec![],
                span,
            });
            self.generated_fns.push(TypedFn {
                id: fn_id,
                name: fn_name,
                params: typed_lam.params,
                ret_ty: ret_ty.clone(),
                effects: vec![],
                failed_err_tys: vec![],
                requires: vec![],
                ensures: vec![],
                body: typed_lam.body,
                span,
            });
            return TypedExpr {
                kind: TypedExprKind::FnRef(fn_id),
                ty: Ty::Fn {
                    params: param_tys,
                    ret: Box::new(ret_ty),
                    effects: vec![],
                },
                span,
            };
        }
        self.build_tier1_closure_expr(lam, captures, param_tys, expected_ret.as_ref(), span)
    }

    /// Checks a capturing lambda directly in an expected `Ty::Fn` slot by boxing it into a
    /// Tier 2 2-word fat pointer (`TypedExprKind::ClosureErase`).
    pub(crate) fn check_erased_lambda(
        &mut self,
        lam: &Lambda,
        captures: Vec<(String, Ty)>,
        params: &[Ty],
        ret: &Ty,
        effects: &[String],
        span: Span,
    ) -> TypedExpr {
        let prev_effects = self.current_effects.clone();
        self.current_effects = effects.iter().cloned().collect();
        let closure_expr =
            self.build_tier1_closure_expr(lam, captures, params.to_vec(), Some(ret), span);
        self.current_effects = prev_effects;
        let Ty::Closure(c) = closure_expr.ty.clone() else {
            return closure_expr;
        };
        if c.params.len() == params.len() {
            for (a, e) in c.params.iter().zip(params.iter()) {
                self.expect_ty_match(e, a, span, "lambda parameter");
            }
        }
        self.expect_ty_match(ret, &c.ret, closure_expr.span, "lambda return value");
        let fn_ty = Ty::Fn {
            params: params.to_vec(),
            ret: Box::new(ret.clone()),
            effects: effects.to_vec(),
        };
        TypedExpr {
            kind: TypedExprKind::ClosureErase {
                env_type_id: c.env_ty_id,
                fn_id: c.fn_id,
                closure: Box::new(closure_expr),
            },
            ty: fn_ty,
            span,
        }
    }

    /// Checks a unified indirect call through an erased `Ty::Fn` value (`callee(args...)`).
    pub(crate) fn check_indirect_call(
        &mut self,
        callee: TypedExpr,
        label: &str,
        args: &[Expr],
        span: Span,
    ) -> TypedExpr {
        let Ty::Fn {
            params,
            ret,
            effects,
        } = self.resolve_ty(&callee.ty)
        else {
            return self.err_expr(span);
        };
        if args.len() != params.len() {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "function value `{label}` expects {} argument(s), found {}",
                        params.len(),
                        args.len()
                    ),
                    span,
                )
                .with_expected(params.len().to_string())
                .with_actual(args.len().to_string()),
            );
        }
        for eff in &effects {
            self.require_effect_with_actual(eff, Some(&effects), label, span);
        }
        let mut typed_args = Vec::with_capacity(args.len());
        for (idx, arg) in args.iter().enumerate() {
            let exp = params.get(idx);
            let ta = self.check_expr(arg, exp);
            if let Some(exp_ty) = exp {
                self.expect_ty_match(
                    exp_ty,
                    &ta.ty,
                    ta.span,
                    &format!("argument {} of `{label}`", idx + 1),
                );
            }
            typed_args.push(ta);
        }
        TypedExpr {
            kind: TypedExprKind::CallIndirect(Box::new(crate::typed_ast::TypedCallIndirect {
                callee,
                args: typed_args,
                param_tys: params,
                ret_ty: (*ret).clone(),
            })),
            ty: *ret,
            span,
        }
    }

    /// Checks a direct call to a local `Ty::Closure` variable `f(args...)`.
    pub(crate) fn check_closure_var_call(
        &mut self,
        var_name: &str,
        closure_ty: Ty,
        args: &[Expr],
        span: Span,
    ) -> TypedExpr {
        let Ty::Closure(c) = closure_ty else {
            return self.err_expr(span);
        };
        let env_ty_id = c.env_ty_id;
        let fn_id = c.fn_id;
        let params = c.params;
        let ret = c.ret;
        let effects = c.effects;
        if args.len() != params.len() {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "closure `{var_name}` expects {} argument(s), found {}",
                        params.len(),
                        args.len()
                    ),
                    span,
                )
                .with_expected(params.len().to_string())
                .with_actual(args.len().to_string()),
            );
        }
        for eff in &effects {
            self.require_effect_with_actual(eff, Some(&effects), var_name, span);
        }
        let mut typed_args = Vec::with_capacity(args.len());
        for (idx, arg) in args.iter().enumerate() {
            let exp = params.get(idx);
            let ta = self.check_expr(arg, exp);
            if let Some(exp_ty) = exp {
                self.expect_ty_match(
                    exp_ty,
                    &ta.ty,
                    ta.span,
                    &format!("argument {} of closure `{var_name}`", idx + 1),
                );
            }
            typed_args.push(ta);
        }
        let env_ty = Ty::Struct(env_ty_id);
        TypedExpr {
            kind: TypedExprKind::ClosureCall {
                fn_id,
                env: Box::new(TypedExpr {
                    kind: TypedExprKind::Var(var_name.to_string()),
                    ty: env_ty,
                    span,
                }),
                args: typed_args,
            },
            ty: ret,
            span,
        }
    }

    /// Adapts a local `Ty::Closure` alias variable `f` into a `TypedLambda` invoking
    /// `ClosureCall { fn_id, env: Var(f), args: params }` for fused loop builtins and
    /// built-in combinators (immune to outer variable shadowing!).
    pub(crate) fn make_closure_alias_lambda(
        &mut self,
        var_name: &str,
        closure_ty: &Ty,
        expected_params: &[Ty],
        expected_ret: Option<&Ty>,
        span: Span,
    ) -> Option<TypedLambda> {
        let Ty::Closure(c) = closure_ty else {
            return None;
        };
        let env_ty_id = c.env_ty_id;
        let fn_id = c.fn_id;
        let params = &c.params;
        let ret = &c.ret;
        let effects = &c.effects;
        if params.len() != expected_params.len() {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "closure `{var_name}` expects {} parameter(s), found {}",
                        expected_params.len(),
                        params.len()
                    ),
                    span,
                )
                .with_expected(expected_params.len().to_string())
                .with_actual(params.len().to_string()),
            );
            return None;
        }
        for (i, (actual_p, exp_p)) in params.iter().zip(expected_params.iter()).enumerate() {
            self.expect_ty_match(
                exp_p,
                actual_p,
                span,
                &format!("parameter {} of closure `{var_name}`", i + 1),
            );
        }
        if let Some(exp_r) = expected_ret {
            self.expect_ty_match(
                exp_r,
                ret,
                span,
                &format!("return type of closure `{var_name}`"),
            );
        }
        for eff in effects {
            self.require_effect_with_actual(eff, Some(effects), var_name, span);
        }
        let tmp_params: Vec<(String, Ty)> = params
            .iter()
            .enumerate()
            .map(|(i, t)| {
                (
                    format!("__closure_arg_{}_{i}", self.next_closure_id),
                    t.clone(),
                )
            })
            .collect();
        self.next_closure_id += 1;
        let call_args: Vec<TypedExpr> = tmp_params
            .iter()
            .map(|(n, t)| TypedExpr {
                kind: TypedExprKind::Var(n.clone()),
                ty: t.clone(),
                span,
            })
            .collect();
        let body_expr = TypedExpr {
            kind: TypedExprKind::ClosureCall {
                fn_id,
                env: Box::new(TypedExpr {
                    kind: TypedExprKind::Var(var_name.to_string()),
                    ty: Ty::Struct(env_ty_id),
                    span,
                }),
                args: call_args,
            },
            ty: ret.clone(),
            span,
        };
        Some(TypedLambda {
            params: tmp_params,
            body: TypedBlock {
                stmts: vec![],
                tail: Some(Box::new(body_expr)),
                ty: ret.clone(),
                span,
            },
            span,
        })
    }

    /// Checks a call to a non-generic function `fn_id`, automatically specializing it if any
    /// `fn(...) -> ...` parameter receives a Tier 1 capturing lambda (direct literal or alias).
    /// Returns `Some(expr)` when specialization handled the call, or `None` for normal dispatch.
    pub(crate) fn try_check_specialized_hof_call(
        &mut self,
        fn_name: &str,
        fn_id: FnId,
        args: &[Expr],
        span: Span,
    ) -> Option<TypedExpr> {
        let sig = self.fn_sigs[fn_id.0].clone();
        if args.len() != sig.params.len() {
            return None;
        }
        // Quick exit: does this call actually pass any capturing lambda, closure alias,
        // or concrete non-capturing fn/lambda target?
        let has_candidate = sig.params.iter().zip(args.iter()).any(|((_, pty), arg)| {
            matches!(pty, Ty::Fn { .. })
                && match &arg.kind {
                    ExprKind::Lambda(_) => true,
                    ExprKind::Var(name) => {
                        matches!(self.lookup_var(name), Some(Ty::Closure(_)))
                            || self.lookup_fn_ref_alias(name).is_some()
                            || self.fn_overloads.get(name).is_some_and(|v| v.len() == 1)
                    }
                    _ => false,
                }
        });
        if !has_candidate {
            return None;
        }

        // Look up AST `FnDecl` of the callee for specialization.
        // If unavailable, recursive, over-depth, or over budget, fall back to Tier 2 fat-closure boxing (`None`).
        let Some((owner_mod, decl)) = self.hof_fn_decls.get(&fn_id).cloned() else {
            return None;
        };

        // Bounded recursion & code-size guard (fall back to Tier 2 fat-closure boxing).
        if self.closure_spec_stack.contains(&fn_id)
            || self.closure_spec_stack.len() >= MAX_CLOSURE_SPEC_DEPTH
            || self.closure_spec_count >= MAX_CLOSURE_SPEC_COUNT
        {
            return None;
        }

        // Type-check arguments: capturing lambdas become unique `Ty::Closure` values;
        // non-capturing lambdas / named `fn`s record their concrete `FnId`.
        let mut typed_args = Vec::with_capacity(args.len());
        let mut spec_params = Vec::with_capacity(sig.params.len());
        let mut closure_param_ids: Vec<Option<u32>> = Vec::with_capacity(sig.params.len());
        let mut fn_ref_param_ids: Vec<Option<FnId>> = Vec::with_capacity(sig.params.len());
        let mut extra_effects: Vec<String> = Vec::new();

        for (idx, ((pname, pty), arg)) in sig.params.iter().zip(args.iter()).enumerate() {
            match (pty, &arg.kind) {
                (
                    Ty::Fn {
                        params,
                        ret,
                        effects,
                    },
                    ExprKind::Lambda(lam),
                ) => {
                    let captures = collect_lambda_free_vars(self, lam);
                    if !captures.is_empty() {
                        let prev_effects = self.current_effects.clone();
                        self.current_effects = effects.iter().cloned().collect();
                        let ta = self.build_tier1_closure_expr(
                            lam,
                            captures,
                            params.clone(),
                            Some(ret),
                            arg.span,
                        );
                        self.current_effects = prev_effects;
                        if let Ty::Closure(c) = &ta.ty {
                            if c.params.len() == params.len() {
                                for (a, e) in c.params.iter().zip(params.iter()) {
                                    self.expect_ty_match(
                                        e,
                                        a,
                                        arg.span,
                                        &format!("argument {} lambda parameter", idx + 1),
                                    );
                                }
                            }
                            self.expect_ty_match(
                                ret,
                                &c.ret,
                                arg.span,
                                &format!("argument {} lambda return", idx + 1),
                            );
                            for eff in &c.effects {
                                if !extra_effects.contains(eff) {
                                    extra_effects.push(eff.clone());
                                }
                            }
                            closure_param_ids.push(Some(c.id));
                        } else {
                            closure_param_ids.push(None);
                        }
                        fn_ref_param_ids.push(None);
                        spec_params.push((pname.clone(), ta.ty.clone()));
                        typed_args.push(ta);
                        continue;
                    }
                    // Non-capturing lambda: specialize callee directly to its static `FnId`.
                    let ta = self.check_expr(arg, Some(pty));
                    let fid_opt = match ta.kind {
                        TypedExprKind::FnRef(fid) => Some(fid),
                        _ => None,
                    };
                    closure_param_ids.push(None);
                    fn_ref_param_ids.push(fid_opt);
                    spec_params.push((pname.clone(), pty.clone()));
                    typed_args.push(ta);
                    continue;
                }
                (
                    Ty::Fn {
                        params: params_exp,
                        ret: ret_exp,
                        ..
                    },
                    ExprKind::Var(vname),
                ) => {
                    if let Some(cty) = self.lookup_var(vname)
                        && let Ty::Closure(ref c) = cty
                    {
                        let id = c.id;
                        let cp = c.params.clone();
                        let cr = c.ret.clone();
                        let ce = c.effects.clone();
                        if cp.len() == params_exp.len() {
                            for (a, e) in cp.iter().zip(params_exp.iter()) {
                                self.expect_ty_match(
                                    e,
                                    a,
                                    arg.span,
                                    &format!("argument {} of `{fn_name}`", idx + 1),
                                );
                            }
                        }
                        self.expect_ty_match(
                            ret_exp,
                            &cr,
                            arg.span,
                            &format!("argument {} of `{fn_name}`", idx + 1),
                        );
                        for eff in &ce {
                            if !extra_effects.contains(eff) {
                                extra_effects.push(eff.clone());
                            }
                        }
                        let ta = TypedExpr {
                            kind: TypedExprKind::Var(vname.clone()),
                            ty: cty.clone(),
                            span: arg.span,
                        };
                        closure_param_ids.push(Some(id));
                        fn_ref_param_ids.push(None);
                        spec_params.push((pname.clone(), cty));
                        typed_args.push(ta);
                        continue;
                    }
                    if let Some(fid) = self.lookup_fn_ref_alias(vname).or_else(|| {
                        self.fn_overloads
                            .get(vname)
                            .and_then(|v| (v.len() == 1).then_some(v[0]))
                    }) {
                        let ta = self.check_expr(arg, Some(pty));
                        self.expect_ty_match(
                            pty,
                            &ta.ty,
                            ta.span,
                            &format!("argument {} of `{fn_name}`", idx + 1),
                        );
                        closure_param_ids.push(None);
                        fn_ref_param_ids.push(Some(fid));
                        spec_params.push((pname.clone(), pty.clone()));
                        typed_args.push(ta);
                        continue;
                    }
                }
                _ => {}
            }
            let ta = self.check_expr(arg, Some(pty));
            self.expect_ty_match(
                pty,
                &ta.ty,
                ta.span,
                &format!("argument {} of `{fn_name}`", idx + 1),
            );
            closure_param_ids.push(None);
            fn_ref_param_ids.push(None);
            spec_params.push((pname.clone(), pty.clone()));
            typed_args.push(ta);
        }

        // Build merged effect list (callee's declared effects + captured lambda effects).
        let mut spec_effects = sig.effects.clone();
        for eff in &extra_effects {
            if !spec_effects.contains(eff) {
                spec_effects.push(eff.clone());
            }
        }
        spec_effects.sort();
        for eff in &spec_effects {
            self.require_effect_with_actual(eff, Some(&spec_effects), fn_name, span);
        }

        let key = ClosureSpecKey {
            orig_fn: fn_id,
            concrete_type_args: vec![],
            closure_param_ids,
            fn_ref_param_ids: fn_ref_param_ids.clone(),
        };

        let spec_fn_id = if let Some(&cached) = self.closure_spec_cache.get(&key) {
            cached
        } else {
            self.closure_spec_count += 1;
            let spec_id = FnId(self.fn_sigs.len());
            let spec_name = format!("__spec_{}_{}", sig.name, spec_id.0);
            self.fn_sigs.push(FnSig {
                id: spec_id,
                name: spec_name.clone(),
                params: spec_params.clone(),
                ret: sig.ret.clone(),
                effects: spec_effects.clone(),
                span: decl.span,
            });
            self.closure_spec_cache.insert(key, spec_id);

            let saved_scopes = std::mem::take(&mut self.scopes);
            let saved_aliases = std::mem::take(&mut self.fn_ref_alias_scopes);
            let saved_effects = self.current_effects.clone();
            let saved_mod = self.current_checking_module.clone();
            let saved_ret_scopes = std::mem::take(&mut self.return_scopes);
            let saved_enclosing =
                std::mem::replace(&mut self.current_enclosing_fn_label, spec_name.clone());
            let saved_hof_tmpl = self.checking_hof_template;
            self.checking_hof_template = false;

            self.closure_spec_stack.push(fn_id);
            if let Some(m) = owner_mod {
                self.current_checking_module = Some(m);
            }
            self.current_effects = spec_effects.iter().cloned().collect();
            self.return_scopes
                .push(crate::checker::ReturnScope::Fn(sig.ret.clone()));
            self.push_scope();
            for ((pname, pty), fid_opt) in spec_params.iter().zip(fn_ref_param_ids.iter()) {
                self.define_var(pname.clone(), pty.clone());
                if let Some(fid) = fid_opt {
                    self.record_fn_ref_alias(pname.clone(), *fid);
                }
            }
            let body = self.check_block(&decl.body, Some(&sig.ret));
            self.expect_ty_match(
                &sig.ret,
                &body.ty,
                body.span,
                &format!("return value of `{fn_name}`"),
            );
            self.pop_scope();
            self.closure_spec_stack.pop();

            self.checking_hof_template = saved_hof_tmpl;
            self.scopes = saved_scopes;
            self.fn_ref_alias_scopes = saved_aliases;
            self.current_effects = saved_effects;
            self.current_checking_module = saved_mod;
            self.return_scopes = saved_ret_scopes;
            self.current_enclosing_fn_label = saved_enclosing;

            self.generated_fns.push(TypedFn {
                id: spec_id,
                name: spec_name,
                params: spec_params,
                ret_ty: sig.ret.clone(),
                effects: spec_effects,
                failed_err_tys: vec![],
                requires: vec![],
                ensures: vec![],
                body,
                span: decl.span,
            });
            spec_id
        };

        Some(TypedExpr {
            kind: TypedExprKind::Call {
                func: spec_fn_id,
                args: typed_args,
            },
            ty: sig.ret,
            span,
        })
    }
}

/// Helper used by `checker.rs` when storing a `FnDecl` in `hof_fn_decls`.
pub(crate) fn maybe_record_hof_decl(
    checker: &mut TypeChecker<'_>,
    id: FnId,
    owner_mod: Option<String>,
    decl: &FnDecl,
) {
    if fn_decl_has_fn_param(decl) {
        checker.hof_fn_decls.insert(id, (owner_mod, decl.clone()));
    }
}

/// Helper to keep unused-import warnings clean when checking `closure.rs`.
#[allow(dead_code)]
fn _unused(_: &HashMap<String, Ty>) {}
