use std::collections::HashSet;

use gobln_syntax::Span;
use gobln_syntax::ast::{BinaryOp, Expr, Program, TypeExpr, UnaryOp};
use gobln_syntax::diagnostic::{
    E0203_UNDEFINED_SYMBOL, E0204_DUPLICATE_DEFINITION, E0208_INVALID_OPERATION, E0214_INVALID_FFI,
    E0303_UNSATISFIED_TRAIT_BOUND, E0305_NON_DERIVABLE_TRAIT,
};

use crate::checker::{TypeChecker, TypeSymbol};
use crate::typed_ast::{
    IntrinsicOp, TypedBlock, TypedExpr, TypedExprKind, TypedFn, TypedInterpPart, TypedLambda,
    TypedMatchArm, TypedPattern, TypedPatternKind, TypedStmt, TypedTraversal,
};
use crate::types::{
    EnumId, FnId, FnSig, ImplId, TraitDef, TraitId, TraitImpl, TraitMethodSig, Ty, TypeId,
};

/// Closed set of first-order built-in traits valid as generic function bounds (`[T: Eq + Show]`).
pub const CLOSED_BOUND_TRAITS: &[&str] = &[
    "Eq",
    "Ord",
    "Hash",
    "Show",
    "Numeric",
    "Parse",
    "ParseRadix",
    "AsPath",
    "Float",
    "Signed",
];

/// Built-in traits and derive-only markers valid in `derive(...)` clauses.
const DERIVABLE_TRAITS: &[&str] = &["Eq", "Ord", "Hash", "Show", "Discriminant", "CRepr"];

impl<'a> TypeChecker<'a> {
    pub(crate) fn register_builtin_traits(&mut self) {
        let sp = Span::new(0, 0);
        let defs = [
            (
                "Eq",
                vec![],
                vec![TraitMethodSig {
                    name: "eq".to_string(),
                    params: vec![
                        ("a".to_string(), Ty::TypeParam("Self".to_string())),
                        ("b".to_string(), Ty::TypeParam("Self".to_string())),
                    ],
                    ret: Ty::Bool,
                    span: sp,
                }],
            ),
            (
                "Ord",
                vec![],
                vec![TraitMethodSig {
                    name: "cmp".to_string(),
                    params: vec![
                        ("a".to_string(), Ty::TypeParam("Self".to_string())),
                        ("b".to_string(), Ty::TypeParam("Self".to_string())),
                    ],
                    ret: self.ordering_enum_id.map(Ty::Enum).unwrap_or(Ty::Error),
                    span: sp,
                }],
            ),
            (
                "Hash",
                vec![],
                vec![TraitMethodSig {
                    name: "hash_into".to_string(),
                    params: vec![
                        ("x".to_string(), Ty::TypeParam("Self".to_string())),
                        ("h".to_string(), Ty::Hasher),
                    ],
                    ret: Ty::Hasher,
                    span: sp,
                }],
            ),
            (
                "Show",
                vec![],
                vec![TraitMethodSig {
                    name: "show".to_string(),
                    params: vec![("x".to_string(), Ty::TypeParam("Self".to_string()))],
                    ret: Ty::String,
                    span: sp,
                }],
            ),
            (
                "Discriminant",
                vec![],
                vec![TraitMethodSig {
                    name: "discriminant".to_string(),
                    params: vec![("x".to_string(), Ty::TypeParam("Self".to_string()))],
                    ret: self.ordering_enum_id.map(Ty::Enum).unwrap_or(Ty::Error),
                    span: sp,
                }],
            ),
            ("Numeric", vec![], vec![]),
            ("Parse", vec![], vec![]),
            ("ParseRadix", vec![], vec![]),
            ("AsPath", vec![], vec![]),
            ("Float", vec![], vec![]),
            ("Signed", vec![], vec![]),
        ];

        for (name, type_params, methods) in defs {
            let id = TraitId(self.traits.len());
            self.trait_names.insert(name.to_string(), id);
            self.traits.push(TraitDef {
                id,
                name: name.to_string(),
                is_builtin: true,
                type_params,
                methods,
                span: sp,
            });
        }
    }

    /// Validates that a generic trait bound belongs to the closed first-order built-in trait set.
    pub(crate) fn validate_closed_trait_bound(&mut self, bound_name: &str, span: Span) -> bool {
        if CLOSED_BOUND_TRAITS.contains(&bound_name) {
            return true;
        }
        let list = CLOSED_BOUND_TRAITS.join(", ");
        let backticked = CLOSED_BOUND_TRAITS
            .iter()
            .map(|t| format!("`{t}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let hint = if matches!(bound_name, "Discriminant" | "CRepr") {
            format!(
                "`{bound_name}` is a derive-only marker, not a generic trait bound. Valid bounds: {list}."
            )
        } else if matches!(bound_name, "Iterable" | "FromIter" | "Len" | "FromStr") {
            format!(
                "`{bound_name}` is not a trait in gobln; prelude operations (`len`, `is_empty`, `map`, `filter`, `fold`, `collect`, ...) use compile-time type-directed static dispatch."
            )
        } else {
            format!("Gobln has a closed set of built-in traits: {backticked}.")
        };
        self.diagnostics.push(
            self.diag(
                E0303_UNSATISFIED_TRAIT_BOUND,
                format!("unknown or non-bound trait `{bound_name}` in generic parameter bound"),
                span,
            )
            .with_expected(format!("one of {backticked}"))
            .with_actual(format!("`{bound_name}`"))
            .with_hint(hint),
        );
        false
    }

    pub(crate) fn register_derive_impls(&mut self, program: &Program) {
        self.register_derive_impls_for_items(&program.items);
    }

    pub(crate) fn register_derive_impls_in_module(
        &mut self,
        canon_mod: &str,
        items: &[gobln_syntax::ast::Item],
    ) {
        for item in items {
            match item {
                gobln_syntax::ast::Item::Type(t) => {
                    if let Some(&TypeSymbol::Struct(sid)) = self
                        .inline_mod_types
                        .get(&(canon_mod.to_string(), t.name.clone()))
                    {
                        let target_ty = Ty::Struct(sid);
                        for tr in &t.derives {
                            self.register_single_derive(tr, &t.name, &target_ty, false, t.span);
                        }
                    }
                }
                gobln_syntax::ast::Item::Enum(e) => {
                    if let Some(&TypeSymbol::Enum(eid)) = self
                        .inline_mod_types
                        .get(&(canon_mod.to_string(), e.name.clone()))
                    {
                        let target_ty = Ty::Enum(eid);
                        for tr in &e.derives {
                            self.register_single_derive(tr, &e.name, &target_ty, true, e.span);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub(crate) fn register_derive_impls_for_items(&mut self, items: &[gobln_syntax::ast::Item]) {
        for item in items {
            match item {
                gobln_syntax::ast::Item::Type(t) => {
                    if let Some(&TypeSymbol::Struct(sid)) = self.type_names.get(&t.name) {
                        let target_ty = Ty::Struct(sid);
                        for tr in &t.derives {
                            self.register_single_derive(tr, &t.name, &target_ty, false, t.span);
                        }
                    }
                }
                gobln_syntax::ast::Item::Enum(e) => {
                    if let Some(&TypeSymbol::Enum(eid)) = self.type_names.get(&e.name) {
                        let target_ty = Ty::Enum(eid);
                        for tr in &e.derives {
                            self.register_single_derive(tr, &e.name, &target_ty, true, e.span);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn register_single_derive(
        &mut self,
        tr: &str,
        type_name: &str,
        target_ty: &Ty,
        is_enum: bool,
        span: Span,
    ) {
        if matches!(tr, "Float" | "Signed") {
            let allowed = if tr == "Float" {
                "`f32` and `f64`"
            } else {
                "`i32`, `i64`, and `BigInt`"
            };
            self.diagnostics.push(
        self
          .diag(
            E0305_NON_DERIVABLE_TRAIT,
            format!("`{tr}` cannot be derived on `{type_name}`; it is a closed built-in trait for {allowed} only"),
            span,
          )
          .with_hint(format!("`{tr}` has no `derive(...)` or manual `impl` support.")),
      );
            return;
        }
        if matches!(tr, "Numeric" | "Parse" | "ParseRadix") {
            self.diagnostics.push(
        self
          .diag(
            E0305_NON_DERIVABLE_TRAIT,
            format!("`{tr}` cannot be derived on `{type_name}`; provide a manual `impl {tr} for {type_name}` instead"),
            span,
          )
          .with_hint(format!("`Numeric`, `Parse`, and `ParseRadix` have no `derive(...)` or default method bodies.")),
      );
            return;
        }
        if !DERIVABLE_TRAITS.contains(&tr) {
            self.diagnostics.push(self.diag(
                E0203_UNDEFINED_SYMBOL,
                format!("cannot derive unknown trait `{tr}` on `{type_name}`"),
                span,
            ));
            return;
        }
        if tr == "CRepr" {
            if is_enum {
                self.diagnostics.push(self.diag(
                    E0214_INVALID_FFI,
                    format!(
                        "`derive(CRepr)` is only valid on `type` records, not `enum` `{type_name}`"
                    ),
                    span,
                ));
            }
            return;
        }
        if tr == "Discriminant" && !is_enum {
            self.diagnostics.push(self.diag(
                E0303_UNSATISFIED_TRAIT_BOUND,
                format!("`derive(Discriminant)` is only valid on `enum` types, not `{type_name}`"),
                span,
            ));
            return;
        }
        if self.find_impl(tr, target_ty).is_some() {
            self.diagnostics.push(self.diag(
                E0204_DUPLICATE_DEFINITION,
                format!("duplicate `derive({tr})` for `{type_name}`"),
                span,
            ));
            return;
        }
        let (method_name, params, ret) = match tr {
            "Eq" => (
                "eq",
                vec![
                    ("a".to_string(), target_ty.clone()),
                    ("b".to_string(), target_ty.clone()),
                ],
                Ty::Bool,
            ),
            "Ord" => (
                "cmp",
                vec![
                    ("a".to_string(), target_ty.clone()),
                    ("b".to_string(), target_ty.clone()),
                ],
                Ty::I64,
            ),
            "Hash" => (
                "hash_into",
                vec![
                    ("x".to_string(), target_ty.clone()),
                    ("h".to_string(), Ty::Hasher),
                ],
                Ty::Hasher,
            ),
            "Show" => (
                "show",
                vec![("x".to_string(), target_ty.clone())],
                Ty::String,
            ),
            "Discriminant" => (
                "discriminant",
                vec![("x".to_string(), target_ty.clone())],
                Ty::I64,
            ),
            _ => return,
        };
        let fn_id = FnId(self.fn_sigs.len());
        let fn_name = format!("__derive_{tr}_{type_name}_{method_name}");
        self.fn_sigs.push(FnSig {
            id: fn_id,
            name: fn_name,
            params,
            ret,
            effects: vec![],
            span,
        });
        let impl_id = ImplId(self.trait_impls.len());
        let mut methods = vec![(method_name.to_string(), fn_id)];
        if tr == "Hash" {
            let wrap_id = self.register_hash_wrapper_fn(type_name, target_ty, fn_id, span);
            methods.push(("hash".to_string(), wrap_id));
        }
        self.trait_impls.push(TraitImpl {
            id: impl_id,
            trait_name: tr.to_string(),
            trait_args: vec![],
            target_ty: target_ty.clone(),
            methods,
            is_derived: true,
            span,
        });
    }

    pub(crate) fn find_impl(&self, trait_name: &str, target_ty: &Ty) -> Option<&TraitImpl> {
        self.trait_impls
            .iter()
            .find(|imp| imp.trait_name == trait_name && imp.target_ty == *target_ty)
    }

    /// Lazily synthesizes built-in `Eq`, `Hash`, and `Ord` helper functions for `f32`/`f64`
    /// when used as keys in `Map[K, V]`, `Set[T]`, or `SortedMap[K, V]`, so hash/equality/order
    /// tables enforce `-0.0 == +0.0` and canonical `NaN` equivalence identically to `==`/`<`.
    pub(crate) fn ensure_float_map_trait_impls(&mut self, key_ty: &Ty, span: Span) {
        let key_ty = self.resolve_ty(key_ty);
        if !matches!(key_ty, Ty::F32 | Ty::F64 | Ty::BigInt) {
            return;
        }
        let tag = match key_ty {
            Ty::F32 => "f32",
            Ty::F64 => "f64",
            Ty::BigInt => "BigInt",
            _ => unreachable!(),
        };
        if self.find_impl("Eq", &key_ty).is_none() {
            let a = TypedExpr {
                kind: TypedExprKind::Var("a".to_string()),
                ty: key_ty.clone(),
                span,
            };
            let b = TypedExpr {
                kind: TypedExprKind::Var("b".to_string()),
                ty: key_ty.clone(),
                span,
            };
            let body = self.build_eq_expr(a, b, span);
            let fn_id = FnId(self.fn_sigs.len());
            let params = vec![
                ("a".to_string(), key_ty.clone()),
                ("b".to_string(), key_ty.clone()),
            ];
            let fn_name = format!("__builtin_Eq_{tag}_eq");
            self.fn_sigs.push(FnSig {
                id: fn_id,
                name: fn_name.clone(),
                params: params.clone(),
                ret: Ty::Bool,
                effects: vec![],
                span,
            });
            self.generated_fns.push(TypedFn {
                id: fn_id,
                name: fn_name,
                params,
                ret_ty: Ty::Bool,
                effects: vec![],
                failed_err_tys: vec![],
                requires: vec![],
                ensures: vec![],
                body: single_expr_block(body, span),
                span,
            });
            let impl_id = ImplId(self.trait_impls.len());
            self.trait_impls.push(TraitImpl {
                id: impl_id,
                trait_name: "Eq".to_string(),
                trait_args: vec![],
                target_ty: key_ty.clone(),
                methods: vec![("eq".to_string(), fn_id)],
                is_derived: false,
                span,
            });
        }
        if self.find_impl("Hash", &key_ty).is_none() {
            let x = TypedExpr {
                kind: TypedExprKind::Var("x".to_string()),
                ty: key_ty.clone(),
                span,
            };
            let body = self.build_hash_expr(x, span);
            let fn_id = FnId(self.fn_sigs.len());
            let params = vec![("x".to_string(), key_ty.clone())];
            let fn_name = format!("__builtin_Hash_{tag}_hash");
            self.fn_sigs.push(FnSig {
                id: fn_id,
                name: fn_name.clone(),
                params: params.clone(),
                ret: Ty::U64,
                effects: vec![],
                span,
            });
            self.generated_fns.push(TypedFn {
                id: fn_id,
                name: fn_name,
                params,
                ret_ty: Ty::U64,
                effects: vec![],
                failed_err_tys: vec![],
                requires: vec![],
                ensures: vec![],
                body: single_expr_block(body, span),
                span,
            });
            let impl_id = ImplId(self.trait_impls.len());
            self.trait_impls.push(TraitImpl {
                id: impl_id,
                trait_name: "Hash".to_string(),
                trait_args: vec![],
                target_ty: key_ty.clone(),
                methods: vec![("hash".to_string(), fn_id)],
                is_derived: false,
                span,
            });
        }
        if self.find_impl("Ord", &key_ty).is_none() {
            let a = TypedExpr {
                kind: TypedExprKind::Var("a".to_string()),
                ty: key_ty.clone(),
                span,
            };
            let b = TypedExpr {
                kind: TypedExprKind::Var("b".to_string()),
                ty: key_ty.clone(),
                span,
            };
            let body = self.build_cmp_expr(a, b, span);
            let fn_id = FnId(self.fn_sigs.len());
            let params = vec![
                ("a".to_string(), key_ty.clone()),
                ("b".to_string(), key_ty.clone()),
            ];
            let fn_name = format!("__builtin_Ord_{tag}_cmp");
            self.fn_sigs.push(FnSig {
                id: fn_id,
                name: fn_name.clone(),
                params: params.clone(),
                ret: Ty::I64,
                effects: vec![],
                span,
            });
            self.generated_fns.push(TypedFn {
                id: fn_id,
                name: fn_name,
                params,
                ret_ty: Ty::I64,
                effects: vec![],
                failed_err_tys: vec![],
                requires: vec![],
                ensures: vec![],
                body: single_expr_block(body, span),
                span,
            });
            let impl_id = ImplId(self.trait_impls.len());
            self.trait_impls.push(TraitImpl {
                id: impl_id,
                trait_name: "Ord".to_string(),
                trait_args: vec![],
                target_ty: key_ty,
                methods: vec![("cmp".to_string(), fn_id)],
                is_derived: false,
                span,
            });
        }
    }

    pub(crate) fn satisfies_trait(&self, ty: &Ty, trait_name: &str) -> bool {
        let resolved_head = self.resolve_head(ty);
        let ty = &resolved_head;
        if *ty == Ty::Error || *ty == Ty::Unknown {
            return true;
        }
        if let Ty::TypeParam(name) = ty {
            return self.current_type_param_bounds.get(name).is_some_and(|bs| {
                bs.iter().any(|b| {
                    b == trait_name
            // `Ord` and `Hash` imply `Eq`; `ParseRadix` implies `Parse`.
            || (trait_name == "Eq" && (b == "Ord" || b == "Hash"))
            || (trait_name == "Parse" && b == "ParseRadix")
                })
            });
        }
        if self.is_int_lit_var(ty) {
            return matches!(
                trait_name,
                "Eq" | "Ord" | "Hash" | "Show" | "Numeric" | "Parse" | "ParseRadix" | "Signed"
            );
        }
        if self.find_impl(trait_name, ty).is_some() || self.can_satisfy_generic_impl(trait_name, ty)
        {
            return true;
        }
        match trait_name {
            "Eq" => match ty {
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
                | Ty::Char
                | Ty::String
                | Ty::BigInt
                | Ty::Id(_) => true,
                Ty::Option(inner)
                | Ty::Step(inner)
                | Ty::Vec(inner)
                | Ty::Slice(inner)
                | Ty::Array(inner, _)
                | Ty::Set(inner) => self.satisfies_trait(inner, "Eq"),
                Ty::Result(ok, err) | Ty::Map(ok, err) => {
                    self.satisfies_trait(ok, "Eq") && self.satisfies_trait(err, "Eq")
                }
                Ty::Tuple(elems) => elems.iter().all(|e| self.satisfies_trait(e, "Eq")),
                _ => false,
            },
            "Ord" => match ty {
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
                | Ty::Char
                | Ty::String
                | Ty::BigInt
                | Ty::Id(_) => true,
                Ty::Option(inner) => self.satisfies_trait(inner, "Ord"),
                Ty::Tuple(elems) => elems.iter().all(|e| self.satisfies_trait(e, "Ord")),
                _ => false,
            },
            "Hash" => match ty {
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
                | Ty::Char
                | Ty::String
                | Ty::BigInt
                | Ty::Id(_) => true,
                Ty::Option(inner) => self.satisfies_trait(inner, "Hash"),
                Ty::Tuple(elems) => elems.iter().all(|e| self.satisfies_trait(e, "Hash")),
                _ => false,
            },
            "Numeric" => ty.is_numeric(),
            "Parse" => matches!(
                ty,
                Ty::I32
                    | Ty::I64
                    | Ty::U8
                    | Ty::U16
                    | Ty::U32
                    | Ty::U64
                    | Ty::Usize
                    | Ty::F32
                    | Ty::F64
                    | Ty::Bool
                    | Ty::String
                    | Ty::BigInt
            ),
            "ParseRadix" => matches!(
                ty,
                Ty::I32 | Ty::I64 | Ty::U8 | Ty::U16 | Ty::U32 | Ty::U64 | Ty::Usize | Ty::BigInt
            ),
            "AsPath" => matches!(ty, Ty::String) || self.is_path_ty(ty),
            "Float" => matches!(ty, Ty::F32 | Ty::F64),
            "Signed" => matches!(ty, Ty::I32 | Ty::I64 | Ty::BigInt),
            "Show" => match ty {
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
                | Ty::Char
                | Ty::String
                | Ty::BigInt => true,
                Ty::Option(inner)
                | Ty::Step(inner)
                | Ty::Vec(inner)
                | Ty::Slice(inner)
                | Ty::Array(inner, _) => self.satisfies_trait(inner, "Show"),
                Ty::Result(ok, err) => {
                    self.satisfies_trait(ok, "Show") && self.satisfies_trait(err, "Show")
                }
                Ty::Tuple(elems) => elems.iter().all(|e| self.satisfies_trait(e, "Show")),
                _ => false,
            },
            _ => false,
        }
    }

    pub(crate) fn require_trait(
        &mut self,
        ty: &Ty,
        trait_name: &str,
        span: Span,
        context: &str,
    ) -> bool {
        if self.satisfies_trait(ty, trait_name) {
            let resolved = self.resolve_ty(ty);
            if matches!(resolved, Ty::Struct(_) | Ty::Enum(_)) {
                let _ = self.find_or_instantiate_impl(trait_name, &resolved);
            }
            return true;
        }
        let ty_s = self.ty_str(ty);
        let hint = if trait_name == "Numeric" {
            format!(
                "`Numeric` is implemented only for built-in numeric types (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, `BigInt`)."
            )
        } else if trait_name == "Parse" {
            "`Parse` is implemented only for `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, `bool`, `String`, and `BigInt`."
        .to_string()
        } else if trait_name == "ParseRadix" {
            "`ParseRadix` is implemented only for `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, and `BigInt`.".to_string()
        } else if trait_name == "AsPath" {
            "`AsPath` is implemented only for `Path` and `String` (built-in only; no `derive` or manual `impl`).".to_string()
        } else if trait_name == "Float" {
            "`Float` is implemented only for `f32` and `f64` (built-in only; no `derive` or manual `impl`).".to_string()
        } else if trait_name == "Signed" {
            "`Signed` is implemented only for `i32`, `i64`, and `BigInt` (built-in only; no `derive` or manual `impl`)."
        .to_string()
        } else {
            format!(
                "Add `derive({trait_name})` to `{ty_s}` (or bound generic parameters with `[T: {trait_name}]`)."
            )
        };
        self.diagnostics.push(
            self.diag(
                E0303_UNSATISFIED_TRAIT_BOUND,
                format!("type `{ty_s}` does not implement `{trait_name}` required by {context}"),
                span,
            )
            .with_expected(format!("`{trait_name}`"))
            .with_actual(ty_s)
            .with_hint(hint),
        );
        false
    }

    /// Type-directed static dispatch for prelude `len(xs)` / `is_empty(xs)` -> `usize`.
    /// Inlines directly to built-in collection length intrinsics with zero dictionary overhead.
    pub(crate) fn build_len_expr(&mut self, expr: TypedExpr, span: Span) -> TypedExpr {
        let ty = self.resolve_ty(&expr.ty);
        if ty == Ty::Error {
            return self.err_expr(span);
        }
        match &ty {
            Ty::Vec(_) => intrinsic1(IntrinsicOp::VecLen, expr, Ty::Usize, span),
            Ty::Slice(_) => intrinsic1(IntrinsicOp::SliceLen, expr, Ty::Usize, span),
            Ty::Array(_, n) => intrinsic1(IntrinsicOp::ArrayLen(*n), expr, Ty::Usize, span),
            Ty::Deque(_) => intrinsic1(IntrinsicOp::DequeLen, expr, Ty::Usize, span),
            Ty::Map(_, _) => intrinsic1(IntrinsicOp::MapLen, expr, Ty::Usize, span),
            Ty::Set(_) => intrinsic1(IntrinsicOp::SetLen, expr, Ty::Usize, span),
            Ty::String => intrinsic1(IntrinsicOp::StringLen, expr, Ty::Usize, span),
            Ty::SortedMap(_, _) => intrinsic1(IntrinsicOp::SortedMapLen, expr, Ty::Usize, span),
            Ty::Heap(_) => intrinsic1(IntrinsicOp::HeapLen, expr, Ty::Usize, span),
            Ty::Arena(_) => intrinsic1(IntrinsicOp::ArenaLen, expr, Ty::Usize, span),
            Ty::SoaVec(_) => intrinsic1(IntrinsicOp::SoaLen, expr, Ty::Usize, span),
            Ty::NonEmpty(_) => intrinsic1(IntrinsicOp::NonEmptyLen, expr, Ty::Usize, span),
            Ty::BitSet => intrinsic1(IntrinsicOp::BitSetLen, expr, Ty::Usize, span),
            Ty::Grid(_) => {
                let gname = format!("__grid_len_{}", span.start);
                let gvar = TypedExpr {
                    kind: TypedExprKind::Var(gname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let width = intrinsic1(IntrinsicOp::GridWidth, gvar.clone(), Ty::Usize, span);
                let height = intrinsic1(IntrinsicOp::GridHeight, gvar, Ty::Usize, span);
                let prod = TypedExpr {
                    kind: TypedExprKind::Binary {
                        op: BinaryOp::Mul,
                        lhs: Box::new(width),
                        rhs: Box::new(height),
                    },
                    ty: Ty::Usize,
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![TypedStmt::Let {
                            pattern: TypedPattern {
                                kind: TypedPatternKind::Var(gname),
                                ty,
                                span,
                            },
                            value: expr,
                            span,
                        }],
                        tail: Some(Box::new(prod)),
                        ty: Ty::Usize,
                        span,
                    }),
                    ty: Ty::Usize,
                    span,
                }
            }
            _ => {
                let ty_s = self.ty_str(&ty);
                self.diagnostics.push(
          self
            .diag(
              E0208_INVALID_OPERATION,
              format!("`len` / `is_empty` is not supported on `{ty_s}`"),
              span,
            )
            .with_expected("Vec, Slice, String, Array, Deque, Map, Set, SortedMap, Heap, Grid, NonEmpty, BitSet, or Arena")
            .with_actual(ty_s)
            .with_hint("Use a built-in sized collection or a module-qualified helper function for custom types."),
        );
                self.err_expr(span)
            }
        }
    }

    /// Synthesizes a `TypedExpr` of type `String` calling `Show.show` on `expr`.
    pub(crate) fn build_show_expr(&mut self, expr: TypedExpr, span: Span) -> TypedExpr {
        let ty = self.resolve_ty(&expr.ty);
        if ty == Ty::Error {
            return self.err_expr(span);
        }
        if let Some(imp) = self.find_or_instantiate_impl("Show", &ty)
            && let Some((idx, (_, fn_id))) = imp
                .methods
                .iter()
                .enumerate()
                .find(|(_, (n, _))| n == "show")
        {
            return TypedExpr {
                kind: TypedExprKind::TraitMethodCall {
                    impl_id: imp.id,
                    method_idx: idx,
                    func: *fn_id,
                    args: vec![expr],
                },
                ty: Ty::String,
                span,
            };
        }
        if self.is_int_lit_var(&ty) {
            // `gobln-ir/src/lower.rs` selects `ShowPrim.val_ty` from `args[0].ty` after `zonk_fn`.
            return intrinsic1(IntrinsicOp::ShowI64, expr, Ty::String, span);
        }
        match &ty {
            Ty::String => expr,
            Ty::I32 => intrinsic1(IntrinsicOp::ShowI32, expr, Ty::String, span),
            Ty::I64 => intrinsic1(IntrinsicOp::ShowI64, expr, Ty::String, span),
            Ty::U8 => intrinsic1(IntrinsicOp::ShowU8, expr, Ty::String, span),
            Ty::U16 => intrinsic1(IntrinsicOp::ShowU16, expr, Ty::String, span),
            Ty::U32 => intrinsic1(IntrinsicOp::ShowU32, expr, Ty::String, span),
            Ty::U64 => intrinsic1(IntrinsicOp::ShowU64, expr, Ty::String, span),
            Ty::Usize => intrinsic1(IntrinsicOp::ShowUsize, expr, Ty::String, span),
            Ty::F32 => intrinsic1(IntrinsicOp::ShowF32, expr, Ty::String, span),
            Ty::F64 => intrinsic1(IntrinsicOp::ShowF64, expr, Ty::String, span),
            Ty::Bool => intrinsic1(IntrinsicOp::ShowBool, expr, Ty::String, span),
            Ty::Char => intrinsic1(IntrinsicOp::ShowChar, expr, Ty::String, span),
            Ty::Unit => intrinsic1(IntrinsicOp::ShowUnit, expr, Ty::String, span),
            Ty::BigInt => intrinsic1(IntrinsicOp::BigIntToString, expr, Ty::String, span),
            Ty::TypeParam(_) => {
                self.require_trait(&ty, "Show", span, "`Show::show`");
                TypedExpr {
                    kind: TypedExprKind::StringLit(String::new()),
                    ty: Ty::String,
                    span,
                }
            }
            Ty::Option(inner) => {
                if !self.require_trait(inner, "Show", span, "`Show::show` on `Option`") {
                    return self.err_expr(span);
                }
                let inner_var = TypedExpr {
                    kind: TypedExprKind::Var("__opt_v".to_string()),
                    ty: (**inner).clone(),
                    span,
                };
                let shown_inner = self.build_show_expr(inner_var, span);
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(expr),
                        arms: vec![
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::OptionNone,
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::StringLit("Option::None".to_string()),
                                    ty: Ty::String,
                                    span,
                                },
                                span,
                            },
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::OptionSome(Box::new(TypedPattern {
                                        kind: TypedPatternKind::Var("__opt_v".to_string()),
                                        ty: (**inner).clone(),
                                        span,
                                    })),
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::StringInterp {
                                        parts: vec![
                                            TypedInterpPart::Literal("Option::Some(".to_string()),
                                            TypedInterpPart::ShowExpr(Box::new(shown_inner)),
                                            TypedInterpPart::Literal(")".to_string()),
                                        ],
                                    },
                                    ty: Ty::String,
                                    span,
                                },
                                span,
                            },
                        ],
                    },
                    ty: Ty::String,
                    span,
                }
            }
            Ty::Step(inner) => {
                if !self.require_trait(inner, "Show", span, "`Show::show` on `Step`") {
                    return self.err_expr(span);
                }
                let inner_ty = (**inner).clone();
                let cont_show = self.build_show_expr(
                    TypedExpr {
                        kind: TypedExprKind::Var("__step_c".to_string()),
                        ty: inner_ty.clone(),
                        span,
                    },
                    span,
                );
                let stop_show = self.build_show_expr(
                    TypedExpr {
                        kind: TypedExprKind::Var("__step_s".to_string()),
                        ty: inner_ty.clone(),
                        span,
                    },
                    span,
                );
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(expr),
                        arms: vec![
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::StepContinue(Box::new(TypedPattern {
                                        kind: TypedPatternKind::Var("__step_c".to_string()),
                                        ty: inner_ty.clone(),
                                        span,
                                    })),
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::StringInterp {
                                        parts: vec![
                                            TypedInterpPart::Literal("Step::Continue(".to_string()),
                                            TypedInterpPart::ShowExpr(Box::new(cont_show)),
                                            TypedInterpPart::Literal(")".to_string()),
                                        ],
                                    },
                                    ty: Ty::String,
                                    span,
                                },
                                span,
                            },
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::StepStop(Box::new(TypedPattern {
                                        kind: TypedPatternKind::Var("__step_s".to_string()),
                                        ty: inner_ty,
                                        span,
                                    })),
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::StringInterp {
                                        parts: vec![
                                            TypedInterpPart::Literal("Step::Stop(".to_string()),
                                            TypedInterpPart::ShowExpr(Box::new(stop_show)),
                                            TypedInterpPart::Literal(")".to_string()),
                                        ],
                                    },
                                    ty: Ty::String,
                                    span,
                                },
                                span,
                            },
                        ],
                    },
                    ty: Ty::String,
                    span,
                }
            }
            Ty::Result(ok_ty, err_ty) => {
                if !self.require_trait(ok_ty, "Show", span, "`Show::show` on `Result` Ok")
                    || !self.require_trait(err_ty, "Show", span, "`Show::show` on `Result` Err")
                {
                    return self.err_expr(span);
                }
                let ok_var = TypedExpr {
                    kind: TypedExprKind::Var("__res_ok".to_string()),
                    ty: (**ok_ty).clone(),
                    span,
                };
                let err_var = TypedExpr {
                    kind: TypedExprKind::Var("__res_err".to_string()),
                    ty: (**err_ty).clone(),
                    span,
                };
                let shown_ok = self.build_show_expr(ok_var, span);
                let shown_err = self.build_show_expr(err_var, span);
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(expr),
                        arms: vec![
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::ResultOk(Box::new(TypedPattern {
                                        kind: TypedPatternKind::Var("__res_ok".to_string()),
                                        ty: (**ok_ty).clone(),
                                        span,
                                    })),
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::StringInterp {
                                        parts: vec![
                                            TypedInterpPart::Literal("Result::Ok(".to_string()),
                                            TypedInterpPart::ShowExpr(Box::new(shown_ok)),
                                            TypedInterpPart::Literal(")".to_string()),
                                        ],
                                    },
                                    ty: Ty::String,
                                    span,
                                },
                                span,
                            },
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::ResultErr(Box::new(TypedPattern {
                                        kind: TypedPatternKind::Var("__res_err".to_string()),
                                        ty: (**err_ty).clone(),
                                        span,
                                    })),
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::StringInterp {
                                        parts: vec![
                                            TypedInterpPart::Literal("Result::Err(".to_string()),
                                            TypedInterpPart::ShowExpr(Box::new(shown_err)),
                                            TypedInterpPart::Literal(")".to_string()),
                                        ],
                                    },
                                    ty: Ty::String,
                                    span,
                                },
                                span,
                            },
                        ],
                    },
                    ty: Ty::String,
                    span,
                }
            }
            Ty::Tuple(elems) => {
                for e in elems {
                    if !self.require_trait(e, "Show", span, "`to_string` / `Show` on tuple") {
                        return self.err_expr(span);
                    }
                }
                let tname = format!("__tup_show_{}", span.start);
                let tvar = TypedExpr {
                    kind: TypedExprKind::Var(tname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let mut parts = vec![TypedInterpPart::Literal("(".to_string())];
                for (i, ety) in elems.iter().enumerate() {
                    if i > 0 {
                        parts.push(TypedInterpPart::Literal(", ".to_string()));
                    }
                    let field = TypedExpr {
                        kind: TypedExprKind::TupleIndex {
                            base: Box::new(tvar.clone()),
                            index: i,
                        },
                        ty: ety.clone(),
                        span,
                    };
                    parts.push(TypedInterpPart::ShowExpr(Box::new(
                        self.build_show_expr(field, span),
                    )));
                }
                if elems.len() == 1 {
                    parts.push(TypedInterpPart::Literal(",".to_string()));
                }
                parts.push(TypedInterpPart::Literal(")".to_string()));
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![TypedStmt::Let {
                            pattern: TypedPattern {
                                kind: TypedPatternKind::Var(tname),
                                ty,
                                span,
                            },
                            value: expr,
                            span,
                        }],
                        tail: Some(Box::new(TypedExpr {
                            kind: TypedExprKind::StringInterp { parts },
                            ty: Ty::String,
                            span,
                        })),
                        ty: Ty::String,
                        span,
                    }),
                    ty: Ty::String,
                    span,
                }
            }
            Ty::Vec(inner) | Ty::Slice(inner) | Ty::Array(inner, _) => {
                if !self.require_trait(inner, "Show", span, "`to_string` / `Show` on sequence") {
                    return self.err_expr(span);
                }
                let elem_ty = (**inner).clone();
                let x_var = TypedExpr {
                    kind: TypedExprKind::Var("__seq_show_x".to_string()),
                    ty: elem_ty.clone(),
                    span,
                };
                let shown_x = self.build_show_expr(x_var, span);
                let mapped = TypedExpr {
                    kind: TypedExprKind::Traversal(TypedTraversal::Map {
                        source: Box::new(expr),
                        body: TypedLambda {
                            params: vec![("__seq_show_x".to_string(), elem_ty)],
                            body: single_expr_block(shown_x, span),
                            span,
                        },
                    }),
                    ty: Ty::Vec(Box::new(Ty::String)),
                    span,
                };
                let joined = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringJoin,
                        args: vec![
                            mapped,
                            TypedExpr {
                                kind: TypedExprKind::StringLit(", ".to_string()),
                                ty: Ty::String,
                                span,
                            },
                        ],
                    },
                    ty: Ty::String,
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::StringInterp {
                        parts: vec![
                            TypedInterpPart::Literal("[".to_string()),
                            TypedInterpPart::ShowExpr(Box::new(joined)),
                            TypedInterpPart::Literal("]".to_string()),
                        ],
                    },
                    ty: Ty::String,
                    span,
                }
            }
            _ => {
                self.require_trait(&ty, "Show", span, "`Show::show`");
                self.err_expr(span)
            }
        }
    }

    /// Synthesizes a `TypedExpr` of type `bool` checking equality via `Eq.eq`.
    pub(crate) fn build_eq_expr(
        &mut self,
        lhs: TypedExpr,
        rhs: TypedExpr,
        span: Span,
    ) -> TypedExpr {
        let ty = self.resolve_ty(&lhs.ty);
        if ty == Ty::Error || rhs.ty == Ty::Error {
            return self.err_expr(span);
        }
        if matches!(ty, Ty::Struct(_) | Ty::Enum(_))
            && let Some(imp) = self.find_or_instantiate_impl("Eq", &ty)
            && let Some((idx, (_, fn_id))) =
                imp.methods.iter().enumerate().find(|(_, (n, _))| n == "eq")
        {
            return TypedExpr {
                kind: TypedExprKind::TraitMethodCall {
                    impl_id: imp.id,
                    method_idx: idx,
                    func: *fn_id,
                    args: vec![lhs, rhs],
                },
                ty: Ty::Bool,
                span,
            };
        }
        match &ty {
            Ty::Unit => TypedExpr {
                kind: TypedExprKind::BoolLit(true),
                ty: Ty::Bool,
                span,
            },
            Ty::String => TypedExpr {
                kind: TypedExprKind::IntrinsicCall {
                    op: IntrinsicOp::StringEq,
                    args: vec![lhs, rhs],
                },
                ty: Ty::Bool,
                span,
            },
            Ty::BigInt => TypedExpr {
                kind: TypedExprKind::IntrinsicCall {
                    op: IntrinsicOp::BigIntEq,
                    args: vec![lhs, rhs],
                },
                ty: Ty::Bool,
                span,
            },
            Ty::I32
            | Ty::I64
            | Ty::U8
            | Ty::U16
            | Ty::U32
            | Ty::U64
            | Ty::Usize
            | Ty::Bool
            | Ty::Char
            | Ty::Id(_) => TypedExpr {
                kind: TypedExprKind::Binary {
                    op: BinaryOp::Eq,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                ty: Ty::Bool,
                span,
            },
            _ if self.is_int_lit_var(&ty) => TypedExpr {
                kind: TypedExprKind::Binary {
                    op: BinaryOp::Eq,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                ty: Ty::Bool,
                span,
            },
            Ty::F32 | Ty::F64 => {
                // Unified total-order equality: -0.0 == +0.0 and all NaN payloads form one equivalence class.
                let aname = format!("__feq_a_{}", span.start);
                let bname = format!("__feq_b_{}", span.start);
                let avar = TypedExpr {
                    kind: TypedExprKind::Var(aname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let bvar = TypedExpr {
                    kind: TypedExprKind::Var(bname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let a_nan = self.negate_bool(
                    TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::FloatIeeeEq,
                            args: vec![avar.clone(), avar.clone()],
                        },
                        ty: Ty::Bool,
                        span,
                    },
                    span,
                );
                let b_nan = self.negate_bool(
                    TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::FloatIeeeEq,
                            args: vec![bvar.clone(), bvar.clone()],
                        },
                        ty: Ty::Bool,
                        span,
                    },
                    span,
                );
                let ieee_eq = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::FloatIeeeEq,
                        args: vec![avar, bvar],
                    },
                    ty: Ty::Bool,
                    span,
                };
                let body = TypedExpr {
                    kind: TypedExprKind::If {
                        cond: Box::new(a_nan),
                        then_branch: single_expr_block(b_nan, span),
                        else_branch: Box::new(TypedExpr {
                            kind: TypedExprKind::Block(single_expr_block(ieee_eq, span)),
                            ty: Ty::Bool,
                            span,
                        }),
                    },
                    ty: Ty::Bool,
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var(aname),
                                    ty: ty.clone(),
                                    span,
                                },
                                value: lhs,
                                span,
                            },
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var(bname),
                                    ty,
                                    span,
                                },
                                value: rhs,
                                span,
                            },
                        ],
                        tail: Some(Box::new(body)),
                        ty: Ty::Bool,
                        span,
                    }),
                    ty: Ty::Bool,
                    span,
                }
            }
            Ty::TypeParam(_) => {
                self.require_trait(&ty, "Eq", span, "`Eq::eq`");
                TypedExpr {
                    kind: TypedExprKind::BoolLit(true),
                    ty: Ty::Bool,
                    span,
                }
            }
            Ty::Option(inner) => {
                if !self.require_trait(inner, "Eq", span, "`Eq::eq` on `Option`") {
                    return self.err_expr(span);
                }
                let inner_ty = (**inner).clone();
                let a_var = TypedExpr {
                    kind: TypedExprKind::Var("__eq_a".to_string()),
                    ty: inner_ty.clone(),
                    span,
                };
                let b_var = TypedExpr {
                    kind: TypedExprKind::Var("__eq_b".to_string()),
                    ty: inner_ty.clone(),
                    span,
                };
                let inner_eq = self.build_eq_expr(a_var, b_var, span);
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(lhs),
                        arms: vec![
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::OptionNone,
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::Match {
                                        scrutinee: Box::new(rhs.clone()),
                                        arms: vec![
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::OptionNone,
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: TypedExpr {
                                                    kind: TypedExprKind::BoolLit(true),
                                                    ty: Ty::Bool,
                                                    span,
                                                },
                                                span,
                                            },
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::Wildcard,
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: TypedExpr {
                                                    kind: TypedExprKind::BoolLit(false),
                                                    ty: Ty::Bool,
                                                    span,
                                                },
                                                span,
                                            },
                                        ],
                                    },
                                    ty: Ty::Bool,
                                    span,
                                },
                                span,
                            },
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::OptionSome(Box::new(TypedPattern {
                                        kind: TypedPatternKind::Var("__eq_a".to_string()),
                                        ty: inner_ty.clone(),
                                        span,
                                    })),
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::Match {
                                        scrutinee: Box::new(rhs),
                                        arms: vec![
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::OptionSome(Box::new(
                                                        TypedPattern {
                                                            kind: TypedPatternKind::Var(
                                                                "__eq_b".to_string(),
                                                            ),
                                                            ty: inner_ty,
                                                            span,
                                                        },
                                                    )),
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: inner_eq,
                                                span,
                                            },
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::Wildcard,
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: TypedExpr {
                                                    kind: TypedExprKind::BoolLit(false),
                                                    ty: Ty::Bool,
                                                    span,
                                                },
                                                span,
                                            },
                                        ],
                                    },
                                    ty: Ty::Bool,
                                    span,
                                },
                                span,
                            },
                        ],
                    },
                    ty: Ty::Bool,
                    span,
                }
            }
            Ty::Step(inner) => {
                if !self.require_trait(inner, "Eq", span, "`Eq::eq` on `Step`") {
                    return self.err_expr(span);
                }
                let inner_ty = (**inner).clone();
                let cont_eq = self.build_eq_expr(
                    TypedExpr {
                        kind: TypedExprKind::Var("__seq_a".to_string()),
                        ty: inner_ty.clone(),
                        span,
                    },
                    TypedExpr {
                        kind: TypedExprKind::Var("__seq_b".to_string()),
                        ty: inner_ty.clone(),
                        span,
                    },
                    span,
                );
                let stop_eq = self.build_eq_expr(
                    TypedExpr {
                        kind: TypedExprKind::Var("__ssq_a".to_string()),
                        ty: inner_ty.clone(),
                        span,
                    },
                    TypedExpr {
                        kind: TypedExprKind::Var("__ssq_b".to_string()),
                        ty: inner_ty.clone(),
                        span,
                    },
                    span,
                );
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(lhs),
                        arms: vec![
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::StepContinue(Box::new(TypedPattern {
                                        kind: TypedPatternKind::Var("__seq_a".to_string()),
                                        ty: inner_ty.clone(),
                                        span,
                                    })),
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::Match {
                                        scrutinee: Box::new(rhs.clone()),
                                        arms: vec![
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::StepContinue(Box::new(
                                                        TypedPattern {
                                                            kind: TypedPatternKind::Var(
                                                                "__seq_b".to_string(),
                                                            ),
                                                            ty: inner_ty.clone(),
                                                            span,
                                                        },
                                                    )),
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: cont_eq,
                                                span,
                                            },
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::Wildcard,
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: TypedExpr {
                                                    kind: TypedExprKind::BoolLit(false),
                                                    ty: Ty::Bool,
                                                    span,
                                                },
                                                span,
                                            },
                                        ],
                                    },
                                    ty: Ty::Bool,
                                    span,
                                },
                                span,
                            },
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::StepStop(Box::new(TypedPattern {
                                        kind: TypedPatternKind::Var("__ssq_a".to_string()),
                                        ty: inner_ty.clone(),
                                        span,
                                    })),
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::Match {
                                        scrutinee: Box::new(rhs),
                                        arms: vec![
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::StepStop(Box::new(
                                                        TypedPattern {
                                                            kind: TypedPatternKind::Var(
                                                                "__ssq_b".to_string(),
                                                            ),
                                                            ty: inner_ty,
                                                            span,
                                                        },
                                                    )),
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: stop_eq,
                                                span,
                                            },
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::Wildcard,
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: TypedExpr {
                                                    kind: TypedExprKind::BoolLit(false),
                                                    ty: Ty::Bool,
                                                    span,
                                                },
                                                span,
                                            },
                                        ],
                                    },
                                    ty: Ty::Bool,
                                    span,
                                },
                                span,
                            },
                        ],
                    },
                    ty: Ty::Bool,
                    span,
                }
            }
            Ty::Result(ok_ty, err_ty) => {
                if !self.require_trait(ok_ty, "Eq", span, "`Eq::eq` on `Result` Ok")
                    || !self.require_trait(err_ty, "Eq", span, "`Eq::eq` on `Result` Err")
                {
                    return self.err_expr(span);
                }
                let ok_t = (**ok_ty).clone();
                let err_t = (**err_ty).clone();
                let ok_eq = self.build_eq_expr(
                    TypedExpr {
                        kind: TypedExprKind::Var("__req_a".to_string()),
                        ty: ok_t.clone(),
                        span,
                    },
                    TypedExpr {
                        kind: TypedExprKind::Var("__req_b".to_string()),
                        ty: ok_t.clone(),
                        span,
                    },
                    span,
                );
                let err_eq = self.build_eq_expr(
                    TypedExpr {
                        kind: TypedExprKind::Var("__rer_a".to_string()),
                        ty: err_t.clone(),
                        span,
                    },
                    TypedExpr {
                        kind: TypedExprKind::Var("__rer_b".to_string()),
                        ty: err_t.clone(),
                        span,
                    },
                    span,
                );
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(lhs),
                        arms: vec![
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::ResultOk(Box::new(TypedPattern {
                                        kind: TypedPatternKind::Var("__req_a".to_string()),
                                        ty: ok_t.clone(),
                                        span,
                                    })),
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::Match {
                                        scrutinee: Box::new(rhs.clone()),
                                        arms: vec![
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::ResultOk(Box::new(
                                                        TypedPattern {
                                                            kind: TypedPatternKind::Var(
                                                                "__req_b".to_string(),
                                                            ),
                                                            ty: ok_t,
                                                            span,
                                                        },
                                                    )),
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: ok_eq,
                                                span,
                                            },
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::Wildcard,
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: TypedExpr {
                                                    kind: TypedExprKind::BoolLit(false),
                                                    ty: Ty::Bool,
                                                    span,
                                                },
                                                span,
                                            },
                                        ],
                                    },
                                    ty: Ty::Bool,
                                    span,
                                },
                                span,
                            },
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::ResultErr(Box::new(TypedPattern {
                                        kind: TypedPatternKind::Var("__rer_a".to_string()),
                                        ty: err_t.clone(),
                                        span,
                                    })),
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::Match {
                                        scrutinee: Box::new(rhs),
                                        arms: vec![
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::ResultErr(Box::new(
                                                        TypedPattern {
                                                            kind: TypedPatternKind::Var(
                                                                "__rer_b".to_string(),
                                                            ),
                                                            ty: err_t,
                                                            span,
                                                        },
                                                    )),
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: err_eq,
                                                span,
                                            },
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::Wildcard,
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: TypedExpr {
                                                    kind: TypedExprKind::BoolLit(false),
                                                    ty: Ty::Bool,
                                                    span,
                                                },
                                                span,
                                            },
                                        ],
                                    },
                                    ty: Ty::Bool,
                                    span,
                                },
                                span,
                            },
                        ],
                    },
                    ty: Ty::Bool,
                    span,
                }
            }
            Ty::Tuple(elems) => {
                for e in elems {
                    if !self.require_trait(e, "Eq", span, "`Eq::eq` on tuple") {
                        return self.err_expr(span);
                    }
                }
                let mut cond = TypedExpr {
                    kind: TypedExprKind::BoolLit(true),
                    ty: Ty::Bool,
                    span,
                };
                for (i, ety) in elems.iter().enumerate() {
                    let fa = TypedExpr {
                        kind: TypedExprKind::TupleIndex {
                            base: Box::new(lhs.clone()),
                            index: i,
                        },
                        ty: ety.clone(),
                        span,
                    };
                    let fb = TypedExpr {
                        kind: TypedExprKind::TupleIndex {
                            base: Box::new(rhs.clone()),
                            index: i,
                        },
                        ty: ety.clone(),
                        span,
                    };
                    let feq = self.build_eq_expr(fa, fb, span);
                    cond = if i == 0 {
                        feq
                    } else {
                        TypedExpr {
                            kind: TypedExprKind::Binary {
                                op: BinaryOp::And,
                                lhs: Box::new(cond),
                                rhs: Box::new(feq),
                            },
                            ty: Ty::Bool,
                            span,
                        }
                    };
                }
                cond
            }
            Ty::Vec(inner) | Ty::Slice(inner) => {
                let is_slice = matches!(&ty, Ty::Slice(_));
                let kind_name = if is_slice {
                    "`Eq::eq` on `Slice`"
                } else {
                    "`Eq::eq` on `Vec`"
                };
                if !self.require_trait(inner, "Eq", span, kind_name) {
                    return self.err_expr(span);
                }
                let len_op = if is_slice {
                    IntrinsicOp::SliceLen
                } else {
                    IntrinsicOp::VecLen
                };
                let get_op = if is_slice {
                    IntrinsicOp::SliceGet
                } else {
                    IntrinsicOp::VecGet
                };
                let opt_inner = Ty::Option(inner.clone());
                let va_ref = TypedExpr {
                    kind: TypedExprKind::Var("__veq_a".to_string()),
                    ty: ty.clone(),
                    span,
                };
                let vb_ref = TypedExpr {
                    kind: TypedExprKind::Var("__veq_b".to_string()),
                    ty: ty.clone(),
                    span,
                };
                let len_a = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: len_op,
                        args: vec![va_ref.clone()],
                    },
                    ty: Ty::Usize,
                    span,
                };
                let len_b = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: len_op,
                        args: vec![vb_ref.clone()],
                    },
                    ty: Ty::Usize,
                    span,
                };
                let len_var = TypedExpr {
                    kind: TypedExprKind::Var("__veq_len".to_string()),
                    ty: Ty::Usize,
                    span,
                };
                let idx_var = TypedExpr {
                    kind: TypedExprKind::Var("__veq_i".to_string()),
                    ty: Ty::Usize,
                    span,
                };
                let get_a = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: get_op,
                        args: vec![va_ref, idx_var.clone()],
                    },
                    ty: opt_inner.clone(),
                    span,
                };
                let get_b = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: get_op,
                        args: vec![vb_ref, idx_var],
                    },
                    ty: opt_inner,
                    span,
                };
                let elem_eq = self.build_eq_expr(get_a, get_b, span);
                let all_eq = TypedExpr {
                    kind: TypedExprKind::Traversal(TypedTraversal::All {
                        source: Box::new(TypedExpr {
                            kind: TypedExprKind::Range {
                                start: Box::new(TypedExpr {
                                    kind: TypedExprKind::IntLit(0),
                                    ty: Ty::Usize,
                                    span,
                                }),
                                end: Box::new(len_var.clone()),
                                inclusive: false,
                            },
                            ty: Ty::Range(Box::new(Ty::Usize)),
                            span,
                        }),
                        pred: TypedLambda {
                            params: vec![("__veq_i".to_string(), Ty::Usize)],
                            body: TypedBlock {
                                stmts: vec![],
                                tail: Some(Box::new(elem_eq)),
                                ty: Ty::Bool,
                                span,
                            },
                            span,
                        },
                    }),
                    ty: Ty::Bool,
                    span,
                };
                let len_eq = TypedExpr {
                    kind: TypedExprKind::Binary {
                        op: BinaryOp::Eq,
                        lhs: Box::new(len_var),
                        rhs: Box::new(len_b),
                    },
                    ty: Ty::Bool,
                    span,
                };
                let tail = TypedExpr {
                    kind: TypedExprKind::If {
                        cond: Box::new(len_eq),
                        then_branch: TypedBlock {
                            stmts: vec![],
                            tail: Some(Box::new(all_eq)),
                            ty: Ty::Bool,
                            span,
                        },
                        else_branch: Box::new(TypedExpr {
                            kind: TypedExprKind::BoolLit(false),
                            ty: Ty::Bool,
                            span,
                        }),
                    },
                    ty: Ty::Bool,
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var("__veq_a".to_string()),
                                    ty: ty.clone(),
                                    span,
                                },
                                value: lhs,
                                span,
                            },
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var("__veq_b".to_string()),
                                    ty: ty.clone(),
                                    span,
                                },
                                value: rhs,
                                span,
                            },
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var("__veq_len".to_string()),
                                    ty: Ty::I64,
                                    span,
                                },
                                value: len_a,
                                span,
                            },
                        ],
                        tail: Some(Box::new(tail)),
                        ty: Ty::Bool,
                        span,
                    }),
                    ty: Ty::Bool,
                    span,
                }
            }
            Ty::Array(inner, n) => {
                if !self.require_trait(inner, "Eq", span, "`Eq::eq` on `Array`") {
                    return self.err_expr(span);
                }
                let n = *n;
                let aname = format!("__aeq_a_{}", span.start);
                let bname = format!("__aeq_b_{}", span.start);
                let avar = TypedExpr {
                    kind: TypedExprKind::Var(aname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let bvar = TypedExpr {
                    kind: TypedExprKind::Var(bname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let mut cond = TypedExpr {
                    kind: TypedExprKind::BoolLit(true),
                    ty: Ty::Bool,
                    span,
                };
                for i in 0..n {
                    let ea = intrinsic1(
                        IntrinsicOp::ArrayGetConst(i),
                        avar.clone(),
                        (**inner).clone(),
                        span,
                    );
                    let eb = intrinsic1(
                        IntrinsicOp::ArrayGetConst(i),
                        bvar.clone(),
                        (**inner).clone(),
                        span,
                    );
                    let eq_i = self.build_eq_expr(ea, eb, span);
                    cond = if i == 0 {
                        eq_i
                    } else {
                        TypedExpr {
                            kind: TypedExprKind::Binary {
                                op: BinaryOp::And,
                                lhs: Box::new(cond),
                                rhs: Box::new(eq_i),
                            },
                            ty: Ty::Bool,
                            span,
                        }
                    };
                }
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var(aname),
                                    ty: ty.clone(),
                                    span,
                                },
                                value: lhs,
                                span,
                            },
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var(bname),
                                    ty,
                                    span,
                                },
                                value: rhs,
                                span,
                            },
                        ],
                        tail: Some(Box::new(cond)),
                        ty: Ty::Bool,
                        span,
                    }),
                    ty: Ty::Bool,
                    span,
                }
            }
            Ty::Set(inner) => {
                if !self.require_trait(inner, "Eq", span, "`Eq::eq` on `Set`") {
                    return self.err_expr(span);
                }
                let aname = format!("__seq_a_{}", span.start);
                let bname = format!("__seq_b_{}", span.start);
                let ename = format!("__seq_e_{}", span.start);
                let avar = TypedExpr {
                    kind: TypedExprKind::Var(aname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let bvar = TypedExpr {
                    kind: TypedExprKind::Var(bname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let evar = TypedExpr {
                    kind: TypedExprKind::Var(ename.clone()),
                    ty: (**inner).clone(),
                    span,
                };
                let len_a = intrinsic1(IntrinsicOp::SetLen, avar.clone(), Ty::Usize, span);
                let len_b = intrinsic1(IntrinsicOp::SetLen, bvar.clone(), Ty::Usize, span);
                let len_eq = TypedExpr {
                    kind: TypedExprKind::Binary {
                        op: BinaryOp::Eq,
                        lhs: Box::new(len_a),
                        rhs: Box::new(len_b),
                    },
                    ty: Ty::Bool,
                    span,
                };
                let has_in_b = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SetContains,
                        args: vec![bvar, evar],
                    },
                    ty: Ty::Bool,
                    span,
                };
                let all_in_b = TypedExpr {
                    kind: TypedExprKind::Traversal(TypedTraversal::All {
                        source: Box::new(avar),
                        pred: TypedLambda {
                            params: vec![(ename, (**inner).clone())],
                            body: single_expr_block(has_in_b, span),
                            span,
                        },
                    }),
                    ty: Ty::Bool,
                    span,
                };
                let tail = TypedExpr {
                    kind: TypedExprKind::If {
                        cond: Box::new(len_eq),
                        then_branch: single_expr_block(all_in_b, span),
                        else_branch: Box::new(TypedExpr {
                            kind: TypedExprKind::BoolLit(false),
                            ty: Ty::Bool,
                            span,
                        }),
                    },
                    ty: Ty::Bool,
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var(aname),
                                    ty: ty.clone(),
                                    span,
                                },
                                value: lhs,
                                span,
                            },
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var(bname),
                                    ty,
                                    span,
                                },
                                value: rhs,
                                span,
                            },
                        ],
                        tail: Some(Box::new(tail)),
                        ty: Ty::Bool,
                        span,
                    }),
                    ty: Ty::Bool,
                    span,
                }
            }
            Ty::Map(k_ty, v_ty) => {
                if !self.require_trait(k_ty, "Eq", span, "`Eq::eq` on `Map` key")
                    || !self.require_trait(v_ty, "Eq", span, "`Eq::eq` on `Map` value")
                {
                    return self.err_expr(span);
                }
                let aname = format!("__meq_a_{}", span.start);
                let bname = format!("__meq_b_{}", span.start);
                let pname = format!("__meq_p_{}", span.start);
                let pair_ty = Ty::Tuple(vec![(**k_ty).clone(), (**v_ty).clone()]);
                let avar = TypedExpr {
                    kind: TypedExprKind::Var(aname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let bvar = TypedExpr {
                    kind: TypedExprKind::Var(bname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let pvar = TypedExpr {
                    kind: TypedExprKind::Var(pname.clone()),
                    ty: pair_ty.clone(),
                    span,
                };
                let len_a = intrinsic1(IntrinsicOp::MapLen, avar.clone(), Ty::Usize, span);
                let len_b = intrinsic1(IntrinsicOp::MapLen, bvar.clone(), Ty::Usize, span);
                let len_eq = TypedExpr {
                    kind: TypedExprKind::Binary {
                        op: BinaryOp::Eq,
                        lhs: Box::new(len_a),
                        rhs: Box::new(len_b),
                    },
                    ty: Ty::Bool,
                    span,
                };
                let key_expr = TypedExpr {
                    kind: TypedExprKind::TupleIndex {
                        base: Box::new(pvar.clone()),
                        index: 0,
                    },
                    ty: (**k_ty).clone(),
                    span,
                };
                let val_expr = TypedExpr {
                    kind: TypedExprKind::TupleIndex {
                        base: Box::new(pvar),
                        index: 1,
                    },
                    ty: (**v_ty).clone(),
                    span,
                };
                let opt_val_ty = Ty::Option(v_ty.clone());
                let lookup_b = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::MapGet,
                        args: vec![bvar, key_expr],
                    },
                    ty: opt_val_ty.clone(),
                    span,
                };
                let some_val = TypedExpr {
                    kind: TypedExprKind::OptionSome(Box::new(val_expr)),
                    ty: opt_val_ty,
                    span,
                };
                let val_eq = self.build_eq_expr(lookup_b, some_val, span);
                let all_match = TypedExpr {
                    kind: TypedExprKind::Traversal(TypedTraversal::All {
                        source: Box::new(avar),
                        pred: TypedLambda {
                            params: vec![(pname, pair_ty)],
                            body: single_expr_block(val_eq, span),
                            span,
                        },
                    }),
                    ty: Ty::Bool,
                    span,
                };
                let tail = TypedExpr {
                    kind: TypedExprKind::If {
                        cond: Box::new(len_eq),
                        then_branch: single_expr_block(all_match, span),
                        else_branch: Box::new(TypedExpr {
                            kind: TypedExprKind::BoolLit(false),
                            ty: Ty::Bool,
                            span,
                        }),
                    },
                    ty: Ty::Bool,
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var(aname),
                                    ty: ty.clone(),
                                    span,
                                },
                                value: lhs,
                                span,
                            },
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var(bname),
                                    ty,
                                    span,
                                },
                                value: rhs,
                                span,
                            },
                        ],
                        tail: Some(Box::new(tail)),
                        ty: Ty::Bool,
                        span,
                    }),
                    ty: Ty::Bool,
                    span,
                }
            }
            _ => {
                self.require_trait(&ty, "Eq", span, "`Eq::eq`");
                self.err_expr(span)
            }
        }
    }

    pub(crate) fn path_struct_id(&self) -> Option<TypeId> {
        if let Some(&crate::checker::TypeSymbol::Struct(sid)) = self.type_names.get("Path")
            && self.is_std_path_struct(sid)
        {
            return Some(sid);
        }
        self.structs
            .iter()
            .find(|s| self.is_std_path_struct(s.id))
            .map(|s| s.id)
    }

    fn is_std_path_struct(&self, sid: TypeId) -> bool {
        self.structs[sid.0].name == "Path"
            && self
                .struct_defining_module
                .get(&sid)
                .is_none_or(|m| m == "std::path")
            && (self.type_defining_module.get("Path").map(String::as_str) == Some("std::path")
                || self.struct_defining_module.get(&sid).map(String::as_str) == Some("std::path"))
    }

    pub(crate) fn is_path_ty(&self, ty: &Ty) -> bool {
        let resolved = self.resolve_ty(ty);
        match resolved {
            Ty::Struct(sid) => self.is_std_path_struct(sid),
            _ => false,
        }
    }

    /// Normalizes a `Path`, `String`, or `[P: AsPath]` expression into `Path` with zero buffer copy.
    pub(crate) fn build_as_path_expr(
        &mut self,
        expr: TypedExpr,
        span: Span,
        context: &str,
    ) -> TypedExpr {
        let ty = self.resolve_ty(&expr.ty);
        if ty == Ty::Error {
            return self.err_expr(span);
        }
        let Some(path_sid) = self.path_struct_id() else {
            self.diagnostics.push(self.diag(
                E0203_UNDEFINED_SYMBOL,
                "built-in `Path` type (`std::path::Path`) is not loaded",
                span,
            ));
            return self.err_expr(span);
        };
        let path_ty = Ty::Struct(path_sid);
        if self.is_path_ty(&ty) {
            return expr;
        }
        if ty == Ty::String {
            return TypedExpr {
                kind: TypedExprKind::NominalTuple {
                    type_id: path_sid,
                    fields: vec![expr],
                },
                ty: path_ty,
                span,
            };
        }
        if matches!(ty, Ty::TypeParam(_)) {
            if !self.require_trait(&ty, "AsPath", span, context) {
                return self.err_expr(span);
            }
            return TypedExpr {
                kind: TypedExprKind::NominalTuple {
                    type_id: path_sid,
                    fields: vec![TypedExpr {
                        kind: TypedExprKind::StringLit(String::new()),
                        ty: Ty::String,
                        span,
                    }],
                },
                ty: path_ty,
                span,
            };
        }
        self.require_trait(&ty, "AsPath", span, context);
        self.err_expr(span)
    }

    /// Synthesizes a `TypedExpr` of type `i64` (-1 / 0 / 1) comparing two values via `Ord.cmp`.
    pub(crate) fn build_cmp_expr(
        &mut self,
        lhs: TypedExpr,
        rhs: TypedExpr,
        span: Span,
    ) -> TypedExpr {
        let ty = self.default_int_vars_deep(&lhs.ty);
        if ty == Ty::Error || rhs.ty == Ty::Error {
            return self.err_expr(span);
        }
        if matches!(ty, Ty::Struct(_) | Ty::Enum(_))
            && let Some(imp) = self.find_or_instantiate_impl("Ord", &ty)
            && let Some((idx, (_, fn_id))) = imp
                .methods
                .iter()
                .enumerate()
                .find(|(_, (n, _))| n == "cmp")
        {
            return TypedExpr {
                kind: TypedExprKind::TraitMethodCall {
                    impl_id: imp.id,
                    method_idx: idx,
                    func: *fn_id,
                    args: vec![lhs, rhs],
                },
                ty: Ty::I64,
                span,
            };
        }
        match &ty {
            Ty::Unit => TypedExpr {
                kind: TypedExprKind::IntLit(0),
                ty: Ty::I64,
                span,
            },
            Ty::String => TypedExpr {
                kind: TypedExprKind::IntrinsicCall {
                    op: IntrinsicOp::StringCmp,
                    args: vec![lhs, rhs],
                },
                ty: Ty::I64,
                span,
            },
            Ty::BigInt => TypedExpr {
                kind: TypedExprKind::IntrinsicCall {
                    op: IntrinsicOp::BigIntCmp,
                    args: vec![lhs, rhs],
                },
                ty: Ty::I64,
                span,
            },
            Ty::F32 | Ty::F64 => {
                // Unified total order: -Inf < finite < +Inf < NaN; -0.0 == +0.0; all NaNs are equal.
                let tmp_id = self.fresh_ord_tmp_id();
                let aname = format!("__fcmp_a_{tmp_id}");
                let bname = format!("__fcmp_b_{tmp_id}");
                let avar = TypedExpr {
                    kind: TypedExprKind::Var(aname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let bvar = TypedExpr {
                    kind: TypedExprKind::Var(bname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let a_nan = self.negate_bool(
                    TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::FloatIeeeEq,
                            args: vec![avar.clone(), avar.clone()],
                        },
                        ty: Ty::Bool,
                        span,
                    },
                    span,
                );
                let b_nan = self.negate_bool(
                    TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::FloatIeeeEq,
                            args: vec![bvar.clone(), bvar.clone()],
                        },
                        ty: Ty::Bool,
                        span,
                    },
                    span,
                );
                let non_nan_cmp = TypedExpr {
                    kind: TypedExprKind::If {
                        cond: Box::new(TypedExpr {
                            kind: TypedExprKind::Binary {
                                op: BinaryOp::Lt,
                                lhs: Box::new(avar.clone()),
                                rhs: Box::new(bvar.clone()),
                            },
                            ty: Ty::Bool,
                            span,
                        }),
                        then_branch: single_expr_block(
                            TypedExpr {
                                kind: TypedExprKind::IntLit(-1),
                                ty: Ty::I64,
                                span,
                            },
                            span,
                        ),
                        else_branch: Box::new(TypedExpr {
                            kind: TypedExprKind::If {
                                cond: Box::new(TypedExpr {
                                    kind: TypedExprKind::Binary {
                                        op: BinaryOp::Gt,
                                        lhs: Box::new(avar),
                                        rhs: Box::new(bvar),
                                    },
                                    ty: Ty::Bool,
                                    span,
                                }),
                                then_branch: single_expr_block(
                                    TypedExpr {
                                        kind: TypedExprKind::IntLit(1),
                                        ty: Ty::I64,
                                        span,
                                    },
                                    span,
                                ),
                                else_branch: Box::new(TypedExpr {
                                    kind: TypedExprKind::Block(single_expr_block(
                                        TypedExpr {
                                            kind: TypedExprKind::IntLit(0),
                                            ty: Ty::I64,
                                            span,
                                        },
                                        span,
                                    )),
                                    ty: Ty::I64,
                                    span,
                                }),
                            },
                            ty: Ty::I64,
                            span,
                        }),
                    },
                    ty: Ty::I64,
                    span,
                };
                let body = TypedExpr {
                    kind: TypedExprKind::If {
                        cond: Box::new(a_nan),
                        then_branch: single_expr_block(
                            TypedExpr {
                                kind: TypedExprKind::If {
                                    cond: Box::new(b_nan.clone()),
                                    then_branch: single_expr_block(
                                        TypedExpr {
                                            kind: TypedExprKind::IntLit(0),
                                            ty: Ty::I64,
                                            span,
                                        },
                                        span,
                                    ),
                                    else_branch: Box::new(TypedExpr {
                                        kind: TypedExprKind::Block(single_expr_block(
                                            TypedExpr {
                                                kind: TypedExprKind::IntLit(1),
                                                ty: Ty::I64,
                                                span,
                                            },
                                            span,
                                        )),
                                        ty: Ty::I64,
                                        span,
                                    }),
                                },
                                ty: Ty::I64,
                                span,
                            },
                            span,
                        ),
                        else_branch: Box::new(TypedExpr {
                            kind: TypedExprKind::If {
                                cond: Box::new(b_nan),
                                then_branch: single_expr_block(
                                    TypedExpr {
                                        kind: TypedExprKind::IntLit(-1),
                                        ty: Ty::I64,
                                        span,
                                    },
                                    span,
                                ),
                                else_branch: Box::new(TypedExpr {
                                    kind: TypedExprKind::Block(single_expr_block(
                                        non_nan_cmp,
                                        span,
                                    )),
                                    ty: Ty::I64,
                                    span,
                                }),
                            },
                            ty: Ty::I64,
                            span,
                        }),
                    },
                    ty: Ty::I64,
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var(aname),
                                    ty: ty.clone(),
                                    span,
                                },
                                value: lhs,
                                span,
                            },
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var(bname),
                                    ty,
                                    span,
                                },
                                value: rhs,
                                span,
                            },
                        ],
                        tail: Some(Box::new(body)),
                        ty: Ty::I64,
                        span,
                    }),
                    ty: Ty::I64,
                    span,
                }
            }
            Ty::I32
            | Ty::I64
            | Ty::U8
            | Ty::U16
            | Ty::U32
            | Ty::U64
            | Ty::Usize
            | Ty::Char
            | Ty::Id(_) => {
                // if lhs < rhs { -1 } else if lhs > rhs { 1 } else { 0 }
                TypedExpr {
                    kind: TypedExprKind::If {
                        cond: Box::new(TypedExpr {
                            kind: TypedExprKind::Binary {
                                op: BinaryOp::Lt,
                                lhs: Box::new(lhs.clone()),
                                rhs: Box::new(rhs.clone()),
                            },
                            ty: Ty::Bool,
                            span,
                        }),
                        then_branch: single_expr_block(
                            TypedExpr {
                                kind: TypedExprKind::IntLit(-1),
                                ty: Ty::I64,
                                span,
                            },
                            span,
                        ),
                        else_branch: Box::new(TypedExpr {
                            kind: TypedExprKind::If {
                                cond: Box::new(TypedExpr {
                                    kind: TypedExprKind::Binary {
                                        op: BinaryOp::Gt,
                                        lhs: Box::new(lhs),
                                        rhs: Box::new(rhs),
                                    },
                                    ty: Ty::Bool,
                                    span,
                                }),
                                then_branch: single_expr_block(
                                    TypedExpr {
                                        kind: TypedExprKind::IntLit(1),
                                        ty: Ty::I64,
                                        span,
                                    },
                                    span,
                                ),
                                else_branch: Box::new(TypedExpr {
                                    kind: TypedExprKind::Block(single_expr_block(
                                        TypedExpr {
                                            kind: TypedExprKind::IntLit(0),
                                            ty: Ty::I64,
                                            span,
                                        },
                                        span,
                                    )),
                                    ty: Ty::I64,
                                    span,
                                }),
                            },
                            ty: Ty::I64,
                            span,
                        }),
                    },
                    ty: Ty::I64,
                    span,
                }
            }
            Ty::Bool => {
                // false < true
                TypedExpr {
                    kind: TypedExprKind::If {
                        cond: Box::new(TypedExpr {
                            kind: TypedExprKind::Binary {
                                op: BinaryOp::Eq,
                                lhs: Box::new(lhs.clone()),
                                rhs: Box::new(rhs),
                            },
                            ty: Ty::Bool,
                            span,
                        }),
                        then_branch: single_expr_block(
                            TypedExpr {
                                kind: TypedExprKind::IntLit(0),
                                ty: Ty::I64,
                                span,
                            },
                            span,
                        ),
                        else_branch: Box::new(TypedExpr {
                            kind: TypedExprKind::If {
                                cond: Box::new(lhs),
                                then_branch: single_expr_block(
                                    TypedExpr {
                                        kind: TypedExprKind::IntLit(1),
                                        ty: Ty::I64,
                                        span,
                                    },
                                    span,
                                ),
                                else_branch: Box::new(TypedExpr {
                                    kind: TypedExprKind::Block(single_expr_block(
                                        TypedExpr {
                                            kind: TypedExprKind::IntLit(-1),
                                            ty: Ty::I64,
                                            span,
                                        },
                                        span,
                                    )),
                                    ty: Ty::I64,
                                    span,
                                }),
                            },
                            ty: Ty::I64,
                            span,
                        }),
                    },
                    ty: Ty::I64,
                    span,
                }
            }
            Ty::Option(inner) => {
                if !self.require_trait(inner, "Ord", span, "`Ord::cmp` on `Option`") {
                    return self.err_expr(span);
                }
                let inner_ty = (**inner).clone();
                let a_var = TypedExpr {
                    kind: TypedExprKind::Var("__ocmp_a".to_string()),
                    ty: inner_ty.clone(),
                    span,
                };
                let b_var = TypedExpr {
                    kind: TypedExprKind::Var("__ocmp_b".to_string()),
                    ty: inner_ty.clone(),
                    span,
                };
                let inner_cmp = self.build_cmp_expr(a_var, b_var, span);
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(lhs),
                        arms: vec![
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::OptionNone,
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::Match {
                                        scrutinee: Box::new(rhs.clone()),
                                        arms: vec![
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::OptionNone,
                                                    ty: ty.clone(),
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
                                                    kind: TypedPatternKind::Wildcard,
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: TypedExpr {
                                                    kind: TypedExprKind::IntLit(-1),
                                                    ty: Ty::I64,
                                                    span,
                                                },
                                                span,
                                            },
                                        ],
                                    },
                                    ty: Ty::I64,
                                    span,
                                },
                                span,
                            },
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::OptionSome(Box::new(TypedPattern {
                                        kind: TypedPatternKind::Var("__ocmp_a".to_string()),
                                        ty: inner_ty.clone(),
                                        span,
                                    })),
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::Match {
                                        scrutinee: Box::new(rhs),
                                        arms: vec![
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::OptionSome(Box::new(
                                                        TypedPattern {
                                                            kind: TypedPatternKind::Var(
                                                                "__ocmp_b".to_string(),
                                                            ),
                                                            ty: inner_ty,
                                                            span,
                                                        },
                                                    )),
                                                    ty: ty.clone(),
                                                    span,
                                                },
                                                body: inner_cmp,
                                                span,
                                            },
                                            TypedMatchArm {
                                                pattern: TypedPattern {
                                                    kind: TypedPatternKind::Wildcard,
                                                    ty,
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
                                },
                                span,
                            },
                        ],
                    },
                    ty: Ty::I64,
                    span,
                }
            }
            Ty::Tuple(elems) => {
                for e in elems {
                    if !self.require_trait(e, "Ord", span, "`Ord::cmp` on tuple") {
                        return self.err_expr(span);
                    }
                }
                let aname = format!("__tcmp_a_{}", span.start);
                let bname = format!("__tcmp_b_{}", span.start);
                let avar = TypedExpr {
                    kind: TypedExprKind::Var(aname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let bvar = TypedExpr {
                    kind: TypedExprKind::Var(bname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let mut res = TypedExpr {
                    kind: TypedExprKind::IntLit(0),
                    ty: Ty::I64,
                    span,
                };
                for (i, ety) in elems.iter().enumerate().rev() {
                    let fa = TypedExpr {
                        kind: TypedExprKind::TupleIndex {
                            base: Box::new(avar.clone()),
                            index: i,
                        },
                        ty: ety.clone(),
                        span,
                    };
                    let fb = TypedExpr {
                        kind: TypedExprKind::TupleIndex {
                            base: Box::new(bvar.clone()),
                            index: i,
                        },
                        ty: ety.clone(),
                        span,
                    };
                    let c_expr = self.build_cmp_expr(fa, fb, span);
                    let cname = format!("__tcmp_{}_{i}", span.start);
                    let cvar = TypedExpr {
                        kind: TypedExprKind::Var(cname.clone()),
                        ty: Ty::I64,
                        span,
                    };
                    let blk = TypedBlock {
                        stmts: vec![TypedStmt::Let {
                            pattern: TypedPattern {
                                kind: TypedPatternKind::Var(cname),
                                ty: Ty::I64,
                                span,
                            },
                            value: c_expr,
                            span,
                        }],
                        tail: Some(Box::new(TypedExpr {
                            kind: TypedExprKind::If {
                                cond: Box::new(TypedExpr {
                                    kind: TypedExprKind::Binary {
                                        op: BinaryOp::Ne,
                                        lhs: Box::new(cvar.clone()),
                                        rhs: Box::new(TypedExpr {
                                            kind: TypedExprKind::IntLit(0),
                                            ty: Ty::I64,
                                            span,
                                        }),
                                    },
                                    ty: Ty::Bool,
                                    span,
                                }),
                                then_branch: single_expr_block(cvar, span),
                                else_branch: Box::new(TypedExpr {
                                    kind: TypedExprKind::Block(single_expr_block(res, span)),
                                    ty: Ty::I64,
                                    span,
                                }),
                            },
                            ty: Ty::I64,
                            span,
                        })),
                        ty: Ty::I64,
                        span,
                    };
                    res = TypedExpr {
                        kind: TypedExprKind::Block(blk),
                        ty: Ty::I64,
                        span,
                    };
                }
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var(aname),
                                    ty: ty.clone(),
                                    span,
                                },
                                value: lhs,
                                span,
                            },
                            TypedStmt::Let {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::Var(bname),
                                    ty,
                                    span,
                                },
                                value: rhs,
                                span,
                            },
                        ],
                        tail: Some(Box::new(res)),
                        ty: Ty::I64,
                        span,
                    }),
                    ty: Ty::I64,
                    span,
                }
            }
            Ty::TypeParam(_) => {
                self.require_trait(&ty, "Ord", span, "`Ord::cmp`");
                TypedExpr {
                    kind: TypedExprKind::IntLit(0),
                    ty: Ty::I64,
                    span,
                }
            }
            _ => {
                self.require_trait(&ty, "Ord", span, "`Ord::cmp`");
                self.err_expr(span)
            }
        }
    }

    /// Synthesizes a `TypedExpr` of type `u64` computing deterministic hash via `Hash.hash_into` + `finish`.
    pub(crate) fn build_hash_expr(&mut self, expr: TypedExpr, span: Span) -> TypedExpr {
        let ty = expr.ty.clone();
        if ty == Ty::Error {
            return self.err_expr(span);
        }
        let h0 = TypedExpr {
            kind: TypedExprKind::IntLit(crate::custom_impl::FNV_OFFSET_I64),
            ty: Ty::Hasher,
            span,
        };
        let h1 = self.build_hash_into_expr(expr, h0, span);
        self.build_hasher_finish(h1, span)
    }

    /// Threads a streaming `Hasher` through `expr` via `Hash.hash_into(borrow expr, own h) -> Hasher`.
    pub(crate) fn build_hash_into_expr(
        &mut self,
        expr: TypedExpr,
        hasher_expr: TypedExpr,
        span: Span,
    ) -> TypedExpr {
        let ty = self.default_int_vars_deep(&expr.ty);
        if ty == Ty::Error {
            return self.err_expr(span);
        }
        if matches!(ty, Ty::Struct(_) | Ty::Enum(_))
            && let Some(imp) = self.find_or_instantiate_impl("Hash", &ty)
            && let Some((idx, (_, fn_id))) = imp
                .methods
                .iter()
                .enumerate()
                .find(|(_, (n, _))| n == "hash_into")
        {
            return TypedExpr {
                kind: TypedExprKind::TraitMethodCall {
                    impl_id: imp.id,
                    method_idx: idx,
                    func: *fn_id,
                    args: vec![expr, hasher_expr],
                },
                ty: Ty::Hasher,
                span,
            };
        }
        match &ty {
            Ty::Unit => hasher_expr,
            Ty::String => {
                // Length-prefixed domain separation so `("ab", "c")` != `("a", "bc")`.
                let s_name = format!("__hstr_{}", span.start);
                let s_ref = TypedExpr {
                    kind: TypedExprKind::Var(s_name.clone()),
                    ty: Ty::String,
                    span,
                };
                let len_u = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringLen,
                        args: vec![s_ref.clone()],
                    },
                    ty: Ty::Usize,
                    span,
                };
                let len_h = intrinsic1(IntrinsicOp::HashUsize, len_u, Ty::U64, span);
                let h1 = self.build_hasher_combine(hasher_expr, len_h, span);
                let bytes_h = intrinsic1(IntrinsicOp::HashString, s_ref, Ty::U64, span);
                let h2 = self.build_hasher_combine(h1, bytes_h, span);
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![TypedStmt::Let {
                            pattern: TypedPattern {
                                kind: TypedPatternKind::Var(s_name),
                                ty: Ty::String,
                                span,
                            },
                            value: expr,
                            span,
                        }],
                        tail: Some(Box::new(h2)),
                        ty: Ty::Hasher,
                        span,
                    }),
                    ty: Ty::Hasher,
                    span,
                }
            }
            Ty::Option(inner) => {
                if !self.require_trait(inner, "Hash", span, "`Hash::hash_into` on `Option`") {
                    return self.err_expr(span);
                }
                let inner_ty = (**inner).clone();
                let h_name = format!("__oh_{}", span.start);
                let h_var = TypedExpr {
                    kind: TypedExprKind::Var(h_name.clone()),
                    ty: Ty::Hasher,
                    span,
                };
                let none_h = self.build_hasher_combine(
                    h_var.clone(),
                    TypedExpr {
                        kind: TypedExprKind::IntLit(0),
                        ty: Ty::U64,
                        span,
                    },
                    span,
                );
                let some_tag_h = self.build_hasher_combine(
                    h_var,
                    TypedExpr {
                        kind: TypedExprKind::IntLit(1),
                        ty: Ty::U64,
                        span,
                    },
                    span,
                );
                let v_name = format!("__ohv_{}", span.start);
                let v_var = TypedExpr {
                    kind: TypedExprKind::Var(v_name.clone()),
                    ty: inner_ty.clone(),
                    span,
                };
                let some_h = self.build_hash_into_expr(v_var, some_tag_h, span);
                let m = TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(expr),
                        arms: vec![
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::OptionNone,
                                    ty: ty.clone(),
                                    span,
                                },
                                body: none_h,
                                span,
                            },
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::OptionSome(Box::new(TypedPattern {
                                        kind: TypedPatternKind::Var(v_name),
                                        ty: inner_ty,
                                        span,
                                    })),
                                    ty,
                                    span,
                                },
                                body: some_h,
                                span,
                            },
                        ],
                    },
                    ty: Ty::Hasher,
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![TypedStmt::Let {
                            pattern: TypedPattern {
                                kind: TypedPatternKind::Var(h_name),
                                ty: Ty::Hasher,
                                span,
                            },
                            value: hasher_expr,
                            span,
                        }],
                        tail: Some(Box::new(m)),
                        ty: Ty::Hasher,
                        span,
                    }),
                    ty: Ty::Hasher,
                    span,
                }
            }
            Ty::Tuple(elems) => {
                for e in elems {
                    if !self.require_trait(e, "Hash", span, "`Hash::hash_into` on tuple") {
                        return self.err_expr(span);
                    }
                }
                let tname = format!("__thash_{}", span.start);
                let tvar = TypedExpr {
                    kind: TypedExprKind::Var(tname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let mut h = hasher_expr;
                for (i, ety) in elems.iter().enumerate() {
                    let fx = TypedExpr {
                        kind: TypedExprKind::TupleIndex {
                            base: Box::new(tvar.clone()),
                            index: i,
                        },
                        ty: ety.clone(),
                        span,
                    };
                    h = self.build_hash_into_expr(fx, h, span);
                }
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![TypedStmt::Let {
                            pattern: TypedPattern {
                                kind: TypedPatternKind::Var(tname),
                                ty,
                                span,
                            },
                            value: expr,
                            span,
                        }],
                        tail: Some(Box::new(h)),
                        ty: Ty::Hasher,
                        span,
                    }),
                    ty: Ty::Hasher,
                    span,
                }
            }
            Ty::TypeParam(_) => {
                self.require_trait(&ty, "Hash", span, "`Hash::hash_into`");
                hasher_expr
            }
            Ty::I32
            | Ty::I64
            | Ty::U8
            | Ty::U16
            | Ty::U32
            | Ty::U64
            | Ty::Id(_)
            | Ty::Usize
            | Ty::Bool
            | Ty::Char
            | Ty::BigInt
            | Ty::F32
            | Ty::F64 => {
                let part = self.build_prim_hash_u64(expr, span);
                self.build_hasher_combine(hasher_expr, part, span)
            }
            _ => {
                self.require_trait(&ty, "Hash", span, "`Hash::hash_into`");
                self.err_expr(span)
            }
        }
    }

    /// Computes a canonical `u64` hash digest for a primitive or `BigInt` value.
    pub(crate) fn build_prim_hash_u64(&mut self, expr: TypedExpr, span: Span) -> TypedExpr {
        let ty = self.resolve_ty(&expr.ty);
        if ty == Ty::Error {
            return self.err_expr(span);
        }
        match &ty {
            Ty::Unit => TypedExpr {
                kind: TypedExprKind::IntLit(0),
                ty: Ty::U64,
                span,
            },
            Ty::I32 => intrinsic1(IntrinsicOp::HashI32, expr, Ty::U64, span),
            Ty::I64 => intrinsic1(IntrinsicOp::HashI64, expr, Ty::U64, span),
            Ty::U8 => intrinsic1(IntrinsicOp::HashU8, expr, Ty::U64, span),
            Ty::U16 => intrinsic1(IntrinsicOp::HashU16, expr, Ty::U64, span),
            Ty::U32 => intrinsic1(IntrinsicOp::HashU32, expr, Ty::U64, span),
            Ty::U64 | Ty::Id(_) => intrinsic1(IntrinsicOp::HashU64, expr, Ty::U64, span),
            Ty::Usize => intrinsic1(IntrinsicOp::HashUsize, expr, Ty::U64, span),
            Ty::Bool => intrinsic1(IntrinsicOp::HashBool, expr, Ty::U64, span),
            Ty::Char => intrinsic1(IntrinsicOp::HashChar, expr, Ty::U64, span),
            Ty::String => intrinsic1(IntrinsicOp::HashString, expr, Ty::U64, span),
            Ty::BigInt => intrinsic1(IntrinsicOp::BigIntHash, expr, Ty::U64, span),
            Ty::F32 => {
                let vname = format!("__hf32_{}", span.start);
                let vref = TypedExpr {
                    kind: TypedExprKind::Var(vname.clone()),
                    ty: Ty::F32,
                    span,
                };
                let is_nan = self.negate_bool(
                    TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::FloatIeeeEq,
                            args: vec![vref.clone(), vref.clone()],
                        },
                        ty: Ty::Bool,
                        span,
                    },
                    span,
                );
                let is_zero = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::FloatIeeeEq,
                        args: vec![
                            vref.clone(),
                            TypedExpr {
                                kind: TypedExprKind::FloatLit(0.0),
                                ty: Ty::F32,
                                span,
                            },
                        ],
                    },
                    ty: Ty::Bool,
                    span,
                };
                let bits = TypedExpr {
                    kind: TypedExprKind::If {
                        cond: Box::new(is_nan),
                        then_branch: single_expr_block(
                            TypedExpr {
                                kind: TypedExprKind::IntLit(0x7fc0_0000_i64),
                                ty: Ty::U32,
                                span,
                            },
                            span,
                        ),
                        else_branch: Box::new(TypedExpr {
                            kind: TypedExprKind::If {
                                cond: Box::new(is_zero),
                                then_branch: single_expr_block(
                                    TypedExpr {
                                        kind: TypedExprKind::IntLit(0),
                                        ty: Ty::U32,
                                        span,
                                    },
                                    span,
                                ),
                                else_branch: Box::new(TypedExpr {
                                    kind: TypedExprKind::Bitcast {
                                        expr: Box::new(vref),
                                    },
                                    ty: Ty::U32,
                                    span,
                                }),
                            },
                            ty: Ty::U32,
                            span,
                        }),
                    },
                    ty: Ty::U32,
                    span,
                };
                let hashed = intrinsic1(IntrinsicOp::HashU32, bits, Ty::U64, span);
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![TypedStmt::Let {
                            pattern: TypedPattern {
                                kind: TypedPatternKind::Var(vname),
                                ty: Ty::F32,
                                span,
                            },
                            value: expr,
                            span,
                        }],
                        tail: Some(Box::new(hashed)),
                        ty: Ty::U64,
                        span,
                    }),
                    ty: Ty::U64,
                    span,
                }
            }
            Ty::F64 => {
                let vname = format!("__hf64_{}", span.start);
                let vref = TypedExpr {
                    kind: TypedExprKind::Var(vname.clone()),
                    ty: Ty::F64,
                    span,
                };
                let is_nan = self.negate_bool(
                    TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::FloatIeeeEq,
                            args: vec![vref.clone(), vref.clone()],
                        },
                        ty: Ty::Bool,
                        span,
                    },
                    span,
                );
                let is_zero = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::FloatIeeeEq,
                        args: vec![
                            vref.clone(),
                            TypedExpr {
                                kind: TypedExprKind::FloatLit(0.0),
                                ty: Ty::F64,
                                span,
                            },
                        ],
                    },
                    ty: Ty::Bool,
                    span,
                };
                let bits = TypedExpr {
                    kind: TypedExprKind::If {
                        cond: Box::new(is_nan),
                        then_branch: single_expr_block(
                            TypedExpr {
                                kind: TypedExprKind::IntLit(0x7ff8_0000_0000_0000_u64 as i64),
                                ty: Ty::U64,
                                span,
                            },
                            span,
                        ),
                        else_branch: Box::new(TypedExpr {
                            kind: TypedExprKind::If {
                                cond: Box::new(is_zero),
                                then_branch: single_expr_block(
                                    TypedExpr {
                                        kind: TypedExprKind::IntLit(0),
                                        ty: Ty::U64,
                                        span,
                                    },
                                    span,
                                ),
                                else_branch: Box::new(TypedExpr {
                                    kind: TypedExprKind::Bitcast {
                                        expr: Box::new(vref),
                                    },
                                    ty: Ty::U64,
                                    span,
                                }),
                            },
                            ty: Ty::U64,
                            span,
                        }),
                    },
                    ty: Ty::U64,
                    span,
                };
                let hashed = intrinsic1(IntrinsicOp::HashU64, bits, Ty::U64, span);
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![TypedStmt::Let {
                            pattern: TypedPattern {
                                kind: TypedPatternKind::Var(vname),
                                ty: Ty::F64,
                                span,
                            },
                            value: expr,
                            span,
                        }],
                        tail: Some(Box::new(hashed)),
                        ty: Ty::U64,
                        span,
                    }),
                    ty: Ty::U64,
                    span,
                }
            }
            Ty::Option(inner) => {
                if !self.require_trait(inner, "Hash", span, "`Hash::hash` on `Option`") {
                    return self.err_expr(span);
                }
                let inner_ty = (**inner).clone();
                let vvar = TypedExpr {
                    kind: TypedExprKind::Var("__ohash_v".to_string()),
                    ty: inner_ty.clone(),
                    span,
                };
                let inner_h = self.build_hash_expr(vvar, span);
                let some_h = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::HashCombine,
                        args: vec![
                            TypedExpr {
                                kind: TypedExprKind::IntLit(1),
                                ty: Ty::U64,
                                span,
                            },
                            inner_h,
                        ],
                    },
                    ty: Ty::U64,
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(expr),
                        arms: vec![
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::OptionNone,
                                    ty: ty.clone(),
                                    span,
                                },
                                body: TypedExpr {
                                    kind: TypedExprKind::IntLit(0),
                                    ty: Ty::U64,
                                    span,
                                },
                                span,
                            },
                            TypedMatchArm {
                                pattern: TypedPattern {
                                    kind: TypedPatternKind::OptionSome(Box::new(TypedPattern {
                                        kind: TypedPatternKind::Var("__ohash_v".to_string()),
                                        ty: inner_ty,
                                        span,
                                    })),
                                    ty,
                                    span,
                                },
                                body: some_h,
                                span,
                            },
                        ],
                    },
                    ty: Ty::U64,
                    span,
                }
            }
            Ty::Tuple(elems) => {
                for e in elems {
                    if !self.require_trait(e, "Hash", span, "`Hash::hash` on tuple") {
                        return self.err_expr(span);
                    }
                }
                let tname = format!("__thash_{}", span.start);
                let tvar = TypedExpr {
                    kind: TypedExprKind::Var(tname.clone()),
                    ty: ty.clone(),
                    span,
                };
                let mut h = TypedExpr {
                    kind: TypedExprKind::IntLit(0xcbf2_9ce4_8422_2325_u64 as i64),
                    ty: Ty::U64,
                    span,
                };
                for (i, ety) in elems.iter().enumerate() {
                    let fx = TypedExpr {
                        kind: TypedExprKind::TupleIndex {
                            base: Box::new(tvar.clone()),
                            index: i,
                        },
                        ty: ety.clone(),
                        span,
                    };
                    let fh = self.build_hash_expr(fx, span);
                    h = TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::HashCombine,
                            args: vec![h, fh],
                        },
                        ty: Ty::U64,
                        span,
                    };
                }
                TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![TypedStmt::Let {
                            pattern: TypedPattern {
                                kind: TypedPatternKind::Var(tname),
                                ty,
                                span,
                            },
                            value: expr,
                            span,
                        }],
                        tail: Some(Box::new(h)),
                        ty: Ty::U64,
                        span,
                    }),
                    ty: Ty::U64,
                    span,
                }
            }
            Ty::TypeParam(_) => {
                self.require_trait(&ty, "Hash", span, "`Hash::hash`");
                TypedExpr {
                    kind: TypedExprKind::IntLit(0),
                    ty: Ty::U64,
                    span,
                }
            }
            _ => {
                self.require_trait(&ty, "Hash", span, "`Hash::hash`");
                self.err_expr(span)
            }
        }
    }

    /// Generates `TypedFn` bodies for all `derive(...)` implementations registered in Pass 1.
    pub(crate) fn generate_derive_bodies(&mut self) {
        let derived: Vec<TraitImpl> = self
            .trait_impls
            .iter()
            .filter(|i| i.is_derived)
            .cloned()
            .collect();
        for imp in derived {
            let fn_id = imp.methods[0].1;
            let span = imp.span;
            let fn_sig = self.fn_sigs[fn_id.0].clone();
            match (&imp.target_ty, imp.trait_name.as_str()) {
                (Ty::Struct(sid), "Eq") => {
                    let f = self.gen_derive_struct_eq(*sid, fn_sig, span);
                    self.generated_fns.push(f);
                }
                (Ty::Struct(sid), "Ord") => {
                    let f = self.gen_derive_struct_ord(*sid, fn_sig, span);
                    self.generated_fns.push(f);
                }
                (Ty::Struct(sid), "Hash") => {
                    let f = self.gen_derive_struct_hash(*sid, fn_sig, span);
                    self.generated_fns.push(f);
                }
                (Ty::Struct(sid), "Show") => {
                    let f = self.gen_derive_struct_show(*sid, fn_sig, span);
                    self.generated_fns.push(f);
                }
                (Ty::Enum(eid), "Eq") => {
                    let f = self.gen_derive_enum_eq(*eid, fn_sig, span);
                    self.generated_fns.push(f);
                }
                (Ty::Enum(eid), "Ord") => {
                    let f = self.gen_derive_enum_ord(*eid, fn_sig, span);
                    self.generated_fns.push(f);
                }
                (Ty::Enum(eid), "Hash") => {
                    let f = self.gen_derive_enum_hash(*eid, fn_sig, span);
                    self.generated_fns.push(f);
                }
                (Ty::Enum(eid), "Show") => {
                    let f = self.gen_derive_enum_show(*eid, fn_sig, span);
                    self.generated_fns.push(f);
                }
                (Ty::Enum(eid), "Discriminant") => {
                    let f = self.gen_derive_enum_discriminant(*eid, fn_sig, span);
                    self.generated_fns.push(f);
                }
                _ => {}
            }
        }
    }

    fn gen_derive_struct_eq(&mut self, sid: TypeId, sig: FnSig, span: Span) -> TypedFn {
        let sdef = self.structs[sid.0].clone();
        let ty = Ty::Struct(sid);
        let a = TypedExpr {
            kind: TypedExprKind::Var("a".to_string()),
            ty: ty.clone(),
            span,
        };
        let b = TypedExpr {
            kind: TypedExprKind::Var("b".to_string()),
            ty,
            span,
        };
        let mut acc = TypedExpr {
            kind: TypedExprKind::BoolLit(true),
            ty: Ty::Bool,
            span,
        };
        for (idx, (fname, fty)) in sdef.fields.iter().enumerate() {
            self.require_trait(
                fty,
                "Eq",
                span,
                &format!("`derive(Eq)` on `{}.{fname}`", sdef.name),
            );
            let fa = TypedExpr {
                kind: TypedExprKind::FieldAccess {
                    base: Box::new(a.clone()),
                    type_id: sid,
                    field_idx: idx,
                },
                ty: fty.clone(),
                span,
            };
            let fb = TypedExpr {
                kind: TypedExprKind::FieldAccess {
                    base: Box::new(b.clone()),
                    type_id: sid,
                    field_idx: idx,
                },
                ty: fty.clone(),
                span,
            };
            let cmp = self.build_eq_expr(fa, fb, span);
            acc = if idx == 0 {
                cmp
            } else {
                TypedExpr {
                    kind: TypedExprKind::Binary {
                        op: BinaryOp::And,
                        lhs: Box::new(acc),
                        rhs: Box::new(cmp),
                    },
                    ty: Ty::Bool,
                    span,
                }
            };
        }
        TypedFn {
            id: sig.id,
            name: sig.name,
            params: sig.params,
            ret_ty: sig.ret,
            effects: vec![],
            failed_err_tys: vec![],
            requires: vec![],
            ensures: vec![],
            body: single_expr_block(acc, span),
            span,
        }
    }

    fn gen_derive_struct_ord(&mut self, sid: TypeId, sig: FnSig, span: Span) -> TypedFn {
        let sdef = self.structs[sid.0].clone();
        let ty = Ty::Struct(sid);
        let a = TypedExpr {
            kind: TypedExprKind::Var("a".to_string()),
            ty: ty.clone(),
            span,
        };
        let b = TypedExpr {
            kind: TypedExprKind::Var("b".to_string()),
            ty,
            span,
        };
        let mut res = TypedExpr {
            kind: TypedExprKind::IntLit(0),
            ty: Ty::I64,
            span,
        };
        for (idx, (fname, fty)) in sdef.fields.iter().enumerate().rev() {
            self.require_trait(
                fty,
                "Ord",
                span,
                &format!("`derive(Ord)` on `{}.{fname}`", sdef.name),
            );
            let fa = TypedExpr {
                kind: TypedExprKind::FieldAccess {
                    base: Box::new(a.clone()),
                    type_id: sid,
                    field_idx: idx,
                },
                ty: fty.clone(),
                span,
            };
            let fb = TypedExpr {
                kind: TypedExprKind::FieldAccess {
                    base: Box::new(b.clone()),
                    type_id: sid,
                    field_idx: idx,
                },
                ty: fty.clone(),
                span,
            };
            let c_expr = self.build_cmp_expr(fa, fb, span);
            let cname = format!("__cmp_{idx}");
            let cvar = TypedExpr {
                kind: TypedExprKind::Var(cname.clone()),
                ty: Ty::I64,
                span,
            };
            let blk = TypedBlock {
                stmts: vec![TypedStmt::Let {
                    pattern: TypedPattern {
                        kind: TypedPatternKind::Var(cname),
                        ty: Ty::I64,
                        span,
                    },
                    value: c_expr,
                    span,
                }],
                tail: Some(Box::new(TypedExpr {
                    kind: TypedExprKind::If {
                        cond: Box::new(TypedExpr {
                            kind: TypedExprKind::Binary {
                                op: BinaryOp::Ne,
                                lhs: Box::new(cvar.clone()),
                                rhs: Box::new(TypedExpr {
                                    kind: TypedExprKind::IntLit(0),
                                    ty: Ty::I64,
                                    span,
                                }),
                            },
                            ty: Ty::Bool,
                            span,
                        }),
                        then_branch: single_expr_block(cvar, span),
                        else_branch: Box::new(TypedExpr {
                            kind: TypedExprKind::Block(single_expr_block(res, span)),
                            ty: Ty::I64,
                            span,
                        }),
                    },
                    ty: Ty::I64,
                    span,
                })),
                ty: Ty::I64,
                span,
            };
            res = TypedExpr {
                kind: TypedExprKind::Block(blk),
                ty: Ty::I64,
                span,
            };
        }
        TypedFn {
            id: sig.id,
            name: sig.name,
            params: sig.params,
            ret_ty: sig.ret,
            effects: vec![],
            failed_err_tys: vec![],
            requires: vec![],
            ensures: vec![],
            body: single_expr_block(res, span),
            span,
        }
    }

    fn gen_derive_struct_hash(&mut self, sid: TypeId, sig: FnSig, span: Span) -> TypedFn {
        let sdef = self.structs[sid.0].clone();
        let ty = Ty::Struct(sid);
        let x = TypedExpr {
            kind: TypedExprKind::Var("x".to_string()),
            ty,
            span,
        };
        let mut h = TypedExpr {
            kind: TypedExprKind::Var("h".to_string()),
            ty: Ty::Hasher,
            span,
        };
        for (idx, (fname, fty)) in sdef.fields.iter().enumerate() {
            self.require_trait(
                fty,
                "Hash",
                span,
                &format!("`derive(Hash)` on `{}.{fname}`", sdef.name),
            );
            let fx = TypedExpr {
                kind: TypedExprKind::FieldAccess {
                    base: Box::new(x.clone()),
                    type_id: sid,
                    field_idx: idx,
                },
                ty: fty.clone(),
                span,
            };
            h = self.build_hash_into_expr(fx, h, span);
        }
        TypedFn {
            id: sig.id,
            name: sig.name,
            params: sig.params,
            ret_ty: sig.ret,
            effects: vec![],
            failed_err_tys: vec![],
            requires: vec![],
            ensures: vec![],
            body: single_expr_block(h, span),
            span,
        }
    }

    fn gen_derive_struct_show(&mut self, sid: TypeId, sig: FnSig, span: Span) -> TypedFn {
        let sdef = self.structs[sid.0].clone();
        let ty = Ty::Struct(sid);
        let x = TypedExpr {
            kind: TypedExprKind::Var("x".to_string()),
            ty,
            span,
        };
        let mut parts = vec![TypedInterpPart::Literal(format!("{}(", sdef.name))];
        for (idx, (fname, fty)) in sdef.fields.iter().enumerate() {
            self.require_trait(
                fty,
                "Show",
                span,
                &format!("`derive(Show)` on `{}.{fname}`", sdef.name),
            );
            if idx > 0 {
                parts.push(TypedInterpPart::Literal(", ".to_string()));
            }
            parts.push(TypedInterpPart::Literal(format!("{fname}: ")));
            let fx = TypedExpr {
                kind: TypedExprKind::FieldAccess {
                    base: Box::new(x.clone()),
                    type_id: sid,
                    field_idx: idx,
                },
                ty: fty.clone(),
                span,
            };
            let shown = self.build_show_expr(fx, span);
            parts.push(TypedInterpPart::ShowExpr(Box::new(shown)));
        }
        parts.push(TypedInterpPart::Literal(")".to_string()));
        let body_expr = TypedExpr {
            kind: TypedExprKind::StringInterp { parts },
            ty: Ty::String,
            span,
        };
        TypedFn {
            id: sig.id,
            name: sig.name,
            params: sig.params,
            ret_ty: sig.ret,
            effects: vec![],
            failed_err_tys: vec![],
            requires: vec![],
            ensures: vec![],
            body: single_expr_block(body_expr, span),
            span,
        }
    }

    fn gen_derive_enum_eq(&mut self, eid: EnumId, sig: FnSig, span: Span) -> TypedFn {
        let edef = self.enums[eid.0].clone();
        let ty = Ty::Enum(eid);
        let a = TypedExpr {
            kind: TypedExprKind::Var("a".to_string()),
            ty: ty.clone(),
            span,
        };
        let b = TypedExpr {
            kind: TypedExprKind::Var("b".to_string()),
            ty: ty.clone(),
            span,
        };

        let mut outer_arms = Vec::new();
        for v in &edef.variants {
            let mut a_pats = Vec::new();
            let mut b_pats = Vec::new();
            let mut cmp_expr = TypedExpr {
                kind: TypedExprKind::BoolLit(true),
                ty: Ty::Bool,
                span,
            };
            for (i, pty) in v.payloads.iter().enumerate() {
                self.require_trait(
                    pty,
                    "Eq",
                    span,
                    &format!("`derive(Eq)` on `{}::{}`", edef.name, v.name),
                );
                let an = format!("__a_{}_{i}", v.tag);
                let bn = format!("__b_{}_{i}", v.tag);
                a_pats.push(TypedPattern {
                    kind: TypedPatternKind::Var(an.clone()),
                    ty: pty.clone(),
                    span,
                });
                b_pats.push(TypedPattern {
                    kind: TypedPatternKind::Var(bn.clone()),
                    ty: pty.clone(),
                    span,
                });
                let eq_i = self.build_eq_expr(
                    TypedExpr {
                        kind: TypedExprKind::Var(an),
                        ty: pty.clone(),
                        span,
                    },
                    TypedExpr {
                        kind: TypedExprKind::Var(bn),
                        ty: pty.clone(),
                        span,
                    },
                    span,
                );
                cmp_expr = if i == 0 {
                    eq_i
                } else {
                    TypedExpr {
                        kind: TypedExprKind::Binary {
                            op: BinaryOp::And,
                            lhs: Box::new(cmp_expr),
                            rhs: Box::new(eq_i),
                        },
                        ty: Ty::Bool,
                        span,
                    }
                };
            }
            let inner_match = TypedExpr {
                kind: TypedExprKind::Match {
                    scrutinee: Box::new(b.clone()),
                    arms: vec![
                        TypedMatchArm {
                            pattern: TypedPattern {
                                kind: TypedPatternKind::Enum {
                                    enum_id: eid,
                                    tag: v.tag,
                                    args: b_pats,
                                },
                                ty: ty.clone(),
                                span,
                            },
                            body: cmp_expr,
                            span,
                        },
                        TypedMatchArm {
                            pattern: TypedPattern {
                                kind: TypedPatternKind::Wildcard,
                                ty: ty.clone(),
                                span,
                            },
                            body: TypedExpr {
                                kind: TypedExprKind::BoolLit(false),
                                ty: Ty::Bool,
                                span,
                            },
                            span,
                        },
                    ],
                },
                ty: Ty::Bool,
                span,
            };
            outer_arms.push(TypedMatchArm {
                pattern: TypedPattern {
                    kind: TypedPatternKind::Enum {
                        enum_id: eid,
                        tag: v.tag,
                        args: a_pats,
                    },
                    ty: ty.clone(),
                    span,
                },
                body: inner_match,
                span,
            });
        }
        let body_expr = TypedExpr {
            kind: TypedExprKind::Match {
                scrutinee: Box::new(a),
                arms: outer_arms,
            },
            ty: Ty::Bool,
            span,
        };
        TypedFn {
            id: sig.id,
            name: sig.name,
            params: sig.params,
            ret_ty: sig.ret,
            effects: vec![],
            failed_err_tys: vec![],
            requires: vec![],
            ensures: vec![],
            body: single_expr_block(body_expr, span),
            span,
        }
    }

    fn gen_derive_enum_ord(&mut self, eid: EnumId, sig: FnSig, span: Span) -> TypedFn {
        let edef = self.enums[eid.0].clone();
        let ty = Ty::Enum(eid);
        let a = TypedExpr {
            kind: TypedExprKind::Var("a".to_string()),
            ty: ty.clone(),
            span,
        };
        let b = TypedExpr {
            kind: TypedExprKind::Var("b".to_string()),
            ty: ty.clone(),
            span,
        };

        let mut outer_arms = Vec::new();
        for va in &edef.variants {
            let mut a_pats = Vec::new();
            for (i, pty) in va.payloads.iter().enumerate() {
                self.require_trait(
                    pty,
                    "Ord",
                    span,
                    &format!("`derive(Ord)` on `{}::{}`", edef.name, va.name),
                );
                a_pats.push(TypedPattern {
                    kind: TypedPatternKind::Var(format!("__a_{}_{i}", va.tag)),
                    ty: pty.clone(),
                    span,
                });
            }
            let mut inner_arms = Vec::new();
            for vb in &edef.variants {
                if va.tag < vb.tag {
                    let wilds = vb
                        .payloads
                        .iter()
                        .map(|p| TypedPattern {
                            kind: TypedPatternKind::Wildcard,
                            ty: p.clone(),
                            span,
                        })
                        .collect();
                    inner_arms.push(TypedMatchArm {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Enum {
                                enum_id: eid,
                                tag: vb.tag,
                                args: wilds,
                            },
                            ty: ty.clone(),
                            span,
                        },
                        body: TypedExpr {
                            kind: TypedExprKind::IntLit(-1),
                            ty: Ty::I64,
                            span,
                        },
                        span,
                    });
                } else if va.tag > vb.tag {
                    let wilds = vb
                        .payloads
                        .iter()
                        .map(|p| TypedPattern {
                            kind: TypedPatternKind::Wildcard,
                            ty: p.clone(),
                            span,
                        })
                        .collect();
                    inner_arms.push(TypedMatchArm {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Enum {
                                enum_id: eid,
                                tag: vb.tag,
                                args: wilds,
                            },
                            ty: ty.clone(),
                            span,
                        },
                        body: TypedExpr {
                            kind: TypedExprKind::IntLit(1),
                            ty: Ty::I64,
                            span,
                        },
                        span,
                    });
                } else {
                    let mut b_pats = Vec::new();
                    let mut res = TypedExpr {
                        kind: TypedExprKind::IntLit(0),
                        ty: Ty::I64,
                        span,
                    };
                    for (i, pty) in vb.payloads.iter().enumerate() {
                        b_pats.push(TypedPattern {
                            kind: TypedPatternKind::Var(format!("__b_{}_{i}", vb.tag)),
                            ty: pty.clone(),
                            span,
                        });
                    }
                    for (i, pty) in vb.payloads.iter().enumerate().rev() {
                        let c_expr = self.build_cmp_expr(
                            TypedExpr {
                                kind: TypedExprKind::Var(format!("__a_{}_{i}", va.tag)),
                                ty: pty.clone(),
                                span,
                            },
                            TypedExpr {
                                kind: TypedExprKind::Var(format!("__b_{}_{i}", vb.tag)),
                                ty: pty.clone(),
                                span,
                            },
                            span,
                        );
                        let cname = format!("__ecmp_{}_{i}", va.tag);
                        let cvar = TypedExpr {
                            kind: TypedExprKind::Var(cname.clone()),
                            ty: Ty::I64,
                            span,
                        };
                        res = TypedExpr {
                            kind: TypedExprKind::Block(TypedBlock {
                                stmts: vec![TypedStmt::Let {
                                    pattern: TypedPattern {
                                        kind: TypedPatternKind::Var(cname),
                                        ty: Ty::I64,
                                        span,
                                    },
                                    value: c_expr,
                                    span,
                                }],
                                tail: Some(Box::new(TypedExpr {
                                    kind: TypedExprKind::If {
                                        cond: Box::new(TypedExpr {
                                            kind: TypedExprKind::Binary {
                                                op: BinaryOp::Ne,
                                                lhs: Box::new(cvar.clone()),
                                                rhs: Box::new(TypedExpr {
                                                    kind: TypedExprKind::IntLit(0),
                                                    ty: Ty::I64,
                                                    span,
                                                }),
                                            },
                                            ty: Ty::Bool,
                                            span,
                                        }),
                                        then_branch: single_expr_block(cvar, span),
                                        else_branch: Box::new(TypedExpr {
                                            kind: TypedExprKind::Block(single_expr_block(
                                                res, span,
                                            )),
                                            ty: Ty::I64,
                                            span,
                                        }),
                                    },
                                    ty: Ty::I64,
                                    span,
                                })),
                                ty: Ty::I64,
                                span,
                            }),
                            ty: Ty::I64,
                            span,
                        };
                    }
                    inner_arms.push(TypedMatchArm {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Enum {
                                enum_id: eid,
                                tag: vb.tag,
                                args: b_pats,
                            },
                            ty: ty.clone(),
                            span,
                        },
                        body: res,
                        span,
                    });
                }
            }
            outer_arms.push(TypedMatchArm {
                pattern: TypedPattern {
                    kind: TypedPatternKind::Enum {
                        enum_id: eid,
                        tag: va.tag,
                        args: a_pats,
                    },
                    ty: ty.clone(),
                    span,
                },
                body: TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(b.clone()),
                        arms: inner_arms,
                    },
                    ty: Ty::I64,
                    span,
                },
                span,
            });
        }
        TypedFn {
            id: sig.id,
            name: sig.name,
            params: sig.params,
            ret_ty: sig.ret,
            effects: vec![],
            failed_err_tys: vec![],
            requires: vec![],
            ensures: vec![],
            body: single_expr_block(
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(a),
                        arms: outer_arms,
                    },
                    ty: Ty::I64,
                    span,
                },
                span,
            ),
            span,
        }
    }

    fn gen_derive_enum_hash(&mut self, eid: EnumId, sig: FnSig, span: Span) -> TypedFn {
        let edef = self.enums[eid.0].clone();
        let ty = Ty::Enum(eid);
        let x = TypedExpr {
            kind: TypedExprKind::Var("x".to_string()),
            ty: ty.clone(),
            span,
        };
        let mut arms = Vec::new();
        for v in &edef.variants {
            let mut pats = Vec::new();
            let mut h = self.build_hasher_combine(
                TypedExpr {
                    kind: TypedExprKind::Var("h".to_string()),
                    ty: Ty::Hasher,
                    span,
                },
                TypedExpr {
                    kind: TypedExprKind::IntLit(v.tag as i64),
                    ty: Ty::U64,
                    span,
                },
                span,
            );
            for (i, pty) in v.payloads.iter().enumerate() {
                self.require_trait(
                    pty,
                    "Hash",
                    span,
                    &format!("`derive(Hash)` on `{}::{}`", edef.name, v.name),
                );
                let pn = format!("__h_{}_{i}", v.tag);
                pats.push(TypedPattern {
                    kind: TypedPatternKind::Var(pn.clone()),
                    ty: pty.clone(),
                    span,
                });
                h = self.build_hash_into_expr(
                    TypedExpr {
                        kind: TypedExprKind::Var(pn),
                        ty: pty.clone(),
                        span,
                    },
                    h,
                    span,
                );
            }
            arms.push(TypedMatchArm {
                pattern: TypedPattern {
                    kind: TypedPatternKind::Enum {
                        enum_id: eid,
                        tag: v.tag,
                        args: pats,
                    },
                    ty: ty.clone(),
                    span,
                },
                body: h,
                span,
            });
        }
        TypedFn {
            id: sig.id,
            name: sig.name,
            params: sig.params,
            ret_ty: sig.ret,
            effects: vec![],
            failed_err_tys: vec![],
            requires: vec![],
            ensures: vec![],
            body: single_expr_block(
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(x),
                        arms,
                    },
                    ty: Ty::U64,
                    span,
                },
                span,
            ),
            span,
        }
    }

    fn gen_derive_enum_show(&mut self, eid: EnumId, sig: FnSig, span: Span) -> TypedFn {
        let edef = self.enums[eid.0].clone();
        let ty = Ty::Enum(eid);
        let x = TypedExpr {
            kind: TypedExprKind::Var("x".to_string()),
            ty: ty.clone(),
            span,
        };
        let mut arms = Vec::new();
        for v in &edef.variants {
            if v.payloads.is_empty() {
                arms.push(TypedMatchArm {
                    pattern: TypedPattern {
                        kind: TypedPatternKind::Enum {
                            enum_id: eid,
                            tag: v.tag,
                            args: vec![],
                        },
                        ty: ty.clone(),
                        span,
                    },
                    body: TypedExpr {
                        kind: TypedExprKind::StringLit(format!("{}::{}", edef.name, v.name)),
                        ty: Ty::String,
                        span,
                    },
                    span,
                });
            } else {
                let mut pats = Vec::new();
                let mut parts = vec![TypedInterpPart::Literal(format!(
                    "{}::{}(",
                    edef.name, v.name
                ))];
                for (i, pty) in v.payloads.iter().enumerate() {
                    self.require_trait(
                        pty,
                        "Show",
                        span,
                        &format!("`derive(Show)` on `{}::{}`", edef.name, v.name),
                    );
                    if i > 0 {
                        parts.push(TypedInterpPart::Literal(", ".to_string()));
                    }
                    let pn = format!("__s_{}_{i}", v.tag);
                    pats.push(TypedPattern {
                        kind: TypedPatternKind::Var(pn.clone()),
                        ty: pty.clone(),
                        span,
                    });
                    let shown = self.build_show_expr(
                        TypedExpr {
                            kind: TypedExprKind::Var(pn),
                            ty: pty.clone(),
                            span,
                        },
                        span,
                    );
                    parts.push(TypedInterpPart::ShowExpr(Box::new(shown)));
                }
                parts.push(TypedInterpPart::Literal(")".to_string()));
                arms.push(TypedMatchArm {
                    pattern: TypedPattern {
                        kind: TypedPatternKind::Enum {
                            enum_id: eid,
                            tag: v.tag,
                            args: pats,
                        },
                        ty: ty.clone(),
                        span,
                    },
                    body: TypedExpr {
                        kind: TypedExprKind::StringInterp { parts },
                        ty: Ty::String,
                        span,
                    },
                    span,
                });
            }
        }
        TypedFn {
            id: sig.id,
            name: sig.name,
            params: sig.params,
            ret_ty: sig.ret,
            effects: vec![],
            failed_err_tys: vec![],
            requires: vec![],
            ensures: vec![],
            body: single_expr_block(
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(x),
                        arms,
                    },
                    ty: Ty::String,
                    span,
                },
                span,
            ),
            span,
        }
    }

    fn gen_derive_enum_discriminant(&mut self, eid: EnumId, sig: FnSig, span: Span) -> TypedFn {
        let edef = self.enums[eid.0].clone();
        let ty = Ty::Enum(eid);
        let x = TypedExpr {
            kind: TypedExprKind::Var("x".to_string()),
            ty: ty.clone(),
            span,
        };
        let arms = edef
            .variants
            .iter()
            .map(|v| {
                let wilds = v
                    .payloads
                    .iter()
                    .map(|p| TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: p.clone(),
                        span,
                    })
                    .collect();
                TypedMatchArm {
                    pattern: TypedPattern {
                        kind: TypedPatternKind::Enum {
                            enum_id: eid,
                            tag: v.tag,
                            args: wilds,
                        },
                        ty: ty.clone(),
                        span,
                    },
                    body: TypedExpr {
                        kind: TypedExprKind::IntLit(v.tag as i64),
                        ty: Ty::I64,
                        span,
                    },
                    span,
                }
            })
            .collect();
        TypedFn {
            id: sig.id,
            name: sig.name,
            params: sig.params,
            ret_ty: sig.ret,
            effects: vec![],
            failed_err_tys: vec![],
            requires: vec![],
            ensures: vec![],
            body: single_expr_block(
                TypedExpr {
                    kind: TypedExprKind::Match {
                        scrutinee: Box::new(x),
                        arms,
                    },
                    ty: Ty::I64,
                    span,
                },
                span,
            ),
            span,
        }
    }

    pub(crate) fn try_check_trait_or_test_call(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        // 1. Testing builtins (`assert`, `assert_eq`)
        match name {
            "assert" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let cond = self.check_expr(&args[0], Some(&Ty::Bool));
                self.expect_ty_match(&Ty::Bool, &cond.ty, cond.span, "`assert` condition");
                return Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::Assert,
                        args: vec![cond],
                    },
                    ty: Ty::Unit,
                    span,
                });
            }
            "assert_eq" => return self.check_assert_eq_call(name, args, span),
            "to_string" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                return Some(self.build_show_expr(a, span));
            }
            "as_path" if !self.has_lexical_fn_for_call("as_path") => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                return Some(self.build_as_path_expr(a, span, "`as_path`"));
            }
            _ => {}
        }

        // 1b. Explicit IEEE 754 float helpers (`float::is_nan`, `float::is_finite`, `float::ieee_eq`,
        //     `float::minimum`, `float::maximum`, `float::clamp`, `float::format_fixed`).
        if let Some((prefix, method)) = name.rsplit_once("::")
            && matches!(prefix, "float" | "std::float")
        {
            let allowed = if prefix == "std::float" {
                self.is_std_mod_for_direct_call("std::float")
            } else {
                self.loaded_module_prefixes.contains_key("float")
                    || self.current_checking_module.as_deref() == Some("std::float")
                    || self
                        .current_checking_module
                        .as_deref()
                        .and_then(|cm| self.module_imports.get(cm))
                        .is_some_and(|s| s.imported_modules.contains("std::float"))
            };
            if !allowed {
                return None;
            }
            return self.try_check_float_method_call(name, method, args, expected, span);
        }

        // 2. Qualified built-in trait calls (`Show.show`, `Eq.eq`, `Ord.cmp`/`Ord.max`/`Ord.min`/`Ord.clamp`, `Hash.hash`, `Discriminant.discriminant`)
        let (trait_name, method_name) = name.split_once("::")?;
        if !self.trait_names.contains_key(trait_name) {
            return None;
        }

        match (trait_name, method_name) {
            ("Show", "show") => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                return Some(self.build_show_expr(a, span));
            }
            ("Eq", "eq") => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                let b_exp = if a.ty != Ty::Error { Some(&a.ty) } else { None };
                let b = self.check_expr(&args[1], b_exp);
                self.expect_ty_match(&a.ty, &b.ty, b.span, "`Eq::eq` second argument");
                return Some(self.build_eq_expr(a, b, span));
            }
            ("Ord", "cmp") => return self.check_ord_cmp_call(name, args, span),
            ("Ord", "max" | "min") => {
                return self.check_ord_max_min_call(name, method_name, args, expected, span);
            }
            ("Ord", "clamp") => return self.check_ord_clamp_call(name, args, expected, span),
            ("Hash", "hash") => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                return Some(self.build_hash_expr(a, span));
            }
            ("Hash", "hash_into") => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                let h = self.check_expr(&args[1], Some(&Ty::Hasher));
                self.expect_ty_match(&Ty::Hasher, &h.ty, h.span, "`Hash::hash_into` hasher");
                return Some(self.build_hash_into_expr(a, h, span));
            }
            ("AsPath", "as_path") => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                return Some(self.build_as_path_expr(a, span, "`AsPath::as_path`"));
            }
            (
                "Float",
                m @ ("abs" | "floor" | "ceil" | "round" | "trunc" | "sqrt" | "is_nan"
                | "is_infinite" | "is_finite"),
            ) => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(
                    &args[0],
                    expected.filter(|t| matches!(t, Ty::F32 | Ty::F64)),
                );
                let ty = self.resolve_ty(&a.ty);
                if ty == Ty::Error {
                    return Some(self.err_expr(span));
                }
                if !self.require_trait(&ty, "Float", a.span, &format!("`Float::{m}`")) {
                    return Some(self.err_expr(span));
                }
                let is_pred = matches!(m, "is_nan" | "is_infinite" | "is_finite");
                if matches!(ty, Ty::TypeParam(_)) {
                    return Some(if is_pred {
                        TypedExpr {
                            kind: TypedExprKind::BoolLit(false),
                            ty: Ty::Bool,
                            span,
                        }
                    } else {
                        TypedExpr {
                            kind: TypedExprKind::IntrinsicCall {
                                op: match m {
                                    "abs" => IntrinsicOp::FloatAbs,
                                    "floor" => IntrinsicOp::FloatFloor,
                                    "ceil" => IntrinsicOp::FloatCeil,
                                    "round" => IntrinsicOp::FloatRound,
                                    "trunc" => IntrinsicOp::FloatTrunc,
                                    "sqrt" => IntrinsicOp::FloatSqrt,
                                    _ => unreachable!(),
                                },
                                args: vec![a],
                            },
                            ty,
                            span,
                        }
                    });
                }
                match m {
                    "abs" | "floor" | "ceil" | "round" | "trunc" | "sqrt" => {
                        let op = match m {
                            "abs" => IntrinsicOp::FloatAbs,
                            "floor" => IntrinsicOp::FloatFloor,
                            "ceil" => IntrinsicOp::FloatCeil,
                            "round" => IntrinsicOp::FloatRound,
                            "trunc" => IntrinsicOp::FloatTrunc,
                            "sqrt" => IntrinsicOp::FloatSqrt,
                            _ => unreachable!(),
                        };
                        return Some(TypedExpr {
                            kind: TypedExprKind::IntrinsicCall { op, args: vec![a] },
                            ty,
                            span,
                        });
                    }
                    "is_nan" => return Some(self.build_float_is_nan_expr(a, ty, span)),
                    "is_finite" => return Some(self.build_float_is_finite_expr(a, ty, span)),
                    "is_infinite" => return Some(self.build_float_is_infinite_expr(a, ty, span)),
                    _ => unreachable!(),
                }
            }
            ("Signed", m @ ("abs" | "is_negative" | "is_positive" | "signum")) => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let exp_arg = if m == "abs" {
                    expected.filter(|t| matches!(t, Ty::I32 | Ty::I64 | Ty::BigInt))
                } else {
                    None
                };
                let a = self.check_expr(&args[0], exp_arg);
                let ty = self.resolve_ty(&a.ty);
                if ty == Ty::Error {
                    return Some(self.err_expr(span));
                }
                if !self.require_trait(&ty, "Signed", a.span, &format!("`Signed::{m}`")) {
                    return Some(self.err_expr(span));
                }
                let (op, ret_ty) = match m {
                    "abs" => (IntrinsicOp::SignedAbs, ty),
                    "is_negative" => (IntrinsicOp::SignedIsNegative, Ty::Bool),
                    "is_positive" => (IntrinsicOp::SignedIsPositive, Ty::Bool),
                    "signum" => (IntrinsicOp::SignedSignum, Ty::I32),
                    _ => unreachable!(),
                };
                return Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall { op, args: vec![a] },
                    ty: ret_ty,
                    span,
                });
            }
            ("Numeric", m @ ("zero" | "one")) => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                let target_ty = if type_args.len() == 1 {
                    self.resolve_type_expr(&type_args[0])
                } else if let Some(exp) = expected {
                    self.resolve_ty(exp)
                } else {
                    Ty::Unknown
                };
                if let Some(call) = self.build_numeric_method_call(m, &target_ty, vec![], span) {
                    return Some(call);
                }
                return Some(self.err_expr(span));
            }
            ("Numeric", m @ ("add" | "sub" | "mul" | "div" | "rem")) => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], expected);
                let b = self.check_expr(&args[1], Some(&a.ty));
                self.expect_ty_match(
                    &a.ty,
                    &b.ty,
                    b.span,
                    &format!("`Numeric.{m}` second argument"),
                );
                let ty = self.resolve_ty(&a.ty);
                if let Some(call) = self.build_numeric_method_call(m, &ty, vec![a, b], span) {
                    return Some(call);
                }
                return Some(self.err_expr(span));
            }
            ("Numeric", "neg") => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], expected);
                let ty = self.resolve_ty(&a.ty);
                if let Some(call) = self.build_numeric_method_call("neg", &ty, vec![a], span) {
                    return Some(call);
                }
                return Some(self.err_expr(span));
            }
            ("Discriminant", "discriminant") => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                if let Some(imp) = self.find_impl("Discriminant", &a.ty).cloned()
                    && let Some((idx, (_, fn_id))) = imp
                        .methods
                        .iter()
                        .enumerate()
                        .find(|(_, (n, _))| n == "discriminant")
                {
                    return Some(TypedExpr {
                        kind: TypedExprKind::TraitMethodCall {
                            impl_id: imp.id,
                            method_idx: idx,
                            func: *fn_id,
                            args: vec![a],
                        },
                        ty: Ty::I64,
                        span,
                    });
                }
                self.require_trait(&a.ty, "Discriminant", span, "`Discriminant.discriminant`");
                return Some(self.err_expr(span));
            }
            _ => {
                self.diagnostics.push(self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!("built-in trait `{trait_name}` has no operation `{method_name}`"),
                    span,
                ));
                return Some(self.err_expr(span));
            }
        }
    }

    #[inline(never)]
    fn check_assert_eq_call(&mut self, name: &str, args: &[Expr], span: Span) -> Option<TypedExpr> {
        if !self.check_arity(name, args, 2, span) {
            return Some(self.err_expr(span));
        }
        let a = self.check_expr(&args[0], None);
        let b_exp = if a.ty != Ty::Error { Some(&a.ty) } else { None };
        let b = self.check_expr(&args[1], b_exp);
        self.expect_ty_match(&a.ty, &b.ty, b.span, "`assert_eq` second argument");
        if a.ty == Ty::Error || b.ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        let has_eq = self.require_trait(&a.ty, "Eq", span, "`assert_eq`");
        let has_show = self.require_trait(&a.ty, "Show", span, "`assert_eq`");
        if !has_eq || !has_show {
            return Some(self.err_expr(span));
        }

        // Bind `(actual, expected)` once via a tuple match so side-effecting args execute
        // exactly once, and format `Show` strictly inside the cold failure branch.
        let elem_ty = a.ty.clone();
        let b_ty = b.ty.clone();
        let tmp_id = self.fresh_ord_tmp_id();
        let var_a_name = format!("__aeq_a_{tmp_id}");
        let var_b_name = format!("__aeq_b_{tmp_id}");
        let var_a = TypedExpr {
            kind: TypedExprKind::Var(var_a_name.clone()),
            ty: elem_ty.clone(),
            span,
        };
        let var_b = TypedExpr {
            kind: TypedExprKind::Var(var_b_name.clone()),
            ty: b_ty.clone(),
            span,
        };
        let eq_cond = self.build_eq_expr(var_a.clone(), var_b.clone(), span);
        let show_a = self.build_show_expr(var_a, span);
        let show_b = self.build_show_expr(var_b, span);
        let msg_expr = TypedExpr {
            kind: TypedExprKind::StringInterp {
                parts: vec![
                    TypedInterpPart::Literal(
                        "assertion failed: actual != expected\n  actual:   ".to_string(),
                    ),
                    TypedInterpPart::ShowExpr(Box::new(show_a)),
                    TypedInterpPart::Literal("\n  expected: ".to_string()),
                    TypedInterpPart::ShowExpr(Box::new(show_b)),
                    TypedInterpPart::Literal("\n".to_string()),
                ],
            },
            ty: Ty::String,
            span,
        };
        let fail_assert = TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op: IntrinsicOp::Assert,
                args: vec![
                    TypedExpr {
                        kind: TypedExprKind::BoolLit(false),
                        ty: Ty::Bool,
                        span,
                    },
                    msg_expr,
                ],
            },
            ty: Ty::Unit,
            span,
        };
        let if_expr = TypedExpr {
            kind: TypedExprKind::If {
                cond: Box::new(eq_cond),
                then_branch: TypedBlock {
                    stmts: Vec::new(),
                    tail: None,
                    ty: Ty::Unit,
                    span,
                },
                else_branch: Box::new(fail_assert),
            },
            ty: Ty::Unit,
            span,
        };
        let pair_ty = Ty::Tuple(vec![elem_ty.clone(), b_ty.clone()]);
        return Some(TypedExpr {
            kind: TypedExprKind::Match {
                scrutinee: Box::new(TypedExpr {
                    kind: TypedExprKind::Tuple(vec![a, b]),
                    ty: pair_ty.clone(),
                    span,
                }),
                arms: vec![TypedMatchArm {
                    pattern: TypedPattern {
                        kind: TypedPatternKind::Tuple(vec![
                            TypedPattern {
                                kind: TypedPatternKind::Var(var_a_name),
                                ty: elem_ty,
                                span,
                            },
                            TypedPattern {
                                kind: TypedPatternKind::Var(var_b_name),
                                ty: b_ty,
                                span,
                            },
                        ]),
                        ty: pair_ty,
                        span,
                    },
                    body: if_expr,
                    span,
                }],
            },
            ty: Ty::Unit,
            span,
        });
    }

    fn build_float_is_nan_expr(&mut self, x: TypedExpr, ty: Ty, span: Span) -> TypedExpr {
        let vname = format!("__isnan_{}", span.start);
        let vref = TypedExpr {
            kind: TypedExprKind::Var(vname.clone()),
            ty: ty.clone(),
            span,
        };
        let not_eq = self.negate_bool(
            TypedExpr {
                kind: TypedExprKind::IntrinsicCall {
                    op: IntrinsicOp::FloatIeeeEq,
                    args: vec![vref.clone(), vref],
                },
                ty: Ty::Bool,
                span,
            },
            span,
        );
        TypedExpr {
            kind: TypedExprKind::Block(TypedBlock {
                stmts: vec![TypedStmt::Let {
                    pattern: TypedPattern {
                        kind: TypedPatternKind::Var(vname),
                        ty,
                        span,
                    },
                    value: x,
                    span,
                }],
                tail: Some(Box::new(not_eq)),
                ty: Ty::Bool,
                span,
            }),
            ty: Ty::Bool,
            span,
        }
    }

    fn build_float_is_finite_expr(&mut self, x: TypedExpr, ty: Ty, span: Span) -> TypedExpr {
        let vname = format!("__isfin_{}", span.start);
        let vref = TypedExpr {
            kind: TypedExprKind::Var(vname.clone()),
            ty: ty.clone(),
            span,
        };
        let diff = TypedExpr {
            kind: TypedExprKind::Binary {
                op: BinaryOp::Sub,
                lhs: Box::new(vref.clone()),
                rhs: Box::new(vref),
            },
            ty: ty.clone(),
            span,
        };
        let eq_zero = TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op: IntrinsicOp::FloatIeeeEq,
                args: vec![
                    diff,
                    TypedExpr {
                        kind: TypedExprKind::FloatLit(0.0),
                        ty: ty.clone(),
                        span,
                    },
                ],
            },
            ty: Ty::Bool,
            span,
        };
        TypedExpr {
            kind: TypedExprKind::Block(TypedBlock {
                stmts: vec![TypedStmt::Let {
                    pattern: TypedPattern {
                        kind: TypedPatternKind::Var(vname),
                        ty,
                        span,
                    },
                    value: x,
                    span,
                }],
                tail: Some(Box::new(eq_zero)),
                ty: Ty::Bool,
                span,
            }),
            ty: Ty::Bool,
            span,
        }
    }

    fn build_float_is_infinite_expr(&mut self, x: TypedExpr, ty: Ty, span: Span) -> TypedExpr {
        let vname = format!("__isinf_{}", span.start);
        let vref = TypedExpr {
            kind: TypedExprKind::Var(vname.clone()),
            ty: ty.clone(),
            span,
        };
        let not_nan = TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op: IntrinsicOp::FloatIeeeEq,
                args: vec![vref.clone(), vref.clone()],
            },
            ty: Ty::Bool,
            span,
        };
        let diff = TypedExpr {
            kind: TypedExprKind::Binary {
                op: BinaryOp::Sub,
                lhs: Box::new(vref.clone()),
                rhs: Box::new(vref),
            },
            ty: ty.clone(),
            span,
        };
        let not_fin = self.negate_bool(
            TypedExpr {
                kind: TypedExprKind::IntrinsicCall {
                    op: IntrinsicOp::FloatIeeeEq,
                    args: vec![
                        diff,
                        TypedExpr {
                            kind: TypedExprKind::FloatLit(0.0),
                            ty: ty.clone(),
                            span,
                        },
                    ],
                },
                ty: Ty::Bool,
                span,
            },
            span,
        );
        let both = TypedExpr {
            kind: TypedExprKind::Binary {
                op: BinaryOp::And,
                lhs: Box::new(not_nan),
                rhs: Box::new(not_fin),
            },
            ty: Ty::Bool,
            span,
        };
        TypedExpr {
            kind: TypedExprKind::Block(TypedBlock {
                stmts: vec![TypedStmt::Let {
                    pattern: TypedPattern {
                        kind: TypedPatternKind::Var(vname),
                        ty,
                        span,
                    },
                    value: x,
                    span,
                }],
                tail: Some(Box::new(both)),
                ty: Ty::Bool,
                span,
            }),
            ty: Ty::Bool,
            span,
        }
    }

    #[inline(never)]
    fn try_check_float_is_nan(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<TypedExpr> {
        if !self.check_arity(name, args, 1, span) {
            return Some(self.err_expr(span));
        }
        let x = self.check_expr(&args[0], None);
        let ty = self.resolve_ty(&x.ty);
        if !matches!(ty, Ty::F32 | Ty::F64 | Ty::Error) {
            self.diagnostics.push(
                self.diag(
                    E0208_INVALID_OPERATION,
                    format!(
                        "`float::is_nan` requires `f32` or `f64`, found `{}`",
                        self.ty_str(&ty)
                    ),
                    x.span,
                )
                .with_expected("`f32` or `f64`")
                .with_actual(self.ty_str(&ty)),
            );
            return Some(self.err_expr(span));
        }
        if ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        Some(self.build_float_is_nan_expr(x, ty, span))
    }

    #[inline(never)]
    fn try_check_float_is_finite(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<TypedExpr> {
        if !self.check_arity(name, args, 1, span) {
            return Some(self.err_expr(span));
        }
        let x = self.check_expr(&args[0], None);
        let ty = self.resolve_ty(&x.ty);
        if !matches!(ty, Ty::F32 | Ty::F64 | Ty::Error) {
            self.diagnostics.push(
                self.diag(
                    E0208_INVALID_OPERATION,
                    format!(
                        "`float::is_finite` requires `f32` or `f64`, found `{}`",
                        self.ty_str(&ty)
                    ),
                    x.span,
                )
                .with_expected("`f32` or `f64`")
                .with_actual(self.ty_str(&ty)),
            );
            return Some(self.err_expr(span));
        }
        if ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        Some(self.build_float_is_finite_expr(x, ty, span))
    }

    #[inline(never)]
    fn try_check_float_ieee_eq(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<TypedExpr> {
        if !self.check_arity(name, args, 2, span) {
            return Some(self.err_expr(span));
        }
        let a = self.check_expr(&args[0], None);
        let b_exp = if a.ty != Ty::Error { Some(&a.ty) } else { None };
        let b = self.check_expr(&args[1], b_exp);
        self.expect_ty_match(&a.ty, &b.ty, b.span, "`float::ieee_eq` second argument");
        let ty = self.resolve_ty(&a.ty);
        if !matches!(ty, Ty::F32 | Ty::F64 | Ty::Error) {
            self.diagnostics.push(
                self.diag(
                    E0208_INVALID_OPERATION,
                    format!(
                        "`float::ieee_eq` requires `f32` or `f64`, found `{}`",
                        self.ty_str(&ty)
                    ),
                    a.span,
                )
                .with_expected("`f32` or `f64`")
                .with_actual(self.ty_str(&ty)),
            );
            return Some(self.err_expr(span));
        }
        return Some(TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op: IntrinsicOp::FloatIeeeEq,
                args: vec![a, b],
            },
            ty: Ty::Bool,
            span,
        });
    }

    #[inline(never)]
    fn try_check_float_minimum_maximum(
        &mut self,
        name: &str,
        method: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if !self.check_arity(name, args, 2, span) {
            return Some(self.err_expr(span));
        }
        let a_exp = expected.filter(|t| matches!(t, Ty::F32 | Ty::F64));
        let a = self.check_expr(&args[0], a_exp);
        let b_exp = if matches!(a.ty, Ty::F32 | Ty::F64) {
            Some(&a.ty)
        } else {
            a_exp
        };
        let b = self.check_expr(&args[1], b_exp);
        self.expect_ty_match(
            &a.ty,
            &b.ty,
            b.span,
            &format!("`float::{method}` second argument"),
        );
        let ty = self.resolve_ty(&a.ty);
        if !matches!(ty, Ty::F32 | Ty::F64 | Ty::Error) {
            self.diagnostics.push(
                self.diag(
                    E0208_INVALID_OPERATION,
                    format!(
                        "`float::{method}` requires `f32` or `f64`, found `{}`",
                        self.ty_str(&ty)
                    ),
                    a.span,
                )
                .with_expected("`f32` or `f64`")
                .with_actual(self.ty_str(&ty)),
            );
            return Some(self.err_expr(span));
        }
        if ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        return Some(TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op: if method == "minimum" {
                    IntrinsicOp::FloatMin
                } else {
                    IntrinsicOp::FloatMax
                },
                args: vec![a, b],
            },
            ty,
            span,
        });
    }

    #[inline(never)]
    fn try_check_float_clamp(
        &mut self,
        name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if !self.check_arity(name, args, 3, span) {
            return Some(self.err_expr(span));
        }
        let x_exp = expected.filter(|t| matches!(t, Ty::F32 | Ty::F64));
        let x = self.check_expr(&args[0], x_exp);
        let bound_exp = if matches!(x.ty, Ty::F32 | Ty::F64) {
            Some(&x.ty)
        } else {
            x_exp
        };
        let lo = self.check_expr(&args[1], bound_exp);
        self.expect_ty_match(&x.ty, &lo.ty, lo.span, "`float::clamp` lower bound");
        let hi = self.check_expr(&args[2], bound_exp);
        self.expect_ty_match(&x.ty, &hi.ty, hi.span, "`float::clamp` upper bound");
        let ty = self.resolve_ty(&x.ty);
        if !matches!(ty, Ty::F32 | Ty::F64 | Ty::Error) {
            self.diagnostics.push(
                self.diag(
                    E0208_INVALID_OPERATION,
                    format!(
                        "`float::clamp` requires `f32` or `f64`, found `{}`",
                        self.ty_str(&ty)
                    ),
                    x.span,
                )
                .with_expected("`f32` or `f64`")
                .with_actual(self.ty_str(&ty)),
            );
            return Some(self.err_expr(span));
        }
        if ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        let tmp_id = self.fresh_ord_tmp_id();
        let x_name = format!("__fclamp_x_{tmp_id}");
        let lo_name = format!("__fclamp_lo_{tmp_id}");
        let hi_name = format!("__fclamp_hi_{tmp_id}");
        let vx = TypedExpr {
            kind: TypedExprKind::Var(x_name.clone()),
            ty: ty.clone(),
            span,
        };
        let vlo = TypedExpr {
            kind: TypedExprKind::Var(lo_name.clone()),
            ty: ty.clone(),
            span,
        };
        let vhi = TypedExpr {
            kind: TypedExprKind::Var(hi_name.clone()),
            ty: ty.clone(),
            span,
        };
        let clamped_lo = TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op: IntrinsicOp::FloatMax,
                args: vec![vx, vlo],
            },
            ty: ty.clone(),
            span,
        };
        let clamped = TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op: IntrinsicOp::FloatMin,
                args: vec![clamped_lo, vhi],
            },
            ty: ty.clone(),
            span,
        };
        return Some(TypedExpr {
            kind: TypedExprKind::Block(TypedBlock {
                stmts: vec![
                    TypedStmt::Let {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Var(x_name),
                            ty: ty.clone(),
                            span: x.span,
                        },
                        value: x,
                        span,
                    },
                    TypedStmt::Let {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Var(lo_name),
                            ty: ty.clone(),
                            span: lo.span,
                        },
                        value: lo,
                        span,
                    },
                    TypedStmt::Let {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Var(hi_name),
                            ty: ty.clone(),
                            span: hi.span,
                        },
                        value: hi,
                        span,
                    },
                ],
                tail: Some(Box::new(clamped)),
                ty: ty.clone(),
                span,
            }),
            ty,
            span,
        });
    }

    #[inline(never)]
    fn try_check_float_format_fixed(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<TypedExpr> {
        if !self.check_arity(name, args, 2, span) {
            return Some(self.err_expr(span));
        }
        let x = self.check_expr(&args[0], None);
        let ty = self.resolve_ty(&x.ty);
        let d = self.check_expr(&args[1], Some(&Ty::Usize));
        self.expect_ty_match(
            &Ty::Usize,
            &d.ty,
            d.span,
            "`float::format_fixed` `digits` argument",
        );
        if !matches!(ty, Ty::F32 | Ty::F64 | Ty::Error) {
            self.diagnostics.push(
                self.diag(
                    E0208_INVALID_OPERATION,
                    format!(
                        "`float::format_fixed` requires `f32` or `f64`, found `{}`",
                        self.ty_str(&ty)
                    ),
                    x.span,
                )
                .with_expected("`f32` or `f64`")
                .with_actual(self.ty_str(&ty)),
            );
            return Some(self.err_expr(span));
        }
        if ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        return Some(TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op: IntrinsicOp::FloatFormatFixed,
                args: vec![x, d],
            },
            ty: Ty::String,
            span,
        });
    }

    #[inline(never)]
    fn try_check_float_method_call(
        &mut self,
        name: &str,
        method: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        match method {
            "is_nan" => return self.try_check_float_is_nan(name, args, span),
            "is_finite" => return self.try_check_float_is_finite(name, args, span),
            "ieee_eq" => return self.try_check_float_ieee_eq(name, args, span),
            "minimum" | "maximum" => {
                return self.try_check_float_minimum_maximum(name, method, args, expected, span);
            }
            "clamp" => return self.try_check_float_clamp(name, args, expected, span),
            "format_fixed" => return self.try_check_float_format_fixed(name, args, span),
            _ => {
                self.diagnostics.push(self.diag(
          E0203_UNDEFINED_SYMBOL,
          format!(
            "`float` has no operation `{method}` (available: `is_nan`, `is_finite`, `ieee_eq`, `minimum`, `maximum`, `clamp`, `format_fixed`)"
          ),
          span,
        ));
                return Some(self.err_expr(span));
            }
        }
    }

    #[inline(never)]
    fn check_ord_cmp_call(&mut self, name: &str, args: &[Expr], span: Span) -> Option<TypedExpr> {
        if !self.check_arity(name, args, 2, span) {
            return Some(self.err_expr(span));
        }
        let a = self.check_expr(&args[0], None);
        let b_exp = if a.ty != Ty::Error { Some(&a.ty) } else { None };
        let b = self.check_expr(&args[1], b_exp);
        self.expect_ty_match(&a.ty, &b.ty, b.span, "`Ord::cmp` second argument");
        let a_ty = self.resolve_ty(&a.ty);
        if matches!(a_ty, Ty::Struct(_) | Ty::Enum(_))
            && let Some(imp) = self.find_or_instantiate_impl("Ord", &a_ty)
            && let Some((_, cmp_ord_fn)) = imp.methods.iter().find(|(n, _)| n == "cmp_ord").cloned()
            && let Some(ord_eid) = self.ordering_enum_id
        {
            return Some(TypedExpr {
                kind: TypedExprKind::Call {
                    func: cmp_ord_fn,
                    args: vec![a, b],
                },
                ty: Ty::Enum(ord_eid),
                span,
            });
        }
        let cmp_i64 = self.build_cmp_expr(a, b, span);
        if let Some(ord_eid) = self.ordering_enum_id {
            let cname = format!("__ord_cmp_{}", span.start);
            let cvar = TypedExpr {
                kind: TypedExprKind::Var(cname.clone()),
                ty: Ty::I64,
                span,
            };
            let ord_ty = Ty::Enum(ord_eid);
            let less = TypedExpr {
                kind: TypedExprKind::EnumCtor {
                    enum_id: ord_eid,
                    tag: 0,
                    args: vec![],
                },
                ty: ord_ty.clone(),
                span,
            };
            let equal = TypedExpr {
                kind: TypedExprKind::EnumCtor {
                    enum_id: ord_eid,
                    tag: 1,
                    args: vec![],
                },
                ty: ord_ty.clone(),
                span,
            };
            let greater = TypedExpr {
                kind: TypedExprKind::EnumCtor {
                    enum_id: ord_eid,
                    tag: 2,
                    args: vec![],
                },
                ty: ord_ty.clone(),
                span,
            };
            let branch = TypedExpr {
                kind: TypedExprKind::If {
                    cond: Box::new(TypedExpr {
                        kind: TypedExprKind::Binary {
                            op: BinaryOp::Lt,
                            lhs: Box::new(cvar.clone()),
                            rhs: Box::new(TypedExpr {
                                kind: TypedExprKind::IntLit(0),
                                ty: Ty::I64,
                                span,
                            }),
                        },
                        ty: Ty::Bool,
                        span,
                    }),
                    then_branch: single_expr_block(less, span),
                    else_branch: Box::new(TypedExpr {
                        kind: TypedExprKind::If {
                            cond: Box::new(TypedExpr {
                                kind: TypedExprKind::Binary {
                                    op: BinaryOp::Gt,
                                    lhs: Box::new(cvar),
                                    rhs: Box::new(TypedExpr {
                                        kind: TypedExprKind::IntLit(0),
                                        ty: Ty::I64,
                                        span,
                                    }),
                                },
                                ty: Ty::Bool,
                                span,
                            }),
                            then_branch: single_expr_block(greater, span),
                            else_branch: Box::new(TypedExpr {
                                kind: TypedExprKind::Block(single_expr_block(equal, span)),
                                ty: ord_ty.clone(),
                                span,
                            }),
                        },
                        ty: ord_ty.clone(),
                        span,
                    }),
                },
                ty: ord_ty.clone(),
                span,
            };
            return Some(TypedExpr {
                kind: TypedExprKind::Block(TypedBlock {
                    stmts: vec![TypedStmt::Let {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Var(cname),
                            ty: Ty::I64,
                            span,
                        },
                        value: cmp_i64,
                        span,
                    }],
                    tail: Some(Box::new(branch)),
                    ty: ord_ty.clone(),
                    span,
                }),
                ty: ord_ty,
                span,
            });
        }
        return Some(cmp_i64);
    }

    #[inline(never)]
    fn check_ord_max_min_call(
        &mut self,
        name: &str,
        method_name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if !self.check_arity(name, args, 2, span) {
            return Some(self.err_expr(span));
        }
        let is_max = method_name == "max";
        let a = self.check_expr(&args[0], expected);
        let b_exp = if a.ty != Ty::Error && !matches!(a.ty, Ty::Var(_)) {
            Some(&a.ty)
        } else {
            expected
        };
        let b = self.check_expr(&args[1], b_exp);
        self.expect_ty_match(
            &a.ty,
            &b.ty,
            b.span,
            &format!("`Ord::{method_name}` second argument"),
        );
        let res_ty = self.resolve_ty(&a.ty);
        if res_ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        if !self.require_trait(&res_ty, "Ord", span, &format!("`Ord::{method_name}`")) {
            return Some(self.err_expr(span));
        }
        let tmp_id = self.fresh_ord_tmp_id();
        let a_name = format!("__ord_a_{tmp_id}");
        let b_name = format!("__ord_b_{tmp_id}");
        let va = TypedExpr {
            kind: TypedExprKind::Var(a_name.clone()),
            ty: res_ty.clone(),
            span,
        };
        let vb = TypedExpr {
            kind: TypedExprKind::Var(b_name.clone()),
            ty: res_ty.clone(),
            span,
        };
        let cmp_expr = self.build_cmp_expr(va.clone(), vb.clone(), span);
        let cond = TypedExpr {
            kind: TypedExprKind::Binary {
                op: if is_max { BinaryOp::Ge } else { BinaryOp::Le },
                lhs: Box::new(cmp_expr),
                rhs: Box::new(TypedExpr {
                    kind: TypedExprKind::IntLit(0),
                    ty: Ty::I64,
                    span,
                }),
            },
            ty: Ty::Bool,
            span,
        };
        let choose = TypedExpr {
            kind: TypedExprKind::If {
                cond: Box::new(cond),
                then_branch: TypedBlock {
                    stmts: vec![],
                    tail: Some(Box::new(va)),
                    ty: res_ty.clone(),
                    span,
                },
                else_branch: Box::new(TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![],
                        tail: Some(Box::new(vb)),
                        ty: res_ty.clone(),
                        span,
                    }),
                    ty: res_ty.clone(),
                    span,
                }),
            },
            ty: res_ty.clone(),
            span,
        };
        return Some(TypedExpr {
            kind: TypedExprKind::Block(TypedBlock {
                stmts: vec![
                    TypedStmt::Let {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Var(a_name),
                            ty: res_ty.clone(),
                            span: a.span,
                        },
                        value: a,
                        span,
                    },
                    TypedStmt::Let {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Var(b_name),
                            ty: res_ty.clone(),
                            span: b.span,
                        },
                        value: b,
                        span,
                    },
                ],
                tail: Some(Box::new(choose)),
                ty: res_ty.clone(),
                span,
            }),
            ty: res_ty,
            span,
        });
    }

    #[inline(never)]
    fn check_ord_clamp_call(
        &mut self,
        name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if !self.check_arity(name, args, 3, span) {
            return Some(self.err_expr(span));
        }
        let x = self.check_expr(&args[0], expected);
        let bound_exp = if x.ty != Ty::Error && !matches!(x.ty, Ty::Var(_)) {
            Some(&x.ty)
        } else {
            expected
        };
        let lo = self.check_expr(&args[1], bound_exp);
        self.expect_ty_match(&x.ty, &lo.ty, lo.span, "`Ord::clamp` lower bound");
        let hi = self.check_expr(&args[2], bound_exp);
        self.expect_ty_match(&x.ty, &hi.ty, hi.span, "`Ord::clamp` upper bound");
        let res_ty = self.resolve_ty(&x.ty);
        if res_ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        if !self.require_trait(&res_ty, "Ord", span, "`Ord::clamp`") {
            return Some(self.err_expr(span));
        }
        let tmp_id = self.fresh_ord_tmp_id();
        let x_name = format!("__ord_x_{tmp_id}");
        let lo_name = format!("__ord_lo_{tmp_id}");
        let hi_name = format!("__ord_hi_{tmp_id}");
        let vx = TypedExpr {
            kind: TypedExprKind::Var(x_name.clone()),
            ty: res_ty.clone(),
            span,
        };
        let vlo = TypedExpr {
            kind: TypedExprKind::Var(lo_name.clone()),
            ty: res_ty.clone(),
            span,
        };
        let vhi = TypedExpr {
            kind: TypedExprKind::Var(hi_name.clone()),
            ty: res_ty.clone(),
            span,
        };
        let cmp_lo = self.build_cmp_expr(vx.clone(), vlo.clone(), span);
        let cond_lo = TypedExpr {
            kind: TypedExprKind::Binary {
                op: BinaryOp::Lt,
                lhs: Box::new(cmp_lo),
                rhs: Box::new(TypedExpr {
                    kind: TypedExprKind::IntLit(0),
                    ty: Ty::I64,
                    span,
                }),
            },
            ty: Ty::Bool,
            span,
        };
        let cmp_hi = self.build_cmp_expr(vx.clone(), vhi.clone(), span);
        let cond_hi = TypedExpr {
            kind: TypedExprKind::Binary {
                op: BinaryOp::Gt,
                lhs: Box::new(cmp_hi),
                rhs: Box::new(TypedExpr {
                    kind: TypedExprKind::IntLit(0),
                    ty: Ty::I64,
                    span,
                }),
            },
            ty: Ty::Bool,
            span,
        };
        let hi_branch = TypedExpr {
            kind: TypedExprKind::If {
                cond: Box::new(cond_hi),
                then_branch: TypedBlock {
                    stmts: vec![],
                    tail: Some(Box::new(vhi)),
                    ty: res_ty.clone(),
                    span,
                },
                else_branch: Box::new(TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![],
                        tail: Some(Box::new(vx)),
                        ty: res_ty.clone(),
                        span,
                    }),
                    ty: res_ty.clone(),
                    span,
                }),
            },
            ty: res_ty.clone(),
            span,
        };
        let choose = TypedExpr {
            kind: TypedExprKind::If {
                cond: Box::new(cond_lo),
                then_branch: TypedBlock {
                    stmts: vec![],
                    tail: Some(Box::new(vlo)),
                    ty: res_ty.clone(),
                    span,
                },
                else_branch: Box::new(TypedExpr {
                    kind: TypedExprKind::Block(TypedBlock {
                        stmts: vec![],
                        tail: Some(Box::new(hi_branch)),
                        ty: res_ty.clone(),
                        span,
                    }),
                    ty: res_ty.clone(),
                    span,
                }),
            },
            ty: res_ty.clone(),
            span,
        };
        return Some(TypedExpr {
            kind: TypedExprKind::Block(TypedBlock {
                stmts: vec![
                    TypedStmt::Let {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Var(x_name),
                            ty: res_ty.clone(),
                            span: x.span,
                        },
                        value: x,
                        span,
                    },
                    TypedStmt::Let {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Var(lo_name),
                            ty: res_ty.clone(),
                            span: lo.span,
                        },
                        value: lo,
                        span,
                    },
                    TypedStmt::Let {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Var(hi_name),
                            ty: res_ty.clone(),
                            span: hi.span,
                        },
                        value: hi,
                        span,
                    },
                ],
                tail: Some(Box::new(choose)),
                ty: res_ty.clone(),
                span,
            }),
            ty: res_ty,
            span,
        });
    }

    /// Collects in-scope variable and function candidates matching the expected type of a `?hole`.
    pub(crate) fn collect_hole_suggestions(&self, expected: Option<&Ty>) -> Vec<String> {
        let mut out = Vec::new();
        let Some(exp) = expected else {
            return out;
        };
        if *exp == Ty::Error || *exp == Ty::Unknown {
            return out;
        }

        // 1. Matching local variables in scope
        let mut seen_vars = HashSet::new();
        for scope in self.scopes.iter().rev() {
            let mut keys: Vec<_> = scope.keys().collect();
            keys.sort();
            for k in keys {
                if seen_vars.insert(k.clone()) && &scope[k] == exp {
                    out.push(format!("{k}: {}", self.ty_str(&scope[k])));
                }
            }
        }

        // 2. Matching in-scope top-level functions (excluding internal `__derive_*`/`__impl_*`/`__gob_test_*`)
        let mut fn_items: Vec<_> = self.fn_overloads.iter().collect();
        fn_items.sort_by_key(|(name, _)| *name);
        for (fname, fids) in fn_items {
            if fname.starts_with("__") {
                continue;
            }
            for &fid in fids {
                let sig = &self.fn_sigs[fid.0];
                if &sig.ret == exp {
                    let params: Vec<String> = sig
                        .params
                        .iter()
                        .map(|(pn, pt)| format!("{pn}: {}", self.ty_str(pt)))
                        .collect();
                    out.push(format!(
                        "{fname}({}) -> {}",
                        params.join(", "),
                        self.ty_str(&sig.ret)
                    ));
                }
            }
        }

        out
    }

    /// Helper to build a negated `UnaryOp::Not` expression.
    pub(crate) fn negate_bool(&self, expr: TypedExpr, span: Span) -> TypedExpr {
        TypedExpr {
            kind: TypedExprKind::Unary {
                op: UnaryOp::Not,
                operand: Box::new(expr),
            },
            ty: Ty::Bool,
            span,
        }
    }
}

#[allow(dead_code)]
pub(crate) fn substitute_ty(ty: &Ty, map: &std::collections::HashMap<String, Ty>) -> Ty {
    match ty {
        Ty::TypeParam(name) => map.get(name).cloned().unwrap_or_else(|| ty.clone()),
        Ty::Tuple(ts) => Ty::Tuple(ts.iter().map(|t| substitute_ty(t, map)).collect()),
        Ty::Array(t, n) => Ty::Array(Box::new(substitute_ty(t, map)), *n),
        Ty::Vec(t) => Ty::Vec(Box::new(substitute_ty(t, map))),
        Ty::Slice(t) => Ty::Slice(Box::new(substitute_ty(t, map))),
        Ty::Deque(t) => Ty::Deque(Box::new(substitute_ty(t, map))),
        Ty::Map(k, v) => Ty::Map(
            Box::new(substitute_ty(k, map)),
            Box::new(substitute_ty(v, map)),
        ),
        Ty::Set(t) => Ty::Set(Box::new(substitute_ty(t, map))),
        Ty::SortedMap(k, v) => Ty::SortedMap(
            Box::new(substitute_ty(k, map)),
            Box::new(substitute_ty(v, map)),
        ),
        Ty::Heap(t) => Ty::Heap(Box::new(substitute_ty(t, map))),
        Ty::Arena(t) => Ty::Arena(Box::new(substitute_ty(t, map))),
        Ty::Id(t) => Ty::Id(Box::new(substitute_ty(t, map))),
        Ty::Grid(t) => Ty::Grid(Box::new(substitute_ty(t, map))),
        Ty::SoaVec(t) => Ty::SoaVec(Box::new(substitute_ty(t, map))),
        Ty::NonEmpty(t) => Ty::NonEmpty(Box::new(substitute_ty(t, map))),
        Ty::Range(t) => Ty::Range(Box::new(substitute_ty(t, map))),
        Ty::RangeFrom(t) => Ty::RangeFrom(Box::new(substitute_ty(t, map))),
        Ty::Option(t) => Ty::Option(Box::new(substitute_ty(t, map))),
        Ty::Result(ok, err) => Ty::Result(
            Box::new(substitute_ty(ok, map)),
            Box::new(substitute_ty(err, map)),
        ),
        Ty::Step(t) => Ty::Step(Box::new(substitute_ty(t, map))),
        Ty::Fn {
            params,
            ret,
            effects,
        } => Ty::Fn {
            params: params.iter().map(|p| substitute_ty(p, map)).collect(),
            ret: Box::new(substitute_ty(ret, map)),
            effects: effects.clone(),
        },
        Ty::Closure(c) => Ty::Closure(Box::new(crate::types::ClosureTy {
            id: c.id,
            env_ty_id: c.env_ty_id,
            fn_id: c.fn_id,
            params: c.params.iter().map(|p| substitute_ty(p, map)).collect(),
            ret: substitute_ty(&c.ret, map),
            effects: c.effects.clone(),
        })),
        Ty::FusedRecipe(r) => Ty::FusedRecipe(Box::new(crate::types::RecipeMeta {
            id: r.id,
            elem_ty: substitute_ty(&r.elem_ty, map),
            boundedness: r.boundedness,
            delayed_effects: r.delayed_effects.clone(),
        })),
        other => other.clone(),
    }
}

fn single_expr_block(expr: TypedExpr, span: Span) -> TypedBlock {
    let ty = expr.ty.clone();
    TypedBlock {
        stmts: vec![],
        tail: Some(Box::new(expr)),
        ty,
        span,
    }
}

fn intrinsic1(op: IntrinsicOp, arg: TypedExpr, ty: Ty, span: Span) -> TypedExpr {
    TypedExpr {
        kind: TypedExprKind::IntrinsicCall {
            op,
            args: vec![arg],
        },
        ty,
        span,
    }
}
