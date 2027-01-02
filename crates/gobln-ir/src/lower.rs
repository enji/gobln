use std::collections::{BTreeSet, HashMap};

use gobln_syntax::ast::{BinaryOp, UnaryOp};
use gobln_syntax::{LineIndex, Span};
use gobln_typeck::{
    IntrinsicOp, TraitImpl, Ty, TypedBlock, TypedContract, TypedEffectHandler, TypedExpr,
    TypedExprKind, TypedFn, TypedInterpPart, TypedLambda, TypedPattern, TypedPatternKind,
    TypedProgram, TypedStmt, TypedTraversal,
};

use crate::borrow::infer_borrows;
use crate::dce::{compute_required_runtime_features, eliminate_dead_code};
use crate::effects::FnEffectFlags;
use crate::ir::{
    ArrayLayoutId, BasicBlock, BlockId, DictId, EnumId, EnumLayout, FuncId, HostOp,
    InlineArrayLayout, IrBigIntBinaryOp, IrBigIntUnaryOp, IrBinOp, IrBitUnaryOp, IrExternFn,
    IrFunction, IrInst, IrMathF64BinaryOp, IrMathF64UnaryOp, IrModule, IrTest, IrType, IrUnOp,
    LocalId, Ownership, RcKind, SourceLoc, SourceLocId, StringId, StructId, StructLayout,
    Terminator, TraitDict,
};
use crate::layout::{align_up, build_enum_layout, build_struct_layout};
use crate::opt::{
    OptOptions, forward_copy_vec_reads, fuse_pod_vec_accesses, hoist_vec_uniqueness_out_of_loops,
    optimize_pre_rc, optimize_vec_set_fields_and_bounds, version_scalar_vec_loops,
};
use crate::rc::{insert_reference_counting, promote_escaping_inline_arrays};

pub const OPTION_TAG_NONE: u32 = 0;
pub const OPTION_TAG_SOME: u32 = 1;

pub const RESULT_TAG_OK: u32 = 0;
pub const RESULT_TAG_ERR: u32 = 1;

pub const STEP_TAG_CONTINUE: u32 = 0;
pub const STEP_TAG_STOP: u32 = 1;

/// Full `Typed AST -> Typed IR` pipeline for `gob build` / `gob run`:
/// 1. Lower expressions, collections, trait dicts, and fused single-pass loops
/// 2. Insert Perceus/FBIP reference counting (`RcInc`/`RcDec`) via last-use analysis
/// 3. Run Reachability DCE strictly from `main` (eliminating all `test` blocks and unused stdlib/traits)
pub fn lower_program(program: &TypedProgram) -> IrModule {
    let mut ir = lower_program_raw(program);
    optimize_pre_rc(&mut ir, &OptOptions::default());
    fuse_pod_vec_accesses(&mut ir);
    optimize_vec_set_fields_and_bounds(&mut ir);
    hoist_vec_uniqueness_out_of_loops(&mut ir);
    version_scalar_vec_loops(&mut ir);
    forward_copy_vec_reads(&mut ir);
    promote_escaping_inline_arrays(&mut ir);
    infer_borrows(&mut ir);
    insert_reference_counting(&mut ir);
    eliminate_dead_code(&mut ir, false);
    ir
}

/// Full `Typed AST -> Typed IR` pipeline for `gob test`:
/// Keeps all `test "..." { ... }` roots and prunes everything unreachable from tests / `main`.
pub fn lower_program_for_tests(program: &TypedProgram) -> IrModule {
    let mut ir = lower_program_raw(program);
    optimize_pre_rc(&mut ir, &OptOptions::default());
    fuse_pod_vec_accesses(&mut ir);
    optimize_vec_set_fields_and_bounds(&mut ir);
    hoist_vec_uniqueness_out_of_loops(&mut ir);
    version_scalar_vec_loops(&mut ir);
    forward_copy_vec_reads(&mut ir);
    promote_escaping_inline_arrays(&mut ir);
    infer_borrows(&mut ir);
    insert_reference_counting(&mut ir);
    eliminate_dead_code(&mut ir, true);
    ir
}

/// Full `Typed AST -> Typed IR` pipeline for Wasm Reactor mode (`--reactor` / `--export`):
/// - Validates every requested export exists, is monomorphic, uses only ABI-representable
///   scalar/`String`/`()` types, has no `Failed[E]` effects, and uses only host effects.
/// - Synthesizes thin `__gob_export_<name>` wrappers that inject default host effect dictionaries.
/// - Omits `_start` / `main` (`entry_func = None`) and seeds reachability DCE from `ir.exports`.
pub fn lower_program_for_reactor(
    program: &TypedProgram,
    export_names: &[String],
) -> Result<IrModule, Vec<String>> {
    let mut errors = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut targets: Vec<(String, usize)> = Vec::new();

    let is_abi_ty = |ty: &Ty| {
        matches!(
            ty,
            Ty::Unit
                | Ty::Bool
                | Ty::Char
                | Ty::I32
                | Ty::I64
                | Ty::U8
                | Ty::U16
                | Ty::U32
                | Ty::U64
                | Ty::Usize
                | Ty::F32
                | Ty::F64
                | Ty::String
        )
    };
    let is_vec_u8 = |ty: &Ty| matches!(ty, Ty::Vec(inner) if matches!(inner.as_ref(), Ty::U8));

    for raw_name in export_names {
        let name = raw_name.trim();
        if name.is_empty() {
            errors.push("empty export name in `--export`".to_string());
            continue;
        }
        if !seen.insert(name.to_string()) {
            errors.push(format!("duplicate export name `{name}` in `--export`"));
            continue;
        }
        let Some(fn_pos) = program.functions.iter().position(|f| f.name == name) else {
            errors.push(format!(
        "cannot export `{name}`: function not found or is generic (only monomorphic top-level functions can be exported)"
      ));
            continue;
        };
        let f = &program.functions[fn_pos];
        for (pname, pty) in &f.params {
            if !is_abi_ty(pty) && !is_vec_u8(pty) {
                errors.push(format!(
          "cannot export `{name}`: parameter `{pname}` of type `{}` is not ABI-representable (allowed: scalars, `String`, `Vec[u8]`, `()`)",
          pty.display(&program.structs, &program.enums)
        ));
            }
        }
        if !is_abi_ty(&f.ret_ty) && !is_vec_u8(&f.ret_ty) {
            errors.push(format!(
        "cannot export `{name}`: return type `{}` is not ABI-representable (allowed: scalars, `String`, `Vec[u8]`, `()`)",
        f.ret_ty.display(&program.structs, &program.enums)
      ));
        }
        if !f.failed_err_tys.is_empty() {
            errors.push(format!(
        "cannot export `{name}`: `with(Failed[...])` is not supported at Reactor export boundaries"
      ));
        }
        for eff in &f.effects {
            if !matches!(
                eff.as_str(),
                "Console" | "Fs" | "Clock" | "Shell" | "Sys" | "Async" | "Io" | "Ffi" | "Diverge"
            ) {
                errors.push(format!(
                    "cannot export `{name}`: unhandled non-host effect `{eff}` in `with(...)`"
                ));
            }
        }
        targets.push((name.to_string(), fn_pos));
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    let mut lowerer = ModuleLowerer::new(program);
    let mut ir = lowerer.lower(program);
    ir.entry_func = None;

    let mut exports = Vec::with_capacity(targets.len());
    for (name, fn_pos) in targets {
        let target_fn = &program.functions[fn_pos];
        let target_fid = FuncId(target_fn.id.0 as u32);
        let meta = lowerer.fn_effect_metas[target_fn.id.0].clone();
        let wrapper_id = lowerer.alloc_extra_func_id();

        let mut params = Vec::with_capacity(target_fn.params.len());
        let mut locals = Vec::new();
        let mut call_args = Vec::new();
        for (pname, pty) in &target_fn.params {
            let ir_ty = lowerer.lower_ty(pty);
            let lid = LocalId(locals.len() as u32);
            let _ = pname;
            locals.push(ir_ty);
            params.push((lid, ir_ty, Ownership::Owned));
            call_args.push(lid);
        }

        let mut insts = Vec::new();
        for eff in &meta.dict_effects {
            let op_funcs = lowerer
                .ensure_default_host_op_funcs(eff)
                .expect("validated host effect must have default ops");
            let d_local = LocalId(locals.len() as u32);
            locals.push(IrType::EffectDictPtr);
            insts.push(IrInst::EffectDictNew {
                dst: d_local,
                env_ptr: None,
                op_funcs,
            });
            call_args.push(d_local);
        }

        let ret_ty = lowerer.lower_ty(&target_fn.ret_ty);
        let ret_val = if ret_ty == IrType::Unit {
            insts.push(IrInst::Call {
                dst: None,
                func: target_fid,
                args: call_args,
            });
            None
        } else {
            let res = LocalId(locals.len() as u32);
            locals.push(ret_ty);
            insts.push(IrInst::Call {
                dst: Some(res),
                func: target_fid,
                args: call_args,
            });
            Some(res)
        };

        ir.functions.push(IrFunction {
            id: wrapper_id,
            name: format!("__gob_export_{name}"),
            params,
            ret_type: ret_ty,
            locals,
            blocks: vec![BasicBlock {
                id: BlockId(0),
                insts,
                inst_locs: Vec::new(),
                term: Terminator::Return { value: ret_val },
            }],
            effects: FnEffectFlags::empty(),
        });
        exports.push((name, wrapper_id));
    }

    // Append any newly synthesized default host-op wrapper functions.
    let mut new_extras = std::mem::take(&mut lowerer.extra_functions);
    new_extras.sort_by_key(|f| f.id.0);
    ir.functions.extend(new_extras);
    ir.functions.sort_by_key(|f| f.id.0);
    ir.exports = exports;

    optimize_pre_rc(&mut ir, &OptOptions::default());
    fuse_pod_vec_accesses(&mut ir);
    optimize_vec_set_fields_and_bounds(&mut ir);
    hoist_vec_uniqueness_out_of_loops(&mut ir);
    version_scalar_vec_loops(&mut ir);
    forward_copy_vec_reads(&mut ir);
    promote_escaping_inline_arrays(&mut ir);
    infer_borrows(&mut ir);
    insert_reference_counting(&mut ir);
    eliminate_dead_code(&mut ir, false);
    ir.required_runtime_features = compute_required_runtime_features(&ir);
    Ok(ir)
}

/// Lowers `TypedProgram` to raw `IrModule` before RC and DCE passes (useful for IR inspection/testing).
pub fn lower_program_raw(program: &TypedProgram) -> IrModule {
    let mut lowerer = ModuleLowerer::new(program);
    lowerer.lower(program)
}

#[derive(Debug, Clone)]
struct FnEffectMeta {
    /// Sorted, deduplicated non-Failed/non-Diverge/non-Ffi effect names requiring implicit `EffectDictPtr` params.
    dict_effects: Vec<String>,
    /// Concrete `Failed[E]` error types (deduplicated).
    failed_err_tys: Vec<Ty>,
    /// When `!failed_err_tys.is_empty()`, the interned `Ok/Err0/Err1...` return enum.
    fail_enum: Option<(EnumId, IrType)>,
}

struct ModuleLowerer {
    source_file: String,
    line_index: LineIndex,
    source_locs: Vec<SourceLoc>,
    source_loc_intern: HashMap<SourceLoc, SourceLocId>,
    structs: Vec<StructLayout>,
    enums: Vec<EnumLayout>,
    enum_unit_only: Vec<bool>,
    inline_arrays: Vec<InlineArrayLayout>,
    inline_array_intern: HashMap<(IrType, u32), ArrayLayoutId>,
    tuple_structs: HashMap<Vec<IrType>, StructId>,
    option_enums: HashMap<IrType, EnumId>,
    result_enums: HashMap<(IrType, IrType), EnumId>,
    fail_enums: HashMap<(IrType, Vec<IrType>), EnumId>,
    step_enums: HashMap<IrType, EnumId>,
    strings: Vec<String>,
    string_intern: HashMap<String, StringId>,
    trait_impls: Vec<TraitImpl>,
    fn_effect_metas: Vec<FnEffectMeta>,
    extern_fns: Vec<IrExternFn>,
    /// Synthesized functions (lifted effect handler arms, default host effect wrappers, `__gob_entry_main`).
    extra_functions: Vec<IrFunction>,
    next_extra_func_id: u32,
    /// Cached default host handler op FuncIds keyed by effect name (`Console`, `Fs`, `Clock`, `Shell`, `Async`).
    default_host_op_funcs: HashMap<String, Vec<FuncId>>,
    cmd_output_sid: Option<StructId>,
    cmd_options_sid: Option<StructId>,
    io_error_sid: Option<StructId>,
    dir_entry_sid: Option<StructId>,
    metadata_sid: Option<StructId>,
    path_sid: Option<StructId>,
    error_kind_eid: Option<EnumId>,
    file_type_eid: Option<EnumId>,
    shell_event_eid: Option<EnumId>,
    shell_stream_sid: Option<StructId>,
    /// Pure, contract-free, non-recursive user functions eligible for direct alpha-renamed inlining inside fused loops.
    inlineable_fns: HashMap<gobln_typeck::FnId, TypedFn>,
}

impl ModuleLowerer {
    fn new(program: &TypedProgram) -> Self {
        let mut structs = Vec::with_capacity(program.structs.len());
        let mut cmd_output_sid = None;
        let mut cmd_options_sid = None;
        let mut io_error_sid = None;
        let mut dir_entry_sid = None;
        let mut metadata_sid = None;
        let mut path_sid = None;
        let mut shell_stream_sid = None;
        for s in &program.structs {
            let sid = StructId(s.id.0 as u32);
            match s.name.as_str() {
                "CmdOutput" => cmd_output_sid = Some(sid),
                "CmdOptions" => cmd_options_sid = Some(sid),
                "IoError" => io_error_sid = Some(sid),
                "DirEntry" => dir_entry_sid = Some(sid),
                "Metadata" => metadata_sid = Some(sid),
                "Path" => path_sid = Some(sid),
                "ShellStream" => shell_stream_sid = Some(sid),
                _ => {}
            }
            structs.push(StructLayout {
                id: sid,
                name: s.name.clone(),
                is_c_repr: s.is_c_repr,
                is_closure_env: false,
                total_size: 8,
                fields: Vec::new(),
            });
        }
        let mut enums = Vec::with_capacity(program.enums.len());
        let mut enum_unit_only = Vec::with_capacity(program.enums.len());
        let mut error_kind_eid = None;
        let mut file_type_eid = None;
        let mut shell_event_eid = None;
        for e in &program.enums {
            let eid = EnumId(e.id.0 as u32);
            match e.name.as_str() {
                "ErrorKind" => error_kind_eid = Some(eid),
                "FileType" => file_type_eid = Some(eid),
                "ShellEvent" => shell_event_eid = Some(eid),
                _ => {}
            }
            let is_unit_only = e
                .variants
                .iter()
                .all(|v| v.payloads.iter().all(|ty| matches!(ty, Ty::Unit)));
            enum_unit_only.push(is_unit_only);
            enums.push(EnumLayout {
                id: eid,
                name: e.name.clone(),
                is_unit_only,
                variants: Vec::new(),
            });
        }
        Self {
            source_file: program.file.clone(),
            line_index: program.line_index.clone(),
            source_locs: Vec::new(),
            source_loc_intern: HashMap::new(),
            structs,
            enums,
            enum_unit_only,
            inline_arrays: Vec::new(),
            inline_array_intern: HashMap::new(),
            tuple_structs: HashMap::new(),
            option_enums: HashMap::new(),
            result_enums: HashMap::new(),
            fail_enums: HashMap::new(),
            step_enums: HashMap::new(),
            strings: Vec::new(),
            string_intern: HashMap::new(),
            trait_impls: program.trait_impls.clone(),
            fn_effect_metas: Vec::new(),
            extern_fns: Vec::new(),
            extra_functions: Vec::new(),
            next_extra_func_id: program.functions.len() as u32,
            default_host_op_funcs: HashMap::new(),
            cmd_output_sid,
            cmd_options_sid,
            io_error_sid,
            dir_entry_sid,
            metadata_sid,
            path_sid,
            error_kind_eid,
            file_type_eid,
            shell_event_eid,
            shell_stream_sid,
            inlineable_fns: program
                .functions
                .iter()
                .filter(|f| {
                    f.effects.is_empty()
                        && f.requires.is_empty()
                        && f.ensures.is_empty()
                        && !f.name.starts_with("__gob_test_")
                        && f.name != "main"
                        && !block_contains_return(&f.body)
                })
                .map(|f| (f.id, f.clone()))
                .collect(),
        }
    }

    fn alloc_extra_func_id(&mut self) -> FuncId {
        let id = FuncId(self.next_extra_func_id);
        self.next_extra_func_id += 1;
        id
    }

    fn extract_dict_effects(effects: &[String]) -> Vec<String> {
        let mut out: Vec<String> = effects
            .iter()
            .filter(|e| !e.starts_with("Failed[") && *e != "Diverge" && *e != "Ffi" && *e != "Sys")
            .cloned()
            .collect();
        out.sort();
        out.dedup();
        out
    }

    fn find_trait_method_fn(
        &self,
        trait_name: &str,
        target_ty: &Ty,
        method_name: &str,
    ) -> Option<FuncId> {
        self.trait_impls
            .iter()
            .find(|imp| imp.trait_name == trait_name && imp.target_ty == *target_ty)
            .and_then(|imp| imp.methods.iter().find(|(m, _)| m == method_name))
            .map(|(_, fid)| FuncId(fid.0 as u32))
    }

    fn lower_ty(&mut self, ty: &Ty) -> IrType {
        match ty {
            Ty::Unit | Ty::Never | Ty::Error | Ty::Unknown | Ty::Var(_) => IrType::Unit,
            Ty::I32 | Ty::Char => IrType::I32,
            Ty::I64 | Ty::Id(_) => IrType::I64,
            Ty::U8 => IrType::U8,
            Ty::U16 => IrType::U16,
            Ty::U32 => IrType::U32,
            Ty::U64 => IrType::U64,
            Ty::Usize => IrType::Usize,
            Ty::F32 => IrType::F32,
            Ty::F64 => IrType::F64,
            Ty::Bool => IrType::Bool,
            Ty::String => IrType::StringPtr,
            Ty::Array(elem, len) => {
                let e = self.lower_ty(elem);
                let aid = self.intern_inline_array(e, *len as u32);
                IrType::InlineArray(aid)
            }
            Ty::Vec(_) | Ty::Arena(_) | Ty::NonEmpty(_) => IrType::VecPtr,
            Ty::Slice(_) => IrType::SlicePtr,
            Ty::Deque(_) => IrType::DequePtr,
            Ty::Map(_, _) | Ty::Set(_) => IrType::MapPtr,
            Ty::SortedMap(_, _) => IrType::SortedMapPtr,
            Ty::Heap(_) => IrType::HeapPtr,
            Ty::Grid(_) => IrType::GridPtr,
            Ty::SoaVec(_) => IrType::SoaVecPtr,
            Ty::SoaCol(_, _) => IrType::SoaColPtr,
            // Compile-time-only fused stream descriptor: zero runtime representation.
            Ty::FusedStream(_) => IrType::Unit,
            Ty::BitSet => IrType::BitSetPtr,
            Ty::Range(elem) => {
                let e = self.lower_ty(elem);
                let sid = self.intern_tuple_struct(&[e, e, IrType::Bool]);
                IrType::StructPtr(sid)
            }
            Ty::RangeFrom(elem) => {
                let e = self.lower_ty(elem);
                let sid = self.intern_tuple_struct(&[e]);
                IrType::StructPtr(sid)
            }
            Ty::Struct(id) => IrType::StructPtr(StructId(id.0 as u32)),
            Ty::Enum(id) => {
                let eid = EnumId(id.0 as u32);
                if self.enum_unit_only[id.0] {
                    IrType::EnumScalar(eid)
                } else {
                    IrType::EnumPtr(eid)
                }
            }
            Ty::Option(inner) => {
                let inner_ir = self.lower_ty(inner);
                let eid = self.intern_option_enum(inner_ir);
                if self.enum_unit_only[eid.0 as usize] {
                    IrType::EnumScalar(eid)
                } else {
                    IrType::EnumPtr(eid)
                }
            }
            Ty::Result(ok, err) => {
                let ok_ir = self.lower_ty(ok);
                let err_ir = self.lower_ty(err);
                let eid = self.intern_result_enum(ok_ir, err_ir);
                if self.enum_unit_only[eid.0 as usize] {
                    IrType::EnumScalar(eid)
                } else {
                    IrType::EnumPtr(eid)
                }
            }
            Ty::Step(inner) => {
                let t_ir = self.lower_ty(inner);
                let eid = self.intern_step_enum(t_ir);
                if self.enum_unit_only[eid.0 as usize] {
                    IrType::EnumScalar(eid)
                } else {
                    IrType::EnumPtr(eid)
                }
            }
            Ty::Tuple(elems) => {
                let ir_elems: Vec<IrType> = elems.iter().map(|t| self.lower_ty(t)).collect();
                let sid = self.intern_tuple_struct(&ir_elems);
                IrType::StructPtr(sid)
            }
            Ty::Fn { .. } => IrType::FnPtr,
            Ty::Closure(c) => IrType::StructPtr(StructId(c.env_ty_id.0 as u32)),
            Ty::FusedRecipe(_) => IrType::Unit,
            Ty::RawPtr => IrType::RawPtr,
            Ty::OutBuf(_) => IrType::OutBufPtr,
            Ty::ManagedPtr => IrType::ManagedPtr,
            Ty::BigInt => IrType::BigIntPtr,
            Ty::Regex => IrType::RegexPtr,
            Ty::SqliteDb => IrType::SqlitePtr,
            Ty::PgClient => IrType::PgPtr,
            Ty::HobHandle => IrType::HobPtr,
            Ty::Hasher => IrType::U64,
            Ty::TypeParam(_) => IrType::I64,
        }
    }

    fn intern_inline_array(&mut self, elem_ty: IrType, len: u32) -> ArrayLayoutId {
        if let Some(&id) = self.inline_array_intern.get(&(elem_ty, len)) {
            return id;
        }
        let id = ArrayLayoutId(self.inline_arrays.len() as u32);
        let elem_size = elem_ty.storage_size();
        let total_size = align_up(len.saturating_mul(elem_size).max(8), 8);
        self.inline_arrays.push(InlineArrayLayout {
            id,
            elem_ty,
            len,
            elem_size,
            total_size,
        });
        self.inline_array_intern.insert((elem_ty, len), id);
        id
    }

    fn intern_tuple_struct(&mut self, elems: &[IrType]) -> StructId {
        if let Some(&id) = self.tuple_structs.get(elems) {
            return id;
        }
        let id = StructId(self.structs.len() as u32);
        let fields = elems
            .iter()
            .enumerate()
            .map(|(i, &ty)| (format!("_{i}"), ty))
            .collect();
        let layout = build_struct_layout(id, format!("__Tuple{}", id.0), fields);
        self.structs.push(layout);
        self.tuple_structs.insert(elems.to_vec(), id);
        id
    }

    fn intern_option_enum(&mut self, inner: IrType) -> EnumId {
        if let Some(&id) = self.option_enums.get(&inner) {
            return id;
        }
        let id = EnumId(self.enums.len() as u32);
        let layout = build_enum_layout(
            id,
            format!("__Option_{inner:?}"),
            vec![
                (OPTION_TAG_NONE, "None".to_string(), vec![]),
                (OPTION_TAG_SOME, "Some".to_string(), vec![inner]),
            ],
        );
        let is_unit_only = layout.is_unit_only;
        self.enums.push(layout);
        self.enum_unit_only.push(is_unit_only);
        self.option_enums.insert(inner, id);
        id
    }

    fn intern_result_enum(&mut self, ok: IrType, err: IrType) -> EnumId {
        if let Some(&id) = self.result_enums.get(&(ok, err)) {
            return id;
        }
        let id = EnumId(self.enums.len() as u32);
        let ok_payloads = if ok == IrType::Unit { vec![] } else { vec![ok] };
        let err_payloads = if err == IrType::Unit {
            vec![]
        } else {
            vec![err]
        };
        let layout = build_enum_layout(
            id,
            format!("__Result_{ok:?}_{err:?}"),
            vec![
                (RESULT_TAG_OK, "Ok".to_string(), ok_payloads),
                (RESULT_TAG_ERR, "Err".to_string(), err_payloads),
            ],
        );
        let is_unit_only = layout.is_unit_only;
        self.enums.push(layout);
        self.enum_unit_only.push(is_unit_only);
        self.result_enums.insert((ok, err), id);
        id
    }

    fn intern_fail_enum(&mut self, ok: IrType, errs: &[IrType]) -> (EnumId, IrType) {
        if errs.len() == 1 {
            let id = self.intern_result_enum(ok, errs[0]);
            let ty = if self.enum_unit_only[id.0 as usize] {
                IrType::EnumScalar(id)
            } else {
                IrType::EnumPtr(id)
            };
            return (id, ty);
        }
        let key = (ok, errs.to_vec());
        if let Some(&id) = self.fail_enums.get(&key) {
            let ty = if self.enum_unit_only[id.0 as usize] {
                IrType::EnumScalar(id)
            } else {
                IrType::EnumPtr(id)
            };
            return (id, ty);
        }
        let id = EnumId(self.enums.len() as u32);
        let mut variants = Vec::with_capacity(1 + errs.len());
        let ok_payloads = if ok == IrType::Unit { vec![] } else { vec![ok] };
        variants.push((0u32, "Ok".to_string(), ok_payloads));
        for (idx, &et) in errs.iter().enumerate() {
            let ep = if et == IrType::Unit { vec![] } else { vec![et] };
            variants.push(((idx + 1) as u32, format!("Err{idx}"), ep));
        }
        let layout = build_enum_layout(id, format!("__Fail_{id:?}"), variants);
        let is_unit_only = layout.is_unit_only;
        self.enums.push(layout);
        self.enum_unit_only.push(is_unit_only);
        self.fail_enums.insert(key, id);
        let ty = if is_unit_only {
            IrType::EnumScalar(id)
        } else {
            IrType::EnumPtr(id)
        };
        (id, ty)
    }

    fn intern_step_enum(&mut self, t: IrType) -> EnumId {
        if let Some(&id) = self.step_enums.get(&t) {
            return id;
        }
        let id = EnumId(self.enums.len() as u32);
        let layout = build_enum_layout(
            id,
            format!("__Step_{t:?}"),
            vec![
                (STEP_TAG_CONTINUE, "Continue".to_string(), vec![t]),
                (STEP_TAG_STOP, "Stop".to_string(), vec![t]),
            ],
        );
        let is_unit_only = layout.is_unit_only;
        self.enums.push(layout);
        self.enum_unit_only.push(is_unit_only);
        self.step_enums.insert(t, id);
        id
    }

    fn intern_span(&mut self, span: Span) -> Option<SourceLocId> {
        if self.source_file.is_empty() || (span.start == 0 && span.end == 0) {
            return None;
        }
        let (line, col) = self.line_index.line_col(span.start);
        let loc = SourceLoc {
            file: self.source_file.clone(),
            line: line as u32,
            col: col as u32,
        };
        if let Some(&id) = self.source_loc_intern.get(&loc) {
            return Some(id);
        }
        let id = SourceLocId(self.source_locs.len() as u32);
        self.source_locs.push(loc.clone());
        self.source_loc_intern.insert(loc, id);
        Some(id)
    }

    fn intern_string(&mut self, s: &str) -> StringId {
        if let Some(&id) = self.string_intern.get(s) {
            return id;
        }
        let id = StringId(self.strings.len() as u32);
        self.strings.push(s.to_string());
        self.string_intern.insert(s.to_string(), id);
        id
    }

    fn lower(&mut self, program: &TypedProgram) -> IrModule {
        for s in &program.structs {
            let id = StructId(s.id.0 as u32);
            let fields = s
                .fields
                .iter()
                .map(|(name, ty)| (name.clone(), self.lower_ty(ty)))
                .collect();
            let mut layout = build_struct_layout(id, s.name.clone(), fields);
            layout.is_c_repr = s.is_c_repr;
            self.structs[id.0 as usize] = layout;
        }

        for e in &program.enums {
            let id = EnumId(e.id.0 as u32);
            let variants = e
                .variants
                .iter()
                .map(|v| {
                    let payload_tys = v.payloads.iter().map(|ty| self.lower_ty(ty)).collect();
                    (v.tag, v.name.clone(), payload_tys)
                })
                .collect();
            self.enums[id.0 as usize] = build_enum_layout(id, e.name.clone(), variants);
        }

        // Lower `extern "C"` signatures.
        self.extern_fns = program
            .extern_fns
            .iter()
            .map(|ef| IrExternFn {
                name: ef.name.clone(),
                params: ef.params.iter().map(|(_, ty)| self.lower_ty(ty)).collect(),
                ret_type: self.lower_ty(&ef.ret),
            })
            .collect();

        // Precompute per-function effect & zero-cost `Failed[E]` return metadata so all call sites know callee ABI.
        self.fn_effect_metas = program
            .functions
            .iter()
            .map(|f| {
                let is_test = f.name.starts_with("__gob_test_");
                let dict_effects = if is_test {
                    Vec::new()
                } else {
                    Self::extract_dict_effects(&f.effects)
                };
                let failed_err_tys = f.failed_err_tys.clone();
                let fail_enum = if failed_err_tys.is_empty() {
                    None
                } else {
                    let ok_ir = self.lower_ty(&f.ret_ty);
                    let err_irs: Vec<IrType> =
                        failed_err_tys.iter().map(|t| self.lower_ty(t)).collect();
                    Some(self.intern_fail_enum(ok_ir, &err_irs))
                };
                FnEffectMeta {
                    dict_effects,
                    failed_err_tys,
                    fail_enum,
                }
            })
            .collect();

        let mut main_fn_id: Option<FuncId> = None;
        let mut main_ret_ir: IrType = IrType::Unit;
        let mut functions = Vec::with_capacity(program.functions.len());
        for f in &program.functions {
            if f.name == "main" {
                main_fn_id = Some(FuncId(f.id.0 as u32));
                main_ret_ir = self.lower_ty(&f.ret_ty);
            }
            let ir_fn = self.lower_fn(f);
            functions.push(ir_fn);
        }

        // If `main` declares host effects or `Failed[...]`, wrap it in `__gob_entry_main()` so `_start`
        // supplies default WASI/host dictionaries automatically.
        let entry_func = if let Some(mid) = main_fn_id {
            let meta = self.fn_effect_metas[mid.0 as usize].clone();
            if meta.dict_effects.is_empty() && meta.fail_enum.is_none() {
                Some(mid)
            } else {
                Some(self.synthesize_entry_wrapper(mid, main_ret_ir, &meta))
            }
        } else {
            None
        };

        // Append synthesized helper functions (handler arms, default host wrappers, entry wrapper) sorted by FuncId.
        let mut extras = std::mem::take(&mut self.extra_functions);
        extras.sort_by_key(|f| f.id.0);
        functions.extend(extras);

        let dicts: Vec<TraitDict> = program
            .trait_impls
            .iter()
            .map(|imp| TraitDict {
                id: DictId(imp.id.0 as u32),
                trait_name: imp.trait_name.clone(),
                methods: imp
                    .methods
                    .iter()
                    .map(|(_, fid)| FuncId(fid.0 as u32))
                    .collect(),
            })
            .collect();

        let tests: Vec<IrTest> = program
            .tests
            .iter()
            .map(|t| IrTest {
                name: t.name.clone(),
                func: FuncId(t.fn_id.0 as u32),
            })
            .collect();

        let mut ir = IrModule {
            module_name: (!self.source_file.is_empty()).then(|| self.source_file.clone()),
            source_locs: self.source_locs.clone(),
            structs: self.structs.clone(),
            enums: self.enums.clone(),
            inline_arrays: self.inline_arrays.clone(),
            dicts,
            extern_fns: self.extern_fns.clone(),
            strings: self.strings.clone(),
            functions,
            entry_func,
            exports: Vec::new(),
            tests,
            required_runtime_features: BTreeSet::new(),
        };
        ir.required_runtime_features = compute_required_runtime_features(&ir);
        ir
    }

    /// Lazily synthesizes default WASI / host effect handler functions `(env_ptr: i32, args...) -> ret`
    /// for standard host effects (`Console`, `Fs`, `Clock`, `Shell`, `Async`).
    fn ensure_default_host_op_funcs(&mut self, eff_name: &str) -> Option<Vec<FuncId>> {
        if let Some(cached) = self.default_host_op_funcs.get(eff_name) {
            return Some(cached.clone());
        }
        let ops: Vec<FuncId> = match eff_name {
            "Console" => vec![
                self.make_host_op_fn(
                    "__gob_host_Console_print",
                    &[IrType::StringPtr],
                    IrType::Unit,
                    HostOp::ConsolePrint,
                    None,
                    None,
                ),
                self.make_host_op_fn(
                    "__gob_host_Console_println",
                    &[IrType::StringPtr],
                    IrType::Unit,
                    HostOp::ConsolePrintln,
                    None,
                    None,
                ),
                self.make_host_op_fn(
                    "__gob_host_Console_eprint",
                    &[IrType::StringPtr],
                    IrType::Unit,
                    HostOp::ConsoleEprint,
                    None,
                    None,
                ),
                self.make_host_op_fn(
                    "__gob_host_Console_eprintln",
                    &[IrType::StringPtr],
                    IrType::Unit,
                    HostOp::ConsoleEprintln,
                    None,
                    None,
                ),
                self.make_host_op_fn(
                    "__gob_host_Console_read_line",
                    &[],
                    IrType::StringPtr,
                    HostOp::ConsoleReadLine,
                    None,
                    None,
                ),
                {
                    let opt_str_eid = self.intern_option_enum(IrType::StringPtr);
                    self.make_host_op_fn(
                        "__gob_host_Console_read_line_opt",
                        &[],
                        IrType::EnumPtr(opt_str_eid),
                        HostOp::ConsoleReadLineOpt,
                        Some(opt_str_eid),
                        None,
                    )
                },
                self.make_host_op_fn(
                    "__gob_host_Console_flush",
                    &[],
                    IrType::Unit,
                    HostOp::ConsoleFlush,
                    None,
                    None,
                ),
                self.make_host_op_fn(
                    "__gob_host_Console_read_bytes",
                    &[IrType::Usize],
                    IrType::VecPtr,
                    HostOp::ConsoleReadBytes,
                    None,
                    None,
                ),
                self.make_host_op_fn(
                    "__gob_host_Console_read_all_bytes",
                    &[],
                    IrType::VecPtr,
                    HostOp::ConsoleReadAllBytes,
                    None,
                    None,
                ),
                self.make_host_op_fn(
                    "__gob_host_Console_read_all",
                    &[],
                    IrType::StringPtr,
                    HostOp::ConsoleReadAll,
                    None,
                    None,
                ),
            ],
            "Fs" => {
                let io_err_sid = self
                    .io_error_sid
                    .expect("IoError struct must exist when Fs effect is used");
                let dir_ent_sid = self
                    .dir_entry_sid
                    .expect("DirEntry struct must exist when Fs effect is used");
                let meta_sid = self
                    .metadata_sid
                    .expect("Metadata struct must exist when Fs effect is used");
                let error_kind_eid = self
                    .error_kind_eid
                    .expect("ErrorKind enum must exist when Fs effect is used");
                let file_type_eid = self
                    .file_type_eid
                    .expect("FileType enum must exist when Fs effect is used");
                let path_ty = IrType::StructPtr(
                    self.path_sid
                        .expect("Path struct must exist when Fs effect is used"),
                );
                vec![
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_read_to_string",
                        &[path_ty],
                        IrType::StringPtr,
                        HostOp::FsReadToString,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_read",
                        &[path_ty],
                        IrType::VecPtr,
                        HostOp::FsRead,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_write",
                        &[path_ty, IrType::VecPtr],
                        IrType::Unit,
                        HostOp::FsWrite,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_write_string",
                        &[path_ty, IrType::StringPtr],
                        IrType::Unit,
                        HostOp::FsWriteString,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_copy",
                        &[path_ty, path_ty],
                        IrType::U64,
                        HostOp::FsCopy,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_rename",
                        &[path_ty, path_ty],
                        IrType::Unit,
                        HostOp::FsRename,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_remove_file",
                        &[path_ty],
                        IrType::Unit,
                        HostOp::FsRemoveFile,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_exists",
                        &[path_ty],
                        IrType::Bool,
                        HostOp::FsExists,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_create_dir",
                        &[path_ty],
                        IrType::Unit,
                        HostOp::FsCreateDir,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_create_dir_all",
                        &[path_ty],
                        IrType::Unit,
                        HostOp::FsCreateDirAll,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_remove_dir",
                        &[path_ty],
                        IrType::Unit,
                        HostOp::FsRemoveDir,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_remove_dir_all",
                        &[path_ty],
                        IrType::Unit,
                        HostOp::FsRemoveDirAll,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_fs_read_dir_host_op_fn(
                        "__gob_host_Fs_read_dir",
                        io_err_sid,
                        dir_ent_sid,
                        error_kind_eid,
                        file_type_eid,
                    ),
                    self.make_fs_metadata_host_op_fn(
                        "__gob_host_Fs_metadata",
                        meta_sid,
                        io_err_sid,
                        error_kind_eid,
                        file_type_eid,
                    ),
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_append",
                        &[path_ty, IrType::VecPtr],
                        IrType::Unit,
                        HostOp::FsAppend,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_fs_result_host_op_fn(
                        "__gob_host_Fs_append_string",
                        &[path_ty, IrType::StringPtr],
                        IrType::Unit,
                        HostOp::FsAppendString,
                        io_err_sid,
                        error_kind_eid,
                    ),
                ]
            }
            "Clock" => vec![
                self.make_host_op_fn(
                    "__gob_host_Clock_now_ms",
                    &[],
                    IrType::I64,
                    HostOp::ClockNowMs,
                    None,
                    None,
                ),
                self.make_host_op_fn(
                    "__gob_host_Clock_monotonic_ns",
                    &[],
                    IrType::I64,
                    HostOp::ClockMonotonicNs,
                    None,
                    None,
                ),
                self.make_host_op_fn(
                    "__gob_host_Clock_sleep_ms",
                    &[IrType::I64],
                    IrType::Unit,
                    HostOp::ClockSleepMs,
                    None,
                    None,
                ),
            ],
            "Shell" => {
                let co_sid = self
                    .cmd_output_sid
                    .expect("CmdOutput struct must exist when Shell effect is used");
                let opts_sid = self
                    .cmd_options_sid
                    .expect("CmdOptions struct must exist when Shell effect is used");
                let io_err_sid = self
                    .io_error_sid
                    .expect("IoError struct must exist when Shell effect is used");
                let error_kind_eid = self
                    .error_kind_eid
                    .expect("ErrorKind enum must exist when Shell effect is used");
                let mut ops = vec![
                    self.make_shell_run_host_op_fn(
                        "__gob_host_Shell_run",
                        co_sid,
                        io_err_sid,
                        error_kind_eid,
                    ),
                    self.make_shell_run_with_host_op_fn(
                        "__gob_host_Shell_run_with",
                        co_sid,
                        opts_sid,
                        io_err_sid,
                        error_kind_eid,
                    ),
                ];
                if let (Some(event_eid), Some(stream_sid)) =
                    (self.shell_event_eid, self.shell_stream_sid)
                {
                    ops.push(self.make_shell_open_host_op_fn(
                        "__gob_host_Shell_open",
                        opts_sid,
                        stream_sid,
                        io_err_sid,
                        error_kind_eid,
                    ));
                    ops.push(self.make_shell_poll_host_op_fn(
                        "__gob_host_Shell_poll",
                        stream_sid,
                        event_eid,
                        io_err_sid,
                        error_kind_eid,
                    ));
                    ops.push(self.make_shell_stop_host_op_fn("__gob_host_Shell_stop", stream_sid));
                }
                ops
            }
            "Async" => vec![self.make_host_op_fn(
                "__gob_host_Async_yield_now",
                &[],
                IrType::Unit,
                HostOp::AsyncYield,
                None,
                None,
            )],
            _ => return None,
        };
        self.default_host_op_funcs
            .insert(eff_name.to_string(), ops.clone());
        Some(ops)
    }

    fn make_host_op_fn(
        &mut self,
        name: &str,
        arg_tys: &[IrType],
        ret_ty: IrType,
        op: HostOp,
        aux_enum_id: Option<EnumId>,
        aux_struct_id: Option<StructId>,
    ) -> FuncId {
        let id = self.alloc_extra_func_id();
        let mut locals = vec![IrType::I32]; // local 0 = ignored env_ptr
        let mut params = vec![(LocalId(0), IrType::I32, Ownership::Borrowed)];
        let mut call_args = Vec::with_capacity(arg_tys.len());
        for &aty in arg_tys {
            let lid = LocalId(locals.len() as u32);
            locals.push(aty);
            params.push((lid, aty, Ownership::Owned));
            call_args.push(lid);
        }
        let dst = if ret_ty == IrType::Unit {
            None
        } else {
            let lid = LocalId(locals.len() as u32);
            locals.push(ret_ty);
            Some(lid)
        };
        let insts = vec![IrInst::HostCall {
            dst,
            op,
            args: call_args,
            aux_enum_id,
            aux_struct_id,
        }];
        self.extra_functions.push(IrFunction {
            id,
            name: name.to_string(),
            params,
            ret_type: ret_ty,
            locals,
            blocks: vec![BasicBlock {
                id: BlockId(0),
                insts,
                inst_locs: Vec::new(),
                term: Terminator::Return { value: dst },
            }],
            effects: FnEffectFlags::empty(),
        });
        id
    }

    /// Synthesizes `__gob_host_Shell_run`: calls raw `HostOp::ShellRun` returning
    /// `Result[(i32, i32, String, String), (ErrorKind, String)]`, builds `CmdOutput` with
    /// `Option[i32]` exit code, and wraps spawn errors into `IoError(kind, msg)`.
    fn make_shell_run_host_op_fn(
        &mut self,
        name: &str,
        co_sid: StructId,
        io_err_sid: StructId,
        error_kind_eid: EnumId,
    ) -> FuncId {
        let err_kind_ty = IrType::EnumScalar(error_kind_eid);
        let raw_ok_sid = self.intern_tuple_struct(&[
            IrType::I32,
            IrType::I32,
            IrType::StringPtr,
            IrType::StringPtr,
        ]);
        let raw_err_sid = self.intern_tuple_struct(&[err_kind_ty, IrType::StringPtr]);
        let raw_eid = self.intern_result_enum(
            IrType::StructPtr(raw_ok_sid),
            IrType::StructPtr(raw_err_sid),
        );
        let out_eid =
            self.intern_result_enum(IrType::StructPtr(co_sid), IrType::StructPtr(io_err_sid));
        let id = self.alloc_extra_func_id();

        let mut locals = vec![IrType::I32, IrType::StringPtr, IrType::VecPtr];
        let params = vec![
            (LocalId(0), IrType::I32, Ownership::Borrowed),
            (LocalId(1), IrType::StringPtr, Ownership::Owned),
            (LocalId(2), IrType::VecPtr, Ownership::Owned),
        ];
        let raw_res = LocalId(locals.len() as u32);
        locals.push(IrType::EnumPtr(raw_eid));

        let bb0 = BasicBlock {
            id: BlockId(0),
            insts: vec![IrInst::HostCall {
                dst: Some(raw_res),
                op: HostOp::ShellRun,
                args: vec![LocalId(1), LocalId(2)],
                aux_enum_id: Some(raw_eid),
                aux_struct_id: None,
            }],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(1) },
        };

        let mut blocks = vec![bb0];
        self.append_shell_result_blocks(
            &mut blocks,
            &mut locals,
            raw_res,
            raw_eid,
            raw_ok_sid,
            raw_err_sid,
            out_eid,
            co_sid,
            io_err_sid,
            err_kind_ty,
        );

        self.extra_functions.push(IrFunction {
            id,
            name: name.to_string(),
            params,
            ret_type: IrType::EnumPtr(out_eid),
            locals,
            blocks,
            effects: FnEffectFlags::empty(),
        });
        id
    }


    /// Synthesizes `__gob_host_Shell_run_with`: unpacks `CmdOptions` into flat host args
    /// (`has_cwd, cwd, env_keys, env_vals, env_remove, has_stdin, stdin`) so runtimes never
    /// depend on guest struct layouts, calls `HostOp::ShellRunWith`, and builds `Result[CmdOutput, IoError]`.
    fn make_shell_run_with_host_op_fn(
        &mut self,
        name: &str,
        co_sid: StructId,
        opts_sid: StructId,
        io_err_sid: StructId,
        error_kind_eid: EnumId,
    ) -> FuncId {
        let err_kind_ty = IrType::EnumScalar(error_kind_eid);
        let opt_str_eid = self.intern_option_enum(IrType::StringPtr);
        let opt_str_ty = IrType::EnumPtr(opt_str_eid);
        let pair_sid = self.intern_tuple_struct(&[IrType::StringPtr, IrType::StringPtr]);
        let raw_ok_sid = self.intern_tuple_struct(&[
            IrType::I32,
            IrType::I32,
            IrType::StringPtr,
            IrType::StringPtr,
        ]);
        let raw_err_sid = self.intern_tuple_struct(&[err_kind_ty, IrType::StringPtr]);
        let raw_eid = self.intern_result_enum(
            IrType::StructPtr(raw_ok_sid),
            IrType::StructPtr(raw_err_sid),
        );
        let out_eid =
            self.intern_result_enum(IrType::StructPtr(co_sid), IrType::StructPtr(io_err_sid));
        let empty_str_id = self.intern_string("");
        let id = self.alloc_extra_func_id();

        let opts_ty = IrType::StructPtr(opts_sid);
        let mut locals = vec![IrType::I32, IrType::StringPtr, IrType::VecPtr, opts_ty];
        let params = vec![
            (LocalId(0), IrType::I32, Ownership::Borrowed),
            (LocalId(1), IrType::StringPtr, Ownership::Owned),
            (LocalId(2), IrType::VecPtr, Ownership::Owned),
            (LocalId(3), opts_ty, Ownership::Owned),
        ];
        let mut alloc_local = |ty: IrType| {
            let lid = LocalId(locals.len() as u32);
            locals.push(ty);
            lid
        };

        let cwd_opt = alloc_local(opt_str_ty);
        let cwd_tag = alloc_local(IrType::I32);
        let some_i32 = alloc_local(IrType::I32);
        let cwd_is_some = alloc_local(IrType::Bool);
        let has_cwd = alloc_local(IrType::I32);
        let cwd_str = alloc_local(IrType::StringPtr);

        let env_pairs = alloc_local(IrType::VecPtr);
        let env_len = alloc_local(IrType::I64);
        let env_keys = alloc_local(IrType::VecPtr);
        let env_vals = alloc_local(IrType::VecPtr);
        let idx = alloc_local(IrType::I64);
        let one_i64 = alloc_local(IrType::I64);
        let cond = alloc_local(IrType::Bool);
        let pair = alloc_local(IrType::StructPtr(pair_sid));
        let k_str = alloc_local(IrType::StringPtr);
        let v_str = alloc_local(IrType::StringPtr);

        let env_remove = alloc_local(IrType::VecPtr);

        let stdin_opt = alloc_local(opt_str_ty);
        let stdin_tag = alloc_local(IrType::I32);
        let stdin_is_some = alloc_local(IrType::Bool);
        let has_stdin = alloc_local(IrType::I32);
        let stdin_str = alloc_local(IrType::StringPtr);

        let raw_res = alloc_local(IrType::EnumPtr(raw_eid));

        let bb0 = BasicBlock {
            id: BlockId(0),
            insts: vec![
                IrInst::StructGet {
                    dst: cwd_opt,
                    base: LocalId(3),
                    struct_id: opts_sid,
                    field_idx: 0,
                },
                IrInst::EnumTag {
                    dst: cwd_tag,
                    enum_id: opt_str_eid,
                    base: cwd_opt,
                },
                IrInst::ConstI32 {
                    dst: some_i32,
                    val: OPTION_TAG_SOME as i32,
                },
                IrInst::BinOp {
                    dst: cwd_is_some,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: cwd_tag,
                    rhs: some_i32,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch {
                cond: cwd_is_some,
                then_bb: BlockId(1),
                else_bb: BlockId(2),
            },
        };

        let bb1 = BasicBlock {
            id: BlockId(1),
            insts: vec![
                IrInst::ConstI32 {
                    dst: has_cwd,
                    val: 1,
                },
                IrInst::EnumPayloadGet {
                    dst: cwd_str,
                    base: cwd_opt,
                    enum_id: opt_str_eid,
                    tag: OPTION_TAG_SOME,
                    field_idx: 0,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(3) },
        };

        let bb2 = BasicBlock {
            id: BlockId(2),
            insts: vec![
                IrInst::ConstI32 {
                    dst: has_cwd,
                    val: 0,
                },
                IrInst::ConstStr {
                    dst: cwd_str,
                    str_id: empty_str_id,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(3) },
        };

        let bb3 = BasicBlock {
            id: BlockId(3),
            insts: vec![
                IrInst::StructGet {
                    dst: env_pairs,
                    base: LocalId(3),
                    struct_id: opts_sid,
                    field_idx: 1,
                },
                IrInst::VecLen {
                    dst: env_len,
                    vec: env_pairs,
                },
                IrInst::VecNew {
                    dst: env_keys,
                    elem_ty: IrType::StringPtr,
                },
                IrInst::VecNew {
                    dst: env_vals,
                    elem_ty: IrType::StringPtr,
                },
                IrInst::ConstI64 { dst: idx, val: 0 },
                IrInst::ConstI64 {
                    dst: one_i64,
                    val: 1,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(4) },
        };

        let bb4 = BasicBlock {
            id: BlockId(4),
            insts: vec![IrInst::BinOp {
                dst: cond,
                op: IrBinOp::Lt,
                operand_ty: IrType::I64,
                lhs: idx,
                rhs: env_len,
            }],
            inst_locs: Vec::new(),
            term: Terminator::Branch {
                cond,
                then_bb: BlockId(5),
                else_bb: BlockId(6),
            },
        };

        let bb5 = BasicBlock {
            id: BlockId(5),
            insts: vec![
                IrInst::VecGetRaw {
                    dst: pair,
                    vec: env_pairs,
                    index: idx,
                    index_ty: IrType::I64,
                    elem_ty: IrType::StructPtr(pair_sid),
                },
                IrInst::StructGet {
                    dst: k_str,
                    base: pair,
                    struct_id: pair_sid,
                    field_idx: 0,
                },
                IrInst::StructGet {
                    dst: v_str,
                    base: pair,
                    struct_id: pair_sid,
                    field_idx: 1,
                },
                IrInst::VecPush {
                    dst: env_keys,
                    vec: env_keys,
                    val: k_str,
                    elem_ty: IrType::StringPtr,
                },
                IrInst::VecPush {
                    dst: env_vals,
                    vec: env_vals,
                    val: v_str,
                    elem_ty: IrType::StringPtr,
                },
                IrInst::BinOp {
                    dst: idx,
                    op: IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: idx,
                    rhs: one_i64,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(4) },
        };

        let bb6 = BasicBlock {
            id: BlockId(6),
            insts: vec![
                IrInst::StructGet {
                    dst: env_remove,
                    base: LocalId(3),
                    struct_id: opts_sid,
                    field_idx: 2,
                },
                IrInst::StructGet {
                    dst: stdin_opt,
                    base: LocalId(3),
                    struct_id: opts_sid,
                    field_idx: 3,
                },
                IrInst::EnumTag {
                    dst: stdin_tag,
                    enum_id: opt_str_eid,
                    base: stdin_opt,
                },
                IrInst::BinOp {
                    dst: stdin_is_some,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: stdin_tag,
                    rhs: some_i32,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch {
                cond: stdin_is_some,
                then_bb: BlockId(7),
                else_bb: BlockId(8),
            },
        };

        let bb7 = BasicBlock {
            id: BlockId(7),
            insts: vec![
                IrInst::ConstI32 {
                    dst: has_stdin,
                    val: 1,
                },
                IrInst::EnumPayloadGet {
                    dst: stdin_str,
                    base: stdin_opt,
                    enum_id: opt_str_eid,
                    tag: OPTION_TAG_SOME,
                    field_idx: 0,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(9) },
        };

        let bb8 = BasicBlock {
            id: BlockId(8),
            insts: vec![
                IrInst::ConstI32 {
                    dst: has_stdin,
                    val: 0,
                },
                IrInst::ConstStr {
                    dst: stdin_str,
                    str_id: empty_str_id,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(9) },
        };

        let bb9 = BasicBlock {
            id: BlockId(9),
            insts: vec![IrInst::HostCall {
                dst: Some(raw_res),
                op: HostOp::ShellRunWith,
                args: vec![
                    LocalId(1),
                    LocalId(2),
                    has_cwd,
                    cwd_str,
                    env_keys,
                    env_vals,
                    env_remove,
                    has_stdin,
                    stdin_str,
                ],
                aux_enum_id: Some(raw_eid),
                aux_struct_id: None,
            }],
            inst_locs: Vec::new(),
            term: Terminator::Jump {
                target: BlockId(10),
            },
        };

        let mut blocks = vec![bb0, bb1, bb2, bb3, bb4, bb5, bb6, bb7, bb8, bb9];
        self.append_shell_result_blocks(
            &mut blocks,
            &mut locals,
            raw_res,
            raw_eid,
            raw_ok_sid,
            raw_err_sid,
            out_eid,
            co_sid,
            io_err_sid,
            err_kind_ty,
        );

        self.extra_functions.push(IrFunction {
            id,
            name: name.to_string(),
            params,
            ret_type: IrType::EnumPtr(out_eid),
            locals,
            blocks,
            effects: FnEffectFlags::empty(),
        });
        id
    }

    /// Synthesizes `__gob_host_Shell_open`: unpacks `CmdOptions`, calls `HostOp::ShellStreamSpawn`,
    /// and returns `Result[ShellStream, IoError]`.
    fn make_shell_open_host_op_fn(
        &mut self,
        name: &str,
        opts_sid: StructId,
        stream_sid: StructId,
        io_err_sid: StructId,
        error_kind_eid: EnumId,
    ) -> FuncId {
        let err_kind_ty = IrType::EnumScalar(error_kind_eid);
        let opt_str_eid = self.intern_option_enum(IrType::StringPtr);
        let opt_str_ty = IrType::EnumPtr(opt_str_eid);
        let pair_sid = self.intern_tuple_struct(&[IrType::StringPtr, IrType::StringPtr]);
        let raw_err_sid = self.intern_tuple_struct(&[err_kind_ty, IrType::StringPtr]);
        let spawn_eid = self.intern_result_enum(IrType::I64, IrType::StructPtr(raw_err_sid));
        let out_eid = self.intern_result_enum(IrType::StructPtr(stream_sid), IrType::StructPtr(io_err_sid));
        let empty_str_id = self.intern_string("");
        let id = self.alloc_extra_func_id();

        let opts_ty = IrType::StructPtr(opts_sid);
        let mut locals = vec![IrType::I32, IrType::StringPtr, IrType::VecPtr, opts_ty];
        let params = vec![
            (LocalId(0), IrType::I32, Ownership::Borrowed),
            (LocalId(1), IrType::StringPtr, Ownership::Owned),
            (LocalId(2), IrType::VecPtr, Ownership::Owned),
            (LocalId(3), opts_ty, Ownership::Owned),
        ];
        let mut alloc_local = |ty: IrType| {
            let lid = LocalId(locals.len() as u32);
            locals.push(ty);
            lid
        };

        let cwd_opt = alloc_local(opt_str_ty);
        let cwd_tag = alloc_local(IrType::I32);
        let some_i32 = alloc_local(IrType::I32);
        let cwd_is_some = alloc_local(IrType::Bool);
        let has_cwd = alloc_local(IrType::I32);
        let cwd_str = alloc_local(IrType::StringPtr);
        let env_pairs = alloc_local(IrType::VecPtr);
        let env_len = alloc_local(IrType::I64);
        let env_keys = alloc_local(IrType::VecPtr);
        let env_vals = alloc_local(IrType::VecPtr);
        let idx = alloc_local(IrType::I64);
        let one_i64 = alloc_local(IrType::I64);
        let cond = alloc_local(IrType::Bool);
        let pair = alloc_local(IrType::StructPtr(pair_sid));
        let k_str = alloc_local(IrType::StringPtr);
        let v_str = alloc_local(IrType::StringPtr);
        let env_remove = alloc_local(IrType::VecPtr);
        let stdin_opt = alloc_local(opt_str_ty);
        let stdin_tag = alloc_local(IrType::I32);
        let stdin_is_some = alloc_local(IrType::Bool);
        let has_stdin = alloc_local(IrType::I32);
        let stdin_str = alloc_local(IrType::StringPtr);
        let spawn_res = alloc_local(IrType::EnumPtr(spawn_eid));
        let spawn_tag = alloc_local(IrType::I32);
        let zero_i32 = alloc_local(IrType::I32);
        let spawn_ok = alloc_local(IrType::Bool);
        let handle = alloc_local(IrType::I64);
        let stream_val = alloc_local(IrType::StructPtr(stream_sid));
        let raw_err = alloc_local(IrType::StructPtr(raw_err_sid));
        let err_kind = alloc_local(err_kind_ty);
        let err_msg = alloc_local(IrType::StringPtr);
        let io_err = alloc_local(IrType::StructPtr(io_err_sid));
        let ret_val = alloc_local(IrType::EnumPtr(out_eid));

        let bb0 = BasicBlock {
            id: BlockId(0),
            insts: vec![
                IrInst::StructGet { dst: cwd_opt, base: LocalId(3), struct_id: opts_sid, field_idx: 0 },
                IrInst::EnumTag { dst: cwd_tag, enum_id: opt_str_eid, base: cwd_opt },
                IrInst::ConstI32 { dst: some_i32, val: OPTION_TAG_SOME as i32 },
                IrInst::BinOp { dst: cwd_is_some, op: IrBinOp::Eq, operand_ty: IrType::I32, lhs: cwd_tag, rhs: some_i32 },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch { cond: cwd_is_some, then_bb: BlockId(1), else_bb: BlockId(2) },
        };
        let bb1 = BasicBlock {
            id: BlockId(1),
            insts: vec![
                IrInst::ConstI32 { dst: has_cwd, val: 1 },
                IrInst::EnumPayloadGet { dst: cwd_str, base: cwd_opt, enum_id: opt_str_eid, tag: OPTION_TAG_SOME, field_idx: 0 },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(3) },
        };
        let bb2 = BasicBlock {
            id: BlockId(2),
            insts: vec![
                IrInst::ConstI32 { dst: has_cwd, val: 0 },
                IrInst::ConstStr { dst: cwd_str, str_id: empty_str_id },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(3) },
        };
        let bb3 = BasicBlock {
            id: BlockId(3),
            insts: vec![
                IrInst::StructGet { dst: env_pairs, base: LocalId(3), struct_id: opts_sid, field_idx: 1 },
                IrInst::VecLen { dst: env_len, vec: env_pairs },
                IrInst::VecNew { dst: env_keys, elem_ty: IrType::StringPtr },
                IrInst::VecNew { dst: env_vals, elem_ty: IrType::StringPtr },
                IrInst::ConstI64 { dst: idx, val: 0 },
                IrInst::ConstI64 { dst: one_i64, val: 1 },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(4) },
        };
        let bb4 = BasicBlock {
            id: BlockId(4),
            insts: vec![IrInst::BinOp { dst: cond, op: IrBinOp::Lt, operand_ty: IrType::I64, lhs: idx, rhs: env_len }],
            inst_locs: Vec::new(),
            term: Terminator::Branch { cond, then_bb: BlockId(5), else_bb: BlockId(6) },
        };
        let bb5 = BasicBlock {
            id: BlockId(5),
            insts: vec![
                IrInst::VecGetRaw { dst: pair, vec: env_pairs, index: idx, index_ty: IrType::I64, elem_ty: IrType::StructPtr(pair_sid) },
                IrInst::StructGet { dst: k_str, base: pair, struct_id: pair_sid, field_idx: 0 },
                IrInst::StructGet { dst: v_str, base: pair, struct_id: pair_sid, field_idx: 1 },
                IrInst::VecPush { dst: env_keys, vec: env_keys, val: k_str, elem_ty: IrType::StringPtr },
                IrInst::VecPush { dst: env_vals, vec: env_vals, val: v_str, elem_ty: IrType::StringPtr },
                IrInst::BinOp { dst: idx, op: IrBinOp::Add, operand_ty: IrType::I64, lhs: idx, rhs: one_i64 },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(4) },
        };
        let bb6 = BasicBlock {
            id: BlockId(6),
            insts: vec![
                IrInst::StructGet { dst: env_remove, base: LocalId(3), struct_id: opts_sid, field_idx: 2 },
                IrInst::StructGet { dst: stdin_opt, base: LocalId(3), struct_id: opts_sid, field_idx: 3 },
                IrInst::EnumTag { dst: stdin_tag, enum_id: opt_str_eid, base: stdin_opt },
                IrInst::BinOp { dst: stdin_is_some, op: IrBinOp::Eq, operand_ty: IrType::I32, lhs: stdin_tag, rhs: some_i32 },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch { cond: stdin_is_some, then_bb: BlockId(7), else_bb: BlockId(8) },
        };
        let bb7 = BasicBlock {
            id: BlockId(7),
            insts: vec![
                IrInst::ConstI32 { dst: has_stdin, val: 1 },
                IrInst::EnumPayloadGet { dst: stdin_str, base: stdin_opt, enum_id: opt_str_eid, tag: OPTION_TAG_SOME, field_idx: 0 },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(9) },
        };
        let bb8 = BasicBlock {
            id: BlockId(8),
            insts: vec![
                IrInst::ConstI32 { dst: has_stdin, val: 0 },
                IrInst::ConstStr { dst: stdin_str, str_id: empty_str_id },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(9) },
        };
        let bb9 = BasicBlock {
            id: BlockId(9),
            insts: vec![
                IrInst::HostCall {
                    dst: Some(spawn_res),
                    op: HostOp::ShellStreamSpawn,
                    args: vec![LocalId(1), LocalId(2), has_cwd, cwd_str, env_keys, env_vals, env_remove, has_stdin, stdin_str],
                    aux_enum_id: Some(spawn_eid),
                    aux_struct_id: Some(raw_err_sid),
                },
                IrInst::EnumTag { dst: spawn_tag, enum_id: spawn_eid, base: spawn_res },
                IrInst::ConstI32 { dst: zero_i32, val: RESULT_TAG_OK as i32 },
                IrInst::BinOp { dst: spawn_ok, op: IrBinOp::Eq, operand_ty: IrType::I32, lhs: spawn_tag, rhs: zero_i32 },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch { cond: spawn_ok, then_bb: BlockId(10), else_bb: BlockId(11) },
        };
        let bb10 = BasicBlock {
            id: BlockId(10),
            insts: vec![
                IrInst::EnumPayloadGet { dst: handle, base: spawn_res, enum_id: spawn_eid, tag: RESULT_TAG_OK, field_idx: 0 },
                IrInst::StructNew { dst: stream_val, struct_id: stream_sid, fields: vec![handle] },
                IrInst::EnumNew { dst: ret_val, enum_id: out_eid, tag: RESULT_TAG_OK, payloads: vec![stream_val] },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return { value: Some(ret_val) },
        };
        let bb11 = BasicBlock {
            id: BlockId(11),
            insts: vec![
                IrInst::EnumPayloadGet { dst: raw_err, base: spawn_res, enum_id: spawn_eid, tag: RESULT_TAG_ERR, field_idx: 0 },
                IrInst::StructGet { dst: err_kind, base: raw_err, struct_id: raw_err_sid, field_idx: 0 },
                IrInst::StructGet { dst: err_msg, base: raw_err, struct_id: raw_err_sid, field_idx: 1 },
                IrInst::StructNew { dst: io_err, struct_id: io_err_sid, fields: vec![err_kind, err_msg] },
                IrInst::EnumNew { dst: ret_val, enum_id: out_eid, tag: RESULT_TAG_ERR, payloads: vec![io_err] },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return { value: Some(ret_val) },
        };

        self.extra_functions.push(IrFunction {
            id,
            name: name.to_string(),
            params,
            ret_type: IrType::EnumPtr(out_eid),
            locals,
            blocks: vec![bb0, bb1, bb2, bb3, bb4, bb5, bb6, bb7, bb8, bb9, bb10, bb11],
            effects: FnEffectFlags::empty(),
        });
        id
    }

    /// Synthesizes `__gob_host_Shell_poll`: calls `HostOp::ShellStreamPoll` and constructs
    /// `ShellEvent::{Stdout(Vec[u8]), Stderr(Vec[u8]), Eof(Option[i32]), Err(IoError)}`.
    fn make_shell_poll_host_op_fn(
        &mut self,
        name: &str,
        stream_sid: StructId,
        event_eid: EnumId,
        io_err_sid: StructId,
        error_kind_eid: EnumId,
    ) -> FuncId {
        let err_kind_ty = IrType::EnumScalar(error_kind_eid);
        let opt_i32_eid = self.intern_option_enum(IrType::I32);
        let opt_i32_ty = IrType::EnumPtr(opt_i32_eid);
        let poll_sid = self.intern_tuple_struct(&[
            IrType::I32,       // 0: tag (0=stdout, 1=stderr, 2=eof, 3=err)
            IrType::VecPtr,    // 1: chunk Vec[u8] (elem_size=1) or null
            IrType::I32,       // 2: has_code
            IrType::I32,       // 3: code
            err_kind_ty,       // 4: err_kind
            IrType::StringPtr, // 5: err_msg or null
        ]);
        let id = self.alloc_extra_func_id();
        let stream_ty = IrType::StructPtr(stream_sid);
        let event_ty = IrType::EnumPtr(event_eid);
        let mut locals = vec![IrType::I32, stream_ty];
        let params = vec![
            (LocalId(0), IrType::I32, Ownership::Borrowed),
            (LocalId(1), stream_ty, Ownership::Owned),
        ];
        let mut alloc_local = |ty: IrType| {
            let lid = LocalId(locals.len() as u32);
            locals.push(ty);
            lid
        };
        let handle = alloc_local(IrType::I64);
        let poll_res = alloc_local(IrType::StructPtr(poll_sid));
        let poll_tag = alloc_local(IrType::I32);
        let zero_i32 = alloc_local(IrType::I32);
        let one_i32 = alloc_local(IrType::I32);
        let two_i32 = alloc_local(IrType::I32);
        let is_stdout = alloc_local(IrType::Bool);
        let is_stderr = alloc_local(IrType::Bool);
        let is_eof = alloc_local(IrType::Bool);
        let vec_chunk = alloc_local(IrType::VecPtr);
        let has_code = alloc_local(IrType::I32);
        let has_code_b = alloc_local(IrType::Bool);
        let code_val = alloc_local(IrType::I32);
        let opt_code = alloc_local(opt_i32_ty);
        let err_kind = alloc_local(err_kind_ty);
        let err_msg = alloc_local(IrType::StringPtr);
        let io_err = alloc_local(IrType::StructPtr(io_err_sid));
        let ret_val = alloc_local(event_ty);

        let bb0 = BasicBlock {
            id: BlockId(0),
            insts: vec![
                IrInst::StructGet { dst: handle, base: LocalId(1), struct_id: stream_sid, field_idx: 0 },
                IrInst::HostCall {
                    dst: Some(poll_res),
                    op: HostOp::ShellStreamPoll,
                    args: vec![handle],
                    aux_enum_id: None,
                    aux_struct_id: Some(poll_sid),
                },
                IrInst::StructGet { dst: poll_tag, base: poll_res, struct_id: poll_sid, field_idx: 0 },
                IrInst::ConstI32 { dst: zero_i32, val: 0 },
                IrInst::ConstI32 { dst: one_i32, val: 1 },
                IrInst::ConstI32 { dst: two_i32, val: 2 },
                IrInst::BinOp { dst: is_stdout, op: IrBinOp::Eq, operand_ty: IrType::I32, lhs: poll_tag, rhs: zero_i32 },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch { cond: is_stdout, then_bb: BlockId(1), else_bb: BlockId(2) },
        };
        let bb1 = BasicBlock {
            id: BlockId(1),
            insts: vec![
                IrInst::StructGet { dst: vec_chunk, base: poll_res, struct_id: poll_sid, field_idx: 1 },
                IrInst::EnumNew { dst: ret_val, enum_id: event_eid, tag: 0, payloads: vec![vec_chunk] },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return { value: Some(ret_val) },
        };
        let bb2 = BasicBlock {
            id: BlockId(2),
            insts: vec![IrInst::BinOp { dst: is_stderr, op: IrBinOp::Eq, operand_ty: IrType::I32, lhs: poll_tag, rhs: one_i32 }],
            inst_locs: Vec::new(),
            term: Terminator::Branch { cond: is_stderr, then_bb: BlockId(3), else_bb: BlockId(4) },
        };
        let bb3 = BasicBlock {
            id: BlockId(3),
            insts: vec![
                IrInst::StructGet { dst: vec_chunk, base: poll_res, struct_id: poll_sid, field_idx: 1 },
                IrInst::EnumNew { dst: ret_val, enum_id: event_eid, tag: 1, payloads: vec![vec_chunk] },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return { value: Some(ret_val) },
        };
        let bb4 = BasicBlock {
            id: BlockId(4),
            insts: vec![IrInst::BinOp { dst: is_eof, op: IrBinOp::Eq, operand_ty: IrType::I32, lhs: poll_tag, rhs: two_i32 }],
            inst_locs: Vec::new(),
            term: Terminator::Branch { cond: is_eof, then_bb: BlockId(5), else_bb: BlockId(8) },
        };
        let bb5 = BasicBlock {
            id: BlockId(5),
            insts: vec![
                IrInst::StructGet { dst: has_code, base: poll_res, struct_id: poll_sid, field_idx: 2 },
                IrInst::BinOp { dst: has_code_b, op: IrBinOp::Ne, operand_ty: IrType::I32, lhs: has_code, rhs: zero_i32 },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch { cond: has_code_b, then_bb: BlockId(6), else_bb: BlockId(7) },
        };
        let bb6 = BasicBlock {
            id: BlockId(6),
            insts: vec![
                IrInst::StructGet { dst: code_val, base: poll_res, struct_id: poll_sid, field_idx: 3 },
                IrInst::EnumNew { dst: opt_code, enum_id: opt_i32_eid, tag: OPTION_TAG_SOME, payloads: vec![code_val] },
                IrInst::EnumNew { dst: ret_val, enum_id: event_eid, tag: 2, payloads: vec![opt_code] },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return { value: Some(ret_val) },
        };
        let bb7 = BasicBlock {
            id: BlockId(7),
            insts: vec![
                IrInst::EnumNew { dst: opt_code, enum_id: opt_i32_eid, tag: OPTION_TAG_NONE, payloads: vec![] },
                IrInst::EnumNew { dst: ret_val, enum_id: event_eid, tag: 2, payloads: vec![opt_code] },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return { value: Some(ret_val) },
        };
        let bb8 = BasicBlock {
            id: BlockId(8),
            insts: vec![
                IrInst::StructGet { dst: err_kind, base: poll_res, struct_id: poll_sid, field_idx: 4 },
                IrInst::StructGet { dst: err_msg, base: poll_res, struct_id: poll_sid, field_idx: 5 },
                IrInst::StructNew { dst: io_err, struct_id: io_err_sid, fields: vec![err_kind, err_msg] },
                IrInst::EnumNew { dst: ret_val, enum_id: event_eid, tag: 3, payloads: vec![io_err] },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return { value: Some(ret_val) },
        };

        self.extra_functions.push(IrFunction {
            id,
            name: name.to_string(),
            params,
            ret_type: event_ty,
            locals,
            blocks: vec![bb0, bb1, bb2, bb3, bb4, bb5, bb6, bb7, bb8],
            effects: FnEffectFlags::empty(),
        });
        id
    }

    /// Synthesizes `__gob_host_Shell_stop`: extracts `stream.id` and calls `HostOp::ShellStreamStop`.
    fn make_shell_stop_host_op_fn(&mut self, name: &str, stream_sid: StructId) -> FuncId {
        let id = self.alloc_extra_func_id();
        let stream_ty = IrType::StructPtr(stream_sid);
        let locals = vec![IrType::I32, stream_ty, IrType::I64];
        let params = vec![
            (LocalId(0), IrType::I32, Ownership::Borrowed),
            (LocalId(1), stream_ty, Ownership::Owned),
        ];
        let bb0 = BasicBlock {
            id: BlockId(0),
            insts: vec![
                IrInst::StructGet { dst: LocalId(2), base: LocalId(1), struct_id: stream_sid, field_idx: 0 },
                IrInst::HostCall {
                    dst: None,
                    op: HostOp::ShellStreamStop,
                    args: vec![LocalId(2)],
                    aux_enum_id: None,
                    aux_struct_id: None,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return { value: None },
        };
        self.extra_functions.push(IrFunction {
            id,
            name: name.to_string(),
            params,
            ret_type: IrType::Unit,
            locals,
            blocks: vec![bb0],
            effects: FnEffectFlags::empty(),
        });
        id
    }


    #[allow(clippy::too_many_arguments)]
    fn append_shell_result_blocks(
        &mut self,
        blocks: &mut Vec<BasicBlock>,
        locals: &mut Vec<IrType>,
        raw_res: LocalId,
        raw_eid: EnumId,
        raw_ok_sid: StructId,
        raw_err_sid: StructId,
        out_eid: EnumId,
        co_sid: StructId,
        io_err_sid: StructId,
        err_kind_ty: IrType,
    ) {
        let opt_i32_eid = self.intern_option_enum(IrType::I32);
        let opt_i32_ty = IrType::EnumPtr(opt_i32_eid);
        let base_bb = blocks.len() as u32;
        let mut alloc_local = |ty: IrType| {
            let lid = LocalId(locals.len() as u32);
            locals.push(ty);
            lid
        };

        let tag = alloc_local(IrType::I32);
        let zero = alloc_local(IrType::I32);
        let is_ok = alloc_local(IrType::Bool);
        let raw_ok = alloc_local(IrType::StructPtr(raw_ok_sid));
        let has_code = alloc_local(IrType::I32);
        let has_code_b = alloc_local(IrType::Bool);
        let code_val = alloc_local(IrType::I32);
        let stdout_s = alloc_local(IrType::StringPtr);
        let stderr_s = alloc_local(IrType::StringPtr);
        let opt_code = alloc_local(opt_i32_ty);
        let co_obj = alloc_local(IrType::StructPtr(co_sid));
        let raw_err = alloc_local(IrType::StructPtr(raw_err_sid));
        let err_kind = alloc_local(err_kind_ty);
        let err_str = alloc_local(IrType::StringPtr);
        let io_err = alloc_local(IrType::StructPtr(io_err_sid));
        let out_res = alloc_local(IrType::EnumPtr(out_eid));

        let bb_disp = base_bb;
        let bb_ok = base_bb + 1;
        let bb_some = base_bb + 2;
        let bb_none = base_bb + 3;
        let bb_build = base_bb + 4;
        let bb_err = base_bb + 5;

        blocks.push(BasicBlock {
            id: BlockId(bb_disp),
            insts: vec![
                IrInst::EnumTag {
                    dst: tag,
                    enum_id: raw_eid,
                    base: raw_res,
                },
                IrInst::ConstI32 {
                    dst: zero,
                    val: RESULT_TAG_OK as i32,
                },
                IrInst::BinOp {
                    dst: is_ok,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: zero,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch {
                cond: is_ok,
                then_bb: BlockId(bb_ok),
                else_bb: BlockId(bb_err),
            },
        });
        blocks.push(BasicBlock {
            id: BlockId(bb_ok),
            insts: vec![
                IrInst::EnumPayloadGet {
                    dst: raw_ok,
                    base: raw_res,
                    enum_id: raw_eid,
                    tag: RESULT_TAG_OK,
                    field_idx: 0,
                },
                IrInst::StructGet {
                    dst: has_code,
                    base: raw_ok,
                    struct_id: raw_ok_sid,
                    field_idx: 0,
                },
                IrInst::StructGet {
                    dst: code_val,
                    base: raw_ok,
                    struct_id: raw_ok_sid,
                    field_idx: 1,
                },
                IrInst::StructGet {
                    dst: stdout_s,
                    base: raw_ok,
                    struct_id: raw_ok_sid,
                    field_idx: 2,
                },
                IrInst::StructGet {
                    dst: stderr_s,
                    base: raw_ok,
                    struct_id: raw_ok_sid,
                    field_idx: 3,
                },
                IrInst::BinOp {
                    dst: has_code_b,
                    op: IrBinOp::Ne,
                    operand_ty: IrType::I32,
                    lhs: has_code,
                    rhs: zero,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch {
                cond: has_code_b,
                then_bb: BlockId(bb_some),
                else_bb: BlockId(bb_none),
            },
        });
        blocks.push(BasicBlock {
            id: BlockId(bb_some),
            insts: vec![IrInst::EnumNew {
                dst: opt_code,
                enum_id: opt_i32_eid,
                tag: OPTION_TAG_SOME,
                payloads: vec![code_val],
            }],
            inst_locs: Vec::new(),
            term: Terminator::Jump {
                target: BlockId(bb_build),
            },
        });
        blocks.push(BasicBlock {
            id: BlockId(bb_none),
            insts: vec![IrInst::EnumNew {
                dst: opt_code,
                enum_id: opt_i32_eid,
                tag: OPTION_TAG_NONE,
                payloads: Vec::new(),
            }],
            inst_locs: Vec::new(),
            term: Terminator::Jump {
                target: BlockId(bb_build),
            },
        });
        blocks.push(BasicBlock {
            id: BlockId(bb_build),
            insts: vec![
                IrInst::StructNew {
                    dst: co_obj,
                    struct_id: co_sid,
                    fields: vec![opt_code, stdout_s, stderr_s],
                },
                IrInst::EnumNew {
                    dst: out_res,
                    enum_id: out_eid,
                    tag: RESULT_TAG_OK,
                    payloads: vec![co_obj],
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return {
                value: Some(out_res),
            },
        });
        blocks.push(BasicBlock {
            id: BlockId(bb_err),
            insts: vec![
                IrInst::EnumPayloadGet {
                    dst: raw_err,
                    base: raw_res,
                    enum_id: raw_eid,
                    tag: RESULT_TAG_ERR,
                    field_idx: 0,
                },
                IrInst::StructGet {
                    dst: err_kind,
                    base: raw_err,
                    struct_id: raw_err_sid,
                    field_idx: 0,
                },
                IrInst::StructGet {
                    dst: err_str,
                    base: raw_err,
                    struct_id: raw_err_sid,
                    field_idx: 1,
                },
                IrInst::StructNew {
                    dst: io_err,
                    struct_id: io_err_sid,
                    fields: vec![err_kind, err_str],
                },
                IrInst::EnumNew {
                    dst: out_res,
                    enum_id: out_eid,
                    tag: RESULT_TAG_ERR,
                    payloads: vec![io_err],
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return {
                value: Some(out_res),
            },
        });
    }

    /// Synthesizes a host `Fs` operation wrapper that calls the raw `Result[Ok, String]` host op
    /// and wraps `Err((kind, msg))` into `IoError(kind, msg)` so backends/runtimes never couple to `IoError` layout.
    fn make_fs_result_host_op_fn(
        &mut self,
        name: &str,
        arg_tys: &[IrType],
        ok_ty: IrType,
        op: HostOp,
        io_err_sid: StructId,
        error_kind_eid: EnumId,
    ) -> FuncId {
        let err_kind_ty = IrType::EnumScalar(error_kind_eid);
        let raw_err_sid = self.intern_tuple_struct(&[err_kind_ty, IrType::StringPtr]);
        let raw_eid = self.intern_result_enum(ok_ty, IrType::StructPtr(raw_err_sid));
        let out_eid = self.intern_result_enum(ok_ty, IrType::StructPtr(io_err_sid));
        let id = self.alloc_extra_func_id();

        let mut locals = vec![IrType::I32]; // local 0 = ignored env_ptr
        let mut params = vec![(LocalId(0), IrType::I32, Ownership::Borrowed)];
        let mut param_lids = Vec::with_capacity(arg_tys.len());
        for &aty in arg_tys {
            let lid = LocalId(locals.len() as u32);
            locals.push(aty);
            params.push((lid, aty, Ownership::Owned));
            param_lids.push((lid, aty));
        }
        let mut alloc_local = |ty: IrType| {
            let lid = LocalId(locals.len() as u32);
            locals.push(ty);
            lid
        };

        let mut bb0_insts = Vec::new();
        let mut call_args = Vec::with_capacity(arg_tys.len());
        for (lid, aty) in param_lids {
            if let Some(path_sid) = self.path_sid
                && aty == IrType::StructPtr(path_sid)
            {
                let raw_str = alloc_local(IrType::StringPtr);
                bb0_insts.push(IrInst::StructGet {
                    dst: raw_str,
                    base: lid,
                    struct_id: path_sid,
                    field_idx: 0,
                });
                call_args.push(raw_str);
            } else {
                call_args.push(lid);
            }
        }

        let raw_res = alloc_local(IrType::EnumPtr(raw_eid));
        let tag = alloc_local(IrType::I32);
        let zero = alloc_local(IrType::I32);
        let is_ok = alloc_local(IrType::Bool);
        let out_res = alloc_local(IrType::EnumPtr(out_eid));
        let raw_err = alloc_local(IrType::StructPtr(raw_err_sid));
        let err_kind = alloc_local(err_kind_ty);
        let err_str = alloc_local(IrType::StringPtr);
        let io_err = alloc_local(IrType::StructPtr(io_err_sid));

        bb0_insts.extend([
            IrInst::HostCall {
                dst: Some(raw_res),
                op,
                args: call_args,
                aux_enum_id: Some(raw_eid),
                aux_struct_id: None,
            },
            IrInst::EnumTag {
                dst: tag,
                enum_id: raw_eid,
                base: raw_res,
            },
            IrInst::ConstI32 {
                dst: zero,
                val: RESULT_TAG_OK as i32,
            },
            IrInst::BinOp {
                dst: is_ok,
                op: IrBinOp::Eq,
                operand_ty: IrType::I32,
                lhs: tag,
                rhs: zero,
            },
        ]);
        let bb0 = BasicBlock {
            id: BlockId(0),
            insts: bb0_insts,
            inst_locs: Vec::new(),
            term: Terminator::Branch {
                cond: is_ok,
                then_bb: BlockId(1),
                else_bb: BlockId(2),
            },
        };

        let mut bb1_insts = Vec::new();
        if ok_ty == IrType::Unit {
            bb1_insts.push(IrInst::EnumNew {
                dst: out_res,
                enum_id: out_eid,
                tag: RESULT_TAG_OK,
                payloads: Vec::new(),
            });
        } else {
            let ok_val = alloc_local(ok_ty);
            bb1_insts.push(IrInst::EnumPayloadGet {
                dst: ok_val,
                base: raw_res,
                enum_id: raw_eid,
                tag: RESULT_TAG_OK,
                field_idx: 0,
            });
            bb1_insts.push(IrInst::EnumNew {
                dst: out_res,
                enum_id: out_eid,
                tag: RESULT_TAG_OK,
                payloads: vec![ok_val],
            });
        }
        let bb1 = BasicBlock {
            id: BlockId(1),
            insts: bb1_insts,
            inst_locs: Vec::new(),
            term: Terminator::Return {
                value: Some(out_res),
            },
        };

        let bb2 = BasicBlock {
            id: BlockId(2),
            insts: vec![
                IrInst::EnumPayloadGet {
                    dst: raw_err,
                    base: raw_res,
                    enum_id: raw_eid,
                    tag: RESULT_TAG_ERR,
                    field_idx: 0,
                },
                IrInst::StructGet {
                    dst: err_kind,
                    base: raw_err,
                    struct_id: raw_err_sid,
                    field_idx: 0,
                },
                IrInst::StructGet {
                    dst: err_str,
                    base: raw_err,
                    struct_id: raw_err_sid,
                    field_idx: 1,
                },
                IrInst::StructNew {
                    dst: io_err,
                    struct_id: io_err_sid,
                    fields: vec![err_kind, err_str],
                },
                IrInst::EnumNew {
                    dst: out_res,
                    enum_id: out_eid,
                    tag: RESULT_TAG_ERR,
                    payloads: vec![io_err],
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return {
                value: Some(out_res),
            },
        };

        self.extra_functions.push(IrFunction {
            id,
            name: name.to_string(),
            params,
            ret_type: IrType::EnumPtr(out_eid),
            locals,
            blocks: vec![bb0, bb1, bb2],
            effects: FnEffectFlags::empty(),
        });
        id
    }

    /// Synthesizes `__gob_host_Fs_read_dir`: calls raw `HostOp::FsReadDir` returning `Result[Vec[String], (ErrorKind, String)]`
    /// (where `Ok` stores flat triples `[path0, file_name0, ftype0, ...]`), builds `Vec[DirEntry]`,
    /// and wraps `Err((kind, msg))` into `IoError(kind, msg)`.
    fn make_fs_read_dir_host_op_fn(
        &mut self,
        name: &str,
        io_err_sid: StructId,
        dir_ent_sid: StructId,
        error_kind_eid: EnumId,
        file_type_eid: EnumId,
    ) -> FuncId {
        let err_kind_ty = IrType::EnumScalar(error_kind_eid);
        let ft_ty = IrType::EnumScalar(file_type_eid);
        let raw_err_sid = self.intern_tuple_struct(&[err_kind_ty, IrType::StringPtr]);
        let raw_eid = self.intern_result_enum(IrType::VecPtr, IrType::StructPtr(raw_err_sid));
        let out_eid = self.intern_result_enum(IrType::VecPtr, IrType::StructPtr(io_err_sid));
        let entry_ty = IrType::StructPtr(dir_ent_sid);
        let id = self.alloc_extra_func_id();

        let path_sid = self
            .path_sid
            .expect("Path struct must exist when Fs effect is used");
        let path_ty = IrType::StructPtr(path_sid);
        let mut locals = vec![IrType::I32, path_ty];
        let params = vec![
            (LocalId(0), IrType::I32, Ownership::Borrowed),
            (LocalId(1), path_ty, Ownership::Owned),
        ];
        let mut alloc_local = |ty: IrType| {
            let lid = LocalId(locals.len() as u32);
            locals.push(ty);
            lid
        };

        let raw_path = alloc_local(IrType::StringPtr);
        let raw_res = alloc_local(IrType::EnumPtr(raw_eid));
        let tag = alloc_local(IrType::I32);
        let zero = alloc_local(IrType::I32);
        let is_ok = alloc_local(IrType::Bool);
        let flat_vec = alloc_local(IrType::VecPtr);
        let flat_len = alloc_local(IrType::I64);
        let out_vec = alloc_local(IrType::VecPtr);
        let idx = alloc_local(IrType::I64);
        let zero_i64 = alloc_local(IrType::I64);
        let one = alloc_local(IrType::I64);
        let two = alloc_local(IrType::I64);
        let three = alloc_local(IrType::I64);
        let next_i = alloc_local(IrType::I64);
        let next_i2 = alloc_local(IrType::I64);
        let cond = alloc_local(IrType::Bool);
        let p_str = alloc_local(IrType::StringPtr);
        let f_str = alloc_local(IrType::StringPtr);
        let ft_str = alloc_local(IrType::StringPtr);
        let ft_byte = alloc_local(IrType::U8);
        let c_f = alloc_local(IrType::U8);
        let c_d = alloc_local(IrType::U8);
        let c_l = alloc_local(IrType::U8);
        let is_f = alloc_local(IrType::Bool);
        let is_d = alloc_local(IrType::Bool);
        let is_l = alloc_local(IrType::Bool);
        let ft_val = alloc_local(ft_ty);
        let entry = alloc_local(entry_ty);
        let out_res = alloc_local(IrType::EnumPtr(out_eid));
        let raw_err = alloc_local(IrType::StructPtr(raw_err_sid));
        let err_kind = alloc_local(err_kind_ty);
        let err_str = alloc_local(IrType::StringPtr);
        let io_err = alloc_local(IrType::StructPtr(io_err_sid));

        let bb0 = BasicBlock {
            id: BlockId(0),
            insts: vec![
                IrInst::StructGet {
                    dst: raw_path,
                    base: LocalId(1),
                    struct_id: path_sid,
                    field_idx: 0,
                },
                IrInst::HostCall {
                    dst: Some(raw_res),
                    op: HostOp::FsReadDir,
                    args: vec![raw_path],
                    aux_enum_id: Some(raw_eid),
                    aux_struct_id: None,
                },
                IrInst::EnumTag {
                    dst: tag,
                    enum_id: raw_eid,
                    base: raw_res,
                },
                IrInst::ConstI32 {
                    dst: zero,
                    val: RESULT_TAG_OK as i32,
                },
                IrInst::BinOp {
                    dst: is_ok,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: zero,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch {
                cond: is_ok,
                then_bb: BlockId(1),
                else_bb: BlockId(5),
            },
        };

        let bb1 = BasicBlock {
            id: BlockId(1),
            insts: vec![
                IrInst::EnumPayloadGet {
                    dst: flat_vec,
                    base: raw_res,
                    enum_id: raw_eid,
                    tag: RESULT_TAG_OK,
                    field_idx: 0,
                },
                IrInst::VecLen {
                    dst: flat_len,
                    vec: flat_vec,
                },
                IrInst::VecNew {
                    dst: out_vec,
                    elem_ty: entry_ty,
                },
                IrInst::ConstI64 { dst: idx, val: 0 },
                IrInst::ConstI64 {
                    dst: zero_i64,
                    val: 0,
                },
                IrInst::ConstI64 { dst: one, val: 1 },
                IrInst::ConstI64 { dst: two, val: 2 },
                IrInst::ConstI64 { dst: three, val: 3 },
                IrInst::ConstU8 {
                    dst: c_f,
                    val: b'f',
                },
                IrInst::ConstU8 {
                    dst: c_d,
                    val: b'd',
                },
                IrInst::ConstU8 {
                    dst: c_l,
                    val: b'l',
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(2) },
        };

        let bb2 = BasicBlock {
            id: BlockId(2),
            insts: vec![
                IrInst::BinOp {
                    dst: next_i2,
                    op: IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: idx,
                    rhs: two,
                },
                IrInst::BinOp {
                    dst: cond,
                    op: IrBinOp::Lt,
                    operand_ty: IrType::I64,
                    lhs: next_i2,
                    rhs: flat_len,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch {
                cond,
                then_bb: BlockId(3),
                else_bb: BlockId(4),
            },
        };

        // Extract (path, file_name, ftype) and decode first byte of ftype ("f"=0, "d"=1, "l"=2, other=3).
        let bb3 = BasicBlock {
            id: BlockId(3),
            insts: vec![
                IrInst::BinOp {
                    dst: next_i,
                    op: IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: idx,
                    rhs: one,
                },
                IrInst::VecGetRaw {
                    dst: p_str,
                    vec: flat_vec,
                    index: idx,
                    index_ty: IrType::I64,
                    elem_ty: IrType::StringPtr,
                },
                IrInst::VecGetRaw {
                    dst: f_str,
                    vec: flat_vec,
                    index: next_i,
                    index_ty: IrType::I64,
                    elem_ty: IrType::StringPtr,
                },
                IrInst::VecGetRaw {
                    dst: ft_str,
                    vec: flat_vec,
                    index: next_i2,
                    index_ty: IrType::I64,
                    elem_ty: IrType::StringPtr,
                },
                IrInst::StringByteAt {
                    dst: ft_byte,
                    s: ft_str,
                    index: zero_i64,
                },
                IrInst::ConstI32 {
                    dst: ft_val,
                    val: 3,
                },
                IrInst::BinOp {
                    dst: is_f,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::U8,
                    lhs: ft_byte,
                    rhs: c_f,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch {
                cond: is_f,
                then_bb: BlockId(6),
                else_bb: BlockId(7),
            },
        };

        let bb4 = BasicBlock {
            id: BlockId(4),
            insts: vec![IrInst::EnumNew {
                dst: out_res,
                enum_id: out_eid,
                tag: RESULT_TAG_OK,
                payloads: vec![out_vec],
            }],
            inst_locs: Vec::new(),
            term: Terminator::Return {
                value: Some(out_res),
            },
        };

        let bb5 = BasicBlock {
            id: BlockId(5),
            insts: vec![
                IrInst::EnumPayloadGet {
                    dst: raw_err,
                    base: raw_res,
                    enum_id: raw_eid,
                    tag: RESULT_TAG_ERR,
                    field_idx: 0,
                },
                IrInst::StructGet {
                    dst: err_kind,
                    base: raw_err,
                    struct_id: raw_err_sid,
                    field_idx: 0,
                },
                IrInst::StructGet {
                    dst: err_str,
                    base: raw_err,
                    struct_id: raw_err_sid,
                    field_idx: 1,
                },
                IrInst::StructNew {
                    dst: io_err,
                    struct_id: io_err_sid,
                    fields: vec![err_kind, err_str],
                },
                IrInst::EnumNew {
                    dst: out_res,
                    enum_id: out_eid,
                    tag: RESULT_TAG_ERR,
                    payloads: vec![io_err],
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return {
                value: Some(out_res),
            },
        };

        let bb6 = BasicBlock {
            id: BlockId(6),
            insts: vec![IrInst::ConstI32 {
                dst: ft_val,
                val: 0,
            }],
            inst_locs: Vec::new(),
            term: Terminator::Jump {
                target: BlockId(10),
            },
        };
        let bb7 = BasicBlock {
            id: BlockId(7),
            insts: vec![IrInst::BinOp {
                dst: is_d,
                op: IrBinOp::Eq,
                operand_ty: IrType::U8,
                lhs: ft_byte,
                rhs: c_d,
            }],
            inst_locs: Vec::new(),
            term: Terminator::Branch {
                cond: is_d,
                then_bb: BlockId(8),
                else_bb: BlockId(9),
            },
        };
        let bb8 = BasicBlock {
            id: BlockId(8),
            insts: vec![IrInst::ConstI32 {
                dst: ft_val,
                val: 1,
            }],
            inst_locs: Vec::new(),
            term: Terminator::Jump {
                target: BlockId(10),
            },
        };
        let bb9 = BasicBlock {
            id: BlockId(9),
            insts: vec![IrInst::BinOp {
                dst: is_l,
                op: IrBinOp::Eq,
                operand_ty: IrType::U8,
                lhs: ft_byte,
                rhs: c_l,
            }],
            inst_locs: Vec::new(),
            term: Terminator::Branch {
                cond: is_l,
                then_bb: BlockId(11),
                else_bb: BlockId(10),
            },
        };
        let bb11 = BasicBlock {
            id: BlockId(11),
            insts: vec![IrInst::ConstI32 {
                dst: ft_val,
                val: 2,
            }],
            inst_locs: Vec::new(),
            term: Terminator::Jump {
                target: BlockId(10),
            },
        };
        let bb10 = BasicBlock {
            id: BlockId(10),
            insts: vec![
                IrInst::StructNew {
                    dst: entry,
                    struct_id: dir_ent_sid,
                    fields: vec![p_str, f_str, ft_val],
                },
                IrInst::VecPush {
                    dst: out_vec,
                    vec: out_vec,
                    val: entry,
                    elem_ty: entry_ty,
                },
                IrInst::BinOp {
                    dst: idx,
                    op: IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: idx,
                    rhs: three,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(2) },
        };

        self.extra_functions.push(IrFunction {
            id,
            name: name.to_string(),
            params,
            ret_type: IrType::EnumPtr(out_eid),
            locals,
            blocks: vec![bb0, bb1, bb2, bb3, bb4, bb5, bb6, bb7, bb8, bb9, bb10, bb11],
            effects: FnEffectFlags::empty(),
        });
        id
    }

    /// Synthesizes `__gob_host_Fs_metadata`: calls raw `HostOp::FsMetadata` returning
    /// `Result[(FileType, i32, u64, i64), (ErrorKind, String)]`, builds `Metadata` with
    /// `Option[i64]` `modified_ms`, and wraps `Err((kind, msg))` into `IoError(kind, msg)`.
    fn make_fs_metadata_host_op_fn(
        &mut self,
        name: &str,
        meta_sid: StructId,
        io_err_sid: StructId,
        error_kind_eid: EnumId,
        file_type_eid: EnumId,
    ) -> FuncId {
        let err_kind_ty = IrType::EnumScalar(error_kind_eid);
        let ft_ty = IrType::EnumScalar(file_type_eid);
        let opt_i64_eid = self.intern_option_enum(IrType::I64);
        let opt_i64_ty = IrType::EnumPtr(opt_i64_eid);
        let raw_ok_sid = self.intern_tuple_struct(&[ft_ty, IrType::I32, IrType::U64, IrType::I64]);
        let raw_err_sid = self.intern_tuple_struct(&[err_kind_ty, IrType::StringPtr]);
        let raw_eid = self.intern_result_enum(
            IrType::StructPtr(raw_ok_sid),
            IrType::StructPtr(raw_err_sid),
        );
        let out_eid =
            self.intern_result_enum(IrType::StructPtr(meta_sid), IrType::StructPtr(io_err_sid));
        let id = self.alloc_extra_func_id();

        let path_sid = self
            .path_sid
            .expect("Path struct must exist when Fs effect is used");
        let path_ty = IrType::StructPtr(path_sid);
        let mut locals = vec![IrType::I32, path_ty];
        let params = vec![
            (LocalId(0), IrType::I32, Ownership::Borrowed),
            (LocalId(1), path_ty, Ownership::Owned),
        ];
        let mut alloc_local = |ty: IrType| {
            let lid = LocalId(locals.len() as u32);
            locals.push(ty);
            lid
        };

        let raw_path = alloc_local(IrType::StringPtr);
        let raw_res = alloc_local(IrType::EnumPtr(raw_eid));
        let tag = alloc_local(IrType::I32);
        let zero = alloc_local(IrType::I32);
        let is_ok = alloc_local(IrType::Bool);
        let raw_ok = alloc_local(IrType::StructPtr(raw_ok_sid));
        let ft_val = alloc_local(ft_ty);
        let has_mtime = alloc_local(IrType::I32);
        let has_mtime_b = alloc_local(IrType::Bool);
        let len_val = alloc_local(IrType::U64);
        let mtime_val = alloc_local(IrType::I64);
        let opt_mtime = alloc_local(opt_i64_ty);
        let meta = alloc_local(IrType::StructPtr(meta_sid));
        let out_res = alloc_local(IrType::EnumPtr(out_eid));
        let raw_err = alloc_local(IrType::StructPtr(raw_err_sid));
        let err_kind = alloc_local(err_kind_ty);
        let err_str = alloc_local(IrType::StringPtr);
        let io_err = alloc_local(IrType::StructPtr(io_err_sid));

        let bb0 = BasicBlock {
            id: BlockId(0),
            insts: vec![
                IrInst::StructGet {
                    dst: raw_path,
                    base: LocalId(1),
                    struct_id: path_sid,
                    field_idx: 0,
                },
                IrInst::HostCall {
                    dst: Some(raw_res),
                    op: HostOp::FsMetadata,
                    args: vec![raw_path],
                    aux_enum_id: Some(raw_eid),
                    aux_struct_id: None,
                },
                IrInst::EnumTag {
                    dst: tag,
                    enum_id: raw_eid,
                    base: raw_res,
                },
                IrInst::ConstI32 {
                    dst: zero,
                    val: RESULT_TAG_OK as i32,
                },
                IrInst::BinOp {
                    dst: is_ok,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: zero,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch {
                cond: is_ok,
                then_bb: BlockId(1),
                else_bb: BlockId(5),
            },
        };

        let bb1 = BasicBlock {
            id: BlockId(1),
            insts: vec![
                IrInst::EnumPayloadGet {
                    dst: raw_ok,
                    base: raw_res,
                    enum_id: raw_eid,
                    tag: RESULT_TAG_OK,
                    field_idx: 0,
                },
                IrInst::StructGet {
                    dst: ft_val,
                    base: raw_ok,
                    struct_id: raw_ok_sid,
                    field_idx: 0,
                },
                IrInst::StructGet {
                    dst: has_mtime,
                    base: raw_ok,
                    struct_id: raw_ok_sid,
                    field_idx: 1,
                },
                IrInst::StructGet {
                    dst: len_val,
                    base: raw_ok,
                    struct_id: raw_ok_sid,
                    field_idx: 2,
                },
                IrInst::StructGet {
                    dst: mtime_val,
                    base: raw_ok,
                    struct_id: raw_ok_sid,
                    field_idx: 3,
                },
                IrInst::BinOp {
                    dst: has_mtime_b,
                    op: IrBinOp::Ne,
                    operand_ty: IrType::I32,
                    lhs: has_mtime,
                    rhs: zero,
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Branch {
                cond: has_mtime_b,
                then_bb: BlockId(2),
                else_bb: BlockId(3),
            },
        };

        let bb2 = BasicBlock {
            id: BlockId(2),
            insts: vec![IrInst::EnumNew {
                dst: opt_mtime,
                enum_id: opt_i64_eid,
                tag: OPTION_TAG_SOME,
                payloads: vec![mtime_val],
            }],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(4) },
        };

        let bb3 = BasicBlock {
            id: BlockId(3),
            insts: vec![IrInst::EnumNew {
                dst: opt_mtime,
                enum_id: opt_i64_eid,
                tag: OPTION_TAG_NONE,
                payloads: Vec::new(),
            }],
            inst_locs: Vec::new(),
            term: Terminator::Jump { target: BlockId(4) },
        };

        let bb4 = BasicBlock {
            id: BlockId(4),
            insts: vec![
                IrInst::StructNew {
                    dst: meta,
                    struct_id: meta_sid,
                    fields: vec![ft_val, len_val, opt_mtime],
                },
                IrInst::EnumNew {
                    dst: out_res,
                    enum_id: out_eid,
                    tag: RESULT_TAG_OK,
                    payloads: vec![meta],
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return {
                value: Some(out_res),
            },
        };

        let bb5 = BasicBlock {
            id: BlockId(5),
            insts: vec![
                IrInst::EnumPayloadGet {
                    dst: raw_err,
                    base: raw_res,
                    enum_id: raw_eid,
                    tag: RESULT_TAG_ERR,
                    field_idx: 0,
                },
                IrInst::StructGet {
                    dst: err_kind,
                    base: raw_err,
                    struct_id: raw_err_sid,
                    field_idx: 0,
                },
                IrInst::StructGet {
                    dst: err_str,
                    base: raw_err,
                    struct_id: raw_err_sid,
                    field_idx: 1,
                },
                IrInst::StructNew {
                    dst: io_err,
                    struct_id: io_err_sid,
                    fields: vec![err_kind, err_str],
                },
                IrInst::EnumNew {
                    dst: out_res,
                    enum_id: out_eid,
                    tag: RESULT_TAG_ERR,
                    payloads: vec![io_err],
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return {
                value: Some(out_res),
            },
        };

        self.extra_functions.push(IrFunction {
            id,
            name: name.to_string(),
            params,
            ret_type: IrType::EnumPtr(out_eid),
            locals,
            blocks: vec![bb0, bb1, bb2, bb3, bb4, bb5],
            effects: FnEffectFlags::empty(),
        });
        id
    }

    fn synthesize_entry_wrapper(
        &mut self,
        main_id: FuncId,
        main_ok_ret: IrType,
        meta: &FnEffectMeta,
    ) -> FuncId {
        let wrapper_id = self.alloc_extra_func_id();
        let mut locals = Vec::new();
        let mut insts = Vec::new();
        let mut call_args = Vec::new();
        for eff in &meta.dict_effects {
            let op_funcs = self
                .ensure_default_host_op_funcs(eff)
                .unwrap_or_else(|| panic!("`main` declared unhandled non-host effect `{eff}`"));
            let d_local = LocalId(locals.len() as u32);
            locals.push(IrType::EffectDictPtr);
            insts.push(IrInst::EffectDictNew {
                dst: d_local,
                env_ptr: None,
                op_funcs,
            });
            call_args.push(d_local);
        }

        let mut blocks = Vec::new();
        if let Some((fail_eid, fail_ir_ty)) = meta.fail_enum {
            let raw = LocalId(locals.len() as u32);
            locals.push(fail_ir_ty);
            insts.push(IrInst::Call {
                dst: Some(raw),
                func: main_id,
                args: call_args,
            });
            let tag = LocalId(locals.len() as u32);
            locals.push(IrType::I32);
            insts.push(IrInst::EnumTag {
                dst: tag,
                enum_id: fail_eid,
                base: raw,
            });

            // Block 1: Ok return -> normal exit code 0.
            let ok_bb = BlockId(1);
            // Blocks 2..(2 + err_tys.len()): per-error stderr formatting + Sys.exit(1).
            // Final block: fallback default error handler.
            let mut cases = vec![(0i64, ok_bb)];
            let mut err_blocks = Vec::new();
            for (idx, err_ty) in meta.failed_err_tys.iter().enumerate() {
                let err_tag = (idx + 1) as u32;
                let ebb = BlockId((2 + idx) as u32);
                cases.push((i64::from(err_tag), ebb));

                let mut einst = Vec::new();
                let err_ir_ty = self.lower_ty(err_ty);
                let err_str = if *err_ty == Ty::String {
                    let s = LocalId(locals.len() as u32);
                    locals.push(IrType::StringPtr);
                    einst.push(IrInst::EnumPayloadGet {
                        dst: s,
                        base: raw,
                        enum_id: fail_eid,
                        tag: err_tag,
                        field_idx: 0,
                    });
                    s
                } else if matches!(
                    err_ty,
                    Ty::I32 | Ty::I64 | Ty::U64 | Ty::F32 | Ty::F64 | Ty::Bool | Ty::Char
                ) {
                    let v = LocalId(locals.len() as u32);
                    locals.push(err_ir_ty);
                    einst.push(IrInst::EnumPayloadGet {
                        dst: v,
                        base: raw,
                        enum_id: fail_eid,
                        tag: err_tag,
                        field_idx: 0,
                    });
                    let s = LocalId(locals.len() as u32);
                    locals.push(IrType::StringPtr);
                    einst.push(IrInst::ShowPrim {
                        dst: s,
                        val: v,
                        val_ty: err_ir_ty,
                        is_char: *err_ty == Ty::Char,
                    });
                    s
                } else if let Some(show_fn) = self.find_trait_method_fn("Show", err_ty, "show") {
                    let v = LocalId(locals.len() as u32);
                    locals.push(err_ir_ty);
                    einst.push(IrInst::EnumPayloadGet {
                        dst: v,
                        base: raw,
                        enum_id: fail_eid,
                        tag: err_tag,
                        field_idx: 0,
                    });
                    let s = LocalId(locals.len() as u32);
                    locals.push(IrType::StringPtr);
                    einst.push(IrInst::Call {
                        dst: Some(s),
                        func: show_fn,
                        args: vec![v],
                    });
                    s
                } else {
                    let sid = self.intern_string("error: unhandled `Failed` error");
                    let s = LocalId(locals.len() as u32);
                    locals.push(IrType::StringPtr);
                    einst.push(IrInst::ConstStr {
                        dst: s,
                        str_id: sid,
                    });
                    s
                };

                einst.push(IrInst::HostCall {
                    dst: None,
                    op: HostOp::ConsoleEprintln,
                    args: vec![err_str],
                    aux_enum_id: None,
                    aux_struct_id: None,
                });
                let exit_code = LocalId(locals.len() as u32);
                locals.push(IrType::I32);
                einst.push(IrInst::ConstI32 {
                    dst: exit_code,
                    val: 1,
                });
                einst.push(IrInst::HostCall {
                    dst: None,
                    op: HostOp::SystemExit,
                    args: vec![exit_code],
                    aux_enum_id: None,
                    aux_struct_id: None,
                });
                err_blocks.push(BasicBlock {
                    id: ebb,
                    insts: einst,
                    inst_locs: Vec::new(),
                    term: Terminator::Return { value: None },
                });
            }

            let default_bb = BlockId((2 + meta.failed_err_tys.len()) as u32);
            blocks.push(BasicBlock {
                id: BlockId(0),
                insts,
                inst_locs: Vec::new(),
                term: Terminator::Switch {
                    scrutinee: tag,
                    scrutinee_ty: IrType::I32,
                    cases,
                    default: default_bb,
                },
            });
            blocks.push(BasicBlock {
                id: ok_bb,
                insts: Vec::new(),
                inst_locs: Vec::new(),
                term: Terminator::Return { value: None },
            });
            blocks.extend(err_blocks);

            let mut dinst = Vec::new();
            let dsid = self.intern_string("error: unhandled `Failed` error");
            let dstr = LocalId(locals.len() as u32);
            locals.push(IrType::StringPtr);
            dinst.push(IrInst::ConstStr {
                dst: dstr,
                str_id: dsid,
            });
            dinst.push(IrInst::HostCall {
                dst: None,
                op: HostOp::ConsoleEprintln,
                args: vec![dstr],
                aux_enum_id: None,
                aux_struct_id: None,
            });
            let dcode = LocalId(locals.len() as u32);
            locals.push(IrType::I32);
            dinst.push(IrInst::ConstI32 { dst: dcode, val: 1 });
            dinst.push(IrInst::HostCall {
                dst: None,
                op: HostOp::SystemExit,
                args: vec![dcode],
                aux_enum_id: None,
                aux_struct_id: None,
            });
            blocks.push(BasicBlock {
                id: default_bb,
                insts: dinst,
                inst_locs: Vec::new(),
                term: Terminator::Return { value: None },
            });
        } else {
            let dst = if main_ok_ret == IrType::Unit {
                None
            } else {
                let l = LocalId(locals.len() as u32);
                locals.push(main_ok_ret);
                Some(l)
            };
            insts.push(IrInst::Call {
                dst,
                func: main_id,
                args: call_args,
            });
            blocks.push(BasicBlock {
                id: BlockId(0),
                insts,
                inst_locs: Vec::new(),
                term: Terminator::Return { value: dst },
            });
        }

        self.extra_functions.push(IrFunction {
            id: wrapper_id,
            name: "__gob_entry_main".to_string(),
            params: Vec::new(),
            ret_type: main_ok_ret,
            locals,
            blocks,
            effects: FnEffectFlags::empty(),
        });
        wrapper_id
    }

    /// Synthesizes a 0-arg thunk for an async task function whose effects are exclusively standard
    /// host effects (no `Failed[...]` and no user-defined effects), enabling true multi-threaded
    /// dispatch via `AsyncAllCall` / `AsyncRaceCall` / `AsyncOffloadCall`.
    fn synthesize_host_task_thunk(
        &mut self,
        task_id: FuncId,
        task_ret: IrType,
        meta: &FnEffectMeta,
    ) -> Option<FuncId> {
        if meta.fail_enum.is_some() {
            return None;
        }
        if meta.dict_effects.is_empty() {
            return Some(task_id);
        }
        let mut op_lists = Vec::with_capacity(meta.dict_effects.len());
        for eff in &meta.dict_effects {
            let ops = self.ensure_default_host_op_funcs(eff)?;
            op_lists.push(ops);
        }
        let wrapper_id = self.alloc_extra_func_id();
        let mut locals = Vec::new();
        let mut insts = Vec::new();
        let mut call_args = Vec::new();
        for op_funcs in op_lists {
            let d_local = LocalId(locals.len() as u32);
            locals.push(IrType::EffectDictPtr);
            insts.push(IrInst::EffectDictNew {
                dst: d_local,
                env_ptr: None,
                op_funcs,
            });
            call_args.push(d_local);
        }
        let dst = if task_ret == IrType::Unit {
            None
        } else {
            let l = LocalId(locals.len() as u32);
            locals.push(task_ret);
            Some(l)
        };
        insts.push(IrInst::Call {
            dst,
            func: task_id,
            args: call_args,
        });
        self.extra_functions.push(IrFunction {
            id: wrapper_id,
            name: format!("__gob_async_thunk_{}", wrapper_id.0),
            params: vec![],
            ret_type: task_ret,
            locals,
            blocks: vec![BasicBlock {
                id: BlockId(0),
                insts,
                inst_locs: Vec::new(),
                term: Terminator::Return { value: dst },
            }],
            effects: FnEffectFlags::empty(),
        });
        Some(wrapper_id)
    }

    fn lower_fn(&mut self, f: &TypedFn) -> IrFunction {
        let ok_ret_type = self.lower_ty(&f.ret_ty);
        let meta = self.fn_effect_metas[f.id.0].clone();
        let ir_ret_type = meta.fail_enum.map(|(_, ty)| ty).unwrap_or(ok_ret_type);
        let is_test = f.name.starts_with("__gob_test_");

        let mut fb = FnBuilder {
            module: self,
            locals: Vec::new(),
            blocks: Vec::new(),
            cur_bb: BlockId(0),
            scopes: vec![HashMap::new()],
            scalar_structs: vec![HashMap::new()],
            bound_recipes: HashMap::new(),
            guard_skip_bb: None,
            effect_dicts: HashMap::new(),
            fail_frames: Vec::new(),
            loop_vec_cleanups: Vec::new(),
            return_targets: vec![ReturnTarget::FnReturn {
                fail_enum: meta.fail_enum,
                ok_ret_type,
                epilogue: None,
            }],
            allow_lazy_host_dicts: is_test,
            cur_loc: None,
        };

        let entry_bb = fb.new_block();
        fb.cur_bb = entry_bb;

        let mut params = Vec::with_capacity(f.params.len() + meta.dict_effects.len());
        for (pname, pty) in &f.params {
            let ir_ty = fb.module.lower_ty(pty);
            let local = fb.new_local(ir_ty);
            fb.bind_var(pname.clone(), local);
            params.push((local, ir_ty, Ownership::Owned));
        }
        for eff in &meta.dict_effects {
            let local = fb.new_local(IrType::EffectDictPtr);
            fb.effect_dicts.insert(eff.clone(), local);
            params.push((local, IrType::EffectDictPtr, Ownership::Owned));
        }

        // 1. Precondition contract checks (`requires`).
        fb.lower_contracts(&f.requires);

        // 2. If `ensures` exists and body contains early `return`, route all returns through a
        //    shared epilogue block so `ensures` runs on every normal return path (never on `Failed`/`?`).
        let epilogue = if !f.ensures.is_empty() && block_contains_return(&f.body) {
            let ret_slot = (ok_ret_type != IrType::Unit).then(|| fb.new_local(ok_ret_type));
            let ep_bb = fb.new_block();
            fb.cur_bb = entry_bb;
            Some((ep_bb, ret_slot))
        } else {
            None
        };
        if let Some(target) = fb.return_targets.first_mut() {
            *target = ReturnTarget::FnReturn {
                fail_enum: meta.fail_enum,
                ok_ret_type,
                epilogue,
            };
        }

        // 3. Push function-level `Failed[E]` early-return frame if applicable.
        if let Some((fail_eid, _)) = meta.fail_enum {
            let err_tags = meta
                .failed_err_tys
                .iter()
                .enumerate()
                .map(|(i, t)| (t.clone(), (i + 1) as u32))
                .collect();
            fb.fail_frames.push(FailFrame::FnReturn {
                ret_enum_id: fail_eid,
                err_tags,
                cleanup_depth: 0,
            });
        }

        let body_val = fb.lower_block(&f.body);

        if let Some((ep_bb, ret_slot)) = epilogue {
            if !fb.cur_block_terminated() {
                if let (Some(d), Some(v)) = (ret_slot, body_val) {
                    fb.emit(IrInst::Copy { dst: d, src: v });
                }
                fb.terminate(Terminator::Jump { target: ep_bb });
            }
            fb.cur_bb = ep_bb;
            fb.push_scope();
            if let Some(rv) = ret_slot {
                fb.bind_var("result".to_string(), rv);
            }
            fb.lower_contracts(&f.ensures);
            fb.pop_scope();
            if let Some((fail_eid, fail_ir_ty)) = meta.fail_enum {
                let wrapped = fb.new_local(fail_ir_ty);
                let payloads = if ok_ret_type == IrType::Unit {
                    Vec::new()
                } else {
                    vec![ret_slot.unwrap_or_else(|| fb.new_local(ok_ret_type))]
                };
                fb.emit(IrInst::EnumNew {
                    dst: wrapped,
                    enum_id: fail_eid,
                    tag: RESULT_TAG_OK,
                    payloads,
                });
                fb.terminate(Terminator::Return {
                    value: Some(wrapped),
                });
            } else {
                let ret_val = if ir_ret_type == IrType::Unit {
                    None
                } else {
                    ret_slot
                };
                fb.terminate(Terminator::Return { value: ret_val });
            }
        } else if !fb.cur_block_terminated() {
            // 4. Postcondition contract checks (`ensures`) on the normal return path (`result` bound to `body_val`).
            if !f.ensures.is_empty() {
                fb.push_scope();
                if let Some(rv) = body_val {
                    fb.bind_var("result".to_string(), rv);
                }
                fb.lower_contracts(&f.ensures);
                fb.pop_scope();
            }

            // 5. Return normal value (wrapped in `Ok` if function has `Failed[...]`).
            if let Some((fail_eid, fail_ir_ty)) = meta.fail_enum {
                let wrapped = fb.new_local(fail_ir_ty);
                let payloads = if ok_ret_type == IrType::Unit {
                    Vec::new()
                } else {
                    vec![body_val.unwrap_or_else(|| fb.new_local(ok_ret_type))]
                };
                fb.emit(IrInst::EnumNew {
                    dst: wrapped,
                    enum_id: fail_eid,
                    tag: RESULT_TAG_OK,
                    payloads,
                });
                fb.terminate(Terminator::Return {
                    value: Some(wrapped),
                });
            } else {
                let ret_val = if ir_ret_type == IrType::Unit {
                    None
                } else {
                    body_val
                };
                fb.terminate(Terminator::Return { value: ret_val });
            }
        }

        IrFunction {
            id: FuncId(f.id.0 as u32),
            name: f.name.clone(),
            params,
            ret_type: ir_ret_type,
            locals: fb.locals,
            blocks: fb.blocks,
            effects: FnEffectFlags::empty(),
        }
    }
}

/// Fused intermediate stage in a single-pass traversal pipeline (zero intermediate Vec allocations).
enum FusedStage<'a> {
    Collect {
        param: &'a str,
        body: &'a TypedBlock,
    },
    Map {
        param: &'a str,
        body: &'a TypedBlock,
    },
    Filter {
        param: &'a str,
        pred: &'a TypedBlock,
    },
    FilterMap {
        param: &'a str,
        body: &'a TypedBlock,
        opt_ty: Ty,
    },
    FlatMap {
        param: &'a str,
        body: &'a TypedBlock,
    },
    Flatten {
        inner_ty: &'a Ty,
    },
    ZipWithIndex {
        pair_sid: StructId,
        elem_ty: IrType,
    },
    Scan {
        init: &'a TypedExpr,
        acc_param: &'a str,
        elem_param: &'a str,
        body: &'a TypedBlock,
    },
    TakeWhile {
        param: &'a str,
        pred: &'a TypedBlock,
    },
    SkipWhile {
        param: &'a str,
        pred: &'a TypedBlock,
    },
    Take {
        count: &'a TypedExpr,
    },
    Drop {
        count: &'a TypedExpr,
    },
    StepBy {
        step: &'a TypedExpr,
        span: gobln_syntax::Span,
    },
    ZipPull {
        cursor: Box<PullCursor<'a>>,
        pair_sid: StructId,
        other_ty: IrType,
        swap: bool,
    },
    CartesianInner {
        inner_init: InitializedSourceLoop,
        pair_sid: StructId,
    },
}

#[derive(Clone, Copy)]
enum StageState {
    None,
    ScanAcc(LocalId),
    SkipFlag(LocalId),
    TakeCounter(LocalId, LocalId), // (taken, limit)
    DropRem(LocalId),              // remaining skips (`rem > 0`)
    StepBy(LocalId, LocalId), // (step, rem) where `rem == 0` yields and resets `rem = step - 1`
    EnumIdx(LocalId),         // 0-based index counter
}

/// One frame of fused stages sharing a single `stop_bb` (e.g., an upstream branch of `chain`
/// or the inner stream of `flat_map` has its own `stop_bb` separate from the outer pipeline's `stop_bb`).
struct ConsumerFrame<'a> {
    stages: &'a [FusedStage<'a>],
    states: &'a [StageState],
    stop_bb: BlockId,
}

enum FusedSink<'a> {
    ToVec {
        elem_ir_ty: IrType,
    },
    Fold {
        init: &'a TypedExpr,
        acc_param: &'a str,
        elem_param: &'a str,
        body: &'a TypedBlock,
    },
    Sum {
        elem_ir_ty: IrType,
    },
    Product {
        elem_ir_ty: IrType,
    },
    Max {
        best_param: &'a str,
        cur_param: &'a str,
        cmp_body: &'a TypedBlock,
        elem_ir_ty: IrType,
        opt_ty: &'a Ty,
    },
    Min {
        best_param: &'a str,
        cur_param: &'a str,
        cmp_body: &'a TypedBlock,
        elem_ir_ty: IrType,
        opt_ty: &'a Ty,
    },
    Count,
    Each {
        elem_param: &'a str,
        body: &'a TypedBlock,
    },
    Eachb {
        elem_param: &'a str,
        body: &'a TypedBlock,
    },
    Foldb {
        init: &'a TypedExpr,
        acc_param: &'a str,
        elem_param: &'a str,
        body: &'a TypedBlock,
    },
    Scanb {
        init: &'a TypedExpr,
        acc_param: &'a str,
        elem_param: &'a str,
        body: &'a TypedBlock,
        elem_ir_ty: IrType,
    },
    Find {
        elem_param: &'a str,
        pred: &'a TypedBlock,
        opt_ty: &'a Ty,
    },
    FindMap {
        elem_param: &'a str,
        body: &'a TypedBlock,
        opt_ty: &'a Ty,
    },
    Position {
        elem_param: &'a str,
        pred: &'a TypedBlock,
        opt_ty: &'a Ty,
    },
    Nth {
        index: &'a TypedExpr,
        opt_ty: &'a Ty,
    },
    Any {
        elem_param: &'a str,
        pred: &'a TypedBlock,
    },
    All {
        elem_param: &'a str,
        pred: &'a TypedBlock,
    },
}

struct FusedSinkState {
    sink_acc: Option<LocalId>,
    sink_res: Option<LocalId>,
    fold_until_acc: Option<FoldUntilAcc>,
    ord_best_state: Option<(LocalId, Option<LocalId>)>,
    pos_counter: Option<LocalId>,
    nth_target: Option<LocalId>,
    count_wrapping: bool,
}

/// Returns `true` when a fused traversal pipeline is statically proven unable to invoke
/// `FusedSink::Count` `2^64` times, making wrapping `I64` increment overflow-free.
fn count_source_cannot_yield_u64_max(source: &TypedExpr, stages: &[FusedStage<'_>]) -> bool {
    if stages
        .iter()
        .any(|s| matches!(s, FusedStage::FlatMap { .. } | FusedStage::Flatten { .. }))
    {
        return false;
    }
    let has_step_ge_2 = stages.iter().any(|s| {
        matches!(
            s,
            FusedStage::StepBy { step, .. }
                if matches!(step.kind, TypedExprKind::IntLit(v) if v >= 2)
        )
    });
    match &source.kind {
        TypedExprKind::Range {
            start,
            end,
            inclusive,
        } => {
            if !*inclusive || has_step_ge_2 {
                return true;
            }
            match start.ty {
                Ty::U8 | Ty::U16 | Ty::U32 | Ty::I32 => true,
                Ty::U64 | Ty::Usize => {
                    matches!(start.kind, TypedExprKind::IntLit(s) if (s as u64) > 0)
                        || matches!(end.kind, TypedExprKind::IntLit(e) if (e as u64) < u64::MAX)
                }
                Ty::I64 => {
                    matches!(start.kind, TypedExprKind::IntLit(s) if s > i64::MIN)
                        || matches!(end.kind, TypedExprKind::IntLit(e) if e < i64::MAX)
                }
                _ => false,
            }
        }
        TypedExprKind::RangeFrom { .. } => false,
        TypedExprKind::ArrayLit { .. } => true,
        TypedExprKind::Traversal(_) => false,
        _ => matches!(
            source.ty,
            Ty::Vec(_) | Ty::Slice(_) | Ty::Deque(_) | Ty::Array(_, _) | Ty::String
        ),
    }
}

#[derive(Clone)]
enum SourceLoop {
    Range {
        elem_ty: IrType,
        inclusive: bool,
    },
    RangeFrom {
        elem_ty: IrType,
    },
    InlineArray {
        base: LocalId,
        layout_id: ArrayLayoutId,
        elem_ty: IrType,
    },
    VecLike {
        base: LocalId,
        elem_ty: IrType,
    },
    Slice {
        base: LocalId,
        elem_ty: IrType,
    },
    Deque {
        base: LocalId,
        elem_ty: IrType,
    },
    MapOrSet {
        base: LocalId,
        key_ty: IrType,
        val_ty: Option<IrType>,
        pair_sid: Option<StructId>,
    },
    SortedMap {
        base: LocalId,
        key_ty: IrType,
        val_ty: IrType,
        pair_sid: StructId,
    },
    StringBytes {
        base: LocalId,
    },
    StringChars {
        base: LocalId,
        step_local: LocalId,
    },
    Windows {
        base: LocalId,
        win_size: LocalId,
        from_slice: bool,
        stack_view: Option<LocalId>,
    },
    Chunks {
        base: LocalId,
        src_len: LocalId,
        chunk_size: LocalId,
        from_slice: bool,
        stack_view: Option<LocalId>,
    },
}

#[derive(Clone)]
struct InitializedSourceLoop {
    idx_local: LocalId,
    start_local: LocalId,
    idx_ty: IrType,
    bound_local: LocalId,
    dyn_range_inc: Option<LocalId>,
    step_local: Option<LocalId>,
    src_loop: SourceLoop,
    known_src_len: Option<LocalId>,
}

/// Pull-based iterator state machine used to fuse `zip(xs, ys)` with zero intermediate `Vec` allocations.
enum PullCursor<'a> {
    Source {
        init: InitializedSourceLoop,
        reversed: bool,
        done_flag: Option<LocalId>,
    },
    Chain {
        phase: LocalId,
        first: Box<PullCursor<'a>>,
        second: Box<PullCursor<'a>>,
    },
    Zip {
        first: Box<PullCursor<'a>>,
        second: Box<PullCursor<'a>>,
        pair_sid: StructId,
        ty_a: IrType,
        ty_b: IrType,
    },
    WithStages {
        inner: Box<PullCursor<'a>>,
        stages: Vec<FusedStage<'a>>,
        states: Vec<StageState>,
        inner_elem_ir_ty: IrType,
    },
}

enum FailFrame {
    FnReturn {
        ret_enum_id: EnumId,
        err_tags: Vec<(Ty, u32)>,
        cleanup_depth: usize,
    },
    HandleArm {
        err_ty: Ty,
        err_local: Option<LocalId>,
        handler_bb: BlockId,
        cleanup_depth: usize,
    },
    CatchToResult {
        err_ty: Ty,
        result_enum_id: EnumId,
        result_local: LocalId,
        join_bb: BlockId,
        cleanup_depth: usize,
    },
    ContextBlock {
        entries: Vec<(Ty, Option<LocalId>, BlockId)>,
        cleanup_depth: usize,
    },
}

#[derive(Clone)]
enum FoldUntilAcc {
    Unit,
    Single(LocalId),
    ScalarStruct {
        struct_id: StructId,
        fields: Vec<LocalId>,
    },
}

#[derive(Clone)]
enum ReturnTarget {
    /// Normal `fn` or non-fused closure body: emit `Terminator::Return` (wrapping in `Ok` if `Failed[...]`).
    FnReturn {
        fail_enum: Option<(EnumId, IrType)>,
        ok_ret_type: IrType,
        epilogue: Option<(BlockId, Option<LocalId>)>,
    },
    /// Scoped closure body (fused loop callback, `Option`/`Result` combinator, `converge`/`event_loop`):
    /// store result in `dst` (if non-unit) and jump to `exit_bb`.
    ClosureExit {
        dst: Option<LocalId>,
        exit_bb: BlockId,
    },
    /// Fused `Step[Acc]` loop closure (`foldb`, `scanb`, `eachb`): lower operand via `lower_step_tail`
    /// directly into `cont_bb` / `stop_bb` without boxing `Step`.
    StepExit {
        acc: FoldUntilAcc,
        cont_bb: BlockId,
        stop_bb: BlockId,
    },
}

#[derive(Clone)]
enum OwnedFusedStage {
    Map {
        param: String,
        body: TypedBlock,
    },
    Filter {
        param: String,
        pred: TypedBlock,
    },
    FilterMap {
        param: String,
        body: TypedBlock,
        opt_ty: Ty,
    },
    ZipWithIndex {
        pair_sid: StructId,
        elem_ty: IrType,
    },
    Scan {
        acc_param: String,
        elem_param: String,
        body: TypedBlock,
    },
    Scanb {
        acc_param: String,
        elem_param: String,
        body: TypedBlock,
    },
    TakeWhile {
        param: String,
        pred: TypedBlock,
    },
    SkipWhile {
        param: String,
        pred: TypedBlock,
    },
    Take,
    Drop,
    StepBy,
}

#[derive(Clone)]
struct PreLoweredStage {
    stage: OwnedFusedStage,
    state: StageState,
    use_captured: bool,
}

#[derive(Clone)]
enum PreLoweredSource {
    Init(InitializedSourceLoop),
    Unfold {
        state_local: LocalId,
        opt_eid: EnumId,
        pair_sid: StructId,
        item_ty: IrType,
        step_param: String,
        step_body: TypedBlock,
    },
}

#[derive(Clone)]
struct BoundRecipe {
    source: PreLoweredSource,
    stages: Vec<PreLoweredStage>,
    /// Enclosing lexical locals snapshotted eagerly at the `let` binding site.
    captured_locals: HashMap<String, LocalId>,
}

pub(crate) struct FnBuilder<'m> {
    module: &'m mut ModuleLowerer,
    locals: Vec<IrType>,
    pub(crate) blocks: Vec<BasicBlock>,
    pub(crate) cur_bb: BlockId,
    scopes: Vec<HashMap<String, LocalId>>,
    /// Scalarized flat value-structs/tuples (all fields non-RC scalars) bound to variable names,
    /// enabling zero-allocation destructuring and register-only accumulator updates in fused loops.
    scalar_structs: Vec<HashMap<String, (StructId, Vec<LocalId>)>>,
    /// Compile-time-only bound fused recipes (zero runtime object).
    bound_recipes: HashMap<String, BoundRecipe>,
    /// Active target block for `guard cond;` inside a fused traversal loop body.
    guard_skip_bb: Option<BlockId>,
    /// Active effect handler dictionaries keyed by effect name (`Logger`, `Console`, etc.).
    effect_dicts: HashMap<String, LocalId>,
    /// Stack of active `Failed[E]` early-return / catch / context frames.
    fail_frames: Vec<FailFrame>,
    /// Stack of active fused-loop output `Vec` locals holding heap-RC elements that must be
    /// element-dropped on early `Failed[E]` exit (`?` / `Failed.raise`) to prevent leaks.
    loop_vec_cleanups: Vec<(LocalId, RcKind)>,
    /// Stack of active local `return` targets (innermost `fn`, closure, or fused loop callback).
    return_targets: Vec<ReturnTarget>,
    /// True inside `__gob_test_*` blocks so default host dicts are lazily materialized when needed.
    allow_lazy_host_dicts: bool,
    /// Source location of the currently lowering expression/statement for runtime panic diagnostics.
    cur_loc: Option<SourceLocId>,
}

impl<'m> FnBuilder<'m> {
    fn lower_contracts(&mut self, contracts: &[TypedContract]) {
        for c in contracts {
            let prev_loc = self.cur_loc;
            if let Some(loc) = self.module.intern_span(c.span) {
                self.cur_loc = Some(loc);
            }
            let cond_val = self.lower_expr(&c.cond).expect("contract condition");
            let ok_bb = self.new_block();
            let fail_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: cond_val,
                then_bb: ok_bb,
                else_bb: fail_bb,
            });
            self.cur_bb = fail_bb;
            let msg_id = self.module.intern_string(&c.message);
            self.emit(IrInst::ContractTrap { msg: msg_id });
            self.terminate_trap("contract violation");
            self.cur_bb = ok_bb;
            self.cur_loc = prev_loc;
        }
    }

    fn get_effect_dict(&mut self, eff_name: &str) -> LocalId {
        if let Some(&local) = self.effect_dicts.get(eff_name) {
            return local;
        }
        if self.allow_lazy_host_dicts
            && let Some(op_funcs) = self.module.ensure_default_host_op_funcs(eff_name)
        {
            let local = self.new_local(IrType::EffectDictPtr);
            self.emit(IrInst::EffectDictNew {
                dst: local,
                env_ptr: None,
                op_funcs,
            });
            self.effect_dicts.insert(eff_name.to_string(), local);
            return local;
        }
        panic!("missing effect dictionary for `{eff_name}` during IR lowering");
    }

    /// Emits zero-cost early-return / jump for `Failed[err_ty]` and moves `cur_bb` to a fresh dead block.
    fn emit_raise_failed(&mut self, err_ty: &Ty, err_val: Option<LocalId>) {
        enum Action {
            JumpWithErr {
                err_local: Option<LocalId>,
                target: BlockId,
            },
            CatchToResult {
                result_enum_id: EnumId,
                result_local: LocalId,
                join_bb: BlockId,
            },
            ReturnErr {
                ret_enum_id: EnumId,
                tag: u32,
            },
        }

        let mut action = None;
        let mut target_cleanup_depth = self.loop_vec_cleanups.len();
        for frame in self.fail_frames.iter().rev() {
            match frame {
                FailFrame::HandleArm {
                    err_ty: et,
                    err_local,
                    handler_bb,
                    cleanup_depth,
                } if et == err_ty => {
                    target_cleanup_depth = *cleanup_depth;
                    action = Some(Action::JumpWithErr {
                        err_local: *err_local,
                        target: *handler_bb,
                    });
                    break;
                }
                FailFrame::CatchToResult {
                    err_ty: et,
                    result_enum_id,
                    result_local,
                    join_bb,
                    cleanup_depth,
                } if et == err_ty => {
                    target_cleanup_depth = *cleanup_depth;
                    action = Some(Action::CatchToResult {
                        result_enum_id: *result_enum_id,
                        result_local: *result_local,
                        join_bb: *join_bb,
                    });
                    break;
                }
                FailFrame::ContextBlock {
                    entries,
                    cleanup_depth,
                } => {
                    if let Some((_, err_local, handler_bb)) =
                        entries.iter().find(|(et, _, _)| et == err_ty)
                    {
                        target_cleanup_depth = *cleanup_depth;
                        action = Some(Action::JumpWithErr {
                            err_local: *err_local,
                            target: *handler_bb,
                        });
                        break;
                    }
                }
                FailFrame::FnReturn {
                    ret_enum_id,
                    err_tags,
                    cleanup_depth,
                } => {
                    if let Some((_, tag)) = err_tags.iter().find(|(et, _)| et == err_ty) {
                        target_cleanup_depth = *cleanup_depth;
                        action = Some(Action::ReturnErr {
                            ret_enum_id: *ret_enum_id,
                            tag: *tag,
                        });
                        break;
                    }
                }
                _ => {}
            }
        }

        // Drop heap-RC elements inside any fused-loop output Vecs nested inside the target `FailFrame`.
        let to_drop: Vec<(LocalId, RcKind)> = self.loop_vec_cleanups[target_cleanup_depth..]
            .iter()
            .rev()
            .copied()
            .collect();
        for (vec, elem_kind) in to_drop {
            self.emit(IrInst::VecDropElems { vec, elem_kind });
        }

        match action {
            Some(Action::JumpWithErr { err_local, target }) => {
                if let (Some(dst), Some(src)) = (err_local, err_val) {
                    self.emit(IrInst::Copy { dst, src });
                }
                self.terminate(Terminator::Jump { target });
            }
            Some(Action::CatchToResult {
                result_enum_id,
                result_local,
                join_bb,
            }) => {
                let payloads = err_val.into_iter().collect();
                self.emit(IrInst::EnumNew {
                    dst: result_local,
                    enum_id: result_enum_id,
                    tag: RESULT_TAG_ERR,
                    payloads,
                });
                self.terminate(Terminator::Jump { target: join_bb });
            }
            Some(Action::ReturnErr { ret_enum_id, tag }) => {
                let ret_ir_ty = if self.module.enum_unit_only[ret_enum_id.0 as usize] {
                    IrType::EnumScalar(ret_enum_id)
                } else {
                    IrType::EnumPtr(ret_enum_id)
                };
                let wrapped = self.new_local(ret_ir_ty);
                let payloads = err_val.into_iter().collect();
                self.emit(IrInst::EnumNew {
                    dst: wrapped,
                    enum_id: ret_enum_id,
                    tag,
                    payloads,
                });
                self.terminate(Terminator::Return {
                    value: Some(wrapped),
                });
            }
            None => {
                self.terminate_trap("unhandled Failed effect");
            }
        }

        let dead_bb = self.new_block();
        self.cur_bb = dead_bb;
        self.terminate(Terminator::Unreachable);
    }

    fn lower_call_with_effects(
        &mut self,
        callee_id: FuncId,
        mut arg_locals: Vec<LocalId>,
        ok_ir_ty: IrType,
    ) -> Option<LocalId> {
        let meta = self
            .module
            .fn_effect_metas
            .get(callee_id.0 as usize)
            .cloned();
        if let Some(meta) = meta {
            for eff in &meta.dict_effects {
                let dict = self.get_effect_dict(eff);
                arg_locals.push(dict);
            }
            if let Some((fail_eid, fail_ir_ty)) = meta.fail_enum {
                let raw_ret = self.new_local(fail_ir_ty);
                self.emit(IrInst::Call {
                    dst: Some(raw_ret),
                    func: callee_id,
                    args: arg_locals,
                });
                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: fail_eid,
                    base: raw_ret,
                });
                let ok_bb = self.new_block();
                let mut err_bbs = Vec::with_capacity(meta.failed_err_tys.len());
                let mut cases = Vec::with_capacity(1 + meta.failed_err_tys.len());
                cases.push((0i64, ok_bb));
                for idx in 0..meta.failed_err_tys.len() {
                    let ebb = self.new_block();
                    err_bbs.push(ebb);
                    cases.push(((idx + 1) as i64, ebb));
                }
                let trap_bb = self.new_block();
                self.terminate(Terminator::Switch {
                    scrutinee: tag,
                    scrutinee_ty: IrType::I32,
                    cases,
                    default: trap_bb,
                });
                self.cur_bb = trap_bb;
                self.terminate_trap("invalid error tag");

                for (idx, err_ty) in meta.failed_err_tys.iter().enumerate() {
                    self.cur_bb = err_bbs[idx];
                    let err_ir_ty = self.module.lower_ty(err_ty);
                    let err_val = if err_ir_ty == IrType::Unit {
                        None
                    } else {
                        let l = self.new_local(err_ir_ty);
                        self.emit(IrInst::EnumPayloadGet {
                            dst: l,
                            base: raw_ret,
                            enum_id: fail_eid,
                            tag: (idx + 1) as u32,
                            field_idx: 0,
                        });
                        Some(l)
                    };
                    self.emit_raise_failed(err_ty, err_val);
                }

                self.cur_bb = ok_bb;
                if ok_ir_ty == IrType::Unit {
                    return None;
                }
                let ok_val = self.new_local(ok_ir_ty);
                self.emit(IrInst::EnumPayloadGet {
                    dst: ok_val,
                    base: raw_ret,
                    enum_id: fail_eid,
                    tag: RESULT_TAG_OK,
                    field_idx: 0,
                });
                return Some(ok_val);
            }
        }

        let dst = if ok_ir_ty == IrType::Unit {
            None
        } else {
            Some(self.new_local(ok_ir_ty))
        };
        self.emit(IrInst::Call {
            dst,
            func: callee_id,
            args: arg_locals,
        });
        dst
    }

    fn synthesize_effect_handler_dict(&mut self, eh: &TypedEffectHandler) -> LocalId {
        // Pack captured local variables and captured outer effect dicts into an env struct (if any).
        let mut env_field_tys = Vec::new();
        let mut env_field_vals = Vec::new();
        let mut capture_indices: Vec<(String, usize, IrType)> = Vec::new();
        let mut outer_eff_indices: Vec<(String, usize)> = Vec::new();

        for (vname, vty) in &eh.captures {
            let ir_ty = self.module.lower_ty(vty);
            if ir_ty == IrType::Unit {
                continue;
            }
            let local = self.lookup_var(vname);
            let idx = env_field_tys.len();
            env_field_tys.push(ir_ty);
            env_field_vals.push(local);
            capture_indices.push((vname.clone(), idx, ir_ty));
        }
        for eff_name in &eh.outer_effects {
            if let Some(&dict_local) = self.effect_dicts.get(eff_name) {
                let idx = env_field_tys.len();
                env_field_tys.push(IrType::EffectDictPtr);
                env_field_vals.push(dict_local);
                outer_eff_indices.push((eff_name.clone(), idx));
            }
        }

        let (env_sid, env_ptr) = if env_field_tys.is_empty() {
            (None, None)
        } else {
            let sid = self.module.intern_tuple_struct(&env_field_tys);
            let env_local = self.new_local(IrType::StructPtr(sid));
            self.emit(IrInst::StructNew {
                dst: env_local,
                struct_id: sid,
                fields: env_field_vals,
            });
            (Some(sid), Some(env_local))
        };

        // Synthesize one lifted top-level IR function per operation arm: `(env_ptr: I32, op_params...) -> op_ret`.
        let mut op_funcs = Vec::with_capacity(eh.op_arms.len());
        for arm in &eh.op_arms {
            let handler_fid = self.module.alloc_extra_func_id();
            let ret_ir = self.module.lower_ty(&arm.body.ty);
            let mut hfb = FnBuilder {
                module: self.module,
                locals: Vec::new(),
                blocks: Vec::new(),
                cur_bb: BlockId(0),
                scopes: vec![HashMap::new()],
                scalar_structs: vec![HashMap::new()],
                bound_recipes: HashMap::new(),
                guard_skip_bb: None,
                effect_dicts: HashMap::new(),
                fail_frames: Vec::new(),
                loop_vec_cleanups: Vec::new(),
                return_targets: Vec::new(),
                allow_lazy_host_dicts: self.allow_lazy_host_dicts,
                cur_loc: self.cur_loc,
            };
            let entry_bb = hfb.new_block();
            hfb.cur_bb = entry_bb;

            let env_param_ty = env_sid.map_or(IrType::I32, IrType::StructPtr);
            let env_param = hfb.new_local(env_param_ty);
            let mut params = vec![(env_param, env_param_ty, Ownership::Borrowed)];
            for (pname, pty) in &arm.params {
                let ir_ty = hfb.module.lower_ty(pty);
                let l = hfb.new_local(ir_ty);
                hfb.bind_var(pname.clone(), l);
                params.push((l, ir_ty, Ownership::Owned));
            }

            if let Some(sid) = env_sid {
                for (vname, idx, fty) in &capture_indices {
                    let l = hfb.new_local(*fty);
                    hfb.emit(IrInst::StructGet {
                        dst: l,
                        base: env_param,
                        struct_id: sid,
                        field_idx: *idx,
                    });
                    hfb.bind_var(vname.clone(), l);
                }
                for (eff_name, idx) in &outer_eff_indices {
                    let l = hfb.new_local(IrType::EffectDictPtr);
                    hfb.emit(IrInst::StructGet {
                        dst: l,
                        base: env_param,
                        struct_id: sid,
                        field_idx: *idx,
                    });
                    hfb.effect_dicts.insert(eff_name.clone(), l);
                }
            }

            let val = hfb.lower_expr(&arm.body);
            let ret_val = if ret_ir == IrType::Unit { None } else { val };
            hfb.terminate(Terminator::Return { value: ret_val });

            let hfn = IrFunction {
                id: handler_fid,
                name: format!(
                    "__gob_handler_{}_{}_{}",
                    eh.effect_name, arm.op_name, handler_fid.0
                ),
                params,
                ret_type: ret_ir,
                locals: hfb.locals,
                blocks: hfb.blocks,
                effects: FnEffectFlags::empty(),
            };
            self.module.extra_functions.push(hfn);
            op_funcs.push(handler_fid);
        }

        let dict_local = self.new_local(IrType::EffectDictPtr);
        self.emit(IrInst::EffectDictNew {
            dst: dict_local,
            env_ptr,
            op_funcs,
        });
        dict_local
    }
    pub(crate) fn new_local(&mut self, ty: IrType) -> LocalId {
        let id = LocalId(self.locals.len() as u32);
        self.locals.push(ty);
        id
    }

    pub(crate) fn new_block(&mut self) -> BlockId {
        let id = BlockId(self.blocks.len() as u32);
        self.blocks.push(BasicBlock {
            id,
            insts: Vec::new(),
            inst_locs: Vec::new(),
            term: Terminator::Trap {
                reason: None,
                loc: None,
            },
        });
        id
    }

    pub(crate) fn emit(&mut self, inst: IrInst) {
        let bb = &mut self.blocks[self.cur_bb.0 as usize];
        bb.insts.push(inst);
        bb.inst_locs.push(self.cur_loc);
    }

    pub(crate) fn terminate(&mut self, term: Terminator) {
        self.blocks[self.cur_bb.0 as usize].term = term;
    }

    fn cur_block_terminated(&self) -> bool {
        matches!(
            self.blocks[self.cur_bb.0 as usize].term,
            Terminator::Unreachable
        )
    }

    fn terminate_trap(&mut self, reason: &str) {
        self.terminate(Terminator::Trap {
            reason: Some(reason.to_string()),
            loc: self.cur_loc,
        });
    }

    pub(crate) fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
        self.scalar_structs.push(HashMap::new());
    }

    pub(crate) fn pop_scope(&mut self) {
        self.scopes.pop();
        self.scalar_structs.pop();
    }

    pub(crate) fn bind_var(&mut self, name: String, local: LocalId) {
        if name != "_" {
            if let Some(ss) = self.scalar_structs.last_mut() {
                ss.remove(&name);
            }
            if let Some(scope) = self.scopes.last_mut() {
                scope.insert(name, local);
            }
        }
    }

    fn bind_scalar_struct(&mut self, name: String, struct_id: StructId, fields: Vec<LocalId>) {
        if name != "_" {
            if let Some(scope) = self.scopes.last_mut() {
                scope.remove(&name);
            }
            if let Some(ss) = self.scalar_structs.last_mut() {
                ss.insert(name, (struct_id, fields));
            }
        }
    }

    fn lookup_scalar_struct(&self, name: &str) -> Option<(StructId, Vec<LocalId>)> {
        for (scope, ss) in self.scopes.iter().zip(self.scalar_structs.iter()).rev() {
            if scope.contains_key(name) {
                return None;
            }
            if let Some(entry) = ss.get(name) {
                return Some(entry.clone());
            }
        }
        None
    }

    pub(crate) fn lookup_var(&self, name: &str) -> LocalId {
        for scope in self.scopes.iter().rev() {
            if let Some(&local) = scope.get(name) {
                return local;
            }
        }
        panic!("unresolved variable `{name}` during IR lowering (typeck invariant violated)");
    }

    fn lower_stmt(&mut self, stmt: &TypedStmt) {
        match stmt {
            TypedStmt::Let { pattern, value, .. } => {
                if matches!(value.ty, Ty::FusedRecipe(_)) {
                    let recipe = self.pre_lower_recipe(value);
                    if let TypedPatternKind::Var(name) = &pattern.kind {
                        self.bound_recipes.insert(name.clone(), recipe);
                    }
                    return;
                }
                if let TypedExprKind::Var(vname) = &value.kind
                    && let Some((sid, fls)) = self.lookup_scalar_struct(vname)
                {
                    match &pattern.kind {
                        TypedPatternKind::Tuple(sub_pats)
                        | TypedPatternKind::NominalTuple {
                            fields: sub_pats, ..
                        } if sub_pats.len() == fls.len() => {
                            for (sp, fl) in sub_pats.iter().zip(fls) {
                                let fty = self.locals[fl.0 as usize];
                                let copy = self.new_local(fty);
                                self.emit(IrInst::Copy { dst: copy, src: fl });
                                self.bind_irrefutable_pattern(sp, copy);
                            }
                            return;
                        }
                        TypedPatternKind::Var(name) => {
                            self.bind_scalar_struct(name.clone(), sid, fls);
                            return;
                        }
                        TypedPatternKind::Wildcard => return,
                        _ => {}
                    }
                }
                let val = self.lower_expr(value);
                if let Some(val_local) = val {
                    self.bind_irrefutable_pattern(pattern, val_local);
                }
            }
            TypedStmt::Guard { cond, .. } => {
                let cond_val = self.lower_expr(cond).expect("guard cond is bool");
                let skip_bb = self
                    .guard_skip_bb
                    .expect("guard only valid inside traversal loop");
                let cont_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: cond_val,
                    then_bb: cont_bb,
                    else_bb: skip_bb,
                });
                self.cur_bb = cont_bb;
            }
            TypedStmt::Expr { expr, .. } => {
                let _ = self.lower_expr(expr);
            }
        }
    }

    fn lower_block(&mut self, block: &TypedBlock) -> Option<LocalId> {
        self.push_scope();
        for stmt in &block.stmts {
            if self.cur_block_terminated() {
                break;
            }
            self.lower_stmt(stmt);
        }
        let result = if self.cur_block_terminated() {
            None
        } else {
            block.tail.as_ref().and_then(|e| self.lower_expr(e))
        };
        self.pop_scope();
        result
    }

    fn bind_irrefutable_pattern(&mut self, pat: &TypedPattern, val: LocalId) {
        match &pat.kind {
            TypedPatternKind::Wildcard | TypedPatternKind::Unit => {}
            TypedPatternKind::Var(name) => {
                self.bind_var(name.clone(), val);
            }
            TypedPatternKind::Tuple(sub_pats) => {
                let ir_ty = self.module.lower_ty(&pat.ty);
                let IrType::StructPtr(sid) = ir_ty else {
                    return;
                };
                for (idx, sp) in sub_pats.iter().enumerate() {
                    let elem_ty = self.module.lower_ty(&sp.ty);
                    if elem_ty != IrType::Unit {
                        let elem_local = self.new_local(elem_ty);
                        self.emit(IrInst::StructGet {
                            dst: elem_local,
                            base: val,
                            struct_id: sid,
                            field_idx: idx,
                        });
                        self.bind_irrefutable_pattern(sp, elem_local);
                    }
                }
            }
            TypedPatternKind::NominalTuple { type_id, fields } => {
                let sid = StructId(type_id.0 as u32);
                for (idx, sp) in fields.iter().enumerate() {
                    let fty = self.module.lower_ty(&sp.ty);
                    if fty != IrType::Unit {
                        let field_local = self.new_local(fty);
                        self.emit(IrInst::StructGet {
                            dst: field_local,
                            base: val,
                            struct_id: sid,
                            field_idx: idx,
                        });
                        self.bind_irrefutable_pattern(sp, field_local);
                    }
                }
            }
            _ => {}
        }
    }

    fn emit_int_const(&mut self, ty: IrType, val: i64) -> LocalId {
        let dst = self.new_local(ty);
        match ty {
            IrType::I32 => self.emit(IrInst::ConstI32 {
                dst,
                val: val as i32,
            }),
            IrType::U8 => self.emit(IrInst::ConstU8 {
                dst,
                val: val as u8,
            }),
            IrType::U16 => self.emit(IrInst::ConstU16 {
                dst,
                val: val as u16,
            }),
            IrType::U32 => self.emit(IrInst::ConstU32 {
                dst,
                val: val as u32,
            }),
            IrType::U64 => self.emit(IrInst::ConstU64 {
                dst,
                val: val as u64,
            }),
            IrType::Usize => self.emit(IrInst::ConstUsize {
                dst,
                val: val as u64,
            }),
            _ => self.emit(IrInst::ConstI64 { dst, val }),
        }
        dst
    }

    fn emit_checked_signed_add(&mut self, ty: IrType, dst: LocalId, lhs: LocalId, rhs: LocalId) {
        let zero = self.emit_int_const(ty, 0);
        let max_v = self.emit_int_const(
            ty,
            if ty == IrType::I32 {
                i32::MAX as i64
            } else {
                i64::MAX
            },
        );
        let min_v = self.emit_int_const(
            ty,
            if ty == IrType::I32 {
                i32::MIN as i64
            } else {
                i64::MIN
            },
        );
        let rhs_pos = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: rhs_pos,
            op: IrBinOp::Gt,
            operand_ty: ty,
            lhs: rhs,
            rhs: zero,
        });
        let pos_bb = self.new_block();
        let non_pos_bb = self.new_block();
        let neg_bb = self.new_block();
        let trap_bb = self.new_block();
        let ok_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: rhs_pos,
            then_bb: pos_bb,
            else_bb: non_pos_bb,
        });

        self.cur_bb = pos_bb;
        let lim_hi = self.new_local(ty);
        self.emit(IrInst::BinOp {
            dst: lim_hi,
            op: IrBinOp::Sub,
            operand_ty: ty,
            lhs: max_v,
            rhs,
        });
        let ov_hi = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: ov_hi,
            op: IrBinOp::Gt,
            operand_ty: ty,
            lhs,
            rhs: lim_hi,
        });
        self.terminate(Terminator::Branch {
            cond: ov_hi,
            then_bb: trap_bb,
            else_bb: ok_bb,
        });

        self.cur_bb = non_pos_bb;
        let rhs_neg = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: rhs_neg,
            op: IrBinOp::Lt,
            operand_ty: ty,
            lhs: rhs,
            rhs: zero,
        });
        self.terminate(Terminator::Branch {
            cond: rhs_neg,
            then_bb: neg_bb,
            else_bb: ok_bb,
        });

        self.cur_bb = neg_bb;
        let lim_lo = self.new_local(ty);
        self.emit(IrInst::BinOp {
            dst: lim_lo,
            op: IrBinOp::Sub,
            operand_ty: ty,
            lhs: min_v,
            rhs,
        });
        let ov_lo = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: ov_lo,
            op: IrBinOp::Lt,
            operand_ty: ty,
            lhs,
            rhs: lim_lo,
        });
        self.terminate(Terminator::Branch {
            cond: ov_lo,
            then_bb: trap_bb,
            else_bb: ok_bb,
        });

        self.cur_bb = trap_bb;
        self.terminate_trap("integer overflow in add");

        self.cur_bb = ok_bb;
        self.emit(IrInst::BinOp {
            dst,
            op: IrBinOp::Add,
            operand_ty: ty,
            lhs,
            rhs,
        });
    }

    fn emit_checked_signed_mul(&mut self, ty: IrType, dst: LocalId, lhs: LocalId, rhs: LocalId) {
        let zero = self.emit_int_const(ty, 0);
        let max_v = self.emit_int_const(
            ty,
            if ty == IrType::I32 {
                i32::MAX as i64
            } else {
                i64::MAX
            },
        );
        let min_v = self.emit_int_const(
            ty,
            if ty == IrType::I32 {
                i32::MIN as i64
            } else {
                i64::MIN
            },
        );
        let lhs_zero = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: lhs_zero,
            op: IrBinOp::Eq,
            operand_ty: ty,
            lhs,
            rhs: zero,
        });
        let check_rhs_zero_bb = self.new_block();
        let non_zero_bb = self.new_block();
        let lhs_pos_bb = self.new_block();
        let lhs_neg_bb = self.new_block();
        let pp_bb = self.new_block();
        let pn_bb = self.new_block();
        let np_bb = self.new_block();
        let nn_bb = self.new_block();
        let trap_bb = self.new_block();
        let ok_bb = self.new_block();

        self.terminate(Terminator::Branch {
            cond: lhs_zero,
            then_bb: ok_bb,
            else_bb: check_rhs_zero_bb,
        });

        self.cur_bb = check_rhs_zero_bb;
        let rhs_zero = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: rhs_zero,
            op: IrBinOp::Eq,
            operand_ty: ty,
            lhs: rhs,
            rhs: zero,
        });
        self.terminate(Terminator::Branch {
            cond: rhs_zero,
            then_bb: ok_bb,
            else_bb: non_zero_bb,
        });

        self.cur_bb = non_zero_bb;
        let lhs_pos = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: lhs_pos,
            op: IrBinOp::Gt,
            operand_ty: ty,
            lhs,
            rhs: zero,
        });
        self.terminate(Terminator::Branch {
            cond: lhs_pos,
            then_bb: lhs_pos_bb,
            else_bb: lhs_neg_bb,
        });

        // lhs > 0
        self.cur_bb = lhs_pos_bb;
        let rhs_pos1 = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: rhs_pos1,
            op: IrBinOp::Gt,
            operand_ty: ty,
            lhs: rhs,
            rhs: zero,
        });
        self.terminate(Terminator::Branch {
            cond: rhs_pos1,
            then_bb: pp_bb,
            else_bb: pn_bb,
        });

        // lhs > 0, rhs > 0: trap if lhs > MAX / rhs
        self.cur_bb = pp_bb;
        let lim_pp = self.new_local(ty);
        self.emit(IrInst::BinOp {
            dst: lim_pp,
            op: IrBinOp::Div,
            operand_ty: ty,
            lhs: max_v,
            rhs,
        });
        let ov_pp = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: ov_pp,
            op: IrBinOp::Gt,
            operand_ty: ty,
            lhs,
            rhs: lim_pp,
        });
        self.terminate(Terminator::Branch {
            cond: ov_pp,
            then_bb: trap_bb,
            else_bb: ok_bb,
        });

        // lhs > 0, rhs < 0: trap if rhs < MIN / lhs
        self.cur_bb = pn_bb;
        let lim_pn = self.new_local(ty);
        self.emit(IrInst::BinOp {
            dst: lim_pn,
            op: IrBinOp::Div,
            operand_ty: ty,
            lhs: min_v,
            rhs: lhs,
        });
        let ov_pn = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: ov_pn,
            op: IrBinOp::Lt,
            operand_ty: ty,
            lhs: rhs,
            rhs: lim_pn,
        });
        self.terminate(Terminator::Branch {
            cond: ov_pn,
            then_bb: trap_bb,
            else_bb: ok_bb,
        });

        // lhs < 0
        self.cur_bb = lhs_neg_bb;
        let rhs_pos2 = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: rhs_pos2,
            op: IrBinOp::Gt,
            operand_ty: ty,
            lhs: rhs,
            rhs: zero,
        });
        self.terminate(Terminator::Branch {
            cond: rhs_pos2,
            then_bb: np_bb,
            else_bb: nn_bb,
        });

        // lhs < 0, rhs > 0: trap if lhs < MIN / rhs
        self.cur_bb = np_bb;
        let lim_np = self.new_local(ty);
        self.emit(IrInst::BinOp {
            dst: lim_np,
            op: IrBinOp::Div,
            operand_ty: ty,
            lhs: min_v,
            rhs,
        });
        let ov_np = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: ov_np,
            op: IrBinOp::Lt,
            operand_ty: ty,
            lhs,
            rhs: lim_np,
        });
        self.terminate(Terminator::Branch {
            cond: ov_np,
            then_bb: trap_bb,
            else_bb: ok_bb,
        });

        // lhs < 0, rhs < 0: trap if lhs < MAX / rhs (safe since MAX > 0 and rhs <= -1)
        self.cur_bb = nn_bb;
        let lim_nn = self.new_local(ty);
        self.emit(IrInst::BinOp {
            dst: lim_nn,
            op: IrBinOp::Div,
            operand_ty: ty,
            lhs: max_v,
            rhs,
        });
        let ov_nn = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: ov_nn,
            op: IrBinOp::Lt,
            operand_ty: ty,
            lhs,
            rhs: lim_nn,
        });
        self.terminate(Terminator::Branch {
            cond: ov_nn,
            then_bb: trap_bb,
            else_bb: ok_bb,
        });

        self.cur_bb = trap_bb;
        self.terminate_trap("integer overflow in mul");

        self.cur_bb = ok_bb;
        self.emit(IrInst::BinOp {
            dst,
            op: IrBinOp::Mul,
            operand_ty: ty,
            lhs,
            rhs,
        });
    }

    pub(crate) fn lower_expr(&mut self, expr: &TypedExpr) -> Option<LocalId> {
        let prev_loc = self.cur_loc;
        if let Some(loc) = self.module.intern_span(expr.span) {
            self.cur_loc = Some(loc);
        }
        let res = self.lower_expr_inner(expr);
        self.cur_loc = prev_loc;
        res
    }

    fn lower_expr_inner(&mut self, expr: &TypedExpr) -> Option<LocalId> {
        let ir_ty = self.module.lower_ty(&expr.ty);
        match &expr.kind {
            TypedExprKind::UnitLit | TypedExprKind::Error => None,
            TypedExprKind::IntLit(v) => Some(self.emit_int_const(ir_ty, *v)),
            TypedExprKind::FloatLit(v) => {
                let dst = self.new_local(ir_ty);
                match ir_ty {
                    IrType::F32 => self.emit(IrInst::ConstF32 {
                        dst,
                        val: *v as f32,
                    }),
                    _ => self.emit(IrInst::ConstF64 { dst, val: *v }),
                }
                Some(dst)
            }
            TypedExprKind::CharLit(c) => {
                let dst = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst,
                    val: *c as i32,
                });
                Some(dst)
            }
            TypedExprKind::BoolLit(v) => {
                let dst = self.new_local(IrType::Bool);
                self.emit(IrInst::ConstBool { dst, val: *v });
                Some(dst)
            }
            TypedExprKind::StringLit(s) => {
                let str_id = self.module.intern_string(s);
                let dst = self.new_local(IrType::StringPtr);
                self.emit(IrInst::ConstStr { dst, str_id });
                Some(dst)
            }
            TypedExprKind::StringInterp { parts } => {
                // Single-buffer FBIP string interpolation: allocate ONE capacity-hinted buffer and append in-place.
                let est_cap: i64 = parts
                    .iter()
                    .map(|p| match p {
                        TypedInterpPart::Literal(s) => s.len() as i64,
                        TypedInterpPart::ShowExpr(_) => 16,
                    })
                    .sum::<i64>()
                    .max(16);
                let cap_local = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: cap_local,
                    val: est_cap,
                });
                let buf = self.new_local(IrType::StringPtr);
                self.emit(IrInst::StringWithCapacity {
                    dst: buf,
                    cap: cap_local,
                });
                for part in parts {
                    match part {
                        TypedInterpPart::Literal(lit) => {
                            if lit.is_empty() {
                                continue;
                            }
                            let str_id = self.module.intern_string(lit);
                            let s_lit = self.new_local(IrType::StringPtr);
                            self.emit(IrInst::ConstStr { dst: s_lit, str_id });
                            self.emit(IrInst::StringAppend {
                                dst: buf,
                                base: buf,
                                suffix: s_lit,
                            });
                        }
                        TypedInterpPart::ShowExpr(se) => {
                            let s_val = self.lower_expr(se).expect("show expr string");
                            self.emit(IrInst::StringAppend {
                                dst: buf,
                                base: buf,
                                suffix: s_val,
                            });
                        }
                    }
                }
                Some(buf)
            }
            TypedExprKind::Var(name) => {
                if ir_ty == IrType::Unit {
                    None
                } else if let Some((sid, fields)) = self.lookup_scalar_struct(name) {
                    let dst = self.new_local(IrType::StructPtr(sid));
                    self.emit(IrInst::StructNew {
                        dst,
                        struct_id: sid,
                        fields,
                    });
                    Some(dst)
                } else {
                    Some(self.lookup_var(name))
                }
            }
            TypedExprKind::FnRef(fn_id) => {
                let dst = self.new_local(IrType::FnPtr);
                self.emit(IrInst::FnMake {
                    dst,
                    func: FuncId(fn_id.0 as u32),
                });
                Some(dst)
            }
            TypedExprKind::ClosureNew {
                env_type_id,
                captures,
                ..
            } => {
                let sid = StructId(env_type_id.0 as u32);
                let mut field_locals = Vec::with_capacity(captures.len());
                for c in captures {
                    let l = self
                        .lower_expr(c)
                        .unwrap_or_else(|| self.new_local(IrType::Unit));
                    field_locals.push(l);
                }
                let dst = self.new_local(IrType::StructPtr(sid));
                self.emit(IrInst::StructNew {
                    dst,
                    struct_id: sid,
                    fields: field_locals,
                });
                Some(dst)
            }
            TypedExprKind::ClosureCall { fn_id, env, args } => {
                let env_local = self.lower_expr(env).expect("closure env local");
                let mut arg_locals = Vec::with_capacity(args.len() + 1);
                arg_locals.push(env_local);
                for a in args {
                    let v = self.lower_expr(a);
                    if self.cur_block_terminated() {
                        return None;
                    }
                    if let Some(l) = v {
                        arg_locals.push(l);
                    }
                }
                let res = self.lower_call_with_effects(FuncId(fn_id.0 as u32), arg_locals, ir_ty);
                if expr.ty == Ty::Never && !self.cur_block_terminated() {
                    self.terminate(Terminator::Unreachable);
                    return None;
                }
                res
            }
            TypedExprKind::ClosureErase {
                env_type_id,
                fn_id,
                closure,
            } => {
                if let Some(sl) = self.module.structs.get_mut(env_type_id.0) {
                    sl.is_closure_env = true;
                }
                let env_local = self.lower_expr(closure).expect("erased closure env local");
                let dst = self.new_local(IrType::FnPtr);
                self.emit(IrInst::ClosureMake {
                    dst,
                    func: FuncId(fn_id.0 as u32),
                    env: env_local,
                });
                Some(dst)
            }
            TypedExprKind::CallIndirect(ci) => {
                let callee_local = self.lower_expr(&ci.callee).expect("indirect callee local");
                let mut arg_locals = Vec::with_capacity(ci.args.len());
                let mut arg_tys = Vec::with_capacity(ci.param_tys.len());
                for (a, pty) in ci.args.iter().zip(ci.param_tys.iter()) {
                    let v = self.lower_expr(a);
                    if self.cur_block_terminated() {
                        return None;
                    }
                    let pir = self.module.lower_ty(pty);
                    if pir != IrType::Unit {
                        if let Some(l) = v {
                            arg_locals.push(l);
                            arg_tys.push(pir);
                        }
                    }
                }
                let ret_ir = self.module.lower_ty(&ci.ret_ty);
                let dst = if ret_ir == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(ret_ir))
                };
                self.emit(IrInst::CallIndirect {
                    dst,
                    callee: callee_local,
                    args: arg_locals,
                    arg_tys,
                    ret_ty: ret_ir,
                });
                if expr.ty == Ty::Never && !self.cur_block_terminated() {
                    self.terminate(Terminator::Unreachable);
                    return None;
                }
                dst
            }
            TypedExprKind::Tuple(elems) => {
                let IrType::StructPtr(sid) = ir_ty else {
                    return None;
                };
                let mut field_locals = Vec::with_capacity(elems.len());
                for e in elems {
                    let l = self
                        .lower_expr(e)
                        .unwrap_or_else(|| self.new_local(IrType::Unit));
                    field_locals.push(l);
                }
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::StructNew {
                    dst,
                    struct_id: sid,
                    fields: field_locals,
                });
                Some(dst)
            }
            TypedExprKind::NominalTuple { type_id, fields } => {
                let sid = StructId(type_id.0 as u32);
                let mut field_locals = Vec::with_capacity(fields.len());
                for fe in fields {
                    let l = self
                        .lower_expr(fe)
                        .unwrap_or_else(|| self.new_local(IrType::Unit));
                    field_locals.push(l);
                }
                let dst = self.new_local(IrType::StructPtr(sid));
                self.emit(IrInst::StructNew {
                    dst,
                    struct_id: sid,
                    fields: field_locals,
                });
                Some(dst)
            }
            TypedExprKind::ArrayLit { elems, is_vec } => {
                let mut elem_locals = Vec::with_capacity(elems.len());
                for e in elems {
                    let l = self
                        .lower_expr(e)
                        .unwrap_or_else(|| self.new_local(IrType::Unit));
                    elem_locals.push(l);
                }
                if *is_vec {
                    let elem_ty = match &expr.ty {
                        Ty::Vec(et) => self.module.lower_ty(et),
                        _ => IrType::I64,
                    };
                    let dst = self.new_local(IrType::VecPtr);
                    if elem_locals.is_empty() {
                        self.emit(IrInst::VecNew { dst, elem_ty });
                    } else {
                        self.emit(IrInst::VecFromElems {
                            dst,
                            elem_ty,
                            elems: elem_locals,
                        });
                    }
                    Some(dst)
                } else {
                    let IrType::InlineArray(layout_id) = ir_ty else {
                        unreachable!("non-vec ArrayLit has InlineArray IR type");
                    };
                    let dst = self.new_local(ir_ty);
                    self.emit(IrInst::InlineArrayNew {
                        dst,
                        layout_id,
                        elems: elem_locals,
                        heap: false,
                    });
                    Some(dst)
                }
            }
            TypedExprKind::Index { base, index } => {
                let base_local = self.lower_expr(base).expect("collection base");
                let idx_ty = self.module.lower_ty(&index.ty);
                let idx_local = self.lower_expr(index).expect("collection index");
                if ir_ty == IrType::Unit {
                    return None;
                }
                let dst = self.new_local(ir_ty);
                if matches!(base.ty, Ty::Slice(_)) {
                    self.emit(IrInst::SliceGetRaw {
                        dst,
                        slice: base_local,
                        index: idx_local,
                        index_ty: idx_ty,
                        elem_ty: ir_ty,
                    });
                } else {
                    self.emit(IrInst::VecGetRaw {
                        dst,
                        vec: base_local,
                        index: idx_local,
                        index_ty: idx_ty,
                        elem_ty: ir_ty,
                    });
                }
                Some(dst)
            }
            TypedExprKind::Range {
                start,
                end,
                inclusive,
            } => {
                let IrType::StructPtr(sid) = ir_ty else {
                    return None;
                };
                let s = self.lower_expr(start).expect("range start");
                let e = self.lower_expr(end).expect("range end");
                let inc = self.new_local(IrType::Bool);
                self.emit(IrInst::ConstBool {
                    dst: inc,
                    val: *inclusive,
                });
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::StructNew {
                    dst,
                    struct_id: sid,
                    fields: vec![s, e, inc],
                });
                Some(dst)
            }
            TypedExprKind::RangeFrom { start } => {
                let IrType::StructPtr(sid) = ir_ty else {
                    return None;
                };
                let s = self.lower_expr(start).expect("range_from start");
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::StructNew {
                    dst,
                    struct_id: sid,
                    fields: vec![s],
                });
                Some(dst)
            }
            TypedExprKind::EnumCtor { enum_id, tag, args } => {
                let eid = EnumId(enum_id.0 as u32);
                let mut payload_locals = Vec::with_capacity(args.len());
                for a in args {
                    let l = self
                        .lower_expr(a)
                        .unwrap_or_else(|| self.new_local(IrType::Unit));
                    payload_locals.push(l);
                }
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::EnumNew {
                    dst,
                    enum_id: eid,
                    tag: *tag,
                    payloads: payload_locals,
                });
                Some(dst)
            }
            TypedExprKind::OptionSome(inner) => {
                let eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option lowers to EnumPtr or EnumScalar"),
                };
                let val = self
                    .lower_expr(inner)
                    .unwrap_or_else(|| self.new_local(IrType::Unit));
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::EnumNew {
                    dst,
                    enum_id: eid,
                    tag: OPTION_TAG_SOME,
                    payloads: vec![val],
                });
                Some(dst)
            }
            TypedExprKind::OptionNone => {
                let eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option lowers to EnumPtr or EnumScalar"),
                };
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::EnumNew {
                    dst,
                    enum_id: eid,
                    tag: OPTION_TAG_NONE,
                    payloads: vec![],
                });
                Some(dst)
            }
            TypedExprKind::ResultOk(inner) => {
                let eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result lowers to EnumPtr or EnumScalar"),
                };
                let inner_ty = self.module.lower_ty(&inner.ty);
                let val = self.lower_expr(inner);
                let payloads = if inner_ty == IrType::Unit {
                    vec![]
                } else {
                    vec![val.unwrap_or_else(|| self.new_local(inner_ty))]
                };
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::EnumNew {
                    dst,
                    enum_id: eid,
                    tag: RESULT_TAG_OK,
                    payloads,
                });
                Some(dst)
            }
            TypedExprKind::ResultErr(inner) => {
                let eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result lowers to EnumPtr or EnumScalar"),
                };
                let inner_ty = self.module.lower_ty(&inner.ty);
                let val = self.lower_expr(inner);
                let payloads = if inner_ty == IrType::Unit {
                    vec![]
                } else {
                    vec![val.unwrap_or_else(|| self.new_local(inner_ty))]
                };
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::EnumNew {
                    dst,
                    enum_id: eid,
                    tag: RESULT_TAG_ERR,
                    payloads,
                });
                Some(dst)
            }
            TypedExprKind::ResultOrFail { res, ok_ty, err_ty } => {
                let res_ir_ty = self.module.lower_ty(&res.ty);
                let res_val = self.lower_expr(res).expect("Result.or_fail argument");
                let eid = match res_ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result.or_fail scrutinee is Result enum"),
                };
                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: eid,
                    base: res_val,
                });
                let zero = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: zero,
                    val: RESULT_TAG_OK as i32,
                });
                let is_ok = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_ok,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: zero,
                });
                let ok_bb = self.new_block();
                let err_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_ok,
                    then_bb: ok_bb,
                    else_bb: err_bb,
                });

                self.cur_bb = err_bb;
                let err_ir = self.module.lower_ty(err_ty);
                let err_local = if err_ir == IrType::Unit {
                    None
                } else {
                    let l = self.new_local(err_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: l,
                        base: res_val,
                        enum_id: eid,
                        tag: RESULT_TAG_ERR,
                        field_idx: 0,
                    });
                    Some(l)
                };
                self.emit_raise_failed(err_ty, err_local);

                self.cur_bb = ok_bb;
                let ok_ir = self.module.lower_ty(ok_ty);
                if ok_ir == IrType::Unit {
                    None
                } else {
                    let l = self.new_local(ok_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: l,
                        base: res_val,
                        enum_id: eid,
                        tag: RESULT_TAG_OK,
                        field_idx: 0,
                    });
                    Some(l)
                }
            }
            TypedExprKind::OptionOkOr {
                opt,
                err,
                ok_ty,
                err_ty,
            } => {
                let opt_ir_ty = self.module.lower_ty(&opt.ty);
                let opt_val = self.lower_expr(opt).expect("Option.ok_or opt argument");
                let err_val = self.lower_expr(err);
                let opt_eid = match opt_ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option.ok_or scrutinee is Option enum"),
                };
                let ok_ir = self.module.lower_ty(ok_ty);
                let err_ir = self.module.lower_ty(err_ty);
                let res_eid = self.module.intern_result_enum(ok_ir, err_ir);
                let res_ir_ty = if self.module.enum_unit_only[res_eid.0 as usize] {
                    IrType::EnumScalar(res_eid)
                } else {
                    IrType::EnumPtr(res_eid)
                };
                let res_local = self.new_local(res_ir_ty);

                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: opt_eid,
                    base: opt_val,
                });
                let some_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: some_tag,
                    val: OPTION_TAG_SOME as i32,
                });
                let is_some = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_some,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: some_tag,
                });
                let some_bb = self.new_block();
                let none_bb = self.new_block();
                let join_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_some,
                    then_bb: some_bb,
                    else_bb: none_bb,
                });

                self.cur_bb = some_bb;
                let ok_payloads = if ok_ir == IrType::Unit {
                    Vec::new()
                } else {
                    let v = self.new_local(ok_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: v,
                        base: opt_val,
                        enum_id: opt_eid,
                        tag: OPTION_TAG_SOME,
                        field_idx: 0,
                    });
                    vec![v]
                };
                self.emit(IrInst::EnumNew {
                    dst: res_local,
                    enum_id: res_eid,
                    tag: RESULT_TAG_OK,
                    payloads: ok_payloads,
                });
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = none_bb;
                let err_payloads = err_val.into_iter().collect();
                self.emit(IrInst::EnumNew {
                    dst: res_local,
                    enum_id: res_eid,
                    tag: RESULT_TAG_ERR,
                    payloads: err_payloads,
                });
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = join_bb;
                Some(res_local)
            }
            TypedExprKind::OptionGetOr {
                opt,
                default,
                inner_ty,
            } => {
                let opt_ir_ty = self.module.lower_ty(&opt.ty);
                let opt_val = self.lower_expr(opt).expect("Option.get_or opt argument");
                let default_val = self.lower_expr(default);
                let opt_eid = match opt_ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option.get_or scrutinee is Option enum"),
                };
                let inner_ir = self.module.lower_ty(inner_ty);
                let res_local = if inner_ir == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(inner_ir))
                };

                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: opt_eid,
                    base: opt_val,
                });
                let some_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: some_tag,
                    val: OPTION_TAG_SOME as i32,
                });
                let is_some = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_some,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: some_tag,
                });
                let some_bb = self.new_block();
                let none_bb = self.new_block();
                let join_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_some,
                    then_bb: some_bb,
                    else_bb: none_bb,
                });

                self.cur_bb = some_bb;
                if let Some(res) = res_local {
                    self.emit(IrInst::EnumPayloadGet {
                        dst: res,
                        base: opt_val,
                        enum_id: opt_eid,
                        tag: OPTION_TAG_SOME,
                        field_idx: 0,
                    });
                }
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = none_bb;
                if let (Some(res), Some(def)) = (res_local, default_val) {
                    self.emit(IrInst::Copy { dst: res, src: def });
                }
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = join_bb;
                res_local
            }
            TypedExprKind::OptionGetOrElse {
                opt,
                fallback,
                inner_ty,
            } => {
                let opt_ir_ty = self.module.lower_ty(&opt.ty);
                let opt_val = self
                    .lower_expr(opt)
                    .expect("Option.get_or_else opt argument");
                let opt_eid = match opt_ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option.get_or_else scrutinee is Option enum"),
                };
                let inner_ir = self.module.lower_ty(inner_ty);
                let res_local = if inner_ir == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(inner_ir))
                };

                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: opt_eid,
                    base: opt_val,
                });
                let some_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: some_tag,
                    val: OPTION_TAG_SOME as i32,
                });
                let is_some = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_some,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: some_tag,
                });
                let some_bb = self.new_block();
                let none_bb = self.new_block();
                let join_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_some,
                    then_bb: some_bb,
                    else_bb: none_bb,
                });

                self.cur_bb = some_bb;
                if let Some(res) = res_local {
                    self.emit(IrInst::EnumPayloadGet {
                        dst: res,
                        base: opt_val,
                        enum_id: opt_eid,
                        tag: OPTION_TAG_SOME,
                        field_idx: 0,
                    });
                }
                self.terminate(Terminator::Jump { target: join_bb });

                // Lazily evaluate fallback ONLY in the `None` branch.
                self.cur_bb = none_bb;
                let fb_val = self.lower_closure_block(&fallback.body);
                if let (Some(res), Some(v)) = (res_local, fb_val) {
                    self.emit(IrInst::Copy { dst: res, src: v });
                }
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = join_bb;
                res_local
            }
            TypedExprKind::OptionAndThen { opt, f, .. } => {
                let opt_ir_ty = self.module.lower_ty(&opt.ty);
                let opt_val = self.lower_expr(opt).expect("Option.and_then opt argument");
                let opt_eid = match opt_ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option.and_then scrutinee is Option enum"),
                };
                let out_eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option.and_then return type is Option enum"),
                };
                let inner_ty = match &opt.ty {
                    Ty::Option(inner) => inner.as_ref(),
                    _ => unreachable!("Option.and_then scrutinee has Option type"),
                };
                let inner_ir = self.module.lower_ty(inner_ty);
                let res_local = self.new_local(ir_ty);

                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: opt_eid,
                    base: opt_val,
                });
                let some_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: some_tag,
                    val: OPTION_TAG_SOME as i32,
                });
                let is_some = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_some,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: some_tag,
                });
                let some_bb = self.new_block();
                let none_bb = self.new_block();
                let join_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_some,
                    then_bb: some_bb,
                    else_bb: none_bb,
                });

                self.cur_bb = some_bb;
                self.push_scope();
                if inner_ir != IrType::Unit {
                    let inner_local = self.new_local(inner_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: inner_local,
                        base: opt_val,
                        enum_id: opt_eid,
                        tag: OPTION_TAG_SOME,
                        field_idx: 0,
                    });
                    if let Some((pname, _)) = f.params.first()
                        && pname != "_"
                    {
                        self.bind_var(pname.clone(), inner_local);
                    }
                }
                let mapped = self.lower_closure_block(&f.body);
                self.pop_scope();
                if let Some(v) = mapped {
                    self.emit(IrInst::Copy {
                        dst: res_local,
                        src: v,
                    });
                }
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = none_bb;
                self.emit(IrInst::EnumNew {
                    dst: res_local,
                    enum_id: out_eid,
                    tag: OPTION_TAG_NONE,
                    payloads: vec![],
                });
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = join_bb;
                Some(res_local)
            }
            TypedExprKind::ResultGetOr {
                res,
                default,
                ok_ty,
                ..
            } => {
                let res_ir_ty = self.module.lower_ty(&res.ty);
                let res_val = self.lower_expr(res).expect("Result.get_or res argument");
                let default_val = self.lower_expr(default);
                let res_eid = match res_ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result.get_or scrutinee is Result enum"),
                };
                let ok_ir = self.module.lower_ty(ok_ty);
                let res_local = if ok_ir == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(ok_ir))
                };

                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: res_eid,
                    base: res_val,
                });
                let ok_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: ok_tag,
                    val: RESULT_TAG_OK as i32,
                });
                let is_ok = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_ok,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: ok_tag,
                });
                let ok_bb = self.new_block();
                let err_bb = self.new_block();
                let join_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_ok,
                    then_bb: ok_bb,
                    else_bb: err_bb,
                });

                self.cur_bb = ok_bb;
                if let Some(dst) = res_local {
                    self.emit(IrInst::EnumPayloadGet {
                        dst,
                        base: res_val,
                        enum_id: res_eid,
                        tag: RESULT_TAG_OK,
                        field_idx: 0,
                    });
                }
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = err_bb;
                if let (Some(dst), Some(def)) = (res_local, default_val) {
                    self.emit(IrInst::Copy { dst, src: def });
                }
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = join_bb;
                res_local
            }
            TypedExprKind::ResultGetOrElse {
                res,
                fallback,
                ok_ty,
                err_ty,
            } => {
                let res_ir_ty = self.module.lower_ty(&res.ty);
                let res_val = self
                    .lower_expr(res)
                    .expect("Result.get_or_else res argument");
                let res_eid = match res_ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result.get_or_else scrutinee is Result enum"),
                };
                let ok_ir = self.module.lower_ty(ok_ty);
                let err_ir = self.module.lower_ty(err_ty);
                let res_local = if ok_ir == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(ok_ir))
                };

                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: res_eid,
                    base: res_val,
                });
                let ok_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: ok_tag,
                    val: RESULT_TAG_OK as i32,
                });
                let is_ok = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_ok,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: ok_tag,
                });
                let ok_bb = self.new_block();
                let err_bb = self.new_block();
                let join_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_ok,
                    then_bb: ok_bb,
                    else_bb: err_bb,
                });

                self.cur_bb = ok_bb;
                if let Some(dst) = res_local {
                    self.emit(IrInst::EnumPayloadGet {
                        dst,
                        base: res_val,
                        enum_id: res_eid,
                        tag: RESULT_TAG_OK,
                        field_idx: 0,
                    });
                }
                self.terminate(Terminator::Jump { target: join_bb });

                // Lazily extract the `Err` payload and evaluate fallback ONLY in the `Err` branch.
                self.cur_bb = err_bb;
                self.push_scope();
                if err_ir != IrType::Unit {
                    let err_local = self.new_local(err_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: err_local,
                        base: res_val,
                        enum_id: res_eid,
                        tag: RESULT_TAG_ERR,
                        field_idx: 0,
                    });
                    if let Some((pname, _)) = fallback.params.first()
                        && pname != "_"
                    {
                        self.bind_var(pname.clone(), err_local);
                    }
                }
                let fb_val = self.lower_closure_block(&fallback.body);
                self.pop_scope();
                if let (Some(dst), Some(v)) = (res_local, fb_val) {
                    self.emit(IrInst::Copy { dst, src: v });
                }
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = join_bb;
                res_local
            }
            TypedExprKind::ResultAndThen { res, f, err_ty, .. } => {
                let res_ir_ty = self.module.lower_ty(&res.ty);
                let res_val = self.lower_expr(res).expect("Result.and_then res argument");
                let in_eid = match res_ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result.and_then scrutinee is Result enum"),
                };
                let out_eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result.and_then return type is Result enum"),
                };
                let ok_ty = match &res.ty {
                    Ty::Result(ok, _) => ok.as_ref(),
                    _ => unreachable!("Result.and_then scrutinee has Result type"),
                };
                let ok_ir = self.module.lower_ty(ok_ty);
                let err_ir = self.module.lower_ty(err_ty);
                let res_local = self.new_local(ir_ty);

                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: in_eid,
                    base: res_val,
                });
                let ok_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: ok_tag,
                    val: RESULT_TAG_OK as i32,
                });
                let is_ok = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_ok,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: ok_tag,
                });
                let ok_bb = self.new_block();
                let err_bb = self.new_block();
                let join_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_ok,
                    then_bb: ok_bb,
                    else_bb: err_bb,
                });

                self.cur_bb = ok_bb;
                self.push_scope();
                if ok_ir != IrType::Unit {
                    let ok_local = self.new_local(ok_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: ok_local,
                        base: res_val,
                        enum_id: in_eid,
                        tag: RESULT_TAG_OK,
                        field_idx: 0,
                    });
                    if let Some((pname, _)) = f.params.first()
                        && pname != "_"
                    {
                        self.bind_var(pname.clone(), ok_local);
                    }
                }
                let mapped = self.lower_closure_block(&f.body);
                self.pop_scope();
                if let Some(v) = mapped {
                    self.emit(IrInst::Copy {
                        dst: res_local,
                        src: v,
                    });
                }
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = err_bb;
                let err_args = if err_ir != IrType::Unit {
                    let err_local = self.new_local(err_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: err_local,
                        base: res_val,
                        enum_id: in_eid,
                        tag: RESULT_TAG_ERR,
                        field_idx: 0,
                    });
                    vec![err_local]
                } else {
                    vec![]
                };
                self.emit(IrInst::EnumNew {
                    dst: res_local,
                    enum_id: out_eid,
                    tag: RESULT_TAG_ERR,
                    payloads: err_args,
                });
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = join_bb;
                Some(res_local)
            }
            TypedExprKind::ResultMapErr {
                res,
                f,
                ok_ty,
                out_err_ty,
            } => {
                let res_ir_ty = self.module.lower_ty(&res.ty);
                let res_val = self.lower_expr(res).expect("Result.map_err res argument");
                let in_eid = match res_ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result.map_err scrutinee is Result enum"),
                };
                let out_eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result.map_err return type is Result enum"),
                };
                let in_err_ty = match &res.ty {
                    Ty::Result(_, e) => e.as_ref(),
                    _ => unreachable!("Result.map_err scrutinee has Result type"),
                };
                let ok_ir = self.module.lower_ty(ok_ty);
                let in_err_ir = self.module.lower_ty(in_err_ty);
                let out_err_ir = self.module.lower_ty(out_err_ty);
                let res_local = self.new_local(ir_ty);

                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: in_eid,
                    base: res_val,
                });
                let ok_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: ok_tag,
                    val: RESULT_TAG_OK as i32,
                });
                let is_ok = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_ok,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: ok_tag,
                });
                let ok_bb = self.new_block();
                let err_bb = self.new_block();
                let join_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_ok,
                    then_bb: ok_bb,
                    else_bb: err_bb,
                });

                self.cur_bb = ok_bb;
                let ok_payloads = if ok_ir != IrType::Unit {
                    let ok_local = self.new_local(ok_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: ok_local,
                        base: res_val,
                        enum_id: in_eid,
                        tag: RESULT_TAG_OK,
                        field_idx: 0,
                    });
                    vec![ok_local]
                } else {
                    Vec::new()
                };
                self.emit(IrInst::EnumNew {
                    dst: res_local,
                    enum_id: out_eid,
                    tag: RESULT_TAG_OK,
                    payloads: ok_payloads,
                });
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = err_bb;
                self.push_scope();
                if in_err_ir != IrType::Unit {
                    let err_local = self.new_local(in_err_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: err_local,
                        base: res_val,
                        enum_id: in_eid,
                        tag: RESULT_TAG_ERR,
                        field_idx: 0,
                    });
                    if let Some((pname, _)) = f.params.first()
                        && pname != "_"
                    {
                        self.bind_var(pname.clone(), err_local);
                    }
                }
                let mapped_err = self.lower_closure_block(&f.body);
                self.pop_scope();
                if !self.cur_block_terminated() {
                    let err_payloads = if out_err_ir != IrType::Unit {
                        mapped_err.into_iter().collect()
                    } else {
                        Vec::new()
                    };
                    self.emit(IrInst::EnumNew {
                        dst: res_local,
                        enum_id: out_eid,
                        tag: RESULT_TAG_ERR,
                        payloads: err_payloads,
                    });
                    self.terminate(Terminator::Jump { target: join_bb });
                }

                self.cur_bb = join_bb;
                Some(res_local)
            }
            TypedExprKind::OptionMap { opt, f, out_ty } => {
                let opt_ir_ty = self.module.lower_ty(&opt.ty);
                let opt_val = self.lower_expr(opt).expect("Option.map opt argument");
                let opt_eid = match opt_ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option.map scrutinee is Option enum"),
                };
                let out_eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option.map return type is Option enum"),
                };
                let inner_ty = match &opt.ty {
                    Ty::Option(inner) => inner.as_ref(),
                    _ => unreachable!("Option.map scrutinee has Option type"),
                };
                let inner_ir = self.module.lower_ty(inner_ty);
                let out_ir = self.module.lower_ty(out_ty);
                let res_local = self.new_local(ir_ty);

                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: opt_eid,
                    base: opt_val,
                });
                let some_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: some_tag,
                    val: OPTION_TAG_SOME as i32,
                });
                let is_some = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_some,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: some_tag,
                });
                let some_bb = self.new_block();
                let none_bb = self.new_block();
                let join_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_some,
                    then_bb: some_bb,
                    else_bb: none_bb,
                });

                self.cur_bb = some_bb;
                self.push_scope();
                if inner_ir != IrType::Unit {
                    let inner_local = self.new_local(inner_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: inner_local,
                        base: opt_val,
                        enum_id: opt_eid,
                        tag: OPTION_TAG_SOME,
                        field_idx: 0,
                    });
                    if let Some((pname, _)) = f.params.first()
                        && pname != "_"
                    {
                        self.bind_var(pname.clone(), inner_local);
                    }
                }
                let mapped = self.lower_closure_block(&f.body);
                self.pop_scope();
                if !self.cur_block_terminated() {
                    let payloads = if out_ir != IrType::Unit {
                        mapped.into_iter().collect()
                    } else {
                        Vec::new()
                    };
                    self.emit(IrInst::EnumNew {
                        dst: res_local,
                        enum_id: out_eid,
                        tag: OPTION_TAG_SOME,
                        payloads,
                    });
                    self.terminate(Terminator::Jump { target: join_bb });
                }

                self.cur_bb = none_bb;
                self.emit(IrInst::EnumNew {
                    dst: res_local,
                    enum_id: out_eid,
                    tag: OPTION_TAG_NONE,
                    payloads: vec![],
                });
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = join_bb;
                Some(res_local)
            }
            TypedExprKind::ResultMap {
                res,
                f,
                out_ok_ty,
                err_ty,
            } => {
                let res_ir_ty = self.module.lower_ty(&res.ty);
                let res_val = self.lower_expr(res).expect("Result.map res argument");
                let in_eid = match res_ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result.map scrutinee is Result enum"),
                };
                let out_eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result.map return type is Result enum"),
                };
                let in_ok_ty = match &res.ty {
                    Ty::Result(ok, _) => ok.as_ref(),
                    _ => unreachable!("Result.map scrutinee has Result type"),
                };
                let in_ok_ir = self.module.lower_ty(in_ok_ty);
                let out_ok_ir = self.module.lower_ty(out_ok_ty);
                let err_ir = self.module.lower_ty(err_ty);
                let res_local = self.new_local(ir_ty);

                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: in_eid,
                    base: res_val,
                });
                let ok_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: ok_tag,
                    val: RESULT_TAG_OK as i32,
                });
                let is_ok = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_ok,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: ok_tag,
                });
                let ok_bb = self.new_block();
                let err_bb = self.new_block();
                let join_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_ok,
                    then_bb: ok_bb,
                    else_bb: err_bb,
                });

                self.cur_bb = ok_bb;
                self.push_scope();
                if in_ok_ir != IrType::Unit {
                    let ok_local = self.new_local(in_ok_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: ok_local,
                        base: res_val,
                        enum_id: in_eid,
                        tag: RESULT_TAG_OK,
                        field_idx: 0,
                    });
                    if let Some((pname, _)) = f.params.first()
                        && pname != "_"
                    {
                        self.bind_var(pname.clone(), ok_local);
                    }
                }
                let mapped_ok = self.lower_closure_block(&f.body);
                self.pop_scope();
                if !self.cur_block_terminated() {
                    let ok_payloads = if out_ok_ir != IrType::Unit {
                        mapped_ok.into_iter().collect()
                    } else {
                        Vec::new()
                    };
                    self.emit(IrInst::EnumNew {
                        dst: res_local,
                        enum_id: out_eid,
                        tag: RESULT_TAG_OK,
                        payloads: ok_payloads,
                    });
                    self.terminate(Terminator::Jump { target: join_bb });
                }

                self.cur_bb = err_bb;
                let err_payloads = if err_ir != IrType::Unit {
                    let err_local = self.new_local(err_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: err_local,
                        base: res_val,
                        enum_id: in_eid,
                        tag: RESULT_TAG_ERR,
                        field_idx: 0,
                    });
                    vec![err_local]
                } else {
                    Vec::new()
                };
                self.emit(IrInst::EnumNew {
                    dst: res_local,
                    enum_id: out_eid,
                    tag: RESULT_TAG_ERR,
                    payloads: err_payloads,
                });
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = join_bb;
                Some(res_local)
            }
            TypedExprKind::OptionOrElse {
                opt,
                fallback,
                inner_ty,
            } => {
                let opt_ir_ty = self.module.lower_ty(&opt.ty);
                let opt_val = self.lower_expr(opt).expect("Option.or_else opt argument");
                let opt_eid = match opt_ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option.or_else scrutinee is Option enum"),
                };
                let out_eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option.or_else return type is Option enum"),
                };
                let inner_ir = self.module.lower_ty(inner_ty);
                let res_local = self.new_local(ir_ty);

                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: opt_eid,
                    base: opt_val,
                });
                let some_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: some_tag,
                    val: OPTION_TAG_SOME as i32,
                });
                let is_some = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_some,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: some_tag,
                });
                let some_bb = self.new_block();
                let none_bb = self.new_block();
                let join_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_some,
                    then_bb: some_bb,
                    else_bb: none_bb,
                });

                self.cur_bb = some_bb;
                let some_payloads = if inner_ir != IrType::Unit {
                    let inner_local = self.new_local(inner_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: inner_local,
                        base: opt_val,
                        enum_id: opt_eid,
                        tag: OPTION_TAG_SOME,
                        field_idx: 0,
                    });
                    vec![inner_local]
                } else {
                    Vec::new()
                };
                self.emit(IrInst::EnumNew {
                    dst: res_local,
                    enum_id: out_eid,
                    tag: OPTION_TAG_SOME,
                    payloads: some_payloads,
                });
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = none_bb;
                let fb_val = self.lower_closure_block(&fallback.body);
                if !self.cur_block_terminated() {
                    if let Some(v) = fb_val {
                        self.emit(IrInst::Copy {
                            dst: res_local,
                            src: v,
                        });
                    }
                    self.terminate(Terminator::Jump { target: join_bb });
                }

                self.cur_bb = join_bb;
                Some(res_local)
            }
            TypedExprKind::ResultOrElse {
                res,
                fallback,
                ok_ty,
                ..
            } => {
                let res_ir_ty = self.module.lower_ty(&res.ty);
                let res_val = self.lower_expr(res).expect("Result.or_else res argument");
                let in_eid = match res_ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result.or_else scrutinee is Result enum"),
                };
                let out_eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result.or_else return type is Result enum"),
                };
                let in_err_ty = match &res.ty {
                    Ty::Result(_, e) => e.as_ref(),
                    _ => unreachable!("Result.or_else scrutinee has Result type"),
                };
                let ok_ir = self.module.lower_ty(ok_ty);
                let in_err_ir = self.module.lower_ty(in_err_ty);
                let res_local = self.new_local(ir_ty);

                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: in_eid,
                    base: res_val,
                });
                let ok_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: ok_tag,
                    val: RESULT_TAG_OK as i32,
                });
                let is_ok = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_ok,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: ok_tag,
                });
                let ok_bb = self.new_block();
                let err_bb = self.new_block();
                let join_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_ok,
                    then_bb: ok_bb,
                    else_bb: err_bb,
                });

                self.cur_bb = ok_bb;
                let ok_payloads = if ok_ir != IrType::Unit {
                    let ok_local = self.new_local(ok_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: ok_local,
                        base: res_val,
                        enum_id: in_eid,
                        tag: RESULT_TAG_OK,
                        field_idx: 0,
                    });
                    vec![ok_local]
                } else {
                    Vec::new()
                };
                self.emit(IrInst::EnumNew {
                    dst: res_local,
                    enum_id: out_eid,
                    tag: RESULT_TAG_OK,
                    payloads: ok_payloads,
                });
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = err_bb;
                self.push_scope();
                if in_err_ir != IrType::Unit {
                    let err_local = self.new_local(in_err_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: err_local,
                        base: res_val,
                        enum_id: in_eid,
                        tag: RESULT_TAG_ERR,
                        field_idx: 0,
                    });
                    if let Some((pname, _)) = fallback.params.first()
                        && pname != "_"
                    {
                        self.bind_var(pname.clone(), err_local);
                    }
                }
                let fb_val = self.lower_closure_block(&fallback.body);
                self.pop_scope();
                if !self.cur_block_terminated() {
                    if let Some(v) = fb_val {
                        self.emit(IrInst::Copy {
                            dst: res_local,
                            src: v,
                        });
                    }
                    self.terminate(Terminator::Jump { target: join_bb });
                }

                self.cur_bb = join_bb;
                Some(res_local)
            }
            TypedExprKind::VecUpdate { vec, index, body } => {
                let elem_ty = match &vec.ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                self.lower_vec_update(vec, index, body, elem_ty, expr.span)
            }
            TypedExprKind::MapUpdate {
                map,
                key,
                default,
                body,
            } => {
                let (key_ty, val_gob_ty, val_ty) = match &map.ty {
                    Ty::Map(k, v) => (
                        self.module.lower_ty(k),
                        (**v).clone(),
                        self.module.lower_ty(v),
                    ),
                    _ => (IrType::I64, Ty::I64, IrType::I64),
                };
                self.lower_map_update(map, key, default, body, key_ty, &val_gob_ty, val_ty)
            }
            TypedExprKind::VecSortByKey { vec, key, cmp } => {
                let elem_ty = match &vec.ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                self.lower_vec_sort_by_key(vec, key, cmp, elem_ty)
            }
            TypedExprKind::VecDedup { vec, eq } => {
                let elem_ty = match &vec.ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                self.lower_vec_dedup(vec, eq, elem_ty)
            }
            TypedExprKind::VecBinarySearch { vec, target, cmp } => {
                let elem_ty = match &vec.ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                self.lower_vec_binary_search(vec, target, cmp, elem_ty, ir_ty)
            }
            TypedExprKind::VecNextPermutation { vec, cmp } => {
                let elem_ty = match &vec.ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                self.lower_vec_next_permutation(vec, cmp, elem_ty, ir_ty)
            }
            TypedExprKind::FailedRaise { err, err_ty } => {
                let err_val = self.lower_expr(err);
                self.emit_raise_failed(err_ty, err_val);
                None
            }
            TypedExprKind::EffectOpCall {
                effect_name,
                op_idx,
                args,
                ..
            } => {
                let dict = self.get_effect_dict(effect_name);
                let mut arg_locals = Vec::with_capacity(args.len());
                let mut arg_tys = Vec::with_capacity(args.len());
                for a in args {
                    let aty = self.module.lower_ty(&a.ty);
                    if let Some(l) = self.lower_expr(a) {
                        arg_locals.push(l);
                        arg_tys.push(aty);
                    }
                }
                let dst = if ir_ty == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(ir_ty))
                };
                self.emit(IrInst::EffectCall {
                    dst,
                    dict,
                    op_idx: *op_idx as u32,
                    args: arg_locals,
                    arg_tys,
                    ret_ty: ir_ty,
                });
                if expr.ty == Ty::Never {
                    self.terminate(Terminator::Unreachable);
                    return None;
                }
                dst
            }
            TypedExprKind::Handle {
                body,
                effect_handlers,
                failed_handlers,
            } => {
                let prev_dicts = self.effect_dicts.clone();
                for eh in effect_handlers {
                    let dict_local = self.synthesize_effect_handler_dict(eh);
                    self.effect_dicts.insert(eh.effect_name.clone(), dict_local);
                }

                if failed_handlers.is_empty() {
                    let res = self.lower_expr(body);
                    self.effect_dicts = prev_dicts;
                    res
                } else {
                    let join_bb = self.new_block();
                    let dst = if ir_ty == IrType::Unit {
                        None
                    } else {
                        Some(self.new_local(ir_ty))
                    };
                    let mut handler_blocks = Vec::with_capacity(failed_handlers.len());
                    for fh in failed_handlers {
                        let hbb = self.new_block();
                        let err_ir = self.module.lower_ty(&fh.err_ty);
                        let err_local = if err_ir == IrType::Unit {
                            None
                        } else {
                            Some(self.new_local(err_ir))
                        };
                        let cleanup_depth = self.loop_vec_cleanups.len();
                        self.fail_frames.push(FailFrame::HandleArm {
                            err_ty: fh.err_ty.clone(),
                            err_local,
                            handler_bb: hbb,
                            cleanup_depth,
                        });
                        handler_blocks.push((hbb, err_local));
                    }

                    let body_val = self.lower_expr(body);
                    if let (Some(d), Some(v)) = (dst, body_val) {
                        self.emit(IrInst::Copy { dst: d, src: v });
                    }
                    self.terminate(Terminator::Jump { target: join_bb });

                    for _ in 0..failed_handlers.len() {
                        self.fail_frames.pop();
                    }
                    self.effect_dicts = prev_dicts;

                    for (fh, (hbb, err_local)) in failed_handlers.iter().zip(handler_blocks) {
                        self.cur_bb = hbb;
                        self.push_scope();
                        if let Some(el) = err_local {
                            self.bind_var(fh.err_param.clone(), el);
                        }
                        let fb_val = self.lower_expr(&fh.body);
                        if let (Some(d), Some(v)) = (dst, fb_val) {
                            self.emit(IrInst::Copy { dst: d, src: v });
                        }
                        self.terminate(Terminator::Jump { target: join_bb });
                        self.pop_scope();
                    }

                    self.cur_bb = join_bb;
                    dst
                }
            }
            TypedExprKind::ContextBlock {
                message,
                body,
                error_struct_id,
                captured_errs,
            } => {
                let msg_local = self.lower_expr(message).expect("context message");
                let join_bb = self.new_block();
                let dst = if ir_ty == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(ir_ty))
                };

                let mut entries = Vec::with_capacity(captured_errs.len());
                let mut handler_info = Vec::with_capacity(captured_errs.len());
                for (ety, show_fn) in captured_errs {
                    let hbb = self.new_block();
                    let eir = self.module.lower_ty(ety);
                    let elocal = if eir == IrType::Unit {
                        None
                    } else {
                        Some(self.new_local(eir))
                    };
                    entries.push((ety.clone(), elocal, hbb));
                    handler_info.push((hbb, elocal, FuncId(show_fn.0 as u32)));
                }

                let cleanup_depth = self.loop_vec_cleanups.len();
                self.fail_frames.push(FailFrame::ContextBlock {
                    entries,
                    cleanup_depth,
                });
                let body_val = self.lower_block(body);
                self.fail_frames.pop();

                if !self.cur_block_terminated() {
                    if let (Some(d), Some(v)) = (dst, body_val) {
                        self.emit(IrInst::Copy { dst: d, src: v });
                    }
                    self.terminate(Terminator::Jump { target: join_bb });
                }

                let opt_str_eid = self.module.intern_option_enum(IrType::StringPtr);
                let opt_str_ty = IrType::EnumPtr(opt_str_eid);
                let err_sid = StructId(error_struct_id.0 as u32);
                let error_ty = Ty::Struct(*error_struct_id);

                for (hbb, elocal, show_fid) in handler_info {
                    self.cur_bb = hbb;
                    let cause_str = self.new_local(IrType::StringPtr);
                    let call_args: Vec<LocalId> = elocal.into_iter().collect();
                    self.emit(IrInst::Call {
                        dst: Some(cause_str),
                        func: show_fid,
                        args: call_args,
                    });
                    let cause_opt = self.new_local(opt_str_ty);
                    self.emit(IrInst::EnumNew {
                        dst: cause_opt,
                        enum_id: opt_str_eid,
                        tag: OPTION_TAG_SOME,
                        payloads: vec![cause_str],
                    });
                    // Error = (kind: ErrorKind, message: String, cause: Option[String])
                    // ErrorKind.Other is variant tag 10 (EnumScalar).
                    let kind_field_ty = self.module.structs[err_sid.0 as usize].fields[0].ty;
                    let kind_other = self.new_local(kind_field_ty);
                    self.emit(IrInst::ConstI32 {
                        dst: kind_other,
                        val: 10,
                    });
                    let err_obj = self.new_local(IrType::StructPtr(err_sid));
                    self.emit(IrInst::StructNew {
                        dst: err_obj,
                        struct_id: err_sid,
                        fields: vec![kind_other, msg_local, cause_opt],
                    });
                    self.emit_raise_failed(&error_ty, Some(err_obj));
                }

                self.cur_bb = join_bb;
                dst
            }
            TypedExprKind::CatchBlock {
                body,
                ok_ty,
                err_ty,
            } => {
                let ok_ir = self.module.lower_ty(ok_ty);
                let err_ir = self.module.lower_ty(err_ty);
                let res_eid = self.module.intern_result_enum(ok_ir, err_ir);
                let res_ir_ty = if self.module.enum_unit_only[res_eid.0 as usize] {
                    IrType::EnumScalar(res_eid)
                } else {
                    IrType::EnumPtr(res_eid)
                };
                let res_local = self.new_local(res_ir_ty);
                let join_bb = self.new_block();

                let cleanup_depth = self.loop_vec_cleanups.len();
                self.fail_frames.push(FailFrame::CatchToResult {
                    err_ty: err_ty.clone(),
                    result_enum_id: res_eid,
                    result_local: res_local,
                    join_bb,
                    cleanup_depth,
                });
                let body_val = self.lower_block(body);
                self.fail_frames.pop();

                if !self.cur_block_terminated() {
                    let ok_payloads = if ok_ir == IrType::Unit {
                        vec![]
                    } else {
                        vec![body_val.unwrap_or_else(|| self.new_local(ok_ir))]
                    };
                    self.emit(IrInst::EnumNew {
                        dst: res_local,
                        enum_id: res_eid,
                        tag: RESULT_TAG_OK,
                        payloads: ok_payloads,
                    });
                    self.terminate(Terminator::Jump { target: join_bb });
                }

                self.cur_bb = join_bb;
                Some(res_local)
            }
            TypedExprKind::ExternCall { extern_id, args } => {
                let mut arg_locals = Vec::with_capacity(args.len());
                for a in args {
                    if let Some(l) = self.lower_expr(a) {
                        arg_locals.push(l);
                    }
                }
                let dst = if ir_ty == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(ir_ty))
                };
                self.emit(IrInst::ExternCall {
                    dst,
                    extern_idx: extern_id.0 as u32,
                    args: arg_locals,
                });
                dst
            }
            TypedExprKind::AsyncAll {
                task_a,
                task_b,
                ty_a,
                ty_b,
            } => {
                let ir_a = self.module.lower_ty(ty_a);
                let ir_b = self.module.lower_ty(ty_b);
                let sid = match ir_ty {
                    IrType::StructPtr(id) => id,
                    _ => self.module.intern_tuple_struct(&[ir_a, ir_b]),
                };
                let meta_a = self.module.fn_effect_metas.get(task_a.0).cloned();
                let meta_b = self.module.fn_effect_metas.get(task_b.0).cloned();
                let thunk_a = meta_a.as_ref().and_then(|m| {
                    self.module
                        .synthesize_host_task_thunk(FuncId(task_a.0 as u32), ir_a, m)
                });
                let thunk_b = meta_b.as_ref().and_then(|m| {
                    self.module
                        .synthesize_host_task_thunk(FuncId(task_b.0 as u32), ir_b, m)
                });
                if let (Some(fa), Some(fb)) = (thunk_a, thunk_b) {
                    let dst = self.new_local(IrType::StructPtr(sid));
                    self.emit(IrInst::AsyncAllCall {
                        dst,
                        fn_a: fa,
                        fn_b: fb,
                        ty_a: ir_a,
                        ty_b: ir_b,
                        tuple_sid: sid,
                    });
                    Some(dst)
                } else {
                    let async_dict = self.get_effect_dict("Async");
                    self.emit(IrInst::EffectCall {
                        dst: None,
                        dict: async_dict,
                        op_idx: 0,
                        args: vec![],
                        arg_tys: vec![],
                        ret_ty: IrType::Unit,
                    });
                    let val_a = self.lower_call_with_effects(FuncId(task_a.0 as u32), vec![], ir_a);
                    self.emit(IrInst::EffectCall {
                        dst: None,
                        dict: async_dict,
                        op_idx: 0,
                        args: vec![],
                        arg_tys: vec![],
                        ret_ty: IrType::Unit,
                    });
                    let val_b = self.lower_call_with_effects(FuncId(task_b.0 as u32), vec![], ir_b);
                    let mut fields = Vec::new();
                    if let Some(a) = val_a {
                        fields.push(a);
                    }
                    if let Some(b) = val_b {
                        fields.push(b);
                    }
                    let dst = self.new_local(IrType::StructPtr(sid));
                    self.emit(IrInst::StructNew {
                        dst,
                        struct_id: sid,
                        fields,
                    });
                    Some(dst)
                }
            }
            TypedExprKind::AsyncRace { task_a, task_b } => {
                let meta_a = self.module.fn_effect_metas.get(task_a.0).cloned();
                let meta_b = self.module.fn_effect_metas.get(task_b.0).cloned();
                let thunk_a = meta_a.as_ref().and_then(|m| {
                    self.module
                        .synthesize_host_task_thunk(FuncId(task_a.0 as u32), ir_ty, m)
                });
                let thunk_b = meta_b.as_ref().and_then(|m| {
                    self.module
                        .synthesize_host_task_thunk(FuncId(task_b.0 as u32), ir_ty, m)
                });
                if let (Some(fa), Some(fb)) = (thunk_a, thunk_b) {
                    let dst = if ir_ty == IrType::Unit {
                        None
                    } else {
                        Some(self.new_local(ir_ty))
                    };
                    self.emit(IrInst::AsyncRaceCall {
                        dst,
                        fn_a: fa,
                        fn_b: fb,
                        ret_ty: ir_ty,
                    });
                    dst
                } else {
                    let async_dict = self.get_effect_dict("Async");
                    self.emit(IrInst::EffectCall {
                        dst: None,
                        dict: async_dict,
                        op_idx: 0,
                        args: vec![],
                        arg_tys: vec![],
                        ret_ty: IrType::Unit,
                    });
                    self.lower_call_with_effects(FuncId(task_a.0 as u32), vec![], ir_ty)
                }
            }
            TypedExprKind::AsyncTimeout { ms, body } => {
                let ms_local = self.lower_expr(ms).expect("Async.timeout ms");
                let opt_eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Async.timeout returns Option"),
                };
                let zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
                let non_pos = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: non_pos,
                    op: IrBinOp::Le,
                    operand_ty: IrType::I64,
                    lhs: ms_local,
                    rhs: zero,
                });
                let timed_out_bb = self.new_block();
                let run_bb = self.new_block();
                let join_bb = self.new_block();
                let res_local = self.new_local(ir_ty);

                self.terminate(Terminator::Branch {
                    cond: non_pos,
                    then_bb: timed_out_bb,
                    else_bb: run_bb,
                });

                self.cur_bb = run_bb;
                let t0 = self.new_local(IrType::I64);
                self.emit(IrInst::HostCall {
                    dst: Some(t0),
                    op: HostOp::ClockMonotonicNs,
                    args: vec![],
                    aux_enum_id: None,
                    aux_struct_id: None,
                });
                let async_dict = self.get_effect_dict("Async");
                self.emit(IrInst::EffectCall {
                    dst: None,
                    dict: async_dict,
                    op_idx: 0,
                    args: vec![],
                    arg_tys: vec![],
                    ret_ty: IrType::Unit,
                });
                let body_val = self.lower_block(body);
                let t1 = self.new_local(IrType::I64);
                self.emit(IrInst::HostCall {
                    dst: Some(t1),
                    op: HostOp::ClockMonotonicNs,
                    args: vec![],
                    aux_enum_id: None,
                    aux_struct_id: None,
                });
                let diff_ns = self.new_local(IrType::I64);
                self.emit(IrInst::BinOp {
                    dst: diff_ns,
                    op: IrBinOp::Sub,
                    operand_ty: IrType::I64,
                    lhs: t1,
                    rhs: t0,
                });
                let million = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: million,
                    val: 1_000_000,
                });
                let elapsed_ms = self.new_local(IrType::I64);
                self.emit(IrInst::BinOp {
                    dst: elapsed_ms,
                    op: IrBinOp::Div,
                    operand_ty: IrType::I64,
                    lhs: diff_ns,
                    rhs: million,
                });
                let exceeded = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: exceeded,
                    op: IrBinOp::Gt,
                    operand_ty: IrType::I64,
                    lhs: elapsed_ms,
                    rhs: ms_local,
                });
                let ok_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: exceeded,
                    then_bb: timed_out_bb,
                    else_bb: ok_bb,
                });

                self.cur_bb = ok_bb;
                let inner_ir = self.module.lower_ty(&body.ty);
                let payloads = if inner_ir == IrType::Unit {
                    vec![]
                } else {
                    vec![body_val.unwrap_or_else(|| self.new_local(inner_ir))]
                };
                self.emit(IrInst::EnumNew {
                    dst: res_local,
                    enum_id: opt_eid,
                    tag: OPTION_TAG_SOME,
                    payloads,
                });
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = timed_out_bb;
                self.emit(IrInst::EnumNew {
                    dst: res_local,
                    enum_id: opt_eid,
                    tag: OPTION_TAG_NONE,
                    payloads: vec![],
                });
                self.terminate(Terminator::Jump { target: join_bb });

                self.cur_bb = join_bb;
                Some(res_local)
            }
            TypedExprKind::AsyncOffload { task_fn, body } => {
                if let Some(fid) = task_fn {
                    let meta = self.module.fn_effect_metas.get(fid.0).cloned();
                    let thunk = meta.as_ref().and_then(|m| {
                        self.module
                            .synthesize_host_task_thunk(FuncId(fid.0 as u32), ir_ty, m)
                    });
                    if let Some(tf) = thunk {
                        let dst = if ir_ty == IrType::Unit {
                            None
                        } else {
                            Some(self.new_local(ir_ty))
                        };
                        self.emit(IrInst::AsyncOffloadCall {
                            dst,
                            body_fn: tf,
                            env_ptr: None,
                            ret_ty: ir_ty,
                        });
                        dst
                    } else {
                        self.lower_call_with_effects(FuncId(fid.0 as u32), vec![], ir_ty)
                    }
                } else if let Some(b) = body {
                    let async_dict = self.get_effect_dict("Async");
                    self.emit(IrInst::EffectCall {
                        dst: None,
                        dict: async_dict,
                        op_idx: 0,
                        args: vec![],
                        arg_tys: vec![],
                        ret_ty: IrType::Unit,
                    });
                    self.lower_block(b)
                } else {
                    None
                }
            }
            TypedExprKind::FfiWithCStr { s, ptr_param, body } => {
                let s_local = self.lower_expr(s).expect("Ffi.with_c_str string");
                let cstr_ptr = self.new_local(IrType::RawPtr);
                self.emit(IrInst::FfiStrToCStr {
                    dst: cstr_ptr,
                    s: s_local,
                });
                self.push_scope();
                self.bind_var(ptr_param.clone(), cstr_ptr);
                let res = self.lower_block(body);
                self.pop_scope();
                self.emit(IrInst::FfiFreeCStr { ptr: cstr_ptr });
                res
            }
            TypedExprKind::FfiWithSlice {
                vec,
                ptr_param,
                len_param,
                body,
                ..
            } => {
                let vec_local = self.lower_expr(vec).expect("Ffi.with_slice vec");
                let data_ptr = self.new_local(IrType::RawPtr);
                self.emit(IrInst::FfiVecDataPtr {
                    dst: data_ptr,
                    vec: vec_local,
                });
                let len_local = self.new_local(IrType::I64);
                self.emit(IrInst::VecLen {
                    dst: len_local,
                    vec: vec_local,
                });
                self.push_scope();
                self.bind_var(ptr_param.clone(), data_ptr);
                self.bind_var(len_param.clone(), len_local);
                let res = self.lower_block(body);
                self.pop_scope();
                res
            }
            TypedExprKind::FfiOutPtr { elem_ty } => {
                let eir = self.module.lower_ty(elem_ty);
                let dst = self.new_local(IrType::OutBufPtr);
                self.emit(IrInst::FfiOutPtr { dst, elem_ty: eir });
                Some(dst)
            }
            TypedExprKind::FfiReadOut { buf, elem_ty } => {
                let buf_local = self.lower_expr(buf).expect("Ffi.read_out buf");
                let eir = self.module.lower_ty(elem_ty);
                let dst = self.new_local(eir);
                self.emit(IrInst::FfiReadOut {
                    dst,
                    buf: buf_local,
                    elem_ty: eir,
                });
                Some(dst)
            }
            TypedExprKind::FfiManage {
                raw_ptr,
                free_extern_id,
            } => {
                let raw_local = self.lower_expr(raw_ptr).expect("Ffi.manage raw_ptr");
                let dst = self.new_local(IrType::ManagedPtr);
                self.emit(IrInst::FfiManage {
                    dst,
                    raw_ptr: raw_local,
                    free_extern_idx: free_extern_id.0 as u32,
                });
                Some(dst)
            }
            TypedExprKind::FfiManagedRaw { managed } => {
                let m_local = self.lower_expr(managed).expect("Ffi.managed_raw");
                let dst = self.new_local(IrType::RawPtr);
                self.emit(IrInst::FfiManagedRaw {
                    dst,
                    managed: m_local,
                });
                Some(dst)
            }
            TypedExprKind::FfiPtrIsNull { ptr } => {
                let p_local = self.lower_expr(ptr).expect("Ffi.ptr_is_null");
                let dst = self.new_local(IrType::Bool);
                self.emit(IrInst::FfiPtrIsNull { dst, ptr: p_local });
                Some(dst)
            }
            TypedExprKind::StepContinue(inner) => {
                let eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Step lowers to EnumPtr or EnumScalar"),
                };
                let val = self
                    .lower_expr(inner)
                    .unwrap_or_else(|| self.new_local(IrType::Unit));
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::EnumNew {
                    dst,
                    enum_id: eid,
                    tag: STEP_TAG_CONTINUE,
                    payloads: vec![val],
                });
                Some(dst)
            }
            TypedExprKind::StepStop(inner) => {
                let eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Step lowers to EnumPtr or EnumScalar"),
                };
                let val = self
                    .lower_expr(inner)
                    .unwrap_or_else(|| self.new_local(IrType::Unit));
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::EnumNew {
                    dst,
                    enum_id: eid,
                    tag: STEP_TAG_STOP,
                    payloads: vec![val],
                });
                Some(dst)
            }
            TypedExprKind::Bitcast { expr: inner } => {
                let from_ty = self.module.lower_ty(&inner.ty);
                let src = self.lower_expr(inner).expect("bitcast operand");
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::Bitcast {
                    dst,
                    src,
                    from_ty,
                    to_ty: ir_ty,
                });
                Some(dst)
            }
            TypedExprKind::Retag { expr: inner } => {
                // Zero-cost type-tag / nominal-wrapper / phantom-type reinterpretation:
                // lowers to `Copy`, transferring ownership in `rc.rs` and `borrow.rs` without extra RC ops.
                let src_opt = self.lower_expr(inner);
                if ir_ty == IrType::Unit {
                    None
                } else {
                    let src = src_opt.expect("retag operand");
                    let dst = self.new_local(ir_ty);
                    self.emit(IrInst::Copy { dst, src });
                    Some(dst)
                }
            }
            TypedExprKind::Widen { expr: inner } => {
                let from_ty = self.module.lower_ty(&inner.ty);
                let src = self.lower_expr(inner).expect("widen operand");
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::Widen {
                    dst,
                    src,
                    from_ty,
                    to_ty: ir_ty,
                });
                Some(dst)
            }
            TypedExprKind::Narrow { expr: inner } => {
                let from_ty = self.module.lower_ty(&inner.ty);
                let Ty::Option(ref target_ty) = expr.ty else {
                    unreachable!("narrow always produces Option[T]");
                };
                let to_ty = self.module.lower_ty(target_ty);
                let opt_eid = match ir_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option[T] lowers to enum"),
                };
                let src = self.lower_expr(inner).expect("narrow operand");
                let dst = self.new_local(ir_ty);
                self.lower_checked_narrow(src, from_ty, to_ty, opt_eid, dst);
                Some(dst)
            }
            TypedExprKind::Cast {
                expr: inner,
                from_ty,
                to_ty,
            } => {
                let f_ir = self.module.lower_ty(from_ty);
                let t_ir = self.module.lower_ty(to_ty);
                let src = self.lower_expr(inner).expect("cast operand");
                if f_ir == t_ir {
                    return Some(src);
                }
                let dst = self.new_local(t_ir);
                self.emit(IrInst::IntCast {
                    dst,
                    src,
                    from_ty: f_ir,
                    to_ty: t_ir,
                });
                Some(dst)
            }
            TypedExprKind::Unary { op, operand } => {
                let op_ty = self.module.lower_ty(&operand.ty);
                let Some(src) = self.lower_expr(operand) else {
                    return None;
                };
                let dst = self.new_local(ir_ty);
                if op_ty == IrType::BigIntPtr && matches!(op, UnaryOp::Neg) {
                    self.emit(IrInst::BigIntUnary {
                        dst,
                        op: IrBigIntUnaryOp::Neg,
                        src,
                    });
                    return Some(dst);
                }
                let ir_op = match op {
                    UnaryOp::Neg => IrUnOp::Neg,
                    UnaryOp::Not => IrUnOp::Not,
                    UnaryOp::BitNot => IrUnOp::BitNot,
                };
                self.emit(IrInst::UnOp {
                    dst,
                    op: ir_op,
                    operand_ty: op_ty,
                    operand: src,
                });
                Some(dst)
            }
            TypedExprKind::Binary { op, lhs, rhs } => match op {
                BinaryOp::And => {
                    let dst = self.new_local(IrType::Bool);
                    let Some(lhs_val) = self.lower_expr(lhs) else {
                        return None;
                    };
                    let rhs_bb = self.new_block();
                    let false_bb = self.new_block();
                    let join_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: lhs_val,
                        then_bb: rhs_bb,
                        else_bb: false_bb,
                    });

                    self.cur_bb = rhs_bb;
                    let rhs_val = self.lower_expr(rhs);
                    if !self.cur_block_terminated() {
                        if let Some(rv) = rhs_val {
                            self.emit(IrInst::Copy { dst, src: rv });
                        }
                        self.terminate(Terminator::Jump { target: join_bb });
                    }

                    self.cur_bb = false_bb;
                    self.emit(IrInst::ConstBool { dst, val: false });
                    self.terminate(Terminator::Jump { target: join_bb });

                    self.cur_bb = join_bb;
                    Some(dst)
                }
                BinaryOp::Or => {
                    let dst = self.new_local(IrType::Bool);
                    let Some(lhs_val) = self.lower_expr(lhs) else {
                        return None;
                    };
                    let true_bb = self.new_block();
                    let rhs_bb = self.new_block();
                    let join_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: lhs_val,
                        then_bb: true_bb,
                        else_bb: rhs_bb,
                    });

                    self.cur_bb = true_bb;
                    self.emit(IrInst::ConstBool { dst, val: true });
                    self.terminate(Terminator::Jump { target: join_bb });

                    self.cur_bb = rhs_bb;
                    let rhs_val = self.lower_expr(rhs);
                    if !self.cur_block_terminated() {
                        if let Some(rv) = rhs_val {
                            self.emit(IrInst::Copy { dst, src: rv });
                        }
                        self.terminate(Terminator::Jump { target: join_bb });
                    }

                    self.cur_bb = join_bb;
                    Some(dst)
                }
                _ => {
                    let op_ty = self.module.lower_ty(&lhs.ty);
                    let Some(l) = self.lower_expr(lhs) else {
                        return None;
                    };
                    let Some(r) = self.lower_expr(rhs) else {
                        return None;
                    };
                    let dst = self.new_local(ir_ty);
                    if op_ty == IrType::BigIntPtr {
                        let bi_op = match op {
                            BinaryOp::Add => IrBigIntBinaryOp::Add,
                            BinaryOp::Sub => IrBigIntBinaryOp::Sub,
                            BinaryOp::Mul => IrBigIntBinaryOp::Mul,
                            BinaryOp::Div => IrBigIntBinaryOp::Div,
                            BinaryOp::Rem => IrBigIntBinaryOp::Rem,
                            BinaryOp::Eq => IrBigIntBinaryOp::Eq,
                            _ => unreachable!("unexpected binary op on BigInt: {op:?}"),
                        };
                        self.emit(IrInst::BigIntBinary {
                            dst,
                            op: bi_op,
                            lhs: l,
                            rhs: r,
                        });
                        return Some(dst);
                    }
                    let is_u = op_ty.is_unsigned_int();
                    let ir_op = match op {
                        BinaryOp::Add => IrBinOp::Add,
                        BinaryOp::Sub => IrBinOp::Sub,
                        BinaryOp::Mul => IrBinOp::Mul,
                        BinaryOp::Div => {
                            if is_u {
                                IrBinOp::Udiv
                            } else {
                                IrBinOp::Div
                            }
                        }
                        BinaryOp::Rem => {
                            if is_u {
                                IrBinOp::Urem
                            } else {
                                IrBinOp::Rem
                            }
                        }
                        BinaryOp::BitAnd => IrBinOp::BitAnd,
                        BinaryOp::BitXor => IrBinOp::BitXor,
                        BinaryOp::BitOr => IrBinOp::BitOr,
                        BinaryOp::Shl => IrBinOp::Shl,
                        BinaryOp::Shr => {
                            if is_u {
                                IrBinOp::Lshr
                            } else {
                                IrBinOp::Shr
                            }
                        }
                        BinaryOp::Eq => IrBinOp::Eq,
                        BinaryOp::Ne => IrBinOp::Ne,
                        BinaryOp::Lt => {
                            if is_u {
                                IrBinOp::Ult
                            } else {
                                IrBinOp::Lt
                            }
                        }
                        BinaryOp::Le => {
                            if is_u {
                                IrBinOp::Ule
                            } else {
                                IrBinOp::Le
                            }
                        }
                        BinaryOp::Gt => {
                            if is_u {
                                IrBinOp::Ugt
                            } else {
                                IrBinOp::Gt
                            }
                        }
                        BinaryOp::Ge => {
                            if is_u {
                                IrBinOp::Uge
                            } else {
                                IrBinOp::Ge
                            }
                        }
                        BinaryOp::And | BinaryOp::Or => unreachable!(),
                    };
                    self.emit(IrInst::BinOp {
                        dst,
                        op: ir_op,
                        operand_ty: op_ty,
                        lhs: l,
                        rhs: r,
                    });
                    Some(dst)
                }
            },
            TypedExprKind::Call { func, args } => {
                let mut arg_locals = Vec::with_capacity(args.len());
                for a in args {
                    let v = self.lower_expr(a);
                    if self.cur_block_terminated() {
                        return None;
                    }
                    if let Some(l) = v {
                        arg_locals.push(l);
                    }
                }
                let res = self.lower_call_with_effects(FuncId(func.0 as u32), arg_locals, ir_ty);
                if expr.ty == Ty::Never && !self.cur_block_terminated() {
                    self.terminate(Terminator::Unreachable);
                    return None;
                }
                res
            }
            TypedExprKind::TraitMethodCall { func, args, .. } => {
                let mut arg_locals = Vec::with_capacity(args.len());
                for a in args {
                    if let Some(l) = self.lower_expr(a) {
                        arg_locals.push(l);
                    }
                }
                self.lower_call_with_effects(FuncId(func.0 as u32), arg_locals, ir_ty)
            }
            TypedExprKind::IterableToVec {
                impl_id, source, ..
            } => {
                let dict = self.new_local(IrType::DictPtr);
                self.emit(IrInst::DictNew {
                    dst: dict,
                    dict_id: DictId(impl_id.0 as u32),
                });
                let src_ty = self.module.lower_ty(&source.ty);
                let src_l = self.lower_expr(source).expect("iterable source");
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::DictCall {
                    dst: Some(dst),
                    dict,
                    method_idx: 0,
                    args: vec![src_l],
                    arg_tys: vec![src_ty],
                    ret_ty: IrType::VecPtr,
                });
                Some(dst)
            }
            TypedExprKind::FromIterFromVec { impl_id, vec, .. } => {
                let dict = self.new_local(IrType::DictPtr);
                self.emit(IrInst::DictNew {
                    dst: dict,
                    dict_id: DictId(impl_id.0 as u32),
                });
                let vec_l = self.lower_expr(vec).expect("from_iter vec");
                let dst = if ir_ty == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(ir_ty))
                };
                self.emit(IrInst::DictCall {
                    dst,
                    dict,
                    method_idx: 0,
                    args: vec![vec_l],
                    arg_tys: vec![IrType::VecPtr],
                    ret_ty: ir_ty,
                });
                dst
            }
            TypedExprKind::IntrinsicCall { op, args } => {
                let res = self.lower_intrinsic(*op, args, &expr.ty, ir_ty);
                if expr.ty == Ty::Never && !self.cur_block_terminated() {
                    self.terminate(Terminator::Unreachable);
                    return None;
                }
                res
            }
            // Transient `s.field` column handle: only valid as an intrinsic argument, which the
            // type checker already rewrites into `SoaColGet` / `SoaColSet` / `SoaMapCol`.
            TypedExprKind::SoaColAccess { .. }
            | TypedExprKind::SoaZip { .. }
            | TypedExprKind::SoaMap { .. }
            | TypedExprKind::SoaFilter { .. } => None,
            TypedExprKind::SoaMapCol {
                vec,
                dst_col,
                src_col,
                body,
                captures,
            } => self.lower_soa_map_col(vec, *dst_col, *src_col, body, captures),
            TypedExprKind::SoaWriteCol {
                stream,
                dst_vec,
                dst_col,
            } => crate::fusion::lower_soa_write_col(self, stream, dst_vec, *dst_col),
            TypedExprKind::SoaWriteVec {
                stream,
                dst_vec,
                elem_ty,
            } => crate::fusion::lower_soa_write_vec(self, stream, dst_vec, elem_ty),
            TypedExprKind::SoaFold {
                stream,
                init,
                step,
                captures,
                reassoc,
            } => crate::fusion::lower_soa_fold(self, stream, init, step, captures, *reassoc),
            TypedExprKind::Traversal(trav) => self.lower_traversal(expr, trav, &expr.ty, ir_ty),
            TypedExprKind::FieldAccess {
                base,
                type_id,
                field_idx,
            } => {
                if let TypedExprKind::Var(vname) = &base.kind
                    && let Some((_, fls)) = self.lookup_scalar_struct(vname)
                    && let Some(&fl) = fls.get(*field_idx)
                {
                    if ir_ty == IrType::Unit {
                        return None;
                    }
                    let dst = self.new_local(ir_ty);
                    self.emit(IrInst::Copy { dst, src: fl });
                    return Some(dst);
                }
                let base_local = self.lower_expr(base).expect("struct base");
                if ir_ty == IrType::Unit {
                    return None;
                }
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::StructGet {
                    dst,
                    base: base_local,
                    struct_id: StructId(type_id.0 as u32),
                    field_idx: *field_idx,
                });
                Some(dst)
            }
            TypedExprKind::TupleIndex { base, index } => {
                if let TypedExprKind::Var(vname) = &base.kind
                    && let Some((_, fls)) = self.lookup_scalar_struct(vname)
                    && let Some(&fl) = fls.get(*index)
                {
                    if ir_ty == IrType::Unit {
                        return None;
                    }
                    let dst = self.new_local(ir_ty);
                    self.emit(IrInst::Copy { dst, src: fl });
                    return Some(dst);
                }
                let base_ty = self.module.lower_ty(&base.ty);
                let base_local = self.lower_expr(base).expect("tuple base");
                if ir_ty == IrType::Unit {
                    return None;
                }
                let IrType::StructPtr(sid) = base_ty else {
                    return None;
                };
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::StructGet {
                    dst,
                    base: base_local,
                    struct_id: sid,
                    field_idx: *index,
                });
                Some(dst)
            }
            TypedExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let Some(cond_val) = self.lower_expr(cond) else {
                    return None;
                };
                let then_bb = self.new_block();
                let else_bb = self.new_block();
                let join_bb = self.new_block();
                let dst = if ir_ty == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(ir_ty))
                };

                self.terminate(Terminator::Branch {
                    cond: cond_val,
                    then_bb,
                    else_bb,
                });

                self.cur_bb = then_bb;
                let then_val = self.lower_block(then_branch);
                let then_live = !self.cur_block_terminated();
                if then_live {
                    if let (Some(d), Some(v)) = (dst, then_val) {
                        self.emit(IrInst::Copy { dst: d, src: v });
                    }
                    self.terminate(Terminator::Jump { target: join_bb });
                }

                self.cur_bb = else_bb;
                let else_val = self.lower_expr(else_branch);
                let else_live = !self.cur_block_terminated();
                if else_live {
                    if let (Some(d), Some(v)) = (dst, else_val) {
                        self.emit(IrInst::Copy { dst: d, src: v });
                    }
                    self.terminate(Terminator::Jump { target: join_bb });
                }

                self.cur_bb = join_bb;
                if !then_live && !else_live {
                    self.terminate(Terminator::Unreachable);
                    None
                } else {
                    dst
                }
            }
            TypedExprKind::Match { scrutinee, arms } => {
                let scrut_ty = self.module.lower_ty(&scrutinee.ty);
                let scrut_val = self.lower_expr(scrutinee);
                if self.cur_block_terminated() || arms.is_empty() {
                    if !self.cur_block_terminated() {
                        self.terminate(Terminator::Unreachable);
                    }
                    return None;
                }
                let dst = if ir_ty == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(ir_ty))
                };
                let join_bb = self.new_block();
                let mut any_live = false;

                for arm in arms {
                    let body_bb = self.new_block();
                    let next_arm_bb = self.new_block();

                    self.push_scope();
                    self.lower_pattern_test(
                        &arm.pattern,
                        scrut_val,
                        scrut_ty,
                        body_bb,
                        next_arm_bb,
                    );

                    self.cur_bb = body_bb;
                    let arm_val = self.lower_expr(&arm.body);
                    if !self.cur_block_terminated() {
                        any_live = true;
                        if let (Some(d), Some(v)) = (dst, arm_val) {
                            self.emit(IrInst::Copy { dst: d, src: v });
                        }
                        self.terminate(Terminator::Jump { target: join_bb });
                    }
                    self.pop_scope();

                    self.cur_bb = next_arm_bb;
                }

                self.terminate_trap("unreachable match branch");
                self.cur_bb = join_bb;
                if !any_live {
                    self.terminate(Terminator::Unreachable);
                    None
                } else {
                    dst
                }
            }
            TypedExprKind::Block(b) => self.lower_block(b),
            TypedExprKind::Return { value } => {
                let target =
                    self.return_targets
                        .last()
                        .cloned()
                        .unwrap_or(ReturnTarget::FnReturn {
                            fail_enum: None,
                            ok_ret_type: IrType::Unit,
                            epilogue: None,
                        });
                match target {
                    ReturnTarget::FnReturn {
                        fail_enum,
                        ok_ret_type,
                        epilogue,
                    } => {
                        let val = value.as_deref().and_then(|e| self.lower_expr(e));
                        if !self.cur_block_terminated() {
                            if let Some((ep_bb, ret_slot)) = epilogue {
                                if let (Some(d), Some(v)) = (ret_slot, val) {
                                    self.emit(IrInst::Copy { dst: d, src: v });
                                }
                                self.terminate(Terminator::Jump { target: ep_bb });
                            } else if let Some((fail_eid, fail_ir_ty)) = fail_enum {
                                let wrapped = self.new_local(fail_ir_ty);
                                let payloads = if ok_ret_type == IrType::Unit {
                                    Vec::new()
                                } else {
                                    vec![val.unwrap_or_else(|| self.new_local(ok_ret_type))]
                                };
                                self.emit(IrInst::EnumNew {
                                    dst: wrapped,
                                    enum_id: fail_eid,
                                    tag: RESULT_TAG_OK,
                                    payloads,
                                });
                                self.terminate(Terminator::Return {
                                    value: Some(wrapped),
                                });
                            } else {
                                let ret_val = if ok_ret_type == IrType::Unit {
                                    None
                                } else {
                                    val
                                };
                                self.terminate(Terminator::Return { value: ret_val });
                            }
                        }
                    }
                    ReturnTarget::ClosureExit { dst, exit_bb } => {
                        let val = value.as_deref().and_then(|e| self.lower_expr(e));
                        if !self.cur_block_terminated() {
                            if let (Some(d), Some(v)) = (dst, val) {
                                self.emit(IrInst::Copy { dst: d, src: v });
                            }
                            self.terminate(Terminator::Jump { target: exit_bb });
                        }
                    }
                    ReturnTarget::StepExit {
                        acc,
                        cont_bb,
                        stop_bb,
                    } => {
                        if let Some(val_expr) = value.as_deref() {
                            self.lower_step_tail(val_expr, &acc, cont_bb, stop_bb);
                        } else {
                            self.terminate(Terminator::Jump { target: cont_bb });
                        }
                    }
                }
                let dead_bb = self.new_block();
                self.cur_bb = dead_bb;
                self.terminate(Terminator::Unreachable);
                None
            }
        }
    }

    fn lower_intrinsic(
        &mut self,
        op: IntrinsicOp,
        args: &[TypedExpr],
        res_ty: &Ty,
        ir_ty: IrType,
    ) -> Option<LocalId> {
        let extract_enum_id = |ty: IrType| match ty {
            IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
            _ => unreachable!("expected Option/Step enum IR type"),
        };

        match op {
            // ===== Array[T, N] =====
            IntrinsicOp::ArrayLen(n) => {
                let _ = self.lower_expr(&args[0]);
                let dst = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst, val: n as u64 });
                Some(dst)
            }
            IntrinsicOp::ArrayGetConst(idx) => {
                let base_ty = self.module.lower_ty(&args[0].ty);
                let base = self.lower_expr(&args[0]).expect("array base");
                let IrType::InlineArray(layout_id) = base_ty else {
                    unreachable!("ArrayGetConst base must be InlineArray");
                };
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::InlineArrayGetConst {
                    dst,
                    base,
                    layout_id,
                    idx: idx as u32,
                });
                Some(dst)
            }
            IntrinsicOp::ArrayGetDyn => {
                let base_ty = self.module.lower_ty(&args[0].ty);
                let base = self.lower_expr(&args[0]).expect("array base");
                let idx_ty = self.module.lower_ty(&args[1].ty);
                let idx = self.lower_expr(&args[1]).expect("array idx");
                let IrType::InlineArray(layout_id) = base_ty else {
                    unreachable!("ArrayGetDyn base must be InlineArray");
                };
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::InlineArrayGetDyn {
                    dst,
                    base,
                    layout_id,
                    index: idx,
                    index_ty: idx_ty,
                });
                Some(dst)
            }
            IntrinsicOp::ArraySet => {
                let base = self.lower_expr(&args[0]).expect("array base");
                let idx_ty = self.module.lower_ty(&args[1].ty);
                let idx = self.lower_expr(&args[1]).expect("array idx");
                let val = self.lower_expr(&args[2]).expect("array val");
                let IrType::InlineArray(layout_id) = ir_ty else {
                    unreachable!("ArraySet result is InlineArray");
                };
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::InlineArraySet {
                    dst,
                    base,
                    layout_id,
                    index: idx,
                    index_ty: idx_ty,
                    value: val,
                    heap: false,
                });
                Some(dst)
            }
            IntrinsicOp::ArrayFromVec(n) => {
                let vec = self.lower_expr(&args[0]).expect("vec");
                let elem_ir = match &args[0].ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let layout_id = self.module.intern_inline_array(elem_ir, n as u32);
                let opt_enum_id = extract_enum_id(ir_ty);
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::InlineArrayFromVec {
                    dst,
                    vec,
                    layout_id,
                    opt_enum_id,
                });
                Some(dst)
            }

            // ===== Vec[T] =====
            IntrinsicOp::VecNew | IntrinsicOp::ArenaNew => {
                let elem_ty = match res_ty {
                    Ty::Vec(t) | Ty::Arena(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecNew { dst, elem_ty });
                Some(dst)
            }
            IntrinsicOp::VecWithCapacity => {
                let elem_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let cap_ty = self.module.lower_ty(&args[0].ty);
                let raw_cap = self.lower_expr(&args[0]).expect("Vec.with_capacity cap");
                let cap = self.emit_as_i64(raw_cap, cap_ty);
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecWithCapacity { dst, elem_ty, cap });
                Some(dst)
            }
            IntrinsicOp::VecRepeat => {
                let elem_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let val = self.lower_expr(&args[0]);
                let count_ty = self.module.lower_ty(&args[1].ty);
                let raw_count = self.lower_expr(&args[1]).expect("Vec.repeat count");
                let count = self.emit_as_i64(raw_count, count_ty);
                let out = self.new_local(IrType::VecPtr);
                if elem_ty == IrType::U8
                    && let Some(v) = val
                {
                    self.emit(IrInst::VecRepeatByte {
                        dst: out,
                        val: v,
                        count,
                    });
                    return Some(out);
                }
                self.emit(IrInst::VecWithCapacity {
                    dst: out,
                    elem_ty,
                    cap: count,
                });
                let idx = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: idx, val: 0 });
                let cond_bb = self.new_block();
                let body_bb = self.new_block();
                let exit_bb = self.new_block();
                self.terminate(Terminator::Jump { target: cond_bb });
                self.cur_bb = cond_bb;
                let more = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: more,
                    op: IrBinOp::Lt,
                    operand_ty: IrType::I64,
                    lhs: idx,
                    rhs: count,
                });
                self.terminate(Terminator::Branch {
                    cond: more,
                    then_bb: body_bb,
                    else_bb: exit_bb,
                });
                self.cur_bb = body_bb;
                if let Some(v) = val {
                    self.emit(IrInst::VecPush {
                        dst: out,
                        vec: out,
                        val: v,
                        elem_ty,
                    });
                }
                let one = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: one, val: 1 });
                self.emit(IrInst::BinOp {
                    dst: idx,
                    op: IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: idx,
                    rhs: one,
                });
                self.terminate(Terminator::Jump { target: cond_bb });
                self.cur_bb = exit_bb;
                Some(out)
            }
            IntrinsicOp::VecSwap => {
                let vec = self.lower_expr(&args[0]).expect("Vec.swap vec");
                let i_ty = self.module.lower_ty(&args[1].ty);
                let j_ty = self.module.lower_ty(&args[2].ty);
                let i_raw = self.lower_expr(&args[1]).expect("Vec.swap i");
                let j_raw = self.lower_expr(&args[2]).expect("Vec.swap j");
                let i = self.emit_as_i64(i_raw, i_ty);
                let j = self.emit_as_i64(j_raw, j_ty);
                let elem_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecSwap {
                    dst,
                    vec,
                    i,
                    j,
                    elem_ty,
                });
                Some(dst)
            }
            IntrinsicOp::VecAppend => {
                let xs = self.lower_expr(&args[0]).expect("Vec.append xs");
                let ys = self.lower_expr(&args[1]).expect("Vec.append ys");
                let elem_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecAppend {
                    dst,
                    xs,
                    ys,
                    elem_ty,
                });
                Some(dst)
            }
            IntrinsicOp::VecReverse => {
                let vec = self.lower_expr(&args[0]).expect("Vec.reverse vec");
                let elem_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecReverse { dst, vec, elem_ty });
                Some(dst)
            }
            IntrinsicOp::VecPermutations => {
                let xs = self.lower_expr(&args[0]).expect("Vec.permutations xs");
                let elem_ty = match &args[0].ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                self.lower_vec_permutations(xs, elem_ty)
            }
            IntrinsicOp::VecCombinations => {
                let xs = self.lower_expr(&args[0]).expect("Vec.combinations xs");
                let k_ty = self.module.lower_ty(&args[1].ty);
                let k_raw = self.lower_expr(&args[1]).expect("Vec.combinations k");
                let k = self.emit_as_i64(k_raw, k_ty);
                let elem_ty = match &args[0].ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                self.lower_vec_combinations(xs, k, elem_ty)
            }
            IntrinsicOp::VecFromArray(_) => {
                let arr_ty = self.module.lower_ty(&args[0].ty);
                let arr = self.lower_expr(&args[0]).expect("arr");
                let IrType::InlineArray(layout_id) = arr_ty else {
                    unreachable!("VecFromArray expects InlineArray");
                };
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecFromInlineArray {
                    dst,
                    arr,
                    layout_id,
                });
                Some(dst)
            }
            IntrinsicOp::VecLen | IntrinsicOp::ArenaLen | IntrinsicOp::NonEmptyLen => {
                let vec = self.lower_expr(&args[0]).expect("vec");
                let dst = self.new_local(IrType::Usize);
                self.emit(IrInst::VecLen { dst, vec });
                Some(dst)
            }
            IntrinsicOp::VecGet | IntrinsicOp::NonEmptyGet => {
                let vec = self.lower_expr(&args[0]).expect("vec");
                let idx_ty = self.module.lower_ty(&args[1].ty);
                let idx = self.lower_expr(&args[1]).expect("idx");
                let elem_ty = match res_ty {
                    Ty::Option(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let opt_enum_id = extract_enum_id(ir_ty);
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::VecGetOpt {
                    dst,
                    vec,
                    index: idx,
                    index_ty: idx_ty,
                    elem_ty,
                    opt_enum_id,
                });
                Some(dst)
            }
            IntrinsicOp::VecPush | IntrinsicOp::NonEmptyPush => {
                let vec = self.lower_expr(&args[0]).expect("vec");
                let elem_ty = self.module.lower_ty(&args[1].ty);
                let val = self.lower_expr(&args[1]).expect("val");
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecPush {
                    dst,
                    vec,
                    val,
                    elem_ty,
                });
                Some(dst)
            }
            IntrinsicOp::VecSet | IntrinsicOp::ArenaSet => {
                let vec = self.lower_expr(&args[0]).expect("vec");
                let idx_ty = self.module.lower_ty(&args[1].ty);
                let idx = self.lower_expr(&args[1]).expect("idx");
                let elem_ty = self.module.lower_ty(&args[2].ty);
                let val = self.lower_expr(&args[2]).expect("val");
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecSet {
                    dst,
                    vec,
                    index: idx,
                    index_ty: idx_ty,
                    val,
                    elem_ty,
                });
                Some(dst)
            }
            IntrinsicOp::VecPop => {
                let vec = self.lower_expr(&args[0]).expect("vec");
                let (elem_ty, opt_enum_id) = match res_ty {
                    Ty::Tuple(ts) => {
                        let opt_ir = self.module.lower_ty(&ts[1]);
                        let elem = match &ts[1] {
                            Ty::Option(e) => self.module.lower_ty(e),
                            _ => IrType::I64,
                        };
                        (elem, extract_enum_id(opt_ir))
                    }
                    _ => unreachable!("Vec.pop returns (Vec[T], Option[T])"),
                };
                let IrType::StructPtr(tuple_sid) = ir_ty else {
                    unreachable!("Vec.pop returns StructPtr tuple");
                };
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::VecPop {
                    dst,
                    vec,
                    elem_ty,
                    tuple_sid,
                    opt_enum_id,
                });
                Some(dst)
            }

            // ===== Slice[T] =====
            IntrinsicOp::SliceFromVec => {
                let vec = self.lower_expr(&args[0]).expect("Vec.slice vec");
                let start = self.lower_expr(&args[1]).expect("Vec.slice start");
                let end = self.lower_expr(&args[2]).expect("Vec.slice end");
                let dst = self.new_local(IrType::SlicePtr);
                self.emit(IrInst::SliceFromVec {
                    dst,
                    vec,
                    start,
                    end,
                });
                Some(dst)
            }
            IntrinsicOp::SliceFromSlice => {
                let slice = self.lower_expr(&args[0]).expect("slice.slice slice");
                let start = self.lower_expr(&args[1]).expect("slice.slice start");
                let end = self.lower_expr(&args[2]).expect("slice.slice end");
                let dst = self.new_local(IrType::SlicePtr);
                self.emit(IrInst::SliceFromSlice {
                    dst,
                    slice,
                    start,
                    end,
                });
                Some(dst)
            }
            IntrinsicOp::SliceLen => {
                let slice = self.lower_expr(&args[0]).expect("slice.len slice");
                let dst = self.new_local(IrType::Usize);
                self.emit(IrInst::SliceLen { dst, slice });
                Some(dst)
            }
            IntrinsicOp::SliceIsEmpty => {
                let slice = self.lower_expr(&args[0]).expect("slice.is_empty slice");
                let slen = self.new_local(IrType::Usize);
                self.emit(IrInst::SliceLen { dst: slen, slice });
                let zero = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst: zero, val: 0 });
                let dst = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::Usize,
                    lhs: slen,
                    rhs: zero,
                });
                Some(dst)
            }
            IntrinsicOp::SliceGet => {
                let slice = self.lower_expr(&args[0]).expect("slice.get slice");
                let index = self.lower_expr(&args[1]).expect("slice.get index");
                let index_ty = self.module.lower_ty(&args[1].ty);
                let elem_ty = match &args[0].ty {
                    Ty::Slice(e) => self.module.lower_ty(e),
                    _ => IrType::I64,
                };
                let opt_enum_id = extract_enum_id(ir_ty);
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::SliceGetOpt {
                    dst,
                    slice,
                    index,
                    index_ty,
                    elem_ty,
                    opt_enum_id,
                });
                Some(dst)
            }
            IntrinsicOp::SliceToVec => {
                let slice = self.lower_expr(&args[0]).expect("slice.to_vec slice");
                let elem_ty = match &args[0].ty {
                    Ty::Slice(e) => self.module.lower_ty(e),
                    _ => IrType::I64,
                };
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::SliceToVec {
                    dst,
                    slice,
                    elem_ty,
                });
                Some(dst)
            }

            // ===== Arena[T] + Id[T] =====
            IntrinsicOp::ArenaAlloc => {
                let arena = self.lower_expr(&args[0]).expect("arena");
                let elem_ty = self.module.lower_ty(&args[1].ty);
                let val = self.lower_expr(&args[1]).expect("val");
                let id_local = self.new_local(IrType::I64);
                self.emit(IrInst::VecLen {
                    dst: id_local,
                    vec: arena,
                });
                let new_arena = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecPush {
                    dst: new_arena,
                    vec: arena,
                    val,
                    elem_ty,
                });
                let IrType::StructPtr(tuple_sid) = ir_ty else {
                    unreachable!("Arena.alloc returns tuple");
                };
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::StructNew {
                    dst,
                    struct_id: tuple_sid,
                    fields: vec![new_arena, id_local],
                });
                Some(dst)
            }
            IntrinsicOp::ArenaGet => {
                let arena = self.lower_expr(&args[0]).expect("arena");
                let id = self.lower_expr(&args[1]).expect("id");
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::VecGetRaw {
                    dst,
                    vec: arena,
                    index: id,
                    index_ty: IrType::I64,
                    elem_ty: ir_ty,
                });
                Some(dst)
            }

            // ===== NonEmpty[T] =====
            IntrinsicOp::NonEmptyNew => {
                let elem_ty = self.module.lower_ty(&args[0].ty);
                let head = self.lower_expr(&args[0]).expect("head");
                let tail = self.lower_expr(&args[1]).expect("tail");
                let out = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecFromElems {
                    dst: out,
                    elem_ty,
                    elems: vec![head],
                });
                // Copy tail elements into `out` via loop
                let len = self.new_local(IrType::I64);
                self.emit(IrInst::VecLen {
                    dst: len,
                    vec: tail,
                });
                let idx = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: idx, val: 0 });
                let cond_bb = self.new_block();
                let body_bb = self.new_block();
                let exit_bb = self.new_block();
                self.terminate(Terminator::Jump { target: cond_bb });

                self.cur_bb = cond_bb;
                let cmp = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: cmp,
                    op: IrBinOp::Lt,
                    operand_ty: IrType::I64,
                    lhs: idx,
                    rhs: len,
                });
                self.terminate(Terminator::Branch {
                    cond: cmp,
                    then_bb: body_bb,
                    else_bb: exit_bb,
                });

                self.cur_bb = body_bb;
                let el = self.new_local(elem_ty);
                self.emit(IrInst::VecGetRaw {
                    dst: el,
                    vec: tail,
                    index: idx,
                    index_ty: IrType::I64,
                    elem_ty,
                });
                self.emit(IrInst::VecPush {
                    dst: out,
                    vec: out,
                    val: el,
                    elem_ty,
                });
                let one = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: one, val: 1 });
                self.emit(IrInst::BinOp {
                    dst: idx,
                    op: IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: idx,
                    rhs: one,
                });
                self.terminate(Terminator::Jump { target: cond_bb });

                self.cur_bb = exit_bb;
                Some(out)
            }
            IntrinsicOp::NonEmptyFromVec => {
                let vec = self.lower_expr(&args[0]).expect("vec");
                let len = self.new_local(IrType::I64);
                self.emit(IrInst::VecLen { dst: len, vec });
                let zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
                let non_empty = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: non_empty,
                    op: IrBinOp::Gt,
                    operand_ty: IrType::I64,
                    lhs: len,
                    rhs: zero,
                });
                let opt_eid = extract_enum_id(ir_ty);
                let dst = self.new_local(ir_ty);
                let some_bb = self.new_block();
                let none_bb = self.new_block();
                let join_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: non_empty,
                    then_bb: some_bb,
                    else_bb: none_bb,
                });
                self.cur_bb = some_bb;
                self.emit(IrInst::EnumNew {
                    dst,
                    enum_id: opt_eid,
                    tag: OPTION_TAG_SOME,
                    payloads: vec![vec],
                });
                self.terminate(Terminator::Jump { target: join_bb });
                self.cur_bb = none_bb;
                self.emit(IrInst::EnumNew {
                    dst,
                    enum_id: opt_eid,
                    tag: OPTION_TAG_NONE,
                    payloads: vec![],
                });
                self.terminate(Terminator::Jump { target: join_bb });
                self.cur_bb = join_bb;
                Some(dst)
            }
            IntrinsicOp::NonEmptyHead => {
                let ne = self.lower_expr(&args[0]).expect("nonempty");
                let zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::VecGetRaw {
                    dst,
                    vec: ne,
                    index: zero,
                    index_ty: IrType::I64,
                    elem_ty: ir_ty,
                });
                Some(dst)
            }

            // ===== Deque[T] =====
            IntrinsicOp::DequeNew => {
                let elem_ty = match res_ty {
                    Ty::Deque(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let dst = self.new_local(IrType::DequePtr);
                self.emit(IrInst::DequeNew { dst, elem_ty });
                Some(dst)
            }
            IntrinsicOp::DequeLen => {
                let deque = self.lower_expr(&args[0]).expect("deque");
                let dst = self.new_local(IrType::Usize);
                self.emit(IrInst::DequeLen { dst, deque });
                Some(dst)
            }
            IntrinsicOp::DequePushBack | IntrinsicOp::DequePushFront => {
                let deque = self.lower_expr(&args[0]).expect("deque");
                let elem_ty = self.module.lower_ty(&args[1].ty);
                let val = self.lower_expr(&args[1]).expect("val");
                let dst = self.new_local(IrType::DequePtr);
                self.emit(IrInst::DequePush {
                    dst,
                    deque,
                    val,
                    elem_ty,
                    front: op == IntrinsicOp::DequePushFront,
                });
                Some(dst)
            }
            IntrinsicOp::DequePopFront | IntrinsicOp::DequePopBack => {
                let deque = self.lower_expr(&args[0]).expect("deque");
                let (elem_ty, opt_enum_id) = match res_ty {
                    Ty::Tuple(ts) => {
                        let opt_ir = self.module.lower_ty(&ts[1]);
                        let elem = match &ts[1] {
                            Ty::Option(e) => self.module.lower_ty(e),
                            _ => IrType::I64,
                        };
                        (elem, extract_enum_id(opt_ir))
                    }
                    _ => unreachable!("Deque.pop returns tuple"),
                };
                let IrType::StructPtr(tuple_sid) = ir_ty else {
                    unreachable!("Deque.pop returns StructPtr");
                };
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::DequePop {
                    dst,
                    deque,
                    elem_ty,
                    front: op == IntrinsicOp::DequePopFront,
                    tuple_sid,
                    opt_enum_id,
                });
                Some(dst)
            }
            IntrinsicOp::DequeGet => {
                let deque = self.lower_expr(&args[0]).expect("deque");
                let index = self.lower_expr(&args[1]).expect("idx");
                let elem_ty = match res_ty {
                    Ty::Option(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let opt_enum_id = extract_enum_id(ir_ty);
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::DequeGetOpt {
                    dst,
                    deque,
                    index,
                    elem_ty,
                    opt_enum_id,
                });
                Some(dst)
            }

            // ===== String =====
            IntrinsicOp::StringLen => {
                let s = self.lower_expr(&args[0]).expect("string");
                let dst = self.new_local(IrType::Usize);
                self.emit(IrInst::StringLen { dst, s });
                Some(dst)
            }
            IntrinsicOp::StringConcat => {
                let a = self.lower_expr(&args[0]).expect("str a");
                let b = self.lower_expr(&args[1]).expect("str b");
                let dst = self.new_local(IrType::StringPtr);
                self.emit(IrInst::StringConcat { dst, a, b });
                Some(dst)
            }
            IntrinsicOp::StringEq => {
                let a = self.lower_expr(&args[0]).expect("str a");
                let b = self.lower_expr(&args[1]).expect("str b");
                let dst = self.new_local(IrType::Bool);
                self.emit(IrInst::StringEq { dst, a, b });
                Some(dst)
            }
            IntrinsicOp::StringCmp => {
                let a = self.lower_expr(&args[0]).expect("str a");
                let b = self.lower_expr(&args[1]).expect("str b");
                let dst = self.new_local(IrType::I64);
                self.emit(IrInst::StringCmp { dst, a, b });
                Some(dst)
            }
            IntrinsicOp::StringWithCapacity => {
                let cap = self.lower_expr(&args[0]).expect("str cap");
                let dst = self.new_local(IrType::StringPtr);
                self.emit(IrInst::StringWithCapacity { dst, cap });
                Some(dst)
            }
            IntrinsicOp::StringAppend => {
                let base = self.lower_expr(&args[0]).expect("str base");
                let suffix = self.lower_expr(&args[1]).expect("str suffix");
                let dst = self.new_local(IrType::StringPtr);
                self.emit(IrInst::StringAppend { dst, base, suffix });
                Some(dst)
            }
            IntrinsicOp::StringPushChar => {
                let base = self.lower_expr(&args[0]).expect("str base");
                let ch = self.lower_expr(&args[1]).expect("str ch");
                let dst = self.new_local(IrType::StringPtr);
                self.emit(IrInst::StringPushChar { dst, base, ch });
                Some(dst)
            }
            IntrinsicOp::StringJoin => {
                let vec = self.lower_expr(&args[0]).expect("str join vec");
                let sep = self.lower_expr(&args[1]).expect("str join sep");
                let dst = self.new_local(IrType::StringPtr);
                self.emit(IrInst::StringJoin { dst, vec, sep });
                Some(dst)
            }
            IntrinsicOp::StringLines => {
                let s = self.lower_expr(&args[0]).expect("str lines");
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::StringLines { dst, s });
                Some(dst)
            }
            IntrinsicOp::StringFromChars => {
                let cs = self.lower_expr(&args[0]).expect("str from_chars");
                Some(self.lower_string_from_chars(cs))
            }
            IntrinsicOp::StringFromBytes => {
                let bs = self.lower_expr(&args[0]).expect("str from_bytes");
                let res_eid = extract_enum_id(ir_ty);
                Some(self.lower_string_from_bytes(bs, ir_ty, res_eid))
            }
            IntrinsicOp::StringStartsWith => {
                let s = self.lower_expr(&args[0]).expect("str starts_with s");
                let pat = self.lower_expr(&args[1]).expect("str starts_with prefix");
                Some(self.lower_string_prefix_suffix(s, pat, false))
            }
            IntrinsicOp::StringEndsWith => {
                let s = self.lower_expr(&args[0]).expect("str ends_with s");
                let pat = self.lower_expr(&args[1]).expect("str ends_with suffix");
                Some(self.lower_string_prefix_suffix(s, pat, true))
            }
            IntrinsicOp::StringContains => {
                let s = self.lower_expr(&args[0]).expect("str contains s");
                let pat = self.lower_expr(&args[1]).expect("str contains pat");
                Some(self.lower_string_contains(s, pat))
            }
            IntrinsicOp::StringReplace => {
                let s = self.lower_expr(&args[0]).expect("str replace s");
                let from = self.lower_expr(&args[1]).expect("str replace from");
                let to = self.lower_expr(&args[2]).expect("str replace to");
                Some(self.lower_string_replace(s, from, to))
            }
            IntrinsicOp::StringSplitOnce => {
                let s = self.lower_expr(&args[0]).expect("str split_once s");
                let sep = self.lower_expr(&args[1]).expect("str split_once sep");
                let opt_eid = extract_enum_id(ir_ty);
                let pair_sid = self
                    .module
                    .intern_tuple_struct(&[IrType::StringPtr, IrType::StringPtr]);
                Some(self.lower_string_split_once(s, sep, pair_sid, opt_eid))
            }
            IntrinsicOp::StringStripPrefix => {
                let s = self.lower_expr(&args[0]).expect("str strip_prefix s");
                let prefix = self.lower_expr(&args[1]).expect("str strip_prefix prefix");
                let opt_eid = extract_enum_id(ir_ty);
                Some(self.lower_string_strip_fix(s, prefix, false, opt_eid))
            }
            IntrinsicOp::StringStripSuffix => {
                let s = self.lower_expr(&args[0]).expect("str strip_suffix s");
                let suffix = self.lower_expr(&args[1]).expect("str strip_suffix suffix");
                let opt_eid = extract_enum_id(ir_ty);
                Some(self.lower_string_strip_fix(s, suffix, true, opt_eid))
            }
            IntrinsicOp::StringParse => {
                let s = self.lower_expr(&args[0]).expect("str parse s");
                let target_ty = match res_ty {
                    Ty::Result(ok, _) => self.module.lower_ty(ok),
                    _ => unreachable!("String.parse returns Result[T, ParseError]"),
                };
                let res_eid = extract_enum_id(ir_ty);
                Some(self.lower_string_parse(s, None, target_ty, ir_ty, res_eid))
            }
            IntrinsicOp::StringParseRadix => {
                let s = self.lower_expr(&args[0]).expect("str parse_radix s");
                let radix = self.lower_expr(&args[1]).expect("str parse_radix radix");
                let target_ty = match res_ty {
                    Ty::Result(ok, _) => self.module.lower_ty(ok),
                    _ => unreachable!("String.parse_radix returns Result[T, ParseError]"),
                };
                let res_eid = extract_enum_id(ir_ty);
                Some(self.lower_string_parse(s, Some(radix), target_ty, ir_ty, res_eid))
            }
            IntrinsicOp::ShowI32
            | IntrinsicOp::ShowI64
            | IntrinsicOp::ShowU8
            | IntrinsicOp::ShowU16
            | IntrinsicOp::ShowU32
            | IntrinsicOp::ShowU64
            | IntrinsicOp::ShowUsize
            | IntrinsicOp::ShowF32
            | IntrinsicOp::ShowF64
            | IntrinsicOp::ShowBool
            | IntrinsicOp::ShowChar
            | IntrinsicOp::ShowUnit => {
                let val_ty = self.module.lower_ty(&args[0].ty);
                let val = self.lower_expr(&args[0]).unwrap_or_else(|| {
                    let z = self.new_local(IrType::I32);
                    self.emit(IrInst::ConstI32 { dst: z, val: 0 });
                    z
                });
                let dst = self.new_local(IrType::StringPtr);
                let is_char = op == IntrinsicOp::ShowChar;
                self.emit(IrInst::ShowPrim {
                    dst,
                    val,
                    val_ty,
                    is_char,
                });
                Some(dst)
            }
            IntrinsicOp::HashI32
            | IntrinsicOp::HashI64
            | IntrinsicOp::HashU8
            | IntrinsicOp::HashU16
            | IntrinsicOp::HashU32
            | IntrinsicOp::HashU64
            | IntrinsicOp::HashUsize
            | IntrinsicOp::HashBool
            | IntrinsicOp::HashChar
            | IntrinsicOp::HashString => {
                let val_ty = self.module.lower_ty(&args[0].ty);
                let val = self.lower_expr(&args[0]).expect("hash val");
                let dst = self.new_local(IrType::U64);
                self.emit(IrInst::HashPrim { dst, val, val_ty });
                Some(dst)
            }
            IntrinsicOp::HashCombine => {
                let h1 = self.lower_expr(&args[0]).expect("h1");
                let h2 = self.lower_expr(&args[1]).expect("h2");
                let dst = self.new_local(IrType::U64);
                self.emit(IrInst::HashCombine { dst, h1, h2 });
                Some(dst)
            }
            IntrinsicOp::FromStrI64
            | IntrinsicOp::FromStrI32
            | IntrinsicOp::FromStrU8
            | IntrinsicOp::FromStrU16
            | IntrinsicOp::FromStrU32
            | IntrinsicOp::FromStrU64
            | IntrinsicOp::FromStrUsize
            | IntrinsicOp::FromStrBool => {
                let s = self.lower_expr(&args[0]).expect("from_str s");
                let target_ty = match op {
                    IntrinsicOp::FromStrI64 => IrType::I64,
                    IntrinsicOp::FromStrI32 => IrType::I32,
                    IntrinsicOp::FromStrU8 => IrType::U8,
                    IntrinsicOp::FromStrU16 => IrType::U16,
                    IntrinsicOp::FromStrU32 => IrType::U32,
                    IntrinsicOp::FromStrU64 => IrType::U64,
                    IntrinsicOp::FromStrUsize => IrType::Usize,
                    IntrinsicOp::FromStrBool => IrType::Bool,
                    _ => unreachable!(),
                };
                let opt_enum_id = extract_enum_id(ir_ty);
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::FromStrPrim {
                    dst,
                    s,
                    target_ty,
                    opt_enum_id,
                });
                Some(dst)
            }
            IntrinsicOp::SaturatingSub => {
                let op_ty = self.module.lower_ty(&args[0].ty);
                let lhs = self.lower_expr(&args[0]).expect("saturating_sub lhs");
                let rhs = self.lower_expr(&args[1]).expect("saturating_sub rhs");
                let dst = self.new_local(op_ty);
                self.emit(IrInst::SaturatingSub {
                    dst,
                    operand_ty: op_ty,
                    lhs,
                    rhs,
                });
                Some(dst)
            }
            IntrinsicOp::FloatIeeeEq => {
                let op_ty = self.module.lower_ty(&args[0].ty);
                let lhs = self.lower_expr(&args[0]).expect("float ieee_eq lhs");
                let rhs = self.lower_expr(&args[1]).expect("float ieee_eq rhs");
                let dst = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst,
                    op: IrBinOp::Eq,
                    operand_ty: op_ty,
                    lhs,
                    rhs,
                });
                Some(dst)
            }
            IntrinsicOp::FloatMin | IntrinsicOp::FloatMax => {
                let op_ty = self.module.lower_ty(&args[0].ty);
                let lhs = self.lower_expr(&args[0]).expect("float min/max lhs");
                let rhs = self.lower_expr(&args[1]).expect("float min/max rhs");
                let dst = self.new_local(op_ty);
                self.emit(IrInst::BinOp {
                    dst,
                    op: if op == IntrinsicOp::FloatMin {
                        IrBinOp::FloatMin
                    } else {
                        IrBinOp::FloatMax
                    },
                    operand_ty: op_ty,
                    lhs,
                    rhs,
                });
                Some(dst)
            }
            IntrinsicOp::Fma => {
                let ty = self.module.lower_ty(&args[0].ty);
                let a = self.lower_expr(&args[0]).expect("fma a");
                let b = self.lower_expr(&args[1]).expect("fma b");
                let c = self.lower_expr(&args[2]).expect("fma c");
                let dst = self.new_local(ty);
                self.emit(IrInst::Fma { dst, a, b, c, ty });
                Some(dst)
            }
            IntrinsicOp::Select => {
                let ty = self.module.lower_ty(&args[1].ty);
                let cond = self.lower_expr(&args[0]).expect("select cond");
                let then_val = self.lower_expr(&args[1]).expect("select then");
                let else_val = self.lower_expr(&args[2]).expect("select else");
                let dst = self.new_local(ty);
                self.emit(IrInst::Select {
                    dst,
                    cond,
                    then_val,
                    else_val,
                    ty,
                });
                Some(dst)
            }
            IntrinsicOp::RsqrtApprox => {
                let ty = self.module.lower_ty(&args[0].ty);
                let val = self.lower_expr(&args[0]).expect("rsqrt_approx val");
                let dst = self.new_local(ty);
                self.emit(IrInst::RsqrtApprox { dst, val, ty });
                Some(dst)
            }
            IntrinsicOp::FloatFormatFixed => {
                let val_ty = self.module.lower_ty(&args[0].ty);
                let val = self.lower_expr(&args[0]).expect("float format_fixed val");
                let digits = self
                    .lower_expr(&args[1])
                    .expect("float format_fixed digits");
                let dst = self.new_local(IrType::StringPtr);
                self.emit(IrInst::FloatFormatFixed {
                    dst,
                    val,
                    val_ty,
                    digits,
                });
                Some(dst)
            }
            IntrinsicOp::FloatAbs
            | IntrinsicOp::FloatFloor
            | IntrinsicOp::FloatCeil
            | IntrinsicOp::FloatRound
            | IntrinsicOp::FloatTrunc
            | IntrinsicOp::FloatSqrt => {
                let op_ty = self.module.lower_ty(&args[0].ty);
                let operand = self.lower_expr(&args[0]).expect("float unary operand");
                let dst = self.new_local(op_ty);
                self.emit(IrInst::UnOp {
                    dst,
                    op: match op {
                        IntrinsicOp::FloatAbs => IrUnOp::FloatAbs,
                        IntrinsicOp::FloatFloor => IrUnOp::FloatFloor,
                        IntrinsicOp::FloatCeil => IrUnOp::FloatCeil,
                        IntrinsicOp::FloatRound => IrUnOp::FloatRound,
                        IntrinsicOp::FloatTrunc => IrUnOp::FloatTrunc,
                        IntrinsicOp::FloatSqrt => IrUnOp::FloatSqrt,
                        _ => unreachable!(),
                    },
                    operand_ty: op_ty,
                    operand,
                });
                Some(dst)
            }
            IntrinsicOp::SignedAbs => {
                let op_ty = self.module.lower_ty(&args[0].ty);
                let operand = self.lower_expr(&args[0]).expect("signed abs operand");
                if op_ty == IrType::BigIntPtr {
                    let dst = self.new_local(IrType::BigIntPtr);
                    self.emit(IrInst::BigIntUnary {
                        dst,
                        op: IrBigIntUnaryOp::Abs,
                        src: operand,
                    });
                    return Some(dst);
                }
                let min_val = self.emit_int_const(
                    op_ty,
                    if op_ty == IrType::I32 {
                        i32::MIN as i64
                    } else {
                        i64::MIN
                    },
                );
                let not_min = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: not_min,
                    op: IrBinOp::Ne,
                    operand_ty: op_ty,
                    lhs: operand,
                    rhs: min_val,
                });
                self.emit(IrInst::Assert {
                    cond: not_min,
                    msg: None,
                });
                let zero = self.emit_int_const(op_ty, 0);
                let is_neg = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_neg,
                    op: IrBinOp::Lt,
                    operand_ty: op_ty,
                    lhs: operand,
                    rhs: zero,
                });
                let dst = self.new_local(op_ty);
                let neg_bb = self.new_block();
                let pos_bb = self.new_block();
                let done_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_neg,
                    then_bb: neg_bb,
                    else_bb: pos_bb,
                });
                self.cur_bb = neg_bb;
                let neg_v = self.new_local(op_ty);
                self.emit(IrInst::UnOp {
                    dst: neg_v,
                    op: IrUnOp::Neg,
                    operand_ty: op_ty,
                    operand,
                });
                self.emit(IrInst::Copy { dst, src: neg_v });
                self.terminate(Terminator::Jump { target: done_bb });
                self.cur_bb = pos_bb;
                self.emit(IrInst::Copy { dst, src: operand });
                self.terminate(Terminator::Jump { target: done_bb });
                self.cur_bb = done_bb;
                Some(dst)
            }
            IntrinsicOp::SignedIsNegative | IntrinsicOp::SignedIsPositive => {
                let op_ty = self.module.lower_ty(&args[0].ty);
                let operand = self.lower_expr(&args[0]).expect("signed predicate operand");
                let cmp_op = if op == IntrinsicOp::SignedIsNegative {
                    IrBinOp::Lt
                } else {
                    IrBinOp::Gt
                };
                if op_ty == IrType::BigIntPtr {
                    let sig = self.new_local(IrType::I32);
                    self.emit(IrInst::BigIntUnary {
                        dst: sig,
                        op: IrBigIntUnaryOp::Signum,
                        src: operand,
                    });
                    let z32 = self.emit_int_const(IrType::I32, 0);
                    let dst = self.new_local(IrType::Bool);
                    self.emit(IrInst::BinOp {
                        dst,
                        op: cmp_op,
                        operand_ty: IrType::I32,
                        lhs: sig,
                        rhs: z32,
                    });
                    return Some(dst);
                }
                let zero = self.emit_int_const(op_ty, 0);
                let dst = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst,
                    op: cmp_op,
                    operand_ty: op_ty,
                    lhs: operand,
                    rhs: zero,
                });
                Some(dst)
            }
            IntrinsicOp::SignedSignum => {
                let op_ty = self.module.lower_ty(&args[0].ty);
                let operand = self.lower_expr(&args[0]).expect("signed signum operand");
                if op_ty == IrType::BigIntPtr {
                    let dst = self.new_local(IrType::I32);
                    self.emit(IrInst::BigIntUnary {
                        dst,
                        op: IrBigIntUnaryOp::Signum,
                        src: operand,
                    });
                    return Some(dst);
                }
                let zero = self.emit_int_const(op_ty, 0);
                let is_neg = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_neg,
                    op: IrBinOp::Lt,
                    operand_ty: op_ty,
                    lhs: operand,
                    rhs: zero,
                });
                let dst = self.new_local(IrType::I32);
                let neg_bb = self.new_block();
                let non_neg_bb = self.new_block();
                let pos_bb = self.new_block();
                let zero_bb = self.new_block();
                let done_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_neg,
                    then_bb: neg_bb,
                    else_bb: non_neg_bb,
                });
                self.cur_bb = neg_bb;
                let m1 = self.emit_int_const(IrType::I32, -1);
                self.emit(IrInst::Copy { dst, src: m1 });
                self.terminate(Terminator::Jump { target: done_bb });
                self.cur_bb = non_neg_bb;
                let is_pos = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_pos,
                    op: IrBinOp::Gt,
                    operand_ty: op_ty,
                    lhs: operand,
                    rhs: zero,
                });
                self.terminate(Terminator::Branch {
                    cond: is_pos,
                    then_bb: pos_bb,
                    else_bb: zero_bb,
                });
                self.cur_bb = pos_bb;
                let p1 = self.emit_int_const(IrType::I32, 1);
                self.emit(IrInst::Copy { dst, src: p1 });
                self.terminate(Terminator::Jump { target: done_bb });
                self.cur_bb = zero_bb;
                let z0 = self.emit_int_const(IrType::I32, 0);
                self.emit(IrInst::Copy { dst, src: z0 });
                self.terminate(Terminator::Jump { target: done_bb });
                self.cur_bb = done_bb;
                Some(dst)
            }
            IntrinsicOp::Assert => {
                let cond = self.lower_expr(&args[0]).expect("assert cond");
                let msg = args.get(1).and_then(|m| self.lower_expr(m));
                self.emit(IrInst::Assert { cond, msg });
                None
            }

            // ===== Map[K, V] & Set[T] (Fixed-Seed Flat Hash / IndexMap) =====
            IntrinsicOp::MapNew | IntrinsicOp::SetNew => {
                let (key_ty, val_ty) = match res_ty {
                    Ty::Map(k, v) => (Some(k.as_ref()), Some(v.as_ref())),
                    Ty::Set(k) => (Some(k.as_ref()), None),
                    _ => (None, None),
                };
                let key_ir_ty = key_ty
                    .map(|k| self.module.lower_ty(k))
                    .unwrap_or(IrType::I64);
                let val_ir_ty = val_ty
                    .map(|v| self.module.lower_ty(v))
                    .unwrap_or(IrType::I64);
                let key_is_str = matches!(key_ty, Some(Ty::String));
                let (hash_fn, eq_fn) = match key_ty {
                    Some(k @ (Ty::Struct(_) | Ty::Enum(_) | Ty::F32 | Ty::F64 | Ty::BigInt)) => (
                        self.module.find_trait_method_fn("Hash", k, "hash"),
                        self.module.find_trait_method_fn("Eq", k, "eq"),
                    ),
                    _ => (None, None),
                };
                let dst = self.new_local(IrType::MapPtr);
                self.emit(IrInst::MapNew {
                    dst,
                    key_is_str,
                    key_ty: key_ir_ty,
                    val_ty: val_ir_ty,
                    hash_fn,
                    eq_fn,
                });
                Some(dst)
            }
            IntrinsicOp::MapLen | IntrinsicOp::SetLen => {
                let map = self.lower_expr(&args[0]).expect("map");
                let dst = self.new_local(IrType::Usize);
                self.emit(IrInst::MapLen { dst, map });
                Some(dst)
            }
            IntrinsicOp::MapInsert => {
                let map = self.lower_expr(&args[0]).expect("map");
                let key_ty = self.module.lower_ty(&args[1].ty);
                let key = self.lower_expr(&args[1]).expect("key");
                let val_ty = self.module.lower_ty(&args[2].ty);
                let val = self.lower_expr(&args[2]).unwrap_or_else(|| {
                    let z = self.new_local(IrType::I64);
                    self.emit(IrInst::ConstI64 { dst: z, val: 0 });
                    z
                });
                let dst = self.new_local(IrType::MapPtr);
                self.emit(IrInst::MapInsert {
                    dst,
                    map,
                    key,
                    val,
                    key_ty,
                    val_ty,
                });
                Some(dst)
            }
            IntrinsicOp::SetInsert => {
                let map = self.lower_expr(&args[0]).expect("set");
                let key_ty = self.module.lower_ty(&args[1].ty);
                let key = self.lower_expr(&args[1]).expect("elem");
                let dummy_val = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: dummy_val,
                    val: 1,
                });
                let dst = self.new_local(IrType::MapPtr);
                self.emit(IrInst::MapInsert {
                    dst,
                    map,
                    key,
                    val: dummy_val,
                    key_ty,
                    val_ty: IrType::I64,
                });
                Some(dst)
            }
            IntrinsicOp::MapGet => {
                let map = self.lower_expr(&args[0]).expect("map");
                let key_ty = self.module.lower_ty(&args[1].ty);
                let key = self.lower_expr(&args[1]).expect("key");
                let val_ty = match res_ty {
                    Ty::Option(v) => self.module.lower_ty(v),
                    _ => IrType::I64,
                };
                let opt_enum_id = extract_enum_id(ir_ty);
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::MapGet {
                    dst,
                    map,
                    key,
                    key_ty,
                    val_ty,
                    opt_enum_id,
                });
                Some(dst)
            }
            IntrinsicOp::MapContains | IntrinsicOp::SetContains => {
                let map = self.lower_expr(&args[0]).expect("map");
                let key_ty = self.module.lower_ty(&args[1].ty);
                let key = self.lower_expr(&args[1]).expect("key");
                let dst = self.new_local(IrType::Bool);
                self.emit(IrInst::MapContains {
                    dst,
                    map,
                    key,
                    key_ty,
                });
                Some(dst)
            }
            IntrinsicOp::MapRemove | IntrinsicOp::SetRemove => {
                let map = self.lower_expr(&args[0]).expect("map");
                let key_ty = self.module.lower_ty(&args[1].ty);
                let key = self.lower_expr(&args[1]).expect("key");
                let dst = self.new_local(IrType::MapPtr);
                self.emit(IrInst::MapRemove {
                    dst,
                    map,
                    key,
                    key_ty,
                });
                Some(dst)
            }
            IntrinsicOp::MapKeys | IntrinsicOp::SetToVec => {
                let map = self.lower_expr(&args[0]).expect("map");
                let key_ty = match res_ty {
                    Ty::Vec(k) => self.module.lower_ty(k),
                    _ => IrType::I64,
                };
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::MapKeys { dst, map, key_ty });
                Some(dst)
            }
            IntrinsicOp::MapValues => {
                let map = self.lower_expr(&args[0]).expect("map");
                let val_ty = match res_ty {
                    Ty::Vec(v) => self.module.lower_ty(v),
                    _ => IrType::I64,
                };
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::MapValues { dst, map, val_ty });
                Some(dst)
            }
            IntrinsicOp::SetUnion => {
                let a = self.lower_expr(&args[0]).expect("set a");
                let b = self.lower_expr(&args[1]).expect("set b");
                let elem_ty = match res_ty {
                    Ty::Set(e) => self.module.lower_ty(e),
                    _ => IrType::I64,
                };
                Some(self.lower_set_union(a, b, elem_ty))
            }
            IntrinsicOp::SetIntersection => {
                let a = self.lower_expr(&args[0]).expect("set a");
                let b = self.lower_expr(&args[1]).expect("set b");
                let (elem_gob_ty, elem_ty) = match res_ty {
                    Ty::Set(e) => (e.as_ref().clone(), self.module.lower_ty(e)),
                    _ => (Ty::I64, IrType::I64),
                };
                Some(self.lower_set_intersection(a, b, &elem_gob_ty, elem_ty))
            }
            IntrinsicOp::SetDifference => {
                let a = self.lower_expr(&args[0]).expect("set a");
                let b = self.lower_expr(&args[1]).expect("set b");
                let elem_ty = match res_ty {
                    Ty::Set(e) => self.module.lower_ty(e),
                    _ => IrType::I64,
                };
                Some(self.lower_set_difference(a, b, elem_ty))
            }

            // ===== SortedMap[K, V] =====
            IntrinsicOp::SortedMapNew => {
                let (key_ty_ast, val_ty_ast) = match res_ty {
                    Ty::SortedMap(k, v) => (Some(k.as_ref()), Some(v.as_ref())),
                    _ => (None, None),
                };
                let key_is_str = matches!(key_ty_ast, Some(Ty::String));
                let key_ty = key_ty_ast.map_or(IrType::I64, |t| self.module.lower_ty(t));
                let val_ty = val_ty_ast.map_or(IrType::I64, |t| self.module.lower_ty(t));
                let cmp_fn = match key_ty_ast {
                    Some(k @ (Ty::Struct(_) | Ty::Enum(_) | Ty::F32 | Ty::F64 | Ty::BigInt)) => {
                        self.module.find_trait_method_fn("Ord", k, "cmp")
                    }
                    _ => None,
                };
                let dst = self.new_local(IrType::SortedMapPtr);
                self.emit(IrInst::SortedMapNew {
                    dst,
                    key_is_str,
                    key_ty,
                    val_ty,
                    cmp_fn,
                });
                Some(dst)
            }
            IntrinsicOp::SortedMapLen => {
                let map = self.lower_expr(&args[0]).expect("sorted map");
                let dst = self.new_local(IrType::Usize);
                self.emit(IrInst::SortedMapLen { dst, map });
                Some(dst)
            }
            IntrinsicOp::SortedMapInsert => {
                let map = self.lower_expr(&args[0]).expect("sorted map");
                let key_ty = self.module.lower_ty(&args[1].ty);
                let key = self.lower_expr(&args[1]).expect("key");
                let val_ty = self.module.lower_ty(&args[2].ty);
                let val = self.lower_expr(&args[2]).expect("val");
                let dst = self.new_local(IrType::SortedMapPtr);
                self.emit(IrInst::SortedMapInsert {
                    dst,
                    map,
                    key,
                    val,
                    key_ty,
                    val_ty,
                });
                Some(dst)
            }
            IntrinsicOp::SortedMapGet => {
                let map = self.lower_expr(&args[0]).expect("sorted map");
                let key_ty = self.module.lower_ty(&args[1].ty);
                let key = self.lower_expr(&args[1]).expect("key");
                let val_ty = match res_ty {
                    Ty::Option(v) => self.module.lower_ty(v),
                    _ => IrType::I64,
                };
                let opt_enum_id = extract_enum_id(ir_ty);
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::SortedMapGet {
                    dst,
                    map,
                    key,
                    key_ty,
                    val_ty,
                    opt_enum_id,
                });
                Some(dst)
            }
            IntrinsicOp::SortedMapMinKey => {
                let map = self.lower_expr(&args[0]).expect("sorted map");
                let key_ty = match res_ty {
                    Ty::Option(k) => self.module.lower_ty(k),
                    _ => IrType::I64,
                };
                let opt_enum_id = extract_enum_id(ir_ty);
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::SortedMapMinKey {
                    dst,
                    map,
                    key_ty,
                    opt_enum_id,
                });
                Some(dst)
            }
            IntrinsicOp::SortedMapKeys => {
                let map = self.lower_expr(&args[0]).expect("sorted map");
                let key_ty = match res_ty {
                    Ty::Vec(k) => self.module.lower_ty(k),
                    _ => IrType::I64,
                };
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::SortedMapKeys { dst, map, key_ty });
                Some(dst)
            }

            // ===== Heap[T] =====
            IntrinsicOp::HeapNew => {
                let elem_ty = match res_ty {
                    Ty::Heap(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let dst = self.new_local(IrType::HeapPtr);
                self.emit(IrInst::HeapNew { dst, elem_ty });
                Some(dst)
            }
            IntrinsicOp::HeapLen => {
                let heap = self.lower_expr(&args[0]).expect("heap");
                let dst = self.new_local(IrType::Usize);
                self.emit(IrInst::HeapLen { dst, heap });
                Some(dst)
            }
            IntrinsicOp::HeapPush => {
                let heap = self.lower_expr(&args[0]).expect("heap");
                let elem_ty = self.module.lower_ty(&args[1].ty);
                let val = self.lower_expr(&args[1]).expect("val");
                let dst = self.new_local(IrType::HeapPtr);
                self.emit(IrInst::HeapPush {
                    dst,
                    heap,
                    val,
                    elem_ty,
                });
                Some(dst)
            }
            IntrinsicOp::HeapPeek => {
                let heap = self.lower_expr(&args[0]).expect("heap");
                let elem_ty = match res_ty {
                    Ty::Option(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let opt_enum_id = extract_enum_id(ir_ty);
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::HeapPeek {
                    dst,
                    heap,
                    elem_ty,
                    opt_enum_id,
                });
                Some(dst)
            }
            IntrinsicOp::HeapPop => {
                let heap = self.lower_expr(&args[0]).expect("heap");
                let (elem_ty, opt_enum_id) = match res_ty {
                    Ty::Tuple(ts) => {
                        let opt_ir = self.module.lower_ty(&ts[1]);
                        let elem = match &ts[1] {
                            Ty::Option(e) => self.module.lower_ty(e),
                            _ => IrType::I64,
                        };
                        (elem, extract_enum_id(opt_ir))
                    }
                    _ => unreachable!("Heap.pop returns tuple"),
                };
                let IrType::StructPtr(tuple_sid) = ir_ty else {
                    unreachable!("Heap.pop returns StructPtr");
                };
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::HeapPop {
                    dst,
                    heap,
                    elem_ty,
                    tuple_sid,
                    opt_enum_id,
                });
                Some(dst)
            }

            // ===== Grid[T] =====
            IntrinsicOp::GridNew => {
                let width = self.lower_expr(&args[0]).expect("width");
                let height = self.lower_expr(&args[1]).expect("height");
                let elem_ty = self.module.lower_ty(&args[2].ty);
                let fill = self.lower_expr(&args[2]).expect("fill");
                let dst = self.new_local(IrType::GridPtr);
                self.emit(IrInst::GridNew {
                    dst,
                    width,
                    height,
                    fill,
                    elem_ty,
                });
                Some(dst)
            }
            IntrinsicOp::GridWidth => {
                let grid = self.lower_expr(&args[0]).expect("grid");
                let dst = self.new_local(IrType::Usize);
                self.emit(IrInst::GridWidth { dst, grid });
                Some(dst)
            }
            IntrinsicOp::GridHeight => {
                let grid = self.lower_expr(&args[0]).expect("grid");
                let dst = self.new_local(IrType::Usize);
                self.emit(IrInst::GridHeight { dst, grid });
                Some(dst)
            }
            IntrinsicOp::GridGet => {
                let grid = self.lower_expr(&args[0]).expect("grid");
                let x = self.lower_expr(&args[1]).expect("x");
                let y = self.lower_expr(&args[2]).expect("y");
                let elem_ty = match res_ty {
                    Ty::Option(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let opt_enum_id = extract_enum_id(ir_ty);
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::GridGet {
                    dst,
                    grid,
                    x,
                    y,
                    elem_ty,
                    opt_enum_id,
                });
                Some(dst)
            }
            IntrinsicOp::GridSet => {
                let grid = self.lower_expr(&args[0]).expect("grid");
                let x = self.lower_expr(&args[1]).expect("x");
                let y = self.lower_expr(&args[2]).expect("y");
                let elem_ty = self.module.lower_ty(&args[3].ty);
                let val = self.lower_expr(&args[3]).expect("val");
                let dst = self.new_local(IrType::GridPtr);
                self.emit(IrInst::GridSet {
                    dst,
                    grid,
                    x,
                    y,
                    val,
                    elem_ty,
                });
                Some(dst)
            }

            // ===== SoaVec[T] (Phase 1: flat POD, 32-byte aligned columns) =====
            IntrinsicOp::SoaNew => {
                let sid = match res_ty {
                    Ty::SoaVec(inner) => match &**inner {
                        Ty::Struct(id) => StructId(id.0 as u32),
                        _ => return None,
                    },
                    _ => return None,
                };
                let dst = self.new_local(IrType::SoaVecPtr);
                self.emit(IrInst::SoaNew {
                    dst,
                    struct_id: sid,
                });
                Some(dst)
            }
            IntrinsicOp::SoaWithCapacity => {
                let sid = match res_ty {
                    Ty::SoaVec(inner) => match &**inner {
                        Ty::Struct(id) => StructId(id.0 as u32),
                        _ => return None,
                    },
                    _ => return None,
                };
                let cap_ty = self.module.lower_ty(&args[0].ty);
                let raw_cap = self.lower_expr(&args[0]).expect("SoaVec with_capacity cap");
                let cap = self.emit_as_i64(raw_cap, cap_ty);
                let dst = self.new_local(IrType::SoaVecPtr);
                self.emit(IrInst::SoaWithCapacity {
                    dst,
                    struct_id: sid,
                    cap,
                });
                Some(dst)
            }
            IntrinsicOp::SoaLen => {
                let vec = self.lower_expr(&args[0]).expect("soa vec");
                let dst = self.new_local(IrType::Usize);
                self.emit(IrInst::SoaLen { dst, vec });
                Some(dst)
            }
            IntrinsicOp::SoaPush => {
                let vec = self.lower_expr(&args[0]).expect("soa vec");
                let sid = match &args[0].ty {
                    Ty::SoaVec(inner) => match &**inner {
                        Ty::Struct(id) => Some(StructId(id.0 as u32)),
                        _ => None,
                    },
                    _ => None,
                };
                let mut vals = Vec::new();
                match &args[1].kind {
                    TypedExprKind::NominalTuple { fields, .. } => {
                        for fe in fields {
                            let l = self
                                .lower_expr(fe)
                                .unwrap_or_else(|| self.new_local(IrType::Unit));
                            vals.push(l);
                        }
                    }
                    _ => {
                        let base = self.lower_expr(&args[1]).expect("soa push element");
                        if let Some(sid) = sid {
                            let ftys: Vec<IrType> = self.module.structs[sid.0 as usize]
                                .fields
                                .iter()
                                .map(|f| f.ty)
                                .collect();
                            for (i, fty) in ftys.into_iter().enumerate() {
                                let dst_f = self.new_local(fty);
                                self.emit(IrInst::StructGet {
                                    dst: dst_f,
                                    base,
                                    struct_id: sid,
                                    field_idx: i,
                                });
                                vals.push(dst_f);
                            }
                        }
                    }
                }
                let dst = self.new_local(IrType::SoaVecPtr);
                self.emit(IrInst::SoaPush { dst, vec, vals });
                Some(dst)
            }
            IntrinsicOp::SoaSwapRemove => {
                let vec = self.lower_expr(&args[0]).expect("soa vec");
                let index = self.lower_expr(&args[1]).expect("soa index");
                let dst = self.new_local(IrType::SoaVecPtr);
                self.emit(IrInst::SoaSwapRemove { dst, vec, index });
                Some(dst)
            }
            IntrinsicOp::SoaColGet(col) => {
                let vec = self.lower_expr(&args[0]).expect("soa vec");
                let index = self.lower_expr(&args[1]).expect("soa index");
                let elem_ty = ir_ty;
                let dst = self.new_local(elem_ty);
                self.emit(IrInst::SoaColGet {
                    dst,
                    vec,
                    col,
                    index,
                    elem_ty,
                });
                Some(dst)
            }
            IntrinsicOp::SoaColSet(col) => {
                let vec = self.lower_expr(&args[0]).expect("soa vec");
                let index = self.lower_expr(&args[1]).expect("soa index");
                let elem_ty = self.module.lower_ty(&args[2].ty);
                let val = self.lower_expr(&args[2]).expect("soa col value");
                let dst = self.new_local(IrType::SoaVecPtr);
                self.emit(IrInst::SoaColSet {
                    dst,
                    vec,
                    col,
                    index,
                    val,
                    elem_ty,
                });
                Some(dst)
            }

            // ===== BitSet =====
            IntrinsicOp::BitSetNew => {
                let dst = self.new_local(IrType::BitSetPtr);
                self.emit(IrInst::BitSetNew { dst });
                Some(dst)
            }
            IntrinsicOp::BitSetInsert => {
                let bs = self.lower_expr(&args[0]).expect("bitset");
                let bit = self.lower_expr(&args[1]).expect("bit");
                let dst = self.new_local(IrType::BitSetPtr);
                self.emit(IrInst::BitSetInsert { dst, bs, bit });
                Some(dst)
            }
            IntrinsicOp::BitSetRemove => {
                let bs = self.lower_expr(&args[0]).expect("bitset");
                let bit = self.lower_expr(&args[1]).expect("bit");
                let dst = self.new_local(IrType::BitSetPtr);
                self.emit(IrInst::BitSetRemove { dst, bs, bit });
                Some(dst)
            }
            IntrinsicOp::BitSetContains => {
                let bs = self.lower_expr(&args[0]).expect("bitset");
                let bit = self.lower_expr(&args[1]).expect("bit");
                let dst = self.new_local(IrType::Bool);
                self.emit(IrInst::BitSetContains { dst, bs, bit });
                Some(dst)
            }
            IntrinsicOp::BitSetLen => {
                let bs = self.lower_expr(&args[0]).expect("bitset");
                let dst = self.new_local(IrType::Usize);
                self.emit(IrInst::BitSetLen { dst, bs });
                Some(dst)
            }

            // ===== Math & Bit Intrinsics (`std.math`) =====
            IntrinsicOp::MathMulModU64 => {
                let a = self.lower_expr(&args[0]).expect("a");
                let b = self.lower_expr(&args[1]).expect("b");
                let modulus = self.lower_expr(&args[2]).expect("modulus");
                let dst = self.new_local(IrType::U64);
                self.emit(IrInst::MulModU64 { dst, a, b, modulus });
                Some(dst)
            }
            IntrinsicOp::BitPopcount
            | IntrinsicOp::BitLeadingZeros
            | IntrinsicOp::BitTrailingZeros => {
                let src = self.lower_expr(&args[0]).expect("bit arg");
                let operand_ty = self.module.lower_ty(&args[0].ty);
                let bop = match op {
                    IntrinsicOp::BitPopcount => IrBitUnaryOp::Popcount,
                    IntrinsicOp::BitLeadingZeros => IrBitUnaryOp::LeadingZeros,
                    _ => IrBitUnaryOp::TrailingZeros,
                };
                let dst = self.new_local(IrType::U32);
                self.emit(IrInst::BitUnary {
                    dst,
                    op: bop,
                    operand_ty,
                    src,
                });
                Some(dst)
            }
            IntrinsicOp::MathSqrt
            | IntrinsicOp::MathCbrt
            | IntrinsicOp::MathFloor
            | IntrinsicOp::MathCeil
            | IntrinsicOp::MathRound
            | IntrinsicOp::MathAbs
            | IntrinsicOp::MathLn
            | IntrinsicOp::MathLog2
            | IntrinsicOp::MathLog10
            | IntrinsicOp::MathExp
            | IntrinsicOp::MathSin
            | IntrinsicOp::MathCos
            | IntrinsicOp::MathTan => {
                let src = self.lower_expr(&args[0]).expect("f64 arg");
                let mop = match op {
                    IntrinsicOp::MathSqrt => IrMathF64UnaryOp::Sqrt,
                    IntrinsicOp::MathCbrt => IrMathF64UnaryOp::Cbrt,
                    IntrinsicOp::MathFloor => IrMathF64UnaryOp::Floor,
                    IntrinsicOp::MathCeil => IrMathF64UnaryOp::Ceil,
                    IntrinsicOp::MathRound => IrMathF64UnaryOp::Round,
                    IntrinsicOp::MathAbs => IrMathF64UnaryOp::Abs,
                    IntrinsicOp::MathLn => IrMathF64UnaryOp::Ln,
                    IntrinsicOp::MathLog2 => IrMathF64UnaryOp::Log2,
                    IntrinsicOp::MathLog10 => IrMathF64UnaryOp::Log10,
                    IntrinsicOp::MathExp => IrMathF64UnaryOp::Exp,
                    IntrinsicOp::MathSin => IrMathF64UnaryOp::Sin,
                    IntrinsicOp::MathCos => IrMathF64UnaryOp::Cos,
                    _ => IrMathF64UnaryOp::Tan,
                };
                let dst = self.new_local(IrType::F64);
                self.emit(IrInst::MathF64Unary { dst, op: mop, src });
                Some(dst)
            }
            IntrinsicOp::MathHypot | IntrinsicOp::MathAtan2 => {
                let lhs = self.lower_expr(&args[0]).expect("lhs");
                let rhs = self.lower_expr(&args[1]).expect("rhs");
                let mop = if op == IntrinsicOp::MathHypot {
                    IrMathF64BinaryOp::Hypot
                } else {
                    IrMathF64BinaryOp::Atan2
                };
                let dst = self.new_local(IrType::F64);
                self.emit(IrInst::MathF64Binary {
                    dst,
                    op: mop,
                    lhs,
                    rhs,
                });
                Some(dst)
            }
            IntrinsicOp::SysArgs => {
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::HostCall {
                    dst: Some(dst),
                    op: HostOp::SysArgs,
                    args: Vec::new(),
                    aux_enum_id: None,
                    aux_struct_id: None,
                });
                Some(dst)
            }
            IntrinsicOp::SysEnv => {
                let key = self.lower_expr(&args[0]).expect("Sys.env key");
                let opt_eid = extract_enum_id(ir_ty);
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::HostCall {
                    dst: Some(dst),
                    op: HostOp::SysEnv,
                    args: vec![key],
                    aux_enum_id: Some(opt_eid),
                    aux_struct_id: None,
                });
                Some(dst)
            }
            IntrinsicOp::SysExit => {
                let code = self.lower_expr(&args[0]).expect("Sys.exit code");
                self.emit(IrInst::HostCall {
                    dst: None,
                    op: HostOp::SystemExit,
                    args: vec![code],
                    aux_enum_id: None,
                    aux_struct_id: None,
                });
                self.terminate(Terminator::Unreachable);
                None
            }
            IntrinsicOp::SysCwd => {
                let res_eid = extract_enum_id(ir_ty);
                let pair_sid = match res_ty {
                    Ty::Result(_, err_ty) => match self.module.lower_ty(err_ty) {
                        IrType::StructPtr(sid) => sid,
                        _ => unreachable!(
                            "Sys.__cwd error payload must be (i32, String) tuple struct"
                        ),
                    },
                    _ => unreachable!("Sys.__cwd must return Result[String, (i32, String)]"),
                };
                let dst = self.new_local(ir_ty);
                self.emit(IrInst::HostCall {
                    dst: Some(dst),
                    op: HostOp::SysCwd,
                    args: Vec::new(),
                    aux_enum_id: Some(res_eid),
                    aux_struct_id: Some(pair_sid),
                });
                Some(dst)
            }
            IntrinsicOp::SysOs => {
                let dst = self.new_local(IrType::StringPtr);
                self.emit(IrInst::HostCall {
                    dst: Some(dst),
                    op: HostOp::SysOs,
                    args: Vec::new(),
                    aux_enum_id: None,
                    aux_struct_id: None,
                });
                Some(dst)
            }
            IntrinsicOp::SysArch => {
                let dst = self.new_local(IrType::StringPtr);
                self.emit(IrInst::HostCall {
                    dst: Some(dst),
                    op: HostOp::SysArch,
                    args: Vec::new(),
                    aux_enum_id: None,
                    aux_struct_id: None,
                });
                Some(dst)
            }
            IntrinsicOp::BigIntFromI64 => {
                let val = self.lower_expr(&args[0]).expect("i64");
                let dst = self.new_local(IrType::BigIntPtr);
                self.emit(IrInst::BigIntFromI64 { dst, val });
                Some(dst)
            }
            IntrinsicOp::BigIntFromU64 => {
                let val = self.lower_expr(&args[0]).expect("u64");
                let dst = self.new_local(IrType::BigIntPtr);
                self.emit(IrInst::BigIntFromU64 { dst, val });
                Some(dst)
            }
            IntrinsicOp::BigIntToI64 | IntrinsicOp::BigIntToU64 => {
                let src = self.lower_expr(&args[0]).expect("BigInt");
                let is_unsigned = matches!(op, IntrinsicOp::BigIntToU64);
                let elem_ty = if is_unsigned {
                    IrType::U64
                } else {
                    IrType::I64
                };
                let opt_eid = self.module.intern_option_enum(elem_ty);
                let dst_ok = self.new_local(IrType::Bool);
                let dst_val = self.new_local(elem_ty);
                if is_unsigned {
                    self.emit(IrInst::BigIntToU64 {
                        dst_ok,
                        dst_val,
                        src,
                    });
                } else {
                    self.emit(IrInst::BigIntToI64 {
                        dst_ok,
                        dst_val,
                        src,
                    });
                }
                let res = self.new_local(IrType::EnumPtr(opt_eid));
                let some_bb = self.new_block();
                let none_bb = self.new_block();
                let exit_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: dst_ok,
                    then_bb: some_bb,
                    else_bb: none_bb,
                });
                self.cur_bb = some_bb;
                self.emit(IrInst::EnumNew {
                    dst: res,
                    enum_id: opt_eid,
                    tag: OPTION_TAG_SOME,
                    payloads: vec![dst_val],
                });
                self.terminate(Terminator::Jump { target: exit_bb });
                self.cur_bb = none_bb;
                self.emit(IrInst::EnumNew {
                    dst: res,
                    enum_id: opt_eid,
                    tag: OPTION_TAG_NONE,
                    payloads: vec![],
                });
                self.terminate(Terminator::Jump { target: exit_bb });
                self.cur_bb = exit_bb;
                Some(res)
            }
            IntrinsicOp::BigIntToF64 => {
                let src = self.lower_expr(&args[0]).expect("BigInt");
                let dst = self.new_local(IrType::F64);
                self.emit(IrInst::BigIntToF64 { dst, src });
                Some(dst)
            }
            IntrinsicOp::BigIntNeg
            | IntrinsicOp::BigIntAbs
            | IntrinsicOp::BigIntBitLen
            | IntrinsicOp::BigIntSignum
            | IntrinsicOp::BigIntIsZero
            | IntrinsicOp::BigIntHash
            | IntrinsicOp::BigIntToString => {
                let src = self.lower_expr(&args[0]).expect("BigInt");
                let (bi_op, dst_ty) = match op {
                    IntrinsicOp::BigIntNeg => (IrBigIntUnaryOp::Neg, IrType::BigIntPtr),
                    IntrinsicOp::BigIntAbs => (IrBigIntUnaryOp::Abs, IrType::BigIntPtr),
                    IntrinsicOp::BigIntBitLen => (IrBigIntUnaryOp::BitLen, IrType::U64),
                    IntrinsicOp::BigIntSignum => (IrBigIntUnaryOp::Signum, IrType::I32),
                    IntrinsicOp::BigIntIsZero => (IrBigIntUnaryOp::IsZero, IrType::Bool),
                    IntrinsicOp::BigIntHash => (IrBigIntUnaryOp::Hash, IrType::U64),
                    IntrinsicOp::BigIntToString => (IrBigIntUnaryOp::ToString, IrType::StringPtr),
                    _ => unreachable!(),
                };
                let dst = self.new_local(dst_ty);
                self.emit(IrInst::BigIntUnary {
                    dst,
                    op: bi_op,
                    src,
                });
                Some(dst)
            }
            IntrinsicOp::BigIntAdd
            | IntrinsicOp::BigIntSub
            | IntrinsicOp::BigIntMul
            | IntrinsicOp::BigIntDiv
            | IntrinsicOp::BigIntRem
            | IntrinsicOp::BigIntGcd
            | IntrinsicOp::BigIntEq
            | IntrinsicOp::BigIntCmp => {
                let lhs = self.lower_expr(&args[0]).expect("BigInt lhs");
                let rhs = self.lower_expr(&args[1]).expect("BigInt rhs");
                let (bi_op, dst_ty) = match op {
                    IntrinsicOp::BigIntAdd => (IrBigIntBinaryOp::Add, IrType::BigIntPtr),
                    IntrinsicOp::BigIntSub => (IrBigIntBinaryOp::Sub, IrType::BigIntPtr),
                    IntrinsicOp::BigIntMul => (IrBigIntBinaryOp::Mul, IrType::BigIntPtr),
                    IntrinsicOp::BigIntDiv => (IrBigIntBinaryOp::Div, IrType::BigIntPtr),
                    IntrinsicOp::BigIntRem => (IrBigIntBinaryOp::Rem, IrType::BigIntPtr),
                    IntrinsicOp::BigIntGcd => (IrBigIntBinaryOp::Gcd, IrType::BigIntPtr),
                    IntrinsicOp::BigIntEq => (IrBigIntBinaryOp::Eq, IrType::Bool),
                    IntrinsicOp::BigIntCmp => (IrBigIntBinaryOp::Cmp, IrType::I64),
                    _ => unreachable!(),
                };
                let dst = self.new_local(dst_ty);
                self.emit(IrInst::BigIntBinary {
                    dst,
                    op: bi_op,
                    lhs,
                    rhs,
                });
                Some(dst)
            }
            IntrinsicOp::BigIntPow => {
                let base = self.lower_expr(&args[0]).expect("BigInt base");
                let exp = self.lower_expr(&args[1]).expect("u32 exp");
                let dst = self.new_local(IrType::BigIntPtr);
                self.emit(IrInst::BigIntPow { dst, base, exp });
                Some(dst)
            }
            IntrinsicOp::BigIntModPow => {
                let base = self.lower_expr(&args[0]).expect("BigInt base");
                let exp = self.lower_expr(&args[1]).expect("BigInt exp");
                let modulus = self.lower_expr(&args[2]).expect("BigInt modulus");
                let dst = self.new_local(IrType::BigIntPtr);
                self.emit(IrInst::BigIntModPow {
                    dst,
                    base,
                    exp,
                    modulus,
                });
                Some(dst)
            }
            IntrinsicOp::RegexCompile => {
                let pattern = self.lower_expr(&args[0]).expect("regex pattern");
                let res_eid = extract_enum_id(ir_ty);
                let err_sid = match res_ty {
                    Ty::Result(_, err_ty) => match self.module.lower_ty(err_ty) {
                        IrType::StructPtr(sid) => sid,
                        other => panic!("expected RegexError struct, got {other:?}"),
                    },
                    other => panic!("expected Result[Regex, RegexError], got {other:?}"),
                };
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::RegexPtr);
                self.emit(IrInst::RegexCompile {
                    dst_err,
                    dst_val,
                    pattern,
                });
                let is_null = self.new_local(IrType::Bool);
                self.emit(IrInst::FfiPtrIsNull {
                    dst: is_null,
                    ptr: dst_val,
                });
                let res = self.new_local(ir_ty);
                let err_bb = self.new_block();
                let ok_bb = self.new_block();
                let exit_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_null,
                    then_bb: err_bb,
                    else_bb: ok_bb,
                });
                self.cur_bb = err_bb;
                let err_obj = self.new_local(IrType::StructPtr(err_sid));
                self.emit(IrInst::StructNew {
                    dst: err_obj,
                    struct_id: err_sid,
                    fields: vec![dst_err],
                });
                self.emit(IrInst::EnumNew {
                    dst: res,
                    enum_id: res_eid,
                    tag: RESULT_TAG_ERR,
                    payloads: vec![err_obj],
                });
                self.terminate(Terminator::Jump { target: exit_bb });
                self.cur_bb = ok_bb;
                self.emit(IrInst::EnumNew {
                    dst: res,
                    enum_id: res_eid,
                    tag: RESULT_TAG_OK,
                    payloads: vec![dst_val],
                });
                self.terminate(Terminator::Jump { target: exit_bb });
                self.cur_bb = exit_bb;
                Some(res)
            }
            IntrinsicOp::RegexIsMatch => {
                let re = self.lower_expr(&args[0]).expect("regex");
                let text = self.lower_expr(&args[1]).expect("text");
                let dst = self.new_local(IrType::Bool);
                self.emit(IrInst::RegexIsMatch { dst, re, text });
                Some(dst)
            }
            IntrinsicOp::RegexFind => {
                let re = self.lower_expr(&args[0]).expect("regex");
                let text = self.lower_expr(&args[1]).expect("text");
                let opt_eid = extract_enum_id(ir_ty);
                let match_sid = match res_ty {
                    Ty::Option(inner) => match self.module.lower_ty(inner) {
                        IrType::StructPtr(sid) => sid,
                        other => panic!("expected Match struct, got {other:?}"),
                    },
                    other => panic!("expected Option[Match], got {other:?}"),
                };
                let dst_found = self.new_local(IrType::Bool);
                let dst_start = self.new_local(IrType::Usize);
                let dst_end = self.new_local(IrType::Usize);
                self.emit(IrInst::RegexFind {
                    dst_found,
                    dst_start,
                    dst_end,
                    re,
                    text,
                });
                let res = self.new_local(ir_ty);
                let some_bb = self.new_block();
                let none_bb = self.new_block();
                let exit_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: dst_found,
                    then_bb: some_bb,
                    else_bb: none_bb,
                });
                self.cur_bb = some_bb;
                let m_text = self.new_local(IrType::StringPtr);
                self.emit(IrInst::RegexSliceUtf8 {
                    dst: m_text,
                    text,
                    start: dst_start,
                    end: dst_end,
                });
                let m_obj = self.new_local(IrType::StructPtr(match_sid));
                self.emit(IrInst::StructNew {
                    dst: m_obj,
                    struct_id: match_sid,
                    fields: vec![dst_start, dst_end, m_text],
                });
                self.emit(IrInst::EnumNew {
                    dst: res,
                    enum_id: opt_eid,
                    tag: OPTION_TAG_SOME,
                    payloads: vec![m_obj],
                });
                self.terminate(Terminator::Jump { target: exit_bb });
                self.cur_bb = none_bb;
                self.emit(IrInst::EnumNew {
                    dst: res,
                    enum_id: opt_eid,
                    tag: OPTION_TAG_NONE,
                    payloads: vec![],
                });
                self.terminate(Terminator::Jump { target: exit_bb });
                self.cur_bb = exit_bb;
                Some(res)
            }
            IntrinsicOp::RegexFindAll => {
                let re = self.lower_expr(&args[0]).expect("regex");
                let text = self.lower_expr(&args[1]).expect("text");
                let match_sid = match res_ty {
                    Ty::Vec(inner) => match self.module.lower_ty(inner) {
                        IrType::StructPtr(sid) => sid,
                        other => panic!("expected Match struct, got {other:?}"),
                    },
                    other => panic!("expected Vec[Match], got {other:?}"),
                };
                let match_ty = IrType::StructPtr(match_sid);
                let pairs = self.new_local(IrType::VecPtr);
                self.emit(IrInst::RegexFindAllPairs {
                    dst: pairs,
                    re,
                    text,
                });
                let n = self.new_local(IrType::I64);
                self.emit(IrInst::VecLen { dst: n, vec: pairs });
                let out = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecNew {
                    dst: out,
                    elem_ty: match_ty,
                });
                let i = self.emit_c_i64(0);
                let one = self.emit_c_i64(1);
                let two = self.emit_c_i64(2);

                let hdr_bb = self.new_block();
                let body_bb = self.new_block();
                let exit_bb = self.new_block();
                self.terminate(Terminator::Jump { target: hdr_bb });

                self.cur_bb = hdr_bb;
                let cond = self.emit_bin(IrBinOp::Lt, IrType::I64, i, n, IrType::Bool);
                self.terminate(Terminator::Branch {
                    cond,
                    then_bb: body_bb,
                    else_bb: exit_bb,
                });

                self.cur_bb = body_bb;
                let start = self.new_local(IrType::Usize);
                self.emit(IrInst::VecGetRaw {
                    dst: start,
                    vec: pairs,
                    index: i,
                    index_ty: IrType::I64,
                    elem_ty: IrType::Usize,
                });
                let i1 = self.emit_bin(IrBinOp::Add, IrType::I64, i, one, IrType::I64);
                let end = self.new_local(IrType::Usize);
                self.emit(IrInst::VecGetRaw {
                    dst: end,
                    vec: pairs,
                    index: i1,
                    index_ty: IrType::I64,
                    elem_ty: IrType::Usize,
                });
                let m_text = self.new_local(IrType::StringPtr);
                self.emit(IrInst::RegexSliceUtf8 {
                    dst: m_text,
                    text,
                    start,
                    end,
                });
                let m_obj = self.new_local(match_ty);
                self.emit(IrInst::StructNew {
                    dst: m_obj,
                    struct_id: match_sid,
                    fields: vec![start, end, m_text],
                });
                self.emit(IrInst::VecPush {
                    dst: out,
                    vec: out,
                    val: m_obj,
                    elem_ty: match_ty,
                });
                let next_i = self.emit_bin(IrBinOp::Add, IrType::I64, i, two, IrType::I64);
                self.emit(IrInst::Copy {
                    dst: i,
                    src: next_i,
                });
                self.terminate(Terminator::Jump { target: hdr_bb });

                self.cur_bb = exit_bb;
                Some(out)
            }
            IntrinsicOp::RegexCaptures => {
                let re = self.lower_expr(&args[0]).expect("regex");
                let text = self.lower_expr(&args[1]).expect("text");
                let opt_outer_eid = extract_enum_id(ir_ty);
                let opt_str_eid = self.module.intern_option_enum(IrType::StringPtr);
                let opt_str_ty = IrType::EnumPtr(opt_str_eid);

                let flat = self.new_local(IrType::VecPtr);
                self.emit(IrInst::RegexCapturesFlat {
                    dst: flat,
                    re,
                    text,
                });
                let n = self.new_local(IrType::I64);
                self.emit(IrInst::VecLen { dst: n, vec: flat });
                let zero = self.emit_c_i64(0);
                let is_empty = self.emit_bin(IrBinOp::Eq, IrType::I64, n, zero, IrType::Bool);

                let res = self.new_local(ir_ty);
                let none_outer_bb = self.new_block();
                let build_bb = self.new_block();
                let hdr_bb = self.new_block();
                let body_bb = self.new_block();
                let grp_none_bb = self.new_block();
                let grp_some_bb = self.new_block();
                let grp_push_bb = self.new_block();
                let done_bb = self.new_block();
                let exit_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_empty,
                    then_bb: none_outer_bb,
                    else_bb: build_bb,
                });

                self.cur_bb = none_outer_bb;
                self.emit(IrInst::EnumNew {
                    dst: res,
                    enum_id: opt_outer_eid,
                    tag: OPTION_TAG_NONE,
                    payloads: vec![],
                });
                self.terminate(Terminator::Jump { target: exit_bb });

                self.cur_bb = build_bb;
                let groups = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecNew {
                    dst: groups,
                    elem_ty: opt_str_ty,
                });
                let i = self.emit_c_i64(0);
                let one = self.emit_c_i64(1);
                let two = self.emit_c_i64(2);
                self.terminate(Terminator::Jump { target: hdr_bb });

                self.cur_bb = hdr_bb;
                let cond = self.emit_bin(IrBinOp::Lt, IrType::I64, i, n, IrType::Bool);
                self.terminate(Terminator::Branch {
                    cond,
                    then_bb: body_bb,
                    else_bb: done_bb,
                });

                self.cur_bb = body_bb;
                let s_i64 = self.new_local(IrType::I64);
                self.emit(IrInst::VecGetRaw {
                    dst: s_i64,
                    vec: flat,
                    index: i,
                    index_ty: IrType::I64,
                    elem_ty: IrType::I64,
                });
                let i1 = self.emit_bin(IrBinOp::Add, IrType::I64, i, one, IrType::I64);
                let e_i64 = self.new_local(IrType::I64);
                self.emit(IrInst::VecGetRaw {
                    dst: e_i64,
                    vec: flat,
                    index: i1,
                    index_ty: IrType::I64,
                    elem_ty: IrType::I64,
                });
                let is_miss = self.emit_bin(IrBinOp::Lt, IrType::I64, s_i64, zero, IrType::Bool);
                let opt_val = self.new_local(opt_str_ty);
                self.terminate(Terminator::Branch {
                    cond: is_miss,
                    then_bb: grp_none_bb,
                    else_bb: grp_some_bb,
                });

                self.cur_bb = grp_none_bb;
                self.emit(IrInst::EnumNew {
                    dst: opt_val,
                    enum_id: opt_str_eid,
                    tag: OPTION_TAG_NONE,
                    payloads: vec![],
                });
                self.terminate(Terminator::Jump { target: grp_push_bb });

                self.cur_bb = grp_some_bb;
                let s_u = self.new_local(IrType::Usize);
                self.emit(IrInst::IntCast {
                    dst: s_u,
                    src: s_i64,
                    from_ty: IrType::I64,
                    to_ty: IrType::Usize,
                });
                let e_u = self.new_local(IrType::Usize);
                self.emit(IrInst::IntCast {
                    dst: e_u,
                    src: e_i64,
                    from_ty: IrType::I64,
                    to_ty: IrType::Usize,
                });
                let g_str = self.new_local(IrType::StringPtr);
                self.emit(IrInst::RegexSliceUtf8 {
                    dst: g_str,
                    text,
                    start: s_u,
                    end: e_u,
                });
                self.emit(IrInst::EnumNew {
                    dst: opt_val,
                    enum_id: opt_str_eid,
                    tag: OPTION_TAG_SOME,
                    payloads: vec![g_str],
                });
                self.terminate(Terminator::Jump { target: grp_push_bb });

                self.cur_bb = grp_push_bb;
                self.emit(IrInst::VecPush {
                    dst: groups,
                    vec: groups,
                    val: opt_val,
                    elem_ty: opt_str_ty,
                });
                let next_i = self.emit_bin(IrBinOp::Add, IrType::I64, i, two, IrType::I64);
                self.emit(IrInst::Copy {
                    dst: i,
                    src: next_i,
                });
                self.terminate(Terminator::Jump { target: hdr_bb });

                self.cur_bb = done_bb;
                self.emit(IrInst::EnumNew {
                    dst: res,
                    enum_id: opt_outer_eid,
                    tag: OPTION_TAG_SOME,
                    payloads: vec![groups],
                });
                self.terminate(Terminator::Jump { target: exit_bb });

                self.cur_bb = exit_bb;
                Some(res)
            }
            IntrinsicOp::RegexCapturesAll => {
                let re = self.lower_expr(&args[0]).expect("regex");
                let text = self.lower_expr(&args[1]).expect("text");
                let opt_str_eid = self.module.intern_option_enum(IrType::StringPtr);
                let opt_str_ty = IrType::EnumPtr(opt_str_eid);

                let flat = self.new_local(IrType::VecPtr);
                let groups_u = self.new_local(IrType::Usize);
                self.emit(IrInst::RegexCapturesAllFlat {
                    dst_vec: flat,
                    dst_groups: groups_u,
                    re,
                    text,
                });
                let n = self.new_local(IrType::I64);
                self.emit(IrInst::VecLen { dst: n, vec: flat });
                let g_stride_u = self.new_local(IrType::I64);
                self.emit(IrInst::IntCast {
                    dst: g_stride_u,
                    src: groups_u,
                    from_ty: IrType::Usize,
                    to_ty: IrType::I64,
                });
                let two = self.emit_c_i64(2);
                let one = self.emit_c_i64(1);
                let zero = self.emit_c_i64(0);
                let match_stride =
                    self.emit_bin(IrBinOp::Mul, IrType::I64, g_stride_u, two, IrType::I64);

                let out = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecNew {
                    dst: out,
                    elem_ty: IrType::VecPtr,
                });
                let base = self.emit_c_i64(0);

                let outer_hdr = self.new_block();
                let outer_body = self.new_block();
                let inner_hdr = self.new_block();
                let inner_body = self.new_block();
                let grp_none_bb = self.new_block();
                let grp_some_bb = self.new_block();
                let grp_push_bb = self.new_block();
                let outer_push_bb = self.new_block();
                let exit_bb = self.new_block();
                self.terminate(Terminator::Jump { target: outer_hdr });

                self.cur_bb = outer_hdr;
                let outer_cond = self.emit_bin(IrBinOp::Lt, IrType::I64, base, n, IrType::Bool);
                self.terminate(Terminator::Branch {
                    cond: outer_cond,
                    then_bb: outer_body,
                    else_bb: exit_bb,
                });

                self.cur_bb = outer_body;
                let row = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecNew {
                    dst: row,
                    elem_ty: opt_str_ty,
                });
                let off = self.emit_c_i64(0);
                self.terminate(Terminator::Jump { target: inner_hdr });

                self.cur_bb = inner_hdr;
                let inner_cond =
                    self.emit_bin(IrBinOp::Lt, IrType::I64, off, match_stride, IrType::Bool);
                self.terminate(Terminator::Branch {
                    cond: inner_cond,
                    then_bb: inner_body,
                    else_bb: outer_push_bb,
                });

                self.cur_bb = inner_body;
                let idx_s = self.emit_bin(IrBinOp::Add, IrType::I64, base, off, IrType::I64);
                let idx_e = self.emit_bin(IrBinOp::Add, IrType::I64, idx_s, one, IrType::I64);
                let s_i64 = self.new_local(IrType::I64);
                self.emit(IrInst::VecGetRaw {
                    dst: s_i64,
                    vec: flat,
                    index: idx_s,
                    index_ty: IrType::I64,
                    elem_ty: IrType::I64,
                });
                let e_i64 = self.new_local(IrType::I64);
                self.emit(IrInst::VecGetRaw {
                    dst: e_i64,
                    vec: flat,
                    index: idx_e,
                    index_ty: IrType::I64,
                    elem_ty: IrType::I64,
                });
                let is_miss = self.emit_bin(IrBinOp::Lt, IrType::I64, s_i64, zero, IrType::Bool);
                let opt_val = self.new_local(opt_str_ty);
                self.terminate(Terminator::Branch {
                    cond: is_miss,
                    then_bb: grp_none_bb,
                    else_bb: grp_some_bb,
                });

                self.cur_bb = grp_none_bb;
                self.emit(IrInst::EnumNew {
                    dst: opt_val,
                    enum_id: opt_str_eid,
                    tag: OPTION_TAG_NONE,
                    payloads: vec![],
                });
                self.terminate(Terminator::Jump { target: grp_push_bb });

                self.cur_bb = grp_some_bb;
                let s_u = self.new_local(IrType::Usize);
                self.emit(IrInst::IntCast {
                    dst: s_u,
                    src: s_i64,
                    from_ty: IrType::I64,
                    to_ty: IrType::Usize,
                });
                let e_u = self.new_local(IrType::Usize);
                self.emit(IrInst::IntCast {
                    dst: e_u,
                    src: e_i64,
                    from_ty: IrType::I64,
                    to_ty: IrType::Usize,
                });
                let g_str = self.new_local(IrType::StringPtr);
                self.emit(IrInst::RegexSliceUtf8 {
                    dst: g_str,
                    text,
                    start: s_u,
                    end: e_u,
                });
                self.emit(IrInst::EnumNew {
                    dst: opt_val,
                    enum_id: opt_str_eid,
                    tag: OPTION_TAG_SOME,
                    payloads: vec![g_str],
                });
                self.terminate(Terminator::Jump { target: grp_push_bb });

                self.cur_bb = grp_push_bb;
                self.emit(IrInst::VecPush {
                    dst: row,
                    vec: row,
                    val: opt_val,
                    elem_ty: opt_str_ty,
                });
                let next_off = self.emit_bin(IrBinOp::Add, IrType::I64, off, two, IrType::I64);
                self.emit(IrInst::Copy {
                    dst: off,
                    src: next_off,
                });
                self.terminate(Terminator::Jump { target: inner_hdr });

                self.cur_bb = outer_push_bb;
                self.emit(IrInst::VecPush {
                    dst: out,
                    vec: out,
                    val: row,
                    elem_ty: IrType::VecPtr,
                });
                let next_base =
                    self.emit_bin(IrBinOp::Add, IrType::I64, base, match_stride, IrType::I64);
                self.emit(IrInst::Copy {
                    dst: base,
                    src: next_base,
                });
                self.terminate(Terminator::Jump { target: outer_hdr });

                self.cur_bb = exit_bb;
                Some(out)
            }
            IntrinsicOp::RegexReplace => {
                let re = self.lower_expr(&args[0]).expect("regex");
                let text = self.lower_expr(&args[1]).expect("text");
                let rep = self.lower_expr(&args[2]).expect("rep");
                let dst = self.new_local(IrType::StringPtr);
                self.emit(IrInst::RegexReplace { dst, re, text, rep });
                Some(dst)
            }
            IntrinsicOp::RegexReplaceAll => {
                let re = self.lower_expr(&args[0]).expect("regex");
                let text = self.lower_expr(&args[1]).expect("text");
                let rep = self.lower_expr(&args[2]).expect("rep");
                let dst = self.new_local(IrType::StringPtr);
                self.emit(IrInst::RegexReplaceAll { dst, re, text, rep });
                Some(dst)
            }
            IntrinsicOp::RegexSplit => {
                let re = self.lower_expr(&args[0]).expect("regex");
                let text = self.lower_expr(&args[1]).expect("text");
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::RegexSplit { dst, re, text });
                Some(dst)
            }
            IntrinsicOp::RegexEscape => {
                let text = self.lower_expr(&args[0]).expect("text");
                let dst = self.new_local(IrType::StringPtr);
                self.emit(IrInst::RegexEscape { dst, text });
                Some(dst)
            }
            IntrinsicOp::SqliteOpenInMemory => {
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::SqlitePtr);
                self.emit(IrInst::SqliteOpenInMemory { dst_err, dst_val });
                let is_null = self.new_local(IrType::Bool);
                self.emit(IrInst::FfiPtrIsNull {
                    dst: is_null,
                    ptr: dst_val,
                });
                Some(self.emit_result_branch(ir_ty, res_eid, is_null, dst_err, dst_val))
            }
            IntrinsicOp::SqliteOpen | IntrinsicOp::SqliteOpenCached => {
                let path = self.lower_expr(&args[0]).expect("sqlite path");
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::SqlitePtr);
                let inst = if matches!(op, IntrinsicOp::SqliteOpenCached) {
                    IrInst::SqliteOpenCached {
                        dst_err,
                        dst_val,
                        path,
                    }
                } else {
                    IrInst::SqliteOpen {
                        dst_err,
                        dst_val,
                        path,
                    }
                };
                self.emit(inst);
                let is_null = self.new_local(IrType::Bool);
                self.emit(IrInst::FfiPtrIsNull {
                    dst: is_null,
                    ptr: dst_val,
                });
                Some(self.emit_result_branch(ir_ty, res_eid, is_null, dst_err, dst_val))
            }
            IntrinsicOp::SqliteExecute => {
                let db = self.lower_expr(&args[0]).expect("sqlite db");
                let sql = self.lower_expr(&args[1]).expect("sqlite sql");
                let params = self.lower_expr(&args[2]).expect("sqlite params");
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::I64);
                self.emit(IrInst::SqliteExecute {
                    dst_err,
                    dst_val,
                    db,
                    sql,
                    params,
                });
                let zero = self.emit_c_i64(0);
                let is_err = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_err,
                    op: IrBinOp::Lt,
                    lhs: dst_val,
                    rhs: zero,
                    operand_ty: IrType::I64,
                });
                Some(self.emit_result_branch(ir_ty, res_eid, is_err, dst_err, dst_val))
            }
            IntrinsicOp::SqliteQuery => {
                let db = self.lower_expr(&args[0]).expect("sqlite db");
                let sql = self.lower_expr(&args[1]).expect("sqlite sql");
                let params = self.lower_expr(&args[2]).expect("sqlite params");
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::VecPtr);
                self.emit(IrInst::SqliteQuery {
                    dst_err,
                    dst_val,
                    db,
                    sql,
                    params,
                });
                let is_null = self.new_local(IrType::Bool);
                self.emit(IrInst::FfiPtrIsNull {
                    dst: is_null,
                    ptr: dst_val,
                });
                Some(self.emit_result_branch(ir_ty, res_eid, is_null, dst_err, dst_val))
            }
            IntrinsicOp::SqliteBegin
            | IntrinsicOp::SqliteCommit
            | IntrinsicOp::SqliteRollback => {
                let db = self.lower_expr(&args[0]).expect("sqlite db");
                let op = match op {
                    IntrinsicOp::SqliteBegin => crate::ir::IrDbTxOp::Begin,
                    IntrinsicOp::SqliteCommit => crate::ir::IrDbTxOp::Commit,
                    _ => crate::ir::IrDbTxOp::Rollback,
                };
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::I64);
                self.emit(IrInst::SqliteTx {
                    dst_err,
                    dst_val,
                    db,
                    op,
                });
                let zero = self.emit_c_i64(0);
                let is_err = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_err,
                    op: IrBinOp::Lt,
                    lhs: dst_val,
                    rhs: zero,
                    operand_ty: IrType::I64,
                });
                Some(self.emit_result_unit_branch(ir_ty, res_eid, is_err, dst_err))
            }
            IntrinsicOp::SqliteClose => {
                let db = self.lower_expr(&args[0]).expect("sqlite db");
                self.emit(IrInst::SqliteClose { db });
                None
            }
            IntrinsicOp::PgConnect | IntrinsicOp::PgConnectCached => {
                let dsn = self.lower_expr(&args[0]).expect("pg dsn");
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::PgPtr);
                let inst = if matches!(op, IntrinsicOp::PgConnectCached) {
                    IrInst::PgConnectCached {
                        dst_err,
                        dst_val,
                        dsn,
                    }
                } else {
                    IrInst::PgConnect {
                        dst_err,
                        dst_val,
                        dsn,
                    }
                };
                self.emit(inst);
                let is_null = self.new_local(IrType::Bool);
                self.emit(IrInst::FfiPtrIsNull {
                    dst: is_null,
                    ptr: dst_val,
                });
                Some(self.emit_result_branch(ir_ty, res_eid, is_null, dst_err, dst_val))
            }
            IntrinsicOp::PgExecute => {
                let db = self.lower_expr(&args[0]).expect("pg db");
                let sql = self.lower_expr(&args[1]).expect("pg sql");
                let params = self.lower_expr(&args[2]).expect("pg params");
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::I64);
                self.emit(IrInst::PgExecute {
                    dst_err,
                    dst_val,
                    db,
                    sql,
                    params,
                });
                let zero = self.emit_c_i64(0);
                let is_err = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_err,
                    op: IrBinOp::Lt,
                    lhs: dst_val,
                    rhs: zero,
                    operand_ty: IrType::I64,
                });
                Some(self.emit_result_branch(ir_ty, res_eid, is_err, dst_err, dst_val))
            }
            IntrinsicOp::PgQuery => {
                let db = self.lower_expr(&args[0]).expect("pg db");
                let sql = self.lower_expr(&args[1]).expect("pg sql");
                let params = self.lower_expr(&args[2]).expect("pg params");
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::VecPtr);
                self.emit(IrInst::PgQuery {
                    dst_err,
                    dst_val,
                    db,
                    sql,
                    params,
                });
                let is_null = self.new_local(IrType::Bool);
                self.emit(IrInst::FfiPtrIsNull {
                    dst: is_null,
                    ptr: dst_val,
                });
                Some(self.emit_result_branch(ir_ty, res_eid, is_null, dst_err, dst_val))
            }
            IntrinsicOp::PgBegin | IntrinsicOp::PgCommit | IntrinsicOp::PgRollback => {
                let db = self.lower_expr(&args[0]).expect("pg db");
                let op = match op {
                    IntrinsicOp::PgBegin => crate::ir::IrDbTxOp::Begin,
                    IntrinsicOp::PgCommit => crate::ir::IrDbTxOp::Commit,
                    _ => crate::ir::IrDbTxOp::Rollback,
                };
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::I64);
                self.emit(IrInst::PgTx {
                    dst_err,
                    dst_val,
                    db,
                    op,
                });
                let zero = self.emit_c_i64(0);
                let is_err = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_err,
                    op: IrBinOp::Lt,
                    lhs: dst_val,
                    rhs: zero,
                    operand_ty: IrType::I64,
                });
                Some(self.emit_result_unit_branch(ir_ty, res_eid, is_err, dst_err))
            }
            IntrinsicOp::PgClose => {
                let db = self.lower_expr(&args[0]).expect("pg db");
                self.emit(IrInst::PgClose { db });
                None
            }
            IntrinsicOp::HobCreate => {
                let cfg = self.lower_expr(&args[0]).expect("hob cfg");
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::HobPtr);
                self.emit(IrInst::HobCreate {
                    dst_err,
                    dst_val,
                    cfg,
                });
                let is_null = self.new_local(IrType::Bool);
                self.emit(IrInst::FfiPtrIsNull {
                    dst: is_null,
                    ptr: dst_val,
                });
                Some(self.emit_result_branch(ir_ty, res_eid, is_null, dst_err, dst_val))
            }
            IntrinsicOp::HobDestroy => {
                let h = self.lower_expr(&args[0]).expect("hob handle");
                self.emit(IrInst::HobDestroy { h });
                None
            }
            IntrinsicOp::HobPollEvent => {
                let h = self.lower_expr(&args[0]).expect("hob handle");
                let timeout_ms = self.lower_expr(&args[1]).expect("hob timeout_ms");
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::VecPtr);
                self.emit(IrInst::HobPollEvent {
                    dst_err,
                    dst_val,
                    h,
                    timeout_ms,
                });
                let is_null = self.new_local(IrType::Bool);
                self.emit(IrInst::FfiPtrIsNull {
                    dst: is_null,
                    ptr: dst_val,
                });
                Some(self.emit_result_branch(ir_ty, res_eid, is_null, dst_err, dst_val))
            }
            IntrinsicOp::HobSubmitFrame => {
                let h = self.lower_expr(&args[0]).expect("hob handle");
                let frame = self.lower_expr(&args[1]).expect("hob frame");
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::I64);
                self.emit(IrInst::HobSubmitFrame {
                    dst_err,
                    dst_val,
                    h,
                    frame,
                });
                let zero = self.emit_c_i64(0);
                let is_err = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_err,
                    op: IrBinOp::Lt,
                    lhs: dst_val,
                    rhs: zero,
                    operand_ty: IrType::I64,
                });
                Some(self.emit_result_unit_branch(ir_ty, res_eid, is_err, dst_err))
            }
            IntrinsicOp::HobMeasureText => {
                let h = self.lower_expr(&args[0]).expect("hob handle");
                let text = self.lower_expr(&args[1]).expect("hob text");
                let font_size = self.lower_expr(&args[2]).expect("hob font_size");
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::VecPtr);
                self.emit(IrInst::HobMeasureText {
                    dst_err,
                    dst_val,
                    h,
                    text,
                    font_size,
                });
                let is_null = self.new_local(IrType::Bool);
                self.emit(IrInst::FfiPtrIsNull {
                    dst: is_null,
                    ptr: dst_val,
                });
                Some(self.emit_result_branch(ir_ty, res_eid, is_null, dst_err, dst_val))
            }
            IntrinsicOp::HobWake => {
                let h = self.lower_expr(&args[0]).expect("hob handle");
                let res_eid = extract_enum_id(ir_ty);
                let dst_err = self.new_local(IrType::StringPtr);
                let dst_val = self.new_local(IrType::I64);
                self.emit(IrInst::HobWake {
                    dst_err,
                    dst_val,
                    h,
                });
                let zero = self.emit_c_i64(0);
                let is_err = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_err,
                    op: IrBinOp::Lt,
                    lhs: dst_val,
                    rhs: zero,
                    operand_ty: IrType::I64,
                });
                Some(self.emit_result_unit_branch(ir_ty, res_eid, is_err, dst_err))
            }
        }
    }

    fn emit_result_branch(
        &mut self,
        ir_ty: IrType,
        res_eid: EnumId,
        is_err: LocalId,
        dst_err: LocalId,
        dst_val: LocalId,
    ) -> LocalId {
        let res = self.new_local(ir_ty);
        let err_bb = self.new_block();
        let ok_bb = self.new_block();
        let exit_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: is_err,
            then_bb: err_bb,
            else_bb: ok_bb,
        });
        self.cur_bb = err_bb;
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: res_eid,
            tag: RESULT_TAG_ERR,
            payloads: vec![dst_err],
        });
        self.terminate(Terminator::Jump { target: exit_bb });
        self.cur_bb = ok_bb;
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: res_eid,
            tag: RESULT_TAG_OK,
            payloads: vec![dst_val],
        });
        self.terminate(Terminator::Jump { target: exit_bb });
        self.cur_bb = exit_bb;
        res
    }

    fn emit_result_unit_branch(
        &mut self,
        ir_ty: IrType,
        res_eid: EnumId,
        is_err: LocalId,
        dst_err: LocalId,
    ) -> LocalId {
        let res = self.new_local(ir_ty);
        let err_bb = self.new_block();
        let ok_bb = self.new_block();
        let exit_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: is_err,
            then_bb: err_bb,
            else_bb: ok_bb,
        });
        self.cur_bb = err_bb;
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: res_eid,
            tag: RESULT_TAG_ERR,
            payloads: vec![dst_err],
        });
        self.terminate(Terminator::Jump { target: exit_bb });
        self.cur_bb = ok_bb;
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: res_eid,
            tag: RESULT_TAG_OK,
            payloads: Vec::new(),
        });
        self.terminate(Terminator::Jump { target: exit_bb });
        self.cur_bb = exit_bb;
        res
    }

    fn emit_c_i64(&mut self, val: i64) -> LocalId {
        let dst = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst, val });
        dst
    }

    fn emit_c_u32(&mut self, val: u32) -> LocalId {
        let dst = self.new_local(IrType::U32);
        self.emit(IrInst::ConstU32 { dst, val });
        dst
    }

    fn emit_c_u64(&mut self, val: u64) -> LocalId {
        let dst = self.new_local(IrType::U64);
        self.emit(IrInst::ConstU64 { dst, val });
        dst
    }

    fn emit_c_i32(&mut self, val: i32) -> LocalId {
        let dst = self.new_local(IrType::I32);
        self.emit(IrInst::ConstI32 { dst, val });
        dst
    }

    fn emit_bin(
        &mut self,
        op: IrBinOp,
        operand_ty: IrType,
        lhs: LocalId,
        rhs: LocalId,
        res_ty: IrType,
    ) -> LocalId {
        let dst = self.new_local(res_ty);
        self.emit(IrInst::BinOp {
            dst,
            op,
            operand_ty,
            lhs,
            rhs,
        });
        dst
    }

    /// Lowers `String.from_chars(cs: Vec[char]) -> String`.
    #[inline(never)]
    fn lower_string_from_chars(&mut self, cs: LocalId) -> LocalId {
        let n = self.new_local(IrType::I64);
        self.emit(IrInst::VecLen { dst: n, vec: cs });
        let out = self.new_local(IrType::StringPtr);
        self.emit(IrInst::StringWithCapacity { dst: out, cap: n });
        let i = self.emit_c_i64(0);
        let one = self.emit_c_i64(1);

        let hdr_bb = self.new_block();
        let body_bb = self.new_block();
        let exit_bb = self.new_block();
        self.terminate(Terminator::Jump { target: hdr_bb });

        self.cur_bb = hdr_bb;
        let cond = self.emit_bin(IrBinOp::Lt, IrType::I64, i, n, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond,
            then_bb: body_bb,
            else_bb: exit_bb,
        });

        self.cur_bb = body_bb;
        let ch = self.new_local(IrType::U32);
        self.emit(IrInst::VecGetRaw {
            dst: ch,
            vec: cs,
            index: i,
            index_ty: IrType::I64,
            elem_ty: IrType::U32,
        });
        self.emit(IrInst::StringPushChar {
            dst: out,
            base: out,
            ch,
        });
        let next_i = self.emit_bin(IrBinOp::Add, IrType::I64, i, one, IrType::I64);
        self.emit(IrInst::Copy {
            dst: i,
            src: next_i,
        });
        self.terminate(Terminator::Jump { target: hdr_bb });

        self.cur_bb = exit_bb;
        out
    }

    /// Lowers `String.starts_with(s, pat)` (`is_suffix == false`) and `String.ends_with(s, pat)` (`is_suffix == true`).
    #[inline(never)]
    fn lower_string_prefix_suffix(&mut self, s: LocalId, pat: LocalId, is_suffix: bool) -> LocalId {
        let slen = self.new_local(IrType::I64);
        self.emit(IrInst::StringLen { dst: slen, s });
        let plen = self.new_local(IrType::I64);
        self.emit(IrInst::StringLen { dst: plen, s: pat });

        let res = self.new_local(IrType::Bool);
        self.emit(IrInst::ConstBool {
            dst: res,
            val: false,
        });

        let too_long = self.emit_bin(IrBinOp::Gt, IrType::I64, plen, slen, IrType::Bool);
        let check_bb = self.new_block();
        let exit_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: too_long,
            then_bb: exit_bb,
            else_bb: check_bb,
        });

        self.cur_bb = check_bb;
        let base_off = if is_suffix {
            self.emit_bin(IrBinOp::Sub, IrType::I64, slen, plen, IrType::I64)
        } else {
            self.emit_c_i64(0)
        };
        let i = self.emit_c_i64(0);
        let one = self.emit_c_i64(1);

        let hdr_bb = self.new_block();
        let body_bb = self.new_block();
        let step_bb = self.new_block();
        let matched_bb = self.new_block();
        self.terminate(Terminator::Jump { target: hdr_bb });

        self.cur_bb = hdr_bb;
        let cont = self.emit_bin(IrBinOp::Lt, IrType::I64, i, plen, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: cont,
            then_bb: body_bb,
            else_bb: matched_bb,
        });

        self.cur_bb = body_bb;
        let s_idx = self.emit_bin(IrBinOp::Add, IrType::I64, base_off, i, IrType::I64);
        let b1 = self.new_local(IrType::U8);
        self.emit(IrInst::StringByteAt {
            dst: b1,
            s,
            index: s_idx,
        });
        let b2 = self.new_local(IrType::U8);
        self.emit(IrInst::StringByteAt {
            dst: b2,
            s: pat,
            index: i,
        });
        let eq = self.emit_bin(IrBinOp::Eq, IrType::U8, b1, b2, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: eq,
            then_bb: step_bb,
            else_bb: exit_bb,
        });

        self.cur_bb = step_bb;
        let next_i = self.emit_bin(IrBinOp::Add, IrType::I64, i, one, IrType::I64);
        self.emit(IrInst::Copy {
            dst: i,
            src: next_i,
        });
        self.terminate(Terminator::Jump { target: hdr_bb });

        self.cur_bb = matched_bb;
        self.emit(IrInst::ConstBool {
            dst: res,
            val: true,
        });
        self.terminate(Terminator::Jump { target: exit_bb });

        self.cur_bb = exit_bb;
        res
    }

    /// Lowers `String.contains(s, pat) -> bool`.
    #[inline(never)]
    fn lower_string_contains(&mut self, s: LocalId, pat: LocalId) -> LocalId {
        let slen = self.new_local(IrType::I64);
        self.emit(IrInst::StringLen { dst: slen, s });
        let plen = self.new_local(IrType::I64);
        self.emit(IrInst::StringLen { dst: plen, s: pat });

        let res = self.new_local(IrType::Bool);
        self.emit(IrInst::ConstBool {
            dst: res,
            val: false,
        });

        let zero = self.emit_c_i64(0);
        let one = self.emit_c_i64(1);
        let empty_pat = self.emit_bin(IrBinOp::Eq, IrType::I64, plen, zero, IrType::Bool);
        let found_bb = self.new_block();
        let non_empty_bb = self.new_block();
        let exit_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: empty_pat,
            then_bb: found_bb,
            else_bb: non_empty_bb,
        });

        self.cur_bb = non_empty_bb;
        let too_long = self.emit_bin(IrBinOp::Gt, IrType::I64, plen, slen, IrType::Bool);
        let search_init_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: too_long,
            then_bb: exit_bb,
            else_bb: search_init_bb,
        });

        self.cur_bb = search_init_bb;
        let max_pos = self.emit_bin(IrBinOp::Sub, IrType::I64, slen, plen, IrType::I64);
        let pos = self.emit_c_i64(0);
        let outer_hdr = self.new_block();
        let inner_init = self.new_block();
        let inner_hdr = self.new_block();
        let inner_body = self.new_block();
        let inner_step = self.new_block();
        let outer_step = self.new_block();
        self.terminate(Terminator::Jump { target: outer_hdr });

        self.cur_bb = outer_hdr;
        let outer_ok = self.emit_bin(IrBinOp::Le, IrType::I64, pos, max_pos, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: outer_ok,
            then_bb: inner_init,
            else_bb: exit_bb,
        });

        self.cur_bb = inner_init;
        let j = self.emit_c_i64(0);
        self.terminate(Terminator::Jump { target: inner_hdr });

        self.cur_bb = inner_hdr;
        let inner_ok = self.emit_bin(IrBinOp::Lt, IrType::I64, j, plen, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: inner_ok,
            then_bb: inner_body,
            else_bb: found_bb,
        });

        self.cur_bb = inner_body;
        let s_idx = self.emit_bin(IrBinOp::Add, IrType::I64, pos, j, IrType::I64);
        let b1 = self.new_local(IrType::U8);
        self.emit(IrInst::StringByteAt {
            dst: b1,
            s,
            index: s_idx,
        });
        let b2 = self.new_local(IrType::U8);
        self.emit(IrInst::StringByteAt {
            dst: b2,
            s: pat,
            index: j,
        });
        let eq = self.emit_bin(IrBinOp::Eq, IrType::U8, b1, b2, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: eq,
            then_bb: inner_step,
            else_bb: outer_step,
        });

        self.cur_bb = inner_step;
        let next_j = self.emit_bin(IrBinOp::Add, IrType::I64, j, one, IrType::I64);
        self.emit(IrInst::Copy {
            dst: j,
            src: next_j,
        });
        self.terminate(Terminator::Jump { target: inner_hdr });

        self.cur_bb = outer_step;
        let next_pos = self.emit_bin(IrBinOp::Add, IrType::I64, pos, one, IrType::I64);
        self.emit(IrInst::Copy {
            dst: pos,
            src: next_pos,
        });
        self.terminate(Terminator::Jump { target: outer_hdr });

        self.cur_bb = found_bb;
        self.emit(IrInst::ConstBool {
            dst: res,
            val: true,
        });
        self.terminate(Terminator::Jump { target: exit_bb });

        self.cur_bb = exit_bb;
        res
    }

    /// Lowers `String.replace(s, from, to) -> String` (`from == ""` returns `s` unchanged).
    #[inline(never)]
    fn lower_string_replace(&mut self, s: LocalId, from: LocalId, to: LocalId) -> LocalId {
        let slen = self.new_local(IrType::I64);
        self.emit(IrInst::StringLen { dst: slen, s });
        let flen = self.new_local(IrType::I64);
        self.emit(IrInst::StringLen { dst: flen, s: from });
        let zero = self.emit_c_i64(0);
        let one = self.emit_c_i64(1);

        let res = self.new_local(IrType::StringPtr);
        let is_empty = self.emit_bin(IrBinOp::Eq, IrType::I64, flen, zero, IrType::Bool);
        let too_long = self.emit_bin(IrBinOp::Gt, IrType::I64, flen, slen, IrType::Bool);
        let noop = self.emit_bin(
            IrBinOp::BitOr,
            IrType::Bool,
            is_empty,
            too_long,
            IrType::Bool,
        );

        let noop_bb = self.new_block();
        let work_bb = self.new_block();
        let exit_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: noop,
            then_bb: noop_bb,
            else_bb: work_bb,
        });

        self.cur_bb = noop_bb;
        self.emit(IrInst::Copy { dst: res, src: s });
        self.terminate(Terminator::Jump { target: exit_bb });

        self.cur_bb = work_bb;
        let out = self.new_local(IrType::StringPtr);
        self.emit(IrInst::StringWithCapacity {
            dst: out,
            cap: slen,
        });
        let pos = self.emit_c_i64(0);
        let max_match_pos = self.emit_bin(IrBinOp::Sub, IrType::I64, slen, flen, IrType::I64);

        let loop_hdr = self.new_block();
        let can_match_bb = self.new_block();
        let cmp_init_bb = self.new_block();
        let cmp_hdr_bb = self.new_block();
        let cmp_body_bb = self.new_block();
        let cmp_step_bb = self.new_block();
        let matched_bb = self.new_block();
        let no_match_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Jump { target: loop_hdr });

        self.cur_bb = loop_hdr;
        let cont = self.emit_bin(IrBinOp::Lt, IrType::I64, pos, slen, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: cont,
            then_bb: can_match_bb,
            else_bb: done_bb,
        });

        self.cur_bb = can_match_bb;
        let fits = self.emit_bin(IrBinOp::Le, IrType::I64, pos, max_match_pos, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: fits,
            then_bb: cmp_init_bb,
            else_bb: no_match_bb,
        });

        self.cur_bb = cmp_init_bb;
        let j = self.emit_c_i64(0);
        self.terminate(Terminator::Jump { target: cmp_hdr_bb });

        self.cur_bb = cmp_hdr_bb;
        let j_lt = self.emit_bin(IrBinOp::Lt, IrType::I64, j, flen, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: j_lt,
            then_bb: cmp_body_bb,
            else_bb: matched_bb,
        });

        self.cur_bb = cmp_body_bb;
        let s_idx = self.emit_bin(IrBinOp::Add, IrType::I64, pos, j, IrType::I64);
        let b1 = self.new_local(IrType::U8);
        self.emit(IrInst::StringByteAt {
            dst: b1,
            s,
            index: s_idx,
        });
        let b2 = self.new_local(IrType::U8);
        self.emit(IrInst::StringByteAt {
            dst: b2,
            s: from,
            index: j,
        });
        let eq = self.emit_bin(IrBinOp::Eq, IrType::U8, b1, b2, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: eq,
            then_bb: cmp_step_bb,
            else_bb: no_match_bb,
        });

        self.cur_bb = cmp_step_bb;
        let next_j = self.emit_bin(IrBinOp::Add, IrType::I64, j, one, IrType::I64);
        self.emit(IrInst::Copy {
            dst: j,
            src: next_j,
        });
        self.terminate(Terminator::Jump { target: cmp_hdr_bb });

        self.cur_bb = matched_bb;
        self.emit(IrInst::StringAppend {
            dst: out,
            base: out,
            suffix: to,
        });
        let pos_after_match = self.emit_bin(IrBinOp::Add, IrType::I64, pos, flen, IrType::I64);
        self.emit(IrInst::Copy {
            dst: pos,
            src: pos_after_match,
        });
        self.terminate(Terminator::Jump { target: loop_hdr });

        self.cur_bb = no_match_bb;
        let packed = self.new_local(IrType::I64);
        self.emit(IrInst::StringDecodeChar {
            dst: packed,
            s,
            pos,
        });
        let sh32 = self.emit_c_i64(32);
        let step = self.emit_bin(IrBinOp::Lshr, IrType::I64, packed, sh32, IrType::I64);
        let ch = self.new_local(IrType::U32);
        self.emit(IrInst::IntCast {
            dst: ch,
            src: packed,
            from_ty: IrType::I64,
            to_ty: IrType::U32,
        });
        self.emit(IrInst::StringPushChar {
            dst: out,
            base: out,
            ch,
        });
        let pos_after_ch = self.emit_bin(IrBinOp::Add, IrType::I64, pos, step, IrType::I64);
        self.emit(IrInst::Copy {
            dst: pos,
            src: pos_after_ch,
        });
        self.terminate(Terminator::Jump { target: loop_hdr });

        self.cur_bb = done_bb;
        self.emit(IrInst::Copy { dst: res, src: out });
        self.terminate(Terminator::Jump { target: exit_bb });

        self.cur_bb = exit_bb;
        res
    }

    /// Copies valid UTF-8 byte range `s[start..end]` into an owned `String` (immortal `""` if empty).
    #[inline(never)]
    fn emit_slice_string_bytes(&mut self, s: LocalId, start: LocalId, end: LocalId) -> LocalId {
        let sub_len = self.emit_bin(IrBinOp::Sub, IrType::I64, end, start, IrType::I64);
        let out = self.new_local(IrType::StringPtr);
        self.emit(IrInst::StringWithCapacity {
            dst: out,
            cap: sub_len,
        });
        let pos = self.new_local(IrType::I64);
        self.emit(IrInst::Copy {
            dst: pos,
            src: start,
        });
        let sh32 = self.emit_c_i64(32);

        let hdr_bb = self.new_block();
        let body_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Jump { target: hdr_bb });

        self.cur_bb = hdr_bb;
        let cond = self.emit_bin(IrBinOp::Lt, IrType::I64, pos, end, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond,
            then_bb: body_bb,
            else_bb: done_bb,
        });

        self.cur_bb = body_bb;
        let packed = self.new_local(IrType::I64);
        self.emit(IrInst::StringDecodeChar {
            dst: packed,
            s,
            pos,
        });
        let step = self.emit_bin(IrBinOp::Lshr, IrType::I64, packed, sh32, IrType::I64);
        let ch = self.new_local(IrType::U32);
        self.emit(IrInst::IntCast {
            dst: ch,
            src: packed,
            from_ty: IrType::I64,
            to_ty: IrType::U32,
        });
        self.emit(IrInst::StringPushChar {
            dst: out,
            base: out,
            ch,
        });
        let next_pos = self.emit_bin(IrBinOp::Add, IrType::I64, pos, step, IrType::I64);
        self.emit(IrInst::Copy {
            dst: pos,
            src: next_pos,
        });
        self.terminate(Terminator::Jump { target: hdr_bb });

        self.cur_bb = done_bb;
        out
    }

    /// Lowers `String.strip_prefix` (`is_suffix == false`) and `String.strip_suffix` (`is_suffix == true`).
    #[inline(never)]
    fn lower_string_strip_fix(
        &mut self,
        s: LocalId,
        fix: LocalId,
        is_suffix: bool,
        opt_eid: EnumId,
    ) -> LocalId {
        let slen = self.new_local(IrType::I64);
        self.emit(IrInst::StringLen { dst: slen, s });
        let flen = self.new_local(IrType::I64);
        self.emit(IrInst::StringLen { dst: flen, s: fix });
        let zero = self.emit_c_i64(0);
        let one = self.emit_c_i64(1);
        let res = self.new_local(IrType::EnumPtr(opt_eid));

        let fits = self.emit_bin(IrBinOp::Le, IrType::I64, flen, slen, IrType::Bool);
        let check_bb = self.new_block();
        let cmp_hdr_bb = self.new_block();
        let cmp_body_bb = self.new_block();
        let cmp_step_bb = self.new_block();
        let some_bb = self.new_block();
        let none_bb = self.new_block();
        let exit_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: fits,
            then_bb: check_bb,
            else_bb: none_bb,
        });

        self.cur_bb = check_bb;
        let cmp_base = if is_suffix {
            self.emit_bin(IrBinOp::Sub, IrType::I64, slen, flen, IrType::I64)
        } else {
            zero
        };
        let k = self.emit_c_i64(0);
        self.terminate(Terminator::Jump { target: cmp_hdr_bb });

        self.cur_bb = cmp_hdr_bb;
        let more = self.emit_bin(IrBinOp::Lt, IrType::I64, k, flen, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: more,
            then_bb: cmp_body_bb,
            else_bb: some_bb,
        });

        self.cur_bb = cmp_body_bb;
        let sidx = self.emit_bin(IrBinOp::Add, IrType::I64, cmp_base, k, IrType::I64);
        let bs = self.new_local(IrType::U8);
        self.emit(IrInst::StringByteAt {
            dst: bs,
            s,
            index: sidx,
        });
        let bf = self.new_local(IrType::U8);
        self.emit(IrInst::StringByteAt {
            dst: bf,
            s: fix,
            index: k,
        });
        let eq = self.emit_bin(IrBinOp::Eq, IrType::U8, bs, bf, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: eq,
            then_bb: cmp_step_bb,
            else_bb: none_bb,
        });

        self.cur_bb = cmp_step_bb;
        let k1 = self.emit_bin(IrBinOp::Add, IrType::I64, k, one, IrType::I64);
        self.emit(IrInst::Copy { dst: k, src: k1 });
        self.terminate(Terminator::Jump { target: cmp_hdr_bb });

        self.cur_bb = some_bb;
        let (slice_start, slice_end) = if is_suffix {
            (zero, cmp_base)
        } else {
            (flen, slen)
        };
        let rem = self.emit_slice_string_bytes(s, slice_start, slice_end);
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: opt_eid,
            tag: OPTION_TAG_SOME,
            payloads: vec![rem],
        });
        self.terminate(Terminator::Jump { target: exit_bb });

        self.cur_bb = none_bb;
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: opt_eid,
            tag: OPTION_TAG_NONE,
            payloads: vec![],
        });
        self.terminate(Terminator::Jump { target: exit_bb });

        self.cur_bb = exit_bb;
        res
    }

    /// Lowers `String.split_once(s, sep) -> Option[(String, String)]`.
    /// Empty `sep == ""` returns `Some(("", s))`.
    #[inline(never)]
    fn lower_string_split_once(
        &mut self,
        s: LocalId,
        sep: LocalId,
        pair_sid: StructId,
        opt_eid: EnumId,
    ) -> LocalId {
        let slen = self.new_local(IrType::I64);
        self.emit(IrInst::StringLen { dst: slen, s });
        let seplen = self.new_local(IrType::I64);
        self.emit(IrInst::StringLen {
            dst: seplen,
            s: sep,
        });
        let zero = self.emit_c_i64(0);
        let one = self.emit_c_i64(1);
        let res = self.new_local(IrType::EnumPtr(opt_eid));

        let empty_sep = self.emit_bin(IrBinOp::Eq, IrType::I64, seplen, zero, IrType::Bool);
        let empty_sep_bb = self.new_block();
        let check_fit_bb = self.new_block();
        let search_init_bb = self.new_block();
        let outer_hdr_bb = self.new_block();
        let inner_init_bb = self.new_block();
        let inner_hdr_bb = self.new_block();
        let inner_body_bb = self.new_block();
        let inner_step_bb = self.new_block();
        let outer_step_bb = self.new_block();
        let found_bb = self.new_block();
        let none_bb = self.new_block();
        let exit_bb = self.new_block();

        self.terminate(Terminator::Branch {
            cond: empty_sep,
            then_bb: empty_sep_bb,
            else_bb: check_fit_bb,
        });

        // sep == "" -> Some(("", s))
        self.cur_bb = empty_sep_bb;
        let empty_sid = self.module.intern_string("");
        let before_empty = self.new_local(IrType::StringPtr);
        self.emit(IrInst::ConstStr {
            dst: before_empty,
            str_id: empty_sid,
        });
        let after_full = self.new_local(IrType::StringPtr);
        self.emit(IrInst::Copy {
            dst: after_full,
            src: s,
        });
        let pair0 = self.new_local(IrType::StructPtr(pair_sid));
        self.emit(IrInst::StructNew {
            dst: pair0,
            struct_id: pair_sid,
            fields: vec![before_empty, after_full],
        });
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: opt_eid,
            tag: OPTION_TAG_SOME,
            payloads: vec![pair0],
        });
        self.terminate(Terminator::Jump { target: exit_bb });

        self.cur_bb = check_fit_bb;
        let fits = self.emit_bin(IrBinOp::Le, IrType::I64, seplen, slen, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: fits,
            then_bb: search_init_bb,
            else_bb: none_bb,
        });

        self.cur_bb = search_init_bb;
        let max_pos = self.emit_bin(IrBinOp::Sub, IrType::I64, slen, seplen, IrType::I64);
        let pos = self.emit_c_i64(0);
        let k = self.emit_c_i64(0);
        self.terminate(Terminator::Jump {
            target: outer_hdr_bb,
        });

        self.cur_bb = outer_hdr_bb;
        let outer_ok = self.emit_bin(IrBinOp::Le, IrType::I64, pos, max_pos, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: outer_ok,
            then_bb: inner_init_bb,
            else_bb: none_bb,
        });

        self.cur_bb = inner_init_bb;
        self.emit(IrInst::Copy { dst: k, src: zero });
        self.terminate(Terminator::Jump {
            target: inner_hdr_bb,
        });

        self.cur_bb = inner_hdr_bb;
        let inner_ok = self.emit_bin(IrBinOp::Lt, IrType::I64, k, seplen, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: inner_ok,
            then_bb: inner_body_bb,
            else_bb: found_bb,
        });

        self.cur_bb = inner_body_bb;
        let sidx = self.emit_bin(IrBinOp::Add, IrType::I64, pos, k, IrType::I64);
        let bs = self.new_local(IrType::U8);
        self.emit(IrInst::StringByteAt {
            dst: bs,
            s,
            index: sidx,
        });
        let bp = self.new_local(IrType::U8);
        self.emit(IrInst::StringByteAt {
            dst: bp,
            s: sep,
            index: k,
        });
        let eq = self.emit_bin(IrBinOp::Eq, IrType::U8, bs, bp, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: eq,
            then_bb: inner_step_bb,
            else_bb: outer_step_bb,
        });

        self.cur_bb = inner_step_bb;
        let k1 = self.emit_bin(IrBinOp::Add, IrType::I64, k, one, IrType::I64);
        self.emit(IrInst::Copy { dst: k, src: k1 });
        self.terminate(Terminator::Jump {
            target: inner_hdr_bb,
        });

        self.cur_bb = outer_step_bb;
        let pos1 = self.emit_bin(IrBinOp::Add, IrType::I64, pos, one, IrType::I64);
        self.emit(IrInst::Copy {
            dst: pos,
            src: pos1,
        });
        self.terminate(Terminator::Jump {
            target: outer_hdr_bb,
        });

        self.cur_bb = found_bb;
        let before = self.emit_slice_string_bytes(s, zero, pos);
        let after_start = self.emit_bin(IrBinOp::Add, IrType::I64, pos, seplen, IrType::I64);
        let after = self.emit_slice_string_bytes(s, after_start, slen);
        let pair = self.new_local(IrType::StructPtr(pair_sid));
        self.emit(IrInst::StructNew {
            dst: pair,
            struct_id: pair_sid,
            fields: vec![before, after],
        });
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: opt_eid,
            tag: OPTION_TAG_SOME,
            payloads: vec![pair],
        });
        self.terminate(Terminator::Jump { target: exit_bb });

        self.cur_bb = none_bb;
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: opt_eid,
            tag: OPTION_TAG_NONE,
            payloads: vec![],
        });
        self.terminate(Terminator::Jump { target: exit_bb });

        self.cur_bb = exit_bb;
        res
    }

    /// Lowers `String.from_bytes(bs: Vec[u8]) -> Result[String, ParseError]` with strict RFC 3629 UTF-8 validation.
    #[inline(never)]
    fn lower_string_from_bytes(
        &mut self,
        bs: LocalId,
        res_ir_ty: IrType,
        res_eid: EnumId,
    ) -> LocalId {
        let n = self.new_local(IrType::I64);
        self.emit(IrInst::VecLen { dst: n, vec: bs });
        let res = self.new_local(res_ir_ty);

        let one = self.emit_c_i64(1);
        let two = self.emit_c_i64(2);
        let three = self.emit_c_i64(3);
        let four = self.emit_c_i64(4);
        let c_0x80 = self.emit_c_u32(0x80);
        let c_0xc0 = self.emit_c_u32(0xC0);
        let c_0xc2 = self.emit_c_u32(0xC2);
        let c_0xdf = self.emit_c_u32(0xDF);
        let c_0xe0 = self.emit_c_u32(0xE0);
        let c_0xed = self.emit_c_u32(0xED);
        let c_0xef = self.emit_c_u32(0xEF);
        let c_0xf0 = self.emit_c_u32(0xF0);
        let c_0xf4 = self.emit_c_u32(0xF4);
        let c_0x90 = self.emit_c_u32(0x90);
        let c_0xa0 = self.emit_c_u32(0xA0);

        // Pass 1: Strict UTF-8 validation (zero allocation on invalid UTF-8).
        let i = self.emit_c_i64(0);
        let val_hdr = self.new_block();
        let val_b0 = self.new_block();
        let val_check2 = self.new_block();
        let val_2 = self.new_block();
        let val_check3 = self.new_block();
        let val_3 = self.new_block();
        let val_check4 = self.new_block();
        let val_4 = self.new_block();
        let invalid_bb = self.new_block();
        let build_bb = self.new_block();
        let exit_bb = self.new_block();
        self.terminate(Terminator::Jump { target: val_hdr });

        let load_byte_u32 = |this: &mut Self, idx: LocalId| -> LocalId {
            let b = this.new_local(IrType::U8);
            this.emit(IrInst::VecGetRaw {
                dst: b,
                vec: bs,
                index: idx,
                index_ty: IrType::I64,
                elem_ty: IrType::U8,
            });
            let u = this.new_local(IrType::U32);
            this.emit(IrInst::IntCast {
                dst: u,
                src: b,
                from_ty: IrType::U8,
                to_ty: IrType::U32,
            });
            u
        };

        self.cur_bb = val_hdr;
        let has_more = self.emit_bin(IrBinOp::Lt, IrType::I64, i, n, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: has_more,
            then_bb: val_b0,
            else_bb: build_bb,
        });

        self.cur_bb = val_b0;
        let b0 = load_byte_u32(self, i);
        let is_ascii = self.emit_bin(IrBinOp::Ult, IrType::U32, b0, c_0x80, IrType::Bool);
        let adv1_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: is_ascii,
            then_bb: adv1_bb,
            else_bb: val_check2,
        });

        self.cur_bb = adv1_bb;
        let i1 = self.emit_bin(IrBinOp::Add, IrType::I64, i, one, IrType::I64);
        self.emit(IrInst::Copy { dst: i, src: i1 });
        self.terminate(Terminator::Jump { target: val_hdr });

        // 2-byte: 0xC2..=0xDF
        self.cur_bb = val_check2;
        let ge_c2 = self.emit_bin(IrBinOp::Uge, IrType::U32, b0, c_0xc2, IrType::Bool);
        let le_df = self.emit_bin(IrBinOp::Ule, IrType::U32, b0, c_0xdf, IrType::Bool);
        let is_2 = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, ge_c2, le_df, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: is_2,
            then_bb: val_2,
            else_bb: val_check3,
        });

        self.cur_bb = val_2;
        let end2 = self.emit_bin(IrBinOp::Add, IrType::I64, i, two, IrType::I64);
        let fits2 = self.emit_bin(IrBinOp::Le, IrType::I64, end2, n, IrType::Bool);
        let val_2_cont = self.new_block();
        self.terminate(Terminator::Branch {
            cond: fits2,
            then_bb: val_2_cont,
            else_bb: invalid_bb,
        });

        self.cur_bb = val_2_cont;
        let idx1 = self.emit_bin(IrBinOp::Add, IrType::I64, i, one, IrType::I64);
        let b1 = load_byte_u32(self, idx1);
        let m1 = self.emit_bin(IrBinOp::BitAnd, IrType::U32, b1, c_0xc0, IrType::U32);
        let ok2 = self.emit_bin(IrBinOp::Eq, IrType::U32, m1, c_0x80, IrType::Bool);
        let adv2_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: ok2,
            then_bb: adv2_bb,
            else_bb: invalid_bb,
        });

        self.cur_bb = adv2_bb;
        self.emit(IrInst::Copy { dst: i, src: end2 });
        self.terminate(Terminator::Jump { target: val_hdr });

        // 3-byte: 0xE0..=0xEF
        self.cur_bb = val_check3;
        let ge_e0 = self.emit_bin(IrBinOp::Uge, IrType::U32, b0, c_0xe0, IrType::Bool);
        let le_ef = self.emit_bin(IrBinOp::Ule, IrType::U32, b0, c_0xef, IrType::Bool);
        let is_3 = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, ge_e0, le_ef, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: is_3,
            then_bb: val_3,
            else_bb: val_check4,
        });

        self.cur_bb = val_3;
        let end3 = self.emit_bin(IrBinOp::Add, IrType::I64, i, three, IrType::I64);
        let fits3 = self.emit_bin(IrBinOp::Le, IrType::I64, end3, n, IrType::Bool);
        let val_3_cont = self.new_block();
        self.terminate(Terminator::Branch {
            cond: fits3,
            then_bb: val_3_cont,
            else_bb: invalid_bb,
        });

        self.cur_bb = val_3_cont;
        let i3_1 = self.emit_bin(IrBinOp::Add, IrType::I64, i, one, IrType::I64);
        let i3_2 = self.emit_bin(IrBinOp::Add, IrType::I64, i, two, IrType::I64);
        let b3_1 = load_byte_u32(self, i3_1);
        let b3_2 = load_byte_u32(self, i3_2);
        let m3_1 = self.emit_bin(IrBinOp::BitAnd, IrType::U32, b3_1, c_0xc0, IrType::U32);
        let m3_2 = self.emit_bin(IrBinOp::BitAnd, IrType::U32, b3_2, c_0xc0, IrType::U32);
        let c3_1 = self.emit_bin(IrBinOp::Eq, IrType::U32, m3_1, c_0x80, IrType::Bool);
        let c3_2 = self.emit_bin(IrBinOp::Eq, IrType::U32, m3_2, c_0x80, IrType::Bool);
        let cont3 = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, c3_1, c3_2, IrType::Bool);
        // Reject overlong (b0 == 0xE0 && b1 < 0xA0) and surrogates (b0 == 0xED && b1 >= 0xA0)
        let is_e0 = self.emit_bin(IrBinOp::Eq, IrType::U32, b0, c_0xe0, IrType::Bool);
        let lt_a0 = self.emit_bin(IrBinOp::Ult, IrType::U32, b3_1, c_0xa0, IrType::Bool);
        let bad_e0 = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, is_e0, lt_a0, IrType::Bool);
        let is_ed = self.emit_bin(IrBinOp::Eq, IrType::U32, b0, c_0xed, IrType::Bool);
        let ge_a0 = self.emit_bin(IrBinOp::Uge, IrType::U32, b3_1, c_0xa0, IrType::Bool);
        let bad_ed = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, is_ed, ge_a0, IrType::Bool);
        let bad3 = self.emit_bin(IrBinOp::BitOr, IrType::Bool, bad_e0, bad_ed, IrType::Bool);
        let not_bad3 = self.new_local(IrType::Bool);
        self.emit(IrInst::UnOp {
            dst: not_bad3,
            op: IrUnOp::Not,
            operand_ty: IrType::Bool,
            operand: bad3,
        });
        let ok3 = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, cont3, not_bad3, IrType::Bool);
        let adv3_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: ok3,
            then_bb: adv3_bb,
            else_bb: invalid_bb,
        });

        self.cur_bb = adv3_bb;
        self.emit(IrInst::Copy { dst: i, src: end3 });
        self.terminate(Terminator::Jump { target: val_hdr });

        // 4-byte: 0xF0..=0xF4
        self.cur_bb = val_check4;
        let ge_f0 = self.emit_bin(IrBinOp::Uge, IrType::U32, b0, c_0xf0, IrType::Bool);
        let le_f4 = self.emit_bin(IrBinOp::Ule, IrType::U32, b0, c_0xf4, IrType::Bool);
        let is_4 = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, ge_f0, le_f4, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: is_4,
            then_bb: val_4,
            else_bb: invalid_bb,
        });

        self.cur_bb = val_4;
        let end4 = self.emit_bin(IrBinOp::Add, IrType::I64, i, four, IrType::I64);
        let fits4 = self.emit_bin(IrBinOp::Le, IrType::I64, end4, n, IrType::Bool);
        let val_4_cont = self.new_block();
        self.terminate(Terminator::Branch {
            cond: fits4,
            then_bb: val_4_cont,
            else_bb: invalid_bb,
        });

        self.cur_bb = val_4_cont;
        let i4_1 = self.emit_bin(IrBinOp::Add, IrType::I64, i, one, IrType::I64);
        let i4_2 = self.emit_bin(IrBinOp::Add, IrType::I64, i, two, IrType::I64);
        let i4_3 = self.emit_bin(IrBinOp::Add, IrType::I64, i, three, IrType::I64);
        let b4_1 = load_byte_u32(self, i4_1);
        let b4_2 = load_byte_u32(self, i4_2);
        let b4_3 = load_byte_u32(self, i4_3);
        let m4_1 = self.emit_bin(IrBinOp::BitAnd, IrType::U32, b4_1, c_0xc0, IrType::U32);
        let m4_2 = self.emit_bin(IrBinOp::BitAnd, IrType::U32, b4_2, c_0xc0, IrType::U32);
        let m4_3 = self.emit_bin(IrBinOp::BitAnd, IrType::U32, b4_3, c_0xc0, IrType::U32);
        let c4_1 = self.emit_bin(IrBinOp::Eq, IrType::U32, m4_1, c_0x80, IrType::Bool);
        let c4_2 = self.emit_bin(IrBinOp::Eq, IrType::U32, m4_2, c_0x80, IrType::Bool);
        let c4_3 = self.emit_bin(IrBinOp::Eq, IrType::U32, m4_3, c_0x80, IrType::Bool);
        let cont4a = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, c4_1, c4_2, IrType::Bool);
        let cont4 = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, cont4a, c4_3, IrType::Bool);
        // Reject overlong (b0 == 0xF0 && b1 < 0x90) and > 0x10FFFF (b0 == 0xF4 && b1 >= 0x90)
        let is_f0 = self.emit_bin(IrBinOp::Eq, IrType::U32, b0, c_0xf0, IrType::Bool);
        let lt_90 = self.emit_bin(IrBinOp::Ult, IrType::U32, b4_1, c_0x90, IrType::Bool);
        let bad_f0 = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, is_f0, lt_90, IrType::Bool);
        let is_f4 = self.emit_bin(IrBinOp::Eq, IrType::U32, b0, c_0xf4, IrType::Bool);
        let ge_90 = self.emit_bin(IrBinOp::Uge, IrType::U32, b4_1, c_0x90, IrType::Bool);
        let bad_f4 = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, is_f4, ge_90, IrType::Bool);
        let bad4 = self.emit_bin(IrBinOp::BitOr, IrType::Bool, bad_f0, bad_f4, IrType::Bool);
        let not_bad4 = self.new_local(IrType::Bool);
        self.emit(IrInst::UnOp {
            dst: not_bad4,
            op: IrUnOp::Not,
            operand_ty: IrType::Bool,
            operand: bad4,
        });
        let ok4 = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, cont4, not_bad4, IrType::Bool);
        let adv4_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: ok4,
            then_bb: adv4_bb,
            else_bb: invalid_bb,
        });

        self.cur_bb = adv4_bb;
        self.emit(IrInst::Copy { dst: i, src: end4 });
        self.terminate(Terminator::Jump { target: val_hdr });

        // Invalid UTF-8 -> Err(ParseError.InvalidUtf8 = 4)
        self.cur_bb = invalid_bb;
        let err_tag = self.emit_c_i32(4);
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: res_eid,
            tag: RESULT_TAG_ERR,
            payloads: vec![err_tag],
        });
        self.terminate(Terminator::Jump { target: exit_bb });

        // Pass 2: Validated UTF-8 -> O(1) data_ptr steal when `rc == 1`, else O(N) memcpy.
        // Consumes `bs` on `build_bb` (caller-live `bs` stays `rc >= 2` via `rc.rs` `RcInc`).
        self.cur_bb = build_bb;
        let out = self.new_local(IrType::StringPtr);
        self.emit(IrInst::StringFromUtf8Bytes { dst: out, vec: bs });
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: res_eid,
            tag: RESULT_TAG_OK,
            payloads: vec![out],
        });
        self.terminate(Terminator::Jump { target: exit_bb });

        self.cur_bb = exit_bb;
        res
    }

    /// Lowers `String.parse[T](s)` (`radix_opt == None`) and `String.parse_radix[T](s, radix)`.
    #[inline(never)]
    fn lower_string_parse(
        &mut self,
        s: LocalId,
        radix_opt: Option<LocalId>,
        target_ty: IrType,
        res_ir_ty: IrType,
        res_eid: EnumId,
    ) -> LocalId {
        let res = self.new_local(res_ir_ty);

        // 0a. Identity `String` parse (`String.parse[String](s) -> Ok(s)`)
        if target_ty == IrType::StringPtr {
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: res_eid,
                tag: RESULT_TAG_OK,
                payloads: vec![s],
            });
            return res;
        }

        // 0. Arbitrary-precision `BigInt` via `IrInst::BigIntParseRadix`
        if target_ty == IrType::BigIntPtr {
            let rad = radix_opt.unwrap_or_else(|| self.emit_c_u32(10));
            let dst_err = self.new_local(IrType::I32);
            let dst_val = self.new_local(IrType::BigIntPtr);
            self.emit(IrInst::BigIntParseRadix {
                dst_err,
                dst_val,
                s,
                radix: rad,
            });
            let zero = self.emit_c_i32(0);
            let is_ok = self.emit_bin(IrBinOp::Lt, IrType::I32, dst_err, zero, IrType::Bool);
            let ok_bb = self.new_block();
            let err_bb = self.new_block();
            let exit_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: is_ok,
                then_bb: ok_bb,
                else_bb: err_bb,
            });

            self.cur_bb = ok_bb;
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: res_eid,
                tag: RESULT_TAG_OK,
                payloads: vec![dst_val],
            });
            self.terminate(Terminator::Jump { target: exit_bb });

            self.cur_bb = err_bb;
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: res_eid,
                tag: RESULT_TAG_ERR,
                payloads: vec![dst_err],
            });
            self.terminate(Terminator::Jump { target: exit_bb });

            self.cur_bb = exit_bb;
            return res;
        }

        // 1. Floating-point (`f32` / `f64`) via `IrInst::StringParseFloat`
        if matches!(target_ty, IrType::F32 | IrType::F64) {
            let is_f32 = target_ty == IrType::F32;
            let dst_err = self.new_local(IrType::I32);
            let dst_val = self.new_local(target_ty);
            self.emit(IrInst::StringParseFloat {
                dst_err,
                dst_val,
                s,
                is_f32,
            });
            let zero = self.emit_c_i32(0);
            let is_ok = self.emit_bin(IrBinOp::Lt, IrType::I32, dst_err, zero, IrType::Bool);
            let ok_bb = self.new_block();
            let err_bb = self.new_block();
            let exit_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: is_ok,
                then_bb: ok_bb,
                else_bb: err_bb,
            });

            self.cur_bb = ok_bb;
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: res_eid,
                tag: RESULT_TAG_OK,
                payloads: vec![dst_val],
            });
            self.terminate(Terminator::Jump { target: exit_bb });

            self.cur_bb = err_bb;
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: res_eid,
                tag: RESULT_TAG_ERR,
                payloads: vec![dst_err],
            });
            self.terminate(Terminator::Jump { target: exit_bb });

            self.cur_bb = exit_bb;
            return res;
        }

        // 2. Boolean (`bool`): `""` -> Empty, `"true"` -> Ok(true), `"false"` -> Ok(false), else -> InvalidDigit
        if target_ty == IrType::Bool {
            let slen = self.new_local(IrType::I64);
            self.emit(IrInst::StringLen { dst: slen, s });
            let zero = self.emit_c_i64(0);
            let is_empty = self.emit_bin(IrBinOp::Eq, IrType::I64, slen, zero, IrType::Bool);
            let empty_bb = self.new_block();
            let chk_true_bb = self.new_block();
            let ok_true_bb = self.new_block();
            let chk_false_bb = self.new_block();
            let ok_false_bb = self.new_block();
            let invalid_bb = self.new_block();
            let exit_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: is_empty,
                then_bb: empty_bb,
                else_bb: chk_true_bb,
            });

            self.cur_bb = empty_bb;
            let err_empty = self.emit_c_i32(0);
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: res_eid,
                tag: RESULT_TAG_ERR,
                payloads: vec![err_empty],
            });
            self.terminate(Terminator::Jump { target: exit_bb });

            self.cur_bb = chk_true_bb;
            let str_t = self.new_local(IrType::StringPtr);
            let tid = self.module.intern_string("true");
            self.emit(IrInst::ConstStr {
                dst: str_t,
                str_id: tid,
            });
            let eq_t = self.new_local(IrType::Bool);
            self.emit(IrInst::StringEq {
                dst: eq_t,
                a: s,
                b: str_t,
            });
            self.terminate(Terminator::Branch {
                cond: eq_t,
                then_bb: ok_true_bb,
                else_bb: chk_false_bb,
            });

            self.cur_bb = ok_true_bb;
            let bt = self.new_local(IrType::Bool);
            self.emit(IrInst::ConstBool { dst: bt, val: true });
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: res_eid,
                tag: RESULT_TAG_OK,
                payloads: vec![bt],
            });
            self.terminate(Terminator::Jump { target: exit_bb });

            self.cur_bb = chk_false_bb;
            let str_f = self.new_local(IrType::StringPtr);
            let fid = self.module.intern_string("false");
            self.emit(IrInst::ConstStr {
                dst: str_f,
                str_id: fid,
            });
            let eq_f = self.new_local(IrType::Bool);
            self.emit(IrInst::StringEq {
                dst: eq_f,
                a: s,
                b: str_f,
            });
            self.terminate(Terminator::Branch {
                cond: eq_f,
                then_bb: ok_false_bb,
                else_bb: invalid_bb,
            });

            self.cur_bb = ok_false_bb;
            let bf = self.new_local(IrType::Bool);
            self.emit(IrInst::ConstBool {
                dst: bf,
                val: false,
            });
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: res_eid,
                tag: RESULT_TAG_OK,
                payloads: vec![bf],
            });
            self.terminate(Terminator::Jump { target: exit_bb });

            self.cur_bb = invalid_bb;
            let err_inv = self.emit_c_i32(1);
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: res_eid,
                tag: RESULT_TAG_ERR,
                payloads: vec![err_inv],
            });
            self.terminate(Terminator::Jump { target: exit_bb });

            self.cur_bb = exit_bb;
            return res;
        }

        // 3. Integers (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`) with exact radix 2..=36 & overflow checks.
        let is_signed = matches!(target_ty, IrType::I32 | IrType::I64);
        let err_empty_bb = self.new_block();
        let err_invalid_bb = self.new_block();
        let err_overflow_bb = self.new_block();
        let err_radix_bb = self.new_block();
        let exit_bb = self.new_block();

        // Radix validation (checked BEFORE empty input per spec).
        let radix_u64 = if let Some(r_u32) = radix_opt {
            let c2 = self.emit_c_u32(2);
            let c36 = self.emit_c_u32(36);
            let lt2 = self.emit_bin(IrBinOp::Ult, IrType::U32, r_u32, c2, IrType::Bool);
            let gt36 = self.emit_bin(IrBinOp::Ugt, IrType::U32, r_u32, c36, IrType::Bool);
            let bad_r = self.emit_bin(IrBinOp::BitOr, IrType::Bool, lt2, gt36, IrType::Bool);
            let r_ok_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: bad_r,
                then_bb: err_radix_bb,
                else_bb: r_ok_bb,
            });
            self.cur_bb = r_ok_bb;
            let r64 = self.new_local(IrType::U64);
            self.emit(IrInst::IntCast {
                dst: r64,
                src: r_u32,
                from_ty: IrType::U32,
                to_ty: IrType::U64,
            });
            r64
        } else {
            self.emit_c_u64(10)
        };

        // Empty check
        let slen = self.new_local(IrType::I64);
        self.emit(IrInst::StringLen { dst: slen, s });
        let zero_i64 = self.emit_c_i64(0);
        let one_i64 = self.emit_c_i64(1);
        let is_empty = self.emit_bin(IrBinOp::Eq, IrType::I64, slen, zero_i64, IrType::Bool);
        let sign_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: is_empty,
            then_bb: err_empty_bb,
            else_bb: sign_bb,
        });

        // Optional leading `+` (and `-` for signed types)
        self.cur_bb = sign_bb;
        let pos = self.emit_c_i64(0);
        let is_neg = self.new_local(IrType::Bool);
        self.emit(IrInst::ConstBool {
            dst: is_neg,
            val: false,
        });
        let first_b = self.new_local(IrType::U8);
        self.emit(IrInst::StringByteAt {
            dst: first_b,
            s,
            index: zero_i64,
        });
        let first_u32 = self.new_local(IrType::U32);
        self.emit(IrInst::IntCast {
            dst: first_u32,
            src: first_b,
            from_ty: IrType::U8,
            to_ty: IrType::U32,
        });
        let c_plus = self.emit_c_u32(u32::from(b'+'));
        let is_plus = self.emit_bin(IrBinOp::Eq, IrType::U32, first_u32, c_plus, IrType::Bool);
        let plus_bb = self.new_block();
        let chk_minus_bb = self.new_block();
        let after_sign_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: is_plus,
            then_bb: plus_bb,
            else_bb: chk_minus_bb,
        });

        self.cur_bb = plus_bb;
        self.emit(IrInst::Copy {
            dst: pos,
            src: one_i64,
        });
        self.terminate(Terminator::Jump {
            target: after_sign_bb,
        });

        self.cur_bb = chk_minus_bb;
        if is_signed {
            let c_minus = self.emit_c_u32(u32::from(b'-'));
            let is_minus =
                self.emit_bin(IrBinOp::Eq, IrType::U32, first_u32, c_minus, IrType::Bool);
            let minus_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: is_minus,
                then_bb: minus_bb,
                else_bb: after_sign_bb,
            });

            self.cur_bb = minus_bb;
            self.emit(IrInst::ConstBool {
                dst: is_neg,
                val: true,
            });
            self.emit(IrInst::Copy {
                dst: pos,
                src: one_i64,
            });
            self.terminate(Terminator::Jump {
                target: after_sign_bb,
            });
        } else {
            self.terminate(Terminator::Jump {
                target: after_sign_bb,
            });
        }

        // Must have at least 1 digit after sign
        self.cur_bb = after_sign_bb;
        let no_digits = self.emit_bin(IrBinOp::Ge, IrType::I64, pos, slen, IrType::Bool);
        let init_loop_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: no_digits,
            then_bb: err_invalid_bb,
            else_bb: init_loop_bb,
        });

        // Compute exact magnitude upper bound `max_mag: u64`
        self.cur_bb = init_loop_bb;
        let max_mag = self.new_local(IrType::U64);
        match target_ty {
            IrType::U8 => {
                self.emit(IrInst::ConstU64 {
                    dst: max_mag,
                    val: u64::from(u8::MAX),
                });
            }
            IrType::U16 => {
                self.emit(IrInst::ConstU64 {
                    dst: max_mag,
                    val: u64::from(u16::MAX),
                });
            }
            IrType::U32 => {
                self.emit(IrInst::ConstU64 {
                    dst: max_mag,
                    val: u64::from(u32::MAX),
                });
            }
            IrType::U64 | IrType::Usize => {
                self.emit(IrInst::ConstU64 {
                    dst: max_mag,
                    val: u64::MAX,
                });
            }
            IrType::I32 | IrType::I64 => {
                let (pos_max, neg_max) = if target_ty == IrType::I32 {
                    (i32::MAX as u64, (i32::MAX as u64) + 1)
                } else {
                    (i64::MAX as u64, (i64::MAX as u64) + 1)
                };
                let set_neg_bb = self.new_block();
                let set_pos_bb = self.new_block();
                let got_max_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_neg,
                    then_bb: set_neg_bb,
                    else_bb: set_pos_bb,
                });
                self.cur_bb = set_neg_bb;
                self.emit(IrInst::ConstU64 {
                    dst: max_mag,
                    val: neg_max,
                });
                self.terminate(Terminator::Jump { target: got_max_bb });
                self.cur_bb = set_pos_bb;
                self.emit(IrInst::ConstU64 {
                    dst: max_mag,
                    val: pos_max,
                });
                self.terminate(Terminator::Jump { target: got_max_bb });
                self.cur_bb = got_max_bb;
            }
            _ => unreachable!("unexpected integer target_ty for parse"),
        }

        // Digit parsing loop in `u64`
        let acc = self.emit_c_u64(0);
        let c_0 = self.emit_c_u32(u32::from(b'0'));
        let c_9 = self.emit_c_u32(u32::from(b'9'));
        let c_a = self.emit_c_u32(u32::from(b'a'));
        let c_z = self.emit_c_u32(u32::from(b'z'));
        let c_ua = self.emit_c_u32(u32::from(b'A'));
        let c_uz = self.emit_c_u32(u32::from(b'Z'));
        let c_10 = self.emit_c_u32(10);

        let loop_hdr = self.new_block();
        let loop_body = self.new_block();
        let d_num_bb = self.new_block();
        let chk_lo_bb = self.new_block();
        let d_lo_bb = self.new_block();
        let chk_hi_bb = self.new_block();
        let d_hi_bb = self.new_block();
        let have_digit_bb = self.new_block();
        let accum_bb = self.new_block();
        let finish_bb = self.new_block();
        self.terminate(Terminator::Jump { target: loop_hdr });

        self.cur_bb = loop_hdr;
        let cont = self.emit_bin(IrBinOp::Lt, IrType::I64, pos, slen, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: cont,
            then_bb: loop_body,
            else_bb: finish_bb,
        });

        self.cur_bb = loop_body;
        let b_raw = self.new_local(IrType::U8);
        self.emit(IrInst::StringByteAt {
            dst: b_raw,
            s,
            index: pos,
        });
        let bu = self.new_local(IrType::U32);
        self.emit(IrInst::IntCast {
            dst: bu,
            src: b_raw,
            from_ty: IrType::U8,
            to_ty: IrType::U32,
        });
        let digit_u32 = self.new_local(IrType::U32);
        let ge0 = self.emit_bin(IrBinOp::Uge, IrType::U32, bu, c_0, IrType::Bool);
        let le9 = self.emit_bin(IrBinOp::Ule, IrType::U32, bu, c_9, IrType::Bool);
        let is_num = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, ge0, le9, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: is_num,
            then_bb: d_num_bb,
            else_bb: chk_lo_bb,
        });

        self.cur_bb = d_num_bb;
        let dn = self.emit_bin(IrBinOp::Sub, IrType::U32, bu, c_0, IrType::U32);
        self.emit(IrInst::Copy {
            dst: digit_u32,
            src: dn,
        });
        self.terminate(Terminator::Jump {
            target: have_digit_bb,
        });

        self.cur_bb = chk_lo_bb;
        let gea = self.emit_bin(IrBinOp::Uge, IrType::U32, bu, c_a, IrType::Bool);
        let lez = self.emit_bin(IrBinOp::Ule, IrType::U32, bu, c_z, IrType::Bool);
        let is_lo = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, gea, lez, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: is_lo,
            then_bb: d_lo_bb,
            else_bb: chk_hi_bb,
        });

        self.cur_bb = d_lo_bb;
        let dl0 = self.emit_bin(IrBinOp::Sub, IrType::U32, bu, c_a, IrType::U32);
        let dl = self.emit_bin(IrBinOp::Add, IrType::U32, dl0, c_10, IrType::U32);
        self.emit(IrInst::Copy {
            dst: digit_u32,
            src: dl,
        });
        self.terminate(Terminator::Jump {
            target: have_digit_bb,
        });

        self.cur_bb = chk_hi_bb;
        let geua = self.emit_bin(IrBinOp::Uge, IrType::U32, bu, c_ua, IrType::Bool);
        let leuz = self.emit_bin(IrBinOp::Ule, IrType::U32, bu, c_uz, IrType::Bool);
        let is_hi = self.emit_bin(IrBinOp::BitAnd, IrType::Bool, geua, leuz, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: is_hi,
            then_bb: d_hi_bb,
            else_bb: err_invalid_bb,
        });

        self.cur_bb = d_hi_bb;
        let dh0 = self.emit_bin(IrBinOp::Sub, IrType::U32, bu, c_ua, IrType::U32);
        let dh = self.emit_bin(IrBinOp::Add, IrType::U32, dh0, c_10, IrType::U32);
        self.emit(IrInst::Copy {
            dst: digit_u32,
            src: dh,
        });
        self.terminate(Terminator::Jump {
            target: have_digit_bb,
        });

        // Check `digit < radix` and overflow `acc <= (max_mag - digit) / radix`
        self.cur_bb = have_digit_bb;
        let d64 = self.new_local(IrType::U64);
        self.emit(IrInst::IntCast {
            dst: d64,
            src: digit_u32,
            from_ty: IrType::U32,
            to_ty: IrType::U64,
        });
        let d_lt_r = self.emit_bin(IrBinOp::Ult, IrType::U64, d64, radix_u64, IrType::Bool);
        let ovf_chk_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: d_lt_r,
            then_bb: ovf_chk_bb,
            else_bb: err_invalid_bb,
        });

        self.cur_bb = ovf_chk_bb;
        let rem_cap = self.emit_bin(IrBinOp::Sub, IrType::U64, max_mag, d64, IrType::U64);
        let limit = self.emit_bin(IrBinOp::Udiv, IrType::U64, rem_cap, radix_u64, IrType::U64);
        let will_ovf = self.emit_bin(IrBinOp::Ugt, IrType::U64, acc, limit, IrType::Bool);
        self.terminate(Terminator::Branch {
            cond: will_ovf,
            then_bb: err_overflow_bb,
            else_bb: accum_bb,
        });

        self.cur_bb = accum_bb;
        let scaled = self.emit_bin(IrBinOp::Mul, IrType::U64, acc, radix_u64, IrType::U64);
        let next_acc = self.emit_bin(IrBinOp::Add, IrType::U64, scaled, d64, IrType::U64);
        self.emit(IrInst::Copy {
            dst: acc,
            src: next_acc,
        });
        let next_pos = self.emit_bin(IrBinOp::Add, IrType::I64, pos, one_i64, IrType::I64);
        self.emit(IrInst::Copy {
            dst: pos,
            src: next_pos,
        });
        self.terminate(Terminator::Jump { target: loop_hdr });

        // Convert `acc` (+ `is_neg` for signed) to `target_ty` and wrap in `Ok(val)`
        self.cur_bb = finish_bb;
        let final_val = self.new_local(target_ty);
        if is_signed {
            let neg_out_bb = self.new_block();
            let pos_out_bb = self.new_block();
            let wrap_ok_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: is_neg,
                then_bb: neg_out_bb,
                else_bb: pos_out_bb,
            });

            self.cur_bb = neg_out_bb;
            let is_min = self.emit_bin(IrBinOp::Eq, IrType::U64, acc, max_mag, IrType::Bool);
            let min_bb = self.new_block();
            let sub_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: is_min,
                then_bb: min_bb,
                else_bb: sub_bb,
            });

            self.cur_bb = min_bb;
            if target_ty == IrType::I32 {
                self.emit(IrInst::ConstI32 {
                    dst: final_val,
                    val: i32::MIN,
                });
            } else {
                self.emit(IrInst::ConstI64 {
                    dst: final_val,
                    val: i64::MIN,
                });
            }
            self.terminate(Terminator::Jump { target: wrap_ok_bb });

            self.cur_bb = sub_bb;
            let mag_s = self.new_local(target_ty);
            self.emit(IrInst::IntCast {
                dst: mag_s,
                src: acc,
                from_ty: IrType::U64,
                to_ty: target_ty,
            });
            let z_s = if target_ty == IrType::I32 {
                self.emit_c_i32(0)
            } else {
                self.emit_c_i64(0)
            };
            let neg_v = self.emit_bin(IrBinOp::Sub, target_ty, z_s, mag_s, target_ty);
            self.emit(IrInst::Copy {
                dst: final_val,
                src: neg_v,
            });
            self.terminate(Terminator::Jump { target: wrap_ok_bb });

            self.cur_bb = pos_out_bb;
            self.emit(IrInst::IntCast {
                dst: final_val,
                src: acc,
                from_ty: IrType::U64,
                to_ty: target_ty,
            });
            self.terminate(Terminator::Jump { target: wrap_ok_bb });

            self.cur_bb = wrap_ok_bb;
        } else if target_ty == IrType::U64 {
            self.emit(IrInst::Copy {
                dst: final_val,
                src: acc,
            });
        } else {
            self.emit(IrInst::IntCast {
                dst: final_val,
                src: acc,
                from_ty: IrType::U64,
                to_ty: target_ty,
            });
        }
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: res_eid,
            tag: RESULT_TAG_OK,
            payloads: vec![final_val],
        });
        self.terminate(Terminator::Jump { target: exit_bb });

        // Error blocks (`ParseError` tags: 0=Empty, 1=InvalidDigit, 2=Overflow, 3=InvalidRadix)
        for (bb, tag_val) in [
            (err_empty_bb, 0i32),
            (err_invalid_bb, 1i32),
            (err_overflow_bb, 2i32),
            (err_radix_bb, 3i32),
        ] {
            self.cur_bb = bb;
            let et = self.emit_c_i32(tag_val);
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: res_eid,
                tag: RESULT_TAG_ERR,
                payloads: vec![et],
            });
            self.terminate(Terminator::Jump { target: exit_bb });
        }

        self.cur_bb = exit_bb;
        res
    }

    /// Lowers a traversal callback block with automatic fresh-`LocalId` alpha-renaming.
    /// When the callback wraps a direct call to an eligible pure user function (e.g. `xs.map(double)`),
    /// inlines the function body directly into the fused loop without emitting a `Call`.
    fn lower_fused_callback(
        &mut self,
        body: &TypedBlock,
        bindings: &[(&str, Option<LocalId>)],
    ) -> Option<LocalId> {
        if body.stmts.is_empty()
            && let Some(tail) = &body.tail
            && !expr_contains_return(tail)
            && let TypedExprKind::Call { func, args } = &tail.kind
            && let Some(target_fn) = self.module.inlineable_fns.remove(func)
        {
            self.push_scope();
            for &(name, val) in bindings {
                if let Some(v) = val {
                    self.bind_var(name.to_string(), v);
                }
            }
            let arg_vals: Vec<Option<LocalId>> = args.iter().map(|a| self.lower_expr(a)).collect();
            self.pop_scope();

            self.push_scope();
            for ((pname, _), aval) in target_fn.params.iter().zip(arg_vals) {
                if let Some(v) = aval {
                    self.bind_var(pname.clone(), v);
                }
            }
            let res = self.lower_block(&target_fn.body);
            self.pop_scope();
            self.module.inlineable_fns.insert(*func, target_fn);
            return res;
        }

        self.push_scope();
        for &(name, val) in bindings {
            if let Some(v) = val {
                self.bind_var(name.to_string(), v);
            }
        }
        let res = self.lower_closure_block(body);
        self.pop_scope();
        res
    }

    pub(crate) fn lower_closure_block(&mut self, body: &TypedBlock) -> Option<LocalId> {
        if !block_contains_return(body) {
            return self.lower_block(body);
        }
        let ret_ir_ty = self.module.lower_ty(&body.ty);
        let exit_bb = self.new_block();
        let dst = (ret_ir_ty != IrType::Unit).then(|| self.new_local(ret_ir_ty));
        self.return_targets
            .push(ReturnTarget::ClosureExit { dst, exit_bb });
        let tail_val = self.lower_block(body);
        self.return_targets.pop();
        if !self.cur_block_terminated() {
            if let (Some(d), Some(v)) = (dst, tail_val) {
                self.emit(IrInst::Copy { dst: d, src: v });
            }
            self.terminate(Terminator::Jump { target: exit_bb });
        }
        self.cur_bb = exit_bb;
        dst
    }

    /// Initializes the accumulator for `fold_until`. When the accumulator is a flat value tuple/struct
    /// whose fields are non-unit (including RC handles such as `(i64, Vec[i64])`), keeps the fields
    /// directly in locals so the loop performs ZERO outer tuple heap allocations for state updates.
    fn init_fold_until_acc(&mut self, init: &TypedExpr) -> FoldUntilAcc {
        let acc_ir = self.module.lower_ty(&init.ty);
        if acc_ir == IrType::Unit {
            let _ = self.lower_expr(init);
            return FoldUntilAcc::Unit;
        }
        if let IrType::StructPtr(sid) = acc_ir {
            let field_tys: Vec<IrType> = self.module.structs[sid.0 as usize]
                .fields
                .iter()
                .map(|f| f.ty)
                .collect();
            if !field_tys.is_empty() && field_tys.iter().all(|t| *t != IrType::Unit) {
                let mut fields = Vec::with_capacity(field_tys.len());
                match &init.kind {
                    TypedExprKind::Tuple(elems)
                    | TypedExprKind::NominalTuple { fields: elems, .. }
                        if elems.len() == field_tys.len() =>
                    {
                        for (el, &fty) in elems.iter().zip(field_tys.iter()) {
                            let v = self.lower_expr(el).expect("scalar tuple init elem");
                            let dst = self.new_local(fty);
                            self.emit(IrInst::Copy { dst, src: v });
                            fields.push(dst);
                        }
                    }
                    _ => {
                        let base = self.lower_expr(init).expect("struct init");
                        for (idx, &fty) in field_tys.iter().enumerate() {
                            let dst = self.new_local(fty);
                            self.emit(IrInst::StructGet {
                                dst,
                                base,
                                struct_id: sid,
                                field_idx: idx,
                            });
                            fields.push(dst);
                        }
                    }
                }
                return FoldUntilAcc::ScalarStruct {
                    struct_id: sid,
                    fields,
                };
            }
        }
        let init_v = self.lower_expr(init);
        let a = self.new_local(acc_ir);
        if let Some(iv) = init_v {
            self.emit(IrInst::Copy { dst: a, src: iv });
        }
        FoldUntilAcc::Single(a)
    }

    fn bind_fold_until_acc(&mut self, name: &str, acc: &FoldUntilAcc) {
        match acc {
            FoldUntilAcc::Unit => {}
            FoldUntilAcc::Single(a) => self.bind_var(name.to_string(), *a),
            FoldUntilAcc::ScalarStruct { struct_id, fields } => {
                self.bind_scalar_struct(name.to_string(), *struct_id, fields.clone());
            }
        }
    }

    fn assign_fold_until_acc_expr(&mut self, acc: &FoldUntilAcc, val: &TypedExpr) {
        match acc {
            FoldUntilAcc::Unit => {
                let _ = self.lower_expr(val);
            }
            FoldUntilAcc::Single(a) => {
                if let Some(v) = self.lower_expr(val) {
                    self.emit(IrInst::Copy { dst: *a, src: v });
                }
            }
            FoldUntilAcc::ScalarStruct { struct_id, fields } => match &val.kind {
                TypedExprKind::Tuple(elems) | TypedExprKind::NominalTuple { fields: elems, .. }
                    if elems.len() == fields.len() =>
                {
                    // Evaluate all element expressions into temps BEFORE overwriting accumulator locals.
                    let mut temps = Vec::with_capacity(elems.len());
                    for (el, &fl) in elems.iter().zip(fields.iter()) {
                        let v = self.lower_expr(el).expect("scalar struct elem");
                        let fty = self.locals[fl.0 as usize];
                        let tmp = self.new_local(fty);
                        self.emit(IrInst::Copy { dst: tmp, src: v });
                        temps.push(tmp);
                    }
                    for (&fl, tmp) in fields.iter().zip(temps) {
                        self.emit(IrInst::Copy { dst: fl, src: tmp });
                    }
                }
                TypedExprKind::Var(vname)
                    if self
                        .lookup_scalar_struct(vname)
                        .is_some_and(|(sid, _)| sid == *struct_id) =>
                {
                    let (_, src_fields) = self.lookup_scalar_struct(vname).unwrap();
                    let mut temps = Vec::with_capacity(src_fields.len());
                    for (&sfl, &dfl) in src_fields.iter().zip(fields.iter()) {
                        let fty = self.locals[dfl.0 as usize];
                        let tmp = self.new_local(fty);
                        self.emit(IrInst::Copy { dst: tmp, src: sfl });
                        temps.push(tmp);
                    }
                    for (&dfl, tmp) in fields.iter().zip(temps) {
                        self.emit(IrInst::Copy { dst: dfl, src: tmp });
                    }
                }
                _ => {
                    let base = self.lower_expr(val).expect("struct step payload");
                    let mut temps = Vec::with_capacity(fields.len());
                    for (idx, &fl) in fields.iter().enumerate() {
                        let fty = self.locals[fl.0 as usize];
                        let tmp = self.new_local(fty);
                        self.emit(IrInst::StructGet {
                            dst: tmp,
                            base,
                            struct_id: *struct_id,
                            field_idx: idx,
                        });
                        temps.push(tmp);
                    }
                    for (&fl, tmp) in fields.iter().zip(temps) {
                        self.emit(IrInst::Copy { dst: fl, src: tmp });
                    }
                }
            },
        }
    }

    fn assign_fold_until_acc_local(&mut self, acc: &FoldUntilAcc, val: LocalId) {
        match acc {
            FoldUntilAcc::Unit => {}
            FoldUntilAcc::Single(a) => self.emit(IrInst::Copy { dst: *a, src: val }),
            FoldUntilAcc::ScalarStruct { struct_id, fields } => {
                for (idx, &fl) in fields.iter().enumerate() {
                    let fty = self.locals[fl.0 as usize];
                    let tmp = self.new_local(fty);
                    self.emit(IrInst::StructGet {
                        dst: tmp,
                        base: val,
                        struct_id: *struct_id,
                        field_idx: idx,
                    });
                    self.emit(IrInst::Copy { dst: fl, src: tmp });
                }
            }
        }
    }

    /// Lowers a `Step[Acc]`-producing block directly into accumulator updates and direct jumps
    /// to `cont_bb` / `stop_bb`, eliminating all `Step` enum boxing inside fused `fold_until` loops.
    fn lower_step_tail_block(
        &mut self,
        block: &TypedBlock,
        acc: &FoldUntilAcc,
        cont_bb: BlockId,
        stop_bb: BlockId,
    ) {
        self.push_scope();
        self.return_targets.push(ReturnTarget::StepExit {
            acc: acc.clone(),
            cont_bb,
            stop_bb,
        });
        for stmt in &block.stmts {
            if self.cur_block_terminated() {
                break;
            }
            self.lower_stmt(stmt);
        }
        if !self.cur_block_terminated() {
            if let Some(tail) = &block.tail {
                self.lower_step_tail(tail, acc, cont_bb, stop_bb);
            } else {
                self.terminate(Terminator::Jump { target: cont_bb });
            }
        }
        self.return_targets.pop();
        self.pop_scope();
    }

    fn lower_step_tail(
        &mut self,
        expr: &TypedExpr,
        acc: &FoldUntilAcc,
        cont_bb: BlockId,
        stop_bb: BlockId,
    ) {
        match &expr.kind {
            TypedExprKind::Return { value } => {
                if let Some(val_expr) = value.as_deref() {
                    self.lower_step_tail(val_expr, acc, cont_bb, stop_bb);
                } else {
                    self.terminate(Terminator::Jump { target: cont_bb });
                }
            }
            TypedExprKind::StepContinue(inner) => {
                self.assign_fold_until_acc_expr(acc, inner);
                self.terminate(Terminator::Jump { target: cont_bb });
            }
            TypedExprKind::StepStop(inner) => {
                self.assign_fold_until_acc_expr(acc, inner);
                self.terminate(Terminator::Jump { target: stop_bb });
            }
            TypedExprKind::Block(blk) => {
                self.lower_step_tail_block(blk, acc, cont_bb, stop_bb);
            }
            TypedExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let cond_val = self.lower_expr(cond).expect("if cond");
                let then_bb = self.new_block();
                let else_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: cond_val,
                    then_bb,
                    else_bb,
                });
                self.cur_bb = then_bb;
                self.lower_step_tail_block(then_branch, acc, cont_bb, stop_bb);
                self.cur_bb = else_bb;
                self.lower_step_tail(else_branch, acc, cont_bb, stop_bb);
            }
            TypedExprKind::Match { scrutinee, arms } => {
                let scr_ty = self.module.lower_ty(&scrutinee.ty);
                let scr_val = self.lower_expr(scrutinee);
                for arm in arms {
                    let arm_bb = self.new_block();
                    let next_arm_bb = self.new_block();
                    self.push_scope();
                    self.lower_pattern_test(&arm.pattern, scr_val, scr_ty, arm_bb, next_arm_bb);
                    self.cur_bb = arm_bb;
                    self.lower_step_tail(&arm.body, acc, cont_bb, stop_bb);
                    self.pop_scope();
                    self.cur_bb = next_arm_bb;
                }
                self.terminate_trap("unreachable match branch");
            }
            TypedExprKind::Call { func, args } => {
                if let Some(target_fn) = self.module.inlineable_fns.remove(func) {
                    enum ArgVal {
                        Local(Option<LocalId>),
                        Scalar(StructId, Vec<LocalId>),
                    }
                    let arg_vals: Vec<ArgVal> = args
                        .iter()
                        .map(|a| {
                            if let TypedExprKind::Var(vname) = &a.kind
                                && let Some((sid, fls)) = self.lookup_scalar_struct(vname)
                            {
                                ArgVal::Scalar(sid, fls)
                            } else {
                                ArgVal::Local(self.lower_expr(a))
                            }
                        })
                        .collect();

                    self.push_scope();
                    for ((pname, _), aval) in target_fn.params.iter().zip(arg_vals) {
                        match aval {
                            ArgVal::Local(Some(v)) => self.bind_var(pname.clone(), v),
                            ArgVal::Local(None) => {}
                            ArgVal::Scalar(sid, fls) => {
                                self.bind_scalar_struct(pname.clone(), sid, fls)
                            }
                        }
                    }
                    self.lower_step_tail_block(&target_fn.body, acc, cont_bb, stop_bb);
                    self.pop_scope();
                    self.module.inlineable_fns.insert(*func, target_fn);
                    return;
                }
                self.lower_step_tail_fallback(expr, acc, cont_bb, stop_bb);
            }
            _ => {
                self.lower_step_tail_fallback(expr, acc, cont_bb, stop_bb);
            }
        }
    }

    fn lower_step_tail_fallback(
        &mut self,
        expr: &TypedExpr,
        acc: &FoldUntilAcc,
        cont_bb: BlockId,
        stop_bb: BlockId,
    ) {
        let step_val = self.lower_expr(expr).expect("fold_until returns Step");
        let step_ir = self.module.lower_ty(&expr.ty);
        let step_eid = match step_ir {
            IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
            _ => unreachable!("Step lowers to enum"),
        };
        let tag = self.new_local(IrType::I32);
        self.emit(IrInst::EnumTag {
            dst: tag,
            enum_id: step_eid,
            base: step_val,
        });
        let stop_tag = self.new_local(IrType::I32);
        self.emit(IrInst::ConstI32 {
            dst: stop_tag,
            val: STEP_TAG_STOP as i32,
        });
        let is_stop = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: is_stop,
            op: IrBinOp::Eq,
            operand_ty: IrType::I32,
            lhs: tag,
            rhs: stop_tag,
        });
        let fb_stop_bb = self.new_block();
        let fb_cont_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: is_stop,
            then_bb: fb_stop_bb,
            else_bb: fb_cont_bb,
        });

        let payload_ir = match &expr.ty {
            Ty::Step(inner) => self.module.lower_ty(inner),
            _ => IrType::Unit,
        };

        self.cur_bb = fb_stop_bb;
        if payload_ir != IrType::Unit {
            let v = self.new_local(payload_ir);
            self.emit(IrInst::EnumPayloadGet {
                dst: v,
                base: step_val,
                enum_id: step_eid,
                tag: STEP_TAG_STOP,
                field_idx: 0,
            });
            self.assign_fold_until_acc_local(acc, v);
        }
        self.terminate(Terminator::Jump { target: stop_bb });

        self.cur_bb = fb_cont_bb;
        if payload_ir != IrType::Unit {
            let v = self.new_local(payload_ir);
            self.emit(IrInst::EnumPayloadGet {
                dst: v,
                base: step_val,
                enum_id: step_eid,
                tag: STEP_TAG_CONTINUE,
                field_idx: 0,
            });
            self.assign_fold_until_acc_local(acc, v);
        }
        self.terminate(Terminator::Jump { target: cont_bb });
    }

    fn emit_clamp_non_neg_i64(&mut self, val: LocalId) -> LocalId {
        let zero = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
        let is_neg = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: is_neg,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: val,
            rhs: zero,
        });
        let out = self.new_local(IrType::I64);
        let neg_bb = self.new_block();
        let pos_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: is_neg,
            then_bb: neg_bb,
            else_bb: pos_bb,
        });
        self.cur_bb = neg_bb;
        self.emit(IrInst::Copy {
            dst: out,
            src: zero,
        });
        self.terminate(Terminator::Jump { target: done_bb });
        self.cur_bb = pos_bb;
        self.emit(IrInst::Copy { dst: out, src: val });
        self.terminate(Terminator::Jump { target: done_bb });
        self.cur_bb = done_bb;
        out
    }

    fn emit_min_i64(&mut self, a: LocalId, b: LocalId) -> LocalId {
        let a_lt_b = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: a_lt_b,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: a,
            rhs: b,
        });
        let out = self.new_local(IrType::I64);
        let a_bb = self.new_block();
        let b_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: a_lt_b,
            then_bb: a_bb,
            else_bb: b_bb,
        });
        self.cur_bb = a_bb;
        self.emit(IrInst::Copy { dst: out, src: a });
        self.terminate(Terminator::Jump { target: done_bb });
        self.cur_bb = b_bb;
        self.emit(IrInst::Copy { dst: out, src: b });
        self.terminate(Terminator::Jump { target: done_bb });
        self.cur_bb = done_bb;
        out
    }

    fn emit_as_i64(&mut self, val: LocalId, ty: IrType) -> LocalId {
        match ty {
            IrType::I64 => val,
            IrType::I32 => {
                let out = self.new_local(IrType::I64);
                self.emit(IrInst::Widen {
                    dst: out,
                    src: val,
                    from_ty: IrType::I32,
                    to_ty: IrType::I64,
                });
                out
            }
            IrType::U8 | IrType::U16 | IrType::U32 => {
                let out = self.new_local(IrType::I64);
                self.emit(IrInst::IntCast {
                    dst: out,
                    src: val,
                    from_ty: ty,
                    to_ty: IrType::I64,
                });
                out
            }
            IrType::U64 | IrType::Usize => {
                let out = self.new_local(IrType::I64);
                self.emit(IrInst::IntCast {
                    dst: out,
                    src: val,
                    from_ty: ty,
                    to_ty: IrType::I64,
                });
                out
            }
            _ => val,
        }
    }

    pub(crate) fn soa_struct_field_ty(&self, sid: StructId, col: u32) -> Option<IrType> {
        self.module
            .structs
            .get(sid.0 as usize)
            .and_then(|s| s.fields.get(col as usize))
            .map(|f| f.ty)
    }

    pub(crate) fn lower_ty(&mut self, ty: &Ty) -> IrType {
        self.module.lower_ty(ty)
    }

    pub(crate) fn alloc_extra_func_id(&mut self) -> FuncId {
        self.module.alloc_extra_func_id()
    }

    pub(crate) fn new_child_fn_builder(&mut self) -> FnBuilder<'_> {
        FnBuilder {
            module: self.module,
            locals: Vec::new(),
            blocks: Vec::new(),
            cur_bb: BlockId(0),
            scopes: vec![HashMap::new()],
            scalar_structs: vec![HashMap::new()],
            bound_recipes: HashMap::new(),
            guard_skip_bb: None,
            effect_dicts: HashMap::new(),
            fail_frames: Vec::new(),
            loop_vec_cleanups: Vec::new(),
            return_targets: Vec::new(),
            allow_lazy_host_dicts: self.allow_lazy_host_dicts,
            cur_loc: self.cur_loc,
        }
    }

    pub(crate) fn push_extra_function(&mut self, func: IrFunction) {
        self.module.extra_functions.push(func);
    }

    pub(crate) fn into_parts(self) -> (Vec<IrType>, Vec<BasicBlock>) {
        (self.locals, self.blocks)
    }

    /// Lowers `soa::map_col(s, s.dst, s.src, |d, src| ...)` into a call to a freshly
    /// synthesized outlined loop function `__gob_soa_mapcol_<fid>(n, dst, src, captures...)`.
    ///
    /// The outlined function has the shape:
    /// `entry: idx = 0; jump cond` / `cond: cmp = idx < n; branch body/exit` /
    /// `body: load dst[idx], load src[idx], <lambda>, store dst[idx], idx = add nuw idx 1; jump cond` /
    /// `exit: return`. The LLVM backend emits this function in SSA form with `noalias` column
    /// pointer params so the loop vectorizer can analyze the trip count directly.
    fn lower_soa_map_col(
        &mut self,
        vec_expr: &TypedExpr,
        dst_col: u32,
        src_col: u32,
        body: &TypedLambda,
        captures: &[(String, Ty)],
    ) -> Option<LocalId> {
        let vec = self.lower_expr(vec_expr)?;
        let sid = match &vec_expr.ty {
            Ty::SoaVec(inner) => match &**inner {
                Ty::Struct(id) => StructId(id.0 as u32),
                _ => return None,
            },
            _ => return None,
        };
        let fields = self.module.structs[sid.0 as usize].fields.clone();
        let dst_fty = fields.get(dst_col as usize).map(|f| f.ty)?;
        let src_fty = fields.get(src_col as usize).map(|f| f.ty)?;

        // Capture the outer locals that the outlined function reads as explicit parameters.
        let mut cap_locals: Vec<(String, LocalId, IrType)> = Vec::new();
        for (name, ty) in captures {
            let lt = self.module.lower_ty(ty);
            let l = self.lookup_var(name);
            cap_locals.push((name.clone(), l, lt));
        }

        let func_id = self.module.alloc_extra_func_id();
        let mut hfb = FnBuilder {
            module: self.module,
            locals: Vec::new(),
            blocks: Vec::new(),
            cur_bb: BlockId(0),
            scopes: vec![HashMap::new()],
            scalar_structs: vec![HashMap::new()],
            bound_recipes: HashMap::new(),
            guard_skip_bb: None,
            effect_dicts: HashMap::new(),
            fail_frames: Vec::new(),
            loop_vec_cleanups: Vec::new(),
            return_targets: Vec::new(),
            allow_lazy_host_dicts: self.allow_lazy_host_dicts,
            cur_loc: self.cur_loc,
        };
        let entry_bb = hfb.new_block();
        hfb.cur_bb = entry_bb;

        let n_param = hfb.new_local(IrType::I64);
        let dst_param = hfb.new_local(IrType::SoaColPtr);
        let src_param = hfb.new_local(IrType::SoaColPtr);
        let mut params = vec![
            (n_param, IrType::I64, Ownership::Owned),
            (dst_param, IrType::SoaColPtr, Ownership::Owned),
            (src_param, IrType::SoaColPtr, Ownership::Borrowed),
        ];
        for (name, _l, lt) in &cap_locals {
            let p = hfb.new_local(*lt);
            hfb.bind_var(name.clone(), p);
            // Captures are read-only inside the outlined loop: borrow them so the caller
            // keeps ownership and no `RcDec` is emitted for them at loop exit.
            params.push((p, *lt, Ownership::Borrowed));
        }

        let idx = hfb.new_local(IrType::I64);
        let zero = hfb.new_local(IrType::I64);
        hfb.emit(IrInst::ConstI64 { dst: zero, val: 0 });
        hfb.emit(IrInst::Copy { dst: idx, src: zero });

        let cond_bb = hfb.new_block();
        let body_bb = hfb.new_block();
        let exit_bb = hfb.new_block();
        hfb.terminate(Terminator::Jump { target: cond_bb });

        hfb.cur_bb = cond_bb;
        let cmp = hfb.new_local(IrType::Bool);
        hfb.emit(IrInst::BinOp {
            dst: cmp,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: idx,
            rhs: n_param,
        });
        hfb.terminate(Terminator::Branch {
            cond: cmp,
            then_bb: body_bb,
            else_bb: exit_bb,
        });

        hfb.cur_bb = body_bb;
        let dval = if dst_fty == IrType::Unit {
            None
        } else {
            let l = hfb.new_local(dst_fty);
            hfb.emit(IrInst::SoaColLoad {
                dst: l,
                ptr: dst_param,
                index: idx,
                elem_ty: dst_fty,
                is_vec_buf: false,
            });
            Some(l)
        };
        let sval = if src_fty == IrType::Unit {
            None
        } else {
            let l = hfb.new_local(src_fty);
            hfb.emit(IrInst::SoaColLoad {
                dst: l,
                ptr: src_param,
                index: idx,
                elem_ty: src_fty,
                is_vec_buf: false,
            });
            Some(l)
        };
        hfb.push_scope();
        if let Some((pname, _)) = body.params.first()
            && let Some(d) = dval
        {
            hfb.bind_var(pname.clone(), d);
        }
        if let Some((pname, _)) = body.params.get(1)
            && let Some(s) = sval
        {
            hfb.bind_var(pname.clone(), s);
        }
        let res = hfb.lower_closure_block(&body.body);
        hfb.pop_scope();
        if dst_fty != IrType::Unit {
            let v = res.unwrap_or_else(|| hfb.new_local(dst_fty));
            hfb.emit(IrInst::SoaColStore {
                ptr: dst_param,
                index: idx,
                val: v,
                elem_ty: dst_fty,
                is_vec_buf: false,
            });
        }
        let one = hfb.new_local(IrType::I64);
        hfb.emit(IrInst::ConstI64 { dst: one, val: 1 });
        let next = hfb.new_local(IrType::I64);
        hfb.emit(IrInst::IndexAddNuw {
            dst: next,
            lhs: idx,
            rhs: one,
        });
        hfb.emit(IrInst::Copy { dst: idx, src: next });
        hfb.terminate(Terminator::Jump { target: cond_bb });

        hfb.cur_bb = exit_bb;
        hfb.terminate(Terminator::Return { value: None });

        let locals = std::mem::take(&mut hfb.locals);
        let blocks = std::mem::take(&mut hfb.blocks);
        let hfn = IrFunction {
            id: func_id,
            name: format!("__gob_soa_mapcol_{}", func_id.0),
            params,
            ret_type: IrType::Unit,
            locals,
            blocks,
            effects: FnEffectFlags::empty(),
        };
        self.module.extra_functions.push(hfn);

        let capture_args: Vec<LocalId> = cap_locals.iter().map(|(_, l, _)| *l).collect();
        let dst = self.new_local(IrType::SoaVecPtr);
        self.emit(IrInst::SoaMapCol {
            dst,
            vec,
            dst_col,
            src_col,
            func: func_id,
            capture_args,
        });
        Some(dst)
    }

    fn lower_vec_update(
        &mut self,
        vec_expr: &TypedExpr,
        idx_expr: &TypedExpr,
        body: &TypedLambda,
        elem_ty: IrType,
        span: gobln_syntax::Span,
    ) -> Option<LocalId> {
        let vec = self.lower_expr(vec_expr).expect("Vec.update vec");
        let idx_ty = self.module.lower_ty(&idx_expr.ty);
        let idx_raw = self.lower_expr(idx_expr).expect("Vec.update idx");
        let idx = self.emit_as_i64(idx_raw, idx_ty);
        let len = self.new_local(IrType::I64);
        self.emit(IrInst::VecLen { dst: len, vec });

        let zero = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
        let lt_zero = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: lt_zero,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: idx,
            rhs: zero,
        });
        let ge_len = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: ge_len,
            op: IrBinOp::Ge,
            operand_ty: IrType::I64,
            lhs: idx,
            rhs: len,
        });
        let oob = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: oob,
            op: IrBinOp::BitOr,
            operand_ty: IrType::Bool,
            lhs: lt_zero,
            rhs: ge_len,
        });
        let trap_bb = self.new_block();
        let ok_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: oob,
            then_bb: trap_bb,
            else_bb: ok_bb,
        });
        self.cur_bb = trap_bb;
        let loc = self.module.intern_span(span).or(self.cur_loc);
        self.terminate(Terminator::Trap {
            reason: Some("index out of bounds".to_string()),
            loc,
        });

        self.cur_bb = ok_bb;
        let old = if elem_ty == IrType::Unit {
            None
        } else {
            let el = self.new_local(elem_ty);
            self.emit(IrInst::VecGetRaw {
                dst: el,
                vec,
                index: idx,
                index_ty: IrType::I64,
                elem_ty,
            });
            Some(el)
        };
        let next = self.lower_fused_callback(&body.body, &[(&body.params[0].0, old)]);
        let val = next.unwrap_or_else(|| self.new_local(IrType::Unit));
        let dst = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecSet {
            dst,
            vec,
            index: idx,
            index_ty: IrType::I64,
            val,
            elem_ty,
        });
        Some(dst)
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_map_update(
        &mut self,
        map_expr: &TypedExpr,
        key_expr: &TypedExpr,
        default_expr: &TypedExpr,
        body: &TypedLambda,
        key_ty: IrType,
        val_gob_ty: &Ty,
        val_ty: IrType,
    ) -> Option<LocalId> {
        let m = self.lower_expr(map_expr).expect("Map.update map");
        let k = self.lower_expr(key_expr).expect("Map.update key");
        let def = self.lower_expr(default_expr).unwrap_or_else(|| {
            let z = self.new_local(IrType::I64);
            self.emit(IrInst::ConstI64 { dst: z, val: 0 });
            z
        });
        let opt_ir_ty = self
            .module
            .lower_ty(&Ty::Option(Box::new(val_gob_ty.clone())));
        let opt_enum_id = match opt_ir_ty {
            IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
            _ => unreachable!("Option must lower to enum"),
        };
        let opt = self.new_local(opt_ir_ty);
        self.emit(IrInst::MapGet {
            dst: opt,
            map: m,
            key: k,
            key_ty,
            val_ty,
            opt_enum_id,
        });
        let tag = self.new_local(IrType::I32);
        self.emit(IrInst::EnumTag {
            dst: tag,
            base: opt,
            enum_id: opt_enum_id,
        });
        let one = self.new_local(IrType::I32);
        self.emit(IrInst::ConstI32 {
            dst: one,
            val: OPTION_TAG_SOME as i32,
        });
        let is_some = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: is_some,
            op: IrBinOp::Eq,
            operand_ty: IrType::I32,
            lhs: tag,
            rhs: one,
        });

        let res = self.new_local(IrType::MapPtr);
        let present_bb = self.new_block();
        let absent_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: is_some,
            then_bb: present_bb,
            else_bb: absent_bb,
        });

        // Present: drop `default` via single-predecessor edge, run `f(old_v)`, insert updated value.
        self.cur_bb = present_bb;
        let old_v = if val_ty == IrType::Unit {
            None
        } else {
            let v = self.new_local(val_ty);
            self.emit(IrInst::EnumPayloadGet {
                dst: v,
                base: opt,
                enum_id: opt_enum_id,
                tag: OPTION_TAG_SOME,
                field_idx: 0,
            });
            Some(v)
        };
        let new_v = self
            .lower_fused_callback(&body.body, &[(&body.params[0].0, old_v)])
            .unwrap_or_else(|| {
                let z = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: z, val: 0 });
                z
            });
        let m_upd = self.new_local(IrType::MapPtr);
        self.emit(IrInst::MapInsert {
            dst: m_upd,
            map: m,
            key: k,
            val: new_v,
            key_ty,
            val_ty,
        });
        self.emit(IrInst::Copy {
            dst: res,
            src: m_upd,
        });
        self.terminate(Terminator::Jump { target: done_bb });

        // Absent: insert `default` directly without calling `f`.
        self.cur_bb = absent_bb;
        let m_ins = self.new_local(IrType::MapPtr);
        self.emit(IrInst::MapInsert {
            dst: m_ins,
            map: m,
            key: k,
            val: def,
            key_ty,
            val_ty,
        });
        self.emit(IrInst::Copy {
            dst: res,
            src: m_ins,
        });
        self.terminate(Terminator::Jump { target: done_bb });

        self.cur_bb = done_bb;
        Some(res)
    }

    fn lower_set_union(&mut self, a: LocalId, b: LocalId, elem_ty: IrType) -> LocalId {
        let acc = self.new_local(IrType::MapPtr);
        self.emit(IrInst::Copy { dst: acc, src: a });
        let used = self.new_local(IrType::I64);
        self.emit(IrInst::MapUsedEntries { dst: used, map: b });
        let slot = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: slot, val: 0 });
        let one = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one, val: 1 });

        let head_bb = self.new_block();
        let check_bb = self.new_block();
        let ins_bb = self.new_block();
        let step_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Jump { target: head_bb });

        self.cur_bb = head_bb;
        let cond = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: cond,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: slot,
            rhs: used,
        });
        self.terminate(Terminator::Branch {
            cond,
            then_bb: check_bb,
            else_bb: done_bb,
        });

        self.cur_bb = check_bb;
        let live = self.new_local(IrType::Bool);
        self.emit(IrInst::MapEntryLive {
            dst: live,
            map: b,
            slot,
        });
        self.terminate(Terminator::Branch {
            cond: live,
            then_bb: ins_bb,
            else_bb: step_bb,
        });

        self.cur_bb = ins_bb;
        let elem = self.new_local(elem_ty);
        self.emit(IrInst::MapEntryKey {
            dst: elem,
            map: b,
            slot,
            key_ty: elem_ty,
        });
        let dummy_val = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: dummy_val,
            val: 1,
        });
        let next_acc = self.new_local(IrType::MapPtr);
        self.emit(IrInst::MapInsert {
            dst: next_acc,
            map: acc,
            key: elem,
            val: dummy_val,
            key_ty: elem_ty,
            val_ty: IrType::I64,
        });
        self.emit(IrInst::Copy {
            dst: acc,
            src: next_acc,
        });
        self.terminate(Terminator::Jump { target: step_bb });

        self.cur_bb = step_bb;
        let next_slot = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: next_slot,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: slot,
            rhs: one,
        });
        self.emit(IrInst::Copy {
            dst: slot,
            src: next_slot,
        });
        self.terminate(Terminator::Jump { target: head_bb });

        self.cur_bb = done_bb;
        acc
    }

    fn lower_set_intersection(
        &mut self,
        a: LocalId,
        b: LocalId,
        elem_gob_ty: &Ty,
        elem_ty: IrType,
    ) -> LocalId {
        let key_is_str = matches!(elem_gob_ty, Ty::String);
        let (hash_fn, eq_fn) = match elem_gob_ty {
            k @ (Ty::Struct(_) | Ty::Enum(_) | Ty::F32 | Ty::F64 | Ty::BigInt) => (
                self.module.find_trait_method_fn("Hash", k, "hash"),
                self.module.find_trait_method_fn("Eq", k, "eq"),
            ),
            _ => (None, None),
        };
        let acc = self.new_local(IrType::MapPtr);
        self.emit(IrInst::MapNew {
            dst: acc,
            key_is_str,
            key_ty: elem_ty,
            val_ty: IrType::I64,
            hash_fn,
            eq_fn,
        });

        let len_a = self.new_local(IrType::Usize);
        self.emit(IrInst::MapLen { dst: len_a, map: a });
        let len_b = self.new_local(IrType::Usize);
        self.emit(IrInst::MapLen { dst: len_b, map: b });
        let a_le_b = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: a_le_b,
            op: IrBinOp::Le,
            operand_ty: IrType::Usize,
            lhs: len_a,
            rhs: len_b,
        });

        let a_small_bb = self.new_block();
        let b_small_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: a_le_b,
            then_bb: a_small_bb,
            else_bb: b_small_bb,
        });

        self.cur_bb = a_small_bb;
        self.emit_set_intersect_loop(a, b, acc, elem_ty, done_bb);

        self.cur_bb = b_small_bb;
        self.emit_set_intersect_loop(b, a, acc, elem_ty, done_bb);

        self.cur_bb = done_bb;
        acc
    }

    fn emit_set_intersect_loop(
        &mut self,
        small: LocalId,
        large: LocalId,
        acc: LocalId,
        elem_ty: IrType,
        done_bb: BlockId,
    ) {
        let used = self.new_local(IrType::I64);
        self.emit(IrInst::MapUsedEntries {
            dst: used,
            map: small,
        });
        let slot = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: slot, val: 0 });
        let one = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one, val: 1 });

        let head_bb = self.new_block();
        let check_bb = self.new_block();
        let probe_bb = self.new_block();
        let ins_bb = self.new_block();
        let miss_bb = self.new_block();
        let step_bb = self.new_block();
        let exit_bb = self.new_block();
        self.terminate(Terminator::Jump { target: head_bb });

        self.cur_bb = head_bb;
        let cond = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: cond,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: slot,
            rhs: used,
        });
        self.terminate(Terminator::Branch {
            cond,
            then_bb: check_bb,
            else_bb: exit_bb,
        });

        // Single-predecessor exit block lets `rc.rs` drop `small` and `large` cleanly.
        self.cur_bb = exit_bb;
        self.terminate(Terminator::Jump { target: done_bb });

        self.cur_bb = check_bb;
        let live = self.new_local(IrType::Bool);
        self.emit(IrInst::MapEntryLive {
            dst: live,
            map: small,
            slot,
        });
        self.terminate(Terminator::Branch {
            cond: live,
            then_bb: probe_bb,
            else_bb: step_bb,
        });

        self.cur_bb = probe_bb;
        let elem = self.new_local(elem_ty);
        self.emit(IrInst::MapEntryKey {
            dst: elem,
            map: small,
            slot,
            key_ty: elem_ty,
        });
        let has = self.new_local(IrType::Bool);
        self.emit(IrInst::MapContains {
            dst: has,
            map: large,
            key: elem,
            key_ty: elem_ty,
        });
        self.terminate(Terminator::Branch {
            cond: has,
            then_bb: ins_bb,
            else_bb: miss_bb,
        });

        self.cur_bb = ins_bb;
        let dummy_val = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: dummy_val,
            val: 1,
        });
        let next_acc = self.new_local(IrType::MapPtr);
        self.emit(IrInst::MapInsert {
            dst: next_acc,
            map: acc,
            key: elem,
            val: dummy_val,
            key_ty: elem_ty,
            val_ty: IrType::I64,
        });
        self.emit(IrInst::Copy {
            dst: acc,
            src: next_acc,
        });
        self.terminate(Terminator::Jump { target: step_bb });

        // Single-predecessor miss block lets `rc.rs` drop `elem` when not inserted into `acc`.
        self.cur_bb = miss_bb;
        self.terminate(Terminator::Jump { target: step_bb });

        self.cur_bb = step_bb;
        let next_slot = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: next_slot,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: slot,
            rhs: one,
        });
        self.emit(IrInst::Copy {
            dst: slot,
            src: next_slot,
        });
        self.terminate(Terminator::Jump { target: head_bb });
    }

    fn lower_set_difference(&mut self, a: LocalId, b: LocalId, elem_ty: IrType) -> LocalId {
        let acc = self.new_local(IrType::MapPtr);
        self.emit(IrInst::Copy { dst: acc, src: a });
        let used = self.new_local(IrType::I64);
        self.emit(IrInst::MapUsedEntries { dst: used, map: b });
        let slot = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: slot, val: 0 });
        let one = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one, val: 1 });

        let head_bb = self.new_block();
        let check_bb = self.new_block();
        let rem_bb = self.new_block();
        let step_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Jump { target: head_bb });

        self.cur_bb = head_bb;
        let cond = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: cond,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: slot,
            rhs: used,
        });
        self.terminate(Terminator::Branch {
            cond,
            then_bb: check_bb,
            else_bb: done_bb,
        });

        self.cur_bb = check_bb;
        let live = self.new_local(IrType::Bool);
        self.emit(IrInst::MapEntryLive {
            dst: live,
            map: b,
            slot,
        });
        self.terminate(Terminator::Branch {
            cond: live,
            then_bb: rem_bb,
            else_bb: step_bb,
        });

        self.cur_bb = rem_bb;
        let elem = self.new_local(elem_ty);
        self.emit(IrInst::MapEntryKey {
            dst: elem,
            map: b,
            slot,
            key_ty: elem_ty,
        });
        let next_acc = self.new_local(IrType::MapPtr);
        self.emit(IrInst::MapRemove {
            dst: next_acc,
            map: acc,
            key: elem,
            key_ty: elem_ty,
        });
        self.emit(IrInst::Copy {
            dst: acc,
            src: next_acc,
        });
        self.terminate(Terminator::Jump { target: step_bb });

        self.cur_bb = step_bb;
        let next_slot = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: next_slot,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: slot,
            rhs: one,
        });
        self.emit(IrInst::Copy {
            dst: slot,
            src: next_slot,
        });
        self.terminate(Terminator::Jump { target: head_bb });

        self.cur_bb = done_bb;
        acc
    }

    fn lower_vec_sort_by_key(
        &mut self,
        vec_expr: &TypedExpr,
        key_lam: &TypedLambda,
        cmp_lam: &TypedLambda,
        elem_ty: IrType,
    ) -> Option<LocalId> {
        let xs = self.lower_expr(vec_expr).expect("Vec.sort_by_key vec");
        let n = self.new_local(IrType::I64);
        self.emit(IrInst::VecLen { dst: n, vec: xs });
        let res = self.new_local(IrType::VecPtr);

        let one = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one, val: 1 });
        let trivial = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: trivial,
            op: IrBinOp::Le,
            operand_ty: IrType::I64,
            lhs: n,
            rhs: one,
        });
        let short_bb = self.new_block();
        let sort_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: trivial,
            then_bb: short_bb,
            else_bb: sort_bb,
        });

        self.cur_bb = short_bb;
        self.emit(IrInst::Copy { dst: res, src: xs });
        self.terminate(Terminator::Jump { target: done_bb });

        // Step 1: Compute keys[0..n] once in order, and initialize order = [0..n], tmp_ord (cap n).
        self.cur_bb = sort_bb;
        let k_ty = self.module.lower_ty(&key_lam.body.ty);
        let keys = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecWithCapacity {
            dst: keys,
            elem_ty: k_ty,
            cap: n,
        });
        let order = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecWithCapacity {
            dst: order,
            elem_ty: IrType::I64,
            cap: n,
        });
        let tmp_ord = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecWithCapacity {
            dst: tmp_ord,
            elem_ty: IrType::I64,
            cap: n,
        });

        let ki = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: ki, val: 0 });
        let k_cond = self.new_block();
        let k_body = self.new_block();
        let k_done = self.new_block();
        self.terminate(Terminator::Jump { target: k_cond });
        self.cur_bb = k_cond;
        let k_more = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: k_more,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: ki,
            rhs: n,
        });
        self.terminate(Terminator::Branch {
            cond: k_more,
            then_bb: k_body,
            else_bb: k_done,
        });
        self.cur_bb = k_body;
        let el = if elem_ty == IrType::Unit {
            None
        } else {
            let e = self.new_local(elem_ty);
            self.emit(IrInst::VecGetRaw {
                dst: e,
                vec: xs,
                index: ki,
                index_ty: IrType::I64,
                elem_ty,
            });
            Some(e)
        };
        let kv = self.lower_fused_callback(&key_lam.body, &[(&key_lam.params[0].0, el)]);
        if let Some(k_val) = kv {
            self.emit(IrInst::VecPush {
                dst: keys,
                vec: keys,
                val: k_val,
                elem_ty: k_ty,
            });
        }
        self.emit(IrInst::VecPush {
            dst: order,
            vec: order,
            val: ki,
            elem_ty: IrType::I64,
        });
        let one_k = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_k, val: 1 });
        self.emit(IrInst::BinOp {
            dst: ki,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: ki,
            rhs: one_k,
        });
        self.terminate(Terminator::Jump { target: k_cond });

        // Step 2: Bottom-up iterative stable merge sort on `order`.
        self.cur_bb = k_done;
        let width = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: width, val: 1 });
        let pass_cond = self.new_block();
        let pass_body = self.new_block();
        let pass_done = self.new_block();
        self.terminate(Terminator::Jump { target: pass_cond });

        self.cur_bb = pass_cond;
        let more_pass = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: more_pass,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: width,
            rhs: n,
        });
        self.terminate(Terminator::Branch {
            cond: more_pass,
            then_bb: pass_body,
            else_bb: pass_done,
        });

        self.cur_bb = pass_body;
        let zero_t = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: zero_t,
            val: 0,
        });
        self.emit(IrInst::VecTruncate {
            dst: tmp_ord,
            vec: tmp_ord,
            new_len: zero_t,
            elem_ty: IrType::I64,
        });
        let left = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: left, val: 0 });
        let run_cond = self.new_block();
        let run_body = self.new_block();
        let run_done = self.new_block();
        self.terminate(Terminator::Jump { target: run_cond });

        self.cur_bb = run_cond;
        let more_run = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: more_run,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: left,
            rhs: n,
        });
        self.terminate(Terminator::Branch {
            cond: more_run,
            then_bb: run_body,
            else_bb: run_done,
        });

        self.cur_bb = run_body;
        let lw = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: lw,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: left,
            rhs: width,
        });
        let mid = self.emit_min_i64(lw, n);
        let two_w = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: two_w,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: width,
            rhs: width,
        });
        let l2w = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: l2w,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: left,
            rhs: two_w,
        });
        let right = self.emit_min_i64(l2w, n);

        let l = self.new_local(IrType::I64);
        self.emit(IrInst::Copy { dst: l, src: left });
        let r = self.new_local(IrType::I64);
        self.emit(IrInst::Copy { dst: r, src: mid });

        let m_cond = self.new_block();
        let m_body = self.new_block();
        let m_take_l = self.new_block();
        let m_take_r = self.new_block();
        let m_rem_l_cond = self.new_block();
        let m_rem_l_body = self.new_block();
        let m_rem_r_cond = self.new_block();
        let m_rem_r_body = self.new_block();
        let m_after = self.new_block();
        self.terminate(Terminator::Jump { target: m_cond });

        self.cur_bb = m_cond;
        let l_ok = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: l_ok,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: l,
            rhs: mid,
        });
        let r_ok = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: r_ok,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: r,
            rhs: right,
        });
        let both_ok = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: both_ok,
            op: IrBinOp::BitAnd,
            operand_ty: IrType::Bool,
            lhs: l_ok,
            rhs: r_ok,
        });
        self.terminate(Terminator::Branch {
            cond: both_ok,
            then_bb: m_body,
            else_bb: m_rem_l_cond,
        });

        self.cur_bb = m_body;
        let il = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: il,
            vec: order,
            index: l,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        let ir_idx = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: ir_idx,
            vec: order,
            index: r,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        let kl = if k_ty == IrType::Unit {
            None
        } else {
            let v = self.new_local(k_ty);
            self.emit(IrInst::VecGetRaw {
                dst: v,
                vec: keys,
                index: il,
                index_ty: IrType::I64,
                elem_ty: k_ty,
            });
            Some(v)
        };
        let kr = if k_ty == IrType::Unit {
            None
        } else {
            let v = self.new_local(k_ty);
            self.emit(IrInst::VecGetRaw {
                dst: v,
                vec: keys,
                index: ir_idx,
                index_ty: IrType::I64,
                elem_ty: k_ty,
            });
            Some(v)
        };
        let cmp_v = self
            .lower_fused_callback(
                &cmp_lam.body,
                &[(&cmp_lam.params[0].0, kl), (&cmp_lam.params[1].0, kr)],
            )
            .expect("sort_by_key cmp");
        let zero_c = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: zero_c,
            val: 0,
        });
        let le_zero = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: le_zero,
            op: IrBinOp::Le,
            operand_ty: IrType::I64,
            lhs: cmp_v,
            rhs: zero_c,
        });
        self.terminate(Terminator::Branch {
            cond: le_zero,
            then_bb: m_take_l,
            else_bb: m_take_r,
        });

        self.cur_bb = m_take_l;
        self.emit(IrInst::VecPush {
            dst: tmp_ord,
            vec: tmp_ord,
            val: il,
            elem_ty: IrType::I64,
        });
        let one_l = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_l, val: 1 });
        self.emit(IrInst::BinOp {
            dst: l,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: l,
            rhs: one_l,
        });
        self.terminate(Terminator::Jump { target: m_cond });

        self.cur_bb = m_take_r;
        self.emit(IrInst::VecPush {
            dst: tmp_ord,
            vec: tmp_ord,
            val: ir_idx,
            elem_ty: IrType::I64,
        });
        let one_r = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_r, val: 1 });
        self.emit(IrInst::BinOp {
            dst: r,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: r,
            rhs: one_r,
        });
        self.terminate(Terminator::Jump { target: m_cond });

        self.cur_bb = m_rem_l_cond;
        let rem_l = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: rem_l,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: l,
            rhs: mid,
        });
        self.terminate(Terminator::Branch {
            cond: rem_l,
            then_bb: m_rem_l_body,
            else_bb: m_rem_r_cond,
        });
        self.cur_bb = m_rem_l_body;
        let il2 = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: il2,
            vec: order,
            index: l,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        self.emit(IrInst::VecPush {
            dst: tmp_ord,
            vec: tmp_ord,
            val: il2,
            elem_ty: IrType::I64,
        });
        let one_l2 = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_l2,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: l,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: l,
            rhs: one_l2,
        });
        self.terminate(Terminator::Jump {
            target: m_rem_l_cond,
        });

        self.cur_bb = m_rem_r_cond;
        let rem_r = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: rem_r,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: r,
            rhs: right,
        });
        self.terminate(Terminator::Branch {
            cond: rem_r,
            then_bb: m_rem_r_body,
            else_bb: m_after,
        });
        self.cur_bb = m_rem_r_body;
        let ir2 = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: ir2,
            vec: order,
            index: r,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        self.emit(IrInst::VecPush {
            dst: tmp_ord,
            vec: tmp_ord,
            val: ir2,
            elem_ty: IrType::I64,
        });
        let one_r2 = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_r2,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: r,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: r,
            rhs: one_r2,
        });
        self.terminate(Terminator::Jump {
            target: m_rem_r_cond,
        });

        self.cur_bb = m_after;
        self.emit(IrInst::BinOp {
            dst: left,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: left,
            rhs: two_w,
        });
        self.terminate(Terminator::Jump { target: run_cond });

        // Copy tmp_ord[0..n] back to order[0..n], then width *= 2.
        self.cur_bb = run_done;
        let ci = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: ci, val: 0 });
        let cp_cond = self.new_block();
        let cp_body = self.new_block();
        let cp_done = self.new_block();
        self.terminate(Terminator::Jump { target: cp_cond });
        self.cur_bb = cp_cond;
        let cp_more = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: cp_more,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: ci,
            rhs: n,
        });
        self.terminate(Terminator::Branch {
            cond: cp_more,
            then_bb: cp_body,
            else_bb: cp_done,
        });
        self.cur_bb = cp_body;
        let tv = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: tv,
            vec: tmp_ord,
            index: ci,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        self.emit(IrInst::VecSet {
            dst: order,
            vec: order,
            index: ci,
            index_ty: IrType::I64,
            val: tv,
            elem_ty: IrType::I64,
        });
        let one_cp = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_cp,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: ci,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: ci,
            rhs: one_cp,
        });
        self.terminate(Terminator::Jump { target: cp_cond });

        self.cur_bb = cp_done;
        self.emit(IrInst::BinOp {
            dst: width,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: width,
            rhs: width,
        });
        self.terminate(Terminator::Jump { target: pass_cond });

        // Step 3: Cleanly drop all computed heap-RC keys K before permuting `xs`.
        self.cur_bb = pass_done;
        if let Some(k_kind) = k_ty.rc_kind()
            && crate::layout::is_inline_pod_struct(&self.module.structs, k_ty).is_none()
        {
            self.emit(IrInst::VecDropElems {
                vec: keys,
                elem_kind: k_kind,
            });
        }

        // Step 4: Ensure `xs` is uniquely owned (FBIP in-place when rc == 1, CoW when rc > 1),
        // reuse `tmp_ord` as `visited[0..n] = 0`, and permute `u` in-place via cycle decomposition with `VecSwap`!
        let zero_cap = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: zero_cap,
            val: 0,
        });
        let u = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecEnsureUnique {
            dst: u,
            vec: xs,
            extra_cap: zero_cap,
            elem_ty,
        });

        // Zero out `tmp_ord` (which already has length `n`) as `visited` flags.
        let vi = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: vi, val: 0 });
        let z_cond = self.new_block();
        let z_body = self.new_block();
        let z_done = self.new_block();
        self.terminate(Terminator::Jump { target: z_cond });
        self.cur_bb = z_cond;
        let z_more = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: z_more,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: vi,
            rhs: n,
        });
        self.terminate(Terminator::Branch {
            cond: z_more,
            then_bb: z_body,
            else_bb: z_done,
        });
        self.cur_bb = z_body;
        let zero_v = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: zero_v,
            val: 0,
        });
        self.emit(IrInst::VecSet {
            dst: tmp_ord,
            vec: tmp_ord,
            index: vi,
            index_ty: IrType::I64,
            val: zero_v,
            elem_ty: IrType::I64,
        });
        let one_z = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_z, val: 1 });
        self.emit(IrInst::BinOp {
            dst: vi,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: vi,
            rhs: one_z,
        });
        self.terminate(Terminator::Jump { target: z_cond });

        // Cycle-walk permutation: for start = 0..n
        self.cur_bb = z_done;
        let start = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: start, val: 0 });
        let cy_cond = self.new_block();
        let cy_check = self.new_block();
        let cy_loop_cond = self.new_block();
        let cy_loop_body = self.new_block();
        let cy_loop_end = self.new_block();
        let cy_next = self.new_block();
        let cy_done = self.new_block();
        self.terminate(Terminator::Jump { target: cy_cond });

        self.cur_bb = cy_cond;
        let cy_more = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: cy_more,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: start,
            rhs: n,
        });
        self.terminate(Terminator::Branch {
            cond: cy_more,
            then_bb: cy_check,
            else_bb: cy_done,
        });

        self.cur_bb = cy_check;
        let vis_s = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: vis_s,
            vec: tmp_ord,
            index: start,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        let ord_s = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: ord_s,
            vec: order,
            index: start,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        let zero_chk = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: zero_chk,
            val: 0,
        });
        let already = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: already,
            op: IrBinOp::Ne,
            operand_ty: IrType::I64,
            lhs: vis_s,
            rhs: zero_chk,
        });
        let fixed = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: fixed,
            op: IrBinOp::Eq,
            operand_ty: IrType::I64,
            lhs: ord_s,
            rhs: start,
        });
        let skip_cy = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: skip_cy,
            op: IrBinOp::BitOr,
            operand_ty: IrType::Bool,
            lhs: already,
            rhs: fixed,
        });
        let cur = self.new_local(IrType::I64);
        self.emit(IrInst::Copy {
            dst: cur,
            src: start,
        });
        self.terminate(Terminator::Branch {
            cond: skip_cy,
            then_bb: cy_next,
            else_bb: cy_loop_cond,
        });

        self.cur_bb = cy_loop_cond;
        let nxt = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: nxt,
            vec: order,
            index: cur,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        let not_back = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: not_back,
            op: IrBinOp::Ne,
            operand_ty: IrType::I64,
            lhs: nxt,
            rhs: start,
        });
        self.terminate(Terminator::Branch {
            cond: not_back,
            then_bb: cy_loop_body,
            else_bb: cy_loop_end,
        });

        self.cur_bb = cy_loop_body;
        self.emit(IrInst::VecSwap {
            dst: u,
            vec: u,
            i: cur,
            j: nxt,
            elem_ty,
        });
        let one_m = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_m, val: 1 });
        self.emit(IrInst::VecSet {
            dst: tmp_ord,
            vec: tmp_ord,
            index: cur,
            index_ty: IrType::I64,
            val: one_m,
            elem_ty: IrType::I64,
        });
        self.emit(IrInst::Copy { dst: cur, src: nxt });
        self.terminate(Terminator::Jump {
            target: cy_loop_cond,
        });

        self.cur_bb = cy_loop_end;
        let one_e = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_e, val: 1 });
        self.emit(IrInst::VecSet {
            dst: tmp_ord,
            vec: tmp_ord,
            index: cur,
            index_ty: IrType::I64,
            val: one_e,
            elem_ty: IrType::I64,
        });
        self.terminate(Terminator::Jump { target: cy_next });

        self.cur_bb = cy_next;
        let one_st = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_st,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: start,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: start,
            rhs: one_st,
        });
        self.terminate(Terminator::Jump { target: cy_cond });

        self.cur_bb = cy_done;
        self.emit(IrInst::Copy { dst: res, src: u });
        self.terminate(Terminator::Jump { target: done_bb });

        self.cur_bb = done_bb;
        Some(res)
    }

    fn lower_vec_dedup(
        &mut self,
        vec_expr: &TypedExpr,
        eq_lam: &TypedLambda,
        elem_ty: IrType,
    ) -> Option<LocalId> {
        let xs = self.lower_expr(vec_expr).expect("Vec.dedup vec");
        let n = self.new_local(IrType::I64);
        self.emit(IrInst::VecLen { dst: n, vec: xs });
        let res = self.new_local(IrType::VecPtr);

        let one = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one, val: 1 });
        let trivial = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: trivial,
            op: IrBinOp::Le,
            operand_ty: IrType::I64,
            lhs: n,
            rhs: one,
        });
        let short_bb = self.new_block();
        let work_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: trivial,
            then_bb: short_bb,
            else_bb: work_bb,
        });

        self.cur_bb = short_bb;
        self.emit(IrInst::Copy { dst: res, src: xs });
        self.terminate(Terminator::Jump { target: done_bb });

        self.cur_bb = work_bb;
        let zero = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
        let u = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecEnsureUnique {
            dst: u,
            vec: xs,
            extra_cap: zero,
            elem_ty,
        });
        let write = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: write, val: 1 });
        let read = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: read, val: 1 });

        let cond_bb = self.new_block();
        let body_bb = self.new_block();
        let keep_bb = self.new_block();
        let do_swap_bb = self.new_block();
        let inc_write_bb = self.new_block();
        let next_bb = self.new_block();
        let trunc_bb = self.new_block();
        self.terminate(Terminator::Jump { target: cond_bb });

        self.cur_bb = cond_bb;
        let more = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: more,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: read,
            rhs: n,
        });
        self.terminate(Terminator::Branch {
            cond: more,
            then_bb: body_bb,
            else_bb: trunc_bb,
        });

        self.cur_bb = body_bb;
        let one_p = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_p, val: 1 });
        let prev_idx = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: prev_idx,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: write,
            rhs: one_p,
        });
        let prev_v = if elem_ty == IrType::Unit {
            None
        } else {
            let v = self.new_local(elem_ty);
            self.emit(IrInst::VecGetRaw {
                dst: v,
                vec: u,
                index: prev_idx,
                index_ty: IrType::I64,
                elem_ty,
            });
            Some(v)
        };
        let cur_v = if elem_ty == IrType::Unit {
            None
        } else {
            let v = self.new_local(elem_ty);
            self.emit(IrInst::VecGetRaw {
                dst: v,
                vec: u,
                index: read,
                index_ty: IrType::I64,
                elem_ty,
            });
            Some(v)
        };
        let same = self
            .lower_fused_callback(
                &eq_lam.body,
                &[(&eq_lam.params[0].0, prev_v), (&eq_lam.params[1].0, cur_v)],
            )
            .expect("dedup eq");
        self.terminate(Terminator::Branch {
            cond: same,
            then_bb: next_bb,
            else_bb: keep_bb,
        });

        self.cur_bb = keep_bb;
        let need_swap = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: need_swap,
            op: IrBinOp::Ne,
            operand_ty: IrType::I64,
            lhs: write,
            rhs: read,
        });
        self.terminate(Terminator::Branch {
            cond: need_swap,
            then_bb: do_swap_bb,
            else_bb: inc_write_bb,
        });

        self.cur_bb = do_swap_bb;
        self.emit(IrInst::VecSwap {
            dst: u,
            vec: u,
            i: write,
            j: read,
            elem_ty,
        });
        self.terminate(Terminator::Jump {
            target: inc_write_bb,
        });

        self.cur_bb = inc_write_bb;
        let one_w = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_w, val: 1 });
        self.emit(IrInst::BinOp {
            dst: write,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: write,
            rhs: one_w,
        });
        self.terminate(Terminator::Jump { target: next_bb });

        self.cur_bb = next_bb;
        let one_r = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_r, val: 1 });
        self.emit(IrInst::BinOp {
            dst: read,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: read,
            rhs: one_r,
        });
        self.terminate(Terminator::Jump { target: cond_bb });

        self.cur_bb = trunc_bb;
        self.emit(IrInst::VecTruncate {
            dst: u,
            vec: u,
            new_len: write,
            elem_ty,
        });
        self.emit(IrInst::Copy { dst: res, src: u });
        self.terminate(Terminator::Jump { target: done_bb });

        self.cur_bb = done_bb;
        Some(res)
    }

    fn lower_vec_binary_search(
        &mut self,
        vec_expr: &TypedExpr,
        target_expr: &TypedExpr,
        cmp_lam: &TypedLambda,
        elem_ty: IrType,
        res_ir_ty: IrType,
    ) -> Option<LocalId> {
        let xs = self.lower_expr(vec_expr).expect("Vec.binary_search vec");
        let target = self.lower_expr(target_expr);
        let hi = self.new_local(IrType::Usize);
        self.emit(IrInst::VecLen { dst: hi, vec: xs });
        let lo = self.new_local(IrType::Usize);
        self.emit(IrInst::ConstUsize { dst: lo, val: 0 });
        let res = self.new_local(res_ir_ty);
        let eid = match res_ir_ty {
            IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
            _ => unreachable!("binary_search returns Result"),
        };

        let cond_bb = self.new_block();
        let body_bb = self.new_block();
        let found_bb = self.new_block();
        let not_eq_bb = self.new_block();
        let go_right_bb = self.new_block();
        let go_left_bb = self.new_block();
        let miss_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Jump { target: cond_bb });

        self.cur_bb = cond_bb;
        let has_range = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: has_range,
            op: IrBinOp::Ult,
            operand_ty: IrType::Usize,
            lhs: lo,
            rhs: hi,
        });
        self.terminate(Terminator::Branch {
            cond: has_range,
            then_bb: body_bb,
            else_bb: miss_bb,
        });

        self.cur_bb = body_bb;
        let diff = self.new_local(IrType::Usize);
        self.emit(IrInst::BinOp {
            dst: diff,
            op: IrBinOp::Sub,
            operand_ty: IrType::Usize,
            lhs: hi,
            rhs: lo,
        });
        let one_sh = self.new_local(IrType::Usize);
        self.emit(IrInst::ConstUsize {
            dst: one_sh,
            val: 1,
        });
        let half = self.new_local(IrType::Usize);
        self.emit(IrInst::BinOp {
            dst: half,
            op: IrBinOp::Lshr,
            operand_ty: IrType::Usize,
            lhs: diff,
            rhs: one_sh,
        });
        let mid = self.new_local(IrType::Usize);
        self.emit(IrInst::BinOp {
            dst: mid,
            op: IrBinOp::Add,
            operand_ty: IrType::Usize,
            lhs: lo,
            rhs: half,
        });
        let mid_i64 = self.emit_as_i64(mid, IrType::Usize);
        let el = if elem_ty == IrType::Unit {
            None
        } else {
            let v = self.new_local(elem_ty);
            self.emit(IrInst::VecGetRaw {
                dst: v,
                vec: xs,
                index: mid_i64,
                index_ty: IrType::I64,
                elem_ty,
            });
            Some(v)
        };
        let cmp_v = self
            .lower_fused_callback(
                &cmp_lam.body,
                &[(&cmp_lam.params[0].0, el), (&cmp_lam.params[1].0, target)],
            )
            .expect("binary_search cmp");
        let zero = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
        let is_eq = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: is_eq,
            op: IrBinOp::Eq,
            operand_ty: IrType::I64,
            lhs: cmp_v,
            rhs: zero,
        });
        self.terminate(Terminator::Branch {
            cond: is_eq,
            then_bb: found_bb,
            else_bb: not_eq_bb,
        });

        self.cur_bb = found_bb;
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: eid,
            tag: RESULT_TAG_OK,
            payloads: vec![mid],
        });
        self.terminate(Terminator::Jump { target: done_bb });

        self.cur_bb = not_eq_bb;
        let is_lt = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: is_lt,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: cmp_v,
            rhs: zero,
        });
        self.terminate(Terminator::Branch {
            cond: is_lt,
            then_bb: go_right_bb,
            else_bb: go_left_bb,
        });

        self.cur_bb = go_right_bb;
        let one_u = self.new_local(IrType::Usize);
        self.emit(IrInst::ConstUsize { dst: one_u, val: 1 });
        self.emit(IrInst::BinOp {
            dst: lo,
            op: IrBinOp::Add,
            operand_ty: IrType::Usize,
            lhs: mid,
            rhs: one_u,
        });
        self.terminate(Terminator::Jump { target: cond_bb });

        self.cur_bb = go_left_bb;
        self.emit(IrInst::Copy { dst: hi, src: mid });
        self.terminate(Terminator::Jump { target: cond_bb });

        self.cur_bb = miss_bb;
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: eid,
            tag: RESULT_TAG_ERR,
            payloads: vec![lo],
        });
        self.terminate(Terminator::Jump { target: done_bb });

        self.cur_bb = done_bb;
        Some(res)
    }

    fn lower_vec_next_permutation(
        &mut self,
        vec_expr: &TypedExpr,
        cmp_lam: &TypedLambda,
        elem_ty: IrType,
        opt_ir_ty: IrType,
    ) -> Option<LocalId> {
        let xs = self.lower_expr(vec_expr).expect("Vec.next_permutation vec");
        let n = self.new_local(IrType::I64);
        self.emit(IrInst::VecLen { dst: n, vec: xs });
        let res = self.new_local(opt_ir_ty);
        let eid = match opt_ir_ty {
            IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
            _ => unreachable!("next_permutation returns Option"),
        };

        let one = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one, val: 1 });
        let too_short = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: too_short,
            op: IrBinOp::Le,
            operand_ty: IrType::I64,
            lhs: n,
            rhs: one,
        });
        let none_short_bb = self.new_block();
        let find_i_init_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: too_short,
            then_bb: none_short_bb,
            else_bb: find_i_init_bb,
        });

        // Single-predecessor block so `rc.rs` cleanly drops `xs` on early `None`!
        self.cur_bb = none_short_bb;
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: eid,
            tag: OPTION_TAG_NONE,
            payloads: vec![],
        });
        self.terminate(Terminator::Jump { target: done_bb });

        // Step 1: Find rightmost i in [0..n-2] such that cmp(xs[i], xs[i + 1]) < 0.
        self.cur_bb = find_i_init_bb;
        let two = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: two, val: 2 });
        let i = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: i,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: n,
            rhs: two,
        });
        let fi_cond = self.new_block();
        let fi_body = self.new_block();
        let fi_dec = self.new_block();
        let none_desc_bb = self.new_block();
        let find_j_init_bb = self.new_block();
        self.terminate(Terminator::Jump { target: fi_cond });

        self.cur_bb = fi_cond;
        let zero_i = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: zero_i,
            val: 0,
        });
        let i_valid = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: i_valid,
            op: IrBinOp::Ge,
            operand_ty: IrType::I64,
            lhs: i,
            rhs: zero_i,
        });
        self.terminate(Terminator::Branch {
            cond: i_valid,
            then_bb: fi_body,
            else_bb: none_desc_bb,
        });

        // Single-predecessor block so `rc.rs` cleanly drops `xs` when already descending!
        self.cur_bb = none_desc_bb;
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: eid,
            tag: OPTION_TAG_NONE,
            payloads: vec![],
        });
        self.terminate(Terminator::Jump { target: done_bb });

        self.cur_bb = fi_body;
        let one_i = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_i, val: 1 });
        let ip1 = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: ip1,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: i,
            rhs: one_i,
        });
        let vi = if elem_ty == IrType::Unit {
            None
        } else {
            let v = self.new_local(elem_ty);
            self.emit(IrInst::VecGetRaw {
                dst: v,
                vec: xs,
                index: i,
                index_ty: IrType::I64,
                elem_ty,
            });
            Some(v)
        };
        let vip1 = if elem_ty == IrType::Unit {
            None
        } else {
            let v = self.new_local(elem_ty);
            self.emit(IrInst::VecGetRaw {
                dst: v,
                vec: xs,
                index: ip1,
                index_ty: IrType::I64,
                elem_ty,
            });
            Some(v)
        };
        let c_i = self
            .lower_fused_callback(
                &cmp_lam.body,
                &[(&cmp_lam.params[0].0, vi), (&cmp_lam.params[1].0, vip1)],
            )
            .expect("next_perm cmp i");
        let zero_c = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: zero_c,
            val: 0,
        });
        let is_ascent = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: is_ascent,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: c_i,
            rhs: zero_c,
        });
        self.terminate(Terminator::Branch {
            cond: is_ascent,
            then_bb: find_j_init_bb,
            else_bb: fi_dec,
        });

        self.cur_bb = fi_dec;
        let one_d = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_d, val: 1 });
        self.emit(IrInst::BinOp {
            dst: i,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: i,
            rhs: one_d,
        });
        self.terminate(Terminator::Jump { target: fi_cond });

        // Step 2: Find rightmost j > i such that cmp(xs[j], xs[i]) > 0.
        self.cur_bb = find_j_init_bb;
        let one_j = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_j, val: 1 });
        let j = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: j,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: n,
            rhs: one_j,
        });
        let fj_cond = self.new_block();
        let fj_dec = self.new_block();
        let swap_rev_bb = self.new_block();
        self.terminate(Terminator::Jump { target: fj_cond });

        self.cur_bb = fj_cond;
        let vj = if elem_ty == IrType::Unit {
            None
        } else {
            let v = self.new_local(elem_ty);
            self.emit(IrInst::VecGetRaw {
                dst: v,
                vec: xs,
                index: j,
                index_ty: IrType::I64,
                elem_ty,
            });
            Some(v)
        };
        let vi2 = if elem_ty == IrType::Unit {
            None
        } else {
            let v = self.new_local(elem_ty);
            self.emit(IrInst::VecGetRaw {
                dst: v,
                vec: xs,
                index: i,
                index_ty: IrType::I64,
                elem_ty,
            });
            Some(v)
        };
        let c_j = self
            .lower_fused_callback(
                &cmp_lam.body,
                &[(&cmp_lam.params[0].0, vj), (&cmp_lam.params[1].0, vi2)],
            )
            .expect("next_perm cmp j");
        let zero_cj = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: zero_cj,
            val: 0,
        });
        let is_gt = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: is_gt,
            op: IrBinOp::Gt,
            operand_ty: IrType::I64,
            lhs: c_j,
            rhs: zero_cj,
        });
        self.terminate(Terminator::Branch {
            cond: is_gt,
            then_bb: swap_rev_bb,
            else_bb: fj_dec,
        });

        self.cur_bb = fj_dec;
        let one_jd = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_jd,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: j,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: j,
            rhs: one_jd,
        });
        self.terminate(Terminator::Jump { target: fj_cond });

        // Step 3: Swap xs[i] and xs[j] (FBIP in-place when rc == 1, CoW when rc > 1), then reverse suffix i+1..n.
        self.cur_bb = swap_rev_bb;
        let u = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecSwap {
            dst: u,
            vec: xs,
            i,
            j,
            elem_ty,
        });
        let one_lo = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_lo,
            val: 1,
        });
        let lo = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: lo,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: i,
            rhs: one_lo,
        });
        let one_hi = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_hi,
            val: 1,
        });
        let hi = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: hi,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: n,
            rhs: one_hi,
        });
        let rev_cond = self.new_block();
        let rev_body = self.new_block();
        let some_bb = self.new_block();
        self.terminate(Terminator::Jump { target: rev_cond });

        self.cur_bb = rev_cond;
        let more_rev = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: more_rev,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: lo,
            rhs: hi,
        });
        self.terminate(Terminator::Branch {
            cond: more_rev,
            then_bb: rev_body,
            else_bb: some_bb,
        });

        self.cur_bb = rev_body;
        self.emit(IrInst::VecSwap {
            dst: u,
            vec: u,
            i: lo,
            j: hi,
            elem_ty,
        });
        let one_r1 = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_r1,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: lo,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: lo,
            rhs: one_r1,
        });
        let one_r2 = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_r2,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: hi,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: hi,
            rhs: one_r2,
        });
        self.terminate(Terminator::Jump { target: rev_cond });

        self.cur_bb = some_bb;
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: eid,
            tag: OPTION_TAG_SOME,
            payloads: vec![u],
        });
        self.terminate(Terminator::Jump { target: done_bb });

        self.cur_bb = done_bb;
        Some(res)
    }

    fn lower_vec_permutations(&mut self, xs: LocalId, elem_ty: IrType) -> Option<LocalId> {
        let n = self.new_local(IrType::I64);
        self.emit(IrInst::VecLen { dst: n, vec: xs });
        let out = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecNew {
            dst: out,
            elem_ty: IrType::VecPtr,
        });

        // Build index permutation `perm = [0, 1, ..., n - 1]`.
        let perm = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecWithCapacity {
            dst: perm,
            elem_ty: IrType::I64,
            cap: n,
        });
        let pi = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: pi, val: 0 });
        let init_cond = self.new_block();
        let init_body = self.new_block();
        let outer_loop = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Jump { target: init_cond });

        self.cur_bb = init_cond;
        let init_more = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: init_more,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: pi,
            rhs: n,
        });
        self.terminate(Terminator::Branch {
            cond: init_more,
            then_bb: init_body,
            else_bb: outer_loop,
        });
        self.cur_bb = init_body;
        self.emit(IrInst::VecPush {
            dst: perm,
            vec: perm,
            val: pi,
            elem_ty: IrType::I64,
        });
        let one_init = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_init,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: pi,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: pi,
            rhs: one_init,
        });
        self.terminate(Terminator::Jump { target: init_cond });

        // Outer loop: materialize current permutation row, push to `out`, then advance `perm`.
        self.cur_bb = outer_loop;
        let row = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecWithCapacity {
            dst: row,
            elem_ty,
            cap: n,
        });
        let m = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: m, val: 0 });
        let mat_cond = self.new_block();
        let mat_body = self.new_block();
        let mat_done = self.new_block();
        self.terminate(Terminator::Jump { target: mat_cond });

        self.cur_bb = mat_cond;
        let mat_more = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: mat_more,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: m,
            rhs: n,
        });
        self.terminate(Terminator::Branch {
            cond: mat_more,
            then_bb: mat_body,
            else_bb: mat_done,
        });
        self.cur_bb = mat_body;
        let src_idx = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: src_idx,
            vec: perm,
            index: m,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        if elem_ty != IrType::Unit {
            let el = self.new_local(elem_ty);
            self.emit(IrInst::VecGetRaw {
                dst: el,
                vec: xs,
                index: src_idx,
                index_ty: IrType::I64,
                elem_ty,
            });
            self.emit(IrInst::VecPush {
                dst: row,
                vec: row,
                val: el,
                elem_ty,
            });
        }
        let one_m = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_m, val: 1 });
        self.emit(IrInst::BinOp {
            dst: m,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: m,
            rhs: one_m,
        });
        self.terminate(Terminator::Jump { target: mat_cond });

        self.cur_bb = mat_done;
        self.emit(IrInst::VecPush {
            dst: out,
            vec: out,
            val: row,
            elem_ty: IrType::VecPtr,
        });

        // Advance `perm` lexicographically: find rightmost i where perm[i] < perm[i+1].
        let one_n = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_n, val: 1 });
        let no_adv = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: no_adv,
            op: IrBinOp::Le,
            operand_ty: IrType::I64,
            lhs: n,
            rhs: one_n,
        });
        let exit_short_bb = self.new_block();
        let adv_init_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: no_adv,
            then_bb: exit_short_bb,
            else_bb: adv_init_bb,
        });
        self.cur_bb = exit_short_bb;
        self.terminate(Terminator::Jump { target: done_bb });

        self.cur_bb = adv_init_bb;
        let two = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: two, val: 2 });
        let i = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: i,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: n,
            rhs: two,
        });
        let fi_cond = self.new_block();
        let fi_body = self.new_block();
        let fi_dec = self.new_block();
        let exit_desc_bb = self.new_block();
        let fj_init = self.new_block();
        self.terminate(Terminator::Jump { target: fi_cond });

        self.cur_bb = fi_cond;
        let zero_i = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: zero_i,
            val: 0,
        });
        let i_ok = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: i_ok,
            op: IrBinOp::Ge,
            operand_ty: IrType::I64,
            lhs: i,
            rhs: zero_i,
        });
        self.terminate(Terminator::Branch {
            cond: i_ok,
            then_bb: fi_body,
            else_bb: exit_desc_bb,
        });
        self.cur_bb = exit_desc_bb;
        self.terminate(Terminator::Jump { target: done_bb });

        self.cur_bb = fi_body;
        let one_ip = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_ip,
            val: 1,
        });
        let ip1 = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: ip1,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: i,
            rhs: one_ip,
        });
        let pi_v = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: pi_v,
            vec: perm,
            index: i,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        let pip1_v = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: pip1_v,
            vec: perm,
            index: ip1,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        let asc = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: asc,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: pi_v,
            rhs: pip1_v,
        });
        self.terminate(Terminator::Branch {
            cond: asc,
            then_bb: fj_init,
            else_bb: fi_dec,
        });
        self.cur_bb = fi_dec;
        let one_id = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_id,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: i,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: i,
            rhs: one_id,
        });
        self.terminate(Terminator::Jump { target: fi_cond });

        self.cur_bb = fj_init;
        let one_j = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_j, val: 1 });
        let j = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: j,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: n,
            rhs: one_j,
        });
        let fj_cond = self.new_block();
        let fj_dec = self.new_block();
        let do_adv = self.new_block();
        self.terminate(Terminator::Jump { target: fj_cond });

        self.cur_bb = fj_cond;
        let pj_v = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: pj_v,
            vec: perm,
            index: j,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        let gt = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: gt,
            op: IrBinOp::Gt,
            operand_ty: IrType::I64,
            lhs: pj_v,
            rhs: pi_v,
        });
        self.terminate(Terminator::Branch {
            cond: gt,
            then_bb: do_adv,
            else_bb: fj_dec,
        });
        self.cur_bb = fj_dec;
        let one_jd = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_jd,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: j,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: j,
            rhs: one_jd,
        });
        self.terminate(Terminator::Jump { target: fj_cond });

        self.cur_bb = do_adv;
        self.emit(IrInst::VecSwap {
            dst: perm,
            vec: perm,
            i,
            j,
            elem_ty: IrType::I64,
        });
        let one_lo = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_lo,
            val: 1,
        });
        let lo = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: lo,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: i,
            rhs: one_lo,
        });
        let one_hi = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_hi,
            val: 1,
        });
        let hi = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: hi,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: n,
            rhs: one_hi,
        });
        let rev_cond = self.new_block();
        let rev_body = self.new_block();
        self.terminate(Terminator::Jump { target: rev_cond });

        self.cur_bb = rev_cond;
        let rev_more = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: rev_more,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: lo,
            rhs: hi,
        });
        self.terminate(Terminator::Branch {
            cond: rev_more,
            then_bb: rev_body,
            else_bb: outer_loop,
        });
        self.cur_bb = rev_body;
        self.emit(IrInst::VecSwap {
            dst: perm,
            vec: perm,
            i: lo,
            j: hi,
            elem_ty: IrType::I64,
        });
        let one_r1 = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_r1,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: lo,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: lo,
            rhs: one_r1,
        });
        let one_r2 = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_r2,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: hi,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: hi,
            rhs: one_r2,
        });
        self.terminate(Terminator::Jump { target: rev_cond });

        self.cur_bb = done_bb;
        Some(out)
    }

    fn lower_vec_combinations(
        &mut self,
        xs: LocalId,
        k: LocalId,
        elem_ty: IrType,
    ) -> Option<LocalId> {
        let n = self.new_local(IrType::I64);
        self.emit(IrInst::VecLen { dst: n, vec: xs });
        let out = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecNew {
            dst: out,
            elem_ty: IrType::VecPtr,
        });

        let k_gt_n = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: k_gt_n,
            op: IrBinOp::Gt,
            operand_ty: IrType::I64,
            lhs: k,
            rhs: n,
        });
        let empty_bb = self.new_block();
        let check_zero_bb = self.new_block();
        let done_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: k_gt_n,
            then_bb: empty_bb,
            else_bb: check_zero_bb,
        });
        self.cur_bb = empty_bb;
        self.terminate(Terminator::Jump { target: done_bb });

        self.cur_bb = check_zero_bb;
        let zero_k = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: zero_k,
            val: 0,
        });
        let k_is_zero = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: k_is_zero,
            op: IrBinOp::Le,
            operand_ty: IrType::I64,
            lhs: k,
            rhs: zero_k,
        });
        let zero_bb = self.new_block();
        let work_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: k_is_zero,
            then_bb: zero_bb,
            else_bb: work_bb,
        });

        self.cur_bb = zero_bb;
        let empty_row = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecNew {
            dst: empty_row,
            elem_ty,
        });
        self.emit(IrInst::VecPush {
            dst: out,
            vec: out,
            val: empty_row,
            elem_ty: IrType::VecPtr,
        });
        self.terminate(Terminator::Jump { target: done_bb });

        // Initialize `idx = [0, 1, ..., k - 1]`.
        self.cur_bb = work_bb;
        let idx = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecWithCapacity {
            dst: idx,
            elem_ty: IrType::I64,
            cap: k,
        });
        let ii = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: ii, val: 0 });
        let init_cond = self.new_block();
        let init_body = self.new_block();
        let outer_loop = self.new_block();
        self.terminate(Terminator::Jump { target: init_cond });

        self.cur_bb = init_cond;
        let init_more = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: init_more,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: ii,
            rhs: k,
        });
        self.terminate(Terminator::Branch {
            cond: init_more,
            then_bb: init_body,
            else_bb: outer_loop,
        });
        self.cur_bb = init_body;
        self.emit(IrInst::VecPush {
            dst: idx,
            vec: idx,
            val: ii,
            elem_ty: IrType::I64,
        });
        let one_ii = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_ii,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: ii,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: ii,
            rhs: one_ii,
        });
        self.terminate(Terminator::Jump { target: init_cond });

        // Outer loop: materialize current combination row, push to `out`, then advance `idx`.
        self.cur_bb = outer_loop;
        let row = self.new_local(IrType::VecPtr);
        self.emit(IrInst::VecWithCapacity {
            dst: row,
            elem_ty,
            cap: k,
        });
        let m = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: m, val: 0 });
        let mat_cond = self.new_block();
        let mat_body = self.new_block();
        let mat_done = self.new_block();
        self.terminate(Terminator::Jump { target: mat_cond });

        self.cur_bb = mat_cond;
        let mat_more = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: mat_more,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: m,
            rhs: k,
        });
        self.terminate(Terminator::Branch {
            cond: mat_more,
            then_bb: mat_body,
            else_bb: mat_done,
        });
        self.cur_bb = mat_body;
        let src_pos = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: src_pos,
            vec: idx,
            index: m,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        if elem_ty != IrType::Unit {
            let el = self.new_local(elem_ty);
            self.emit(IrInst::VecGetRaw {
                dst: el,
                vec: xs,
                index: src_pos,
                index_ty: IrType::I64,
                elem_ty,
            });
            self.emit(IrInst::VecPush {
                dst: row,
                vec: row,
                val: el,
                elem_ty,
            });
        }
        let one_m = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_m, val: 1 });
        self.emit(IrInst::BinOp {
            dst: m,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: m,
            rhs: one_m,
        });
        self.terminate(Terminator::Jump { target: mat_cond });

        self.cur_bb = mat_done;
        self.emit(IrInst::VecPush {
            dst: out,
            vec: out,
            val: row,
            elem_ty: IrType::VecPtr,
        });

        // Find rightmost i in [0..k-1] with idx[i] < n - k + i.
        let one_i = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_i, val: 1 });
        let i = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: i,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: k,
            rhs: one_i,
        });
        let n_minus_k = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: n_minus_k,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: n,
            rhs: k,
        });
        let fi_cond = self.new_block();
        let fi_body = self.new_block();
        let fi_dec = self.new_block();
        let loop_done_bb = self.new_block();
        let bump_bb = self.new_block();
        self.terminate(Terminator::Jump { target: fi_cond });

        self.cur_bb = fi_cond;
        let zero_i = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: zero_i,
            val: 0,
        });
        let i_ok = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: i_ok,
            op: IrBinOp::Ge,
            operand_ty: IrType::I64,
            lhs: i,
            rhs: zero_i,
        });
        self.terminate(Terminator::Branch {
            cond: i_ok,
            then_bb: fi_body,
            else_bb: loop_done_bb,
        });
        self.cur_bb = loop_done_bb;
        self.terminate(Terminator::Jump { target: done_bb });

        self.cur_bb = fi_body;
        let cur_idx = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: cur_idx,
            vec: idx,
            index: i,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        let limit_i = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: limit_i,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: n_minus_k,
            rhs: i,
        });
        let can_inc = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: can_inc,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: cur_idx,
            rhs: limit_i,
        });
        self.terminate(Terminator::Branch {
            cond: can_inc,
            then_bb: bump_bb,
            else_bb: fi_dec,
        });
        self.cur_bb = fi_dec;
        let one_d = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_d, val: 1 });
        self.emit(IrInst::BinOp {
            dst: i,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: i,
            rhs: one_d,
        });
        self.terminate(Terminator::Jump { target: fi_cond });

        self.cur_bb = bump_bb;
        let one_b = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_b, val: 1 });
        let next_v = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: next_v,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: cur_idx,
            rhs: one_b,
        });
        self.emit(IrInst::VecSet {
            dst: idx,
            vec: idx,
            index: i,
            index_ty: IrType::I64,
            val: next_v,
            elem_ty: IrType::I64,
        });
        let one_j = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_j, val: 1 });
        let j = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: j,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: i,
            rhs: one_j,
        });
        let fill_cond = self.new_block();
        let fill_body = self.new_block();
        self.terminate(Terminator::Jump { target: fill_cond });

        self.cur_bb = fill_cond;
        let fill_more = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: fill_more,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: j,
            rhs: k,
        });
        self.terminate(Terminator::Branch {
            cond: fill_more,
            then_bb: fill_body,
            else_bb: outer_loop,
        });
        self.cur_bb = fill_body;
        let one_p = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one_p, val: 1 });
        let jm1 = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: jm1,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: j,
            rhs: one_p,
        });
        let prev_val = self.new_local(IrType::I64);
        self.emit(IrInst::VecGetRaw {
            dst: prev_val,
            vec: idx,
            index: jm1,
            index_ty: IrType::I64,
            elem_ty: IrType::I64,
        });
        let one_nv = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_nv,
            val: 1,
        });
        let nv = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: nv,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: prev_val,
            rhs: one_nv,
        });
        self.emit(IrInst::VecSet {
            dst: idx,
            vec: idx,
            index: j,
            index_ty: IrType::I64,
            val: nv,
            elem_ty: IrType::I64,
        });
        let one_jn = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: one_jn,
            val: 1,
        });
        self.emit(IrInst::BinOp {
            dst: j,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: j,
            rhs: one_jn,
        });
        self.terminate(Terminator::Jump { target: fill_cond });

        self.cur_bb = done_bb;
        Some(out)
    }

    /// Single-Pass Pipeline Loop Fusion for all collection transformers (`map`, `filter`, `filter_map`,
    /// `flat_map`, `flatten`, `step_by`, `chain`, `zip`, `zip_with_index`, `windows`, `chunks`,
    /// `collect`, `scan`, `take`, `take_while`, `drop`, `drop_while` / `skip_while`, `rev`)
    /// and terminal consumers (`fold`, `foldb`, `collect`, `each`, `eachb`, `scan`, `scanb`,
    /// `sum`, `product`, `max`, `min`, `count`, `find`, `find_map`, `position`, `nth`, `any`, `all`)
    /// plus bounded `converge` and `event_loop`.
    fn lower_traversal(
        &mut self,
        expr: &TypedExpr,
        trav: &TypedTraversal,
        res_ty: &Ty,
        ir_ty: IrType,
    ) -> Option<LocalId> {
        if let TypedTraversal::Converge {
            init,
            max_steps,
            body,
        } = trav
        {
            return self.lower_converge(init, max_steps, body, ir_ty);
        }
        if let TypedTraversal::EventLoop { init, body } = trav {
            return self.lower_event_loop(init, body, ir_ty);
        }
        if let TypedTraversal::StringBytes { source } = trav {
            let s = self.lower_expr(source).expect("String.bytes source");
            let dst = self.new_local(ir_ty);
            self.emit(IrInst::U8VecFromString { dst, s });
            return Some(dst);
        }
        if matches!(trav, TypedTraversal::StringChars { .. }) {
            return self.emit_fused_loop(
                expr,
                &[],
                FusedSink::ToVec {
                    elem_ir_ty: IrType::I32,
                },
                ir_ty,
                false,
            );
        }
        if matches!(
            trav,
            TypedTraversal::Windows { .. } | TypedTraversal::Chunks { .. }
        ) {
            return self.emit_fused_loop(
                expr,
                &[],
                FusedSink::ToVec {
                    elem_ir_ty: IrType::SlicePtr,
                },
                ir_ty,
                false,
            );
        }
        if matches!(
            trav,
            TypedTraversal::Chain { .. }
                | TypedTraversal::Zip { .. }
                | TypedTraversal::Cartesian { .. }
                | TypedTraversal::GridCoords { .. }
                | TypedTraversal::GridEntries { .. }
        ) {
            let elem_ir_ty = match res_ty {
                Ty::Vec(t) | Ty::RangeFrom(t) => self.module.lower_ty(t),
                _ => IrType::I64,
            };
            return self.emit_fused_loop(expr, &[], FusedSink::ToVec { elem_ir_ty }, ir_ty, false);
        }

        if let TypedTraversal::Rev { source } = trav {
            let elem_ir_ty = match res_ty {
                Ty::Vec(t) => self.module.lower_ty(t),
                _ => IrType::I64,
            };
            // Standalone `rev(vec)` (or `xs.filter(p).rev()`) where the source is a `Vec[T]`
            // lowers to FBIP `VecReverse`: reverses in-place when `rc == 1` (0 extra allocs), CoW when `rc > 1`.
            if matches!(source.ty, Ty::Vec(_))
                && !matches!(
                    &source.kind,
                    TypedExprKind::Traversal(
                        TypedTraversal::Rev { .. }
                            | TypedTraversal::CollectIdentity { .. }
                            | TypedTraversal::StringBytes { .. }
                            | TypedTraversal::Windows { .. }
                            | TypedTraversal::Chunks { .. }
                    )
                )
            {
                let vec_local = self.lower_expr(source).expect("rev vec");
                let dst = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecReverse {
                    dst,
                    vec: vec_local,
                    elem_ty: elem_ir_ty,
                });
                return Some(dst);
            }
        }

        let mut stages: Vec<FusedStage<'_>> = Vec::new();
        let mut initial_reversed = false;
        let (root_source, sink) = match trav {
            TypedTraversal::Rev { source } => {
                initial_reversed = true;
                let elem_ir_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::Collect { source, body } => {
                let out_ty = match res_ty {
                    Ty::Vec(t) => (**t).clone(),
                    _ => body.body.ty.clone(),
                };
                stages.push(FusedStage::Collect {
                    param: &body.params[0].0,
                    body: &body.body,
                });
                let elem_ir_ty = self.module.lower_ty(&out_ty);
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::CollectIdentity { source } => {
                let elem_ir_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::Map { source, body } => {
                let out_ty = match res_ty {
                    Ty::Vec(t) => (**t).clone(),
                    _ => body.body.ty.clone(),
                };
                stages.push(FusedStage::Map {
                    param: &body.params[0].0,
                    body: &body.body,
                });
                let elem_ir_ty = self.module.lower_ty(&out_ty);
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::Filter { source, pred } => {
                stages.push(FusedStage::Filter {
                    param: &pred.params[0].0,
                    pred: &pred.body,
                });
                let elem_ir_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::FilterMap { source, body } => {
                stages.push(FusedStage::FilterMap {
                    param: &body.params[0].0,
                    body: &body.body,
                    opt_ty: body.body.ty.clone(),
                });
                let elem_ir_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::FlatMap { source, body } => {
                stages.push(FusedStage::FlatMap {
                    param: &body.params[0].0,
                    body: &body.body,
                });
                let elem_ir_ty = match res_ty {
                    Ty::Vec(t) | Ty::RangeFrom(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::Flatten { source } => {
                let inner_ty = source_elem_ty_ref(&source.ty);
                stages.push(FusedStage::Flatten { inner_ty });
                let elem_ir_ty = match res_ty {
                    Ty::Vec(t) | Ty::RangeFrom(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::StepBy { source, step } => {
                stages.push(FusedStage::StepBy {
                    step,
                    span: expr.span,
                });
                let elem_ir_ty = match res_ty {
                    Ty::Vec(t) | Ty::RangeFrom(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::ZipWithIndex { source } => {
                let elem_ir_ty = match res_ty {
                    Ty::Vec(pair) | Ty::RangeFrom(pair) => self.module.lower_ty(pair),
                    _ => IrType::I64,
                };
                let (pair_sid, inner_ty) = match res_ty {
                    Ty::Vec(inner) | Ty::RangeFrom(inner) => match inner.as_ref() {
                        Ty::Tuple(ts) if ts.len() == 2 => {
                            let et = self.module.lower_ty(&ts[0]);
                            let sid = self.module.intern_tuple_struct(&[et, IrType::Usize]);
                            (sid, et)
                        }
                        _ => unreachable!("zip_with_index returns Vec[(T, usize)]"),
                    },
                    _ => unreachable!("zip_with_index returns Vec[(T, usize)]"),
                };
                stages.push(FusedStage::ZipWithIndex {
                    pair_sid,
                    elem_ty: inner_ty,
                });
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::Scan { source, init, body } => {
                let out_ty = match res_ty {
                    Ty::Vec(t) => (**t).clone(),
                    _ => init.ty.clone(),
                };
                stages.push(FusedStage::Scan {
                    init,
                    acc_param: &body.params[0].0,
                    elem_param: &body.params[1].0,
                    body: &body.body,
                });
                let elem_ir_ty = self.module.lower_ty(&out_ty);
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::Scanb { source, init, body } => {
                let elem_ir_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => self.module.lower_ty(&init.ty),
                };
                (
                    source.as_ref(),
                    FusedSink::Scanb {
                        init,
                        acc_param: &body.params[0].0,
                        elem_param: &body.params[1].0,
                        body: &body.body,
                        elem_ir_ty,
                    },
                )
            }
            TypedTraversal::TakeWhile { source, pred } => {
                stages.push(FusedStage::TakeWhile {
                    param: &pred.params[0].0,
                    pred: &pred.body,
                });
                let elem_ir_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::SkipWhile { source, pred } => {
                stages.push(FusedStage::SkipWhile {
                    param: &pred.params[0].0,
                    pred: &pred.body,
                });
                let elem_ir_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::Take { source, count } => {
                stages.push(FusedStage::Take { count });
                let elem_ir_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::Drop { source, count } => {
                stages.push(FusedStage::Drop { count });
                let elem_ir_ty = match res_ty {
                    Ty::Vec(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                (source.as_ref(), FusedSink::ToVec { elem_ir_ty })
            }
            TypedTraversal::Fold { source, init, body } => (
                source.as_ref(),
                FusedSink::Fold {
                    init,
                    acc_param: &body.params[0].0,
                    elem_param: &body.params[1].0,
                    body: &body.body,
                },
            ),
            TypedTraversal::Sum { source } => {
                (source.as_ref(), FusedSink::Sum { elem_ir_ty: ir_ty })
            }
            TypedTraversal::Product { source } => {
                (source.as_ref(), FusedSink::Product { elem_ir_ty: ir_ty })
            }
            TypedTraversal::Max { source, cmp } => {
                let elem_ir_ty = match res_ty {
                    Ty::Option(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                (
                    source.as_ref(),
                    FusedSink::Max {
                        best_param: &cmp.params[0].0,
                        cur_param: &cmp.params[1].0,
                        cmp_body: &cmp.body,
                        elem_ir_ty,
                        opt_ty: res_ty,
                    },
                )
            }
            TypedTraversal::Min { source, cmp } => {
                let elem_ir_ty = match res_ty {
                    Ty::Option(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                (
                    source.as_ref(),
                    FusedSink::Min {
                        best_param: &cmp.params[0].0,
                        cur_param: &cmp.params[1].0,
                        cmp_body: &cmp.body,
                        elem_ir_ty,
                        opt_ty: res_ty,
                    },
                )
            }
            TypedTraversal::Count { source } => (source.as_ref(), FusedSink::Count),
            TypedTraversal::Each { source, body } => (
                source.as_ref(),
                FusedSink::Each {
                    elem_param: &body.params[0].0,
                    body: &body.body,
                },
            ),
            TypedTraversal::Eachb { source, body } => (
                source.as_ref(),
                FusedSink::Eachb {
                    elem_param: &body.params[0].0,
                    body: &body.body,
                },
            ),
            TypedTraversal::Foldb { source, init, body } => (
                source.as_ref(),
                FusedSink::Foldb {
                    init,
                    acc_param: &body.params[0].0,
                    elem_param: &body.params[1].0,
                    body: &body.body,
                },
            ),
            TypedTraversal::Find { source, pred } => (
                source.as_ref(),
                FusedSink::Find {
                    elem_param: &pred.params[0].0,
                    pred: &pred.body,
                    opt_ty: res_ty,
                },
            ),
            TypedTraversal::FindMap { source, body } => (
                source.as_ref(),
                FusedSink::FindMap {
                    elem_param: &body.params[0].0,
                    body: &body.body,
                    opt_ty: res_ty,
                },
            ),
            TypedTraversal::Position { source, pred } => (
                source.as_ref(),
                FusedSink::Position {
                    elem_param: &pred.params[0].0,
                    pred: &pred.body,
                    opt_ty: res_ty,
                },
            ),
            TypedTraversal::Nth { source, index } => (
                source.as_ref(),
                FusedSink::Nth {
                    index,
                    opt_ty: res_ty,
                },
            ),
            TypedTraversal::Any { source, pred } => (
                source.as_ref(),
                FusedSink::Any {
                    elem_param: &pred.params[0].0,
                    pred: &pred.body,
                },
            ),
            TypedTraversal::All { source, pred } => (
                source.as_ref(),
                FusedSink::All {
                    elem_param: &pred.params[0].0,
                    pred: &pred.body,
                },
            ),
            TypedTraversal::Unfold { .. } => {
                unreachable!("unfold must be lowered via recipe consumer")
            }
            TypedTraversal::Converge { .. }
            | TypedTraversal::EventLoop { .. }
            | TypedTraversal::StringBytes { .. }
            | TypedTraversal::StringChars { .. }
            | TypedTraversal::Windows { .. }
            | TypedTraversal::Chunks { .. }
            | TypedTraversal::Chain { .. }
            | TypedTraversal::Zip { .. }
            | TypedTraversal::Cartesian { .. }
            | TypedTraversal::GridCoords { .. }
            | TypedTraversal::GridEntries { .. } => unreachable!(),
        };

        // Unwrap upstream fusible traversal stages into a single-pass pipeline (ZERO intermediate Vecs!).
        let (cur_src, mut upstream_stages, reversed) =
            self.unwrap_stream_stages(root_source, initial_reversed);
        stages.reverse();
        upstream_stages.extend(stages);

        // Route pipelines rooted at a bound recipe, `unfold`, `scan`, or `scanb` through `emit_recipe_consumer`
        // (enforcing eager-vs-delayed evaluation order, take-before-step, and zero-boxing StepExit for scanb).
        let is_recipe_root = match &cur_src.kind {
            TypedExprKind::Var(name) => self.bound_recipes.contains_key(name),
            TypedExprKind::Traversal(
                TypedTraversal::Unfold { .. }
                | TypedTraversal::Scan { .. }
                | TypedTraversal::Scanb { .. },
            ) => true,
            _ => false,
        } || matches!(cur_src.ty, Ty::FusedRecipe(_))
            || upstream_stages
                .iter()
                .any(|s| matches!(s, FusedStage::Scan { .. }));
        if is_recipe_root
            && !reversed
            && !matches!(
                &cur_src.kind,
                TypedExprKind::Traversal(
                    TypedTraversal::Chain { .. }
                        | TypedTraversal::Zip { .. }
                        | TypedTraversal::Cartesian { .. }
                        | TypedTraversal::GridCoords { .. }
                        | TypedTraversal::GridEntries { .. }
                )
            )
            && !upstream_stages.iter().any(|s| {
                matches!(
                    s,
                    FusedStage::FlatMap { .. }
                        | FusedStage::Flatten { .. }
                        | FusedStage::Collect { .. }
                )
            })
        {
            return self.emit_recipe_consumer(cur_src, &upstream_stages, sink, ir_ty);
        }

        self.emit_fused_loop(cur_src, &upstream_stages, sink, ir_ty, reversed)
    }

    fn unwrap_stream_stages<'a>(
        &mut self,
        start_src: &'a TypedExpr,
        initial_reversed: bool,
    ) -> (&'a TypedExpr, Vec<FusedStage<'a>>, bool) {
        let mut stages: Vec<FusedStage<'a>> = Vec::new();
        let mut cur_src = start_src;
        let mut reversed = initial_reversed;
        loop {
            if reversed {
                match &cur_src.kind {
                    TypedExprKind::Traversal(TypedTraversal::Rev { source }) => {
                        reversed = false;
                        cur_src = source.as_ref();
                        continue;
                    }
                    TypedExprKind::Traversal(TypedTraversal::CollectIdentity { source }) => {
                        cur_src = source.as_ref();
                        continue;
                    }
                    _ => break,
                }
            }
            match &cur_src.kind {
                TypedExprKind::Traversal(TypedTraversal::Rev { source }) => {
                    reversed = true;
                    cur_src = source.as_ref();
                    if matches!(&cur_src.kind, TypedExprKind::Traversal(_))
                        && !matches!(
                            &cur_src.kind,
                            TypedExprKind::Traversal(
                                TypedTraversal::Rev { .. }
                                    | TypedTraversal::CollectIdentity { .. }
                                    | TypedTraversal::StringBytes { .. }
                                    | TypedTraversal::Windows { .. }
                                    | TypedTraversal::Chunks { .. }
                            )
                        )
                    {
                        break;
                    }
                }
                TypedExprKind::Traversal(TypedTraversal::Collect { source, body }) => {
                    stages.push(FusedStage::Collect {
                        param: &body.params[0].0,
                        body: &body.body,
                    });
                    cur_src = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::CollectIdentity { source }) => {
                    cur_src = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::Map { source, body }) => {
                    stages.push(FusedStage::Map {
                        param: &body.params[0].0,
                        body: &body.body,
                    });
                    cur_src = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::Filter { source, pred }) => {
                    stages.push(FusedStage::Filter {
                        param: &pred.params[0].0,
                        pred: &pred.body,
                    });
                    cur_src = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::FilterMap { source, body }) => {
                    stages.push(FusedStage::FilterMap {
                        param: &body.params[0].0,
                        body: &body.body,
                        opt_ty: body.body.ty.clone(),
                    });
                    cur_src = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::FlatMap { source, body }) => {
                    stages.push(FusedStage::FlatMap {
                        param: &body.params[0].0,
                        body: &body.body,
                    });
                    cur_src = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::Flatten { source }) => {
                    let inner_ty = source_elem_ty_ref(&source.ty);
                    stages.push(FusedStage::Flatten { inner_ty });
                    cur_src = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::StepBy { source, step }) => {
                    stages.push(FusedStage::StepBy {
                        step,
                        span: cur_src.span,
                    });
                    cur_src = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::ZipWithIndex { source }) => {
                    let (pair_sid, inner_ty) = match &cur_src.ty {
                        Ty::Vec(inner) | Ty::RangeFrom(inner) => match inner.as_ref() {
                            Ty::Tuple(ts) if ts.len() == 2 => {
                                let et = self.module.lower_ty(&ts[0]);
                                let sid = self.module.intern_tuple_struct(&[et, IrType::Usize]);
                                (sid, et)
                            }
                            _ => unreachable!("zip_with_index returns Vec[(T, usize)]"),
                        },
                        _ => unreachable!("zip_with_index returns Vec[(T, usize)]"),
                    };
                    stages.push(FusedStage::ZipWithIndex {
                        pair_sid,
                        elem_ty: inner_ty,
                    });
                    cur_src = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::Scan { source, init, body }) => {
                    stages.push(FusedStage::Scan {
                        init,
                        acc_param: &body.params[0].0,
                        elem_param: &body.params[1].0,
                        body: &body.body,
                    });
                    cur_src = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::TakeWhile { source, pred }) => {
                    stages.push(FusedStage::TakeWhile {
                        param: &pred.params[0].0,
                        pred: &pred.body,
                    });
                    cur_src = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::SkipWhile { source, pred }) => {
                    stages.push(FusedStage::SkipWhile {
                        param: &pred.params[0].0,
                        pred: &pred.body,
                    });
                    cur_src = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::Take { source, count }) => {
                    stages.push(FusedStage::Take { count });
                    cur_src = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::Drop { source, count }) => {
                    stages.push(FusedStage::Drop { count });
                    cur_src = source.as_ref();
                }
                _ => break,
            }
        }
        stages.reverse();
        (cur_src, stages, reversed)
    }

    fn emit_step_by_nonzero_check(
        &mut self,
        step: &TypedExpr,
        msg: &str,
        span: Option<Span>,
    ) -> LocalId {
        let step_ty = self.module.lower_ty(&step.ty);
        let raw_step = self.lower_expr(step).expect("step_by step");
        let step_u = if step_ty == IrType::Usize {
            raw_step
        } else {
            let out = self.new_local(IrType::Usize);
            self.emit(IrInst::IntCast {
                dst: out,
                src: raw_step,
                from_ty: step_ty,
                to_ty: IrType::Usize,
            });
            out
        };
        let zero = self.new_local(IrType::Usize);
        self.emit(IrInst::ConstUsize { dst: zero, val: 0 });
        let bad = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: bad,
            op: IrBinOp::Eq,
            operand_ty: IrType::Usize,
            lhs: step_u,
            rhs: zero,
        });
        let trap_bb = self.new_block();
        let ok_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: bad,
            then_bb: trap_bb,
            else_bb: ok_bb,
        });
        self.cur_bb = trap_bb;
        if let Some(sp) = span {
            let loc = self.module.intern_span(sp).or(self.cur_loc);
            self.terminate(Terminator::Trap {
                reason: Some(msg.to_string()),
                loc,
            });
        } else {
            self.terminate_trap(msg);
        }
        self.cur_bb = ok_bb;
        step_u
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_range_step_latch(
        &mut self,
        idx_local: LocalId,
        idx_ty: IrType,
        bound_local: LocalId,
        step_local: LocalId,
        inclusive: bool,
        dyn_range_inc: Option<LocalId>,
        body_bb: BlockId,
        normal_end_bb: BlockId,
    ) {
        // Precondition: entered from `next_bb` after yielding `idx_local`, so `idx_local <= bound_local`.
        let idx64 = self.emit_as_i64(idx_local, idx_ty);
        let bound64 = self.emit_as_i64(bound_local, idx_ty);
        let rem_i64 = self.new_local(IrType::I64);
        // Wrapping signed `I64` sub gives exact unsigned displacement `bound - idx` in `[0, u64::MAX]`.
        self.emit(IrInst::BinOp {
            dst: rem_i64,
            op: IrBinOp::Sub,
            operand_ty: IrType::I64,
            lhs: bound64,
            rhs: idx64,
        });
        let rem_u = self.new_local(IrType::Usize);
        self.emit(IrInst::IntCast {
            dst: rem_u,
            src: rem_i64,
            from_ty: IrType::I64,
            to_ty: IrType::Usize,
        });

        let advance_bb = self.new_block();
        if let Some(inc_flag) = dyn_range_inc {
            let dyn_inc_bb = self.new_block();
            let dyn_exc_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: inc_flag,
                then_bb: dyn_inc_bb,
                else_bb: dyn_exc_bb,
            });
            self.cur_bb = dyn_inc_bb;
            let done_inc = self.new_local(IrType::Bool);
            self.emit(IrInst::BinOp {
                dst: done_inc,
                op: IrBinOp::Ult,
                operand_ty: IrType::Usize,
                lhs: rem_u,
                rhs: step_local,
            });
            self.terminate(Terminator::Branch {
                cond: done_inc,
                then_bb: normal_end_bb,
                else_bb: advance_bb,
            });
            self.cur_bb = dyn_exc_bb;
            let done_exc = self.new_local(IrType::Bool);
            self.emit(IrInst::BinOp {
                dst: done_exc,
                op: IrBinOp::Ule,
                operand_ty: IrType::Usize,
                lhs: rem_u,
                rhs: step_local,
            });
            self.terminate(Terminator::Branch {
                cond: done_exc,
                then_bb: normal_end_bb,
                else_bb: advance_bb,
            });
        } else {
            let done = self.new_local(IrType::Bool);
            self.emit(IrInst::BinOp {
                dst: done,
                op: if inclusive {
                    IrBinOp::Ult
                } else {
                    IrBinOp::Ule
                },
                operand_ty: IrType::Usize,
                lhs: rem_u,
                rhs: step_local,
            });
            self.terminate(Terminator::Branch {
                cond: done,
                then_bb: normal_end_bb,
                else_bb: advance_bb,
            });
        }

        self.cur_bb = advance_bb;
        // Guaranteed `idx + step <= bound` (no overflow / wrap for any valid Gobln int type).
        // Use wrapping `I64` `Add` (and `IntCast` back to `idx_ty`) so unsigned `U64`/`Usize`
        // loops do not emit a redundant overflow trap branch in LLVM or Wasm.
        let step_i64 = self.new_local(IrType::I64);
        self.emit(IrInst::IntCast {
            dst: step_i64,
            src: step_local,
            from_ty: IrType::Usize,
            to_ty: IrType::I64,
        });
        let next64 = self.new_local(IrType::I64);
        self.emit(IrInst::BinOp {
            dst: next64,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: idx64,
            rhs: step_i64,
        });
        if idx_ty == IrType::I64 {
            self.emit(IrInst::Copy {
                dst: idx_local,
                src: next64,
            });
        } else {
            self.emit(IrInst::IntCast {
                dst: idx_local,
                src: next64,
                from_ty: IrType::I64,
                to_ty: idx_ty,
            });
        }
        self.terminate(Terminator::Jump { target: body_bb });
    }

    fn init_stage_states(&mut self, stages: &[FusedStage<'_>]) -> Vec<StageState> {
        let mut stage_states = Vec::with_capacity(stages.len());
        for st in stages {
            match st {
                FusedStage::Scan { init, .. } => {
                    let init_ty = self.module.lower_ty(&init.ty);
                    let init_v = self.lower_expr(init).expect("scan init");
                    let acc = self.new_local(init_ty);
                    self.emit(IrInst::Copy {
                        dst: acc,
                        src: init_v,
                    });
                    stage_states.push(StageState::ScanAcc(acc));
                }
                FusedStage::SkipWhile { .. } => {
                    let flag = self.new_local(IrType::Bool);
                    self.emit(IrInst::ConstBool {
                        dst: flag,
                        val: true,
                    });
                    stage_states.push(StageState::SkipFlag(flag));
                }
                FusedStage::Take { count } => {
                    let count_ty = self.module.lower_ty(&count.ty);
                    let raw_limit = self.lower_expr(count).expect("take count");
                    let raw_i64 = self.emit_as_i64(raw_limit, count_ty);
                    let limit = self.emit_clamp_non_neg_i64(raw_i64);
                    let cur = self.new_local(IrType::I64);
                    self.emit(IrInst::ConstI64 { dst: cur, val: 0 });
                    stage_states.push(StageState::TakeCounter(cur, limit));
                }
                FusedStage::Drop { count } => {
                    let count_ty = self.module.lower_ty(&count.ty);
                    let raw_drop = self.lower_expr(count).expect("drop count");
                    let raw_i64 = self.emit_as_i64(raw_drop, count_ty);
                    let rem = self.emit_clamp_non_neg_i64(raw_i64);
                    stage_states.push(StageState::DropRem(rem));
                }
                FusedStage::StepBy { step, span } => {
                    let step_u = self.emit_step_by_nonzero_check(
                        step,
                        "step_by step must be non-zero",
                        Some(*span),
                    );
                    let rem = self.new_local(IrType::Usize);
                    self.emit(IrInst::ConstUsize { dst: rem, val: 0 });
                    stage_states.push(StageState::StepBy(step_u, rem));
                }
                FusedStage::ZipWithIndex { .. } => {
                    let idx = self.new_local(IrType::Usize);
                    self.emit(IrInst::ConstUsize { dst: idx, val: 0 });
                    stage_states.push(StageState::EnumIdx(idx));
                }
                _ => stage_states.push(StageState::None),
            }
        }
        stage_states
    }

    fn init_source_loop(
        &mut self,
        source: &TypedExpr,
        allow_stack_view: bool,
    ) -> InitializedSourceLoop {
        match &source.kind {
            TypedExprKind::Range {
                start,
                end,
                inclusive,
            } => {
                let ety = self.module.lower_ty(&start.ty);
                let s = self.lower_expr(start).expect("range start");
                let e = self.lower_expr(end).expect("range end");
                let i = self.new_local(ety);
                self.emit(IrInst::Copy { dst: i, src: s });
                let s64 = self.emit_as_i64(s, ety);
                let e64 = self.emit_as_i64(e, ety);
                let diff = self.new_local(IrType::I64);
                self.emit(IrInst::BinOp {
                    dst: diff,
                    op: IrBinOp::Sub,
                    operand_ty: IrType::I64,
                    lhs: e64,
                    rhs: s64,
                });
                let raw_len = if *inclusive {
                    let one = self.new_local(IrType::I64);
                    self.emit(IrInst::ConstI64 { dst: one, val: 1 });
                    let plus1 = self.new_local(IrType::I64);
                    self.emit(IrInst::BinOp {
                        dst: plus1,
                        op: IrBinOp::Add,
                        operand_ty: IrType::I64,
                        lhs: diff,
                        rhs: one,
                    });
                    plus1
                } else {
                    diff
                };
                let len_clamped = self.emit_clamp_non_neg_i64(raw_len);
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: s,
                    idx_ty: ety,
                    bound_local: e,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::Range {
                        elem_ty: ety,
                        inclusive: *inclusive,
                    },
                    known_src_len: Some(len_clamped),
                }
            }
            TypedExprKind::RangeFrom { start } => {
                let ety = self.module.lower_ty(&start.ty);
                let s = self.lower_expr(start).expect("range_from start");
                let i = self.new_local(ety);
                self.emit(IrInst::Copy { dst: i, src: s });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: s,
                    idx_ty: ety,
                    bound_local: i,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::RangeFrom { elem_ty: ety },
                    known_src_len: None,
                }
            }
            TypedExprKind::ArrayLit { elems, .. } if elems.is_empty() => {
                let zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
                let i = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: i, val: 0 });
                let bound = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: bound, val: 0 });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: zero,
                    idx_ty: IrType::I64,
                    bound_local: bound,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::Range {
                        elem_ty: IrType::I64,
                        inclusive: false,
                    },
                    known_src_len: Some(bound),
                }
            }
            TypedExprKind::Traversal(TypedTraversal::StringBytes { source: str_expr }) => {
                let base = self.lower_expr(str_expr).expect("String.bytes source");
                let start_zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: start_zero,
                    val: 0,
                });
                let i = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: i, val: 0 });
                let bound = self.new_local(IrType::I64);
                self.emit(IrInst::StringLen {
                    dst: bound,
                    s: base,
                });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: start_zero,
                    idx_ty: IrType::I64,
                    bound_local: bound,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::StringBytes { base },
                    known_src_len: Some(bound),
                }
            }
            TypedExprKind::Traversal(TypedTraversal::StringChars { source: str_expr }) => {
                let base = self.lower_expr(str_expr).expect("String.chars source");
                let start_zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: start_zero,
                    val: 0,
                });
                let i = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: i, val: 0 });
                let bound = self.new_local(IrType::I64);
                self.emit(IrInst::StringLen {
                    dst: bound,
                    s: base,
                });
                let step_local = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: step_local,
                    val: 1,
                });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: start_zero,
                    idx_ty: IrType::I64,
                    bound_local: bound,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::StringChars { base, step_local },
                    known_src_len: None,
                }
            }
            TypedExprKind::Traversal(TypedTraversal::Windows {
                source: win_src,
                size: win_size_expr,
            }) => {
                let from_slice = matches!(win_src.ty, Ty::Slice(_));
                let base = self.lower_expr(win_src).expect("windows source");
                let raw_sz = self.lower_expr(win_size_expr).expect("windows size");
                let sz_ty = self.module.lower_ty(&win_size_expr.ty);
                let win_size = self.emit_as_i64(raw_sz, sz_ty);

                // Trap at runtime when `size == 0` (matching Rust `slice::windows(0)` panic semantics).
                let zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
                let bad_sz = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: bad_sz,
                    op: IrBinOp::Le,
                    operand_ty: IrType::I64,
                    lhs: win_size,
                    rhs: zero,
                });
                let trap_bb = self.new_block();
                let ok_sz_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: bad_sz,
                    then_bb: trap_bb,
                    else_bb: ok_sz_bb,
                });
                self.cur_bb = trap_bb;
                let win_loc = self.module.intern_span(source.span).or(self.cur_loc);
                self.terminate(Terminator::Trap {
                    reason: Some("windows size must be non-zero".to_string()),
                    loc: win_loc,
                });
                self.cur_bb = ok_sz_bb;

                // Compute `bound = if src_len < win_size { 0 } else { src_len - win_size + 1 }`.
                let src_len = self.new_local(IrType::I64);
                if from_slice {
                    self.emit(IrInst::SliceLen {
                        dst: src_len,
                        slice: base,
                    });
                } else {
                    self.emit(IrInst::VecLen {
                        dst: src_len,
                        vec: base,
                    });
                }
                let bound = self.new_local(IrType::I64);
                let too_short = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: too_short,
                    op: IrBinOp::Lt,
                    operand_ty: IrType::I64,
                    lhs: src_len,
                    rhs: win_size,
                });
                let short_bb = self.new_block();
                let non_empty_bb = self.new_block();
                let after_bound_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: too_short,
                    then_bb: short_bb,
                    else_bb: non_empty_bb,
                });
                self.cur_bb = short_bb;
                self.emit(IrInst::ConstI64 { dst: bound, val: 0 });
                self.terminate(Terminator::Jump {
                    target: after_bound_bb,
                });
                self.cur_bb = non_empty_bb;
                let diff = self.new_local(IrType::I64);
                self.emit(IrInst::BinOp {
                    dst: diff,
                    op: IrBinOp::Sub,
                    operand_ty: IrType::I64,
                    lhs: src_len,
                    rhs: win_size,
                });
                let one = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: one, val: 1 });
                self.emit(IrInst::BinOp {
                    dst: bound,
                    op: IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: diff,
                    rhs: one,
                });
                self.terminate(Terminator::Jump {
                    target: after_bound_bb,
                });
                self.cur_bb = after_bound_bb;

                let stack_view = if allow_stack_view {
                    let view = self.new_local(IrType::SlicePtr);
                    self.emit(IrInst::SliceViewAlloc { dst: view });
                    Some(view)
                } else {
                    None
                };

                let start_zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: start_zero,
                    val: 0,
                });
                let i = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: i, val: 0 });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: start_zero,
                    idx_ty: IrType::I64,
                    bound_local: bound,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::Windows {
                        base,
                        win_size,
                        from_slice,
                        stack_view,
                    },
                    known_src_len: Some(bound),
                }
            }
            TypedExprKind::Traversal(TypedTraversal::Chunks {
                source: ch_src,
                size: ch_size_expr,
            }) => {
                let from_slice = matches!(ch_src.ty, Ty::Slice(_));
                let base = self.lower_expr(ch_src).expect("chunks source");
                let raw_sz = self.lower_expr(ch_size_expr).expect("chunks size");
                let sz_ty = self.module.lower_ty(&ch_size_expr.ty);
                let chunk_size = self.emit_as_i64(raw_sz, sz_ty);

                // Trap at runtime when `size == 0`.
                let zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
                let bad_sz = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: bad_sz,
                    op: IrBinOp::Le,
                    operand_ty: IrType::I64,
                    lhs: chunk_size,
                    rhs: zero,
                });
                let trap_bb = self.new_block();
                let ok_sz_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: bad_sz,
                    then_bb: trap_bb,
                    else_bb: ok_sz_bb,
                });
                self.cur_bb = trap_bb;
                let ch_loc = self.module.intern_span(source.span).or(self.cur_loc);
                self.terminate(Terminator::Trap {
                    reason: Some("chunks size must be non-zero".to_string()),
                    loc: ch_loc,
                });
                self.cur_bb = ok_sz_bb;

                // Compute `num_chunks = if src_len == 0 { 0 } else { (src_len - 1) / chunk_size + 1 }`.
                let src_len = self.new_local(IrType::I64);
                if from_slice {
                    self.emit(IrInst::SliceLen {
                        dst: src_len,
                        slice: base,
                    });
                } else {
                    self.emit(IrInst::VecLen {
                        dst: src_len,
                        vec: base,
                    });
                }
                let bound = self.new_local(IrType::I64);
                let is_empty = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_empty,
                    op: IrBinOp::Le,
                    operand_ty: IrType::I64,
                    lhs: src_len,
                    rhs: zero,
                });
                let empty_bb = self.new_block();
                let non_empty_bb = self.new_block();
                let after_bound_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_empty,
                    then_bb: empty_bb,
                    else_bb: non_empty_bb,
                });
                self.cur_bb = empty_bb;
                self.emit(IrInst::ConstI64 { dst: bound, val: 0 });
                self.terminate(Terminator::Jump {
                    target: after_bound_bb,
                });
                self.cur_bb = non_empty_bb;
                let one = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: one, val: 1 });
                let len_m1 = self.new_local(IrType::I64);
                self.emit(IrInst::BinOp {
                    dst: len_m1,
                    op: IrBinOp::Sub,
                    operand_ty: IrType::I64,
                    lhs: src_len,
                    rhs: one,
                });
                let q = self.new_local(IrType::I64);
                self.emit(IrInst::BinOp {
                    dst: q,
                    op: IrBinOp::Div,
                    operand_ty: IrType::I64,
                    lhs: len_m1,
                    rhs: chunk_size,
                });
                self.emit(IrInst::BinOp {
                    dst: bound,
                    op: IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: q,
                    rhs: one,
                });
                self.terminate(Terminator::Jump {
                    target: after_bound_bb,
                });
                self.cur_bb = after_bound_bb;

                let stack_view = if allow_stack_view {
                    let view = self.new_local(IrType::SlicePtr);
                    self.emit(IrInst::SliceViewAlloc { dst: view });
                    Some(view)
                } else {
                    None
                };

                let start_zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: start_zero,
                    val: 0,
                });
                let i = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: i, val: 0 });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: start_zero,
                    idx_ty: IrType::I64,
                    bound_local: bound,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::Chunks {
                        base,
                        src_len,
                        chunk_size,
                        from_slice,
                        stack_view,
                    },
                    known_src_len: Some(bound),
                }
            }
            _ => {
                let val = self.lower_expr(source).expect("iterable source");
                self.init_source_loop_from_val(val, &source.ty)
            }
        }
    }

    fn init_source_loop_from_val(&mut self, base: LocalId, ty: &Ty) -> InitializedSourceLoop {
        match ty {
            Ty::RangeFrom(elem) => {
                let ety = self.module.lower_ty(elem);
                let IrType::StructPtr(rsid) = self.module.lower_ty(ty) else {
                    unreachable!();
                };
                let s = self.new_local(ety);
                self.emit(IrInst::StructGet {
                    dst: s,
                    base,
                    struct_id: rsid,
                    field_idx: 0,
                });
                let i = self.new_local(ety);
                self.emit(IrInst::Copy { dst: i, src: s });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: s,
                    idx_ty: ety,
                    bound_local: i,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::RangeFrom { elem_ty: ety },
                    known_src_len: None,
                }
            }
            Ty::Range(elem) => {
                let ety = self.module.lower_ty(elem);
                let IrType::StructPtr(rsid) = self.module.lower_ty(ty) else {
                    unreachable!();
                };
                let s = self.new_local(ety);
                self.emit(IrInst::StructGet {
                    dst: s,
                    base,
                    struct_id: rsid,
                    field_idx: 0,
                });
                let e = self.new_local(ety);
                self.emit(IrInst::StructGet {
                    dst: e,
                    base,
                    struct_id: rsid,
                    field_idx: 1,
                });
                let inc = self.new_local(IrType::Bool);
                self.emit(IrInst::StructGet {
                    dst: inc,
                    base,
                    struct_id: rsid,
                    field_idx: 2,
                });
                let s64 = self.emit_as_i64(s, ety);
                let e64 = self.emit_as_i64(e, ety);
                let diff = self.new_local(IrType::I64);
                self.emit(IrInst::BinOp {
                    dst: diff,
                    op: IrBinOp::Sub,
                    operand_ty: IrType::I64,
                    lhs: e64,
                    rhs: s64,
                });
                let len_inc = self.new_local(IrType::I64);
                let one64 = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: one64, val: 1 });
                let len_inc_bb = self.new_block();
                let len_exc_bb = self.new_block();
                let after_len_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: inc,
                    then_bb: len_inc_bb,
                    else_bb: len_exc_bb,
                });
                self.cur_bb = len_inc_bb;
                self.emit(IrInst::BinOp {
                    dst: len_inc,
                    op: IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: diff,
                    rhs: one64,
                });
                self.terminate(Terminator::Jump {
                    target: after_len_bb,
                });
                self.cur_bb = len_exc_bb;
                self.emit(IrInst::Copy {
                    dst: len_inc,
                    src: diff,
                });
                self.terminate(Terminator::Jump {
                    target: after_len_bb,
                });
                self.cur_bb = after_len_bb;
                let len_clamped = self.emit_clamp_non_neg_i64(len_inc);

                let i = self.new_local(ety);
                self.emit(IrInst::Copy { dst: i, src: s });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: s,
                    idx_ty: ety,
                    bound_local: e,
                    dyn_range_inc: Some(inc),
                    step_local: None,
                    src_loop: SourceLoop::Range {
                        elem_ty: ety,
                        inclusive: false,
                    },
                    known_src_len: Some(len_clamped),
                }
            }
            Ty::Array(elem, len) => {
                let ety = self.module.lower_ty(elem);
                let layout_id = self.module.intern_inline_array(ety, *len as u32);
                let start_zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: start_zero,
                    val: 0,
                });
                let i = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: i, val: 0 });
                let bound = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: bound,
                    val: *len as i64,
                });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: start_zero,
                    idx_ty: IrType::I64,
                    bound_local: bound,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::InlineArray {
                        base,
                        layout_id,
                        elem_ty: ety,
                    },
                    known_src_len: Some(bound),
                }
            }
            Ty::Vec(elem) | Ty::NonEmpty(elem) => {
                let ety = self.module.lower_ty(elem);
                let start_zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: start_zero,
                    val: 0,
                });
                let i = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: i, val: 0 });
                let bound = self.new_local(IrType::I64);
                self.emit(IrInst::VecLen {
                    dst: bound,
                    vec: base,
                });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: start_zero,
                    idx_ty: IrType::I64,
                    bound_local: bound,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::VecLike { base, elem_ty: ety },
                    known_src_len: Some(bound),
                }
            }
            Ty::Slice(elem) => {
                let ety = self.module.lower_ty(elem);
                let start_zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: start_zero,
                    val: 0,
                });
                let i = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: i, val: 0 });
                let bound = self.new_local(IrType::I64);
                self.emit(IrInst::SliceLen {
                    dst: bound,
                    slice: base,
                });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: start_zero,
                    idx_ty: IrType::I64,
                    bound_local: bound,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::Slice { base, elem_ty: ety },
                    known_src_len: Some(bound),
                }
            }
            Ty::Deque(elem) => {
                let ety = self.module.lower_ty(elem);
                let start_zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: start_zero,
                    val: 0,
                });
                let i = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: i, val: 0 });
                let bound = self.new_local(IrType::I64);
                self.emit(IrInst::DequeLen {
                    dst: bound,
                    deque: base,
                });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: start_zero,
                    idx_ty: IrType::I64,
                    bound_local: bound,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::Deque { base, elem_ty: ety },
                    known_src_len: None,
                }
            }
            Ty::Set(elem) => {
                let kty = self.module.lower_ty(elem);
                let start_zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: start_zero,
                    val: 0,
                });
                let i = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: i, val: 0 });
                let bound = self.new_local(IrType::I64);
                self.emit(IrInst::MapUsedEntries {
                    dst: bound,
                    map: base,
                });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: start_zero,
                    idx_ty: IrType::I64,
                    bound_local: bound,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::MapOrSet {
                        base,
                        key_ty: kty,
                        val_ty: None,
                        pair_sid: None,
                    },
                    known_src_len: None,
                }
            }
            Ty::Map(k, v) => {
                let kty = self.module.lower_ty(k);
                let vty = self.module.lower_ty(v);
                let pair_sid = self.module.intern_tuple_struct(&[kty, vty]);
                let start_zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: start_zero,
                    val: 0,
                });
                let i = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: i, val: 0 });
                let bound = self.new_local(IrType::I64);
                self.emit(IrInst::MapUsedEntries {
                    dst: bound,
                    map: base,
                });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: start_zero,
                    idx_ty: IrType::I64,
                    bound_local: bound,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::MapOrSet {
                        base,
                        key_ty: kty,
                        val_ty: Some(vty),
                        pair_sid: Some(pair_sid),
                    },
                    known_src_len: None,
                }
            }
            Ty::SortedMap(k, v) => {
                let kty = self.module.lower_ty(k);
                let vty = self.module.lower_ty(v);
                let pair_sid = self.module.intern_tuple_struct(&[kty, vty]);
                let start_zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: start_zero,
                    val: 0,
                });
                let i = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: i, val: 0 });
                let bound = self.new_local(IrType::I64);
                self.emit(IrInst::SortedMapLen {
                    dst: bound,
                    map: base,
                });
                InitializedSourceLoop {
                    idx_local: i,
                    start_local: start_zero,
                    idx_ty: IrType::I64,
                    bound_local: bound,
                    dyn_range_inc: None,
                    step_local: None,
                    src_loop: SourceLoop::SortedMap {
                        base,
                        key_ty: kty,
                        val_ty: vty,
                        pair_sid,
                    },
                    known_src_len: None,
                }
            }
            other => panic!("non-iterable source `{other}` reached IR loop lowering"),
        }
    }

    fn emit_source_extract(
        &mut self,
        src_loop: &SourceLoop,
        idx_local: LocalId,
        skip_tombstone_bb: BlockId,
    ) -> Option<LocalId> {
        match src_loop {
            SourceLoop::Range { elem_ty, .. } | SourceLoop::RangeFrom { elem_ty } => {
                let el = self.new_local(*elem_ty);
                self.emit(IrInst::Copy {
                    dst: el,
                    src: idx_local,
                });
                Some(el)
            }
            SourceLoop::InlineArray {
                base,
                layout_id,
                elem_ty,
            } => {
                let el = self.new_local(*elem_ty);
                self.emit(IrInst::InlineArrayGetDyn {
                    dst: el,
                    base: *base,
                    layout_id: *layout_id,
                    index: idx_local,
                    index_ty: IrType::I64,
                });
                Some(el)
            }
            SourceLoop::VecLike { base, elem_ty } => {
                let el = self.new_local(*elem_ty);
                self.emit(IrInst::VecGetRaw {
                    dst: el,
                    vec: *base,
                    index: idx_local,
                    index_ty: IrType::I64,
                    elem_ty: *elem_ty,
                });
                Some(el)
            }
            SourceLoop::Slice { base, elem_ty } => {
                let el = self.new_local(*elem_ty);
                self.emit(IrInst::SliceGetRaw {
                    dst: el,
                    slice: *base,
                    index: idx_local,
                    index_ty: IrType::I64,
                    elem_ty: *elem_ty,
                });
                Some(el)
            }
            SourceLoop::Deque { base, elem_ty } => {
                let el = self.new_local(*elem_ty);
                self.emit(IrInst::DequeGetRaw {
                    dst: el,
                    deque: *base,
                    index: idx_local,
                    elem_ty: *elem_ty,
                });
                Some(el)
            }
            SourceLoop::MapOrSet {
                base,
                key_ty,
                val_ty,
                pair_sid,
            } => {
                let live = self.new_local(IrType::Bool);
                self.emit(IrInst::MapEntryLive {
                    dst: live,
                    map: *base,
                    slot: idx_local,
                });
                let live_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: live,
                    then_bb: live_bb,
                    else_bb: skip_tombstone_bb,
                });
                self.cur_bb = live_bb;
                let k = self.new_local(*key_ty);
                self.emit(IrInst::MapEntryKey {
                    dst: k,
                    map: *base,
                    slot: idx_local,
                    key_ty: *key_ty,
                });
                if let (Some(vty), Some(psid)) = (val_ty, pair_sid) {
                    let v = self.new_local(*vty);
                    self.emit(IrInst::MapEntryVal {
                        dst: v,
                        map: *base,
                        slot: idx_local,
                        val_ty: *vty,
                    });
                    let pair = self.new_local(IrType::StructPtr(*psid));
                    self.emit(IrInst::StructNew {
                        dst: pair,
                        struct_id: *psid,
                        fields: vec![k, v],
                    });
                    Some(pair)
                } else {
                    Some(k)
                }
            }
            SourceLoop::SortedMap {
                base,
                key_ty,
                val_ty,
                pair_sid,
            } => {
                let k = self.new_local(*key_ty);
                self.emit(IrInst::SortedMapEntryKey {
                    dst: k,
                    map: *base,
                    idx: idx_local,
                    key_ty: *key_ty,
                });
                let v = self.new_local(*val_ty);
                self.emit(IrInst::SortedMapEntryVal {
                    dst: v,
                    map: *base,
                    idx: idx_local,
                    val_ty: *val_ty,
                });
                let pair = self.new_local(IrType::StructPtr(*pair_sid));
                self.emit(IrInst::StructNew {
                    dst: pair,
                    struct_id: *pair_sid,
                    fields: vec![k, v],
                });
                Some(pair)
            }
            SourceLoop::StringBytes { base } => {
                let el = self.new_local(IrType::U8);
                self.emit(IrInst::StringByteAt {
                    dst: el,
                    s: *base,
                    index: idx_local,
                });
                Some(el)
            }
            SourceLoop::StringChars { base, step_local } => {
                let packed = self.new_local(IrType::I64);
                self.emit(IrInst::StringDecodeChar {
                    dst: packed,
                    s: *base,
                    pos: idx_local,
                });
                let ch = self.new_local(IrType::I32);
                self.emit(IrInst::IntCast {
                    dst: ch,
                    src: packed,
                    from_ty: IrType::I64,
                    to_ty: IrType::I32,
                });
                let sh32 = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: sh32, val: 32 });
                self.emit(IrInst::BinOp {
                    dst: *step_local,
                    op: IrBinOp::Shr,
                    operand_ty: IrType::I64,
                    lhs: packed,
                    rhs: sh32,
                });
                Some(ch)
            }
            SourceLoop::Windows {
                base,
                win_size,
                from_slice,
                stack_view,
            } => {
                if let Some(view) = stack_view {
                    self.emit(IrInst::SliceViewSet {
                        view: *view,
                        src: *base,
                        start: idx_local,
                        len: *win_size,
                        from_slice: *from_slice,
                    });
                    Some(*view)
                } else {
                    let end_idx = self.new_local(IrType::I64);
                    self.emit(IrInst::BinOp {
                        dst: end_idx,
                        op: IrBinOp::Add,
                        operand_ty: IrType::I64,
                        lhs: idx_local,
                        rhs: *win_size,
                    });
                    let sl = self.new_local(IrType::SlicePtr);
                    if *from_slice {
                        self.emit(IrInst::SliceFromSlice {
                            dst: sl,
                            slice: *base,
                            start: idx_local,
                            end: end_idx,
                        });
                    } else {
                        self.emit(IrInst::SliceFromVec {
                            dst: sl,
                            vec: *base,
                            start: idx_local,
                            end: end_idx,
                        });
                    }
                    Some(sl)
                }
            }
            SourceLoop::Chunks {
                base,
                src_len,
                chunk_size,
                from_slice,
                stack_view,
            } => {
                let start_idx = self.new_local(IrType::I64);
                self.emit(IrInst::BinOp {
                    dst: start_idx,
                    op: IrBinOp::Mul,
                    operand_ty: IrType::I64,
                    lhs: idx_local,
                    rhs: *chunk_size,
                });
                let rem = self.new_local(IrType::I64);
                self.emit(IrInst::BinOp {
                    dst: rem,
                    op: IrBinOp::Sub,
                    operand_ty: IrType::I64,
                    lhs: *src_len,
                    rhs: start_idx,
                });
                let actual_len = self.emit_min_i64(*chunk_size, rem);
                if let Some(view) = stack_view {
                    self.emit(IrInst::SliceViewSet {
                        view: *view,
                        src: *base,
                        start: start_idx,
                        len: actual_len,
                        from_slice: *from_slice,
                    });
                    Some(*view)
                } else {
                    let end_idx = self.new_local(IrType::I64);
                    self.emit(IrInst::BinOp {
                        dst: end_idx,
                        op: IrBinOp::Add,
                        operand_ty: IrType::I64,
                        lhs: start_idx,
                        rhs: actual_len,
                    });
                    let sl = self.new_local(IrType::SlicePtr);
                    if *from_slice {
                        self.emit(IrInst::SliceFromSlice {
                            dst: sl,
                            slice: *base,
                            start: start_idx,
                            end: end_idx,
                        });
                    } else {
                        self.emit(IrInst::SliceFromVec {
                            dst: sl,
                            vec: *base,
                            start: start_idx,
                            end: end_idx,
                        });
                    }
                    Some(sl)
                }
            }
        }
    }

    fn emit_stage_step(
        &mut self,
        stage: &FusedStage<'_>,
        state: &StageState,
        mut cur_elem: Option<LocalId>,
        next_bb: BlockId,
        stop_bb: BlockId,
    ) -> Option<LocalId> {
        match (stage, state) {
            (FusedStage::Collect { param, body } | FusedStage::Map { param, body }, _) => {
                cur_elem = self.lower_fused_callback(body, &[(param, cur_elem)]);
            }
            (FusedStage::Filter { param, pred }, _) => {
                let keep = self
                    .lower_fused_callback(pred, &[(param, cur_elem)])
                    .expect("filter pred");
                let cont_bb = self.new_block();
                let skip_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: keep,
                    then_bb: cont_bb,
                    else_bb: skip_bb,
                });
                self.cur_bb = skip_bb;
                self.terminate(Terminator::Jump { target: next_bb });
                self.cur_bb = cont_bb;
            }
            (
                FusedStage::FilterMap {
                    param,
                    body,
                    opt_ty,
                },
                _,
            ) => {
                let opt_val = self
                    .lower_fused_callback(body, &[(param, cur_elem)])
                    .expect("filter_map body returns Option");
                let opt_ir = self.module.lower_ty(opt_ty);
                let opt_eid = match opt_ir {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("filter_map returns Option"),
                };
                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: opt_eid,
                    base: opt_val,
                });
                let some_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: some_tag,
                    val: OPTION_TAG_SOME as i32,
                });
                let is_some = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_some,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: some_tag,
                });
                let some_bb = self.new_block();
                let none_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_some,
                    then_bb: some_bb,
                    else_bb: none_bb,
                });
                self.cur_bb = none_bb;
                self.terminate(Terminator::Jump { target: next_bb });
                self.cur_bb = some_bb;
                let inner_ir = match opt_ty {
                    Ty::Option(inner) => self.module.lower_ty(inner),
                    _ => IrType::I64,
                };
                if inner_ir == IrType::Unit {
                    cur_elem = None;
                } else {
                    let unpacked = self.new_local(inner_ir);
                    self.emit(IrInst::EnumPayloadGet {
                        dst: unpacked,
                        base: opt_val,
                        enum_id: opt_eid,
                        tag: OPTION_TAG_SOME,
                        field_idx: 0,
                    });
                    cur_elem = Some(unpacked);
                }
            }
            (FusedStage::ZipWithIndex { pair_sid, elem_ty }, StageState::EnumIdx(enum_idx)) => {
                let mut fields = Vec::with_capacity(2);
                if *elem_ty != IrType::Unit
                    && let Some(el) = cur_elem
                {
                    fields.push(el);
                }
                fields.push(*enum_idx);
                let pair = self.new_local(IrType::StructPtr(*pair_sid));
                self.emit(IrInst::StructNew {
                    dst: pair,
                    struct_id: *pair_sid,
                    fields,
                });
                let one = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst: one, val: 1 });
                self.emit(IrInst::BinOp {
                    dst: *enum_idx,
                    op: IrBinOp::Add,
                    operand_ty: IrType::Usize,
                    lhs: *enum_idx,
                    rhs: one,
                });
                cur_elem = Some(pair);
            }
            (
                FusedStage::Scan {
                    acc_param,
                    elem_param,
                    body,
                    ..
                },
                StageState::ScanAcc(acc_local),
            ) => {
                let next_state = self.lower_fused_callback(
                    body,
                    &[(acc_param, Some(*acc_local)), (elem_param, cur_elem)],
                );
                if let Some(ns) = next_state {
                    self.emit(IrInst::Copy {
                        dst: *acc_local,
                        src: ns,
                    });
                    cur_elem = Some(*acc_local);
                } else {
                    cur_elem = None;
                }
            }
            (FusedStage::TakeWhile { param, pred }, _) => {
                let keep = self
                    .lower_fused_callback(pred, &[(param, cur_elem)])
                    .expect("take_while pred");
                let cont_bb = self.new_block();
                let tw_stop_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: keep,
                    then_bb: cont_bb,
                    else_bb: tw_stop_bb,
                });
                self.cur_bb = tw_stop_bb;
                self.terminate(Terminator::Jump { target: stop_bb });
                self.cur_bb = cont_bb;
            }
            (FusedStage::SkipWhile { param, pred }, StageState::SkipFlag(flag)) => {
                let check_pred_bb = self.new_block();
                let skip_bb = self.new_block();
                let clear_flag_bb = self.new_block();
                let cont_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: *flag,
                    then_bb: check_pred_bb,
                    else_bb: cont_bb,
                });
                self.cur_bb = check_pred_bb;
                let still_skip = self
                    .lower_fused_callback(pred, &[(param, cur_elem)])
                    .expect("drop_while pred");
                self.terminate(Terminator::Branch {
                    cond: still_skip,
                    then_bb: skip_bb,
                    else_bb: clear_flag_bb,
                });
                self.cur_bb = skip_bb;
                self.terminate(Terminator::Jump { target: next_bb });
                self.cur_bb = clear_flag_bb;
                self.emit(IrInst::ConstBool {
                    dst: *flag,
                    val: false,
                });
                self.terminate(Terminator::Jump { target: cont_bb });
                self.cur_bb = cont_bb;
            }
            (FusedStage::Take { .. }, StageState::TakeCounter(cur, limit)) => {
                let has_room = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: has_room,
                    op: IrBinOp::Lt,
                    operand_ty: IrType::I64,
                    lhs: *cur,
                    rhs: *limit,
                });
                let cont_bb = self.new_block();
                let tk_stop_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: has_room,
                    then_bb: cont_bb,
                    else_bb: tk_stop_bb,
                });
                self.cur_bb = tk_stop_bb;
                self.terminate(Terminator::Jump { target: stop_bb });
                self.cur_bb = cont_bb;
                let one = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: one, val: 1 });
                self.emit(IrInst::BinOp {
                    dst: *cur,
                    op: IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: *cur,
                    rhs: one,
                });
            }
            (FusedStage::Drop { .. }, StageState::DropRem(rem)) => {
                let zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
                let should_drop = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: should_drop,
                    op: IrBinOp::Gt,
                    operand_ty: IrType::I64,
                    lhs: *rem,
                    rhs: zero,
                });
                let drop_bb = self.new_block();
                let cont_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: should_drop,
                    then_bb: drop_bb,
                    else_bb: cont_bb,
                });
                self.cur_bb = drop_bb;
                let one = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: one, val: 1 });
                self.emit(IrInst::BinOp {
                    dst: *rem,
                    op: IrBinOp::Sub,
                    operand_ty: IrType::I64,
                    lhs: *rem,
                    rhs: one,
                });
                self.terminate(Terminator::Jump { target: next_bb });
                self.cur_bb = cont_bb;
            }
            (FusedStage::StepBy { .. }, StageState::StepBy(step, rem)) => {
                let zero = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst: zero, val: 0 });
                let should_yield = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: should_yield,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::Usize,
                    lhs: *rem,
                    rhs: zero,
                });
                let yield_bb = self.new_block();
                let skip_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: should_yield,
                    then_bb: yield_bb,
                    else_bb: skip_bb,
                });
                self.cur_bb = skip_bb;
                let one_s = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst: one_s, val: 1 });
                self.emit(IrInst::BinOp {
                    dst: *rem,
                    op: IrBinOp::Sub,
                    operand_ty: IrType::Usize,
                    lhs: *rem,
                    rhs: one_s,
                });
                self.terminate(Terminator::Jump { target: next_bb });
                self.cur_bb = yield_bb;
                let one_y = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst: one_y, val: 1 });
                self.emit(IrInst::BinOp {
                    dst: *rem,
                    op: IrBinOp::Sub,
                    operand_ty: IrType::Usize,
                    lhs: *step,
                    rhs: one_y,
                });
            }
            (
                FusedStage::ZipPull {
                    cursor,
                    pair_sid,
                    other_ty,
                    swap,
                },
                _,
            ) => {
                let other_out = if *other_ty == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(*other_ty))
                };
                let got_other_bb = self.new_block();
                let exh_other_bb = self.new_block();
                self.emit_pull_one(cursor, other_out, got_other_bb, exh_other_bb);
                self.cur_bb = exh_other_bb;
                self.terminate(Terminator::Jump { target: stop_bb });
                self.cur_bb = got_other_bb;
                let mut fields = Vec::with_capacity(2);
                let (a_opt, b_opt) = if *swap {
                    (other_out, cur_elem)
                } else {
                    (cur_elem, other_out)
                };
                if let Some(a) = a_opt {
                    fields.push(a);
                }
                if let Some(b) = b_opt {
                    fields.push(b);
                }
                let pair = self.new_local(IrType::StructPtr(*pair_sid));
                self.emit(IrInst::StructNew {
                    dst: pair,
                    struct_id: *pair_sid,
                    fields,
                });
                cur_elem = Some(pair);
            }
            _ => {}
        }
        cur_elem
    }

    fn emit_sink(
        &mut self,
        sink: &FusedSink<'_>,
        state: &FusedSinkState,
        cur_elem: Option<LocalId>,
        next_bb: BlockId,
        exit_bb: BlockId,
    ) {
        match sink {
            FusedSink::ToVec { elem_ir_ty } => {
                let out_vec = state.sink_res.expect("ToVec result local");
                if let Some(el) = cur_elem {
                    self.emit(IrInst::VecPush {
                        dst: out_vec,
                        vec: out_vec,
                        val: el,
                        elem_ty: *elem_ir_ty,
                    });
                }
                self.terminate(Terminator::Jump { target: next_bb });
            }
            FusedSink::Fold {
                acc_param,
                elem_param,
                body,
                ..
            } => {
                let next_acc = self.lower_fused_callback(
                    body,
                    &[(acc_param, state.sink_acc), (elem_param, cur_elem)],
                );
                if let (Some(a), Some(na)) = (state.sink_acc, next_acc) {
                    self.emit(IrInst::Copy { dst: a, src: na });
                }
                self.terminate(Terminator::Jump { target: next_bb });
            }
            FusedSink::Sum { elem_ir_ty } => {
                let acc = state.sink_acc.expect("sum acc");
                let el = cur_elem.expect("sum elem");
                if *elem_ir_ty == IrType::BigIntPtr {
                    let old_acc = self.new_local(IrType::BigIntPtr);
                    self.emit(IrInst::Copy {
                        dst: old_acc,
                        src: acc,
                    });
                    self.emit(IrInst::BigIntBinary {
                        dst: acc,
                        op: IrBigIntBinaryOp::Add,
                        lhs: old_acc,
                        rhs: el,
                    });
                } else if matches!(*elem_ir_ty, IrType::I32 | IrType::I64) {
                    self.emit_checked_signed_add(*elem_ir_ty, acc, acc, el);
                } else {
                    self.emit(IrInst::BinOp {
                        dst: acc,
                        op: IrBinOp::Add,
                        operand_ty: *elem_ir_ty,
                        lhs: acc,
                        rhs: el,
                    });
                }
                self.terminate(Terminator::Jump { target: next_bb });
            }
            FusedSink::Product { elem_ir_ty } => {
                let acc = state.sink_acc.expect("product acc");
                let el = cur_elem.expect("product elem");
                if *elem_ir_ty == IrType::BigIntPtr {
                    let old_acc = self.new_local(IrType::BigIntPtr);
                    self.emit(IrInst::Copy {
                        dst: old_acc,
                        src: acc,
                    });
                    self.emit(IrInst::BigIntBinary {
                        dst: acc,
                        op: IrBigIntBinaryOp::Mul,
                        lhs: old_acc,
                        rhs: el,
                    });
                } else if matches!(*elem_ir_ty, IrType::I32 | IrType::I64) {
                    self.emit_checked_signed_mul(*elem_ir_ty, acc, acc, el);
                } else {
                    self.emit(IrInst::BinOp {
                        dst: acc,
                        op: IrBinOp::Mul,
                        operand_ty: *elem_ir_ty,
                        lhs: acc,
                        rhs: el,
                    });
                }
                self.terminate(Terminator::Jump { target: next_bb });
            }
            FusedSink::Max {
                best_param,
                cur_param,
                cmp_body,
                ..
            }
            | FusedSink::Min {
                best_param,
                cur_param,
                cmp_body,
                ..
            } => {
                let is_max = matches!(sink, FusedSink::Max { .. });
                let (has_best, best_opt) = state.ord_best_state.expect("ord best state");
                let first_bb = self.new_block();
                let cmp_bb = self.new_block();
                let update_bb = self.new_block();
                let keep_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: has_best,
                    then_bb: cmp_bb,
                    else_bb: first_bb,
                });

                self.cur_bb = first_bb;
                self.emit(IrInst::ConstBool {
                    dst: has_best,
                    val: true,
                });
                if let (Some(b), Some(el)) = (best_opt, cur_elem) {
                    self.emit(IrInst::Copy { dst: b, src: el });
                }
                self.terminate(Terminator::Jump { target: next_bb });

                self.cur_bb = cmp_bb;
                let cmp_val = self
                    .lower_fused_callback(
                        cmp_body,
                        &[(best_param, best_opt), (cur_param, cur_elem)],
                    )
                    .expect("ord cmp returns i64");
                let zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
                let is_better = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_better,
                    op: if is_max { IrBinOp::Gt } else { IrBinOp::Lt },
                    operand_ty: IrType::I64,
                    lhs: cmp_val,
                    rhs: zero,
                });
                self.terminate(Terminator::Branch {
                    cond: is_better,
                    then_bb: update_bb,
                    else_bb: keep_bb,
                });

                self.cur_bb = update_bb;
                if let (Some(b), Some(el)) = (best_opt, cur_elem) {
                    self.emit(IrInst::Copy { dst: b, src: el });
                }
                self.terminate(Terminator::Jump { target: next_bb });

                self.cur_bb = keep_bb;
                self.terminate(Terminator::Jump { target: next_bb });
            }
            FusedSink::Count => {
                let acc = state.sink_acc.expect("count acc");
                if state.count_wrapping {
                    let acc64 = self.emit_as_i64(acc, IrType::Usize);
                    let one = self.new_local(IrType::I64);
                    self.emit(IrInst::ConstI64 { dst: one, val: 1 });
                    let next64 = self.new_local(IrType::I64);
                    self.emit(IrInst::BinOp {
                        dst: next64,
                        op: IrBinOp::Add,
                        operand_ty: IrType::I64,
                        lhs: acc64,
                        rhs: one,
                    });
                    self.emit(IrInst::IntCast {
                        dst: acc,
                        src: next64,
                        from_ty: IrType::I64,
                        to_ty: IrType::Usize,
                    });
                } else {
                    let one = self.new_local(IrType::Usize);
                    self.emit(IrInst::ConstUsize { dst: one, val: 1 });
                    self.emit(IrInst::BinOp {
                        dst: acc,
                        op: IrBinOp::Add,
                        operand_ty: IrType::Usize,
                        lhs: acc,
                        rhs: one,
                    });
                }
                self.terminate(Terminator::Jump { target: next_bb });
            }
            FusedSink::Each { elem_param, body } => {
                let _ = self.lower_fused_callback(body, &[(elem_param, cur_elem)]);
                self.terminate(Terminator::Jump { target: next_bb });
            }
            FusedSink::Eachb { elem_param, body } => {
                let stop_tramp = self.new_block();
                self.push_scope();
                if let Some(el) = cur_elem {
                    self.bind_var(elem_param.to_string(), el);
                }
                self.lower_step_tail_block(body, &FoldUntilAcc::Unit, next_bb, stop_tramp);
                self.pop_scope();
                self.cur_bb = stop_tramp;
                self.terminate(Terminator::Jump { target: exit_bb });
            }
            FusedSink::Foldb {
                acc_param,
                elem_param,
                body,
                ..
            } => {
                let acc = state.fold_until_acc.as_ref().expect("foldb acc");
                let stop_tramp = self.new_block();
                self.push_scope();
                self.bind_fold_until_acc(acc_param, acc);
                if let Some(el) = cur_elem {
                    self.bind_var(elem_param.to_string(), el);
                }
                self.lower_step_tail_block(body, acc, next_bb, stop_tramp);
                self.pop_scope();
                self.cur_bb = stop_tramp;
                self.terminate(Terminator::Jump { target: exit_bb });
            }
            FusedSink::Scanb {
                acc_param,
                elem_param,
                body,
                elem_ir_ty,
                ..
            } => {
                let acc = state.fold_until_acc.as_ref().expect("scanb acc");
                let out = state.sink_res.expect("scanb out vec");
                let push_cont_bb = self.new_block();
                let push_stop_bb = self.new_block();
                self.push_scope();
                self.bind_fold_until_acc(acc_param, acc);
                if let Some(el) = cur_elem {
                    self.bind_var(elem_param.to_string(), el);
                }
                self.lower_step_tail_block(body, acc, push_cont_bb, push_stop_bb);
                self.pop_scope();

                self.cur_bb = push_cont_bb;
                let val_cont = match acc {
                    FoldUntilAcc::Single(a) => *a,
                    FoldUntilAcc::Unit => self.new_local(IrType::Unit),
                    FoldUntilAcc::ScalarStruct { .. } => unreachable!("scanb uses Single/Unit acc"),
                };
                self.emit(IrInst::VecPush {
                    dst: out,
                    vec: out,
                    val: val_cont,
                    elem_ty: *elem_ir_ty,
                });
                self.terminate(Terminator::Jump { target: next_bb });

                self.cur_bb = push_stop_bb;
                let val_stop = match acc {
                    FoldUntilAcc::Single(a) => *a,
                    FoldUntilAcc::Unit => self.new_local(IrType::Unit),
                    FoldUntilAcc::ScalarStruct { .. } => unreachable!("scanb uses Single/Unit acc"),
                };
                self.emit(IrInst::VecPush {
                    dst: out,
                    vec: out,
                    val: val_stop,
                    elem_ty: *elem_ir_ty,
                });
                self.terminate(Terminator::Jump { target: exit_bb });
            }
            FusedSink::Find {
                elem_param,
                pred,
                opt_ty,
            } => {
                let matched = self
                    .lower_fused_callback(pred, &[(elem_param, cur_elem)])
                    .expect("find pred");
                let found_bb = self.new_block();
                let miss_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: matched,
                    then_bb: found_bb,
                    else_bb: miss_bb,
                });
                self.cur_bb = miss_bb;
                self.terminate(Terminator::Jump { target: next_bb });
                self.cur_bb = found_bb;
                let opt_ir = self.module.lower_ty(opt_ty);
                let eid = match opt_ir {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("find returns Option"),
                };
                let res = state.sink_res.expect("find res");
                let payload = cur_elem.unwrap_or_else(|| self.new_local(IrType::Unit));
                self.emit(IrInst::EnumNew {
                    dst: res,
                    enum_id: eid,
                    tag: OPTION_TAG_SOME,
                    payloads: vec![payload],
                });
                self.terminate(Terminator::Jump { target: exit_bb });
            }
            FusedSink::FindMap {
                elem_param,
                body,
                opt_ty,
            } => {
                let opt_val = self
                    .lower_fused_callback(body, &[(elem_param, cur_elem)])
                    .expect("find_map body returns Option");
                let opt_ir = self.module.lower_ty(opt_ty);
                let eid = match opt_ir {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("find_map returns Option"),
                };
                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: eid,
                    base: opt_val,
                });
                let some_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: some_tag,
                    val: OPTION_TAG_SOME as i32,
                });
                let is_some = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_some,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: some_tag,
                });
                let found_bb = self.new_block();
                let miss_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_some,
                    then_bb: found_bb,
                    else_bb: miss_bb,
                });
                self.cur_bb = miss_bb;
                self.terminate(Terminator::Jump { target: next_bb });
                self.cur_bb = found_bb;
                let res = state.sink_res.expect("find_map res");
                self.emit(IrInst::Copy {
                    dst: res,
                    src: opt_val,
                });
                self.terminate(Terminator::Jump { target: exit_bb });
            }
            FusedSink::Position {
                elem_param,
                pred,
                opt_ty,
            } => {
                let pos = state.pos_counter.expect("position counter");
                let matched = self
                    .lower_fused_callback(pred, &[(elem_param, cur_elem)])
                    .expect("position pred");
                let found_bb = self.new_block();
                let miss_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: matched,
                    then_bb: found_bb,
                    else_bb: miss_bb,
                });
                self.cur_bb = miss_bb;
                let one = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst: one, val: 1 });
                self.emit(IrInst::BinOp {
                    dst: pos,
                    op: IrBinOp::Add,
                    operand_ty: IrType::Usize,
                    lhs: pos,
                    rhs: one,
                });
                self.terminate(Terminator::Jump { target: next_bb });

                self.cur_bb = found_bb;
                let opt_ir = self.module.lower_ty(opt_ty);
                let eid = match opt_ir {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("position returns Option[usize]"),
                };
                let res = state.sink_res.expect("position res");
                self.emit(IrInst::EnumNew {
                    dst: res,
                    enum_id: eid,
                    tag: OPTION_TAG_SOME,
                    payloads: vec![pos],
                });
                self.terminate(Terminator::Jump { target: exit_bb });
            }
            FusedSink::Nth { opt_ty, .. } => {
                let pos = state.pos_counter.expect("nth counter");
                let target = state.nth_target.expect("nth target");
                let is_nth = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_nth,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::Usize,
                    lhs: pos,
                    rhs: target,
                });
                let found_bb = self.new_block();
                let miss_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_nth,
                    then_bb: found_bb,
                    else_bb: miss_bb,
                });
                self.cur_bb = miss_bb;
                let one = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst: one, val: 1 });
                self.emit(IrInst::BinOp {
                    dst: pos,
                    op: IrBinOp::Add,
                    operand_ty: IrType::Usize,
                    lhs: pos,
                    rhs: one,
                });
                self.terminate(Terminator::Jump { target: next_bb });

                self.cur_bb = found_bb;
                let opt_ir = self.module.lower_ty(opt_ty);
                let eid = match opt_ir {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("nth returns Option"),
                };
                let res = state.sink_res.expect("nth res");
                let payload = cur_elem.unwrap_or_else(|| self.new_local(IrType::Unit));
                self.emit(IrInst::EnumNew {
                    dst: res,
                    enum_id: eid,
                    tag: OPTION_TAG_SOME,
                    payloads: vec![payload],
                });
                self.terminate(Terminator::Jump { target: exit_bb });
            }
            FusedSink::Any { elem_param, pred } => {
                let matched = self
                    .lower_fused_callback(pred, &[(elem_param, cur_elem)])
                    .expect("any pred");
                let found_bb = self.new_block();
                let miss_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: matched,
                    then_bb: found_bb,
                    else_bb: miss_bb,
                });
                self.cur_bb = miss_bb;
                self.terminate(Terminator::Jump { target: next_bb });
                self.cur_bb = found_bb;
                let res = state.sink_res.expect("any res");
                self.emit(IrInst::ConstBool {
                    dst: res,
                    val: true,
                });
                self.terminate(Terminator::Jump { target: exit_bb });
            }
            FusedSink::All { elem_param, pred } => {
                let ok = self
                    .lower_fused_callback(pred, &[(elem_param, cur_elem)])
                    .expect("all pred");
                let cont_bb = self.new_block();
                let fail_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: ok,
                    then_bb: cont_bb,
                    else_bb: fail_bb,
                });
                self.cur_bb = cont_bb;
                self.terminate(Terminator::Jump { target: next_bb });
                self.cur_bb = fail_bb;
                let res = state.sink_res.expect("all res");
                self.emit(IrInst::ConstBool {
                    dst: res,
                    val: false,
                });
                self.terminate(Terminator::Jump { target: exit_bb });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_consumer_chain(
        &mut self,
        frames: &[ConsumerFrame<'_>],
        mut cur_elem: Option<LocalId>,
        sink: &FusedSink<'_>,
        sink_state: &FusedSinkState,
        next_bb: BlockId,
        exit_bb: BlockId,
    ) {
        let prev_guard_skip = self.guard_skip_bb;
        self.guard_skip_bb = Some(next_bb);

        for (fi, frame) in frames.iter().enumerate() {
            for (si, (stage, state)) in frame.stages.iter().zip(frame.states.iter()).enumerate() {
                if sink_state.count_wrapping
                    && matches!(sink, FusedSink::Count)
                    && fi + 1 == frames.len()
                    && si + 1 == frame.stages.len()
                    && let FusedStage::Filter { param, pred } = stage
                {
                    let keep = self
                        .lower_fused_callback(pred, &[(param, cur_elem)])
                        .expect("filter pred");
                    let inc = self.new_local(IrType::I64);
                    self.emit(IrInst::IntCast {
                        dst: inc,
                        src: keep,
                        from_ty: IrType::Bool,
                        to_ty: IrType::I64,
                    });
                    let acc = sink_state.sink_acc.expect("count acc");
                    let acc64 = self.emit_as_i64(acc, IrType::Usize);
                    let next64 = self.new_local(IrType::I64);
                    self.emit(IrInst::BinOp {
                        dst: next64,
                        op: IrBinOp::Add,
                        operand_ty: IrType::I64,
                        lhs: acc64,
                        rhs: inc,
                    });
                    self.emit(IrInst::IntCast {
                        dst: acc,
                        src: next64,
                        from_ty: IrType::I64,
                        to_ty: IrType::Usize,
                    });
                    self.terminate(Terminator::Jump { target: next_bb });
                    self.guard_skip_bb = prev_guard_skip;
                    return;
                }
                match stage {
                    FusedStage::FlatMap { param, body } => {
                        // Remaining downstream frames after this FlatMap stage:
                        let mut rest_frames: Vec<ConsumerFrame<'_>> =
                            Vec::with_capacity(frames.len() - fi);
                        if si + 1 < frame.stages.len() {
                            rest_frames.push(ConsumerFrame {
                                stages: &frame.stages[si + 1..],
                                states: &frame.states[si + 1..],
                                stop_bb: frame.stop_bb,
                            });
                        }
                        for later in &frames[fi + 1..] {
                            rest_frames.push(ConsumerFrame {
                                stages: later.stages,
                                states: later.states,
                                stop_bb: later.stop_bb,
                            });
                        }

                        // Inline named function reference `flat_map(expand)` if possible, otherwise lower body.
                        if body.stmts.is_empty()
                            && let Some(tail) = &body.tail
                            && !expr_contains_return(tail)
                            && let TypedExprKind::Call { func, args } = &tail.kind
                            && let Some(target_fn) = self.module.inlineable_fns.remove(func)
                        {
                            self.push_scope();
                            if let Some(el) = cur_elem {
                                self.bind_var((*param).to_string(), el);
                            }
                            let arg_vals: Vec<Option<LocalId>> =
                                args.iter().map(|a| self.lower_expr(a)).collect();
                            self.pop_scope();

                            self.push_scope();
                            for ((pname, _), aval) in target_fn.params.iter().zip(arg_vals) {
                                if let Some(v) = aval {
                                    self.bind_var(pname.clone(), v);
                                }
                            }
                            for stmt in &target_fn.body.stmts {
                                self.lower_stmt(stmt);
                            }
                            if let Some(inner_tail) = &target_fn.body.tail {
                                self.emit_stream_into_consumer(
                                    inner_tail,
                                    false,
                                    &rest_frames,
                                    sink,
                                    sink_state,
                                    next_bb,
                                    exit_bb,
                                );
                            } else {
                                self.terminate(Terminator::Jump { target: next_bb });
                            }
                            self.pop_scope();
                            self.module.inlineable_fns.insert(*func, target_fn);
                        } else if block_contains_return(body) {
                            self.push_scope();
                            if let Some(el) = cur_elem {
                                self.bind_var((*param).to_string(), el);
                            }
                            let inner_val = self.lower_closure_block(body);
                            let synth_name = format!("__flat_map_ret_{}", self.locals.len());
                            if let Some(iv) = inner_val {
                                self.bind_var(synth_name.clone(), iv);
                            }
                            let synth_expr = TypedExpr {
                                kind: TypedExprKind::Var(synth_name),
                                ty: body.ty.clone(),
                                span: body.span,
                            };
                            self.emit_stream_into_consumer(
                                &synth_expr,
                                false,
                                &rest_frames,
                                sink,
                                sink_state,
                                next_bb,
                                exit_bb,
                            );
                            self.pop_scope();
                        } else {
                            self.push_scope();
                            if let Some(el) = cur_elem {
                                self.bind_var((*param).to_string(), el);
                            }
                            for stmt in &body.stmts {
                                self.lower_stmt(stmt);
                            }
                            if let Some(inner_tail) = &body.tail {
                                self.emit_stream_into_consumer(
                                    inner_tail,
                                    false,
                                    &rest_frames,
                                    sink,
                                    sink_state,
                                    next_bb,
                                    exit_bb,
                                );
                            } else {
                                self.terminate(Terminator::Jump { target: next_bb });
                            }
                            self.pop_scope();
                        }

                        self.guard_skip_bb = prev_guard_skip;
                        return;
                    }
                    FusedStage::Flatten { inner_ty } => {
                        let mut rest_frames: Vec<ConsumerFrame<'_>> =
                            Vec::with_capacity(frames.len() - fi);
                        if si + 1 < frame.stages.len() {
                            rest_frames.push(ConsumerFrame {
                                stages: &frame.stages[si + 1..],
                                states: &frame.states[si + 1..],
                                stop_bb: frame.stop_bb,
                            });
                        }
                        for later in &frames[fi + 1..] {
                            rest_frames.push(ConsumerFrame {
                                stages: later.stages,
                                states: later.states,
                                stop_bb: later.stop_bb,
                            });
                        }
                        let inner_val = cur_elem.expect("flatten inner iterable value");
                        let inner_init = self.init_source_loop_from_val(inner_val, inner_ty);
                        self.emit_initialized_source_loop(
                            inner_init,
                            false,
                            &rest_frames,
                            sink,
                            sink_state,
                            next_bb,
                            exit_bb,
                        );
                        self.guard_skip_bb = prev_guard_skip;
                        return;
                    }
                    FusedStage::CartesianInner {
                        inner_init,
                        pair_sid,
                    } => {
                        let mut rest_frames: Vec<ConsumerFrame<'_>> =
                            Vec::with_capacity(frames.len() - fi);
                        if si + 1 < frame.stages.len() {
                            rest_frames.push(ConsumerFrame {
                                stages: &frame.stages[si + 1..],
                                states: &frame.states[si + 1..],
                                stop_bb: frame.stop_bb,
                            });
                        }
                        for later in &frames[fi + 1..] {
                            rest_frames.push(ConsumerFrame {
                                stages: later.stages,
                                states: later.states,
                                stop_bb: later.stop_bb,
                            });
                        }
                        let idx_ty = inner_init.idx_ty;
                        let inner_idx = self.new_local(idx_ty);
                        self.emit(IrInst::Copy {
                            dst: inner_idx,
                            src: inner_init.start_local,
                        });
                        let inner_cond_bb = self.new_block();
                        let inner_body_bb = self.new_block();
                        let inner_next_bb = self.new_block();
                        let is_inclusive = matches!(
                            &inner_init.src_loop,
                            SourceLoop::Range {
                                inclusive: true,
                                ..
                            }
                        );
                        let cmp_op = match (idx_ty.is_unsigned_int(), is_inclusive) {
                            (true, true) => IrBinOp::Ule,
                            (true, false) => IrBinOp::Ult,
                            (false, true) => IrBinOp::Le,
                            (false, false) => IrBinOp::Lt,
                        };

                        self.terminate(Terminator::Jump {
                            target: inner_cond_bb,
                        });

                        self.cur_bb = inner_cond_bb;
                        let has_more = self.new_local(IrType::Bool);
                        self.emit(IrInst::BinOp {
                            dst: has_more,
                            op: cmp_op,
                            operand_ty: idx_ty,
                            lhs: inner_idx,
                            rhs: inner_init.bound_local,
                        });
                        self.terminate(Terminator::Branch {
                            cond: has_more,
                            then_bb: inner_body_bb,
                            else_bb: next_bb,
                        });

                        self.cur_bb = inner_body_bb;
                        let inner_el = self.emit_source_extract(
                            &inner_init.src_loop,
                            inner_idx,
                            inner_next_bb,
                        );
                        let mut fields = Vec::with_capacity(2);
                        if let Some(a) = cur_elem {
                            fields.push(a);
                        }
                        if let Some(b) = inner_el {
                            fields.push(b);
                        }
                        let pair = self.new_local(IrType::StructPtr(*pair_sid));
                        self.emit(IrInst::StructNew {
                            dst: pair,
                            struct_id: *pair_sid,
                            fields,
                        });
                        self.emit_consumer_chain(
                            &rest_frames,
                            Some(pair),
                            sink,
                            sink_state,
                            inner_next_bb,
                            exit_bb,
                        );

                        self.cur_bb = inner_next_bb;
                        let one = self.emit_int_const(idx_ty, 1);
                        self.emit(IrInst::BinOp {
                            dst: inner_idx,
                            op: IrBinOp::Add,
                            operand_ty: idx_ty,
                            lhs: inner_idx,
                            rhs: one,
                        });
                        self.terminate(Terminator::Jump {
                            target: inner_cond_bb,
                        });

                        self.guard_skip_bb = prev_guard_skip;
                        return;
                    }
                    _ => {
                        cur_elem =
                            self.emit_stage_step(stage, state, cur_elem, next_bb, frame.stop_bb);
                    }
                }
            }
        }

        self.emit_sink(sink, sink_state, cur_elem, next_bb, exit_bb);
        self.guard_skip_bb = prev_guard_skip;
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_initialized_source_loop(
        &mut self,
        init: InitializedSourceLoop,
        reversed: bool,
        frames: &[ConsumerFrame<'_>],
        sink: &FusedSink<'_>,
        sink_state: &FusedSinkState,
        on_exhausted_bb: BlockId,
        exit_bb: BlockId,
    ) {
        let InitializedSourceLoop {
            idx_local,
            start_local,
            idx_ty,
            bound_local,
            dyn_range_inc,
            step_local,
            src_loop,
            ..
        } = init;

        let cond_bb = self.new_block();
        let body_bb = self.new_block();
        let next_bb = self.new_block();
        let normal_end_bb = self.new_block();

        self.terminate(Terminator::Jump { target: cond_bb });

        let lt_op = if idx_ty.is_unsigned_int() {
            IrBinOp::Ult
        } else {
            IrBinOp::Lt
        };
        let le_op = if idx_ty.is_unsigned_int() {
            IrBinOp::Ule
        } else {
            IrBinOp::Le
        };
        self.cur_bb = cond_bb;
        if matches!(src_loop, SourceLoop::RangeFrom { .. }) {
            self.terminate(Terminator::Jump { target: body_bb });
        } else if reversed {
            let rev_init_bb = self.new_block();
            if let Some(inc_flag) = dyn_range_inc {
                let dyn_inc_bb = self.new_block();
                let dyn_exc_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: inc_flag,
                    then_bb: dyn_inc_bb,
                    else_bb: dyn_exc_bb,
                });
                self.cur_bb = dyn_inc_bb;
                let not_empty_inc = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: not_empty_inc,
                    op: le_op,
                    operand_ty: idx_ty,
                    lhs: start_local,
                    rhs: bound_local,
                });
                let set_inc_bb = self.new_block();
                let empty_inc_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: not_empty_inc,
                    then_bb: set_inc_bb,
                    else_bb: empty_inc_bb,
                });
                self.cur_bb = empty_inc_bb;
                self.terminate(Terminator::Jump {
                    target: normal_end_bb,
                });
                self.cur_bb = set_inc_bb;
                self.emit(IrInst::Copy {
                    dst: idx_local,
                    src: bound_local,
                });
                self.terminate(Terminator::Jump { target: body_bb });

                self.cur_bb = dyn_exc_bb;
                let not_empty_exc = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: not_empty_exc,
                    op: lt_op,
                    operand_ty: idx_ty,
                    lhs: start_local,
                    rhs: bound_local,
                });
                let empty_exc_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: not_empty_exc,
                    then_bb: rev_init_bb,
                    else_bb: empty_exc_bb,
                });
                self.cur_bb = empty_exc_bb;
                self.terminate(Terminator::Jump {
                    target: normal_end_bb,
                });
                self.cur_bb = rev_init_bb;
                let one = self.emit_int_const(idx_ty, 1);
                self.emit(IrInst::BinOp {
                    dst: idx_local,
                    op: IrBinOp::Sub,
                    operand_ty: idx_ty,
                    lhs: bound_local,
                    rhs: one,
                });
                self.terminate(Terminator::Jump { target: body_bb });
            } else {
                let is_inclusive = matches!(
                    &src_loop,
                    SourceLoop::Range {
                        inclusive: true,
                        ..
                    }
                );
                let not_empty = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: not_empty,
                    op: if is_inclusive { le_op } else { lt_op },
                    operand_ty: idx_ty,
                    lhs: start_local,
                    rhs: bound_local,
                });
                let empty_exit_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: not_empty,
                    then_bb: rev_init_bb,
                    else_bb: empty_exit_bb,
                });
                self.cur_bb = empty_exit_bb;
                self.terminate(Terminator::Jump {
                    target: normal_end_bb,
                });
                self.cur_bb = rev_init_bb;
                if is_inclusive {
                    self.emit(IrInst::Copy {
                        dst: idx_local,
                        src: bound_local,
                    });
                } else {
                    let one = self.emit_int_const(idx_ty, 1);
                    self.emit(IrInst::BinOp {
                        dst: idx_local,
                        op: IrBinOp::Sub,
                        operand_ty: idx_ty,
                        lhs: bound_local,
                        rhs: one,
                    });
                }
                self.terminate(Terminator::Jump { target: body_bb });
            }
        } else if let Some(inc_flag) = dyn_range_inc {
            let dyn_inc_bb = self.new_block();
            let dyn_exc_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: inc_flag,
                then_bb: dyn_inc_bb,
                else_bb: dyn_exc_bb,
            });
            self.cur_bb = dyn_inc_bb;
            let c_inc = self.new_local(IrType::Bool);
            self.emit(IrInst::BinOp {
                dst: c_inc,
                op: le_op,
                operand_ty: idx_ty,
                lhs: idx_local,
                rhs: bound_local,
            });
            let end_inc_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: c_inc,
                then_bb: body_bb,
                else_bb: end_inc_bb,
            });
            self.cur_bb = end_inc_bb;
            self.terminate(Terminator::Jump {
                target: normal_end_bb,
            });

            self.cur_bb = dyn_exc_bb;
            let c_exc = self.new_local(IrType::Bool);
            self.emit(IrInst::BinOp {
                dst: c_exc,
                op: lt_op,
                operand_ty: idx_ty,
                lhs: idx_local,
                rhs: bound_local,
            });
            let end_exc_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: c_exc,
                then_bb: body_bb,
                else_bb: end_exc_bb,
            });
            self.cur_bb = end_exc_bb;
            self.terminate(Terminator::Jump {
                target: normal_end_bb,
            });
        } else {
            let cmp_op = match &src_loop {
                SourceLoop::Range {
                    inclusive: true, ..
                } => le_op,
                _ => lt_op,
            };
            let loop_cond = self.new_local(IrType::Bool);
            self.emit(IrInst::BinOp {
                dst: loop_cond,
                op: cmp_op,
                operand_ty: idx_ty,
                lhs: idx_local,
                rhs: bound_local,
            });
            self.terminate(Terminator::Branch {
                cond: loop_cond,
                then_bb: body_bb,
                else_bb: normal_end_bb,
            });
        }

        // Body: extract element and feed into consumer frames + sink.
        self.cur_bb = body_bb;
        let cur_elem = self.emit_source_extract(&src_loop, idx_local, next_bb);
        self.emit_consumer_chain(frames, cur_elem, sink, sink_state, next_bb, exit_bb);

        // Step block (`next_bb`)
        self.cur_bb = next_bb;
        if reversed {
            let at_start = self.new_local(IrType::Bool);
            self.emit(IrInst::BinOp {
                dst: at_start,
                op: IrBinOp::Eq,
                operand_ty: idx_ty,
                lhs: idx_local,
                rhs: start_local,
            });
            let rev_done_bb = self.new_block();
            let dec_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: at_start,
                then_bb: rev_done_bb,
                else_bb: dec_bb,
            });
            self.cur_bb = rev_done_bb;
            self.terminate(Terminator::Jump {
                target: normal_end_bb,
            });
            self.cur_bb = dec_bb;
            let one = self.emit_int_const(idx_ty, 1);
            self.emit(IrInst::BinOp {
                dst: idx_local,
                op: IrBinOp::Sub,
                operand_ty: idx_ty,
                lhs: idx_local,
                rhs: one,
            });
            self.terminate(Terminator::Jump { target: body_bb });
        } else if let Some(step_local) = step_local {
            let inclusive = matches!(
                src_loop,
                SourceLoop::Range {
                    inclusive: true,
                    ..
                }
            );
            self.emit_range_step_latch(
                idx_local,
                idx_ty,
                bound_local,
                step_local,
                inclusive,
                dyn_range_inc,
                body_bb,
                normal_end_bb,
            );
        } else if matches!(
            src_loop,
            SourceLoop::Range {
                inclusive: true,
                ..
            }
        ) || dyn_range_inc.is_some()
        {
            let at_end = self.new_local(IrType::Bool);
            self.emit(IrInst::BinOp {
                dst: at_end,
                op: IrBinOp::Eq,
                operand_ty: idx_ty,
                lhs: idx_local,
                rhs: bound_local,
            });
            let end_inc_bb = self.new_block();
            let inc_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: at_end,
                then_bb: end_inc_bb,
                else_bb: inc_bb,
            });
            self.cur_bb = end_inc_bb;
            self.terminate(Terminator::Jump {
                target: normal_end_bb,
            });
            self.cur_bb = inc_bb;
            let one = self.emit_int_const(idx_ty, 1);
            self.emit(IrInst::BinOp {
                dst: idx_local,
                op: IrBinOp::Add,
                operand_ty: idx_ty,
                lhs: idx_local,
                rhs: one,
            });
            self.terminate(Terminator::Jump { target: cond_bb });
        } else if let SourceLoop::StringChars { step_local, .. } = &src_loop {
            self.emit(IrInst::BinOp {
                dst: idx_local,
                op: IrBinOp::Add,
                operand_ty: IrType::I64,
                lhs: idx_local,
                rhs: *step_local,
            });
            self.terminate(Terminator::Jump { target: cond_bb });
        } else {
            let one = self.emit_int_const(idx_ty, 1);
            self.emit(IrInst::BinOp {
                dst: idx_local,
                op: IrBinOp::Add,
                operand_ty: idx_ty,
                lhs: idx_local,
                rhs: one,
            });
            self.terminate(Terminator::Jump { target: cond_bb });
        }

        // Normal exhaustion block -> `on_exhausted_bb`
        self.cur_bb = normal_end_bb;
        self.terminate(Terminator::Jump {
            target: on_exhausted_bb,
        });
    }

    fn init_pull_cursor<'a>(&mut self, expr: &'a TypedExpr) -> PullCursor<'a> {
        let (root, stages, reversed) = self.unwrap_stream_stages(expr, false);
        let has_nested_expand = stages
            .iter()
            .any(|s| matches!(s, FusedStage::FlatMap { .. } | FusedStage::Flatten { .. }))
            || matches!(
                &root.kind,
                TypedExprKind::Traversal(
                    TypedTraversal::GridCoords { .. }
                        | TypedTraversal::GridEntries { .. }
                        | TypedTraversal::Cartesian { .. }
                )
            );
        if has_nested_expand {
            // Materialize bounded `flat_map`/`flatten` operand of `zip` into a Vec and pull from it.
            let vec_val = self.lower_expr(expr).expect("zip flat_map/flatten operand");
            let init = self.init_source_loop_from_val(vec_val, &expr.ty);
            return PullCursor::Source {
                init,
                reversed: false,
                done_flag: None,
            };
        }

        let base_cursor = match &root.kind {
            TypedExprKind::Traversal(TypedTraversal::Chain { first, second }) if !reversed => {
                let c1 = self.init_pull_cursor(first);
                let c2 = self.init_pull_cursor(second);
                let phase = self.new_local(IrType::Bool);
                self.emit(IrInst::ConstBool {
                    dst: phase,
                    val: false,
                });
                PullCursor::Chain {
                    phase,
                    first: Box::new(c1),
                    second: Box::new(c2),
                }
            }
            TypedExprKind::Traversal(TypedTraversal::Zip { first, second }) if !reversed => {
                let c1 = self.init_pull_cursor(first);
                let c2 = self.init_pull_cursor(second);
                let (ty_a, ty_b, pair_sid) = match &root.ty {
                    Ty::Vec(inner) | Ty::RangeFrom(inner) => match inner.as_ref() {
                        Ty::Tuple(ts) if ts.len() == 2 => {
                            let ta = self.module.lower_ty(&ts[0]);
                            let tb = self.module.lower_ty(&ts[1]);
                            let sid = self.module.intern_tuple_struct(&[ta, tb]);
                            (ta, tb, sid)
                        }
                        _ => unreachable!("zip returns Vec[(T, U)]"),
                    },
                    _ => unreachable!("zip returns Vec[(T, U)]"),
                };
                PullCursor::Zip {
                    first: Box::new(c1),
                    second: Box::new(c2),
                    pair_sid,
                    ty_a,
                    ty_b,
                }
            }
            _ => {
                // Inside `zip`, yielded slices are packed into `(Slice[T], U)` tuples, so use RC-backed slices.
                let init = self.init_source_loop(root, false);
                let lt_op = if init.idx_ty.is_unsigned_int() {
                    IrBinOp::Ult
                } else {
                    IrBinOp::Lt
                };
                let le_op = if init.idx_ty.is_unsigned_int() {
                    IrBinOp::Ule
                } else {
                    IrBinOp::Le
                };
                let done_flag = if matches!(init.src_loop, SourceLoop::RangeFrom { .. }) {
                    None
                } else if reversed {
                    let flag = self.new_local(IrType::Bool);
                    if let Some(inc_flag) = init.dyn_range_inc {
                        let dyn_inc_bb = self.new_block();
                        let dyn_exc_bb = self.new_block();
                        let after_bb = self.new_block();
                        self.terminate(Terminator::Branch {
                            cond: inc_flag,
                            then_bb: dyn_inc_bb,
                            else_bb: dyn_exc_bb,
                        });
                        self.cur_bb = dyn_inc_bb;
                        let ne_inc = self.new_local(IrType::Bool);
                        self.emit(IrInst::BinOp {
                            dst: ne_inc,
                            op: le_op,
                            operand_ty: init.idx_ty,
                            lhs: init.start_local,
                            rhs: init.bound_local,
                        });
                        let set_inc_bb = self.new_block();
                        let emp_inc_bb = self.new_block();
                        self.terminate(Terminator::Branch {
                            cond: ne_inc,
                            then_bb: set_inc_bb,
                            else_bb: emp_inc_bb,
                        });
                        self.cur_bb = set_inc_bb;
                        self.emit(IrInst::Copy {
                            dst: init.idx_local,
                            src: init.bound_local,
                        });
                        self.emit(IrInst::ConstBool {
                            dst: flag,
                            val: false,
                        });
                        self.terminate(Terminator::Jump { target: after_bb });
                        self.cur_bb = emp_inc_bb;
                        self.emit(IrInst::ConstBool {
                            dst: flag,
                            val: true,
                        });
                        self.terminate(Terminator::Jump { target: after_bb });

                        self.cur_bb = dyn_exc_bb;
                        let ne_exc = self.new_local(IrType::Bool);
                        self.emit(IrInst::BinOp {
                            dst: ne_exc,
                            op: lt_op,
                            operand_ty: init.idx_ty,
                            lhs: init.start_local,
                            rhs: init.bound_local,
                        });
                        let set_exc_bb = self.new_block();
                        let emp_exc_bb = self.new_block();
                        self.terminate(Terminator::Branch {
                            cond: ne_exc,
                            then_bb: set_exc_bb,
                            else_bb: emp_exc_bb,
                        });
                        self.cur_bb = set_exc_bb;
                        let one = self.emit_int_const(init.idx_ty, 1);
                        self.emit(IrInst::BinOp {
                            dst: init.idx_local,
                            op: IrBinOp::Sub,
                            operand_ty: init.idx_ty,
                            lhs: init.bound_local,
                            rhs: one,
                        });
                        self.emit(IrInst::ConstBool {
                            dst: flag,
                            val: false,
                        });
                        self.terminate(Terminator::Jump { target: after_bb });
                        self.cur_bb = emp_exc_bb;
                        self.emit(IrInst::ConstBool {
                            dst: flag,
                            val: true,
                        });
                        self.terminate(Terminator::Jump { target: after_bb });
                        self.cur_bb = after_bb;
                    } else {
                        let is_inclusive = matches!(
                            init.src_loop,
                            SourceLoop::Range {
                                inclusive: true,
                                ..
                            }
                        );
                        let ne = self.new_local(IrType::Bool);
                        self.emit(IrInst::BinOp {
                            dst: ne,
                            op: if is_inclusive { le_op } else { lt_op },
                            operand_ty: init.idx_ty,
                            lhs: init.start_local,
                            rhs: init.bound_local,
                        });
                        let set_bb = self.new_block();
                        let emp_bb = self.new_block();
                        let after_bb = self.new_block();
                        self.terminate(Terminator::Branch {
                            cond: ne,
                            then_bb: set_bb,
                            else_bb: emp_bb,
                        });
                        self.cur_bb = set_bb;
                        if is_inclusive {
                            self.emit(IrInst::Copy {
                                dst: init.idx_local,
                                src: init.bound_local,
                            });
                        } else {
                            let one = self.emit_int_const(init.idx_ty, 1);
                            self.emit(IrInst::BinOp {
                                dst: init.idx_local,
                                op: IrBinOp::Sub,
                                operand_ty: init.idx_ty,
                                lhs: init.bound_local,
                                rhs: one,
                            });
                        }
                        self.emit(IrInst::ConstBool {
                            dst: flag,
                            val: false,
                        });
                        self.terminate(Terminator::Jump { target: after_bb });
                        self.cur_bb = emp_bb;
                        self.emit(IrInst::ConstBool {
                            dst: flag,
                            val: true,
                        });
                        self.terminate(Terminator::Jump { target: after_bb });
                        self.cur_bb = after_bb;
                    }
                    Some(flag)
                } else if matches!(
                    init.src_loop,
                    SourceLoop::Range {
                        inclusive: true,
                        ..
                    }
                ) || init.dyn_range_inc.is_some()
                {
                    let flag = self.new_local(IrType::Bool);
                    if let Some(inc_flag) = init.dyn_range_inc {
                        let dyn_inc_bb = self.new_block();
                        let dyn_exc_bb = self.new_block();
                        let after_bb = self.new_block();
                        self.terminate(Terminator::Branch {
                            cond: inc_flag,
                            then_bb: dyn_inc_bb,
                            else_bb: dyn_exc_bb,
                        });
                        self.cur_bb = dyn_inc_bb;
                        let ok_inc = self.new_local(IrType::Bool);
                        self.emit(IrInst::BinOp {
                            dst: ok_inc,
                            op: le_op,
                            operand_ty: init.idx_ty,
                            lhs: init.start_local,
                            rhs: init.bound_local,
                        });
                        self.emit(IrInst::UnOp {
                            dst: flag,
                            op: IrUnOp::Not,
                            operand_ty: IrType::Bool,
                            operand: ok_inc,
                        });
                        self.terminate(Terminator::Jump { target: after_bb });
                        self.cur_bb = dyn_exc_bb;
                        let ok_exc = self.new_local(IrType::Bool);
                        self.emit(IrInst::BinOp {
                            dst: ok_exc,
                            op: lt_op,
                            operand_ty: init.idx_ty,
                            lhs: init.start_local,
                            rhs: init.bound_local,
                        });
                        self.emit(IrInst::UnOp {
                            dst: flag,
                            op: IrUnOp::Not,
                            operand_ty: IrType::Bool,
                            operand: ok_exc,
                        });
                        self.terminate(Terminator::Jump { target: after_bb });
                        self.cur_bb = after_bb;
                    } else {
                        let ok = self.new_local(IrType::Bool);
                        self.emit(IrInst::BinOp {
                            dst: ok,
                            op: le_op,
                            operand_ty: init.idx_ty,
                            lhs: init.start_local,
                            rhs: init.bound_local,
                        });
                        self.emit(IrInst::UnOp {
                            dst: flag,
                            op: IrUnOp::Not,
                            operand_ty: IrType::Bool,
                            operand: ok,
                        });
                    }
                    Some(flag)
                } else {
                    None
                };
                PullCursor::Source {
                    init,
                    reversed,
                    done_flag,
                }
            }
        };

        if stages.is_empty() {
            base_cursor
        } else {
            let states = self.init_stage_states(&stages);
            let inner_elem_ty = root.ty.iter_elem_ty().unwrap_or(Ty::I64);
            let inner_elem_ir_ty = self.module.lower_ty(&inner_elem_ty);
            PullCursor::WithStages {
                inner: Box::new(base_cursor),
                stages,
                states,
                inner_elem_ir_ty,
            }
        }
    }

    fn emit_pull_advance(
        &mut self,
        init: &InitializedSourceLoop,
        reversed: bool,
        done_flag: Option<LocalId>,
    ) {
        if reversed {
            let flag = done_flag.expect("reversed pull done_flag");
            let at_start = self.new_local(IrType::Bool);
            self.emit(IrInst::BinOp {
                dst: at_start,
                op: IrBinOp::Eq,
                operand_ty: init.idx_ty,
                lhs: init.idx_local,
                rhs: init.start_local,
            });
            let set_done_bb = self.new_block();
            let dec_bb = self.new_block();
            let after_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: at_start,
                then_bb: set_done_bb,
                else_bb: dec_bb,
            });
            self.cur_bb = set_done_bb;
            self.emit(IrInst::ConstBool {
                dst: flag,
                val: true,
            });
            self.terminate(Terminator::Jump { target: after_bb });
            self.cur_bb = dec_bb;
            let one = self.emit_int_const(init.idx_ty, 1);
            self.emit(IrInst::BinOp {
                dst: init.idx_local,
                op: IrBinOp::Sub,
                operand_ty: init.idx_ty,
                lhs: init.idx_local,
                rhs: one,
            });
            self.terminate(Terminator::Jump { target: after_bb });
            self.cur_bb = after_bb;
        } else if let Some(flag) = done_flag {
            if let Some(inc_flag) = init.dyn_range_inc {
                let dyn_inc_bb = self.new_block();
                let dyn_exc_bb = self.new_block();
                let after_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: inc_flag,
                    then_bb: dyn_inc_bb,
                    else_bb: dyn_exc_bb,
                });
                self.cur_bb = dyn_inc_bb;
                let at_end = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: at_end,
                    op: IrBinOp::Eq,
                    operand_ty: init.idx_ty,
                    lhs: init.idx_local,
                    rhs: init.bound_local,
                });
                let set_done_bb = self.new_block();
                let inc_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: at_end,
                    then_bb: set_done_bb,
                    else_bb: inc_bb,
                });
                self.cur_bb = set_done_bb;
                self.emit(IrInst::ConstBool {
                    dst: flag,
                    val: true,
                });
                self.terminate(Terminator::Jump { target: after_bb });
                self.cur_bb = inc_bb;
                let one = self.emit_int_const(init.idx_ty, 1);
                self.emit(IrInst::BinOp {
                    dst: init.idx_local,
                    op: IrBinOp::Add,
                    operand_ty: init.idx_ty,
                    lhs: init.idx_local,
                    rhs: one,
                });
                self.terminate(Terminator::Jump { target: after_bb });

                self.cur_bb = dyn_exc_bb;
                let one2 = self.emit_int_const(init.idx_ty, 1);
                self.emit(IrInst::BinOp {
                    dst: init.idx_local,
                    op: IrBinOp::Add,
                    operand_ty: init.idx_ty,
                    lhs: init.idx_local,
                    rhs: one2,
                });
                let reached_end = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: reached_end,
                    op: IrBinOp::Eq,
                    operand_ty: init.idx_ty,
                    lhs: init.idx_local,
                    rhs: init.bound_local,
                });
                let set_done_exc_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: reached_end,
                    then_bb: set_done_exc_bb,
                    else_bb: after_bb,
                });
                self.cur_bb = set_done_exc_bb;
                self.emit(IrInst::ConstBool {
                    dst: flag,
                    val: true,
                });
                self.terminate(Terminator::Jump { target: after_bb });
                self.cur_bb = after_bb;
            } else {
                let at_end = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: at_end,
                    op: IrBinOp::Eq,
                    operand_ty: init.idx_ty,
                    lhs: init.idx_local,
                    rhs: init.bound_local,
                });
                let set_done_bb = self.new_block();
                let inc_bb = self.new_block();
                let after_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: at_end,
                    then_bb: set_done_bb,
                    else_bb: inc_bb,
                });
                self.cur_bb = set_done_bb;
                self.emit(IrInst::ConstBool {
                    dst: flag,
                    val: true,
                });
                self.terminate(Terminator::Jump { target: after_bb });
                self.cur_bb = inc_bb;
                let one = self.emit_int_const(init.idx_ty, 1);
                self.emit(IrInst::BinOp {
                    dst: init.idx_local,
                    op: IrBinOp::Add,
                    operand_ty: init.idx_ty,
                    lhs: init.idx_local,
                    rhs: one,
                });
                self.terminate(Terminator::Jump { target: after_bb });
                self.cur_bb = after_bb;
            }
        } else if let SourceLoop::StringChars { step_local, .. } = &init.src_loop {
            self.emit(IrInst::BinOp {
                dst: init.idx_local,
                op: IrBinOp::Add,
                operand_ty: IrType::I64,
                lhs: init.idx_local,
                rhs: *step_local,
            });
        } else {
            let one = self.emit_int_const(init.idx_ty, 1);
            self.emit(IrInst::BinOp {
                dst: init.idx_local,
                op: IrBinOp::Add,
                operand_ty: init.idx_ty,
                lhs: init.idx_local,
                rhs: one,
            });
        }
    }

    fn emit_pull_one(
        &mut self,
        cursor: &PullCursor<'_>,
        out_elem: Option<LocalId>,
        got_bb: BlockId,
        exhausted_bb: BlockId,
    ) {
        match cursor {
            PullCursor::Source {
                init,
                reversed,
                done_flag,
            } => {
                let cond_bb = self.new_block();
                let extract_bb = self.new_block();
                let tombstone_bb = self.new_block();
                let exh_tramp = self.new_block();
                self.terminate(Terminator::Jump { target: cond_bb });

                self.cur_bb = cond_bb;
                if matches!(init.src_loop, SourceLoop::RangeFrom { .. }) {
                    self.terminate(Terminator::Jump { target: extract_bb });
                } else if let Some(flag) = *done_flag {
                    self.terminate(Terminator::Branch {
                        cond: flag,
                        then_bb: exh_tramp,
                        else_bb: extract_bb,
                    });
                } else {
                    let lt_op = if init.idx_ty.is_unsigned_int() {
                        IrBinOp::Ult
                    } else {
                        IrBinOp::Lt
                    };
                    let has_more = self.new_local(IrType::Bool);
                    self.emit(IrInst::BinOp {
                        dst: has_more,
                        op: lt_op,
                        operand_ty: init.idx_ty,
                        lhs: init.idx_local,
                        rhs: init.bound_local,
                    });
                    self.terminate(Terminator::Branch {
                        cond: has_more,
                        then_bb: extract_bb,
                        else_bb: exh_tramp,
                    });
                }

                self.cur_bb = exh_tramp;
                self.terminate(Terminator::Jump {
                    target: exhausted_bb,
                });

                self.cur_bb = extract_bb;
                let extracted =
                    self.emit_source_extract(&init.src_loop, init.idx_local, tombstone_bb);
                self.emit_pull_advance(init, *reversed, *done_flag);
                if let (Some(dst), Some(val)) = (out_elem, extracted) {
                    self.emit(IrInst::Copy { dst, src: val });
                }
                self.terminate(Terminator::Jump { target: got_bb });

                // Tombstone skip block (only reached by `SourceLoop::MapOrSet` on deleted slots).
                self.cur_bb = tombstone_bb;
                self.emit_pull_advance(init, *reversed, *done_flag);
                self.terminate(Terminator::Jump { target: cond_bb });
            }
            PullCursor::Chain {
                phase,
                first,
                second,
            } => {
                let try_first_bb = self.new_block();
                let switch_bb = self.new_block();
                let try_second_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: *phase,
                    then_bb: try_second_bb,
                    else_bb: try_first_bb,
                });

                self.cur_bb = try_first_bb;
                self.emit_pull_one(first, out_elem, got_bb, switch_bb);

                self.cur_bb = switch_bb;
                self.emit(IrInst::ConstBool {
                    dst: *phase,
                    val: true,
                });
                self.terminate(Terminator::Jump {
                    target: try_second_bb,
                });

                self.cur_bb = try_second_bb;
                self.emit_pull_one(second, out_elem, got_bb, exhausted_bb);
            }
            PullCursor::Zip {
                first,
                second,
                pair_sid,
                ty_a,
                ty_b,
            } => {
                let out_a = if *ty_a == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(*ty_a))
                };
                let out_b = if *ty_b == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(*ty_b))
                };
                let got_a_bb = self.new_block();
                let got_b_bb = self.new_block();
                let exh_a_bb = self.new_block();
                let exh_b_bb = self.new_block();

                self.emit_pull_one(first, out_a, got_a_bb, exh_a_bb);

                self.cur_bb = exh_a_bb;
                self.terminate(Terminator::Jump {
                    target: exhausted_bb,
                });

                self.cur_bb = got_a_bb;
                self.emit_pull_one(second, out_b, got_b_bb, exh_b_bb);

                self.cur_bb = exh_b_bb;
                self.terminate(Terminator::Jump {
                    target: exhausted_bb,
                });

                self.cur_bb = got_b_bb;
                let mut fields = Vec::with_capacity(2);
                if let Some(a) = out_a {
                    fields.push(a);
                }
                if let Some(b) = out_b {
                    fields.push(b);
                }
                let pair = self.new_local(IrType::StructPtr(*pair_sid));
                self.emit(IrInst::StructNew {
                    dst: pair,
                    struct_id: *pair_sid,
                    fields,
                });
                if let Some(dst) = out_elem {
                    self.emit(IrInst::Copy { dst, src: pair });
                }
                self.terminate(Terminator::Jump { target: got_bb });
            }
            PullCursor::WithStages {
                inner,
                stages,
                states,
                inner_elem_ir_ty,
            } => {
                let pull_bb = self.new_block();
                let got_inner_bb = self.new_block();
                let inner_exh_bb = self.new_block();
                let stop_tramp = self.new_block();
                let raw_el = if *inner_elem_ir_ty == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(*inner_elem_ir_ty))
                };

                self.terminate(Terminator::Jump { target: pull_bb });

                self.cur_bb = pull_bb;
                self.emit_pull_one(inner, raw_el, got_inner_bb, inner_exh_bb);

                self.cur_bb = inner_exh_bb;
                self.terminate(Terminator::Jump {
                    target: exhausted_bb,
                });

                self.cur_bb = stop_tramp;
                self.terminate(Terminator::Jump {
                    target: exhausted_bb,
                });

                self.cur_bb = got_inner_bb;
                let prev_guard = self.guard_skip_bb;
                self.guard_skip_bb = Some(pull_bb);
                let mut cur_elem = raw_el;
                for (st, st_state) in stages.iter().zip(states.iter()) {
                    cur_elem = self.emit_stage_step(st, st_state, cur_elem, pull_bb, stop_tramp);
                }
                self.guard_skip_bb = prev_guard;
                if let (Some(dst), Some(val)) = (out_elem, cur_elem) {
                    self.emit(IrInst::Copy { dst, src: val });
                }
                self.terminate(Terminator::Jump { target: got_bb });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_stream_into_consumer(
        &mut self,
        source: &TypedExpr,
        reversed: bool,
        frames: &[ConsumerFrame<'_>],
        sink: &FusedSink<'_>,
        sink_state: &FusedSinkState,
        on_exhausted_bb: BlockId,
        exit_bb: BlockId,
    ) {
        let (root, local_stages, local_rev) = self.unwrap_stream_stages(source, reversed);
        let local_states = if local_stages.is_empty() {
            Vec::new()
        } else {
            self.init_stage_states(&local_stages)
        };
        let mut all_frames: Vec<ConsumerFrame<'_>> = Vec::with_capacity(frames.len() + 1);
        if !local_stages.is_empty() {
            all_frames.push(ConsumerFrame {
                stages: &local_stages,
                states: &local_states,
                stop_bb: on_exhausted_bb,
            });
        }
        for f in frames {
            all_frames.push(ConsumerFrame {
                stages: f.stages,
                states: f.states,
                stop_bb: f.stop_bb,
            });
        }

        match &root.kind {
            TypedExprKind::Traversal(TypedTraversal::GridCoords { grid }) if !local_rev => {
                let g = self.lower_expr(grid).expect("grid.coords source");
                let width = self.new_local(IrType::Usize);
                let height = self.new_local(IrType::Usize);
                self.emit(IrInst::GridWidth {
                    dst: width,
                    grid: g,
                });
                self.emit(IrInst::GridHeight {
                    dst: height,
                    grid: g,
                });
                let pair_sid = self
                    .module
                    .intern_tuple_struct(&[IrType::Usize, IrType::Usize]);

                let zero_u = self.emit_int_const(IrType::Usize, 0);
                let w_empty = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: w_empty,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::Usize,
                    lhs: width,
                    rhs: zero_u,
                });

                let y = self.new_local(IrType::Usize);
                let x = self.new_local(IrType::Usize);
                let y_start_bb = self.new_block();
                let y_cond_bb = self.new_block();
                let y_body_bb = self.new_block();
                let x_cond_bb = self.new_block();
                let x_body_bb = self.new_block();
                let x_next_bb = self.new_block();
                let y_next_bb = self.new_block();

                self.terminate(Terminator::Branch {
                    cond: w_empty,
                    then_bb: on_exhausted_bb,
                    else_bb: y_start_bb,
                });

                self.cur_bb = y_start_bb;
                self.emit(IrInst::ConstUsize { dst: y, val: 0 });
                self.terminate(Terminator::Jump { target: y_cond_bb });

                self.cur_bb = y_cond_bb;
                let y_ok = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: y_ok,
                    op: IrBinOp::Ult,
                    operand_ty: IrType::Usize,
                    lhs: y,
                    rhs: height,
                });
                self.terminate(Terminator::Branch {
                    cond: y_ok,
                    then_bb: y_body_bb,
                    else_bb: on_exhausted_bb,
                });

                self.cur_bb = y_body_bb;
                self.emit(IrInst::ConstUsize { dst: x, val: 0 });
                self.terminate(Terminator::Jump { target: x_cond_bb });

                self.cur_bb = x_cond_bb;
                let x_ok = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: x_ok,
                    op: IrBinOp::Ult,
                    operand_ty: IrType::Usize,
                    lhs: x,
                    rhs: width,
                });
                self.terminate(Terminator::Branch {
                    cond: x_ok,
                    then_bb: x_body_bb,
                    else_bb: y_next_bb,
                });

                self.cur_bb = x_body_bb;
                let pair = self.new_local(IrType::StructPtr(pair_sid));
                self.emit(IrInst::StructNew {
                    dst: pair,
                    struct_id: pair_sid,
                    fields: vec![x, y],
                });
                self.emit_consumer_chain(
                    &all_frames,
                    Some(pair),
                    sink,
                    sink_state,
                    x_next_bb,
                    exit_bb,
                );

                self.cur_bb = x_next_bb;
                let one_x = self.emit_int_const(IrType::Usize, 1);
                self.emit(IrInst::BinOp {
                    dst: x,
                    op: IrBinOp::Add,
                    operand_ty: IrType::Usize,
                    lhs: x,
                    rhs: one_x,
                });
                self.terminate(Terminator::Jump { target: x_cond_bb });

                self.cur_bb = y_next_bb;
                let one_y = self.emit_int_const(IrType::Usize, 1);
                self.emit(IrInst::BinOp {
                    dst: y,
                    op: IrBinOp::Add,
                    operand_ty: IrType::Usize,
                    lhs: y,
                    rhs: one_y,
                });
                self.terminate(Terminator::Jump { target: y_cond_bb });
            }
            TypedExprKind::Traversal(TypedTraversal::GridEntries { grid }) if !local_rev => {
                let g = self.lower_expr(grid).expect("grid.entries source");
                let elem_ir_ty = match &grid.ty {
                    Ty::Grid(t) => self.module.lower_ty(t),
                    _ => IrType::I64,
                };
                let width = self.new_local(IrType::Usize);
                let height = self.new_local(IrType::Usize);
                self.emit(IrInst::GridWidth {
                    dst: width,
                    grid: g,
                });
                self.emit(IrInst::GridHeight {
                    dst: height,
                    grid: g,
                });
                let triple_sid = if elem_ir_ty == IrType::Unit {
                    self.module
                        .intern_tuple_struct(&[IrType::Usize, IrType::Usize])
                } else {
                    self.module
                        .intern_tuple_struct(&[IrType::Usize, IrType::Usize, elem_ir_ty])
                };

                let zero_u = self.emit_int_const(IrType::Usize, 0);
                let w_empty = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: w_empty,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::Usize,
                    lhs: width,
                    rhs: zero_u,
                });

                let y = self.new_local(IrType::Usize);
                let x = self.new_local(IrType::Usize);
                let idx = self.new_local(IrType::Usize);
                let y_start_bb = self.new_block();
                let y_cond_bb = self.new_block();
                let y_body_bb = self.new_block();
                let x_cond_bb = self.new_block();
                let x_body_bb = self.new_block();
                let x_next_bb = self.new_block();
                let y_next_bb = self.new_block();

                self.terminate(Terminator::Branch {
                    cond: w_empty,
                    then_bb: on_exhausted_bb,
                    else_bb: y_start_bb,
                });

                self.cur_bb = y_start_bb;
                self.emit(IrInst::ConstUsize { dst: y, val: 0 });
                self.emit(IrInst::ConstUsize { dst: idx, val: 0 });
                self.terminate(Terminator::Jump { target: y_cond_bb });

                self.cur_bb = y_cond_bb;
                let y_ok = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: y_ok,
                    op: IrBinOp::Ult,
                    operand_ty: IrType::Usize,
                    lhs: y,
                    rhs: height,
                });
                self.terminate(Terminator::Branch {
                    cond: y_ok,
                    then_bb: y_body_bb,
                    else_bb: on_exhausted_bb,
                });

                self.cur_bb = y_body_bb;
                self.emit(IrInst::ConstUsize { dst: x, val: 0 });
                self.terminate(Terminator::Jump { target: x_cond_bb });

                self.cur_bb = x_cond_bb;
                let x_ok = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: x_ok,
                    op: IrBinOp::Ult,
                    operand_ty: IrType::Usize,
                    lhs: x,
                    rhs: width,
                });
                self.terminate(Terminator::Branch {
                    cond: x_ok,
                    then_bb: x_body_bb,
                    else_bb: y_next_bb,
                });

                self.cur_bb = x_body_bb;
                let mut fields = vec![x, y];
                if elem_ir_ty != IrType::Unit {
                    let val = self.new_local(elem_ir_ty);
                    self.emit(IrInst::GridGetRaw {
                        dst: val,
                        grid: g,
                        index: idx,
                        elem_ty: elem_ir_ty,
                    });
                    fields.push(val);
                }
                let triple = self.new_local(IrType::StructPtr(triple_sid));
                self.emit(IrInst::StructNew {
                    dst: triple,
                    struct_id: triple_sid,
                    fields,
                });
                self.emit_consumer_chain(
                    &all_frames,
                    Some(triple),
                    sink,
                    sink_state,
                    x_next_bb,
                    exit_bb,
                );

                self.cur_bb = x_next_bb;
                let one_x = self.emit_int_const(IrType::Usize, 1);
                self.emit(IrInst::BinOp {
                    dst: x,
                    op: IrBinOp::Add,
                    operand_ty: IrType::Usize,
                    lhs: x,
                    rhs: one_x,
                });
                self.emit(IrInst::BinOp {
                    dst: idx,
                    op: IrBinOp::Add,
                    operand_ty: IrType::Usize,
                    lhs: idx,
                    rhs: one_x,
                });
                self.terminate(Terminator::Jump { target: x_cond_bb });

                self.cur_bb = y_next_bb;
                let one_y = self.emit_int_const(IrType::Usize, 1);
                self.emit(IrInst::BinOp {
                    dst: y,
                    op: IrBinOp::Add,
                    operand_ty: IrType::Usize,
                    lhs: y,
                    rhs: one_y,
                });
                self.terminate(Terminator::Jump { target: y_cond_bb });
            }
            TypedExprKind::Traversal(TypedTraversal::Cartesian { first, second }) if !local_rev => {
                let (ty_a, ty_b, pair_sid) = match &root.ty {
                    Ty::Vec(inner) | Ty::RangeFrom(inner) => match inner.as_ref() {
                        Ty::Tuple(ts) if ts.len() == 2 => {
                            let ta = self.module.lower_ty(&ts[0]);
                            let tb = self.module.lower_ty(&ts[1]);
                            let mut fts = Vec::with_capacity(2);
                            if ta != IrType::Unit {
                                fts.push(ta);
                            }
                            if tb != IrType::Unit {
                                fts.push(tb);
                            }
                            let sid = self.module.intern_tuple_struct(&fts);
                            (ta, tb, sid)
                        }
                        _ => unreachable!("cartesian returns Vec[(A, B)] or RangeFrom[(A, B)]"),
                    },
                    _ => unreachable!("cartesian returns Vec[(A, B)] or RangeFrom[(A, B)]"),
                };
                let _ = (ty_a, ty_b);
                let inner_init = self.init_source_loop(second, false);

                // Empty-inner guard: if `ys` is empty, skip the outer `xs` loop completely so
                // `cartesian(0.., 0..0)` and `cartesian(0.., empty_vec)` terminate immediately.
                // Route through a dedicated single-predecessor `empty_skip_bb` so Perceus RC drops
                // any live outer locals (e.g. `xs: Vec[String]`) on the skipped path.
                if let Some(inner_len) = inner_init.known_src_len {
                    let empty_skip_bb = self.new_block();
                    let non_empty_bb = self.new_block();
                    let zero_i64 = self.new_local(IrType::I64);
                    self.emit(IrInst::ConstI64 {
                        dst: zero_i64,
                        val: 0,
                    });
                    let is_empty = self.new_local(IrType::Bool);
                    self.emit(IrInst::BinOp {
                        dst: is_empty,
                        op: IrBinOp::Le,
                        operand_ty: IrType::I64,
                        lhs: inner_len,
                        rhs: zero_i64,
                    });
                    self.terminate(Terminator::Branch {
                        cond: is_empty,
                        then_bb: empty_skip_bb,
                        else_bb: non_empty_bb,
                    });
                    self.cur_bb = empty_skip_bb;
                    self.terminate(Terminator::Jump {
                        target: on_exhausted_bb,
                    });
                    self.cur_bb = non_empty_bb;
                }

                let cart_stage = [FusedStage::CartesianInner {
                    inner_init,
                    pair_sid,
                }];
                let cart_state = [StageState::None];
                let mut cart_frames: Vec<ConsumerFrame<'_>> =
                    Vec::with_capacity(all_frames.len() + 1);
                cart_frames.push(ConsumerFrame {
                    stages: &cart_stage,
                    states: &cart_state,
                    stop_bb: on_exhausted_bb,
                });
                cart_frames.extend(all_frames);
                self.emit_stream_into_consumer(
                    first,
                    false,
                    &cart_frames,
                    sink,
                    sink_state,
                    on_exhausted_bb,
                    exit_bb,
                );
            }
            TypedExprKind::Traversal(TypedTraversal::Chain { first, second }) if !local_rev => {
                let second_start_bb = self.new_block();
                self.emit_stream_into_consumer(
                    first,
                    false,
                    &all_frames,
                    sink,
                    sink_state,
                    second_start_bb,
                    exit_bb,
                );
                self.cur_bb = second_start_bb;
                self.emit_stream_into_consumer(
                    second,
                    false,
                    &all_frames,
                    sink,
                    sink_state,
                    on_exhausted_bb,
                    exit_bb,
                );
            }
            TypedExprKind::Traversal(TypedTraversal::Zip { first, second }) if !local_rev => {
                let (ty_a, ty_b, pair_sid) = match &root.ty {
                    Ty::Vec(inner) | Ty::RangeFrom(inner) => match inner.as_ref() {
                        Ty::Tuple(ts) if ts.len() == 2 => {
                            let ta = self.module.lower_ty(&ts[0]);
                            let tb = self.module.lower_ty(&ts[1]);
                            let sid = self.module.intern_tuple_struct(&[ta, tb]);
                            (ta, tb, sid)
                        }
                        _ => unreachable!("zip returns Vec[(T, U)]"),
                    },
                    _ => unreachable!("zip returns Vec[(T, U)]"),
                };

                let first_unbounded_expand = expr_has_unbounded_expand(first);
                let second_unbounded_expand = expr_has_unbounded_expand(second);
                if first_unbounded_expand && !second_unbounded_expand {
                    let rhs_cursor = self.init_pull_cursor(second);
                    let zip_stage = [FusedStage::ZipPull {
                        cursor: Box::new(rhs_cursor),
                        pair_sid,
                        other_ty: ty_b,
                        swap: false,
                    }];
                    let zip_state = [StageState::None];
                    let mut zip_frames: Vec<ConsumerFrame<'_>> =
                        Vec::with_capacity(all_frames.len() + 1);
                    zip_frames.push(ConsumerFrame {
                        stages: &zip_stage,
                        states: &zip_state,
                        stop_bb: on_exhausted_bb,
                    });
                    zip_frames.extend(all_frames);
                    self.emit_stream_into_consumer(
                        first,
                        false,
                        &zip_frames,
                        sink,
                        sink_state,
                        on_exhausted_bb,
                        exit_bb,
                    );
                    return;
                }
                if second_unbounded_expand && !first_unbounded_expand {
                    let lhs_cursor = self.init_pull_cursor(first);
                    let zip_stage = [FusedStage::ZipPull {
                        cursor: Box::new(lhs_cursor),
                        pair_sid,
                        other_ty: ty_a,
                        swap: true,
                    }];
                    let zip_state = [StageState::None];
                    let mut zip_frames: Vec<ConsumerFrame<'_>> =
                        Vec::with_capacity(all_frames.len() + 1);
                    zip_frames.push(ConsumerFrame {
                        stages: &zip_stage,
                        states: &zip_state,
                        stop_bb: on_exhausted_bb,
                    });
                    zip_frames.extend(all_frames);
                    self.emit_stream_into_consumer(
                        second,
                        false,
                        &zip_frames,
                        sink,
                        sink_state,
                        on_exhausted_bb,
                        exit_bb,
                    );
                    return;
                }

                let lhs_cursor = self.init_pull_cursor(first);
                let rhs_cursor = self.init_pull_cursor(second);

                let out_a = if ty_a == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(ty_a))
                };
                let out_b = if ty_b == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(ty_b))
                };

                let zip_loop_bb = self.new_block();
                let got_a_bb = self.new_block();
                let got_b_bb = self.new_block();
                let lhs_exh_bb = self.new_block();
                let rhs_exh_bb = self.new_block();
                let zip_next_bb = self.new_block();

                self.terminate(Terminator::Jump {
                    target: zip_loop_bb,
                });

                self.cur_bb = zip_loop_bb;
                self.emit_pull_one(&lhs_cursor, out_a, got_a_bb, lhs_exh_bb);

                self.cur_bb = lhs_exh_bb;
                self.terminate(Terminator::Jump {
                    target: on_exhausted_bb,
                });

                self.cur_bb = got_a_bb;
                self.emit_pull_one(&rhs_cursor, out_b, got_b_bb, rhs_exh_bb);

                self.cur_bb = rhs_exh_bb;
                self.terminate(Terminator::Jump {
                    target: on_exhausted_bb,
                });

                self.cur_bb = got_b_bb;
                let mut fields = Vec::with_capacity(2);
                if let Some(a) = out_a {
                    fields.push(a);
                }
                if let Some(b) = out_b {
                    fields.push(b);
                }
                let pair = self.new_local(IrType::StructPtr(pair_sid));
                self.emit(IrInst::StructNew {
                    dst: pair,
                    struct_id: pair_sid,
                    fields,
                });
                self.emit_consumer_chain(
                    &all_frames,
                    Some(pair),
                    sink,
                    sink_state,
                    zip_next_bb,
                    exit_bb,
                );

                self.cur_bb = zip_next_bb;
                self.terminate(Terminator::Jump {
                    target: zip_loop_bb,
                });
            }
            _ => {
                let allow_stack_view = !frames_escape_view(&all_frames, sink);
                let init = self.init_source_loop(root, allow_stack_view);
                self.emit_initialized_source_loop(
                    init,
                    local_rev,
                    &all_frames,
                    sink,
                    sink_state,
                    on_exhausted_bb,
                    exit_bb,
                );
            }
        }
    }

    fn snapshot_scopes(&self) -> HashMap<String, LocalId> {
        let mut out = HashMap::new();
        for scope in &self.scopes {
            for (k, &v) in scope {
                out.insert(k.clone(), v);
            }
        }
        out
    }

    /// Eagerly lowers all runtime operands of a fused recipe (left-to-right into immutable locals)
    /// without emitting any loop instructions. Delayed lambda bodies stay untouched until consumption.
    fn pre_lower_recipe(&mut self, expr: &TypedExpr) -> BoundRecipe {
        let mut owned_stages: Vec<(OwnedFusedStage, StageState)> = Vec::new();
        let mut cur = expr;
        let source = loop {
            match &cur.kind {
                TypedExprKind::Var(name) => {
                    if let Some(mut upstream) = self.bound_recipes.remove(name) {
                        owned_stages.reverse();
                        for (st, state) in owned_stages {
                            upstream.stages.push(PreLoweredStage {
                                stage: st,
                                state,
                                use_captured: true,
                            });
                        }
                        return upstream;
                    }
                    let init = self.init_source_loop(cur, false);
                    break PreLoweredSource::Init(init);
                }
                TypedExprKind::Traversal(TypedTraversal::Unfold { seed, step }) => {
                    let state_ty = self.module.lower_ty(&seed.ty);
                    let seed_v = self.lower_expr(seed).expect("unfold seed");
                    let state_local = self.new_local(state_ty);
                    self.emit(IrInst::Copy {
                        dst: state_local,
                        src: seed_v,
                    });
                    let opt_ir = self.module.lower_ty(&step.body.ty);
                    let opt_eid = match opt_ir {
                        IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                        _ => unreachable!("unfold step must return Option[(T, S)]"),
                    };
                    let (item_ty, pair_sid) = match self.module.lower_ty(&cur.ty) {
                        _ => match &step.body.ty {
                            Ty::Option(inner) => match inner.as_ref() {
                                Ty::Tuple(ts) if ts.len() == 2 => {
                                    let it = self.module.lower_ty(&ts[0]);
                                    let st = self.module.lower_ty(&ts[1]);
                                    let sid = self.module.intern_tuple_struct(&[it, st]);
                                    (it, sid)
                                }
                                _ => unreachable!("unfold Option payload must be (Item, State)"),
                            },
                            _ => unreachable!("unfold step must return Option[(T, S)]"),
                        },
                    };
                    break PreLoweredSource::Unfold {
                        state_local,
                        opt_eid,
                        pair_sid,
                        item_ty,
                        step_param: step.params[0].0.clone(),
                        step_body: step.body.clone(),
                    };
                }
                TypedExprKind::Traversal(TypedTraversal::Scan { source, init, body }) => {
                    // Evaluate upstream source FIRST (left-to-right!), then `init`.
                    let mut upstream = self.pre_lower_recipe(source);
                    let init_ty = self.module.lower_ty(&init.ty);
                    let init_v = self.lower_expr(init).expect("scan init");
                    let acc = self.new_local(init_ty);
                    self.emit(IrInst::Copy {
                        dst: acc,
                        src: init_v,
                    });
                    upstream.stages.push(PreLoweredStage {
                        stage: OwnedFusedStage::Scan {
                            acc_param: body.params[0].0.clone(),
                            elem_param: body.params[1].0.clone(),
                            body: body.body.clone(),
                        },
                        state: StageState::ScanAcc(acc),
                        use_captured: true,
                    });
                    owned_stages.reverse();
                    for (st, state) in owned_stages {
                        upstream.stages.push(PreLoweredStage {
                            stage: st,
                            state,
                            use_captured: true,
                        });
                    }
                    return upstream;
                }
                TypedExprKind::Traversal(TypedTraversal::Scanb { source, init, body }) => {
                    let mut upstream = self.pre_lower_recipe(source);
                    let init_ty = self.module.lower_ty(&init.ty);
                    let init_v = self.lower_expr(init).expect("scanb init");
                    let acc = self.new_local(init_ty);
                    self.emit(IrInst::Copy {
                        dst: acc,
                        src: init_v,
                    });
                    upstream.stages.push(PreLoweredStage {
                        stage: OwnedFusedStage::Scanb {
                            acc_param: body.params[0].0.clone(),
                            elem_param: body.params[1].0.clone(),
                            body: body.body.clone(),
                        },
                        state: StageState::ScanAcc(acc),
                        use_captured: true,
                    });
                    owned_stages.reverse();
                    for (st, state) in owned_stages {
                        upstream.stages.push(PreLoweredStage {
                            stage: st,
                            state,
                            use_captured: true,
                        });
                    }
                    return upstream;
                }
                TypedExprKind::Traversal(TypedTraversal::Map { source, body }) => {
                    owned_stages.push((
                        OwnedFusedStage::Map {
                            param: body.params[0].0.clone(),
                            body: body.body.clone(),
                        },
                        StageState::None,
                    ));
                    cur = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::Filter { source, pred }) => {
                    owned_stages.push((
                        OwnedFusedStage::Filter {
                            param: pred.params[0].0.clone(),
                            pred: pred.body.clone(),
                        },
                        StageState::None,
                    ));
                    cur = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::FilterMap { source, body }) => {
                    owned_stages.push((
                        OwnedFusedStage::FilterMap {
                            param: body.params[0].0.clone(),
                            body: body.body.clone(),
                            opt_ty: body.body.ty.clone(),
                        },
                        StageState::None,
                    ));
                    cur = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::ZipWithIndex { source }) => {
                    let elem_ty = self
                        .module
                        .lower_ty(&source.ty.iter_elem_ty().unwrap_or(Ty::I64));
                    let pair_sid = self.module.intern_tuple_struct(&[elem_ty, IrType::Usize]);
                    let idx = self.new_local(IrType::Usize);
                    self.emit(IrInst::ConstUsize { dst: idx, val: 0 });
                    owned_stages.push((
                        OwnedFusedStage::ZipWithIndex { pair_sid, elem_ty },
                        StageState::EnumIdx(idx),
                    ));
                    cur = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::TakeWhile { source, pred }) => {
                    owned_stages.push((
                        OwnedFusedStage::TakeWhile {
                            param: pred.params[0].0.clone(),
                            pred: pred.body.clone(),
                        },
                        StageState::None,
                    ));
                    cur = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::SkipWhile { source, pred }) => {
                    let flag = self.new_local(IrType::Bool);
                    self.emit(IrInst::ConstBool {
                        dst: flag,
                        val: true,
                    });
                    owned_stages.push((
                        OwnedFusedStage::SkipWhile {
                            param: pred.params[0].0.clone(),
                            pred: pred.body.clone(),
                        },
                        StageState::SkipFlag(flag),
                    ));
                    cur = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::Take { source, count }) => {
                    let count_ty = self.module.lower_ty(&count.ty);
                    let raw_limit = self.lower_expr(count).expect("take count");
                    let raw_i64 = self.emit_as_i64(raw_limit, count_ty);
                    let limit = self.emit_clamp_non_neg_i64(raw_i64);
                    let cur_c = self.new_local(IrType::I64);
                    self.emit(IrInst::ConstI64 { dst: cur_c, val: 0 });
                    owned_stages
                        .push((OwnedFusedStage::Take, StageState::TakeCounter(cur_c, limit)));
                    cur = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::Drop { source, count }) => {
                    let count_ty = self.module.lower_ty(&count.ty);
                    let raw_drop = self.lower_expr(count).expect("drop count");
                    let raw_i64 = self.emit_as_i64(raw_drop, count_ty);
                    let rem = self.emit_clamp_non_neg_i64(raw_i64);
                    owned_stages.push((OwnedFusedStage::Drop, StageState::DropRem(rem)));
                    cur = source.as_ref();
                }
                TypedExprKind::Traversal(TypedTraversal::StepBy { source, step }) => {
                    let step_u =
                        self.emit_step_by_nonzero_check(step, "step_by step must be positive", None);
                    let rem = self.new_local(IrType::Usize);
                    self.emit(IrInst::ConstUsize { dst: rem, val: 0 });
                    owned_stages.push((OwnedFusedStage::StepBy, StageState::StepBy(step_u, rem)));
                    cur = source.as_ref();
                }
                _ => {
                    let init = self.init_source_loop(cur, false);
                    break PreLoweredSource::Init(init);
                }
            }
        };
        owned_stages.reverse();
        let stages = owned_stages
            .into_iter()
            .map(|(stage, state)| PreLoweredStage {
                stage,
                state,
                use_captured: true,
            })
            .collect();
        BoundRecipe {
            source,
            stages,
            captured_locals: self.snapshot_scopes(),
        }
    }

    fn lower_recipe_callback(
        &mut self,
        body: &TypedBlock,
        bindings: &[(&str, Option<LocalId>)],
        captured_locals: &HashMap<String, LocalId>,
        use_captured: bool,
    ) -> Option<LocalId> {
        if use_captured {
            let saved = std::mem::replace(&mut self.scopes, vec![captured_locals.clone()]);
            let res = self.lower_fused_callback(body, bindings);
            self.scopes = saved;
            res
        } else {
            self.lower_fused_callback(body, bindings)
        }
    }

    fn emit_recipe_consumer(
        &mut self,
        source: &TypedExpr,
        outer_stages: &[FusedStage<'_>],
        sink: FusedSink<'_>,
        res_ir_ty: IrType,
    ) -> Option<LocalId> {
        let mut recipe = self.pre_lower_recipe(source);
        let outer_states = self.init_stage_states(outer_stages);
        for (st, state) in outer_stages.iter().zip(outer_states.into_iter()) {
            let owned = match st {
                FusedStage::Map { param, body } | FusedStage::Collect { param, body } => {
                    OwnedFusedStage::Map {
                        param: (*param).to_string(),
                        body: (*body).clone(),
                    }
                }
                FusedStage::Filter { param, pred } => OwnedFusedStage::Filter {
                    param: (*param).to_string(),
                    pred: (*pred).clone(),
                },
                FusedStage::FilterMap {
                    param,
                    body,
                    opt_ty,
                } => OwnedFusedStage::FilterMap {
                    param: (*param).to_string(),
                    body: (*body).clone(),
                    opt_ty: opt_ty.clone(),
                },
                FusedStage::ZipWithIndex { pair_sid, elem_ty } => OwnedFusedStage::ZipWithIndex {
                    pair_sid: *pair_sid,
                    elem_ty: *elem_ty,
                },
                FusedStage::Scan {
                    acc_param,
                    elem_param,
                    body,
                    ..
                } => OwnedFusedStage::Scan {
                    acc_param: (*acc_param).to_string(),
                    elem_param: (*elem_param).to_string(),
                    body: (*body).clone(),
                },
                FusedStage::TakeWhile { param, pred } => OwnedFusedStage::TakeWhile {
                    param: (*param).to_string(),
                    pred: (*pred).clone(),
                },
                FusedStage::SkipWhile { param, pred } => OwnedFusedStage::SkipWhile {
                    param: (*param).to_string(),
                    pred: (*pred).clone(),
                },
                FusedStage::Take { .. } => OwnedFusedStage::Take,
                FusedStage::Drop { .. } => OwnedFusedStage::Drop,
                FusedStage::StepBy { .. } => OwnedFusedStage::StepBy,
                _ => unreachable!("unsupported stage in recipe consumer"),
            };
            recipe.stages.push(PreLoweredStage {
                stage: owned,
                state,
                use_captured: false,
            });
        }

        let stop_bb = self.new_block();
        let exit_bb = self.new_block();

        // Initialize sink state (preserving `VecWithCapacity` on exact-size bounded `scan` -> `collect`).
        let mut fold_until_acc: Option<FoldUntilAcc> = None;
        let mut ord_best_state: Option<(LocalId, Option<LocalId>)> = None;
        let mut pos_counter: Option<LocalId> = None;
        let mut nth_target: Option<LocalId> = None;
        let (sink_acc, sink_res) = match &sink {
            FusedSink::ToVec { elem_ir_ty } => {
                let out = self.new_local(IrType::VecPtr);
                let exact_size_known = recipe.stages.iter().all(|ps| {
                    matches!(
                        ps.stage,
                        OwnedFusedStage::Map { .. }
                            | OwnedFusedStage::ZipWithIndex { .. }
                            | OwnedFusedStage::Scan { .. }
                            | OwnedFusedStage::Take
                            | OwnedFusedStage::Drop
                    )
                });
                let known_src_len = match &recipe.source {
                    PreLoweredSource::Init(init) => init.known_src_len,
                    PreLoweredSource::Unfold { .. } => None,
                };
                if exact_size_known && let Some(mut cap) = known_src_len {
                    for ps in &recipe.stages {
                        match (&ps.stage, ps.state) {
                            (OwnedFusedStage::Drop, StageState::DropRem(rem)) => {
                                let sub = self.new_local(IrType::I64);
                                self.emit(IrInst::BinOp {
                                    dst: sub,
                                    op: IrBinOp::Sub,
                                    operand_ty: IrType::I64,
                                    lhs: cap,
                                    rhs: rem,
                                });
                                cap = self.emit_clamp_non_neg_i64(sub);
                            }
                            (OwnedFusedStage::Take, StageState::TakeCounter(_, limit)) => {
                                cap = self.emit_min_i64(cap, limit);
                            }
                            _ => {}
                        }
                    }
                    self.emit(IrInst::VecWithCapacity {
                        dst: out,
                        elem_ty: *elem_ir_ty,
                        cap,
                    });
                } else {
                    self.emit(IrInst::VecNew {
                        dst: out,
                        elem_ty: *elem_ir_ty,
                    });
                }
                (None, Some(out))
            }
            FusedSink::Fold { init, .. } => {
                let acc_ty = self.module.lower_ty(&init.ty);
                let init_v = self.lower_expr(init);
                let acc = if acc_ty == IrType::Unit {
                    None
                } else {
                    let a = self.new_local(acc_ty);
                    if let Some(iv) = init_v {
                        self.emit(IrInst::Copy { dst: a, src: iv });
                    }
                    Some(a)
                };
                (acc, acc)
            }
            FusedSink::Sum { elem_ir_ty } => {
                let acc = match *elem_ir_ty {
                    IrType::F32 => {
                        let a = self.new_local(IrType::F32);
                        self.emit(IrInst::ConstF32 { dst: a, val: 0.0 });
                        a
                    }
                    IrType::F64 => {
                        let a = self.new_local(IrType::F64);
                        self.emit(IrInst::ConstF64 { dst: a, val: 0.0 });
                        a
                    }
                    IrType::BigIntPtr => {
                        let z = self.emit_c_i64(0);
                        let a = self.new_local(IrType::BigIntPtr);
                        self.emit(IrInst::BigIntFromI64 { dst: a, val: z });
                        a
                    }
                    other => self.emit_int_const(other, 0),
                };
                (Some(acc), Some(acc))
            }
            FusedSink::Product { elem_ir_ty } => {
                let acc = match *elem_ir_ty {
                    IrType::F32 => {
                        let a = self.new_local(IrType::F32);
                        self.emit(IrInst::ConstF32 { dst: a, val: 1.0 });
                        a
                    }
                    IrType::F64 => {
                        let a = self.new_local(IrType::F64);
                        self.emit(IrInst::ConstF64 { dst: a, val: 1.0 });
                        a
                    }
                    IrType::BigIntPtr => {
                        let one = self.emit_c_i64(1);
                        let a = self.new_local(IrType::BigIntPtr);
                        self.emit(IrInst::BigIntFromI64 { dst: a, val: one });
                        a
                    }
                    other => self.emit_int_const(other, 1),
                };
                (Some(acc), Some(acc))
            }
            FusedSink::Max { elem_ir_ty, .. } | FusedSink::Min { elem_ir_ty, .. } => {
                let has_best = self.new_local(IrType::Bool);
                self.emit(IrInst::ConstBool {
                    dst: has_best,
                    val: false,
                });
                let best = if *elem_ir_ty == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(*elem_ir_ty))
                };
                ord_best_state = Some((has_best, best));
                (None, None)
            }
            FusedSink::Count => {
                let acc = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst: acc, val: 0 });
                (Some(acc), Some(acc))
            }
            FusedSink::Each { .. } | FusedSink::Eachb { .. } => {
                fold_until_acc = Some(FoldUntilAcc::Unit);
                (None, None)
            }
            FusedSink::Foldb { init, .. } => {
                let acc = self.init_fold_until_acc(init);
                let res = match &acc {
                    FoldUntilAcc::Unit => None,
                    FoldUntilAcc::Single(a) => Some(*a),
                    FoldUntilAcc::ScalarStruct { .. } => None,
                };
                fold_until_acc = Some(acc);
                (res, res)
            }
            FusedSink::Find { opt_ty, .. } | FusedSink::FindMap { opt_ty, .. } => {
                let opt_ir = self.module.lower_ty(opt_ty);
                (None, Some(self.new_local(opt_ir)))
            }
            FusedSink::Position { opt_ty, .. } => {
                let opt_ir = self.module.lower_ty(opt_ty);
                let ctr = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst: ctr, val: 0 });
                pos_counter = Some(ctr);
                (None, Some(self.new_local(opt_ir)))
            }
            FusedSink::Nth { index, opt_ty } => {
                let opt_ir = self.module.lower_ty(opt_ty);
                let idx_val = self.lower_expr(index).expect("nth index");
                let idx_ty = self.module.lower_ty(&index.ty);
                let target = if idx_ty == IrType::Usize {
                    idx_val
                } else {
                    let t = self.new_local(IrType::Usize);
                    self.emit(IrInst::IntCast {
                        dst: t,
                        src: idx_val,
                        from_ty: idx_ty,
                        to_ty: IrType::Usize,
                    });
                    t
                };
                let ctr = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst: ctr, val: 0 });
                pos_counter = Some(ctr);
                nth_target = Some(target);
                (None, Some(self.new_local(opt_ir)))
            }
            FusedSink::Any { .. } => {
                let res = self.new_local(IrType::Bool);
                self.emit(IrInst::ConstBool {
                    dst: res,
                    val: false,
                });
                (None, Some(res))
            }
            FusedSink::All { .. } => {
                let res = self.new_local(IrType::Bool);
                self.emit(IrInst::ConstBool {
                    dst: res,
                    val: true,
                });
                (None, Some(res))
            }
            FusedSink::Scanb { .. } => unreachable!("scanb is lowered as a recipe stage"),
        };

        let pushed_vec_cleanup = match (&sink, sink_res) {
            (FusedSink::ToVec { elem_ir_ty }, Some(out_vec)) => {
                if let Some(elem_kind) = elem_ir_ty.rc_kind() {
                    self.loop_vec_cleanups.push((out_vec, elem_kind));
                    true
                } else {
                    false
                }
            }
            _ => false,
        };

        let sink_state = FusedSinkState {
            sink_acc,
            sink_res,
            fold_until_acc,
            ord_best_state,
            pos_counter,
            nth_target,
            count_wrapping: false,
        };

        let cond_bb = self.new_block();
        let body_bb = self.new_block();
        let next_bb = self.new_block();
        self.terminate(Terminator::Jump { target: cond_bb });

        self.cur_bb = cond_bb;
        let mut start_stage_idx = 0usize;
        let cur_elem = match &recipe.source {
            PreLoweredSource::Unfold {
                state_local,
                opt_eid,
                pair_sid,
                item_ty,
                step_param,
                step_body,
            } => {
                // Check-before-step: if `take(n)` immediately follows `unfold`, enforce `cur < limit`
                // BEFORE calling `step` so `take(0)` runs 0 steps and `take(5)` runs at most 5 steps.
                if let Some(ps0) = recipe.stages.first()
                    && let (OwnedFusedStage::Take, StageState::TakeCounter(cur_c, limit)) =
                        (&ps0.stage, ps0.state)
                {
                    let has_room = self.new_local(IrType::Bool);
                    self.emit(IrInst::BinOp {
                        dst: has_room,
                        op: IrBinOp::Lt,
                        operand_ty: IrType::I64,
                        lhs: cur_c,
                        rhs: limit,
                    });
                    let step_bb = self.new_block();
                    let stop_tk = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: has_room,
                        then_bb: step_bb,
                        else_bb: stop_tk,
                    });
                    self.cur_bb = stop_tk;
                    self.terminate(Terminator::Jump { target: stop_bb });
                    self.cur_bb = step_bb;
                    let one = self.new_local(IrType::I64);
                    self.emit(IrInst::ConstI64 { dst: one, val: 1 });
                    self.emit(IrInst::BinOp {
                        dst: cur_c,
                        op: IrBinOp::Add,
                        operand_ty: IrType::I64,
                        lhs: cur_c,
                        rhs: one,
                    });
                    start_stage_idx = 1;
                }
                let opt_val = self
                    .lower_recipe_callback(
                        step_body,
                        &[(step_param.as_str(), Some(*state_local))],
                        &recipe.captured_locals,
                        true,
                    )
                    .expect("unfold step returns Option");
                let tag = self.new_local(IrType::I32);
                self.emit(IrInst::EnumTag {
                    dst: tag,
                    enum_id: *opt_eid,
                    base: opt_val,
                });
                let some_tag = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: some_tag,
                    val: OPTION_TAG_SOME as i32,
                });
                let is_some = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: is_some,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: tag,
                    rhs: some_tag,
                });
                let none_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: is_some,
                    then_bb: body_bb,
                    else_bb: none_bb,
                });
                self.cur_bb = none_bb;
                self.terminate(Terminator::Jump { target: stop_bb });
                self.cur_bb = body_bb;
                let pair = self.new_local(IrType::StructPtr(*pair_sid));
                self.emit(IrInst::EnumPayloadGet {
                    dst: pair,
                    enum_id: *opt_eid,
                    tag: OPTION_TAG_SOME,
                    base: opt_val,
                    field_idx: 0,
                });
                let item_opt = if *item_ty == IrType::Unit {
                    None
                } else {
                    let it = self.new_local(*item_ty);
                    self.emit(IrInst::StructGet {
                        dst: it,
                        base: pair,
                        struct_id: *pair_sid,
                        field_idx: 0,
                    });
                    Some(it)
                };
                let state_ir = self.locals[state_local.0 as usize];
                if state_ir != IrType::Unit {
                    let next_s = self.new_local(state_ir);
                    self.emit(IrInst::StructGet {
                        dst: next_s,
                        base: pair,
                        struct_id: *pair_sid,
                        field_idx: 1,
                    });
                    self.emit(IrInst::Copy {
                        dst: *state_local,
                        src: next_s,
                    });
                }
                item_opt
            }
            PreLoweredSource::Init(init) => {
                let lt_op = if init.idx_ty.is_unsigned_int() {
                    IrBinOp::Ult
                } else {
                    IrBinOp::Lt
                };
                let le_op = if init.idx_ty.is_unsigned_int() {
                    IrBinOp::Ule
                } else {
                    IrBinOp::Le
                };
                if matches!(init.src_loop, SourceLoop::RangeFrom { .. }) {
                    self.terminate(Terminator::Jump { target: body_bb });
                } else {
                    let cmp_op = match &init.src_loop {
                        SourceLoop::Range {
                            inclusive: true, ..
                        } => le_op,
                        _ => lt_op,
                    };
                    let cond = self.new_local(IrType::Bool);
                    self.emit(IrInst::BinOp {
                        dst: cond,
                        op: cmp_op,
                        operand_ty: init.idx_ty,
                        lhs: init.idx_local,
                        rhs: init.bound_local,
                    });
                    self.terminate(Terminator::Branch {
                        cond,
                        then_bb: body_bb,
                        else_bb: stop_bb,
                    });
                }
                self.cur_bb = body_bb;
                self.emit_source_extract(&init.src_loop, init.idx_local, next_bb)
            }
        };

        self.emit_recipe_stage_chain(
            &recipe.stages[start_stage_idx..],
            &recipe.captured_locals,
            cur_elem,
            &sink,
            &sink_state,
            next_bb,
            stop_bb,
            exit_bb,
        );

        self.cur_bb = next_bb;
        match &recipe.source {
            PreLoweredSource::Unfold { .. } => {
                self.terminate(Terminator::Jump { target: cond_bb });
            }
            PreLoweredSource::Init(init) => {
                if matches!(
                    init.src_loop,
                    SourceLoop::Range {
                        inclusive: true,
                        ..
                    }
                ) {
                    let at_end = self.new_local(IrType::Bool);
                    self.emit(IrInst::BinOp {
                        dst: at_end,
                        op: IrBinOp::Eq,
                        operand_ty: init.idx_ty,
                        lhs: init.idx_local,
                        rhs: init.bound_local,
                    });
                    let end_bb = self.new_block();
                    let inc_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: at_end,
                        then_bb: end_bb,
                        else_bb: inc_bb,
                    });
                    self.cur_bb = end_bb;
                    self.terminate(Terminator::Jump { target: stop_bb });
                    self.cur_bb = inc_bb;
                }
                if let SourceLoop::StringChars { step_local, .. } = &init.src_loop {
                    self.emit(IrInst::BinOp {
                        dst: init.idx_local,
                        op: IrBinOp::Add,
                        operand_ty: IrType::I64,
                        lhs: init.idx_local,
                        rhs: *step_local,
                    });
                } else {
                    let one = self.emit_int_const(init.idx_ty, 1);
                    self.emit(IrInst::BinOp {
                        dst: init.idx_local,
                        op: IrBinOp::Add,
                        operand_ty: init.idx_ty,
                        lhs: init.idx_local,
                        rhs: one,
                    });
                }
                self.terminate(Terminator::Jump { target: cond_bb });
            }
        }

        if pushed_vec_cleanup {
            self.loop_vec_cleanups.pop();
        }

        self.cur_bb = stop_bb;
        if let FusedSink::Find { opt_ty, .. }
        | FusedSink::FindMap { opt_ty, .. }
        | FusedSink::Position { opt_ty, .. }
        | FusedSink::Nth { opt_ty, .. } = &sink
        {
            let opt_ir = self.module.lower_ty(opt_ty);
            let eid = match opt_ir {
                IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                _ => unreachable!("option sink returns Option"),
            };
            let res = sink_state.sink_res.expect("option sink res");
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: eid,
                tag: OPTION_TAG_NONE,
                payloads: vec![],
            });
        }
        self.terminate(Terminator::Jump { target: exit_bb });

        let final_bb = self.new_block();
        self.cur_bb = exit_bb;
        self.terminate(Terminator::Jump { target: final_bb });
        self.cur_bb = final_bb;

        if let FusedSink::Max { opt_ty, .. } | FusedSink::Min { opt_ty, .. } = &sink
            && let Some((has_best, best_opt)) = sink_state.ord_best_state
        {
            let opt_ir = self.module.lower_ty(opt_ty);
            let eid = match opt_ir {
                IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                _ => unreachable!("max/min returns Option"),
            };
            let res = self.new_local(opt_ir);
            let some_bb = self.new_block();
            let none_bb = self.new_block();
            let join_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: has_best,
                then_bb: some_bb,
                else_bb: none_bb,
            });
            self.cur_bb = some_bb;
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: eid,
                tag: OPTION_TAG_SOME,
                payloads: best_opt.into_iter().collect(),
            });
            self.terminate(Terminator::Jump { target: join_bb });
            self.cur_bb = none_bb;
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: eid,
                tag: OPTION_TAG_NONE,
                payloads: vec![],
            });
            self.terminate(Terminator::Jump { target: join_bb });
            self.cur_bb = join_bb;
            return Some(res);
        }

        if let Some(FoldUntilAcc::ScalarStruct { struct_id, fields }) = sink_state.fold_until_acc {
            let res = self.new_local(IrType::StructPtr(struct_id));
            self.emit(IrInst::StructNew {
                dst: res,
                struct_id,
                fields,
            });
            return Some(res);
        }

        if res_ir_ty == IrType::Unit {
            None
        } else {
            sink_state.sink_res
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_recipe_stage_chain(
        &mut self,
        stages: &[PreLoweredStage],
        captured_locals: &HashMap<String, LocalId>,
        mut cur_elem: Option<LocalId>,
        sink: &FusedSink<'_>,
        sink_state: &FusedSinkState,
        next_bb: BlockId,
        stop_bb: BlockId,
        exit_bb: BlockId,
    ) {
        let prev_guard_skip = self.guard_skip_bb;
        self.guard_skip_bb = Some(next_bb);
        let mut si = 0usize;
        while si < stages.len() {
            let ps = &stages[si];
            match (&ps.stage, ps.state) {
                (OwnedFusedStage::Map { param, body }, _) => {
                    cur_elem = self.lower_recipe_callback(
                        body,
                        &[(param.as_str(), cur_elem)],
                        captured_locals,
                        ps.use_captured,
                    );
                }
                (OwnedFusedStage::Filter { param, pred }, _) => {
                    let keep = self
                        .lower_recipe_callback(
                            pred,
                            &[(param.as_str(), cur_elem)],
                            captured_locals,
                            ps.use_captured,
                        )
                        .expect("filter pred");
                    let cont_bb = self.new_block();
                    let skip_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: keep,
                        then_bb: cont_bb,
                        else_bb: skip_bb,
                    });
                    self.cur_bb = skip_bb;
                    self.terminate(Terminator::Jump { target: next_bb });
                    self.cur_bb = cont_bb;
                }
                (
                    OwnedFusedStage::FilterMap {
                        param,
                        body,
                        opt_ty,
                    },
                    _,
                ) => {
                    let opt_val = self
                        .lower_recipe_callback(
                            body,
                            &[(param.as_str(), cur_elem)],
                            captured_locals,
                            ps.use_captured,
                        )
                        .expect("filter_map returns Option");
                    let opt_ir = self.module.lower_ty(opt_ty);
                    let opt_eid = match opt_ir {
                        IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                        _ => unreachable!("filter_map returns Option"),
                    };
                    let tag = self.new_local(IrType::I32);
                    self.emit(IrInst::EnumTag {
                        dst: tag,
                        enum_id: opt_eid,
                        base: opt_val,
                    });
                    let some_tag = self.new_local(IrType::I32);
                    self.emit(IrInst::ConstI32 {
                        dst: some_tag,
                        val: OPTION_TAG_SOME as i32,
                    });
                    let is_some = self.new_local(IrType::Bool);
                    self.emit(IrInst::BinOp {
                        dst: is_some,
                        op: IrBinOp::Eq,
                        operand_ty: IrType::I32,
                        lhs: tag,
                        rhs: some_tag,
                    });
                    let cont_bb = self.new_block();
                    let skip_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: is_some,
                        then_bb: cont_bb,
                        else_bb: skip_bb,
                    });
                    self.cur_bb = skip_bb;
                    self.terminate(Terminator::Jump { target: next_bb });
                    self.cur_bb = cont_bb;
                    let inner_ir = match opt_ty {
                        Ty::Option(inner) => self.module.lower_ty(inner),
                        _ => IrType::I64,
                    };
                    cur_elem = if inner_ir == IrType::Unit {
                        None
                    } else {
                        let v = self.new_local(inner_ir);
                        self.emit(IrInst::EnumPayloadGet {
                            dst: v,
                            enum_id: opt_eid,
                            tag: OPTION_TAG_SOME,
                            base: opt_val,
                            field_idx: 0,
                        });
                        Some(v)
                    };
                }
                (
                    OwnedFusedStage::ZipWithIndex { pair_sid, elem_ty },
                    StageState::EnumIdx(idx_l),
                ) => {
                    let mut fields = Vec::new();
                    if *elem_ty != IrType::Unit
                        && let Some(el) = cur_elem
                    {
                        fields.push(el);
                    }
                    let cur_idx = self.new_local(IrType::Usize);
                    self.emit(IrInst::Copy {
                        dst: cur_idx,
                        src: idx_l,
                    });
                    fields.push(cur_idx);
                    let one = self.new_local(IrType::Usize);
                    self.emit(IrInst::ConstUsize { dst: one, val: 1 });
                    self.emit(IrInst::BinOp {
                        dst: idx_l,
                        op: IrBinOp::Add,
                        operand_ty: IrType::Usize,
                        lhs: idx_l,
                        rhs: one,
                    });
                    let pair = self.new_local(IrType::StructPtr(*pair_sid));
                    self.emit(IrInst::StructNew {
                        dst: pair,
                        struct_id: *pair_sid,
                        fields,
                    });
                    cur_elem = Some(pair);
                }
                (
                    OwnedFusedStage::Scan {
                        acc_param,
                        elem_param,
                        body,
                    },
                    StageState::ScanAcc(acc_local),
                ) => {
                    // Check-before-step: if `take(n)` immediately follows `scan`, enforce `cur < limit`
                    // BEFORE invoking the `scan` callback so `take(0)` runs 0 steps and `take(5)` runs at most 5.
                    let mut skip_next_take = false;
                    if let Some(next_ps) = stages.get(si + 1)
                        && let (OwnedFusedStage::Take, StageState::TakeCounter(cur_c, limit)) =
                            (&next_ps.stage, next_ps.state)
                    {
                        let has_room = self.new_local(IrType::Bool);
                        self.emit(IrInst::BinOp {
                            dst: has_room,
                            op: IrBinOp::Lt,
                            operand_ty: IrType::I64,
                            lhs: cur_c,
                            rhs: limit,
                        });
                        let cont_bb = self.new_block();
                        let tk_stop_bb = self.new_block();
                        self.terminate(Terminator::Branch {
                            cond: has_room,
                            then_bb: cont_bb,
                            else_bb: tk_stop_bb,
                        });
                        self.cur_bb = tk_stop_bb;
                        self.terminate(Terminator::Jump { target: stop_bb });
                        self.cur_bb = cont_bb;
                        let one = self.new_local(IrType::I64);
                        self.emit(IrInst::ConstI64 { dst: one, val: 1 });
                        self.emit(IrInst::BinOp {
                            dst: cur_c,
                            op: IrBinOp::Add,
                            operand_ty: IrType::I64,
                            lhs: cur_c,
                            rhs: one,
                        });
                        skip_next_take = true;
                    }
                    let next_state = self.lower_recipe_callback(
                        body,
                        &[
                            (acc_param.as_str(), Some(acc_local)),
                            (elem_param.as_str(), cur_elem),
                        ],
                        captured_locals,
                        ps.use_captured,
                    );
                    if let Some(ns) = next_state {
                        self.emit(IrInst::Copy {
                            dst: acc_local,
                            src: ns,
                        });
                        cur_elem = Some(acc_local);
                    } else {
                        cur_elem = None;
                    }
                    if skip_next_take {
                        si += 1;
                    }
                }
                (
                    OwnedFusedStage::Scanb {
                        acc_param,
                        elem_param,
                        body,
                    },
                    StageState::ScanAcc(acc_local),
                ) => {
                    let cont_bb = self.new_block();
                    let sb_stop_bb = self.new_block();
                    let acc = FoldUntilAcc::Single(acc_local);
                    let saved_scopes = if ps.use_captured {
                        Some(std::mem::replace(
                            &mut self.scopes,
                            vec![captured_locals.clone()],
                        ))
                    } else {
                        None
                    };
                    self.push_scope();
                    self.bind_var(acc_param.clone(), acc_local);
                    if let Some(el) = cur_elem {
                        self.bind_var(elem_param.clone(), el);
                    }
                    let prev_guard = self.guard_skip_bb;
                    self.guard_skip_bb = Some(next_bb);
                    self.return_targets.push(ReturnTarget::StepExit {
                        acc: acc.clone(),
                        cont_bb,
                        stop_bb: sb_stop_bb,
                    });
                    self.lower_step_tail_block(body, &acc, cont_bb, sb_stop_bb);
                    self.return_targets.pop();
                    self.guard_skip_bb = prev_guard;
                    self.pop_scope();
                    if let Some(saved) = saved_scopes {
                        self.scopes = saved;
                    }
                    // `Continue`: pass updated `acc_local` downstream, looping back to `next_bb`.
                    self.cur_bb = cont_bb;
                    self.emit_recipe_stage_chain(
                        &stages[si + 1..],
                        captured_locals,
                        Some(acc_local),
                        sink,
                        sink_state,
                        next_bb,
                        stop_bb,
                        exit_bb,
                    );
                    // `Stop(last_state)`: emit `last_state` downstream, then stop immediately (`stop_bb`).
                    self.cur_bb = sb_stop_bb;
                    self.emit_recipe_stage_chain(
                        &stages[si + 1..],
                        captured_locals,
                        Some(acc_local),
                        sink,
                        sink_state,
                        stop_bb,
                        stop_bb,
                        exit_bb,
                    );
                    self.guard_skip_bb = prev_guard_skip;
                    return;
                }
                (OwnedFusedStage::TakeWhile { param, pred }, _) => {
                    let keep = self
                        .lower_recipe_callback(
                            pred,
                            &[(param.as_str(), cur_elem)],
                            captured_locals,
                            ps.use_captured,
                        )
                        .expect("take_while pred");
                    let cont_bb = self.new_block();
                    let tw_stop_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: keep,
                        then_bb: cont_bb,
                        else_bb: tw_stop_bb,
                    });
                    self.cur_bb = tw_stop_bb;
                    self.terminate(Terminator::Jump { target: stop_bb });
                    self.cur_bb = cont_bb;
                }
                (OwnedFusedStage::SkipWhile { param, pred }, StageState::SkipFlag(flag)) => {
                    let check_pred_bb = self.new_block();
                    let skip_bb = self.new_block();
                    let clear_flag_bb = self.new_block();
                    let cont_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: flag,
                        then_bb: check_pred_bb,
                        else_bb: cont_bb,
                    });
                    self.cur_bb = check_pred_bb;
                    let still_skip = self
                        .lower_recipe_callback(
                            pred,
                            &[(param.as_str(), cur_elem)],
                            captured_locals,
                            ps.use_captured,
                        )
                        .expect("skip_while pred");
                    self.terminate(Terminator::Branch {
                        cond: still_skip,
                        then_bb: skip_bb,
                        else_bb: clear_flag_bb,
                    });
                    self.cur_bb = skip_bb;
                    self.terminate(Terminator::Jump { target: next_bb });
                    self.cur_bb = clear_flag_bb;
                    self.emit(IrInst::ConstBool {
                        dst: flag,
                        val: false,
                    });
                    self.terminate(Terminator::Jump { target: cont_bb });
                    self.cur_bb = cont_bb;
                }
                (OwnedFusedStage::Take, StageState::TakeCounter(cur_c, limit)) => {
                    let has_room = self.new_local(IrType::Bool);
                    self.emit(IrInst::BinOp {
                        dst: has_room,
                        op: IrBinOp::Lt,
                        operand_ty: IrType::I64,
                        lhs: cur_c,
                        rhs: limit,
                    });
                    let cont_bb = self.new_block();
                    let tk_stop_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: has_room,
                        then_bb: cont_bb,
                        else_bb: tk_stop_bb,
                    });
                    self.cur_bb = tk_stop_bb;
                    self.terminate(Terminator::Jump { target: stop_bb });
                    self.cur_bb = cont_bb;
                    let one = self.new_local(IrType::I64);
                    self.emit(IrInst::ConstI64 { dst: one, val: 1 });
                    self.emit(IrInst::BinOp {
                        dst: cur_c,
                        op: IrBinOp::Add,
                        operand_ty: IrType::I64,
                        lhs: cur_c,
                        rhs: one,
                    });
                }
                (OwnedFusedStage::Drop, StageState::DropRem(rem)) => {
                    let zero = self.new_local(IrType::I64);
                    self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
                    let should_drop = self.new_local(IrType::Bool);
                    self.emit(IrInst::BinOp {
                        dst: should_drop,
                        op: IrBinOp::Gt,
                        operand_ty: IrType::I64,
                        lhs: rem,
                        rhs: zero,
                    });
                    let drop_bb = self.new_block();
                    let cont_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: should_drop,
                        then_bb: drop_bb,
                        else_bb: cont_bb,
                    });
                    self.cur_bb = drop_bb;
                    let one = self.new_local(IrType::I64);
                    self.emit(IrInst::ConstI64 { dst: one, val: 1 });
                    self.emit(IrInst::BinOp {
                        dst: rem,
                        op: IrBinOp::Sub,
                        operand_ty: IrType::I64,
                        lhs: rem,
                        rhs: one,
                    });
                    self.terminate(Terminator::Jump { target: next_bb });
                    self.cur_bb = cont_bb;
                }
                (OwnedFusedStage::StepBy, StageState::StepBy(step_u, rem)) => {
                    let zero = self.new_local(IrType::Usize);
                    self.emit(IrInst::ConstUsize { dst: zero, val: 0 });
                    let emit_now = self.new_local(IrType::Bool);
                    self.emit(IrInst::BinOp {
                        dst: emit_now,
                        op: IrBinOp::Eq,
                        operand_ty: IrType::Usize,
                        lhs: rem,
                        rhs: zero,
                    });
                    let yield_bb = self.new_block();
                    let skip_bb = self.new_block();
                    self.terminate(Terminator::Branch {
                        cond: emit_now,
                        then_bb: yield_bb,
                        else_bb: skip_bb,
                    });
                    self.cur_bb = skip_bb;
                    let one = self.new_local(IrType::Usize);
                    self.emit(IrInst::ConstUsize { dst: one, val: 1 });
                    self.emit(IrInst::BinOp {
                        dst: rem,
                        op: IrBinOp::Sub,
                        operand_ty: IrType::Usize,
                        lhs: rem,
                        rhs: one,
                    });
                    self.terminate(Terminator::Jump { target: next_bb });
                    self.cur_bb = yield_bb;
                    let one2 = self.new_local(IrType::Usize);
                    self.emit(IrInst::ConstUsize { dst: one2, val: 1 });
                    self.emit(IrInst::BinOp {
                        dst: rem,
                        op: IrBinOp::Sub,
                        operand_ty: IrType::Usize,
                        lhs: step_u,
                        rhs: one2,
                    });
                }
                _ => {}
            }
            si += 1;
        }

        self.emit_sink(sink, sink_state, cur_elem, next_bb, exit_bb);
        self.guard_skip_bb = prev_guard_skip;
    }

    fn emit_fused_loop(
        &mut self,
        source: &TypedExpr,
        stages: &[FusedStage<'_>],
        sink: FusedSink<'_>,
        res_ir_ty: IrType,
        reversed: bool,
    ) -> Option<LocalId> {
        let stop_bb = self.new_block();
        let exit_bb = self.new_block();

        let is_direct_single = !matches!(
            &source.kind,
            TypedExprKind::Traversal(
                TypedTraversal::Chain { .. }
                    | TypedTraversal::Zip { .. }
                    | TypedTraversal::Cartesian { .. }
                    | TypedTraversal::GridCoords { .. }
                    | TypedTraversal::GridEntries { .. }
            )
        ) && !stages
            .iter()
            .any(|s| matches!(s, FusedStage::FlatMap { .. } | FusedStage::Flatten { .. }));

        // Promote innermost `StepBy` on non-reversed finite `Range` (literal or dynamic) to true stride.
        // Evaluates and checks `step != 0` before remaining stages and before `source`, preserving exact order.
        let (peeled_step, eff_stages) = if is_direct_single
            && !reversed
            && matches!(source.ty, Ty::Range(_))
            && !matches!(source.kind, TypedExprKind::Traversal(_))
            && let Some(FusedStage::StepBy { step, span }) = stages.first()
        {
            let step_local =
                self.emit_step_by_nonzero_check(step, "step_by step must be non-zero", Some(*span));
            (Some(step_local), &stages[1..])
        } else {
            (None, stages)
        };

        // 1. Initialize top-level per-stage states (also runs `step_by == 0` trap check before loops).
        let stage_states = self.init_stage_states(eff_stages);
        let top_frame = [ConsumerFrame {
            stages: eff_stages,
            states: &stage_states,
            stop_bb,
        }];

        // 2. For a single direct source with no `FlatMap`/`Flatten`, initialize source BEFORE `ToVec`
        //    so `VecWithCapacity` can pre-size the output Vec to the exact known length.
        let pre_init = if is_direct_single {
            let allow_stack_view = !frames_escape_view(&top_frame, &sink);
            let mut init = self.init_source_loop(source, allow_stack_view);
            if let Some(step_local) = peeled_step {
                debug_assert!(matches!(init.src_loop, SourceLoop::Range { .. }));
                init.step_local = Some(step_local);
            }
            Some(init)
        } else {
            None
        };
        let known_src_len = pre_init.as_ref().and_then(|i| i.known_src_len);

        // 3. Initialize sink state / result local once before entering the stream(s).
        let mut fold_until_acc: Option<FoldUntilAcc> = None;
        let mut ord_best_state: Option<(LocalId, Option<LocalId>)> = None;
        let mut pos_counter: Option<LocalId> = None;
        let mut nth_target: Option<LocalId> = None;
        let (sink_acc, sink_res) = match &sink {
            FusedSink::ToVec { elem_ir_ty } => {
                let out = self.new_local(IrType::VecPtr);
                let exact_size_known = peeled_step.is_none()
                    && eff_stages.iter().all(|s| {
                        matches!(
                            s,
                            FusedStage::Map { .. }
                                | FusedStage::ZipWithIndex { .. }
                                | FusedStage::Scan { .. }
                                | FusedStage::Take { .. }
                                | FusedStage::Drop { .. }
                        )
                    });
                if exact_size_known && let Some(mut cap) = known_src_len {
                    for (st, state) in eff_stages.iter().zip(stage_states.iter()) {
                        match (st, state) {
                            (FusedStage::Drop { .. }, StageState::DropRem(rem)) => {
                                let sub = self.new_local(IrType::I64);
                                self.emit(IrInst::BinOp {
                                    dst: sub,
                                    op: IrBinOp::Sub,
                                    operand_ty: IrType::I64,
                                    lhs: cap,
                                    rhs: *rem,
                                });
                                cap = self.emit_clamp_non_neg_i64(sub);
                            }
                            (FusedStage::Take { .. }, StageState::TakeCounter(_, limit)) => {
                                cap = self.emit_min_i64(cap, *limit);
                            }
                            _ => {}
                        }
                    }
                    self.emit(IrInst::VecWithCapacity {
                        dst: out,
                        elem_ty: *elem_ir_ty,
                        cap,
                    });
                } else {
                    self.emit(IrInst::VecNew {
                        dst: out,
                        elem_ty: *elem_ir_ty,
                    });
                }
                (None, Some(out))
            }
            FusedSink::Fold { init, .. } => {
                let acc_ty = self.module.lower_ty(&init.ty);
                let init_v = self.lower_expr(init);
                let acc = if acc_ty == IrType::Unit {
                    None
                } else {
                    let a = self.new_local(acc_ty);
                    if let Some(iv) = init_v {
                        self.emit(IrInst::Copy { dst: a, src: iv });
                    }
                    Some(a)
                };
                (acc, acc)
            }
            FusedSink::Sum { elem_ir_ty } => {
                let acc = match *elem_ir_ty {
                    IrType::F32 => {
                        let a = self.new_local(IrType::F32);
                        self.emit(IrInst::ConstF32 { dst: a, val: 0.0 });
                        a
                    }
                    IrType::F64 => {
                        let a = self.new_local(IrType::F64);
                        self.emit(IrInst::ConstF64 { dst: a, val: 0.0 });
                        a
                    }
                    IrType::BigIntPtr => {
                        let z = self.emit_c_i64(0);
                        let a = self.new_local(IrType::BigIntPtr);
                        self.emit(IrInst::BigIntFromI64 { dst: a, val: z });
                        a
                    }
                    other => self.emit_int_const(other, 0),
                };
                (Some(acc), Some(acc))
            }
            FusedSink::Product { elem_ir_ty } => {
                let acc = match *elem_ir_ty {
                    IrType::F32 => {
                        let a = self.new_local(IrType::F32);
                        self.emit(IrInst::ConstF32 { dst: a, val: 1.0 });
                        a
                    }
                    IrType::F64 => {
                        let a = self.new_local(IrType::F64);
                        self.emit(IrInst::ConstF64 { dst: a, val: 1.0 });
                        a
                    }
                    IrType::BigIntPtr => {
                        let one = self.emit_c_i64(1);
                        let a = self.new_local(IrType::BigIntPtr);
                        self.emit(IrInst::BigIntFromI64 { dst: a, val: one });
                        a
                    }
                    other => self.emit_int_const(other, 1),
                };
                (Some(acc), Some(acc))
            }
            FusedSink::Max { elem_ir_ty, .. } | FusedSink::Min { elem_ir_ty, .. } => {
                let has_best = self.new_local(IrType::Bool);
                self.emit(IrInst::ConstBool {
                    dst: has_best,
                    val: false,
                });
                let best = if *elem_ir_ty == IrType::Unit {
                    None
                } else {
                    Some(self.new_local(*elem_ir_ty))
                };
                ord_best_state = Some((has_best, best));
                (None, None)
            }
            FusedSink::Count => {
                let acc = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst: acc, val: 0 });
                (Some(acc), Some(acc))
            }
            FusedSink::Each { .. } | FusedSink::Eachb { .. } => (None, None),
            FusedSink::Foldb { init, .. } => {
                let acc = self.init_fold_until_acc(init);
                fold_until_acc = Some(acc);
                (None, None)
            }
            FusedSink::Scanb {
                init, elem_ir_ty, ..
            } => {
                let acc_ty = self.module.lower_ty(&init.ty);
                let init_v = self.lower_expr(init);
                let acc = if acc_ty == IrType::Unit {
                    FoldUntilAcc::Unit
                } else {
                    let a = self.new_local(acc_ty);
                    if let Some(iv) = init_v {
                        self.emit(IrInst::Copy { dst: a, src: iv });
                    }
                    FoldUntilAcc::Single(a)
                };
                fold_until_acc = Some(acc);
                let out = self.new_local(IrType::VecPtr);
                self.emit(IrInst::VecNew {
                    dst: out,
                    elem_ty: *elem_ir_ty,
                });
                (None, Some(out))
            }
            FusedSink::Find { opt_ty, .. } | FusedSink::FindMap { opt_ty, .. } => {
                let opt_ir = self.module.lower_ty(opt_ty);
                let res = self.new_local(opt_ir);
                (None, Some(res))
            }
            FusedSink::Position { opt_ty, .. } => {
                let opt_ir = self.module.lower_ty(opt_ty);
                let res = self.new_local(opt_ir);
                let ctr = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst: ctr, val: 0 });
                pos_counter = Some(ctr);
                (None, Some(res))
            }
            FusedSink::Nth { index, opt_ty } => {
                let opt_ir = self.module.lower_ty(opt_ty);
                let res = self.new_local(opt_ir);
                let idx_val = self.lower_expr(index).expect("nth index");
                let idx_ty = self.module.lower_ty(&index.ty);
                let target = if idx_ty == IrType::Usize {
                    idx_val
                } else {
                    let t = self.new_local(IrType::Usize);
                    self.emit(IrInst::IntCast {
                        dst: t,
                        src: idx_val,
                        from_ty: idx_ty,
                        to_ty: IrType::Usize,
                    });
                    t
                };
                let ctr = self.new_local(IrType::Usize);
                self.emit(IrInst::ConstUsize { dst: ctr, val: 0 });
                pos_counter = Some(ctr);
                nth_target = Some(target);
                (None, Some(res))
            }
            FusedSink::Any { .. } => {
                let res = self.new_local(IrType::Bool);
                self.emit(IrInst::ConstBool {
                    dst: res,
                    val: false,
                });
                (None, Some(res))
            }
            FusedSink::All { .. } => {
                let res = self.new_local(IrType::Bool);
                self.emit(IrInst::ConstBool {
                    dst: res,
                    val: true,
                });
                (None, Some(res))
            }
        };

        let pushed_vec_cleanup = match (&sink, sink_res) {
            (
                FusedSink::ToVec { elem_ir_ty } | FusedSink::Scanb { elem_ir_ty, .. },
                Some(out_vec),
            ) => {
                if let Some(elem_kind) = elem_ir_ty.rc_kind() {
                    self.loop_vec_cleanups.push((out_vec, elem_kind));
                    true
                } else {
                    false
                }
            }
            _ => false,
        };

        let sink_state = FusedSinkState {
            sink_acc,
            sink_res,
            fold_until_acc,
            ord_best_state,
            pos_counter,
            nth_target,
            count_wrapping: matches!(sink, FusedSink::Count)
                && count_source_cannot_yield_u64_max(source, stages),
        };

        // 4. Emit the fused stream into the consumer pipeline.
        if let Some(init) = pre_init {
            self.emit_initialized_source_loop(
                init,
                reversed,
                &top_frame,
                &sink,
                &sink_state,
                stop_bb,
                exit_bb,
            );
        } else {
            self.emit_stream_into_consumer(
                source,
                reversed,
                &top_frame,
                &sink,
                &sink_state,
                stop_bb,
                exit_bb,
            );
        }

        if pushed_vec_cleanup {
            self.loop_vec_cleanups.pop();
        }

        // 5. `stop_bb`: reached on normal exhaustion or `Take`/`TakeWhile` stop without a sink match.
        //    For Option-returning short-circuit sinks, initialize `None` here (zero leaked None allocs!).
        self.cur_bb = stop_bb;
        if let FusedSink::Find { opt_ty, .. }
        | FusedSink::FindMap { opt_ty, .. }
        | FusedSink::Position { opt_ty, .. }
        | FusedSink::Nth { opt_ty, .. } = &sink
        {
            let opt_ir = self.module.lower_ty(opt_ty);
            let eid = match opt_ir {
                IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                _ => unreachable!("option sink returns Option"),
            };
            let res = sink_state.sink_res.expect("option sink res");
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: eid,
                tag: OPTION_TAG_NONE,
                payloads: vec![],
            });
        }
        self.terminate(Terminator::Jump { target: exit_bb });

        // Create a post-loop block with strictly higher BlockId than all loop blocks so LLVM's
        // stack-promotion/SROA pass recognizes post-loop materializations as non-loop allocations.
        let final_bb = self.new_block();
        self.cur_bb = exit_bb;
        self.terminate(Terminator::Jump { target: final_bb });
        self.cur_bb = final_bb;

        if let FusedSink::Max { opt_ty, .. } | FusedSink::Min { opt_ty, .. } = &sink
            && let Some((has_best, best_opt)) = sink_state.ord_best_state
        {
            let opt_ir = self.module.lower_ty(opt_ty);
            let eid = match opt_ir {
                IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                _ => unreachable!("max/min returns Option"),
            };
            let res = self.new_local(opt_ir);
            let some_bb = self.new_block();
            let none_bb = self.new_block();
            let done_bb = self.new_block();
            self.terminate(Terminator::Branch {
                cond: has_best,
                then_bb: some_bb,
                else_bb: none_bb,
            });

            self.cur_bb = some_bb;
            let payloads = best_opt.into_iter().collect();
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: eid,
                tag: OPTION_TAG_SOME,
                payloads,
            });
            self.terminate(Terminator::Jump { target: done_bb });

            self.cur_bb = none_bb;
            self.emit(IrInst::EnumNew {
                dst: res,
                enum_id: eid,
                tag: OPTION_TAG_NONE,
                payloads: vec![],
            });
            self.terminate(Terminator::Jump { target: done_bb });

            self.cur_bb = done_bb;
            return Some(res);
        }

        if matches!(sink, FusedSink::Foldb { .. })
            && let Some(acc) = sink_state.fold_until_acc
        {
            return match acc {
                FoldUntilAcc::Unit => None,
                FoldUntilAcc::Single(a) => Some(a),
                FoldUntilAcc::ScalarStruct { struct_id, fields } => {
                    let res = self.new_local(IrType::StructPtr(struct_id));
                    self.emit(IrInst::StructNew {
                        dst: res,
                        struct_id,
                        fields,
                    });
                    Some(res)
                }
            };
        }
        if res_ir_ty == IrType::Unit {
            None
        } else {
            sink_state.sink_res
        }
    }

    fn lower_converge(
        &mut self,
        init: &TypedExpr,
        max_steps: &TypedExpr,
        body: &TypedLambda,
        opt_ir_ty: IrType,
    ) -> Option<LocalId> {
        let state_ty = self.module.lower_ty(&init.ty);
        let init_val = self.lower_expr(init);
        let state_local = if state_ty == IrType::Unit {
            None
        } else {
            let s = self.new_local(state_ty);
            if let Some(iv) = init_val {
                self.emit(IrInst::Copy { dst: s, src: iv });
            }
            Some(s)
        };
        let limit = self.lower_expr(max_steps).expect("max_steps");
        let step_idx = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 {
            dst: step_idx,
            val: 0,
        });

        let opt_eid = match opt_ir_ty {
            IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
            _ => unreachable!("converge returns Option"),
        };
        let res = self.new_local(opt_ir_ty);
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: opt_eid,
            tag: OPTION_TAG_NONE,
            payloads: vec![],
        });

        let cond_bb = self.new_block();
        let body_bb = self.new_block();
        let stop_bb = self.new_block();
        let cont_bb = self.new_block();
        let exit_bb = self.new_block();

        self.terminate(Terminator::Jump { target: cond_bb });

        self.cur_bb = cond_bb;
        let cmp = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: cmp,
            op: IrBinOp::Lt,
            operand_ty: IrType::I64,
            lhs: step_idx,
            rhs: limit,
        });
        self.terminate(Terminator::Branch {
            cond: cmp,
            then_bb: body_bb,
            else_bb: exit_bb,
        });

        self.cur_bb = body_bb;
        self.push_scope();
        if let Some(s) = state_local {
            self.bind_var(body.params[0].0.clone(), s);
        }
        let step_val = self
            .lower_closure_block(&body.body)
            .expect("converge body returns Step");
        self.pop_scope();

        let step_ir = self.module.lower_ty(&body.body.ty);
        let step_eid = match step_ir {
            IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
            _ => unreachable!("Step lowers to enum"),
        };
        let tag = self.new_local(IrType::I32);
        self.emit(IrInst::EnumTag {
            dst: tag,
            enum_id: step_eid,
            base: step_val,
        });
        let stop_tag = self.new_local(IrType::I32);
        self.emit(IrInst::ConstI32 {
            dst: stop_tag,
            val: STEP_TAG_STOP as i32,
        });
        let is_stop = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: is_stop,
            op: IrBinOp::Eq,
            operand_ty: IrType::I32,
            lhs: tag,
            rhs: stop_tag,
        });
        self.terminate(Terminator::Branch {
            cond: is_stop,
            then_bb: stop_bb,
            else_bb: cont_bb,
        });

        self.cur_bb = stop_bb;
        let stop_payload_ty = match &body.body.ty {
            Ty::Step(r) => self.module.lower_ty(r),
            _ => IrType::I64,
        };
        let stop_val = self.new_local(stop_payload_ty);
        if stop_payload_ty != IrType::Unit {
            self.emit(IrInst::EnumPayloadGet {
                dst: stop_val,
                base: step_val,
                enum_id: step_eid,
                tag: STEP_TAG_STOP,
                field_idx: 0,
            });
        }
        self.emit(IrInst::EnumNew {
            dst: res,
            enum_id: opt_eid,
            tag: OPTION_TAG_SOME,
            payloads: vec![stop_val],
        });
        self.terminate(Terminator::Jump { target: exit_bb });

        self.cur_bb = cont_bb;
        if let Some(s) = state_local {
            let next_s = self.new_local(state_ty);
            self.emit(IrInst::EnumPayloadGet {
                dst: next_s,
                base: step_val,
                enum_id: step_eid,
                tag: STEP_TAG_CONTINUE,
                field_idx: 0,
            });
            self.emit(IrInst::Copy {
                dst: s,
                src: next_s,
            });
        }
        let one = self.new_local(IrType::I64);
        self.emit(IrInst::ConstI64 { dst: one, val: 1 });
        self.emit(IrInst::BinOp {
            dst: step_idx,
            op: IrBinOp::Add,
            operand_ty: IrType::I64,
            lhs: step_idx,
            rhs: one,
        });
        self.terminate(Terminator::Jump { target: cond_bb });

        self.cur_bb = exit_bb;
        Some(res)
    }

    fn lower_event_loop(
        &mut self,
        init: &TypedExpr,
        body: &TypedLambda,
        res_ir_ty: IrType,
    ) -> Option<LocalId> {
        let state_ty = self.module.lower_ty(&init.ty);
        let init_val = self.lower_expr(init);
        let state_local = if state_ty == IrType::Unit {
            None
        } else {
            let s = self.new_local(state_ty);
            if let Some(iv) = init_val {
                self.emit(IrInst::Copy { dst: s, src: iv });
            }
            Some(s)
        };

        let res = if res_ir_ty == IrType::Unit {
            None
        } else {
            Some(self.new_local(res_ir_ty))
        };

        let body_bb = self.new_block();
        let stop_bb = self.new_block();
        let cont_bb = self.new_block();
        let exit_bb = self.new_block();

        self.terminate(Terminator::Jump { target: body_bb });

        self.cur_bb = body_bb;
        self.push_scope();
        if let Some(s) = state_local {
            self.bind_var(body.params[0].0.clone(), s);
        }
        let step_val = self
            .lower_closure_block(&body.body)
            .expect("event_loop body returns Step");
        self.pop_scope();

        let step_ir = self.module.lower_ty(&body.body.ty);
        let step_eid = match step_ir {
            IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
            _ => unreachable!("Step lowers to enum"),
        };
        let tag = self.new_local(IrType::I32);
        self.emit(IrInst::EnumTag {
            dst: tag,
            enum_id: step_eid,
            base: step_val,
        });
        let stop_tag = self.new_local(IrType::I32);
        self.emit(IrInst::ConstI32 {
            dst: stop_tag,
            val: STEP_TAG_STOP as i32,
        });
        let is_stop = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: is_stop,
            op: IrBinOp::Eq,
            operand_ty: IrType::I32,
            lhs: tag,
            rhs: stop_tag,
        });
        self.terminate(Terminator::Branch {
            cond: is_stop,
            then_bb: stop_bb,
            else_bb: cont_bb,
        });

        self.cur_bb = stop_bb;
        if let Some(r_local) = res {
            let stop_val = self.new_local(res_ir_ty);
            self.emit(IrInst::EnumPayloadGet {
                dst: stop_val,
                base: step_val,
                enum_id: step_eid,
                tag: STEP_TAG_STOP,
                field_idx: 0,
            });
            self.emit(IrInst::Copy {
                dst: r_local,
                src: stop_val,
            });
        }
        self.terminate(Terminator::Jump { target: exit_bb });

        self.cur_bb = cont_bb;
        if let Some(s) = state_local {
            let next_s = self.new_local(state_ty);
            self.emit(IrInst::EnumPayloadGet {
                dst: next_s,
                base: step_val,
                enum_id: step_eid,
                tag: STEP_TAG_CONTINUE,
                field_idx: 0,
            });
            self.emit(IrInst::Copy {
                dst: s,
                src: next_s,
            });
        }
        self.terminate(Terminator::Jump { target: body_bb });

        self.cur_bb = exit_bb;
        res
    }

    fn lower_checked_narrow(
        &mut self,
        src: LocalId,
        from_ty: IrType,
        to_ty: IrType,
        opt_eid: EnumId,
        dst: LocalId,
    ) {
        let some_bb = self.new_block();
        let none_bb = self.new_block();
        let join_bb = self.new_block();

        match (from_ty, to_ty) {
            (IrType::I64, IrType::I32) => {
                let lo = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: lo,
                    val: i32::MIN as i64,
                });
                let hi = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 {
                    dst: hi,
                    val: i32::MAX as i64,
                });
                self.emit_range_branch(
                    src,
                    IrType::I64,
                    lo,
                    IrBinOp::Ge,
                    hi,
                    IrBinOp::Le,
                    some_bb,
                    none_bb,
                );
            }
            (IrType::I64, IrType::U64) => {
                let zero = self.new_local(IrType::I64);
                self.emit(IrInst::ConstI64 { dst: zero, val: 0 });
                let cond = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: cond,
                    op: IrBinOp::Ge,
                    operand_ty: IrType::I64,
                    lhs: src,
                    rhs: zero,
                });
                self.terminate(Terminator::Branch {
                    cond,
                    then_bb: some_bb,
                    else_bb: none_bb,
                });
            }
            (IrType::U64, IrType::I64) => {
                let max = self.new_local(IrType::U64);
                self.emit(IrInst::ConstU64 {
                    dst: max,
                    val: i64::MAX as u64,
                });
                let cond = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: cond,
                    op: IrBinOp::Ule,
                    operand_ty: IrType::U64,
                    lhs: src,
                    rhs: max,
                });
                self.terminate(Terminator::Branch {
                    cond,
                    then_bb: some_bb,
                    else_bb: none_bb,
                });
            }
            (IrType::F64, IrType::I64) => {
                let lo = self.new_local(IrType::F64);
                self.emit(IrInst::ConstF64 {
                    dst: lo,
                    val: -9223372036854775808.0_f64,
                });
                let hi = self.new_local(IrType::F64);
                self.emit(IrInst::ConstF64 {
                    dst: hi,
                    val: 9223372036854775808.0_f64,
                });
                self.emit_range_branch(
                    src,
                    IrType::F64,
                    lo,
                    IrBinOp::Ge,
                    hi,
                    IrBinOp::Lt,
                    some_bb,
                    none_bb,
                );
            }
            (IrType::F64, IrType::I32) => {
                let lo = self.new_local(IrType::F64);
                self.emit(IrInst::ConstF64 {
                    dst: lo,
                    val: i32::MIN as f64,
                });
                let hi = self.new_local(IrType::F64);
                self.emit(IrInst::ConstF64 {
                    dst: hi,
                    val: i32::MAX as f64,
                });
                self.emit_range_branch(
                    src,
                    IrType::F64,
                    lo,
                    IrBinOp::Ge,
                    hi,
                    IrBinOp::Le,
                    some_bb,
                    none_bb,
                );
            }
            (IrType::F64, IrType::F32) => {
                let lo = self.new_local(IrType::F64);
                self.emit(IrInst::ConstF64 {
                    dst: lo,
                    val: -(f32::MAX as f64),
                });
                let hi = self.new_local(IrType::F64);
                self.emit(IrInst::ConstF64 {
                    dst: hi,
                    val: f32::MAX as f64,
                });
                self.emit_range_branch(
                    src,
                    IrType::F64,
                    lo,
                    IrBinOp::Ge,
                    hi,
                    IrBinOp::Le,
                    some_bb,
                    none_bb,
                );
            }
            (IrType::F32, IrType::I32) => {
                let lo = self.new_local(IrType::F32);
                self.emit(IrInst::ConstF32 {
                    dst: lo,
                    val: -2147483648.0_f32,
                });
                let hi = self.new_local(IrType::F32);
                self.emit(IrInst::ConstF32 {
                    dst: hi,
                    val: 2147483648.0_f32,
                });
                self.emit_range_branch(
                    src,
                    IrType::F32,
                    lo,
                    IrBinOp::Ge,
                    hi,
                    IrBinOp::Lt,
                    some_bb,
                    none_bb,
                );
            }
            _ => {
                self.terminate(Terminator::Jump { target: none_bb });
            }
        }

        self.cur_bb = some_bb;
        let narrowed = self.new_local(to_ty);
        self.emit(IrInst::NarrowCast {
            dst: narrowed,
            src,
            from_ty,
            to_ty,
        });
        self.emit(IrInst::EnumNew {
            dst,
            enum_id: opt_eid,
            tag: OPTION_TAG_SOME,
            payloads: vec![narrowed],
        });
        self.terminate(Terminator::Jump { target: join_bb });

        self.cur_bb = none_bb;
        self.emit(IrInst::EnumNew {
            dst,
            enum_id: opt_eid,
            tag: OPTION_TAG_NONE,
            payloads: vec![],
        });
        self.terminate(Terminator::Jump { target: join_bb });

        self.cur_bb = join_bb;
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_range_branch(
        &mut self,
        src: LocalId,
        ty: IrType,
        lo: LocalId,
        lo_op: IrBinOp,
        hi: LocalId,
        hi_op: IrBinOp,
        on_ok: BlockId,
        on_fail: BlockId,
    ) {
        let cond_lo = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: cond_lo,
            op: lo_op,
            operand_ty: ty,
            lhs: src,
            rhs: lo,
        });
        let hi_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: cond_lo,
            then_bb: hi_bb,
            else_bb: on_fail,
        });

        self.cur_bb = hi_bb;
        let cond_hi = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: cond_hi,
            op: hi_op,
            operand_ty: ty,
            lhs: src,
            rhs: hi,
        });
        self.terminate(Terminator::Branch {
            cond: cond_hi,
            then_bb: on_ok,
            else_bb: on_fail,
        });
    }

    fn lower_pattern_test(
        &mut self,
        pat: &TypedPattern,
        val: Option<LocalId>,
        val_ty: IrType,
        on_match: BlockId,
        on_fail: BlockId,
    ) {
        match &pat.kind {
            TypedPatternKind::Wildcard | TypedPatternKind::Unit => {
                self.terminate(Terminator::Jump { target: on_match });
            }
            TypedPatternKind::Var(name) => {
                if let Some(v) = val {
                    self.bind_var(name.clone(), v);
                }
                self.terminate(Terminator::Jump { target: on_match });
            }
            TypedPatternKind::IntLit(n) => {
                let v = val.expect("int scrutinee");
                let lit = self.emit_int_const(val_ty, *n);
                let cond = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: cond,
                    op: IrBinOp::Eq,
                    operand_ty: val_ty,
                    lhs: v,
                    rhs: lit,
                });
                self.terminate(Terminator::Branch {
                    cond,
                    then_bb: on_match,
                    else_bb: on_fail,
                });
            }
            TypedPatternKind::BoolLit(b) => {
                let v = val.expect("bool scrutinee");
                let lit = self.new_local(IrType::Bool);
                self.emit(IrInst::ConstBool { dst: lit, val: *b });
                let cond = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: cond,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::Bool,
                    lhs: v,
                    rhs: lit,
                });
                self.terminate(Terminator::Branch {
                    cond,
                    then_bb: on_match,
                    else_bb: on_fail,
                });
            }
            TypedPatternKind::CharLit(c) => {
                let v = val.expect("char scrutinee");
                let lit = self.new_local(IrType::I32);
                self.emit(IrInst::ConstI32 {
                    dst: lit,
                    val: *c as i32,
                });
                let cond = self.new_local(IrType::Bool);
                self.emit(IrInst::BinOp {
                    dst: cond,
                    op: IrBinOp::Eq,
                    operand_ty: IrType::I32,
                    lhs: v,
                    rhs: lit,
                });
                self.terminate(Terminator::Branch {
                    cond,
                    then_bb: on_match,
                    else_bb: on_fail,
                });
            }
            TypedPatternKind::StringLit(s) => {
                let v = val.expect("string scrutinee");
                let str_id = self.module.intern_string(s);
                let lit = self.new_local(IrType::StringPtr);
                self.emit(IrInst::ConstStr { dst: lit, str_id });
                let cond = self.new_local(IrType::Bool);
                self.emit(IrInst::StringEq {
                    dst: cond,
                    a: v,
                    b: lit,
                });
                self.terminate(Terminator::Branch {
                    cond,
                    then_bb: on_match,
                    else_bb: on_fail,
                });
            }
            TypedPatternKind::Tuple(sub_pats) => {
                let v = val.expect("tuple scrutinee");
                let IrType::StructPtr(sid) = val_ty else {
                    self.terminate(Terminator::Jump { target: on_fail });
                    return;
                };
                for (idx, sp) in sub_pats.iter().enumerate() {
                    let elem_ty = self.module.lower_ty(&sp.ty);
                    let elem_val = if elem_ty == IrType::Unit {
                        None
                    } else {
                        let l = self.new_local(elem_ty);
                        self.emit(IrInst::StructGet {
                            dst: l,
                            base: v,
                            struct_id: sid,
                            field_idx: idx,
                        });
                        Some(l)
                    };
                    let cont_bb = self.new_block();
                    self.lower_pattern_test(sp, elem_val, elem_ty, cont_bb, on_fail);
                    self.cur_bb = cont_bb;
                }
                self.terminate(Terminator::Jump { target: on_match });
            }
            TypedPatternKind::NominalTuple { type_id, fields } => {
                let v = val.expect("nominal tuple scrutinee");
                let sid = StructId(type_id.0 as u32);
                for (idx, sp) in fields.iter().enumerate() {
                    let fty = self.module.lower_ty(&sp.ty);
                    let fval = if fty == IrType::Unit {
                        None
                    } else {
                        let l = self.new_local(fty);
                        self.emit(IrInst::StructGet {
                            dst: l,
                            base: v,
                            struct_id: sid,
                            field_idx: idx,
                        });
                        Some(l)
                    };
                    let cont_bb = self.new_block();
                    self.lower_pattern_test(sp, fval, fty, cont_bb, on_fail);
                    self.cur_bb = cont_bb;
                }
                self.terminate(Terminator::Jump { target: on_match });
            }
            TypedPatternKind::Enum { enum_id, tag, args } => {
                let v = val.expect("enum scrutinee");
                let eid = EnumId(enum_id.0 as u32);
                self.lower_enum_pattern_test(v, eid, *tag, args, on_match, on_fail);
            }
            TypedPatternKind::OptionNone => {
                let v = val.expect("option scrutinee");
                let eid = match val_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option scrutinee is EnumPtr or EnumScalar"),
                };
                self.lower_enum_pattern_test(v, eid, OPTION_TAG_NONE, &[], on_match, on_fail);
            }
            TypedPatternKind::OptionSome(sub) => {
                let v = val.expect("option scrutinee");
                let eid = match val_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Option scrutinee is EnumPtr or EnumScalar"),
                };
                self.lower_enum_pattern_test(
                    v,
                    eid,
                    OPTION_TAG_SOME,
                    std::slice::from_ref(sub),
                    on_match,
                    on_fail,
                );
            }
            TypedPatternKind::ResultOk(sub) => {
                let v = val.expect("result scrutinee");
                let eid = match val_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result scrutinee is EnumPtr or EnumScalar"),
                };
                self.lower_enum_pattern_test(
                    v,
                    eid,
                    RESULT_TAG_OK,
                    std::slice::from_ref(sub),
                    on_match,
                    on_fail,
                );
            }
            TypedPatternKind::ResultErr(sub) => {
                let v = val.expect("result scrutinee");
                let eid = match val_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Result scrutinee is EnumPtr or EnumScalar"),
                };
                self.lower_enum_pattern_test(
                    v,
                    eid,
                    RESULT_TAG_ERR,
                    std::slice::from_ref(sub),
                    on_match,
                    on_fail,
                );
            }
            TypedPatternKind::StepContinue(sub) => {
                let v = val.expect("step scrutinee");
                let eid = match val_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Step scrutinee is EnumPtr or EnumScalar"),
                };
                self.lower_enum_pattern_test(
                    v,
                    eid,
                    STEP_TAG_CONTINUE,
                    std::slice::from_ref(sub),
                    on_match,
                    on_fail,
                );
            }
            TypedPatternKind::StepStop(sub) => {
                let v = val.expect("step scrutinee");
                let eid = match val_ty {
                    IrType::EnumPtr(id) | IrType::EnumScalar(id) => id,
                    _ => unreachable!("Step scrutinee is EnumPtr or EnumScalar"),
                };
                self.lower_enum_pattern_test(
                    v,
                    eid,
                    STEP_TAG_STOP,
                    std::slice::from_ref(sub),
                    on_match,
                    on_fail,
                );
            }
        }
    }

    fn lower_enum_pattern_test(
        &mut self,
        v: LocalId,
        eid: EnumId,
        tag: u32,
        args: &[TypedPattern],
        on_match: BlockId,
        on_fail: BlockId,
    ) {
        let actual_tag = self.new_local(IrType::I32);
        self.emit(IrInst::EnumTag {
            dst: actual_tag,
            enum_id: eid,
            base: v,
        });
        let expected_tag = self.new_local(IrType::I32);
        self.emit(IrInst::ConstI32 {
            dst: expected_tag,
            val: tag as i32,
        });
        let cond = self.new_local(IrType::Bool);
        self.emit(IrInst::BinOp {
            dst: cond,
            op: IrBinOp::Eq,
            operand_ty: IrType::I32,
            lhs: actual_tag,
            rhs: expected_tag,
        });

        let payload_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond,
            then_bb: payload_bb,
            else_bb: on_fail,
        });

        self.cur_bb = payload_bb;
        for (idx, sp) in args.iter().enumerate() {
            let pty = self.module.lower_ty(&sp.ty);
            let pval = if pty == IrType::Unit {
                None
            } else {
                let l = self.new_local(pty);
                self.emit(IrInst::EnumPayloadGet {
                    dst: l,
                    base: v,
                    enum_id: eid,
                    tag,
                    field_idx: idx,
                });
                Some(l)
            };
            let cont_bb = self.new_block();
            self.lower_pattern_test(sp, pval, pty, cont_bb, on_fail);
            self.cur_bb = cont_bb;
        }
        self.terminate(Terminator::Jump { target: on_match });
    }
}

fn expr_has_unbounded_expand(expr: &TypedExpr) -> bool {
    if !matches!(expr.ty, Ty::RangeFrom(_)) {
        return false;
    }
    match &expr.kind {
        TypedExprKind::Traversal(tr) => match tr {
            TypedTraversal::FlatMap { .. } | TypedTraversal::Flatten { .. } => true,
            TypedTraversal::Map { source, .. }
            | TypedTraversal::Filter { source, .. }
            | TypedTraversal::FilterMap { source, .. }
            | TypedTraversal::StepBy { source, .. }
            | TypedTraversal::ZipWithIndex { source }
            | TypedTraversal::Collect { source, .. }
            | TypedTraversal::CollectIdentity { source }
            | TypedTraversal::Drop { source, .. }
            | TypedTraversal::SkipWhile { source, .. }
            | TypedTraversal::Scan { source, .. }
            | TypedTraversal::Scanb { source, .. } => expr_has_unbounded_expand(source),
            TypedTraversal::Unfold { .. } => false,
            TypedTraversal::Chain { first, second } | TypedTraversal::Zip { first, second } => {
                expr_has_unbounded_expand(first) || expr_has_unbounded_expand(second)
            }
            TypedTraversal::Cartesian { first, .. } => expr_has_unbounded_expand(first),
            _ => false,
        },
        _ => false,
    }
}

fn source_elem_ty_ref(ty: &Ty) -> &Ty {
    match ty {
        Ty::Vec(t)
        | Ty::Slice(t)
        | Ty::Array(t, _)
        | Ty::Range(t)
        | Ty::RangeFrom(t)
        | Ty::Deque(t)
        | Ty::Set(t)
        | Ty::NonEmpty(t)
        | Ty::Heap(t)
        | Ty::Grid(t) => t,
        other => panic!("`flatten` source element type must be iterable, found `{other}`"),
    }
}

/// Returns `true` if a `Slice[T]` yielded by `SourceLoop::Windows` / `SourceLoop::Chunks` may
/// escape the current loop iteration (requiring heap allocation + RC) vs `false` when it is
/// consumed strictly in-place within the iteration (allowing zero-allocation `SliceViewAlloc`).
fn frames_escape_view(frames: &[ConsumerFrame<'_>], sink: &FusedSink<'_>) -> bool {
    for frame in frames {
        for st in frame.stages {
            match st {
                FusedStage::Map { param, body }
                | FusedStage::Collect { param, body }
                | FusedStage::FilterMap { param, body, .. }
                | FusedStage::FlatMap { param, body } => {
                    // After this stage, `cur_elem` is replaced by the stage output; only check if `param` escapes.
                    return block_escapes_var(body, param);
                }
                FusedStage::Flatten { .. } => {
                    // `flatten` reads elements from the Slice synchronously within the current iteration.
                    return false;
                }
                FusedStage::Filter { param, pred }
                | FusedStage::TakeWhile { param, pred }
                | FusedStage::SkipWhile { param, pred } => {
                    if block_escapes_var(pred, param) {
                        return true;
                    }
                    // `cur_elem` (still the window/chunk Slice) continues to the next stage/sink.
                }
                FusedStage::Take { .. } | FusedStage::Drop { .. } | FusedStage::StepBy { .. } => {
                    // Passes `cur_elem` unchanged to the next stage/sink.
                }
                FusedStage::ZipWithIndex { .. }
                | FusedStage::ZipPull { .. }
                | FusedStage::Scan { .. }
                | FusedStage::CartesianInner { .. } => {
                    return true;
                }
            }
        }
    }

    match sink {
        FusedSink::Count => false,
        FusedSink::Any { elem_param, pred }
        | FusedSink::All { elem_param, pred }
        | FusedSink::Position {
            elem_param, pred, ..
        } => block_escapes_var(pred, elem_param),
        FusedSink::Each { elem_param, body }
        | FusedSink::Eachb { elem_param, body }
        | FusedSink::FindMap {
            elem_param, body, ..
        } => block_escapes_var(body, elem_param),
        FusedSink::Fold {
            elem_param, body, ..
        }
        | FusedSink::Foldb {
            elem_param, body, ..
        }
        | FusedSink::Scanb {
            elem_param, body, ..
        } => block_escapes_var(body, elem_param),
        FusedSink::ToVec { .. }
        | FusedSink::Find { .. }
        | FusedSink::Nth { .. }
        | FusedSink::Max { .. }
        | FusedSink::Min { .. }
        | FusedSink::Sum { .. }
        | FusedSink::Product { .. } => true,
    }
}

fn pattern_binds_var(pat: &TypedPattern, name: &str) -> bool {
    match &pat.kind {
        TypedPatternKind::Var(v) => v == name,
        TypedPatternKind::Tuple(ps)
        | TypedPatternKind::NominalTuple { fields: ps, .. }
        | TypedPatternKind::Enum { args: ps, .. } => ps.iter().any(|p| pattern_binds_var(p, name)),
        TypedPatternKind::OptionSome(p)
        | TypedPatternKind::ResultOk(p)
        | TypedPatternKind::ResultErr(p)
        | TypedPatternKind::StepContinue(p)
        | TypedPatternKind::StepStop(p) => pattern_binds_var(p, name),
        _ => false,
    }
}

fn block_contains_return(block: &TypedBlock) -> bool {
    for stmt in &block.stmts {
        match stmt {
            TypedStmt::Let { value, .. } => {
                if expr_contains_return(value) {
                    return true;
                }
            }
            TypedStmt::Guard { cond, .. } => {
                if expr_contains_return(cond) {
                    return true;
                }
            }
            TypedStmt::Expr { expr, .. } => {
                if expr_contains_return(expr) {
                    return true;
                }
            }
        }
    }
    block.tail.as_deref().is_some_and(expr_contains_return)
}

/// Returns `true` if `expr` contains a `TypedExprKind::Return` targeting the current
/// `fn` or closure scope (does not descend into nested `TypedLambda` bodies, since `return`
/// inside a nested closure exits only that nested closure).
fn expr_contains_return(expr: &TypedExpr) -> bool {
    match &expr.kind {
        TypedExprKind::Return { .. } => true,
        TypedExprKind::SoaColAccess { vec, .. } => expr_contains_return(vec),
        // The lambda body is a separate scope: `return` there exits only the outlined loop fn.
        TypedExprKind::SoaMapCol { vec, .. } => expr_contains_return(vec),
        TypedExprKind::SoaZip { left, right } => {
            expr_contains_return(left) || expr_contains_return(right)
        }
        TypedExprKind::SoaMap { input, .. } => expr_contains_return(input),
        TypedExprKind::SoaWriteCol {
            stream, dst_vec, ..
        }
        | TypedExprKind::SoaWriteVec {
            stream, dst_vec, ..
        } => expr_contains_return(stream) || expr_contains_return(dst_vec),
        TypedExprKind::SoaFilter { input, .. } => expr_contains_return(input),
        TypedExprKind::SoaFold { stream, init, .. } => {
            expr_contains_return(stream) || expr_contains_return(init)
        }
        TypedExprKind::IntLit(_)
        | TypedExprKind::FloatLit(_)
        | TypedExprKind::CharLit(_)
        | TypedExprKind::BoolLit(_)
        | TypedExprKind::StringLit(_)
        | TypedExprKind::UnitLit
        | TypedExprKind::Var(_)
        | TypedExprKind::FnRef(_)
        | TypedExprKind::OptionNone
        | TypedExprKind::AsyncAll { .. }
        | TypedExprKind::AsyncRace { .. }
        | TypedExprKind::FfiOutPtr { .. }
        | TypedExprKind::Error => false,
        TypedExprKind::ClosureNew { captures: es, .. } => es.iter().any(expr_contains_return),
        TypedExprKind::ClosureCall { env, args: es, .. } => {
            expr_contains_return(env) || es.iter().any(expr_contains_return)
        }
        TypedExprKind::ClosureErase { closure, .. } => expr_contains_return(closure),
        TypedExprKind::CallIndirect(ci) => {
            expr_contains_return(&ci.callee) || ci.args.iter().any(expr_contains_return)
        }
        TypedExprKind::Block(b) | TypedExprKind::CatchBlock { body: b, .. } => {
            block_contains_return(b)
        }
        TypedExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_contains_return(cond)
                || block_contains_return(then_branch)
                || expr_contains_return(else_branch)
        }
        TypedExprKind::Match { scrutinee, arms } => {
            expr_contains_return(scrutinee) || arms.iter().any(|a| expr_contains_return(&a.body))
        }
        TypedExprKind::ContextBlock { message, body, .. } => {
            expr_contains_return(message) || block_contains_return(body)
        }
        TypedExprKind::AsyncTimeout { ms, body } => {
            expr_contains_return(ms) || block_contains_return(body)
        }
        TypedExprKind::AsyncOffload { body, .. } => {
            body.as_ref().is_some_and(block_contains_return)
        }
        TypedExprKind::FfiWithCStr { s, body, .. }
        | TypedExprKind::FfiWithSlice { vec: s, body, .. } => {
            expr_contains_return(s) || block_contains_return(body)
        }
        TypedExprKind::Unary { operand, .. }
        | TypedExprKind::RangeFrom { start: operand }
        | TypedExprKind::TupleIndex { base: operand, .. }
        | TypedExprKind::FieldAccess { base: operand, .. }
        | TypedExprKind::FailedRaise { err: operand, .. }
        | TypedExprKind::ResultOrFail { res: operand, .. }
        | TypedExprKind::OptionSome(operand)
        | TypedExprKind::ResultOk(operand)
        | TypedExprKind::ResultErr(operand)
        | TypedExprKind::StepContinue(operand)
        | TypedExprKind::StepStop(operand)
        | TypedExprKind::Bitcast { expr: operand }
        | TypedExprKind::Retag { expr: operand }
        | TypedExprKind::Widen { expr: operand }
        | TypedExprKind::Narrow { expr: operand }
        | TypedExprKind::Cast { expr: operand, .. }
        | TypedExprKind::IterableToVec {
            source: operand, ..
        }
        | TypedExprKind::FromIterFromVec { vec: operand, .. }
        | TypedExprKind::OptionGetOrElse { opt: operand, .. }
        | TypedExprKind::ResultGetOrElse { res: operand, .. }
        | TypedExprKind::OptionOrElse { opt: operand, .. }
        | TypedExprKind::ResultOrElse { res: operand, .. }
        | TypedExprKind::OptionAndThen { opt: operand, .. }
        | TypedExprKind::ResultAndThen { res: operand, .. }
        | TypedExprKind::OptionMap { opt: operand, .. }
        | TypedExprKind::ResultMap { res: operand, .. }
        | TypedExprKind::ResultMapErr { res: operand, .. }
        | TypedExprKind::VecDedup { vec: operand, .. }
        | TypedExprKind::VecSortByKey { vec: operand, .. }
        | TypedExprKind::VecNextPermutation { vec: operand, .. }
        | TypedExprKind::FfiReadOut { buf: operand, .. }
        | TypedExprKind::FfiManage {
            raw_ptr: operand, ..
        }
        | TypedExprKind::FfiManagedRaw { managed: operand }
        | TypedExprKind::FfiPtrIsNull { ptr: operand } => expr_contains_return(operand),
        TypedExprKind::Binary { lhs, rhs, .. }
        | TypedExprKind::Range {
            start: lhs,
            end: rhs,
            ..
        }
        | TypedExprKind::Index {
            base: lhs,
            index: rhs,
        }
        | TypedExprKind::OptionOkOr {
            opt: lhs, err: rhs, ..
        }
        | TypedExprKind::OptionGetOr {
            opt: lhs,
            default: rhs,
            ..
        }
        | TypedExprKind::ResultGetOr {
            res: lhs,
            default: rhs,
            ..
        }
        | TypedExprKind::VecUpdate {
            vec: lhs,
            index: rhs,
            ..
        }
        | TypedExprKind::VecBinarySearch {
            vec: lhs,
            target: rhs,
            ..
        } => expr_contains_return(lhs) || expr_contains_return(rhs),
        TypedExprKind::MapUpdate {
            map, key, default, ..
        } => {
            expr_contains_return(map) || expr_contains_return(key) || expr_contains_return(default)
        }
        TypedExprKind::Tuple(es)
        | TypedExprKind::ArrayLit { elems: es, .. }
        | TypedExprKind::NominalTuple { fields: es, .. }
        | TypedExprKind::EnumCtor { args: es, .. }
        | TypedExprKind::Call { args: es, .. }
        | TypedExprKind::IntrinsicCall { args: es, .. }
        | TypedExprKind::TraitMethodCall { args: es, .. }
        | TypedExprKind::EffectOpCall { args: es, .. }
        | TypedExprKind::ExternCall { args: es, .. } => es.iter().any(expr_contains_return),
        TypedExprKind::StringInterp { parts } => parts.iter().any(|p| match p {
            TypedInterpPart::ShowExpr(e) => expr_contains_return(e),
            TypedInterpPart::Literal(_) => false,
        }),
        TypedExprKind::Traversal(trav) => match trav {
            TypedTraversal::Collect { source, .. }
            | TypedTraversal::CollectIdentity { source }
            | TypedTraversal::Map { source, .. }
            | TypedTraversal::Filter { source, .. }
            | TypedTraversal::FilterMap { source, .. }
            | TypedTraversal::FlatMap { source, .. }
            | TypedTraversal::Flatten { source }
            | TypedTraversal::ZipWithIndex { source }
            | TypedTraversal::Rev { source }
            | TypedTraversal::Sum { source }
            | TypedTraversal::Product { source }
            | TypedTraversal::Max { source, .. }
            | TypedTraversal::Min { source, .. }
            | TypedTraversal::Count { source }
            | TypedTraversal::Each { source, .. }
            | TypedTraversal::Eachb { source, .. }
            | TypedTraversal::TakeWhile { source, .. }
            | TypedTraversal::SkipWhile { source, .. }
            | TypedTraversal::Find { source, .. }
            | TypedTraversal::FindMap { source, .. }
            | TypedTraversal::Position { source, .. }
            | TypedTraversal::Any { source, .. }
            | TypedTraversal::All { source, .. }
            | TypedTraversal::StringBytes { source }
            | TypedTraversal::StringChars { source }
            | TypedTraversal::GridCoords { grid: source }
            | TypedTraversal::GridEntries { grid: source } => expr_contains_return(source),
            TypedTraversal::StepBy {
                source,
                step: other,
            }
            | TypedTraversal::Take {
                source,
                count: other,
            }
            | TypedTraversal::Drop {
                source,
                count: other,
            }
            | TypedTraversal::Nth {
                source,
                index: other,
            }
            | TypedTraversal::Windows {
                source,
                size: other,
            }
            | TypedTraversal::Chunks {
                source,
                size: other,
            }
            | TypedTraversal::Fold {
                source,
                init: other,
                ..
            }
            | TypedTraversal::Foldb {
                source,
                init: other,
                ..
            }
            | TypedTraversal::Scan {
                source,
                init: other,
                ..
            }
            | TypedTraversal::Scanb {
                source,
                init: other,
                ..
            }
            | TypedTraversal::Chain {
                first: source,
                second: other,
            }
            | TypedTraversal::Zip {
                first: source,
                second: other,
            }
            | TypedTraversal::Cartesian {
                first: source,
                second: other,
            } => expr_contains_return(source) || expr_contains_return(other),
            TypedTraversal::Converge {
                init, max_steps, ..
            } => expr_contains_return(init) || expr_contains_return(max_steps),
            TypedTraversal::EventLoop { init, .. } => expr_contains_return(init),
            TypedTraversal::Unfold { seed, .. } => expr_contains_return(seed),
        },
        TypedExprKind::Handle {
            body,
            effect_handlers,
            failed_handlers,
        } => {
            expr_contains_return(body)
                || effect_handlers
                    .iter()
                    .any(|eh| eh.op_arms.iter().any(|a| expr_contains_return(&a.body)))
                || failed_handlers
                    .iter()
                    .any(|fh| expr_contains_return(&fh.body))
        }
    }
}

fn block_escapes_var(block: &TypedBlock, name: &str) -> bool {
    for stmt in &block.stmts {
        match stmt {
            TypedStmt::Let { pattern, value, .. } => {
                if expr_escapes_var(value, name) {
                    return true;
                }
                if pattern_binds_var(pattern, name) {
                    return false; // shadowed for remainder of block
                }
            }
            TypedStmt::Expr { expr: e, .. } | TypedStmt::Guard { cond: e, .. } => {
                if expr_escapes_var(e, name) {
                    return true;
                }
            }
        }
    }
    block
        .tail
        .as_deref()
        .is_some_and(|t| expr_escapes_var(t, name))
}

fn lambda_escapes_var(lam: &TypedLambda, name: &str) -> bool {
    if lam.params.iter().any(|(p, _)| p == name) {
        return false;
    }
    block_escapes_var(&lam.body, name)
}

fn expr_escapes_var(expr: &TypedExpr, name: &str) -> bool {
    match &expr.kind {
        TypedExprKind::Var(v) => v == name,
        TypedExprKind::SoaColAccess { vec, .. } => expr_escapes_var(vec, name),
        TypedExprKind::SoaMapCol { vec, body, .. } => {
            expr_escapes_var(vec, name) || lambda_escapes_var(body, name)
        }
        TypedExprKind::SoaZip { left, right } => {
            expr_escapes_var(left, name) || expr_escapes_var(right, name)
        }
        TypedExprKind::SoaMap { input, body, .. } => {
            expr_escapes_var(input, name) || lambda_escapes_var(body, name)
        }
        TypedExprKind::SoaWriteCol {
            stream, dst_vec, ..
        }
        | TypedExprKind::SoaWriteVec {
            stream, dst_vec, ..
        } => expr_escapes_var(stream, name) || expr_escapes_var(dst_vec, name),
        TypedExprKind::SoaFilter { input, pred, .. } => {
            expr_escapes_var(input, name) || lambda_escapes_var(pred, name)
        }
        TypedExprKind::SoaFold {
            stream, init, step, ..
        } => {
            expr_escapes_var(stream, name)
                || expr_escapes_var(init, name)
                || lambda_escapes_var(step, name)
        }
        TypedExprKind::IntLit(_)
        | TypedExprKind::FloatLit(_)
        | TypedExprKind::CharLit(_)
        | TypedExprKind::BoolLit(_)
        | TypedExprKind::StringLit(_)
        | TypedExprKind::UnitLit
        | TypedExprKind::OptionNone
        | TypedExprKind::FnRef(_)
        | TypedExprKind::AsyncAll { .. }
        | TypedExprKind::AsyncRace { .. }
        | TypedExprKind::FfiOutPtr { .. }
        | TypedExprKind::Error => false,

        TypedExprKind::ClosureNew { captures, .. } => {
            captures.iter().any(|c| expr_escapes_var(c, name))
        }
        TypedExprKind::ClosureCall { env, args, .. } => {
            expr_escapes_var(env, name) || args.iter().any(|a| expr_escapes_var(a, name))
        }
        TypedExprKind::ClosureErase { closure, .. } => expr_escapes_var(closure, name),
        TypedExprKind::CallIndirect(ci) => {
            expr_escapes_var(&ci.callee, name) || ci.args.iter().any(|a| expr_escapes_var(a, name))
        }
        // Read-only Slice/Vec indexing: `base` is only read, never escaped.
        TypedExprKind::Index { base, index } => {
            let base_esc = if matches!(&base.kind, TypedExprKind::Var(v) if v == name) {
                false
            } else {
                expr_escapes_var(base, name)
            };
            base_esc || expr_escapes_var(index, name)
        }

        // Read-only Slice intrinsics (`len`, `is_empty`, `get`, `to_vec`, `slice`): `args[0]` is read-only
        // (note `SliceFromSlice` creates a new heap Slice retaining `backing_vec`, not aliasing stack view).
        TypedExprKind::IntrinsicCall { op, args } => {
            let skip_first = matches!(
                op,
                IntrinsicOp::SliceLen
                    | IntrinsicOp::SliceIsEmpty
                    | IntrinsicOp::SliceGet
                    | IntrinsicOp::SliceToVec
                    | IntrinsicOp::SliceFromSlice
            ) && matches!(args.first().map(|a| &a.kind), Some(TypedExprKind::Var(v)) if v == name);
            let start_idx = usize::from(skip_first);
            args[start_idx..].iter().any(|a| expr_escapes_var(a, name))
        }

        // Traversal primitives read elements from `source` synchronously within the current iteration.
        TypedExprKind::Traversal(trav) => {
            let src_esc = |s: &TypedExpr| {
                if matches!(&s.kind, TypedExprKind::Var(v) if v == name) {
                    false
                } else {
                    expr_escapes_var(s, name)
                }
            };
            match trav {
                TypedTraversal::CollectIdentity { source }
                | TypedTraversal::Flatten { source }
                | TypedTraversal::ZipWithIndex { source }
                | TypedTraversal::Rev { source }
                | TypedTraversal::Sum { source }
                | TypedTraversal::Product { source }
                | TypedTraversal::Count { source }
                | TypedTraversal::StringBytes { source }
                | TypedTraversal::StringChars { source }
                | TypedTraversal::GridCoords { grid: source }
                | TypedTraversal::GridEntries { grid: source } => src_esc(source),
                TypedTraversal::Chain { first, second }
                | TypedTraversal::Zip { first, second }
                | TypedTraversal::Cartesian { first, second } => src_esc(first) || src_esc(second),
                TypedTraversal::Collect { source, body }
                | TypedTraversal::Map { source, body }
                | TypedTraversal::FilterMap { source, body }
                | TypedTraversal::FlatMap { source, body }
                | TypedTraversal::FindMap { source, body }
                | TypedTraversal::Each { source, body }
                | TypedTraversal::Eachb { source, body }
                | TypedTraversal::Max { source, cmp: body }
                | TypedTraversal::Min { source, cmp: body } => {
                    src_esc(source) || lambda_escapes_var(body, name)
                }
                TypedTraversal::Filter { source, pred }
                | TypedTraversal::TakeWhile { source, pred }
                | TypedTraversal::SkipWhile { source, pred }
                | TypedTraversal::Find { source, pred }
                | TypedTraversal::Position { source, pred }
                | TypedTraversal::Any { source, pred }
                | TypedTraversal::All { source, pred } => {
                    src_esc(source) || lambda_escapes_var(pred, name)
                }
                TypedTraversal::Fold { source, init, body }
                | TypedTraversal::Foldb { source, init, body }
                | TypedTraversal::Scan { source, init, body }
                | TypedTraversal::Scanb { source, init, body } => {
                    src_esc(source)
                        || expr_escapes_var(init, name)
                        || lambda_escapes_var(body, name)
                }
                TypedTraversal::Unfold { seed, step } => {
                    expr_escapes_var(seed, name) || lambda_escapes_var(step, name)
                }
                TypedTraversal::Take { source, count }
                | TypedTraversal::Drop { source, count }
                | TypedTraversal::StepBy {
                    source,
                    step: count,
                }
                | TypedTraversal::Nth {
                    source,
                    index: count,
                }
                | TypedTraversal::Windows {
                    source,
                    size: count,
                }
                | TypedTraversal::Chunks {
                    source,
                    size: count,
                } => src_esc(source) || expr_escapes_var(count, name),
                TypedTraversal::Converge {
                    init,
                    max_steps,
                    body,
                } => {
                    expr_escapes_var(init, name)
                        || expr_escapes_var(max_steps, name)
                        || lambda_escapes_var(body, name)
                }
                TypedTraversal::EventLoop { init, body } => {
                    expr_escapes_var(init, name) || lambda_escapes_var(body, name)
                }
            }
        }

        TypedExprKind::Binary { lhs, rhs, .. }
        | TypedExprKind::Range {
            start: lhs,
            end: rhs,
            ..
        }
        | TypedExprKind::OptionOkOr {
            opt: lhs, err: rhs, ..
        }
        | TypedExprKind::OptionGetOr {
            opt: lhs,
            default: rhs,
            ..
        }
        | TypedExprKind::ResultGetOr {
            res: lhs,
            default: rhs,
            ..
        } => expr_escapes_var(lhs, name) || expr_escapes_var(rhs, name),

        TypedExprKind::OptionGetOrElse {
            opt: src, fallback, ..
        }
        | TypedExprKind::ResultGetOrElse {
            res: src, fallback, ..
        }
        | TypedExprKind::OptionOrElse {
            opt: src, fallback, ..
        }
        | TypedExprKind::ResultOrElse {
            res: src, fallback, ..
        }
        | TypedExprKind::OptionAndThen {
            opt: src,
            f: fallback,
            ..
        }
        | TypedExprKind::ResultAndThen {
            res: src,
            f: fallback,
            ..
        }
        | TypedExprKind::OptionMap {
            opt: src,
            f: fallback,
            ..
        }
        | TypedExprKind::ResultMap {
            res: src,
            f: fallback,
            ..
        }
        | TypedExprKind::ResultMapErr {
            res: src,
            f: fallback,
            ..
        } => expr_escapes_var(src, name) || lambda_escapes_var(fallback, name),
        TypedExprKind::VecUpdate { vec, index, body } => {
            expr_escapes_var(vec, name)
                || expr_escapes_var(index, name)
                || lambda_escapes_var(body, name)
        }
        TypedExprKind::MapUpdate {
            map,
            key,
            default,
            body,
        } => {
            expr_escapes_var(map, name)
                || expr_escapes_var(key, name)
                || expr_escapes_var(default, name)
                || lambda_escapes_var(body, name)
        }
        TypedExprKind::VecSortByKey { vec, key, cmp } => {
            expr_escapes_var(vec, name)
                || lambda_escapes_var(key, name)
                || lambda_escapes_var(cmp, name)
        }
        TypedExprKind::VecDedup { vec, eq } => {
            expr_escapes_var(vec, name) || lambda_escapes_var(eq, name)
        }
        TypedExprKind::VecBinarySearch { vec, target, cmp } => {
            expr_escapes_var(vec, name)
                || expr_escapes_var(target, name)
                || lambda_escapes_var(cmp, name)
        }
        TypedExprKind::VecNextPermutation { vec, cmp } => {
            expr_escapes_var(vec, name) || lambda_escapes_var(cmp, name)
        }

        TypedExprKind::Unary { operand, .. }
        | TypedExprKind::RangeFrom { start: operand }
        | TypedExprKind::FieldAccess { base: operand, .. }
        | TypedExprKind::TupleIndex { base: operand, .. }
        | TypedExprKind::Bitcast { expr: operand }
        | TypedExprKind::Retag { expr: operand }
        | TypedExprKind::Widen { expr: operand }
        | TypedExprKind::Narrow { expr: operand }
        | TypedExprKind::Cast { expr: operand, .. }
        | TypedExprKind::OptionSome(operand)
        | TypedExprKind::ResultOk(operand)
        | TypedExprKind::ResultErr(operand)
        | TypedExprKind::ResultOrFail { res: operand, .. }
        | TypedExprKind::StepContinue(operand)
        | TypedExprKind::StepStop(operand)
        | TypedExprKind::FailedRaise { err: operand, .. }
        | TypedExprKind::IterableToVec {
            source: operand, ..
        }
        | TypedExprKind::FromIterFromVec { vec: operand, .. }
        | TypedExprKind::FfiReadOut { buf: operand, .. }
        | TypedExprKind::FfiManage {
            raw_ptr: operand, ..
        }
        | TypedExprKind::FfiManagedRaw { managed: operand }
        | TypedExprKind::FfiPtrIsNull { ptr: operand } => expr_escapes_var(operand, name),

        TypedExprKind::Block(b) => block_escapes_var(b, name),
        TypedExprKind::Return { value } => {
            value.as_deref().is_some_and(|v| expr_escapes_var(v, name))
        }
        TypedExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_escapes_var(cond, name)
                || block_escapes_var(then_branch, name)
                || expr_escapes_var(else_branch, name)
        }
        TypedExprKind::Match { scrutinee, arms } => {
            expr_escapes_var(scrutinee, name)
                || arms.iter().any(|a| {
                    !pattern_binds_var(&a.pattern, name) && expr_escapes_var(&a.body, name)
                })
        }
        TypedExprKind::Tuple(es)
        | TypedExprKind::NominalTuple { fields: es, .. }
        | TypedExprKind::ArrayLit { elems: es, .. }
        | TypedExprKind::EnumCtor { args: es, .. }
        | TypedExprKind::Call { args: es, .. }
        | TypedExprKind::TraitMethodCall { args: es, .. }
        | TypedExprKind::EffectOpCall { args: es, .. }
        | TypedExprKind::ExternCall { args: es, .. } => {
            es.iter().any(|e| expr_escapes_var(e, name))
        }
        TypedExprKind::StringInterp { parts } => parts.iter().any(|p| match p {
            TypedInterpPart::ShowExpr(e) => expr_escapes_var(e, name),
            TypedInterpPart::Literal(_) => false,
        }),
        TypedExprKind::Handle {
            body,
            effect_handlers,
            failed_handlers,
        } => {
            expr_escapes_var(body, name)
                || effect_handlers.iter().any(|eh| {
                    eh.op_arms.iter().any(|a| {
                        !a.params.iter().any(|(p, _)| p == name) && expr_escapes_var(&a.body, name)
                    })
                })
                || failed_handlers
                    .iter()
                    .any(|fh| fh.err_param != name && expr_escapes_var(&fh.body, name))
        }
        TypedExprKind::ContextBlock { message, body, .. } => {
            expr_escapes_var(message, name) || block_escapes_var(body, name)
        }
        TypedExprKind::CatchBlock { body, .. } => block_escapes_var(body, name),
        TypedExprKind::AsyncTimeout { ms, body } => {
            expr_escapes_var(ms, name) || block_escapes_var(body, name)
        }
        TypedExprKind::AsyncOffload { body, .. } => {
            body.as_ref().is_some_and(|b| block_escapes_var(b, name))
        }
        TypedExprKind::FfiWithCStr { s, body, .. }
        | TypedExprKind::FfiWithSlice { vec: s, body, .. } => {
            expr_escapes_var(s, name) || block_escapes_var(body, name)
        }
    }
}
