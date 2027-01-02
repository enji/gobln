use std::collections::{HashMap, HashSet};

use gobln_syntax::ast::{
    BinaryOp, Block, ConstDecl, ConvKind, EffectAliasDecl, EnumDecl, Expr, ExprKind, FnDecl,
    InterpPart, Item, Lambda, Pattern, PatternKind, PrimType, Program, Stmt, TestDecl, TypeDecl,
    TypeExpr, TypeExprKind, UnaryOp, UseDecl, UseItem, UseKind,
};
use gobln_syntax::diagnostic::{
    Diagnostic, E0106_INVALID_GUARD_CONTEXT, E0109_FORBIDDEN_CONSTRUCT,
    E0111_NON_CANONICAL_UNIT_PARAM, E0202_TYPE_MISMATCH, E0203_UNDEFINED_SYMBOL,
    E0204_DUPLICATE_DEFINITION, E0205_NON_EXHAUSTIVE_MATCH, E0206_ARITY_MISMATCH,
    E0207_INVALID_FIELD, E0208_INVALID_OPERATION, E0209_INVALID_CONVERSION,
    E0303_UNSATISFIED_TRAIT_BOUND, E0501_TYPED_HOLE,
};
use gobln_syntax::stdlib::{
    has_library_override_package, is_bundled_root, load_prelude_source, load_stdlib_module_source,
    resolve_std_module_prefix, stdlib_display_path_for_module, stdlib_module_path_for_file,
};
use gobln_syntax::{LineIndex, Span, parse_stdlib_source};

use crate::effects::{FailedCaptureScope, STANDARD_HOST_EFFECTS};
use crate::typed_ast::{
    IntrinsicOp, TypedBlock, TypedExpr, TypedExprKind, TypedFn, TypedInterpPart, TypedLambda,
    TypedMatchArm, TypedPattern, TypedPatternKind, TypedProgram, TypedStmt, TypedTest,
    TypedTraversal,
};
use crate::types::{
    EffectDef, EffectId, EnumDef, EnumId, ExternFnDef, ExternFnId, FnId, FnSig, StructDef,
    TraitDef, TraitId, TraitImpl, Ty, TypeId, VariantDef,
};

pub fn check_program(
    file: &str,
    source: &str,
    program: &Program,
) -> Result<TypedProgram, Vec<Diagnostic>> {
    let line_index = LineIndex::new(source);
    let mut checker = TypeChecker::new(file, source, &line_index);
    let typed = checker.check(program);
    if checker.diagnostics.is_empty() {
        Ok(typed)
    } else {
        Err(checker.diagnostics)
    }
}

pub(crate) struct TypeChecker<'a> {
    pub(crate) file: &'a str,
    pub(crate) source: &'a str,
    pub(crate) line_index: &'a LineIndex,
    pub(crate) structs: Vec<StructDef>,
    pub(crate) struct_defaults: Vec<Vec<Option<TypedExpr>>>,
    pub(crate) enums: Vec<EnumDef>,
    pub(crate) effects: Vec<EffectDef>,
    pub(crate) effect_names: HashMap<String, EffectId>,
    pub(crate) effect_aliases: HashMap<String, EffectAliasDecl>,
    pub(crate) expanded_effect_aliases: HashMap<String, Vec<String>>,
    pub(crate) extern_fns: Vec<ExternFnDef>,
    pub(crate) extern_fn_names: HashMap<String, ExternFnId>,
    pub(crate) fn_sigs: Vec<FnSig>,
    pub(crate) type_names: HashMap<String, TypeSymbol>,
    /// Overload sets keyed by user-facing function name, distinguished by first parameter type.
    pub(crate) fn_overloads: HashMap<String, Vec<FnId>>,
    /// Type-qualified disambiguation table: `(TypeName, fn_name) -> FnId` (e.g. `Vec3.scale`, `BitSet.new`).
    pub(crate) qualified_type_fns: HashMap<(String, String), FnId>,
    /// Type-qualified generic disambiguation table: `(TypeName, fn_name) -> (mod_path, FnDecl)` (e.g. `PriorityQueue.new`).
    pub(crate) qualified_generic_type_fns: HashMap<(String, String), (String, FnDecl)>,
    /// Maps base nominal type/enum name (e.g. `"Vec3"`, `"Pair"`) to its defining external module path (e.g. `"math.vec3"`).
    pub(crate) type_defining_module: HashMap<String, String>,
    /// Maps concrete `TypeId` -> defining canonical module path (disambiguates sibling inline modules with same type name).
    pub(crate) struct_defining_module: HashMap<TypeId, String>,
    /// Maps concrete `EnumId` -> defining canonical module path (disambiguates sibling inline modules with same enum name).
    pub(crate) enum_defining_module: HashMap<EnumId, String>,
    /// Canonical root module path derived from `self.file` (e.g. `"app"`, `"pkg.app"`, or `"std.foo"`).
    pub(crate) root_module_name: String,
    /// Canonical paths of all discovered inline child modules (e.g. `"app.helper"`, `"app.outer.inner"`).
    pub(crate) inline_modules: HashSet<String>,
    /// Parent hierarchy for inline child modules: `child_canon_mod -> parent_canon_mod`.
    pub(crate) inline_mod_parents: HashMap<String, String>,
    /// Lexically scoped inline module prefixes: `(scope_mod, rel_prefix) -> target_canon_mod`.
    pub(crate) inline_mod_prefixes: HashMap<(String, String), String>,
    /// Lexically scoped module aliases inside inline modules: `(scope_mod, alias) -> target_canon_mod`.
    pub(crate) inline_mod_aliases: HashMap<(String, String), String>,
    /// Lexically scoped type aliases inside inline modules: `(scope_mod, alias) -> target_type_name`.
    pub(crate) inline_type_aliases: HashMap<(String, String), String>,
    /// Non-generic types/enums declared inside inline child modules: `(canon_mod, name) -> TypeSymbol`.
    pub(crate) inline_mod_types: HashMap<(String, String), TypeSymbol>,
    /// Generic types declared inside inline child modules: `(canon_mod, name) -> TypeDecl`.
    pub(crate) inline_mod_generic_types: HashMap<(String, String), TypeDecl>,
    /// Generic enums declared inside inline child modules: `(canon_mod, name) -> EnumDecl`.
    pub(crate) inline_mod_generic_enums: HashMap<(String, String), EnumDecl>,
    /// Constants declared inside inline child modules: `(canon_mod, name) -> TypedExpr`.
    pub(crate) inline_mod_consts: HashMap<(String, String), TypedExpr>,
    /// Public non-generic functions per external user module: `mod_path -> fn_name -> Vec<FnId>`.
    pub(crate) module_pub_fns: HashMap<String, HashMap<String, Vec<FnId>>>,
    /// All (public + private) non-generic functions per external user module (visible while checking that module's own bodies).
    pub(crate) module_all_fns: HashMap<String, HashMap<String, Vec<FnId>>>,
    /// Public generic functions per external user module: `mod_path -> fn_name -> Vec<FnDecl>`.
    pub(crate) module_pub_generic_fns: HashMap<String, HashMap<String, Vec<FnDecl>>>,
    /// All generic functions per external user module.
    pub(crate) module_all_generic_fns: HashMap<String, HashMap<String, Vec<FnDecl>>>,
    /// Module-qualified public function lookup: `(mod_path_or_short, fn_name) -> Vec<FnId>`.
    pub(crate) qualified_module_fns: HashMap<(String, String), Vec<FnId>>,
    /// Module-qualified public generic function lookup: `(mod_path_or_short, fn_name) -> (owner_mod_path, Vec<FnDecl>)`.
    pub(crate) qualified_module_generic_fns: HashMap<(String, String), (String, Vec<FnDecl>)>,
    /// Known loaded module prefixes mapped to their canonical module path (e.g. `"a.b" -> "a.b"`, `"b" -> "a.b"`).
    pub(crate) loaded_module_prefixes: HashMap<String, String>,
    /// Module aliases introduced via `use a.b as c;` or `use std.math as m;`.
    pub(crate) module_aliases: HashMap<String, String>,
    /// `builtin fn` names declared in loaded `std.*` modules: `mod_path -> Set<fn_name>`.
    pub(crate) std_module_builtins: HashMap<String, HashSet<String>>,
    /// Per-module transitive `use std.*` imports (isolated from the root file's lexical scope).
    pub(crate) module_imports: HashMap<String, ModuleImportScope>,
    /// Owner module path for selectively imported generic functions in `generic_fn_decls`.
    pub(crate) generic_fn_owners: HashMap<String, String>,
    /// Lexical/imported top-level constants (`const PI: f64 = ...;`).
    pub(crate) module_consts: HashMap<String, TypedExpr>,
    /// Per-module top-level constants visible inside that module's own function bodies.
    pub(crate) module_all_consts: HashMap<String, HashMap<String, TypedExpr>>,
    /// Qualified public constants: `(ModuleOrAlias, const_name) -> TypedExpr` (e.g. `Math.PI`, `math.PI`).
    pub(crate) qualified_consts: HashMap<(String, String), TypedExpr>,
    /// Module path currently being type-checked (`None` for the root file being compiled).
    pub(crate) current_checking_module: Option<String>,
    /// Unqualified enum variants brought into scope by selective imports (e.g. `Class` -> `("Attr", "Class")`).
    pub(crate) imported_enum_variants: HashMap<String, (String, String)>,
    /// HTML DSL element builder functions imported from `std.html` (`div`, `h2`, `text`, ...).
    pub(crate) html_imported: HashSet<String>,
    /// Whether `std.math` has been loaded via `use` (enabling `math::<builtin>` / `std::math::<builtin>`).
    pub(crate) math_loaded: bool,
    /// Canonical `std::...` modules lazily loaded for `use`-free direct qualified references (Option B).
    /// Never exposes short leaf module names, unqualified items, or sibling symbols into user scope.
    pub(crate) implicit_std_modules: HashSet<String>,
    /// Spans already diagnosed as unknown `std::` module during pre-scan (prevents duplicate errors).
    pub(crate) missing_std_spans: HashSet<Span>,
    /// Math `builtin fn` names selectively imported into unqualified lexical scope from `std.math`.
    pub(crate) math_imported: HashSet<String>,
    /// String `builtin fn` names selectively imported into unqualified lexical scope from `std.string`.
    pub(crate) string_imported: HashSet<String>,
    pub(crate) bigint_imported: HashSet<String>,
    pub(crate) regex_imported: HashSet<String>,
    pub(crate) sqlite_imported: HashSet<String>,
    pub(crate) postgres_imported: HashSet<String>,
    pub(crate) hob_imported: HashSet<String>,
    /// Cached `EnumId` of prelude `enum Ordering { Less, Equal, Greater }`.
    pub(crate) ordering_enum_id: Option<EnumId>,
    /// Type aliases introduced via `use std.collections.map.Map as Dict;`.
    pub(crate) type_aliases: HashMap<String, String>,
    pub(crate) traits: Vec<TraitDef>,
    pub(crate) trait_names: HashMap<String, TraitId>,
    pub(crate) trait_impls: Vec<TraitImpl>,
    pub(crate) generic_trait_impls:
        HashMap<(String, String), crate::custom_impl::GenericImplTemplate>,
    pub(crate) custom_impl_pending: Vec<crate::custom_impl::PendingCustomImpl>,
    pub(crate) generated_fns: Vec<TypedFn>,
    pub(crate) generic_fn_decls: HashMap<String, FnDecl>,
    pub(crate) generic_instances: HashMap<(String, Vec<Ty>), FnId>,
    pub(crate) generic_type_decls: HashMap<String, TypeDecl>,
    pub(crate) generic_enum_decls: HashMap<String, EnumDecl>,
    pub(crate) generic_struct_instances: HashMap<(String, Vec<Ty>), TypeId>,
    pub(crate) generic_enum_instances: HashMap<(String, Vec<Ty>), EnumId>,
    pub(crate) current_self_ty: Option<Ty>,
    pub(crate) current_type_params: HashMap<String, Ty>,
    pub(crate) current_type_param_bounds: HashMap<String, Vec<String>>,
    pub(crate) scopes: Vec<HashMap<String, Ty>>,
    /// Lexical scopes for non-capturing local `fn` items declared inside blocks.
    pub(crate) local_fn_scopes: Vec<HashMap<String, FnId>>,
    /// Snapshot of enclosing local value bindings while checking a local `fn` body
    /// so references emit a clear non-capturing diagnostic (`E0208_INVALID_OPERATION`).
    pub(crate) local_fn_outer_vars: HashSet<String>,
    /// Internal name of the enclosing function/test being checked (used for mangling local `fn`s).
    pub(crate) current_enclosing_fn_label: String,
    pub(crate) current_effects: HashSet<String>,
    pub(crate) failed_effect_tys: HashMap<String, Ty>,
    pub(crate) failed_capture_stack: Vec<FailedCaptureScope>,
    pub(crate) in_pure_contract: bool,
    pub(crate) ast_path: Vec<String>,
    pub(crate) in_guard_block: bool,
    pub(crate) next_ord_tmp_id: usize,
    pub(crate) return_scopes: Vec<ReturnScope>,
    pub(crate) ty_vars: Vec<crate::infer::TyVarEntry>,
    pub(crate) diagnostics: Vec<Diagnostic>,
    // Tier 1 non-escaping capturing lambda & HOF specialization state.
    pub(crate) next_closure_id: u32,
    pub(crate) next_recipe_id: u32,
    pub(crate) recipe_binding_scopes: Vec<HashMap<String, RecipeBinding>>,
    pub(crate) hof_fn_decls: HashMap<FnId, (Option<String>, FnDecl)>,
    pub(crate) closure_spec_cache: HashMap<crate::closure::ClosureSpecKey, FnId>,
    pub(crate) closure_spec_stack: Vec<FnId>,
    pub(crate) closure_spec_count: usize,
    pub(crate) used_effects_stack: Vec<HashSet<String>>,
    pub(crate) checking_hof_template: bool,
    pub(crate) fn_ref_alias_scopes: Vec<HashMap<String, FnId>>,
}

#[derive(Debug, Clone)]
pub(crate) struct RecipeBinding {
    pub(crate) meta: crate::types::RecipeMeta,
    pub(crate) decl_return_depth: usize,
    pub(crate) consumed: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum ReturnScope {
    Const,
    Fn(Ty),
    Closure(Option<Ty>),
    HandleBody,
    HandleArm,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ModuleImportScope {
    /// Selectively imported symbol -> defining canonical module path.
    pub(crate) imported_symbols: HashMap<String, String>,
    /// Modules imported via `use std.<mod>;` inside this module.
    pub(crate) imported_modules: HashSet<String>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum TypeSymbol {
    Struct(TypeId),
    Enum(EnumId),
}

const RESERVED_TYPES: &[&str] = &[
    "Option",
    "Result",
    "Step",
    "Array",
    "Vec",
    "Slice",
    "Deque",
    "Map",
    "Set",
    "SortedMap",
    "Heap",
    "Arena",
    "Id",
    "Grid",
    "SoaVec",
    "NonEmpty",
    "Range",
    "RangeFrom",
    "RawPtr",
    "OutBuf",
    "ManagedPtr",
    "BigInt",
    "Regex",
];

impl<'a> TypeChecker<'a> {
    fn new(file: &'a str, source: &'a str, line_index: &'a LineIndex) -> Self {
        let root_module_name = derive_root_module_name(file);
        Self {
            file,
            source,
            line_index,
            structs: Vec::new(),
            struct_defaults: Vec::new(),
            enums: Vec::new(),
            effects: Vec::new(),
            effect_names: HashMap::new(),
            effect_aliases: HashMap::new(),
            expanded_effect_aliases: HashMap::new(),
            extern_fns: Vec::new(),
            extern_fn_names: HashMap::new(),
            fn_sigs: Vec::new(),
            type_names: HashMap::new(),
            fn_overloads: HashMap::new(),
            qualified_type_fns: HashMap::new(),
            qualified_generic_type_fns: HashMap::new(),
            type_defining_module: HashMap::new(),
            struct_defining_module: HashMap::new(),
            enum_defining_module: HashMap::new(),
            root_module_name,
            inline_modules: HashSet::new(),
            inline_mod_parents: HashMap::new(),
            inline_mod_prefixes: HashMap::new(),
            inline_mod_aliases: HashMap::new(),
            inline_type_aliases: HashMap::new(),
            inline_mod_types: HashMap::new(),
            inline_mod_generic_types: HashMap::new(),
            inline_mod_generic_enums: HashMap::new(),
            inline_mod_consts: HashMap::new(),
            module_pub_fns: HashMap::new(),
            module_all_fns: HashMap::new(),
            module_pub_generic_fns: HashMap::new(),
            module_all_generic_fns: HashMap::new(),
            qualified_module_fns: HashMap::new(),
            qualified_module_generic_fns: HashMap::new(),
            loaded_module_prefixes: HashMap::new(),
            module_aliases: HashMap::new(),
            std_module_builtins: HashMap::new(),
            module_imports: HashMap::new(),
            generic_fn_owners: HashMap::new(),
            module_consts: HashMap::new(),
            module_all_consts: HashMap::new(),
            qualified_consts: HashMap::new(),
            current_checking_module: None,
            imported_enum_variants: HashMap::new(),
            html_imported: HashSet::new(),
            math_loaded: false,
            implicit_std_modules: HashSet::new(),
            missing_std_spans: HashSet::new(),
            math_imported: HashSet::new(),
            string_imported: HashSet::new(),
            bigint_imported: HashSet::new(),
            regex_imported: HashSet::new(),
            sqlite_imported: HashSet::new(),
            postgres_imported: HashSet::new(),
            hob_imported: HashSet::new(),
            ordering_enum_id: None,
            type_aliases: HashMap::new(),
            traits: Vec::new(),
            trait_names: HashMap::new(),
            trait_impls: Vec::new(),
            generic_trait_impls: HashMap::new(),
            custom_impl_pending: Vec::new(),
            generated_fns: Vec::new(),
            generic_fn_decls: HashMap::new(),
            generic_instances: HashMap::new(),
            generic_type_decls: HashMap::new(),
            generic_enum_decls: HashMap::new(),
            generic_struct_instances: HashMap::new(),
            generic_enum_instances: HashMap::new(),
            current_self_ty: None,
            current_type_params: HashMap::new(),
            current_type_param_bounds: HashMap::new(),
            scopes: Vec::new(),
            local_fn_scopes: Vec::new(),
            local_fn_outer_vars: HashSet::new(),
            current_enclosing_fn_label: "mod".to_string(),
            current_effects: HashSet::new(),
            failed_effect_tys: HashMap::new(),
            failed_capture_stack: Vec::new(),
            in_pure_contract: false,
            ast_path: vec!["module".to_string()],
            in_guard_block: false,
            next_ord_tmp_id: 0,
            return_scopes: Vec::new(),
            ty_vars: Vec::new(),
            diagnostics: Vec::new(),
            next_closure_id: 0,
            next_recipe_id: 0,
            recipe_binding_scopes: Vec::new(),
            hof_fn_decls: HashMap::new(),
            closure_spec_cache: HashMap::new(),
            closure_spec_stack: Vec::new(),
            closure_spec_count: 0,
            used_effects_stack: Vec::new(),
            checking_hof_template: false,
            fn_ref_alias_scopes: Vec::new(),
        }
    }

    pub(crate) fn fresh_ord_tmp_id(&mut self) -> usize {
        let id = self.next_ord_tmp_id;
        self.next_ord_tmp_id += 1;
        id
    }

    pub(crate) fn has_lexical_fn_for_call(&self, name: &str) -> bool {
        if self.lookup_local_fn(name).is_some() {
            return true;
        }
        if let Some(ref cur_mod) = self.current_checking_module {
            for anc in self.scope_ancestors(cur_mod) {
                if self
                    .module_all_fns
                    .get(&anc)
                    .is_some_and(|m| m.contains_key(name))
                    || self
                        .module_all_generic_fns
                        .get(&anc)
                        .is_some_and(|m| m.contains_key(name))
                {
                    return true;
                }
                if let Some(src_mod) = self
                    .module_imports
                    .get(&anc)
                    .and_then(|s| s.imported_symbols.get(name))
                    && (self
                        .module_pub_fns
                        .get(src_mod)
                        .is_some_and(|m| m.contains_key(name))
                        || self
                            .module_pub_generic_fns
                            .get(src_mod)
                            .is_some_and(|m| m.contains_key(name)))
                {
                    return true;
                }
            }
        }
        self.fn_overloads.contains_key(name) || self.generic_fn_decls.contains_key(name)
    }

    pub(crate) fn current_path(&self) -> String {
        self.ast_path.join("/")
    }

    pub(crate) fn diag(&self, code: &str, msg: impl Into<String>, span: Span) -> Diagnostic {
        Diagnostic::new(
            code,
            msg,
            self.file,
            span,
            self.line_index,
            self.current_path(),
        )
    }

    pub(crate) fn ty_str(&self, ty: &Ty) -> String {
        ty.display(&self.structs, &self.enums)
    }

    pub(crate) fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
        self.fn_ref_alias_scopes.push(HashMap::new());
        self.recipe_binding_scopes.push(HashMap::new());
    }

    pub(crate) fn pop_scope(&mut self) {
        self.scopes.pop();
        self.fn_ref_alias_scopes.pop();
        self.recipe_binding_scopes.pop();
    }

    pub(crate) fn define_recipe_binding(&mut self, name: String, meta: crate::types::RecipeMeta) {
        let decl_return_depth = self.return_scopes.len();
        if let Some(scope) = self.recipe_binding_scopes.last_mut() {
            scope.insert(
                name,
                RecipeBinding {
                    meta,
                    decl_return_depth,
                    consumed: false,
                },
            );
        }
    }

    pub(crate) fn lookup_recipe_binding(&self, name: &str) -> Option<&RecipeBinding> {
        for scope in self.recipe_binding_scopes.iter().rev() {
            if let Some(rb) = scope.get(name) {
                return Some(rb);
            }
        }
        None
    }

    pub(crate) fn consume_recipe_binding(
        &mut self,
        name: &str,
        span: Span,
    ) -> Option<crate::types::RecipeMeta> {
        let cur_scopes_len = self.return_scopes.len();
        let mut err: Option<(String, &'static str)> = None;
        let mut found: Option<crate::types::RecipeMeta> = None;
        for scope in self.recipe_binding_scopes.iter_mut().rev() {
            if let Some(rb) = scope.get_mut(name) {
                if rb.consumed {
                    err = Some((
                        format!("fused recipe `{name}` has already been consumed"),
                        "Fused recipe bindings are single-use. Materialize with `.collect()` to reuse the elements.",
                    ));
                } else if cur_scopes_len > rb.decl_return_depth {
                    let crossed = &self.return_scopes[rb.decl_return_depth..];
                    if crossed
                        .iter()
                        .any(|s| matches!(s, ReturnScope::HandleBody | ReturnScope::HandleArm))
                    {
                        err = Some((
                            format!("fused recipe `{name}` cannot cross a `handle` boundary"),
                            "Declare and consume the fused recipe on the same side of `handle`, or materialize with `.collect()`.",
                        ));
                    } else if crossed.iter().any(|s| matches!(s, ReturnScope::Closure(_))) {
                        err = Some((
                            format!(
                                "fused recipe `{name}` cannot be consumed inside a loop callback or lambda"
                            ),
                            "Consume the recipe directly in the scope where it is bound, or materialize with `.collect()`.",
                        ));
                    }
                }
                rb.consumed = true;
                found = Some(rb.meta.clone());
                break;
            }
        }
        if let Some((msg, hint)) = err {
            self.diagnostics.push(
                self.diag(E0208_INVALID_OPERATION, msg, span)
                    .with_hint(hint),
            );
        }
        found
    }

    pub(crate) fn make_recipe_ty(
        &mut self,
        elem_ty: Ty,
        boundedness: crate::types::RecipeBoundedness,
        delayed_effects: Vec<String>,
    ) -> Ty {
        let id = self.next_recipe_id;
        self.next_recipe_id += 1;
        Ty::FusedRecipe(Box::new(crate::types::RecipeMeta {
            id,
            elem_ty,
            boundedness,
            delayed_effects,
        }))
    }

    pub(crate) fn adapter_result_ty(
        &mut self,
        src_ty: &Ty,
        out_ty: &Ty,
        override_bound: Option<crate::types::RecipeBoundedness>,
        extra_effects: Vec<String>,
    ) -> (Ty, bool) {
        if let Ty::FusedRecipe(r) = src_ty {
            let mut effs = r.delayed_effects.clone();
            for e in extra_effects {
                if !effs.contains(&e) {
                    effs.push(e);
                }
            }
            effs.sort();
            let b = override_bound.unwrap_or(r.boundedness);
            return (self.make_recipe_ty(out_ty.clone(), b, effs), true);
        }
        if matches!(src_ty, Ty::RangeFrom(_)) {
            (Ty::RangeFrom(Box::new(out_ty.clone())), true)
        } else {
            (Ty::Vec(Box::new(out_ty.clone())), false)
        }
    }

    pub(crate) fn define_var(&mut self, name: String, ty: Ty) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, ty);
        }
    }

    pub(crate) fn lookup_var(&self, name: &str) -> Option<Ty> {
        for scope in self.scopes.iter().rev() {
            if let Some(ty) = scope.get(name) {
                return Some(self.resolve_ty(ty));
            }
        }
        None
    }

    pub(crate) fn lookup_const_in_scope(&self, name: &str) -> Option<&TypedExpr> {
        if let Some(ref cur_mod) = self.current_checking_module
            && let Some(c_expr) = self.scope_ancestors(cur_mod).into_iter().find_map(|anc| {
                self.module_all_consts
                    .get(&anc)
                    .and_then(|m| m.get(name))
                    .or_else(|| {
                        self.module_imports
                            .get(&anc)
                            .and_then(|scope| scope.imported_symbols.get(name))
                            .and_then(|src_mod| self.module_all_consts.get(src_mod))
                            .and_then(|m| m.get(name))
                    })
            })
        {
            return Some(c_expr);
        }
        self.module_consts.get(name)
    }

    fn is_builtin_type_name(name: &str) -> bool {
        matches!(
            name,
            "i32"
                | "i64"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "usize"
                | "f32"
                | "f64"
                | "bool"
                | "char"
                | "String"
                | "Option"
                | "Result"
                | "Step"
                | "Vec"
                | "Slice"
                | "Array"
                | "Map"
                | "Set"
                | "Deque"
                | "SortedMap"
                | "Heap"
                | "Grid"
                | "SoaVec"
                | "NonEmpty"
                | "Arena"
                | "Id"
                | "BitSet"
                | "PriorityQueue"
                | "BigInt"
                | "Regex"
                | "Hasher"
        )
    }

    fn is_prelude_variant_name(name: &str) -> bool {
        matches!(name, "Some" | "None" | "Ok" | "Err" | "Continue" | "Stop")
    }

    fn check_forbidden_shadow(
        &mut self,
        name: &str,
        binding_kind: &str,
        span: Span,
        is_match_pattern: bool,
    ) -> bool {
        if name == "_" || name.starts_with("__") {
            return false;
        }
        if name == "std" {
            self.diagnostics.push(self.diag(
                E0204_DUPLICATE_DEFINITION,
                format!("{binding_kind} `std` cannot shadow reserved root namespace `std`"),
                span,
            ));
            return true;
        }
        if self.lookup_const_in_scope(name).is_some() {
            let mut d = self.diag(
                E0204_DUPLICATE_DEFINITION,
                format!("{binding_kind} `{name}` cannot shadow `const {name}`"),
                span,
            );
            if is_match_pattern {
                d = d.with_hint(format!("Use a guard instead: `v if v == {name} -> ...`."));
            }
            self.diagnostics.push(d);
            return true;
        }
        if Self::is_builtin_type_name(name)
            || self.lookup_type_symbol_in_scope(name).is_some()
            || self.lookup_generic_type_in_scope(name).is_some()
            || self.lookup_generic_enum_in_scope(name).is_some()
        {
            self.diagnostics.push(self.diag(
                E0204_DUPLICATE_DEFINITION,
                format!("{binding_kind} `{name}` cannot shadow type `{name}`"),
                span,
            ));
            return true;
        }
        if self.trait_names.contains_key(name) || crate::traits::CLOSED_BOUND_TRAITS.contains(&name)
        {
            self.diagnostics.push(self.diag(
                E0204_DUPLICATE_DEFINITION,
                format!("{binding_kind} `{name}` cannot shadow trait `{name}`"),
                span,
            ));
            return true;
        }
        if self.effect_names.contains_key(name) || self.effect_aliases.contains_key(name) {
            self.diagnostics.push(self.diag(
                E0204_DUPLICATE_DEFINITION,
                format!("{binding_kind} `{name}` cannot shadow effect `{name}`"),
                span,
            ));
            return true;
        }
        if Self::is_prelude_variant_name(name) || self.imported_enum_variants.contains_key(name) {
            self.diagnostics.push(self.diag(
                E0204_DUPLICATE_DEFINITION,
                format!("{binding_kind} `{name}` cannot shadow enum variant `{name}`"),
                span,
            ));
            return true;
        }
        false
    }

    fn collect_const_refs_in_expr(expr: &Expr, bound: &HashSet<String>, out: &mut Vec<String>) {
        match &expr.kind {
            ExprKind::Var(name) => {
                if !name.contains("::") && !bound.contains(name) {
                    out.push(name.clone());
                }
            }
            ExprKind::Path(_) => {}
            ExprKind::FieldAccess { base, .. } => {
                Self::collect_const_refs_in_expr(base, bound, out)
            }
            ExprKind::Try(e)
            | ExprKind::Unary { operand: e, .. }
            | ExprKind::Conv { expr: e, .. }
            | ExprKind::RangeFrom { start: e } => {
                Self::collect_const_refs_in_expr(e, bound, out);
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                Self::collect_const_refs_in_expr(lhs, bound, out);
                Self::collect_const_refs_in_expr(rhs, bound, out);
            }
            ExprKind::Range { start, end, .. } => {
                Self::collect_const_refs_in_expr(start, bound, out);
                Self::collect_const_refs_in_expr(end, bound, out);
            }
            ExprKind::Tuple(es) | ExprKind::ArrayLit(es) => {
                for e in es {
                    Self::collect_const_refs_in_expr(e, bound, out);
                }
            }
            ExprKind::EnumCtor { args, .. } => {
                for e in args {
                    Self::collect_const_refs_in_expr(e, bound, out);
                }
            }
            ExprKind::Call { callee, args, .. } => {
                Self::collect_const_refs_in_expr(callee, bound, out);
                for a in args {
                    Self::collect_const_refs_in_expr(a, bound, out);
                }
            }
            ExprKind::Index { base, index } => {
                Self::collect_const_refs_in_expr(base, bound, out);
                Self::collect_const_refs_in_expr(index, bound, out);
            }
            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                Self::collect_const_refs_in_expr(cond, bound, out);
                Self::collect_const_refs_in_block(then_branch, bound, out);
                Self::collect_const_refs_in_expr(else_branch, bound, out);
            }
            ExprKind::Match { scrutinee, arms } => {
                Self::collect_const_refs_in_expr(scrutinee, bound, out);
                for arm in arms {
                    let mut inner = bound.clone();
                    Self::collect_pattern_var_names(&arm.pattern, &mut inner);
                    if let Some(ref g) = arm.guard {
                        Self::collect_const_refs_in_expr(g, &inner, out);
                    }
                    Self::collect_const_refs_in_expr(&arm.body, &inner, out);
                }
            }
            ExprKind::Block(b) => Self::collect_const_refs_in_block(b, bound, out),
            ExprKind::Lambda(lam) => {
                let mut inner = bound.clone();
                for p in &lam.params {
                    inner.insert(p.clone());
                }
                Self::collect_const_refs_in_block(&lam.body, &inner, out);
            }
            _ => {}
        }
    }

    fn collect_const_refs_in_block(block: &Block, bound: &HashSet<String>, out: &mut Vec<String>) {
        let mut inner = bound.clone();
        for stmt in &block.stmts {
            match stmt {
                Stmt::Let { pattern, value, .. } => {
                    Self::collect_const_refs_in_expr(value, &inner, out);
                    Self::collect_pattern_var_names(pattern, &mut inner);
                }
                Stmt::Guard { cond, .. } => Self::collect_const_refs_in_expr(cond, &inner, out),
                Stmt::Expr { expr: e, .. } => Self::collect_const_refs_in_expr(e, &inner, out),
                Stmt::Fn(_) => {}
            }
        }
        if let Some(ref tail) = block.tail {
            Self::collect_const_refs_in_expr(tail, &inner, out);
        }
    }

    fn check_module_consts(&mut self, consts: Vec<ConstDecl>, target_mod: Option<&str>) {
        let mut decl_map: HashMap<String, ConstDecl> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for c in consts {
            if decl_map.contains_key(&c.name) {
                self.diagnostics.push(self.diag(
                    E0204_DUPLICATE_DEFINITION,
                    format!(
                        "duplicate `const` declaration `{}` in the same module",
                        c.name
                    ),
                    c.span,
                ));
                continue;
            }
            let _ = self.check_forbidden_shadow(&c.name, "`const`", c.span, false);
            order.push(c.name.clone());
            decl_map.insert(c.name.clone(), c);
        }
        let mut visiting: HashSet<String> = HashSet::new();
        let mut visited: HashSet<String> = HashSet::new();
        for name in order {
            self.resolve_const_dfs(&name, &decl_map, &mut visiting, &mut visited, target_mod);
        }
    }

    fn resolve_const_dfs(
        &mut self,
        name: &str,
        decl_map: &HashMap<String, ConstDecl>,
        visiting: &mut HashSet<String>,
        visited: &mut HashSet<String>,
        target_mod: Option<&str>,
    ) {
        if visited.contains(name) {
            return;
        }
        let Some(c) = decl_map.get(name) else {
            return;
        };
        if !visiting.insert(name.to_string()) {
            self.diagnostics.push(self.diag(
                E0208_INVALID_OPERATION,
                format!("cyclic `const` dependency involving `{name}`"),
                c.span,
            ));
            return;
        }
        let mut refs = Vec::new();
        Self::collect_const_refs_in_expr(&c.value, &HashSet::new(), &mut refs);
        for r in refs {
            if decl_map.contains_key(&r) {
                if visiting.contains(&r) {
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        format!("cyclic `const` dependency involving `{name}` and `{r}`"),
                        c.span,
                    ));
                    visiting.remove(name);
                    visited.insert(name.to_string());
                    return;
                }
                self.resolve_const_dfs(&r, decl_map, visiting, visited, target_mod);
            }
        }
        let prev_effects = std::mem::take(&mut self.current_effects);
        self.return_scopes.push(ReturnScope::Const);
        let c_ty = self.resolve_type_expr(&c.ty);
        let typed_val = self.check_expr(&c.value, Some(&c_ty));
        self.expect_ty_match(
            &c_ty,
            &typed_val.ty,
            typed_val.span,
            &format!("constant `{}`", c.name),
        );
        self.return_scopes.pop();
        self.current_effects = prev_effects;
        if let Some(m) = target_mod {
            self.inline_mod_consts
                .insert((m.to_string(), c.name.clone()), typed_val.clone());
            self.module_all_consts
                .entry(m.to_string())
                .or_default()
                .insert(c.name.clone(), typed_val.clone());
            if !c.name.starts_with('_') {
                self.qualified_consts
                    .insert((m.to_string(), c.name.clone()), typed_val);
            }
        } else {
            self.module_consts.insert(c.name.clone(), typed_val);
        }
        visiting.remove(name);
        visited.insert(name.to_string());
    }

    fn collect_pattern_var_names(pat: &Pattern, out: &mut HashSet<String>) {
        match &pat.kind {
            PatternKind::Var(name) => {
                out.insert(name.clone());
            }
            PatternKind::Tuple(elems) => {
                for e in elems {
                    Self::collect_pattern_var_names(e, out);
                }
            }
            PatternKind::Enum { args, .. } => {
                for a in args {
                    Self::collect_pattern_var_names(a, out);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn lookup_local_fn(&self, name: &str) -> Option<FnId> {
        for scope in self.local_fn_scopes.iter().rev() {
            if let Some(&fid) = scope.get(name) {
                return Some(fid);
            }
        }
        None
    }

    fn collect_bindings_hint(&self) -> String {
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for scope in self.scopes.iter().rev() {
            let mut keys: Vec<_> = scope.keys().collect();
            keys.sort();
            for k in keys {
                if seen.insert(k.clone()) {
                    entries.push(format!("{k}: {}", self.ty_str(&scope[k])));
                }
            }
        }
        if entries.is_empty() {
            "No local bindings in scope.".to_string()
        } else {
            format!("Available bindings: {}", entries.join(", "))
        }
    }

    /// Checks whether `src` and `dst` have strictly identical runtime memory representation and
    /// identical FBIP reference-counting (`RcInc`/`RcDec`) structure so `retag[dst](src)` is a
    /// sound zero-cost ownership transfer with no memory corruption or RC mismatch.
    fn retag_layout_compatible(&self, src: &Ty, dst: &Ty, visited: &mut HashSet<(Ty, Ty)>) -> bool {
        let a = self.resolve_ty(src);
        let b = self.resolve_ty(dst);
        if a == b {
            return true;
        }
        if !visited.insert((a.clone(), b.clone())) {
            // Coinductive assumption for mutually/self-recursive enums.
            return true;
        }
        match (&a, &b) {
            // Phantom-typed Arena index handles (`Id[User]` <-> `Id[Admin]`) both lower to `IrType::I64`.
            (Ty::Id(_), Ty::Id(_)) => true,
            // Nominal records (`type`) and non-empty anonymous tuples share identical `StructPtr` layouts.
            (Ty::Struct(id1), Ty::Struct(id2)) => {
                let s1 = &self.structs[id1.0];
                let s2 = &self.structs[id2.0];
                s1.is_c_repr == s2.is_c_repr
                    && s1.fields.len() == s2.fields.len()
                    && s1
                        .fields
                        .iter()
                        .zip(s2.fields.iter())
                        .all(|((_, t1), (_, t2))| self.retag_layout_compatible(t1, t2, visited))
            }
            (Ty::Struct(id), Ty::Tuple(elems)) | (Ty::Tuple(elems), Ty::Struct(id)) => {
                // Note: empty tuple `()` lowers to `Unit`, whereas a 0-field nominal `type` lowers to `StructPtr`.
                let s = &self.structs[id.0];
                !elems.is_empty()
                    && !s.is_c_repr
                    && s.fields.len() == elems.len()
                    && s.fields
                        .iter()
                        .zip(elems.iter())
                        .all(|((_, t1), t2)| self.retag_layout_compatible(t1, t2, visited))
            }
            (Ty::Tuple(e1), Ty::Tuple(e2)) => {
                e1.len() == e2.len()
                    && e1
                        .iter()
                        .zip(e2.iter())
                        .all(|(t1, t2)| self.retag_layout_compatible(t1, t2, visited))
            }
            // Sum types (`enum`, including phantom-typed generic enums `Conn[Unauth]` <-> `Conn[Auth]`).
            (Ty::Enum(e1), Ty::Enum(e2)) => {
                let d1 = &self.enums[e1.0];
                let d2 = &self.enums[e2.0];
                d1.variants.len() == d2.variants.len()
                    && d1.variants.iter().zip(d2.variants.iter()).all(|(v1, v2)| {
                        v1.tag == v2.tag
                            && v1.payloads.len() == v2.payloads.len()
                            && v1
                                .payloads
                                .iter()
                                .zip(v2.payloads.iter())
                                .all(|(p1, p2)| self.retag_layout_compatible(p1, p2, visited))
                    })
            }
            // Generic built-in containers whose runtime layout and RC kind depend strictly on their element types.
            (Ty::Option(x), Ty::Option(y))
            | (Ty::Step(x), Ty::Step(y))
            | (Ty::Vec(x), Ty::Vec(y))
            | (Ty::Slice(x), Ty::Slice(y)) => self.retag_layout_compatible(x, y, visited),
            (Ty::Result(ok1, err1), Ty::Result(ok2, err2)) => {
                self.retag_layout_compatible(ok1, ok2, visited)
                    && self.retag_layout_compatible(err1, err2, visited)
            }
            (Ty::Array(x, n1), Ty::Array(y, n2)) => {
                n1 == n2 && self.retag_layout_compatible(x, y, visited)
            }
            _ => false,
        }
    }

    pub(crate) fn resolve_alias<'b>(&'b self, name: &'b str) -> &'b str {
        let cur = self.current_scope_mod();
        for anc in self.scope_ancestors(&cur) {
            if let Some(target) = self.inline_type_aliases.get(&(anc, name.to_string())) {
                return target.as_str();
            }
        }
        self.type_aliases
            .get(name)
            .map(String::as_str)
            .unwrap_or(name)
    }

    pub(crate) fn current_scope_mod(&self) -> String {
        self.current_checking_module
            .clone()
            .unwrap_or_else(|| self.root_module_name.clone())
    }

    pub(crate) fn scope_ancestors(&self, start_mod: &str) -> Vec<String> {
        let mut out = vec![start_mod.to_string()];
        let mut cur = start_mod;
        while let Some(parent) = self.inline_mod_parents.get(cur) {
            out.push(parent.clone());
            cur = parent.as_str();
        }
        out
    }

    pub(crate) fn resolve_inline_module_prefix_in_scope(
        &self,
        raw_mod_part: &str,
    ) -> Option<String> {
        let cur = self.current_scope_mod();
        for anc in self.scope_ancestors(&cur) {
            if let Some(target) = self
                .inline_mod_aliases
                .get(&(anc.clone(), raw_mod_part.to_string()))
            {
                return Some(target.clone());
            }
            if let Some(target) = self
                .inline_mod_prefixes
                .get(&(anc, raw_mod_part.to_string()))
            {
                return Some(target.clone());
            }
        }
        None
    }

    pub(crate) fn resolve_module_prefix_in_scope(&self, raw_mod_part: &str) -> Option<String> {
        if let Some(target) = self.resolve_inline_module_prefix_in_scope(raw_mod_part) {
            return Some(target);
        }
        if let Some(target) = self.module_aliases.get(raw_mod_part) {
            return Some(target.clone());
        }
        if let Some(target) = self.loaded_module_prefixes.get(raw_mod_part) {
            return Some(target.clone());
        }
        match raw_mod_part {
            "vec" => Some("std::collections::vec".to_string()),
            "array" => Some("std::collections::array".to_string()),
            "slice" => Some("std::collections::slice".to_string()),
            "string" => Some("std::string".to_string()),
            "hasher" => Some("std::hasher".to_string()),
            _ => None,
        }
    }

    pub(crate) fn lookup_type_symbol_in_scope(&self, name: &str) -> Option<TypeSymbol> {
        let cur = self.current_scope_mod();
        for anc in self.scope_ancestors(&cur) {
            if let Some(&sym) = self.inline_mod_types.get(&(anc, name.to_string())) {
                return Some(sym);
            }
        }
        self.type_names.get(name).copied()
    }

    pub(crate) fn lookup_generic_type_in_scope(&self, name: &str) -> Option<TypeDecl> {
        let cur = self.current_scope_mod();
        for anc in self.scope_ancestors(&cur) {
            if let Some(decl) = self.inline_mod_generic_types.get(&(anc, name.to_string())) {
                return Some(decl.clone());
            }
        }
        self.generic_type_decls.get(name).cloned()
    }

    pub(crate) fn lookup_generic_enum_in_scope(&self, name: &str) -> Option<EnumDecl> {
        let cur = self.current_scope_mod();
        for anc in self.scope_ancestors(&cur) {
            if let Some(decl) = self.inline_mod_generic_enums.get(&(anc, name.to_string())) {
                return Some(decl.clone());
            }
        }
        self.generic_enum_decls.get(name).cloned()
    }

    pub(crate) fn lookup_type_symbol_in_module(
        &self,
        canon_mod: &str,
        name: &str,
    ) -> Option<TypeSymbol> {
        self.inline_mod_types
            .get(&(canon_mod.to_string(), name.to_string()))
            .copied()
            .or_else(|| {
                if self.type_defining_module.get(name).map(String::as_str) == Some(canon_mod) {
                    self.type_names.get(name).copied()
                } else {
                    None
                }
            })
    }

    pub(crate) fn lookup_generic_type_in_module(
        &self,
        canon_mod: &str,
        name: &str,
    ) -> Option<TypeDecl> {
        self.inline_mod_generic_types
            .get(&(canon_mod.to_string(), name.to_string()))
            .cloned()
            .or_else(|| {
                if self.type_defining_module.get(name).map(String::as_str) == Some(canon_mod) {
                    self.generic_type_decls.get(name).cloned()
                } else {
                    None
                }
            })
    }

    pub(crate) fn lookup_generic_enum_in_module(
        &self,
        canon_mod: &str,
        name: &str,
    ) -> Option<EnumDecl> {
        self.inline_mod_generic_enums
            .get(&(canon_mod.to_string(), name.to_string()))
            .cloned()
            .or_else(|| {
                if self.type_defining_module.get(name).map(String::as_str) == Some(canon_mod) {
                    self.generic_enum_decls.get(name).cloned()
                } else {
                    None
                }
            })
    }

    pub(crate) fn defining_module_for_ty(&self, ty: &Ty) -> Option<String> {
        match ty {
            Ty::Struct(sid) => self.struct_defining_module.get(sid).cloned().or_else(|| {
                let base = self.structs[sid.0].name.split('[').next().unwrap_or("");
                self.type_defining_module.get(base).cloned()
            }),
            Ty::Enum(eid) => self.enum_defining_module.get(eid).cloned().or_else(|| {
                let base = self.enums[eid.0].name.split('[').next().unwrap_or("");
                self.type_defining_module.get(base).cloned()
            }),
            _ => None,
        }
    }

    fn collect_inline_mods_recursive(
        &mut self,
        parent_mod: &str,
        parent_file: &std::path::Path,
        is_stdlib: bool,
        raw_items: &[Item],
        explicit_use_mod_names: &HashMap<String, Span>,
        seen_inline_mods: &mut HashMap<(String, String), (Span, String)>,
        state: &mut StdLoadState,
        inline_decls: &mut Vec<InlineModData>,
        local_module_impls: &mut Vec<(String, gobln_syntax::ast::ImplDecl)>,
        inline_mod_uses: &mut Vec<(String, UseDecl, std::path::PathBuf)>,
        root_prefix_ancestors: &[(&str, &str)],
    ) {
        for it in raw_items {
            let Item::Mod(m) = it else {
                continue;
            };
            if m.name == "std" {
                self.diagnostics.push(self.diag(
                    E0204_DUPLICATE_DEFINITION,
                    "module name `std` cannot shadow reserved root namespace `std`".to_string(),
                    m.name_span,
                ));
                continue;
            }
            let canon_mod = format!("{parent_mod}::{}", m.name);

            // Collision 1: Duplicate inline `mod <name>` inside the same parent module.
            if let Some((prev_span, prev_file)) =
                seen_inline_mods.get(&(parent_mod.to_string(), m.name.clone()))
            {
                let prev_line = self.line_index.line_col(prev_span.start).0;
                let msg = if prev_file == self.file {
                    format!(
                        "duplicate inline module `{canon_mod}` (previously declared at line {prev_line})"
                    )
                } else {
                    format!(
                        "duplicate inline module `{canon_mod}` (previously declared in `{prev_file}`)"
                    )
                };
                self.diagnostics.push(
                    self.diag(E0204_DUPLICATE_DEFINITION, msg, m.name_span)
                        .with_hint(format!(
                            "Rename or merge one of the `mod {}` blocks in `{parent_mod}`.",
                            m.name
                        )),
                );
                continue;
            }
            seen_inline_mods.insert(
                (parent_mod.to_string(), m.name.clone()),
                (m.name_span, parent_file.display().to_string()),
            );

            // Collision 2: Inline `mod <name>` collides with an explicit `use` module binding of the same name in `parent_mod`.
            if let Some(use_span) = explicit_use_mod_names.get(&m.name) {
                let use_line = self.line_index.line_col(use_span.start).0;
                self.diagnostics.push(
          self
            .diag(
              E0204_DUPLICATE_DEFINITION,
              format!(
                "inline module `{}` collides with `use` binding `{}` in `{parent_mod}` (line {use_line})",
                m.name, m.name
              ),
              m.name_span,
            )
            .with_hint(format!(
              "Alias the import (`use ... as other;`) or rename `mod {}`.",
              m.name
            )),
        );
            }

            // Collision 3: Inline `mod <name>` collides with external file `<stem>/<name>.gob` (or stdlib module).
            if is_stdlib {
                if matches!(load_stdlib_module_source(&canon_mod), Ok(Some(_))) {
                    let ext_display = stdlib_display_path_for_module(&canon_mod);
                    self.diagnostics.push(
            self
              .diag(
                E0204_DUPLICATE_DEFINITION,
                format!(
                  "inline module `{canon_mod}` conflicts with external module file `{ext_display}`"
                ),
                m.name_span,
              )
              .with_hint(format!(
                "Remove either the inline `mod {} {{ ... }}` declaration or the external file `{ext_display}`.",
                m.name
              )),
          );
                }
            } else {
                let ext_file = parent_file
                    .with_extension("")
                    .join(&m.name)
                    .with_extension("gob");
                if ext_file.is_file() {
                    self.diagnostics.push(
            self
              .diag(
                E0204_DUPLICATE_DEFINITION,
                format!(
                  "inline module `{canon_mod}` conflicts with external module file `{}`",
                  ext_file.display()
                ),
                m.name_span,
              )
              .with_hint(format!(
                "Remove either the inline `mod {} {{ ... }}` declaration or the external file `{}`.",
                m.name,
                ext_file.display()
              )),
          );
                }
            }

            self.inline_modules.insert(canon_mod.clone());
            self.inline_mod_parents
                .insert(canon_mod.clone(), parent_mod.to_string());
            // Bind short name in immediate parent scope.
            self.inline_mod_prefixes
                .insert((parent_mod.to_string(), m.name.clone()), canon_mod.clone());
            // Bind relative dotted paths in ancestor scopes (e.g. `("app", "outer.inner") -> "app.outer.inner"`).
            let mut next_ancestors: Vec<(&str, String)> =
                Vec::with_capacity(root_prefix_ancestors.len() + 1);
            for &(anc_mod, rel_prefix) in root_prefix_ancestors {
                let rel = format!("{rel_prefix}::{}", m.name);
                self.inline_mod_prefixes
                    .insert((anc_mod.to_string(), rel.clone()), canon_mod.clone());
                next_ancestors.push((anc_mod, rel));
            }
            next_ancestors.push((parent_mod, m.name.clone()));

            let mut inner_use_mod_names: HashMap<String, Span> = HashMap::new();
            let mut non_mod_items = Vec::new();
            for child in &m.items {
                match child {
                    Item::Use(inner_u) => {
                        if let Some(bound) = use_bound_module_name(inner_u) {
                            inner_use_mod_names.insert(bound, inner_u.span);
                        }
                        if inner_u.path.first().map(String::as_str).is_some_and(|first| {
                            first == "std"
                                || ((is_bundled_root(first) || has_library_override_package(first))
                                    && self.find_local_module_file(&inner_u.path).is_none()
                                    && (inner_u.path.len() < 3
                                        || self
                                            .find_local_module_file(
                                                &inner_u.path[..inner_u.path.len() - 1],
                                            )
                                            .is_none()))
                        }) {
                            if let UseKind::Qualified { alias: Some(al) } = &inner_u.kind {
                                let full = inner_u.path.join("::");
                                if matches!(load_stdlib_module_source(&full), Ok(Some(_))) {
                                    self.inline_mod_aliases
                                        .insert((canon_mod.clone(), al.clone()), full);
                                } else if let Some(target) = inner_u.path.last() {
                                    self.inline_type_aliases
                                        .insert((canon_mod.clone(), al.clone()), target.clone());
                                }
                            }
                            self.resolve_std_use(state, inner_u, Some(&canon_mod));
                            // Also record module alias inside this inline module scope for `use std.math;`.
                            let is_mod_imp = match &inner_u.kind {
                                UseKind::Selective(items) => items
                                    .iter()
                                    .any(|it| matches!(it, UseItem::SelfModule { .. })),
                                UseKind::Qualified { .. } => {
                                    let full = inner_u.path.join("::");
                                    matches!(load_stdlib_module_source(&full), Ok(Some(_)))
                                        || inner_u.path.len() == 2
                                }
                            };
                            if is_mod_imp {
                                let full = inner_u.path.join("::");
                                if let Some(leaf) = inner_u.path.last() {
                                    self.inline_mod_prefixes
                                        .insert((canon_mod.clone(), leaf.clone()), full.clone());
                                }
                                self.inline_mod_prefixes
                                    .insert((canon_mod.clone(), full.clone()), full);
                            }
                        } else {
                            inline_mod_uses.push((
                                canon_mod.clone(),
                                inner_u.clone(),
                                parent_file.to_path_buf(),
                            ));
                        }
                    }
                    Item::Impl(imp) => {
                        local_module_impls.push((canon_mod.clone(), imp.clone()));
                    }
                    Item::Mod(_) | Item::Test(_) | Item::Extern(_) => {}
                    other => non_mod_items.push(other.clone()),
                }
            }

            inline_decls.push(InlineModData {
                canon_mod: canon_mod.clone(),
                items: non_mod_items,
            });

            let next_parent_file = parent_file
                .with_extension("")
                .join(&m.name)
                .with_extension("gob");
            let anc_refs: Vec<(&str, &str)> = next_ancestors
                .iter()
                .map(|(a, r)| (*a, r.as_str()))
                .collect();
            self.collect_inline_mods_recursive(
                &canon_mod,
                &next_parent_file,
                is_stdlib,
                &m.items,
                &inner_use_mod_names,
                seen_inline_mods,
                state,
                inline_decls,
                local_module_impls,
                inline_mod_uses,
                &anc_refs,
            );
        }
    }

    /// Resolves `use std.*` declarations lazily via `load_stdlib_module_source` (and `load_prelude_source`),
    /// as well as local project modules (e.g. `use math.vec3.{Vec3, scale, add};` or `use math.vec3.Vec3;`).
    /// Returns `(stdlib_items, local_module_fns, imported_consts, local_module_impls, inline_decls, explicit_inline_items)`.
    fn resolve_imports(
        &mut self,
        program: &Program,
    ) -> (
        Vec<Item>,
        Vec<(String, FnDecl, bool)>,
        Vec<(String, ConstDecl, bool)>,
        Vec<(String, gobln_syntax::ast::ImplDecl)>,
        Vec<InlineModData>,
        Vec<(String, String)>,
    ) {
        let mut state = StdLoadState::default();
        let mut seen_inline_mods: HashMap<(String, String), (Span, String)> = HashMap::new();
        let mut inline_decls: Vec<InlineModData> = Vec::new();
        let mut inline_mod_uses: Vec<(String, UseDecl, std::path::PathBuf)> = Vec::new();
        let mut explicit_inline_items: Vec<(String, String)> = Vec::new();
        let mut root_use_mod_names: HashMap<String, Span> = HashMap::new();
        let mut local_module_impls: Vec<(String, gobln_syntax::ast::ImplDecl)> = Vec::new();
        let self_std_mod = stdlib_module_path_for_file(self.file);
        if let Some(ref own_mod) = self_std_mod
            && own_mod != "prelude"
        {
            state.fully_loaded.insert(own_mod.clone());
            state.loading_stack.push(own_mod.clone());
            self.loaded_module_prefixes
                .insert(own_mod.clone(), own_mod.clone());
            if let Some(short) = own_mod.rsplit("::").next()
                && short != own_mod
            {
                self.loaded_module_prefixes
                    .insert(short.to_string(), own_mod.clone());
            }
            if own_mod == "std::math" {
                self.math_loaded = true;
            }
            for it in &program.items {
                if let Item::BuiltinFn(sig) = it {
                    self.std_module_builtins
                        .entry(own_mod.clone())
                        .or_default()
                        .insert(sig.name.clone());
                    match own_mod.as_str() {
                        "std::math" => {
                            self.math_imported.insert(sig.name.clone());
                        }
                        "std::string" => {
                            self.string_imported.insert(sig.name.clone());
                        }
                        "bigint" => {
                            self.bigint_imported.insert(sig.name.clone());
                        }
                        "regex" => {
                            self.regex_imported.insert(sig.name.clone());
                        }
                        "sqlite" => {
                            self.sqlite_imported.insert(sig.name.clone());
                        }
                        "postgres" => {
                            self.postgres_imported.insert(sig.name.clone());
                        }
                        "hob" => {
                            self.hob_imported.insert(sig.name.clone());
                        }
                        "std::html" => {
                            self.html_imported.insert(sig.name.clone());
                        }
                        _ => {}
                    }
                }
            }
        }

        let mut loaded_local_files: HashMap<std::path::PathBuf, (String, Vec<Item>)> =
            HashMap::new();
        let mut loaded_local_order: Vec<std::path::PathBuf> = Vec::new();
        let mut selected_local_names: HashMap<std::path::PathBuf, Option<HashSet<String>>> =
            HashMap::new();

        // 1. Resolve explicit `use` declarations in the root file (lazy-loading only referenced `std.*` modules).
        for item in &program.items {
            let Item::Use(u) = item else {
                continue;
            };
            if let Some(bound) = use_bound_module_name(u) {
                root_use_mod_names.insert(bound, u.span);
            }
            if u.path.first().map(String::as_str) != Some("std") {
                // Check ancestor `.gob` files for inline child modules (bidirectional collision detection
                // AND resolving `use app.helper;`, `use app.helper.Item;`, `use app.helper.{self, Item};`).
                let mut resolved_via_inline = false;
                let max_anc = match &u.kind {
                    UseKind::Selective(_) => u.path.len().saturating_sub(1),
                    UseKind::Qualified { .. } => u.path.len().saturating_sub(1),
                };
                for k in (1..=max_anc).rev() {
                    let anc_segs = &u.path[..k];
                    let Some(anc_file) = self.find_local_module_file(anc_segs) else {
                        continue;
                    };
                    let Ok(anc_src) = std::fs::read_to_string(&anc_file) else {
                        continue;
                    };
                    let Ok(anc_parsed) =
                        gobln_syntax::parse_source(&anc_file.display().to_string(), &anc_src)
                    else {
                        continue;
                    };
                    let tail = &u.path[k..];
                    // Check full tail as inline module (`use app.helper;`, `use app.outer.inner;`, `use app.helper.{self, Item};`).
                    if let Some(inline_span) = find_inline_mod_in_items(&anc_parsed.items, tail) {
                        let full_mod_path = u.path.join("::");
                        // Check bidirectional collision against external file `app/helper.gob`!
                        if let Some(ext_file) = self.find_local_module_file(&u.path) {
                            let anc_li = LineIndex::new(&anc_src);
                            let (line, col) = anc_li.line_col(inline_span.start);
                            self.diagnostics.push(
                self
                  .diag(
                    E0204_DUPLICATE_DEFINITION,
                    format!(
                      "inline module `{full_mod_path}` in `{}` ({line}:{col}) conflicts with external module file `{}`",
                      anc_file.display(),
                      ext_file.display()
                    ),
                    u.span,
                  )
                  .with_hint(format!(
                    "Remove either the inline `mod {} {{ ... }}` declaration in `{}` or the external file `{}`.",
                    tail.last().unwrap(),
                    anc_file.display(),
                    ext_file.display()
                  )),
              );
                            resolved_via_inline = true;
                            break;
                        }
                        if !loaded_local_files.contains_key(&anc_file) {
                            loaded_local_order.push(anc_file.clone());
                            loaded_local_files
                                .insert(anc_file.clone(), (anc_segs.join("::"), anc_parsed.items));
                            selected_local_names
                                .entry(anc_file.clone())
                                .or_insert_with(|| Some(HashSet::new()));
                        }
                        let (has_self, named_items) = match &u.kind {
                            UseKind::Selective(items) => {
                                let mut hs = false;
                                let mut ns = Vec::new();
                                for it in items {
                                    match it {
                                        UseItem::SelfModule { .. } => hs = true,
                                        UseItem::Named { name, .. } => ns.push(name.clone()),
                                    }
                                }
                                (hs, ns)
                            }
                            UseKind::Qualified { alias } => {
                                if let Some(al) = alias {
                                    if al == "std" {
                                        self.diagnostics.push(self.diag(
                      E0204_DUPLICATE_DEFINITION,
                      "import alias `std` cannot shadow reserved root namespace `std`".to_string(),
                      u.span,
                    ));
                                    } else {
                                        self.module_aliases
                                            .insert(al.clone(), full_mod_path.clone());
                                    }
                                }
                                (true, Vec::new())
                            }
                        };
                        if has_self {
                            let leaf = tail.last().unwrap().clone();
                            self.loaded_module_prefixes
                                .insert(full_mod_path.clone(), full_mod_path.clone());
                            self.loaded_module_prefixes
                                .insert(leaf, full_mod_path.clone());
                        }
                        for nm in named_items {
                            explicit_inline_items.push((full_mod_path.clone(), nm));
                        }
                        resolved_via_inline = true;
                        break;
                    }
                    // Check `tail[..tail.len()-1]` as inline module for qualified item import (`use app.helper.Item;`).
                    if matches!(u.kind, UseKind::Qualified { .. }) && tail.len() >= 2 {
                        let mod_tail = &tail[..tail.len() - 1];
                        let item_name = tail.last().unwrap().clone();
                        let mod_segs = &u.path[..u.path.len() - 1];
                        if let Some(inline_span) =
                            find_inline_mod_in_items(&anc_parsed.items, mod_tail)
                        {
                            let full_mod_path = mod_segs.join("::");
                            if let Some(ext_file) = self.find_local_module_file(mod_segs) {
                                let anc_li = LineIndex::new(&anc_src);
                                let (line, col) = anc_li.line_col(inline_span.start);
                                self.diagnostics.push(
                  self
                    .diag(
                      E0204_DUPLICATE_DEFINITION,
                      format!(
                        "inline module `{full_mod_path}` in `{}` ({line}:{col}) conflicts with external module file `{}`",
                        anc_file.display(),
                        ext_file.display()
                      ),
                      u.span,
                    )
                    .with_hint(format!(
                      "Remove either the inline `mod {} {{ ... }}` declaration in `{}` or the external file `{}`.",
                      mod_tail.last().unwrap(),
                      anc_file.display(),
                      ext_file.display()
                    )),
                );
                                resolved_via_inline = true;
                                break;
                            }
                            if !loaded_local_files.contains_key(&anc_file) {
                                loaded_local_order.push(anc_file.clone());
                                loaded_local_files.insert(
                                    anc_file.clone(),
                                    (anc_segs.join("::"), anc_parsed.items),
                                );
                                selected_local_names
                                    .entry(anc_file.clone())
                                    .or_insert_with(|| Some(HashSet::new()));
                            }
                            if let UseKind::Qualified { alias: Some(al) } = &u.kind {
                                self.type_aliases.insert(al.clone(), item_name.clone());
                            }
                            explicit_inline_items.push((full_mod_path, item_name));
                            resolved_via_inline = true;
                            break;
                        }
                    }
                }
                if resolved_via_inline {
                    continue;
                }

                // Resolve local module files relative to the current file (or project root / `src/`).
                let (mod_segments, selective_set, mod_file_opt, is_module_import): (
                    &[String],
                    Option<HashSet<String>>,
                    Option<std::path::PathBuf>,
                    bool,
                ) = match &u.kind {
                    UseKind::Selective(items) => {
                        let mut has_self = false;
                        let mut names = HashSet::new();
                        for it in items {
                            match it {
                                UseItem::SelfModule { .. } => has_self = true,
                                UseItem::Named { name, .. } => {
                                    names.insert(name.clone());
                                }
                            }
                        }
                        let f = self.find_local_module_file(&u.path);
                        (&u.path[..], Some(names), f, has_self)
                    }
                    UseKind::Qualified { .. } => {
                        if let Some(f) = self.find_local_module_file(&u.path) {
                            // Full module import (`use cmdopt;`, `use a.b;`, `use a.b as m;`).
                            (&u.path[..], Some(HashSet::new()), Some(f), true)
                        } else if u.path.len() >= 2 {
                            let segs = &u.path[..u.path.len() - 1];
                            let f = self.find_local_module_file(segs);
                            (
                                segs,
                                u.path.last().map(|s| HashSet::from([s.clone()])),
                                f,
                                false,
                            )
                        } else {
                            (&u.path[..], Some(HashSet::new()), None, true)
                        }
                    }
                };
                if mod_file_opt.is_none()
                    && u.path
                        .first()
                        .map(String::as_str)
                        .is_some_and(|first| {
                            is_bundled_root(first) || has_library_override_package(first)
                        })
                {
                    self.resolve_std_use(&mut state, u, None);
                    continue;
                }
                if let UseKind::Qualified { alias: Some(alias) } = &u.kind {
                    if alias == "std" {
                        self.diagnostics.push(
                            self.diag(
                                E0204_DUPLICATE_DEFINITION,
                                "import alias `std` cannot shadow reserved root namespace `std`"
                                    .to_string(),
                                u.span,
                            ),
                        );
                    } else if is_module_import {
                        self.module_aliases
                            .insert(alias.clone(), mod_segments.join("::"));
                    } else if let Some(target) = u.path.last() {
                        self.type_aliases.insert(alias.clone(), target.clone());
                    }
                }
                if let Some(mod_file) = mod_file_opt {
                    let mod_path = mod_segments.join("::");
                    if !loaded_local_files.contains_key(&mod_file)
                        && let Ok(src) = std::fs::read_to_string(&mod_file)
                        && let Ok(parsed) =
                            gobln_syntax::parse_source(&mod_file.display().to_string(), &src)
                    {
                        loaded_local_order.push(mod_file.clone());
                        loaded_local_files.insert(mod_file.clone(), (mod_path, parsed.items));
                    }
                    match selective_set {
                        None => {
                            selected_local_names.insert(mod_file, None);
                        }
                        Some(names) => {
                            selected_local_names
                                .entry(mod_file)
                                .and_modify(|slot| {
                                    if let Some(set) = slot {
                                        set.extend(names.iter().cloned());
                                    }
                                })
                                .or_insert(Some(names));
                        }
                    }
                }
                continue;
            }

            self.resolve_std_use(&mut state, u, None);
        }

        if let Some(ref own_mod) = self_std_mod
            && own_mod != "prelude"
        {
            state.loading_stack.pop();
        }

        // 2. Eagerly load Standard Prelude (`library/std/prelude.gob`) unless compiling `prelude.gob` itself.
        let referenced_effects = self.collect_referenced_effects(program, &state.local_module_fns);
        if self_std_mod.as_deref() != Some("prelude") {
            self.load_prelude_imports(&mut state, self_std_mod.as_deref(), &referenced_effects);
        }

        // 3. Auto-load built-in host effect modules referenced in `with(...)` / `effect ... = ...` clauses
        //    (e.g. `with(Sys)`, `with(Html)`, `with(Shell)`, `with(Async)`).
        for (effect_name, mod_path) in [
            ("Shell", "std::shell"),
            ("Sys", "std::sys"),
            ("Async", "std::async"),
            ("Html", "std::html"),
        ] {
            if referenced_effects.contains(effect_name) && !state.fully_loaded.contains(mod_path) {
                if let Some(parsed) =
                    self.load_std_module_parsed(&mut state, mod_path, Span::new(0, 0))
                {
                    state.fully_loaded.insert(mod_path.to_string());
                    self.record_std_module_metadata(mod_path, &parsed);
                    for it in parsed.items {
                        match it {
                            Item::Effect(_) | Item::EffectAlias(_) | Item::Enum(_) => {
                                if state.mark_item(mod_path, item_decl_name(&it)) {
                                    state.std_items.push(it);
                                }
                            }
                            Item::Fn(f)
                                if mod_path == "std::sys" && !f.name.starts_with('_') =>
                            {
                                state
                                    .local_module_fns
                                    .push((mod_path.to_string(), f, false));
                            }
                            Item::Type(mut td) => {
                                if state.mark_item(mod_path, Some(&td.name)) {
                                    td.derives.clear();
                                    state.std_items.push(Item::Type(td));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        // 4. Process each loaded local module once with its aggregated selective import set and module provenance.
        for mod_file in loaded_local_order {
            if let Some((mod_path, items)) = loaded_local_files.remove(&mod_file) {
                self.loaded_module_prefixes
                    .insert(mod_path.clone(), mod_path.clone());
                if let Some(short) = mod_path.rsplit("::").next()
                    && short != mod_path
                {
                    self.loaded_module_prefixes
                        .insert(short.to_string(), mod_path.clone());
                }
                let mut mod_use_names: HashMap<String, Span> = HashMap::new();
                for it in &items {
                    if let Item::Use(inner_u) = it
                        && let Some(bound) = use_bound_module_name(inner_u)
                    {
                        mod_use_names.insert(bound, inner_u.span);
                    }
                }
                self.collect_inline_mods_recursive(
                    &mod_path,
                    &mod_file,
                    false,
                    &items,
                    &mod_use_names,
                    &mut seen_inline_mods,
                    &mut state,
                    &mut inline_decls,
                    &mut local_module_impls,
                    &mut inline_mod_uses,
                    &[],
                );
                let sel_opt = selected_local_names.get(&mod_file).and_then(|s| s.as_ref());
                for it in items {
                    match it {
                        Item::Use(inner_u)
                            if inner_u.path.first().map(String::as_str).is_some_and(|first| {
                                first == "std"
                                    || ((is_bundled_root(first)
                                        || has_library_override_package(first))
                                        && self.find_local_module_file(&inner_u.path).is_none()
                                        && (inner_u.path.len() < 3
                                            || self
                                                .find_local_module_file(
                                                    &inner_u.path[..inner_u.path.len() - 1],
                                                )
                                                .is_none()))
                            }) =>
                        {
                            self.resolve_std_use(&mut state, &inner_u, Some(&mod_path));
                        }
                        Item::Type(t) => {
                            self.type_defining_module
                                .insert(t.name.clone(), mod_path.clone());
                            state.std_items.push(Item::Type(t));
                        }
                        Item::Enum(e) => {
                            self.type_defining_module
                                .insert(e.name.clone(), mod_path.clone());
                            if let Some(sel) = sel_opt {
                                for v in &e.variants {
                                    if sel.contains(&v.name) {
                                        self.imported_enum_variants.insert(
                                            v.name.clone(),
                                            (e.name.clone(), v.name.clone()),
                                        );
                                    }
                                }
                            }
                            state.std_items.push(Item::Enum(e));
                        }
                        Item::Effect(e) => state.std_items.push(Item::Effect(e)),
                        Item::EffectAlias(ea) => state.std_items.push(Item::EffectAlias(ea)),
                        Item::Fn(f) => {
                            let explicitly_imported = sel_opt.is_none_or(|s| s.contains(&f.name));
                            state
                                .local_module_fns
                                .push((mod_path.clone(), f, explicitly_imported));
                        }
                        Item::Const(c) => {
                            let explicitly_imported = sel_opt.is_none_or(|s| s.contains(&c.name));
                            state
                                .imported_consts
                                .push((mod_path.clone(), c, explicitly_imported));
                        }
                        Item::Impl(imp) => {
                            local_module_impls.push((mod_path.clone(), imp));
                        }
                        _ => {}
                    }
                }
            }
        }

        // 5. Collect inline child modules declared directly inside the root file.
        let root_mod = self.root_module_name.clone();
        let root_file = std::path::PathBuf::from(self.file);
        let root_is_stdlib = self_std_mod.is_some();
        self.collect_inline_mods_recursive(
            &root_mod,
            &root_file,
            root_is_stdlib,
            &program.items,
            &root_use_mod_names,
            &mut seen_inline_mods,
            &mut state,
            &mut inline_decls,
            &mut local_module_impls,
            &mut inline_mod_uses,
            &[],
        );

        // 6. Resolve local (non-`std`) `use` declarations inside inline modules.
        for (owner_mod, inner_u, _owner_file) in inline_mod_uses {
            if let Some(mod_file) = self.find_local_module_file(&inner_u.path) {
                let mod_path = inner_u.path.join("::");
                if let Ok(src) = std::fs::read_to_string(&mod_file)
                    && let Ok(parsed) =
                        gobln_syntax::parse_source(&mod_file.display().to_string(), &src)
                {
                    let leaf = inner_u
                        .path
                        .last()
                        .cloned()
                        .unwrap_or_else(|| mod_path.clone());
                    let alias_name = match &inner_u.kind {
                        UseKind::Qualified { alias: Some(al) } => al.clone(),
                        _ => leaf,
                    };
                    self.inline_mod_aliases
                        .insert((owner_mod.clone(), alias_name), mod_path.clone());
                    self.loaded_module_prefixes
                        .entry(mod_path.clone())
                        .or_insert_with(|| mod_path.clone());
                    for it in parsed.items {
                        match it {
                            Item::Fn(f) => {
                                state.local_module_fns.push((mod_path.clone(), f, false));
                            }
                            Item::Type(t) => {
                                self.type_defining_module
                                    .entry(t.name.clone())
                                    .or_insert_with(|| mod_path.clone());
                                state.std_items.push(Item::Type(t));
                            }
                            Item::Enum(e) => {
                                self.type_defining_module
                                    .entry(e.name.clone())
                                    .or_insert_with(|| mod_path.clone());
                                state.std_items.push(Item::Enum(e));
                            }
                            Item::Const(c) => {
                                state.imported_consts.push((mod_path.clone(), c, false));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        // 7. Option B: Pre-scan root program, loaded local modules, and inline modules for `use`-free
        //    `std::...` qualified references, loading matched modules privately into `inline_decls`
        //    (keyed strictly by canonical `"std::..."` path; no short aliases, no unqualified symbols,
        //    and `Item::Test(_)` remains skipped).
        let mut scan_roots: Vec<&[Item]> = vec![&program.items];
        for im in &inline_decls {
            scan_roots.push(&im.items);
        }
        let mut std_refs: Vec<(Vec<String>, Span)> = Vec::new();
        for items in scan_roots {
            Self::collect_std_paths_in_items(items, &mut std_refs);
        }
        self.load_implicit_std_modules(
            &mut state,
            std_refs,
            &mut inline_decls,
            &mut local_module_impls,
        );

        local_module_impls.extend(state.local_module_impls);
        (
            state.std_items,
            state.local_module_fns,
            state.imported_consts,
            local_module_impls,
            inline_decls,
            explicit_inline_items,
        )
    }

    fn collect_referenced_effects(
        &self,
        program: &Program,
        loaded_fns: &[(String, FnDecl, bool)],
    ) -> HashSet<String> {
        let mut effects = HashSet::new();
        for it in &program.items {
            match it {
                Item::Fn(f) => {
                    for e in &f.effects {
                        effects.insert(e.name.clone());
                    }
                }
                Item::EffectAlias(ea) => {
                    for e in &ea.members {
                        effects.insert(e.name.clone());
                    }
                }
                _ => {}
            }
        }
        for (_, f, _) in loaded_fns {
            for e in &f.effects {
                effects.insert(e.name.clone());
            }
        }
        effects
    }

    /// Loads `library/std/prelude.gob` and brings its re-exported types, effects, and std.string ADL functions into scope.
    fn load_prelude_imports(
        &mut self,
        state: &mut StdLoadState,
        self_std_mod: Option<&str>,
        referenced_effects: &HashSet<String>,
    ) {
        let prelude_src = match load_prelude_source() {
            Ok(s) => s,
            Err(err) => {
                self.diagnostics
                    .push(self.diag(E0208_INVALID_OPERATION, err, Span::new(0, 0)));
                return;
            }
        };
        let parsed_prelude = match parse_stdlib_source("library/std/prelude.gob", &prelude_src) {
            Ok(p) => p,
            Err(diags) => {
                self.diagnostics.extend(diags);
                return;
            }
        };

        let mut prelude_uses: Vec<UseDecl> = Vec::new();
        for item in parsed_prelude.items {
            if let Item::Use(u) = item {
                prelude_uses.push(u);
            }
        }

        for u in &prelude_uses {
            let (mod_path, requested): (String, HashSet<String>) = match &u.kind {
                UseKind::Selective(items) => (
                    u.path.join("::"),
                    items
                        .iter()
                        .filter_map(|it| match it {
                            UseItem::Named { name, .. } => Some(name.clone()),
                            UseItem::SelfModule { .. } => None,
                        })
                        .collect(),
                ),
                UseKind::Qualified { .. } => {
                    if u.path.len() >= 3 {
                        (
                            u.path[..u.path.len() - 1].join("::"),
                            u.path.last().cloned().into_iter().collect(),
                        )
                    } else {
                        (u.path.join("::"), HashSet::new())
                    }
                }
            };

            if self_std_mod == Some(mod_path.as_str()) {
                continue;
            }
            if state.fully_loaded.contains(&mod_path) {
                // Ensure Prelude-re-exported functions (e.g. `path`, `file_name` from `std.io`)
                // remain visible unqualified even when the user also imported other items from `mod_path`.
                for (mp, f, selected) in &mut state.local_module_fns {
                    if mp == &mod_path && requested.contains(&f.name) {
                        *selected = true;
                    }
                }
                continue;
            }

            match mod_path.as_str() {
                "std::iter" => {
                    if let Some(parsed) = self.load_std_module_parsed(state, "std::iter", u.span) {
                        self.record_std_module_metadata("std::iter", &parsed);
                        for it in parsed.items {
                            if let Item::Enum(ed) = it
                                && requested.contains(&ed.name)
                                && state.mark_item("std::iter", Some(&ed.name))
                            {
                                state.std_items.push(Item::Enum(ed));
                            }
                        }
                    }
                }
                "std::error" => {
                    if let Some(parsed) = self.load_std_module_parsed(state, "std::error", u.span) {
                        self.record_std_module_metadata("std::error", &parsed);
                        for it in parsed.items {
                            match it {
                                Item::Type(td)
                                    if requested.contains(&td.name)
                                        && state.mark_item("std::error", Some(&td.name)) =>
                                {
                                    state.std_items.push(Item::Type(td));
                                }
                                Item::Enum(ed)
                                    if requested.contains(&ed.name)
                                        && state.mark_item("std::error", Some(&ed.name)) =>
                                {
                                    state.std_items.push(Item::Enum(ed));
                                }
                                _ => {}
                            }
                        }
                    }
                }
                "std::string" => {
                    if let Some(parsed) = self.load_std_module_parsed(state, "std::string", u.span)
                    {
                        state.fully_loaded.insert("std::string".to_string());
                        self.record_std_module_metadata("std::string", &parsed);
                        for it in parsed.items {
                            match it {
                                Item::Enum(ed)
                                    if ed.name == "ParseError"
                                        && state.mark_item("std::string", Some(&ed.name)) =>
                                {
                                    self.type_defining_module
                                        .insert(ed.name.clone(), "std::string".to_string());
                                    state.std_items.push(Item::Enum(ed));
                                }
                                Item::Fn(f) => {
                                    state.local_module_fns.push((
                                        "std::string".to_string(),
                                        f,
                                        false,
                                    ));
                                }
                                _ => {}
                            }
                        }
                    }
                }
                "std::io" => {
                    if let Some(parsed) = self.load_std_module_parsed(state, "std::io", u.span) {
                        self.record_std_module_metadata("std::io", &parsed);
                        let needs_clock = referenced_effects.contains("Clock");
                        for it in parsed.items {
                            match it {
                                Item::Type(td)
                                    if (requested.contains(&td.name)
                                        || matches!(
                                            td.name.as_str(),
                                            "IoError" | "Metadata" | "DirEntry"
                                        ))
                                        && state.mark_item("std::io", Some(&td.name)) =>
                                {
                                    state.std_items.push(Item::Type(td));
                                }
                                Item::Enum(en)
                                    if (requested.contains(&en.name) || en.name == "FileType")
                                        && state.mark_item("std::io", Some(&en.name)) =>
                                {
                                    state.std_items.push(Item::Enum(en));
                                }
                                Item::Fn(fd)
                                    if requested.contains(&fd.name)
                                        && state.mark_item("std::io", Some(&fd.name)) =>
                                {
                                    state
                                        .local_module_fns
                                        .push(("std::io".to_string(), fd, true));
                                }
                                Item::Fn(fd)
                                    if !fd.name.starts_with('_')
                                        && state.mark_item("std::io", Some(&fd.name)) =>
                                {
                                    state
                                        .local_module_fns
                                        .push(("std::io".to_string(), fd, false));
                                }
                                Item::Effect(ed)
                                    if (matches!(ed.name.as_str(), "Console" | "Fs")
                                        || (needs_clock && ed.name == "Clock"))
                                        && requested.contains(&ed.name)
                                        && state.mark_item("std::io", Some(&ed.name)) =>
                                {
                                    state.std_items.push(Item::Effect(ed));
                                }
                                Item::EffectAlias(ea)
                                    if requested.contains(&ea.name)
                                        && state.mark_item("std::io", Some(&ea.name)) =>
                                {
                                    state.std_items.push(Item::EffectAlias(ea));
                                }
                                _ => {}
                            }
                        }
                    }
                }
                "std::async" | "std::shell" | "std::testing" => {
                    // Host effect modules (`Async`, `Shell`) are auto-loaded on demand in step 3
                    // when referenced in `with(...)`; `std.testing.{assert, assert_eq}` are built-in forms.
                }
                _ => {
                    // Any additional module added to `prelude.gob` (e.g. via `GOB_STDLIB_DIR`) is loaded lazily.
                    self.resolve_std_use(state, u, None);
                }
            }
        }
    }

    fn load_std_module_parsed(
        &mut self,
        state: &mut StdLoadState,
        mod_path: &str,
        span: Span,
    ) -> Option<Program> {
        if let Some(cached) = state.parsed_cache.get(mod_path) {
            return Some(cached.clone());
        }
        let source = match load_stdlib_module_source(mod_path) {
            Ok(Some(s)) => s,
            Ok(None) => return None,
            Err(err) => {
                self.diagnostics
                    .push(self.diag(E0208_INVALID_OPERATION, err, span));
                return None;
            }
        };
        let display_path = stdlib_display_path_for_module(mod_path);
        match parse_stdlib_source(&display_path, &source) {
            Ok(parsed) => {
                state
                    .parsed_cache
                    .insert(mod_path.to_string(), parsed.clone());
                Some(parsed)
            }
            Err(diags) => {
                self.diagnostics.extend(diags);
                None
            }
        }
    }

    fn record_std_module_metadata(&mut self, mod_path: &str, parsed: &Program) {
        self.loaded_module_prefixes
            .insert(mod_path.to_string(), mod_path.to_string());
        if let Some(short) = mod_path.rsplit("::").next()
            && short != mod_path
        {
            self.loaded_module_prefixes
                .insert(short.to_string(), mod_path.to_string());
        }
        if mod_path == "std::math" {
            self.math_loaded = true;
        }
        for it in &parsed.items {
            if let Item::BuiltinFn(sig) = it {
                self.std_module_builtins
                    .entry(mod_path.to_string())
                    .or_default()
                    .insert(sig.name.clone());
            }
        }
    }

    fn resolve_std_use(
        &mut self,
        state: &mut StdLoadState,
        u: &UseDecl,
        importer_mod: Option<&str>,
    ) {
        let (mod_path, selected_syms, alias_opt, is_module_import): (
            String,
            Vec<String>,
            Option<String>,
            bool,
        ) = match &u.kind {
            UseKind::Selective(items) => {
                let mut has_self = false;
                let mut names = Vec::new();
                for it in items {
                    match it {
                        UseItem::SelfModule { .. } => has_self = true,
                        UseItem::Named { name, .. } => names.push(name.clone()),
                    }
                }
                (u.path.join("::"), names, None, has_self)
            }
            UseKind::Qualified { alias } => {
                let full_path = u.path.join("::");
                // Disambiguate nested module import (`use std.a.b;`) vs item import (`use std.cmdopt.Command;`).
                let full_exists = state.parsed_cache.contains_key(&full_path)
                    || state.fully_loaded.contains(&full_path)
                    || matches!(load_stdlib_module_source(&full_path), Ok(Some(_)));
                if full_exists {
                    (full_path, Vec::new(), alias.clone(), true)
                } else if u.path.len() >= 3
                    || (u.path.len() == 2
                        && (state.parsed_cache.contains_key(&u.path[0])
                            || state.fully_loaded.contains(&u.path[0])
                            || matches!(load_stdlib_module_source(&u.path[0]), Ok(Some(_)))))
                {
                    let parent = u.path[..u.path.len() - 1].join("::");
                    let target = u.path.last().unwrap().clone();
                    (parent, vec![target], alias.clone(), false)
                } else {
                    (full_path, Vec::new(), alias.clone(), true)
                }
            }
        };

        // Cycle detection across active stdlib import chain.
        if let Some(pos) = state.loading_stack.iter().position(|m| m == &mod_path) {
            let mut chain: Vec<&str> = state.loading_stack[pos..]
                .iter()
                .map(String::as_str)
                .collect();
            chain.push(&mod_path);
            let cycle_desc = chain.join(" -> ");
            if state.reported_cycles.insert(cycle_desc.clone()) {
                self.diagnostics.push(self.diag(
                    E0208_INVALID_OPERATION,
                    format!("cyclic standard library import detected: {cycle_desc}"),
                    u.span,
                ));
            }
            return;
        }

        // Check ancestor stdlib modules for inline `mod` collisions (e.g. `stdlib/foo.gob` has `mod helper` AND `stdlib/foo/helper.gob` exists).
        let mod_segs: Vec<&str> = mod_path.split("::").collect();
        if mod_segs.len() >= 3 {
            for k in (2..mod_segs.len()).rev() {
                let anc_mod = mod_segs[..k].join("::");
                if let Ok(Some(_)) = load_stdlib_module_source(&anc_mod)
                    && let Some(anc_parsed) = self.load_std_module_parsed(state, &anc_mod, u.span)
                {
                    let tail: Vec<String> =
                        mod_segs[k..].iter().map(|s| (*s).to_string()).collect();
                    if find_inline_mod_in_items(&anc_parsed.items, &tail).is_some()
                        && matches!(load_stdlib_module_source(&mod_path), Ok(Some(_)))
                    {
                        let anc_disp = stdlib_display_path_for_module(&anc_mod);
                        let ext_disp = stdlib_display_path_for_module(&mod_path);
                        self.diagnostics.push(
              self
                .diag(
                  E0204_DUPLICATE_DEFINITION,
                  format!(
                    "inline module `{mod_path}` in `{anc_disp}` conflicts with external module file `{ext_disp}`"
                  ),
                  u.span,
                )
                .with_hint(format!(
                  "Remove either the inline `mod {} {{ ... }}` declaration in `{anc_disp}` or the external file `{ext_disp}`.",
                  tail.last().unwrap()
                )),
            );
                        return;
                    }
                }
            }
        }

        // Load and parse module source (cached per compilation session).
        let parsed = match self.load_std_module_parsed(state, &mod_path, u.span) {
            Some(p) => p,
            None => {
                // Distinguish read/parse failure (already diagnosed) from unknown module.
                if matches!(load_stdlib_module_source(&mod_path), Ok(None)) {
                    self.diagnostics.push(self.diag(
                        E0203_UNDEFINED_SYMBOL,
                        format!("unknown standard library module `{mod_path}`"),
                        u.span,
                    ));
                }
                return;
            }
        };

        // Collect exported names from the parsed AST plus compiler-intrinsic built-in types/forms.
        let (exported_all, exported_builtins, attr_variants) =
            collect_std_module_exports(&mod_path, &parsed);
        for sym in &selected_syms {
            if !exported_all.contains(sym.as_str()) {
                self.diagnostics.push(self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!("standard library module `{mod_path}` does not export `{sym}`"),
                    u.span,
                ));
            }
        }

        // Apply aliases and import-scope bindings.
        if let Some(al) = alias_opt {
            if al == "std" {
                self.diagnostics.push(self.diag(
                    E0204_DUPLICATE_DEFINITION,
                    "import alias `std` cannot shadow reserved root namespace `std`".to_string(),
                    u.span,
                ));
            } else if is_module_import {
                if importer_mod.is_none() {
                    self.module_aliases.insert(al, mod_path.clone());
                }
            } else if let Some(target) = selected_syms.first() {
                if importer_mod.is_none() {
                    self.type_aliases.insert(al, target.clone());
                }
            }
        }

        if let Some(imp_mod) = importer_mod {
            let scope = self.module_imports.entry(imp_mod.to_string()).or_default();
            if is_module_import {
                scope.imported_modules.insert(mod_path.clone());
            }
            for sym in &selected_syms {
                scope.imported_symbols.insert(sym.clone(), mod_path.clone());
            }
        } else {
            if is_module_import && mod_path == "std::html" {
                for b in &exported_builtins {
                    self.html_imported.insert(b.clone());
                }
                for v in &attr_variants {
                    self.imported_enum_variants
                        .insert(v.clone(), ("Attr".to_string(), v.clone()));
                }
            }
            for sym in &selected_syms {
                if mod_path == "std::html" {
                    if exported_builtins.contains(sym.as_str()) {
                        self.html_imported.insert(sym.clone());
                    }
                    if attr_variants.contains(sym.as_str()) {
                        self.imported_enum_variants
                            .insert(sym.clone(), ("Attr".to_string(), sym.clone()));
                    }
                } else if mod_path == "std::math" && exported_builtins.contains(sym.as_str()) {
                    self.math_imported.insert(sym.clone());
                } else if mod_path == "std::string" && exported_builtins.contains(sym.as_str()) {
                    self.string_imported.insert(sym.clone());
                } else if mod_path == "bigint" && exported_builtins.contains(sym.as_str()) {
                    self.bigint_imported.insert(sym.clone());
                } else if mod_path == "regex" && exported_builtins.contains(sym.as_str()) {
                    self.regex_imported.insert(sym.clone());
                } else if mod_path == "sqlite" && exported_builtins.contains(sym.as_str()) {
                    self.sqlite_imported.insert(sym.clone());
                } else if mod_path == "postgres" && exported_builtins.contains(sym.as_str()) {
                    self.postgres_imported.insert(sym.clone());
                } else if mod_path == "hob" && exported_builtins.contains(sym.as_str()) {
                    self.hob_imported.insert(sym.clone());
                }
            }
        }

        let sel_set: HashSet<&str> = selected_syms.iter().map(String::as_str).collect();
        if state.fully_loaded.insert(mod_path.clone()) {
            state.loading_stack.push(mod_path.clone());
            self.record_std_module_metadata(&mod_path, &parsed);

            // Process transitive `use <pkg>::*` imports inside this bundled library module first.
            for it in &parsed.items {
                if let Item::Use(inner_u) = it
                    && inner_u
                        .path
                        .first()
                        .map(String::as_str)
                        .is_some_and(|first| {
                            first == "std"
                                || is_bundled_root(first)
                                || has_library_override_package(first)
                        })
                {
                    self.resolve_std_use(state, inner_u, Some(&mod_path));
                }
            }

            // Register all declarations of this stdlib module (skipping `Item::Test` blocks).
            for it in parsed.items {
                match it {
                    Item::Use(_) | Item::Test(_) | Item::BuiltinFn(_) | Item::BuiltinTrait(_) => {}
                    Item::Mod(_) => {
                        // Check inline child module collision against `stdlib/<path>/<name>.gob` when loaded via `use std.*`.
                        if let Item::Mod(m) = &it {
                            let child_mod = format!("{mod_path}::{}", m.name);
                            if matches!(load_stdlib_module_source(&child_mod), Ok(Some(_))) {
                                let ext_disp = stdlib_display_path_for_module(&child_mod);
                                let owner_disp = stdlib_display_path_for_module(&mod_path);
                                self.diagnostics.push(
                  self
                    .diag(
                      E0204_DUPLICATE_DEFINITION,
                      format!(
                        "inline module `{child_mod}` in `{owner_disp}` conflicts with external module file `{ext_disp}`"
                      ),
                      m.name_span,
                    )
                    .with_hint(format!(
                      "Remove either the inline `mod {} {{ ... }}` declaration in `{owner_disp}` or the external file `{ext_disp}`.",
                      m.name
                    )),
                );
                            }
                        }
                    }
                    Item::Type(t) => {
                        self.type_defining_module
                            .insert(t.name.clone(), mod_path.clone());
                        if state.mark_item(&mod_path, Some(&t.name)) {
                            state.std_items.push(Item::Type(t));
                        }
                    }
                    Item::Enum(e) => {
                        self.type_defining_module
                            .insert(e.name.clone(), mod_path.clone());
                        if state.mark_item(&mod_path, Some(&e.name)) {
                            state.std_items.push(Item::Enum(e));
                        }
                    }
                    Item::Fn(f) => {
                        let selected = importer_mod.is_none() && sel_set.contains(f.name.as_str());
                        state.local_module_fns.push((mod_path.clone(), f, selected));
                    }
                    Item::Const(c) => {
                        let selected = importer_mod.is_none() && sel_set.contains(c.name.as_str());
                        state.imported_consts.push((mod_path.clone(), c, selected));
                    }
                    Item::Impl(imp) => {
                        state.local_module_impls.push((mod_path.clone(), imp));
                    }
                    other => {
                        if state.mark_item(&mod_path, item_decl_name(&other)) {
                            state.std_items.push(other);
                        }
                    }
                }
            }
            state.loading_stack.pop();
        } else if importer_mod.is_none() && !sel_set.is_empty() {
            // Module already loaded; mark any newly requested symbols as explicitly imported into root scope.
            for (mp, f, selected) in &mut state.local_module_fns {
                if mp == &mod_path && sel_set.contains(f.name.as_str()) {
                    *selected = true;
                }
            }
            for (mp, c, selected) in &mut state.imported_consts {
                if mp == &mod_path && sel_set.contains(c.name.as_str()) {
                    *selected = true;
                }
            }
        }
    }

    fn find_local_module_file(&self, segments: &[String]) -> Option<std::path::PathBuf> {
        if segments.is_empty() {
            return None;
        }
        let mut rel = std::path::PathBuf::new();
        for seg in segments {
            rel.push(seg);
        }
        rel.set_extension("gob");
        let mut roots = Vec::new();
        let file_path = std::path::Path::new(self.file);
        if let Some(parent) = file_path.parent()
            && !parent.as_os_str().is_empty()
        {
            roots.push(parent.to_path_buf());
            roots.push(parent.join("src"));
            if let Some(grand) = parent.parent()
                && !grand.as_os_str().is_empty()
            {
                roots.push(grand.to_path_buf());
            }
        }
        roots.push(std::path::PathBuf::from("."));
        roots.push(std::path::PathBuf::from("src"));
        for root in roots {
            let cand = root.join(&rel);
            if cand.is_file() {
                return Some(cand);
            }
        }
        None
    }

    fn check(&mut self, program: &Program) -> TypedProgram {
        self.register_builtin_traits();
        let (
            std_items,
            local_module_fns,
            imported_consts,
            local_module_impls,
            inline_decls,
            explicit_inline_items,
        ) = self.resolve_imports(program);
        let explicit_inline_set: HashSet<(String, String)> =
            explicit_inline_items.into_iter().collect();

        // Pass 1a: Register all nominal type and enum names (stdlib/imported first, then user).
        for item in &std_items {
            match item {
                Item::Type(t) if !self.type_names.contains_key(&t.name) => {
                    if !t.type_params.is_empty() {
                        self.generic_type_decls.insert(t.name.clone(), t.clone());
                    } else {
                        let id = TypeId(self.structs.len());
                        self.type_names
                            .insert(t.name.clone(), TypeSymbol::Struct(id));
                        self.structs.push(StructDef {
                            id,
                            name: t.name.clone(),
                            fields: Vec::new(),
                            is_c_repr: t.derives.iter().any(|d| d == "CRepr"),
                            span: t.span,
                        });
                        self.struct_defaults.push(Vec::new());
                    }
                }
                Item::Enum(e) if !self.type_names.contains_key(&e.name) => {
                    if !e.type_params.is_empty() {
                        self.generic_enum_decls.insert(e.name.clone(), e.clone());
                    } else {
                        let id = EnumId(self.enums.len());
                        self.type_names.insert(e.name.clone(), TypeSymbol::Enum(id));
                        if e.name == "Ordering" {
                            self.ordering_enum_id = Some(id);
                            if let Some(&ord_tid) = self.trait_names.get("Ord")
                                && let Some(m) = self.traits[ord_tid.0]
                                    .methods
                                    .iter_mut()
                                    .find(|m| m.name == "cmp")
                            {
                                m.ret = Ty::Enum(id);
                            }
                        }
                        self.enums.push(EnumDef {
                            id,
                            name: e.name.clone(),
                            variants: Vec::new(),
                            span: e.span,
                        });
                    }
                }
                _ => {}
            }
        }

        for item in &program.items {
            match item {
        Item::Type(t) => {
          if RESERVED_TYPES.contains(&t.name.as_str())
            || self.type_names.contains_key(&t.name)
            || self.generic_type_decls.contains_key(&t.name)
            || self.generic_enum_decls.contains_key(&t.name)
          {
            self.diagnostics.push(self.diag(
              E0204_DUPLICATE_DEFINITION,
              format!("duplicate or reserved type definition `{}`", t.name),
              t.span,
            ));
          } else if !t.type_params.is_empty() {
            self.generic_type_decls.insert(t.name.clone(), t.clone());
          } else {
            let id = TypeId(self.structs.len());
            self.type_names.insert(t.name.clone(), TypeSymbol::Struct(id));
            self.structs.push(StructDef {
              id,
              name: t.name.clone(),
              fields: Vec::new(),
              is_c_repr: t.derives.iter().any(|d| d == "CRepr"),
              span: t.span,
            });
            self.struct_defaults.push(Vec::new());
          }
        }
        Item::Enum(e) => {
          if RESERVED_TYPES.contains(&e.name.as_str())
            || self.type_names.contains_key(&e.name)
            || self.generic_type_decls.contains_key(&e.name)
            || self.generic_enum_decls.contains_key(&e.name)
          {
            self.diagnostics.push(self.diag(
              E0204_DUPLICATE_DEFINITION,
              format!("duplicate or reserved type definition `{}`", e.name),
              e.span,
            ));
          } else if !e.type_params.is_empty() {
            self.generic_enum_decls.insert(e.name.clone(), e.clone());
          } else {
            let id = EnumId(self.enums.len());
            self.type_names.insert(e.name.clone(), TypeSymbol::Enum(id));
            self.enums.push(EnumDef {
              id,
              name: e.name.clone(),
              variants: Vec::new(),
              span: e.span,
            });
          }
        }
        Item::Effect(_)
        | Item::EffectAlias(_)
        | Item::Const(_)
        | Item::Extern(_)
        | Item::Test(_)
        | Item::Use(_)
        | Item::Mod(_)
        // `builtin fn` and `builtin trait` stubs are documentation-only; their typing lives in typeck.
        | Item::BuiltinFn(_)
        | Item::BuiltinTrait(_)
        | Item::Impl(_)
        | Item::Fn(_) => {}
      }
        }

        // Pass 1a-inline: Register types and enums declared inside inline child modules.
        for im in &inline_decls {
            for item in &im.items {
                match item {
                    Item::Type(t) => {
                        let key = (im.canon_mod.clone(), t.name.clone());
                        if RESERVED_TYPES.contains(&t.name.as_str())
                            || self.inline_mod_types.contains_key(&key)
                            || self.inline_mod_generic_types.contains_key(&key)
                            || self.inline_mod_generic_enums.contains_key(&key)
                        {
                            self.diagnostics.push(self.diag(
                                E0204_DUPLICATE_DEFINITION,
                                format!(
                                    "duplicate or reserved type definition `{}::{}`",
                                    im.canon_mod, t.name
                                ),
                                t.span,
                            ));
                        } else if !t.type_params.is_empty() {
                            self.inline_mod_generic_types.insert(key.clone(), t.clone());
                            self.type_defining_module
                                .entry(t.name.clone())
                                .or_insert_with(|| im.canon_mod.clone());
                            if explicit_inline_set.contains(&key) {
                                self.generic_type_decls.insert(t.name.clone(), t.clone());
                            }
                        } else {
                            let id = TypeId(self.structs.len());
                            let sym = TypeSymbol::Struct(id);
                            self.inline_mod_types.insert(key.clone(), sym);
                            self.struct_defining_module.insert(id, im.canon_mod.clone());
                            self.type_defining_module
                                .entry(t.name.clone())
                                .or_insert_with(|| im.canon_mod.clone());
                            self.structs.push(StructDef {
                                id,
                                name: t.name.clone(),
                                fields: Vec::new(),
                                is_c_repr: t.derives.iter().any(|d| d == "CRepr"),
                                span: t.span,
                            });
                            self.struct_defaults.push(Vec::new());
                            if explicit_inline_set.contains(&key) {
                                self.type_names.insert(t.name.clone(), sym);
                            }
                        }
                    }
                    Item::Enum(e) => {
                        let key = (im.canon_mod.clone(), e.name.clone());
                        if RESERVED_TYPES.contains(&e.name.as_str())
                            || self.inline_mod_types.contains_key(&key)
                            || self.inline_mod_generic_types.contains_key(&key)
                            || self.inline_mod_generic_enums.contains_key(&key)
                        {
                            self.diagnostics.push(self.diag(
                                E0204_DUPLICATE_DEFINITION,
                                format!(
                                    "duplicate or reserved type definition `{}::{}`",
                                    im.canon_mod, e.name
                                ),
                                e.span,
                            ));
                        } else if !e.type_params.is_empty() {
                            self.inline_mod_generic_enums.insert(key.clone(), e.clone());
                            self.type_defining_module
                                .entry(e.name.clone())
                                .or_insert_with(|| im.canon_mod.clone());
                            if explicit_inline_set.contains(&key) {
                                self.generic_enum_decls.insert(e.name.clone(), e.clone());
                            }
                        } else {
                            let id = EnumId(self.enums.len());
                            let sym = TypeSymbol::Enum(id);
                            self.inline_mod_types.insert(key.clone(), sym);
                            self.enum_defining_module.insert(id, im.canon_mod.clone());
                            self.type_defining_module
                                .entry(e.name.clone())
                                .or_insert_with(|| im.canon_mod.clone());
                            self.enums.push(EnumDef {
                                id,
                                name: e.name.clone(),
                                variants: Vec::new(),
                                span: e.span,
                            });
                            if explicit_inline_set.contains(&key) {
                                self.type_names.insert(e.name.clone(), sym);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        // Pass 1b-1: Resolve stdlib & user struct fields and enum variants, then register all effects & effect aliases.
        for item in &std_items {
            match item {
                Item::Type(t) => {
                    if let Some(&TypeSymbol::Struct(id)) = self.type_names.get(&t.name) {
                        let fields = t
                            .fields
                            .iter()
                            .map(|f| (f.name.clone(), self.resolve_type_expr(&f.ty)))
                            .collect();
                        self.structs[id.0].fields = fields;
                        self.struct_defaults[id.0] = vec![None; t.fields.len()];
                    }
                }
                Item::Enum(e) => {
                    if let Some(&TypeSymbol::Enum(id)) = self.type_names.get(&e.name) {
                        let variants = e
                            .variants
                            .iter()
                            .enumerate()
                            .map(|(idx, v)| VariantDef {
                                tag: idx as u32,
                                name: v.name.clone(),
                                field_names: v.payloads.iter().map(|pf| pf.name.clone()).collect(),
                                payloads: v
                                    .payloads
                                    .iter()
                                    .map(|pf| self.resolve_type_expr(&pf.ty))
                                    .collect(),
                                span: v.span,
                            })
                            .collect();
                        self.enums[id.0].variants = variants;
                    }
                }
                _ => {}
            }
        }
        for item in &program.items {
            match item {
                Item::Type(t) => {
                    if let Some(&TypeSymbol::Struct(id)) = self.type_names.get(&t.name) {
                        self.ast_path.push(format!("type:{}", t.name));
                        let mut seen_fields = HashSet::new();
                        let mut fields = Vec::new();
                        for f in &t.fields {
                            if !seen_fields.insert(f.name.clone()) {
                                self.diagnostics.push(self.diag(
                                    E0204_DUPLICATE_DEFINITION,
                                    format!("duplicate field `{}` in type `{}`", f.name, t.name),
                                    f.span,
                                ));
                            }
                            let ty = self.resolve_type_expr(&f.ty);
                            if ty == Ty::Never {
                                self.diagnostics.push(self.diag(
                  E0208_INVALID_OPERATION,
                  format!("bottom type `!` cannot be used as field `{}` of record type `{}`", f.name, t.name),
                  f.ty.span,
                ));
                            }
                            fields.push((f.name.clone(), ty));
                        }
                        self.structs[id.0].fields = fields;
                        self.struct_defaults[id.0] = vec![None; t.fields.len()];
                        self.ast_path.pop();
                    }
                }
                Item::Enum(e) => {
                    if let Some(&TypeSymbol::Enum(id)) = self.type_names.get(&e.name) {
                        self.ast_path.push(format!("enum:{}", e.name));
                        let mut seen_variants = HashSet::new();
                        let mut variants = Vec::new();
                        for (idx, v) in e.variants.iter().enumerate() {
                            if !seen_variants.insert(v.name.clone()) {
                                self.diagnostics.push(self.diag(
                                    E0204_DUPLICATE_DEFINITION,
                                    format!("duplicate variant `{}` in enum `{}`", v.name, e.name),
                                    v.span,
                                ));
                            }
                            let field_names = v.payloads.iter().map(|pf| pf.name.clone()).collect();
                            let payloads = v
                                .payloads
                                .iter()
                                .map(|pf| self.resolve_type_expr(&pf.ty))
                                .collect();
                            variants.push(VariantDef {
                                tag: idx as u32,
                                name: v.name.clone(),
                                field_names,
                                payloads,
                                span: v.span,
                            });
                        }
                        self.enums[id.0].variants = variants;
                        self.ast_path.pop();
                    }
                }
                _ => {}
            }
        }

        for im in &inline_decls {
            let prev_mod = self.current_checking_module.clone();
            self.current_checking_module = Some(im.canon_mod.clone());
            for item in &im.items {
                match item {
                    Item::Type(t) => {
                        if let Some(&TypeSymbol::Struct(id)) = self
                            .inline_mod_types
                            .get(&(im.canon_mod.clone(), t.name.clone()))
                        {
                            self.ast_path
                                .push(format!("type:{}.{}", im.canon_mod, t.name));
                            let mut seen_fields = HashSet::new();
                            let mut fields = Vec::new();
                            for f in &t.fields {
                                if !seen_fields.insert(f.name.clone()) {
                                    self.diagnostics.push(self.diag(
                                        E0204_DUPLICATE_DEFINITION,
                                        format!(
                                            "duplicate field `{}` in type `{}::{}`",
                                            f.name, im.canon_mod, t.name
                                        ),
                                        f.span,
                                    ));
                                }
                                let ty = self.resolve_type_expr(&f.ty);
                                if ty == Ty::Never {
                                    self.diagnostics.push(self.diag(
                    E0208_INVALID_OPERATION,
                    format!("bottom type `!` cannot be used as field `{}` of record type `{}`", f.name, t.name),
                    f.ty.span,
                  ));
                                }
                                fields.push((f.name.clone(), ty));
                            }
                            self.structs[id.0].fields = fields;
                            self.struct_defaults[id.0] = vec![None; t.fields.len()];
                            self.ast_path.pop();
                        }
                    }
                    Item::Enum(e) => {
                        if let Some(&TypeSymbol::Enum(id)) = self
                            .inline_mod_types
                            .get(&(im.canon_mod.clone(), e.name.clone()))
                        {
                            self.ast_path
                                .push(format!("enum:{}.{}", im.canon_mod, e.name));
                            let mut seen_variants = HashSet::new();
                            let mut variants = Vec::new();
                            for (idx, v) in e.variants.iter().enumerate() {
                                if !seen_variants.insert(v.name.clone()) {
                                    self.diagnostics.push(self.diag(
                                        E0204_DUPLICATE_DEFINITION,
                                        format!(
                                            "duplicate variant `{}` in enum `{}::{}`",
                                            v.name, im.canon_mod, e.name
                                        ),
                                        v.span,
                                    ));
                                }
                                let field_names =
                                    v.payloads.iter().map(|pf| pf.name.clone()).collect();
                                let payloads = v
                                    .payloads
                                    .iter()
                                    .map(|pf| self.resolve_type_expr(&pf.ty))
                                    .collect();
                                variants.push(VariantDef {
                                    tag: idx as u32,
                                    name: v.name.clone(),
                                    field_names,
                                    payloads,
                                    span: v.span,
                                });
                            }
                            self.enums[id.0].variants = variants;
                            self.ast_path.pop();
                        }
                    }
                    Item::Effect(ed) => self.register_effect_decl(ed, false),
                    Item::EffectAlias(ea) => self.register_effect_alias_decl(ea, false),
                    _ => {}
                }
            }
            self.current_checking_module = prev_mod;
        }

        for item in &std_items {
            match item {
                Item::Effect(ed) => self.register_effect_decl(ed, true),
                Item::EffectAlias(ea) => self.register_effect_alias_decl(ea, true),
                _ => {}
            }
        }
        for item in &program.items {
            match item {
                Item::Effect(ed) => self.register_effect_decl(ed, false),
                Item::EffectAlias(ea) => self.register_effect_alias_decl(ea, false),
                _ => {}
            }
        }
        // Pass 1b-2: Validate and flatten all effect aliases before checking function signatures.
        self.resolve_all_effect_aliases();

        // Pass 1b-3: Register extern blocks and function signatures (including first-arg overloads).
        let mut user_fns_to_check: Vec<(FnDecl, FnId, Option<String>)> = Vec::new();
        for item in &program.items {
            match item {
                Item::Extern(ext) => self.register_extern_block(ext),
                Item::Fn(f) => {
                    if f.name == "std" {
                        self.diagnostics.push(
                            self.diag(
                                E0204_DUPLICATE_DEFINITION,
                                "function name `std` cannot shadow reserved root namespace `std`"
                                    .to_string(),
                                f.span,
                            ),
                        );
                        continue;
                    }
                    if f.type_params.is_empty() {
                        if let Some(id) = self.register_fn_sig(f, false) {
                            user_fns_to_check.push((f.clone(), id, None));
                        }
                    } else {
                        if f.name == "main" {
                            self.diagnostics.push(
                                self.diag(
                                    E0202_TYPE_MISMATCH,
                                    "entrypoint `main` cannot declare generic type parameters",
                                    f.span,
                                )
                                .with_expected("`fn main()` or `fn main() with(...)`"),
                            );
                        }
                        if self.generic_fn_decls.contains_key(&f.name)
                            || self.fn_overloads.contains_key(&f.name)
                        {
                            self.diagnostics.push(self.diag(
                                E0204_DUPLICATE_DEFINITION,
                                format!("duplicate function definition `{}`", f.name),
                                f.span,
                            ));
                        } else {
                            self.generic_fn_decls.insert(f.name.clone(), f.clone());
                        }
                    }
                }
                Item::Type(_)
                | Item::Enum(_)
                | Item::Effect(_)
                | Item::EffectAlias(_)
                | Item::Const(_)
                | Item::Use(_)
                | Item::Mod(_)
                | Item::BuiltinFn(_)
                | Item::BuiltinTrait(_)
                | Item::Impl(_)
                | Item::Test(_) => {}
            }
        }
        // Register inline child-module function signatures (always scoped to `im.canon_mod`, except explicitly imported items).
        for im in &inline_decls {
            let prev_mod = self.current_checking_module.clone();
            self.current_checking_module = Some(im.canon_mod.clone());
            for item in &im.items {
                if let Item::Fn(f_raw) = item {
                    let f = f_raw.clone();
                    let explicitly_imported =
                        explicit_inline_set.contains(&(im.canon_mod.clone(), f.name.clone()));
                    if explicitly_imported {
                        if f.type_params.is_empty() {
                            if let Some(id) = self.register_fn_sig(&f, false) {
                                self.record_module_fn_export(&im.canon_mod, &f, id);
                                user_fns_to_check.push((f, id, Some(im.canon_mod.clone())));
                            }
                        } else {
                            if !self.generic_fn_decls.contains_key(&f.name)
                                && !self.fn_overloads.contains_key(&f.name)
                            {
                                self.generic_fn_decls.insert(f.name.clone(), f.clone());
                                self.generic_fn_owners
                                    .insert(f.name.clone(), im.canon_mod.clone());
                            }
                            self.record_generic_module_fn_export(&im.canon_mod, &f);
                        }
                    } else if f.type_params.is_empty() {
                        if let Some(id) = self.register_module_fn_sig(&im.canon_mod, &f) {
                            user_fns_to_check.push((f, id, Some(im.canon_mod.clone())));
                        }
                    } else {
                        self.record_generic_module_fn_export(&im.canon_mod, &f);
                    }
                }
            }
            self.current_checking_module = prev_mod;
        }
        for (mod_path, lf, explicitly_imported) in &local_module_fns {
            if *explicitly_imported {
                if lf.type_params.is_empty() {
                    if let Some(id) = self.register_fn_sig_in_scope(lf, false, false) {
                        self.record_module_fn_export(mod_path, lf, id);
                        user_fns_to_check.push((lf.clone(), id, Some(mod_path.clone())));
                    }
                } else {
                    if !self.generic_fn_decls.contains_key(&lf.name)
                        && !self.fn_overloads.contains_key(&lf.name)
                    {
                        self.generic_fn_decls.insert(lf.name.clone(), lf.clone());
                        self.generic_fn_owners
                            .insert(lf.name.clone(), mod_path.clone());
                    }
                    self.record_generic_module_fn_export(mod_path, lf);
                }
            } else if lf.type_params.is_empty() {
                if let Some(id) = self.register_module_fn_sig(mod_path, lf) {
                    user_fns_to_check.push((lf.clone(), id, Some(mod_path.clone())));
                }
            } else {
                self.record_generic_module_fn_export(mod_path, lf);
            }
        }

        // Validate `derive(CRepr)` field compatibility now that all struct fields are resolved.
        for item in &program.items {
            if let Item::Type(t) = item
                && t.derives.iter().any(|d| d == "CRepr")
                && let Some(&TypeSymbol::Struct(sid)) = self.type_names.get(&t.name)
            {
                self.validate_c_repr_struct(sid, t.span);
            }
        }

        // Register embedded stdlib function signatures (user functions take precedence if overlapping).
        let mut std_fns_to_check: Vec<(FnDecl, FnId)> = Vec::new();
        let std_fns: Vec<FnDecl> = std_items
            .iter()
            .filter_map(|it| {
                if let Item::Fn(f) = it {
                    Some(f.clone())
                } else {
                    None
                }
            })
            .collect();
        for sf in &std_fns {
            if !self.generic_fn_decls.contains_key(&sf.name)
                && let Some(id) = self.register_fn_sig(sf, true)
            {
                std_fns_to_check.push((sf.clone(), id));
            }
        }

        // Register top-level module constants (imported modules and root file) before checking bodies.
        for (mod_path, c, explicitly_imported) in &imported_consts {
            let c_ty = self.resolve_type_expr(&c.ty);
            let typed_val = self.check_expr(&c.value, Some(&c_ty));
            self.expect_ty_match(
                &c_ty,
                &typed_val.ty,
                typed_val.span,
                &format!("constant `{}`", c.name),
            );
            self.module_all_consts
                .entry(mod_path.clone())
                .or_default()
                .insert(c.name.clone(), typed_val.clone());
            if *explicitly_imported {
                self.module_consts.insert(c.name.clone(), typed_val.clone());
            }
            self.qualified_consts
                .insert((mod_path.clone(), c.name.clone()), typed_val.clone());
            if let Some(short) = mod_path.rsplit("::").next()
                && short != mod_path
            {
                self.qualified_consts
                    .insert((short.to_string(), c.name.clone()), typed_val);
            }
        }
        let root_consts: Vec<ConstDecl> = program
            .items
            .iter()
            .filter_map(|it| match it {
                Item::Const(c) => Some(c.clone()),
                _ => None,
            })
            .collect();
        self.check_module_consts(root_consts, None);
        for im in &inline_decls {
            let prev_mod = self.current_checking_module.clone();
            self.current_checking_module = Some(im.canon_mod.clone());
            let mod_consts: Vec<ConstDecl> = im
                .items
                .iter()
                .filter_map(|it| match it {
                    Item::Const(c) => Some(c.clone()),
                    _ => None,
                })
                .collect();
            self.check_module_consts(mod_consts, Some(&im.canon_mod));
            for (k, v) in self.inline_mod_consts.clone() {
                if k.0 == im.canon_mod && explicit_inline_set.contains(&k) {
                    self.module_consts.insert(k.1, v);
                }
            }
            self.current_checking_module = prev_mod;
        }

        // Pass 1c: Register derive impls and custom `impl` blocks for stdlib, imported, inline, and user types.
        self.register_derive_impls_for_items(&std_items);
        self.register_derive_impls(program);
        for im in &inline_decls {
            self.register_derive_impls_in_module(&im.canon_mod, &im.items);
        }
        self.register_custom_impls_for_items(&std_items, None);
        for (mod_path, imp) in &local_module_impls {
            let prev_mod = self.current_checking_module.clone();
            self.current_checking_module = Some(mod_path.clone());
            self.register_custom_impls_for_items(
                &[Item::Impl(imp.clone())],
                Some(mod_path.as_str()),
            );
            self.current_checking_module = prev_mod;
        }
        self.register_custom_impls_for_items(&program.items, None);
        self.validate_custom_impl_supertraits();

        // Pass 1d: Type-check default field expressions on `type` declarations and generate derive bodies.
        for im in &inline_decls {
            let prev_mod = self.current_checking_module.clone();
            self.current_checking_module = Some(im.canon_mod.clone());
            for item in &im.items {
                if let Item::Type(t) = item
                    && let Some(&TypeSymbol::Struct(id)) = self
                        .inline_mod_types
                        .get(&(im.canon_mod.clone(), t.name.clone()))
                {
                    self.ast_path
                        .push(format!("type:{}.{}", im.canon_mod, t.name));
                    let field_tys: Vec<Ty> = self.structs[id.0]
                        .fields
                        .iter()
                        .map(|(_, ty)| ty.clone())
                        .collect();
                    for (idx, field_decl) in t.fields.iter().enumerate() {
                        if let Some(ref def_expr) = field_decl.default {
                            let exp_ty = &field_tys[idx];
                            let typed_def = self.check_expr(def_expr, Some(exp_ty));
                            self.expect_ty_match(
                                exp_ty,
                                &typed_def.ty,
                                typed_def.span,
                                &format!(
                                    "default value for `{}::{}::{}`",
                                    im.canon_mod, t.name, field_decl.name
                                ),
                            );
                            self.struct_defaults[id.0][idx] = Some(typed_def);
                        }
                    }
                    self.ast_path.pop();
                }
            }
            self.current_checking_module = prev_mod;
        }
        for item in std_items.iter().chain(program.items.iter()) {
            if let Item::Type(t) = item
                && let Some(&TypeSymbol::Struct(id)) = self.type_names.get(&t.name)
            {
                self.ast_path.push(format!("type:{}", t.name));
                let field_tys: Vec<Ty> = self.structs[id.0]
                    .fields
                    .iter()
                    .map(|(_, ty)| ty.clone())
                    .collect();
                for (idx, field_decl) in t.fields.iter().enumerate() {
                    if let Some(ref def_expr) = field_decl.default {
                        let exp_ty = &field_tys[idx];
                        let typed_def = self.check_expr(def_expr, Some(exp_ty));
                        self.expect_ty_match(
                            exp_ty,
                            &typed_def.ty,
                            typed_def.span,
                            &format!("default value for `{}::{}`", t.name, field_decl.name),
                        );
                        self.struct_defaults[id.0][idx] = Some(typed_def);
                    }
                }
                self.ast_path.pop();
            }
        }
        self.generate_derive_bodies();

        // Pass 2: Type-check user function bodies, generic templates, imported & stdlib fns, and test blocks.
        let mut functions = Vec::new();
        let mut checked_ids = HashSet::new();
        for (f, fn_id, owner_mod) in &user_fns_to_check {
            if checked_ids.insert(*fn_id) {
                let prev_mod = self.current_checking_module.clone();
                self.current_checking_module = owner_mod.clone();
                let typed_fn = self.check_fn(*fn_id, f);
                self.current_checking_module = prev_mod;
                functions.push(typed_fn);
            }
        }
        for item in &program.items {
            if let Item::Fn(f) = item
                && !f.type_params.is_empty()
            {
                self.check_generic_fn_template(f);
            }
        }
        for im in &inline_decls {
            let prev_mod = self.current_checking_module.clone();
            self.current_checking_module = Some(im.canon_mod.clone());
            for item in &im.items {
                if let Item::Fn(f) = item
                    && !f.type_params.is_empty()
                {
                    self.check_generic_fn_template(f);
                }
            }
            self.current_checking_module = prev_mod;
        }
        for (sf, fn_id) in &std_fns_to_check {
            if checked_ids.insert(*fn_id) {
                let typed_fn = self.check_fn(*fn_id, sf);
                functions.push(typed_fn);
            }
        }
        self.check_custom_impl_bodies();

        // Always type-check all `test "..." { ... }` blocks (with full visibility of private file items).
        let mut tests = Vec::new();
        let mut test_idx = 0usize;
        for item in &program.items {
            if let Item::Test(td) = item {
                let (typed_test, typed_fn) = self.check_test_decl(td, test_idx);
                test_idx += 1;
                checked_ids.insert(typed_fn.id);
                functions.push(typed_fn);
                tests.push(typed_test);
            }
        }

        // Append derived impl bodies, context show helpers, and instantiated generic functions.
        for gf in std::mem::take(&mut self.generated_fns) {
            if checked_ids.insert(gf.id) {
                functions.push(gf);
            }
        }

        // Ensure `functions` vector is sorted by `FnId` so indexing by `FnId.0` always matches.
        functions.sort_by_key(|f| f.id.0);

        // Resolve all unified type variables across every checked function and report any
        // remaining unconstrained type variables (e.g. standalone unused `let xs = [];`).
        for f in &mut functions {
            self.ast_path.push(format!("fn:{}", f.name));
            self.zonk_fn(f);
            self.ast_path.pop();
        }
        self.zonk_tables();

        // Pass 3: Static totality / structural recursion verification (self & mutual recursion).
        self.check_totality(&functions);

        TypedProgram {
            file: self.file.to_string(),
            line_index: self.line_index.clone(),
            structs: self.structs.clone(),
            enums: self.enums.clone(),
            effects: self.effects.clone(),
            extern_fns: self.extern_fns.clone(),
            functions,
            trait_impls: self.trait_impls.clone(),
            tests,
        }
    }

    fn check_test_decl(&mut self, td: &TestDecl, idx: usize) -> (TypedTest, TypedFn) {
        let fn_id = FnId(self.fn_sigs.len());
        let fn_name = format!("__gob_test_{idx}");
        let prev_label = std::mem::replace(&mut self.current_enclosing_fn_label, fn_name.clone());
        self.fn_sigs.push(FnSig {
            id: fn_id,
            name: fn_name.clone(),
            params: vec![],
            ret: Ty::Unit,
            effects: vec![],
            span: td.span,
        });
        self.ast_path.push(format!("test:{}", td.name));
        self.current_effects = STANDARD_HOST_EFFECTS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        self.return_scopes.push(ReturnScope::Fn(Ty::Unit));
        self.push_scope();
        let body = self.check_block(&td.body, Some(&Ty::Unit));
        self.pop_scope();
        self.return_scopes.pop();
        self.expect_ty_match(
            &Ty::Unit,
            &body.ty,
            body.span,
            &format!("test `{}` body", td.name),
        );
        self.current_enclosing_fn_label = prev_label;
        self.ast_path.pop();
        (
            TypedTest {
                name: td.name.clone(),
                fn_id,
                span: td.span,
            },
            TypedFn {
                id: fn_id,
                name: fn_name,
                params: vec![],
                ret_ty: Ty::Unit,
                effects: STANDARD_HOST_EFFECTS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
                failed_err_tys: vec![],
                requires: vec![],
                ensures: vec![],
                body,
                span: td.span,
            },
        )
    }

    fn check_generic_fn_template(&mut self, f: &FnDecl) {
        let prev_tp = self.current_type_params.clone();
        let prev_bounds = self.current_type_param_bounds.clone();
        for gp in &f.type_params {
            self.current_type_params
                .insert(gp.name.clone(), Ty::TypeParam(gp.name.clone()));
            let mut bs = Vec::with_capacity(gp.bounds.len());
            for b in &gp.bounds {
                if self.validate_closed_trait_bound(&b.name, b.span) {
                    bs.push(b.name.clone());
                }
            }
            self.current_type_param_bounds.insert(gp.name.clone(), bs);
        }
        self.ast_path.push(format!("fn:{}", f.name));
        self.current_effects = self.resolve_effect_list(&f.effects).into_iter().collect();
        self.push_scope();
        for p in &f.params {
            let ty = self.resolve_type_expr(&p.ty);
            if p.name != "_" {
                self.define_var(p.name.clone(), ty);
            }
        }
        let ret_ty = self.resolve_type_expr(&f.ret_type);
        let body = self.check_block(&f.body, Some(&ret_ty));
        self.pop_scope();
        self.expect_ty_match(
            &ret_ty,
            &body.ty,
            body.span,
            &format!("return value of `{}`", f.name),
        );
        self.ast_path.pop();
        self.current_type_params = prev_tp;
        self.current_type_param_bounds = prev_bounds;
    }

    fn register_fn_sig(&mut self, f: &FnDecl, is_stdlib: bool) -> Option<FnId> {
        self.register_fn_sig_in_scope(f, is_stdlib, !is_stdlib)
    }

    fn register_fn_sig_in_scope(
        &mut self,
        f: &FnDecl,
        is_stdlib: bool,
        check_entrypoint_main: bool,
    ) -> Option<FnId> {
        self.ast_path.push(format!("fn:{}", f.name));
        let mut params = Vec::new();
        let mut seen_params = HashSet::new();
        for p in &f.params {
            if !seen_params.insert(p.name.clone()) {
                self.diagnostics.push(self.diag(
                    E0204_DUPLICATE_DEFINITION,
                    format!("duplicate parameter `{}` in function `{}`", p.name, f.name),
                    p.span,
                ));
            }
            let ty = self.resolve_type_expr(&p.ty);
            params.push((p.name.clone(), ty));
        }
        let ret = self.resolve_type_expr(&f.ret_type);
        let first_ty = params.first().map(|(_, t)| t);

        // Check first-parameter overlap against existing overloads of `f.name`.
        let existing = self.fn_overloads.get(&f.name).cloned().unwrap_or_default();
        let overlaps = existing.iter().any(|&eid| {
            let esig = &self.fn_sigs[eid.0];
            first_param_overlaps(esig.params.first().map(|(_, t)| t), first_ty)
        });
        if overlaps {
            if !is_stdlib {
                let first_desc = first_ty
                    .map(|t| self.ty_str(t))
                    .unwrap_or_else(|| "()".to_string());
                self.diagnostics.push(
          self
            .diag(
              E0204_DUPLICATE_DEFINITION,
              format!(
                "duplicate or overlapping function definition `{}` for first parameter type `{first_desc}`",
                f.name
              ),
              f.span,
            )
            .with_hint(format!(
              "Overloaded functions must have distinct first-parameter types; otherwise qualify calls with a module or type prefix (e.g. `{first_desc}.{}`).",
              f.name
            )),
        );
            }
            self.ast_path.pop();
            return None;
        }

        if check_entrypoint_main && f.name == "main" {
            if !params.is_empty() {
                self.diagnostics.push(
          self
            .diag(
              E0206_ARITY_MISMATCH,
              "entrypoint `main` must take no parameters (`fn main()` or `fn main() with(...)`)",
              f.span,
            )
            .with_expected("0 parameters")
            .with_actual(format!("{} parameter(s)", params.len())),
        );
            }
            if ret != Ty::Unit && ret != Ty::Error {
                self.diagnostics.push(
          self
            .diag(
              E0202_TYPE_MISMATCH,
              format!(
                "entrypoint `main` must not declare a return type (found `{}`)",
                self.ty_str(&ret)
              ),
              f.ret_type.span,
            )
            .with_expected("`fn main()` or `fn main() with(...)` (Unit return)")
            .with_actual(format!("`-> {}`", self.ty_str(&ret)))
            .with_hint(
              "Remove the return type from `main`. Normal exit returns 0; use `with(Failed[E])` for exit code 1 or `Sys::exit(code)` for a custom exit code.",
            ),
        );
            }
        }
        let effects = self.resolve_effect_list(&f.effects);
        let id = FnId(self.fn_sigs.len());
        // Ensure unique internal symbol names when multiple overloads share a user-facing name.
        let internal_name = if existing.is_empty() {
            f.name.clone()
        } else {
            format!("{}__ov{}", f.name, id.0)
        };
        if let Some((_, Ty::Struct(sid))) = params.first() {
            let tname = self.structs[sid.0].name.clone();
            self.qualified_type_fns
                .entry((tname, f.name.clone()))
                .or_insert(id);
        } else if let Some((_, Ty::Enum(eid))) = params.first() {
            let ename = self.enums[eid.0].name.clone();
            self.qualified_type_fns
                .entry((ename, f.name.clone()))
                .or_insert(id);
        }
        self.fn_overloads
            .entry(f.name.clone())
            .or_default()
            .push(id);
        self.fn_sigs.push(FnSig {
            id,
            name: internal_name,
            params,
            ret,
            effects,
            span: f.span,
        });
        crate::closure::maybe_record_hof_decl(self, id, None, f);
        self.ast_path.pop();
        Some(id)
    }

    /// Records an already-registered `FnId` into its defining external module's export tables.
    fn record_module_fn_export(&mut self, mod_path: &str, f: &FnDecl, id: FnId) {
        self.module_all_fns
            .entry(mod_path.to_string())
            .or_default()
            .entry(f.name.clone())
            .or_default()
            .push(id);
        self.module_pub_fns
            .entry(mod_path.to_string())
            .or_default()
            .entry(f.name.clone())
            .or_default()
            .push(id);
        self.qualified_module_fns
            .entry((mod_path.to_string(), f.name.clone()))
            .or_default()
            .push(id);
        if !self.inline_modules.contains(mod_path)
            && let Some(short) = mod_path.rsplit("::").next()
            && short != mod_path
        {
            self.qualified_module_fns
                .entry((short.to_string(), f.name.clone()))
                .or_default()
                .push(id);
        }
        if mod_path == "std::sys" {
            self.qualified_module_fns
                .entry(("Sys".to_string(), f.name.clone()))
                .or_default()
                .push(id);
        }
    }

    /// Registers a non-explicitly-imported function from an external local module without adding it
    /// to the caller's lexical scope. All module functions are available for Controlled First-Argument ADL
    /// and qualified calls; leading `_` is a naming convention only.
    fn register_module_fn_sig(&mut self, mod_path: &str, f: &FnDecl) -> Option<FnId> {
        self.ast_path.push(format!("fn:{mod_path}.{}", f.name));
        let mut params = Vec::new();
        for p in &f.params {
            let ty = self.resolve_type_expr(&p.ty);
            params.push((p.name.clone(), ty));
        }
        let ret = self.resolve_type_expr(&f.ret_type);
        let effects = self.resolve_effect_list(&f.effects);
        let id = FnId(self.fn_sigs.len());
        let mangled_mod = mod_path.replace("::", "__");
        let internal_name = format!("{mangled_mod}__{}__m{}", f.name, id.0);
        if let Some((_, Ty::Struct(sid))) = params.first() {
            let tname = self.structs[sid.0].name.clone();
            self.qualified_type_fns
                .entry((tname, f.name.clone()))
                .or_insert(id);
        } else if let Some((_, Ty::Enum(eid))) = params.first() {
            let ename = self.enums[eid.0].name.clone();
            self.qualified_type_fns
                .entry((ename, f.name.clone()))
                .or_insert(id);
        } else if let Ty::Struct(sid) = &ret {
            let tname = self.structs[sid.0].name.clone();
            self.qualified_type_fns
                .entry((tname, f.name.clone()))
                .or_insert(id);
        } else if let Ty::Enum(eid) = &ret {
            let ename = self.enums[eid.0].name.clone();
            self.qualified_type_fns
                .entry((ename, f.name.clone()))
                .or_insert(id);
        }
        self.fn_sigs.push(FnSig {
            id,
            name: internal_name,
            params,
            ret,
            effects,
            span: f.span,
        });
        crate::closure::maybe_record_hof_decl(self, id, Some(mod_path.to_string()), f);
        self.record_module_fn_export(mod_path, f, id);
        self.ast_path.pop();
        Some(id)
    }

    /// Records a generic function from a module into its module export tables and
    /// registers `(TypeName, fn_name)` (e.g., `PriorityQueue::new`, `PriorityQueue::push`).
    fn record_generic_module_fn_export(&mut self, mod_path: &str, f: &FnDecl) {
        self.module_all_generic_fns
            .entry(mod_path.to_string())
            .or_default()
            .entry(f.name.clone())
            .or_default()
            .push(f.clone());
        self.module_pub_generic_fns
            .entry(mod_path.to_string())
            .or_default()
            .entry(f.name.clone())
            .or_default()
            .push(f.clone());
        self.qualified_module_generic_fns
            .entry((mod_path.to_string(), f.name.clone()))
            .or_insert_with(|| (mod_path.to_string(), Vec::new()))
            .1
            .push(f.clone());
        if !self.inline_modules.contains(mod_path)
            && let Some(short) = mod_path.rsplit("::").next()
            && short != mod_path
        {
            self.qualified_module_generic_fns
                .entry((short.to_string(), f.name.clone()))
                .or_insert_with(|| (mod_path.to_string(), Vec::new()))
                .1
                .push(f.clone());
        }
        let owner_type = f
            .params
            .first()
            .and_then(|p| match &p.ty.kind {
                TypeExprKind::Named { name, .. } => {
                    Some(name.rsplit("::").next().unwrap_or(name).to_string())
                }
                _ => None,
            })
            .or_else(|| match &f.ret_type.kind {
                TypeExprKind::Named { name, .. } => {
                    Some(name.rsplit("::").next().unwrap_or(name).to_string())
                }
                _ => None,
            });
        if let Some(tname) = owner_type {
            self.qualified_generic_type_fns
                .entry((tname, f.name.clone()))
                .or_insert_with(|| (mod_path.to_string(), f.clone()));
        }
    }

    pub(crate) fn is_std_mod_for_direct_call(&self, mod_path: &str) -> bool {
        matches!(
            mod_path,
            "std::collections::vec"
                | "std::collections::array"
                | "std::collections::slice"
                | "std::string"
                | "std::hasher"
        ) || self.implicit_std_modules.contains(mod_path)
            || self
                .loaded_module_prefixes
                .get(mod_path)
                .is_some_and(|m| m == mod_path)
            || self.current_checking_module.as_deref() == Some(mod_path)
            || self
                .current_checking_module
                .as_deref()
                .and_then(|cm| self.module_imports.get(cm))
                .is_some_and(|s| s.imported_modules.contains(mod_path))
    }

    pub(crate) fn resolve_qualified_type_target(
        &mut self,
        name: &str,
        span: Span,
    ) -> Option<(Option<String>, String)> {
        let Some((raw_mod_part, type_part)) = name.rsplit_once("::") else {
            return Some((None, self.resolve_alias(name).to_string()));
        };
        let resolved_mod = if name.starts_with("std::") {
            let segs: Vec<String> = name.split("::").map(str::to_string).collect();
            if segs.len() < 3 {
                if self.missing_std_spans.insert(span) {
                    self.diagnostics.push(self.diag(
                        E0203_UNDEFINED_SYMBOL,
                        format!("`{name}` is a standard library module, not a type"),
                        span,
                    ));
                }
                return None;
            }
            match resolve_std_module_prefix(&segs, false) {
                Ok(Some((cand, m)))
                    if m == segs.len() - 1 && self.is_std_mod_for_direct_call(&cand) =>
                {
                    Some(cand)
                }
                Ok(Some((cand, _))) => {
                    if self.missing_std_spans.insert(span) {
                        self.diagnostics.push(self.diag(
                            E0203_UNDEFINED_SYMBOL,
                            format!("type `{type_part}` was not found in module `{cand}`"),
                            span,
                        ));
                    }
                    return None;
                }
                Ok(None) => {
                    if !self.missing_std_spans.contains(&span) {
                        self.diagnostics.push(self.diag(
                            E0203_UNDEFINED_SYMBOL,
                            format!("unknown standard library module `{raw_mod_part}`"),
                            span,
                        ));
                    }
                    return None;
                }
                Err(err) => {
                    if !self.missing_std_spans.contains(&span) {
                        self.diagnostics
                            .push(self.diag(E0208_INVALID_OPERATION, err, span));
                    }
                    return None;
                }
            }
        } else {
            self.resolve_module_prefix_in_scope(raw_mod_part)
        };
        let Some(canon_mod) = resolved_mod else {
            let leaf = raw_mod_part.rsplit("::").next().unwrap_or(raw_mod_part);
            self.diagnostics.push(
        self
          .diag(
            E0203_UNDEFINED_SYMBOL,
            format!("module `{raw_mod_part}` is not imported in scope (cannot resolve qualified type `{name}`)"),
            span,
          )
          .with_hint(format!(
            "Import the module first with `use {raw_mod_part};` and write `{leaf}::{type_part}`, or import the type directly with `use {name};` and write `{type_part}`."
          )),
      );
            return None;
        };
        let in_intrinsics = intrinsic_std_exports(&canon_mod).0.contains(&type_part);
        let in_defined = self.type_defining_module.get(type_part).map(String::as_str)
            == Some(canon_mod.as_str())
            || self
                .inline_mod_types
                .contains_key(&(canon_mod.clone(), type_part.to_string()))
            || self
                .inline_mod_generic_types
                .contains_key(&(canon_mod.clone(), type_part.to_string()))
            || self
                .inline_mod_generic_enums
                .contains_key(&(canon_mod.clone(), type_part.to_string()));
        if !in_intrinsics && !in_defined {
            self.diagnostics.push(
        self
          .diag(
            E0203_UNDEFINED_SYMBOL,
            format!("type `{type_part}` was not found in module `{canon_mod}`"),
            span,
          )
          .with_hint(format!(
            "Check the exported types of `{canon_mod}` or remove the `{raw_mod_part}.` qualifier if `{type_part}` comes from another module."
          )),
      );
            return None;
        }
        Some((Some(canon_mod), type_part.to_string()))
    }

    pub(crate) fn resolve_type_expr(&mut self, te: &TypeExpr) -> Ty {
        match &te.kind {
            TypeExprKind::Unit => Ty::Unit,
            TypeExprKind::Never => Ty::Never,
            TypeExprKind::Prim(p) => Ty::from_prim(*p),
            TypeExprKind::ConstInt(_) => {
                self.diagnostics.push(self.diag(
                    E0202_TYPE_MISMATCH,
                    "const integer is only valid as a length argument to `Array[T, N]`",
                    te.span,
                ));
                Ty::Error
            }
            TypeExprKind::Tuple(elems) => {
                Ty::Tuple(elems.iter().map(|e| self.resolve_type_expr(e)).collect())
            }
            TypeExprKind::Fn {
                params,
                ret,
                effects,
            } => Ty::Fn {
                params: params.iter().map(|p| self.resolve_type_expr(p)).collect(),
                ret: Box::new(self.resolve_type_expr(ret)),
                effects: self.resolve_effect_list(effects),
            },
            TypeExprKind::Named { name, args } => {
                if name == "Self"
                    && let Some(self_ty) = &self.current_self_ty
                {
                    return self_ty.clone();
                }
                if args.is_empty()
                    && let Some(tp_ty) = self.current_type_params.get(name)
                {
                    return tp_ty.clone();
                }
                let Some((qual_mod, canonical)) = self.resolve_qualified_type_target(name, te.span)
                else {
                    return Ty::Error;
                };
                match canonical.as_str() {
                    "String" => {
                        if !args.is_empty() {
                            self.diagnostics.push(self.diag(
                                E0206_ARITY_MISMATCH,
                                format!("`String` takes 0 type arguments, found {}", args.len()),
                                te.span,
                            ));
                        }
                        Ty::String
                    }
                    "Option" => self.resolve_unary_generic("Option", args, te.span, |t| {
                        Ty::Option(Box::new(t))
                    }),
                    "Vec" => {
                        self.resolve_unary_generic("Vec", args, te.span, |t| Ty::Vec(Box::new(t)))
                    }
                    "Slice" => self
                        .resolve_unary_generic("Slice", args, te.span, |t| Ty::Slice(Box::new(t))),
                    "Deque" => self
                        .resolve_unary_generic("Deque", args, te.span, |t| Ty::Deque(Box::new(t))),
                    "Set" => {
                        self.resolve_unary_generic("Set", args, te.span, |t| Ty::Set(Box::new(t)))
                    }
                    "Heap" => {
                        self.resolve_unary_generic("Heap", args, te.span, |t| Ty::Heap(Box::new(t)))
                    }
                    "Arena" => self
                        .resolve_unary_generic("Arena", args, te.span, |t| Ty::Arena(Box::new(t))),
                    "Id" => {
                        self.resolve_unary_generic("Id", args, te.span, |t| Ty::Id(Box::new(t)))
                    }
                    "Grid" => {
                        self.resolve_unary_generic("Grid", args, te.span, |t| Ty::Grid(Box::new(t)))
                    }
                    "SoaVec" => {
                        let t = self.resolve_unary_generic("SoaVec", args, te.span, |t| {
                            Ty::SoaVec(Box::new(t))
                        });
                        if let Ty::SoaVec(inner) = &t
                            && !matches!(**inner, Ty::Error)
                        {
                            self.check_soa_vec_elem(inner, te.span);
                        }
                        t
                    }
                    "NonEmpty" => self.resolve_unary_generic("NonEmpty", args, te.span, |t| {
                        Ty::NonEmpty(Box::new(t))
                    }),
                    "Range" => self
                        .resolve_unary_generic("Range", args, te.span, |t| Ty::Range(Box::new(t))),
                    "RawPtr" => {
                        if !args.is_empty() {
                            self.diagnostics.push(self.diag(
                                E0206_ARITY_MISMATCH,
                                format!("`RawPtr` takes 0 type arguments, found {}", args.len()),
                                te.span,
                            ));
                        }
                        Ty::RawPtr
                    }
                    "ManagedPtr" => {
                        if !args.is_empty() {
                            self.diagnostics.push(self.diag(
                                E0206_ARITY_MISMATCH,
                                format!(
                                    "`ManagedPtr` takes 0 type arguments, found {}",
                                    args.len()
                                ),
                                te.span,
                            ));
                        }
                        Ty::ManagedPtr
                    }
                    "BigInt" => {
                        if !args.is_empty() {
                            self.diagnostics.push(self.diag(
                                E0206_ARITY_MISMATCH,
                                format!("`BigInt` takes 0 type arguments, found {}", args.len()),
                                te.span,
                            ));
                        }
                        Ty::BigInt
                    }
                    "Regex" => {
                        if !args.is_empty() {
                            self.diagnostics.push(self.diag(
                                E0206_ARITY_MISMATCH,
                                format!("`Regex` takes 0 type arguments, found {}", args.len()),
                                te.span,
                            ));
                        }
                        Ty::Regex
                    }
                    "SqliteDb" => {
                        if !args.is_empty() {
                            self.diagnostics.push(self.diag(
                                E0206_ARITY_MISMATCH,
                                format!("`SqliteDb` takes 0 type arguments, found {}", args.len()),
                                te.span,
                            ));
                        }
                        Ty::SqliteDb
                    }
                    "PgClient" => {
                        if !args.is_empty() {
                            self.diagnostics.push(self.diag(
                                E0206_ARITY_MISMATCH,
                                format!("`PgClient` takes 0 type arguments, found {}", args.len()),
                                te.span,
                            ));
                        }
                        Ty::PgClient
                    }
                    "HobHandle" => {
                        if !args.is_empty() {
                            self.diagnostics.push(self.diag(
                                E0206_ARITY_MISMATCH,
                                format!("`HobHandle` takes 0 type arguments, found {}", args.len()),
                                te.span,
                            ));
                        }
                        Ty::HobHandle
                    }
                    "Hasher" => {
                        if !args.is_empty() {
                            self.diagnostics.push(self.diag(
                                E0206_ARITY_MISMATCH,
                                format!("`Hasher` takes 0 type arguments, found {}", args.len()),
                                te.span,
                            ));
                        }
                        Ty::Hasher
                    }
                    "OutBuf" => self.resolve_unary_generic("OutBuf", args, te.span, |t| {
                        Ty::OutBuf(Box::new(t))
                    }),
                    "Map" => self.resolve_binary_generic("Map", args, te.span, |k, v| {
                        Ty::Map(Box::new(k), Box::new(v))
                    }),
                    "SortedMap" => {
                        self.resolve_binary_generic("SortedMap", args, te.span, |k, v| {
                            Ty::SortedMap(Box::new(k), Box::new(v))
                        })
                    }
                    "Result" => self.resolve_binary_generic("Result", args, te.span, |ok, err| {
                        Ty::Result(Box::new(ok), Box::new(err))
                    }),
                    "Step" => {
                        self.resolve_unary_generic("Step", args, te.span, |t| Ty::Step(Box::new(t)))
                    }
                    "RangeFrom" => self.resolve_unary_generic("RangeFrom", args, te.span, |t| {
                        Ty::RangeFrom(Box::new(t))
                    }),
                    "Array" => {
                        if args.len() != 2 {
                            self.diagnostics.push(
                self
                  .diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                      "`Array[T, N]` expects 2 arguments (element type and length), found {}",
                      args.len()
                    ),
                    te.span,
                  )
                  .with_expected("2")
                  .with_actual(args.len().to_string()),
              );
                            return Ty::Error;
                        }
                        let elem = self.resolve_type_expr(&args[0]);
                        let len = match args[1].kind {
                            TypeExprKind::ConstInt(n) => n,
                            _ => {
                                self.diagnostics.push(
                  self
                    .diag(
                      E0202_TYPE_MISMATCH,
                      "second argument to `Array[T, N]` must be a non-negative integer length",
                      args[1].span,
                    )
                    .with_expected("const integer length"),
                );
                                return Ty::Error;
                            }
                        };
                        Ty::Array(Box::new(elem), len)
                    }
                    other => {
                        let gen_type_decl = if let Some(ref qm) = qual_mod {
                            self.lookup_generic_type_in_module(qm, other)
                        } else {
                            self.lookup_generic_type_in_scope(other)
                        };
                        if let Some(decl) = gen_type_decl {
                            if args.len() != decl.type_params.len() {
                                self.diagnostics.push(
                  self
                    .diag(
                      E0206_ARITY_MISMATCH,
                      format!(
                        "generic type `{other}` expects {} type argument(s), found {}",
                        decl.type_params.len(),
                        args.len()
                      ),
                      te.span,
                    )
                    .with_expected(decl.type_params.len().to_string())
                    .with_actual(args.len().to_string()),
                );
                                return Ty::Error;
                            }
                            let resolved_args: Vec<Ty> =
                                args.iter().map(|a| self.resolve_type_expr(a)).collect();
                            let key = (other.to_string(), resolved_args.clone());
                            if let Some(&id) = self.generic_struct_instances.get(&key) {
                                return Ty::Struct(id);
                            }
                            let id = TypeId(self.structs.len());
                            let arg_strs: Vec<String> =
                                resolved_args.iter().map(|t| self.ty_str(t)).collect();
                            let inst_name = format!("{other}[{}]", arg_strs.join(", "));
                            self.structs.push(StructDef {
                                id,
                                name: inst_name,
                                fields: Vec::new(),
                                is_c_repr: decl.derives.iter().any(|d| d == "CRepr"),
                                span: decl.span,
                            });
                            self.struct_defaults.push(vec![None; decl.fields.len()]);
                            self.generic_struct_instances.insert(key, id);

                            let saved_params = std::mem::take(&mut self.current_type_params);
                            for (gp, arg_ty) in decl.type_params.iter().zip(resolved_args.iter()) {
                                self.current_type_params
                                    .insert(gp.name.clone(), arg_ty.clone());
                            }
                            let fields: Vec<(String, Ty)> = decl
                                .fields
                                .iter()
                                .map(|f| (f.name.clone(), self.resolve_type_expr(&f.ty)))
                                .collect();
                            self.current_type_params = saved_params;
                            self.structs[id.0].fields = fields;
                            return Ty::Struct(id);
                        }
                        let gen_enum_decl = if let Some(ref qm) = qual_mod {
                            self.lookup_generic_enum_in_module(qm, other)
                        } else {
                            self.lookup_generic_enum_in_scope(other)
                        };
                        if let Some(decl) = gen_enum_decl {
                            if args.len() != decl.type_params.len() {
                                self.diagnostics.push(
                  self
                    .diag(
                      E0206_ARITY_MISMATCH,
                      format!(
                        "generic enum `{other}` expects {} type argument(s), found {}",
                        decl.type_params.len(),
                        args.len()
                      ),
                      te.span,
                    )
                    .with_expected(decl.type_params.len().to_string())
                    .with_actual(args.len().to_string()),
                );
                                return Ty::Error;
                            }
                            let resolved_args: Vec<Ty> =
                                args.iter().map(|a| self.resolve_type_expr(a)).collect();
                            let key = (other.to_string(), resolved_args.clone());
                            if let Some(&id) = self.generic_enum_instances.get(&key) {
                                return Ty::Enum(id);
                            }
                            let id = EnumId(self.enums.len());
                            let arg_strs: Vec<String> =
                                resolved_args.iter().map(|t| self.ty_str(t)).collect();
                            let inst_name = format!("{other}[{}]", arg_strs.join(", "));
                            self.enums.push(EnumDef {
                                id,
                                name: inst_name,
                                variants: Vec::new(),
                                span: decl.span,
                            });
                            self.generic_enum_instances.insert(key, id);

                            let saved_params = std::mem::take(&mut self.current_type_params);
                            for (gp, arg_ty) in decl.type_params.iter().zip(resolved_args.iter()) {
                                self.current_type_params
                                    .insert(gp.name.clone(), arg_ty.clone());
                            }
                            let variants: Vec<VariantDef> = decl
                                .variants
                                .iter()
                                .enumerate()
                                .map(|(idx, v)| VariantDef {
                                    tag: idx as u32,
                                    name: v.name.clone(),
                                    field_names: v
                                        .payloads
                                        .iter()
                                        .map(|pf| pf.name.clone())
                                        .collect(),
                                    payloads: v
                                        .payloads
                                        .iter()
                                        .map(|pf| self.resolve_type_expr(&pf.ty))
                                        .collect(),
                                    span: v.span,
                                })
                                .collect();
                            self.current_type_params = saved_params;
                            self.enums[id.0].variants = variants;
                            return Ty::Enum(id);
                        }
                        let sym_opt = if let Some(ref qm) = qual_mod {
                            self.lookup_type_symbol_in_module(qm, other)
                        } else {
                            self.lookup_type_symbol_in_scope(other)
                        };
                        match sym_opt {
                            Some(TypeSymbol::Struct(id)) => Ty::Struct(id),
                            Some(TypeSymbol::Enum(id)) => Ty::Enum(id),
                            None => {
                                self.diagnostics.push(
                                    self.diag(
                                        E0203_UNDEFINED_SYMBOL,
                                        format!("undefined type `{name}`"),
                                        te.span,
                                    )
                                    .with_hint(format!(
                                        "Declare `type {name} = (...);` or `enum {name} {{ ... }}`."
                                    )),
                                );
                                Ty::Error
                            }
                        }
                    }
                }
            }
        }
    }

    fn resolve_unary_generic(
        &mut self,
        name: &str,
        args: &[TypeExpr],
        span: Span,
        build: impl FnOnce(Ty) -> Ty,
    ) -> Ty {
        if args.len() != 1 {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!("`{name}` expects 1 type argument, found {}", args.len()),
                    span,
                )
                .with_expected("1")
                .with_actual(args.len().to_string()),
            );
            return Ty::Error;
        }
        build(self.resolve_type_expr(&args[0]))
    }

    fn resolve_binary_generic(
        &mut self,
        name: &str,
        args: &[TypeExpr],
        span: Span,
        build: impl FnOnce(Ty, Ty) -> Ty,
    ) -> Ty {
        if args.len() != 2 {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!("`{name}` expects 2 type arguments, found {}", args.len()),
                    span,
                )
                .with_expected("2")
                .with_actual(args.len().to_string()),
            );
            return Ty::Error;
        }
        let a = self.resolve_type_expr(&args[0]);
        let b = self.resolve_type_expr(&args[1]);
        build(a, b)
    }

    pub(crate) fn check_fn(&mut self, fn_id: FnId, decl: &FnDecl) -> TypedFn {
        let sig = self.fn_sigs[fn_id.0].clone();
        let prev_label = std::mem::replace(&mut self.current_enclosing_fn_label, sig.name.clone());
        self.ast_path.push(format!("fn:{}", sig.name));
        let (requires, ensures) = self.check_fn_contracts(
            &sig.name,
            &sig.params,
            &sig.ret,
            &decl.requires,
            &decl.ensures,
        );
        self.current_effects = sig.effects.iter().cloned().collect();
        let prev_guard = self.in_guard_block;
        self.in_guard_block = false;
        let prev_hof_tmpl = self.checking_hof_template;
        self.checking_hof_template = self.hof_fn_decls.contains_key(&fn_id);
        self.push_scope();
        for (pname, pty) in &sig.params {
            if let Some(pdecl) = decl.params.iter().find(|p| p.name == *pname) {
                let _ = self.check_forbidden_shadow(pname, "parameter", pdecl.span, false);
            }
            self.define_var(pname.clone(), pty.clone());
        }

        self.return_scopes.push(ReturnScope::Fn(sig.ret.clone()));
        let body = self.check_block(&decl.body, Some(&sig.ret));
        self.return_scopes.pop();
        self.expect_ty_match(&sig.ret, &body.ty, body.span, "function return value");

        self.pop_scope();
        self.checking_hof_template = prev_hof_tmpl;
        self.in_guard_block = prev_guard;
        self.current_effects.clear();
        self.current_enclosing_fn_label = prev_label;
        self.ast_path.pop();

        let mut failed_err_tys = Vec::new();
        for eff in &sig.effects {
            if let Some(ety) = self.failed_effect_tys.get(eff)
                && !failed_err_tys.contains(ety)
            {
                failed_err_tys.push(ety.clone());
            }
        }

        TypedFn {
            id: fn_id,
            name: sig.name,
            params: sig.params,
            ret_ty: sig.ret,
            effects: sig.effects,
            failed_err_tys,
            requires,
            ensures,
            body,
            span: decl.span,
        }
    }

    pub(crate) fn check_block(&mut self, block: &Block, expected: Option<&Ty>) -> TypedBlock {
        self.ast_path.push("block".to_string());
        self.push_scope();
        self.local_fn_scopes.push(HashMap::new());

        // Pass 1: Hoist all non-capturing local `fn` declarations in this block
        // (enabling forward calls, self-recursion, and mutual recursion within the block).
        // Also record same-block `let` bindings declared before each local `fn` so references
        // report a crisp non-capturing diagnostic (`E0208_INVALID_OPERATION`).
        let mut hoisted_local_fns: Vec<(FnId, FnDecl, HashSet<String>)> = Vec::new();
        let mut prior_block_lets: HashSet<String> = HashSet::new();
        for stmt in &block.stmts {
            if let Stmt::Let { pattern, .. } = stmt {
                Self::collect_pattern_var_names(pattern, &mut prior_block_lets);
                continue;
            }
            if let Stmt::Fn(f) = stmt {
                if !f.type_params.is_empty() {
                    self.diagnostics.push(
            self
              .diag(
                E0208_INVALID_OPERATION,
                format!("generic type parameters are not yet supported on local `fn {}`", f.name),
                f.span,
              )
              .with_hint("Give the local `fn` concrete parameter/return types, or hoist it to module scope as a generic `fn`."),
          );
                    continue;
                }
                if self
                    .local_fn_scopes
                    .last()
                    .is_some_and(|s| s.contains_key(&f.name))
                {
                    self.diagnostics.push(self.diag(
                        E0204_DUPLICATE_DEFINITION,
                        format!(
                            "duplicate local function definition `{}` in the same block",
                            f.name
                        ),
                        f.span,
                    ));
                    continue;
                }
                let _ = self.check_forbidden_shadow(&f.name, "local `fn`", f.span, false);
                let prev_tp = std::mem::take(&mut self.current_type_params);
                let prev_bounds = std::mem::take(&mut self.current_type_param_bounds);
                let mut params = Vec::new();
                let mut seen_params = HashSet::new();
                for p in &f.params {
                    if !seen_params.insert(p.name.clone()) {
                        self.diagnostics.push(self.diag(
                            E0204_DUPLICATE_DEFINITION,
                            format!(
                                "duplicate parameter `{}` in local function `{}`",
                                p.name, f.name
                            ),
                            p.span,
                        ));
                    }
                    params.push((p.name.clone(), self.resolve_type_expr(&p.ty)));
                }
                let ret = self.resolve_type_expr(&f.ret_type);
                let effects = self.resolve_effect_list(&f.effects);
                self.current_type_params = prev_tp;
                self.current_type_param_bounds = prev_bounds;

                let id = FnId(self.fn_sigs.len());
                let mangled_name = format!(
                    "{}__local_{}__{}",
                    self.current_enclosing_fn_label, f.name, id.0
                );
                self.fn_sigs.push(FnSig {
                    id,
                    name: mangled_name,
                    params,
                    ret,
                    effects,
                    span: f.span,
                });
                if let Some(top) = self.local_fn_scopes.last_mut() {
                    top.insert(f.name.clone(), id);
                }
                crate::closure::maybe_record_hof_decl(self, id, None, f);
                hoisted_local_fns.push((id, f.clone(), prior_block_lets.clone()));
            }
        }

        // Pass 2: Check hoisted local `fn` bodies with isolated local values, effects, and outer `[T]`.
        if !hoisted_local_fns.is_empty() {
            let mut base_outer_vars: HashSet<String> = self.local_fn_outer_vars.clone();
            for scope in &self.scopes {
                for k in scope.keys() {
                    base_outer_vars.insert(k.clone());
                }
            }
            for (local_id, local_decl, prior_lets) in hoisted_local_fns {
                let mut outer_var_names = base_outer_vars.clone();
                outer_var_names.extend(prior_lets);
                let saved_scopes = std::mem::take(&mut self.scopes);
                let saved_outer_vars =
                    std::mem::replace(&mut self.local_fn_outer_vars, outer_var_names);
                let saved_effects = std::mem::take(&mut self.current_effects);
                let saved_capture = std::mem::take(&mut self.failed_capture_stack);
                let saved_tp = std::mem::take(&mut self.current_type_params);
                let saved_bounds = std::mem::take(&mut self.current_type_param_bounds);
                let saved_self = self.current_self_ty.take();

                let typed_local = self.check_fn(local_id, &local_decl);
                self.generated_fns.push(typed_local);

                self.scopes = saved_scopes;
                self.local_fn_outer_vars = saved_outer_vars;
                self.current_effects = saved_effects;
                self.failed_capture_stack = saved_capture;
                self.current_type_params = saved_tp;
                self.current_type_param_bounds = saved_bounds;
                self.current_self_ty = saved_self;
            }
        }

        let mut typed_stmts = Vec::new();
        let mut diverged = false;
        for stmt in &block.stmts {
            match stmt {
                Stmt::Fn(_) => {}
                Stmt::Let {
                    pattern,
                    ty,
                    value,
                    span,
                } => {
                    let ann_ty = ty.as_ref().map(|t| self.resolve_type_expr(t));
                    let typed_val = self.check_expr(value, ann_ty.as_ref());
                    let val_ty_resolved = self.resolve_ty(&typed_val.ty);
                    if val_ty_resolved == Ty::Never {
                        diverged = true;
                    }
                    let bind_ty = if let Some(expected_ty) = ann_ty {
                        self.expect_ty_match(
                            &expected_ty,
                            &typed_val.ty,
                            typed_val.span,
                            "`let` initializer",
                        );
                        expected_ty
                    } else {
                        typed_val.ty.clone()
                    };
                    let typed_pat = self.check_pattern(pattern, &bind_ty);
                    if let Ty::FusedStream(_) = val_ty_resolved {
                        self.diagnostics.push(
                            self.diag(
                                E0208_INVALID_OPERATION,
                                "fused stream is transient and cannot be stored in a `let` binding",
                                *span,
                            )
                            .with_hint(
                                "Terminate the chain with `.write_col(...)`, `.write_vec(...)`, `.fold(...)`, or `.sum()`.",
                            ),
                        );
                    }
                    if let Ty::FusedRecipe(ref r) = val_ty_resolved {
                        if matches!(typed_val.kind, TypedExprKind::Var(_)) {
                            self.diagnostics.push(
                self
                  .diag(
                    E0208_INVALID_OPERATION,
                    "cannot alias or rebind a fused recipe variable",
                    *span,
                  )
                  .with_hint("Consume the fused recipe directly where it is bound, or materialize with `.collect()` to reuse it."),
              );
                        } else if let TypedPatternKind::Var(ref vname) = typed_pat.kind {
                            self.define_recipe_binding(vname.clone(), (**r).clone());
                        } else if !matches!(typed_pat.kind, TypedPatternKind::Wildcard) {
                            self.diagnostics.push(
                                self.diag(
                                    E0208_INVALID_OPERATION,
                                    "fused recipe must be bound to a simple identifier",
                                    *span,
                                )
                                .with_hint(
                                    "Bind with `let name = ...;` or materialize with `.collect()`.",
                                ),
                            );
                        }
                    }
                    if let TypedPatternKind::Var(ref vname) = typed_pat.kind
                        && let TypedExprKind::FnRef(fid) = typed_val.kind
                    {
                        self.record_fn_ref_alias(vname.clone(), fid);
                    }
                    typed_stmts.push(TypedStmt::Let {
                        pattern: typed_pat,
                        value: typed_val,
                        span: *span,
                    });
                }
                Stmt::Guard { cond, span } => {
                    let typed_cond = self.check_expr(cond, Some(&Ty::Bool));
                    self.expect_ty_match(
                        &Ty::Bool,
                        &typed_cond.ty,
                        typed_cond.span,
                        "`guard` condition",
                    );
                    if self.in_guard_block {
                        typed_stmts.push(TypedStmt::Guard {
                            cond: typed_cond,
                            span: *span,
                        });
                    } else {
                        self.diagnostics.push(
              self
                .diag(
                  E0106_INVALID_GUARD_CONTEXT,
                  "`guard` is only allowed inside callbacks of `collect`, `each`, `eachb`, `fold`, `foldb`, `scan`, or `scanb`",
                  *span,
                )
                .with_hint("Use an explicit `if ... { ... } else { ... }` expression here."),
            );
                    }
                }
                Stmt::Expr { expr, span } => {
                    let typed_expr = self.check_expr(expr, None);
                    if self.resolve_ty(&typed_expr.ty) == Ty::Never {
                        diverged = true;
                    }
                    typed_stmts.push(TypedStmt::Expr {
                        expr: typed_expr,
                        span: *span,
                    });
                }
            }
        }

        let (typed_tail, block_ty) = if let Some(tail_expr) = &block.tail {
            let typed = self.check_expr(tail_expr, expected);
            let ty = typed.ty.clone();
            (Some(Box::new(typed)), ty)
        } else if diverged {
            (None, Ty::Never)
        } else {
            (None, Ty::Unit)
        };

        self.local_fn_scopes.pop();
        self.pop_scope();
        self.ast_path.pop();

        TypedBlock {
            stmts: typed_stmts,
            tail: typed_tail,
            ty: block_ty,
            span: block.span,
        }
    }

    pub(crate) fn check_expr(&mut self, expr: &Expr, expected: Option<&Ty>) -> TypedExpr {
        let resolved_expected = expected.map(|t| self.resolve_ty(t));
        let expected = resolved_expected.as_ref();
        if let Some(Ty::Option(inner)) = expected
            && !matches!(inner.as_ref(), Ty::Option(_) | Ty::Unknown | Ty::Var(_))
        {
            let is_explicit_option = matches!(
              &expr.kind,
              ExprKind::EnumCtor { enum_name, .. } if enum_name == "Option"
            );
            let is_control_or_hole = matches!(
                &expr.kind,
                ExprKind::If { .. }
                    | ExprKind::Match { .. }
                    | ExprKind::Handle { .. }
                    | ExprKind::Block(_)
                    | ExprKind::Hole(_)
            ) || matches!(
              &expr.kind,
              ExprKind::Call { callee, .. }
                if matches!(&callee.kind, ExprKind::Var(n) if n == "Failed::raise" || n == "Failed::fail" || n == "context" || n == "Async::timeout")
            );

            if !is_explicit_option && !is_control_or_hole {
                let is_non_option_literal = matches!(
                    &expr.kind,
                    ExprKind::IntLit(_, _)
                        | ExprKind::FloatLit(_, _)
                        | ExprKind::CharLit(_)
                        | ExprKind::BoolLit(_)
                        | ExprKind::StringLit(_)
                        | ExprKind::UnitLit
                        | ExprKind::Tuple(_)
                        | ExprKind::ArrayLit(_)
                );

                let inner_checked = if is_non_option_literal {
                    self.check_expr_inner(expr, Some(inner.as_ref()))
                } else {
                    self.check_expr_inner(expr, None)
                };

                if inner_checked.ty == *inner.as_ref() && inner_checked.ty != Ty::Never {
                    let span = inner_checked.span;
                    return TypedExpr {
                        kind: TypedExprKind::OptionSome(Box::new(inner_checked)),
                        ty: Ty::Option(inner.clone()),
                        span,
                    };
                }
                return inner_checked;
            }
        }

        let out = self.check_expr_inner(expr, expected);
        if let Some(exp) = expected {
            crate::closure::coerce_closure_if_expected_fn(self, out, exp)
        } else {
            out
        }
    }

    fn check_expr_inner(&mut self, expr: &Expr, expected: Option<&Ty>) -> TypedExpr {
        let span = expr.span;
        match &expr.kind {
            ExprKind::IntLit(v, suffix) => {
                if let Some(p) = suffix {
                    let ty = Ty::from_prim(*p);
                    self.validate_int_bounds(&ty, Some(*v), Some(span), None, None, span);
                    return TypedExpr {
                        kind: TypedExprKind::IntLit(*v as i64),
                        ty,
                        span,
                    };
                }
                let exp_head = expected.map(|t| self.resolve_head(t));
                if let Some(ref exp_ty) = exp_head
                    && exp_ty.is_integer()
                {
                    self.validate_int_bounds(exp_ty, Some(*v), Some(span), None, None, span);
                    return TypedExpr {
                        kind: TypedExprKind::IntLit(*v as i64),
                        ty: exp_ty.clone(),
                        span,
                    };
                }
                let var_ty = self.fresh_int_var(Some(*v), Some(span), None, None, span);
                TypedExpr {
                    kind: TypedExprKind::IntLit(*v as i64),
                    ty: var_ty,
                    span,
                }
            }
            ExprKind::FloatLit(v, suffix) => {
                let ty = match suffix {
                    Some(PrimType::F32) => Ty::F32,
                    Some(PrimType::F64) => Ty::F64,
                    _ => match expected {
                        Some(Ty::F32) => Ty::F32,
                        _ => Ty::F64,
                    },
                };
                TypedExpr {
                    kind: TypedExprKind::FloatLit(*v),
                    ty,
                    span,
                }
            }
            ExprKind::CharLit(c) => TypedExpr {
                kind: TypedExprKind::CharLit(*c),
                ty: Ty::Char,
                span,
            },
            ExprKind::BoolLit(v) => TypedExpr {
                kind: TypedExprKind::BoolLit(*v),
                ty: Ty::Bool,
                span,
            },
            ExprKind::StringLit(s) => TypedExpr {
                kind: TypedExprKind::StringLit(s.clone()),
                ty: Ty::String,
                span,
            },
            ExprKind::StringInterp(parts) => self.check_string_interp_expr(parts, span),
            ExprKind::UnitLit => {
                if let Some(Ty::Struct(type_id)) = expected {
                    let type_id = *type_id;
                    let defaults = self.struct_defaults[type_id.0].clone();
                    if defaults.iter().all(Option::is_some) {
                        let fields = defaults.into_iter().map(Option::unwrap).collect();
                        return TypedExpr {
                            kind: TypedExprKind::NominalTuple { type_id, fields },
                            ty: Ty::Struct(type_id),
                            span,
                        };
                    }
                }
                TypedExpr {
                    kind: TypedExprKind::UnitLit,
                    ty: Ty::Unit,
                    span,
                }
            }
            ExprKind::Hole(name) => self.check_hole_expr(name.as_deref(), expected, span),
            ExprKind::Lambda(lam) => self.check_lambda_expr_arm(lam, expected, span),
            ExprKind::Var(name) => self.check_var_expr(name, expected, span),
            ExprKind::Tuple(elems) => self.check_tuple_expr(elems, expected, span),
            ExprKind::ArrayLit(elems) => self.check_array_lit_expr(elems, expected, span),
            ExprKind::Try(inner) => self.check_try_expr(inner, expected, span),
            ExprKind::Index { base, index } => self.check_index_expr(base, index, span),
            ExprKind::Range {
                start,
                end,
                inclusive,
            } => self.check_range_expr(start, end, *inclusive, expected, span),
            ExprKind::RangeFrom { start } => self.check_range_from_expr(start, expected, span),
            ExprKind::EnumCtor {
                enum_name,
                variant_name,
                args,
                arg_labels,
            } => {
                self.check_enum_ctor_arm(enum_name, variant_name, args, arg_labels, expected, span)
            }
            ExprKind::TypeCtor {
                type_name,
                type_args,
                args,
                arg_labels,
            } => self.check_type_ctor_expr(type_name, type_args, args, arg_labels, expected, span),
            ExprKind::Conv { kind, target, expr } => self.check_conv(*kind, target, expr, span),
            ExprKind::Cast { expr, target } => self.check_cast_expr(expr, target, span),
            ExprKind::Unary { op, operand } => self.check_unary_expr(op, operand, expected, span),
            ExprKind::Binary { op, lhs, rhs } => self.check_binary(*op, lhs, rhs, expected, span),
            ExprKind::Call {
                callee,
                type_args,
                args,
                arg_labels,
            } => self.check_call(callee, type_args, args, arg_labels, expected, span),
            ExprKind::Path(segments) => self.check_path_expr(segments, span),
            ExprKind::FieldAccess { base, field } => {
                self.check_field_access_expr(base, field, span)
            }
            ExprKind::TupleIndex { base, index } => self.check_tuple_index_expr(base, *index, span),
            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => self.check_if_expr(cond, then_branch, else_branch, expected, span),
            ExprKind::Match { scrutinee, arms } => {
                self.check_match_expr(scrutinee, arms, expected, span)
            }
            ExprKind::Handle { body, arms } => self.check_handle_expr(body, arms, expected, span),
            ExprKind::Block(b) => {
                let tb = self.check_block(b, expected);
                let ty = tb.ty.clone();
                TypedExpr {
                    kind: TypedExprKind::Block(tb),
                    ty,
                    span,
                }
            }
            ExprKind::Return(val_opt) => self.check_return_expr(val_opt.as_ref(), span),
        }
    }

    #[inline(never)]
    fn check_string_interp_expr(&mut self, parts: &[InterpPart], span: Span) -> TypedExpr {
        let mut typed_parts = Vec::with_capacity(parts.len());
        for part in parts {
            match part {
                InterpPart::Literal(lit) => typed_parts.push(TypedInterpPart::Literal(lit.clone())),
                InterpPart::Expr(inner) => {
                    let te = self.check_expr(inner, None);
                    let shown = self.build_show_expr(te, inner.span);
                    typed_parts.push(TypedInterpPart::ShowExpr(Box::new(shown)));
                }
            }
        }
        TypedExpr {
            kind: TypedExprKind::StringInterp { parts: typed_parts },
            ty: Ty::String,
            span,
        }
    }

    #[inline(never)]
    fn check_hole_expr(
        &mut self,
        name: Option<&str>,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let hole_label = name.as_deref().unwrap_or("_");
        let exp_str = expected
            .map(|t| self.ty_str(t))
            .unwrap_or_else(|| "<inferred>".to_string());
        let suggestions = self.collect_hole_suggestions(expected);
        let hint = if suggestions.is_empty() {
            self.collect_bindings_hint()
        } else {
            format!("Matching in-scope candidates: {}", suggestions.join(", "))
        };
        self.diagnostics.push(
            self.diag(
                E0501_TYPED_HOLE,
                format!("typed hole `?{hole_label}` encountered"),
                span,
            )
            .with_expected(exp_str)
            .with_suggestions(suggestions)
            .with_hint(hint),
        );
        TypedExpr {
            kind: TypedExprKind::Error,
            ty: expected.cloned().unwrap_or(Ty::Error),
            span,
        }
    }

    #[inline(never)]
    fn check_lambda_expr_arm(
        &mut self,
        lam: &Lambda,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let captures = crate::closure::collect_lambda_free_vars(self, lam);
        if let Some(Ty::Fn {
            params,
            ret,
            effects,
        }) = expected
        {
            if !captures.is_empty() {
                return self.check_erased_lambda(lam, captures, params, ret, effects, span);
            }
            let prev_effects = self.current_effects.clone();
            self.current_effects = effects.iter().cloned().collect();
            let typed_lam = self.check_lambda(lam, params.clone(), Some(ret), false);
            self.current_effects = prev_effects;
            self.expect_ty_match(
                ret,
                &typed_lam.body.ty,
                typed_lam.body.span,
                "lambda return value",
            );
            let fn_id = FnId(self.fn_sigs.len());
            let fn_name = format!("__lambda_{}", fn_id.0);
            self.fn_sigs.push(FnSig {
                id: fn_id,
                name: fn_name.clone(),
                params: typed_lam.params.clone(),
                ret: (**ret).clone(),
                effects: effects.clone(),
                span,
            });
            self.generated_fns.push(TypedFn {
                id: fn_id,
                name: fn_name,
                params: typed_lam.params,
                ret_ty: (**ret).clone(),
                effects: effects.clone(),
                failed_err_tys: vec![],
                requires: vec![],
                ensures: vec![],
                body: typed_lam.body,
                span,
            });
            return TypedExpr {
                kind: TypedExprKind::FnRef(fn_id),
                ty: Ty::Fn {
                    params: params.clone(),
                    ret: ret.clone(),
                    effects: effects.clone(),
                },
                span,
            };
        }
        return self.check_standalone_lambda(lam, span);
    }

    #[inline(never)]
    fn check_var_expr(&mut self, name: &String, expected: Option<&Ty>, span: Span) -> TypedExpr {
        if let Some(ty) = self.lookup_var(name) {
            if matches!(ty, Ty::FusedRecipe(_)) {
                self.diagnostics.push(
          self
            .diag(
              E0208_INVALID_OPERATION,
              format!("fused recipe `{name}` is local-only and single-use; it cannot escape, be aliased, or be stored"),
              span,
            )
            .with_hint("Consume it once with a traversal consumer (e.g. `.find(...)`, `.sum()`, or `.collect()`)."),
        );
                return TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                };
            }
            TypedExpr {
                kind: TypedExprKind::Var(name.clone()),
                ty,
                span,
            }
        } else if self.local_fn_outer_vars.contains(name) {
            self.diagnostics.push(
        self
          .diag(
            E0208_INVALID_OPERATION,
            format!("local `fn` cannot capture enclosing local variable `{name}`"),
            span,
          )
          .with_hint(format!(
            "Local `fn` items are permanently non-capturing. Pass `{name}` as an explicit parameter instead."
          )),
      );
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        } else if self.lookup_local_fn(name).is_some() {
            self.diagnostics.push(
                self.diag(
                    E0208_INVALID_OPERATION,
                    format!("local `fn` `{name}` cannot be used as a first-class value"),
                    span,
                )
                .with_hint(format!(
                    "Call `{name}(...)` directly instead of storing or returning it as a value."
                )),
            );
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        } else if let Some((head, tail)) = name.split_once("::")
            && (self.lookup_var(head).is_some() || self.lookup_const_in_scope(head).is_some())
        {
            let fa = Expr {
                kind: ExprKind::FieldAccess {
                    base: Box::new(Expr {
                        kind: ExprKind::Var(head.to_string()),
                        span,
                    }),
                    field: tail.to_string(),
                },
                span,
            };
            return self.check_expr(&fa, expected);
        } else if let Some(c_expr) = self.lookup_const_in_scope(name) {
            let mut out = c_expr.clone();
            out.span = span;
            out
        } else if let Some(fids) = self.fn_overloads.get(name)
            && let Some(&fn_id) = fids.first()
        {
            let sig = &self.fn_sigs[fn_id.0];
            let ty = Ty::Fn {
                params: sig.params.iter().map(|(_, t)| t.clone()).collect(),
                ret: Box::new(sig.ret.clone()),
                effects: sig.effects.clone(),
            };
            TypedExpr {
                kind: TypedExprKind::FnRef(fn_id),
                ty,
                span,
            }
        } else {
            let hint = if name == "enumerate" {
                "did you mean 'zip_with_index'? (note: yields (item, index))".to_string()
            } else if matches!(
                name.as_str(),
                "unwrap_or" | "Option::unwrap_or" | "Result::unwrap_or"
            ) {
                "did you mean `get_or` (or `Option::get_or` / `Result::get_or`)?".to_string()
            } else if matches!(
                name.as_str(),
                "unwrap_or_else" | "Option::unwrap_or_else" | "Result::unwrap_or_else"
            ) {
                "did you mean `get_or_else` (or `Option::get_or_else` / `Result::get_or_else`)?"
                    .to_string()
            } else {
                self.collect_bindings_hint()
            };
            self.diagnostics.push(
                self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!("undefined variable `{name}`"),
                    span,
                )
                .with_hint(hint),
            );
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        }
    }

    #[inline(never)]
    fn check_tuple_expr(&mut self, elems: &[Expr], expected: Option<&Ty>, span: Span) -> TypedExpr {
        if let Some(Ty::Struct(type_id)) = expected {
            let type_id = *type_id;
            let def = self.structs[type_id.0].clone();
            let defaults = self.struct_defaults[type_id.0].clone();
            let missing_without_default = if elems.len() < def.fields.len() {
                (elems.len()..def.fields.len()).any(|i| defaults[i].is_none())
            } else {
                false
            };
            if elems.len() > def.fields.len() || missing_without_default {
                self.diagnostics.push(
          self
            .diag(
              E0206_ARITY_MISMATCH,
              format!(
                "tuple literal has {} element(s), but nominal type `{}` requires {} field(s)",
                elems.len(),
                def.name,
                def.fields.len()
              ),
              span,
            )
            .with_expected(def.fields.len().to_string())
            .with_actual(elems.len().to_string()),
        );
            }
            let mut typed_fields = Vec::with_capacity(def.fields.len());
            for (i, e) in elems.iter().enumerate() {
                let exp_field = def.fields.get(i).map(|(_, t)| t);
                let te = self.check_expr(e, exp_field);
                if let Some((fname, fty)) = def.fields.get(i) {
                    self.expect_ty_match(
                        fty,
                        &te.ty,
                        te.span,
                        &format!("field `{}.{fname}`", def.name),
                    );
                }
                typed_fields.push(te);
            }
            for default_expr in defaults.into_iter().skip(elems.len()).flatten() {
                typed_fields.push(default_expr);
            }
            return TypedExpr {
                kind: TypedExprKind::NominalTuple {
                    type_id,
                    fields: typed_fields,
                },
                ty: Ty::Struct(type_id),
                span,
            };
        }

        let expected_elems = match expected {
            Some(Ty::Tuple(ts)) if ts.len() == elems.len() => Some(ts),
            _ => None,
        };
        let mut typed_elems = Vec::with_capacity(elems.len());
        let mut elem_tys = Vec::with_capacity(elems.len());
        for (i, e) in elems.iter().enumerate() {
            let exp = expected_elems.and_then(|ts| ts.get(i));
            let te = crate::closure::erase_closure_to_fn(self.check_expr(e, exp));
            elem_tys.push(te.ty.clone());
            typed_elems.push(te);
        }
        TypedExpr {
            kind: TypedExprKind::Tuple(typed_elems),
            ty: Ty::Tuple(elem_tys),
            span,
        }
    }

    #[inline(never)]
    fn check_array_lit_expr(
        &mut self,
        elems: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        match expected {
            Some(Ty::Vec(elem_ty)) => {
                let mut inferred = self.resolve_ty(elem_ty);
                if elems.is_empty() && matches!(inferred, Ty::Unknown) {
                    inferred = self.fresh_ty_var(span, crate::infer::TyVarOrigin::EmptyArrayLit);
                }
                let mut typed_elems = Vec::with_capacity(elems.len());
                for e in elems {
                    let exp_opt = if matches!(inferred, Ty::Unknown | Ty::Var(_)) {
                        None
                    } else {
                        Some(&inferred)
                    };
                    let mut te = self.check_expr(e, exp_opt);
                    if matches!(inferred, Ty::Unknown | Ty::Var(_))
                        && matches!(self.resolve_ty(&te.ty), Ty::Closure(_))
                    {
                        te = crate::closure::erase_closure_to_fn(te);
                    }
                    if matches!(inferred, Ty::Unknown) {
                        inferred = te.ty.clone();
                    } else {
                        self.expect_ty_match(&inferred, &te.ty, te.span, "`Vec` element");
                        inferred = self.resolve_ty(&inferred);
                    }
                    typed_elems.push(te);
                }
                TypedExpr {
                    kind: TypedExprKind::ArrayLit {
                        elems: typed_elems,
                        is_vec: true,
                    },
                    ty: Ty::Vec(Box::new(self.resolve_ty(&inferred))),
                    span,
                }
            }
            Some(Ty::Array(elem_ty, expected_len)) => {
                if elems.len() != *expected_len {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "array literal has {} element(s), expected `Array[{}, {}]`",
                                elems.len(),
                                self.ty_str(elem_ty),
                                expected_len
                            ),
                            span,
                        )
                        .with_expected(expected_len.to_string())
                        .with_actual(elems.len().to_string()),
                    );
                }
                let mut typed_elems = Vec::with_capacity(elems.len());
                for e in elems {
                    let te = self.check_expr(e, Some(elem_ty.as_ref()));
                    self.expect_ty_match(elem_ty, &te.ty, te.span, "`Array` element");
                    typed_elems.push(te);
                }
                TypedExpr {
                    kind: TypedExprKind::ArrayLit {
                        elems: typed_elems,
                        is_vec: false,
                    },
                    ty: Ty::Array(elem_ty.clone(), *expected_len),
                    span,
                }
            }
            _ => {
                if elems.is_empty() {
                    let elem_var =
                        self.fresh_ty_var(span, crate::infer::TyVarOrigin::EmptyArrayLit);
                    let vec_ty = Ty::Vec(Box::new(elem_var));
                    if let Some(exp) = expected
                        && matches!(self.resolve_head(exp), Ty::Var(_))
                    {
                        let _ = self.unify_tys(exp, &vec_ty);
                    }
                    return TypedExpr {
                        kind: TypedExprKind::ArrayLit {
                            elems: Vec::new(),
                            is_vec: true,
                        },
                        ty: self.resolve_ty(&vec_ty),
                        span,
                    };
                }
                let first = crate::closure::erase_closure_to_fn(self.check_expr(&elems[0], None));
                let elem_ty = first.ty.clone();
                let mut typed_elems = Vec::with_capacity(elems.len());
                typed_elems.push(first);
                for e in &elems[1..] {
                    let te =
                        crate::closure::erase_closure_to_fn(self.check_expr(e, Some(&elem_ty)));
                    self.expect_ty_match(&elem_ty, &te.ty, te.span, "array literal element");
                    typed_elems.push(te);
                }
                let len = typed_elems.len();
                TypedExpr {
                    kind: TypedExprKind::ArrayLit {
                        elems: typed_elems,
                        is_vec: false,
                    },
                    ty: Ty::Array(Box::new(elem_ty), len),
                    span,
                }
            }
        }
    }

    #[inline(never)]
    fn check_index_expr(&mut self, base: &Expr, index: &Expr, span: Span) -> TypedExpr {
        let tb = self.check_expr(base, None);
        let ti = self.check_expr(index, Some(&Ty::Usize));
        if ti.ty != Ty::Error {
            self.expect_ty_match(&Ty::Usize, &ti.ty, ti.span, "collection index");
        }
        match &tb.ty {
            Ty::Array(elem, len) => {
                let elem_ty = elem.as_ref().clone();
                let arr_len = *len;
                if let ExprKind::IntLit(k, _) = index.kind {
                    if (k as usize) >= arr_len {
                        self.diagnostics.push(
                            self.diag(
                                E0208_INVALID_OPERATION,
                                format!(
                                    "index `{k}` out of bounds for `Array[{}, {arr_len}]`",
                                    self.ty_str(&elem_ty)
                                ),
                                index.span,
                            )
                            .with_expected(format!("0..{arr_len}"))
                            .with_actual(k.to_string()),
                        );
                    }
                    return TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::ArrayGetConst(k as usize),
                            args: vec![tb],
                        },
                        ty: elem_ty,
                        span,
                    };
                }
                TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::ArrayGetDyn,
                        args: vec![tb, ti],
                    },
                    ty: elem_ty,
                    span,
                }
            }
            Ty::Vec(elem) | Ty::Slice(elem) => {
                let elem_ty = elem.as_ref().clone();
                TypedExpr {
                    kind: TypedExprKind::Index {
                        base: Box::new(tb),
                        index: Box::new(ti),
                    },
                    ty: elem_ty,
                    span,
                }
            }
            Ty::SoaCol(sid, fidx) => {
                let sid = *sid;
                let fidx = *fidx;
                let fty = self.structs[sid.0]
                    .fields
                    .get(fidx as usize)
                    .map(|(_, t)| t.clone())
                    .unwrap_or(Ty::Error);
                let col_vec = match tb.kind {
                    TypedExprKind::SoaColAccess { vec, .. } => *vec,
                    _ => {
                        self.diagnostics.push(self.diag(
                            E0208_INVALID_OPERATION,
                            "a `SoaVec[T]` column handle is transient and cannot be stored; index it directly as `s.field[i]`".to_string(),
                            span,
                        ));
                        return self.err_expr(span);
                    }
                };
                TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SoaColGet(fidx),
                        args: vec![col_vec, ti],
                    },
                    ty: fty,
                    span,
                }
            }
            Ty::Error => TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            },
            other => {
                self.diagnostics.push(self.diag(
                    E0208_INVALID_OPERATION,
                    format!(
                        "cannot index into non-collection type `{}`",
                        self.ty_str(other)
                    ),
                    span,
                ));
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    #[inline(never)]
    fn check_range_expr(
        &mut self,
        start: &Expr,
        end: &Expr,
        inclusive: bool,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let exp_elem = match expected.map(|t| self.resolve_head(t)) {
            Some(Ty::Range(t)) if self.is_integer_or_int_var(&t) => Some((*t).clone()),
            _ => None,
        };
        let ts = self.check_expr(start, exp_elem.as_ref());
        let exp_end = if self.is_integer_or_int_var(&ts.ty) {
            Some(ts.ty.clone())
        } else {
            exp_elem
        };
        let te = self.check_expr(end, exp_end.as_ref());
        if ts.ty != Ty::Error && !self.is_integer_or_int_var(&ts.ty) {
            self.diagnostics.push(
                self.diag(
                    E0208_INVALID_OPERATION,
                    format!(
                        "range bounds must be integers, found `{}`",
                        self.ty_str(&ts.ty)
                    ),
                    span,
                )
                .with_expected("integer type (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`)")
                .with_actual(self.ty_str(&ts.ty)),
            );
        }
        self.expect_ty_match(&ts.ty, &te.ty, te.span, "range end bound");
        let elem_ty = self.resolve_head(&ts.ty);
        TypedExpr {
            kind: TypedExprKind::Range {
                start: Box::new(ts),
                end: Box::new(te),
                inclusive: inclusive,
            },
            ty: Ty::Range(Box::new(elem_ty)),
            span,
        }
    }

    #[inline(never)]
    fn check_range_from_expr(
        &mut self,
        start: &Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let exp_elem = match expected.map(|t| self.resolve_head(t)) {
            Some(Ty::RangeFrom(t)) if self.is_integer_or_int_var(&t) => Some((*t).clone()),
            _ => None,
        };
        let ts = self.check_expr(start, exp_elem.as_ref());
        if ts.ty != Ty::Error && !self.is_integer_or_int_var(&ts.ty) {
            self.diagnostics.push(
                self.diag(
                    E0202_TYPE_MISMATCH,
                    format!(
                        "unbounded range start bound must be an integer, found `{}`",
                        self.ty_str(&ts.ty)
                    ),
                    ts.span,
                )
                .with_expected("integer type (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`)")
                .with_actual(self.ty_str(&ts.ty)),
            );
        }
        let elem_ty = self.resolve_head(&ts.ty);
        TypedExpr {
            kind: TypedExprKind::RangeFrom {
                start: Box::new(ts),
            },
            ty: Ty::RangeFrom(Box::new(elem_ty)),
            span,
        }
    }

    #[inline(never)]
    fn check_enum_ctor_arm(
        &mut self,
        enum_name: &String,
        variant_name: &String,
        args: &[Expr],
        arg_labels: &[Option<(String, Span)>],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        if args.is_empty() && enum_name == "Math" {
            self.diagnostics.push(
        self
          .diag(
            E0203_UNDEFINED_SYMBOL,
            format!("PascalCase module qualifier `Math` is not allowed; use lowercase `math::{variant_name}`"),
            span,
          )
          .with_expected(format!("`math::{variant_name}`"))
          .with_actual(format!("`Math.{variant_name}`"))
          .with_hint(format!(
            "Module namespaces use lowercase names in Gobln. Use `math.{variant_name}` (after `use std::math;`)."
          )),
      );
            return self.err_expr(span);
        }
        if (self.lookup_var(enum_name).is_some() || self.lookup_const_in_scope(enum_name).is_some())
            && self.lookup_type_symbol_in_scope(enum_name).is_none()
            && self.lookup_generic_enum_in_scope(enum_name).is_none()
        {
            let fa = Expr {
                kind: ExprKind::FieldAccess {
                    base: Box::new(Expr {
                        kind: ExprKind::Var(enum_name.clone()),
                        span,
                    }),
                    field: variant_name.clone(),
                },
                span,
            };
            if args.is_empty() {
                return self.check_expr(&fa, expected);
            }
            return self.check_call(&fa, &[], args, arg_labels, expected, span);
        }
        if args.is_empty() {
            let canon = self.resolve_alias(enum_name).to_string();
            if let Some(c_expr) = self.qualified_consts.get(&(canon, variant_name.clone())) {
                let mut out = c_expr.clone();
                out.span = span;
                return out;
            }
        }
        self.check_enum_ctor_expr(enum_name, variant_name, args, arg_labels, expected, span)
    }

    #[inline(never)]
    fn check_cast_expr(&mut self, expr: &Expr, target: &TypeExpr, span: Span) -> TypedExpr {
        let target_ty = self.resolve_type_expr(target);
        let inner = self.check_expr(expr, None);
        let from_ty = self.default_int_var_to_i64(&inner.ty);
        if from_ty == Ty::Error || target_ty == Ty::Error {
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: target_ty,
                span,
            };
        }
        if from_ty.is_numeric() && target_ty.is_numeric() {
            if from_ty == target_ty {
                return inner;
            }
            TypedExpr {
                kind: TypedExprKind::Cast {
                    expr: Box::new(inner),
                    from_ty,
                    to_ty: target_ty.clone(),
                },
                ty: target_ty,
                span,
            }
        } else {
            let src_s = self.ty_str(&from_ty);
            let dst_s = self.ty_str(&target_ty);
            self.diagnostics.push(
        self
          .diag(
            E0209_INVALID_CONVERSION,
            format!("cannot cast `{src_s}` as `{dst_s}` with `as`"),
            span,
          )
          .with_expected("primitive numeric type (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`)")
          .with_actual(format!("{src_s} as {dst_s}"))
          .with_hint("`as` casts are only permitted between primitive numeric types; use `retag[T]` for nominal records, `bitcast[T]` for same-width bit reinterpretation, or `derive(Discriminant)` for enums."),
      );
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: target_ty,
                span,
            }
        }
    }

    #[inline(never)]
    fn check_unary_expr(
        &mut self,
        op: &UnaryOp,
        operand: &Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        match op {
            UnaryOp::Neg => {
                // Handle signed MIN literals cleanly (`-2147483648i32`, `-9223372036854775808i64`)
                // and defer unsuffixed negated literals (`-v`) with exact inner/outer `Ty::Var` consistency.
                if let ExprKind::IntLit(v, suffix) = &operand.kind {
                    if let Some(p) = suffix {
                        let ty = Ty::from_prim(*p);
                        if ty == Ty::I32 && *v == (i32::MAX as u64) + 1 {
                            return TypedExpr {
                                kind: TypedExprKind::IntLit(i32::MIN as i64),
                                ty: Ty::I32,
                                span,
                            };
                        }
                        if ty == Ty::I64 && *v == (i64::MAX as u64) + 1 {
                            return TypedExpr {
                                kind: TypedExprKind::IntLit(i64::MIN),
                                ty: Ty::I64,
                                span,
                            };
                        }
                    } else {
                        let exp_head = expected.map(|t| self.resolve_head(t));
                        if let Some(ref exp_ty) = exp_head
                            && exp_ty.is_integer()
                        {
                            if *exp_ty == Ty::I32 && *v == (i32::MAX as u64) + 1 {
                                return TypedExpr {
                                    kind: TypedExprKind::IntLit(i32::MIN as i64),
                                    ty: Ty::I32,
                                    span,
                                };
                            }
                            if *exp_ty == Ty::I64 && *v == (i64::MAX as u64) + 1 {
                                return TypedExpr {
                                    kind: TypedExprKind::IntLit(i64::MIN),
                                    ty: Ty::I64,
                                    span,
                                };
                            }
                            if exp_ty.is_unsigned_integer() {
                                if *v == 0 {
                                    return TypedExpr {
                                        kind: TypedExprKind::IntLit(0),
                                        ty: exp_ty.clone(),
                                        span,
                                    };
                                }
                                self.validate_int_bounds(
                                    exp_ty,
                                    None,
                                    None,
                                    Some(*v),
                                    Some(span),
                                    span,
                                );
                                return TypedExpr {
                                    kind: TypedExprKind::Error,
                                    ty: exp_ty.clone(),
                                    span,
                                };
                            }
                        } else {
                            // Treat `-0` as non-negative (`max_pos: Some(0)`); positive magnitude tracks `max_neg_abs`.
                            let int_var = if *v == 0 {
                                self.fresh_int_var(Some(0), Some(span), None, None, span)
                            } else {
                                self.fresh_int_var(None, None, Some(*v), Some(span), span)
                            };
                            let inner_expr = TypedExpr {
                                kind: TypedExprKind::IntLit(*v as i64),
                                ty: int_var.clone(),
                                span: operand.span,
                            };
                            return TypedExpr {
                                kind: TypedExprKind::Unary {
                                    op: UnaryOp::Neg,
                                    operand: Box::new(inner_expr),
                                },
                                ty: int_var,
                                span,
                            };
                        }
                    }
                }
                let op_expr = self.check_expr(operand, expected);
                let resolved_op_ty = self.resolve_ty(&op_expr.ty);
                if matches!(resolved_op_ty, Ty::Struct(_) | Ty::Enum(_))
                    && let Some(call) = self.build_numeric_method_call(
                        "neg",
                        &resolved_op_ty,
                        vec![op_expr.clone()],
                        span,
                    )
                {
                    return call;
                }
                if op_expr.ty != Ty::Error
                    && !op_expr.ty.is_signed_numeric()
                    && !self.is_int_lit_var(&op_expr.ty)
                {
                    self.diagnostics.push(
                        self.diag(
                            E0208_INVALID_OPERATION,
                            format!(
                                "cannot apply unary `-` to type `{}`",
                                self.ty_str(&op_expr.ty)
                            ),
                            span,
                        )
                        .with_expected("`i32`, `i64`, `f32`, or `f64`")
                        .with_actual(self.ty_str(&op_expr.ty)),
                    );
                }
                let ty = op_expr.ty.clone();
                TypedExpr {
                    kind: TypedExprKind::Unary {
                        op: UnaryOp::Neg,
                        operand: Box::new(op_expr),
                    },
                    ty,
                    span,
                }
            }
            UnaryOp::Not => {
                let op_expr = self.check_expr(operand, Some(&Ty::Bool));
                self.expect_ty_match(&Ty::Bool, &op_expr.ty, op_expr.span, "operand of `!`");
                TypedExpr {
                    kind: TypedExprKind::Unary {
                        op: UnaryOp::Not,
                        operand: Box::new(op_expr),
                    },
                    ty: Ty::Bool,
                    span,
                }
            }
            UnaryOp::BitNot => {
                let int_exp = expected.filter(|t| self.is_integer_or_int_var(t));
                let op_expr = self.check_expr(operand, int_exp);
                if op_expr.ty != Ty::Error && !self.is_integer_or_int_var(&op_expr.ty) {
                    let hint = if op_expr.ty == Ty::Bool {
                        "Use `!` for boolean negation; `~` is bitwise NOT for integer types."
                    } else {
                        "Bitwise NOT (`~`) requires an integer operand (`i32`, `i64`, `u64`)."
                    };
                    self.diagnostics.push(
                        self.diag(
                            E0208_INVALID_OPERATION,
                            format!(
                                "cannot apply bitwise NOT `~` to type `{}`",
                                self.ty_str(&op_expr.ty)
                            ),
                            span,
                        )
                        .with_expected("integer type (`i32`, `i64`, `u64`)")
                        .with_actual(self.ty_str(&op_expr.ty))
                        .with_hint(hint),
                    );
                }
                let ty = op_expr.ty.clone();
                TypedExpr {
                    kind: TypedExprKind::Unary {
                        op: UnaryOp::BitNot,
                        operand: Box::new(op_expr),
                    },
                    ty,
                    span,
                }
            }
        }
    }

    #[inline(never)]
    fn check_path_expr(&mut self, segments: &[String], span: Span) -> TypedExpr {
        let joined = segments.join("::");
        if segments.first().map(String::as_str) == Some("std") {
            return self.check_std_path_expr(segments, &joined, span);
        }
        if let Some((raw_mod_part, const_name)) = joined.rsplit_once("::") {
            let mod_part = self
                .resolve_inline_module_prefix_in_scope(raw_mod_part)
                .or_else(|| self.module_aliases.get(raw_mod_part).cloned())
                .or_else(|| {
                    self.loaded_module_prefixes
                        .get(raw_mod_part)
                        .filter(|t| self.inline_modules.contains(*t))
                        .cloned()
                })
                .unwrap_or_else(|| raw_mod_part.to_string());
            if let Some(c_expr) = self
                .qualified_consts
                .get(&(mod_part, const_name.to_string()))
            {
                let mut out = c_expr.clone();
                out.span = span;
                return out;
            }
        }
        self.diagnostics.push(self.diag(
            E0203_UNDEFINED_SYMBOL,
            format!("undefined path `{joined}`"),
            span,
        ));
        TypedExpr {
            kind: TypedExprKind::Error,
            ty: Ty::Error,
            span,
        }
    }

    #[inline(never)]
    fn check_field_access_expr(&mut self, base: &Expr, field: &String, span: Span) -> TypedExpr {
        if let ExprKind::Var(head) = &base.kind
            && self.lookup_var(head).is_none()
            && self.lookup_const_in_scope(head).is_none()
            && self.is_static_namespace_head(head)
        {
            self.diagnostics.push(
                self.diag(
                    E0109_FORBIDDEN_CONSTRUCT,
                    format!(
                        "static `.` path `{head}.{field}` is not allowed; use `{head}::{field}`"
                    ),
                    span,
                )
                .with_expected("`::`")
                .with_actual("`.`")
                .with_hint("use '::' for module, type, and enum paths"),
            );
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            };
        }
        let typed_base = self.check_expr(base, None);
        match &typed_base.ty {
            Ty::Struct(type_id) => {
                let type_id = *type_id;
                let def = &self.structs[type_id.0];
                if let Some((idx, (_, fty))) =
                    def.fields.iter().enumerate().find(|(_, (n, _))| n == field)
                {
                    TypedExpr {
                        kind: TypedExprKind::FieldAccess {
                            base: Box::new(typed_base),
                            type_id,
                            field_idx: idx,
                        },
                        ty: fty.clone(),
                        span,
                    }
                } else {
                    self.diagnostics.push(self.diag(
                        E0207_INVALID_FIELD,
                        format!("type `{}` has no field `{field}`", def.name),
                        span,
                    ));
                    TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: Ty::Error,
                        span,
                    }
                }
            }
            Ty::SoaVec(inner) => {
                let elem = self.resolve_ty(inner);
                if let Ty::Struct(sid) = elem {
                    let found = self.structs[sid.0]
                        .fields
                        .iter()
                        .enumerate()
                        .find(|(_, (n, _))| n == field)
                        .map(|(idx, (_, fty))| (idx, fty.clone()));
                    let sname = self.structs[sid.0].name.clone();
                    if let Some((idx, _fty)) = found {
                        TypedExpr {
                            kind: TypedExprKind::SoaColAccess {
                                vec: Box::new(typed_base),
                                col: idx as u32,
                            },
                            ty: Ty::SoaCol(sid, idx as u32),
                            span,
                        }
                    } else {
                        self.diagnostics.push(self.diag(
                            E0207_INVALID_FIELD,
                            format!("`SoaVec[{sname}]` has no column `{field}`"),
                            span,
                        ));
                        self.err_expr(span)
                    }
                } else {
                    self.diagnostics.push(self.diag(
                        E0207_INVALID_FIELD,
                        format!(
                            "`SoaVec[T]` column access requires a flat POD struct element, found `{}`",
                            self.ty_str(&elem)
                        ),
                        span,
                    ));
                    self.err_expr(span)
                }
            }
            Ty::Error => TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            },
            other => {
                self.diagnostics.push(self.diag(
                    E0207_INVALID_FIELD,
                    format!(
                        "cannot access field `{field}` on non-record type `{}`",
                        self.ty_str(other)
                    ),
                    span,
                ));
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    #[inline(never)]
    fn check_tuple_index_expr(&mut self, base: &Expr, index: usize, span: Span) -> TypedExpr {
        let typed_base = self.check_expr(base, None);
        match &typed_base.ty {
            Ty::Tuple(elems) => {
                if let Some(elem_ty) = elems.get(index).cloned() {
                    TypedExpr {
                        kind: TypedExprKind::TupleIndex {
                            base: Box::new(typed_base),
                            index: index,
                        },
                        ty: elem_ty,
                        span,
                    }
                } else {
                    self.diagnostics.push(self.diag(
                        E0207_INVALID_FIELD,
                        format!(
                            "tuple index `.{index}` out of bounds for tuple of length {}",
                            elems.len()
                        ),
                        span,
                    ));
                    TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: Ty::Error,
                        span,
                    }
                }
            }
            Ty::Struct(type_id) => {
                let type_id = *type_id;
                let def = &self.structs[type_id.0];
                if let Some((_, fty)) = def.fields.get(index) {
                    TypedExpr {
                        kind: TypedExprKind::FieldAccess {
                            base: Box::new(typed_base),
                            type_id,
                            field_idx: index,
                        },
                        ty: fty.clone(),
                        span,
                    }
                } else {
                    self.diagnostics.push(self.diag(
                        E0207_INVALID_FIELD,
                        format!(
                            "tuple index `.{index}` out of bounds for `{}` with {} field(s)",
                            def.name,
                            def.fields.len()
                        ),
                        span,
                    ));
                    TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: Ty::Error,
                        span,
                    }
                }
            }
            Ty::Error => TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            },
            other => {
                self.diagnostics.push(self.diag(
                    E0207_INVALID_FIELD,
                    format!(
                        "cannot index `.{index}` on non-tuple type `{}`",
                        self.ty_str(other)
                    ),
                    span,
                ));
                TypedExpr {
                    kind: TypedExprKind::Error,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    #[inline(never)]
    fn check_if_expr(
        &mut self,
        cond: &Expr,
        then_branch: &Block,
        else_branch: &Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        self.ast_path.push("if".to_string());
        let typed_cond = self.check_expr(cond, Some(&Ty::Bool));
        self.expect_ty_match(&Ty::Bool, &typed_cond.ty, typed_cond.span, "`if` condition");
        let mut typed_then = self.check_block(then_branch, expected);
        let then_ty = self.resolve_ty(&typed_then.ty);
        let erased_then_exp = if expected.is_none()
            && let Ty::Closure(c) = &then_ty
        {
            Some(Ty::Fn {
                params: c.params.clone(),
                ret: Box::new(c.ret.clone()),
                effects: c.effects.clone(),
            })
        } else {
            None
        };
        let branch_exp = expected.or(erased_then_exp.as_ref()).or(
            if then_ty != Ty::Error && then_ty != Ty::Unknown && then_ty != Ty::Never {
                Some(&then_ty)
            } else {
                None
            },
        );
        let mut typed_else = self.check_expr(else_branch, branch_exp);
        let mut else_ty = self.resolve_ty(&typed_else.ty);
        let mut cur_then_ty = then_ty.clone();
        if cur_then_ty != else_ty
            && cur_then_ty != Ty::Never
            && else_ty != Ty::Never
            && (matches!(cur_then_ty, Ty::Closure(_)) || matches!(else_ty, Ty::Closure(_)))
            && let (Some((p1, r1, e1)), Some((p2, r2, e2))) = (
                crate::closure::closure_fn_sig_of(self, &cur_then_ty),
                crate::closure::closure_fn_sig_of(self, &else_ty),
            )
            && p1.len() == p2.len()
            && e1 == e2
        {
            let fn_ty1 = Ty::Fn {
                params: p1,
                ret: Box::new(r1),
                effects: e1,
            };
            let fn_ty2 = Ty::Fn {
                params: p2,
                ret: Box::new(r2),
                effects: e2,
            };
            if self.unify_tys(&fn_ty1, &fn_ty2).is_some() {
                if matches!(cur_then_ty, Ty::Closure(_)) {
                    let span_t = typed_then.span;
                    let expr_t = TypedExpr {
                        kind: TypedExprKind::Block(typed_then),
                        ty: cur_then_ty,
                        span: span_t,
                    };
                    let erased = crate::closure::erase_closure_to_fn(expr_t);
                    cur_then_ty = erased.ty.clone();
                    typed_then = TypedBlock {
                        stmts: vec![],
                        tail: Some(Box::new(erased)),
                        ty: cur_then_ty.clone(),
                        span: span_t,
                    };
                }
                if matches!(else_ty, Ty::Closure(_)) {
                    typed_else = crate::closure::erase_closure_to_fn(typed_else);
                    else_ty = typed_else.ty.clone();
                }
            }
        }
        let ty = if cur_then_ty == Ty::Never {
            else_ty
        } else if else_ty == Ty::Never {
            cur_then_ty
        } else if matches!(cur_then_ty, Ty::FusedRecipe(_)) || matches!(else_ty, Ty::FusedRecipe(_))
        {
            self.diagnostics.push(
        self
          .diag(
            E0208_INVALID_OPERATION,
            "cannot merge fused recipes across `if` branches",
            span,
          )
          .with_hint("Materialize each branch with `.collect()` or consume each recipe inside its branch."),
      );
            Ty::Error
        } else {
            match self.unify_tys(&cur_then_ty, &else_ty) {
                Some(unified) => unified,
                None => {
                    self.expect_ty_match(&cur_then_ty, &else_ty, typed_else.span, "`else` branch");
                    self.resolve_ty(&cur_then_ty)
                }
            }
        };
        self.ast_path.pop();
        TypedExpr {
            kind: TypedExprKind::If {
                cond: Box::new(typed_cond),
                then_branch: typed_then,
                else_branch: Box::new(typed_else),
            },
            ty,
            span,
        }
    }

    #[inline(never)]
    fn check_match_expr(
        &mut self,
        scrutinee: &Expr,
        arms: &[gobln_syntax::ast::MatchArm],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        self.ast_path.push("match".to_string());
        let typed_scrutinee = self.check_expr(scrutinee, None);
        let scrut_ty = self.resolve_ty(&typed_scrutinee.ty);
        let has_guards = arms.iter().any(|a| a.guard.is_some());

        if has_guards {
            let mut result_ty: Option<Ty> = expected.cloned();
            let unguarded_exhaust: Vec<TypedMatchArm> = Vec::new();
            let scrut_name = format!("__match_scrut_{}", self.fresh_ord_tmp_id());
            let scrut_var = TypedExpr {
                kind: TypedExprKind::Var(scrut_name.clone()),
                ty: scrut_ty.clone(),
                span: typed_scrutinee.span,
            };
            let mut checked_arms: Vec<(TypedPattern, Option<TypedExpr>, TypedExpr, Span)> =
                Vec::with_capacity(arms.len());
            for arm in arms {
                self.push_scope();
                self.check_lowercase_prelude_variant_typo(&arm.pattern);
                let typed_pat = self.check_pattern_in_mode(&arm.pattern, &scrut_ty, true);
                let typed_guard = arm.guard.as_ref().map(|g| {
                    let tg = self.check_expr(g, Some(&Ty::Bool));
                    self.expect_ty_match(&Ty::Bool, &tg.ty, tg.span, "`match` guard");
                    tg
                });
                let arm_exp_owned = match (&expected, &result_ty) {
                    (Some(_), Some(r)) => Some(r.clone()),
                    (None, Some(Ty::Never)) => None,
                    (None, Some(Ty::Closure(c))) => Some(Ty::Fn {
                        params: c.params.clone(),
                        ret: Box::new(c.ret.clone()),
                        effects: c.effects.clone(),
                    }),
                    (None, Some(r)) => Some(r.clone()),
                    _ => None,
                };
                let mut typed_body = self.check_expr(&arm.body, arm_exp_owned.as_ref());
                let mut body_ty = self.resolve_ty(&typed_body.ty);
                if body_ty == Ty::Never {
                    if result_ty.is_none() {
                        result_ty = Some(Ty::Never);
                    }
                } else if let Some(ref exp) = result_ty {
                    if *exp == Ty::Never && expected.is_none() {
                        result_ty = Some(body_ty);
                    } else if *exp != body_ty
                        && (matches!(exp, Ty::Closure(_)) || matches!(body_ty, Ty::Closure(_)))
                        && let (Some((p1, r1, e1)), Some((p2, r2, e2))) = (
                            crate::closure::closure_fn_sig_of(self, exp),
                            crate::closure::closure_fn_sig_of(self, &body_ty),
                        )
                        && p1.len() == p2.len()
                        && e1 == e2
                        && let Some(unified) = self.unify_tys(
                            &Ty::Fn {
                                params: p1,
                                ret: Box::new(r1),
                                effects: e1,
                            },
                            &Ty::Fn {
                                params: p2,
                                ret: Box::new(r2),
                                effects: e2,
                            },
                        )
                    {
                        for (_, _, prev_body, _) in &mut checked_arms {
                            if matches!(self.resolve_ty(&prev_body.ty), Ty::Closure(_)) {
                                let old = std::mem::replace(
                                    prev_body,
                                    TypedExpr {
                                        kind: TypedExprKind::Error,
                                        ty: Ty::Error,
                                        span: prev_body.span,
                                    },
                                );
                                *prev_body = crate::closure::erase_closure_to_fn(old);
                            }
                        }
                        if matches!(body_ty, Ty::Closure(_)) {
                            typed_body = crate::closure::erase_closure_to_fn(typed_body);
                            body_ty = typed_body.ty.clone();
                        }
                        result_ty = Some(unified);
                    } else {
                        match self.unify_tys(exp, &body_ty) {
                            Some(u) => result_ty = Some(u),
                            None => {
                                self.expect_ty_match(exp, &body_ty, typed_body.span, "`match` arm")
                            }
                        }
                    }
                } else if body_ty != Ty::Error {
                    result_ty = Some(body_ty);
                }
                self.pop_scope();
                checked_arms.push((typed_pat, typed_guard, typed_body, arm.span));
            }
            let match_ty = if checked_arms.is_empty()
                && (scrut_ty == Ty::Never
                    || matches!(&scrut_ty, Ty::Enum(eid) if self.enums[eid.0].variants.is_empty()))
            {
                Ty::Never
            } else {
                result_ty.unwrap_or(Ty::Unit)
            };
            let mut exh_arms = unguarded_exhaust;
            for (pat, g, _, aspan) in &checked_arms {
                if g.is_none() {
                    exh_arms.push(TypedMatchArm {
                        pattern: pat.clone(),
                        body: TypedExpr {
                            kind: TypedExprKind::UnitLit,
                            ty: Ty::Unit,
                            span: *aspan,
                        },
                        span: *aspan,
                    });
                }
            }
            if scrut_ty != Ty::Error {
                self.check_match_exhaustiveness(&scrut_ty, &exh_arms, span);
            }
            let fallback = TypedExpr {
                kind: TypedExprKind::Error,
                ty: match_ty.clone(),
                span,
            };
            let mut chain = fallback;
            for (pat, guard_opt, body, aspan) in checked_arms.into_iter().rev() {
                if let Some(g) = guard_opt {
                    let guarded_body = TypedExpr {
                        kind: TypedExprKind::If {
                            cond: Box::new(g),
                            then_branch: TypedBlock {
                                stmts: vec![],
                                tail: Some(Box::new(body)),
                                ty: match_ty.clone(),
                                span: aspan,
                            },
                            else_branch: Box::new(chain.clone()),
                        },
                        ty: match_ty.clone(),
                        span: aspan,
                    };
                    let mut nested = vec![TypedMatchArm {
                        pattern: pat,
                        body: guarded_body,
                        span: aspan,
                    }];
                    if !is_irrefutable(&nested[0].pattern) {
                        nested.push(TypedMatchArm {
                            pattern: TypedPattern {
                                kind: TypedPatternKind::Wildcard,
                                ty: scrut_ty.clone(),
                                span: aspan,
                            },
                            body: chain,
                            span: aspan,
                        });
                    }
                    chain = TypedExpr {
                        kind: TypedExprKind::Match {
                            scrutinee: Box::new(scrut_var.clone()),
                            arms: nested,
                        },
                        ty: match_ty.clone(),
                        span: aspan,
                    };
                } else {
                    chain = match chain.kind {
                        TypedExprKind::Match {
                            arms: mut existing_arms,
                            ..
                        } => {
                            let mut new_arms = vec![TypedMatchArm {
                                pattern: pat,
                                body,
                                span: aspan,
                            }];
                            new_arms.append(&mut existing_arms);
                            TypedExpr {
                                kind: TypedExprKind::Match {
                                    scrutinee: Box::new(scrut_var.clone()),
                                    arms: new_arms,
                                },
                                ty: match_ty.clone(),
                                span,
                            }
                        }
                        _ => TypedExpr {
                            kind: TypedExprKind::Match {
                                scrutinee: Box::new(scrut_var.clone()),
                                arms: vec![TypedMatchArm {
                                    pattern: pat,
                                    body,
                                    span: aspan,
                                }],
                            },
                            ty: match_ty.clone(),
                            span,
                        },
                    };
                }
            }
            let scrut_span = typed_scrutinee.span;
            self.ast_path.pop();
            return TypedExpr {
                kind: TypedExprKind::Block(TypedBlock {
                    stmts: vec![TypedStmt::Let {
                        pattern: TypedPattern {
                            kind: TypedPatternKind::Var(scrut_name),
                            ty: scrut_ty,
                            span: scrut_span,
                        },
                        value: typed_scrutinee,
                        span: scrut_span,
                    }],
                    tail: Some(Box::new(chain)),
                    ty: match_ty.clone(),
                    span,
                }),
                ty: match_ty,
                span,
            };
        }

        let mut typed_arms: Vec<TypedMatchArm> = Vec::new();
        let mut result_ty: Option<Ty> = expected.cloned();

        for arm in arms {
            self.push_scope();
            self.check_lowercase_prelude_variant_typo(&arm.pattern);
            let typed_pat = self.check_pattern_in_mode(&arm.pattern, &scrut_ty, true);
            let arm_exp_owned = match (&expected, &result_ty) {
                (Some(_), Some(r)) => Some(r.clone()),
                (None, Some(Ty::Never)) => None,
                (None, Some(Ty::Closure(c))) => Some(Ty::Fn {
                    params: c.params.clone(),
                    ret: Box::new(c.ret.clone()),
                    effects: c.effects.clone(),
                }),
                (None, Some(r)) => Some(r.clone()),
                _ => None,
            };
            let mut typed_body = self.check_expr(&arm.body, arm_exp_owned.as_ref());
            let mut body_ty = self.resolve_ty(&typed_body.ty);
            if body_ty == Ty::Never {
                if result_ty.is_none() {
                    result_ty = Some(Ty::Never);
                }
            } else if let Some(ref exp) = result_ty {
                if *exp == Ty::Never && expected.is_none() {
                    result_ty = Some(body_ty);
                } else if *exp != body_ty
                    && (matches!(exp, Ty::Closure(_)) || matches!(body_ty, Ty::Closure(_)))
                    && let (Some((p1, r1, e1)), Some((p2, r2, e2))) = (
                        crate::closure::closure_fn_sig_of(self, exp),
                        crate::closure::closure_fn_sig_of(self, &body_ty),
                    )
                    && p1.len() == p2.len()
                    && e1 == e2
                    && let Some(unified) = self.unify_tys(
                        &Ty::Fn {
                            params: p1,
                            ret: Box::new(r1),
                            effects: e1,
                        },
                        &Ty::Fn {
                            params: p2,
                            ret: Box::new(r2),
                            effects: e2,
                        },
                    )
                {
                    for prev_arm in &mut typed_arms {
                        if matches!(self.resolve_ty(&prev_arm.body.ty), Ty::Closure(_)) {
                            let dummy_span = prev_arm.body.span;
                            let old = std::mem::replace(
                                &mut prev_arm.body,
                                TypedExpr {
                                    kind: TypedExprKind::Error,
                                    ty: Ty::Error,
                                    span: dummy_span,
                                },
                            );
                            prev_arm.body = crate::closure::erase_closure_to_fn(old);
                        }
                    }
                    if matches!(body_ty, Ty::Closure(_)) {
                        typed_body = crate::closure::erase_closure_to_fn(typed_body);
                        body_ty = typed_body.ty.clone();
                    }
                    result_ty = Some(unified);
                } else {
                    match self.unify_tys(exp, &body_ty) {
                        Some(u) => result_ty = Some(u),
                        None => self.expect_ty_match(exp, &body_ty, typed_body.span, "`match` arm"),
                    }
                }
            } else if body_ty != Ty::Error {
                result_ty = Some(body_ty);
            }
            self.pop_scope();
            typed_arms.push(TypedMatchArm {
                pattern: typed_pat,
                body: typed_body,
                span: arm.span,
            });
        }

        if scrut_ty != Ty::Error {
            self.check_match_exhaustiveness(&scrut_ty, &typed_arms, span);
        }

        let match_ty = if typed_arms.is_empty()
            && (scrut_ty == Ty::Never
                || matches!(&scrut_ty, Ty::Enum(eid) if self.enums[eid.0].variants.is_empty()))
        {
            Ty::Never
        } else {
            result_ty.unwrap_or(Ty::Unit)
        };

        if matches!(match_ty, Ty::FusedRecipe(_)) {
            self.diagnostics.push(
                self.diag(
                    E0208_INVALID_OPERATION,
                    "cannot merge fused recipes across `match` arms",
                    span,
                )
                .with_hint(
                    "Materialize each arm with `.collect()` or consume each recipe inside its arm.",
                ),
            );
        }
        self.ast_path.pop();
        TypedExpr {
            kind: TypedExprKind::Match {
                scrutinee: Box::new(typed_scrutinee),
                arms: typed_arms,
            },
            ty: if matches!(match_ty, Ty::FusedRecipe(_)) {
                Ty::Error
            } else {
                match_ty
            },
            span,
        }
    }

    #[inline(never)]
    fn check_return_expr(&mut self, val_opt: Option<&Box<Expr>>, span: Span) -> TypedExpr {
        let mut target_idx: Option<usize> = None;
        let mut crossed_handle = false;
        let mut in_const = false;
        for (idx, sc) in self.return_scopes.iter().enumerate().rev() {
            match sc {
                ReturnScope::HandleBody | ReturnScope::HandleArm => {
                    crossed_handle = true;
                }
                ReturnScope::Const => {
                    in_const = true;
                    break;
                }
                ReturnScope::Fn(_) | ReturnScope::Closure(_) => {
                    target_idx = Some(idx);
                    break;
                }
            }
        }
        if in_const || target_idx.is_none() {
            self.diagnostics.push(
                self.diag(
                    E0208_INVALID_OPERATION,
                    "`return` is only allowed inside a `fn` or closure body",
                    span,
                )
                .with_hint("Use a pure expression inside `const` initializers."),
            );
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Never,
                span,
            };
        }
        if crossed_handle {
            self.diagnostics.push(
        self
          .diag(
            E0208_INVALID_OPERATION,
            "`return` cannot cross a `handle` boundary",
            span,
          )
          .with_hint("Return the value as the tail expression of the `handle` block or handler arm instead."),
      );
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Never,
                span,
            };
        }
        let tidx = target_idx.unwrap();
        let target_expected = match &self.return_scopes[tidx] {
            ReturnScope::Fn(t) => Some(t.clone()),
            ReturnScope::Closure(opt) => opt.clone(),
            _ => None,
        };
        let typed_val = match val_opt {
            Some(expr) => {
                let te = self.check_expr(expr, target_expected.as_ref());
                let te_ty = self.resolve_ty(&te.ty);
                if let Ty::FusedStream(_) = te_ty {
                    self.diagnostics.push(
                        self.diag(
                            E0208_INVALID_OPERATION,
                            "fused stream is transient and cannot be returned",
                            te.span,
                        )
                        .with_hint(
                            "Terminate the chain with `.write_col(...)`, `.write_vec(...)`, `.fold(...)`, or `.sum()`.",
                        ),
                    );
                }
                if let Some(ref exp_ty) = target_expected {
                    if *exp_ty != Ty::Error && te_ty != Ty::Error {
                        self.expect_ty_match(exp_ty, &te_ty, te.span, "`return` value");
                    }
                } else if te_ty != Ty::Error
                    && te_ty != Ty::Unknown
                    && te_ty != Ty::Never
                    && let ReturnScope::Closure(slot) = &mut self.return_scopes[tidx]
                {
                    *slot = Some(te_ty);
                }
                Some(Box::new(te))
            }
            None => {
                if let Some(ref exp_ty) = target_expected {
                    if *exp_ty != Ty::Error {
                        self.expect_ty_match(exp_ty, &Ty::Unit, span, "bare `return`");
                    }
                } else if let ReturnScope::Closure(slot) = &mut self.return_scopes[tidx] {
                    *slot = Some(Ty::Unit);
                }
                None
            }
        };
        TypedExpr {
            kind: TypedExprKind::Return { value: typed_val },
            ty: Ty::Never,
            span,
        }
    }

    fn is_std_builtin_module_call(&self, mod_part: &str, func_part: &str) -> bool {
        match mod_part {
            "vec" | "std::collections::vec"
                if matches!(
                    func_part,
                    "new"
                        | "with_capacity"
                        | "repeat"
                        | "from_array"
                        | "len"
                        | "get"
                        | "push"
                        | "set"
                        | "pop"
                        | "slice"
                        | "update"
                        | "swap"
                        | "append"
                        | "reverse"
                        | "sort_by_key"
                        | "dedup"
                        | "binary_search"
                        | "permutations"
                        | "combinations"
                        | "next_permutation"
                ) =>
            {
                return true;
            }
            "slice" | "std::collections::slice"
                if matches!(func_part, "slice" | "len" | "is_empty" | "get" | "to_vec") =>
            {
                return true;
            }
            "array" | "std::collections::array"
                if matches!(func_part, "len" | "get" | "set" | "from_vec") =>
            {
                return true;
            }
            "grid" | "std::collections::grid"
                if matches!(
                    func_part,
                    "new" | "width" | "height" | "get" | "set" | "coords" | "entries"
                ) =>
            {
                return true;
            }
            "soa"
                if matches!(
                    func_part,
                    "new"
                        | "with_capacity"
                        | "len"
                        | "push"
                        | "swap_remove"
                        | "map_col"
                        | "get"
                        | "set"
                ) =>
            {
                return true;
            }
            "arena" | "std::collections::arena"
                if matches!(func_part, "new" | "alloc" | "get" | "set" | "len") =>
            {
                return true;
            }
            "deque" | "std::collections::deque"
                if matches!(
                    func_part,
                    "new" | "len" | "push_back" | "push_front" | "pop_front" | "pop_back" | "get"
                ) =>
            {
                return true;
            }
            "heap" | "std::collections::heap"
                if matches!(func_part, "new" | "len" | "push" | "peek" | "pop") =>
            {
                return true;
            }
            "nonempty" | "std::collections::nonempty"
                if matches!(
                    func_part,
                    "new" | "from_vec" | "head" | "len" | "push" | "get"
                ) =>
            {
                return true;
            }
            "sorted_map" | "std::collections::sorted_map"
                if matches!(
                    func_part,
                    "new" | "len" | "insert" | "get" | "min_key" | "keys"
                ) =>
            {
                return true;
            }
            "error" | "std::error" if matches!(func_part, "new" | "other") => return true,
            "float" | "std::float"
                if matches!(
                    func_part,
                    "is_nan"
                        | "is_finite"
                        | "ieee_eq"
                        | "minimum"
                        | "maximum"
                        | "clamp"
                        | "format_fixed"
                ) =>
            {
                return true;
            }
            "iter" | "std::iter" if matches!(func_part, "max" | "min") => return true,
            "map" | "std::map"
                if matches!(
                    func_part,
                    "new"
                        | "len"
                        | "insert"
                        | "get"
                        | "contains"
                        | "remove"
                        | "keys"
                        | "values"
                        | "update"
                ) =>
            {
                return true;
            }
            "set" | "std::set"
                if matches!(
                    func_part,
                    "new"
                        | "len"
                        | "insert"
                        | "remove"
                        | "contains"
                        | "to_vec"
                        | "union"
                        | "intersection"
                        | "difference"
                ) =>
            {
                return true;
            }
            "string" | "std::string" if matches!(func_part, "len" | "concat" | "eq") => {
                return true;
            }
            "hasher" | "std::hasher"
                if matches!(
                    func_part,
                    "new"
                        | "new_seeded"
                        | "write_bool"
                        | "write_char"
                        | "write_i32"
                        | "write_i64"
                        | "write_u8"
                        | "write_u16"
                        | "write_u32"
                        | "write_u64"
                        | "write_usize"
                        | "write_f32"
                        | "write_f64"
                        | "write_string"
                        | "finish"
                ) =>
            {
                return true;
            }
            _ => {}
        }
        let std_path = match mod_part {
            "std::string" | "string" => "std::string",
            "std::math" | "math" => {
                let math_visible = self.math_loaded
                    || self.current_checking_module.as_deref().is_some_and(|cm| {
                        self.scope_ancestors(cm).into_iter().any(|anc| {
                            self.module_imports
                                .get(&anc)
                                .is_some_and(|s| s.imported_modules.contains("std::math"))
                        })
                    });
                if !math_visible {
                    return false;
                }
                "std::math"
            }
            "bigint" => "bigint",
            "regex" => "regex",
            "sqlite" => "sqlite",
            "postgres" => "postgres",
            "hob" => "hob",
            other => other,
        };
        self.std_module_builtins
            .get(std_path)
            .is_some_and(|builtins| builtins.contains(func_part))
    }

    fn is_known_module_prefix(&self, mod_part: &str) -> bool {
        self.resolve_module_prefix_in_scope(mod_part).is_some()
            || self.implicit_std_modules.contains(mod_part)
    }

    fn is_static_namespace_head(&self, head: &str) -> bool {
        self.is_known_module_prefix(head)
            || self.type_names.contains_key(head)
            || self.effect_names.contains_key(head)
            || self.effect_aliases.contains_key(head)
            || matches!(
                head,
                "std"
                    | "Option"
                    | "Result"
                    | "Step"
                    | "ErrorKind"
                    | "FileType"
                    | "Ordering"
                    | "ParseError"
                    | "Console"
                    | "Fs"
                    | "Io"
                    | "Clock"
                    | "Shell"
                    | "Sys"
                    | "Async"
                    | "Ffi"
                    | "Failed"
                    | "Ord"
                    | "Eq"
                    | "Hash"
                    | "Show"
                    | "Numeric"
                    | "Parse"
                    | "ParseRadix"
                    | "AsPath"
                    | "Float"
                    | "Signed"
            )
    }

    fn check_forbidden_pascal_module_call(&mut self, fn_name: &str, span: Span) -> bool {
        let Some((prefix, member)) = fn_name.split_once("::") else {
            return false;
        };
        let lower = match prefix {
            "Math" => "math",
            "Vec" => "vec",
            "Slice" => "slice",
            "Array" => "array",
            "String" => "string",
            "BigInt" => "bigint",
            "Regex" => "regex",
            "Io" => "io",
            "Map" => "map",
            "Set" => "set",
            "Grid" => "grid",
            "Arena" => "arena",
            "Deque" => "deque",
            "Heap" => "heap",
            "NonEmpty" => "nonempty",
            "SortedMap" => "sorted_map",
            "Float"
                if !matches!(
                    member,
                    "abs"
                        | "floor"
                        | "ceil"
                        | "round"
                        | "trunc"
                        | "sqrt"
                        | "is_nan"
                        | "is_infinite"
                        | "is_finite"
                ) =>
            {
                "float"
            }
            "Error" => "error",
            _ => return false,
        };
        let hint = if prefix == "Io"
            && matches!(member, "print" | "println" | "eprint" | "eprintln")
        {
            format!(
                "Use Prelude `{member}(...)`, lowercase `io::{member}(...)`, or effect `Console::{member}(...)`."
            )
        } else {
            format!(
                "Module namespaces use lowercase names in Gobln. Use `{lower}::{member}(...)` or dot-call syntax `x.{member}(...)`."
            )
        };
        self.diagnostics.push(
      self
        .diag(
          E0203_UNDEFINED_SYMBOL,
          format!("PascalCase module qualifier `{prefix}` is not allowed; use lowercase `{lower}::{member}`"),
          span,
        )
        .with_expected(format!("`{lower}::{member}`"))
        .with_actual(format!("`{prefix}::{member}`"))
        .with_hint(hint),
    );
        true
    }

    fn check_call(
        &mut self,
        callee: &Expr,
        type_args: &[TypeExpr],
        args: &[Expr],
        arg_labels: &[Option<(String, Span)>],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        for lbl in arg_labels.iter().flatten() {
            self.diagnostics.push(
        self
          .diag(
            E0207_INVALID_FIELD,
            format!("labeled argument `{}: ...` is not allowed on regular function calls", lbl.0),
            lbl.1,
          )
          .with_expected("positional argument")
          .with_actual(format!("{}: ...", lbl.0))
          .with_hint("Named arguments are only allowed on nominal `type` record constructors and named-field `enum` variants."),
      );
        }
        let raw_name = match &callee.kind {
            ExprKind::Var(n) => {
                if let Some((head, tail)) = n.split_once("::")
                    && (self.lookup_var(head).is_some()
                        || self.lookup_const_in_scope(head).is_some())
                {
                    let mut new_args = Vec::with_capacity(args.len() + 1);
                    new_args.push(Expr {
                        kind: ExprKind::Var(head.to_string()),
                        span: callee.span,
                    });
                    new_args.extend(args.iter().cloned());
                    let mut new_labels = Vec::with_capacity(arg_labels.len() + 1);
                    new_labels.push(None);
                    new_labels.extend(arg_labels.iter().cloned());
                    let desugared_callee = Expr {
                        kind: ExprKind::Var(tail.to_string()),
                        span: callee.span,
                    };
                    return self.check_call(
                        &desugared_callee,
                        type_args,
                        &new_args,
                        &new_labels,
                        expected,
                        span,
                    );
                }
                n.clone()
            }
            ExprKind::Path(segments) => {
                if segments.first().map(String::as_str) == Some("std") {
                    match self.resolve_std_call_callee(
                        segments,
                        type_args,
                        args,
                        arg_labels,
                        expected,
                        callee.span,
                        span,
                    ) {
                        Ok(name) => name,
                        Err(ret) => return ret,
                    }
                } else {
                    let joined = segments.join("::");
                    if let Some((raw_mod_part, func_part)) = joined.rsplit_once("::") {
                        let mod_part = self
                            .resolve_inline_module_prefix_in_scope(raw_mod_part)
                            .or_else(|| self.module_aliases.get(raw_mod_part).cloned())
                            .or_else(|| {
                                self.loaded_module_prefixes
                                    .get(raw_mod_part)
                                    .filter(|t| self.inline_modules.contains(*t))
                                    .cloned()
                            })
                            .unwrap_or_else(|| raw_mod_part.to_string());
                        let has_fn = self
                            .qualified_module_fns
                            .contains_key(&(mod_part.clone(), func_part.to_string()))
                            || self
                                .qualified_module_generic_fns
                                .contains_key(&(mod_part.clone(), func_part.to_string()))
                            || self
                                .module_pub_generic_fns
                                .get(&mod_part)
                                .is_some_and(|m| m.contains_key(func_part))
                            || self.is_std_builtin_module_call(&mod_part, func_part);
                        if has_fn {
                            format!("{mod_part}::{func_part}")
                        } else if self.is_known_module_prefix(&mod_part) {
                            let owner_mod = self
                                .loaded_module_prefixes
                                .get(&mod_part)
                                .map(String::as_str)
                                .unwrap_or(&mod_part);
                            let is_private = self
                                .module_all_fns
                                .get(owner_mod)
                                .is_some_and(|m| m.contains_key(func_part))
                                || self
                                    .module_all_generic_fns
                                    .get(owner_mod)
                                    .is_some_and(|m| m.contains_key(func_part));
                            let msg = if is_private {
                                format!("function `{func_part}` in module `{owner_mod}` is private")
                            } else {
                                format!("module `{owner_mod}` has no function `{func_part}`")
                            };
                            self.diagnostics.push(self.diag(
                                E0203_UNDEFINED_SYMBOL,
                                msg,
                                callee.span,
                            ));
                            return self.err_expr(span);
                        } else {
                            joined
                        }
                    } else {
                        joined
                    }
                }
            }
            ExprKind::FieldAccess { base, field } => match self.check_call_field_access_callee(
                callee, base, field, type_args, args, arg_labels, expected, span,
            ) {
                Ok(name) => name,
                Err(ret) => return ret,
            },
            ExprKind::Lambda(lam) => {
                return self.check_call_lambda_callee(callee, lam, args, expected, span);
            }
            _ => return self.check_call_expr_callee(callee, args, span),
        };

        // Resolve alias on `TypeAlias::method` -> `CanonicalType::method`
        let fn_name = if let Some((head, tail)) = raw_name.split_once("::") {
            let canon = self.resolve_alias(head);
            format!("{canon}::{tail}")
        } else {
            raw_name
        };

        // Reject abolished PascalCase module qualifiers (`Math::*`, `Vec::*`, `Slice::*`, `Array::*`,
        // `String::*`, `BigInt::*`, `Io::*`, `Map::*`, `Set::*`) with clear lowercase migration hints.
        if self.check_forbidden_pascal_module_call(&fn_name, callee.span) {
            return self.err_expr(span);
        }

        // 0b. Direct call to a local Tier 1 capturing lambda variable (`let f = |x: i64| x + k; f(5)`),
        //     a specialized non-capturing fn-ref alias, or a `fn`-typed parameter inside a HOF template.
        if !fn_name.contains("::")
            && let Some(var_ty) = self.lookup_var(&fn_name)
        {
            if matches!(var_ty, Ty::Closure(_)) {
                return self.check_closure_var_call(&fn_name, var_ty, args, span);
            } else if let Ty::Fn {
                params,
                ret,
                effects,
            } = var_ty
            {
                if let Some(fid) = self.lookup_fn_ref_alias(&fn_name) {
                    self.ast_path.push(format!("call:{fn_name}"));
                    let res = self.check_single_fn_call(&fn_name, fid, type_args, args, span);
                    self.ast_path.pop();
                    return res;
                }
                let callee_expr = TypedExpr {
                    kind: TypedExprKind::Var(fn_name.clone()),
                    ty: Ty::Fn {
                        params,
                        ret,
                        effects,
                    },
                    span: callee.span,
                };
                return self.check_indirect_call(callee_expr, &fn_name, args, span);
            }
        }

        // 0. Conversion primitives (`bitcast[u64](x)` / `x.bitcast[u64]()`, `retag[Id[Admin]](id)` / `id.retag[Id[Admin]]()`, `widen[i64](x)`, `narrow[i32](x)`)
        if let Some(conv_kind) = match fn_name.as_str() {
            "bitcast" => Some(ConvKind::Bitcast),
            "retag" => Some(ConvKind::Retag),
            "widen" => Some(ConvKind::Widen),
            "narrow" => Some(ConvKind::Narrow),
            _ => None,
        } {
            if type_args.len() != 1 || args.len() != 1 {
                self.diagnostics.push(
          self
            .diag(
              E0206_ARITY_MISMATCH,
              format!(
                "`{fn_name}[Target](expr)` expects 1 type argument and 1 value argument, found {} type arg(s) and {} value arg(s)",
                type_args.len(),
                args.len()
              ),
              span,
            )
            .with_expected(format!("`{fn_name}[Target](expr)` or `expr.{fn_name}[Target]()`")),
        );
                return self.err_expr(span);
            }
            return self.check_conv(conv_kind, &type_args[0], &args[0], span);
        }

        // 1. Bounded traversal primitives & converge.
        //    For unqualified/dot-call `max`/`min` (2 args) and `clamp` (any arity), route to
        //    `Ord.{max, min, clamp}` unless shadowed by a lexical user/imported function or ADL.
        let skip_traversal = if matches!(fn_name.as_str(), "max" | "min") && args.len() == 2 {
            if self.has_lexical_fn_for_call(&fn_name)
                || self.should_defer_prelude_to_user_or_adl(&fn_name, &args[0], false)
            {
                true
            } else {
                let ord_name = format!("Ord::{fn_name}");
                if let Some(res) =
                    self.try_check_trait_or_test_call(&ord_name, type_args, args, expected, span)
                {
                    return res;
                }
                false
            }
        } else {
            false
        };
        if fn_name == "clamp"
            && !self.has_lexical_fn_for_call("clamp")
            && (args.is_empty()
                || !self.should_defer_prelude_to_user_or_adl("clamp", &args[0], false))
            && let Some(res) =
                self.try_check_trait_or_test_call("Ord::clamp", type_args, args, expected, span)
        {
            return res;
        }
        if !skip_traversal
            && let Some(res) = self.try_check_traversal(&fn_name, args, expected, span)
        {
            return res;
        }

        // 2. Builtin collection & string intrinsics (`vec.*`, `array.*`, `map.*`, `set.*`, ...)
        if let Some(res) = self.try_check_intrinsic(&fn_name, type_args, args, expected, span) {
            return res;
        }

        // 3. Built-in / user trait method calls (`Show.show`, `Eq.eq`, `MyTrait.foo`, `assert`, `assert_eq`)
        if let Some(res) =
            self.try_check_trait_or_test_call(&fn_name, type_args, args, expected, span)
        {
            return res;
        }

        // 3b. Phase 4 effects, `Failed.raise`, `Result.or_fail`, `context`, `catch`, `Async.*`, and `extern "C"` FFI calls.
        if let Some(res) = self.try_check_phase4_call(&fn_name, type_args, args, expected, span) {
            return res;
        }

        // 3c. HTML DSL element builders imported from `std.html` (`div`, `h1`, `h2`, `p`, `span`, `button`, `a`, `ul`, `li`, `text`).
        if self.html_imported.contains(&fn_name)
            && let Some(res) = self.try_check_html_call(&fn_name, args, span)
        {
            return res;
        }

        // 4. Generic user & stdlib function instantiation (`fn foo[T: Eq + Show](...)`, `PriorityQueue.new[T]()`)
        if !fn_name.contains('.')
            && let Some(local_fid) = self.lookup_local_fn(&fn_name)
        {
            self.ast_path.push(format!("call:{fn_name}"));
            let res = self.check_single_fn_call(&fn_name, local_fid, type_args, args, span);
            self.ast_path.pop();
            return res;
        }
        if let Some((type_part, func_part)) = fn_name.rsplit_once("::")
            && let Some((mod_path, gdecl)) = self
                .qualified_generic_type_fns
                .get(&(type_part.to_string(), func_part.to_string()))
                .cloned()
        {
            return self.check_generic_fn_call_in_module(
                &gdecl,
                Some(&mod_path),
                type_args,
                args,
                expected,
                span,
            );
        }
        if let Some((mod_part, func_part)) = fn_name.rsplit_once("::")
            && let Some((owner_mod, gdecls)) = self
                .qualified_module_generic_fns
                .get(&(mod_part.to_string(), func_part.to_string()))
                .cloned()
            && gdecls.len() == 1
        {
            return self.check_generic_fn_call_in_module(
                &gdecls[0],
                Some(&owner_mod),
                type_args,
                args,
                expected,
                span,
            );
        }
        if let Some((mod_part, func_part)) = fn_name.rsplit_once("::")
            && let Some(gdecls) = self
                .module_pub_generic_fns
                .get(mod_part)
                .and_then(|m| m.get(func_part))
                .cloned()
            && gdecls.len() == 1
        {
            return self.check_generic_fn_call_in_module(
                &gdecls[0],
                Some(mod_part),
                type_args,
                args,
                expected,
                span,
            );
        }
        if let Some(ref cur_mod) = self.current_checking_module.clone()
            && !fn_name.contains('.')
        {
            for anc in self.scope_ancestors(cur_mod) {
                if let Some(gdecls) = self
                    .module_all_generic_fns
                    .get(&anc)
                    .and_then(|m| m.get(&fn_name))
                    .cloned()
                    && gdecls.len() == 1
                {
                    return self.check_generic_fn_call_in_module(
                        &gdecls[0],
                        Some(&anc),
                        type_args,
                        args,
                        expected,
                        span,
                    );
                }
                if let Some(src_mod) = self
                    .module_imports
                    .get(&anc)
                    .and_then(|s| s.imported_symbols.get(&fn_name))
                    .cloned()
                    && let Some(gdecls) = self
                        .module_pub_generic_fns
                        .get(&src_mod)
                        .and_then(|m| m.get(&fn_name))
                        .cloned()
                    && gdecls.len() == 1
                {
                    return self.check_generic_fn_call_in_module(
                        &gdecls[0],
                        Some(&src_mod),
                        type_args,
                        args,
                        expected,
                        span,
                    );
                }
            }
        }
        if let Some(gdecl) = self.generic_fn_decls.get(&fn_name).cloned() {
            // Rule 1 staged fallback: if a generic lexical fn has a concrete first param that does NOT
            // unify with arg0, allow Controlled First-Argument ADL to resolve on arg0's defining module.
            if !fn_name.contains('.') && !args.is_empty() && !gdecl.params.is_empty() {
                let diag_snap = self.diagnostics.len();
                let tv_snap = self.ty_vars.clone();
                let recipe_snap = self.recipe_binding_scopes.clone();
                let recipe_id_snap = self.next_recipe_id;
                let probe0 = self.check_expr(&args[0], None);
                let arg0_ty = self.resolve_ty(&probe0.ty);
                self.diagnostics.truncate(diag_snap);
                self.ty_vars = tv_snap;
                self.recipe_binding_scopes = recipe_snap;
                self.next_recipe_id = recipe_id_snap;
                if arg0_ty != Ty::Error
                    && !self.generic_first_param_matches(&gdecl, &arg0_ty)
                    && let AdlOutcome::Resolved(res) =
                        self.try_check_adl_call(&fn_name, type_args, args, expected, span, None)
                {
                    return res;
                }
            }
            let owner_mod = self.generic_fn_owners.get(&fn_name).cloned();
            return self.check_generic_fn_call_in_module(
                &gdecl,
                owner_mod.as_deref(),
                type_args,
                args,
                expected,
                span,
            );
        }

        self.check_call_regular_or_adl(callee, &fn_name, type_args, args, expected, span)
    }

    #[inline(never)]
    fn check_call_field_access_callee(
        &mut self,
        callee: &Expr,
        base: &Expr,
        field: &String,
        type_args: &[TypeExpr],
        args: &[Expr],
        arg_labels: &[Option<(String, Span)>],
        expected: Option<&Ty>,
        span: Span,
    ) -> Result<String, TypedExpr> {
        // Static `.` path check (`heap.new()`, `Option.Some(1)`, `Console.println("x")`, `Ord.clamp(...)`).
        if let ExprKind::Var(head) = &base.kind
            && self.lookup_var(head).is_none()
            && self.lookup_const_in_scope(head).is_none()
            && self.is_static_namespace_head(head)
        {
            self.diagnostics.push(
                self.diag(
                    E0109_FORBIDDEN_CONSTRUCT,
                    format!(
                        "static `.` path `{head}.{field}` is not allowed; use `{head}::{field}`"
                    ),
                    callee.span,
                )
                .with_expected("`::`")
                .with_actual("`.`")
                .with_hint("use '::' for module, type, and enum paths"),
            );
            return Err(self.err_expr(span));
        }
        // Value receiver dot-call (`expr.fn(args)` / `expr.fn[T](args)`).
        let module_target: Option<Result<String, String>> = None;

        if let Some(res) = module_target {
            match res {
                Ok(name) => return Ok(name),
                Err(msg) => {
                    self.diagnostics
                        .push(self.diag(E0203_UNDEFINED_SYMBOL, msg, callee.span));
                    return Err(self.err_expr(span));
                }
            }
        } else {
            // Case 2 & 3: Value receiver dot-call (`expr.fn(args)` / `expr.fn[T](args)`).
            // First probe `base` to (a) surface unknown-field diagnostics on unparenthesized `x.mod.fn(...)`
            // and (b) enforce record function-field precedence over dot-call sugar.
            let diag_snap = self.diagnostics.len();
            let tv_snap = self.ty_vars.clone();
            let recipe_snap = self.recipe_binding_scopes.clone();
            let recipe_id_snap = self.next_recipe_id;
            let probed_base = self.check_expr(base, None);
            let base_ty = self.resolve_ty(&probed_base.ty);
            let base_had_errors = self.diagnostics.len() > diag_snap;

            if base_had_errors && matches!(base.kind, ExprKind::FieldAccess { .. }) {
                if let ExprKind::FieldAccess {
                    field: maybe_mod, ..
                } = &base.kind
                    && (self.is_known_module_prefix(maybe_mod)
                        || matches!(maybe_mod.as_str(), "math" | "bigint" | "regex" | "io"))
                    && let Some(last_diag) = self.diagnostics.last_mut()
                {
                    last_diag.hint = Some(format!(
                        "Unparenthesized `expr.mod.fn(...)` is parsed as field access. To call a module-qualified function with dot syntax, parenthesize the path: `expr.({maybe_mod}::{field})(...)`."
                    ));
                }
                return Err(self.err_expr(span));
            }

            let fn_field_conflict = if let Ty::Struct(sid) = &base_ty {
                self.structs[sid.0]
                    .fields
                    .iter()
                    .enumerate()
                    .find(|(_, (fname, fty))| fname == field && matches!(fty, Ty::Fn { .. }))
                    .map(|(fidx, (_, fty))| (*sid, fidx, fty.clone()))
            } else {
                None
            };
            self.diagnostics.truncate(diag_snap);
            self.ty_vars = tv_snap;
            self.recipe_binding_scopes = recipe_snap;
            self.next_recipe_id = recipe_id_snap;

            if let Some((sid, field_idx, field_ty)) = fn_field_conflict {
                let typed_base = self.check_expr(base, None);
                let field_expr = TypedExpr {
                    kind: TypedExprKind::FieldAccess {
                        base: Box::new(typed_base),
                        type_id: sid,
                        field_idx,
                    },
                    ty: field_ty,
                    span: callee.span,
                };
                return Err(self.check_indirect_call(field_expr, field, args, span));
            }

            // Case 4: Koka-style dot-call desugaring: `base.field[T](args)` -> `field[T](base, args)`.
            let mut new_args = Vec::with_capacity(args.len() + 1);
            new_args.push(base.clone());
            new_args.extend(args.iter().cloned());
            let mut new_labels = Vec::with_capacity(arg_labels.len() + 1);
            new_labels.push(None);
            new_labels.extend(arg_labels.iter().cloned());
            let desugared_callee = Expr {
                kind: ExprKind::Var(field.clone()),
                span: callee.span,
            };
            return Err(self.check_call(
                &desugared_callee,
                type_args,
                &new_args,
                &new_labels,
                expected,
                span,
            ));
        }
    }

    #[inline(never)]
    fn check_call_lambda_callee(
        &mut self,
        callee: &Expr,
        lam: &Lambda,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        // Immediate lambda call: `(|x: i64| x + k)(5)` or `(|x| x + k)(5)`.
        let mut typed_args = Vec::with_capacity(args.len());
        let mut inferred_param_tys = Vec::with_capacity(args.len());
        for (i, arg) in args.iter().enumerate() {
            let annot = lam
                .param_tys
                .get(i)
                .and_then(|o| o.as_ref())
                .map(|te| self.resolve_type_expr(te));
            let ta = self.check_expr(arg, annot.as_ref());
            if let Some(ref aty) = annot {
                self.expect_ty_match(aty, &ta.ty, ta.span, "lambda argument");
                inferred_param_tys.push(aty.clone());
            } else {
                inferred_param_tys.push(ta.ty.clone());
            }
            typed_args.push(ta);
        }
        let expected_ret = lam
            .ret_type
            .as_ref()
            .map(|rt| self.resolve_type_expr(rt))
            .or_else(|| expected.cloned());
        let captures = crate::closure::collect_lambda_free_vars(self, lam);
        if captures.is_empty() {
            let typed_lam =
                self.check_lambda(lam, inferred_param_tys, expected_ret.as_ref(), false);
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
                kind: TypedExprKind::Call {
                    func: fn_id,
                    args: typed_args,
                },
                ty: ret_ty,
                span,
            };
        }
        let closure_expr = self.build_tier1_closure_expr(
            lam,
            captures,
            inferred_param_tys,
            expected_ret.as_ref(),
            callee.span,
        );
        let Ty::Closure(c) = &closure_expr.ty else {
            return self.err_expr(span);
        };
        let fn_id = c.fn_id;
        let ret_ty = c.ret.clone();
        return TypedExpr {
            kind: TypedExprKind::ClosureCall {
                fn_id,
                env: Box::new(closure_expr),
                args: typed_args,
            },
            ty: ret_ty,
            span,
        };
    }

    #[inline(never)]
    fn check_call_expr_callee(&mut self, callee: &Expr, args: &[Expr], span: Span) -> TypedExpr {
        let typed_callee = self.check_expr(callee, None);
        let callee_ty = self.resolve_ty(&typed_callee.ty);
        match callee_ty {
            Ty::Fn { .. } => {
                return self.check_indirect_call(typed_callee, "<expr>", args, span);
            }
            Ty::Closure(c) => {
                let fn_id = c.fn_id;
                let params = c.params;
                let ret = c.ret;
                let effects = c.effects;
                if args.len() != params.len() {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "closure expects {} argument(s), found {}",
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
                    self.require_effect_with_actual(eff, Some(&effects), "<closure>", span);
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
                            &format!("argument {}", idx + 1),
                        );
                    }
                    typed_args.push(ta);
                }
                return TypedExpr {
                    kind: TypedExprKind::ClosureCall {
                        fn_id,
                        env: Box::new(typed_callee),
                        args: typed_args,
                    },
                    ty: ret,
                    span,
                };
            }
            Ty::Error => return self.err_expr(span),
            other => {
                self.diagnostics.push(self.diag(
                    E0208_INVALID_OPERATION,
                    format!(
                        "expression of type `{}` is not callable",
                        self.ty_str(&other)
                    ),
                    callee.span,
                ));
                return self.err_expr(span);
            }
        }
    }

    #[inline(never)]
    fn check_call_regular_or_adl(
        &mut self,
        callee: &Expr,
        fn_name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        // 5. Regular / overloaded user & stdlib function call (including type/module-qualified disambiguation
        //    and Controlled First-Argument ADL staged fallback).
        self.ast_path.push(format!("call:{fn_name}"));
        let qualified_target = fn_name.rsplit_once("::").and_then(|(prefix, f)| {
            if let Some(fids) = self
                .qualified_module_fns
                .get(&(prefix.to_string(), f.to_string()))
            {
                Some(fids.clone())
            } else {
                self.qualified_type_fns
                    .get(&(prefix.to_string(), f.to_string()))
                    .map(|&fid| vec![fid])
            }
        });
        let candidates: Option<Vec<FnId>> = if let Some(fids) = qualified_target {
            Some(fids)
        } else if let Some(ref cur_mod) = self.current_checking_module {
            self.scope_ancestors(cur_mod)
                .into_iter()
                .find_map(|anc| {
                    self.module_all_fns
                        .get(&anc)
                        .and_then(|m| m.get(fn_name))
                        .cloned()
                        .or_else(|| {
                            self.module_imports
                                .get(&anc)
                                .and_then(|scope| scope.imported_symbols.get(fn_name))
                                .and_then(|src_mod| self.module_pub_fns.get(src_mod))
                                .and_then(|m| m.get(fn_name))
                                .cloned()
                        })
                })
                .or_else(|| self.fn_overloads.get(fn_name).cloned())
        } else {
            self.fn_overloads.get(fn_name).cloned()
        };

        let res = if let Some(cands) = candidates {
            if cands.len() == 1 {
                let fn_id = cands[0];
                let sig = self.fn_sigs[fn_id.0].clone();
                // Rule 1 staged fallback: if the single lexical candidate cannot unify with arg0,
                // try Controlled First-Argument ADL before emitting a type/arity mismatch.
                let adl_fallback = if !fn_name.contains('.') && !args.is_empty() {
                    if sig.params.is_empty() {
                        if !(args.len() == 1 && matches!(args[0].kind, ExprKind::UnitLit)) {
                            match self
                                .try_check_adl_call(fn_name, type_args, args, expected, span, None)
                            {
                                AdlOutcome::Resolved(te) => Some(te),
                                _ => None,
                            }
                        } else {
                            None
                        }
                    } else {
                        let diag_snap = self.diagnostics.len();
                        let tv_snap = self.ty_vars.clone();
                        let recipe_snap = self.recipe_binding_scopes.clone();
                        let recipe_id_snap = self.next_recipe_id;
                        let probe0 = self.check_expr(&args[0], Some(&sig.params[0].1));
                        let p0_resolved = self.resolve_ty(&probe0.ty);
                        let matches_lex = p0_resolved == Ty::Error
                            || self.unify_tys(&sig.params[0].1, &p0_resolved).is_some();
                        self.diagnostics.truncate(diag_snap);
                        self.ty_vars = tv_snap;
                        self.recipe_binding_scopes = recipe_snap;
                        self.next_recipe_id = recipe_id_snap;
                        if !matches_lex {
                            match self
                                .try_check_adl_call(fn_name, type_args, args, expected, span, None)
                            {
                                AdlOutcome::Resolved(te) => Some(te),
                                _ => None,
                            }
                        } else {
                            None
                        }
                    }
                } else {
                    None
                };
                if let Some(te) = adl_fallback {
                    te
                } else {
                    self.check_single_fn_call(fn_name, fn_id, type_args, args, span)
                }
            } else {
                // Multi-candidate first-argument type-directed static dispatch (with ADL fallback if none unify).
                self.check_overloaded_call(fn_name, &cands, type_args, args, expected, span)
            }
        } else if !fn_name.contains('.') && !args.is_empty() {
            match self.try_check_adl_call(fn_name, type_args, args, expected, span, None) {
                AdlOutcome::Resolved(te) => te,
                AdlOutcome::Blocked(hint) => {
                    let d = self
                        .diag(
                            E0203_UNDEFINED_SYMBOL,
                            format!("undefined function `{fn_name}`"),
                            callee.span,
                        )
                        .with_hint(hint);
                    self.diagnostics.push(d);
                    self.err_expr(span)
                }
                AdlOutcome::PrivateInModule(def_mod) => {
                    let d = self
          .diag(
            E0203_UNDEFINED_SYMBOL,
            format!("function `{fn_name}` in module `{def_mod}` is private"),
            callee.span,
          )
          .with_hint(format!(
            "No visibility keyword exists in gobln; verify `{fn_name}` is defined in `{def_mod}`."
          ));
                    self.diagnostics.push(d);
                    self.err_expr(span)
                }
                AdlOutcome::NoFirstParamMatch {
                    module,
                    arg0_ty,
                    candidates,
                } => {
                    let d = self
          .diag(
            E0202_TYPE_MISMATCH,
            format!(
              "no public function `{fn_name}` in module `{module}` matches first argument type `{}`",
              self.ty_str(&arg0_ty)
            ),
            args[0].span,
          )
          .with_actual(self.ty_str(&arg0_ty))
          .with_hint(format!(
            "Available public `{fn_name}` candidates in `{module}`: {candidates}. Qualify explicitly with `{module}.{fn_name}(...)` if intended."
          ));
                    self.diagnostics.push(d);
                    self.err_expr(span)
                }
                AdlOutcome::NotFound { module } => {
                    self.emit_undefined_fn_diag(fn_name, callee.span, module.as_deref());
                    self.err_expr(span)
                }
            }
        } else {
            self.emit_undefined_fn_diag(fn_name, callee.span, None);
            self.err_expr(span)
        };
        self.ast_path.pop();
        res
    }

    pub(crate) fn check_lambda(
        &mut self,
        lam: &Lambda,
        param_tys: Vec<Ty>,
        expected_ret: Option<&Ty>,
        allow_guard: bool,
    ) -> TypedLambda {
        if lam.params.len() != param_tys.len() {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "lambda expects {} parameter(s), found {}",
                        param_tys.len(),
                        lam.params.len()
                    ),
                    lam.span,
                )
                .with_expected(param_tys.len().to_string())
                .with_actual(lam.params.len().to_string()),
            );
        }
        let prev_guard = self.in_guard_block;
        self.in_guard_block = allow_guard;
        self.push_scope();
        let mut typed_params = Vec::with_capacity(param_tys.len());
        for (i, mut pty) in param_tys.into_iter().enumerate() {
            let pname = lam
                .params
                .get(i)
                .cloned()
                .unwrap_or_else(|| "_".to_string());
            if let Some(Some(annot_te)) = lam.param_tys.get(i) {
                let annot_ty = self.resolve_type_expr(annot_te);
                if pty != Ty::Unknown && pty != Ty::Error {
                    self.expect_ty_match(
                        &pty,
                        &annot_ty,
                        annot_te.span,
                        "lambda parameter type annotation",
                    );
                }
                pty = annot_ty;
            }
            if pname != "_" {
                let _ = self.check_forbidden_shadow(&pname, "closure parameter", lam.span, false);
                self.define_var(pname.clone(), pty.clone());
            }
            typed_params.push((pname, pty));
        }
        let annot_ret = lam
            .ret_type
            .as_ref()
            .map(|rt| (self.resolve_type_expr(rt), rt.span));
        let body_exp = annot_ret.as_ref().map(|(t, _)| t).or(expected_ret);
        let initial_ret = body_exp
            .filter(|t| !matches!(t, Ty::Unknown | Ty::Error | Ty::Var(_)))
            .cloned();
        self.return_scopes.push(ReturnScope::Closure(initial_ret));
        let mut body = self.check_block(&lam.body, body_exp);
        let inferred_ret = match self.return_scopes.pop() {
            Some(ReturnScope::Closure(opt)) => opt,
            _ => None,
        };
        if let Some((ref rt, rspan)) = annot_ret {
            self.expect_ty_match(rt, &body.ty, body.span, "lambda return type annotation");
            if let Some(exp_r) = expected_ret {
                self.expect_ty_match(exp_r, rt, rspan, "lambda return type");
            }
        } else if let Some(ref ret_ty) = inferred_ret {
            if body.ty == Ty::Never {
                body.ty = ret_ty.clone();
            } else if body.ty != Ty::Error && body.ty != Ty::Unknown {
                match self.unify_tys(ret_ty, &body.ty) {
                    Some(u) => body.ty = u,
                    None => {
                        self.expect_ty_match(ret_ty, &body.ty, body.span, "closure return value")
                    }
                }
            }
        }
        self.pop_scope();
        self.in_guard_block = prev_guard;
        TypedLambda {
            params: typed_params,
            body,
            span: lam.span,
        }
    }

    fn check_generic_fn_call_in_module(
        &mut self,
        gdecl: &FnDecl,
        owner_mod: Option<&str>,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        if !self.check_arity(&gdecl.name, args, gdecl.params.len(), span) {
            return self.err_expr(span);
        }
        if !type_args.is_empty() && type_args.len() != gdecl.type_params.len() {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "function `{}` expects {} type argument(s), found {}",
                        gdecl.name,
                        gdecl.type_params.len(),
                        type_args.len()
                    ),
                    span,
                )
                .with_expected(gdecl.type_params.len().to_string())
                .with_actual(type_args.len().to_string()),
            );
            return self.err_expr(span);
        }
        let mut subst: HashMap<String, Ty> = HashMap::new();
        for (gp, ta) in gdecl.type_params.iter().zip(type_args.iter()) {
            subst.insert(gp.name.clone(), self.resolve_type_expr(ta));
        }

        // Check arguments and infer any remaining type parameters (unifying across arguments).
        let mut typed_args = Vec::with_capacity(args.len());
        for (p, arg) in gdecl.params.iter().zip(args.iter()) {
            let prev_tp = self.current_type_params.clone();
            let prev_mod = self.current_checking_module.clone();
            if let Some(m) = owner_mod {
                self.current_checking_module = Some(m.to_string());
            }
            for gp in &gdecl.type_params {
                self.current_type_params.insert(
                    gp.name.clone(),
                    subst
                        .get(&gp.name)
                        .cloned()
                        .unwrap_or_else(|| Ty::TypeParam(gp.name.clone())),
                );
            }
            let p_with_subst = self.resolve_type_expr(&p.ty);
            for gp in &gdecl.type_params {
                self.current_type_params
                    .insert(gp.name.clone(), Ty::TypeParam(gp.name.clone()));
            }
            let p_template = self.resolve_type_expr(&p.ty);
            self.current_type_params = prev_tp;
            self.current_checking_module = prev_mod;

            let exp_ty = self.resolve_ty(&p_with_subst);
            let exp_owned = if self.ty_contains_type_param(&exp_ty) {
                match &exp_ty {
                    Ty::Vec(_) => Some(Ty::Vec(Box::new(
                        self.fresh_ty_var(arg.span, crate::infer::TyVarOrigin::EmptyArrayLit),
                    ))),
                    _ => None,
                }
            } else {
                Some(exp_ty)
            };
            let ta = self.check_expr(arg, exp_owned.as_ref());
            let mut inferred_here = HashMap::new();
            let ta_resolved = self.resolve_ty(&ta.ty);
            infer_type_params(
                &p_template,
                &ta_resolved,
                &self.structs,
                &self.enums,
                &mut inferred_here,
            );
            for (k, v) in inferred_here {
                if let Some(prev) = subst.get(&k).cloned() {
                    if let Some(u) = self.unify_tys(&prev, &v) {
                        subst.insert(k, u);
                    }
                } else {
                    subst.insert(k, v);
                }
            }
            let prev_tp2 = self.current_type_params.clone();
            let prev_mod2 = self.current_checking_module.clone();
            if let Some(m) = owner_mod {
                self.current_checking_module = Some(m.to_string());
            }
            for gp in &gdecl.type_params {
                self.current_type_params.insert(
                    gp.name.clone(),
                    subst
                        .get(&gp.name)
                        .cloned()
                        .unwrap_or_else(|| Ty::TypeParam(gp.name.clone())),
                );
            }
            let concrete_p = self.resolve_type_expr(&p.ty);
            self.current_type_params = prev_tp2;
            self.current_checking_module = prev_mod2;
            let concrete_p = self.resolve_ty(&concrete_p);
            if !self.ty_contains_type_param(&concrete_p) {
                self.expect_ty_match(
                    &concrete_p,
                    &ta.ty,
                    ta.span,
                    &format!("argument `{}` of `{}`", p.name, gdecl.name),
                );
            }
            typed_args.push(ta);
        }

        // Infer any remaining unbound type parameters from the expected return type (e.g. `let pq: PriorityQueue[i64] = PriorityQueue.new();`).
        if let Some(exp_ty) = expected
            && gdecl
                .type_params
                .iter()
                .any(|gp| !subst.contains_key(&gp.name))
        {
            let prev_tp = self.current_type_params.clone();
            let prev_mod = self.current_checking_module.clone();
            if let Some(m) = owner_mod {
                self.current_checking_module = Some(m.to_string());
            }
            for gp in &gdecl.type_params {
                self.current_type_params
                    .insert(gp.name.clone(), Ty::TypeParam(gp.name.clone()));
            }
            let ret_template = self.resolve_type_expr(&gdecl.ret_type);
            self.current_type_params = prev_tp;
            self.current_checking_module = prev_mod;
            let mut inferred_ret = HashMap::new();
            let exp_resolved = self.resolve_ty(exp_ty);
            infer_type_params(
                &ret_template,
                &exp_resolved,
                &self.structs,
                &self.enums,
                &mut inferred_ret,
            );
            for (k, v) in inferred_ret {
                subst.entry(k).or_insert(v);
            }
        }

        // Verify all type parameters resolved and satisfy their trait bounds.
        let mut concrete_args = Vec::with_capacity(gdecl.type_params.len());
        for gp in &gdecl.type_params {
            let Some(raw_cty) = subst.get(&gp.name).cloned() else {
                self.diagnostics.push(self.diag(
                    E0202_TYPE_MISMATCH,
                    format!(
                        "cannot infer type parameter `{}` in call to `{}`",
                        gp.name, gdecl.name
                    ),
                    span,
                ));
                return self.err_expr(span);
            };
            let cty = self.default_int_vars_deep(&raw_cty);
            subst.insert(gp.name.clone(), cty.clone());
            for bound in &gp.bounds {
                self.require_trait(
                    &cty,
                    &bound.name,
                    span,
                    &format!("generic function `{}`", gdecl.name),
                );
            }
            concrete_args.push(cty);
        }

        // Instantiate (or reuse cached) monomorphic TypedFn with concrete types & trait dispatch.
        let key_name = match owner_mod {
            Some(m) => format!("{m}::{}", gdecl.name),
            None => gdecl.name.clone(),
        };
        let key = (key_name, concrete_args.clone());
        let fn_id = if let Some(&existing) = self.generic_instances.get(&key) {
            existing
        } else {
            let prev_tp = self.current_type_params.clone();
            let prev_bounds = self.current_type_param_bounds.clone();
            let prev_mod = self.current_checking_module.clone();
            self.current_type_params = subst.clone();
            if !concrete_args.iter().any(|t| self.ty_contains_type_param(t)) {
                self.current_type_param_bounds.clear();
            }
            if let Some(m) = owner_mod {
                self.current_checking_module = Some(m.to_string());
            }

            let id = FnId(self.fn_sigs.len());
            let suffix: Vec<String> = concrete_args
                .iter()
                .map(|t| self.ty_str(t).replace(['[', ']', ',', ' ', '(', ')'], "_"))
                .collect();
            let inst_name = match owner_mod {
                Some(m) => format!(
                    "__inst_{}__{}_{}",
                    m.replace("::", "__"),
                    gdecl.name,
                    suffix.join("_")
                ),
                None => format!("__inst_{}_{}", gdecl.name, suffix.join("_")),
            };
            let params: Vec<(String, Ty)> = gdecl
                .params
                .iter()
                .map(|p| (p.name.clone(), self.resolve_type_expr(&p.ty)))
                .collect();
            let ret = self.resolve_type_expr(&gdecl.ret_type);
            let effects: Vec<String> = self.resolve_effect_list(&gdecl.effects);
            self.fn_sigs.push(FnSig {
                id,
                name: inst_name,
                params,
                ret,
                effects,
                span: gdecl.span,
            });
            self.generic_instances.insert(key, id);

            let saved_scopes = std::mem::take(&mut self.scopes);
            let saved_effects = self.current_effects.clone();
            let typed_fn = self.check_fn(id, gdecl);
            self.scopes = saved_scopes;
            self.current_effects = saved_effects;
            self.generated_fns.push(typed_fn);

            self.current_type_params = prev_tp;
            self.current_type_param_bounds = prev_bounds;
            self.current_checking_module = prev_mod;
            id
        };

        let callee_effects = self.fn_sigs[fn_id.0].effects.clone();
        for eff in &callee_effects {
            self.require_effect_with_actual(eff, Some(&callee_effects), &gdecl.name, span);
        }
        let ret_ty = self.fn_sigs[fn_id.0].ret.clone();
        TypedExpr {
            kind: TypedExprKind::Call {
                func: fn_id,
                args: typed_args,
            },
            ty: ret_ty,
            span,
        }
    }

    fn check_iterable_source(
        &mut self,
        arg: &Expr,
        op_name: &str,
        allow_unbounded: bool,
    ) -> (TypedExpr, Ty) {
        self.check_iterable_source_with_expected(arg, op_name, allow_unbounded, None)
    }

    fn check_iterable_source_with_expected(
        &mut self,
        arg: &Expr,
        op_name: &str,
        allow_unbounded: bool,
        expected_src: Option<&Ty>,
    ) -> (TypedExpr, Ty) {
        let src = if let ExprKind::Var(name) = &arg.kind
            && self.lookup_recipe_binding(name).is_some()
        {
            if let Some(meta) = self.consume_recipe_binding(name, arg.span) {
                TypedExpr {
                    kind: TypedExprKind::Var(name.clone()),
                    ty: Ty::FusedRecipe(Box::new(meta)),
                    span: arg.span,
                }
            } else {
                self.err_expr(arg.span)
            }
        } else {
            self.check_expr(arg, expected_src)
        };
        if src.ty == Ty::Error {
            return (src, Ty::Error);
        }
        if !allow_unbounded && src.ty.is_unbounded_iter() {
            self.diagnostics.push(
        self
          .diag(
            E0208_INVALID_OPERATION,
            format!("cannot apply full-scan operation `{op_name}` directly to unbounded stream"),
            src.span,
          )
          .with_expected("bounded collection, bounded range, or `MayTerminate` recipe")
          .with_actual(self.ty_str(&src.ty))
          .with_hint(
            "Bound the stream first with `take(n)` or `take_while(|x| ...)`, or use a breakable consumer (`eachb`, `foldb`, `scanb`, `find`, `find_map`, `any`, `all`).",
          ),
      );
            let elem_ty = src.ty.iter_elem_ty().unwrap_or(Ty::Error);
            return (src, elem_ty);
        }
        if let Some(elem_ty) = src.ty.iter_elem_ty() {
            return (src, elem_ty);
        }
        self.diagnostics.push(
      self
        .diag(
          E0208_INVALID_OPERATION,
          format!(
            "`{op_name}` cannot traverse unsupported type `{}`",
            self.ty_str(&src.ty)
          ),
          src.span,
        )
        .with_expected(
          "built-in iterable (`Range`, `RangeInclusive`, `RangeFrom`, `Vec`, `Slice`, `Array`, `Deque`, `Map`, `Set`, `SortedMap`, `Heap`, `Grid`, `NonEmpty`, `BitSet`, `String::bytes`, `String::chars`)",
        )
        .with_actual(self.ty_str(&src.ty))
        .with_hint(format!(
          "Convert `{}` to a built-in collection (e.g. `Vec[T]`) using a helper function before calling `{op_name}`.",
          self.ty_str(&src.ty)
        )),
    );
        (src, Ty::Error)
    }

    /// Resolves either a Rust-style lambda `|x| ...` or a named function reference `f`
    /// passed as the final argument (e.g. `xs.map(|x| x * 2)` or `xs.filter(is_even)`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_traversal_callback(
        &mut self,
        args: &[Expr],
        non_fn_arity: usize,
        param_tys: Vec<Ty>,
        expected_ret: Option<&Ty>,
        allow_guard: bool,
        op_name: &str,
        span: Span,
    ) -> Option<TypedLambda> {
        let expected_total = non_fn_arity + 1;
        if args.len() != expected_total {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "`{op_name}` expects {expected_total} argument(s), found {}",
                        args.len()
                    ),
                    span,
                )
                .with_expected(expected_total.to_string())
                .with_actual(args.len().to_string()),
            );
            return None;
        }

        let fn_arg = &args[non_fn_arity];
        if let ExprKind::Lambda(lam) = &fn_arg.kind {
            return Some(self.check_lambda(lam, param_tys, expected_ret, allow_guard));
        }
        if let ExprKind::Var(vname) = &fn_arg.kind
            && let Some(cty @ Ty::Closure(_)) = self.lookup_var(vname)
        {
            return self.make_closure_alias_lambda(
                vname,
                &cty,
                &param_tys,
                expected_ret,
                fn_arg.span,
            );
        }

        let named_fn_candidates: Option<(String, Vec<FnId>)> = match &fn_arg.kind {
            ExprKind::Var(fn_name) => {
                if let Some((prefix, field)) = fn_name.rsplit_once("::") {
                    if let Some(&fid) = self
                        .qualified_type_fns
                        .get(&(prefix.to_string(), field.to_string()))
                    {
                        Some((fn_name.clone(), vec![fid]))
                    } else {
                        self.qualified_module_fns
                            .get(&(prefix.to_string(), field.to_string()))
                            .cloned()
                            .map(|fids| (fn_name.clone(), fids))
                    }
                } else if let Some(fids) = self.fn_overloads.get(fn_name).cloned() {
                    Some((fn_name.clone(), fids))
                } else if let Some(p0_raw) = param_tys.first() {
                    let p0 = self.resolve_ty(p0_raw);
                    let def_mod = builtin_defining_module(&p0)
                        .map(str::to_string)
                        .or_else(|| self.defining_module_for_ty(&p0));
                    def_mod.and_then(|m| {
                        self.module_pub_fns
                            .get(&m)
                            .and_then(|fns| fns.get(fn_name))
                            .cloned()
                            .map(|fids| (fn_name.clone(), fids))
                    })
                } else {
                    None
                }
            }
            ExprKind::Path(segments) => {
                if segments.first().map(String::as_str) == Some("std") {
                    if let Some(lam) = self.try_resolve_std_traversal_callback(
                        segments,
                        &param_tys,
                        expected_ret,
                        fn_arg.span,
                        op_name,
                    ) {
                        return Some(lam);
                    }
                }
                let joined = segments.join("::");
                if let Some((prefix, field)) = joined.rsplit_once("::") {
                    if let Some(&fid) = self
                        .qualified_type_fns
                        .get(&(prefix.to_string(), field.to_string()))
                    {
                        Some((joined, vec![fid]))
                    } else {
                        self.qualified_module_fns
                            .get(&(prefix.to_string(), field.to_string()))
                            .cloned()
                            .map(|fids| (joined, fids))
                    }
                } else {
                    None
                }
            }
            ExprKind::FieldAccess { base, field } => {
                if let ExprKind::Var(prefix) = &base.kind {
                    if let Some(&fid) = self
                        .qualified_type_fns
                        .get(&(prefix.clone(), field.clone()))
                    {
                        Some((format!("{prefix}::{field}"), vec![fid]))
                    } else {
                        self.qualified_module_fns
                            .get(&(prefix.clone(), field.clone()))
                            .cloned()
                            .map(|fids| (format!("{prefix}::{field}"), fids))
                    }
                } else {
                    None
                }
            }
            _ => None,
        };

        if let Some((fn_name_owned, fids)) = named_fn_candidates {
            let fn_name = fn_name_owned.as_str();
            let fn_id = if fids.len() == 1 {
                fids[0]
            } else {
                let p0 = param_tys.first().map(|t| self.resolve_ty(t));
                fids.iter()
                    .copied()
                    .find(|&fid| {
                        let s = &self.fn_sigs[fid.0];
                        s.params.len() == param_tys.len()
                            && p0
                                .as_ref()
                                .is_none_or(|t0| s.params.first().is_some_and(|(_, pt)| pt == t0))
                    })
                    .unwrap_or(fids[0])
            };
            let sig = self.fn_sigs[fn_id.0].clone();
            if sig.params.len() != param_tys.len() {
                self.diagnostics.push(
          self
            .diag(
              E0206_ARITY_MISMATCH,
              format!(
                "function `{fn_name}` passed to `{op_name}` expects {} argument(s), but `{op_name}` supplies {}",
                sig.params.len(),
                param_tys.len()
              ),
              fn_arg.span,
            )
            .with_expected(param_tys.len().to_string())
            .with_actual(sig.params.len().to_string()),
        );
                return None;
            }
            for (i, ((_, expected_p), actual_p)) in
                sig.params.iter().zip(param_tys.iter()).enumerate()
            {
                self.expect_ty_match(
                    expected_p,
                    actual_p,
                    fn_arg.span,
                    &format!("parameter {} of `{fn_name}` passed to `{op_name}`", i + 1),
                );
            }
            for eff in &sig.effects {
                self.require_effect(eff, fn_name, fn_arg.span);
            }

            let mut synth_params = Vec::with_capacity(param_tys.len());
            let mut call_args = Vec::with_capacity(param_tys.len());
            for (i, pty) in param_tys.into_iter().enumerate() {
                let pname = format!("__fn_arg_{i}");
                call_args.push(TypedExpr {
                    kind: TypedExprKind::Var(pname.clone()),
                    ty: pty.clone(),
                    span: fn_arg.span,
                });
                synth_params.push((pname, pty));
            }
            let call_expr = TypedExpr {
                kind: TypedExprKind::Call {
                    func: fn_id,
                    args: call_args,
                },
                ty: sig.ret.clone(),
                span: fn_arg.span,
            };
            return Some(TypedLambda {
                params: synth_params,
                body: TypedBlock {
                    stmts: Vec::new(),
                    tail: Some(Box::new(call_expr)),
                    ty: sig.ret,
                    span: fn_arg.span,
                },
                span: fn_arg.span,
            });
        }

        self.diagnostics.push(
      self
        .diag(
          E0202_TYPE_MISMATCH,
          format!("`{op_name}` expects a lambda `|...| ...` or function reference as its callback argument"),
          fn_arg.span,
        )
        .with_hint(format!("Pass a lambda, e.g. `{op_name}(..., |x| ...)` or a function name.")),
    );
        None
    }

    fn expected_collect_elem_ty(&self, expected: Option<&Ty>) -> Option<Ty> {
        match expected.map(|t| self.resolve_ty(t)) {
            Some(Ty::Vec(t) | Ty::Set(t) | Ty::Deque(t) | Ty::RangeFrom(t)) => Some(*t),
            Some(Ty::Map(k, v)) => Some(Ty::Tuple(vec![*k, *v])),
            Some(Ty::String) => Some(Ty::Char),
            _ => None,
        }
    }

    /// Type-directed static dispatch for collecting a traversal directly into a built-in
    /// target container (`Vec[T]`, `Set[T]`, `Map[K, V]`, `Deque[T]`, or `String` from `char`).
    /// Lowers via `TypedTraversal::Fold` so `gobln-ir` fuses it into a single-pass loop.
    fn wrap_collected_for_expected(
        &mut self,
        vec_expr: TypedExpr,
        out_ty: &Ty,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let Some(target_ty) = expected.map(|t| self.resolve_ty(t)) else {
            return vec_expr;
        };
        let acc_name = format!("__col_acc_{}", span.start);
        let elem_name = format!("__col_el_{}", span.start);
        match &target_ty {
            Ty::Set(elem_ty) => {
                self.expect_ty_match(elem_ty, out_ty, span, "`collect` into `Set` element");
                self.require_trait(elem_ty, "Hash", span, "`collect` into `Set[T]`");
                self.require_trait(elem_ty, "Eq", span, "`collect` into `Set[T]`");
                self.ensure_float_map_trait_impls(elem_ty, span);
                let init = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SetNew,
                        args: vec![],
                    },
                    ty: target_ty.clone(),
                    span,
                };
                let body_expr = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SetInsert,
                        args: vec![
                            TypedExpr {
                                kind: TypedExprKind::Var(acc_name.clone()),
                                ty: target_ty.clone(),
                                span,
                            },
                            TypedExpr {
                                kind: TypedExprKind::Var(elem_name.clone()),
                                ty: (**elem_ty).clone(),
                                span,
                            },
                        ],
                    },
                    ty: target_ty.clone(),
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::Traversal(TypedTraversal::Fold {
                        source: Box::new(vec_expr),
                        init: Box::new(init),
                        body: TypedLambda {
                            params: vec![
                                (acc_name, target_ty.clone()),
                                (elem_name, (**elem_ty).clone()),
                            ],
                            body: TypedBlock {
                                stmts: vec![],
                                tail: Some(Box::new(body_expr)),
                                ty: target_ty.clone(),
                                span,
                            },
                            span,
                        },
                    }),
                    ty: target_ty,
                    span,
                }
            }
            Ty::Map(k_ty, v_ty) => {
                let pair_ty = Ty::Tuple(vec![(**k_ty).clone(), (**v_ty).clone()]);
                self.expect_ty_match(
                    &pair_ty,
                    out_ty,
                    span,
                    "`collect` into `Map` entry `(K, V)`",
                );
                self.require_trait(k_ty, "Hash", span, "`collect` into `Map[K, V]` key");
                self.require_trait(k_ty, "Eq", span, "`collect` into `Map[K, V]` key");
                self.ensure_float_map_trait_impls(k_ty, span);
                self.reject_fn_ty_in_map(k_ty, "Map", "key", span);
                self.reject_fn_ty_in_map(v_ty, "Map", "value", span);
                let init = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::MapNew,
                        args: vec![],
                    },
                    ty: target_ty.clone(),
                    span,
                };
                let pvar = TypedExpr {
                    kind: TypedExprKind::Var(elem_name.clone()),
                    ty: pair_ty.clone(),
                    span,
                };
                let body_expr = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::MapInsert,
                        args: vec![
                            TypedExpr {
                                kind: TypedExprKind::Var(acc_name.clone()),
                                ty: target_ty.clone(),
                                span,
                            },
                            TypedExpr {
                                kind: TypedExprKind::TupleIndex {
                                    base: Box::new(pvar.clone()),
                                    index: 0,
                                },
                                ty: (**k_ty).clone(),
                                span,
                            },
                            TypedExpr {
                                kind: TypedExprKind::TupleIndex {
                                    base: Box::new(pvar),
                                    index: 1,
                                },
                                ty: (**v_ty).clone(),
                                span,
                            },
                        ],
                    },
                    ty: target_ty.clone(),
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::Traversal(TypedTraversal::Fold {
                        source: Box::new(vec_expr),
                        init: Box::new(init),
                        body: TypedLambda {
                            params: vec![(acc_name, target_ty.clone()), (elem_name, pair_ty)],
                            body: TypedBlock {
                                stmts: vec![],
                                tail: Some(Box::new(body_expr)),
                                ty: target_ty.clone(),
                                span,
                            },
                            span,
                        },
                    }),
                    ty: target_ty,
                    span,
                }
            }
            Ty::Deque(elem_ty) => {
                self.expect_ty_match(elem_ty, out_ty, span, "`collect` into `Deque` element");
                self.reject_fn_ty_in_map(elem_ty, "Deque", "element", span);
                let init = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::DequeNew,
                        args: vec![],
                    },
                    ty: target_ty.clone(),
                    span,
                };
                let body_expr = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::DequePushBack,
                        args: vec![
                            TypedExpr {
                                kind: TypedExprKind::Var(acc_name.clone()),
                                ty: target_ty.clone(),
                                span,
                            },
                            TypedExpr {
                                kind: TypedExprKind::Var(elem_name.clone()),
                                ty: (**elem_ty).clone(),
                                span,
                            },
                        ],
                    },
                    ty: target_ty.clone(),
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::Traversal(TypedTraversal::Fold {
                        source: Box::new(vec_expr),
                        init: Box::new(init),
                        body: TypedLambda {
                            params: vec![
                                (acc_name, target_ty.clone()),
                                (elem_name, (**elem_ty).clone()),
                            ],
                            body: TypedBlock {
                                stmts: vec![],
                                tail: Some(Box::new(body_expr)),
                                ty: target_ty.clone(),
                                span,
                            },
                            span,
                        },
                    }),
                    ty: target_ty,
                    span,
                }
            }
            Ty::String if self.resolve_ty(out_ty) == Ty::Char => {
                let init = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringWithCapacity,
                        args: vec![TypedExpr {
                            kind: TypedExprKind::IntLit(0),
                            ty: Ty::Usize,
                            span,
                        }],
                    },
                    ty: Ty::String,
                    span,
                };
                let body_expr = TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringPushChar,
                        args: vec![
                            TypedExpr {
                                kind: TypedExprKind::Var(acc_name.clone()),
                                ty: Ty::String,
                                span,
                            },
                            TypedExpr {
                                kind: TypedExprKind::Var(elem_name.clone()),
                                ty: Ty::Char,
                                span,
                            },
                        ],
                    },
                    ty: Ty::String,
                    span,
                };
                TypedExpr {
                    kind: TypedExprKind::Traversal(TypedTraversal::Fold {
                        source: Box::new(vec_expr),
                        init: Box::new(init),
                        body: TypedLambda {
                            params: vec![(acc_name, Ty::String), (elem_name, Ty::Char)],
                            body: TypedBlock {
                                stmts: vec![],
                                tail: Some(Box::new(body_expr)),
                                ty: Ty::String,
                                span,
                            },
                            span,
                        },
                    }),
                    ty: Ty::String,
                    span,
                }
            }
            _ => vec_expr,
        }
    }

    fn try_check_traversal(
        &mut self,
        name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        // Rule 1 staged fallback: Prelude operations always take precedence for built-in types,
        // but if `arg0` is a user-defined nominal `type`/`enum` unsupported by this prelude operation
        // and a matching lexical or ADL function exists for `arg0`, let lexical/ADL resolve it.
        if !args.is_empty()
            && matches!(
                name,
                "len"
                    | "is_empty"
                    | "map"
                    | "filter"
                    | "filter_map"
                    | "flat_map"
                    | "flatten"
                    | "step_by"
                    | "chain"
                    | "zip"
                    | "cartesian"
                    | "zip_with_index"
                    | "windows"
                    | "chunks"
                    | "collect"
                    | "each"
                    | "eachb"
                    | "fold"
                    | "foldb"
                    | "scan"
                    | "scanb"
                    | "unfold"
                    | "take"
                    | "take_while"
                    | "drop"
                    | "drop_while"
                    | "skip_while"
                    | "rev"
                    | "sum"
                    | "product"
                    | "max"
                    | "min"
                    | "count"
                    | "find"
                    | "find_map"
                    | "position"
                    | "nth"
                    | "any"
                    | "all"
            )
            && self.should_defer_prelude_to_user_or_adl(
                name,
                &args[0],
                matches!(name, "len" | "is_empty"),
            )
        {
            return None;
        }

        match name {
            "len" => self.try_check_trav_0_len(name, args, expected, span),
            "is_empty" => self.try_check_trav_1_is_empty(name, args, expected, span),
            "saturating_sub" => self.try_check_trav_2_saturating_sub(name, args, expected, span),
            "collect" => self.try_check_trav_3_collect(name, args, expected, span),
            "map" => self.try_check_trav_4_map(name, args, expected, span),
            "filter" => self.try_check_trav_5_filter(name, args, expected, span),
            "filter_map" => self.try_check_trav_6_filter_map(name, args, expected, span),
            "flat_map" => self.try_check_trav_7_flat_map(name, args, expected, span),
            "flatten" => self.try_check_trav_8_flatten(name, args, expected, span),
            "step_by" => self.try_check_trav_9_step_by(name, args, expected, span),
            "chain" => self.try_check_trav_10_chain(name, args, expected, span),
            "zip" => self.try_check_trav_11_zip(name, args, expected, span),
            "cartesian" => self.try_check_trav_12_cartesian(name, args, expected, span),
            "rev" => self.try_check_trav_13_rev(name, args, expected, span),
            "zip_with_index" => self.try_check_trav_14_zip_with_index(name, args, expected, span),
            "windows" | "chunks" => {
                self.try_check_trav_15_windows_chunks(name, args, expected, span)
            }
            "sum" | "product" => self.try_check_trav_16_sum_product(name, args, expected, span),
            "max" | "min" | "std::iter::max" | "std::iter::min" | "iter::max" | "iter::min" => {
                self.try_check_trav_17_max_min_std_iter_max_std_ite(name, args, expected, span)
            }
            "count" => self.try_check_trav_18_count(name, args, expected, span),
            "each" => self.try_check_trav_19_each(name, args, expected, span),
            "eachb" => self.try_check_trav_20_eachb(name, args, expected, span),
            "fold" => self.try_check_trav_21_fold(name, args, expected, span),
            "foldb" => self.try_check_trav_22_foldb(name, args, expected, span),
            "unfold" => self.try_check_trav_23_unfold(name, args, expected, span),
            "scan" => self.try_check_trav_24_scan(name, args, expected, span),
            "scanb" => self.try_check_trav_25_scanb(name, args, expected, span),
            "take_while" | "drop_while" | "skip_while" => {
                self.try_check_trav_26_take_while_drop_while_skip_w(name, args, expected, span)
            }
            "take" | "drop" => self.try_check_trav_27_take_drop(name, args, expected, span),
            "find" => self.try_check_trav_28_find(name, args, expected, span),
            "find_map" => self.try_check_trav_29_find_map(name, args, expected, span),
            "position" => self.try_check_trav_30_position(name, args, expected, span),
            "nth" => self.try_check_trav_31_nth(name, args, expected, span),
            "any" | "all" => self.try_check_trav_32_any_all(name, args, expected, span),
            "converge" => self.try_check_trav_33_converge(name, args, expected, span),
            "event_loop" => self.try_check_trav_34_event_loop(name, args, expected, span),
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_trav_0_len(
        &mut self,
        _name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if !self.check_arity("len", args, 1, span) {
            return Some(self.err_expr(span));
        }
        let xs = self.check_expr(&args[0], None);
        Some(self.build_len_expr(xs, span))
    }

    #[inline(never)]
    fn try_check_trav_1_is_empty(
        &mut self,
        _name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if !self.check_arity("is_empty", args, 1, span) {
            return Some(self.err_expr(span));
        }
        let diag_snap = self.diagnostics.len();
        let tv_snap = self.ty_vars.clone();
        let recipe_snap = self.recipe_binding_scopes.clone();
        let recipe_id_snap = self.next_recipe_id;
        let probe = self.check_expr(&args[0], None);
        let probe_ty = self.resolve_ty(&probe.ty);
        let use_adl_len =
            !is_builtin_len_ty(&probe_ty) && self.has_user_or_adl_fn_for("len", &probe_ty);
        if use_adl_len {
            self.diagnostics.truncate(diag_snap);
            self.ty_vars = tv_snap;
            self.recipe_binding_scopes = recipe_snap;
            self.next_recipe_id = recipe_id_snap;
            let len_call = Expr {
                kind: ExprKind::Call {
                    callee: Box::new(Expr {
                        kind: ExprKind::Var("len".to_string()),
                        span,
                    }),
                    type_args: vec![],
                    args: vec![args[0].clone()],
                    arg_labels: vec![None],
                },
                span,
            };
            let len_expr = self.check_expr(&len_call, Some(&Ty::Usize));
            return Some(TypedExpr {
                kind: TypedExprKind::Binary {
                    op: BinaryOp::Eq,
                    lhs: Box::new(len_expr),
                    rhs: Box::new(TypedExpr {
                        kind: TypedExprKind::IntLit(0),
                        ty: Ty::Usize,
                        span,
                    }),
                },
                ty: Ty::Bool,
                span,
            });
        }
        let len_expr = self.build_len_expr(probe, span);
        Some(TypedExpr {
            kind: TypedExprKind::Binary {
                op: BinaryOp::Eq,
                lhs: Box::new(len_expr),
                rhs: Box::new(TypedExpr {
                    kind: TypedExprKind::IntLit(0),
                    ty: Ty::Usize,
                    span,
                }),
            },
            ty: Ty::Bool,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_2_saturating_sub(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if !self.check_arity("saturating_sub", args, 2, span) {
            return Some(self.err_expr(span));
        }
        let int_exp = expected.filter(|t| self.is_integer_or_int_var(t));
        let tl = self.check_expr(&args[0], int_exp);
        let rhs_exp = if self.is_integer_or_int_var(&tl.ty) {
            Some(&tl.ty)
        } else {
            int_exp
        };
        let tr = self.check_expr(&args[1], rhs_exp);
        self.expect_ty_match(
            &tl.ty,
            &tr.ty,
            tr.span,
            "second argument of `saturating_sub`",
        );
        let resolved_ty = self.resolve_ty(&tl.ty);
        if resolved_ty != Ty::Error
            && !matches!(resolved_ty, Ty::Var(_))
            && !resolved_ty.is_integer()
        {
            self.diagnostics.push(
                self.diag(
                    E0208_INVALID_OPERATION,
                    format!(
                        "`saturating_sub` requires an integer type, found `{}`",
                        self.ty_str(&resolved_ty)
                    ),
                    span,
                )
                .with_expected("integer type (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`)")
                .with_actual(self.ty_str(&resolved_ty)),
            );
        }
        Some(TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op: IntrinsicOp::SaturatingSub,
                args: vec![tl, tr],
            },
            ty: resolved_ty,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_3_collect(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        // 1-arg terminal materializer: `xs.collect()` / `collect(xs)`
        if args.len() == 1 {
            let pipe_exp_owned = self
                .expected_collect_elem_ty(expected)
                .filter(|_| matches!(args[0].kind, ExprKind::Call { .. }))
                .map(|el| Ty::Vec(Box::new(el)));
            let (source, elem_ty) = self.check_iterable_source_with_expected(
                &args[0],
                "collect",
                false,
                pipe_exp_owned.as_ref(),
            );
            let vec_expr = TypedExpr {
                kind: TypedExprKind::Traversal(TypedTraversal::CollectIdentity {
                    source: Box::new(source),
                }),
                ty: Ty::Vec(Box::new(elem_ty.clone())),
                span,
            };
            return Some(self.wrap_collected_for_expected(vec_expr, &elem_ty, expected, span));
        }

        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`collect` expects 1 or 2 arguments (source[, callback]), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "collect", false);
        let exp_elem = self.expected_collect_elem_ty(expected);
        let Some(body) = self.resolve_traversal_callback(
            args,
            1,
            vec![elem_ty],
            exp_elem.as_ref(),
            true,
            "collect",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        let out_ty = body.body.ty.clone();
        let collect_expr = TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Collect {
                source: Box::new(source),
                body,
            }),
            ty: Ty::Vec(Box::new(out_ty.clone())),
            span,
        };
        Some(self.wrap_collected_for_expected(collect_expr, &out_ty, expected, span))
    }

    #[inline(never)]
    fn try_check_trav_4_map(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`map` expects 2 arguments (source, f), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let diag_snap = self.diagnostics.len();
        let tv_snap = self.ty_vars.clone();
        let recipe_snap = self.recipe_binding_scopes.clone();
        let recipe_id_snap = self.next_recipe_id;
        let probe = self.check_expr(&args[0], None);
        let arg0_ty = self.resolve_ty(&probe.ty);
        self.diagnostics.truncate(diag_snap);
        self.ty_vars = tv_snap;
        self.recipe_binding_scopes = recipe_snap;
        self.next_recipe_id = recipe_id_snap;
        if matches!(arg0_ty, Ty::Option(_) | Ty::Result(_, _)) {
            return Some(self.check_option_or_result_map("map", args, expected, span));
        }
        if matches!(arg0_ty, Ty::SoaCol(_, _) | Ty::FusedStream(_)) {
            return Some(self.check_soa_stream_map(args, span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "map", true);
        let is_lazy = matches!(source.ty, Ty::RangeFrom(_) | Ty::FusedRecipe(_));
        let exp_out = self.expected_collect_elem_ty(expected);
        self.used_effects_stack.push(HashSet::new());
        let body_opt = self.resolve_traversal_callback(
            args,
            1,
            vec![elem_ty],
            exp_out.as_ref(),
            false,
            "map",
            span,
        );
        let delayed_set = self.used_effects_stack.pop().unwrap_or_default();
        let Some(body) = body_opt else {
            return Some(self.err_expr(span));
        };
        let out_ty = body.body.ty.clone();
        let mut extra_effs: Vec<String> = delayed_set.into_iter().collect();
        extra_effs.sort();
        let (res_ty, keep_lazy) = self.adapter_result_ty(&source.ty, &out_ty, None, extra_effs);
        let map_expr = TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Map {
                source: Box::new(source),
                body,
            }),
            ty: res_ty,
            span,
        };
        if is_lazy || keep_lazy {
            Some(map_expr)
        } else {
            Some(self.wrap_collected_for_expected(map_expr, &out_ty, expected, span))
        }
    }

    #[inline(never)]
    fn try_check_trav_5_filter(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`filter` expects 2 arguments (source, pred), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let diag_snap = self.diagnostics.len();
        let tv_snap = self.ty_vars.clone();
        let recipe_snap = self.recipe_binding_scopes.clone();
        let recipe_id_snap = self.next_recipe_id;
        let probe = self.check_expr(&args[0], None);
        let arg0_ty = self.resolve_ty(&probe.ty);
        self.diagnostics.truncate(diag_snap);
        self.ty_vars = tv_snap;
        self.recipe_binding_scopes = recipe_snap;
        self.next_recipe_id = recipe_id_snap;
        if matches!(arg0_ty, Ty::SoaCol(_, _) | Ty::FusedStream(_)) {
            return Some(self.check_soa_stream_filter(args, span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "filter", true);
        let is_lazy = matches!(source.ty, Ty::RangeFrom(_) | Ty::FusedRecipe(_));
        self.used_effects_stack.push(HashSet::new());
        let pred_opt = self.resolve_traversal_callback(
            args,
            1,
            vec![elem_ty.clone()],
            Some(&Ty::Bool),
            false,
            "filter",
            span,
        );
        let delayed_set = self.used_effects_stack.pop().unwrap_or_default();
        let Some(pred) = pred_opt else {
            return Some(self.err_expr(span));
        };
        self.expect_ty_match(
            &Ty::Bool,
            &pred.body.ty,
            pred.body.span,
            "`filter` predicate",
        );
        let mut extra_effs: Vec<String> = delayed_set.into_iter().collect();
        extra_effs.sort();
        let (res_ty, keep_lazy) = self.adapter_result_ty(&source.ty, &elem_ty, None, extra_effs);
        let filter_expr = TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Filter {
                source: Box::new(source),
                pred,
            }),
            ty: res_ty,
            span,
        };
        if is_lazy || keep_lazy {
            Some(filter_expr)
        } else {
            Some(self.wrap_collected_for_expected(filter_expr, &elem_ty, expected, span))
        }
    }

    #[inline(never)]
    fn try_check_trav_6_filter_map(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`filter_map` expects 2 arguments (source, f), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "filter_map", true);
        let _is_unbounded = matches!(source.ty, Ty::RangeFrom(_));
        let exp_opt = self
            .expected_collect_elem_ty(expected)
            .map(|t| Ty::Option(Box::new(t)));
        let Some(body) = self.resolve_traversal_callback(
            args,
            1,
            vec![elem_ty],
            exp_opt.as_ref(),
            false,
            "filter_map",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        let out_ty = match &body.body.ty {
            Ty::Option(inner) => (**inner).clone(),
            Ty::Error => Ty::Error,
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`filter_map` callback must return `Option[U]`, found `{}`",
                            self.ty_str(other)
                        ),
                        body.body.span,
                    )
                    .with_expected("Option[U]")
                    .with_actual(self.ty_str(other)),
                );
                Ty::Error
            }
        };
        let (res_ty, is_lazy) = self.adapter_result_ty(&source.ty, &out_ty, None, vec![]);
        let fm_expr = TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::FilterMap {
                source: Box::new(source),
                body,
            }),
            ty: res_ty,
            span,
        };
        if is_lazy {
            Some(fm_expr)
        } else {
            Some(self.wrap_collected_for_expected(fm_expr, &out_ty, expected, span))
        }
    }

    #[inline(never)]
    fn try_check_trav_7_flat_map(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`flat_map` expects 2 arguments (source, f), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "flat_map", true);
        let outer_unbounded = matches!(source.ty, Ty::RangeFrom(_));
        let is_non_empty_array_lambda = matches!(
          &args[1].kind,
          ExprKind::Lambda(lam)
            if lam.body.stmts.is_empty()
              && matches!(lam.body.tail.as_deref().map(|e| &e.kind), Some(ExprKind::ArrayLit(es)) if !es.is_empty())
        );
        let exp_inner = if is_non_empty_array_lambda {
            None
        } else {
            self.expected_collect_elem_ty(expected)
                .map(|t| Ty::Vec(Box::new(t)))
        };
        let Some(body) = self.resolve_traversal_callback(
            args,
            1,
            vec![elem_ty],
            exp_inner.as_ref(),
            false,
            "flat_map",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        let inner_ty = self.resolve_ty(&body.body.ty);
        let inner_unbounded = matches!(&inner_ty, Ty::RangeFrom(_));
        let out_ty = if inner_ty == Ty::Error {
            Ty::Error
        } else if let Some(u) = inner_ty.iter_elem_ty() {
            u
        } else {
            self.diagnostics.push(
        self
          .diag(
            E0202_TYPE_MISMATCH,
            format!(
              "`flat_map` callback must return a built-in iterable (`Vec[U]`, `Range[U]`, `Slice[U]`, `Array[U, N]`, ...), found `{}`",
              self.ty_str(&inner_ty)
            ),
            body.body.span,
          )
          .with_expected("built-in iterable")
          .with_actual(self.ty_str(&inner_ty)),
      );
            Ty::Error
        };
        let is_unbounded = outer_unbounded || inner_unbounded;
        let res_ty = if is_unbounded {
            Ty::RangeFrom(Box::new(out_ty.clone()))
        } else {
            Ty::Vec(Box::new(out_ty.clone()))
        };
        let fm_expr = TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::FlatMap {
                source: Box::new(source),
                body,
            }),
            ty: res_ty,
            span,
        };
        if is_unbounded {
            Some(fm_expr)
        } else {
            Some(self.wrap_collected_for_expected(fm_expr, &out_ty, expected, span))
        }
    }

    #[inline(never)]
    fn try_check_trav_8_flatten(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 1 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`flatten` expects 1 argument (source), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "flatten", true);
        let outer_unbounded = matches!(source.ty, Ty::RangeFrom(_));
        let elem_ty = self.resolve_ty(&elem_ty);
        let inner_unbounded = matches!(&elem_ty, Ty::RangeFrom(_));
        let out_ty = if elem_ty == Ty::Error {
            Ty::Error
        } else if let Some(u) = elem_ty.iter_elem_ty() {
            u
        } else {
            self.diagnostics.push(
        self
          .diag(
            E0208_INVALID_OPERATION,
            format!(
              "`flatten` requires an iterable of iterables (e.g. `Vec[Vec[T]]`), found element type `{}`",
              self.ty_str(&elem_ty)
            ),
            source.span,
          )
          .with_expected("iterable of iterables")
          .with_actual(self.ty_str(&elem_ty)),
      );
            Ty::Error
        };
        let is_unbounded = outer_unbounded || inner_unbounded;
        let res_ty = if is_unbounded {
            Ty::RangeFrom(Box::new(out_ty.clone()))
        } else {
            Ty::Vec(Box::new(out_ty.clone()))
        };
        let flat_expr = TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Flatten {
                source: Box::new(source),
            }),
            ty: res_ty,
            span,
        };
        if is_unbounded {
            Some(flat_expr)
        } else {
            Some(self.wrap_collected_for_expected(flat_expr, &out_ty, expected, span))
        }
    }

    #[inline(never)]
    fn try_check_trav_9_step_by(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`step_by` expects 2 arguments (source, step), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "step_by", true);
        let _is_unbounded = matches!(source.ty, Ty::RangeFrom(_));
        let step = self.check_expr(&args[1], Some(&Ty::Usize));
        self.expect_ty_match(&Ty::Usize, &step.ty, step.span, "`step_by` step");
        let (res_ty, is_lazy) = self.adapter_result_ty(&source.ty, &elem_ty, None, vec![]);
        let sb_expr = TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::StepBy {
                source: Box::new(source),
                step: Box::new(step),
            }),
            ty: res_ty,
            span,
        };
        if is_lazy {
            Some(sb_expr)
        } else {
            Some(self.wrap_collected_for_expected(sb_expr, &elem_ty, expected, span))
        }
    }

    #[inline(never)]
    fn try_check_trav_10_chain(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!("`chain` expects 2 arguments (xs, ys), found {}", args.len()),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let exp_elem = self.expected_collect_elem_ty(expected);
        let exp_first = exp_elem.as_ref().and_then(|t| match &args[0].kind {
            ExprKind::ArrayLit(es) if es.is_empty() => Some(Ty::Vec(Box::new(t.clone()))),
            ExprKind::ArrayLit(es) => Some(Ty::Array(Box::new(t.clone()), es.len())),
            _ => None,
        });
        let (first, elem_a) =
            self.check_iterable_source_with_expected(&args[0], "chain", true, exp_first.as_ref());
        let elem_a = self.resolve_ty(&elem_a);
        let hint_b = if elem_a != Ty::Error && elem_a != Ty::Unknown {
            Some(&elem_a)
        } else {
            exp_elem.as_ref()
        };
        let exp_second = hint_b.and_then(|t| match &args[1].kind {
            ExprKind::ArrayLit(es) if es.is_empty() => Some(Ty::Vec(Box::new(t.clone()))),
            ExprKind::ArrayLit(es) => Some(Ty::Array(Box::new(t.clone()), es.len())),
            _ => None,
        });
        let (second, elem_b) =
            self.check_iterable_source_with_expected(&args[1], "chain", true, exp_second.as_ref());
        let elem_b = self.resolve_ty(&elem_b);
        let elem_ty = if elem_a == Ty::Error || elem_b == Ty::Error {
            Ty::Error
        } else {
            self.expect_ty_match(
                &elem_a,
                &elem_b,
                second.span,
                "`chain` second iterable element type",
            );
            self.resolve_ty(&elem_a)
        };
        let b1 = first
            .ty
            .recipe_boundedness()
            .unwrap_or(crate::types::RecipeBoundedness::Bounded);
        let b2 = second
            .ty
            .recipe_boundedness()
            .unwrap_or(crate::types::RecipeBoundedness::Bounded);
        let any_recipe =
            matches!(first.ty, Ty::FusedRecipe(_)) || matches!(second.ty, Ty::FusedRecipe(_));
        let chain_bound = match (b1, b2) {
            (crate::types::RecipeBoundedness::Unbounded, _)
            | (_, crate::types::RecipeBoundedness::Unbounded) => {
                crate::types::RecipeBoundedness::Unbounded
            }
            (crate::types::RecipeBoundedness::MayTerminate, _)
            | (_, crate::types::RecipeBoundedness::MayTerminate) => {
                crate::types::RecipeBoundedness::MayTerminate
            }
            _ => crate::types::RecipeBoundedness::Bounded,
        };
        let is_unbounded = chain_bound == crate::types::RecipeBoundedness::Unbounded;
        let res_ty = if any_recipe {
            self.make_recipe_ty(elem_ty.clone(), chain_bound, vec![])
        } else if is_unbounded {
            Ty::RangeFrom(Box::new(elem_ty.clone()))
        } else {
            Ty::Vec(Box::new(elem_ty.clone()))
        };
        let ch_expr = TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Chain {
                first: Box::new(first),
                second: Box::new(second),
            }),
            ty: res_ty,
            span,
        };
        if any_recipe || is_unbounded {
            Some(ch_expr)
        } else {
            Some(self.wrap_collected_for_expected(ch_expr, &elem_ty, expected, span))
        }
    }

    #[inline(never)]
    fn try_check_trav_11_zip(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!("`zip` expects 2 arguments (xs, ys), found {}", args.len()),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let diag_snap = self.diagnostics.len();
        let tv_snap = self.ty_vars.clone();
        let recipe_snap = self.recipe_binding_scopes.clone();
        let recipe_id_snap = self.next_recipe_id;
        let probe = self.check_expr(&args[0], None);
        let arg0_ty = self.resolve_ty(&probe.ty);
        let probe1 = self.check_expr(&args[1], None);
        let arg1_ty = self.resolve_ty(&probe1.ty);
        self.diagnostics.truncate(diag_snap);
        self.ty_vars = tv_snap;
        self.recipe_binding_scopes = recipe_snap;
        self.next_recipe_id = recipe_id_snap;
        if matches!(arg0_ty, Ty::SoaCol(_, _) | Ty::FusedStream(_))
            || matches!(arg1_ty, Ty::SoaCol(_, _))
        {
            return Some(self.check_soa_stream_zip(args, span));
        }
        let (first, elem_a) = self.check_iterable_source(&args[0], "zip", true);
        let (second, elem_b) = self.check_iterable_source(&args[1], "zip", true);
        let elem_a = self.resolve_ty(&elem_a);
        let elem_b = self.resolve_ty(&elem_b);
        let pair_ty = if elem_a == Ty::Error || elem_b == Ty::Error {
            Ty::Error
        } else {
            Ty::Tuple(vec![elem_a, elem_b])
        };
        // Bounded if at least one input is bounded; Unbounded only if both are Unbounded; else MayTerminate.
        let b1 = first
            .ty
            .recipe_boundedness()
            .unwrap_or(crate::types::RecipeBoundedness::Bounded);
        let b2 = second
            .ty
            .recipe_boundedness()
            .unwrap_or(crate::types::RecipeBoundedness::Bounded);
        let any_recipe =
            matches!(first.ty, Ty::FusedRecipe(_)) || matches!(second.ty, Ty::FusedRecipe(_));
        let zip_bound = if b1 == crate::types::RecipeBoundedness::Bounded
            || b2 == crate::types::RecipeBoundedness::Bounded
        {
            crate::types::RecipeBoundedness::Bounded
        } else if b1 == crate::types::RecipeBoundedness::Unbounded
            && b2 == crate::types::RecipeBoundedness::Unbounded
        {
            crate::types::RecipeBoundedness::Unbounded
        } else {
            crate::types::RecipeBoundedness::MayTerminate
        };
        let both_unbounded = zip_bound == crate::types::RecipeBoundedness::Unbounded;
        let res_ty = if any_recipe {
            self.make_recipe_ty(pair_ty.clone(), zip_bound, vec![])
        } else if both_unbounded {
            Ty::RangeFrom(Box::new(pair_ty.clone()))
        } else {
            Ty::Vec(Box::new(pair_ty.clone()))
        };
        let zip_expr = TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Zip {
                first: Box::new(first),
                second: Box::new(second),
            }),
            ty: res_ty,
            span,
        };
        if any_recipe || both_unbounded {
            Some(zip_expr)
        } else {
            Some(self.wrap_collected_for_expected(zip_expr, &pair_ty, expected, span))
        }
    }

    #[inline(never)]
    fn try_check_trav_12_cartesian(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`cartesian` expects 2 arguments (xs, ys), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (first, elem_a) = self.check_iterable_source(&args[0], "cartesian", true);
        let second = self.check_expr(&args[1], None);
        let elem_b = if second.ty == Ty::Error {
            Ty::Error
        } else if matches!(&second.ty, Ty::RangeFrom(_) | Ty::FusedRecipe(_)) {
            self.diagnostics.push(
        self
          .diag(
            E0208_INVALID_OPERATION,
            "inner source of `cartesian` must be a bounded, restartable collection or range (fused recipes and `RangeFrom` cannot be restarted)".to_string(),
            second.span,
          )
          .with_expected("bounded restartable source (`Range`, `RangeInclusive`, `Vec`, `Slice`, or `Array`)")
          .with_actual(self.ty_str(&second.ty))
          .with_hint("Materialize the inner pipeline into a `Vec` with `.collect()` before passing it to `cartesian`."),
      );
            Ty::Error
        } else if matches!(
          &second.kind,
          TypedExprKind::Traversal(t)
            if !matches!(
              t,
              TypedTraversal::Collect { .. } | TypedTraversal::CollectIdentity { .. }
            )
        ) {
            self.diagnostics.push(
        self
          .diag(
            E0208_INVALID_OPERATION,
            "inner source of `cartesian` must be a bounded, restartable collection or range".to_string(),
            second.span,
          )
          .with_expected("`Range`, `RangeInclusive`, `Vec`, `Slice`, `Array`, or a `.collect()`ed `Vec`")
          .with_actual(self.ty_str(&second.ty))
          .with_hint("Materialize the inner pipeline into a `Vec` with `.collect()` before passing it to `cartesian`."),
      );
            Ty::Error
        } else if !matches!(
            &second.ty,
            Ty::Range(_) | Ty::Vec(_) | Ty::Slice(_) | Ty::Array(_, _)
        ) {
            self.diagnostics.push(
        self
          .diag(
            E0208_INVALID_OPERATION,
            format!(
              "inner source of `cartesian` does not support restartable iteration: `{}`",
              self.ty_str(&second.ty)
            ),
            second.span,
          )
          .with_expected("`Range`, `RangeInclusive`, `Vec`, `Slice`, or `Array`")
          .with_actual(self.ty_str(&second.ty))
          .with_hint("Materialize the inner source into a `Vec` with `.collect()` before passing it to `cartesian`."),
      );
            Ty::Error
        } else {
            second.ty.iter_elem_ty().unwrap_or(Ty::Error)
        };
        let elem_a = self.resolve_ty(&elem_a);
        let elem_b = self.resolve_ty(&elem_b);
        let pair_ty = if elem_a == Ty::Error || elem_b == Ty::Error {
            Ty::Error
        } else {
            Ty::Tuple(vec![elem_a, elem_b])
        };
        let outer_unbounded = matches!(first.ty, Ty::RangeFrom(_));
        let res_ty = if outer_unbounded {
            Ty::RangeFrom(Box::new(pair_ty.clone()))
        } else {
            Ty::Vec(Box::new(pair_ty.clone()))
        };
        let cart_expr = TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Cartesian {
                first: Box::new(first),
                second: Box::new(second),
            }),
            ty: res_ty,
            span,
        };
        if outer_unbounded {
            Some(cart_expr)
        } else {
            Some(self.wrap_collected_for_expected(cart_expr, &pair_ty, expected, span))
        }
    }

    #[inline(never)]
    fn try_check_trav_13_rev(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 1 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!("`rev` expects 1 argument (source), found {}", args.len()),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let src = self.check_expr(&args[0], None);
        if src.ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        if matches!(&src.ty, Ty::RangeFrom(_))
            || matches!(&src.ty, Ty::FusedRecipe(r) if r.boundedness != crate::types::RecipeBoundedness::Bounded)
        {
            self.diagnostics.push(
        self
          .diag(
            E0208_INVALID_OPERATION,
            "cannot reverse unbounded or `MayTerminate` stream".to_string(),
            src.span,
          )
          .with_expected("bounded collection or range (`Vec`, `Range`, `Array`)")
          .with_actual(self.ty_str(&src.ty))
          .with_hint("Bound the stream first with `take(n)` or materialize with `.collect()` before calling `rev()`."),
      );
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = if let Some(elem_ty) = src.ty.iter_elem_ty() {
            (src, elem_ty)
        } else {
            self.diagnostics.push(
        self
          .diag(
            E0208_INVALID_OPERATION,
            format!(
              "`rev` cannot reverse unsupported type `{}`",
              self.ty_str(&src.ty)
            ),
            src.span,
          )
          .with_expected("built-in bounded iterable (`Vec[T]`, `Slice[T]`, `Range[T]`, `Array[T, N]`, `Deque[T]`, etc.)")
          .with_actual(self.ty_str(&src.ty)),
      );
            return Some(self.err_expr(span));
        };
        let rev_expr = TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Rev {
                source: Box::new(source),
            }),
            ty: Ty::Vec(Box::new(elem_ty.clone())),
            span,
        };
        Some(self.wrap_collected_for_expected(rev_expr, &elem_ty, expected, span))
    }

    #[inline(never)]
    fn try_check_trav_14_zip_with_index(
        &mut self,
        _name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 1 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`zip_with_index` expects 1 argument (source), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "zip_with_index", true);
        let _is_unbounded = matches!(source.ty, Ty::RangeFrom(_));
        let pair_ty = Ty::Tuple(vec![elem_ty, Ty::Usize]);
        let (res_ty, _) = self.adapter_result_ty(&source.ty, &pair_ty, None, vec![]);
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::ZipWithIndex {
                source: Box::new(source),
            }),
            ty: res_ty,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_15_windows_chunks(
        &mut self,
        name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let is_chunks = name == "chunks";
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`{name}` expects 2 arguments (source, size), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let exp_src = if matches!(args[0].kind, ExprKind::ArrayLit(_)) {
            let inner = match expected {
                Some(Ty::Vec(s)) => match s.as_ref() {
                    Ty::Slice(t) => t.clone(),
                    _ => Box::new(Ty::Unknown),
                },
                _ => Box::new(Ty::Unknown),
            };
            Some(Ty::Vec(inner))
        } else {
            None
        };
        let source = self.check_expr(&args[0], exp_src.as_ref());
        let size = self.check_expr(&args[1], Some(&Ty::Usize));
        self.expect_ty_match(&Ty::Usize, &size.ty, size.span, &format!("`{name}` size"));
        let src_ty = self.resolve_ty(&source.ty);
        let elem_ty = match src_ty {
            Ty::Vec(t) | Ty::Slice(t) => *t,
            Ty::Error => return Some(self.err_expr(span)),
            other => {
                self.diagnostics.push(
          self
            .diag(
              E0208_INVALID_OPERATION,
              format!("`{name}` requires `Vec[T]` or `Slice[T]`, found `{}`", self.ty_str(&other)),
              source.span,
            )
            .with_expected("Vec[T] or Slice[T]")
            .with_actual(self.ty_str(&other))
            .with_hint(format!(
              "Materialize a lazy source first with `.collect()` before calling `{name}(size)`."
            )),
        );
                return Some(self.err_expr(span));
            }
        };
        let slice_ty = Ty::Slice(Box::new(elem_ty));
        let trav = if is_chunks {
            TypedTraversal::Chunks {
                source: Box::new(source),
                size: Box::new(size),
            }
        } else {
            TypedTraversal::Windows {
                source: Box::new(source),
                size: Box::new(size),
            }
        };
        let win_expr = TypedExpr {
            kind: TypedExprKind::Traversal(trav),
            ty: Ty::Vec(Box::new(slice_ty.clone())),
            span,
        };
        Some(self.wrap_collected_for_expected(win_expr, &slice_ty, expected, span))
    }

    #[inline(never)]
    fn try_check_trav_16_sum_product(
        &mut self,
        name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let is_product = name == "product";
        if args.len() != 1 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!("`{name}` expects 1 argument (source), found {}", args.len()),
                span,
            ));
            return Some(self.err_expr(span));
        }
        if !is_product {
            let diag_snap = self.diagnostics.len();
            let tv_snap = self.ty_vars.clone();
            let recipe_snap = self.recipe_binding_scopes.clone();
            let recipe_id_snap = self.next_recipe_id;
            let probe = self.check_expr(&args[0], None);
            let arg0_ty = self.resolve_ty(&probe.ty);
            self.diagnostics.truncate(diag_snap);
            self.ty_vars = tv_snap;
            self.recipe_binding_scopes = recipe_snap;
            self.next_recipe_id = recipe_id_snap;
            if matches!(arg0_ty, Ty::SoaCol(_, _) | Ty::FusedStream(_)) {
                return Some(self.check_soa_stream_sum(args, span));
            }
            if Self::is_multi_arg_zip_or_i64_range_stream(&args[0], &arg0_ty)
                && let Some(stream) = self.try_check_fused_stream_expr(&args[0])
            {
                return Some(self.finish_soa_stream_sum(stream, span));
            }
        }
        let exp_src = expected
            .filter(|t| *t != &Ty::Unknown && *t != &Ty::Error)
            .map(|t| match &args[0].kind {
                ExprKind::ArrayLit(elems) if !elems.is_empty() => {
                    Ty::Array(Box::new(t.clone()), elems.len())
                }
                _ => Ty::Vec(Box::new(t.clone())),
            });
        let (source, elem_ty) =
            self.check_iterable_source_with_expected(&args[0], name, false, exp_src.as_ref());
        let elem_ty = self.resolve_ty(&elem_ty);
        if elem_ty != Ty::Error && !self.satisfies_trait(&elem_ty, "Numeric") {
            self.diagnostics.push(
                self.diag(
                    E0303_UNSATISFIED_TRAIT_BOUND,
                    format!(
                        "`{name}` requires numeric elements (`Numeric`), found `{}`",
                        self.ty_str(&elem_ty)
                    ),
                    span,
                )
                .with_expected("Numeric (`i32`, `i64`, `u8`..`u64`, `usize`, `f32`, `f64`)")
                .with_actual(self.ty_str(&elem_ty)),
            );
        }
        if elem_ty != Ty::Error
            && matches!(elem_ty, Ty::Struct(_) | Ty::Enum(_))
            && self.satisfies_trait(&elem_ty, "Numeric")
        {
            let init_method = if is_product { "one" } else { "zero" };
            let step_method = if is_product { "mul" } else { "add" };
            if let Some(init_expr) =
                self.build_numeric_method_call(init_method, &elem_ty, vec![], span)
            {
                let acc_name = "__num_acc".to_string();
                let elem_name = "__num_x".to_string();
                let acc_var = TypedExpr {
                    kind: TypedExprKind::Var(acc_name.clone()),
                    ty: elem_ty.clone(),
                    span,
                };
                let elem_var = TypedExpr {
                    kind: TypedExprKind::Var(elem_name.clone()),
                    ty: elem_ty.clone(),
                    span,
                };
                if let Some(step_expr) = self.build_numeric_method_call(
                    step_method,
                    &elem_ty,
                    vec![acc_var, elem_var],
                    span,
                ) {
                    return Some(TypedExpr {
                        kind: TypedExprKind::Traversal(TypedTraversal::Fold {
                            source: Box::new(source),
                            init: Box::new(init_expr),
                            body: TypedLambda {
                                params: vec![
                                    (acc_name, elem_ty.clone()),
                                    (elem_name, elem_ty.clone()),
                                ],
                                body: TypedBlock {
                                    stmts: Vec::new(),
                                    tail: Some(Box::new(step_expr)),
                                    ty: elem_ty.clone(),
                                    span,
                                },
                                span,
                            },
                        }),
                        ty: elem_ty,
                        span,
                    });
                }
            }
        }
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(if is_product {
                TypedTraversal::Product {
                    source: Box::new(source),
                }
            } else {
                TypedTraversal::Sum {
                    source: Box::new(source),
                }
            }),
            ty: elem_ty,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_17_max_min_std_iter_max_std_ite(
        &mut self,
        name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let is_explicit_iter = name.contains('.');
        let base_name = name.rsplit("::").next().unwrap_or(name);
        let is_max = base_name == "max";
        if args.len() != 1 {
            let msg = if is_explicit_iter {
                format!("`{name}` expects 1 argument (source), found {}", args.len())
            } else {
                format!(
                    "`{base_name}` expects 1 argument (collection aggregate) or 2 arguments (`Ord.{base_name}`), found {}",
                    args.len()
                )
            };
            self.diagnostics
                .push(self.diag(E0206_ARITY_MISMATCH, msg, span));
            return Some(self.err_expr(span));
        }
        let exp_src = match expected {
            Some(Ty::Option(inner)) if **inner != Ty::Unknown && **inner != Ty::Error => {
                Some(match &args[0].kind {
                    ExprKind::ArrayLit(elems) if !elems.is_empty() => {
                        Ty::Array(inner.clone(), elems.len())
                    }
                    _ => Ty::Vec(inner.clone()),
                })
            }
            _ => None,
        };
        let (source, elem_ty) =
            self.check_iterable_source_with_expected(&args[0], base_name, false, exp_src.as_ref());
        let elem_ty = self.resolve_ty(&elem_ty);
        if elem_ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        self.require_trait(&elem_ty, "Ord", span, &format!("`{name}`"));
        let best_name = format!("__ord_best_{}", span.start);
        let cur_name = format!("__ord_cur_{}", span.start);
        let cmp_expr = self.build_cmp_expr(
            TypedExpr {
                kind: TypedExprKind::Var(cur_name.clone()),
                ty: elem_ty.clone(),
                span,
            },
            TypedExpr {
                kind: TypedExprKind::Var(best_name.clone()),
                ty: elem_ty.clone(),
                span,
            },
            span,
        );
        let cmp_lambda = TypedLambda {
            params: vec![(best_name, elem_ty.clone()), (cur_name, elem_ty.clone())],
            body: TypedBlock {
                stmts: vec![],
                tail: Some(Box::new(cmp_expr)),
                ty: Ty::I64,
                span,
            },
            span,
        };
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(if is_max {
                TypedTraversal::Max {
                    source: Box::new(source),
                    cmp: cmp_lambda,
                }
            } else {
                TypedTraversal::Min {
                    source: Box::new(source),
                    cmp: cmp_lambda,
                }
            }),
            ty: Ty::Option(Box::new(elem_ty)),
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_18_count(
        &mut self,
        _name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 1 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!("`count` expects 1 argument (source), found {}", args.len()),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, _elem_ty) = self.check_iterable_source(&args[0], "count", false);
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Count {
                source: Box::new(source),
            }),
            ty: Ty::Usize,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_19_each(
        &mut self,
        _name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`each` expects 2 arguments (source, f), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "each", false);
        let Some(body) = self.resolve_traversal_callback(
            args,
            1,
            vec![elem_ty],
            Some(&Ty::Unit),
            true,
            "each",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Each {
                source: Box::new(source),
                body,
            }),
            ty: Ty::Unit,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_20_eachb(
        &mut self,
        _name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`eachb` expects 2 arguments (source, f), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "eachb", true);
        let exp_step = Ty::Step(Box::new(Ty::Unit));
        let Some(body) = self.resolve_traversal_callback(
            args,
            1,
            vec![elem_ty],
            Some(&exp_step),
            true,
            "eachb",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        match &body.body.ty {
            Ty::Step(inner) => {
                self.expect_ty_match(&Ty::Unit, inner, body.body.span, "`eachb` Step payload");
            }
            Ty::Error => {}
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`eachb` callback must return `Step[()]`, found `{}`",
                            self.ty_str(other)
                        ),
                        body.body.span,
                    )
                    .with_expected("Step[()]")
                    .with_actual(self.ty_str(other)),
                );
            }
        }
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Eachb {
                source: Box::new(source),
                body,
            }),
            ty: Ty::Unit,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_21_fold(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 3 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`fold` expects 3 arguments (source, init, f), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let diag_snap = self.diagnostics.len();
        let tv_snap = self.ty_vars.clone();
        let recipe_snap = self.recipe_binding_scopes.clone();
        let recipe_id_snap = self.next_recipe_id;
        let probe = self.check_expr(&args[0], None);
        let arg0_ty = self.resolve_ty(&probe.ty);
        self.diagnostics.truncate(diag_snap);
        self.ty_vars = tv_snap;
        self.recipe_binding_scopes = recipe_snap;
        self.next_recipe_id = recipe_id_snap;
        if matches!(arg0_ty, Ty::SoaCol(_, _) | Ty::FusedStream(_)) {
            return Some(self.check_soa_stream_fold(args, expected, span));
        }
        if Self::is_multi_arg_zip_or_i64_range_stream(&args[0], &arg0_ty)
            && let Some(stream) = self.try_check_fused_stream_expr(&args[0])
        {
            return Some(self.finish_soa_stream_fold(stream, args, expected, span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "fold", false);
        let init = self.check_expr(&args[1], expected);
        let acc_ty = self.resolve_ty(&init.ty);
        let Some(body) = self.resolve_traversal_callback(
            args,
            2,
            vec![acc_ty.clone(), elem_ty],
            Some(&acc_ty),
            true,
            "fold",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        self.expect_ty_match(&acc_ty, &body.body.ty, body.body.span, "`fold` body");
        let resolved_acc = self.resolve_ty(&acc_ty);
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Fold {
                source: Box::new(source),
                init: Box::new(init),
                body,
            }),
            ty: resolved_acc,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_22_foldb(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 3 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`foldb` expects 3 arguments (source, init, f), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "foldb", true);
        let init = self.check_expr(&args[1], expected);
        let acc_ty = self.resolve_ty(&init.ty);
        let exp_step = Ty::Step(Box::new(acc_ty.clone()));
        let Some(body) = self.resolve_traversal_callback(
            args,
            2,
            vec![acc_ty.clone(), elem_ty],
            Some(&exp_step),
            true,
            "foldb",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        let body_ty = self.resolve_ty(&body.body.ty);
        let res_ty = match &body_ty {
            Ty::Step(inner) => {
                self.expect_ty_match(&acc_ty, inner, body.body.span, "`foldb` Step payload");
                self.resolve_ty(&acc_ty)
            }
            Ty::Error => Ty::Error,
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`foldb` callback must return `Step[Acc]`, found `{}`",
                            self.ty_str(other)
                        ),
                        body.body.span,
                    )
                    .with_expected(format!("Step[{}]", self.ty_str(&self.resolve_ty(&acc_ty))))
                    .with_actual(self.ty_str(other)),
                );
                Ty::Error
            }
        };
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Foldb {
                source: Box::new(source),
                init: Box::new(init),
                body,
            }),
            ty: res_ty,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_23_unfold(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`unfold` expects 2 arguments (seed, step), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let seed = self.check_expr(&args[0], None);
        let state_ty = self.resolve_ty(&seed.ty);
        let exp_item_ty = match expected {
            Some(Ty::Vec(t)) => (**t).clone(),
            Some(Ty::FusedRecipe(r)) => r.elem_ty.clone(),
            _ => self.fresh_ty_var(span, crate::infer::TyVarOrigin::CollectionNew("unfold")),
        };
        let exp_step_ret = Ty::Option(Box::new(Ty::Tuple(vec![exp_item_ty, state_ty.clone()])));
        self.used_effects_stack.push(HashSet::new());
        let step_opt = self.resolve_traversal_callback(
            args,
            1,
            vec![state_ty.clone()],
            Some(&exp_step_ret),
            false,
            "unfold",
            span,
        );
        let delayed_set = self.used_effects_stack.pop().unwrap_or_default();
        let Some(step) = step_opt else {
            return Some(self.err_expr(span));
        };
        let step_ret = self.resolve_ty(&step.body.ty);
        let item_ty = match step_ret {
            Ty::Option(inner) => match *inner {
                Ty::Tuple(ts) if ts.len() == 2 => {
                    self.expect_ty_match(&state_ty, &ts[1], step.body.span, "`unfold` next state");
                    self.resolve_ty(&ts[0])
                }
                Ty::Error => Ty::Error,
                other => {
                    self.diagnostics.push(
            self
              .diag(
                E0202_TYPE_MISMATCH,
                format!(
                  "`unfold` callback must return `Option[(Item, State)]`, found `Option[{}]`",
                  self.ty_str(&other)
                ),
                step.body.span,
              )
              .with_expected(format!("Option[(T, {})]", self.ty_str(&state_ty)))
              .with_actual(format!("Option[{}]", self.ty_str(&other))),
          );
                    Ty::Error
                }
            },
            Ty::Error => Ty::Error,
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`unfold` callback must return `Option[(Item, State)]`, found `{}`",
                            self.ty_str(&other)
                        ),
                        step.body.span,
                    )
                    .with_expected(format!("Option[(T, {})]", self.ty_str(&state_ty)))
                    .with_actual(self.ty_str(&other)),
                );
                Ty::Error
            }
        };
        let mut delayed_effects: Vec<String> = delayed_set.into_iter().collect();
        delayed_effects.sort();
        let res_ty = self.make_recipe_ty(
            item_ty,
            crate::types::RecipeBoundedness::MayTerminate,
            delayed_effects,
        );
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Unfold {
                seed: Box::new(seed),
                step,
            }),
            ty: res_ty,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_24_scan(
        &mut self,
        _name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 3 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`scan` expects 3 arguments (source, init, f), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "scan", true);
        let init = self.check_expr(&args[1], None);
        let state_ty = self.resolve_ty(&init.ty);
        self.used_effects_stack.push(HashSet::new());
        let body_opt = self.resolve_traversal_callback(
            args,
            2,
            vec![state_ty.clone(), elem_ty],
            Some(&state_ty),
            true,
            "scan",
            span,
        );
        let delayed_set = self.used_effects_stack.pop().unwrap_or_default();
        let Some(body) = body_opt else {
            return Some(self.err_expr(span));
        };
        self.expect_ty_match(
            &state_ty,
            &body.body.ty,
            body.body.span,
            "`scan` next state",
        );
        let resolved_state = self.resolve_ty(&state_ty);
        let boundedness = source
            .ty
            .recipe_boundedness()
            .unwrap_or(crate::types::RecipeBoundedness::Bounded);
        let mut delayed_effects = if let Ty::FusedRecipe(r) = &source.ty {
            r.delayed_effects.clone()
        } else {
            Vec::new()
        };
        for e in delayed_set {
            if !delayed_effects.contains(&e) {
                delayed_effects.push(e);
            }
        }
        delayed_effects.sort();
        let res_ty = self.make_recipe_ty(resolved_state, boundedness, delayed_effects);
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Scan {
                source: Box::new(source),
                init: Box::new(init),
                body,
            }),
            ty: res_ty,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_25_scanb(
        &mut self,
        _name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 3 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`scanb` expects 3 arguments (source, init, f), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "scanb", true);
        let init = self.check_expr(&args[1], None);
        let state_ty = self.resolve_ty(&init.ty);
        let exp_step = Ty::Step(Box::new(state_ty.clone()));
        self.used_effects_stack.push(HashSet::new());
        let body_opt = self.resolve_traversal_callback(
            args,
            2,
            vec![state_ty.clone(), elem_ty],
            Some(&exp_step),
            true,
            "scanb",
            span,
        );
        let delayed_set = self.used_effects_stack.pop().unwrap_or_default();
        let Some(body) = body_opt else {
            return Some(self.err_expr(span));
        };
        let body_ty = self.resolve_ty(&body.body.ty);
        let out_state_ty = match &body_ty {
            Ty::Step(inner) => {
                self.expect_ty_match(&state_ty, inner, body.body.span, "`scanb` Step payload");
                self.resolve_ty(&state_ty)
            }
            Ty::Error => Ty::Error,
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`scanb` callback must return `Step[State]`, found `{}`",
                            self.ty_str(other)
                        ),
                        body.body.span,
                    )
                    .with_expected(format!("Step[{}]", self.ty_str(&state_ty)))
                    .with_actual(self.ty_str(other)),
                );
                Ty::Error
            }
        };
        let mut delayed_effects = if let Ty::FusedRecipe(r) = &source.ty {
            r.delayed_effects.clone()
        } else {
            Vec::new()
        };
        for e in delayed_set {
            if !delayed_effects.contains(&e) {
                delayed_effects.push(e);
            }
        }
        delayed_effects.sort();
        let res_ty = self.make_recipe_ty(
            out_state_ty,
            crate::types::RecipeBoundedness::MayTerminate,
            delayed_effects,
        );
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Scanb {
                source: Box::new(source),
                init: Box::new(init),
                body,
            }),
            ty: res_ty,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_26_take_while_drop_while_skip_w(
        &mut self,
        name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`{name}` expects 2 arguments (source, pred), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], name, true);
        let _is_unbounded = matches!(source.ty, Ty::RangeFrom(_));
        let Some(pred) = self.resolve_traversal_callback(
            args,
            1,
            vec![elem_ty.clone()],
            Some(&Ty::Bool),
            false,
            name,
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        self.expect_ty_match(
            &Ty::Bool,
            &pred.body.ty,
            pred.body.span,
            &format!("`{name}` predicate"),
        );
        let (trav, res_ty) = if name == "take_while" {
            let tw_ty = if let Ty::FusedRecipe(r) = &source.ty {
                let next_b = if r.boundedness == crate::types::RecipeBoundedness::Unbounded {
                    crate::types::RecipeBoundedness::MayTerminate
                } else {
                    crate::types::RecipeBoundedness::Bounded
                };
                self.make_recipe_ty(elem_ty, next_b, r.delayed_effects.clone())
            } else {
                // `take_while` bounds even an unbounded `RangeFrom[T]` into `Vec[T]`.
                Ty::Vec(Box::new(elem_ty))
            };
            (
                TypedTraversal::TakeWhile {
                    source: Box::new(source),
                    pred,
                },
                tw_ty,
            )
        } else {
            let (sw_ty, _) = self.adapter_result_ty(&source.ty, &elem_ty, None, vec![]);
            (
                TypedTraversal::SkipWhile {
                    source: Box::new(source),
                    pred,
                },
                sw_ty,
            )
        };
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(trav),
            ty: res_ty,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_27_take_drop(
        &mut self,
        name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`{name}` expects 2 arguments (source, count), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], name, true);
        let _is_unbounded = matches!(source.ty, Ty::RangeFrom(_));
        let count = self.check_expr(&args[1], Some(&Ty::Usize));
        self.expect_ty_match(
            &Ty::Usize,
            &count.ty,
            count.span,
            &format!("`{name}` count"),
        );
        let (trav, res_ty) = if name == "take" {
            let tk_ty = if let Ty::FusedRecipe(r) = &source.ty {
                self.make_recipe_ty(
                    elem_ty,
                    crate::types::RecipeBoundedness::Bounded,
                    r.delayed_effects.clone(),
                )
            } else {
                // `take` bounds even an unbounded `RangeFrom[T]` into `Vec[T]`.
                Ty::Vec(Box::new(elem_ty))
            };
            (
                TypedTraversal::Take {
                    source: Box::new(source),
                    count: Box::new(count),
                },
                tk_ty,
            )
        } else {
            let (dr_ty, _) = self.adapter_result_ty(&source.ty, &elem_ty, None, vec![]);
            (
                TypedTraversal::Drop {
                    source: Box::new(source),
                    count: Box::new(count),
                },
                dr_ty,
            )
        };
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(trav),
            ty: res_ty,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_28_find(
        &mut self,
        _name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`find` expects 2 arguments (source, pred), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "find", true);
        let Some(pred) = self.resolve_traversal_callback(
            args,
            1,
            vec![elem_ty.clone()],
            Some(&Ty::Bool),
            false,
            "find",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        self.expect_ty_match(&Ty::Bool, &pred.body.ty, pred.body.span, "`find` predicate");
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Find {
                source: Box::new(source),
                pred,
            }),
            ty: Ty::Option(Box::new(elem_ty)),
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_29_find_map(
        &mut self,
        _name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`find_map` expects 2 arguments (source, f), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "find_map", true);
        let exp_opt = match expected {
            Some(Ty::Option(inner)) => Some(Ty::Option(inner.clone())),
            _ => None,
        };
        let Some(body) = self.resolve_traversal_callback(
            args,
            1,
            vec![elem_ty],
            exp_opt.as_ref(),
            false,
            "find_map",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        let out_ty = match &body.body.ty {
            Ty::Option(inner) => (**inner).clone(),
            Ty::Error => Ty::Error,
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`find_map` callback must return `Option[U]`, found `{}`",
                            self.ty_str(other)
                        ),
                        body.body.span,
                    )
                    .with_expected("Option[U]")
                    .with_actual(self.ty_str(other)),
                );
                Ty::Error
            }
        };
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::FindMap {
                source: Box::new(source),
                body,
            }),
            ty: Ty::Option(Box::new(out_ty)),
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_30_position(
        &mut self,
        _name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`position` expects 2 arguments (source, pred), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "position", true);
        let Some(pred) = self.resolve_traversal_callback(
            args,
            1,
            vec![elem_ty],
            Some(&Ty::Bool),
            false,
            "position",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        self.expect_ty_match(
            &Ty::Bool,
            &pred.body.ty,
            pred.body.span,
            "`position` predicate",
        );
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Position {
                source: Box::new(source),
                pred,
            }),
            ty: Ty::Option(Box::new(Ty::Usize)),
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_31_nth(
        &mut self,
        _name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`nth` expects 2 arguments (source, n), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], "nth", true);
        let index = self.check_expr(&args[1], Some(&Ty::Usize));
        self.expect_ty_match(&Ty::Usize, &index.ty, index.span, "`nth` index");
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Nth {
                source: Box::new(source),
                index: Box::new(index),
            }),
            ty: Ty::Option(Box::new(elem_ty)),
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_32_any_all(
        &mut self,
        name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`{name}` expects 2 arguments (source, pred), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let (source, elem_ty) = self.check_iterable_source(&args[0], name, true);
        let Some(pred) = self.resolve_traversal_callback(
            args,
            1,
            vec![elem_ty],
            Some(&Ty::Bool),
            false,
            name,
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        self.expect_ty_match(
            &Ty::Bool,
            &pred.body.ty,
            pred.body.span,
            &format!("`{name}` predicate"),
        );
        let trav = if name == "any" {
            TypedTraversal::Any {
                source: Box::new(source),
                pred,
            }
        } else {
            TypedTraversal::All {
                source: Box::new(source),
                pred,
            }
        };
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(trav),
            ty: Ty::Bool,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_33_converge(
        &mut self,
        _name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if args.len() != 3 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`converge` expects 3 arguments (init, max_steps, f), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let init = self.check_expr(&args[0], None);
        let max_steps = self.check_expr(&args[1], Some(&Ty::I64));
        self.expect_ty_match(
            &Ty::I64,
            &max_steps.ty,
            max_steps.span,
            "`converge` max_steps",
        );
        let state_ty = self.resolve_ty(&init.ty);
        let exp_step = Ty::Step(Box::new(state_ty.clone()));
        let Some(body) = self.resolve_traversal_callback(
            args,
            2,
            vec![state_ty.clone()],
            Some(&exp_step),
            false,
            "converge",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        let body_ty = self.resolve_ty(&body.body.ty);
        let res_ty = match &body_ty {
            Ty::Step(inner) => {
                self.expect_ty_match(&state_ty, inner, body.body.span, "`converge` Step state");
                Ty::Option(Box::new(self.resolve_ty(&state_ty)))
            }
            Ty::Error => Ty::Error,
            other => {
                self.diagnostics.push(self.diag(
                    E0202_TYPE_MISMATCH,
                    format!(
                        "`converge` callback must return `Step[State]`, found `{}`",
                        self.ty_str(other)
                    ),
                    body.body.span,
                ));
                Ty::Error
            }
        };
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::Converge {
                init: Box::new(init),
                max_steps: Box::new(max_steps),
                body,
            }),
            ty: res_ty,
            span,
        })
    }

    #[inline(never)]
    fn try_check_trav_34_event_loop(
        &mut self,
        _name: &str,
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        self.require_effect("Diverge", "event_loop", span);
        if args.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`event_loop` expects 2 arguments (init, f), found {}",
                    args.len()
                ),
                span,
            ));
            return Some(self.err_expr(span));
        }
        let init = self.check_expr(&args[0], None);
        let state_ty = self.resolve_ty(&init.ty);
        let exp_step = Ty::Step(Box::new(state_ty.clone()));
        let Some(body) = self.resolve_traversal_callback(
            args,
            1,
            vec![state_ty.clone()],
            Some(&exp_step),
            false,
            "event_loop",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        let body_ty = self.resolve_ty(&body.body.ty);
        let res_ty = match &body_ty {
            Ty::Step(inner) => {
                self.expect_ty_match(&state_ty, inner, body.body.span, "`event_loop` Step state");
                self.resolve_ty(&state_ty)
            }
            Ty::Error => Ty::Error,
            other => {
                self.diagnostics.push(self.diag(
                    E0202_TYPE_MISMATCH,
                    format!(
                        "`event_loop` callback must return `Step[State]`, found `{}`",
                        self.ty_str(other)
                    ),
                    body.body.span,
                ));
                Ty::Error
            }
        };
        Some(TypedExpr {
            kind: TypedExprKind::Traversal(TypedTraversal::EventLoop {
                init: Box::new(init),
                body,
            }),
            ty: res_ty,
            span,
        })
    }

    #[inline(never)]
    fn try_check_vec_ext_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        match name {
            "vec::with_capacity" => {
                self.try_check_vec_with_capacity(name, type_args, args, expected, span)
            }
            "vec::repeat" => self.try_check_vec_repeat(name, type_args, args, expected, span),
            "vec::update" => self.try_check_vec_update(name, type_args, args, expected, span),
            "vec::swap" => self.try_check_vec_swap(name, type_args, args, expected, span),
            "vec::append" => self.try_check_vec_append(name, type_args, args, expected, span),
            "vec::reverse" => self.try_check_vec_reverse(name, type_args, args, expected, span),
            "vec::sort_by_key" => {
                self.try_check_vec_sort_by_key(name, type_args, args, expected, span)
            }
            "vec::dedup" => self.try_check_vec_dedup(name, type_args, args, expected, span),
            "vec::binary_search" => {
                self.try_check_vec_binary_search(name, type_args, args, expected, span)
            }
            "vec::permutations" => {
                self.try_check_vec_permutations(name, type_args, args, expected, span)
            }
            "vec::combinations" => {
                self.try_check_vec_combinations(name, type_args, args, expected, span)
            }
            "vec::next_permutation" => {
                self.try_check_vec_next_permutation(name, type_args, args, expected, span)
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_vec_with_capacity(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if !self.check_arity(name, args, 1, span) {
            return Some(self.err_expr(span));
        }
        if type_args.len() > 1 {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "`vec::with_capacity` expects 1 type argument, found {}",
                        type_args.len()
                    ),
                    span,
                )
                .with_expected("1")
                .with_actual(type_args.len().to_string()),
            );
            return Some(self.err_expr(span));
        }
        let cap = self.check_expr(&args[0], Some(&Ty::Usize));
        self.expect_ty_match(
            &Ty::Usize,
            &cap.ty,
            cap.span,
            "`vec::with_capacity` capacity",
        );
        let ty = if let Some(ta) = type_args.first() {
            Ty::Vec(Box::new(self.resolve_type_expr(ta)))
        } else if let Some(Ty::Vec(t)) = expected {
            let inner = if matches!(t.as_ref(), Ty::Unknown) {
                self.fresh_ty_var(
                    span,
                    crate::infer::TyVarOrigin::CollectionNew("vec::with_capacity"),
                )
            } else {
                t.as_ref().clone()
            };
            Ty::Vec(Box::new(inner))
        } else {
            let elem_var = self.fresh_ty_var(
                span,
                crate::infer::TyVarOrigin::CollectionNew("vec::with_capacity"),
            );
            Ty::Vec(Box::new(elem_var))
        };
        Some(TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op: IntrinsicOp::VecWithCapacity,
                args: vec![cap],
            },
            ty,
            span,
        })
    }

    #[inline(never)]
    fn try_check_vec_repeat(
        &mut self,
        name: &str,
        _type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if !self.check_arity(name, args, 2, span) {
            return Some(self.err_expr(span));
        }
        let exp_elem = match expected {
            Some(Ty::Vec(t)) if !matches!(t.as_ref(), Ty::Unknown | Ty::Var(_)) => Some(t.as_ref()),
            _ => None,
        };
        let val = self.check_expr(&args[0], exp_elem);
        let count = self.check_expr(&args[1], Some(&Ty::Usize));
        self.expect_ty_match(&Ty::Usize, &count.ty, count.span, "`vec::repeat` count");
        let elem_ty = self.resolve_ty(&val.ty);
        Some(TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op: IntrinsicOp::VecRepeat,
                args: vec![val, count],
            },
            ty: Ty::Vec(Box::new(elem_ty)),
            span,
        })
    }

    #[inline(never)]
    fn try_check_vec_update(
        &mut self,
        name: &str,
        _type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        if !self.check_arity(name, args, 3, span) {
            return Some(self.err_expr(span));
        }
        let v_exp = match expected {
            Some(Ty::Vec(t)) => Ty::Vec(t.clone()),
            _ => Ty::Vec(Box::new(Ty::Unknown)),
        };
        let v = self.check_expr(&args[0], Some(&v_exp));
        let idx = self.check_expr(&args[1], Some(&Ty::Usize));
        self.expect_ty_match(&Ty::Usize, &idx.ty, idx.span, "`vec::update` index");
        let v_ty = self.resolve_ty(&v.ty);
        let Ty::Vec(elem) = v_ty else {
            return Some(err(
                self,
                format!(
                    "`vec::update` expects `Vec[T]`, found `{}`",
                    self.ty_str(&v.ty)
                ),
            ));
        };
        let elem_ty = self.resolve_ty(&elem);
        let Some(body) = self.resolve_traversal_callback(
            args,
            2,
            vec![elem_ty.clone()],
            Some(&elem_ty),
            false,
            "vec::update",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        self.expect_ty_match(
            &elem_ty,
            &body.body.ty,
            body.body.span,
            "`vec::update` callback return",
        );
        let resolved_elem = self.resolve_ty(&elem_ty);
        Some(TypedExpr {
            kind: TypedExprKind::VecUpdate {
                vec: Box::new(v),
                index: Box::new(idx),
                body: Box::new(body),
            },
            ty: Ty::Vec(Box::new(resolved_elem)),
            span,
        })
    }

    #[inline(never)]
    fn try_check_vec_swap(
        &mut self,
        name: &str,
        _type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        if !self.check_arity(name, args, 3, span) {
            return Some(self.err_expr(span));
        }
        let v_exp = match expected {
            Some(Ty::Vec(t)) => Ty::Vec(t.clone()),
            _ => Ty::Vec(Box::new(Ty::Unknown)),
        };
        let v = self.check_expr(&args[0], Some(&v_exp));
        let i = self.check_expr(&args[1], Some(&Ty::Usize));
        let j = self.check_expr(&args[2], Some(&Ty::Usize));
        self.expect_ty_match(&Ty::Usize, &i.ty, i.span, "`vec::swap` first index");
        self.expect_ty_match(&Ty::Usize, &j.ty, j.span, "`vec::swap` second index");
        let v_ty = self.resolve_ty(&v.ty);
        if let Ty::Vec(elem) = v_ty {
            Some(TypedExpr {
                kind: TypedExprKind::IntrinsicCall {
                    op: IntrinsicOp::VecSwap,
                    args: vec![v, i, j],
                },
                ty: Ty::Vec(elem),
                span,
            })
        } else {
            Some(err(
                self,
                format!(
                    "`vec::swap` expects `Vec[T]`, found `{}`",
                    self.ty_str(&v.ty)
                ),
            ))
        }
    }

    #[inline(never)]
    fn try_check_vec_append(
        &mut self,
        name: &str,
        _type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        if !self.check_arity(name, args, 2, span) {
            return Some(self.err_expr(span));
        }
        let v_exp = match expected {
            Some(Ty::Vec(t)) => Ty::Vec(t.clone()),
            _ => Ty::Vec(Box::new(Ty::Unknown)),
        };
        let xs = self.check_expr(&args[0], Some(&v_exp));
        let xs_ty = self.resolve_ty(&xs.ty);
        let Ty::Vec(elem_a) = xs_ty else {
            return Some(err(
                self,
                format!(
                    "`vec::append` expects `Vec[T]` as first argument, found `{}`",
                    self.ty_str(&xs.ty)
                ),
            ));
        };
        let ys_exp = Ty::Vec(elem_a.clone());
        let ys = self.check_expr(&args[1], Some(&ys_exp));
        let ys_ty = self.resolve_ty(&ys.ty);
        let Ty::Vec(elem_b) = ys_ty else {
            return Some(err(
                self,
                format!(
                    "`vec::append` expects `Vec[T]` as second argument, found `{}`",
                    self.ty_str(&ys.ty)
                ),
            ));
        };
        self.expect_ty_match(&elem_a, &elem_b, ys.span, "`vec::append` element type");
        let resolved_elem = self.resolve_ty(&elem_a);
        Some(TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op: IntrinsicOp::VecAppend,
                args: vec![xs, ys],
            },
            ty: Ty::Vec(Box::new(resolved_elem)),
            span,
        })
    }

    #[inline(never)]
    fn try_check_vec_reverse(
        &mut self,
        name: &str,
        _type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        if !self.check_arity(name, args, 1, span) {
            return Some(self.err_expr(span));
        }
        let v_exp = match expected {
            Some(Ty::Vec(t)) => Ty::Vec(t.clone()),
            _ => Ty::Vec(Box::new(Ty::Unknown)),
        };
        let v = self.check_expr(&args[0], Some(&v_exp));
        let v_ty = self.resolve_ty(&v.ty);
        if let Ty::Vec(elem) = v_ty {
            Some(TypedExpr {
                kind: TypedExprKind::IntrinsicCall {
                    op: IntrinsicOp::VecReverse,
                    args: vec![v],
                },
                ty: Ty::Vec(elem),
                span,
            })
        } else {
            Some(err(
                self,
                format!(
                    "`vec::reverse` expects `Vec[T]`, found `{}`",
                    self.ty_str(&v.ty)
                ),
            ))
        }
    }

    #[inline(never)]
    fn try_check_vec_sort_by_key(
        &mut self,
        name: &str,
        _type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        if !self.check_arity(name, args, 2, span) {
            return Some(self.err_expr(span));
        }
        let v_exp = match expected {
            Some(Ty::Vec(t)) => Ty::Vec(t.clone()),
            _ => Ty::Vec(Box::new(Ty::Unknown)),
        };
        let v = self.check_expr(&args[0], Some(&v_exp));
        let v_ty = self.resolve_ty(&v.ty);
        let Ty::Vec(elem) = v_ty else {
            return Some(err(
                self,
                format!(
                    "`vec::sort_by_key` expects `Vec[T]`, found `{}`",
                    self.ty_str(&v.ty)
                ),
            ));
        };
        let elem_ty = self.resolve_ty(&elem);
        let Some(key_lam) = self.resolve_traversal_callback(
            args,
            1,
            vec![elem_ty.clone()],
            None,
            false,
            "vec::sort_by_key",
            span,
        ) else {
            return Some(self.err_expr(span));
        };
        let key_ty = self.resolve_ty(&key_lam.body.ty);
        if key_ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        self.require_trait(&key_ty, "Ord", span, "`vec::sort_by_key`");
        let a_name = format!("__sbk_a_{}", span.start);
        let b_name = format!("__sbk_b_{}", span.start);
        let cmp_expr = self.build_cmp_expr(
            TypedExpr {
                kind: TypedExprKind::Var(a_name.clone()),
                ty: key_ty.clone(),
                span,
            },
            TypedExpr {
                kind: TypedExprKind::Var(b_name.clone()),
                ty: key_ty.clone(),
                span,
            },
            span,
        );
        let cmp_lam = TypedLambda {
            params: vec![(a_name, key_ty.clone()), (b_name, key_ty)],
            body: TypedBlock {
                stmts: vec![],
                tail: Some(Box::new(cmp_expr)),
                ty: Ty::I64,
                span,
            },
            span,
        };
        Some(TypedExpr {
            kind: TypedExprKind::VecSortByKey {
                vec: Box::new(v),
                key: Box::new(key_lam),
                cmp: Box::new(cmp_lam),
            },
            ty: Ty::Vec(Box::new(elem_ty)),
            span,
        })
    }

    #[inline(never)]
    fn try_check_vec_dedup(
        &mut self,
        name: &str,
        _type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        if !self.check_arity(name, args, 1, span) {
            return Some(self.err_expr(span));
        }
        let v_exp = match expected {
            Some(Ty::Vec(t)) => Ty::Vec(t.clone()),
            _ => Ty::Vec(Box::new(Ty::Unknown)),
        };
        let v = self.check_expr(&args[0], Some(&v_exp));
        let v_ty = self.resolve_ty(&v.ty);
        let Ty::Vec(elem) = v_ty else {
            return Some(err(
                self,
                format!(
                    "`vec::dedup` expects `Vec[T]`, found `{}`",
                    self.ty_str(&v.ty)
                ),
            ));
        };
        let elem_ty = self.resolve_ty(&elem);
        if elem_ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        self.require_trait(&elem_ty, "Eq", span, "`vec::dedup`");
        let a_name = format!("__dedup_a_{}", span.start);
        let b_name = format!("__dedup_b_{}", span.start);
        let eq_expr = self.build_eq_expr(
            TypedExpr {
                kind: TypedExprKind::Var(a_name.clone()),
                ty: elem_ty.clone(),
                span,
            },
            TypedExpr {
                kind: TypedExprKind::Var(b_name.clone()),
                ty: elem_ty.clone(),
                span,
            },
            span,
        );
        let eq_lam = TypedLambda {
            params: vec![(a_name, elem_ty.clone()), (b_name, elem_ty.clone())],
            body: TypedBlock {
                stmts: vec![],
                tail: Some(Box::new(eq_expr)),
                ty: Ty::Bool,
                span,
            },
            span,
        };
        Some(TypedExpr {
            kind: TypedExprKind::VecDedup {
                vec: Box::new(v),
                eq: Box::new(eq_lam),
            },
            ty: Ty::Vec(Box::new(elem_ty)),
            span,
        })
    }

    #[inline(never)]
    fn try_check_vec_binary_search(
        &mut self,
        name: &str,
        _type_args: &[TypeExpr],
        args: &[Expr],
        _expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        if !self.check_arity(name, args, 2, span) {
            return Some(self.err_expr(span));
        }
        let v_exp = Ty::Vec(Box::new(Ty::Unknown));
        let v = self.check_expr(&args[0], Some(&v_exp));
        let v_ty = self.resolve_ty(&v.ty);
        let Ty::Vec(elem) = v_ty else {
            return Some(err(
                self,
                format!(
                    "`vec::binary_search` expects `Vec[T]`, found `{}`",
                    self.ty_str(&v.ty)
                ),
            ));
        };
        let exp_target = if matches!(elem.as_ref(), Ty::Unknown | Ty::Var(_)) {
            None
        } else {
            Some(elem.as_ref())
        };
        let target = self.check_expr(&args[1], exp_target);
        self.expect_ty_match(
            &elem,
            &target.ty,
            target.span,
            "`vec::binary_search` target",
        );
        let elem_ty = self.resolve_ty(&elem);
        if elem_ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        self.require_trait(&elem_ty, "Ord", span, "`vec::binary_search`");
        let a_name = format!("__bs_a_{}", span.start);
        let b_name = format!("__bs_b_{}", span.start);
        let cmp_expr = self.build_cmp_expr(
            TypedExpr {
                kind: TypedExprKind::Var(a_name.clone()),
                ty: elem_ty.clone(),
                span,
            },
            TypedExpr {
                kind: TypedExprKind::Var(b_name.clone()),
                ty: elem_ty.clone(),
                span,
            },
            span,
        );
        let cmp_lam = TypedLambda {
            params: vec![(a_name, elem_ty.clone()), (b_name, elem_ty)],
            body: TypedBlock {
                stmts: vec![],
                tail: Some(Box::new(cmp_expr)),
                ty: Ty::I64,
                span,
            },
            span,
        };
        Some(TypedExpr {
            kind: TypedExprKind::VecBinarySearch {
                vec: Box::new(v),
                target: Box::new(target),
                cmp: Box::new(cmp_lam),
            },
            ty: Ty::Result(Box::new(Ty::Usize), Box::new(Ty::Usize)),
            span,
        })
    }

    #[inline(never)]
    fn try_check_vec_permutations(
        &mut self,
        name: &str,
        _type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        if !self.check_arity(name, args, 1, span) {
            return Some(self.err_expr(span));
        }
        let v_exp = match expected {
            Some(Ty::Vec(inner)) => match inner.as_ref() {
                Ty::Vec(t) => Ty::Vec(t.clone()),
                _ => Ty::Vec(Box::new(Ty::Unknown)),
            },
            _ => Ty::Vec(Box::new(Ty::Unknown)),
        };
        let v = self.check_expr(&args[0], Some(&v_exp));
        let v_ty = self.resolve_ty(&v.ty);
        if let Ty::Vec(elem) = v_ty {
            Some(TypedExpr {
                kind: TypedExprKind::IntrinsicCall {
                    op: IntrinsicOp::VecPermutations,
                    args: vec![v],
                },
                ty: Ty::Vec(Box::new(Ty::Vec(elem))),
                span,
            })
        } else {
            Some(err(
                self,
                format!(
                    "`vec::permutations` expects `Vec[T]`, found `{}`",
                    self.ty_str(&v.ty)
                ),
            ))
        }
    }

    #[inline(never)]
    fn try_check_vec_combinations(
        &mut self,
        name: &str,
        _type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        if !self.check_arity(name, args, 2, span) {
            return Some(self.err_expr(span));
        }
        let v_exp = match expected {
            Some(Ty::Vec(inner)) => match inner.as_ref() {
                Ty::Vec(t) => Ty::Vec(t.clone()),
                _ => Ty::Vec(Box::new(Ty::Unknown)),
            },
            _ => Ty::Vec(Box::new(Ty::Unknown)),
        };
        let v = self.check_expr(&args[0], Some(&v_exp));
        let k = self.check_expr(&args[1], Some(&Ty::Usize));
        self.expect_ty_match(&Ty::Usize, &k.ty, k.span, "`vec::combinations` k");
        let v_ty = self.resolve_ty(&v.ty);
        if let Ty::Vec(elem) = v_ty {
            Some(TypedExpr {
                kind: TypedExprKind::IntrinsicCall {
                    op: IntrinsicOp::VecCombinations,
                    args: vec![v, k],
                },
                ty: Ty::Vec(Box::new(Ty::Vec(elem))),
                span,
            })
        } else {
            Some(err(
                self,
                format!(
                    "`vec::combinations` expects `Vec[T]`, found `{}`",
                    self.ty_str(&v.ty)
                ),
            ))
        }
    }

    #[inline(never)]
    fn try_check_vec_next_permutation(
        &mut self,
        name: &str,
        _type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        if !self.check_arity(name, args, 1, span) {
            return Some(self.err_expr(span));
        }
        let v_exp = match expected {
            Some(Ty::Option(inner)) => match inner.as_ref() {
                Ty::Vec(t) => Ty::Vec(t.clone()),
                _ => Ty::Vec(Box::new(Ty::Unknown)),
            },
            _ => Ty::Vec(Box::new(Ty::Unknown)),
        };
        let v = self.check_expr(&args[0], Some(&v_exp));
        let v_ty = self.resolve_ty(&v.ty);
        let Ty::Vec(elem) = v_ty else {
            return Some(err(
                self,
                format!(
                    "`vec::next_permutation` expects `Vec[T]`, found `{}`",
                    self.ty_str(&v.ty)
                ),
            ));
        };
        let elem_ty = self.resolve_ty(&elem);
        if elem_ty == Ty::Error {
            return Some(self.err_expr(span));
        }
        self.require_trait(&elem_ty, "Ord", span, "`vec::next_permutation`");
        let a_name = format!("__np_a_{}", span.start);
        let b_name = format!("__np_b_{}", span.start);
        let cmp_expr = self.build_cmp_expr(
            TypedExpr {
                kind: TypedExprKind::Var(a_name.clone()),
                ty: elem_ty.clone(),
                span,
            },
            TypedExpr {
                kind: TypedExprKind::Var(b_name.clone()),
                ty: elem_ty.clone(),
                span,
            },
            span,
        );
        let cmp_lam = TypedLambda {
            params: vec![(a_name, elem_ty.clone()), (b_name, elem_ty.clone())],
            body: TypedBlock {
                stmts: vec![],
                tail: Some(Box::new(cmp_expr)),
                ty: Ty::I64,
                span,
            },
            span,
        };
        Some(TypedExpr {
            kind: TypedExprKind::VecNextPermutation {
                vec: Box::new(v),
                cmp: Box::new(cmp_lam),
            },
            ty: Ty::Option(Box::new(Ty::Vec(Box::new(elem_ty)))),
            span,
        })
    }

    #[inline(never)]
    fn check_map_update_intrinsic(
        &mut self,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        if !self.check_arity("map::update", args, 4, span) {
            return self.err_expr(span);
        }
        let m = self.check_expr(&args[0], expected);
        let m_ty = self.resolve_ty(&m.ty);
        if let Ty::Map(kty, vty) = m_ty {
            let was_kvar = matches!(kty.as_ref(), Ty::Var(_));
            let exp_k = if matches!(kty.as_ref(), Ty::Unknown | Ty::Var(_)) {
                None
            } else {
                Some(kty.as_ref())
            };
            let exp_v = if matches!(vty.as_ref(), Ty::Unknown | Ty::Var(_)) {
                None
            } else {
                Some(vty.as_ref())
            };
            let k = self.check_expr(&args[1], exp_k);
            let def = self.check_expr(&args[2], exp_v);
            self.expect_ty_match(&kty, &k.ty, k.span, "`map::update` key");
            self.expect_ty_match(&vty, &def.ty, def.span, "`map::update` default value");
            let rk = self.resolve_ty(&kty);
            let rv = self.resolve_ty(&vty);
            if was_kvar && !matches!(rk, Ty::Var(_)) {
                self.require_trait(&rk, "Eq", span, "`Map` key");
                self.require_trait(&rk, "Hash", span, "`Map` key");
            }
            self.ensure_float_map_trait_impls(&rk, span);
            let Some(body) = self.resolve_traversal_callback(
                args,
                3,
                vec![rv.clone()],
                Some(&rv),
                false,
                "map::update",
                span,
            ) else {
                return self.err_expr(span);
            };
            self.expect_ty_match(
                &rv,
                &body.body.ty,
                body.body.span,
                "`map::update` callback return value",
            );
            TypedExpr {
                kind: TypedExprKind::MapUpdate {
                    map: Box::new(m),
                    key: Box::new(k),
                    default: Box::new(def),
                    body: Box::new(body),
                },
                ty: Ty::Map(Box::new(rk), Box::new(rv)),
                span,
            }
        } else {
            self.diagnostics.push(self.diag(
                E0202_TYPE_MISMATCH,
                format!(
                    "`map::update` expects `Map[K, V]`, found `{}`",
                    self.ty_str(&m.ty)
                ),
                span,
            ));
            self.err_expr(span)
        }
    }

    #[inline(never)]
    fn check_set_algebra_intrinsic(
        &mut self,
        name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        if !self.check_arity(name, args, 2, span) {
            return self.err_expr(span);
        }
        let a = self.check_expr(&args[0], expected);
        let a_ty = self.resolve_ty(&a.ty);
        if let Ty::Set(elem_a) = a_ty {
            let exp_b = Ty::Set(elem_a.clone());
            let b = self.check_expr(&args[1], Some(&exp_b));
            let b_ty = self.resolve_ty(&b.ty);
            if let Ty::Set(elem_b) = b_ty {
                self.expect_ty_match(&elem_a, &elem_b, b.span, name);
                let re = self.resolve_ty(&elem_a);
                if !matches!(re, Ty::Var(_) | Ty::Error | Ty::Unknown) {
                    self.require_trait(&re, "Eq", span, "`Set` element");
                    self.require_trait(&re, "Hash", span, "`Set` element");
                    self.ensure_float_map_trait_impls(&re, span);
                }
                let op = match name {
                    "set::union" => IntrinsicOp::SetUnion,
                    "set::intersection" => IntrinsicOp::SetIntersection,
                    _ => IntrinsicOp::SetDifference,
                };
                TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op,
                        args: vec![a, b],
                    },
                    ty: Ty::Set(Box::new(re)),
                    span,
                }
            } else {
                self.diagnostics.push(self.diag(
                    E0202_TYPE_MISMATCH,
                    format!(
                        "`{name}` second argument expects `Set[T]`, found `{}`",
                        self.ty_str(&b.ty)
                    ),
                    b.span,
                ));
                self.err_expr(span)
            }
        } else {
            self.diagnostics.push(self.diag(
                E0202_TYPE_MISMATCH,
                format!("`{name}` expects `Set[T]`, found `{}`", self.ty_str(&a.ty)),
                a.span,
            ));
            self.err_expr(span)
        }
    }

    #[inline(never)]
    fn try_check_math_intrinsic(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<TypedExpr> {
        let bare = if let Some(rest) = name.strip_prefix("std::math::") {
            if !self.is_std_mod_for_direct_call("std::math") {
                return None;
            }
            rest
        } else if let Some(rest) = name.strip_prefix("math::") {
            let mod_imported_math = self
                .current_checking_module
                .as_deref()
                .and_then(|cm| self.module_imports.get(cm))
                .is_some_and(|s| s.imported_modules.contains("std::math"));
            if !self.math_loaded
                && !mod_imported_math
                && self.current_checking_module.as_deref() != Some("std::math")
            {
                return None;
            }
            rest
        } else if !name.contains('.')
            && (self.math_imported.contains(name)
                || self.current_checking_module.as_deref() == Some("std::math")
                || self
                    .current_checking_module
                    .as_deref()
                    .and_then(|cm| self.module_imports.get(cm))
                    .is_some_and(|s| {
                        s.imported_symbols.get(name).map(String::as_str) == Some("std::math")
                    }))
        {
            name
        } else {
            return None;
        };

        match bare {
            "popcount" | "leading_zeros" | "trailing_zeros" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let op = match bare {
                    "popcount" => IntrinsicOp::BitPopcount,
                    "leading_zeros" => IntrinsicOp::BitLeadingZeros,
                    _ => IntrinsicOp::BitTrailingZeros,
                };
                let x = self.check_expr(&args[0], None);
                let arg_ty = self.resolve_ty(&x.ty);
                match arg_ty {
                    Ty::U32 | Ty::U64 | Ty::Usize => Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall { op, args: vec![x] },
                        ty: Ty::U32,
                        span,
                    }),
                    Ty::Error => Some(self.err_expr(span)),
                    other => {
                        self.diagnostics.push(
                            self.diag(
                                E0202_TYPE_MISMATCH,
                                format!(
                                    "`{name}` expects `u32`, `u64`, or `usize`, found `{}`",
                                    self.ty_str(&other)
                                ),
                                x.span,
                            )
                            .with_expected("u32 | u64 | usize")
                            .with_actual(self.ty_str(&other)),
                        );
                        Some(self.err_expr(span))
                    }
                }
            }
            "sqrt" | "cbrt" | "floor" | "ceil" | "round" | "abs" | "ln" | "log2" | "log10"
            | "exp" | "sin" | "cos" | "tan" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let x = self.check_expr(&args[0], Some(&Ty::F64));
                self.expect_ty_match(&Ty::F64, &x.ty, x.span, name);
                let op = match bare {
                    "sqrt" => IntrinsicOp::MathSqrt,
                    "cbrt" => IntrinsicOp::MathCbrt,
                    "floor" => IntrinsicOp::MathFloor,
                    "ceil" => IntrinsicOp::MathCeil,
                    "round" => IntrinsicOp::MathRound,
                    "abs" => IntrinsicOp::MathAbs,
                    "ln" => IntrinsicOp::MathLn,
                    "log2" => IntrinsicOp::MathLog2,
                    "log10" => IntrinsicOp::MathLog10,
                    "exp" => IntrinsicOp::MathExp,
                    "sin" => IntrinsicOp::MathSin,
                    "cos" => IntrinsicOp::MathCos,
                    _ => IntrinsicOp::MathTan,
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall { op, args: vec![x] },
                    ty: Ty::F64,
                    span,
                })
            }
            "hypot" | "atan2" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], Some(&Ty::F64));
                let b = self.check_expr(&args[1], Some(&Ty::F64));
                self.expect_ty_match(&Ty::F64, &a.ty, a.span, name);
                self.expect_ty_match(&Ty::F64, &b.ty, b.span, name);
                let op = if bare == "hypot" {
                    IntrinsicOp::MathHypot
                } else {
                    IntrinsicOp::MathAtan2
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op,
                        args: vec![a, b],
                    },
                    ty: Ty::F64,
                    span,
                })
            }
            _ => None,
        }
    }

    fn lookup_parse_error_ty(&self) -> Ty {
        match self.type_names.get("ParseError") {
            Some(TypeSymbol::Enum(eid)) => Ty::Enum(*eid),
            _ => Ty::Error,
        }
    }

    #[inline(never)]
    fn try_check_sys_intrinsic(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<TypedExpr> {
        match name {
            "Sys::__args" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                self.require_effect("Sys", "Sys::args", span);
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SysArgs,
                        args: Vec::new(),
                    },
                    ty: Ty::Vec(Box::new(Ty::String)),
                    span,
                })
            }
            "Sys::__env" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                self.require_effect("Sys", "Sys::env", span);
                let k = self.check_expr(&args[0], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &k.ty, k.span, "key argument to `Sys::env`");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SysEnv,
                        args: vec![k],
                    },
                    ty: Ty::Option(Box::new(Ty::String)),
                    span,
                })
            }
            "Sys::__exit" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                self.require_effect("Sys", "Sys::exit", span);
                let code = self.check_expr(&args[0], Some(&Ty::I32));
                self.expect_ty_match(
                    &Ty::I32,
                    &code.ty,
                    code.span,
                    "exit code argument to `Sys::exit`",
                );
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SysExit,
                        args: vec![code],
                    },
                    ty: Ty::Never,
                    span,
                })
            }
            "Sys::__cwd" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                self.require_effect("Sys", "Sys::cwd", span);
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SysCwd,
                        args: Vec::new(),
                    },
                    ty: Ty::Result(
                        Box::new(Ty::String),
                        Box::new(Ty::Tuple(vec![Ty::I32, Ty::String])),
                    ),
                    span,
                })
            }
            "Sys::__os" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SysOs,
                        args: Vec::new(),
                    },
                    ty: Ty::String,
                    span,
                })
            }
            "Sys::__arch" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SysArch,
                        args: Vec::new(),
                    },
                    ty: Ty::String,
                    span,
                })
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_string_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let bare = if let Some(rest) = name
            .strip_prefix("std::string::")
            .or_else(|| name.strip_prefix("string::"))
        {
            rest
        } else if !name.contains('.')
            && (self.string_imported.contains(name)
                || self.current_checking_module.as_deref() == Some("std::string")
                || self
                    .current_checking_module
                    .as_deref()
                    .and_then(|cm| self.module_imports.get(cm))
                    .is_some_and(|s| {
                        s.imported_symbols.get(name).map(String::as_str) == Some("std::string")
                    }))
        {
            name
        } else {
            return None;
        };

        match bare {
            "len" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &s.ty, s.span, "`String::len` argument");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringLen,
                        args: vec![s],
                    },
                    ty: Ty::Usize,
                    span,
                })
            }
            "concat" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], Some(&Ty::String));
                let b = self.check_expr(&args[1], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &a.ty, a.span, "`String::concat` arg 1");
                self.expect_ty_match(&Ty::String, &b.ty, b.span, "`String::concat` arg 2");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringConcat,
                        args: vec![a, b],
                    },
                    ty: Ty::String,
                    span,
                })
            }
            "eq" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], Some(&Ty::String));
                let b = self.check_expr(&args[1], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &a.ty, a.span, "`String::eq` arg 1");
                self.expect_ty_match(&Ty::String, &b.ty, b.span, "`String::eq` arg 2");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringEq,
                        args: vec![a, b],
                    },
                    ty: Ty::Bool,
                    span,
                })
            }
            "with_capacity" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let cap = self.check_expr(&args[0], Some(&Ty::Usize));
                self.expect_ty_match(
                    &Ty::Usize,
                    &cap.ty,
                    cap.span,
                    "`String::with_capacity` capacity",
                );
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringWithCapacity,
                        args: vec![cap],
                    },
                    ty: Ty::String,
                    span,
                })
            }
            "append" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], Some(&Ty::String));
                let other = self.check_expr(&args[1], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &s.ty, s.span, "`String::append` target");
                self.expect_ty_match(
                    &Ty::String,
                    &other.ty,
                    other.span,
                    "`String::append` suffix",
                );
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringAppend,
                        args: vec![s, other],
                    },
                    ty: Ty::String,
                    span,
                })
            }
            "push_char" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], Some(&Ty::String));
                let ch = self.check_expr(&args[1], Some(&Ty::Char));
                self.expect_ty_match(&Ty::String, &s.ty, s.span, "`String::push_char` target");
                self.expect_ty_match(&Ty::Char, &ch.ty, ch.span, "`String::push_char` char");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringPushChar,
                        args: vec![s, ch],
                    },
                    ty: Ty::String,
                    span,
                })
            }
            "bytes" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &s.ty, s.span, "`String::bytes` argument");
                let trav = TypedExpr {
                    kind: TypedExprKind::Traversal(TypedTraversal::StringBytes {
                        source: Box::new(s),
                    }),
                    ty: Ty::Vec(Box::new(Ty::U8)),
                    span,
                };
                Some(self.wrap_collected_for_expected(trav, &Ty::U8, expected, span))
            }
            "chars" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &s.ty, s.span, "`String::chars` argument");
                let trav = TypedExpr {
                    kind: TypedExprKind::Traversal(TypedTraversal::StringChars {
                        source: Box::new(s),
                    }),
                    ty: Ty::Vec(Box::new(Ty::Char)),
                    span,
                };
                Some(self.wrap_collected_for_expected(trav, &Ty::Char, expected, span))
            }
            "from_bytes" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let bs_exp = Ty::Vec(Box::new(Ty::U8));
                let bs = self.check_expr(&args[0], Some(&bs_exp));
                self.expect_ty_match(&bs_exp, &bs.ty, bs.span, "`String::from_bytes` argument");
                let err_ty = self.lookup_parse_error_ty();
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringFromBytes,
                        args: vec![bs],
                    },
                    ty: Ty::Result(Box::new(Ty::String), Box::new(err_ty)),
                    span,
                })
            }
            "from_chars" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let cs_exp = Ty::Vec(Box::new(Ty::Char));
                let cs = self.check_expr(&args[0], Some(&cs_exp));
                self.expect_ty_match(&cs_exp, &cs.ty, cs.span, "`String::from_chars` argument");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringFromChars,
                        args: vec![cs],
                    },
                    ty: Ty::String,
                    span,
                })
            }
            "contains" | "starts_with" | "ends_with" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], Some(&Ty::String));
                let pat = self.check_expr(&args[1], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &s.ty, s.span, &format!("`{name}` arg 1"));
                self.expect_ty_match(&Ty::String, &pat.ty, pat.span, &format!("`{name}` arg 2"));
                let op = match bare {
                    "contains" => IntrinsicOp::StringContains,
                    "starts_with" => IntrinsicOp::StringStartsWith,
                    _ => IntrinsicOp::StringEndsWith,
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op,
                        args: vec![s, pat],
                    },
                    ty: Ty::Bool,
                    span,
                })
            }
            "replace" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], Some(&Ty::String));
                let from = self.check_expr(&args[1], Some(&Ty::String));
                let to = self.check_expr(&args[2], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &s.ty, s.span, "`String::replace` source");
                self.expect_ty_match(
                    &Ty::String,
                    &from.ty,
                    from.span,
                    "`String::replace` pattern",
                );
                self.expect_ty_match(
                    &Ty::String,
                    &to.ty,
                    to.span,
                    "`String::replace` replacement",
                );
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringReplace,
                        args: vec![s, from, to],
                    },
                    ty: Ty::String,
                    span,
                })
            }
            "split_once" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], Some(&Ty::String));
                let sep = self.check_expr(&args[1], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &s.ty, s.span, "`String::split_once` source");
                self.expect_ty_match(
                    &Ty::String,
                    &sep.ty,
                    sep.span,
                    "`String::split_once` separator",
                );
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::StringSplitOnce,
                        args: vec![s, sep],
                    },
                    ty: Ty::Option(Box::new(Ty::Tuple(vec![Ty::String, Ty::String]))),
                    span,
                })
            }
            "strip_prefix" | "strip_suffix" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], Some(&Ty::String));
                let fix = self.check_expr(&args[1], Some(&Ty::String));
                self.expect_ty_match(
                    &Ty::String,
                    &s.ty,
                    s.span,
                    &format!("`String.{bare}` source"),
                );
                self.expect_ty_match(
                    &Ty::String,
                    &fix.ty,
                    fix.span,
                    &format!("`String.{bare}` pattern"),
                );
                let op = if bare == "strip_prefix" {
                    IntrinsicOp::StringStripPrefix
                } else {
                    IntrinsicOp::StringStripSuffix
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op,
                        args: vec![s, fix],
                    },
                    ty: Ty::Option(Box::new(Ty::String)),
                    span,
                })
            }
            "parse" | "parse_radix" => {
                self.try_check_string_parse_intrinsic(name, bare, type_args, args, expected, span)
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_string_parse_intrinsic(
        &mut self,
        name: &str,
        bare: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let is_radix = bare == "parse_radix";
        let expected_arity = if is_radix { 2 } else { 1 };
        if !self.check_arity(name, args, expected_arity, span) {
            return Some(self.err_expr(span));
        }
        let s = self.check_expr(&args[0], Some(&Ty::String));
        self.expect_ty_match(&Ty::String, &s.ty, s.span, &format!("`{name}` input"));
        let mut call_args = vec![s];
        if is_radix {
            let r = self.check_expr(&args[1], Some(&Ty::U32));
            self.expect_ty_match(&Ty::U32, &r.ty, r.span, "`String::parse_radix` radix");
            call_args.push(r);
        }
        let target_ty = if type_args.len() == 1 {
            self.resolve_type_expr(&type_args[0])
        } else if type_args.is_empty() {
            match expected {
                Some(Ty::Result(ok, _)) => self.resolve_ty(ok),
                _ => Ty::Unknown,
            }
        } else {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "`{name}` expects 1 type argument, found {}",
                        type_args.len()
                    ),
                    span,
                )
                .with_expected("1")
                .with_actual(type_args.len().to_string()),
            );
            return Some(self.err_expr(span));
        };
        let target_ty = self.resolve_ty(&target_ty);
        let trait_name = if is_radix { "ParseRadix" } else { "Parse" };
        if matches!(target_ty, Ty::Unknown | Ty::Var(_)) {
            self.diagnostics.push(
        self
          .diag(
            E0202_TYPE_MISMATCH,
            format!(
              "cannot infer target type `T` for `{name}`; specify an explicit type argument implementing `{trait_name}`"
            ),
            span,
          )
          .with_expected(format!("explicit type argument `[T: {trait_name}]`"))
          .with_actual("inferred `_`")
          .with_hint(if is_radix {
            "Specify the target type, e.g. `string::parse_radix[u32](s, 16u32)` or `s.parse_radix[u32](16u32)`."
          } else {
            "Specify the target type, e.g. `string::parse[i64](s)` or `s.parse[i64]()`."
          }),
      );
            return Some(self.err_expr(span));
        }
        if target_ty != Ty::Error && !self.satisfies_trait(&target_ty, trait_name) {
            let ty_s = self.ty_str(&target_ty);
            self.diagnostics.push(
        self
          .diag(
            E0202_TYPE_MISMATCH,
            format!("type `{ty_s}` does not implement closed trait `{trait_name}` required by `{name}`"),
            span,
          )
          .with_expected(format!("type implementing `{trait_name}`"))
          .with_actual(ty_s)
          .with_hint(if is_radix {
            "`ParseRadix` is implemented only for `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, and `BigInt`."
          } else {
            "`Parse` is implemented only for `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, `bool`, and `BigInt`."
          }),
      );
            return Some(self.err_expr(span));
        }
        if matches!(target_ty, Ty::Struct(_) | Ty::Enum(_))
            && self.satisfies_trait(&target_ty, trait_name)
        {
            return self.build_parse_impl_call(is_radix, &target_ty, call_args, span);
        }
        let err_ty = self.lookup_parse_error_ty();
        let op = if is_radix {
            IntrinsicOp::StringParseRadix
        } else {
            IntrinsicOp::StringParse
        };
        Some(TypedExpr {
            kind: TypedExprKind::IntrinsicCall {
                op,
                args: call_args,
            },
            ty: Ty::Result(Box::new(target_ty), Box::new(err_ty)),
            span,
        })
    }

    /// Dispatches `bigint::*` intrinsics (`from_i64`, `from_u64`, `to_i64`, `to_u64`,
    /// `to_f64`, `add`, `sub`, `mul`, `div`, `rem`, `neg`, `abs`, `pow`, `gcd`, `mod_pow`,
    /// `bit_len`, `signum`, `is_zero`).
    #[inline(never)]
    fn try_check_bigint_intrinsic(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<TypedExpr> {
        let bare = if let Some(rest) = name.strip_prefix("bigint::") {
            rest
        } else if !name.contains('.')
            && (self.bigint_imported.contains(name)
                || self.current_checking_module.as_deref() == Some("bigint")
                || self
                    .current_checking_module
                    .as_deref()
                    .and_then(|cm| self.module_imports.get(cm))
                    .is_some_and(|s| {
                        s.imported_symbols.get(name).map(String::as_str) == Some("bigint")
                    }))
        {
            name
        } else {
            return None;
        };

        match bare {
            "from_i64" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let n = self.check_expr(&args[0], Some(&Ty::I64));
                self.expect_ty_match(&Ty::I64, &n.ty, n.span, "`BigInt::from_i64` argument");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::BigIntFromI64,
                        args: vec![n],
                    },
                    ty: Ty::BigInt,
                    span,
                })
            }
            "from_u64" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let n = self.check_expr(&args[0], Some(&Ty::U64));
                self.expect_ty_match(&Ty::U64, &n.ty, n.span, "`BigInt::from_u64` argument");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::BigIntFromU64,
                        args: vec![n],
                    },
                    ty: Ty::BigInt,
                    span,
                })
            }
            "to_i64" | "to_u64" | "to_f64" | "neg" | "abs" | "bit_len" | "signum" | "is_zero" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], Some(&Ty::BigInt));
                self.expect_ty_match(&Ty::BigInt, &a.ty, a.span, &format!("`{name}` argument"));
                let (op, ret_ty) = match bare {
                    "to_i64" => (IntrinsicOp::BigIntToI64, Ty::Option(Box::new(Ty::I64))),
                    "to_u64" => (IntrinsicOp::BigIntToU64, Ty::Option(Box::new(Ty::U64))),
                    "to_f64" => (IntrinsicOp::BigIntToF64, Ty::F64),
                    "neg" => (IntrinsicOp::BigIntNeg, Ty::BigInt),
                    "abs" => (IntrinsicOp::BigIntAbs, Ty::BigInt),
                    "bit_len" => (IntrinsicOp::BigIntBitLen, Ty::U64),
                    "signum" => (IntrinsicOp::BigIntSignum, Ty::I32),
                    "is_zero" => (IntrinsicOp::BigIntIsZero, Ty::Bool),
                    _ => unreachable!(),
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall { op, args: vec![a] },
                    ty: ret_ty,
                    span,
                })
            }
            "add" | "sub" | "mul" | "div" | "rem" | "gcd" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], Some(&Ty::BigInt));
                let b = self.check_expr(&args[1], Some(&Ty::BigInt));
                self.expect_ty_match(&Ty::BigInt, &a.ty, a.span, &format!("`{name}` arg 1"));
                self.expect_ty_match(&Ty::BigInt, &b.ty, b.span, &format!("`{name}` arg 2"));
                let op = match bare {
                    "add" => IntrinsicOp::BigIntAdd,
                    "sub" => IntrinsicOp::BigIntSub,
                    "mul" => IntrinsicOp::BigIntMul,
                    "div" => IntrinsicOp::BigIntDiv,
                    "rem" => IntrinsicOp::BigIntRem,
                    "gcd" => IntrinsicOp::BigIntGcd,
                    _ => unreachable!(),
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op,
                        args: vec![a, b],
                    },
                    ty: Ty::BigInt,
                    span,
                })
            }
            "pow" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let base = self.check_expr(&args[0], Some(&Ty::BigInt));
                let exp = self.check_expr(&args[1], Some(&Ty::U32));
                self.expect_ty_match(&Ty::BigInt, &base.ty, base.span, "`BigInt::pow` base");
                self.expect_ty_match(&Ty::U32, &exp.ty, exp.span, "`BigInt::pow` exponent");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::BigIntPow,
                        args: vec![base, exp],
                    },
                    ty: Ty::BigInt,
                    span,
                })
            }
            "mod_pow" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let base = self.check_expr(&args[0], Some(&Ty::BigInt));
                let exp = self.check_expr(&args[1], Some(&Ty::BigInt));
                let modulus = self.check_expr(&args[2], Some(&Ty::BigInt));
                self.expect_ty_match(&Ty::BigInt, &base.ty, base.span, "`BigInt::mod_pow` base");
                self.expect_ty_match(&Ty::BigInt, &exp.ty, exp.span, "`BigInt::mod_pow` exponent");
                self.expect_ty_match(
                    &Ty::BigInt,
                    &modulus.ty,
                    modulus.span,
                    "`BigInt::mod_pow` modulus",
                );
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::BigIntModPow,
                        args: vec![base, exp, modulus],
                    },
                    ty: Ty::BigInt,
                    span,
                })
            }
            _ => None,
        }
    }

    fn lookup_regex_struct_ty(&self, name: &str) -> Ty {
        if let Some(TypeSymbol::Struct(sid)) = self.type_names.get(name) {
            return Ty::Struct(*sid);
        }
        if let Some((idx, _)) = self
            .structs
            .iter()
            .enumerate()
            .find(|(_, s)| s.name == name)
        {
            return Ty::Struct(TypeId(idx));
        }
        Ty::Error
    }

    #[inline(never)]
    fn try_check_regex_intrinsic(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<TypedExpr> {
        let bare = if let Some(rest) = name.strip_prefix("regex::") {
            rest
        } else if !name.contains('.')
            && (self.regex_imported.contains(name)
                || self.current_checking_module.as_deref() == Some("regex")
                || self
                    .current_checking_module
                    .as_deref()
                    .and_then(|cm| self.module_imports.get(cm))
                    .is_some_and(|s| {
                        s.imported_symbols.get(name).map(String::as_str) == Some("regex")
                    }))
        {
            name
        } else {
            return None;
        };

        match bare {
            "compile" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let p = self.check_expr(&args[0], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &p.ty, p.span, "`regex::compile` pattern");
                let err_ty = self.lookup_regex_struct_ty("RegexError");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::RegexCompile,
                        args: vec![p],
                    },
                    ty: Ty::Result(Box::new(Ty::Regex), Box::new(err_ty)),
                    span,
                })
            }
            "escape" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let t = self.check_expr(&args[0], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &t.ty, t.span, "`regex::escape` text");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::RegexEscape,
                        args: vec![t],
                    },
                    ty: Ty::String,
                    span,
                })
            }
            "is_match" | "find" | "find_all" | "captures" | "captures_all" | "split" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let re = self.check_expr(&args[0], Some(&Ty::Regex));
                let text = self.check_expr(&args[1], Some(&Ty::String));
                self.expect_ty_match(&Ty::Regex, &re.ty, re.span, &format!("`{name}` regex"));
                self.expect_ty_match(&Ty::String, &text.ty, text.span, &format!("`{name}` text"));
                let (op, ret_ty) = match bare {
                    "is_match" => (IntrinsicOp::RegexIsMatch, Ty::Bool),
                    "find" => {
                        let mt = self.lookup_regex_struct_ty("Match");
                        (IntrinsicOp::RegexFind, Ty::Option(Box::new(mt)))
                    }
                    "find_all" => {
                        let mt = self.lookup_regex_struct_ty("Match");
                        (IntrinsicOp::RegexFindAll, Ty::Vec(Box::new(mt)))
                    }
                    "captures" => (
                        IntrinsicOp::RegexCaptures,
                        Ty::Option(Box::new(Ty::Vec(Box::new(Ty::Option(Box::new(
                            Ty::String,
                        )))))),
                    ),
                    "captures_all" => (
                        IntrinsicOp::RegexCapturesAll,
                        Ty::Vec(Box::new(Ty::Vec(Box::new(Ty::Option(Box::new(
                            Ty::String,
                        )))))),
                    ),
                    "split" => (IntrinsicOp::RegexSplit, Ty::Vec(Box::new(Ty::String))),
                    _ => unreachable!(),
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op,
                        args: vec![re, text],
                    },
                    ty: ret_ty,
                    span,
                })
            }
            "replace" | "replace_all" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let re = self.check_expr(&args[0], Some(&Ty::Regex));
                let text = self.check_expr(&args[1], Some(&Ty::String));
                let rep = self.check_expr(&args[2], Some(&Ty::String));
                self.expect_ty_match(&Ty::Regex, &re.ty, re.span, &format!("`{name}` regex"));
                self.expect_ty_match(&Ty::String, &text.ty, text.span, &format!("`{name}` text"));
                self.expect_ty_match(
                    &Ty::String,
                    &rep.ty,
                    rep.span,
                    &format!("`{name}` replacement"),
                );
                let op = if bare == "replace" {
                    IntrinsicOp::RegexReplace
                } else {
                    IntrinsicOp::RegexReplaceAll
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op,
                        args: vec![re, text, rep],
                    },
                    ty: Ty::String,
                    span,
                })
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_hob_intrinsic(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<TypedExpr> {
        let bare = if let Some(rest) = name.strip_prefix("hob::") {
            rest
        } else if !name.contains('.')
            && (self.hob_imported.contains(name)
                || self.current_checking_module.as_deref() == Some("hob")
                || self
                    .current_checking_module
                    .as_deref()
                    .and_then(|cm| self.module_imports.get(cm))
                    .is_some_and(|s| {
                        s.imported_symbols.get(name).map(String::as_str) == Some("hob")
                    }))
        {
            name
        } else {
            return None;
        };

        let vec_u8 = Ty::Vec(Box::new(Ty::U8));
        match bare {
            "_backend_create" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let cfg = self.check_expr(&args[0], Some(&vec_u8));
                self.expect_ty_match(&vec_u8, &cfg.ty, cfg.span, &format!("`{name}` cfg"));
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::HobCreate,
                        args: vec![cfg],
                    },
                    ty: Ty::Result(Box::new(Ty::HobHandle), Box::new(Ty::String)),
                    span,
                })
            }
            "_backend_destroy" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let h = self.check_expr(&args[0], Some(&Ty::HobHandle));
                self.expect_ty_match(&Ty::HobHandle, &h.ty, h.span, &format!("`{name}` h"));
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::HobDestroy,
                        args: vec![h],
                    },
                    ty: Ty::Unit,
                    span,
                })
            }
            "_backend_poll_event" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let h = self.check_expr(&args[0], Some(&Ty::HobHandle));
                self.expect_ty_match(&Ty::HobHandle, &h.ty, h.span, &format!("`{name}` h"));
                let timeout = self.check_expr(&args[1], Some(&Ty::I64));
                self.expect_ty_match(&Ty::I64, &timeout.ty, timeout.span, &format!("`{name}` timeout_ms"));
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::HobPollEvent,
                        args: vec![h, timeout],
                    },
                    ty: Ty::Result(Box::new(vec_u8), Box::new(Ty::String)),
                    span,
                })
            }
            "_backend_submit_frame" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let h = self.check_expr(&args[0], Some(&Ty::HobHandle));
                self.expect_ty_match(&Ty::HobHandle, &h.ty, h.span, &format!("`{name}` h"));
                let frame = self.check_expr(&args[1], Some(&vec_u8));
                self.expect_ty_match(&vec_u8, &frame.ty, frame.span, &format!("`{name}` frame"));
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::HobSubmitFrame,
                        args: vec![h, frame],
                    },
                    ty: Ty::Result(Box::new(Ty::Unit), Box::new(Ty::String)),
                    span,
                })
            }
            "_backend_measure_text" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let h = self.check_expr(&args[0], Some(&Ty::HobHandle));
                self.expect_ty_match(&Ty::HobHandle, &h.ty, h.span, &format!("`{name}` h"));
                let text = self.check_expr(&args[1], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &text.ty, text.span, &format!("`{name}` text"));
                let font_size = self.check_expr(&args[2], Some(&Ty::F64));
                self.expect_ty_match(&Ty::F64, &font_size.ty, font_size.span, &format!("`{name}` font_size"));
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::HobMeasureText,
                        args: vec![h, text, font_size],
                    },
                    ty: Ty::Result(Box::new(vec_u8), Box::new(Ty::String)),
                    span,
                })
            }
            "_backend_wake" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let h = self.check_expr(&args[0], Some(&Ty::HobHandle));
                self.expect_ty_match(&Ty::HobHandle, &h.ty, h.span, &format!("`{name}` h"));
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::HobWake,
                        args: vec![h],
                    },
                    ty: Ty::Result(Box::new(Ty::Unit), Box::new(Ty::String)),
                    span,
                })
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_sqlite_intrinsic(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<TypedExpr> {
        let bare = if let Some(rest) = name.strip_prefix("sqlite::") {
            rest
        } else if !name.contains('.')
            && (self.sqlite_imported.contains(name)
                || self.current_checking_module.as_deref() == Some("sqlite")
                || self
                    .current_checking_module
                    .as_deref()
                    .and_then(|cm| self.module_imports.get(cm))
                    .is_some_and(|s| {
                        s.imported_symbols.get(name).map(String::as_str) == Some("sqlite")
                    }))
        {
            name
        } else {
            return None;
        };

        match bare {
            "open_in_memory" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SqliteOpenInMemory,
                        args: Vec::new(),
                    },
                    ty: Ty::Result(Box::new(Ty::SqliteDb), Box::new(Ty::String)),
                    span,
                })
            }
            "open" | "open_cached" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let p = self.check_expr(&args[0], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &p.ty, p.span, &format!("`{name}` path"));
                let op = if bare == "open_cached" {
                    IntrinsicOp::SqliteOpenCached
                } else {
                    IntrinsicOp::SqliteOpen
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall { op, args: vec![p] },
                    ty: Ty::Result(Box::new(Ty::SqliteDb), Box::new(Ty::String)),
                    span,
                })
            }
            "execute" | "query" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let db = self.check_expr(&args[0], Some(&Ty::SqliteDb));
                self.expect_ty_match(&Ty::SqliteDb, &db.ty, db.span, &format!("`{name}` db"));
                let sql = self.check_expr(&args[1], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &sql.ty, sql.span, &format!("`{name}` sql"));
                let vec_str = Ty::Vec(Box::new(Ty::String));
                let params = self.check_expr(&args[2], Some(&vec_str));
                self.expect_ty_match(&vec_str, &params.ty, params.span, &format!("`{name}` params"));
                let (op, ok_ty) = if bare == "execute" {
                    (IntrinsicOp::SqliteExecute, Ty::I64)
                } else {
                    (IntrinsicOp::SqliteQuery, Ty::Vec(Box::new(vec_str)))
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op,
                        args: vec![db, sql, params],
                    },
                    ty: Ty::Result(Box::new(ok_ty), Box::new(Ty::String)),
                    span,
                })
            }
            "begin" | "commit" | "rollback" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let db = self.check_expr(&args[0], Some(&Ty::SqliteDb));
                self.expect_ty_match(&Ty::SqliteDb, &db.ty, db.span, &format!("`{name}` db"));
                let op = match bare {
                    "begin" => IntrinsicOp::SqliteBegin,
                    "commit" => IntrinsicOp::SqliteCommit,
                    _ => IntrinsicOp::SqliteRollback,
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall { op, args: vec![db] },
                    ty: Ty::Result(Box::new(Ty::Unit), Box::new(Ty::String)),
                    span,
                })
            }
            "close" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let db = self.check_expr(&args[0], Some(&Ty::SqliteDb));
                self.expect_ty_match(&Ty::SqliteDb, &db.ty, db.span, "`sqlite::close` db");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SqliteClose,
                        args: vec![db],
                    },
                    ty: Ty::Unit,
                    span,
                })
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_postgres_intrinsic(
        &mut self,
        name: &str,
        args: &[Expr],
        span: Span,
    ) -> Option<TypedExpr> {
        let bare = if let Some(rest) = name.strip_prefix("postgres::") {
            rest
        } else if !name.contains('.')
            && (self.postgres_imported.contains(name)
                || self.current_checking_module.as_deref() == Some("postgres")
                || self
                    .current_checking_module
                    .as_deref()
                    .and_then(|cm| self.module_imports.get(cm))
                    .is_some_and(|s| {
                        s.imported_symbols.get(name).map(String::as_str) == Some("postgres")
                    }))
        {
            name
        } else {
            return None;
        };

        match bare {
            "connect" | "connect_cached" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let dsn = self.check_expr(&args[0], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &dsn.ty, dsn.span, &format!("`{name}` dsn"));
                let op = if bare == "connect_cached" {
                    IntrinsicOp::PgConnectCached
                } else {
                    IntrinsicOp::PgConnect
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op,
                        args: vec![dsn],
                    },
                    ty: Ty::Result(Box::new(Ty::PgClient), Box::new(Ty::String)),
                    span,
                })
            }
            "execute" | "query" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let db = self.check_expr(&args[0], Some(&Ty::PgClient));
                self.expect_ty_match(&Ty::PgClient, &db.ty, db.span, &format!("`{name}` db"));
                let sql = self.check_expr(&args[1], Some(&Ty::String));
                self.expect_ty_match(&Ty::String, &sql.ty, sql.span, &format!("`{name}` sql"));
                let vec_str = Ty::Vec(Box::new(Ty::String));
                let params = self.check_expr(&args[2], Some(&vec_str));
                self.expect_ty_match(&vec_str, &params.ty, params.span, &format!("`{name}` params"));
                let (op, ok_ty) = if bare == "execute" {
                    (IntrinsicOp::PgExecute, Ty::I64)
                } else {
                    (IntrinsicOp::PgQuery, Ty::Vec(Box::new(vec_str)))
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op,
                        args: vec![db, sql, params],
                    },
                    ty: Ty::Result(Box::new(ok_ty), Box::new(Ty::String)),
                    span,
                })
            }
            "begin" | "commit" | "rollback" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let db = self.check_expr(&args[0], Some(&Ty::PgClient));
                self.expect_ty_match(&Ty::PgClient, &db.ty, db.span, &format!("`{name}` db"));
                let op = match bare {
                    "begin" => IntrinsicOp::PgBegin,
                    "commit" => IntrinsicOp::PgCommit,
                    _ => IntrinsicOp::PgRollback,
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall { op, args: vec![db] },
                    ty: Ty::Result(Box::new(Ty::Unit), Box::new(Ty::String)),
                    span,
                })
            }
            "close" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let db = self.check_expr(&args[0], Some(&Ty::PgClient));
                self.expect_ty_match(&Ty::PgClient, &db.ty, db.span, "`postgres::close` db");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::PgClose,
                        args: vec![db],
                    },
                    ty: Ty::Unit,
                    span,
                })
            }
            _ => None,
        }
    }

    fn try_check_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        if let Some(res) = self.try_check_math_intrinsic(name, args, span) {
            return Some(res);
        }
        if let Some(res) = self.try_check_sys_intrinsic(name, args, span) {
            return Some(res);
        }
        if let Some(res) = self.try_check_string_intrinsic(name, type_args, args, expected, span) {
            return Some(res);
        }
        if let Some(res) = self.try_check_bigint_intrinsic(name, args, span) {
            return Some(res);
        }
        if let Some(res) = self.try_check_regex_intrinsic(name, args, span) {
            return Some(res);
        }
        if let Some(res) = self.try_check_sqlite_intrinsic(name, args, span) {
            return Some(res);
        }
        if let Some(res) = self.try_check_postgres_intrinsic(name, args, span) {
            return Some(res);
        }
        if let Some(res) = self.try_check_hob_intrinsic(name, args, span) {
            return Some(res);
        }
        if let Some(res) = self.try_check_hasher_intrinsic(name, args, span) {
            return Some(res);
        }
        if let Some(res) = self.try_check_soa_intrinsic(name, type_args, args, expected, span) {
            return Some(res);
        }

        let normalized_name = name
            .strip_prefix("std::collections::array::")
            .map(|rest| format!("array::{rest}"))
            .or_else(|| {
                name.strip_prefix("std::collections::vec::")
                    .map(|rest| format!("vec::{rest}"))
            })
            .or_else(|| {
                name.strip_prefix("std::collections::slice::")
                    .map(|rest| format!("slice::{rest}"))
            })
            .or_else(|| {
                name.strip_prefix("std::collections::arena::")
                    .filter(|_| self.is_std_mod_for_direct_call("std::collections::arena"))
                    .map(|rest| format!("arena::{rest}"))
            })
            .or_else(|| {
                name.strip_prefix("std::collections::deque::")
                    .filter(|_| self.is_std_mod_for_direct_call("std::collections::deque"))
                    .map(|rest| format!("deque::{rest}"))
            })
            .or_else(|| {
                name.strip_prefix("std::collections::heap::")
                    .filter(|_| self.is_std_mod_for_direct_call("std::collections::heap"))
                    .map(|rest| format!("heap::{rest}"))
            })
            .or_else(|| {
                name.strip_prefix("std::collections::nonempty::")
                    .filter(|_| self.is_std_mod_for_direct_call("std::collections::nonempty"))
                    .map(|rest| format!("nonempty::{rest}"))
            })
            .or_else(|| {
                name.strip_prefix("std::collections::sorted_map::")
                    .filter(|_| self.is_std_mod_for_direct_call("std::collections::sorted_map"))
                    .map(|rest| format!("sorted_map::{rest}"))
            })
            .or_else(|| {
                name.strip_prefix("std::collections::grid::")
                    .filter(|_| self.is_std_mod_for_direct_call("std::collections::grid"))
                    .map(|rest| format!("grid::{rest}"))
            })
            .or_else(|| {
                name.strip_prefix("std::collections::map::")
                    .filter(|_| self.is_std_mod_for_direct_call("std::collections::map"))
                    .map(|rest| format!("map::{rest}"))
            })
            .or_else(|| {
                name.strip_prefix("std::collections::set::")
                    .filter(|_| self.is_std_mod_for_direct_call("std::collections::set"))
                    .map(|rest| format!("set::{rest}"))
            })
            .or_else(|| {
                name.strip_prefix("std::map::")
                    .map(|rest| format!("map::{rest}"))
            })
            .or_else(|| {
                name.strip_prefix("std::set::")
                    .map(|rest| format!("set::{rest}"))
            });
        let name = normalized_name.as_deref().unwrap_or(name);

        match name {
            n if n.starts_with("array::") => {
                self.try_check_array_intrinsic(n, type_args, args, expected, span)
            }
            n if n.starts_with("vec::") => {
                self.try_check_vec_intrinsic(n, type_args, args, expected, span)
            }
            n if n.starts_with("slice::") => {
                self.try_check_slice_intrinsic(n, type_args, args, expected, span)
            }
            n if n.starts_with("deque::") => {
                self.try_check_deque_intrinsic(n, type_args, args, expected, span)
            }
            n if n.starts_with("map::") => {
                self.try_check_map_intrinsic(n, type_args, args, expected, span)
            }
            n if n.starts_with("set::") => {
                self.try_check_set_intrinsic(n, type_args, args, expected, span)
            }
            n if n.starts_with("sorted_map::") => {
                self.try_check_sorted_map_intrinsic(n, type_args, args, expected, span)
            }
            n if n.starts_with("heap::") => {
                self.try_check_heap_intrinsic(n, type_args, args, expected, span)
            }
            n if n.starts_with("arena::") => {
                self.try_check_arena_intrinsic(n, type_args, args, expected, span)
            }
            n if n.starts_with("grid::") => {
                self.try_check_grid_intrinsic(n, type_args, args, expected, span)
            }
            n if n.starts_with("nonempty::") => {
                self.try_check_nonempty_intrinsic(n, type_args, args, expected, span)
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_array_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        match name {
            "array::len" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                if let Ty::Array(_, n) = a.ty {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::ArrayLen(n),
                            args: vec![a],
                        },
                        ty: Ty::Usize,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`array::len` expects `Array[T, N]`, found `{}`",
                            self.ty_str(&a.ty)
                        ),
                    ))
                }
            }
            "array::get" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                let idx = self.check_expr(&args[1], Some(&Ty::Usize));
                self.expect_ty_match(&Ty::Usize, &idx.ty, idx.span, "`array::get` index");
                if let Ty::Array(elem, n) = a.ty.clone() {
                    if let ExprKind::IntLit(k, _) = args[1].kind {
                        if (k as usize) >= n {
                            self.diagnostics.push(
                                self.diag(
                                    E0208_INVALID_OPERATION,
                                    format!(
                                        "index `{k}` out of bounds for `Array[{}, {n}]`",
                                        self.ty_str(&elem)
                                    ),
                                    args[1].span,
                                )
                                .with_expected(format!("0..{n}"))
                                .with_actual(k.to_string()),
                            );
                        }
                        return Some(TypedExpr {
                            kind: TypedExprKind::IntrinsicCall {
                                op: IntrinsicOp::ArrayGetConst(k as usize),
                                args: vec![a],
                            },
                            ty: *elem,
                            span,
                        });
                    }
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::ArrayGetDyn,
                            args: vec![a, idx],
                        },
                        ty: *elem,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`array::get` expects `Array[T, N]`, found `{}`",
                            self.ty_str(&a.ty)
                        ),
                    ))
                }
            }
            "array::set" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                let idx = self.check_expr(&args[1], Some(&Ty::Usize));
                self.expect_ty_match(&Ty::Usize, &idx.ty, idx.span, "`array::set` index");
                if let Ty::Array(elem, n) = a.ty.clone() {
                    let val = self.check_expr(&args[2], Some(&elem));
                    self.expect_ty_match(&elem, &val.ty, val.span, "`array::set` value");
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::ArraySet,
                            args: vec![a, idx, val],
                        },
                        ty: Ty::Array(elem, n),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`array::set` expects `Array[T, N]`, found `{}`",
                            self.ty_str(&a.ty)
                        ),
                    ))
                }
            }
            "array::from_vec" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let v_exp = Ty::Vec(Box::new(Ty::Unknown));
                let v = self.check_expr(&args[0], Some(&v_exp));
                let target_len = if let Some(ta) = type_args.first()
                    && let TypeExprKind::ConstInt(n) = ta.kind
                {
                    Some(n)
                } else if let Some(Ty::Option(inner)) = expected
                    && let Ty::Array(_, n) = inner.as_ref()
                {
                    Some(*n)
                } else {
                    None
                };
                let Some(n) = target_len else {
                    return Some(err(
            self,
            "`array::from_vec[N](vec)` requires a const length `N` (e.g. `array::from_vec[3](xs)`)".to_string(),
          ));
                };
                if let Ty::Vec(elem) = v.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::ArrayFromVec(n),
                            args: vec![v],
                        },
                        ty: Ty::Option(Box::new(Ty::Array(elem, n))),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`array::from_vec` expects `Vec[T]`, found `{}`",
                            self.ty_str(&v.ty)
                        ),
                    ))
                }
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_vec_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        match name {
            "vec::new" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                if type_args.len() > 1 {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`vec::new` expects 1 type argument, found {}",
                                type_args.len()
                            ),
                            span,
                        )
                        .with_expected("1")
                        .with_actual(type_args.len().to_string()),
                    );
                    return Some(self.err_expr(span));
                }
                let ty = if let Some(ta) = type_args.first() {
                    Ty::Vec(Box::new(self.resolve_type_expr(ta)))
                } else if let Some(Ty::Vec(t)) = expected {
                    let inner = if matches!(t.as_ref(), Ty::Unknown) {
                        self.fresh_ty_var(
                            span,
                            crate::infer::TyVarOrigin::CollectionNew("vec::new"),
                        )
                    } else {
                        t.as_ref().clone()
                    };
                    Ty::Vec(Box::new(inner))
                } else {
                    let elem_var = self
                        .fresh_ty_var(span, crate::infer::TyVarOrigin::CollectionNew("vec::new"));
                    Ty::Vec(Box::new(elem_var))
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::VecNew,
                        args: vec![],
                    },
                    ty,
                    span,
                })
            }
            "vec::with_capacity"
            | "vec::repeat"
            | "vec::update"
            | "vec::swap"
            | "vec::append"
            | "vec::reverse"
            | "vec::sort_by_key"
            | "vec::dedup"
            | "vec::binary_search"
            | "vec::permutations"
            | "vec::combinations"
            | "vec::next_permutation" => {
                self.try_check_vec_ext_intrinsic(name, type_args, args, expected, span)
            }
            "vec::from_array" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let exp_arr = match (&args[0].kind, expected) {
                    (ExprKind::ArrayLit(es), Some(Ty::Vec(t)))
                        if !matches!(t.as_ref(), Ty::Unknown | Ty::Var(_)) =>
                    {
                        Some(Ty::Array(t.clone(), es.len()))
                    }
                    (ExprKind::ArrayLit(es), _) if es.is_empty() => {
                        let elem_var = self.fresh_ty_var(
                            span,
                            crate::infer::TyVarOrigin::CollectionNew("vec::from_array"),
                        );
                        Some(Ty::Array(Box::new(elem_var), 0))
                    }
                    _ => None,
                };
                let a = self.check_expr(&args[0], exp_arr.as_ref());
                let a_ty = self.resolve_ty(&a.ty);
                if let Ty::Array(elem, n) = a_ty {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::VecFromArray(n),
                            args: vec![a],
                        },
                        ty: Ty::Vec(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`vec::from_array` expects `Array[T, N]`, found `{}`",
                            self.ty_str(&a.ty)
                        ),
                    ))
                }
            }
            "vec::len" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let v_exp = Ty::Vec(Box::new(Ty::Unknown));
                let v = self.check_expr(&args[0], Some(&v_exp));
                if matches!(v.ty, Ty::Vec(_)) {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::VecLen,
                            args: vec![v],
                        },
                        ty: Ty::Usize,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`vec::len` expects `Vec[T]`, found `{}`",
                            self.ty_str(&v.ty)
                        ),
                    ))
                }
            }
            "vec::get" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let v_exp = Ty::Vec(Box::new(Ty::Unknown));
                let v = self.check_expr(&args[0], Some(&v_exp));
                let idx = self.check_expr(&args[1], Some(&Ty::Usize));
                self.expect_ty_match(&Ty::Usize, &idx.ty, idx.span, "`vec::get` index");
                if let Ty::Vec(elem) = v.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::VecGet,
                            args: vec![v, idx],
                        },
                        ty: Ty::Option(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`vec::get` expects `Vec[T]`, found `{}`",
                            self.ty_str(&v.ty)
                        ),
                    ))
                }
            }
            "vec::push" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let v = self.check_expr(&args[0], expected);
                let v_ty = self.resolve_ty(&v.ty);
                if let Ty::Vec(elem) = v_ty {
                    let exp_elem = if matches!(elem.as_ref(), Ty::Unknown | Ty::Var(_)) {
                        None
                    } else {
                        Some(elem.as_ref())
                    };
                    let mut x = self.check_expr(&args[1], exp_elem);
                    if exp_elem.is_none() && matches!(self.resolve_ty(&x.ty), Ty::Closure(_)) {
                        x = crate::closure::erase_closure_to_fn(x);
                    }
                    self.expect_ty_match(&elem, &x.ty, x.span, "`vec::push` element");
                    let resolved_elem = self.resolve_ty(&elem);
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::VecPush,
                            args: vec![v, x],
                        },
                        ty: Ty::Vec(Box::new(resolved_elem)),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`vec::push` expects `Vec[T]`, found `{}`",
                            self.ty_str(&v.ty)
                        ),
                    ))
                }
            }
            "vec::set" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let v = self.check_expr(&args[0], expected);
                let idx = self.check_expr(&args[1], Some(&Ty::Usize));
                self.expect_ty_match(&Ty::Usize, &idx.ty, idx.span, "`vec::set` index");
                let v_ty = self.resolve_ty(&v.ty);
                if let Ty::Vec(elem) = v_ty {
                    let exp_elem = if matches!(elem.as_ref(), Ty::Unknown | Ty::Var(_)) {
                        None
                    } else {
                        Some(elem.as_ref())
                    };
                    let mut x = self.check_expr(&args[2], exp_elem);
                    if exp_elem.is_none() && matches!(self.resolve_ty(&x.ty), Ty::Closure(_)) {
                        x = crate::closure::erase_closure_to_fn(x);
                    }
                    self.expect_ty_match(&elem, &x.ty, x.span, "`vec::set` value");
                    let resolved_elem = self.resolve_ty(&elem);
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::VecSet,
                            args: vec![v, idx, x],
                        },
                        ty: Ty::Vec(Box::new(resolved_elem)),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`vec::set` expects `Vec[T]`, found `{}`",
                            self.ty_str(&v.ty)
                        ),
                    ))
                }
            }
            "vec::pop" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let v_exp = Ty::Vec(Box::new(Ty::Unknown));
                let v = self.check_expr(&args[0], Some(&v_exp));
                if let Ty::Vec(elem) = v.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::VecPop,
                            args: vec![v],
                        },
                        ty: Ty::Tuple(vec![Ty::Vec(elem.clone()), Ty::Option(elem)]),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`vec::pop` expects `Vec[T]`, found `{}`",
                            self.ty_str(&v.ty)
                        ),
                    ))
                }
            }
            "vec::slice" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let v_exp = match expected {
                    Some(Ty::Slice(inner)) => Ty::Vec(inner.clone()),
                    _ => Ty::Vec(Box::new(Ty::Unknown)),
                };
                let v = self.check_expr(&args[0], Some(&v_exp));
                let start = self.check_expr(&args[1], Some(&Ty::Usize));
                let end = self.check_expr(&args[2], Some(&Ty::Usize));
                self.expect_ty_match(
                    &Ty::Usize,
                    &start.ty,
                    start.span,
                    "`vec::slice` start index",
                );
                self.expect_ty_match(&Ty::Usize, &end.ty, end.span, "`vec::slice` end index");
                let v_ty = self.resolve_ty(&v.ty);
                if let Ty::Vec(elem) = v_ty {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SliceFromVec,
                            args: vec![v, start, end],
                        },
                        ty: Ty::Slice(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`vec::slice` expects `Vec[T]`, found `{}`",
                            self.ty_str(&v.ty)
                        ),
                    ))
                }
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_slice_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        let _ = type_args;
        match name {
            "slice::slice" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let s_exp = match expected {
                    Some(Ty::Slice(inner)) => Ty::Slice(inner.clone()),
                    _ => Ty::Slice(Box::new(Ty::Unknown)),
                };
                let s = self.check_expr(&args[0], Some(&s_exp));
                let start = self.check_expr(&args[1], Some(&Ty::Usize));
                let end = self.check_expr(&args[2], Some(&Ty::Usize));
                self.expect_ty_match(
                    &Ty::Usize,
                    &start.ty,
                    start.span,
                    "`slice::slice` start index",
                );
                self.expect_ty_match(&Ty::Usize, &end.ty, end.span, "`slice::slice` end index");
                let s_ty = self.resolve_ty(&s.ty);
                if let Ty::Slice(elem) = s_ty {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SliceFromSlice,
                            args: vec![s, start, end],
                        },
                        ty: Ty::Slice(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`slice::slice` expects `Slice[T]`, found `{}`",
                            self.ty_str(&s.ty)
                        ),
                    ))
                }
            }
            "slice::len" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let s_exp = Ty::Slice(Box::new(Ty::Unknown));
                let s = self.check_expr(&args[0], Some(&s_exp));
                let s_ty = self.resolve_ty(&s.ty);
                if matches!(s_ty, Ty::Slice(_)) {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SliceLen,
                            args: vec![s],
                        },
                        ty: Ty::Usize,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`slice::len` expects `Slice[T]`, found `{}`",
                            self.ty_str(&s.ty)
                        ),
                    ))
                }
            }
            "slice::is_empty" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let s_exp = Ty::Slice(Box::new(Ty::Unknown));
                let s = self.check_expr(&args[0], Some(&s_exp));
                let s_ty = self.resolve_ty(&s.ty);
                if matches!(s_ty, Ty::Slice(_)) {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SliceIsEmpty,
                            args: vec![s],
                        },
                        ty: Ty::Bool,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`slice::is_empty` expects `Slice[T]`, found `{}`",
                            self.ty_str(&s.ty)
                        ),
                    ))
                }
            }
            "slice::get" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let s_exp = Ty::Slice(Box::new(Ty::Unknown));
                let s = self.check_expr(&args[0], Some(&s_exp));
                let idx = self.check_expr(&args[1], Some(&Ty::Usize));
                self.expect_ty_match(&Ty::Usize, &idx.ty, idx.span, "`slice::get` index");
                let s_ty = self.resolve_ty(&s.ty);
                if let Ty::Slice(elem) = s_ty {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SliceGet,
                            args: vec![s, idx],
                        },
                        ty: Ty::Option(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`slice::get` expects `Slice[T]`, found `{}`",
                            self.ty_str(&s.ty)
                        ),
                    ))
                }
            }
            "slice::to_vec" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let s_exp = match expected {
                    Some(Ty::Vec(inner)) => Ty::Slice(inner.clone()),
                    _ => Ty::Slice(Box::new(Ty::Unknown)),
                };
                let s = self.check_expr(&args[0], Some(&s_exp));
                let s_ty = self.resolve_ty(&s.ty);
                if let Ty::Slice(elem) = s_ty {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SliceToVec,
                            args: vec![s],
                        },
                        ty: Ty::Vec(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`slice::to_vec` expects `Slice[T]`, found `{}`",
                            self.ty_str(&s.ty)
                        ),
                    ))
                }
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_deque_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        match name {
            "deque::new" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                if type_args.len() > 1 {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`deque::new` expects 1 type argument, found {}",
                                type_args.len()
                            ),
                            span,
                        )
                        .with_expected("1")
                        .with_actual(type_args.len().to_string()),
                    );
                    return Some(self.err_expr(span));
                }
                let ty = if let Some(ta) = type_args.first() {
                    Ty::Deque(Box::new(self.resolve_type_expr(ta)))
                } else if let Some(Ty::Deque(t)) = expected {
                    Ty::Deque(t.clone())
                } else {
                    let elem_var = self
                        .fresh_ty_var(span, crate::infer::TyVarOrigin::CollectionNew("deque::new"));
                    Ty::Deque(Box::new(elem_var))
                };
                if let Ty::Deque(elem) = &ty
                    && !matches!(elem.as_ref(), Ty::Var(_))
                {
                    self.reject_fn_ty_in_map(elem, "Deque", "element", span);
                }
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::DequeNew,
                        args: vec![],
                    },
                    ty,
                    span,
                })
            }
            "deque::len" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let d = self.check_expr(&args[0], None);
                if matches!(d.ty, Ty::Deque(_)) {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::DequeLen,
                            args: vec![d],
                        },
                        ty: Ty::Usize,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`deque::len` expects `Deque[T]`, found `{}`",
                            self.ty_str(&d.ty)
                        ),
                    ))
                }
            }
            "deque::push_back" | "deque::push_front" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let d = self.check_expr(&args[0], expected);
                let d_ty = self.resolve_ty(&d.ty);
                if let Ty::Deque(elem) = d_ty {
                    let exp_elem = if matches!(elem.as_ref(), Ty::Unknown | Ty::Var(_)) {
                        None
                    } else {
                        Some(elem.as_ref())
                    };
                    let x = self.check_expr(&args[1], exp_elem);
                    self.expect_ty_match(&elem, &x.ty, x.span, name);
                    let resolved_elem = self.resolve_ty(&elem);
                    self.reject_fn_ty_in_map(&resolved_elem, "Deque", "element", x.span);
                    let op = if name == "deque::push_back" {
                        IntrinsicOp::DequePushBack
                    } else {
                        IntrinsicOp::DequePushFront
                    };
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op,
                            args: vec![d, x],
                        },
                        ty: Ty::Deque(Box::new(resolved_elem)),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`{name}` expects `Deque[T]`, found `{}`",
                            self.ty_str(&d.ty)
                        ),
                    ))
                }
            }
            "deque::pop_front" | "deque::pop_back" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let d = self.check_expr(&args[0], None);
                if let Ty::Deque(elem) = d.ty.clone() {
                    let op = if name == "deque::pop_front" {
                        IntrinsicOp::DequePopFront
                    } else {
                        IntrinsicOp::DequePopBack
                    };
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall { op, args: vec![d] },
                        ty: Ty::Tuple(vec![Ty::Deque(elem.clone()), Ty::Option(elem)]),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`{name}` expects `Deque[T]`, found `{}`",
                            self.ty_str(&d.ty)
                        ),
                    ))
                }
            }
            "deque::get" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let d = self.check_expr(&args[0], None);
                let idx = self.check_expr(&args[1], Some(&Ty::Usize));
                self.expect_ty_match(&Ty::Usize, &idx.ty, idx.span, "`deque::get` index");
                if let Ty::Deque(elem) = d.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::DequeGet,
                            args: vec![d, idx],
                        },
                        ty: Ty::Option(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`deque::get` expects `Deque[T]`, found `{}`",
                            self.ty_str(&d.ty)
                        ),
                    ))
                }
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_map_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        match name {
            "map::new" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                if !type_args.is_empty() && type_args.len() != 2 {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`map::new` expects 2 type arguments, found {}",
                                type_args.len()
                            ),
                            span,
                        )
                        .with_expected("2")
                        .with_actual(type_args.len().to_string()),
                    );
                    return Some(self.err_expr(span));
                }
                let ty = if type_args.len() == 2 {
                    Ty::Map(
                        Box::new(self.resolve_type_expr(&type_args[0])),
                        Box::new(self.resolve_type_expr(&type_args[1])),
                    )
                } else if let Some(Ty::Map(k, v)) = expected {
                    Ty::Map(k.clone(), v.clone())
                } else {
                    let kv = self
                        .fresh_ty_var(span, crate::infer::TyVarOrigin::CollectionNew("map::new"));
                    let vv = self
                        .fresh_ty_var(span, crate::infer::TyVarOrigin::CollectionNew("map::new"));
                    Ty::Map(Box::new(kv), Box::new(vv))
                };
                if let Ty::Map(k, v) = &ty {
                    if !matches!(k.as_ref(), Ty::Var(_)) {
                        self.require_trait(k, "Eq", span, "`Map` key");
                        self.require_trait(k, "Hash", span, "`Map` key");
                        self.ensure_float_map_trait_impls(k, span);
                        self.reject_fn_ty_in_map(k, "Map", "key", span);
                    }
                    if !matches!(v.as_ref(), Ty::Var(_)) {
                        self.reject_fn_ty_in_map(v, "Map", "value", span);
                    }
                }
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::MapNew,
                        args: vec![],
                    },
                    ty,
                    span,
                })
            }
            "map::len" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let m = self.check_expr(&args[0], None);
                if matches!(m.ty, Ty::Map(_, _)) {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::MapLen,
                            args: vec![m],
                        },
                        ty: Ty::Usize,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`map::len` expects `Map[K, V]`, found `{}`",
                            self.ty_str(&m.ty)
                        ),
                    ))
                }
            }
            "map::insert" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let m = self.check_expr(&args[0], expected);
                let m_ty = self.resolve_ty(&m.ty);
                if let Ty::Map(kty, vty) = m_ty {
                    let was_k_var = matches!(kty.as_ref(), Ty::Var(_));
                    let exp_k = if matches!(kty.as_ref(), Ty::Unknown | Ty::Var(_)) {
                        None
                    } else {
                        Some(kty.as_ref())
                    };
                    let exp_v = if matches!(vty.as_ref(), Ty::Unknown | Ty::Var(_)) {
                        None
                    } else {
                        Some(vty.as_ref())
                    };
                    let k = self.check_expr(&args[1], exp_k);
                    let v = self.check_expr(&args[2], exp_v);
                    self.expect_ty_match(&kty, &k.ty, k.span, "`map::insert` key");
                    self.expect_ty_match(&vty, &v.ty, v.span, "`map::insert` value");
                    let rk = self.resolve_ty(&kty);
                    let rv = self.resolve_ty(&vty);
                    if was_k_var && !matches!(rk, Ty::Var(_)) {
                        self.require_trait(&rk, "Eq", span, "`Map` key");
                        self.require_trait(&rk, "Hash", span, "`Map` key");
                    }
                    self.ensure_float_map_trait_impls(&rk, span);
                    self.reject_fn_ty_in_map(&rk, "Map", "key", k.span);
                    self.reject_fn_ty_in_map(&rv, "Map", "value", v.span);
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::MapInsert,
                            args: vec![m, k, v],
                        },
                        ty: Ty::Map(Box::new(rk), Box::new(rv)),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`map::insert` expects `Map[K, V]`, found `{}`",
                            self.ty_str(&m.ty)
                        ),
                    ))
                }
            }
            "map::get" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let m = self.check_expr(&args[0], None);
                if let Ty::Map(kty, vty) = m.ty.clone() {
                    let k = self.check_expr(&args[1], Some(&kty));
                    self.expect_ty_match(&kty, &k.ty, k.span, "`map::get` key");
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::MapGet,
                            args: vec![m, k],
                        },
                        ty: Ty::Option(vty),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`map::get` expects `Map[K, V]`, found `{}`",
                            self.ty_str(&m.ty)
                        ),
                    ))
                }
            }
            "map::contains" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let m = self.check_expr(&args[0], None);
                if let Ty::Map(kty, _) = m.ty.clone() {
                    let k = self.check_expr(&args[1], Some(&kty));
                    self.expect_ty_match(&kty, &k.ty, k.span, "`map::contains` key");
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::MapContains,
                            args: vec![m, k],
                        },
                        ty: Ty::Bool,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`map::contains` expects `Map[K, V]`, found `{}`",
                            self.ty_str(&m.ty)
                        ),
                    ))
                }
            }
            "map::remove" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let m = self.check_expr(&args[0], expected);
                if let Ty::Map(kty, vty) = m.ty.clone() {
                    let k = self.check_expr(&args[1], Some(&kty));
                    self.expect_ty_match(&kty, &k.ty, k.span, "`map::remove` key");
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::MapRemove,
                            args: vec![m, k],
                        },
                        ty: Ty::Map(kty, vty),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`map::remove` expects `Map[K, V]`, found `{}`",
                            self.ty_str(&m.ty)
                        ),
                    ))
                }
            }
            "map::keys" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let m = self.check_expr(&args[0], None);
                if let Ty::Map(kty, _) = m.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::MapKeys,
                            args: vec![m],
                        },
                        ty: Ty::Vec(kty),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`map::keys` expects `Map[K, V]`, found `{}`",
                            self.ty_str(&m.ty)
                        ),
                    ))
                }
            }
            "map::values" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let m = self.check_expr(&args[0], None);
                if let Ty::Map(_, vty) = m.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::MapValues,
                            args: vec![m],
                        },
                        ty: Ty::Vec(vty),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`map::values` expects `Map[K, V]`, found `{}`",
                            self.ty_str(&m.ty)
                        ),
                    ))
                }
            }
            "map::update" => Some(self.check_map_update_intrinsic(args, expected, span)),
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_set_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        match name {
            "set::new" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                if type_args.len() > 1 {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`set::new` expects 1 type argument, found {}",
                                type_args.len()
                            ),
                            span,
                        )
                        .with_expected("1")
                        .with_actual(type_args.len().to_string()),
                    );
                    return Some(self.err_expr(span));
                }
                let ty = if let Some(ta) = type_args.first() {
                    Ty::Set(Box::new(self.resolve_type_expr(ta)))
                } else if let Some(Ty::Set(t)) = expected {
                    Ty::Set(t.clone())
                } else {
                    let ev = self
                        .fresh_ty_var(span, crate::infer::TyVarOrigin::CollectionNew("set::new"));
                    Ty::Set(Box::new(ev))
                };
                if let Ty::Set(t) = &ty
                    && !matches!(t.as_ref(), Ty::Var(_))
                {
                    self.require_trait(t, "Eq", span, "`Set` element");
                    self.require_trait(t, "Hash", span, "`Set` element");
                    self.ensure_float_map_trait_impls(t, span);
                }
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SetNew,
                        args: vec![],
                    },
                    ty,
                    span,
                })
            }
            "set::len" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], None);
                if matches!(s.ty, Ty::Set(_)) {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SetLen,
                            args: vec![s],
                        },
                        ty: Ty::Usize,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`set::len` expects `Set[T]`, found `{}`",
                            self.ty_str(&s.ty)
                        ),
                    ))
                }
            }
            "set::insert" | "set::remove" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], expected);
                let s_ty = self.resolve_ty(&s.ty);
                if let Ty::Set(elem) = s_ty {
                    let was_var = matches!(elem.as_ref(), Ty::Var(_));
                    let exp_e = if matches!(elem.as_ref(), Ty::Unknown | Ty::Var(_)) {
                        None
                    } else {
                        Some(elem.as_ref())
                    };
                    let x = self.check_expr(&args[1], exp_e);
                    self.expect_ty_match(&elem, &x.ty, x.span, name);
                    let re = self.resolve_ty(&elem);
                    if was_var && !matches!(re, Ty::Var(_)) {
                        self.require_trait(&re, "Eq", span, "`Set` element");
                        self.require_trait(&re, "Hash", span, "`Set` element");
                    }
                    self.ensure_float_map_trait_impls(&re, span);
                    let op = if name == "set::insert" {
                        IntrinsicOp::SetInsert
                    } else {
                        IntrinsicOp::SetRemove
                    };
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op,
                            args: vec![s, x],
                        },
                        ty: Ty::Set(Box::new(re)),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!("`{name}` expects `Set[T]`, found `{}`", self.ty_str(&s.ty)),
                    ))
                }
            }
            "set::contains" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], None);
                if let Ty::Set(elem) = s.ty.clone() {
                    let x = self.check_expr(&args[1], Some(&elem));
                    self.expect_ty_match(&elem, &x.ty, x.span, "`set::contains` element");
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SetContains,
                            args: vec![s, x],
                        },
                        ty: Ty::Bool,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`set::contains` expects `Set[T]`, found `{}`",
                            self.ty_str(&s.ty)
                        ),
                    ))
                }
            }
            "set::to_vec" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], None);
                if let Ty::Set(elem) = s.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SetToVec,
                            args: vec![s],
                        },
                        ty: Ty::Vec(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`set::to_vec` expects `Set[T]`, found `{}`",
                            self.ty_str(&s.ty)
                        ),
                    ))
                }
            }
            "set::union" | "set::intersection" | "set::difference" => {
                Some(self.check_set_algebra_intrinsic(name, args, expected, span))
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_sorted_map_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        match name {
            "sorted_map::new" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                if !type_args.is_empty() && type_args.len() != 2 {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`sorted_map::new` expects 2 type arguments, found {}",
                                type_args.len()
                            ),
                            span,
                        )
                        .with_expected("2")
                        .with_actual(type_args.len().to_string()),
                    );
                    return Some(self.err_expr(span));
                }
                let ty = if type_args.len() == 2 {
                    Ty::SortedMap(
                        Box::new(self.resolve_type_expr(&type_args[0])),
                        Box::new(self.resolve_type_expr(&type_args[1])),
                    )
                } else if let Some(Ty::SortedMap(k, v)) = expected {
                    Ty::SortedMap(k.clone(), v.clone())
                } else {
                    let kv = self.fresh_ty_var(
                        span,
                        crate::infer::TyVarOrigin::CollectionNew("sorted_map::new"),
                    );
                    let vv = self.fresh_ty_var(
                        span,
                        crate::infer::TyVarOrigin::CollectionNew("sorted_map::new"),
                    );
                    Ty::SortedMap(Box::new(kv), Box::new(vv))
                };
                if let Ty::SortedMap(k, v) = &ty {
                    if !matches!(k.as_ref(), Ty::Var(_)) {
                        self.require_trait(k, "Ord", span, "`SortedMap` key");
                        self.ensure_float_map_trait_impls(k, span);
                        self.reject_fn_ty_in_map(k, "SortedMap", "key", span);
                    }
                    if !matches!(v.as_ref(), Ty::Var(_)) {
                        self.reject_fn_ty_in_map(v, "SortedMap", "value", span);
                    }
                }
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SortedMapNew,
                        args: vec![],
                    },
                    ty,
                    span,
                })
            }
            "sorted_map::len" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let m = self.check_expr(&args[0], None);
                if matches!(m.ty, Ty::SortedMap(_, _)) {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SortedMapLen,
                            args: vec![m],
                        },
                        ty: Ty::Usize,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`sorted_map::len` expects `SortedMap[K, V]`, found `{}`",
                            self.ty_str(&m.ty)
                        ),
                    ))
                }
            }
            "sorted_map::insert" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let m = self.check_expr(&args[0], expected);
                if let Ty::SortedMap(kty, vty) = m.ty.clone() {
                    let k = self.check_expr(&args[1], Some(&kty));
                    let v = self.check_expr(&args[2], Some(&vty));
                    self.expect_ty_match(&kty, &k.ty, k.span, "`sorted_map::insert` key");
                    self.expect_ty_match(&vty, &v.ty, v.span, "`sorted_map::insert` value");
                    let rk = self.resolve_ty(&kty);
                    let rv = self.resolve_ty(&vty);
                    self.ensure_float_map_trait_impls(&rk, span);
                    self.reject_fn_ty_in_map(&rk, "SortedMap", "key", k.span);
                    self.reject_fn_ty_in_map(&rv, "SortedMap", "value", v.span);
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SortedMapInsert,
                            args: vec![m, k, v],
                        },
                        ty: Ty::SortedMap(kty, vty),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`sorted_map::insert` expects `SortedMap[K, V]`, found `{}`",
                            self.ty_str(&m.ty)
                        ),
                    ))
                }
            }
            "sorted_map::get" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let m = self.check_expr(&args[0], None);
                if let Ty::SortedMap(kty, vty) = m.ty.clone() {
                    let k = self.check_expr(&args[1], Some(&kty));
                    self.expect_ty_match(&kty, &k.ty, k.span, "`sorted_map::get` key");
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SortedMapGet,
                            args: vec![m, k],
                        },
                        ty: Ty::Option(vty),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`sorted_map::get` expects `SortedMap[K, V]`, found `{}`",
                            self.ty_str(&m.ty)
                        ),
                    ))
                }
            }
            "sorted_map::min_key" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let m = self.check_expr(&args[0], None);
                if let Ty::SortedMap(kty, _) = m.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SortedMapMinKey,
                            args: vec![m],
                        },
                        ty: Ty::Option(kty),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`sorted_map::min_key` expects `SortedMap[K, V]`, found `{}`",
                            self.ty_str(&m.ty)
                        ),
                    ))
                }
            }
            "sorted_map::keys" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let m = self.check_expr(&args[0], None);
                if let Ty::SortedMap(kty, _) = m.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SortedMapKeys,
                            args: vec![m],
                        },
                        ty: Ty::Vec(kty),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`sorted_map::keys` expects `SortedMap[K, V]`, found `{}`",
                            self.ty_str(&m.ty)
                        ),
                    ))
                }
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_heap_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        match name {
            "heap::new" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                if type_args.len() > 1 {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`heap::new` expects 1 type argument, found {}",
                                type_args.len()
                            ),
                            span,
                        )
                        .with_expected("1")
                        .with_actual(type_args.len().to_string()),
                    );
                    return Some(self.err_expr(span));
                }
                let ty = if let Some(ta) = type_args.first() {
                    Ty::Heap(Box::new(self.resolve_type_expr(ta)))
                } else if let Some(Ty::Heap(t)) = expected {
                    Ty::Heap(t.clone())
                } else {
                    let ev = self
                        .fresh_ty_var(span, crate::infer::TyVarOrigin::CollectionNew("heap::new"));
                    Ty::Heap(Box::new(ev))
                };
                if let Ty::Heap(t) = &ty
                    && !matches!(t.as_ref(), Ty::Var(_))
                {
                    self.reject_non_scalar_in_heap(t, span);
                    self.require_trait(t, "Ord", span, "`Heap` element");
                }
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::HeapNew,
                        args: vec![],
                    },
                    ty,
                    span,
                })
            }
            "heap::len" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let h = self.check_expr(&args[0], None);
                if matches!(h.ty, Ty::Heap(_)) {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::HeapLen,
                            args: vec![h],
                        },
                        ty: Ty::Usize,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`heap::len` expects `Heap[T]`, found `{}`",
                            self.ty_str(&h.ty)
                        ),
                    ))
                }
            }
            "heap::push" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let h = self.check_expr(&args[0], expected);
                if let Ty::Heap(elem) = h.ty.clone() {
                    let x = self.check_expr(&args[1], Some(&elem));
                    self.expect_ty_match(&elem, &x.ty, x.span, "`heap::push` value");
                    self.reject_non_scalar_in_heap(&x.ty, x.span);
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::HeapPush,
                            args: vec![h, x],
                        },
                        ty: Ty::Heap(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`heap::push` expects `Heap[T]`, found `{}`",
                            self.ty_str(&h.ty)
                        ),
                    ))
                }
            }
            "heap::peek" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let h = self.check_expr(&args[0], None);
                if let Ty::Heap(elem) = h.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::HeapPeek,
                            args: vec![h],
                        },
                        ty: Ty::Option(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`heap::peek` expects `Heap[T]`, found `{}`",
                            self.ty_str(&h.ty)
                        ),
                    ))
                }
            }
            "heap::pop" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let h = self.check_expr(&args[0], None);
                if let Ty::Heap(elem) = h.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::HeapPop,
                            args: vec![h],
                        },
                        ty: Ty::Tuple(vec![Ty::Heap(elem.clone()), Ty::Option(elem)]),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`heap::pop` expects `Heap[T]`, found `{}`",
                            self.ty_str(&h.ty)
                        ),
                    ))
                }
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_arena_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        match name {
            "arena::new" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                if type_args.len() > 1 {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`arena::new` expects 1 type argument, found {}",
                                type_args.len()
                            ),
                            span,
                        )
                        .with_expected("1")
                        .with_actual(type_args.len().to_string()),
                    );
                    return Some(self.err_expr(span));
                }
                let ty = if let Some(ta) = type_args.first() {
                    Ty::Arena(Box::new(self.resolve_type_expr(ta)))
                } else if let Some(Ty::Arena(t)) = expected {
                    Ty::Arena(t.clone())
                } else {
                    let ev = self
                        .fresh_ty_var(span, crate::infer::TyVarOrigin::CollectionNew("arena::new"));
                    Ty::Arena(Box::new(ev))
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::ArenaNew,
                        args: vec![],
                    },
                    ty,
                    span,
                })
            }
            "arena::alloc" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                if let Ty::Arena(elem) = a.ty.clone() {
                    let val = self.check_expr(&args[1], Some(&elem));
                    self.expect_ty_match(&elem, &val.ty, val.span, "`arena::alloc` value");
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::ArenaAlloc,
                            args: vec![a, val],
                        },
                        ty: Ty::Tuple(vec![Ty::Arena(elem.clone()), Ty::Id(elem)]),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`arena::alloc` expects `Arena[T]`, found `{}`",
                            self.ty_str(&a.ty)
                        ),
                    ))
                }
            }
            "arena::get" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                if let Ty::Arena(elem) = a.ty.clone() {
                    let id = self.check_expr(&args[1], Some(&Ty::Id(elem.clone())));
                    self.expect_ty_match(&Ty::Id(elem.clone()), &id.ty, id.span, "`arena::get` id");
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::ArenaGet,
                            args: vec![a, id],
                        },
                        ty: *elem,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`arena::get` expects `Arena[T]`, found `{}`",
                            self.ty_str(&a.ty)
                        ),
                    ))
                }
            }
            "arena::set" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                if let Ty::Arena(elem) = a.ty.clone() {
                    let id = self.check_expr(&args[1], Some(&Ty::Id(elem.clone())));
                    let val = self.check_expr(&args[2], Some(&elem));
                    self.expect_ty_match(&Ty::Id(elem.clone()), &id.ty, id.span, "`arena::set` id");
                    self.expect_ty_match(&elem, &val.ty, val.span, "`arena::set` value");
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::ArenaSet,
                            args: vec![a, id, val],
                        },
                        ty: Ty::Arena(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`arena::set` expects `Arena[T]`, found `{}`",
                            self.ty_str(&a.ty)
                        ),
                    ))
                }
            }
            "arena::len" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let a = self.check_expr(&args[0], None);
                if matches!(a.ty, Ty::Arena(_)) {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::ArenaLen,
                            args: vec![a],
                        },
                        ty: Ty::Usize,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`arena::len` expects `Arena[T]`, found `{}`",
                            self.ty_str(&a.ty)
                        ),
                    ))
                }
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_soa_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        match name {
            "soa::new" | "SoaVec::new" => {
                if !self.check_arity(name, args, 0, span) {
                    return Some(self.err_expr(span));
                }
                if type_args.len() > 1 {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`{name}` expects 1 type argument, found {}",
                                type_args.len()
                            ),
                            span,
                        )
                        .with_expected("1")
                        .with_actual(type_args.len().to_string()),
                    );
                    return Some(self.err_expr(span));
                }
                let elem = if let Some(ta) = type_args.first() {
                    self.resolve_type_expr(ta)
                } else if let Some(Ty::SoaVec(t)) = expected {
                    (**t).clone()
                } else {
                    self.diagnostics.push(self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`{name}` requires a type argument (`{name}[MyStruct]()`) or a `SoaVec[T]` result annotation"
                        ),
                        span,
                    ));
                    return Some(self.err_expr(span));
                };
                self.check_soa_vec_elem(&elem, span);
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SoaNew,
                        args: vec![],
                    },
                    ty: Ty::SoaVec(Box::new(elem)),
                    span,
                })
            }
            "soa::with_capacity" | "SoaVec::with_capacity" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                if type_args.len() > 1 {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`{name}` expects 1 type argument, found {}",
                                type_args.len()
                            ),
                            span,
                        )
                        .with_expected("1")
                        .with_actual(type_args.len().to_string()),
                    );
                    return Some(self.err_expr(span));
                }
                let cap = self.check_expr(&args[0], Some(&Ty::Usize));
                self.expect_ty_match(
                    &Ty::Usize,
                    &cap.ty,
                    cap.span,
                    "`SoaVec` with_capacity capacity",
                );
                let elem = if let Some(ta) = type_args.first() {
                    self.resolve_type_expr(ta)
                } else if let Some(Ty::SoaVec(t)) = expected {
                    (**t).clone()
                } else {
                    self.diagnostics.push(self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`{name}` requires a type argument (`{name}[MyStruct](cap)`) or a `SoaVec[T]` result annotation"
                        ),
                        span,
                    ));
                    return Some(self.err_expr(span));
                };
                self.check_soa_vec_elem(&elem, span);
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SoaWithCapacity,
                        args: vec![cap],
                    },
                    ty: Ty::SoaVec(Box::new(elem)),
                    span,
                })
            }
            "soa::len" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], None);
                if matches!(self.resolve_ty(&s.ty), Ty::SoaVec(_)) {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SoaLen,
                            args: vec![s],
                        },
                        ty: Ty::Usize,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`{name}` expects `SoaVec[T]`, found `{}`",
                            self.ty_str(&s.ty)
                        ),
                    ))
                }
            }
            "soa::push" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], None);
                if let Ty::SoaVec(elem) = self.resolve_ty(&s.ty) {
                    let v = self.check_expr(&args[1], Some(&elem));
                    self.expect_ty_match(&elem, &v.ty, v.span, "`SoaVec` push element");
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SoaPush,
                            args: vec![s, v],
                        },
                        ty: Ty::SoaVec(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`{name}` expects `SoaVec[T]`, found `{}`",
                            self.ty_str(&s.ty)
                        ),
                    ))
                }
            }
            "soa::swap_remove" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], None);
                if let Ty::SoaVec(elem) = self.resolve_ty(&s.ty) {
                    let idx = self.check_expr(&args[1], Some(&Ty::Usize));
                    self.expect_ty_match(
                        &Ty::Usize,
                        &idx.ty,
                        idx.span,
                        "`SoaVec` swap_remove index",
                    );
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::SoaSwapRemove,
                            args: vec![s, idx],
                        },
                        ty: Ty::SoaVec(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`{name}` expects `SoaVec[T]`, found `{}`",
                            self.ty_str(&s.ty)
                        ),
                    ))
                }
            }
            "soa::get" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let c = self.check_expr(&args[0], None);
                let Ty::SoaCol(sid, fidx) = self.resolve_ty(&c.ty) else {
                    return Some(err(
                        self,
                        format!(
                            "`{name}` expects a `SoaVec[T]` column handle `s.field`, found `{}`",
                            self.ty_str(&c.ty)
                        ),
                    ));
                };
                let idx = self.check_expr(&args[1], Some(&Ty::Usize));
                self.expect_ty_match(&Ty::Usize, &idx.ty, idx.span, "`SoaVec` column index");
                let col_vec = match &c.kind {
                    TypedExprKind::SoaColAccess { vec, .. } => (**vec).clone(),
                    _ => return Some(self.err_expr(span)),
                };
                let fty = self.structs[sid.0]
                    .fields
                    .get(fidx as usize)
                    .map(|(_, t)| t.clone())
                    .unwrap_or(Ty::Error);
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SoaColGet(fidx),
                        args: vec![col_vec, idx],
                    },
                    ty: fty,
                    span,
                })
            }
            "soa::set" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let c = self.check_expr(&args[0], None);
                let Ty::SoaCol(sid, fidx) = self.resolve_ty(&c.ty) else {
                    return Some(err(
                        self,
                        format!(
                            "`{name}` expects a `SoaVec[T]` column handle `s.field`, found `{}`",
                            self.ty_str(&c.ty)
                        ),
                    ));
                };
                let idx = self.check_expr(&args[1], Some(&Ty::Usize));
                self.expect_ty_match(&Ty::Usize, &idx.ty, idx.span, "`SoaVec` column index");
                let fty = self.structs[sid.0]
                    .fields
                    .get(fidx as usize)
                    .map(|(_, t)| t.clone())
                    .unwrap_or(Ty::Error);
                let val = self.check_expr(&args[2], Some(&fty));
                self.expect_ty_match(&fty, &val.ty, val.span, "`SoaVec` column value");
                let col_vec = match &c.kind {
                    TypedExprKind::SoaColAccess { vec, .. } => (**vec).clone(),
                    _ => return Some(self.err_expr(span)),
                };
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::SoaColSet(fidx),
                        args: vec![col_vec, idx, val],
                    },
                    ty: Ty::SoaVec(Box::new(Ty::Struct(sid))),
                    span,
                })
            }
            "soa::map_col" => {
                if !self.check_arity(name, args, 4, span) {
                    return Some(self.err_expr(span));
                }
                let s = self.check_expr(&args[0], None);
                let Ty::SoaVec(elem) = self.resolve_ty(&s.ty) else {
                    return Some(err(
                        self,
                        format!(
                            "`{name}` expects `SoaVec[T]` as its first argument, found `{}`",
                            self.ty_str(&s.ty)
                        ),
                    ));
                };
                let Ty::Struct(sid) = self.resolve_ty(&elem) else {
                    return Some(err(
                        self,
                        "`SoaVec[T]` column update requires a flat POD struct element".to_string(),
                    ));
                };
                let dst_typed = self.check_expr(&args[1], None);
                let src_typed = self.check_expr(&args[2], None);
                let (dst_col, src_col) = match (&dst_typed.kind, &src_typed.kind) {
                    (
                        TypedExprKind::SoaColAccess { col: d, .. },
                        TypedExprKind::SoaColAccess { col: sr, .. },
                    ) => (*d, *sr),
                    _ => {
                        return Some(err(
                            self,
                            format!(
                                "`{name}` expects two `s.field` column handles as arguments 2 and 3"
                            ),
                        ));
                    }
                };
                if dst_col == src_col {
                    return Some(err(
                        self,
                        format!(
                            "`{name}` requires distinct destination and source columns (`noalias` soundness)"
                        ),
                    ));
                }
                let dst_fty = self.structs[sid.0]
                    .fields
                    .get(dst_col as usize)
                    .map(|(_, t)| t.clone())
                    .unwrap_or(Ty::Error);
                let src_fty = self.structs[sid.0]
                    .fields
                    .get(src_col as usize)
                    .map(|(_, t)| t.clone())
                    .unwrap_or(Ty::Error);
                let ExprKind::Lambda(lam) = &args[3].kind else {
                    return Some(err(
                        self,
                        format!(
                            "`{name}` expects a 2-parameter lambda `|dst, src| ...` as its fourth argument"
                        ),
                    ));
                };
                let captures = crate::closure::collect_lambda_free_vars(self, lam);
                let typed_lam = self.check_lambda(
                    lam,
                    vec![dst_fty.clone(), src_fty.clone()],
                    Some(&dst_fty),
                    false,
                );
                if typed_lam.body.ty != Ty::Error {
                    self.expect_ty_match(
                        &dst_fty,
                        &typed_lam.body.ty,
                        typed_lam.body.span,
                        "`SoaVec` map_col lambda result",
                    );
                }
                Some(TypedExpr {
                    kind: TypedExprKind::SoaMapCol {
                        vec: Box::new(s),
                        dst_col,
                        src_col,
                        body: Box::new(typed_lam),
                        captures,
                    },
                    ty: Ty::SoaVec(elem),
                    span,
                })
            }
            "write_col" | "soa::write_col" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let stream = self.check_expr(&args[0], None);
                let stream_ty = self.resolve_ty(&stream.ty);
                let elems = match stream_ty {
                    Ty::FusedStream(elems) => elems,
                    Ty::SoaCol(_, _) => {
                        return Some(err(
                            self,
                            "`write_col` expects a mapped `SoaVec` stream (add `.map(...)` before `.write_col(...)`)".to_string(),
                        ));
                    }
                    _ => {
                        return Some(err(
                            self,
                            format!(
                                "`write_col` expects a `SoaVec` fused stream, found `{}`",
                                self.ty_str(&stream.ty)
                            ),
                        ));
                    }
                };
                if elems.len() != 1 {
                    return Some(err(
                        self,
                        format!(
                            "`write_col` expects a 1-column stream (add `.map(...)` before `.write_col(...)`), found {}-column stream",
                            elems.len()
                        ),
                    ));
                }
                if Self::soa_stream_has_filter(&stream) {
                    return Some(err(
                        self,
                        "`SoaVec` `.filter(...)` cannot be terminated with `.write_col(...)` in Step 2; use `.fold(...)` or `.sum()` instead".to_string(),
                    ));
                }
                if !matches!(stream.kind, TypedExprKind::SoaMap { .. }) {
                    return Some(err(
                        self,
                        "`write_col` expects a `.map(...)` stream chain".to_string(),
                    ));
                }
                let dst_vec = self.check_expr(&args[1], None);
                let Ty::SoaVec(dst_elem) = self.resolve_ty(&dst_vec.ty) else {
                    return Some(err(
                        self,
                        format!(
                            "`write_col` expects `SoaVec[T]` as its destination vector, found `{}`",
                            self.ty_str(&dst_vec.ty)
                        ),
                    ));
                };
                let Ty::Struct(dst_sid) = self.resolve_ty(&dst_elem) else {
                    return Some(err(
                        self,
                        "`SoaVec[T]` `write_col` requires a flat POD struct element".to_string(),
                    ));
                };
                let dst_col_expr = self.check_expr(&args[2], None);
                let (col_sid, dst_col_idx, col_vec) = match (&dst_col_expr.kind, self.resolve_ty(&dst_col_expr.ty)) {
                    (
                        TypedExprKind::SoaColAccess { vec, col },
                        Ty::SoaCol(csid, _),
                    ) => (csid, *col, vec.as_ref()),
                    _ => {
                        return Some(err(
                            self,
                            "`write_col` expects a `dst_vec.field` column handle as its destination column".to_string(),
                        ));
                    }
                };
                if col_sid != dst_sid {
                    return Some(err(
                        self,
                        "`write_col` destination column must belong to `dst_vec`".to_string(),
                    ));
                }
                let same_dst_var = match (&dst_vec.kind, &col_vec.kind) {
                    (TypedExprKind::Var(a), TypedExprKind::Var(b)) => a == b,
                    _ => false,
                };
                if !same_dst_var {
                    return Some(err(
                        self,
                        "`write_col` destination column must reference the same `dst_vec` variable".to_string(),
                    ));
                }
                let dst_fty = self.structs[dst_sid.0]
                    .fields
                    .get(dst_col_idx as usize)
                    .map(|(_, t)| t.clone())
                    .unwrap_or(Ty::Error);
                if elems[0] != Ty::Error {
                    self.expect_ty_match(
                        &dst_fty,
                        &elems[0],
                        stream.span,
                        "`SoaVec` write_col stream element",
                    );
                }
                Some(TypedExpr {
                    kind: TypedExprKind::SoaWriteCol {
                        stream: Box::new(stream),
                        dst_vec: Box::new(dst_vec),
                        dst_col: dst_col_idx,
                    },
                    ty: Ty::SoaVec(dst_elem),
                    span,
                })
            }
            "write_vec" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let stream = match self.try_check_fused_stream_expr(&args[0]) {
                    Some(s) => s,
                    None => self.check_expr(&args[0], None),
                };
                if matches!(stream.kind, TypedExprKind::Error) {
                    return Some(self.err_expr(span));
                }
                let stream_ty = self.resolve_ty(&stream.ty);
                let elems = match stream_ty {
                    Ty::FusedStream(elems) => elems,
                    _ => {
                        return Some(err(
                            self,
                            format!(
                                "`write_vec` expects a fused stream (`.map(...)` / `.zip(...).map(...)`), found `{}`",
                                self.ty_str(&stream.ty)
                            ),
                        ));
                    }
                };
                if Self::soa_stream_has_filter(&stream) {
                    return Some(err(
                        self,
                        "`.filter(...)` cannot be terminated with `.write_vec(...)` in Step 3; use `.fold(...)` or `.sum()` instead".to_string(),
                    ));
                }
                if elems.len() != 1 {
                    return Some(err(
                        self,
                        format!(
                            "`write_vec` expects a 1-element stream (add `.map(...)` before `.write_vec(...)`), found {}-element stream",
                            elems.len()
                        ),
                    ));
                }
                if !matches!(stream.kind, TypedExprKind::SoaMap { .. }) {
                    return Some(err(
                        self,
                        "`write_vec` expects a `.map(...)` stream chain".to_string(),
                    ));
                }
                let dst_vec = self.check_expr(&args[1], None);
                let Ty::Vec(dst_elem) = self.resolve_ty(&dst_vec.ty) else {
                    return Some(err(
                        self,
                        format!(
                            "`write_vec` expects `Vec[T]` as its destination vector, found `{}`",
                            self.ty_str(&dst_vec.ty)
                        ),
                    ));
                };
                let dst_elem_ty = self.resolve_ty(&dst_elem);
                if !Self::is_fused_vec_pod_ty(&dst_elem_ty) {
                    return Some(err(
                        self,
                        format!(
                            "`write_vec` supports only flat-POD scalar `Vec[T]` elements (`i32`, `i64`, `f32`, `f64`, `bool`), found `Vec[{}]`",
                            self.ty_str(&dst_elem_ty)
                        ),
                    ));
                }
                if elems[0] != Ty::Error {
                    self.expect_ty_match(
                        &dst_elem_ty,
                        &elems[0],
                        stream.span,
                        "`Vec` write_vec stream element",
                    );
                }
                Some(TypedExpr {
                    kind: TypedExprKind::SoaWriteVec {
                        stream: Box::new(stream),
                        dst_vec: Box::new(dst_vec),
                        elem_ty: dst_elem_ty,
                    },
                    ty: Ty::Vec(dst_elem),
                    span,
                })
            }
            "fma" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let x = self.check_expr(&args[0], None);
                let x_ty = self.resolve_ty(&x.ty);
                if !matches!(x_ty, Ty::F32 | Ty::F64 | Ty::Error) {
                    return Some(err(
                        self,
                        format!(
                            "`fma` expects `f32` or `f64` receiver, found `{}`",
                            self.ty_str(&x_ty)
                        ),
                    ));
                }
                let a = self.check_expr(&args[1], Some(&x_ty));
                let b = self.check_expr(&args[2], Some(&x_ty));
                if x_ty != Ty::Error {
                    self.expect_ty_match(&x_ty, &a.ty, a.span, "`fma` first argument");
                    self.expect_ty_match(&x_ty, &b.ty, b.span, "`fma` second argument");
                }
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::Fma,
                        args: vec![x, a, b],
                    },
                    ty: x_ty,
                    span,
                })
            }
            "select" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let cond = self.check_expr(&args[0], Some(&Ty::Bool));
                self.expect_ty_match(&Ty::Bool, &cond.ty, cond.span, "`select` condition");
                self.used_effects_stack.push(HashSet::new());
                let a = self.check_expr(&args[1], expected);
                let a_ty = self.resolve_ty(&a.ty);
                let b = self.check_expr(&args[2], Some(&a_ty));
                let used_effs = self.used_effects_stack.pop().unwrap_or_default();
                if !used_effs.is_empty() {
                    let mut eff_names: Vec<String> = used_effs.into_iter().collect();
                    eff_names.sort();
                    return Some(err(
                        self,
                        format!(
                            "`select` branches are evaluated eagerly and must be pure (effects not allowed: {})",
                            eff_names.join(", ")
                        ),
                    ));
                }
                if !matches!(
                    a_ty,
                    Ty::I32 | Ty::I64 | Ty::F32 | Ty::F64 | Ty::Bool | Ty::Error
                ) {
                    return Some(err(
                        self,
                        format!(
                            "`select` supports scalar POD types (`i32`, `i64`, `f32`, `f64`, `bool`), found `{}`",
                            self.ty_str(&a_ty)
                        ),
                    ));
                }
                if a_ty != Ty::Error {
                    self.expect_ty_match(&a_ty, &b.ty, b.span, "`select` else branch");
                }
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::Select,
                        args: vec![cond, a, b],
                    },
                    ty: a_ty,
                    span,
                })
            }
            "rsqrt_approx" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let x = self.check_expr(&args[0], None);
                let x_ty = self.resolve_ty(&x.ty);
                if !matches!(x_ty, Ty::F32 | Ty::F64 | Ty::Error) {
                    return Some(err(
                        self,
                        format!(
                            "`rsqrt_approx` expects `f32` or `f64` receiver, found `{}`",
                            self.ty_str(&x_ty)
                        ),
                    ));
                }
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::RsqrtApprox,
                        args: vec![x],
                    },
                    ty: x_ty,
                    span,
                })
            }
            "sum_reassoc" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let stream = match self.try_check_fused_stream_expr(&args[0]) {
                    Some(s) => s,
                    None => self.check_expr(&args[0], None),
                };
                if matches!(stream.kind, TypedExprKind::Error) {
                    return Some(self.err_expr(span));
                }
                Some(self.finish_soa_stream_sum_inner(stream, true, span))
            }
            _ => None,
        }
    }

    fn is_fused_vec_pod_ty(ty: &Ty) -> bool {
        matches!(ty, Ty::I32 | Ty::I64 | Ty::F32 | Ty::F64 | Ty::Bool)
    }

    fn split_ufcs_call(expr: &Expr) -> Option<(&str, Vec<&Expr>)> {
        let ExprKind::Call { callee, args, .. } = &expr.kind else {
            return None;
        };
        match &callee.kind {
            ExprKind::FieldAccess { base, field } => {
                let mut all = Vec::with_capacity(args.len() + 1);
                all.push(base.as_ref());
                all.extend(args.iter());
                Some((field.as_str(), all))
            }
            ExprKind::Var(name) => Some((name.as_str(), args.iter().collect())),
            _ => None,
        }
    }

    /// Returns `true` when `expr` is a raw UFCS stream chain that unambiguously targets the
    /// compile-time fusion engine (multi-arg `.zip(...).filter/map(|a, b, ...| ...)` or an
    /// `i64` half-open `start..end` range chain with `.map`/`.filter`).
    fn is_multi_arg_zip_or_i64_range_stream(expr: &Expr, _probed_ty: &Ty) -> bool {
        let mut cur = expr;
        let mut saw_multi_arg_lambda = false;
        let mut saw_zip = false;
        while let Some((name, args)) = Self::split_ufcs_call(cur) {
            match name {
                "map" | "filter" if args.len() == 2 => {
                    if let ExprKind::Lambda(lam) = &args[1].kind
                        && lam.params.len() >= 2
                    {
                        saw_multi_arg_lambda = true;
                    }
                    cur = args[0];
                }
                "zip" if args.len() == 2 => {
                    saw_zip = true;
                    cur = args[0];
                }
                _ => return false,
            }
        }
        if saw_zip && saw_multi_arg_lambda {
            return true;
        }
        // Also route pure half-open `i64` `start..end` chains (e.g., `(0..n).map(|i| i * i).sum()`).
        matches!(
            cur.kind,
            ExprKind::Range {
                inclusive: false,
                ..
            }
        )
    }

    /// Checks a single fused stream source (`SoaCol`, flat-POD `Vec[T]`, or half-open `Range[i64]`).
    fn check_fused_source_elem_ty(&mut self, te: &TypedExpr) -> Result<Ty, String> {
        match self.resolve_ty(&te.ty) {
            Ty::SoaCol(sid, col) => {
                if !matches!(te.kind, TypedExprKind::SoaColAccess { .. }) {
                    return Err("`SoaVec` column handle is transient and cannot be aliased".to_string());
                }
                Ok(self.soa_col_elem_ty(sid, col))
            }
            Ty::Vec(elem) => {
                let et = self.resolve_ty(&elem);
                if Self::is_fused_vec_pod_ty(&et) {
                    Ok(et)
                } else {
                    Err(format!(
                        "fused stream supports only flat-POD scalar `Vec[T]` elements (`i32`, `i64`, `f32`, `f64`, `bool`), found `Vec[{}]`",
                        self.ty_str(&et)
                    ))
                }
            }
            Ty::Range(elem) => {
                let et = self.resolve_ty(&elem);
                if et == Ty::I64 && matches!(te.kind, TypedExprKind::Range { inclusive: false, .. }) {
                    Ok(Ty::I64)
                } else {
                    Err(format!(
                        "fused stream supports only half-open `i64` `start..end` ranges, found `Range[{}]`",
                        self.ty_str(&et)
                    ))
                }
            }
            other => Err(format!(
                "fused stream expects a `SoaVec` column, flat-POD `Vec[T]`, or `i64` `start..end` range, found `{}`",
                self.ty_str(&other)
            )),
        }
    }

    /// Parses and typechecks a raw UFCS stream chain rooted in `SoaCol`, flat-POD `Vec[T]`,
    /// or half-open `Range[i64]` directly into `SoaZip` / `SoaMap` / `SoaFilter` nodes without
    /// altering existing eager `Vec` / `Traversal` behavior outside fused sinks.
    fn try_check_fused_stream_expr(&mut self, expr: &Expr) -> Option<TypedExpr> {
        let diag_snap = self.diagnostics.len();
        let tv_snap = self.ty_vars.clone();
        let recipe_snap = self.recipe_binding_scopes.clone();
        let recipe_id_snap = self.next_recipe_id;
        let res = self.check_fused_stream_expr_inner(expr);
        if res.is_none() {
            self.diagnostics.truncate(diag_snap);
            self.ty_vars = tv_snap;
            self.recipe_binding_scopes = recipe_snap;
            self.next_recipe_id = recipe_id_snap;
        }
        res
    }

    fn is_ufcs_stream_op(expr: &Expr) -> bool {
        matches!(
            Self::split_ufcs_call(expr),
            Some(("zip" | "map" | "filter", ref args)) if args.len() == 2
        )
    }

    fn check_fused_stream_expr_inner(&mut self, expr: &Expr) -> Option<TypedExpr> {
        let (name, args) = Self::split_ufcs_call(expr)?;
        let span = expr.span;
        match name {
            "zip" if args.len() == 2 => {
                let left = self
                    .check_fused_stream_expr_inner(args[0])
                    .unwrap_or_else(|| self.check_expr(args[0], None));
                let left_cols = match self.resolve_ty(&left.ty) {
                    Ty::FusedStream(cols) => {
                        if !matches!(left.kind, TypedExprKind::SoaZip { .. }) {
                            self.diagnostics.push(self.diag(
                                E0208_INVALID_OPERATION,
                                "cannot call `.zip(...)` after `.map(...)` or `.filter(...)` on a fused stream; chain `.zip(...)` first".to_string(),
                                span,
                            ));
                            return Some(self.err_expr(span));
                        }
                        cols
                    }
                    _ => match self.check_fused_source_elem_ty(&left) {
                        Ok(ty) => vec![ty],
                        Err(msg) => {
                            self.diagnostics.push(self.diag(E0208_INVALID_OPERATION, msg, args[0].span));
                            return Some(self.err_expr(span));
                        }
                    },
                };
                let right = self.check_expr(args[1], None);
                let right_ty = match self.check_fused_source_elem_ty(&right) {
                    Ok(ty) => ty,
                    Err(msg) => {
                        self.diagnostics.push(self.diag(E0208_INVALID_OPERATION, msg, args[1].span));
                        return Some(self.err_expr(span));
                    }
                };
                if left_cols.len() + 1 > 4 {
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        format!(
                            "fused `.zip(...)` supports at most 4 sources, found {}",
                            left_cols.len() + 1
                        ),
                        span,
                    ));
                    return Some(self.err_expr(span));
                }
                let mut cols = left_cols;
                cols.push(right_ty);
                Some(TypedExpr {
                    kind: TypedExprKind::SoaZip {
                        left: Box::new(left),
                        right: Box::new(right),
                    },
                    ty: Ty::FusedStream(cols),
                    span,
                })
            }
            "map" if args.len() == 2 => {
                let input = match self.check_fused_stream_expr_inner(args[0]) {
                    Some(te) => te,
                    None if Self::is_ufcs_stream_op(args[0]) => return None,
                    None => self.check_expr(args[0], None),
                };
                let param_tys = match self.resolve_ty(&input.ty) {
                    Ty::FusedStream(cols) => cols,
                    _ => match self.check_fused_source_elem_ty(&input) {
                        Ok(ty) => vec![ty],
                        Err(msg) => {
                            // If this is a non-POD `Vec[String]` inside `write_vec`, report it clearly.
                            if matches!(self.resolve_ty(&input.ty), Ty::Vec(_)) {
                                self.diagnostics.push(self.diag(E0208_INVALID_OPERATION, msg, args[0].span));
                                return Some(self.err_expr(span));
                            }
                            return None;
                        }
                    },
                };
                let ExprKind::Lambda(lam) = &args[1].kind else {
                    self.diagnostics.push(self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "fused stream `.map(...)` expects a {}-parameter lambda `|...| ...`",
                            param_tys.len()
                        ),
                        args[1].span,
                    ));
                    return Some(self.err_expr(span));
                };
                if lam.params.len() != param_tys.len() {
                    self.diagnostics.push(self.diag(
                        E0206_ARITY_MISMATCH,
                        format!(
                            "fused stream `.map(...)` lambda expects {} parameter(s), found {}",
                            param_tys.len(),
                            lam.params.len()
                        ),
                        args[1].span,
                    ));
                    return Some(self.err_expr(span));
                }
                let captures = crate::closure::collect_lambda_free_vars(self, lam);
                self.used_effects_stack.push(HashSet::new());
                let typed_lam = self.check_lambda(lam, param_tys, None, false);
                let used_effs = self.used_effects_stack.pop().unwrap_or_default();
                if !used_effs.is_empty() {
                    let mut eff_names: Vec<String> = used_effs.into_iter().collect();
                    eff_names.sort();
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        format!(
                            "fused stream `.map(...)` closure must be pure (effects not allowed: {})",
                            eff_names.join(", ")
                        ),
                        args[1].span,
                    ));
                    return Some(self.err_expr(span));
                }
                let out_ty = self.resolve_ty(&typed_lam.body.ty);
                Some(TypedExpr {
                    kind: TypedExprKind::SoaMap {
                        input: Box::new(input),
                        body: Box::new(typed_lam),
                        captures,
                    },
                    ty: Ty::FusedStream(vec![out_ty]),
                    span,
                })
            }
            "filter" if args.len() == 2 => {
                let input = match self.check_fused_stream_expr_inner(args[0]) {
                    Some(te) => te,
                    None if Self::is_ufcs_stream_op(args[0]) => return None,
                    None => self.check_expr(args[0], None),
                };
                let param_tys = match self.resolve_ty(&input.ty) {
                    Ty::FusedStream(cols) => cols,
                    _ => match self.check_fused_source_elem_ty(&input) {
                        Ok(ty) => vec![ty],
                        Err(msg) => {
                            if matches!(self.resolve_ty(&input.ty), Ty::Vec(_)) {
                                self.diagnostics.push(self.diag(E0208_INVALID_OPERATION, msg, args[0].span));
                                return Some(self.err_expr(span));
                            }
                            return None;
                        }
                    },
                };
                let ExprKind::Lambda(lam) = &args[1].kind else {
                    self.diagnostics.push(self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "fused stream `.filter(...)` expects a {}-parameter lambda `|...| ...`",
                            param_tys.len()
                        ),
                        args[1].span,
                    ));
                    return Some(self.err_expr(span));
                };
                if lam.params.len() != param_tys.len() {
                    self.diagnostics.push(self.diag(
                        E0206_ARITY_MISMATCH,
                        format!(
                            "fused stream `.filter(...)` lambda expects {} parameter(s), found {}",
                            param_tys.len(),
                            lam.params.len()
                        ),
                        args[1].span,
                    ));
                    return Some(self.err_expr(span));
                }
                let captures = crate::closure::collect_lambda_free_vars(self, lam);
                self.used_effects_stack.push(HashSet::new());
                let typed_lam = self.check_lambda(lam, param_tys.clone(), Some(&Ty::Bool), false);
                let used_effs = self.used_effects_stack.pop().unwrap_or_default();
                if !used_effs.is_empty() {
                    let mut eff_names: Vec<String> = used_effs.into_iter().collect();
                    eff_names.sort();
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        format!(
                            "fused stream `.filter(...)` closure must be pure (effects not allowed: {})",
                            eff_names.join(", ")
                        ),
                        args[1].span,
                    ));
                    return Some(self.err_expr(span));
                }
                if typed_lam.body.ty != Ty::Error {
                    self.expect_ty_match(
                        &Ty::Bool,
                        &typed_lam.body.ty,
                        typed_lam.body.span,
                        "fused stream `.filter(...)` predicate",
                    );
                }
                Some(TypedExpr {
                    kind: TypedExprKind::SoaFilter {
                        input: Box::new(input),
                        pred: Box::new(typed_lam),
                        captures,
                    },
                    ty: Ty::FusedStream(param_tys),
                    span,
                })
            }
            _ => None,
        }
    }

    fn soa_col_elem_ty(&self, sid: TypeId, col: u32) -> Ty {
        self.structs[sid.0]
            .fields
            .get(col as usize)
            .map(|(_, t)| t.clone())
            .unwrap_or(Ty::Error)
    }

    fn check_soa_stream_zip(&mut self, args: &[Expr], span: Span) -> TypedExpr {
        let left = self.check_expr(&args[0], None);
        let right = self.check_expr(&args[1], None);
        let left_cols = match self.resolve_ty(&left.ty) {
            Ty::FusedStream(cols) => {
                if !matches!(left.kind, TypedExprKind::SoaZip { .. }) {
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        "cannot call `.zip(...)` after `.map(...)` or `.filter(...)` on a `SoaVec` stream; chain `.zip(...)` first".to_string(),
                        span,
                    ));
                    return self.err_expr(span);
                }
                cols
            }
            _ => match self.check_fused_source_elem_ty(&left) {
                Ok(ty) => vec![ty],
                Err(msg) => {
                    self.diagnostics.push(self.diag(E0208_INVALID_OPERATION, msg, args[0].span));
                    return self.err_expr(span);
                }
            },
        };
        let right_col_ty = match self.check_fused_source_elem_ty(&right) {
            Ok(ty) => ty,
            Err(msg) => {
                self.diagnostics.push(self.diag(E0208_INVALID_OPERATION, msg, args[1].span));
                return self.err_expr(span);
            }
        };
        if left_cols.len() + 1 > 4 {
            self.diagnostics.push(self.diag(
                E0208_INVALID_OPERATION,
                format!(
                    "fused `.zip(...)` supports at most 4 sources, found {}",
                    left_cols.len() + 1
                ),
                span,
            ));
            return self.err_expr(span);
        }
        let mut cols = left_cols;
        cols.push(right_col_ty);
        TypedExpr {
            kind: TypedExprKind::SoaZip {
                left: Box::new(left),
                right: Box::new(right),
            },
            ty: Ty::FusedStream(cols),
            span,
        }
    }

    fn check_soa_stream_map(&mut self, args: &[Expr], span: Span) -> TypedExpr {
        let input = self.check_expr(&args[0], None);
        let param_tys = match self.resolve_ty(&input.ty) {
            Ty::SoaCol(sid, col) => {
                if !matches!(input.kind, TypedExprKind::SoaColAccess { .. }) {
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        "`SoaVec` column handle is transient and cannot be aliased before `.map(...)`".to_string(),
                        span,
                    ));
                    return self.err_expr(span);
                }
                vec![self.soa_col_elem_ty(sid, col)]
            }
            Ty::FusedStream(cols) => cols,
            other => {
                self.diagnostics.push(self.diag(
                    E0202_TYPE_MISMATCH,
                    format!(
                        "`.map(...)` on `SoaVec` expects a column handle or stream, found `{}`",
                        self.ty_str(&other)
                    ),
                    args[0].span,
                ));
                return self.err_expr(span);
            }
        };
        let ExprKind::Lambda(lam) = &args[1].kind else {
            self.diagnostics.push(self.diag(
                E0202_TYPE_MISMATCH,
                format!(
                    "`SoaVec` stream `.map(...)` expects a {}-parameter lambda `|...| ...`",
                    param_tys.len()
                ),
                args[1].span,
            ));
            return self.err_expr(span);
        };
        if lam.params.len() != param_tys.len() {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`SoaVec` stream `.map(...)` lambda expects {} parameter(s), found {}",
                    param_tys.len(),
                    lam.params.len()
                ),
                args[1].span,
            ));
            return self.err_expr(span);
        }
        let captures = crate::closure::collect_lambda_free_vars(self, lam);
        self.used_effects_stack.push(HashSet::new());
        let typed_lam = self.check_lambda(lam, param_tys, None, false);
        let used_effs = self.used_effects_stack.pop().unwrap_or_default();
        if !used_effs.is_empty() {
            let mut eff_names: Vec<String> = used_effs.into_iter().collect();
            eff_names.sort();
            self.diagnostics.push(self.diag(
                E0208_INVALID_OPERATION,
                format!(
                    "`SoaVec` stream `.map(...)` closure must be pure (effects not allowed: {})",
                    eff_names.join(", ")
                ),
                args[1].span,
            ));
            return self.err_expr(span);
        }
        let out_ty = self.resolve_ty(&typed_lam.body.ty);
        TypedExpr {
            kind: TypedExprKind::SoaMap {
                input: Box::new(input),
                body: Box::new(typed_lam),
                captures,
            },
            ty: Ty::FusedStream(vec![out_ty]),
            span,
        }
    }

    fn soa_stream_has_filter(expr: &TypedExpr) -> bool {
        match &expr.kind {
            TypedExprKind::SoaFilter { .. } => true,
            TypedExprKind::SoaMap { input, .. } => Self::soa_stream_has_filter(input),
            TypedExprKind::SoaZip { left, right } => {
                Self::soa_stream_has_filter(left) || Self::soa_stream_has_filter(right)
            }
            _ => false,
        }
    }

    fn check_soa_stream_filter(&mut self, args: &[Expr], span: Span) -> TypedExpr {
        let input = self.check_expr(&args[0], None);
        let param_tys = match self.resolve_ty(&input.ty) {
            Ty::SoaCol(sid, col) => {
                if !matches!(input.kind, TypedExprKind::SoaColAccess { .. }) {
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        "`SoaVec` column handle is transient and cannot be aliased before `.filter(...)`".to_string(),
                        span,
                    ));
                    return self.err_expr(span);
                }
                vec![self.soa_col_elem_ty(sid, col)]
            }
            Ty::FusedStream(cols) => cols,
            other => {
                self.diagnostics.push(self.diag(
                    E0202_TYPE_MISMATCH,
                    format!(
                        "`.filter(...)` on `SoaVec` expects a column handle or stream, found `{}`",
                        self.ty_str(&other)
                    ),
                    args[0].span,
                ));
                return self.err_expr(span);
            }
        };
        let ExprKind::Lambda(lam) = &args[1].kind else {
            self.diagnostics.push(self.diag(
                E0202_TYPE_MISMATCH,
                format!(
                    "`SoaVec` stream `.filter(...)` expects a {}-parameter lambda `|...| ...`",
                    param_tys.len()
                ),
                args[1].span,
            ));
            return self.err_expr(span);
        };
        if lam.params.len() != param_tys.len() {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`SoaVec` stream `.filter(...)` lambda expects {} parameter(s), found {}",
                    param_tys.len(),
                    lam.params.len()
                ),
                args[1].span,
            ));
            return self.err_expr(span);
        }
        let captures = crate::closure::collect_lambda_free_vars(self, lam);
        self.used_effects_stack.push(HashSet::new());
        let typed_lam = self.check_lambda(lam, param_tys.clone(), Some(&Ty::Bool), false);
        let used_effs = self.used_effects_stack.pop().unwrap_or_default();
        if !used_effs.is_empty() {
            let mut eff_names: Vec<String> = used_effs.into_iter().collect();
            eff_names.sort();
            self.diagnostics.push(self.diag(
                E0208_INVALID_OPERATION,
                format!(
                    "`SoaVec` stream `.filter(...)` closure must be pure (effects not allowed: {})",
                    eff_names.join(", ")
                ),
                args[1].span,
            ));
            return self.err_expr(span);
        }
        if typed_lam.body.ty != Ty::Error {
            self.expect_ty_match(
                &Ty::Bool,
                &typed_lam.body.ty,
                typed_lam.body.span,
                "`SoaVec` stream `.filter(...)` predicate",
            );
        }
        TypedExpr {
            kind: TypedExprKind::SoaFilter {
                input: Box::new(input),
                pred: Box::new(typed_lam),
                captures,
            },
            ty: Ty::FusedStream(param_tys),
            span,
        }
    }

    fn check_soa_stream_fold(
        &mut self,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let stream = self.check_expr(&args[0], None);
        self.finish_soa_stream_fold(stream, args, expected, span)
    }

    fn finish_soa_stream_fold(
        &mut self,
        stream: TypedExpr,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let elem_ty = match self.resolve_ty(&stream.ty) {
            Ty::SoaCol(sid, col) => {
                if !matches!(stream.kind, TypedExprKind::SoaColAccess { .. }) {
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        "`SoaVec` column handle is transient and cannot be aliased before `.fold(...)`".to_string(),
                        span,
                    ));
                    return self.err_expr(span);
                }
                self.soa_col_elem_ty(sid, col)
            }
            Ty::FusedStream(cols) => {
                if cols.len() != 1 {
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        format!(
                            "fused stream `.fold(...)` expects a 1-element stream (add `.map(...)` before `.fold(...)`), found {}-element stream",
                            cols.len()
                        ),
                        span,
                    ));
                    return self.err_expr(span);
                }
                cols.into_iter().next().unwrap()
            }
            other => {
                self.diagnostics.push(self.diag(
                    E0202_TYPE_MISMATCH,
                    format!(
                        "`.fold(...)` on `SoaVec` expects a column handle or stream, found `{}`",
                        self.ty_str(&other)
                    ),
                    args[0].span,
                ));
                return self.err_expr(span);
            }
        };
        let init = self.check_expr(&args[1], expected);
        let acc_ty = self.resolve_ty(&init.ty);
        if !matches!(
            acc_ty,
            Ty::I32 | Ty::I64 | Ty::F32 | Ty::F64 | Ty::Bool | Ty::Error
        ) {
            self.diagnostics.push(self.diag(
                E0208_INVALID_OPERATION,
                format!(
                    "`SoaVec` stream `.fold(...)` supports scalar POD accumulators (`i32`, `i64`, `f32`, `f64`, `bool`), found `{}`",
                    self.ty_str(&acc_ty)
                ),
                init.span,
            ));
            return self.err_expr(span);
        }
        let ExprKind::Lambda(lam) = &args[2].kind else {
            self.diagnostics.push(self.diag(
                E0202_TYPE_MISMATCH,
                "`SoaVec` stream `.fold(...)` expects a 2-parameter lambda `|acc, v| ...`".to_string(),
                args[2].span,
            ));
            return self.err_expr(span);
        };
        if lam.params.len() != 2 {
            self.diagnostics.push(self.diag(
                E0206_ARITY_MISMATCH,
                format!(
                    "`SoaVec` stream `.fold(...)` lambda expects 2 parameters (acc, v), found {}",
                    lam.params.len()
                ),
                args[2].span,
            ));
            return self.err_expr(span);
        }
        let captures = crate::closure::collect_lambda_free_vars(self, lam);
        self.used_effects_stack.push(HashSet::new());
        let typed_lam = self.check_lambda(lam, vec![acc_ty.clone(), elem_ty], Some(&acc_ty), false);
        let used_effs = self.used_effects_stack.pop().unwrap_or_default();
        if !used_effs.is_empty() {
            let mut eff_names: Vec<String> = used_effs.into_iter().collect();
            eff_names.sort();
            self.diagnostics.push(self.diag(
                E0208_INVALID_OPERATION,
                format!(
                    "`SoaVec` stream `.fold(...)` closure must be pure (effects not allowed: {})",
                    eff_names.join(", ")
                ),
                args[2].span,
            ));
            return self.err_expr(span);
        }
        if typed_lam.body.ty != Ty::Error {
            self.expect_ty_match(
                &acc_ty,
                &typed_lam.body.ty,
                typed_lam.body.span,
                "`SoaVec` stream `.fold(...)` accumulator result",
            );
        }
        TypedExpr {
            kind: TypedExprKind::SoaFold {
                stream: Box::new(stream),
                init: Box::new(init),
                step: Box::new(typed_lam),
                captures,
                reassoc: false,
            },
            ty: acc_ty,
            span,
        }
    }

    fn check_soa_stream_sum(&mut self, args: &[Expr], span: Span) -> TypedExpr {
        let stream = self.check_expr(&args[0], None);
        self.finish_soa_stream_sum(stream, span)
    }

    fn finish_soa_stream_sum(&mut self, stream: TypedExpr, span: Span) -> TypedExpr {
        self.finish_soa_stream_sum_inner(stream, false, span)
    }

    fn finish_soa_stream_sum_inner(
        &mut self,
        stream: TypedExpr,
        reassoc: bool,
        span: Span,
    ) -> TypedExpr {
        let op_name = if reassoc { "sum_reassoc" } else { "sum" };
        let elem_ty = match self.resolve_ty(&stream.ty) {
            Ty::SoaCol(sid, col) => {
                if !matches!(stream.kind, TypedExprKind::SoaColAccess { .. }) {
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        format!("`SoaVec` column handle is transient and cannot be aliased before `.{op_name}()`"),
                        span,
                    ));
                    return self.err_expr(span);
                }
                self.soa_col_elem_ty(sid, col)
            }
            Ty::FusedStream(cols) => {
                if cols.len() != 1 {
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        format!(
                            "fused stream `.{op_name}()` expects a 1-element stream (add `.map(...)` before `.{op_name}()`), found {}-element stream",
                            cols.len()
                        ),
                        span,
                    ));
                    return self.err_expr(span);
                }
                cols.into_iter().next().unwrap()
            }
            Ty::Vec(elem) if reassoc => {
                let et = self.resolve_ty(&elem);
                if matches!(et, Ty::F32 | Ty::F64) {
                    et
                } else {
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        format!(
                            "`.sum_reassoc()` supports only `f32` or `f64` streams, found `Vec[{}]`",
                            self.ty_str(&et)
                        ),
                        stream.span,
                    ));
                    return self.err_expr(span);
                }
            }
            other => {
                self.diagnostics.push(self.diag(
                    E0202_TYPE_MISMATCH,
                    format!(
                        "`.{op_name}()` expects a fused stream, found `{}`",
                        self.ty_str(&other)
                    ),
                    stream.span,
                ));
                return self.err_expr(span);
            }
        };
        let init_kind = if reassoc {
            match elem_ty {
                Ty::F32 | Ty::F64 => TypedExprKind::FloatLit(0.0),
                other => {
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        format!(
                            "`.sum_reassoc()` supports only `f32` or `f64` streams, found `{}`",
                            self.ty_str(&other)
                        ),
                        span,
                    ));
                    return self.err_expr(span);
                }
            }
        } else {
            match elem_ty {
                Ty::I32 | Ty::I64 => TypedExprKind::IntLit(0),
                Ty::F32 | Ty::F64 => TypedExprKind::FloatLit(0.0),
                other => {
                    self.diagnostics.push(self.diag(
                        E0208_INVALID_OPERATION,
                        format!(
                            "`SoaVec` stream `.sum()` supports numeric scalar columns (`i32`, `i64`, `f32`, `f64`), found `{}`",
                            self.ty_str(&other)
                        ),
                        span,
                    ));
                    return self.err_expr(span);
                }
            }
        };
        let init = TypedExpr {
            kind: init_kind,
            ty: elem_ty.clone(),
            span,
        };
        let acc_name = "__soa_sum_acc".to_string();
        let elem_name = "__soa_sum_elem".to_string();
        let add_expr = TypedExpr {
            kind: TypedExprKind::Binary {
                op: BinaryOp::Add,
                lhs: Box::new(TypedExpr {
                    kind: TypedExprKind::Var(acc_name.clone()),
                    ty: elem_ty.clone(),
                    span,
                }),
                rhs: Box::new(TypedExpr {
                    kind: TypedExprKind::Var(elem_name.clone()),
                    ty: elem_ty.clone(),
                    span,
                }),
            },
            ty: elem_ty.clone(),
            span,
        };
        let step = TypedLambda {
            params: vec![(acc_name, elem_ty.clone()), (elem_name, elem_ty.clone())],
            body: TypedBlock {
                stmts: Vec::new(),
                tail: Some(Box::new(add_expr)),
                ty: elem_ty.clone(),
                span,
            },
            span,
        };
        TypedExpr {
            kind: TypedExprKind::SoaFold {
                stream: Box::new(stream),
                init: Box::new(init),
                step: Box::new(step),
                captures: Vec::new(),
                reassoc,
            },
            ty: elem_ty,
            span,
        }
    }

    #[inline(never)]
    fn try_check_grid_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        match name {
            "grid::new" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                if !type_args.is_empty() && type_args.len() != 1 {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "`grid::new` expects 1 type argument, found {}",
                                type_args.len()
                            ),
                            span,
                        )
                        .with_expected("1")
                        .with_actual(type_args.len().to_string()),
                    );
                    return Some(self.err_expr(span));
                }
                let width = self.check_expr(&args[0], Some(&Ty::Usize));
                let height = self.check_expr(&args[1], Some(&Ty::Usize));
                let explicit_elem = type_args.first().map(|ta| self.resolve_type_expr(ta));
                let exp_elem = explicit_elem.as_ref().or(match expected {
                    Some(Ty::Grid(t)) => Some(t.as_ref()),
                    _ => None,
                });
                let fill = self.check_expr(&args[2], exp_elem);
                if let Some(ref exp) = explicit_elem {
                    self.expect_ty_match(exp, &fill.ty, fill.span, "`grid::new` fill");
                }
                let elem = explicit_elem.unwrap_or_else(|| fill.ty.clone());
                self.reject_fn_ty_in_map(&elem, "Grid", "element", span);
                self.expect_ty_match(&Ty::Usize, &width.ty, width.span, "`grid::new` width");
                self.expect_ty_match(&Ty::Usize, &height.ty, height.span, "`grid::new` height");
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::GridNew,
                        args: vec![width, height, fill],
                    },
                    ty: Ty::Grid(Box::new(elem)),
                    span,
                })
            }
            "grid::width" | "grid::height" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let g = self.check_expr(&args[0], None);
                if matches!(g.ty, Ty::Grid(_)) {
                    let op = if name == "grid::width" {
                        IntrinsicOp::GridWidth
                    } else {
                        IntrinsicOp::GridHeight
                    };
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall { op, args: vec![g] },
                        ty: Ty::Usize,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!("`{name}` expects `Grid[T]`, found `{}`", self.ty_str(&g.ty)),
                    ))
                }
            }
            "grid::get" => {
                if !self.check_arity(name, args, 3, span) {
                    return Some(self.err_expr(span));
                }
                let g = self.check_expr(&args[0], None);
                let x = self.check_expr(&args[1], Some(&Ty::Usize));
                let y = self.check_expr(&args[2], Some(&Ty::Usize));
                self.expect_ty_match(&Ty::Usize, &x.ty, x.span, "`grid::get` x");
                self.expect_ty_match(&Ty::Usize, &y.ty, y.span, "`grid::get` y");
                if let Ty::Grid(elem) = g.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::GridGet,
                            args: vec![g, x, y],
                        },
                        ty: Ty::Option(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`grid::get` expects `Grid[T]`, found `{}`",
                            self.ty_str(&g.ty)
                        ),
                    ))
                }
            }
            "grid::set" => {
                if !self.check_arity(name, args, 4, span) {
                    return Some(self.err_expr(span));
                }
                let g = self.check_expr(&args[0], None);
                let x = self.check_expr(&args[1], Some(&Ty::Usize));
                let y = self.check_expr(&args[2], Some(&Ty::Usize));
                self.expect_ty_match(&Ty::Usize, &x.ty, x.span, "`grid::set` x");
                self.expect_ty_match(&Ty::Usize, &y.ty, y.span, "`grid::set` y");
                if let Ty::Grid(elem) = g.ty.clone() {
                    let val = self.check_expr(&args[3], Some(&elem));
                    self.expect_ty_match(&elem, &val.ty, val.span, "`grid::set` value");
                    self.reject_fn_ty_in_map(&elem, "Grid", "element", val.span);
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::GridSet,
                            args: vec![g, x, y, val],
                        },
                        ty: Ty::Grid(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`grid::set` expects `Grid[T]`, found `{}`",
                            self.ty_str(&g.ty)
                        ),
                    ))
                }
            }

            "grid::coords" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let g = self.check_expr(&args[0], None);
                if matches!(g.ty, Ty::Grid(_)) {
                    let pair_ty = Ty::Tuple(vec![Ty::Usize, Ty::Usize]);
                    let trav = TypedExpr {
                        kind: TypedExprKind::Traversal(TypedTraversal::GridCoords {
                            grid: Box::new(g),
                        }),
                        ty: Ty::Vec(Box::new(pair_ty.clone())),
                        span,
                    };
                    Some(self.wrap_collected_for_expected(trav, &pair_ty, expected, span))
                } else {
                    Some(err(
                        self,
                        format!(
                            "`grid::coords` expects `Grid[T]`, found `{}`",
                            self.ty_str(&g.ty)
                        ),
                    ))
                }
            }
            "grid::entries" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let g = self.check_expr(&args[0], None);
                if let Ty::Grid(elem) = g.ty.clone() {
                    let triple_ty = Ty::Tuple(vec![Ty::Usize, Ty::Usize, *elem]);
                    let trav = TypedExpr {
                        kind: TypedExprKind::Traversal(TypedTraversal::GridEntries {
                            grid: Box::new(g),
                        }),
                        ty: Ty::Vec(Box::new(triple_ty.clone())),
                        span,
                    };
                    Some(self.wrap_collected_for_expected(trav, &triple_ty, expected, span))
                } else {
                    Some(err(
                        self,
                        format!(
                            "`grid::entries` expects `Grid[T]`, found `{}`",
                            self.ty_str(&g.ty)
                        ),
                    ))
                }
            }
            _ => None,
        }
    }

    #[inline(never)]
    fn try_check_nonempty_intrinsic(
        &mut self,
        name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> Option<TypedExpr> {
        let err = |this: &mut Self, msg: String| {
            this.diagnostics
                .push(this.diag(E0202_TYPE_MISMATCH, msg, span));
            TypedExpr {
                kind: TypedExprKind::Error,
                ty: Ty::Error,
                span,
            }
        };
        let _ = type_args;
        match name {
            "nonempty::new" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let exp_elem = match expected {
                    Some(Ty::NonEmpty(t)) => Some(t.as_ref()),
                    _ => None,
                };
                let head = self.check_expr(&args[0], exp_elem);
                let elem = head.ty.clone();
                let tail = self.check_expr(&args[1], Some(&Ty::Vec(Box::new(elem.clone()))));
                self.expect_ty_match(
                    &Ty::Vec(Box::new(elem.clone())),
                    &tail.ty,
                    tail.span,
                    "`nonempty::new` tail",
                );
                Some(TypedExpr {
                    kind: TypedExprKind::IntrinsicCall {
                        op: IntrinsicOp::NonEmptyNew,
                        args: vec![head, tail],
                    },
                    ty: Ty::NonEmpty(Box::new(elem)),
                    span,
                })
            }
            "nonempty::from_vec" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let v_exp = Ty::Vec(Box::new(Ty::Unknown));
                let v = self.check_expr(&args[0], Some(&v_exp));
                if let Ty::Vec(elem) = v.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::NonEmptyFromVec,
                            args: vec![v],
                        },
                        ty: Ty::Option(Box::new(Ty::NonEmpty(elem))),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`nonempty::from_vec` expects `Vec[T]`, found `{}`",
                            self.ty_str(&v.ty)
                        ),
                    ))
                }
            }
            "nonempty::head" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let ne = self.check_expr(&args[0], None);
                if let Ty::NonEmpty(elem) = ne.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::NonEmptyHead,
                            args: vec![ne],
                        },
                        ty: *elem,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`nonempty::head` expects `NonEmpty[T]`, found `{}`",
                            self.ty_str(&ne.ty)
                        ),
                    ))
                }
            }
            "nonempty::len" => {
                if !self.check_arity(name, args, 1, span) {
                    return Some(self.err_expr(span));
                }
                let ne = self.check_expr(&args[0], None);
                if matches!(ne.ty, Ty::NonEmpty(_)) {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::NonEmptyLen,
                            args: vec![ne],
                        },
                        ty: Ty::Usize,
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`nonempty::len` expects `NonEmpty[T]`, found `{}`",
                            self.ty_str(&ne.ty)
                        ),
                    ))
                }
            }
            "nonempty::push" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let ne = self.check_expr(&args[0], None);
                if let Ty::NonEmpty(elem) = ne.ty.clone() {
                    let x = self.check_expr(&args[1], Some(&elem));
                    self.expect_ty_match(&elem, &x.ty, x.span, "`nonempty::push` element");
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::NonEmptyPush,
                            args: vec![ne, x],
                        },
                        ty: Ty::NonEmpty(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`nonempty::push` expects `NonEmpty[T]`, found `{}`",
                            self.ty_str(&ne.ty)
                        ),
                    ))
                }
            }
            "nonempty::get" => {
                if !self.check_arity(name, args, 2, span) {
                    return Some(self.err_expr(span));
                }
                let ne = self.check_expr(&args[0], None);
                let idx = self.check_expr(&args[1], Some(&Ty::Usize));
                self.expect_ty_match(&Ty::Usize, &idx.ty, idx.span, "`nonempty::get` index");
                if let Ty::NonEmpty(elem) = ne.ty.clone() {
                    Some(TypedExpr {
                        kind: TypedExprKind::IntrinsicCall {
                            op: IntrinsicOp::NonEmptyGet,
                            args: vec![ne, idx],
                        },
                        ty: Ty::Option(elem),
                        span,
                    })
                } else {
                    Some(err(
                        self,
                        format!(
                            "`nonempty::get` expects `NonEmpty[T]`, found `{}`",
                            self.ty_str(&ne.ty)
                        ),
                    ))
                }
            }
            _ => None,
        }
    }

    pub(crate) fn check_arity(
        &mut self,
        name: &str,
        args: &[Expr],
        expected: usize,
        span: Span,
    ) -> bool {
        if args.len() != expected {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "`{name}` expects {expected} argument(s), found {}",
                        args.len()
                    ),
                    span,
                )
                .with_expected(expected.to_string())
                .with_actual(args.len().to_string()),
            );
            false
        } else {
            true
        }
    }

    fn reject_fn_ty_in_map(&mut self, ty: &Ty, container: &str, role: &str, span: Span) {
        let resolved = self.resolve_ty(ty);
        if matches!(resolved, Ty::Fn { .. }) {
            self.diagnostics.push(
        self
          .diag(
            E0208_INVALID_OPERATION,
            format!(
              "function value `{}` cannot be used as a `{container}` {role}",
              self.ty_str(&resolved)
            ),
            span,
          )
          .with_hint(
            "Wrap the function in a `type` or `enum`, or store it in a `Vec[fn(...)]` instead.".to_string(),
          ),
      );
        }
    }

    fn reject_non_scalar_in_heap(&mut self, ty: &Ty, span: Span) {
        let resolved = self.resolve_ty(ty);
        if matches!(resolved, Ty::Var(_) | Ty::Error) {
            return;
        }
        let allowed = matches!(
            resolved,
            Ty::I32 | Ty::I64 | Ty::U8 | Ty::U16 | Ty::U32 | Ty::Bool | Ty::Char
        );
        if !allowed {
            self.diagnostics.push(
        self
          .diag(
            E0208_INVALID_OPERATION,
            format!(
              "`Heap` only supports signed-i64-safe scalar elements (`i32`, `i64`, `u8`, `u16`, `u32`, `bool`, `char`), found `{}`",
              self.ty_str(&resolved)
            ),
            span,
          )
          .with_hint(
            "Use `std::collections::priority_queue::PriorityQueue[T]` for generic `Ord` types (including `String`, `u64`, `f64`, `usize`, and structs/enums).".to_string(),
          ),
      );
        }
    }

    pub(crate) fn err_expr(&self, span: Span) -> TypedExpr {
        TypedExpr {
            kind: TypedExprKind::Error,
            ty: Ty::Error,
            span,
        }
    }

    /// Phase 1 `SoaVec[T]`: `T` must be a flat POD struct whose every field is a scalar POD
    /// (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, `bool`).
    fn check_soa_vec_elem(&mut self, elem: &Ty, span: Span) {
        let resolved = self.resolve_ty(elem);
        if matches!(resolved, Ty::Error | Ty::Var(_) | Ty::Unknown) {
            return;
        }
        let Ty::Struct(sid) = resolved else {
            self.diagnostics.push(
                self.diag(
                    E0208_INVALID_OPERATION,
                    format!(
                        "`SoaVec[T]` requires a flat POD struct element, found `{}`",
                        self.ty_str(&resolved)
                    ),
                    span,
                )
                .with_hint(
                    "Phase 1 `SoaVec[T]` supports only a `type` whose fields are scalar PODs (`i32`/`i64`, `u8`..`u64`, `usize`, `f32`, `f64`, `bool`). Use `Vec[T]` for other element types."
                        .to_string(),
                ),
            );
            return;
        };
        let fields = self.structs[sid.0].fields.clone();
        let sname = self.structs[sid.0].name.clone();
        for (fname, fty) in fields {
            let fty = self.resolve_ty(&fty);
            if matches!(fty, Ty::Error | Ty::Var(_) | Ty::Unknown) {
                continue;
            }
            let ok = matches!(
                fty,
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
            );
            if !ok {
                self.diagnostics.push(
                    self.diag(
                        E0208_INVALID_OPERATION,
                        format!(
                            "`SoaVec[{sname}]` field `{fname}` has unsupported non-POD type `{}`",
                            self.ty_str(&fty)
                        ),
                        span,
                    )
                    .with_hint(
                        "Phase 1 `SoaVec[T]` columns must be scalar POD fields; `String`, `Vec`, `enum`, nested `struct`, tuples, closures, and other RC/heap-managed types are not allowed."
                            .to_string(),
                    ),
                );
            }
        }
    }

    fn check_type_ctor_expr(
        &mut self,
        type_name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        arg_labels: &[Option<(String, Span)>],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let resolved_name = self.resolve_alias(type_name).to_string();
        if let Some(TypeSymbol::Struct(sid)) = self.lookup_type_symbol_in_scope(&resolved_name) {
            if !type_args.is_empty() {
                self.diagnostics.push(
                    self.diag(
                        E0206_ARITY_MISMATCH,
                        format!(
                            "non-generic type `{resolved_name}` expects 0 type arguments, found {}",
                            type_args.len()
                        ),
                        span,
                    )
                    .with_expected("0")
                    .with_actual(type_args.len().to_string()),
                );
            }
            return self.check_struct_ctor_args(sid, args, arg_labels, span);
        }

        if let Some(decl) = self.lookup_generic_type_in_scope(&resolved_name) {
            let sid_opt = if !type_args.is_empty() {
                let te = TypeExpr {
                    kind: TypeExprKind::Named {
                        name: resolved_name.clone(),
                        args: type_args.to_vec(),
                    },
                    span,
                };
                match self.resolve_type_expr(&te) {
                    Ty::Struct(sid) => Some(sid),
                    _ => None,
                }
            } else if let Some(Ty::Struct(sid)) = expected.map(|t| self.resolve_ty(t))
                && self.structs[sid.0]
                    .name
                    .starts_with(&format!("{resolved_name}["))
            {
                Some(sid)
            } else {
                // Infer generic type parameters from constructor arguments.
                let prev_tp = self.current_type_params.clone();
                for gp in &decl.type_params {
                    self.current_type_params
                        .insert(gp.name.clone(), Ty::TypeParam(gp.name.clone()));
                }
                let field_templates: Vec<(String, Ty)> = decl
                    .fields
                    .iter()
                    .map(|f| (f.name.clone(), self.resolve_type_expr(&f.ty)))
                    .collect();
                self.current_type_params = prev_tp;

                let mut inferred: HashMap<String, Ty> = HashMap::new();
                for (i, arg) in args.iter().enumerate() {
                    let f_idx = if let Some((lbl, _)) = arg_labels.get(i).and_then(|l| l.as_ref()) {
                        field_templates.iter().position(|(n, _)| n == lbl)
                    } else {
                        Some(i)
                    };
                    if let Some(idx) = f_idx
                        && let Some((_, ftemplate)) = field_templates.get(idx)
                    {
                        let probe = self.check_expr(arg, None);
                        let actual_ty = self.resolve_ty(&probe.ty);
                        infer_type_params(
                            ftemplate,
                            &actual_ty,
                            &self.structs,
                            &self.enums,
                            &mut inferred,
                        );
                    }
                }
                let mut resolved_args = Vec::with_capacity(decl.type_params.len());
                let mut ok = true;
                for gp in &decl.type_params {
                    if let Some(t) = inferred.get(&gp.name) {
                        resolved_args.push(self.resolve_ty(t));
                    } else {
                        ok = false;
                        self.diagnostics.push(self.diag(
              E0202_TYPE_MISMATCH,
              format!(
                "cannot infer type parameter `{}` for `{resolved_name}` constructor",
                gp.name
              ),
              span,
            ));
                    }
                }
                if ok {
                    let key = (resolved_name.clone(), resolved_args.clone());
                    if let Some(&existing) = self.generic_struct_instances.get(&key) {
                        Some(existing)
                    } else {
                        let id = TypeId(self.structs.len());
                        let arg_strs: Vec<String> =
                            resolved_args.iter().map(|t| self.ty_str(t)).collect();
                        let inst_name = format!("{resolved_name}[{}]", arg_strs.join(", "));
                        self.structs.push(StructDef {
                            id,
                            name: inst_name,
                            fields: Vec::new(),
                            is_c_repr: decl.derives.iter().any(|d| d == "CRepr"),
                            span: decl.span,
                        });
                        self.struct_defaults.push(vec![None; decl.fields.len()]);
                        self.generic_struct_instances.insert(key, id);
                        let saved_params = std::mem::take(&mut self.current_type_params);
                        for (gp, arg_ty) in decl.type_params.iter().zip(resolved_args.iter()) {
                            self.current_type_params
                                .insert(gp.name.clone(), arg_ty.clone());
                        }
                        let fields: Vec<(String, Ty)> = decl
                            .fields
                            .iter()
                            .map(|f| (f.name.clone(), self.resolve_type_expr(&f.ty)))
                            .collect();
                        self.current_type_params = saved_params;
                        self.structs[id.0].fields = fields;
                        Some(id)
                    }
                } else {
                    None
                }
            };

            if let Some(sid) = sid_opt {
                return self.check_struct_ctor_args(sid, args, arg_labels, span);
            }
            return self.err_expr(span);
        }

        // Check imported unqualified enum variants (e.g. `Class("card")`, `Data("id", "1")` from `std.html`).
        if type_args.is_empty() {
            if let Some((enum_name, variant_name)) =
                self.imported_enum_variants.get(&resolved_name).cloned()
            {
                return self.check_enum_ctor_expr(
                    &enum_name,
                    &variant_name,
                    args,
                    arg_labels,
                    expected,
                    span,
                );
            }
            if let Some(Ty::Enum(eid)) = expected.map(|t| self.resolve_ty(t))
                && self.enums[eid.0]
                    .variants
                    .iter()
                    .any(|v| v.name == resolved_name)
            {
                let ename = self.enums[eid.0].name.clone();
                return self.check_enum_ctor_expr(
                    &ename,
                    &resolved_name,
                    args,
                    arg_labels,
                    expected,
                    span,
                );
            }
        }

        self.diagnostics.push(self.diag(
            E0203_UNDEFINED_SYMBOL,
            format!("undefined type or constructor `{type_name}`"),
            span,
        ));
        self.err_expr(span)
    }

    fn check_struct_ctor_args(
        &mut self,
        type_id: TypeId,
        args: &[Expr],
        arg_labels: &[Option<(String, Span)>],
        span: Span,
    ) -> TypedExpr {
        let def = self.structs[type_id.0].clone();
        let defaults = self.struct_defaults[type_id.0].clone();
        let has_labeled = arg_labels.iter().any(Option::is_some);
        let has_unlabeled = arg_labels.iter().any(Option::is_none);

        if has_labeled && has_unlabeled {
            self.diagnostics.push(
        self
          .diag(
            E0207_INVALID_FIELD,
            format!("cannot mix positional and named arguments in `{}` constructor", def.name),
            span,
          )
          .with_expected("all positional arguments or all declaration-order named arguments")
          .with_hint(format!(
            "Either pass positional arguments `{}(...)` or label every argument in declaration order.",
            def.name
          )),
      );
            return self.err_expr(span);
        }

        if !has_labeled {
            let missing_without_default = if args.len() < def.fields.len() {
                (args.len()..def.fields.len())
                    .any(|i| defaults.get(i).and_then(|d| d.as_ref()).is_none())
            } else {
                false
            };
            if args.len() > def.fields.len() || missing_without_default {
                self.diagnostics.push(
          self
            .diag(
              E0206_ARITY_MISMATCH,
              format!(
                "constructor `{}` expects {} argument(s) (minus trailing defaults), found {}",
                def.name,
                def.fields.len(),
                args.len()
              ),
              span,
            )
            .with_expected(def.fields.len().to_string())
            .with_actual(args.len().to_string()),
        );
            }
            let mut fields = Vec::with_capacity(def.fields.len());
            for (idx, (fname, fty)) in def.fields.iter().enumerate() {
                if let Some(arg) = args.get(idx) {
                    let te = self.check_expr(arg, Some(fty));
                    self.expect_ty_match(
                        fty,
                        &te.ty,
                        te.span,
                        &format!("field `{}.{fname}`", def.name),
                    );
                    fields.push(te);
                } else if let Some(Some(def_expr)) = defaults.get(idx) {
                    fields.push(def_expr.clone());
                } else {
                    fields.push(self.err_expr(span));
                }
            }
            return TypedExpr {
                kind: TypedExprKind::NominalTuple { type_id, fields },
                ty: Ty::Struct(type_id),
                span,
            };
        }

        // Declaration-order named arguments (omitted fields must have default expressions).
        let mut provided: Vec<Option<TypedExpr>> = vec![None; def.fields.len()];
        let mut last_idx: Option<usize> = None;
        for (arg, lbl_opt) in args.iter().zip(arg_labels.iter()) {
            let Some((lbl, lspan)) = lbl_opt else {
                continue;
            };
            let Some(idx) = def.fields.iter().position(|(fname, _)| fname == lbl) else {
                let valid_names: Vec<&str> = def.fields.iter().map(|(n, _)| n.as_str()).collect();
                self.diagnostics.push(
                    self.diag(
                        E0207_INVALID_FIELD,
                        format!("type `{}` has no field `{lbl}`", def.name),
                        *lspan,
                    )
                    .with_expected(valid_names.join(", "))
                    .with_actual(lbl.clone()),
                );
                continue;
            };
            if provided[idx].is_some() {
                self.diagnostics.push(self.diag(
                    E0207_INVALID_FIELD,
                    format!("duplicate field `{lbl}` in `{}` constructor", def.name),
                    *lspan,
                ));
                continue;
            }
            if let Some(prev) = last_idx
                && idx < prev
            {
                let order: Vec<&str> = def.fields.iter().map(|(n, _)| n.as_str()).collect();
                self.diagnostics.push(
                    self.diag(
                        E0207_INVALID_FIELD,
                        format!(
                            "named field `{lbl}` in `{}` constructor is out of declaration order",
                            def.name
                        ),
                        *lspan,
                    )
                    .with_expected(format!(
                        "fields in declaration order: ({})",
                        order.join(", ")
                    ))
                    .with_actual(lbl.clone())
                    .with_hint(format!(
                        "Reorder named arguments to match the declaration of `{}`: `{}({})`.",
                        def.name,
                        def.name,
                        order
                            .iter()
                            .map(|n| format!("{n}: ..."))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                );
            }
            last_idx = Some(idx);
            let (ref fname, ref fty) = def.fields[idx];
            let te = self.check_expr(arg, Some(fty));
            self.expect_ty_match(
                fty,
                &te.ty,
                te.span,
                &format!("field `{}.{fname}`", def.name),
            );
            provided[idx] = Some(te);
        }

        let mut fields = Vec::with_capacity(def.fields.len());
        for (idx, (fname, _)) in def.fields.iter().enumerate() {
            if let Some(val) = provided[idx].take() {
                fields.push(val);
            } else if let Some(Some(def_expr)) = defaults.get(idx) {
                fields.push(def_expr.clone());
            } else {
                self.diagnostics.push(
                    self.diag(
                        E0207_INVALID_FIELD,
                        format!(
                            "missing required field `{fname}` in `{}` constructor",
                            def.name
                        ),
                        span,
                    )
                    .with_expected(format!("field `{fname}`"))
                    .with_hint(format!(
                        "Supply `{fname}: ...` or declare a default value on `{}.{fname}`.",
                        def.name
                    )),
                );
                fields.push(self.err_expr(span));
            }
        }
        TypedExpr {
            kind: TypedExprKind::NominalTuple { type_id, fields },
            ty: Ty::Struct(type_id),
            span,
        }
    }

    fn check_enum_ctor_expr(
        &mut self,
        enum_name: &str,
        variant_name: &str,
        args: &[Expr],
        arg_labels: &[Option<(String, Span)>],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        if matches!(enum_name, "Option" | "Result" | "Step") {
            for lbl in arg_labels.iter().flatten() {
                self.diagnostics.push(
          self
            .diag(
              E0207_INVALID_FIELD,
              format!(
                "unnamed enum variant `{enum_name}::{variant_name}` does not accept named argument `{}: ...`",
                lbl.0
              ),
              lbl.1,
            )
            .with_expected("positional argument")
            .with_actual(format!("{}: ...", lbl.0))
            .with_hint(format!(
              "Pass the payload positionally, e.g. `{variant_name}(...)`."
            )),
        );
            }
            return match enum_name {
                "Option" => self.check_option_ctor(variant_name, args, expected, span),
                "Result" => self.check_result_ctor(variant_name, args, expected, span),
                _ => self.check_step_ctor(variant_name, args, expected, span),
            };
        }

        let resolved_enum = self.resolve_alias(enum_name).to_string();
        let enum_id = if resolved_enum.starts_with("std::") {
            let exp_ty = expected.cloned().unwrap_or(Ty::Unknown);
            self.resolve_std_enum_in_pattern(&resolved_enum, variant_name, &exp_ty, span)
        } else if let Some(TypeSymbol::Enum(id)) = self.lookup_type_symbol_in_scope(&resolved_enum)
        {
            Some(id)
        } else if self.lookup_generic_enum_in_scope(&resolved_enum).is_some()
            && let Some(Ty::Enum(eid)) = expected
            && self.enums[eid.0]
                .name
                .starts_with(&format!("{resolved_enum}["))
        {
            Some(*eid)
        } else {
            None
        };
        let Some(enum_id) = enum_id else {
            if !self.missing_std_spans.contains(&span) && !resolved_enum.starts_with("std::") {
                self.diagnostics.push(self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!("undefined enum type `{enum_name}`"),
                    span,
                ));
            }
            return self.err_expr(span);
        };

        let enum_def = self.enums[enum_id.0].clone();
        let Some(variant) = enum_def.variants.iter().find(|v| v.name == variant_name) else {
            self.diagnostics.push(self.diag(
                E0203_UNDEFINED_SYMBOL,
                format!("enum `{enum_name}` has no variant `{variant_name}`"),
                span,
            ));
            return self.err_expr(span);
        };

        let has_labeled = arg_labels.iter().any(Option::is_some);
        let has_unlabeled = arg_labels.iter().any(Option::is_none);

        if has_labeled {
            if variant.field_names.iter().all(Option::is_none) {
                for lbl in arg_labels.iter().flatten() {
                    self.diagnostics.push(
            self
              .diag(
                E0207_INVALID_FIELD,
                format!(
                  "unnamed enum variant `{enum_name}::{variant_name}` does not accept named argument `{}: ...`",
                  lbl.0
                ),
                lbl.1,
              )
              .with_expected("positional arguments")
              .with_actual(format!("{}: ...", lbl.0))
              .with_hint(format!(
                "Use positional arguments: `{enum_name}.{variant_name}(...)`."
              )),
          );
                }
                return self.err_expr(span);
            }
            if has_unlabeled {
                self.diagnostics.push(
          self
            .diag(
              E0207_INVALID_FIELD,
              format!("cannot mix positional and named arguments in `{enum_name}::{variant_name}`"),
              span,
            )
            .with_expected("all positional arguments or all declaration-order named arguments"),
        );
                return self.err_expr(span);
            }
            let mut provided: Vec<Option<TypedExpr>> = vec![None; variant.payloads.len()];
            let mut last_idx: Option<usize> = None;
            for (arg, lbl_opt) in args.iter().zip(arg_labels.iter()) {
                let Some((lbl, lspan)) = lbl_opt else {
                    continue;
                };
                let Some(idx) = variant
                    .field_names
                    .iter()
                    .position(|n| n.as_deref() == Some(lbl.as_str()))
                else {
                    let valid: Vec<&str> = variant
                        .field_names
                        .iter()
                        .filter_map(|n| n.as_deref())
                        .collect();
                    self.diagnostics.push(
                        self.diag(
                            E0207_INVALID_FIELD,
                            format!("variant `{enum_name}::{variant_name}` has no field `{lbl}`"),
                            *lspan,
                        )
                        .with_expected(valid.join(", "))
                        .with_actual(lbl.clone()),
                    );
                    continue;
                };
                if provided[idx].is_some() {
                    self.diagnostics.push(self.diag(
                        E0207_INVALID_FIELD,
                        format!("duplicate field `{lbl}` in `{enum_name}::{variant_name}`"),
                        *lspan,
                    ));
                    continue;
                }
                if let Some(prev) = last_idx
                    && idx < prev
                {
                    let valid: Vec<&str> = variant
                        .field_names
                        .iter()
                        .filter_map(|n| n.as_deref())
                        .collect();
                    self.diagnostics.push(
            self
              .diag(
                E0207_INVALID_FIELD,
                format!(
                  "named field `{lbl}` in `{enum_name}::{variant_name}` is out of declaration order"
                ),
                *lspan,
              )
              .with_expected(format!("fields in declaration order: ({})", valid.join(", ")))
              .with_actual(lbl.clone()),
          );
                }
                last_idx = Some(idx);
                let exp_ty = &variant.payloads[idx];
                let ta = self.check_expr(arg, Some(exp_ty));
                self.expect_ty_match(
                    exp_ty,
                    &ta.ty,
                    ta.span,
                    &format!("field `{lbl}` of `{enum_name}::{variant_name}`"),
                );
                provided[idx] = Some(ta);
            }
            let mut typed_args = Vec::with_capacity(variant.payloads.len());
            for (idx, val_opt) in provided.into_iter().enumerate() {
                if let Some(val) = val_opt {
                    typed_args.push(val);
                } else {
                    let fname = variant.field_names[idx].as_deref().unwrap_or("_");
                    self.diagnostics.push(self.diag(
                        E0207_INVALID_FIELD,
                        format!(
                            "missing required field `{fname}` in `{enum_name}::{variant_name}`"
                        ),
                        span,
                    ));
                    typed_args.push(self.err_expr(span));
                }
            }
            return TypedExpr {
                kind: TypedExprKind::EnumCtor {
                    enum_id,
                    tag: variant.tag,
                    args: typed_args,
                },
                ty: Ty::Enum(enum_id),
                span,
            };
        }

        if args.len() != variant.payloads.len() {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "variant `{enum_name}::{variant_name}` expects {} argument(s), found {}",
                        variant.payloads.len(),
                        args.len()
                    ),
                    span,
                )
                .with_expected(variant.payloads.len().to_string())
                .with_actual(args.len().to_string()),
            );
        }

        let mut typed_args = Vec::new();
        for (idx, arg) in args.iter().enumerate() {
            let exp = variant.payloads.get(idx);
            let ta = self.check_expr(arg, exp);
            if let Some(exp_ty) = exp {
                self.expect_ty_match(
                    exp_ty,
                    &ta.ty,
                    ta.span,
                    &format!("argument {} of `{enum_name}::{variant_name}`", idx + 1),
                );
            }
            typed_args.push(ta);
        }

        TypedExpr {
            kind: TypedExprKind::EnumCtor {
                enum_id,
                tag: variant.tag,
                args: typed_args,
            },
            ty: Ty::Enum(enum_id),
            span,
        }
    }

    #[inline(never)]
    fn check_single_fn_call(
        &mut self,
        fn_name: &str,
        fn_id: FnId,
        type_args: &[TypeExpr],
        args: &[Expr],
        span: Span,
    ) -> TypedExpr {
        if !type_args.is_empty() {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "non-generic function `{fn_name}` expects 0 type arguments, found {}",
                        type_args.len()
                    ),
                    span,
                )
                .with_expected("0")
                .with_actual(type_args.len().to_string()),
            );
        }
        let sig = self.fn_sigs[fn_id.0].clone();
        if type_args.is_empty()
            && let Some(spec_expr) = self.try_check_specialized_hof_call(fn_name, fn_id, args, span)
        {
            return spec_expr;
        }
        if sig.params.is_empty() && args.len() == 1 && matches!(args[0].kind, ExprKind::UnitLit) {
            self.diagnostics.push(
        self
          .diag(
            E0111_NON_CANONICAL_UNIT_PARAM,
            format!("zero-argument function `{fn_name}` must be called as `{fn_name}()`, not `{fn_name}(())`"),
            span,
          )
          .with_expected(format!("`{fn_name}()`"))
          .with_actual(format!("`{fn_name}(())`"))
          .with_hint(format!("Remove the redundant `()` argument: `{fn_name}()`.")),
      );
        } else if args.len() != sig.params.len() {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "function `{fn_name}` expects {} argument(s), found {}",
                        sig.params.len(),
                        args.len()
                    ),
                    span,
                )
                .with_expected(sig.params.len().to_string())
                .with_actual(args.len().to_string()),
            );
        }
        for eff in &sig.effects {
            self.require_effect_with_actual(eff, Some(&sig.effects), fn_name, span);
        }
        let mut typed_args = Vec::new();
        for (idx, arg) in args.iter().enumerate() {
            let exp = sig.params.get(idx).map(|(_, t)| t);
            let ta = self.check_expr(arg, exp);
            if let Some(exp_ty) = exp {
                self.expect_ty_match(
                    exp_ty,
                    &ta.ty,
                    ta.span,
                    &format!("argument {} of `{fn_name}`", idx + 1),
                );
            }
            typed_args.push(ta);
        }
        TypedExpr {
            kind: TypedExprKind::Call {
                func: fn_id,
                args: typed_args,
            },
            ty: sig.ret,
            span,
        }
    }

    #[inline(never)]
    fn emit_undefined_fn_diag(&mut self, fn_name: &str, span: Span, adl_module: Option<&str>) {
        let mut d = self.diag(
            E0203_UNDEFINED_SYMBOL,
            format!("undefined function `{fn_name}`"),
            span,
        );
        if fn_name == "enumerate" {
            d = d.with_hint("did you mean 'zip_with_index'? (note: yields (item, index))");
        } else if matches!(
            fn_name,
            "unwrap_or" | "Option::unwrap_or" | "Result::unwrap_or"
        ) {
            d = d.with_hint("did you mean `get_or` (or `Option::get_or` / `Result::get_or`)?");
        } else if matches!(
            fn_name,
            "unwrap_or_else" | "Option::unwrap_or_else" | "Result::unwrap_or_else"
        ) {
            d = d.with_hint(
                "did you mean `get_or_else` (or `Option::get_or_else` / `Result::get_or_else`)?",
            );
        } else if let Some((mod_prefix, _)) = fn_name.rsplit_once("::")
            && !fn_name.starts_with("std::")
        {
            d = d.with_hint(format!(
                "Local modules require an explicit import. Try `use {mod_prefix};`."
            ));
        } else if let Some(m) = adl_module {
            d = d.with_hint(format!(
                "Not found in lexical scope or as a public first-argument operation in `{m}`."
            ));
        }
        self.diagnostics.push(d);
    }

    /// Checks whether a generic function declaration's first parameter can unify with `arg0_ty`.
    fn generic_first_param_matches(&mut self, gdecl: &FnDecl, arg0_ty: &Ty) -> bool {
        let Some(first_param) = gdecl.params.first() else {
            return false;
        };
        let prev_tp = self.current_type_params.clone();
        for gp in &gdecl.type_params {
            self.current_type_params
                .insert(gp.name.clone(), Ty::TypeParam(gp.name.clone()));
        }
        let p0_template = self.resolve_type_expr(&first_param.ty);
        self.current_type_params = prev_tp;
        if matches!(p0_template, Ty::TypeParam(_)) {
            return true;
        }
        let mut subst = HashMap::new();
        infer_type_params(
            &p0_template,
            arg0_ty,
            &self.structs,
            &self.enums,
            &mut subst,
        );
        let prev_tp2 = self.current_type_params.clone();
        for gp in &gdecl.type_params {
            self.current_type_params.insert(
                gp.name.clone(),
                subst
                    .get(&gp.name)
                    .cloned()
                    .unwrap_or_else(|| Ty::TypeParam(gp.name.clone())),
            );
        }
        let instantiated = self.resolve_type_expr(&first_param.ty);
        self.current_type_params = prev_tp2;
        !self.ty_contains_type_param(&instantiated)
            && self.resolve_ty(&instantiated) == self.resolve_ty(arg0_ty)
    }

    fn ty_contains_type_param(&self, ty: &Ty) -> bool {
        if contains_type_param(ty) {
            return true;
        }
        match ty {
            Ty::Struct(sid) => self.structs[sid.0]
                .fields
                .iter()
                .any(|(_, ft)| self.ty_contains_type_param(ft)),
            Ty::Enum(eid) => self.enums[eid.0]
                .variants
                .iter()
                .any(|v| v.payloads.iter().any(|pt| self.ty_contains_type_param(pt))),
            _ => false,
        }
    }

    /// Returns `true` if a user-defined nominal `Struct`/`Enum` unsupported by a Prelude type-directed
    /// operation (`len`, `is_empty`, `map`, `get_or`, etc.) has a matching lexical or ADL function.
    #[inline(never)]
    pub(crate) fn should_defer_prelude_to_user_or_adl(
        &mut self,
        name: &str,
        arg0: &Expr,
        is_len_op: bool,
    ) -> bool {
        let diag_snap = self.diagnostics.len();
        let tv_snap = self.ty_vars.clone();
        let recipe_snap = self.recipe_binding_scopes.clone();
        let recipe_id_snap = self.next_recipe_id;
        let probe = self.check_expr(arg0, None);
        let arg0_ty = self.resolve_ty(&probe.ty);
        self.diagnostics.truncate(diag_snap);
        self.ty_vars = tv_snap;
        self.recipe_binding_scopes = recipe_snap;
        self.next_recipe_id = recipe_id_snap;

        if is_len_op {
            if is_builtin_len_ty(&arg0_ty) {
                return false;
            }
        } else if matches!(
            name,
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
        ) {
            if matches!(
                arg0_ty,
                Ty::Option(_) | Ty::Result(_, _) | Ty::Error | Ty::Var(_) | Ty::Unknown
            ) {
                return false;
            }
        } else if arg0_ty.iter_elem_ty().is_some()
            || matches!(arg0_ty, Ty::Error | Ty::Var(_) | Ty::Unknown)
        {
            return false;
        }
        self.has_user_or_adl_fn_for(name, &arg0_ty)
    }

    fn has_user_or_adl_fn_for(&mut self, fn_name: &str, arg0_ty: &Ty) -> bool {
        if !matches!(arg0_ty, Ty::Struct(_) | Ty::Enum(_))
            && builtin_defining_module(arg0_ty).is_none()
        {
            return false;
        }
        if let Some(fids) = self.fn_overloads.get(fn_name)
            && fids.iter().any(|&fid| {
                self.fn_sigs[fid.0]
                    .params
                    .first()
                    .is_some_and(|(_, t)| t == arg0_ty)
            })
        {
            return true;
        }
        if let Some(gdecl) = self.generic_fn_decls.get(fn_name).cloned()
            && self.generic_first_param_matches(&gdecl, arg0_ty)
        {
            return true;
        }
        let Some(def_mod) = self
            .defining_module_for_ty(arg0_ty)
            .or_else(|| builtin_defining_module(arg0_ty).map(str::to_string))
        else {
            return false;
        };
        if let Some(fids) = self
            .module_pub_fns
            .get(&def_mod)
            .and_then(|m| m.get(fn_name))
            && fids.iter().any(|&fid| {
                self.fn_sigs[fid.0]
                    .params
                    .first()
                    .is_some_and(|(_, t)| t == arg0_ty)
            })
        {
            return true;
        }
        if let Some(gdecls) = self
            .module_pub_generic_fns
            .get(&def_mod)
            .and_then(|m| m.get(fn_name))
            .cloned()
        {
            let prev_mod = self.current_checking_module.clone();
            self.current_checking_module = Some(def_mod.clone());
            let matched = gdecls
                .iter()
                .any(|g| self.generic_first_param_matches(g, arg0_ty));
            self.current_checking_module = prev_mod;
            if matched {
                return true;
            }
        }
        false
    }

    /// Controlled First-Argument Argument-Dependent Lookup (ADL):
    /// - Only searches the single defining module of `arg0`'s concrete nominal type constructor.
    /// - Resolves module functions in external user modules.
    /// - Never triggers on untyped `[]`, uninstantiated type variables, or unconstrained generic `T`.
    /// - Never inspects arguments beyond `arg0`.
    #[inline(never)]
    fn try_check_adl_call(
        &mut self,
        fn_name: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
        prechecked_arg0: Option<&TypedExpr>,
    ) -> AdlOutcome {
        if fn_name.contains('.') || args.is_empty() {
            return AdlOutcome::NotFound { module: None };
        }

        let diag_snap = self.diagnostics.len();
        let tv_snap = self.ty_vars.clone();
        let recipe_snap = self.recipe_binding_scopes.clone();
        let recipe_id_snap = self.next_recipe_id;
        let probed_arg0: Option<TypedExpr> = if prechecked_arg0.is_some() {
            None
        } else {
            Some(self.check_expr(&args[0], None))
        };
        let arg0_ref = prechecked_arg0.unwrap_or_else(|| probed_arg0.as_ref().unwrap());
        let arg0_ty = self.resolve_ty(&arg0_ref.ty);

        let rollback = |this: &mut Self, had_probe: bool| {
            if had_probe {
                this.diagnostics.truncate(diag_snap);
                this.ty_vars = tv_snap;
                this.recipe_binding_scopes = recipe_snap.clone();
                this.next_recipe_id = recipe_id_snap;
            }
        };
        let had_probe = probed_arg0.is_some();

        if arg0_ty == Ty::Error {
            return AdlOutcome::NotFound { module: None };
        }

        // Rule 3: Strict non-triggers (untyped `[]`, uninstantiated type variables, generic `T`).
        let is_empty_array_lit =
            matches!(args[0].kind, ExprKind::ArrayLit(ref es) if es.is_empty());
        let is_untyped_empty_vec_var = matches!(&arg0_ty, Ty::Vec(inner) if matches!(
          self.resolve_head(inner),
          Ty::Var(id) if matches!(
            self.ty_vars.get(id as usize).map(|e| &e.origin),
            Some(crate::infer::TyVarOrigin::EmptyArrayLit)
          )
        ));
        if is_empty_array_lit || is_untyped_empty_vec_var {
            rollback(self, had_probe);
            return AdlOutcome::Blocked(format!(
                "Controlled First-Argument ADL does not trigger on an untyped empty list literal `[]`; qualify the call (e.g. `vec::{fn_name}([], ...)`) or add a type annotation (`let xs: Vec[T] = [];`)."
            ));
        }
        if matches!(arg0_ty, Ty::Var(_) | Ty::Unknown) {
            rollback(self, had_probe);
            return AdlOutcome::Blocked(format!(
                "Controlled First-Argument ADL requires a concrete nominal type for the first argument (not an uninstantiated type variable); add an explicit type annotation or qualify the call."
            ));
        }
        if matches!(arg0_ty, Ty::TypeParam(_)) {
            let tstr = self.ty_str(&arg0_ty);
            rollback(self, had_probe);
            return AdlOutcome::Blocked(format!(
                "Controlled First-Argument ADL does not trigger on generic type parameter `{tstr}`; generic operations on `{tstr}` are restricted to closed built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath`, `Float`, `Signed`)."
            ));
        }

        // Rule 2a: Built-in nominal type -> single stdlib defining module (`std.collections.vec`, `std.slice`, `std.collections.map`, ...).
        if let Some((_std_mod, prefix)) = builtin_adl_target(&arg0_ty, fn_name) {
            rollback(self, had_probe);
            let qual = format!("{prefix}::{fn_name}");
            if let Some(res) = self.try_check_intrinsic(&qual, type_args, args, expected, span) {
                return AdlOutcome::Resolved(res);
            }
            if let Some(res) = self.try_check_phase4_call(&qual, type_args, args, expected, span) {
                return AdlOutcome::Resolved(res);
            }
            if let Some(res) =
                self.try_check_trait_or_test_call(&qual, type_args, args, expected, span)
            {
                return AdlOutcome::Resolved(res);
            }
            return AdlOutcome::NotFound {
                module: Some(_std_mod.to_string()),
            };
        }

        // Rule 2b: Built-in or user-defined nominal type -> its single declaring module's public functions.
        let (def_mod, base_name) =
            if matches!(&arg0_ty, Ty::Vec(inner) if **inner == Ty::String) && fn_name == "join" {
                ("std::string".to_string(), "String".to_string())
            } else if let Some(std_mod) = builtin_defining_module(&arg0_ty) {
                let bname = self.ty_str(&arg0_ty);
                let short_bname = bname.split('[').next().unwrap_or(&bname).to_string();
                (std_mod.to_string(), short_bname)
            } else {
                let bn = match &arg0_ty {
                    Ty::Struct(sid) => self.structs[sid.0]
                        .name
                        .split('[')
                        .next()
                        .unwrap_or("")
                        .to_string(),
                    Ty::Enum(eid) => self.enums[eid.0]
                        .name
                        .split('[')
                        .next()
                        .unwrap_or("")
                        .to_string(),
                    _ => {
                        rollback(self, had_probe);
                        return AdlOutcome::NotFound { module: None };
                    }
                };
                let Some(m) = self.defining_module_for_ty(&arg0_ty) else {
                    rollback(self, had_probe);
                    return AdlOutcome::NotFound { module: None };
                };
                (m, bn)
            };

        let pub_mono_all: Vec<FnId> = self
            .module_pub_fns
            .get(&def_mod)
            .and_then(|m| m.get(fn_name))
            .cloned()
            .unwrap_or_default();
        let pub_gen_all: Vec<FnDecl> = self
            .module_pub_generic_fns
            .get(&def_mod)
            .and_then(|m| m.get(fn_name))
            .cloned()
            .unwrap_or_default();

        let matched_mono: Vec<FnId> = pub_mono_all
            .iter()
            .copied()
            .filter(|&fid| {
                self.fn_sigs[fid.0]
                    .params
                    .first()
                    .is_some_and(|(_, t)| *t == arg0_ty)
            })
            .collect();
        let prev_mod = self.current_checking_module.clone();
        self.current_checking_module = Some(def_mod.clone());
        let matched_gen: Vec<FnDecl> = pub_gen_all
            .iter()
            .filter(|g| self.generic_first_param_matches(g, &arg0_ty))
            .cloned()
            .collect();
        self.current_checking_module = prev_mod;

        let total = matched_mono.len() + matched_gen.len();
        if total == 1 {
            if matched_mono.len() == 1 {
                let fn_id = matched_mono[0];
                let sig = self.fn_sigs[fn_id.0].clone();
                if !type_args.is_empty() {
                    self.diagnostics.push(
            self
              .diag(
                E0206_ARITY_MISMATCH,
                format!(
                  "non-generic function `{def_mod}.{fn_name}` expects 0 type arguments, found {}",
                  type_args.len()
                ),
                span,
              )
              .with_expected("0")
              .with_actual(type_args.len().to_string()),
          );
                }
                if args.len() != sig.params.len() {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "function `{def_mod}.{fn_name}` expects {} argument(s), found {}",
                                sig.params.len(),
                                args.len()
                            ),
                            span,
                        )
                        .with_expected(sig.params.len().to_string())
                        .with_actual(args.len().to_string()),
                    );
                }
                for eff in &sig.effects {
                    self.require_effect_with_actual(
                        eff,
                        Some(&sig.effects),
                        &format!("{def_mod}::{fn_name}"),
                        span,
                    );
                }
                let mut typed_args = Vec::with_capacity(args.len());
                typed_args.push(probed_arg0.unwrap_or_else(|| prechecked_arg0.unwrap().clone()));
                for (idx, arg) in args.iter().enumerate().skip(1) {
                    let exp = sig.params.get(idx).map(|(_, t)| t);
                    let ta = self.check_expr(arg, exp);
                    if let Some(exp_ty) = exp {
                        self.expect_ty_match(
                            exp_ty,
                            &ta.ty,
                            ta.span,
                            &format!("argument {} of `{def_mod}::{fn_name}`", idx + 1),
                        );
                    }
                    typed_args.push(ta);
                }
                return AdlOutcome::Resolved(TypedExpr {
                    kind: TypedExprKind::Call {
                        func: fn_id,
                        args: typed_args,
                    },
                    ty: sig.ret,
                    span,
                });
            } else {
                rollback(self, had_probe);
                let res = self.check_generic_fn_call_in_module(
                    &matched_gen[0],
                    Some(&def_mod),
                    type_args,
                    args,
                    expected,
                    span,
                );
                return AdlOutcome::Resolved(res);
            }
        }

        if total > 1 {
            let mut desc = Vec::new();
            for &fid in &matched_mono {
                let s = &self.fn_sigs[fid.0];
                let ps: Vec<String> = s.params.iter().map(|(_, t)| self.ty_str(t)).collect();
                desc.push(format!(
                    "{def_mod}::{fn_name}({}) -> {}",
                    ps.join(", "),
                    self.ty_str(&s.ret)
                ));
            }
            for g in &matched_gen {
                let ps: Vec<String> = g.params.iter().map(|p| p.ty.display_raw()).collect();
                desc.push(format!(
                    "{def_mod}.{fn_name}[..]({}) -> {}",
                    ps.join(", "),
                    g.ret_type.display_raw()
                ));
            }
            self.diagnostics.push(
        self
          .diag(
            E0202_TYPE_MISMATCH,
            format!(
              "ambiguous ADL call to `{fn_name}` in module `{def_mod}` for first argument type `{}`",
              self.ty_str(&arg0_ty)
            ),
            span,
          )
          .with_expected("a unique public function matching the first argument")
          .with_actual(self.ty_str(&arg0_ty))
          .with_hint(format!(
            "Qualify the call explicitly (e.g. `{def_mod}.{fn_name}(...)` or `{base_name}.{fn_name}(...)`). Candidates: {}.",
            desc.join(", ")
          )),
      );
            return AdlOutcome::Resolved(self.err_expr(span));
        }

        // total == 0: produce precise diagnostic hint (other public overloads vs private fn vs not found).
        rollback(self, had_probe);
        if !pub_mono_all.is_empty() || !pub_gen_all.is_empty() {
            let mut desc = Vec::new();
            for &fid in &pub_mono_all {
                let s = &self.fn_sigs[fid.0];
                let ps: Vec<String> = s.params.iter().map(|(_, t)| self.ty_str(t)).collect();
                desc.push(format!("({}) -> {}", ps.join(", "), self.ty_str(&s.ret)));
            }
            for g in &pub_gen_all {
                let ps: Vec<String> = g.params.iter().map(|p| p.ty.display_raw()).collect();
                desc.push(format!(
                    "[..]({}) -> {}",
                    ps.join(", "),
                    g.ret_type.display_raw()
                ));
            }
            return AdlOutcome::NoFirstParamMatch {
                module: def_mod,
                arg0_ty,
                candidates: desc.join(", "),
            };
        }
        let has_private = self
            .module_all_fns
            .get(&def_mod)
            .and_then(|m| m.get(fn_name))
            .is_some_and(|v| !v.is_empty())
            || self
                .module_all_generic_fns
                .get(&def_mod)
                .and_then(|m| m.get(fn_name))
                .is_some_and(|v| !v.is_empty());
        if has_private {
            return AdlOutcome::PrivateInModule(def_mod);
        }
        AdlOutcome::NotFound {
            module: Some(def_mod),
        }
    }

    fn check_overloaded_call(
        &mut self,
        fn_name: &str,
        cands: &[FnId],
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let sig_summaries = |this: &Self, ids: &[FnId]| -> String {
            ids.iter()
                .map(|&id| {
                    let s = &this.fn_sigs[id.0];
                    let ps: Vec<String> = s.params.iter().map(|(_, t)| this.ty_str(t)).collect();
                    format!("({}): {}", ps.join(", "), this.ty_str(&s.ret))
                })
                .collect::<Vec<_>>()
                .join(", ")
        };

        if args.is_empty() {
            let matched: Vec<FnId> = cands
                .iter()
                .copied()
                .filter(|&id| self.fn_sigs[id.0].params.is_empty())
                .collect();
            if matched.len() == 1 {
                if !type_args.is_empty() {
                    self.diagnostics.push(
            self
              .diag(
                E0206_ARITY_MISMATCH,
                format!(
                  "non-generic function `{fn_name}` expects 0 type arguments, found {}",
                  type_args.len()
                ),
                span,
              )
              .with_expected("0")
              .with_actual(type_args.len().to_string()),
          );
                }
                let fn_id = matched[0];
                let sig = self.fn_sigs[fn_id.0].clone();
                for eff in &sig.effects {
                    self.require_effect_with_actual(eff, Some(&sig.effects), fn_name, span);
                }
                return TypedExpr {
                    kind: TypedExprKind::Call {
                        func: fn_id,
                        args: vec![],
                    },
                    ty: sig.ret,
                    span,
                };
            }
            self.diagnostics.push(
                self.diag(
                    E0202_TYPE_MISMATCH,
                    format!("no overload of `{fn_name}` accepts 0 arguments"),
                    span,
                )
                .with_expected(sig_summaries(self, cands))
                .with_actual("0 arguments"),
            );
            return self.err_expr(span);
        }

        // If exactly one overload matches the call's arity, dispatch directly with full
        // bidirectional expected types (e.g., `use web::dom::main;` alongside 0-arg `fn main()`).
        let arity_matches: Vec<FnId> = cands
            .iter()
            .copied()
            .filter(|&id| self.fn_sigs[id.0].params.len() == args.len())
            .collect();
        if arity_matches.len() == 1 {
            let fn_id = arity_matches[0];
            let sig = self.fn_sigs[fn_id.0].clone();
            if !type_args.is_empty() {
                self.diagnostics.push(
                    self.diag(
                        E0206_ARITY_MISMATCH,
                        format!(
                            "non-generic function `{fn_name}` expects 0 type arguments, found {}",
                            type_args.len()
                        ),
                        span,
                    )
                    .with_expected("0")
                    .with_actual(type_args.len().to_string()),
                );
            }
            for eff in &sig.effects {
                self.require_effect_with_actual(eff, Some(&sig.effects), fn_name, span);
            }
            let mut typed_args = Vec::with_capacity(args.len());
            for (idx, arg) in args.iter().enumerate() {
                let exp = sig.params.get(idx).map(|(_, t)| t);
                let ta = self.check_expr(arg, exp);
                if let Some(exp_ty) = exp {
                    self.expect_ty_match(
                        exp_ty,
                        &ta.ty,
                        ta.span,
                        &format!("argument {} of `{fn_name}`", idx + 1),
                    );
                }
                typed_args.push(ta);
            }
            return TypedExpr {
                kind: TypedExprKind::Call {
                    func: fn_id,
                    args: typed_args,
                },
                ty: sig.ret,
                span,
            };
        }

        // Infer first argument without expected type to select the overload statically.
        let first_arg = self.check_expr(&args[0], None);
        let arg0_ty = self.resolve_ty(&first_arg.ty);
        if arg0_ty == Ty::Error {
            return self.err_expr(span);
        }

        let mut matched: Vec<FnId> = cands
            .iter()
            .copied()
            .filter(|&id| {
                self.fn_sigs[id.0]
                    .params
                    .first()
                    .is_some_and(|(_, t)| *t == arg0_ty)
            })
            .collect();

        // If no exact match and arg0 is a type variable / unknown, report ambiguity if 2+ candidates remain.
        if matched.is_empty() && matches!(arg0_ty, Ty::Var(_) | Ty::Unknown) {
            matched = cands
                .iter()
                .copied()
                .filter(|&id| !self.fn_sigs[id.0].params.is_empty())
                .collect();
        }

        if matched.is_empty() {
            // Rule 1 staged fallback: no lexical overload unified with `arg0`, so try Controlled First-Argument ADL.
            if !fn_name.contains('.')
                && let AdlOutcome::Resolved(te) = self.try_check_adl_call(
                    fn_name,
                    type_args,
                    args,
                    expected,
                    span,
                    Some(&first_arg),
                )
            {
                return te;
            }
            let avail: Vec<String> = cands
                .iter()
                .map(|&id| {
                    self.fn_sigs[id.0]
                        .params
                        .first()
                        .map(|(_, t)| self.ty_str(t))
                        .unwrap_or_else(|| "()".to_string())
                })
                .collect();
            self.diagnostics.push(
        self
          .diag(
            E0202_TYPE_MISMATCH,
            format!(
              "no overload of `{fn_name}` matches first argument type `{}`",
              self.ty_str(&arg0_ty)
            ),
            first_arg.span,
          )
          .with_expected(avail.join(" | "))
          .with_actual(self.ty_str(&arg0_ty))
          .with_hint(format!(
            "Available overloads for `{fn_name}`: {}. Qualify with `Mod.{fn_name}(...)` if calling a module function.",
            sig_summaries(self, cands)
          )),
      );
            return self.err_expr(span);
        }

        if matched.len() > 1 {
            self.diagnostics.push(
        self
          .diag(
            E0202_TYPE_MISMATCH,
            format!(
              "ambiguous call to overloaded function `{fn_name}` for first argument type `{}`",
              self.ty_str(&arg0_ty)
            ),
            span,
          )
          .with_expected("a concrete first-argument type matching a unique overload")
          .with_actual(self.ty_str(&arg0_ty))
          .with_hint(format!(
            "Add an explicit type annotation or qualify the call (e.g. `Mod.{fn_name}(...)` or `Type.{fn_name}(...)`). Candidates: {}.",
            sig_summaries(self, &matched)
          )),
      );
            return self.err_expr(span);
        }

        if !type_args.is_empty() {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "non-generic function `{fn_name}` expects 0 type arguments, found {}",
                        type_args.len()
                    ),
                    span,
                )
                .with_expected("0")
                .with_actual(type_args.len().to_string()),
            );
        }

        let fn_id = matched[0];
        let sig = self.fn_sigs[fn_id.0].clone();
        if args.len() != sig.params.len() {
            self.diagnostics.push(
                self.diag(
                    E0206_ARITY_MISMATCH,
                    format!(
                        "function `{fn_name}` expects {} argument(s), found {}",
                        sig.params.len(),
                        args.len()
                    ),
                    span,
                )
                .with_expected(sig.params.len().to_string())
                .with_actual(args.len().to_string()),
            );
        }
        for eff in &sig.effects {
            self.require_effect_with_actual(eff, Some(&sig.effects), fn_name, span);
        }
        let mut typed_args = Vec::with_capacity(args.len());
        typed_args.push(first_arg);
        for (idx, arg) in args.iter().enumerate().skip(1) {
            let exp = sig.params.get(idx).map(|(_, t)| t);
            let ta = self.check_expr(arg, exp);
            if let Some(exp_ty) = exp {
                self.expect_ty_match(
                    exp_ty,
                    &ta.ty,
                    ta.span,
                    &format!("argument {} of `{fn_name}`", idx + 1),
                );
            }
            typed_args.push(ta);
        }
        TypedExpr {
            kind: TypedExprKind::Call {
                func: fn_id,
                args: typed_args,
            },
            ty: sig.ret,
            span,
        }
    }

    fn try_check_html_call(&mut self, name: &str, args: &[Expr], span: Span) -> Option<TypedExpr> {
        let is_tag = matches!(
            name,
            "div" | "h1" | "h2" | "p" | "span" | "button" | "a" | "ul" | "li"
        );
        if !is_tag && name != "text" {
            return None;
        }
        let Some(&html_eid) = self.effect_names.get("Html") else {
            return None;
        };
        let html_def = self.effects[html_eid.0].clone();
        let find_op = |op_name: &str| html_def.ops.iter().position(|op| op.name == op_name);

        self.require_effect("Html", name, span);

        if name == "text" {
            if !self.check_arity("text", args, 1, span) {
                return Some(self.err_expr(span));
            }
            let content = self.check_expr(&args[0], Some(&Ty::String));
            self.expect_ty_match(&Ty::String, &content.ty, content.span, "argument of `text`");
            let op_idx = find_op("text")?;
            return Some(TypedExpr {
                kind: TypedExprKind::EffectOpCall {
                    effect_id: html_eid,
                    effect_name: "Html".to_string(),
                    op_idx,
                    op_name: "text".to_string(),
                    args: vec![content],
                },
                ty: Ty::Unit,
                span,
            });
        }

        if !self.check_arity(name, args, 2, span) {
            return Some(self.err_expr(span));
        }
        let Some(&TypeSymbol::Enum(attr_eid)) = self.type_names.get("Attr") else {
            return Some(self.err_expr(span));
        };
        let attr_ty = Ty::Enum(attr_eid);

        // Lower attribute array literals directly to stack-allocated `Array[Attr, N]` (zero heap allocation).
        let (typed_attrs, is_empty_lit) = if let ExprKind::ArrayLit(elems) = &args[0].kind {
            let mut typed_elems = Vec::with_capacity(elems.len());
            for e in elems {
                let te = self.check_expr(e, Some(&attr_ty));
                self.expect_ty_match(&attr_ty, &te.ty, te.span, "HTML attribute element");
                typed_elems.push(te);
            }
            let n = typed_elems.len();
            (
                TypedExpr {
                    kind: TypedExprKind::ArrayLit {
                        elems: typed_elems,
                        is_vec: false,
                    },
                    ty: Ty::Array(Box::new(attr_ty.clone()), n),
                    span: args[0].span,
                },
                n == 0,
            )
        } else {
            let ta = self.check_expr(&args[0], None);
            let resolved = self.resolve_ty(&ta.ty);
            if resolved != Ty::Error && resolved.iter_elem_ty().as_ref() != Some(&attr_ty) {
                self.diagnostics.push(
          self
            .diag(
              E0202_TYPE_MISMATCH,
              format!(
                "HTML element `{name}` expects attributes of type `Array[Attr, N]` / `Vec[Attr]`, found `{}`",
                self.ty_str(&resolved)
              ),
              ta.span,
            )
            .with_expected("Array[Attr, N] or Vec[Attr]")
            .with_actual(self.ty_str(&resolved)),
        );
            }
            (ta, false)
        };

        let ExprKind::Lambda(child_lam) = &args[1].kind else {
            self.diagnostics.push(
        self
          .diag(
            E0202_TYPE_MISMATCH,
            format!("HTML element `{name}` expects a zero-arg child lambda `|| {{ ... }}` as second argument"),
            args[1].span,
          )
          .with_expected("`|| { ... }` or `|| expr`"),
      );
            return Some(self.err_expr(span));
        };
        let typed_children = self.check_lambda(child_lam, vec![], Some(&Ty::Unit), false);
        self.expect_ty_match(
            &Ty::Unit,
            &typed_children.body.ty,
            typed_children.body.span,
            &format!("children body of `{name}`"),
        );

        let open_idx = find_op("open_tag")?;
        let attr_idx = find_op("attr")?;
        let close_idx = find_op("close_tag")?;

        let mut stmts = Vec::new();
        stmts.push(TypedStmt::Expr {
            expr: TypedExpr {
                kind: TypedExprKind::EffectOpCall {
                    effect_id: html_eid,
                    effect_name: "Html".to_string(),
                    op_idx: open_idx,
                    op_name: "open_tag".to_string(),
                    args: vec![TypedExpr {
                        kind: TypedExprKind::StringLit(name.to_string()),
                        ty: Ty::String,
                        span,
                    }],
                },
                ty: Ty::Unit,
                span,
            },
            span,
        });
        if !is_empty_lit {
            let aname = format!("__html_attr_{}", span.start);
            let avar = TypedExpr {
                kind: TypedExprKind::Var(aname.clone()),
                ty: attr_ty.clone(),
                span,
            };
            let emit_attr = TypedExpr {
                kind: TypedExprKind::EffectOpCall {
                    effect_id: html_eid,
                    effect_name: "Html".to_string(),
                    op_idx: attr_idx,
                    op_name: "attr".to_string(),
                    args: vec![avar],
                },
                ty: Ty::Unit,
                span,
            };
            stmts.push(TypedStmt::Expr {
                expr: TypedExpr {
                    kind: TypedExprKind::Traversal(TypedTraversal::Each {
                        source: Box::new(typed_attrs),
                        body: TypedLambda {
                            params: vec![(aname, attr_ty)],
                            body: TypedBlock {
                                stmts: vec![],
                                tail: Some(Box::new(emit_attr)),
                                ty: Ty::Unit,
                                span,
                            },
                            span,
                        },
                    }),
                    ty: Ty::Unit,
                    span,
                },
                span,
            });
        }
        stmts.extend(typed_children.body.stmts);
        if let Some(tail) = typed_children.body.tail {
            stmts.push(TypedStmt::Expr { expr: *tail, span });
        }
        let close_call = TypedExpr {
            kind: TypedExprKind::EffectOpCall {
                effect_id: html_eid,
                effect_name: "Html".to_string(),
                op_idx: close_idx,
                op_name: "close_tag".to_string(),
                args: vec![TypedExpr {
                    kind: TypedExprKind::StringLit(name.to_string()),
                    ty: Ty::String,
                    span,
                }],
            },
            ty: Ty::Unit,
            span,
        };

        Some(TypedExpr {
            kind: TypedExprKind::Block(TypedBlock {
                stmts,
                tail: Some(Box::new(close_call)),
                ty: Ty::Unit,
                span,
            }),
            ty: Ty::Unit,
            span,
        })
    }

    fn check_option_ctor(
        &mut self,
        variant_name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let expected_inner = match expected {
            Some(Ty::Option(inner)) => Some(inner.as_ref()),
            _ => None,
        };
        match variant_name {
            "Some" => {
                if !self.check_arity("Option::Some", args, 1, span) {
                    return self.err_expr(span);
                }
                let val =
                    crate::closure::erase_closure_to_fn(self.check_expr(&args[0], expected_inner));
                let inner_ty = val.ty.clone();
                TypedExpr {
                    kind: TypedExprKind::OptionSome(Box::new(val)),
                    ty: Ty::Option(Box::new(inner_ty)),
                    span,
                }
            }
            "None" => {
                let _ = self.check_arity("Option::None", args, 0, span);
                if let Some(inner) = expected_inner {
                    TypedExpr {
                        kind: TypedExprKind::OptionNone,
                        ty: Ty::Option(Box::new(inner.clone())),
                        span,
                    }
                } else {
                    TypedExpr {
                        kind: TypedExprKind::OptionNone,
                        ty: Ty::Option(Box::new(Ty::Unknown)),
                        span,
                    }
                }
            }
            _ => {
                self.diagnostics.push(self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!("`Option` has no variant `{variant_name}`"),
                    span,
                ));
                self.err_expr(span)
            }
        }
    }

    fn check_result_ctor(
        &mut self,
        variant_name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let (exp_ok, exp_err) = match expected {
            Some(Ty::Result(ok, err)) => (
                (ok.as_ref() != &Ty::Unknown).then_some(ok.as_ref()),
                (err.as_ref() != &Ty::Unknown).then_some(err.as_ref()),
            ),
            _ => (None, None),
        };
        match variant_name {
            "Ok" => {
                if !self.check_arity("Result::Ok", args, 1, span) {
                    return self.err_expr(span);
                }
                let val = crate::closure::erase_closure_to_fn(self.check_expr(&args[0], exp_ok));
                let ok_ty = val.ty.clone();
                let err_ty = exp_err.cloned().unwrap_or(Ty::Unknown);
                TypedExpr {
                    kind: TypedExprKind::ResultOk(Box::new(val)),
                    ty: Ty::Result(Box::new(ok_ty), Box::new(err_ty)),
                    span,
                }
            }
            "Err" => {
                if !self.check_arity("Result::Err", args, 1, span) {
                    return self.err_expr(span);
                }
                let val = crate::closure::erase_closure_to_fn(self.check_expr(&args[0], exp_err));
                let err_ty = val.ty.clone();
                let ok_ty = exp_ok.cloned().unwrap_or(Ty::Unknown);
                TypedExpr {
                    kind: TypedExprKind::ResultErr(Box::new(val)),
                    ty: Ty::Result(Box::new(ok_ty), Box::new(err_ty)),
                    span,
                }
            }
            _ => {
                self.diagnostics.push(self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!("`Result` has no variant `{variant_name}` (expected `Ok` or `Err`)"),
                    span,
                ));
                self.err_expr(span)
            }
        }
    }

    fn check_step_ctor(
        &mut self,
        variant_name: &str,
        args: &[Expr],
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        let exp_inner = match expected {
            Some(Ty::Step(inner)) if inner.as_ref() != &Ty::Unknown => Some(inner.as_ref()),
            _ => None,
        };
        match variant_name {
            "Continue" => {
                if !self.check_arity("Step::Continue", args, 1, span) {
                    return self.err_expr(span);
                }
                let val = crate::closure::erase_closure_to_fn(self.check_expr(&args[0], exp_inner));
                let t = val.ty.clone();
                TypedExpr {
                    kind: TypedExprKind::StepContinue(Box::new(val)),
                    ty: Ty::Step(Box::new(t)),
                    span,
                }
            }
            "Stop" => {
                if !self.check_arity("Step::Stop", args, 1, span) {
                    return self.err_expr(span);
                }
                let val = crate::closure::erase_closure_to_fn(self.check_expr(&args[0], exp_inner));
                let t = val.ty.clone();
                TypedExpr {
                    kind: TypedExprKind::StepStop(Box::new(val)),
                    ty: Ty::Step(Box::new(t)),
                    span,
                }
            }
            _ => {
                self.diagnostics.push(self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!(
                        "`Step` has no variant `{variant_name}` (expected `Continue` or `Stop`)"
                    ),
                    span,
                ));
                self.err_expr(span)
            }
        }
    }

    fn check_conv(
        &mut self,
        kind: ConvKind,
        target: &TypeExpr,
        expr: &Expr,
        span: Span,
    ) -> TypedExpr {
        let target_ty = self.resolve_type_expr(target);
        let mut inner = self.check_expr(expr, None);
        inner.ty = self.default_int_vars_deep(&inner.ty);
        if target_ty == Ty::Error || inner.ty == Ty::Error {
            return TypedExpr {
                kind: TypedExprKind::Error,
                ty: if kind == ConvKind::Narrow && target_ty != Ty::Error {
                    Ty::Option(Box::new(target_ty))
                } else {
                    target_ty
                },
                span,
            };
        }

        match kind {
            ConvKind::Bitcast => {
                let valid_32 = matches!(inner.ty, Ty::I32 | Ty::U32 | Ty::F32)
                    && matches!(target_ty, Ty::I32 | Ty::U32 | Ty::F32);
                let valid_64 = matches!(inner.ty, Ty::I64 | Ty::U64 | Ty::F64)
                    && matches!(target_ty, Ty::I64 | Ty::U64 | Ty::F64);
                if valid_32 || valid_64 {
                    TypedExpr {
                        kind: TypedExprKind::Bitcast {
                            expr: Box::new(inner),
                        },
                        ty: target_ty,
                        span,
                    }
                } else {
                    let src_s = self.ty_str(&inner.ty);
                    let dst_s = self.ty_str(&target_ty);
                    let hint = if matches!(
                        (&inner.ty, &target_ty),
                        (Ty::Struct(_) | Ty::Tuple(_) | Ty::Enum(_) | Ty::Id(_), _)
                            | (_, Ty::Struct(_) | Ty::Tuple(_) | Ty::Enum(_) | Ty::Id(_))
                    ) {
                        format!(
                            "Use `retag[{dst_s}](expr)` for zero-cost nominal/phantom/layout-identical type tag changes."
                        )
                    } else if inner.ty.is_numeric() && target_ty.is_numeric() {
                        format!(
                            "`bitcast` requires identical bit widths (`i32`/`u32`/`f32` or `i64`/`u64`/`f64`); use `widen[{dst_s}]`, `narrow[{dst_s}]`, or numeric `as` for width changes."
                        )
                    } else {
                        "`bitcast[Target](expr)` only supports same-bit-width numeric primitives (`i32`/`u32`/`f32` or `i64`/`u64`/`f64`).".to_string()
                    };
                    self.diagnostics.push(
            self
              .diag(
                E0209_INVALID_CONVERSION,
                format!("cannot `bitcast` from `{src_s}` to `{dst_s}`"),
                span,
              )
              .with_expected("same-bit-width numeric primitives (`i32`/`u32`/`f32` or `i64`/`u64`/`f64`)")
              .with_actual(format!("{src_s} -> {dst_s}"))
              .with_hint(hint),
          );
                    TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: target_ty,
                        span,
                    }
                }
            }
            ConvKind::Retag => {
                let both_different_prims = inner.ty != target_ty
                    && (inner.ty.is_numeric() || matches!(inner.ty, Ty::Bool | Ty::Char))
                    && (target_ty.is_numeric() || matches!(target_ty, Ty::Bool | Ty::Char));
                let mut visited = HashSet::new();
                if !both_different_prims
                    && self.retag_layout_compatible(&inner.ty, &target_ty, &mut visited)
                {
                    TypedExpr {
                        kind: TypedExprKind::Retag {
                            expr: Box::new(inner),
                        },
                        ty: target_ty,
                        span,
                    }
                } else {
                    let src_s = self.ty_str(&inner.ty);
                    let dst_s = self.ty_str(&target_ty);
                    let is_same_width_bitcast = (matches!(inner.ty, Ty::I32 | Ty::U32 | Ty::F32)
                        && matches!(target_ty, Ty::I32 | Ty::U32 | Ty::F32))
                        || (matches!(inner.ty, Ty::I64 | Ty::U64 | Ty::F64)
                            && matches!(target_ty, Ty::I64 | Ty::U64 | Ty::F64));
                    let hint = if is_same_width_bitcast {
                        format!(
                            "Use `bitcast[{dst_s}](expr)` for same-bit-width primitive bit reinterpretation."
                        )
                    } else if both_different_prims {
                        format!(
                            "Use `widen[{dst_s}]`, `narrow[{dst_s}]`, or `bitcast[{dst_s}]` for primitive numeric conversions."
                        )
                    } else {
                        "`retag[Target](expr)` requires strictly identical runtime memory layout and identical FBIP reference-counting (`RcInc`/`RcDec`) structure.".to_string()
                    };
                    self.diagnostics.push(
            self
              .diag(
                E0209_INVALID_CONVERSION,
                format!("cannot `retag` from `{src_s}` to `{dst_s}`: runtime layout or FBIP RC structure differs"),
                span,
              )
              .with_expected(dst_s)
              .with_actual(src_s)
              .with_hint(hint),
          );
                    TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: target_ty,
                        span,
                    }
                }
            }
            ConvKind::Widen => {
                if is_lossless_widen(&inner.ty, &target_ty) {
                    TypedExpr {
                        kind: TypedExprKind::Widen {
                            expr: Box::new(inner),
                        },
                        ty: target_ty,
                        span,
                    }
                } else {
                    let src_s = self.ty_str(&inner.ty);
                    let dst_s = self.ty_str(&target_ty);
                    let hint = widen_rejection_hint(&inner.ty, &target_ty, &src_s, &dst_s);
                    self.diagnostics.push(
                        self.diag(
                            E0209_INVALID_CONVERSION,
                            format!("invalid lossless widening `widen[{dst_s}]` from `{src_s}`"),
                            span,
                        )
                        .with_expected(WIDEN_EXPECTED_DESC)
                        .with_actual(format!("{src_s} -> {dst_s}"))
                        .with_hint(hint),
                    );
                    TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: target_ty,
                        span,
                    }
                }
            }
            ConvKind::Narrow => {
                let valid = matches!(
                    (&inner.ty, &target_ty),
                    (Ty::I64, Ty::I32)
                        | (Ty::I64, Ty::U64)
                        | (Ty::U64, Ty::I64)
                        | (Ty::F64, Ty::I64)
                        | (Ty::F64, Ty::I32)
                        | (Ty::F64, Ty::F32)
                        | (Ty::F32, Ty::I32)
                );
                let opt_ty = Ty::Option(Box::new(target_ty.clone()));
                if valid {
                    TypedExpr {
                        kind: TypedExprKind::Narrow {
                            expr: Box::new(inner),
                        },
                        ty: opt_ty,
                        span,
                    }
                } else {
                    let src_s = self.ty_str(&inner.ty);
                    let dst_s = self.ty_str(&target_ty);
                    self.diagnostics.push(
            self
              .diag(
                E0209_INVALID_CONVERSION,
                format!("invalid checked narrowing `narrow[{dst_s}]` from `{src_s}`"),
                span,
              )
              .with_expected("`i64->i32`, `i64->u64`, `u64->i64`, `f64->i64`, `f64->i32`, `f64->f32`, or `f32->i32`")
              .with_actual(format!("{src_s} -> {dst_s}"))
              .with_hint(format!("Use `widen[{dst_s}](expr)` for lossless widening conversions.")),
          );
                    TypedExpr {
                        kind: TypedExprKind::Error,
                        ty: opt_ty,
                        span,
                    }
                }
            }
        }
    }

    fn check_binary(
        &mut self,
        op: BinaryOp,
        lhs: &Expr,
        rhs: &Expr,
        expected: Option<&Ty>,
        span: Span,
    ) -> TypedExpr {
        match op {
            BinaryOp::And | BinaryOp::Or => {
                let tl = self.check_expr(lhs, Some(&Ty::Bool));
                let tr = self.check_expr(rhs, Some(&Ty::Bool));
                self.expect_ty_match(
                    &Ty::Bool,
                    &tl.ty,
                    tl.span,
                    &format!("left operand of `{}`", op.symbol()),
                );
                self.expect_ty_match(
                    &Ty::Bool,
                    &tr.ty,
                    tr.span,
                    &format!("right operand of `{}`", op.symbol()),
                );
                TypedExpr {
                    kind: TypedExprKind::Binary {
                        op,
                        lhs: Box::new(tl),
                        rhs: Box::new(tr),
                    },
                    ty: Ty::Bool,
                    span,
                }
            }
            BinaryOp::BitAnd
            | BinaryOp::BitXor
            | BinaryOp::BitOr
            | BinaryOp::Shl
            | BinaryOp::Shr => {
                let int_exp = expected.filter(|t| self.is_integer_or_int_var(t));
                let tl = self.check_expr(lhs, int_exp);
                let rhs_exp = if self.is_integer_or_int_var(&tl.ty) {
                    Some(&tl.ty)
                } else {
                    int_exp
                };
                let tr = self.check_expr(rhs, rhs_exp);
                self.expect_ty_match(
                    &tl.ty,
                    &tr.ty,
                    tr.span,
                    &format!("right operand of `{}`", op.symbol()),
                );
                let resolved_ty = self.resolve_ty(&tl.ty);

                if resolved_ty != Ty::Error
                    && !matches!(resolved_ty, Ty::Var(_))
                    && !resolved_ty.is_integer()
                {
                    self.diagnostics.push(
                        self.diag(
                            E0208_INVALID_OPERATION,
                            format!(
                                "cannot apply `{}` to type `{}`",
                                op.symbol(),
                                self.ty_str(&resolved_ty)
                            ),
                            span,
                        )
                        .with_expected(
                            "integer type (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`)",
                        )
                        .with_actual(self.ty_str(&resolved_ty)),
                    );
                }
                TypedExpr {
                    kind: TypedExprKind::Binary {
                        op,
                        lhs: Box::new(tl),
                        rhs: Box::new(tr),
                    },
                    ty: resolved_ty,
                    span,
                }
            }
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
                let num_exp = expected.filter(|t| {
                    self.is_numeric_or_int_var(t) || self.satisfies_trait(t, "Numeric")
                });
                let tl = self.check_expr(lhs, num_exp);
                let rhs_exp = if self.is_numeric_or_int_var(&tl.ty)
                    || self.satisfies_trait(&tl.ty, "Numeric")
                {
                    Some(&tl.ty)
                } else {
                    num_exp
                };
                let tr = self.check_expr(rhs, rhs_exp);
                self.expect_ty_match(
                    &tl.ty,
                    &tr.ty,
                    tr.span,
                    &format!("right operand of `{}`", op.symbol()),
                );
                let resolved_ty = self.resolve_ty(&tl.ty);

                if resolved_ty != Ty::Error && !matches!(resolved_ty, Ty::Var(_)) {
                    if matches!(resolved_ty, Ty::Struct(_) | Ty::Enum(_))
                        && self.satisfies_trait(&resolved_ty, "Numeric")
                    {
                        let method = match op {
                            BinaryOp::Add => "add",
                            BinaryOp::Sub => "sub",
                            BinaryOp::Mul => "mul",
                            BinaryOp::Div => "div",
                            BinaryOp::Rem => "rem",
                            _ => unreachable!(),
                        };
                        if let Some(call) = self.build_numeric_method_call(
                            method,
                            &resolved_ty,
                            vec![tl.clone(), tr.clone()],
                            span,
                        ) {
                            return call;
                        }
                    }
                    let is_num_param = matches!(&resolved_ty, Ty::TypeParam(_))
                        && self.satisfies_trait(&resolved_ty, "Numeric");
                    let valid = resolved_ty.is_numeric() || is_num_param;
                    if !valid {
                        self.diagnostics.push(
              self
                .diag(
                  E0208_INVALID_OPERATION,
                  format!("cannot apply `{}` to type `{}`", op.symbol(), self.ty_str(&resolved_ty)),
                  span,
                )
                .with_expected("numeric type (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`)")
                .with_actual(self.ty_str(&resolved_ty)),
            );
                    }
                }
                TypedExpr {
                    kind: TypedExprKind::Binary {
                        op,
                        lhs: Box::new(tl),
                        rhs: Box::new(tr),
                    },
                    ty: resolved_ty,
                    span,
                }
            }
            BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge => {
                let tl = self.check_expr(lhs, None);
                let rhs_exp = if tl.ty != Ty::Error
                    && (!matches!(tl.ty, Ty::Var(_)) || self.is_int_lit_var(&tl.ty))
                {
                    Some(&tl.ty)
                } else {
                    None
                };
                let tr = self.check_expr(rhs, rhs_exp);
                self.expect_ty_match(
                    &tl.ty,
                    &tr.ty,
                    tr.span,
                    &format!("right operand of `{}`", op.symbol()),
                );
                let mut tl = tl;
                let mut tr = tr;
                tl.ty = self.resolve_ty(&tl.ty);
                tr.ty = self.resolve_ty(&tr.ty);

                if tl.ty == Ty::Error || tr.ty == Ty::Error {
                    return self.err_expr(span);
                }

                // Primitive fast paths (floats go through `build_eq_expr` / `build_cmp_expr` for unified total order)
                let is_prim_eq = self.is_integer_or_int_var(&tl.ty)
                    || matches!(tl.ty, Ty::Bool | Ty::Char | Ty::Id(_));
                let is_prim_ord = self.is_integer_or_int_var(&tl.ty) || tl.ty == Ty::Char;

                if matches!(op, BinaryOp::Eq | BinaryOp::Ne) {
                    if is_prim_eq {
                        return TypedExpr {
                            kind: TypedExprKind::Binary {
                                op,
                                lhs: Box::new(tl),
                                rhs: Box::new(tr),
                            },
                            ty: Ty::Bool,
                            span,
                        };
                    }
                    // Dispatch to `Eq.eq` (handles String, user Struct/Enum with Eq, Option, Tuple, TypeParam).
                    let eq_expr = self.build_eq_expr(tl, tr, span);
                    return if op == BinaryOp::Ne {
                        self.negate_bool(eq_expr, span)
                    } else {
                        eq_expr
                    };
                }

                if is_prim_ord {
                    return TypedExpr {
                        kind: TypedExprKind::Binary {
                            op,
                            lhs: Box::new(tl),
                            rhs: Box::new(tr),
                        },
                        ty: Ty::Bool,
                        span,
                    };
                }

                // Dispatch `<`, `<=`, `>`, `>=` to `Ord.cmp(lhs, rhs) <op> 0`.
                let cmp_expr = self.build_cmp_expr(tl, tr, span);
                TypedExpr {
                    kind: TypedExprKind::Binary {
                        op,
                        lhs: Box::new(cmp_expr),
                        rhs: Box::new(TypedExpr {
                            kind: TypedExprKind::IntLit(0),
                            ty: Ty::I64,
                            span,
                        }),
                    },
                    ty: Ty::Bool,
                    span,
                }
            }
        }
    }

    fn check_lowercase_prelude_variant_typo(&mut self, pat: &Pattern) {
        if let PatternKind::Var(ref vname) = pat.kind
            && let Some(suggested) = match vname.as_str() {
                "some" => Some("Some(...)"),
                "none" => Some("None"),
                "ok" => Some("Ok(...)"),
                "err" => Some("Err(...)"),
                "continue" => Some("Continue(...)"),
                "stop" => Some("Stop(...)"),
                _ => None,
            }
        {
            self.diagnostics.push(
        self
          .diag(
            E0203_UNDEFINED_SYMBOL,
            format!("lowercase prelude variant name `{vname}` cannot be used as a catch-all pattern in `match`"),
            pat.span,
          )
          .with_expected(format!("`{suggested}` or `_`"))
          .with_actual(format!("`{vname}`"))
          .with_hint(format!(
            "Did you mean the capitalized variant `{suggested}`? To match any value intentionally, use `_` or a distinct variable name."
          )),
      );
        }
    }

    fn check_pattern(&mut self, pat: &Pattern, expected_ty: &Ty) -> TypedPattern {
        self.check_pattern_in_mode(pat, expected_ty, false)
    }

    fn check_pattern_in_mode(
        &mut self,
        pat: &Pattern,
        expected_ty: &Ty,
        is_match_pattern: bool,
    ) -> TypedPattern {
        let span = pat.span;
        match &pat.kind {
            PatternKind::Wildcard => TypedPattern {
                kind: TypedPatternKind::Wildcard,
                ty: expected_ty.clone(),
                span,
            },
            PatternKind::Var(name) => {
                if is_match_pattern && name == "None" {
                    return self.check_option_pattern("None", &[], expected_ty, span, true);
                }
                if is_match_pattern
                    && let Some((enum_name, variant_name)) =
                        self.imported_enum_variants.get(name).cloned()
                    && let Some(TypeSymbol::Enum(enum_id)) =
                        self.lookup_type_symbol_in_scope(&enum_name)
                    && self.enums[enum_id.0]
                        .variants
                        .iter()
                        .any(|v| v.name == variant_name && v.payloads.is_empty())
                {
                    return self.check_pattern_in_mode(
                        &Pattern {
                            kind: PatternKind::Enum {
                                enum_name,
                                variant_name,
                                args: vec![],
                            },
                            span,
                        },
                        expected_ty,
                        true,
                    );
                }
                let _ = self.check_forbidden_shadow(
                    name,
                    if is_match_pattern {
                        "match binding"
                    } else {
                        "binding"
                    },
                    span,
                    is_match_pattern,
                );
                self.define_var(name.clone(), expected_ty.clone());
                TypedPattern {
                    kind: TypedPatternKind::Var(name.clone()),
                    ty: expected_ty.clone(),
                    span,
                }
            }
            PatternKind::IntLit(v) => {
                if *expected_ty != Ty::Error && !self.is_integer_or_int_var(expected_ty) {
                    self.expect_ty_match(expected_ty, &Ty::I64, span, "integer pattern");
                }
                TypedPattern {
                    kind: TypedPatternKind::IntLit(*v),
                    ty: expected_ty.clone(),
                    span,
                }
            }
            PatternKind::CharLit(c) => {
                self.expect_ty_match(expected_ty, &Ty::Char, span, "char pattern");
                TypedPattern {
                    kind: TypedPatternKind::CharLit(*c),
                    ty: Ty::Char,
                    span,
                }
            }
            PatternKind::BoolLit(v) => {
                self.expect_ty_match(expected_ty, &Ty::Bool, span, "boolean pattern");
                TypedPattern {
                    kind: TypedPatternKind::BoolLit(*v),
                    ty: Ty::Bool,
                    span,
                }
            }
            PatternKind::StringLit(s) => {
                self.expect_ty_match(expected_ty, &Ty::String, span, "string pattern");
                TypedPattern {
                    kind: TypedPatternKind::StringLit(s.clone()),
                    ty: Ty::String,
                    span,
                }
            }
            PatternKind::Unit => {
                if let Ty::Struct(type_id) = expected_ty
                    && self.structs[type_id.0].fields.is_empty()
                {
                    return TypedPattern {
                        kind: TypedPatternKind::NominalTuple {
                            type_id: *type_id,
                            fields: Vec::new(),
                        },
                        ty: expected_ty.clone(),
                        span,
                    };
                }
                self.expect_ty_match(expected_ty, &Ty::Unit, span, "unit pattern");
                TypedPattern {
                    kind: TypedPatternKind::Unit,
                    ty: Ty::Unit,
                    span,
                }
            }
            PatternKind::Tuple(sub_pats) => match expected_ty {
                Ty::Tuple(elem_tys) => {
                    if sub_pats.len() != elem_tys.len() {
                        self.diagnostics.push(
                            self.diag(
                                E0206_ARITY_MISMATCH,
                                format!(
                                    "tuple pattern has {} elements, expected {}",
                                    sub_pats.len(),
                                    elem_tys.len()
                                ),
                                span,
                            )
                            .with_expected(elem_tys.len().to_string())
                            .with_actual(sub_pats.len().to_string()),
                        );
                    }
                    let typed_subs = sub_pats
                        .iter()
                        .enumerate()
                        .map(|(i, p)| {
                            let ety = elem_tys.get(i).cloned().unwrap_or(Ty::Error);
                            self.check_pattern_in_mode(p, &ety, is_match_pattern)
                        })
                        .collect();
                    TypedPattern {
                        kind: TypedPatternKind::Tuple(typed_subs),
                        ty: expected_ty.clone(),
                        span,
                    }
                }
                Ty::Struct(type_id) => {
                    let type_id = *type_id;
                    let def = self.structs[type_id.0].clone();
                    if sub_pats.len() != def.fields.len() {
                        self.diagnostics.push(
                            self.diag(
                                E0206_ARITY_MISMATCH,
                                format!(
                                    "tuple pattern has {} elements, but `{}` has {} field(s)",
                                    sub_pats.len(),
                                    def.name,
                                    def.fields.len()
                                ),
                                span,
                            )
                            .with_expected(def.fields.len().to_string())
                            .with_actual(sub_pats.len().to_string()),
                        );
                    }
                    let typed_subs = sub_pats
                        .iter()
                        .enumerate()
                        .map(|(i, p)| {
                            let fty = def
                                .fields
                                .get(i)
                                .map(|(_, t)| t.clone())
                                .unwrap_or(Ty::Error);
                            self.check_pattern_in_mode(p, &fty, is_match_pattern)
                        })
                        .collect();
                    TypedPattern {
                        kind: TypedPatternKind::NominalTuple {
                            type_id,
                            fields: typed_subs,
                        },
                        ty: Ty::Struct(type_id),
                        span,
                    }
                }
                Ty::Error => TypedPattern {
                    kind: TypedPatternKind::Wildcard,
                    ty: Ty::Error,
                    span,
                },
                other => {
                    self.diagnostics.push(
                        self.diag(
                            E0202_TYPE_MISMATCH,
                            format!("tuple pattern does not match type `{}`", self.ty_str(other)),
                            span,
                        )
                        .with_expected(self.ty_str(other))
                        .with_actual("tuple pattern"),
                    );
                    TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: Ty::Error,
                        span,
                    }
                }
            },
            PatternKind::Enum {
                enum_name,
                variant_name,
                args,
            } => {
                if enum_name == "Option" {
                    return self.check_option_pattern(
                        variant_name,
                        args,
                        expected_ty,
                        span,
                        is_match_pattern,
                    );
                }
                if enum_name == "Result" {
                    return self.check_result_pattern(
                        variant_name,
                        args,
                        expected_ty,
                        span,
                        is_match_pattern,
                    );
                }
                if enum_name == "Step" {
                    return self.check_step_pattern(
                        variant_name,
                        args,
                        expected_ty,
                        span,
                        is_match_pattern,
                    );
                }
                let enum_id = if enum_name.starts_with("std::") {
                    self.resolve_std_enum_in_pattern(enum_name, variant_name, expected_ty, span)
                } else if let Some(TypeSymbol::Enum(id)) =
                    self.lookup_type_symbol_in_scope(enum_name)
                {
                    Some(id)
                } else if self.lookup_generic_enum_in_scope(enum_name).is_some()
                    && let Ty::Enum(eid) = expected_ty
                    && self.enums[eid.0].name.starts_with(&format!("{enum_name}["))
                {
                    Some(*eid)
                } else {
                    None
                };
                let Some(enum_id) = enum_id else {
                    if !self.missing_std_spans.contains(&span) && !enum_name.starts_with("std::") {
                        self.diagnostics.push(self.diag(
                            E0203_UNDEFINED_SYMBOL,
                            format!("undefined enum `{enum_name}` in pattern"),
                            span,
                        ));
                    }
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: Ty::Error,
                        span,
                    };
                };
                self.expect_ty_match(expected_ty, &Ty::Enum(enum_id), span, "enum pattern");
                let enum_def = self.enums[enum_id.0].clone();
                let Some(variant) = enum_def.variants.iter().find(|v| v.name == *variant_name)
                else {
                    self.diagnostics.push(self.diag(
                        E0203_UNDEFINED_SYMBOL,
                        format!("enum `{enum_name}` has no variant `{variant_name}`"),
                        span,
                    ));
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: Ty::Error,
                        span,
                    };
                };

                if args.len() != variant.payloads.len() {
                    self.diagnostics.push(
            self
              .diag(
                E0206_ARITY_MISMATCH,
                format!(
                  "pattern `{enum_name}::{variant_name}` expects {} field(s), found {}",
                  variant.payloads.len(),
                  args.len()
                ),
                span,
              )
              .with_expected(variant.payloads.len().to_string())
              .with_actual(args.len().to_string()),
          );
                }
                let typed_args = args
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let pty = variant.payloads.get(i).cloned().unwrap_or(Ty::Error);
                        self.check_pattern_in_mode(p, &pty, is_match_pattern)
                    })
                    .collect();

                TypedPattern {
                    kind: TypedPatternKind::Enum {
                        enum_id,
                        tag: variant.tag,
                        args: typed_args,
                    },
                    ty: Ty::Enum(enum_id),
                    span,
                }
            }
        }
    }

    fn check_option_pattern(
        &mut self,
        variant_name: &str,
        args: &[Pattern],
        expected_ty: &Ty,
        span: Span,
        is_match_pattern: bool,
    ) -> TypedPattern {
        let inner_ty = match expected_ty {
            Ty::Option(inner) => inner.as_ref().clone(),
            Ty::Error => Ty::Error,
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`Option::{variant_name}` pattern does not match type `{}`",
                            self.ty_str(other)
                        ),
                        span,
                    )
                    .with_expected(self.ty_str(other))
                    .with_actual("Option[_]"),
                );
                return TypedPattern {
                    kind: TypedPatternKind::Wildcard,
                    ty: Ty::Error,
                    span,
                };
            }
        };

        match variant_name {
            "Some" => {
                if args.len() != 1 {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "pattern `Option::Some` expects 1 field, found {}",
                                args.len()
                            ),
                            span,
                        )
                        .with_expected("1")
                        .with_actual(args.len().to_string()),
                    );
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: expected_ty.clone(),
                        span,
                    };
                }
                let sub = self.check_pattern_in_mode(&args[0], &inner_ty, is_match_pattern);
                TypedPattern {
                    kind: TypedPatternKind::OptionSome(Box::new(sub)),
                    ty: expected_ty.clone(),
                    span,
                }
            }
            "None" => {
                if !args.is_empty() {
                    self.diagnostics.push(
                        self.diag(
                            E0206_ARITY_MISMATCH,
                            format!(
                                "pattern `Option::None` expects 0 fields, found {}",
                                args.len()
                            ),
                            span,
                        )
                        .with_expected("0")
                        .with_actual(args.len().to_string()),
                    );
                }
                TypedPattern {
                    kind: TypedPatternKind::OptionNone,
                    ty: expected_ty.clone(),
                    span,
                }
            }
            _ => {
                self.diagnostics.push(self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!("`Option` has no variant `{variant_name}`"),
                    span,
                ));
                TypedPattern {
                    kind: TypedPatternKind::Wildcard,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    fn check_result_pattern(
        &mut self,
        variant_name: &str,
        args: &[Pattern],
        expected_ty: &Ty,
        span: Span,
        is_match_pattern: bool,
    ) -> TypedPattern {
        let (ok_ty, err_ty) = match expected_ty {
            Ty::Result(ok, err) => ((**ok).clone(), (**err).clone()),
            Ty::Error => (Ty::Error, Ty::Error),
            _ => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "pattern `Result.{variant_name}` cannot match type `{}`",
                            self.ty_str(expected_ty)
                        ),
                        span,
                    )
                    .with_expected("Result[T, E]")
                    .with_actual(self.ty_str(expected_ty)),
                );
                return TypedPattern {
                    kind: TypedPatternKind::Wildcard,
                    ty: Ty::Error,
                    span,
                };
            }
        };

        match variant_name {
            "Ok" => {
                if args.len() != 1 {
                    self.diagnostics.push(self.diag(
                        E0206_ARITY_MISMATCH,
                        format!("pattern `Result::Ok` expects 1 field, found {}", args.len()),
                        span,
                    ));
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: expected_ty.clone(),
                        span,
                    };
                }
                let sub = self.check_pattern_in_mode(&args[0], &ok_ty, is_match_pattern);
                TypedPattern {
                    kind: TypedPatternKind::ResultOk(Box::new(sub)),
                    ty: expected_ty.clone(),
                    span,
                }
            }
            "Err" => {
                if args.len() != 1 {
                    self.diagnostics.push(self.diag(
                        E0206_ARITY_MISMATCH,
                        format!(
                            "pattern `Result::Err` expects 1 field, found {}",
                            args.len()
                        ),
                        span,
                    ));
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: expected_ty.clone(),
                        span,
                    };
                }
                let sub = self.check_pattern_in_mode(&args[0], &err_ty, is_match_pattern);
                TypedPattern {
                    kind: TypedPatternKind::ResultErr(Box::new(sub)),
                    ty: expected_ty.clone(),
                    span,
                }
            }
            _ => {
                self.diagnostics.push(self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!("`Result` has no variant `{variant_name}`"),
                    span,
                ));
                TypedPattern {
                    kind: TypedPatternKind::Wildcard,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    fn check_step_pattern(
        &mut self,
        variant_name: &str,
        args: &[Pattern],
        expected_ty: &Ty,
        span: Span,
        is_match_pattern: bool,
    ) -> TypedPattern {
        let inner_ty = match expected_ty {
            Ty::Step(t) => t.as_ref().clone(),
            Ty::Error => Ty::Error,
            other => {
                self.diagnostics.push(
                    self.diag(
                        E0202_TYPE_MISMATCH,
                        format!(
                            "`Step::{variant_name}` pattern does not match type `{}`",
                            self.ty_str(other)
                        ),
                        span,
                    )
                    .with_expected(self.ty_str(other))
                    .with_actual("Step[_]"),
                );
                return TypedPattern {
                    kind: TypedPatternKind::Wildcard,
                    ty: Ty::Error,
                    span,
                };
            }
        };

        match variant_name {
            "Continue" => {
                if args.len() != 1 {
                    self.diagnostics.push(self.diag(
                        E0206_ARITY_MISMATCH,
                        format!(
                            "pattern `Step::Continue` expects 1 field, found {}",
                            args.len()
                        ),
                        span,
                    ));
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: expected_ty.clone(),
                        span,
                    };
                }
                let sub = self.check_pattern_in_mode(&args[0], &inner_ty, is_match_pattern);
                TypedPattern {
                    kind: TypedPatternKind::StepContinue(Box::new(sub)),
                    ty: expected_ty.clone(),
                    span,
                }
            }
            "Stop" => {
                if args.len() != 1 {
                    self.diagnostics.push(self.diag(
                        E0206_ARITY_MISMATCH,
                        format!("pattern `Step::Stop` expects 1 field, found {}", args.len()),
                        span,
                    ));
                    return TypedPattern {
                        kind: TypedPatternKind::Wildcard,
                        ty: expected_ty.clone(),
                        span,
                    };
                }
                let sub = self.check_pattern_in_mode(&args[0], &inner_ty, is_match_pattern);
                TypedPattern {
                    kind: TypedPatternKind::StepStop(Box::new(sub)),
                    ty: expected_ty.clone(),
                    span,
                }
            }
            _ => {
                self.diagnostics.push(self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!("`Step` has no variant `{variant_name}`"),
                    span,
                ));
                TypedPattern {
                    kind: TypedPatternKind::Wildcard,
                    ty: Ty::Error,
                    span,
                }
            }
        }
    }

    fn is_uninhabited_ty(&self, ty: &Ty) -> bool {
        matches!(ty, Ty::Never)
            || matches!(ty, Ty::Enum(eid) if self.enums[eid.0].variants.is_empty())
    }

    fn matrix_exhaustive(&self, tys: &[Ty], rows: &[Vec<PatCell<'_>>], depth: usize) -> bool {
        if rows.is_empty() {
            return false;
        }
        if tys.is_empty() || tys.iter().any(|t| self.is_uninhabited_ty(t)) {
            return true;
        }
        if depth > 16 {
            return false;
        }
        let head_ty = &tys[0];
        let rest_tys = &tys[1..];

        // Fast path: if every row's leading column is a wildcard/binding, drop column 0 directly.
        if rows.iter().all(|r| pat_cell_is_any(&r[0])) {
            let stripped: Vec<Vec<PatCell<'_>>> = rows.iter().map(|r| r[1..].to_vec()).collect();
            return self.matrix_exhaustive(rest_tys, &stripped, depth + 1);
        }

        fn push_any_prefix<'a>(
            out: &mut Vec<Vec<PatCell<'a>>>,
            arity: usize,
            tail: &[PatCell<'a>],
        ) {
            let mut row = Vec::with_capacity(arity + tail.len());
            row.extend(std::iter::repeat_n(PatCell::Any, arity));
            row.extend_from_slice(tail);
            out.push(row);
        }

        fn push_sub_prefix<'a>(
            out: &mut Vec<Vec<PatCell<'a>>>,
            subs: &[&'a TypedPattern],
            tail: &[PatCell<'a>],
        ) {
            let mut row = Vec::with_capacity(subs.len() + tail.len());
            for &sp in subs {
                row.push(PatCell::Pat(sp));
            }
            row.extend_from_slice(tail);
            out.push(row);
        }

        match head_ty {
            Ty::Bool => {
                for expected in [false, true] {
                    let mut spec = Vec::new();
                    for r in rows {
                        match r[0] {
                            PatCell::Any => push_any_prefix(&mut spec, 0, &r[1..]),
                            PatCell::Pat(p) if is_irrefutable(p) => {
                                push_any_prefix(&mut spec, 0, &r[1..])
                            }
                            PatCell::Pat(p) if matches!(p.kind, TypedPatternKind::BoolLit(b) if b == expected) =>
                            {
                                push_sub_prefix(&mut spec, &[], &r[1..]);
                            }
                            _ => {}
                        }
                    }
                    if !self.matrix_exhaustive(rest_tys, &spec, depth + 1) {
                        return false;
                    }
                }
                true
            }
            Ty::Unit => {
                let mut spec = Vec::new();
                for r in rows {
                    match r[0] {
                        PatCell::Any => push_any_prefix(&mut spec, 0, &r[1..]),
                        PatCell::Pat(p)
                            if is_irrefutable(p) || matches!(p.kind, TypedPatternKind::Unit) =>
                        {
                            push_sub_prefix(&mut spec, &[], &r[1..]);
                        }
                        _ => {}
                    }
                }
                self.matrix_exhaustive(rest_tys, &spec, depth + 1)
            }
            Ty::Option(inner) => {
                let mut none_spec = Vec::new();
                let mut some_spec = Vec::new();
                for r in rows {
                    match r[0] {
                        PatCell::Any => {
                            push_any_prefix(&mut none_spec, 0, &r[1..]);
                            push_any_prefix(&mut some_spec, 1, &r[1..]);
                        }
                        PatCell::Pat(p) if is_irrefutable(p) => {
                            push_any_prefix(&mut none_spec, 0, &r[1..]);
                            push_any_prefix(&mut some_spec, 1, &r[1..]);
                        }
                        PatCell::Pat(p) => match &p.kind {
                            TypedPatternKind::OptionNone => {
                                push_sub_prefix(&mut none_spec, &[], &r[1..])
                            }
                            TypedPatternKind::OptionSome(sub) => {
                                push_sub_prefix(&mut some_spec, &[sub.as_ref()], &r[1..])
                            }
                            _ => {}
                        },
                    }
                }
                if !self.matrix_exhaustive(rest_tys, &none_spec, depth + 1) {
                    return false;
                }
                let mut some_tys = Vec::with_capacity(1 + rest_tys.len());
                some_tys.push((**inner).clone());
                some_tys.extend_from_slice(rest_tys);
                self.matrix_exhaustive(&some_tys, &some_spec, depth + 1)
            }
            Ty::Result(ok_ty, err_ty) => {
                let mut ok_spec = Vec::new();
                let mut err_spec = Vec::new();
                for r in rows {
                    match r[0] {
                        PatCell::Any => {
                            push_any_prefix(&mut ok_spec, 1, &r[1..]);
                            push_any_prefix(&mut err_spec, 1, &r[1..]);
                        }
                        PatCell::Pat(p) if is_irrefutable(p) => {
                            push_any_prefix(&mut ok_spec, 1, &r[1..]);
                            push_any_prefix(&mut err_spec, 1, &r[1..]);
                        }
                        PatCell::Pat(p) => match &p.kind {
                            TypedPatternKind::ResultOk(sub) => {
                                push_sub_prefix(&mut ok_spec, &[sub.as_ref()], &r[1..])
                            }
                            TypedPatternKind::ResultErr(sub) => {
                                push_sub_prefix(&mut err_spec, &[sub.as_ref()], &r[1..])
                            }
                            _ => {}
                        },
                    }
                }
                let mut ok_tys = Vec::with_capacity(1 + rest_tys.len());
                ok_tys.push((**ok_ty).clone());
                ok_tys.extend_from_slice(rest_tys);
                if !self.matrix_exhaustive(&ok_tys, &ok_spec, depth + 1) {
                    return false;
                }
                let mut err_tys = Vec::with_capacity(1 + rest_tys.len());
                err_tys.push((**err_ty).clone());
                err_tys.extend_from_slice(rest_tys);
                self.matrix_exhaustive(&err_tys, &err_spec, depth + 1)
            }
            Ty::Step(inner) => {
                let mut cont_spec = Vec::new();
                let mut stop_spec = Vec::new();
                for r in rows {
                    match r[0] {
                        PatCell::Any => {
                            push_any_prefix(&mut cont_spec, 1, &r[1..]);
                            push_any_prefix(&mut stop_spec, 1, &r[1..]);
                        }
                        PatCell::Pat(p) if is_irrefutable(p) => {
                            push_any_prefix(&mut cont_spec, 1, &r[1..]);
                            push_any_prefix(&mut stop_spec, 1, &r[1..]);
                        }
                        PatCell::Pat(p) => match &p.kind {
                            TypedPatternKind::StepContinue(sub) => {
                                push_sub_prefix(&mut cont_spec, &[sub.as_ref()], &r[1..])
                            }
                            TypedPatternKind::StepStop(sub) => {
                                push_sub_prefix(&mut stop_spec, &[sub.as_ref()], &r[1..])
                            }
                            _ => {}
                        },
                    }
                }
                let mut sub_tys = Vec::with_capacity(1 + rest_tys.len());
                sub_tys.push((**inner).clone());
                sub_tys.extend_from_slice(rest_tys);
                self.matrix_exhaustive(&sub_tys, &cont_spec, depth + 1)
                    && self.matrix_exhaustive(&sub_tys, &stop_spec, depth + 1)
            }
            Ty::Enum(enum_id) => {
                let variants = &self.enums[enum_id.0].variants;
                for v in variants {
                    let arity = v.payloads.len();
                    let mut spec = Vec::new();
                    for r in rows {
                        match r[0] {
                            PatCell::Any => push_any_prefix(&mut spec, arity, &r[1..]),
                            PatCell::Pat(p) if is_irrefutable(p) => {
                                push_any_prefix(&mut spec, arity, &r[1..])
                            }
                            PatCell::Pat(p) => {
                                if let TypedPatternKind::Enum {
                                    enum_id: peid,
                                    tag,
                                    args,
                                } = &p.kind
                                    && peid == enum_id
                                    && *tag == v.tag
                                    && args.len() == arity
                                {
                                    let refs: Vec<&TypedPattern> = args.iter().collect();
                                    push_sub_prefix(&mut spec, &refs, &r[1..]);
                                }
                            }
                        }
                    }
                    let mut sub_tys = Vec::with_capacity(arity + rest_tys.len());
                    sub_tys.extend_from_slice(&v.payloads);
                    sub_tys.extend_from_slice(rest_tys);
                    if !self.matrix_exhaustive(&sub_tys, &spec, depth + 1) {
                        return false;
                    }
                }
                true
            }
            Ty::Tuple(elem_tys) => {
                let arity = elem_tys.len();
                let mut spec = Vec::new();
                for r in rows {
                    match r[0] {
                        PatCell::Any => push_any_prefix(&mut spec, arity, &r[1..]),
                        PatCell::Pat(p) => match &p.kind {
                            TypedPatternKind::Wildcard | TypedPatternKind::Var(_) => {
                                push_any_prefix(&mut spec, arity, &r[1..])
                            }
                            TypedPatternKind::Tuple(subs) if subs.len() == arity => {
                                let refs: Vec<&TypedPattern> = subs.iter().collect();
                                push_sub_prefix(&mut spec, &refs, &r[1..]);
                            }
                            _ => {}
                        },
                    }
                }
                let mut sub_tys = Vec::with_capacity(arity + rest_tys.len());
                sub_tys.extend_from_slice(elem_tys);
                sub_tys.extend_from_slice(rest_tys);
                self.matrix_exhaustive(&sub_tys, &spec, depth + 1)
            }
            Ty::Struct(sid) => {
                let fields = &self.structs[sid.0].fields;
                let arity = fields.len();
                let mut spec = Vec::new();
                for r in rows {
                    match r[0] {
                        PatCell::Any => push_any_prefix(&mut spec, arity, &r[1..]),
                        PatCell::Pat(p) => match &p.kind {
                            TypedPatternKind::Wildcard | TypedPatternKind::Var(_) => {
                                push_any_prefix(&mut spec, arity, &r[1..])
                            }
                            TypedPatternKind::Unit if arity == 0 => {
                                push_sub_prefix(&mut spec, &[], &r[1..])
                            }
                            TypedPatternKind::NominalTuple {
                                type_id,
                                fields: subs,
                            } if type_id == sid && subs.len() == arity => {
                                let refs: Vec<&TypedPattern> = subs.iter().collect();
                                push_sub_prefix(&mut spec, &refs, &r[1..]);
                            }
                            _ => {}
                        },
                    }
                }
                let mut sub_tys = Vec::with_capacity(arity + rest_tys.len());
                for (_, ft) in fields {
                    sub_tys.push(ft.clone());
                }
                sub_tys.extend_from_slice(rest_tys);
                self.matrix_exhaustive(&sub_tys, &spec, depth + 1)
            }
            _ => {
                // Infinite domain (integers, chars, strings, collections, etc.): only wildcards/bindings cover all values.
                let default_rows: Vec<Vec<PatCell<'_>>> = rows
                    .iter()
                    .filter(|r| pat_cell_is_any(&r[0]))
                    .map(|r| r[1..].to_vec())
                    .collect();
                self.matrix_exhaustive(rest_tys, &default_rows, depth + 1)
            }
        }
    }

    fn check_match_exhaustiveness(&mut self, scrut_ty: &Ty, arms: &[TypedMatchArm], span: Span) {
        let has_catch_all = arms.iter().any(|arm| is_irrefutable(&arm.pattern));
        if has_catch_all {
            return;
        }
        let rows: Vec<Vec<PatCell<'_>>> = arms
            .iter()
            .map(|arm| vec![PatCell::Pat(&arm.pattern)])
            .collect();
        if self.matrix_exhaustive(std::slice::from_ref(scrut_ty), &rows, 0) {
            return;
        }

        match scrut_ty {
            Ty::Never => {}
            Ty::Enum(enum_id) => {
                let def = self.enums[enum_id.0].clone();
                let mut covered_tags = HashSet::new();
                for arm in arms {
                    if let TypedPatternKind::Enum { tag, args, .. } = &arm.pattern.kind
                        && args.iter().all(is_irrefutable)
                    {
                        covered_tags.insert(*tag);
                    }
                }
                let missing: Vec<String> = def
                    .variants
                    .iter()
                    .filter(|v| !covered_tags.contains(&v.tag))
                    .map(|v| {
                        if v.payloads.is_empty() {
                            format!("{}::{}", def.name, v.name)
                        } else {
                            let blanks = vec!["_"; v.payloads.len()].join(", ");
                            format!("{}::{}({blanks})", def.name, v.name)
                        }
                    })
                    .collect();

                if !missing.is_empty() {
                    self.diagnostics.push(
                        self.diag(
                            E0205_NON_EXHAUSTIVE_MATCH,
                            format!("non-exhaustive `match` on enum `{}`", def.name),
                            span,
                        )
                        .with_expected(format!("patterns covering {}", missing.join(", ")))
                        .with_hint(format!("Add missing arm(s) for: {}", missing.join(", "))),
                    );
                }
            }
            Ty::Option(_) => {
                let has_none = arms
                    .iter()
                    .any(|a| matches!(a.pattern.kind, TypedPatternKind::OptionNone));
                let has_some = arms.iter().any(|a| {
                    if let TypedPatternKind::OptionSome(sub) = &a.pattern.kind {
                        is_irrefutable(sub)
                    } else {
                        false
                    }
                });
                let mut missing = Vec::new();
                if !has_some {
                    missing.push("Option::Some(_)");
                }
                if !has_none {
                    missing.push("Option::None");
                }
                if !missing.is_empty() {
                    self.diagnostics.push(
                        self.diag(
                            E0205_NON_EXHAUSTIVE_MATCH,
                            "non-exhaustive `match` on `Option`",
                            span,
                        )
                        .with_hint(format!("Add missing arm(s) for: {}", missing.join(", "))),
                    );
                }
            }
            Ty::Result(ok_ty, err_ty) => {
                let ok_uninhabited = matches!(ok_ty.as_ref(), Ty::Never)
                    || matches!(ok_ty.as_ref(), Ty::Enum(eid) if self.enums[eid.0].variants.is_empty());
                let err_uninhabited = matches!(err_ty.as_ref(), Ty::Never)
                    || matches!(err_ty.as_ref(), Ty::Enum(eid) if self.enums[eid.0].variants.is_empty());
                let has_ok = ok_uninhabited
                    || arms.iter().any(|a| {
                        if let TypedPatternKind::ResultOk(sub) = &a.pattern.kind {
                            is_irrefutable(sub)
                        } else {
                            false
                        }
                    });
                let has_err = err_uninhabited
                    || arms.iter().any(|a| {
                        if let TypedPatternKind::ResultErr(sub) = &a.pattern.kind {
                            is_irrefutable(sub)
                        } else {
                            false
                        }
                    });
                let mut missing = Vec::new();
                if !has_ok {
                    missing.push("Result::Ok(_)");
                }
                if !has_err {
                    missing.push("Result::Err(_)");
                }
                if !missing.is_empty() {
                    self.diagnostics.push(
                        self.diag(
                            E0205_NON_EXHAUSTIVE_MATCH,
                            "non-exhaustive `match` on `Result`",
                            span,
                        )
                        .with_hint(format!("Add missing arm(s) for: {}", missing.join(", "))),
                    );
                }
            }
            Ty::Step(_) => {
                let has_cont = arms.iter().any(|a| {
                    if let TypedPatternKind::StepContinue(sub) = &a.pattern.kind {
                        is_irrefutable(sub)
                    } else {
                        false
                    }
                });
                let has_stop = arms.iter().any(|a| {
                    if let TypedPatternKind::StepStop(sub) = &a.pattern.kind {
                        is_irrefutable(sub)
                    } else {
                        false
                    }
                });
                let mut missing = Vec::new();
                if !has_cont {
                    missing.push("Step::Continue(_)");
                }
                if !has_stop {
                    missing.push("Step::Stop(_)");
                }
                if !missing.is_empty() {
                    self.diagnostics.push(
                        self.diag(
                            E0205_NON_EXHAUSTIVE_MATCH,
                            "non-exhaustive `match` on `Step`",
                            span,
                        )
                        .with_hint(format!("Add missing arm(s) for: {}", missing.join(", "))),
                    );
                }
            }
            Ty::Bool => {
                let has_true = arms
                    .iter()
                    .any(|a| matches!(a.pattern.kind, TypedPatternKind::BoolLit(true)));
                let has_false = arms
                    .iter()
                    .any(|a| matches!(a.pattern.kind, TypedPatternKind::BoolLit(false)));
                if !(has_true && has_false) {
                    let mut missing = Vec::new();
                    if !has_true {
                        missing.push("true");
                    }
                    if !has_false {
                        missing.push("false");
                    }
                    self.diagnostics.push(
                        self.diag(
                            E0205_NON_EXHAUSTIVE_MATCH,
                            "non-exhaustive `match` on `bool`",
                            span,
                        )
                        .with_hint(format!("Add missing arm(s) for: {}", missing.join(", "))),
                    );
                }
            }
            Ty::Unit => {
                let has_unit = arms
                    .iter()
                    .any(|a| matches!(a.pattern.kind, TypedPatternKind::Unit));
                if !has_unit {
                    self.diagnostics.push(
                        self.diag(
                            E0205_NON_EXHAUSTIVE_MATCH,
                            "non-exhaustive `match` on `()`",
                            span,
                        )
                        .with_hint("Add arm `() => ...` or `_ => ...`."),
                    );
                }
            }
            _ => {
                self.diagnostics.push(
                    self.diag(
                        E0205_NON_EXHAUSTIVE_MATCH,
                        format!("non-exhaustive `match` on type `{}`", self.ty_str(scrut_ty)),
                        span,
                    )
                    .with_hint("Add a wildcard arm `_ => ...` to cover all remaining values."),
                );
            }
        }
    }

    pub(crate) fn expect_ty_match(
        &mut self,
        expected: &Ty,
        actual: &Ty,
        span: Span,
        context: &str,
    ) {
        let act_r = self.resolve_ty(actual);
        if act_r == Ty::Never {
            return;
        }
        if self.unify_tys(expected, actual).is_some() {
            return;
        }
        let exp_r = self.resolve_ty(expected);
        let exp_s = self.ty_str(&exp_r);
        let act_s = self.ty_str(&act_r);
        self.diagnostics.push(
            self.diag(
                E0202_TYPE_MISMATCH,
                format!("type mismatch in {context}: expected `{exp_s}`, found `{act_s}`"),
                span,
            )
            .with_expected(exp_s)
            .with_actual(act_s),
        );
    }
}

#[derive(Clone, Copy)]
enum PatCell<'a> {
    Any,
    Pat(&'a TypedPattern),
}

fn pat_cell_is_any(cell: &PatCell<'_>) -> bool {
    match cell {
        PatCell::Any => true,
        PatCell::Pat(p) => matches!(
            p.kind,
            TypedPatternKind::Wildcard | TypedPatternKind::Var(_)
        ),
    }
}

fn is_irrefutable(pat: &TypedPattern) -> bool {
    match &pat.kind {
        TypedPatternKind::Wildcard | TypedPatternKind::Var(_) | TypedPatternKind::Unit => true,
        TypedPatternKind::Tuple(sub) | TypedPatternKind::NominalTuple { fields: sub, .. } => {
            sub.iter().all(is_irrefutable)
        }
        TypedPatternKind::IntLit(_)
        | TypedPatternKind::CharLit(_)
        | TypedPatternKind::BoolLit(_)
        | TypedPatternKind::StringLit(_)
        | TypedPatternKind::Enum { .. }
        | TypedPatternKind::OptionSome(_)
        | TypedPatternKind::OptionNone
        | TypedPatternKind::ResultOk(_)
        | TypedPatternKind::ResultErr(_)
        | TypedPatternKind::StepContinue(_)
        | TypedPatternKind::StepStop(_) => false,
    }
}

fn contains_type_param(ty: &Ty) -> bool {
    match ty {
        Ty::TypeParam(_) => true,
        Ty::Tuple(ts) => ts.iter().any(contains_type_param),
        Ty::Array(t, _)
        | Ty::Vec(t)
        | Ty::Slice(t)
        | Ty::Deque(t)
        | Ty::Set(t)
        | Ty::Heap(t)
        | Ty::Arena(t)
        | Ty::Id(t)
        | Ty::Grid(t)
        | Ty::NonEmpty(t)
        | Ty::Range(t)
        | Ty::RangeFrom(t)
        | Ty::Option(t)
        | Ty::Step(t) => contains_type_param(t),
        Ty::Map(a, b) | Ty::SortedMap(a, b) | Ty::Result(a, b) => {
            contains_type_param(a) || contains_type_param(b)
        }
        Ty::Fn { params, ret, .. } => {
            params.iter().any(contains_type_param) || contains_type_param(ret)
        }
        Ty::Closure(c) => c.params.iter().any(contains_type_param) || contains_type_param(&c.ret),
        Ty::FusedRecipe(r) => contains_type_param(&r.elem_ty),
        _ => false,
    }
}

fn infer_type_params(
    template: &Ty,
    actual: &Ty,
    structs: &[StructDef],
    enums: &[EnumDef],
    map: &mut HashMap<String, Ty>,
) {
    let mut visited_structs = HashSet::new();
    let mut visited_enums = HashSet::new();
    infer_type_params_rec(
        template,
        actual,
        structs,
        enums,
        map,
        &mut visited_structs,
        &mut visited_enums,
    );
}

fn infer_type_params_rec(
    template: &Ty,
    actual: &Ty,
    structs: &[StructDef],
    enums: &[EnumDef],
    map: &mut HashMap<String, Ty>,
    visited_structs: &mut HashSet<(usize, usize)>,
    visited_enums: &mut HashSet<(usize, usize)>,
) {
    if *actual == Ty::Error || *actual == Ty::Unknown {
        return;
    }
    match (template, actual) {
        (Ty::TypeParam(name), concrete) => {
            map.entry(name.clone()).or_insert_with(|| concrete.clone());
        }
        (Ty::Struct(s1), Ty::Struct(s2)) => {
            if s1 == s2 || !visited_structs.insert((s1.0, s2.0)) {
                return;
            }
            let d1 = &structs[s1.0];
            let d2 = &structs[s2.0];
            if d1.name.split('[').next() == d2.name.split('[').next()
                && d1.fields.len() == d2.fields.len()
            {
                for ((_, f1), (_, f2)) in d1.fields.iter().zip(d2.fields.iter()) {
                    infer_type_params_rec(
                        f1,
                        f2,
                        structs,
                        enums,
                        map,
                        visited_structs,
                        visited_enums,
                    );
                }
            }
        }
        (Ty::Enum(e1), Ty::Enum(e2)) => {
            if e1 == e2 || !visited_enums.insert((e1.0, e2.0)) {
                return;
            }
            let d1 = &enums[e1.0];
            let d2 = &enums[e2.0];
            if d1.name.split('[').next() == d2.name.split('[').next()
                && d1.variants.len() == d2.variants.len()
            {
                for (v1, v2) in d1.variants.iter().zip(d2.variants.iter()) {
                    if v1.payloads.len() == v2.payloads.len() {
                        for (p1, p2) in v1.payloads.iter().zip(v2.payloads.iter()) {
                            infer_type_params_rec(
                                p1,
                                p2,
                                structs,
                                enums,
                                map,
                                visited_structs,
                                visited_enums,
                            );
                        }
                    }
                }
            }
        }
        (Ty::Vec(t1), Ty::Vec(t2))
        | (Ty::Slice(t1), Ty::Slice(t2))
        | (Ty::Deque(t1), Ty::Deque(t2))
        | (Ty::Set(t1), Ty::Set(t2))
        | (Ty::Heap(t1), Ty::Heap(t2))
        | (Ty::Arena(t1), Ty::Arena(t2))
        | (Ty::Id(t1), Ty::Id(t2))
        | (Ty::Grid(t1), Ty::Grid(t2))
        | (Ty::NonEmpty(t1), Ty::NonEmpty(t2))
        | (Ty::Range(t1), Ty::Range(t2))
        | (Ty::RangeFrom(t1), Ty::RangeFrom(t2))
        | (Ty::Option(t1), Ty::Option(t2))
        | (Ty::Step(t1), Ty::Step(t2)) => {
            infer_type_params_rec(t1, t2, structs, enums, map, visited_structs, visited_enums)
        }
        (Ty::Array(t1, _), Ty::Array(t2, _)) => {
            infer_type_params_rec(t1, t2, structs, enums, map, visited_structs, visited_enums)
        }
        (Ty::Map(k1, v1), Ty::Map(k2, v2))
        | (Ty::SortedMap(k1, v1), Ty::SortedMap(k2, v2))
        | (Ty::Result(k1, v1), Ty::Result(k2, v2)) => {
            infer_type_params_rec(k1, k2, structs, enums, map, visited_structs, visited_enums);
            infer_type_params_rec(v1, v2, structs, enums, map, visited_structs, visited_enums);
        }
        (Ty::Tuple(a), Ty::Tuple(b)) if a.len() == b.len() => {
            for (x, y) in a.iter().zip(b.iter()) {
                infer_type_params_rec(x, y, structs, enums, map, visited_structs, visited_enums);
            }
        }
        _ => {}
    }
}

fn first_param_overlaps(a: Option<&Ty>, b: Option<&Ty>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => types_structurally_overlap(x, y),
        _ => false,
    }
}

fn types_structurally_overlap(a: &Ty, b: &Ty) -> bool {
    if matches!(a, Ty::TypeParam(_) | Ty::Var(_) | Ty::Error | Ty::Unknown)
        || matches!(b, Ty::TypeParam(_) | Ty::Var(_) | Ty::Error | Ty::Unknown)
    {
        return true;
    }
    match (a, b) {
        (Ty::Struct(x), Ty::Struct(y)) => x == y,
        (Ty::Enum(x), Ty::Enum(y)) => x == y,
        (Ty::Vec(x), Ty::Vec(y))
        | (Ty::Slice(x), Ty::Slice(y))
        | (Ty::Deque(x), Ty::Deque(y))
        | (Ty::Set(x), Ty::Set(y))
        | (Ty::Heap(x), Ty::Heap(y))
        | (Ty::Arena(x), Ty::Arena(y))
        | (Ty::Id(x), Ty::Id(y))
        | (Ty::Grid(x), Ty::Grid(y))
        | (Ty::NonEmpty(x), Ty::NonEmpty(y))
        | (Ty::Range(x), Ty::Range(y))
        | (Ty::RangeFrom(x), Ty::RangeFrom(y))
        | (Ty::Option(x), Ty::Option(y))
        | (Ty::Step(x), Ty::Step(y)) => types_structurally_overlap(x, y),
        (Ty::Array(x, n1), Ty::Array(y, n2)) => n1 == n2 && types_structurally_overlap(x, y),
        (Ty::Map(k1, v1), Ty::Map(k2, v2))
        | (Ty::SortedMap(k1, v1), Ty::SortedMap(k2, v2))
        | (Ty::Result(k1, v1), Ty::Result(k2, v2)) => {
            types_structurally_overlap(k1, k2) && types_structurally_overlap(v1, v2)
        }
        (Ty::Tuple(xs), Ty::Tuple(ys)) => {
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(ys.iter())
                    .all(|(x, y)| types_structurally_overlap(x, y))
        }
        _ => a == b,
    }
}

enum AdlOutcome {
    Resolved(TypedExpr),
    Blocked(String),
    PrivateInModule(String),
    NoFirstParamMatch {
        module: String,
        arg0_ty: Ty,
        candidates: String,
    },
    NotFound {
        module: Option<String>,
    },
}

fn is_builtin_len_ty(ty: &Ty) -> bool {
    matches!(
        ty,
        Ty::Vec(_)
            | Ty::Slice(_)
            | Ty::String
            | Ty::Array(_, _)
            | Ty::Deque(_)
            | Ty::Map(_, _)
            | Ty::Set(_)
            | Ty::SortedMap(_, _)
            | Ty::Heap(_)
            | Ty::Arena(_)
            | Ty::Grid(_)
            | Ty::SoaVec(_)
            | Ty::NonEmpty(_)
            | Ty::BitSet
            | Ty::Error
            | Ty::Var(_)
            | Ty::Unknown
    )
}

fn builtin_defining_module(ty: &Ty) -> Option<&'static str> {
    match ty {
        Ty::Vec(_) => Some("std::collections::vec"),
        Ty::Slice(_) => Some("std::collections::slice"),
        Ty::Map(_, _) => Some("std::collections::map"),
        Ty::Set(_) => Some("std::collections::set"),
        Ty::Arena(_) => Some("std::collections::arena"),
        Ty::SortedMap(_, _) => Some("std::collections::sorted_map"),
        Ty::Deque(_) => Some("std::collections::deque"),
        Ty::Heap(_) => Some("std::collections::heap"),
        Ty::Grid(_) => Some("std::collections::grid"),
        Ty::NonEmpty(_) => Some("std::collections::nonempty"),
        Ty::String => Some("std::string"),
        Ty::F32 | Ty::F64 => Some("std::float"),
        Ty::BigInt => Some("bigint"),
        Ty::Regex => Some("regex"),
        Ty::SqliteDb => Some("sqlite"),
        Ty::PgClient => Some("postgres"),
        Ty::HobHandle => Some("hob"),
        Ty::Hasher => Some("std::hasher"),
        Ty::Array(_, _) => Some("std::collections::array"),
        Ty::Option(_) | Ty::Result(_, _) => Some("std::error"),
        _ => None,
    }
}

/// Read-only view of built-in ADL receiver methods (`(std_module_path, qualified_prefix, methods)`)
/// for documentation and query tools. Single source of truth shared with [`builtin_adl_target`].
pub fn builtin_adl_methods(
    ty_name: &str,
) -> Option<(&'static str, &'static str, &'static [&'static str])> {
    match ty_name {
        "Vec" => Some((
            "std::collections::vec",
            "vec",
            &[
                "get",
                "push",
                "set",
                "pop",
                "slice",
                "update",
                "swap",
                "append",
                "reverse",
                "sort_by_key",
                "dedup",
                "binary_search",
                "permutations",
                "combinations",
                "next_permutation",
            ],
        )),
        "Slice" => Some((
            "std::collections::slice",
            "slice",
            &["get", "slice", "to_vec"],
        )),
        "Map" => Some((
            "std::collections::map",
            "map",
            &[
                "insert", "get", "contains", "remove", "keys", "values", "update",
            ],
        )),
        "Set" => Some((
            "std::collections::set",
            "set",
            &[
                "insert",
                "remove",
                "contains",
                "to_vec",
                "union",
                "intersection",
                "difference",
            ],
        )),
        "SortedMap" => Some((
            "std::collections::sorted_map",
            "sorted_map",
            &["insert", "get", "min_key", "keys"],
        )),
        "Deque" => Some((
            "std::collections::deque",
            "deque",
            &["push_back", "push_front", "pop_front", "pop_back", "get"],
        )),
        "Heap" => Some(("std::collections::heap", "heap", &["push", "peek", "pop"])),
        "Grid" => Some((
            "std::collections::grid",
            "grid",
            &["width", "height", "get", "set", "coords", "entries"],
        )),
        "SoaVec" => Some((
            "std::collections::soa",
            "soa",
            &["push", "swap_remove", "map_col"],
        )),
        "SoaCol" => Some(("std::collections::soa", "soa", &["get", "set"])),
        "NonEmpty" => Some((
            "std::collections::nonempty",
            "nonempty",
            &["head", "push", "get"],
        )),
        "Arena" => Some(("std::collections::arena", "arena", &["alloc", "get", "set"])),
        "f32" | "f64" => Some((
            "std::float",
            "float",
            &[
                "is_nan",
                "is_finite",
                "ieee_eq",
                "minimum",
                "maximum",
                "format_fixed",
            ],
        )),
        "String" => Some((
            "std::string",
            "string",
            &[
                "concat",
                "eq",
                "append",
                "push_char",
                "bytes",
                "chars",
                "parse",
                "parse_radix",
                "contains",
                "starts_with",
                "ends_with",
                "replace",
                "split_once",
                "strip_prefix",
                "strip_suffix",
            ],
        )),
        "Array" => Some(("std::collections::array", "array", &["get", "set"])),
        "BigInt" => Some((
            "bigint",
            "bigint",
            &[
                "to_i64", "to_u64", "to_f64", "add", "sub", "mul", "div", "rem", "neg", "abs",
                "pow", "gcd", "mod_pow", "bit_len", "signum", "is_zero",
            ],
        )),
        "Regex" => Some((
            "regex",
            "regex",
            &[
                "is_match",
                "find",
                "find_all",
                "captures",
                "captures_all",
                "replace",
                "replace_all",
                "split",
            ],
        )),
        "SqliteDb" => Some((
            "sqlite",
            "sqlite",
            &["execute", "query", "begin", "commit", "rollback", "close"],
        )),
        "PgClient" => Some((
            "postgres",
            "postgres",
            &["execute", "query", "begin", "commit", "rollback", "close"],
        )),
        "HobHandle" => Some(("hob", "hob", &["measure_text"])),
        "Option" => Some(("std::error", "Option", &["ok_or"])),
        "Result" => Some(("std::error", "Result", &["or_fail", "map_err"])),
        "Hasher" => Some((
            "std::hasher",
            "hasher",
            &[
                "write_bool",
                "write_char",
                "write_i32",
                "write_i64",
                "write_u8",
                "write_u16",
                "write_u32",
                "write_u64",
                "write_usize",
                "write_f32",
                "write_f64",
                "write_string",
                "finish",
            ],
        )),
        _ => None,
    }
}

/// Maps a concrete built-in nominal type to `(std_module_path, qualified_prefix)`
/// when `fn_name` is an ADL-eligible receiver method whose first parameter has type `ty`.
fn builtin_adl_target(ty: &Ty, fn_name: &str) -> Option<(&'static str, &'static str)> {
    let ty_name = match ty {
        Ty::Vec(_) => "Vec",
        Ty::Slice(_) => "Slice",
        Ty::Map(_, _) => "Map",
        Ty::Set(_) => "Set",
        Ty::SortedMap(_, _) => "SortedMap",
        Ty::Deque(_) => "Deque",
        Ty::Heap(_) => "Heap",
        Ty::Grid(_) => "Grid",
        Ty::SoaVec(_) => "SoaVec",
        Ty::SoaCol(_, _) => "SoaCol",
        Ty::NonEmpty(_) => "NonEmpty",
        Ty::Arena(_) => "Arena",
        Ty::F32 => "f32",
        Ty::F64 => "f64",
        Ty::String => "String",
        Ty::Array(_, _) => "Array",
        Ty::BigInt => "BigInt",
        Ty::Regex => "Regex",
        Ty::SqliteDb => "SqliteDb",
        Ty::PgClient => "PgClient",
        Ty::HobHandle => "HobHandle",
        Ty::Option(_) => "Option",
        Ty::Result(_, _) => "Result",
        Ty::Hasher => "Hasher",
        _ => return None,
    };
    let (std_mod, prefix, methods) = builtin_adl_methods(ty_name)?;
    methods.contains(&fn_name).then_some((std_mod, prefix))
}

impl TypeChecker<'_> {
    // ===== Option B: `use`-free `std::` qualified direct reference helpers =====

    fn collect_std_paths_in_items(items: &[Item], out: &mut Vec<(Vec<String>, Span)>) {
        for it in items {
            match it {
                Item::Fn(f) => {
                    for p in &f.params {
                        Self::collect_std_paths_in_type(&p.ty, out);
                    }
                    Self::collect_std_paths_in_type(&f.ret_type, out);
                    for e in &f.effects {
                        Self::collect_std_paths_in_effect(e, out);
                    }
                    for r in &f.requires {
                        Self::collect_std_paths_in_expr(r, out);
                    }
                    for en in &f.ensures {
                        Self::collect_std_paths_in_expr(en, out);
                    }
                    Self::collect_std_paths_in_block(&f.body, out);
                }
                Item::Const(c) => {
                    Self::collect_std_paths_in_type(&c.ty, out);
                    Self::collect_std_paths_in_expr(&c.value, out);
                }
                Item::Type(t) => {
                    for f in &t.fields {
                        Self::collect_std_paths_in_type(&f.ty, out);
                        if let Some(d) = &f.default {
                            Self::collect_std_paths_in_expr(d, out);
                        }
                    }
                }
                Item::Enum(e) => {
                    for v in &e.variants {
                        for p in &v.payloads {
                            Self::collect_std_paths_in_type(&p.ty, out);
                        }
                    }
                }
                Item::Mod(m) => {
                    Self::collect_std_paths_in_items(&m.items, out);
                }
                Item::Impl(imp) => {
                    Self::collect_std_paths_in_type(&imp.target_type, out);
                    for m in &imp.methods {
                        for p in &m.params {
                            Self::collect_std_paths_in_type(&p.ty, out);
                        }
                        Self::collect_std_paths_in_type(&m.ret_type, out);
                        for e in &m.effects {
                            Self::collect_std_paths_in_effect(e, out);
                        }
                        Self::collect_std_paths_in_block(&m.body, out);
                    }
                }
                Item::Effect(ed) => {
                    for op in &ed.ops {
                        for p in &op.params {
                            Self::collect_std_paths_in_type(&p.ty, out);
                        }
                        Self::collect_std_paths_in_type(&op.ret_type, out);
                        for e in &op.effects {
                            Self::collect_std_paths_in_effect(e, out);
                        }
                    }
                }
                Item::EffectAlias(ea) => {
                    for e in &ea.members {
                        Self::collect_std_paths_in_effect(e, out);
                    }
                }
                Item::Extern(ext) => {
                    for f in &ext.fns {
                        for p in &f.params {
                            Self::collect_std_paths_in_type(&p.ty, out);
                        }
                        Self::collect_std_paths_in_type(&f.ret_type, out);
                    }
                }
                Item::Test(td) => {
                    Self::collect_std_paths_in_block(&td.body, out);
                }
                Item::Use(_) | Item::BuiltinFn(_) | Item::BuiltinTrait(_) => {}
            }
        }
    }

    fn collect_std_paths_in_effect(
        e: &gobln_syntax::ast::EffectRef,
        out: &mut Vec<(Vec<String>, Span)>,
    ) {
        if e.name.starts_with("std::") {
            out.push((e.name.split("::").map(str::to_string).collect(), e.span));
        }
        for arg in &e.args {
            Self::collect_std_paths_in_type(arg, out);
        }
    }

    fn collect_std_paths_in_type(te: &TypeExpr, out: &mut Vec<(Vec<String>, Span)>) {
        match &te.kind {
            TypeExprKind::Named { name, args } => {
                if name.starts_with("std::") {
                    out.push((name.split("::").map(str::to_string).collect(), te.span));
                }
                for a in args {
                    Self::collect_std_paths_in_type(a, out);
                }
            }
            TypeExprKind::Tuple(elems) => {
                for e in elems {
                    Self::collect_std_paths_in_type(e, out);
                }
            }
            TypeExprKind::Fn {
                params,
                ret,
                effects,
            } => {
                for p in params {
                    Self::collect_std_paths_in_type(p, out);
                }
                Self::collect_std_paths_in_type(ret, out);
                for ef in effects {
                    Self::collect_std_paths_in_effect(ef, out);
                }
            }
            TypeExprKind::Unit
            | TypeExprKind::Never
            | TypeExprKind::Prim(_)
            | TypeExprKind::ConstInt(_) => {}
        }
    }

    fn collect_std_paths_in_pattern(pat: &Pattern, out: &mut Vec<(Vec<String>, Span)>) {
        match &pat.kind {
            PatternKind::Tuple(elems) => {
                for e in elems {
                    Self::collect_std_paths_in_pattern(e, out);
                }
            }
            PatternKind::Enum {
                enum_name,
                variant_name,
                args,
            } => {
                if enum_name.starts_with("std::") {
                    let mut segs: Vec<String> = enum_name.split("::").map(str::to_string).collect();
                    segs.push(variant_name.clone());
                    out.push((segs, pat.span));
                }
                for a in args {
                    Self::collect_std_paths_in_pattern(a, out);
                }
            }
            _ => {}
        }
    }

    fn collect_std_paths_in_block(block: &Block, out: &mut Vec<(Vec<String>, Span)>) {
        for stmt in &block.stmts {
            match stmt {
                Stmt::Let {
                    pattern, ty, value, ..
                } => {
                    Self::collect_std_paths_in_pattern(pattern, out);
                    if let Some(t) = ty {
                        Self::collect_std_paths_in_type(t, out);
                    }
                    Self::collect_std_paths_in_expr(value, out);
                }
                Stmt::Expr { expr, .. } => Self::collect_std_paths_in_expr(expr, out),
                Stmt::Guard { cond, .. } => Self::collect_std_paths_in_expr(cond, out),
                Stmt::Fn(f) => {
                    for p in &f.params {
                        Self::collect_std_paths_in_type(&p.ty, out);
                    }
                    Self::collect_std_paths_in_type(&f.ret_type, out);
                    for e in &f.effects {
                        Self::collect_std_paths_in_effect(e, out);
                    }
                    Self::collect_std_paths_in_block(&f.body, out);
                }
            }
        }
        if let Some(tail) = &block.tail {
            Self::collect_std_paths_in_expr(tail, out);
        }
    }

    fn collect_std_paths_in_expr(expr: &Expr, out: &mut Vec<(Vec<String>, Span)>) {
        match &expr.kind {
            ExprKind::Path(segs) => {
                if segs.first().map(String::as_str) == Some("std") {
                    out.push((segs.clone(), expr.span));
                }
            }
            ExprKind::StringInterp(parts) => {
                for p in parts {
                    if let InterpPart::Expr(inner) = p {
                        Self::collect_std_paths_in_expr(inner, out);
                    }
                }
            }
            ExprKind::Lambda(lam) => {
                for t in lam.param_tys.iter().flatten() {
                    Self::collect_std_paths_in_type(t, out);
                }
                if let Some(rt) = &lam.ret_type {
                    Self::collect_std_paths_in_type(rt, out);
                }
                Self::collect_std_paths_in_block(&lam.body, out);
            }
            ExprKind::Tuple(elems) | ExprKind::ArrayLit(elems) => {
                for e in elems {
                    Self::collect_std_paths_in_expr(e, out);
                }
            }
            ExprKind::Try(inner) | ExprKind::Unary { operand: inner, .. } => {
                Self::collect_std_paths_in_expr(inner, out);
            }
            ExprKind::Return(Some(inner)) => Self::collect_std_paths_in_expr(inner, out),
            ExprKind::Index { base, index } => {
                Self::collect_std_paths_in_expr(base, out);
                Self::collect_std_paths_in_expr(index, out);
            }
            ExprKind::Range { start, end, .. } => {
                Self::collect_std_paths_in_expr(start, out);
                Self::collect_std_paths_in_expr(end, out);
            }
            ExprKind::RangeFrom { start } => Self::collect_std_paths_in_expr(start, out),
            ExprKind::EnumCtor { args, .. } => {
                for a in args {
                    Self::collect_std_paths_in_expr(a, out);
                }
            }
            ExprKind::TypeCtor {
                type_args, args, ..
            } => {
                for ta in type_args {
                    Self::collect_std_paths_in_type(ta, out);
                }
                for a in args {
                    Self::collect_std_paths_in_expr(a, out);
                }
            }
            ExprKind::Conv {
                target,
                expr: inner,
                ..
            }
            | ExprKind::Cast {
                expr: inner,
                target,
            } => {
                Self::collect_std_paths_in_type(target, out);
                Self::collect_std_paths_in_expr(inner, out);
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                Self::collect_std_paths_in_expr(lhs, out);
                Self::collect_std_paths_in_expr(rhs, out);
            }
            ExprKind::Call {
                callee,
                type_args,
                args,
                ..
            } => {
                Self::collect_std_paths_in_expr(callee, out);
                for ta in type_args {
                    Self::collect_std_paths_in_type(ta, out);
                }
                for a in args {
                    Self::collect_std_paths_in_expr(a, out);
                }
            }
            ExprKind::FieldAccess { base, .. } | ExprKind::TupleIndex { base, .. } => {
                Self::collect_std_paths_in_expr(base, out);
            }
            ExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                Self::collect_std_paths_in_expr(cond, out);
                Self::collect_std_paths_in_block(then_branch, out);
                Self::collect_std_paths_in_expr(else_branch, out);
            }
            ExprKind::Match { scrutinee, arms } => {
                Self::collect_std_paths_in_expr(scrutinee, out);
                for arm in arms {
                    Self::collect_std_paths_in_pattern(&arm.pattern, out);
                    if let Some(g) = &arm.guard {
                        Self::collect_std_paths_in_expr(g, out);
                    }
                    Self::collect_std_paths_in_expr(&arm.body, out);
                }
            }
            ExprKind::Handle { body, arms } => {
                Self::collect_std_paths_in_expr(body, out);
                for arm in arms {
                    Self::collect_std_paths_in_expr(&arm.body, out);
                }
            }
            ExprKind::Block(b) => Self::collect_std_paths_in_block(b, out),
            ExprKind::IntLit(_, _)
            | ExprKind::FloatLit(_, _)
            | ExprKind::CharLit(_)
            | ExprKind::BoolLit(_)
            | ExprKind::StringLit(_)
            | ExprKind::UnitLit
            | ExprKind::Hole(_)
            | ExprKind::Var(_)
            | ExprKind::Return(None) => {}
        }
    }

    #[inline(never)]
    fn load_implicit_std_modules(
        &mut self,
        state: &mut StdLoadState,
        initial_refs: Vec<(Vec<String>, Span)>,
        inline_decls: &mut Vec<InlineModData>,
        local_module_impls: &mut Vec<(String, gobln_syntax::ast::ImplDecl)>,
    ) {
        let mut queue: std::collections::VecDeque<(Vec<String>, Span)> =
            initial_refs.into_iter().collect();
        while let Some((segs, span)) = queue.pop_front() {
            if segs.len() < 3 || segs[0] != "std" {
                continue;
            }
            let mod_path = match resolve_std_module_prefix(&segs, false) {
                Ok(Some((m, _))) => m,
                Ok(None) => {
                    if self.missing_std_spans.insert(span) {
                        let guessed = segs[..segs.len() - 1].join("::");
                        self.diagnostics.push(self.diag(
                            E0203_UNDEFINED_SYMBOL,
                            format!("unknown standard library module `{guessed}`"),
                            span,
                        ));
                    }
                    continue;
                }
                Err(err) => {
                    if self.missing_std_spans.insert(span) {
                        self.diagnostics
                            .push(self.diag(E0208_INVALID_OPERATION, err, span));
                    }
                    continue;
                }
            };
            if state.fully_loaded.contains(&mod_path)
                || !state.implicit_loaded.insert(mod_path.clone())
            {
                continue;
            }
            let Some(parsed) = self.load_std_module_parsed(state, &mod_path, span) else {
                continue;
            };
            // Register strictly under canonical `std::...` path (no short leaf alias, no unqualified items).
            self.implicit_std_modules.insert(mod_path.clone());
            self.inline_modules.insert(mod_path.clone());
            for it in &parsed.items {
                if let Item::BuiltinFn(sig) = it {
                    self.std_module_builtins
                        .entry(mod_path.clone())
                        .or_default()
                        .insert(sig.name.clone());
                }
            }

            // Handle explicit `use <pkg>::...` inside this implicitly loaded stdlib module (scoped to `mod_path`).
            for it in &parsed.items {
                if let Item::Use(inner_u) = it
                    && inner_u
                        .path
                        .first()
                        .map(String::as_str)
                        .is_some_and(|first| {
                            first == "std"
                                || is_bundled_root(first)
                                || has_library_override_package(first)
                        })
                {
                    self.resolve_std_use(state, inner_u, Some(&mod_path));
                }
            }

            // Scan this stdlib module for transitive `use`-free `std::...` references.
            let mut nested_refs = Vec::new();
            Self::collect_std_paths_in_items(&parsed.items, &mut nested_refs);
            for nr in nested_refs {
                queue.push_back(nr);
            }

            // Collect items for `inline_decls` (skipping `Use`, `Test`, `BuiltinFn`, `BuiltinTrait`).
            // Pragmatic trait-impl policy: `Item::Impl` blocks declared inside `std::mod` are for the
            // module's own types (verified: `stdlib/path.gob:20` is the sole `impl` in `stdlib/`).
            let mut scoped_items = Vec::new();
            for it in parsed.items {
                match it {
                    Item::Use(_)
                    | Item::Test(_)
                    | Item::BuiltinFn(_)
                    | Item::BuiltinTrait(_)
                    | Item::Mod(_) => {}
                    Item::Impl(imp) => {
                        local_module_impls.push((mod_path.clone(), imp));
                    }
                    other => scoped_items.push(other),
                }
            }
            inline_decls.push(InlineModData {
                canon_mod: mod_path,
                items: scoped_items,
            });
        }
    }

    #[inline(never)]
    fn check_std_path_expr(&mut self, segments: &[String], joined: &str, span: Span) -> TypedExpr {
        if segments.len() < 3 {
            if self.missing_std_spans.insert(span) {
                self.diagnostics.push(self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!("`{joined}` is a standard library module, not a value"),
                    span,
                ));
            }
            return self.err_expr(span);
        }
        let (mod_part, prefix_len) = match resolve_std_module_prefix(segments, false) {
            Ok(Some(res)) => res,
            Ok(None) => {
                if !self.missing_std_spans.contains(&span) {
                    let guessed = segments[..segments.len() - 1].join("::");
                    self.diagnostics.push(self.diag(
                        E0203_UNDEFINED_SYMBOL,
                        format!("unknown standard library module `{guessed}`"),
                        span,
                    ));
                }
                return self.err_expr(span);
            }
            Err(err) => {
                if !self.missing_std_spans.contains(&span) {
                    self.diagnostics
                        .push(self.diag(E0208_INVALID_OPERATION, err, span));
                }
                return self.err_expr(span);
            }
        };
        let tail = &segments[prefix_len..];
        if tail.len() == 1 {
            let item_name = &tail[0];
            if let Some(c_expr) = self
                .qualified_consts
                .get(&(mod_part.clone(), item_name.clone()))
            {
                let mut out = c_expr.clone();
                out.span = span;
                return out;
            }
            if let Some(fids) = self
                .qualified_module_fns
                .get(&(mod_part.clone(), item_name.clone()))
                && let Some(&fn_id) = fids.first()
            {
                let sig = &self.fn_sigs[fn_id.0];
                let ty = Ty::Fn {
                    params: sig.params.iter().map(|(_, t)| t.clone()).collect(),
                    ret: Box::new(sig.ret.clone()),
                    effects: sig.effects.clone(),
                };
                return TypedExpr {
                    kind: TypedExprKind::FnRef(fn_id),
                    ty,
                    span,
                };
            }
            let is_priv_const = self
                .module_all_consts
                .get(&mod_part)
                .is_some_and(|m| m.contains_key(item_name))
                && item_name.starts_with('_');
            let is_priv_fn = self
                .module_all_fns
                .get(&mod_part)
                .is_some_and(|m| m.contains_key(item_name))
                && item_name.starts_with('_');
            let msg = if is_priv_const {
                format!("constant `{item_name}` in module `{mod_part}` is private")
            } else if is_priv_fn {
                format!("function `{item_name}` in module `{mod_part}` is private")
            } else {
                format!("module `{mod_part}` has no item `{item_name}`")
            };
            self.diagnostics
                .push(self.diag(E0203_UNDEFINED_SYMBOL, msg, span));
            return self.err_expr(span);
        }
        if tail.len() == 2 {
            let enum_key = format!("{mod_part}::{}", tail[0]);
            if matches!(
                self.inline_mod_types
                    .get(&(mod_part.clone(), tail[0].clone())),
                Some(TypeSymbol::Enum(_))
            ) || self
                .inline_mod_generic_enums
                .contains_key(&(mod_part.clone(), tail[0].clone()))
                || (self.type_defining_module.get(&tail[0]).map(String::as_str)
                    == Some(mod_part.as_str())
                    && matches!(self.type_names.get(&tail[0]), Some(TypeSymbol::Enum(_))))
            {
                return self.check_enum_ctor_expr(&enum_key, &tail[1], &[], &[], None, span);
            }
        }
        self.diagnostics.push(self.diag(
            E0203_UNDEFINED_SYMBOL,
            format!("undefined path `{joined}`"),
            span,
        ));
        self.err_expr(span)
    }

    #[inline(never)]
    fn resolve_std_call_callee(
        &mut self,
        segments: &[String],
        _type_args: &[TypeExpr],
        args: &[Expr],
        arg_labels: &[Option<(String, Span)>],
        expected: Option<&Ty>,
        callee_span: Span,
        call_span: Span,
    ) -> Result<String, TypedExpr> {
        if segments.len() < 3 {
            let joined = segments.join("::");
            if self.missing_std_spans.insert(callee_span) {
                self.diagnostics.push(self.diag(
                    E0203_UNDEFINED_SYMBOL,
                    format!("`{joined}` is a standard library module, not a function"),
                    callee_span,
                ));
            }
            return Err(self.err_expr(call_span));
        }
        let (mod_part, prefix_len) = match resolve_std_module_prefix(segments, false) {
            Ok(Some(res)) => res,
            Ok(None) => {
                if !self.missing_std_spans.contains(&callee_span) {
                    let guessed = segments[..segments.len() - 1].join("::");
                    self.diagnostics.push(self.diag(
                        E0203_UNDEFINED_SYMBOL,
                        format!("unknown standard library module `{guessed}`"),
                        callee_span,
                    ));
                }
                return Err(self.err_expr(call_span));
            }
            Err(err) => {
                if !self.missing_std_spans.contains(&callee_span) {
                    self.diagnostics
                        .push(self.diag(E0208_INVALID_OPERATION, err, callee_span));
                }
                return Err(self.err_expr(call_span));
            }
        };
        let tail = &segments[prefix_len..];
        if tail.len() == 2 {
            let type_name = &tail[0];
            let member = &tail[1];
            let is_enum = matches!(
                self.inline_mod_types
                    .get(&(mod_part.clone(), type_name.clone())),
                Some(TypeSymbol::Enum(_))
            ) || self
                .inline_mod_generic_enums
                .contains_key(&(mod_part.clone(), type_name.clone()))
                || (self.type_defining_module.get(type_name).map(String::as_str)
                    == Some(mod_part.as_str())
                    && matches!(self.type_names.get(type_name), Some(TypeSymbol::Enum(_))));
            if is_enum {
                let enum_key = format!("{mod_part}::{type_name}");
                return Err(self.check_enum_ctor_expr(
                    &enum_key, member, args, arg_labels, expected, call_span,
                ));
            }
            if self
                .qualified_type_fns
                .contains_key(&(type_name.clone(), member.clone()))
                || self
                    .qualified_generic_type_fns
                    .contains_key(&(type_name.clone(), member.clone()))
            {
                return Ok(format!("{type_name}::{member}"));
            }
            self.diagnostics.push(self.diag(
                E0203_UNDEFINED_SYMBOL,
                format!("type `{mod_part}::{type_name}` has no associated function `{member}`"),
                callee_span,
            ));
            return Err(self.err_expr(call_span));
        }
        if tail.len() == 1 {
            let func_part = &tail[0];
            let has_fn = self
                .qualified_module_fns
                .contains_key(&(mod_part.clone(), func_part.clone()))
                || self
                    .qualified_module_generic_fns
                    .contains_key(&(mod_part.clone(), func_part.clone()))
                || self
                    .module_pub_generic_fns
                    .get(&mod_part)
                    .is_some_and(|m| m.contains_key(func_part))
                || self.is_std_builtin_module_call(&mod_part, func_part)
                || self
                    .std_module_builtins
                    .get(&mod_part)
                    .is_some_and(|b| b.contains(func_part))
                || (mod_part == "std::float"
                    && matches!(
                        func_part.as_str(),
                        "is_nan"
                            | "is_finite"
                            | "ieee_eq"
                            | "minimum"
                            | "maximum"
                            | "clamp"
                            | "format_fixed"
                    ));
            if has_fn {
                return Ok(format!("{mod_part}::{func_part}"));
            }
            let is_private = self
                .module_all_fns
                .get(&mod_part)
                .is_some_and(|m| m.contains_key(func_part))
                || self
                    .module_all_generic_fns
                    .get(&mod_part)
                    .is_some_and(|m| m.contains_key(func_part));
            let msg = if is_private {
                format!("function `{func_part}` in module `{mod_part}` is private")
            } else {
                format!("module `{mod_part}` has no function `{func_part}`")
            };
            self.diagnostics
                .push(self.diag(E0203_UNDEFINED_SYMBOL, msg, callee_span));
            return Err(self.err_expr(call_span));
        }
        let joined = segments.join("::");
        self.diagnostics.push(self.diag(
            E0203_UNDEFINED_SYMBOL,
            format!("undefined function `{joined}`"),
            callee_span,
        ));
        Err(self.err_expr(call_span))
    }

    #[inline(never)]
    fn try_resolve_std_traversal_callback(
        &mut self,
        segments: &[String],
        param_tys: &[Ty],
        expected_ret: Option<&Ty>,
        span: Span,
        _op_name: &str,
    ) -> Option<TypedLambda> {
        if segments.len() < 3 {
            return None;
        }
        let (mod_part, prefix_len) = resolve_std_module_prefix(segments, false).ok()??;
        let tail = &segments[prefix_len..];
        if tail.len() != 1 {
            return None;
        }
        let func_part = &tail[0];
        // Regular functions are handled cleanly by the caller's `named_fn_candidates` path.
        if self
            .qualified_module_fns
            .contains_key(&(mod_part.clone(), func_part.clone()))
        {
            return None;
        }
        // Synthesize a thin lambda wrapper for `std::` builtin intrinsics (e.g., `map(xs, std::math::sqrt)`).
        let canon_name = format!("{mod_part}::{func_part}");
        let is_builtin = self.is_std_builtin_module_call(&mod_part, func_part)
            || self
                .std_module_builtins
                .get(&mod_part)
                .is_some_and(|b| b.contains(func_part))
            || (mod_part == "std::float"
                && matches!(
                    func_part.as_str(),
                    "is_nan"
                        | "is_finite"
                        | "ieee_eq"
                        | "minimum"
                        | "maximum"
                        | "clamp"
                        | "format_fixed"
                ));
        if !is_builtin {
            return None;
        }
        let diag_snap = self.diagnostics.len();
        let tv_snap = self.ty_vars.clone();
        self.push_scope();
        let mut synth_params = Vec::with_capacity(param_tys.len());
        let mut synth_args = Vec::with_capacity(param_tys.len());
        for (i, pty) in param_tys.iter().enumerate() {
            let pname = format!("__fn_arg_{i}");
            self.define_var(pname.clone(), pty.clone());
            synth_params.push((pname.clone(), pty.clone()));
            synth_args.push(Expr {
                kind: ExprKind::Var(pname),
                span,
            });
        }
        let call_res = self
            .try_check_intrinsic(&canon_name, &[], &synth_args, expected_ret, span)
            .or_else(|| {
                self.try_check_trait_or_test_call(&canon_name, &[], &synth_args, expected_ret, span)
            });
        self.pop_scope();
        if let Some(call_expr) = call_res {
            let ret_ty = call_expr.ty.clone();
            if let Some(exp_r) = expected_ret {
                self.expect_ty_match(
                    exp_r,
                    &ret_ty,
                    span,
                    &format!("return type of `{canon_name}`"),
                );
            }
            return Some(TypedLambda {
                params: synth_params,
                body: TypedBlock {
                    stmts: Vec::new(),
                    tail: Some(Box::new(call_expr)),
                    ty: ret_ty,
                    span,
                },
                span,
            });
        }
        self.diagnostics.truncate(diag_snap);
        self.ty_vars = tv_snap;
        None
    }

    #[inline(never)]
    fn resolve_std_enum_in_pattern(
        &mut self,
        enum_name: &str,
        variant_name: &str,
        expected_ty: &Ty,
        span: Span,
    ) -> Option<EnumId> {
        let mut segs: Vec<String> = enum_name.split("::").map(str::to_string).collect();
        segs.push(variant_name.to_string());
        let (mod_part, prefix_len) = match resolve_std_module_prefix(&segs, false) {
            Ok(Some(res)) => res,
            Ok(None) => {
                if !self.missing_std_spans.contains(&span) {
                    self.diagnostics.push(self.diag(
                        E0203_UNDEFINED_SYMBOL,
                        format!("unknown standard library module `{enum_name}`"),
                        span,
                    ));
                }
                return None;
            }
            Err(err) => {
                if !self.missing_std_spans.contains(&span) {
                    self.diagnostics
                        .push(self.diag(E0208_INVALID_OPERATION, err, span));
                }
                return None;
            }
        };
        let tail = &segs[prefix_len..];
        if tail.len() != 2 {
            self.diagnostics.push(self.diag(
                E0203_UNDEFINED_SYMBOL,
                format!("undefined enum `{enum_name}` in pattern"),
                span,
            ));
            return None;
        }
        let ename = &tail[0];
        if let Some(&TypeSymbol::Enum(id)) = self
            .inline_mod_types
            .get(&(mod_part.clone(), ename.clone()))
        {
            return Some(id);
        }
        if self
            .inline_mod_generic_enums
            .contains_key(&(mod_part.clone(), ename.clone()))
            && let Ty::Enum(eid) = expected_ty
            && self.enums[eid.0].name.starts_with(&format!("{ename}["))
        {
            return Some(*eid);
        }
        if self.type_defining_module.get(ename).map(String::as_str) == Some(mod_part.as_str())
            && let Some(&TypeSymbol::Enum(id)) = self.type_names.get(ename)
        {
            return Some(id);
        }
        self.diagnostics.push(self.diag(
            E0203_UNDEFINED_SYMBOL,
            format!("enum `{ename}` was not found in module `{mod_part}`"),
            span,
        ));
        None
    }
}

#[derive(Default)]
struct StdLoadState {
    /// Parsed stdlib ASTs cached by canonical module path (parsed at most once per compilation).
    parsed_cache: HashMap<String, Program>,
    /// Modules whose full items have already been registered into this compilation session.
    fully_loaded: HashSet<String>,
    /// Active DFS import stack for cycle detection.
    loading_stack: Vec<String>,
    /// Canonical `std::...` modules already loaded implicitly (prevents re-loading/cycles).
    implicit_loaded: HashSet<String>,
    /// Already-reported cycle chains to avoid duplicate diagnostics.
    reported_cycles: HashSet<String>,
    /// Tracks `(mod_path, item_name)` already added to `std_items` so partial Prelude + full loads never duplicate.
    registered_items: HashSet<(String, String)>,
    std_items: Vec<Item>,
    local_module_fns: Vec<(String, FnDecl, bool)>,
    local_module_impls: Vec<(String, gobln_syntax::ast::ImplDecl)>,
    imported_consts: Vec<(String, ConstDecl, bool)>,
}

impl StdLoadState {
    fn mark_item(&mut self, mod_path: &str, name: Option<&str>) -> bool {
        match name {
            Some(n) => self
                .registered_items
                .insert((mod_path.to_string(), n.to_string())),
            None => true,
        }
    }
}

struct InlineModData {
    canon_mod: String,
    items: Vec<Item>,
}

fn derive_root_module_name(file: &str) -> String {
    if let Some(std_mod) = stdlib_module_path_for_file(file) {
        return std_mod;
    }
    let p = std::path::Path::new(file);
    let no_ext = p.with_extension("");
    let comps: Vec<String> = no_ext
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if let Some(src_idx) = comps.iter().rposition(|c| c == "src")
        && src_idx + 1 < comps.len()
    {
        return comps[src_idx + 1..].join("::");
    }
    p.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "app".to_string())
}

fn use_bound_module_name(u: &UseDecl) -> Option<String> {
    match &u.kind {
        UseKind::Selective(items) => {
            let has_self = items
                .iter()
                .any(|it| matches!(it, UseItem::SelfModule { .. }));
            if has_self {
                u.path.last().cloned()
            } else {
                None
            }
        }
        UseKind::Qualified { alias: Some(al) } => Some(al.clone()),
        UseKind::Qualified { alias: None } => {
            // Only treat as a module name collision if the last segment is lowercase (module segment).
            u.path
                .last()
                .filter(|s| s.starts_with(|c: char| c.is_ascii_lowercase() || c == '_'))
                .cloned()
        }
    }
}

/// Searches `items` for a nested inline `mod` matching `segments` (e.g. `["helper"]` or `["outer", "inner"]`),
/// returning its `name_span` if found.
fn find_inline_mod_in_items<'a>(items: &'a [Item], segments: &[String]) -> Option<Span> {
    let (first, rest) = segments.split_first()?;
    for it in items {
        if let Item::Mod(m) = it
            && m.name == *first
        {
            if rest.is_empty() {
                return Some(m.name_span);
            }
            return find_inline_mod_in_items(&m.items, rest);
        }
    }
    None
}

fn item_decl_name(item: &Item) -> Option<&str> {
    match item {
        Item::Type(t) => Some(&t.name),
        Item::Enum(e) => Some(&e.name),
        Item::Effect(e) => Some(&e.name),
        Item::EffectAlias(ea) => Some(&ea.name),
        Item::Fn(f) => Some(&f.name),
        Item::Const(c) => Some(&c.name),
        Item::BuiltinFn(b) => Some(&b.name),
        Item::BuiltinTrait(t) => Some(&t.name),
        Item::Mod(m) => Some(&m.name),
        Item::Use(_) | Item::Extern(_) | Item::Test(_) | Item::Impl(_) => None,
    }
}

/// Compiler-primitive nominal types and special forms that have no `.gob` item declaration.
/// All `.gob`-declared functions, builtins, types, enums, effects, and constants are discovered
/// directly from each module's parsed AST.
fn intrinsic_std_exports(mod_path: &str) -> (&'static [&'static str], &'static [&'static str]) {
    match mod_path {
        "std::collections::array" => (&["Array"], &[]),
        "std::collections::vec" => (
            &["Vec"],
            &[
                "collect",
                "each",
                "eachb",
                "fold",
                "foldb",
                "scan",
                "scanb",
                "unfold",
                "map",
                "filter",
                "filter_map",
                "flat_map",
                "flatten",
                "step_by",
                "chain",
                "zip",
                "cartesian",
                "zip_with_index",
                "windows",
                "chunks",
                "take_while",
                "drop_while",
                "skip_while",
                "take",
                "drop",
                "rev",
                "sum",
                "product",
                "max",
                "min",
                "count",
                "find",
                "find_map",
                "position",
                "nth",
                "any",
                "all",
                "converge",
            ],
        ),
        "std::collections::slice" => (&["Slice"], &[]),
        "std::collections::map" => (&["Map"], &[]),
        "std::collections::set" => (&["Set"], &[]),
        "std::collections::deque" => (&["Deque"], &[]),
        "std::collections::sorted_map" => (&["SortedMap"], &[]),
        "std::collections::heap" => (&["Heap"], &[]),
        "std::collections::arena" => (&["Arena", "Id"], &[]),
        "std::collections::grid" => (&["Grid"], &[]),
        "std::collections::nonempty" => (&["NonEmpty"], &[]),
        "std::iter" => (&["Step", "RangeFrom"], &[]),
        "std::string" => (&["String", "Parse", "ParseRadix"], &[]),
        "std::math" => (&[], &[]),
        "bigint" => (&["BigInt"], &[]),
        "regex" => (&["Regex"], &[]),
        "sqlite" => (&["SqliteDb"], &[]),
        "postgres" => (&["PgClient"], &[]),
        "hob" => (&["HobHandle"], &[]),
        "std::hasher" => (&["Hasher"], &[]),
        "std::error" => (&["Option", "Result", "Failed"], &["context", "catch"]),
        "std::ffi" => (&["Ffi", "RawPtr", "OutBuf", "ManagedPtr"], &[]),
        "std::float" => (&["Float"], &[]),
        "std::path" => (&["Path", "AsPath"], &[]),
        _ => (&[], &[]),
    }
}

/// Extracts all public exported symbol names of a parsed stdlib module directly from its AST
/// plus any compiler-intrinsic types/forms associated with `mod_path`.
/// Returns `(all_exported_symbols, builtin_fn_names, attr_enum_variants)`.
fn collect_std_module_exports(
    mod_path: &str,
    program: &Program,
) -> (HashSet<String>, HashSet<String>, HashSet<String>) {
    let mut all = HashSet::new();
    let mut builtins = HashSet::new();
    let mut attr_variants = HashSet::new();

    let (intrinsic_types, intrinsic_fns) = intrinsic_std_exports(mod_path);
    for &t in intrinsic_types {
        all.insert(t.to_string());
    }
    for &f in intrinsic_fns {
        all.insert(f.to_string());
        builtins.insert(f.to_string());
    }

    for it in &program.items {
        match it {
            Item::Type(t) if !t.name.starts_with('_') => {
                all.insert(t.name.clone());
            }
            Item::Enum(e) if !e.name.starts_with('_') => {
                all.insert(e.name.clone());
                if mod_path == "std::html" && e.name == "Attr" {
                    for v in &e.variants {
                        all.insert(v.name.clone());
                        attr_variants.insert(v.name.clone());
                    }
                }
            }
            Item::Effect(e) if !e.name.starts_with('_') => {
                all.insert(e.name.clone());
            }
            Item::EffectAlias(ea) if !ea.name.starts_with('_') => {
                all.insert(ea.name.clone());
            }
            Item::Fn(f) if !f.name.starts_with('_') => {
                all.insert(f.name.clone());
            }
            Item::BuiltinFn(sig) if !sig.name.starts_with('_') => {
                all.insert(sig.name.clone());
                builtins.insert(sig.name.clone());
            }
            Item::Const(c) if !c.name.starts_with('_') => {
                all.insert(c.name.clone());
            }
            _ => {}
        }
    }

    (all, builtins, attr_variants)
}

const WIDEN_EXPECTED_DESC: &str = "target-independent lossless widening (`u8->u16/u32/u64/usize/i32/i64/f32/f64`, `u16->u32/u64/usize/i32/i64/f32/f64`, `u32->u64/usize/i64/f64`, `usize->u64`, `i32->i64/f64`, or `f32->f64`)";

fn is_lossless_widen(from: &Ty, to: &Ty) -> bool {
    matches!(
        (from, to),
        // Unsigned -> wider unsigned (zext)
        (Ty::U8, Ty::U16 | Ty::U32 | Ty::U64)
      | (Ty::U16, Ty::U32 | Ty::U64)
      | (Ty::U32, Ty::U64)
      // Signed -> wider signed (sext)
      | (Ty::I32, Ty::I64)
      // Unsigned -> strictly wider signed (zext)
      | (Ty::U8, Ty::I32 | Ty::I64)
      | (Ty::U16, Ty::I32 | Ty::I64)
      | (Ty::U32, Ty::I64)
      // Target-independent `usize` widenings (zext; `usize` is 32-bit on wasm32, 64-bit on native LLVM)
      | (Ty::U8 | Ty::U16 | Ty::U32, Ty::Usize)
      | (Ty::Usize, Ty::U64)
      // Exact integer -> IEEE 754 float (binary32: 24-bit, binary64: 53-bit significand)
      | (Ty::U8 | Ty::U16, Ty::F32)
      | (Ty::U8 | Ty::U16 | Ty::U32 | Ty::I32, Ty::F64)
      // Float -> wider float (fpext)
      | (Ty::F32, Ty::F64)
    )
}

fn is_numeric_prim(ty: &Ty) -> bool {
    matches!(
        ty,
        Ty::U8 | Ty::U16 | Ty::U32 | Ty::U64 | Ty::Usize | Ty::I32 | Ty::I64 | Ty::F32 | Ty::F64
    )
}

fn numeric_fixed_width(ty: &Ty) -> Option<u32> {
    match ty {
        Ty::U8 => Some(8),
        Ty::U16 => Some(16),
        Ty::U32 | Ty::I32 | Ty::F32 => Some(32),
        Ty::U64 | Ty::I64 | Ty::F64 => Some(64),
        _ => None,
    }
}

fn widen_rejection_hint(from: &Ty, to: &Ty, src_s: &str, dst_s: &str) -> String {
    if !is_numeric_prim(from) || !is_numeric_prim(to) {
        return "`widen[T]` only supports primitive numeric types.".to_string();
    }
    if from == to {
        return format!("Source and target types are both `{src_s}`; remove `widen[{dst_s}]`.");
    }
    // Platform-width `usize` cases (lowered to `i64` in Wasm/native locals, platform address width semantically)
    if *from == Ty::Usize || *to == Ty::Usize {
        return match (from, to) {
      (Ty::Usize, Ty::I64) => {
        "`usize` is a platform-width unsigned integer type (up to 64-bit unsigned on native targets and lowered to 64-bit `i64` in Wasm locals), so `usize -> i64` can exceed `i64::MAX`. Use `narrow[i64](widen[u64](expr))` for a checked conversion.".to_string()
      }
      _ => format!(
        "`usize` is a platform-width unsigned integer type (up to 64-bit unsigned on native targets and lowered to 64-bit `i64` in Wasm locals), so `{src_s} -> {dst_s}` is not guaranteed lossless across targets."
      ),
    };
    }
    let is_float = |t: &Ty| matches!(t, Ty::F32 | Ty::F64);
    let is_signed = |t: &Ty| matches!(t, Ty::I32 | Ty::I64);
    let is_unsigned = |t: &Ty| matches!(t, Ty::U8 | Ty::U16 | Ty::U32 | Ty::U64);
    // Int <-> Float lossy precision/range conversions
    if is_float(from) && !is_float(to) {
        return if matches!(
            (from, to),
            (Ty::F64, Ty::I64) | (Ty::F64, Ty::I32) | (Ty::F32, Ty::I32)
        ) {
            format!(
                "Converting float `{src_s}` to integer `{dst_s}` can lose fractional precision or overflow; use `narrow[{dst_s}](expr)` for a checked conversion."
            )
        } else {
            format!(
                "Converting float `{src_s}` to integer `{dst_s}` can lose fractional precision or overflow, so `{src_s} -> {dst_s}` is not lossless."
            )
        };
    }
    if !is_float(from) && is_float(to) {
        return format!(
            "`{src_s}` values can exceed `{dst_s}`'s exact integer significand precision, so `{src_s} -> {dst_s}` is not lossless."
        );
    }
    // Signedness flips
    if is_signed(from) && is_unsigned(to) {
        return if numeric_fixed_width(from) == numeric_fixed_width(to) {
            format!(
                "Negative `{src_s}` values do not fit losslessly in unsigned `{dst_s}`. Use `narrow[{dst_s}](expr)` for checked conversion or `bitcast[{dst_s}](expr)` to reinterpret bits."
            )
        } else {
            format!("Negative `{src_s}` values do not fit losslessly in unsigned `{dst_s}`.")
        };
    }
    if is_unsigned(from) && is_signed(to) && numeric_fixed_width(from) == numeric_fixed_width(to) {
        return format!(
            "High `{src_s}` values can exceed `{dst_s}::MAX`, so `{src_s} -> {dst_s}` is not lossless. Use `narrow[{dst_s}](expr)` for checked conversion or `bitcast[{dst_s}](expr)` to reinterpret bits."
        );
    }
    // Narrowing (`src` strictly wider than `dst`)
    if let (Some(sw), Some(dw)) = (numeric_fixed_width(from), numeric_fixed_width(to))
        && sw > dw
    {
        return format!(
            "`{src_s}` is wider than `{dst_s}`; use `narrow[{dst_s}](expr)` for checked narrowing conversions."
        );
    }
    format!("`{src_s} -> {dst_s}` is not a target-independent lossless widening conversion.")
}

#[cfg(test)]
mod trait_registration_tests {
    use super::*;
    use crate::traits::CLOSED_BOUND_TRAITS;

    #[test]
    fn ord_cmp_returns_ordering_enum_and_bound_hints_list_all_closed_traits() {
        let src = "fn ok() {}";
        let ast = gobln_syntax::parse_source("t.gob", src).expect("parse ok");
        let li = LineIndex::new(src);
        let mut checker = TypeChecker::new("t.gob", src, &li);
        let _ = checker.check(&ast);

        let ord_eid = checker
            .ordering_enum_id
            .expect("prelude Ordering enum must be registered");
        let ord_tid = checker.trait_names["Ord"];
        let cmp_sig = checker.traits[ord_tid.0]
            .methods
            .iter()
            .find(|m| m.name == "cmp")
            .expect("Ord::cmp must be registered");
        assert_eq!(cmp_sig.ret, Ty::Enum(ord_eid));

        let expected_list = CLOSED_BOUND_TRAITS.join(", ");
        let expected_bt = CLOSED_BOUND_TRAITS
            .iter()
            .map(|t| format!("`{t}`"))
            .collect::<Vec<_>>()
            .join(", ");
        assert!(!checker.validate_closed_trait_bound("Discriminant", Span::new(0, 0)));
        assert!(!checker.validate_closed_trait_bound("Bogus", Span::new(0, 0)));

        let d1 = &checker.diagnostics[checker.diagnostics.len() - 2];
        assert_eq!(
            d1.expected.as_deref(),
            Some(format!("one of {expected_bt}").as_str())
        );
        assert!(
            d1.hint
                .as_deref()
                .is_some_and(|h| h.contains(&expected_list))
        );

        let d2 = &checker.diagnostics[checker.diagnostics.len() - 1];
        assert_eq!(
            d2.expected.as_deref(),
            Some(format!("one of {expected_bt}").as_str())
        );
        assert!(d2.hint.as_deref().is_some_and(|h| h.contains(&expected_bt)));
    }
}
