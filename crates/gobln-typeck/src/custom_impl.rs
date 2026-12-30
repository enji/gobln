use std::collections::HashSet;

use gobln_syntax::Span;
use gobln_syntax::ast::{Expr, FnDecl, ImplDecl, Item, TypeExpr, TypeExprKind};
use gobln_syntax::diagnostic::{
    E0201_EFFECT_MISMATCH, E0202_TYPE_MISMATCH, E0203_UNDEFINED_SYMBOL, E0204_DUPLICATE_DEFINITION,
    E0206_ARITY_MISMATCH, E0303_UNSATISFIED_TRAIT_BOUND, E0304_ORPHAN_IMPL,
    E0305_NON_DERIVABLE_TRAIT, E0306_BUILTIN_IMPL_TARGET,
};

use crate::checker::{TypeChecker, TypeSymbol};
use crate::traits::CLOSED_BOUND_TRAITS;
use crate::typed_ast::{
    IntrinsicOp, TypedBlock, TypedExpr, TypedExprKind, TypedFn, TypedMatchArm, TypedPattern,
    TypedPatternKind,
};
use crate::types::{EnumId, FnId, FnSig, ImplId, TraitImpl, Ty, TypeId};

pub(crate) const FNV_OFFSET_I64: i64 = 0xcbf2_9ce4_8422_2325_u64 as i64;

#[derive(Debug, Clone)]
pub(crate) struct GenericImplTemplate {
    pub decl: ImplDecl,
    pub owner_mod: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct PendingCustomImpl {
    pub methods: Vec<(FnId, FnDecl)>,
    pub owner_mod: Option<String>,
}

fn required_methods(
    trait_name: &str,
    self_ty: &Ty,
    ord_ty: Option<&Ty>,
    parse_err_ty: Option<&Ty>,
) -> Vec<(&'static str, Vec<Ty>, Ty)> {
    match trait_name {
        "Eq" => vec![("eq", vec![self_ty.clone(), self_ty.clone()], Ty::Bool)],
        "Ord" => {
            let ret = ord_ty.cloned().unwrap_or(Ty::Error);
            vec![("cmp", vec![self_ty.clone(), self_ty.clone()], ret)]
        }
        "Hash" => vec![("hash_into", vec![self_ty.clone(), Ty::Hasher], Ty::Hasher)],
        "Show" => vec![("show", vec![self_ty.clone()], Ty::String)],
        "Numeric" => vec![
            ("zero", vec![], self_ty.clone()),
            ("one", vec![], self_ty.clone()),
            (
                "add",
                vec![self_ty.clone(), self_ty.clone()],
                self_ty.clone(),
            ),
            (
                "sub",
                vec![self_ty.clone(), self_ty.clone()],
                self_ty.clone(),
            ),
            (
                "mul",
                vec![self_ty.clone(), self_ty.clone()],
                self_ty.clone(),
            ),
            (
                "div",
                vec![self_ty.clone(), self_ty.clone()],
                self_ty.clone(),
            ),
            (
                "rem",
                vec![self_ty.clone(), self_ty.clone()],
                self_ty.clone(),
            ),
            ("neg", vec![self_ty.clone()], self_ty.clone()),
        ],
        "Parse" => {
            let pe = parse_err_ty.cloned().unwrap_or(Ty::Error);
            vec![(
                "parse",
                vec![Ty::String],
                Ty::Result(Box::new(self_ty.clone()), Box::new(pe)),
            )]
        }
        "ParseRadix" => {
            let pe = parse_err_ty.cloned().unwrap_or(Ty::Error);
            vec![(
                "parse_radix",
                vec![Ty::String, Ty::U32],
                Ty::Result(Box::new(self_ty.clone()), Box::new(pe)),
            )]
        }
        _ => Vec::new(),
    }
}

fn is_builtin_or_compiler_owned_type_expr(te: &TypeExpr) -> bool {
    match &te.kind {
        TypeExprKind::Prim(_)
        | TypeExprKind::Unit
        | TypeExprKind::Never
        | TypeExprKind::Tuple(_)
        | TypeExprKind::ConstInt(_)
        | TypeExprKind::Fn { .. } => true,
        TypeExprKind::Named { name, .. } => {
            let short = name.rsplit("::").next().unwrap_or(name.as_str());
            matches!(
                short,
                "i32"
                    | "i64"
                    | "i128"
                    | "u8"
                    | "u16"
                    | "u32"
                    | "u64"
                    | "u128"
                    | "usize"
                    | "f32"
                    | "f64"
                    | "bool"
                    | "char"
                    | "String"
                    | "BigInt"
                    | "Array"
                    | "Hasher"
                    | "Ordering"
                    | "Error"
                    | "ErrorKind"
                    | "ParseError"
                    | "Vec"
                    | "Slice"
                    | "Map"
                    | "Set"
                    | "Option"
                    | "Result"
                    | "Step"
                    | "Deque"
                    | "SortedMap"
                    | "Heap"
                    | "Arena"
                    | "Id"
                    | "Grid"
                    | "NonEmpty"
                    | "RangeFrom"
            )
        }
    }
}

pub(crate) fn base_type_name(name: &str) -> &str {
    name.split('[').next().unwrap_or(name)
}

impl<'a> TypeChecker<'a> {
    pub(crate) fn find_parse_error_ty(&self) -> Option<Ty> {
        if let Some(&TypeSymbol::Enum(eid)) = self.type_names.get("ParseError") {
            return Some(Ty::Enum(eid));
        }
        self.enums
            .iter()
            .find(|e| e.name == "ParseError")
            .map(|e| Ty::Enum(e.id))
    }

    pub(crate) fn register_custom_impls_for_items(
        &mut self,
        items: &[Item],
        owner_mod: Option<&str>,
    ) {
        for item in items {
            let Item::Impl(imp) = item else {
                continue;
            };
            self.register_single_custom_impl(imp, owner_mod);
        }
    }

    fn register_single_custom_impl(&mut self, imp: &ImplDecl, owner_mod: Option<&str>) {
        let trait_name = imp.trait_name.as_str();
        if matches!(trait_name, "Discriminant" | "CRepr") {
            self.diagnostics.push(
                self.diag(
                    E0305_NON_DERIVABLE_TRAIT,
                    format!(
                        "`{trait_name}` is a derive-only marker and cannot be manually implemented"
                    ),
                    imp.trait_span,
                )
                .with_hint(format!(
                    "Use `derive({trait_name})` on the type definition instead."
                )),
            );
            return;
        }
        if !CLOSED_BOUND_TRAITS.contains(&trait_name) {
            self.diagnostics.push(
        self
          .diag(
            E0203_UNDEFINED_SYMBOL,
            format!("unknown trait `{trait_name}` in `impl` block"),
            imp.trait_span,
          )
          .with_expected("one of `Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath`, `Float`, `Signed`")
          .with_actual(format!("`{trait_name}`"))
          .with_hint("Custom `impl` is only allowed for the closed built-in traits (excluding `AsPath`, `Float`, and `Signed`)."),
      );
            return;
        }

        if matches!(trait_name, "AsPath" | "Float" | "Signed") {
            let allowed = match trait_name {
                "AsPath" => "`Path` and `String`",
                "Float" => "`f32` and `f64`",
                _ => "`i32`, `i64`, and `BigInt`",
            };
            self.diagnostics.push(
                self.diag(
                    E0306_BUILTIN_IMPL_TARGET,
                    format!(
                        "custom `impl {trait_name}` is not allowed for `{}`",
                        imp.target_type.display_raw()
                    ),
                    imp.trait_span,
                )
                .with_hint(format!(
                    "`{trait_name}` is a closed built-in trait implemented only for {allowed}."
                )),
            );
            return;
        }

        if is_builtin_or_compiler_owned_type_expr(&imp.target_type) {
            self.diagnostics.push(
        self
          .diag(
            E0306_BUILTIN_IMPL_TARGET,
            format!(
              "cannot implement `{trait_name}` for built-in or compiler-owned type `{}`",
              imp.target_type.display_raw()
            ),
            imp.target_type.span,
          )
          .with_hint("Custom `impl` blocks are only allowed on user-defined nominal `type` and `enum` types in their defining module."),
      );
            return;
        }

        let TypeExprKind::Named {
            name: raw_target_name,
            args: target_args,
        } = &imp.target_type.kind
        else {
            self.diagnostics.push(self.diag(
                E0306_BUILTIN_IMPL_TARGET,
                format!(
                    "cannot implement `{trait_name}` for non-nominal type `{}`",
                    imp.target_type.display_raw()
                ),
                imp.target_type.span,
            ));
            return;
        };

        let Some((qual_mod, target_base)) =
            self.resolve_qualified_type_target(raw_target_name, imp.target_type.span)
        else {
            return;
        };
        let (target_sym, target_gen_type, target_gen_enum) = if let Some(ref qm) = qual_mod {
            (
                self.lookup_type_symbol_in_module(qm, &target_base),
                self.lookup_generic_type_in_module(qm, &target_base),
                self.lookup_generic_enum_in_module(qm, &target_base),
            )
        } else {
            (
                self.lookup_type_symbol_in_scope(&target_base),
                self.lookup_generic_type_in_scope(&target_base),
                self.lookup_generic_enum_in_scope(&target_base),
            )
        };
        let is_known_type =
            target_sym.is_some() || target_gen_type.is_some() || target_gen_enum.is_some();
        if !is_known_type {
            self.diagnostics.push(self.diag(
                E0203_UNDEFINED_SYMBOL,
                format!("undefined type `{target_base}` in `impl {trait_name} for {target_base}`"),
                imp.target_type.span,
            ));
            return;
        }

        // Same-module orphan rule.
        let def_mod_owned = target_sym
            .and_then(|sym| match sym {
                TypeSymbol::Struct(sid) => self.struct_defining_module.get(&sid).cloned(),
                TypeSymbol::Enum(eid) => self.enum_defining_module.get(&eid).cloned(),
            })
            .or_else(|| qual_mod.clone())
            .or_else(|| self.type_defining_module.get(&target_base).cloned());
        let def_mod = def_mod_owned.as_deref();
        if def_mod != owner_mod {
            self.diagnostics.push(
        self
          .diag(
            E0304_ORPHAN_IMPL,
            format!(
              "orphan `impl {trait_name} for {target_base}`: `{target_base}` is defined in `{}` and cannot be implemented in `{}`",
              def_mod.unwrap_or("another module"),
              owner_mod.unwrap_or("the current module")
            ),
            imp.span,
          )
          .with_hint(format!(
            "Move `impl {trait_name} for {target_base}` into the module that defines `{target_base}`."
          )),
      );
            return;
        }

        // Check generic `impl[T: ...] Trait for Wrapper[T]` vs concrete `impl Trait for MyType`.
        if !imp.type_params.is_empty() {
            let key = (target_base.clone(), trait_name.to_string());
            if self.generic_trait_impls.contains_key(&key) {
                self.diagnostics.push(self.diag(
                    E0204_DUPLICATE_DEFINITION,
                    format!(
                        "duplicate/overlapping `impl {trait_name}` for generic type `{target_base}`"
                    ),
                    imp.span,
                ));
                return;
            }
            // Also reject if concrete `derive(Trait)` or concrete `impl` already exists for `target_base`.
            let has_derive_or_impl = self.trait_impls.iter().any(|existing| {
                existing.trait_name == trait_name
                    && self
                        .nominal_base_name_of_ty(&existing.target_ty)
                        .is_some_and(|bn| bn == target_base)
            });
            if has_derive_or_impl {
                self.diagnostics.push(self.diag(
          E0204_DUPLICATE_DEFINITION,
          format!("conflicting `impl {trait_name}` for `{target_base}`: `{trait_name}` is already derived or implemented"),
          imp.span,
        ));
                return;
            }
            // Reject `impl[T] Trait for MyType` if `target_base` isn't a generic type decl with matching arity.
            let expected_arity = target_gen_type
                .as_ref()
                .map(|d| d.type_params.len())
                .or_else(|| target_gen_enum.as_ref().map(|d| d.type_params.len()));
            if expected_arity != Some(target_args.len())
                || target_args.len() != imp.type_params.len()
            {
                self.diagnostics.push(self.diag(
          E0206_ARITY_MISMATCH,
          format!(
            "`impl` type parameters for `{target_base}` do not match its generic type declaration"
          ),
          imp.target_type.span,
        ));
                return;
            }
            // Validate closed trait bounds on `impl[T: ...]`.
            for gp in &imp.type_params {
                for b in &gp.bounds {
                    self.validate_closed_trait_bound(&b.name, b.span);
                }
            }
            // Pre-validate method names, purity, and required/extra methods (full body checked under template + instantiations).
            if !self.validate_impl_method_set(imp, None, None, None) {
                return;
            }
            self.generic_trait_impls.insert(
                key,
                GenericImplTemplate {
                    decl: imp.clone(),
                    owner_mod: owner_mod.map(str::to_string),
                },
            );
            return;
        }

        // Concrete `impl Trait for Type`.
        let target_ty = self.resolve_type_expr(&imp.target_type);
        if target_ty == Ty::Error {
            return;
        }
        if matches!(
            target_ty,
            Ty::Hasher
                | Ty::BigInt
                | Ty::Regex
                | Ty::SqliteDb
                | Ty::PgClient
                | Ty::HobHandle
                | Ty::String
                | Ty::Vec(_)
                | Ty::Slice(_)
                | Ty::Map(_, _)
                | Ty::Set(_)
                | Ty::Option(_)
                | Ty::Result(_, _)
        ) || !matches!(target_ty, Ty::Struct(_) | Ty::Enum(_))
        {
            self.diagnostics.push(self.diag(
                E0306_BUILTIN_IMPL_TARGET,
                format!(
                    "cannot implement `{trait_name}` for built-in type `{}`",
                    self.ty_str(&target_ty)
                ),
                imp.target_type.span,
            ));
            return;
        }
        if self
            .generic_trait_impls
            .contains_key(&(target_base.clone(), trait_name.to_string()))
        {
            self.diagnostics.push(self.diag(
                E0204_DUPLICATE_DEFINITION,
                format!("duplicate/overlapping `impl {trait_name}` for `{target_base}`"),
                imp.span,
            ));
            return;
        }
        if let Some(existing) = self.find_impl(trait_name, &target_ty).cloned() {
            let msg = if existing.is_derived {
                format!(
                    "cannot declare `impl {trait_name} for {}`: `{trait_name}` is already implemented via `derive({trait_name})`",
                    self.ty_str(&target_ty)
                )
            } else {
                format!(
                    "duplicate `impl {trait_name} for {}`",
                    self.ty_str(&target_ty)
                )
            };
            self.diagnostics
                .push(self.diag(E0204_DUPLICATE_DEFINITION, msg, imp.span));
            return;
        }

        let ord_ty = self.ordering_enum_id.map(Ty::Enum);
        let parse_err_ty = self.find_parse_error_ty();
        let req = required_methods(
            trait_name,
            &target_ty,
            ord_ty.as_ref(),
            parse_err_ty.as_ref(),
        );
        if !self.validate_impl_method_set(
            imp,
            Some(&target_ty),
            ord_ty.as_ref(),
            parse_err_ty.as_ref(),
        ) {
            return;
        }

        let mut method_entries: Vec<(String, FnId)> = Vec::new();
        let mut pending_methods: Vec<(FnId, FnDecl)> = Vec::new();
        let ty_label = self.ty_str(&target_ty);

        for mdecl in &imp.methods {
            let Some((_, exp_params, exp_ret)) = req.iter().find(|(n, _, _)| *n == mdecl.name)
            else {
                continue;
            };
            if mdecl.params.len() != exp_params.len() {
                self.diagnostics.push(
          self
            .diag(
              E0206_ARITY_MISMATCH,
              format!(
                "`impl {trait_name} for {ty_label}` method `{}` expects {} parameter(s), found {}",
                mdecl.name,
                exp_params.len(),
                mdecl.params.len()
              ),
              mdecl.span,
            )
            .with_expected(exp_params.len().to_string())
            .with_actual(mdecl.params.len().to_string()),
        );
                continue;
            }
            let mut resolved_params = Vec::with_capacity(mdecl.params.len());
            let mut sig_ok = true;
            for (p, exp_p) in mdecl.params.iter().zip(exp_params.iter()) {
                let pty = self.resolve_type_expr(&p.ty);
                if pty != *exp_p && pty != Ty::Error && *exp_p != Ty::Error {
                    self.diagnostics.push(
            self
              .diag(
                E0202_TYPE_MISMATCH,
                format!(
                  "`impl {trait_name} for {ty_label}` method `{}` parameter `{}` expects `{}`, found `{}`",
                  mdecl.name,
                  p.name,
                  self.ty_str(exp_p),
                  self.ty_str(&pty)
                ),
                p.ty.span,
              )
              .with_expected(self.ty_str(exp_p))
              .with_actual(self.ty_str(&pty)),
          );
                    sig_ok = false;
                }
                resolved_params.push((p.name.clone(), pty));
            }
            let ret_ty = self.resolve_type_expr(&mdecl.ret_type);
            if ret_ty != *exp_ret && ret_ty != Ty::Error && *exp_ret != Ty::Error {
                self.diagnostics.push(
          self
            .diag(
              E0202_TYPE_MISMATCH,
              format!(
                "`impl {trait_name} for {ty_label}` method `{}` return type expects `{}`, found `{}`",
                mdecl.name,
                self.ty_str(exp_ret),
                self.ty_str(&ret_ty)
              ),
              mdecl.ret_type.span,
            )
            .with_expected(self.ty_str(exp_ret))
            .with_actual(self.ty_str(&ret_ty)),
        );
                sig_ok = false;
            }
            if !sig_ok {
                continue;
            }
            let fn_id = FnId(self.fn_sigs.len());
            let clean_ty = ty_label.replace(['[', ']', ',', ' '], "_");
            let fn_name = match owner_mod {
                Some(m) => format!(
                    "__impl_{}__{trait_name}_{clean_ty}_{}__m{}",
                    m.replace("::", "__"),
                    mdecl.name,
                    fn_id.0
                ),
                None => format!("__impl_{trait_name}_{clean_ty}_{}", mdecl.name),
            };
            self.fn_sigs.push(FnSig {
                id: fn_id,
                name: fn_name,
                params: resolved_params,
                ret: ret_ty,
                effects: Vec::new(),
                span: mdecl.span,
            });
            method_entries.push((mdecl.name.clone(), fn_id));
            pending_methods.push((fn_id, mdecl.clone()));
        }

        if method_entries.len() != req.len() {
            return;
        }

        // Add adapter entries so `Map`/`Set` (`Hash.hash`) and `build_cmp_expr`/`SortedMap` (`Ord.cmp` -> `i64`)
        // work uniformly without changing backends.
        if trait_name == "Hash"
            && let Some((_, hi_id)) = method_entries
                .iter()
                .find(|(n, _)| n == "hash_into")
                .cloned()
        {
            let wrap_id = self.register_hash_wrapper_fn(&ty_label, &target_ty, hi_id, imp.span);
            method_entries.push(("hash".to_string(), wrap_id));
        } else if trait_name == "Ord"
            && let Some((_, user_cmp_id)) = method_entries.iter().find(|(n, _)| n == "cmp").cloned()
            && let Some(ord_eid) = self.ordering_enum_id
        {
            let adapter_id = self.register_ord_i64_adapter_fn(
                &ty_label,
                &target_ty,
                user_cmp_id,
                ord_eid,
                imp.span,
            );
            // Keep user's `Ordering`-returning fn under `cmp_ord` and expose `i64` adapter under `cmp`.
            for (n, id) in &mut method_entries {
                if n == "cmp" {
                    *n = "cmp_ord".to_string();
                    let _ = id;
                }
            }
            method_entries.push(("cmp".to_string(), adapter_id));
        }

        let impl_id = ImplId(self.trait_impls.len());
        self.trait_impls.push(TraitImpl {
            id: impl_id,
            trait_name: trait_name.to_string(),
            trait_args: Vec::new(),
            target_ty: target_ty.clone(),
            methods: method_entries,
            is_derived: false,
            span: imp.span,
        });
        self.custom_impl_pending.push(PendingCustomImpl {
            methods: pending_methods,
            owner_mod: owner_mod.map(str::to_string),
        });
    }

    fn validate_impl_method_set(
        &mut self,
        imp: &ImplDecl,
        concrete_ty: Option<&Ty>,
        ord_ty: Option<&Ty>,
        parse_err_ty: Option<&Ty>,
    ) -> bool {
        let trait_name = imp.trait_name.as_str();
        let dummy_self = concrete_ty.cloned().unwrap_or(Ty::Unknown);
        let req = required_methods(trait_name, &dummy_self, ord_ty, parse_err_ty);
        let req_names: HashSet<&str> = req.iter().map(|(n, _, _)| *n).collect();
        let mut seen: HashSet<String> = HashSet::new();
        let mut ok = true;

        for mdecl in &imp.methods {
            if !mdecl.effects.is_empty() {
                self.diagnostics.push(
          self
            .diag(
              E0201_EFFECT_MISMATCH,
              format!("`impl {trait_name}` method `{}` must be pure (no `with(...)` clause allowed)", mdecl.name),
              mdecl.span,
            )
            .with_hint("Remove the `with(...)` clause; all built-in trait `impl` methods must be strictly pure."),
        );
                ok = false;
            }
            if trait_name == "Hash" && mdecl.name == "hash" {
                self.diagnostics.push(
          self
            .diag(
              E0202_TYPE_MISMATCH,
              "method `hash` is not implemented directly in `impl Hash`; implement `hash_into` instead",
              mdecl.span,
            )
            .with_expected("`fn hash_into(x: T, h: Hasher) -> Hasher`")
            .with_actual("`fn hash(...)`")
            .with_hint("Use `fn hash_into(x: T, h: Hasher) -> Hasher`. `Hash::hash(x)` is automatically provided as `Hash::hash_into(x, hasher::new()).finish()`."),
        );
                ok = false;
                continue;
            }
            if !req_names.contains(mdecl.name.as_str()) {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!("unknown method `{}` in `impl {trait_name}`", mdecl.name),
                        mdecl.span,
                    )
                    .with_expected(format!(
                        "one of: {}",
                        req.iter()
                            .map(|(n, _, _)| *n)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                    .with_actual(format!("`{}`", mdecl.name)),
                );
                ok = false;
                continue;
            }
            if !seen.insert(mdecl.name.clone()) {
                self.diagnostics.push(self.diag(
                    E0204_DUPLICATE_DEFINITION,
                    format!("duplicate method `{}` in `impl {trait_name}`", mdecl.name),
                    mdecl.span,
                ));
                ok = false;
            }
        }

        for &(rname, _, _) in &req {
            if !seen.contains(rname) {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "missing required method `{rname}` in `impl {trait_name} for {}`",
                            imp.target_type.display_raw()
                        ),
                        imp.span,
                    )
                    .with_expected(format!("method `{rname}`"))
                    .with_actual("missing"),
                );
                ok = false;
            }
        }
        ok
    }

    pub(crate) fn validate_custom_impl_supertraits(&mut self) {
        let ord_impls: Vec<(Ty, Span)> = self
            .trait_impls
            .iter()
            .filter(|i| !i.is_derived && i.trait_name == "Ord")
            .map(|i| (i.target_ty.clone(), i.span))
            .collect();
        for (ty, span) in ord_impls {
            if !self.satisfies_trait(&ty, "Eq") {
                let tstr = self.ty_str(&ty);
                self.diagnostics.push(
                    self.diag(
                        E0303_UNSATISFIED_TRAIT_BOUND,
                        format!("`impl Ord for {tstr}` requires `{tstr}` to also implement `Eq`"),
                        span,
                    )
                    .with_expected(format!("`derive(Eq)` or `impl Eq for {tstr}`"))
                    .with_actual(format!("`{tstr}` does not implement `Eq`")),
                );
            }
        }
    }

    pub(crate) fn check_custom_impl_bodies(&mut self) {
        let pending = std::mem::take(&mut self.custom_impl_pending);
        for p in pending {
            for (fn_id, fdecl) in p.methods {
                let prev_mod = self.current_checking_module.clone();
                self.current_checking_module = p.owner_mod.clone();
                let typed_fn = self.check_fn(fn_id, &fdecl);
                self.current_checking_module = prev_mod;
                self.generated_fns.push(typed_fn);
            }
        }

        // Type-check generic `impl[T: Bound]` template bodies under their declared bounds.
        let templates: Vec<GenericImplTemplate> =
            self.generic_trait_impls.values().cloned().collect();
        for tmpl in templates {
            let saved_params = std::mem::take(&mut self.current_type_params);
            let saved_bounds = std::mem::take(&mut self.current_type_param_bounds);
            let saved_mod = self.current_checking_module.clone();
            self.current_checking_module = tmpl.owner_mod.clone();
            for gp in &tmpl.decl.type_params {
                self.current_type_params
                    .insert(gp.name.clone(), Ty::TypeParam(gp.name.clone()));
                self.current_type_param_bounds.insert(
                    gp.name.clone(),
                    gp.bounds.iter().map(|b| b.name.clone()).collect(),
                );
            }
            // Validate method signature shapes (target uses type params, e.g. Wrapper[T]).
            let target_ty = self.resolve_type_expr(&tmpl.decl.target_type);
            let ord_ty = self.ordering_enum_id.map(Ty::Enum);
            let parse_err_ty = self.find_parse_error_ty();
            let req = required_methods(
                &tmpl.decl.trait_name,
                &target_ty,
                ord_ty.as_ref(),
                parse_err_ty.as_ref(),
            );
            for mdecl in &tmpl.decl.methods {
                if let Some((_, exp_params, exp_ret)) =
                    req.iter().find(|(n, _, _)| *n == mdecl.name)
                {
                    if mdecl.params.len() != exp_params.len() {
                        self.diagnostics.push(
                            self.diag(
                                E0206_ARITY_MISMATCH,
                                format!(
                                    "`impl {}` method `{}` expects {} parameter(s), found {}",
                                    tmpl.decl.trait_name,
                                    mdecl.name,
                                    exp_params.len(),
                                    mdecl.params.len()
                                ),
                                mdecl.span,
                            )
                            .with_expected(exp_params.len().to_string())
                            .with_actual(mdecl.params.len().to_string()),
                        );
                        continue;
                    }
                    let mut rparams = Vec::with_capacity(mdecl.params.len());
                    for (p, exp_p) in mdecl.params.iter().zip(exp_params.iter()) {
                        let pty = self.resolve_type_expr(&p.ty);
                        if pty != *exp_p && pty != Ty::Error && *exp_p != Ty::Error {
                            self.diagnostics.push(
                self
                  .diag(
                    E0202_TYPE_MISMATCH,
                    format!(
                      "`impl {}` method `{}` parameter `{}` expects `{}`, found `{}`",
                      tmpl.decl.trait_name,
                      mdecl.name,
                      p.name,
                      self.ty_str(exp_p),
                      self.ty_str(&pty)
                    ),
                    p.ty.span,
                  )
                  .with_expected(self.ty_str(exp_p))
                  .with_actual(self.ty_str(&pty)),
              );
                        }
                        rparams.push((p.name.clone(), pty));
                    }
                    let ret_ty = self.resolve_type_expr(&mdecl.ret_type);
                    if ret_ty != *exp_ret && ret_ty != Ty::Error && *exp_ret != Ty::Error {
                        self.diagnostics.push(
                            self.diag(
                                E0202_TYPE_MISMATCH,
                                format!(
                                    "`impl {}` method `{}` return type expects `{}`, found `{}`",
                                    tmpl.decl.trait_name,
                                    mdecl.name,
                                    self.ty_str(exp_ret),
                                    self.ty_str(&ret_ty)
                                ),
                                mdecl.ret_type.span,
                            )
                            .with_expected(self.ty_str(exp_ret))
                            .with_actual(self.ty_str(&ret_ty)),
                        );
                    }
                    // Check method body purity and types under the template's type-parameter bounds.
                    let prev_effects = std::mem::take(&mut self.current_effects);
                    self.ast_path
                        .push(format!("impl:{}.{}", tmpl.decl.trait_name, mdecl.name));
                    self.push_scope();
                    for (pname, pty) in &rparams {
                        if pname != "_" {
                            self.define_var(pname.clone(), pty.clone());
                        }
                    }
                    let body = self.check_block(&mdecl.body, Some(&ret_ty));
                    self.pop_scope();
                    self.expect_ty_match(
                        &ret_ty,
                        &body.ty,
                        body.span,
                        &format!(
                            "return value of `impl {}` method `{}`",
                            tmpl.decl.trait_name, mdecl.name
                        ),
                    );
                    self.ast_path.pop();
                    self.current_effects = prev_effects;
                }
            }
            self.current_type_params = saved_params;
            self.current_type_param_bounds = saved_bounds;
            self.current_checking_module = saved_mod;
        }
    }

    pub(crate) fn nominal_base_name_of_ty(&self, ty: &Ty) -> Option<String> {
        match ty {
            Ty::Struct(sid) => Some(base_type_name(&self.structs[sid.0].name).to_string()),
            Ty::Enum(eid) => Some(base_type_name(&self.enums[eid.0].name).to_string()),
            _ => None,
        }
    }

    fn lookup_generic_instance_args(&self, ty: &Ty) -> Option<(String, Vec<Ty>)> {
        match ty {
            Ty::Struct(sid) => self
                .generic_struct_instances
                .iter()
                .find(|&(_, &id)| id == *sid)
                .map(|((name, args), _)| (name.clone(), args.clone())),
            Ty::Enum(eid) => self
                .generic_enum_instances
                .iter()
                .find(|&(_, &id)| id == *eid)
                .map(|((name, args), _)| (name.clone(), args.clone())),
            _ => None,
        }
    }

    pub(crate) fn can_satisfy_generic_impl(&self, trait_name: &str, ty: &Ty) -> bool {
        let Some((base_name, args)) = self.lookup_generic_instance_args(ty) else {
            return false;
        };
        let Some(tmpl) = self
            .generic_trait_impls
            .get(&(base_name, trait_name.to_string()))
        else {
            return false;
        };
        if tmpl.decl.type_params.len() != args.len() {
            return false;
        }
        tmpl.decl
            .type_params
            .iter()
            .zip(args.iter())
            .all(|(gp, arg_ty)| {
                gp.bounds
                    .iter()
                    .all(|b| self.satisfies_trait(arg_ty, &b.name))
            })
    }

    pub(crate) fn find_or_instantiate_impl(
        &mut self,
        trait_name: &str,
        ty: &Ty,
    ) -> Option<TraitImpl> {
        let ty = self.resolve_ty(ty);
        if let Some(existing) = self.find_impl(trait_name, &ty).cloned() {
            return Some(existing);
        }
        let (base_name, args) = self.lookup_generic_instance_args(&ty)?;
        let tmpl = self
            .generic_trait_impls
            .get(&(base_name.clone(), trait_name.to_string()))?
            .clone();
        if tmpl.decl.type_params.len() != args.len() {
            return None;
        }
        // Enforce bounds on concrete instantiation.
        for (gp, arg_ty) in tmpl.decl.type_params.iter().zip(args.iter()) {
            for b in &gp.bounds {
                if !self.satisfies_trait(arg_ty, &b.name) {
                    return None;
                }
            }
        }

        let saved_params = std::mem::take(&mut self.current_type_params);
        let saved_bounds = std::mem::take(&mut self.current_type_param_bounds);
        let saved_mod = self.current_checking_module.clone();
        let saved_effects = std::mem::take(&mut self.current_effects);
        let saved_scopes = std::mem::take(&mut self.scopes);
        let saved_ast_path = std::mem::take(&mut self.ast_path);
        let saved_failed = std::mem::take(&mut self.failed_effect_tys);
        self.current_checking_module = tmpl.owner_mod.clone();
        for (gp, arg_ty) in tmpl.decl.type_params.iter().zip(args.iter()) {
            self.current_type_params
                .insert(gp.name.clone(), arg_ty.clone());
        }

        let ty_label = self.ty_str(&ty);
        let mut method_entries: Vec<(String, FnId)> = Vec::new();
        let mut to_check: Vec<(FnId, FnDecl)> = Vec::new();
        for mdecl in &tmpl.decl.methods {
            let rparams: Vec<(String, Ty)> = mdecl
                .params
                .iter()
                .map(|p| (p.name.clone(), self.resolve_type_expr(&p.ty)))
                .collect();
            let ret = self.resolve_type_expr(&mdecl.ret_type);
            let fn_id = FnId(self.fn_sigs.len());
            let clean_ty = ty_label.replace(['[', ']', ',', ' '], "_");
            let fn_name = match tmpl.owner_mod.as_deref() {
                Some(m) => format!(
                    "__impl_{}__{trait_name}_{clean_ty}_{}__m{}",
                    m.replace("::", "__"),
                    mdecl.name,
                    fn_id.0
                ),
                None => format!("__impl_{trait_name}_{clean_ty}_{}", mdecl.name),
            };
            self.fn_sigs.push(FnSig {
                id: fn_id,
                name: fn_name,
                params: rparams,
                ret,
                effects: Vec::new(),
                span: mdecl.span,
            });
            method_entries.push((mdecl.name.clone(), fn_id));
            to_check.push((fn_id, mdecl.clone()));
        }

        if trait_name == "Hash"
            && let Some((_, hi_id)) = method_entries
                .iter()
                .find(|(n, _)| n == "hash_into")
                .cloned()
        {
            let wrap_id = self.register_hash_wrapper_fn(&ty_label, &ty, hi_id, tmpl.decl.span);
            method_entries.push(("hash".to_string(), wrap_id));
        } else if trait_name == "Ord"
            && let Some((_, user_cmp_id)) = method_entries.iter().find(|(n, _)| n == "cmp").cloned()
            && let Some(ord_eid) = self.ordering_enum_id
        {
            let adapter_id = self.register_ord_i64_adapter_fn(
                &ty_label,
                &ty,
                user_cmp_id,
                ord_eid,
                tmpl.decl.span,
            );
            for (n, _) in &mut method_entries {
                if n == "cmp" {
                    *n = "cmp_ord".to_string();
                }
            }
            method_entries.push(("cmp".to_string(), adapter_id));
        }

        let impl_id = ImplId(self.trait_impls.len());
        let new_imp = TraitImpl {
            id: impl_id,
            trait_name: trait_name.to_string(),
            trait_args: Vec::new(),
            target_ty: ty.clone(),
            methods: method_entries,
            is_derived: false,
            span: tmpl.decl.span,
        };
        // Insert BEFORE checking bodies so recursive instantiations find it.
        self.trait_impls.push(new_imp.clone());

        for (fn_id, fdecl) in to_check {
            let typed_fn = self.check_fn(fn_id, &fdecl);
            self.generated_fns.push(typed_fn);
        }

        self.current_type_params = saved_params;
        self.current_type_param_bounds = saved_bounds;
        self.current_checking_module = saved_mod;
        self.current_effects = saved_effects;
        self.scopes = saved_scopes;
        self.ast_path = saved_ast_path;
        self.failed_effect_tys = saved_failed;
        Some(new_imp)
    }

    pub(crate) fn register_hash_wrapper_fn(
        &mut self,
        ty_label: &str,
        target_ty: &Ty,
        hash_into_id: FnId,
        span: Span,
    ) -> FnId {
        let wrap_id = FnId(self.fn_sigs.len());
        let fn_name = format!(
            "__hash_wrap_{}",
            ty_label.replace(['[', ']', ',', ' '], "_")
        );
        let params = vec![("x".to_string(), target_ty.clone())];
        self.fn_sigs.push(FnSig {
            id: wrap_id,
            name: fn_name.clone(),
            params: params.clone(),
            ret: Ty::U64,
            effects: Vec::new(),
            span,
        });
        let x_var = TypedExpr {
            kind: TypedExprKind::Var("x".to_string()),
            ty: target_ty.clone(),
            span,
        };
        let h0 = TypedExpr {
            kind: TypedExprKind::IntLit(FNV_OFFSET_I64),
            ty: Ty::Hasher,
            span,
        };
        let call_into = TypedExpr {
            kind: TypedExprKind::Call {
                func: hash_into_id,
                args: vec![x_var, h0],
            },
            ty: Ty::Hasher,
            span,
        };
        let finished = self.build_hasher_finish(call_into, span);
        self.generated_fns.push(TypedFn {
            id: wrap_id,
            name: fn_name,
            params,
            ret_ty: Ty::U64,
            effects: Vec::new(),
            failed_err_tys: Vec::new(),
            requires: Vec::new(),
            ensures: Vec::new(),
            body: TypedBlock {
                stmts: Vec::new(),
                tail: Some(Box::new(finished)),
                ty: Ty::U64,
                span,
            },
            span,
        });
        wrap_id
    }

    fn register_ord_i64_adapter_fn(
        &mut self,
        ty_label: &str,
        target_ty: &Ty,
        user_cmp_id: FnId,
        ord_eid: EnumId,
        span: Span,
    ) -> FnId {
        let wrap_id = FnId(self.fn_sigs.len());
        let fn_name = format!("__ord_i64_{}", ty_label.replace(['[', ']', ',', ' '], "_"));
        let params = vec![
            ("a".to_string(), target_ty.clone()),
            ("b".to_string(), target_ty.clone()),
        ];
        self.fn_sigs.push(FnSig {
            id: wrap_id,
            name: fn_name.clone(),
            params: params.clone(),
            ret: Ty::I64,
            effects: Vec::new(),
            span,
        });
        let call_cmp = TypedExpr {
            kind: TypedExprKind::Call {
                func: user_cmp_id,
                args: vec![
                    TypedExpr {
                        kind: TypedExprKind::Var("a".to_string()),
                        ty: target_ty.clone(),
                        span,
                    },
                    TypedExpr {
                        kind: TypedExprKind::Var("b".to_string()),
                        ty: target_ty.clone(),
                        span,
                    },
                ],
            },
            ty: Ty::Enum(ord_eid),
            span,
        };
        let ord_ty = Ty::Enum(ord_eid);
        let body = TypedExpr {
            kind: TypedExprKind::Match {
                scrutinee: Box::new(call_cmp),
                arms: vec![
                    TypedMatchArm {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Enum {
                                enum_id: ord_eid,
                                tag: 0,
                                args: Vec::new(),
                            },
                            ty: ord_ty.clone(),
                            span,
                        },
                        body: TypedExpr {
                            kind: TypedExprKind::IntLit(-1),
                            ty: Ty::I64,
                            span,
                        },
                        span,
                    },
                    TypedMatchArm {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Enum {
                                enum_id: ord_eid,
                                tag: 1,
                                args: Vec::new(),
                            },
                            ty: ord_ty.clone(),
                            span,
                        },
                        body: TypedExpr {
                            kind: TypedExprKind::IntLit(0),
                            ty: Ty::I64,
                            span,
                        },
                        span,
                    },
                    TypedMatchArm {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Enum {
                                enum_id: ord_eid,
                                tag: 2,
                                args: Vec::new(),
                            },
                            ty: ord_ty,
                            span,
                        },
                        body: TypedExpr {
                            kind: TypedExprKind::IntLit(1),
                            ty: Ty::I64,
                            span,
                        },
                        span,
                    },
                ],
            },
            ty: Ty::I64,
            span,
        };
        self.generated_fns.push(TypedFn {
            id: wrap_id,
            name: fn_name,
            params,
            ret_ty: Ty::I64,
            effects: Vec::new(),
            failed_err_tys: Vec::new(),
            requires: Vec::new(),
            ensures: Vec::new(),
            body: TypedBlock {
                stmts: Vec::new(),
                tail: Some(Box::new(body)),
                ty: Ty::I64,
                span,
            },
            span,
        });
        wrap_id
    }

    pub(crate) fn build_hasher_combine(
        &mut self,
        h: TypedExpr,
        part_u64: TypedExpr,
        span: Span,
    ) -> TypedExpr {
        TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op: IntrinsicOp::HashCombine,
                args: vec![h, part_u64],
            },
            ty: Ty::Hasher,
            span,
        }
    }

    pub(crate) fn build_hasher_finish(&mut self, h: TypedExpr, span: Span) -> TypedExpr {
        // Reinterpret Hasher (scalar u64) as u64 via Retag (zero-cost identity on IrType::U64).
        TypedExpr {
            kind: TypedExprKind::Retag { expr: Box::new(h) },
            ty: Ty::U64,
            span,
        }
    }

    pub(crate) fn try_check_hasher_intrinsic(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<TypedExpr> {
        let bare = name
            .strip_prefix("std::hasher::")
            .or_else(|| name.strip_prefix("hasher::"))?;
        match bare {
            "new" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                Some(TypedExpr {
                    kind: TypedExprKind::IntLit(FNV_OFFSET_I64),
                    ty: Ty::Hasher,
                    span,
                })
            }
            "new_seeded" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let seed = self.check_expr(&args[0], Some(&Ty::U64));
                self.expect_ty_match(&Ty::U64, &seed.ty, seed.span, "`hasher::new_seeded` seed");
                let base = TypedExpr {
                    kind: TypedExprKind::IntLit(FNV_OFFSET_I64),
                    ty: Ty::Hasher,
                    span,
                };
                let mixed = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::HashU64,
                        args: vec![seed],
                    },
                    ty: Ty::U64,
                    span,
                };
                Some(self.build_hasher_combine(base, mixed, span))
            }
            "finish" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let h = self.check_expr(&args[0], Some(&Ty::Hasher));
                self.expect_ty_match(&Ty::Hasher, &h.ty, h.span, "`hasher::finish` hasher");
                Some(self.build_hasher_finish(h, span))
            }
            "write_bool" | "write_char" | "write_i32" | "write_i64" | "write_u8" | "write_u16"
            | "write_u32" | "write_u64" | "write_usize" | "write_f32" | "write_f64"
            | "write_string" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let h = self.check_expr(&args[0], Some(&Ty::Hasher));
                self.expect_ty_match(&Ty::Hasher, &h.ty, h.span, &format!("`{name}` hasher"));
                let exp_ty = match bare {
                    "write_bool" => Ty::Bool,
                    "write_char" => Ty::Char,
                    "write_i32" => Ty::I32,
                    "write_i64" => Ty::I64,
                    "write_u8" => Ty::U8,
                    "write_u16" => Ty::U16,
                    "write_u32" => Ty::U32,
                    "write_u64" => Ty::U64,
                    "write_usize" => Ty::Usize,
                    "write_f32" => Ty::F32,
                    "write_f64" => Ty::F64,
                    "write_string" => Ty::String,
                    _ => unreachable!(),
                };
                let v = self.check_expr(&args[1], Some(&exp_ty));
                self.expect_ty_match(&exp_ty, &v.ty, v.span, &format!("`{name}` value"));
                if exp_ty == Ty::String {
                    // Length-prefixed domain separation so `("ab", "c")` != `("a", "bc")`.
                    let len_u = TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::StringLen,
                            args: vec![v.clone()],
                        },
                        ty: Ty::Usize,
                        span,
                    };
                    let len_h = TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::HashUsize,
                            args: vec![len_u],
                        },
                        ty: Ty::U64,
                        span,
                    };
                    let h1 = self.build_hasher_combine(h, len_h, span);
                    let bytes_h = TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::HashString,
                            args: vec![v],
                        },
                        ty: Ty::U64,
                        span,
                    };
                    Some(self.build_hasher_combine(h1, bytes_h, span))
                } else {
                    let part_u64 = self.build_prim_hash_u64(v, span);
                    Some(self.build_hasher_combine(h, part_u64, span))
                }
            }
            _ => None,
        }
    }

    pub(crate) fn build_numeric_method_call(
        &mut self,
        method: &str,
        ty: &Ty,
        args: Vec<TypedExpr>,
        span: Span,
    ) -> Option<TypedExpr> {
        if !matches!(ty, Ty::Struct(_) | Ty::Enum(_)) {
            return None;
        }
        let imp = self.find_or_instantiate_impl("Numeric", ty)?;
        let (idx, (_, fn_id)) = imp
            .methods
            .iter()
            .enumerate()
            .find(|(_, (n, _))| n == method)?;
        Some(TypedExpr {
            kind: TypedExprKind::TraitMethodCall {
                impl_id: imp.id,
                method_idx: idx,
                func: *fn_id,
                args,
            },
            ty: ty.clone(),
            span,
        })
    }

    pub(crate) fn build_parse_impl_call(
        &mut self,
        is_radix: bool,
        target_ty: &Ty,
        args: Vec<TypedExpr>,
        span: Span,
    ) -> Option<TypedExpr> {
        if !matches!(target_ty, Ty::Struct(_) | Ty::Enum(_)) {
            return None;
        }
        let (trait_name, method) = if is_radix {
            ("ParseRadix", "parse_radix")
        } else {
            ("Parse", "parse")
        };
        let imp = self.find_or_instantiate_impl(trait_name, target_ty)?;
        let (idx, (_, fn_id)) = imp
            .methods
            .iter()
            .enumerate()
            .find(|(_, (n, _))| n == method)?;
        let pe = self.find_parse_error_ty().unwrap_or(Ty::Error);
        Some(TypedExpr {
            kind: TypedExprKind::TraitMethodCall {
                impl_id: imp.id,
                method_idx: idx,
                func: *fn_id,
                args,
            },
            ty: Ty::Result(Box::new(target_ty.clone()), Box::new(pe)),
            span,
        })
    }
}

#[allow(dead_code)]
fn _unused_check(_: TypeId) {}
