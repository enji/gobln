use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use gobln_ir::{
    EnumId, FuncId, HostOp, IrBigIntBinaryOp, IrBigIntUnaryOp, IrBinOp, IrBitUnaryOp, IrFunction,
    IrInst, IrMathF64BinaryOp, IrMathF64UnaryOp, IrModule, IrType, IrUnOp, LocalId,
    OPTION_TAG_NONE, OPTION_TAG_SOME, Ownership, RESULT_TAG_ERR, RESULT_TAG_OK, RcKind, StructId,
    Terminator,
};

use crate::layout::{NATIVE_HDR_SIZE, NativeLayouts, is_ptr_ty, llvm_mem_ty, llvm_ty, native_align, native_size};

const TBAA_VEC_RC: &str = "!12";
const TBAA_VEC_LEN: &str = "!13";
const TBAA_VEC_DATA: &str = "!16";
const TBAA_VEC_POD_PAYLOAD: &str = "!18";
const TBAA_VEC_SCALAR_PAYLOAD: &str = "!19";

const TBAA_METADATA_DEFS: &str = "\n\
!0 = !{!\"gob_tbaa_root\"}\n\
!1 = !{!\"gob_vec_hdr\", !0, i64 0}\n\
!2 = !{!\"gob_vec_rc\", !1, i64 0}\n\
!3 = !{!\"gob_vec_len\", !1, i64 0}\n\
!4 = !{!\"gob_vec_cap\", !1, i64 0}\n\
!5 = !{!\"gob_vec_elem_size\", !1, i64 0}\n\
!6 = !{!\"gob_vec_data\", !1, i64 0}\n\
!7 = !{!\"gob_vec_drop_fn\", !1, i64 0}\n\
!8 = !{!\"gob_vec_pod_payload\", !0, i64 0}\n\
!9 = !{!\"gob_vec_scalar_payload\", !0, i64 0}\n\
!12 = !{!2, !2, i64 0}\n\
!13 = !{!3, !3, i64 0}\n\
!14 = !{!4, !4, i64 0}\n\
!15 = !{!5, !5, i64 0}\n\
!16 = !{!6, !6, i64 0}\n\
!17 = !{!7, !7, i64 0}\n\
!18 = !{!8, !8, i64 0}\n\
!19 = !{!9, !9, i64 0}\n";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmitMode {
    Executable,
    TestRunner,
}

pub fn emit_llvm_ir(ir: &IrModule, mode: EmitMode) -> String {
    let mut emitter = LlvmEmitter::new(ir, mode);
    emitter.emit()
}

/// Returns `true` when the cached target triple from `host_target_header()` targets `x86_64`.
fn is_x86_64_target() -> bool {
    crate::host_target_header()
        .and_then(|hdr| {
            hdr.lines()
                .find_map(|l| l.strip_prefix("target triple = "))
                .map(|t| t.trim_matches('"').starts_with("x86_64"))
        })
        .unwrap_or(false)
}

struct LlvmEmitter<'a> {
    ir: &'a IrModule,
    mode: EmitMode,
    layouts: NativeLayouts,
    out: String,
    tmp_counter: usize,
    /// Thunks: `(target_fid, retain_params, kind)` -> thunk symbol name.
    thunks: Vec<(FuncId, bool)>,
    thunk_names: HashMap<(FuncId, bool), String>,
    /// Async 0-arg wrappers: `target_fid` -> wrapper symbol name.
    async0_wrappers: Vec<FuncId>,
    async0_names: HashMap<FuncId, String>,
    /// Async 1-arg (`i64 env`) wrappers: `target_fid` -> wrapper symbol name.
    async1_wrappers: Vec<FuncId>,
    async1_names: HashMap<FuncId, String>,
    /// Tier 2 closure thunks: `target_fid` -> `@__gob_cthunk_<fid>(ptr %env, ...)`.
    closure_thunks: Vec<FuncId>,
    closure_thunk_names: HashMap<FuncId, String>,
    /// Tier 2 closure env drop helpers: `sid` -> `@__gob_drop_env_<sid>(ptr %p)`.
    env_drop_structs: Vec<StructId>,
    env_drop_names: HashMap<StructId, String>,
    /// Functions that must keep external linkage and default C calling convention
    /// (entry point, tests, exports, and raw `ClosureMake` targets called indirectly).
    fastcc_excluded: HashSet<FuncId>,
    /// When emitting a `SoaVec` outlined column loop in SSA form, maps local ids to their
    /// current SSA value names; `load_local`/`store_local` bypass the alloca slots in this mode.
    ssa_locals: Option<HashMap<u32, String>>,
    /// Entry-block scratch `[N x i64]` slots for `SoaPush`/`SoaNew` instruction sites,
    /// keyed by the instruction's address. Hoisting keeps the stack frame O(1) when the
    /// instruction sits inside a loop (a per-iteration dynamic alloca grows `%rsp`).
    soa_entry_slots: HashMap<usize, String>,
    /// Per-column `SoaColArg` metadata for outlined `__gob_soa_fused_*` functions so
    /// `try_emit_soa_ssa` attaches `noalias` only where guaranteed sound.
    soa_col_attrs: HashMap<FuncId, Vec<gobln_ir::SoaColArg>>,
}

impl<'a> LlvmEmitter<'a> {
    fn new(ir: &'a IrModule, mode: EmitMode) -> Self {
        let layouts = NativeLayouts::compute(ir);
        let mut thunks = Vec::new();
        let mut thunk_names = HashMap::new();
        let mut async0_wrappers = Vec::new();
        let mut async0_names = HashMap::new();
        let mut async1_wrappers = Vec::new();
        let mut async1_names = HashMap::new();
        let mut closure_thunks = Vec::new();
        let mut closure_thunk_names = HashMap::new();
        let mut env_drop_structs = Vec::new();
        let mut env_drop_names = HashMap::new();
        let mut soa_col_attrs = HashMap::new();
        let mut reg_cthunk = |fid: FuncId| {
            closure_thunk_names.entry(fid).or_insert_with(|| {
                let name = format!("@__gob_cthunk_{}", fid.0);
                closure_thunks.push(fid);
                name
            });
        };
        for s in &ir.structs {
            if s.is_closure_env && layouts.structs[s.id.0 as usize].has_rc_fields {
                let name = format!("@__gob_drop_env_{}", s.id.0);
                env_drop_names.insert(s.id, name);
                env_drop_structs.push(s.id);
            }
        }

        let mut reg_thunk = |fid: FuncId, retain: bool| {
            let key = (fid, retain);
            thunk_names.entry(key).or_insert_with(|| {
                let name = format!("@__gob_thunk_{}_{}", fid.0, u8::from(retain));
                thunks.push(key);
                name
            });
        };
        let mut reg_async0 = |fid: FuncId| {
            async0_names.entry(fid).or_insert_with(|| {
                let name = format!("@__gob_async0_{}", fid.0);
                async0_wrappers.push(fid);
                name
            });
        };
        let mut reg_async1 = |fid: FuncId| {
            async1_names.entry(fid).or_insert_with(|| {
                let name = format!("@__gob_async1_{}", fid.0);
                async1_wrappers.push(fid);
                name
            });
        };

        let mut fastcc_excluded = HashSet::new();
        if let Some(entry_id) = ir.entry_func {
            fastcc_excluded.insert(entry_id);
        }
        for t in &ir.tests {
            fastcc_excluded.insert(t.func);
        }
        for &(_, fid) in &ir.exports {
            fastcc_excluded.insert(fid);
        }

        for d in &ir.dicts {
            for &m in &d.methods {
                reg_thunk(m, false);
            }
        }
        for f in &ir.functions {
            for bb in &f.blocks {
                for inst in &bb.insts {
                    match inst {
                        IrInst::MapNew { hash_fn, eq_fn, .. } => {
                            if let Some(hf) = hash_fn {
                                reg_thunk(*hf, true);
                            }
                            if let Some(ef) = eq_fn {
                                reg_thunk(*ef, true);
                            }
                        }
                        IrInst::SortedMapNew {
                            cmp_fn: Some(cf), ..
                        } => {
                            reg_thunk(*cf, true);
                        }
                        IrInst::EffectDictNew { op_funcs, .. } => {
                            for &of in op_funcs {
                                reg_thunk(of, false);
                            }
                        }
                        IrInst::AsyncAllCall { fn_a, fn_b, .. }
                        | IrInst::AsyncRaceCall { fn_a, fn_b, .. } => {
                            reg_async0(*fn_a);
                            reg_async0(*fn_b);
                        }
                        IrInst::AsyncTimeoutCall { body_fn, .. }
                        | IrInst::AsyncOffloadCall { body_fn, .. } => {
                            reg_async1(*body_fn);
                        }
                        IrInst::FnMake { func, .. } => {
                            reg_cthunk(*func);
                        }
                        IrInst::ClosureMake { func, .. } => {
                            // ClosureMake stores the raw function pointer into `{ ptr, ptr }`,
                            // which `CallIndirect` invokes with the default C calling convention.
                            fastcc_excluded.insert(*func);
                        }
                        IrInst::SoaFusedMapCol { func, cols, .. }
                        | IrInst::SoaFusedFold { func, cols, .. } => {
                            soa_col_attrs.insert(*func, cols.clone());
                        }
                        _ => {}
                    }
                }
            }
        }

        Self {
            ir,
            mode,
            layouts,
            out: String::with_capacity(16384),
            tmp_counter: 0,
            thunks,
            thunk_names,
            async0_wrappers,
            async0_names,
            async1_wrappers,
            async1_names,
            closure_thunks,
            closure_thunk_names,
            env_drop_structs,
            env_drop_names,
            fastcc_excluded,
            ssa_locals: None,
            soa_entry_slots: HashMap::new(),
            soa_col_attrs,
        }
    }

    fn is_internal_fastcc_fn(&self, fid: FuncId) -> bool {
        !self.fastcc_excluded.contains(&fid)
    }

    fn fn_def_linkage_cc(&self, fid: FuncId) -> &'static str {
        if self.is_internal_fastcc_fn(fid) {
            "internal fastcc "
        } else {
            ""
        }
    }

    fn fn_call_cc(&self, fid: FuncId) -> &'static str {
        if self.is_internal_fastcc_fn(fid) {
            "fastcc "
        } else {
            ""
        }
    }

    fn tmp(&mut self) -> String {
        let n = self.tmp_counter;
        self.tmp_counter += 1;
        format!("%t{n}")
    }

    fn label(&mut self, prefix: &str) -> String {
        let n = self.tmp_counter;
        self.tmp_counter += 1;
        format!("{prefix}_{n}")
    }

    fn fn_sym(&self, fid: FuncId) -> String {
        let name = &self.ir.functions[fid.0 as usize].name;
        let clean: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        format!("@__gob_fn_{}_{}", fid.0, clean)
    }

    fn crepr_ty_name(sid: StructId) -> String {
        format!("%crepr.{}", sid.0)
    }

    fn c_abi_ty(&self, ty: IrType) -> String {
        match ty {
            IrType::StructPtr(sid) if self.layouts.structs[sid.0 as usize].is_c_repr => {
                Self::crepr_ty_name(sid)
            }
            IrType::Bool => "i8".to_string(),
            other => llvm_ty(other).to_string(),
        }
    }

    fn emit(&mut self) -> String {
        self.out
            .push_str("; Gobln Native LLVM IR (generated strictly from Typed IR)\n");
        if let Some(hdr) = crate::host_target_header() {
            self.out.push_str(hdr);
            self.out.push('\n');
        }
        self.emit_crepr_types();
        self.emit_runtime_decls();
        self.emit_extern_decls();
        self.emit_static_strings();
        self.emit_static_trait_dicts();
        self.emit_static_enum_sentinels();

        for f in &self.ir.functions {
            self.emit_function(f);
        }
        self.emit_array_drop_helpers();
        self.emit_struct_drop_helpers();
        self.emit_enum_drop_helpers();
        self.emit_env_drop_helpers();
        for &(fid, retain) in &self.thunks.clone() {
            self.emit_thunk(fid, retain);
        }
        for &fid in &self.closure_thunks.clone() {
            self.emit_closure_thunk(fid);
        }
        for &fid in &self.async0_wrappers.clone() {
            self.emit_async0_wrapper(fid);
        }
        for &fid in &self.async1_wrappers.clone() {
            self.emit_async1_wrapper(fid);
        }
        self.emit_c_main();
        self.out.push_str(TBAA_METADATA_DEFS);

        std::mem::take(&mut self.out)
    }

    fn emit_crepr_types(&mut self) {
        for (idx, s) in self.ir.structs.iter().enumerate() {
            if !s.is_c_repr {
                continue;
            }
            let fields: Vec<String> = s
                .fields
                .iter()
                .filter(|f| f.ty != IrType::Unit)
                .map(|f| self.c_abi_ty(f.ty))
                .collect();
            let _ = writeln!(self.out, "%crepr.{idx} = type {{ {} }}", fields.join(", "));
        }
        self.out.push('\n');
    }

    fn emit_runtime_decls(&mut self) {
        self.out.push_str(
      r#"declare noalias ptr @gob_alloc(i64)
declare noalias ptr @gob_alloc_uninit(i64)
declare void @gob_free(ptr)
declare void @gob_rc_inc(ptr)
declare void @gob_rc_dec(ptr, i32)
declare i32 @gob_alloc_telemetry_enabled()
declare i64 @gob_get_alloc_count()
declare i64 @gob_get_live_allocs()
declare i64 @gob_str_len(ptr readonly)
declare ptr @gob_str_with_cap(i64)
declare i32 @gob_str_eq(ptr readonly, ptr readonly)
declare i64 @gob_str_cmp(ptr readonly, ptr readonly)
declare ptr @gob_str_concat(ptr readonly, ptr readonly)
declare ptr @gob_str_append(ptr, ptr readonly)
declare ptr @gob_str_push_char(ptr, i32)
declare ptr @gob_str_from_u8_vec_unchecked(ptr)
declare ptr @gob_u8_vec_from_str(ptr)
declare ptr @gob_str_join(ptr readonly, ptr readonly)
declare ptr @gob_str_lines(ptr readonly)
declare i8 @gob_str_byte_at(ptr readonly, i64)
declare i64 @gob_str_decode_char(ptr readonly, i64)
declare ptr @gob_str_from_i64(i64, i32)
declare ptr @gob_str_from_f64(double)
declare ptr @gob_str_format_fixed_f64(double, i64)
declare ptr @gob_str_from_char(i32)
declare i32 @gob_str_try_parse_i64(ptr readonly, i32, ptr)
declare i32 @gob_str_parse_f64(ptr readonly, ptr)
declare i32 @gob_str_parse_f32(ptr readonly, ptr)
declare i64 @gob_hash_bytes(ptr readonly)
declare i64 @gob_hash_i64(i64)
declare i64 @gob_hash_combine(i64, i64)
declare ptr @gob_vec_new(i64, i64)
declare ptr @gob_vec_data_ptr(ptr readonly)
declare i64 @gob_vec_get_raw(ptr readonly, i64)
declare ptr @gob_vec_push64(ptr, i64)
declare ptr @gob_vec_set64(ptr, i64, i64)
declare ptr @gob_vec_push128(ptr, ptr, ptr)
declare ptr @gob_vec_set128(ptr, i64, ptr, ptr)
declare void @gob_vec_get128(ptr readonly, i64, ptr, ptr)
declare ptr @gob_vec_pop64(ptr, ptr, ptr)
declare ptr @gob_vec_push_bytes(ptr, ptr readonly)
declare ptr @gob_vec_set_bytes(ptr, i64, ptr readonly)
declare ptr @gob_vec_pop_bytes(ptr, ptr, ptr)
declare void @gob_vec_get_bytes(ptr readonly, i64, ptr)
declare ptr @gob_vec_reverse(ptr)
declare ptr @gob_vec_ensure_unique(ptr, i64)
declare ptr @gob_vec_swap(ptr, i64, i64)
declare ptr @gob_vec_append(ptr, ptr, i32)
declare ptr @gob_vec_truncate(ptr, i64)
declare void @gob_vec_drop_elems(ptr, i32)
declare void @gob_vec_set_drop_fn(ptr, ptr)
declare ptr @gob_slice_from_vec(ptr, i64, i64)
declare ptr @gob_slice_from_slice(ptr readonly, i64, i64)
declare i64 @gob_slice_len(ptr readonly)
declare i64 @gob_slice_get_raw(ptr readonly, i64)
declare ptr @gob_slice_to_vec(ptr readonly, i32)
declare void @gob_slice_view_set(ptr, ptr readonly, i64, i64, i32)
declare ptr @gob_deque_new(i64)
declare void @gob_deque_set_drop_fn(ptr, ptr)
declare i64 @gob_deque_len(ptr readonly)
declare i64 @gob_deque_get_raw(ptr readonly, i64)
declare ptr @gob_deque_push64(ptr, i64, i32)
declare ptr @gob_deque_pop64(ptr, i32, ptr, ptr)
declare ptr @gob_map_new(i64, i64, i64)
declare void @gob_map_set_drop_fns(ptr, ptr, ptr)
declare i64 @gob_map_len(ptr readonly)
declare i64 @gob_map_used_entries(ptr readonly)
declare i32 @gob_map_entry_live(ptr readonly, i64)
declare i64 @gob_map_entry_key(ptr readonly, i64)
declare i64 @gob_map_entry_val(ptr readonly, i64)
declare i64 @gob_map_find_slot(ptr readonly, i64)
declare ptr @gob_map_insert(ptr, i64, i64)
declare ptr @gob_map_remove(ptr, i64)
declare ptr @gob_map_keys_or_vals(ptr readonly, i32, i64)
declare ptr @gob_smap_new(i64, i64)
declare void @gob_smap_set_drop_fns(ptr, ptr, ptr)
declare i64 @gob_smap_len(ptr readonly)
declare i64 @gob_smap_bsearch(ptr readonly, i64)
declare i64 @gob_smap_entry_key(ptr readonly, i64)
declare i64 @gob_smap_entry_val(ptr readonly, i64)
declare ptr @gob_smap_insert(ptr, i64, i64)
declare ptr @gob_smap_keys(ptr readonly, i64)
declare ptr @gob_heap_push(ptr, i64)
declare ptr @gob_heap_pop(ptr, ptr, ptr)
declare ptr @gob_grid_new(i64, i64, i64, i64, ptr)
declare i64 @gob_grid_width(ptr readonly)
declare i64 @gob_grid_height(ptr readonly)
declare i32 @gob_grid_get(ptr readonly, i64, i64, ptr)
declare i64 @gob_grid_get_raw(ptr readonly, i64)
declare ptr @gob_grid_set(ptr, i64, i64, i64)
declare ptr @gob_bitset_new()
declare i64 @gob_bitset_len(ptr readonly)
declare i32 @gob_bitset_contains(ptr readonly, i64)
declare ptr @gob_bitset_mutate(ptr, i64, i32)
declare ptr @gob_alloc_aligned32(i64)
declare void @gob_free_aligned32(ptr, i64)
declare ptr @gob_soa_ensure_unique(ptr)
declare ptr @gob_soa_new(i64, ptr)
declare ptr @gob_soa_with_capacity(i64, ptr, i64)
declare i64 @gob_soa_len(ptr readonly)
declare ptr @gob_soa_col_ptr(ptr readonly, i64)
declare ptr @gob_soa_push_value(ptr, ptr)
declare ptr @gob_soa_swap_remove(ptr, i64)
declare i64 @gob_soa_col_get(ptr readonly, i64, i64)
declare ptr @gob_soa_col_set(ptr, i64, i64, i64)
declare void @gob_assert_fail() noreturn
declare void @gob_assert_fail_msg(ptr readonly, i64) noreturn
declare void @gob_contract_trap(ptr readonly, i64) noreturn
declare void @gob_console_print(ptr readonly)
declare void @gob_console_println(ptr readonly)
declare void @gob_console_eprint(ptr readonly)
declare void @gob_console_eprintln(ptr readonly)
declare ptr @gob_console_read_line()
declare ptr @gob_console_read_line_opt()
declare void @gob_console_flush()
declare ptr @gob_console_read_bytes(i64)
declare ptr @gob_console_read_all_bytes()
declare ptr @gob_console_read_all()
declare i32 @gob_fs_read_to_string(ptr readonly, ptr, ptr)
declare i32 @gob_fs_read(ptr readonly, ptr, ptr)
declare i32 @gob_fs_write(ptr readonly, ptr readonly, ptr, ptr)
declare i32 @gob_fs_write_string(ptr readonly, ptr readonly, ptr, ptr)
declare i32 @gob_fs_append(ptr readonly, ptr readonly, ptr, ptr)
declare i32 @gob_fs_append_string(ptr readonly, ptr readonly, ptr, ptr)
declare i32 @gob_fs_copy(ptr readonly, ptr readonly, ptr, ptr, ptr)
declare i32 @gob_fs_rename(ptr readonly, ptr readonly, ptr, ptr)
declare i32 @gob_fs_remove_file(ptr readonly, ptr, ptr)
declare i32 @gob_fs_exists(ptr readonly, ptr, ptr, ptr)
declare i32 @gob_fs_create_dir(ptr readonly, ptr, ptr)
declare i32 @gob_fs_create_dir_all(ptr readonly, ptr, ptr)
declare i32 @gob_fs_remove_dir(ptr readonly, ptr, ptr)
declare i32 @gob_fs_remove_dir_all(ptr readonly, ptr, ptr)
declare i32 @gob_fs_metadata(ptr readonly, ptr, ptr, ptr, ptr, ptr, ptr)
declare i32 @gob_fs_read_dir(ptr readonly, ptr, ptr)
declare i64 @gob_clock_now_ms()
declare i64 @gob_clock_monotonic_ns()
declare void @gob_clock_sleep_ms(i64)
declare i32 @gob_shell_run(ptr readonly, ptr readonly, ptr, ptr, ptr, ptr, ptr, ptr)
declare i32 @gob_shell_run_with(ptr readonly, ptr readonly, i32, ptr readonly, ptr readonly, ptr readonly, ptr readonly, i32, ptr readonly, ptr, ptr, ptr, ptr, ptr, ptr)
declare i32 @gob_shell_stream_spawn(ptr readonly, ptr readonly, i32, ptr readonly, ptr readonly, ptr readonly, ptr readonly, i32, ptr readonly, ptr, ptr, ptr)
declare i32 @gob_shell_stream_poll(i64, ptr, ptr, ptr, ptr, ptr)
declare void @gob_shell_stream_stop(i64)
declare void @gob_system_exit(i32) noreturn
declare void @gob_sys_init_args(i32, ptr)
declare ptr @gob_sys_args()
declare i32 @gob_sys_env(ptr readonly, ptr)
declare i32 @gob_sys_cwd(ptr)
declare void @gob_async_yield()
declare void @gob_async_all(i64, i64, ptr, ptr)
declare i64 @gob_async_race(i64, i64)
declare i32 @gob_async_timeout(i64, i64, i64, ptr)
declare i64 @gob_async_offload(i64, i64)
declare ptr @gob_ffi_str_to_cstr(ptr readonly)
declare void @gob_ffi_free_cstr(ptr)
declare ptr @gob_ffi_manage(ptr, i64)
declare ptr @gob_ffi_managed_raw(ptr readonly)
declare i32 @atoi(ptr readonly)
declare void @llvm.memcpy.p0.p0.i64(ptr noalias writeonly, ptr noalias readonly, i64, i1 immarg)
declare void @llvm.memset.p0.i64(ptr writeonly, i8, i64, i1 immarg)
declare void @llvm.trap()
declare { i8, i1 } @llvm.uadd.with.overflow.i8(i8, i8)
declare { i16, i1 } @llvm.uadd.with.overflow.i16(i16, i16)
declare { i32, i1 } @llvm.uadd.with.overflow.i32(i32, i32)
declare { i64, i1 } @llvm.uadd.with.overflow.i64(i64, i64)
declare { i8, i1 } @llvm.usub.with.overflow.i8(i8, i8)
declare { i16, i1 } @llvm.usub.with.overflow.i16(i16, i16)
declare { i32, i1 } @llvm.usub.with.overflow.i32(i32, i32)
declare { i64, i1 } @llvm.usub.with.overflow.i64(i64, i64)
declare { i8, i1 } @llvm.umul.with.overflow.i8(i8, i8)
declare { i16, i1 } @llvm.umul.with.overflow.i16(i16, i16)
declare { i32, i1 } @llvm.umul.with.overflow.i32(i32, i32)
declare { i64, i1 } @llvm.umul.with.overflow.i64(i64, i64)
declare i8 @llvm.usub.sat.i8(i8, i8)
declare i16 @llvm.usub.sat.i16(i16, i16)
declare i32 @llvm.usub.sat.i32(i32, i32)
declare i64 @llvm.usub.sat.i64(i64, i64)
declare i32 @llvm.ssub.sat.i32(i32, i32)
declare i64 @llvm.ssub.sat.i64(i64, i64)
declare double @gob_math_cbrt(double)
declare double @gob_math_hypot(double, double)
declare double @gob_math_ln(double)
declare double @gob_math_log2(double)
declare double @gob_math_log10(double)
declare double @gob_math_exp(double)
declare double @gob_math_sin(double)
declare double @gob_math_cos(double)
declare double @gob_math_tan(double)
declare double @gob_math_atan2(double, double)
declare i32 @llvm.ctpop.i32(i32)
declare i64 @llvm.ctpop.i64(i64)
declare i32 @llvm.ctlz.i32(i32, i1 immarg)
declare i64 @llvm.ctlz.i64(i64, i1 immarg)
declare i32 @llvm.cttz.i32(i32, i1 immarg)
declare i64 @llvm.cttz.i64(i64, i1 immarg)
declare float @llvm.sqrt.f32(float)
declare float @llvm.floor.f32(float)
declare float @llvm.ceil.f32(float)
declare float @llvm.round.f32(float)
declare float @llvm.trunc.f32(float)
declare float @llvm.fabs.f32(float)
declare double @llvm.sqrt.f64(double)
declare double @llvm.floor.f64(double)
declare double @llvm.ceil.f64(double)
declare double @llvm.round.f64(double)
declare double @llvm.trunc.f64(double)
declare double @llvm.fabs.f64(double)
declare float @llvm.minimum.f32(float, float)
declare double @llvm.minimum.f64(double, double)
declare float @llvm.maximum.f32(float, float)
declare double @llvm.maximum.f64(double, double)
declare float @llvm.fma.f32(float, float, float)
declare double @llvm.fma.f64(double, double, double)

"#,
    );
        if self.ir.required_runtime_features.contains("bigint") {
            self.out.push_str(
                r#"declare ptr @gob_bigint_from_i64(i64)
declare ptr @gob_bigint_from_u64(i64)
declare i32 @gob_bigint_to_i64(ptr readonly, ptr)
declare i32 @gob_bigint_to_u64(ptr readonly, ptr)
declare double @gob_bigint_to_f64(ptr readonly)
declare ptr @gob_bigint_add(ptr readonly, ptr readonly)
declare ptr @gob_bigint_sub(ptr readonly, ptr readonly)
declare ptr @gob_bigint_mul(ptr readonly, ptr readonly)
declare ptr @gob_bigint_div(ptr readonly, ptr readonly)
declare ptr @gob_bigint_rem(ptr readonly, ptr readonly)
declare ptr @gob_bigint_neg(ptr readonly)
declare ptr @gob_bigint_abs(ptr readonly)
declare ptr @gob_bigint_pow(ptr readonly, i32)
declare ptr @gob_bigint_gcd(ptr readonly, ptr readonly)
declare ptr @gob_bigint_mod_pow(ptr readonly, ptr readonly, ptr readonly)
declare i64 @gob_bigint_bit_len(ptr readonly)
declare i32 @gob_bigint_signum(ptr readonly)
declare i32 @gob_bigint_is_zero(ptr readonly)
declare i32 @gob_bigint_eq(ptr readonly, ptr readonly)
declare i64 @gob_bigint_cmp(ptr readonly, ptr readonly)
declare i64 @gob_bigint_hash(ptr readonly)
declare ptr @gob_bigint_to_string(ptr readonly)
declare i32 @gob_bigint_parse_radix(ptr readonly, i32, ptr)

"#,
            );
        }
        if self.ir.required_runtime_features.contains("regex") {
            self.out.push_str(
                r#"declare ptr @gob_regex_compile(ptr readonly, ptr)
declare i32 @gob_regex_is_match(ptr readonly, ptr readonly)
declare i32 @gob_regex_find(ptr readonly, ptr readonly, ptr, ptr)
declare ptr @gob_regex_find_all_pairs(ptr readonly, ptr readonly)
declare ptr @gob_regex_captures_flat(ptr readonly, ptr readonly)
declare ptr @gob_regex_captures_all_flat(ptr readonly, ptr readonly, ptr)
declare ptr @gob_regex_replace(ptr readonly, ptr readonly, ptr readonly)
declare ptr @gob_regex_replace_all(ptr readonly, ptr readonly, ptr readonly)
declare ptr @gob_regex_split(ptr readonly, ptr readonly)
declare ptr @gob_regex_escape(ptr readonly)
declare ptr @gob_regex_slice_utf8(ptr readonly, i64, i64)

"#,
            );
        }
        if self.ir.required_runtime_features.contains("sqlite") {
            self.out.push_str(
                r#"declare ptr @gob_sqlite_open_in_memory(ptr)
declare ptr @gob_sqlite_open(ptr readonly, ptr)
declare ptr @gob_sqlite_open_cached(ptr readonly, ptr)
declare i64 @gob_sqlite_execute(ptr readonly, ptr readonly, ptr readonly, ptr)
declare ptr @gob_sqlite_query(ptr readonly, ptr readonly, ptr readonly, ptr)
declare i64 @gob_sqlite_begin(ptr readonly, ptr)
declare i64 @gob_sqlite_commit(ptr readonly, ptr)
declare i64 @gob_sqlite_rollback(ptr readonly, ptr)
declare void @gob_sqlite_close(ptr)

"#,
            );
        }
        if self.ir.required_runtime_features.contains("postgres") {
            self.out.push_str(
                r#"declare ptr @gob_pg_connect(ptr readonly, ptr)
declare ptr @gob_pg_connect_cached(ptr readonly, ptr)
declare i64 @gob_pg_execute(ptr readonly, ptr readonly, ptr readonly, ptr)
declare ptr @gob_pg_query(ptr readonly, ptr readonly, ptr readonly, ptr)
declare i64 @gob_pg_begin(ptr readonly, ptr)
declare i64 @gob_pg_commit(ptr readonly, ptr)
declare i64 @gob_pg_rollback(ptr readonly, ptr)
declare void @gob_pg_close(ptr)

"#,
            );
        }
        if self.ir.required_runtime_features.contains("hob") {
            self.out.push_str(
                r#"declare ptr @gob_hob_create(ptr readonly, ptr)
declare void @gob_hob_destroy(ptr)
declare ptr @gob_hob_poll_event(ptr, i64, ptr)
declare i64 @gob_hob_submit_frame(ptr, ptr readonly, ptr)
declare ptr @gob_hob_measure_text(ptr, ptr readonly, double, ptr)
declare i64 @gob_hob_wake(ptr, ptr)

"#,
            );
        }
    }

    fn emit_extern_decls(&mut self) {
        let mut seen = HashSet::new();
        for ef in &self.ir.extern_fns {
            if ef.name == "atoi" || ef.name.starts_with("gob_") || !seen.insert(ef.name.clone()) {
                continue;
            }
            let ret = self.c_abi_ty(ef.ret_type);
            let params: Vec<String> = ef
                .params
                .iter()
                .filter(|&&t| t != IrType::Unit)
                .map(|&t| self.c_abi_ty(t))
                .collect();
            let _ = writeln!(
                self.out,
                "declare {ret} @{}({})",
                ef.name,
                params.join(", ")
            );
        }
        if !self.ir.extern_fns.is_empty() {
            self.out.push('\n');
        }
    }

    fn emit_static_string_global(&mut self, sym: &str, text: &str) {
        let bytes = text.as_bytes();
        let len = bytes.len();
        let escaped = escape_llvm_bytes(bytes);
        let _ = writeln!(
            self.out,
            "{sym} = private unnamed_addr constant {{ i64, i64, [{len} x i8] }} {{ i64 -1, i64 {len}, [{len} x i8] c\"{escaped}\" }}, align 8"
        );
    }

    fn emit_static_strings(&mut self) {
        for (idx, s) in self.ir.strings.iter().enumerate() {
            self.emit_static_string_global(&format!("@.str.{idx}"), s);
        }
        self.emit_static_string_global("@.str.true", "true");
        self.emit_static_string_global("@.str.false", "false");
        self.emit_static_string_global("@.str.unit", "()");
        self.emit_static_string_global("@.str.sys_os", std::env::consts::OS);
        self.emit_static_string_global("@.str.sys_arch", std::env::consts::ARCH);
        self.out.push('\n');
    }

    fn emit_static_trait_dicts(&mut self) {
        for d in &self.ir.dicts {
            let n = d.methods.len().max(1);
            let elems: Vec<String> = if d.methods.is_empty() {
                vec!["ptr null".to_string()]
            } else {
                d.methods
                    .iter()
                    .map(|m| {
                        let tname = &self.thunk_names[&(*m, false)];
                        format!("ptr {tname}")
                    })
                    .collect()
            };
            let _ = writeln!(
                self.out,
                "@.dict.{} = private unnamed_addr constant [{n} x ptr] [{}], align 8",
                d.id.0,
                elems.join(", ")
            );
        }
        if !self.ir.dicts.is_empty() {
            self.out.push('\n');
        }
    }

    fn emit_static_enum_sentinels(&mut self) {
        let mut emitted = false;
        for (eid_idx, el) in self.ir.enums.iter().enumerate() {
            if el.is_unit_only {
                continue;
            }
            for v in &el.variants {
                if v.payloads.iter().all(|p| p.ty == IrType::Unit) {
                    let _ = writeln!(
                        self.out,
                        "@.gob_enum_sentinel.{eid_idx}.{} = private unnamed_addr constant {{ i64, i64 }} {{ i64 -1, i64 {} }}, align 16",
                        v.tag, v.tag
                    );
                    emitted = true;
                }
            }
        }
        if emitted {
            self.out.push('\n');
        }
    }

    /// Emits a `SoaVec` outlined column loop (`__gob_soa_mapcol_*`) directly in SSA form:
    /// `phi` induction variable, `noalias`/`align 32` column pointer params (attached by the
    /// normal param-attribute path in `emit_function`), unchecked scalar loads/stores in the
    /// body, and `add nuw` increment. Returns `false` without emitting anything when `ir_fn`
    /// is not the canonical 4-block loop, so the caller falls back to the alloca emitter.
    fn soa_col_param_attr(&self, fid: FuncId, soa_col_pos: usize, own: Ownership) -> &'static str {
        if let Some(meta) = self.soa_col_attrs.get(&fid).and_then(|cs| cs.get(soa_col_pos)) {
            match (meta.kind, meta.is_writable, meta.noalias) {
                (gobln_ir::FusedBufKind::SoaCol, true, _) => " noalias align 32",
                (gobln_ir::FusedBufKind::SoaCol, false, true) => " noalias readonly align 32",
                (gobln_ir::FusedBufKind::SoaCol, false, false) => " readonly align 32",
                // `Vec[T]` data buffers are allocated via `gob_alloc` (16-byte aligned, NOT 32-byte).
                (gobln_ir::FusedBufKind::VecBuf, true, _) => " noalias",
                (gobln_ir::FusedBufKind::VecBuf, false, true) => " noalias readonly",
                (gobln_ir::FusedBufKind::VecBuf, false, false) => " readonly",
            }
        } else if own == Ownership::Borrowed {
            " noalias readonly align 32"
        } else {
            " noalias align 32"
        }
    }

    /// Emits an outlined `__gob_soa_fused_fold_*` loop directly in SSA form (with `%phi_idx`
    /// and `%phi_acc` in the header) for the canonical unfiltered 4-block case; falls back to
    /// `emit_function` (which still attaches exact `readonly align 32` / `noalias` attrs) for
    /// filtered or branching loops so LLVM `mem2reg` lifts all phis cleanly.
    fn try_emit_soa_fold_ssa(&mut self, ir_fn: &IrFunction) -> bool {
        if !ir_fn.name.starts_with("__gob_soa_fused_fold_") || ir_fn.blocks.len() != 4 {
            return false;
        }
        let entry = &ir_fn.blocks[0];
        let Terminator::Jump { target: header_id } = &entry.term else {
            return false;
        };
        let Some(header) = ir_fn.blocks.get(header_id.0 as usize) else {
            return false;
        };
        let Terminator::Branch {
            then_bb, else_bb, ..
        } = &header.term
        else {
            return false;
        };
        let Some(body) = ir_fn.blocks.get(then_bb.0 as usize) else {
            return false;
        };
        let Some(exit) = ir_fn.blocks.get(else_bb.0 as usize) else {
            return false;
        };
        match &body.term {
            Terminator::Jump { target } if target == header_id => {}
            _ => return false,
        }
        if !matches!(exit.term, Terminator::Return { value: Some(_) }) {
            return false;
        }
        // Find `idx` (zero-init in entry) and `acc` (copied from `init_param` in entry).
        let mut idx = None;
        let mut acc_init = None;
        for inst in &entry.insts {
            match inst {
                IrInst::ConstI64 { dst, val: 0 } => {
                    idx = Some(*dst);
                }
                IrInst::Copy { dst, src }
                    if entry
                        .insts
                        .iter()
                        .any(|i| matches!(i, IrInst::ConstI64 { dst: d, val: 0 } if d == src)) =>
                {
                    idx = Some(*dst);
                }
                IrInst::Copy { dst, src }
                    if ir_fn.params.iter().any(|(pid, _, _)| pid == src) =>
                {
                    acc_init = Some((*dst, *src));
                }
                _ => {}
            }
        }
        let (Some(idx), Some((acc, init_param))) = (idx, acc_init) else {
            return false;
        };
        let next_idx = body.insts.iter().find_map(|i| match i {
            IrInst::IndexAddNuw { dst, lhs, .. } if *lhs == idx => Some(*dst),
            _ => None,
        });
        let Some(next_idx) = next_idx else {
            return false;
        };
        let next_acc = body.insts.iter().find_map(|i| match i {
            IrInst::Copy { dst, src } if *dst == acc => Some(*src),
            _ => None,
        });
        let Some(next_acc) = next_acc else {
            return false;
        };
        if !body
            .insts
            .iter()
            .any(|i| matches!(i, IrInst::Copy { dst, src } if *dst == idx && *src == next_idx))
        {
            return false;
        }
        // Ensure `acc` is not overwritten anywhere else in the body.
        let acc_writes = body
            .insts
            .iter()
            .filter(|i| matches!(i, IrInst::Copy { dst, .. } if *dst == acc))
            .count();
        if acc_writes != 1 {
            return false;
        }
        // Ensure `next_acc` is defined in body before the copy.
        let mut sym_decls = Vec::new();
        let mut soa_col_pos = 0usize;
        for &(lid, ty, own) in &ir_fn.params {
            if ty == IrType::Unit {
                continue;
            }
            let lt = llvm_ty(ty);
            let attr = if matches!(ty, IrType::InlineArray(_)) {
                " noalias"
            } else if ty == IrType::SoaColPtr {
                let a = self.soa_col_param_attr(ir_fn.id, soa_col_pos, own);
                soa_col_pos += 1;
                a
            } else if is_ptr_ty(ty) && own == Ownership::Borrowed {
                " readonly"
            } else {
                ""
            };
            sym_decls.push(format!("{lt}{attr} %p{}", lid.0));
        }
        let sym = self.fn_sym(ir_fn.id);
        let ret_ty = llvm_ty(ir_fn.ret_type).to_string();
        let linkage_cc = self.fn_def_linkage_cc(ir_fn.id);
        let _ = writeln!(
            self.out,
            "define {linkage_cc}{ret_ty} {sym}({}) {{",
            sym_decls.join(", ")
        );

        let mut map: HashMap<u32, String> = HashMap::new();
        for &(lid, ty, _) in &ir_fn.params {
            if ty != IrType::Unit {
                map.insert(lid.0, format!("%p{}", lid.0));
            }
        }
        let phi_idx = format!("%phi{}", idx.0);
        let phi_acc = format!("%phi_acc{}", acc.0);
        let acc_lt = llvm_ty(ir_fn.locals[acc.0 as usize]);
        let next_idx_name = format!("%next{}", next_idx.0);
        let next_acc_name = format!("%next_acc{}", next_acc.0);
        map.insert(idx.0, phi_idx.clone());
        map.insert(acc.0, phi_acc.clone());
        map.insert(next_idx.0, next_idx_name.clone());
        map.insert(next_acc.0, next_acc_name.clone());
        self.ssa_locals = Some(map);

        let empty_promotable: HashMap<LocalId, u64> = HashMap::new();
        let _ = writeln!(self.out, "bb{}:", entry.id.0);
        for (i, inst) in entry.insts.iter().enumerate() {
            if matches!(inst, IrInst::ConstI64 { dst, val: 0 } if *dst == idx)
                || matches!(inst, IrInst::Copy { dst, .. } if *dst == idx || *dst == acc)
            {
                continue;
            }
            if let IrInst::ConstI64 { dst, val: 0 } = inst
                && entry
                    .insts
                    .iter()
                    .any(|c| matches!(c, IrInst::Copy { dst: cd, src } if *cd == idx && src == dst))
            {
                continue;
            }
            self.emit_inst(ir_fn, &entry.insts, i, inst, &empty_promotable);
        }
        self.emit_term(ir_fn, &entry.term);

        let mut body_buf = String::new();
        std::mem::swap(&mut self.out, &mut body_buf);
        let _ = writeln!(self.out, "bb{}:", body.id.0);
        for (i, inst) in body.insts.iter().enumerate() {
            if matches!(inst, IrInst::Copy { dst, .. } if *dst == idx || *dst == acc) {
                continue;
            }
            self.emit_inst(ir_fn, &body.insts, i, inst, &empty_promotable);
        }
        self.emit_term(ir_fn, &body.term);
        std::mem::swap(&mut self.out, &mut body_buf);

        let actual_next_idx = self.ssa_locals.as_ref().unwrap()[&next_idx.0].clone();
        let actual_next_acc = self.ssa_locals.as_ref().unwrap()[&next_acc.0].clone();

        let _ = writeln!(self.out, "bb{}:", header.id.0);
        let _ = writeln!(
            self.out,
            "  {phi_idx} = phi i64 [ 0, %bb{} ], [ {actual_next_idx}, %bb{} ]",
            entry.id.0, body.id.0
        );
        let _ = writeln!(
            self.out,
            "  {phi_acc} = phi {acc_lt} [ %p{}, %bb{} ], [ {actual_next_acc}, %bb{} ]",
            init_param.0, entry.id.0, body.id.0
        );
        for (i, inst) in header.insts.iter().enumerate() {
            self.emit_inst(ir_fn, &header.insts, i, inst, &empty_promotable);
        }
        self.emit_term(ir_fn, &header.term);

        self.out.push_str(&body_buf);

        // Restore loop-header phi bindings for the exit block.
        if let Some(m) = &mut self.ssa_locals {
            m.insert(idx.0, phi_idx);
            m.insert(acc.0, phi_acc);
        }

        let _ = writeln!(self.out, "bb{}:", exit.id.0);
        for (i, inst) in exit.insts.iter().enumerate() {
            self.emit_inst(ir_fn, &exit.insts, i, inst, &empty_promotable);
        }
        self.emit_term(ir_fn, &exit.term);
        self.out.push_str("}\n\n");

        self.ssa_locals = None;
        true
    }

    fn try_emit_soa_ssa(&mut self, ir_fn: &IrFunction) -> bool {
        if !(ir_fn.name.starts_with("__gob_soa_mapcol_")
            || (ir_fn.name.starts_with("__gob_soa_fused_")
                && !ir_fn.name.starts_with("__gob_soa_fused_fold_")))
            || ir_fn.blocks.len() != 4
        {
            return false;
        }
        let entry = &ir_fn.blocks[0];
        let Terminator::Jump { target: header_id } = &entry.term else {
            return false;
        };
        let Some(header) = ir_fn.blocks.get(header_id.0 as usize) else {
            return false;
        };
        let Terminator::Branch { then_bb, else_bb, .. } = &header.term else {
            return false;
        };
        let Some(body) = ir_fn.blocks.get(then_bb.0 as usize) else {
            return false;
        };
        let Some(exit) = ir_fn.blocks.get(else_bb.0 as usize) else {
            return false;
        };
        match &body.term {
            Terminator::Jump { target } if target == header_id => {}
            _ => return false,
        }
        if !matches!(exit.term, Terminator::Return { .. }) {
            return false;
        }

        // Induction variable: `idx` is zero-initialised in the entry block, either by
        // `ConstI64 { dst: idx, val: 0 }` or by `Copy { dst: idx, src: <const0> }`.
        let mut idx = None;
        for inst in &entry.insts {
            match inst {
                IrInst::ConstI64 { dst, val: 0 } => {
                    idx = Some(*dst);
                    break;
                }
                IrInst::Copy { dst, src } => {
                    if entry
                        .insts
                        .iter()
                        .any(|i| matches!(i, IrInst::ConstI64 { dst: d, val: 0 } if d == src))
                    {
                        idx = Some(*dst);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(idx) = idx else {
            return false;
        };

        // Back-edge: body contains `next = IndexAddNuw(idx, _)` and `Copy idx <- next`.
        let mut next_local = None;
        for inst in &body.insts {
            if let IrInst::IndexAddNuw { dst, lhs, .. } = inst
                && *lhs == idx
            {
                next_local = Some(*dst);
            }
        }
        let Some(next_local) = next_local else {
            return false;
        };
        if !body
            .insts
            .iter()
            .any(|i| matches!(i, IrInst::Copy { dst, src } if *dst == idx && *src == next_local))
        {
            return false;
        }

        let sym = self.fn_sym(ir_fn.id);
        let ret_ty = llvm_ty(ir_fn.ret_type).to_string();
        let mut param_decls = Vec::new();
        let mut soa_col_pos = 0usize;
        for &(lid, ty, own) in &ir_fn.params {
            if ty == IrType::Unit {
                continue;
            }
            let lt = llvm_ty(ty);
            let attr = if matches!(ty, IrType::InlineArray(_)) {
                " noalias"
            } else if ty == IrType::SoaColPtr {
                let a = self.soa_col_param_attr(ir_fn.id, soa_col_pos, own);
                soa_col_pos += 1;
                a
            } else if is_ptr_ty(ty) && own == Ownership::Borrowed {
                " readonly"
            } else {
                ""
            };
            param_decls.push(format!("{lt}{attr} %p{}", lid.0));
        }
        let linkage_cc = self.fn_def_linkage_cc(ir_fn.id);
        let _ = writeln!(
            self.out,
            "define {linkage_cc}{ret_ty} {sym}({}) {{",
            param_decls.join(", ")
        );

        let mut map: HashMap<u32, String> = HashMap::new();
        for &(lid, ty, _) in &ir_fn.params {
            if ty != IrType::Unit {
                map.insert(lid.0, format!("%p{}", lid.0));
            }
        }
        let phi_name = format!("%phi{}", idx.0);
        map.insert(idx.0, phi_name.clone());
        map.insert(next_local.0, format!("%next{}", next_local.0));
        self.ssa_locals = Some(map);

        let empty_promotable: HashMap<LocalId, u64> = HashMap::new();

        // entry block: skip the initial zero definition of `idx` (the phi carries it)
        let _ = writeln!(self.out, "bb{}:", entry.id.0);
        for (i, inst) in entry.insts.iter().enumerate() {
            if let IrInst::ConstI64 { dst, val: 0 } = inst
                && *dst == idx
            {
                continue;
            }
            if matches!(inst, IrInst::Copy { dst, .. } if *dst == idx) {
                continue;
            }
            self.emit_inst(ir_fn, &entry.insts, i, inst, &empty_promotable);
        }
        self.emit_term(ir_fn, &entry.term);

        // loop header with phi
        let _ = writeln!(self.out, "bb{}:", header.id.0);
        let _ = writeln!(
            self.out,
            "  {phi_name} = phi i64 [ 0, %bb{} ], [ %next{}, %bb{} ]",
            entry.id.0, next_local.0, body.id.0
        );
        for (i, inst) in header.insts.iter().enumerate() {
            self.emit_inst(ir_fn, &header.insts, i, inst, &empty_promotable);
        }
        self.emit_term(ir_fn, &header.term);

        // body block: skip the back-edge `Copy idx <- next` (the phi carries it)
        let _ = writeln!(self.out, "bb{}:", body.id.0);
        for (i, inst) in body.insts.iter().enumerate() {
            if matches!(inst, IrInst::Copy { dst, .. } if *dst == idx) {
                continue;
            }
            self.emit_inst(ir_fn, &body.insts, i, inst, &empty_promotable);
        }
        self.emit_term(ir_fn, &body.term);

        // exit block
        let _ = writeln!(self.out, "bb{}:", exit.id.0);
        for (i, inst) in exit.insts.iter().enumerate() {
            self.emit_inst(ir_fn, &exit.insts, i, inst, &empty_promotable);
        }
        self.emit_term(ir_fn, &exit.term);
        self.out.push_str("}\n\n");

        self.ssa_locals = None;
        true
    }

    fn emit_function(&mut self, ir_fn: &IrFunction) {
        if self.try_emit_soa_ssa(ir_fn) || self.try_emit_soa_fold_ssa(ir_fn) {
            return;
        }
        let sym = self.fn_sym(ir_fn.id);
        let ret_ty = if let Some(tys) = ir_fn.ret_multi_types(&self.ir.structs) {
            let parts: Vec<&str> = tys.iter().map(|&t| llvm_ty(t)).collect();
            format!("{{ {} }}", parts.join(", "))
        } else {
            llvm_ty(ir_fn.ret_type).to_string()
        };
        let mut param_decls = Vec::new();
        let mut soa_col_pos = 0usize;
        for &(lid, ty, own) in &ir_fn.params {
            if ty == IrType::Unit {
                continue;
            }
            let lt = llvm_ty(ty);
            // Borrow Inference -> LLVM `readonly` attribute on borrowed heap pointers;
            // InlineArray stack pointers get `noalias` for aggressive LICM/vectorization.
            let attr = if matches!(ty, IrType::InlineArray(_)) {
                " noalias"
            } else if ty == IrType::SoaColPtr {
                let a = self.soa_col_param_attr(ir_fn.id, soa_col_pos, own);
                soa_col_pos += 1;
                a
            } else if is_ptr_ty(ty) && own == Ownership::Borrowed {
                " readonly"
            } else {
                ""
            };
            param_decls.push(format!("{lt}{attr} %p{}", lid.0));
        }

        let linkage_cc = self.fn_def_linkage_cc(ir_fn.id);
        let _ = writeln!(
            self.out,
            "define {linkage_cc}{ret_ty} {sym}({}) {{",
            param_decls.join(", ")
        );
        self.out.push_str("entry:\n");

        // SROA / Unboxed Stack Promotion: find non-escaping local StructNew/EnumNew allocations
        // that can live on the stack (with rc=-1) so LLVM SROA promotes them straight into registers!
        let stack_promotable = find_stack_promotable_allocs(ir_fn, &self.layouts);
        let mut slice_view_locals: HashSet<u32> = HashSet::new();
        for bb in &ir_fn.blocks {
            for inst in &bb.insts {
                if let IrInst::SliceViewAlloc { dst } = inst {
                    slice_view_locals.insert(dst.0);
                }
            }
        }

        // Emit entry-block stack `alloca` slots for all non-unit locals (Mem2Reg/SROA lifts to SSA).
        for (idx, &ty) in ir_fn.locals.iter().enumerate() {
            if ty == IrType::Unit {
                continue;
            }
            let lt = llvm_ty(ty);
            let _ = writeln!(self.out, "  %l{idx} = alloca {lt}, align 8");
            if let IrType::InlineArray(aid) = ty {
                let alayout = &self.ir.inline_arrays[aid.0 as usize];
                let elem_sz = native_container_elem_size(alayout.elem_ty);
                let bytes = 16 + (alayout.len as u64 * elem_sz).max(16);
                let _ = writeln!(
                    self.out,
                    "  %arr_stk_{idx} = alloca [{bytes} x i8], align 16"
                );
            }
            if let Some(sz) = stack_promotable.get(&LocalId(idx as u32)) {
                let _ = writeln!(self.out, "  %obj_stk_{idx} = alloca [{sz} x i8], align 16");
            }
            if slice_view_locals.contains(&(idx as u32)) {
                let _ = writeln!(self.out, "  %slice_stk_{idx} = alloca [32 x i8], align 8");
            }
        }
        // Stack slots for passing fat `IrType::FnPtr` (`{ ptr, ptr }`) args across `EffectCall`
        // (`i64`-packed effect dict thunks) without growing stack inside loops.
        let mut max_effect_fn_args = 0usize;
        for bb in &ir_fn.blocks {
            for inst in &bb.insts {
                if let IrInst::EffectCall { arg_tys, .. } = inst {
                    let count = arg_tys.iter().filter(|&&t| t == IrType::FnPtr).count();
                    max_effect_fn_args = max_effect_fn_args.max(count);
                }
            }
        }
        for i in 0..max_effect_fn_args {
            let _ = writeln!(self.out, "  %_eff_fn_arg_{i} = alloca {{ ptr, ptr }}, align 8");
        }

        // Hoist the `[N x i64]` scratch buffers of `SoaNew`/`SoaPush` into the entry block.
        // Emitting them inline in a loop basic block would decrement `%rsp` on every
        // iteration (dynamic alloca), overflowing the stack for large push loops.
        // One distinct slot per instruction site so multiple/nested sites never clobber.
        self.soa_entry_slots.clear();
        for bb in &ir_fn.blocks {
            for inst in &bb.insts {
                let n = match inst {
                    IrInst::SoaPush { vals, .. } => vals.len(),
                    IrInst::SoaNew { struct_id, .. }
                    | IrInst::SoaWithCapacity { struct_id, .. } => {
                        self.ir.structs[struct_id.0 as usize].fields.len()
                    }
                    _ => continue,
                };
                let slot = self.tmp();
                let _ = writeln!(self.out, "  {slot} = alloca [{n} x i64], align 8");
                self.soa_entry_slots
                    .insert(inst as *const IrInst as usize, slot);
            }
        }

        // Store parameters into their local slots; zero-initialize non-param slots.
        let param_ids: HashSet<u32> = ir_fn.params.iter().map(|(l, _, _)| l.0).collect();
        for (idx, &ty) in ir_fn.locals.iter().enumerate() {
            if ty == IrType::Unit {
                continue;
            }
            let lt = llvm_ty(ty);
            if param_ids.contains(&(idx as u32)) {
                let _ = writeln!(self.out, "  store {lt} %p{idx}, ptr %l{idx}");
            } else {
                let zero = zero_literal(ty);
                let _ = writeln!(self.out, "  store {lt} {zero}, ptr %l{idx}");
            }
        }

        if ir_fn.blocks.is_empty() {
            if let Some(tys) = ir_fn.ret_multi_types(&self.ir.structs) {
                let parts: Vec<String> = tys
                    .iter()
                    .map(|&t| format!("{} {}", llvm_ty(t), zero_literal(t)))
                    .collect();
                let _ = writeln!(self.out, "  ret {ret_ty} {{ {} }}\n}}\n", parts.join(", "));
            } else if ir_fn.ret_type == IrType::Unit {
                self.out.push_str("  ret void\n}\n\n");
            } else {
                let z = zero_literal(ir_fn.ret_type);
                let _ = writeln!(self.out, "  ret {ret_ty} {z}\n}}\n");
            }
            return;
        }

        self.out.push_str("  br label %bb0\n");

        for bb in &ir_fn.blocks {
            let _ = writeln!(self.out, "bb{}:", bb.id.0);
            for (inst_idx, inst) in bb.insts.iter().enumerate() {
                self.emit_inst(ir_fn, &bb.insts, inst_idx, inst, &stack_promotable);
            }
            self.emit_term(ir_fn, &bb.term);
        }

        self.out.push_str("}\n\n");
    }

    fn load_local(&mut self, ir_fn: &IrFunction, lid: LocalId) -> String {
        if let Some(map) = &self.ssa_locals {
            if let Some(v) = map.get(&lid.0) {
                return v.clone();
            }
            let ty = ir_fn.locals[lid.0 as usize];
            return zero_literal(ty).to_string();
        }
        let ty = ir_fn.locals[lid.0 as usize];
        let lt = llvm_ty(ty);
        let t = self.tmp();
        let _ = writeln!(self.out, "  {t} = load {lt}, ptr %l{}", lid.0);
        t
    }

    fn emit_inline_rc_inc(&mut self, p: &str) {
        let nn = self.tmp();
        let l_chk = self.tmp();
        let l_inc = self.tmp();
        let l_done = self.tmp();
        let (chk_l, inc_l, done_l) = (&l_chk[1..], &l_inc[1..], &l_done[1..]);
        let _ = writeln!(self.out, "  {nn} = icmp ne ptr {p}, null");
        let _ = writeln!(self.out, "  br i1 {nn}, label %{chk_l}, label %{done_l}");
        let _ = writeln!(self.out, "{chk_l}:");
        let rc = self.tmp();
        let pos = self.tmp();
        let _ = writeln!(self.out, "  {rc} = load i64, ptr {p}, align 8");
        let _ = writeln!(self.out, "  {pos} = icmp sgt i64 {rc}, 0");
        let _ = writeln!(self.out, "  br i1 {pos}, label %{inc_l}, label %{done_l}");
        let _ = writeln!(self.out, "{inc_l}:");
        let rc2 = self.tmp();
        let _ = writeln!(self.out, "  {rc2} = add i64 {rc}, 1");
        let _ = writeln!(self.out, "  store i64 {rc2}, ptr {p}, align 8");
        let _ = writeln!(self.out, "  br label %{done_l}");
        let _ = writeln!(self.out, "{done_l}:");
    }

    /// Inline `RcDec` for shallow `Simple` (`kind == 0`) objects with zero recursive children:
    /// decrements `rc` in-place when `rc > 0`, and calls `@gob_free(p)` only when `rc` hits `0`.
    /// Returns the label name (without leading `%`) of the exit basic block.
    fn emit_inline_rc_dec_simple(&mut self, p: &str) -> String {
        let nn = self.tmp();
        let l_chk = self.tmp();
        let l_dec = self.tmp();
        let l_free = self.tmp();
        let l_done = self.tmp();
        let (chk_l, dec_l, free_l, done_l) = (&l_chk[1..], &l_dec[1..], &l_free[1..], &l_done[1..]);
        let _ = writeln!(self.out, "  {nn} = icmp ne ptr {p}, null");
        let _ = writeln!(self.out, "  br i1 {nn}, label %{chk_l}, label %{done_l}");
        let _ = writeln!(self.out, "{chk_l}:");
        let rc = self.tmp();
        let pos = self.tmp();
        let _ = writeln!(self.out, "  {rc} = load i64, ptr {p}, align 8");
        let _ = writeln!(self.out, "  {pos} = icmp sgt i64 {rc}, 0");
        let _ = writeln!(self.out, "  br i1 {pos}, label %{dec_l}, label %{done_l}");
        let _ = writeln!(self.out, "{dec_l}:");
        let next = self.tmp();
        let is_zero = self.tmp();
        let _ = writeln!(self.out, "  {next} = sub i64 {rc}, 1");
        let _ = writeln!(self.out, "  store i64 {next}, ptr {p}, align 8");
        let _ = writeln!(self.out, "  {is_zero} = icmp eq i64 {next}, 0");
        let _ = writeln!(
            self.out,
            "  br i1 {is_zero}, label %{free_l}, label %{done_l}"
        );
        let _ = writeln!(self.out, "{free_l}:");
        let _ = writeln!(self.out, "  call void @gob_free(ptr {p})");
        let _ = writeln!(self.out, "  br label %{done_l}");
        let _ = writeln!(self.out, "{done_l}:");
        done_l.to_string()
    }

    /// Inline `RcDec` fast path for containers and recursive drop thunks:
    /// decrements `rc` in-place when `rc > 1`, and invokes `slow_call` untouched when `rc == 1`.
    fn emit_inline_rc_dec_with_slow(&mut self, p: &str, slow_call: &str) {
        let nn = self.tmp();
        let l_chk = self.tmp();
        let l_dec = self.tmp();
        let l_slow_chk = self.tmp();
        let l_slow = self.tmp();
        let l_done = self.tmp();
        let (chk_l, dec_l, slowchk_l, slow_l, done_l) = (
            &l_chk[1..],
            &l_dec[1..],
            &l_slow_chk[1..],
            &l_slow[1..],
            &l_done[1..],
        );
        let _ = writeln!(self.out, "  {nn} = icmp ne ptr {p}, null");
        let _ = writeln!(self.out, "  br i1 {nn}, label %{chk_l}, label %{done_l}");
        let _ = writeln!(self.out, "{chk_l}:");
        let rc = self.tmp();
        let gt1 = self.tmp();
        let _ = writeln!(self.out, "  {rc} = load i64, ptr {p}, align 8");
        let _ = writeln!(self.out, "  {gt1} = icmp sgt i64 {rc}, 1");
        let _ = writeln!(
            self.out,
            "  br i1 {gt1}, label %{dec_l}, label %{slowchk_l}"
        );
        let _ = writeln!(self.out, "{dec_l}:");
        let next = self.tmp();
        let _ = writeln!(self.out, "  {next} = sub i64 {rc}, 1");
        let _ = writeln!(self.out, "  store i64 {next}, ptr {p}, align 8");
        let _ = writeln!(self.out, "  br label %{done_l}");
        let _ = writeln!(self.out, "{slowchk_l}:");
        let eq1 = self.tmp();
        let _ = writeln!(self.out, "  {eq1} = icmp eq i64 {rc}, 1");
        let _ = writeln!(self.out, "  br i1 {eq1}, label %{slow_l}, label %{done_l}");
        let _ = writeln!(self.out, "{slow_l}:");
        let _ = writeln!(self.out, "  {slow_call}");
        let _ = writeln!(self.out, "  br label %{done_l}");
        let _ = writeln!(self.out, "{done_l}:");
    }

    fn store_local(&mut self, ir_fn: &IrFunction, lid: LocalId, val: &str) {
        let ty = ir_fn.locals[lid.0 as usize];
        if ty == IrType::Unit {
            return;
        }
        if let Some(map) = &mut self.ssa_locals {
            map.insert(lid.0, val.to_string());
            return;
        }
        let lt = llvm_ty(ty);
        let _ = writeln!(self.out, "  store {lt} {val}, ptr %l{}", lid.0);
    }

    fn pack_to_i64(&mut self, val: &str, ty: IrType) -> String {
        match ty {
            IrType::Unit => "0".to_string(),
            IrType::I64 | IrType::U64 | IrType::Usize => val.to_string(),
            IrType::U8 => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = zext i8 {val} to i64");
                t
            }
            IrType::U16 => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = zext i16 {val} to i64");
                t
            }
            IrType::I32 | IrType::U32 | IrType::EnumScalar(_) => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = zext i32 {val} to i64");
                t
            }
            IrType::Bool => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = zext i1 {val} to i64");
                t
            }
            IrType::F64 => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = bitcast double {val} to i64");
                t
            }
            IrType::F32 => {
                let t1 = self.tmp();
                let t2 = self.tmp();
                let _ = writeln!(self.out, "  {t1} = bitcast float {val} to i32");
                let _ = writeln!(self.out, "  {t2} = zext i32 {t1} to i64");
                t2
            }
            _ => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = ptrtoint ptr {val} to i64");
                t
            }
        }
    }

    fn unpack_from_i64(&mut self, val: &str, ty: IrType) -> String {
        match ty {
            IrType::Unit => String::new(),
            IrType::I64 | IrType::U64 | IrType::Usize => val.to_string(),
            IrType::U8 => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = trunc i64 {val} to i8");
                t
            }
            IrType::U16 => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = trunc i64 {val} to i16");
                t
            }
            IrType::I32 | IrType::U32 | IrType::EnumScalar(_) => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = trunc i64 {val} to i32");
                t
            }
            IrType::Bool => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = trunc i64 {val} to i1");
                t
            }
            IrType::F64 => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = bitcast i64 {val} to double");
                t
            }
            IrType::F32 => {
                let t1 = self.tmp();
                let t2 = self.tmp();
                let _ = writeln!(self.out, "  {t1} = trunc i64 {val} to i32");
                let _ = writeln!(self.out, "  {t2} = bitcast i32 {t1} to float");
                t2
            }
            _ => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = inttoptr i64 {val} to ptr");
                t
            }
        }
    }

    /// Inlines `gob_vec_len(vp)` matching `gobln-runtime`'s exact `null` guard:
    /// `if vp.is_null() { 0 } else { (*(vp as *const GobVec)).len }` (offset `+8`, 16B-aligned alloc).
    /// `tag_vec_tbaa` attaches `!tbaa !gob_vec_len` strictly on `GobVec` sites (never on `Heap`, etc.).
    fn emit_vec_len_inline(&mut self, vp: &str, tag_vec_tbaa: bool) -> String {
        let is_null = self.tmp();
        let l_null = self.tmp();
        let l_load = self.tmp();
        let l_join = self.tmp();
        let lp = self.tmp();
        let lv = self.tmp();
        let res = self.tmp();
        let (null_l, load_l, join_l) = (&l_null[1..], &l_load[1..], &l_join[1..]);
        let _ = writeln!(self.out, "  {is_null} = icmp eq ptr {vp}, null");
        let _ = writeln!(
            self.out,
            "  br i1 {is_null}, label %{null_l}, label %{load_l}"
        );
        let _ = writeln!(self.out, "{null_l}:");
        let _ = writeln!(self.out, "  br label %{join_l}");
        let _ = writeln!(self.out, "{load_l}:");
        let _ = writeln!(self.out, "  {lp} = getelementptr i8, ptr {vp}, i64 8");
        if tag_vec_tbaa {
            let _ = writeln!(
                self.out,
                "  {lv} = load i64, ptr {lp}, align 8, !tbaa {TBAA_VEC_LEN}"
            );
        } else {
            let _ = writeln!(self.out, "  {lv} = load i64, ptr {lp}, align 8");
        }
        let _ = writeln!(self.out, "  br label %{join_l}");
        let _ = writeln!(self.out, "{join_l}:");
        let _ = writeln!(
            self.out,
            "  {res} = phi i64 [ 0, %{null_l} ], [ {lv}, %{load_l} ]"
        );
        res
    }

    fn store_mem_at(&mut self, base_ptr: &str, offset: u64, ty: IrType, val: &str) {
        self.store_mem_at_tbaa(base_ptr, offset, ty, val, None);
    }

    fn store_mem_at_tbaa(
        &mut self,
        base_ptr: &str,
        offset: u64,
        ty: IrType,
        val: &str,
        tbaa: Option<&str>,
    ) {
        if ty == IrType::Unit {
            return;
        }
        let gep = self.tmp();
        let _ = writeln!(
            self.out,
            "  {gep} = getelementptr i8, ptr {base_ptr}, i64 {offset}"
        );
        let tb = tbaa.map(|t| format!(", !tbaa {t}")).unwrap_or_default();
        if ty == IrType::Bool {
            let z = self.tmp();
            let _ = writeln!(self.out, "  {z} = zext i1 {val} to i32");
            let _ = writeln!(self.out, "  store i32 {z}, ptr {gep}{tb}");
        } else {
            let mt = llvm_mem_ty(ty);
            let _ = writeln!(self.out, "  store {mt} {val}, ptr {gep}{tb}");
        }
    }

    fn load_mem_at(&mut self, base_ptr: &str, offset: u64, ty: IrType) -> String {
        self.load_mem_at_tbaa(base_ptr, offset, ty, None)
    }

    fn load_mem_at_tbaa(
        &mut self,
        base_ptr: &str,
        offset: u64,
        ty: IrType,
        tbaa: Option<&str>,
    ) -> String {
        if ty == IrType::Unit {
            return String::new();
        }
        let gep = self.tmp();
        let _ = writeln!(
            self.out,
            "  {gep} = getelementptr i8, ptr {base_ptr}, i64 {offset}"
        );
        let tb = tbaa.map(|t| format!(", !tbaa {t}")).unwrap_or_default();
        if ty == IrType::Bool {
            let raw = self.tmp();
            let b = self.tmp();
            let _ = writeln!(self.out, "  {raw} = load i32, ptr {gep}{tb}");
            let _ = writeln!(self.out, "  {b} = icmp ne i32 {raw}, 0");
            b
        } else {
            let mt = llvm_mem_ty(ty);
            let v = self.tmp();
            let _ = writeln!(self.out, "  {v} = load {mt}, ptr {gep}{tb}");
            v
        }
    }

    fn load_as_i64(&mut self, ir_fn: &IrFunction, lid: LocalId) -> String {
        let ty = ir_fn.locals[lid.0 as usize];
        let v = self.load_local(ir_fn, lid);
        match ty {
            IrType::I32 => {
                let s = self.tmp();
                let _ = writeln!(self.out, "  {s} = sext i32 {v} to i64");
                s
            }
            IrType::U8 => {
                let s = self.tmp();
                let _ = writeln!(self.out, "  {s} = zext i8 {v} to i64");
                s
            }
            IrType::U16 => {
                let s = self.tmp();
                let _ = writeln!(self.out, "  {s} = zext i16 {v} to i64");
                s
            }
            IrType::U32 => {
                let s = self.tmp();
                let _ = writeln!(self.out, "  {s} = zext i32 {v} to i64");
                s
            }
            _ => v,
        }
    }

    fn emit_alloc_enum(
        &mut self,
        eid: EnumId,
        tag: u32,
        payload_val: Option<(&str, IrType)>,
    ) -> String {
        let el = &self.layouts.enums[eid.0 as usize];
        if el.is_unit_only {
            return format!("{tag}");
        }
        if payload_val.is_none()
            && self.ir.enums[eid.0 as usize].variants[tag as usize]
                .payloads
                .iter()
                .all(|p| p.ty == IrType::Unit)
        {
            return format!("@.gob_enum_sentinel.{}.{tag}", eid.0);
        }
        let sz = el.max_size;
        let p = self.tmp();
        let _ = writeln!(self.out, "  {p} = call ptr @gob_alloc(i64 {sz})");
        let _ = writeln!(self.out, "  store i64 1, ptr {p}");
        let tptr = self.tmp();
        let _ = writeln!(self.out, "  {tptr} = getelementptr i8, ptr {p}, i64 8");
        let _ = writeln!(self.out, "  store i64 {tag}, ptr {tptr}");
        if let Some((pv, pty)) = payload_val {
            let off = self.layouts.enums[eid.0 as usize].variants[tag as usize].payload_offsets[0];
            self.store_mem_at(&p, off, pty, pv);
        }
        p
    }

    fn emit_inst(
        &mut self,
        ir_fn: &IrFunction,
        bb_insts: &[IrInst],
        inst_idx: usize,
        inst: &IrInst,
        stack_promotable: &HashMap<LocalId, u64>,
    ) {
        match inst {
            IrInst::ConstI32 { dst, val } => self.store_local(ir_fn, *dst, &val.to_string()),
            IrInst::ConstI64 { dst, val } => self.store_local(ir_fn, *dst, &val.to_string()),
            IrInst::ConstU8 { dst, val } => self.store_local(ir_fn, *dst, &val.to_string()),
            IrInst::ConstU16 { dst, val } => self.store_local(ir_fn, *dst, &val.to_string()),
            IrInst::ConstU32 { dst, val } => self.store_local(ir_fn, *dst, &val.to_string()),
            IrInst::ConstU64 { dst, val } | IrInst::ConstUsize { dst, val } => {
                self.store_local(ir_fn, *dst, &(*val as i64).to_string())
            }
            IrInst::ConstF32 { dst, val } => {
                let hex = format_llvm_f32(*val);
                self.store_local(ir_fn, *dst, &hex);
            }
            IrInst::ConstF64 { dst, val } => {
                let hex = format_llvm_f64(*val);
                self.store_local(ir_fn, *dst, &hex);
            }
            IrInst::ConstBool { dst, val } => {
                self.store_local(ir_fn, *dst, if *val { "true" } else { "false" });
            }
            IrInst::ConstStr { dst, str_id } => {
                self.store_local(ir_fn, *dst, &format!("@.str.{}", str_id.0));
            }
            IrInst::Copy { dst, src } => {
                let ty = ir_fn.locals[dst.0 as usize];
                if ty != IrType::Unit {
                    let v = self.load_local(ir_fn, *src);
                    self.store_local(ir_fn, *dst, &v);
                }
            }
            IrInst::Bitcast {
                dst,
                src,
                from_ty,
                to_ty,
            } => {
                let v = self.load_local(ir_fn, *src);
                let t = self.tmp();
                match (*from_ty, *to_ty) {
                    (IrType::I32 | IrType::U32, IrType::F32) => {
                        let _ = writeln!(self.out, "  {t} = bitcast i32 {v} to float");
                    }
                    (IrType::F32, IrType::I32 | IrType::U32) => {
                        let _ = writeln!(self.out, "  {t} = bitcast float {v} to i32");
                    }
                    (IrType::I64 | IrType::U64, IrType::F64) => {
                        let _ = writeln!(self.out, "  {t} = bitcast i64 {v} to double");
                    }
                    (IrType::F64, IrType::I64 | IrType::U64) => {
                        let _ = writeln!(self.out, "  {t} = bitcast double {v} to i64");
                    }
                    (IrType::I32 | IrType::U32, IrType::I32 | IrType::U32)
                    | (IrType::I64 | IrType::U64, IrType::I64 | IrType::U64)
                    | (IrType::F32, IrType::F32)
                    | (IrType::F64, IrType::F64) => {
                        self.store_local(ir_fn, *dst, &v);
                        return;
                    }
                    _ => {
                        self.store_local(ir_fn, *dst, &v);
                        return;
                    }
                }
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::Widen {
                dst,
                src,
                from_ty,
                to_ty,
            } => {
                let v = self.load_local(ir_fn, *src);
                let t = self.tmp();
                let ft = llvm_ty(*from_ty);
                let tt = llvm_ty(*to_ty);
                match (*from_ty, *to_ty) {
                    // Signed integer widening (sext)
                    (IrType::I32, IrType::I64) => {
                        let _ = writeln!(self.out, "  {t} = sext i32 {v} to i64");
                    }
                    // Unsigned integer widening (zext), including unsigned -> strictly wider signed & `u* -> usize`
                    (
                        IrType::U8,
                        IrType::U16
                        | IrType::U32
                        | IrType::I32
                        | IrType::U64
                        | IrType::I64
                        | IrType::Usize,
                    )
                    | (
                        IrType::U16,
                        IrType::U32 | IrType::I32 | IrType::U64 | IrType::I64 | IrType::Usize,
                    )
                    | (IrType::U32, IrType::U64 | IrType::I64 | IrType::Usize) => {
                        let _ = writeln!(self.out, "  {t} = zext {ft} {v} to {tt}");
                    }
                    // `usize` is 64-bit on Native LLVM -> `usize -> u64` is a no-op copy.
                    (IrType::Usize, IrType::U64) => {
                        self.store_local(ir_fn, *dst, &v);
                        return;
                    }
                    // Exact integer -> IEEE 754 float
                    (IrType::U8 | IrType::U16, IrType::F32)
                    | (IrType::U8 | IrType::U16 | IrType::U32, IrType::F64) => {
                        let _ = writeln!(self.out, "  {t} = uitofp {ft} {v} to {tt}");
                    }
                    (IrType::I32, IrType::F64) | (IrType::I64, IrType::F64) => {
                        let _ = writeln!(self.out, "  {t} = sitofp {ft} {v} to {tt}");
                    }
                    // Float widening (fpext)
                    (IrType::F32, IrType::F64) => {
                        let _ = writeln!(self.out, "  {t} = fpext float {v} to double");
                    }
                    _ => {
                        self.store_local(ir_fn, *dst, &v);
                        return;
                    }
                }
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::NarrowCast {
                dst,
                src,
                from_ty,
                to_ty,
            } => {
                let v = self.load_local(ir_fn, *src);
                let t = self.tmp();
                match (*from_ty, *to_ty) {
                    (IrType::I64, IrType::I32) | (IrType::U64, IrType::I32) => {
                        let _ = writeln!(self.out, "  {t} = trunc i64 {v} to i32");
                    }
                    (IrType::I64, IrType::U64) | (IrType::U64, IrType::I64) => {
                        self.store_local(ir_fn, *dst, &v);
                        return;
                    }
                    (IrType::F64, IrType::I64) => {
                        let _ = writeln!(self.out, "  {t} = fptosi double {v} to i64");
                    }
                    (IrType::F64, IrType::I32) => {
                        let _ = writeln!(self.out, "  {t} = fptosi double {v} to i32");
                    }
                    (IrType::F64, IrType::F32) => {
                        let _ = writeln!(self.out, "  {t} = fptrunc double {v} to float");
                    }
                    (IrType::F32, IrType::I32) => {
                        let _ = writeln!(self.out, "  {t} = fptosi float {v} to i32");
                    }
                    (IrType::F32, IrType::I64) => {
                        let _ = writeln!(self.out, "  {t} = fptosi float {v} to i64");
                    }
                    _ => {
                        self.store_local(ir_fn, *dst, &v);
                        return;
                    }
                }
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::IntCast {
                dst,
                src,
                from_ty,
                to_ty,
            } => {
                let v = self.load_local(ir_fn, *src);
                let ft = llvm_ty(*from_ty);
                let tt = llvm_ty(*to_ty);
                if ft == tt {
                    self.store_local(ir_fn, *dst, &v);
                    return;
                }
                if *from_ty == IrType::Bool
                    && matches!(to_ty, IrType::I64 | IrType::U64 | IrType::Usize)
                {
                    let ext = self.tmp();
                    let _ = writeln!(self.out, "  {ext} = zext i1 {v} to i64");
                    self.store_local(ir_fn, *dst, &ext);
                    return;
                }
                let from_is_float = matches!(from_ty, IrType::F32 | IrType::F64);
                let to_is_float = matches!(to_ty, IrType::F32 | IrType::F64);
                let from_bits: u32 = match from_ty {
                    IrType::U8 => 8,
                    IrType::U16 => 16,
                    IrType::I32 | IrType::U32 | IrType::F32 => 32,
                    _ => 64,
                };
                let to_bits: u32 = match to_ty {
                    IrType::U8 => 8,
                    IrType::U16 => 16,
                    IrType::I32 | IrType::U32 | IrType::F32 => 32,
                    _ => 64,
                };
                let op_str = if from_is_float && to_is_float {
                    if from_bits < to_bits {
                        "fpext"
                    } else {
                        "fptrunc"
                    }
                } else if from_is_float {
                    if to_ty.is_unsigned_int() {
                        "fptoui"
                    } else {
                        "fptosi"
                    }
                } else if to_is_float {
                    if from_ty.is_unsigned_int() {
                        "uitofp"
                    } else {
                        "sitofp"
                    }
                } else if from_bits < to_bits {
                    if from_ty.is_unsigned_int() {
                        "zext"
                    } else {
                        "sext"
                    }
                } else {
                    "trunc"
                };
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = {op_str} {ft} {v} to {tt}");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SaturatingSub {
                dst,
                operand_ty,
                lhs,
                rhs,
            } => {
                let l = self.load_local(ir_fn, *lhs);
                let r = self.load_local(ir_fn, *rhs);
                let lt = llvm_ty(*operand_ty);
                let intr = if operand_ty.is_unsigned_int() {
                    "usub"
                } else {
                    "ssub"
                };
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call {lt} @llvm.{intr}.sat.{lt}({lt} {l}, {lt} {r})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::BinOp {
                dst,
                op,
                operand_ty,
                lhs,
                rhs,
            } => {
                let l = self.load_local(ir_fn, *lhs);
                let r = self.load_local(ir_fn, *rhs);
                let lt = llvm_ty(*operand_ty);
                let is_float = matches!(operand_ty, IrType::F32 | IrType::F64);
                let is_unsigned = operand_ty.is_unsigned_int();

                // Checked unsigned Add / Sub / Mul: trap via `@llvm.trap()` on overflow or underflow.
                // Exception: isolate-lowest-set-bit subtraction `x - (x & neg)` where `neg` is
                // two's-complement `-x` (`0 - x`, `Neg(x)`, or `~x + 1`) can never underflow on
                // unsigned integers: when `x == 0`, `bit == 0` so `x - bit == 0`; when `x > 0`,
                // `bit` is the lowest set bit of `x`, so `0 < bit <= x`.
                if is_unsigned
                    && *op == IrBinOp::Sub
                    && is_isolate_lowest_set_bit_sub(bb_insts, inst_idx, *operand_ty, *lhs, *rhs)
                {
                    let t = self.tmp();
                    let _ = writeln!(self.out, "  {t} = sub {lt} {l}, {r}");
                    self.store_local(ir_fn, *dst, &t);
                    return;
                }
                if is_unsigned && matches!(op, IrBinOp::Add | IrBinOp::Sub | IrBinOp::Mul) {
                    let intr = match op {
                        IrBinOp::Add => "uadd",
                        IrBinOp::Sub => "usub",
                        IrBinOp::Mul => "umul",
                        _ => unreachable!(),
                    };
                    let pair = self.tmp();
                    let val = self.tmp();
                    let ovf = self.tmp();
                    let trap_lbl = self.tmp();
                    let ok_lbl = self.tmp();
                    let (trap_l, ok_l) = (&trap_lbl[1..], &ok_lbl[1..]);
                    let _ = writeln!(
                        self.out,
                        "  {pair} = call {{ {lt}, i1 }} @llvm.{intr}.with.overflow.{lt}({lt} {l}, {lt} {r})"
                    );
                    let _ = writeln!(self.out, "  {val} = extractvalue {{ {lt}, i1 }} {pair}, 0");
                    let _ = writeln!(self.out, "  {ovf} = extractvalue {{ {lt}, i1 }} {pair}, 1");
                    let _ = writeln!(self.out, "  br i1 {ovf}, label %{trap_l}, label %{ok_l}");
                    let _ = writeln!(self.out, "{trap_l}:");
                    self.out
                        .push_str("  call void @llvm.trap()\n  unreachable\n");
                    let _ = writeln!(self.out, "{ok_l}:");
                    self.store_local(ir_fn, *dst, &val);
                    return;
                }

                // IEEE 754-2019 `minimum` / `maximum` (no fast-math flags: preserves NaN propagation and -0.0 < +0.0).
                if is_float && matches!(op, IrBinOp::FloatMin | IrBinOp::FloatMax) {
                    let intr = match op {
                        IrBinOp::FloatMin => "minimum",
                        IrBinOp::FloatMax => "maximum",
                        _ => unreachable!(),
                    };
                    let t = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {t} = call {lt} @llvm.{intr}.{lt}({lt} {l}, {lt} {r})"
                    );
                    self.store_local(ir_fn, *dst, &t);
                    return;
                }

                let t = self.tmp();
                let instr = match op {
                    IrBinOp::Add => {
                        if is_float {
                            "fadd"
                        } else {
                            "add"
                        }
                    }
                    IrBinOp::Sub => {
                        if is_float {
                            "fsub"
                        } else {
                            "sub"
                        }
                    }
                    IrBinOp::Mul => {
                        if is_float {
                            "fmul"
                        } else {
                            "mul"
                        }
                    }
                    IrBinOp::Div => {
                        if is_float {
                            "fdiv"
                        } else if is_unsigned {
                            "udiv"
                        } else {
                            "sdiv"
                        }
                    }
                    IrBinOp::Udiv => "udiv",
                    IrBinOp::Rem => {
                        if is_float {
                            "frem"
                        } else if is_unsigned {
                            "urem"
                        } else {
                            "srem"
                        }
                    }
                    IrBinOp::Urem => "urem",
                    IrBinOp::BitAnd => "and",
                    IrBinOp::BitXor => "xor",
                    IrBinOp::BitOr => "or",
                    IrBinOp::Shl => "shl",
                    IrBinOp::Shr => {
                        if is_unsigned {
                            "lshr"
                        } else {
                            "ashr"
                        }
                    }
                    IrBinOp::Lshr => "lshr",
                    IrBinOp::Eq => {
                        if is_float {
                            "fcmp oeq"
                        } else {
                            "icmp eq"
                        }
                    }
                    IrBinOp::Ne => {
                        if is_float {
                            "fcmp une"
                        } else {
                            "icmp ne"
                        }
                    }
                    IrBinOp::Lt => {
                        if is_float {
                            "fcmp olt"
                        } else if is_unsigned {
                            "icmp ult"
                        } else {
                            "icmp slt"
                        }
                    }
                    IrBinOp::Ult => "icmp ult",
                    IrBinOp::Le => {
                        if is_float {
                            "fcmp ole"
                        } else if is_unsigned {
                            "icmp ule"
                        } else {
                            "icmp sle"
                        }
                    }
                    IrBinOp::Ule => "icmp ule",
                    IrBinOp::Gt => {
                        if is_float {
                            "fcmp ogt"
                        } else if is_unsigned {
                            "icmp ugt"
                        } else {
                            "icmp sgt"
                        }
                    }
                    IrBinOp::Ugt => "icmp ugt",
                    IrBinOp::Ge => {
                        if is_float {
                            "fcmp oge"
                        } else if is_unsigned {
                            "icmp uge"
                        } else {
                            "icmp sge"
                        }
                    }
                    IrBinOp::Uge => "icmp uge",
                    IrBinOp::FloatMin | IrBinOp::FloatMax => {
                        unreachable!("handled above as LLVM intrinsic call")
                    }
                    // Opt-in reassociative float reduction add (strictly `reassoc` only —
                    // never `contract`, `nnan`, `ninf`, `nsz`, `arcp`, `afn`, or `fast`).
                    IrBinOp::FaddReassoc => "fadd reassoc",
                };
                if matches!(op, IrBinOp::Shl | IrBinOp::Shr | IrBinOp::Lshr) {
                    let mask = match operand_ty {
                        IrType::U8 => 7,
                        IrType::U16 => 15,
                        IrType::I32 | IrType::U32 => 31,
                        _ => 63,
                    };
                    let masked = self.tmp();
                    let _ = writeln!(self.out, "  {masked} = and {lt} {r}, {mask}");
                    let _ = writeln!(self.out, "  {t} = {instr} {lt} {l}, {masked}");
                } else {
                    let _ = writeln!(self.out, "  {t} = {instr} {lt} {l}, {r}");
                }
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::UnOp {
                dst,
                op,
                operand_ty,
                operand,
            } => {
                let v = self.load_local(ir_fn, *operand);
                let t = self.tmp();
                let lt = llvm_ty(*operand_ty);
                match op {
                    IrUnOp::Neg => {
                        if matches!(operand_ty, IrType::F32 | IrType::F64) {
                            let _ = writeln!(self.out, "  {t} = fneg {lt} {v}");
                        } else {
                            let _ = writeln!(self.out, "  {t} = sub {lt} 0, {v}");
                        }
                    }
                    IrUnOp::Not => {
                        let _ = writeln!(self.out, "  {t} = xor i1 {v}, true");
                    }
                    IrUnOp::BitNot => {
                        let _ = writeln!(self.out, "  {t} = xor {lt} {v}, -1");
                    }
                    IrUnOp::FloatAbs
                    | IrUnOp::FloatFloor
                    | IrUnOp::FloatCeil
                    | IrUnOp::FloatRound
                    | IrUnOp::FloatTrunc
                    | IrUnOp::FloatSqrt => {
                        let intr = match (op, operand_ty) {
                            (IrUnOp::FloatAbs, IrType::F32) => "@llvm.fabs.f32",
                            (IrUnOp::FloatAbs, IrType::F64) => "@llvm.fabs.f64",
                            (IrUnOp::FloatFloor, IrType::F32) => "@llvm.floor.f32",
                            (IrUnOp::FloatFloor, IrType::F64) => "@llvm.floor.f64",
                            (IrUnOp::FloatCeil, IrType::F32) => "@llvm.ceil.f32",
                            (IrUnOp::FloatCeil, IrType::F64) => "@llvm.ceil.f64",
                            (IrUnOp::FloatRound, IrType::F32) => "@llvm.round.f32",
                            (IrUnOp::FloatRound, IrType::F64) => "@llvm.round.f64",
                            (IrUnOp::FloatTrunc, IrType::F32) => "@llvm.trunc.f32",
                            (IrUnOp::FloatTrunc, IrType::F64) => "@llvm.trunc.f64",
                            (IrUnOp::FloatSqrt, IrType::F32) => "@llvm.sqrt.f32",
                            (IrUnOp::FloatSqrt, IrType::F64) => "@llvm.sqrt.f64",
                            _ => unreachable!("Float unary op requires f32 or f64"),
                        };
                        let _ = writeln!(self.out, "  {t} = call {lt} {intr}({lt} {v})");
                    }
                }
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::MulModU64 { dst, a, b, modulus } => {
                let av = self.load_local(ir_fn, *a);
                let bv = self.load_local(ir_fn, *b);
                let mv = self.load_local(ir_fn, *modulus);
                let is_zero = self.tmp();
                let trap_lbl = self.label("mulmod_trap");
                let ok_lbl = self.label("mulmod_ok");
                let _ = writeln!(self.out, "  {is_zero} = icmp eq i64 {mv}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_zero}, label %{trap_lbl}, label %{ok_lbl}"
                );
                let _ = writeln!(self.out, "{trap_lbl}:");
                self.out
                    .push_str("  call void @llvm.trap()\n  unreachable\n");
                let _ = writeln!(self.out, "{ok_lbl}:");
                let a128 = self.tmp();
                let b128 = self.tmp();
                let m128 = self.tmp();
                let prod = self.tmp();
                let rem = self.tmp();
                let res = self.tmp();
                let _ = writeln!(self.out, "  {a128} = zext i64 {av} to i128");
                let _ = writeln!(self.out, "  {b128} = zext i64 {bv} to i128");
                let _ = writeln!(self.out, "  {m128} = zext i64 {mv} to i128");
                let _ = writeln!(self.out, "  {prod} = mul i128 {a128}, {b128}");
                let _ = writeln!(self.out, "  {rem} = urem i128 {prod}, {m128}");
                let _ = writeln!(self.out, "  {res} = trunc i128 {rem} to i64");
                self.store_local(ir_fn, *dst, &res);
            }
            IrInst::BitUnary {
                dst,
                op,
                operand_ty,
                src,
            } => {
                let v = self.load_local(ir_fn, *src);
                let is_32 = matches!(operand_ty, IrType::U32 | IrType::I32);
                let lt = if is_32 { "i32" } else { "i64" };
                let raw = self.tmp();
                match op {
                    IrBitUnaryOp::Popcount => {
                        let _ =
                            writeln!(self.out, "  {raw} = call {lt} @llvm.ctpop.{lt}({lt} {v})");
                    }
                    IrBitUnaryOp::LeadingZeros => {
                        let _ = writeln!(
                            self.out,
                            "  {raw} = call {lt} @llvm.ctlz.{lt}({lt} {v}, i1 false)"
                        );
                    }
                    IrBitUnaryOp::TrailingZeros => {
                        let _ = writeln!(
                            self.out,
                            "  {raw} = call {lt} @llvm.cttz.{lt}({lt} {v}, i1 false)"
                        );
                    }
                }
                if is_32 {
                    self.store_local(ir_fn, *dst, &raw);
                } else {
                    let tr = self.tmp();
                    let _ = writeln!(self.out, "  {tr} = trunc i64 {raw} to i32");
                    self.store_local(ir_fn, *dst, &tr);
                }
            }
            IrInst::MathF64Unary { dst, op, src } => {
                let v = self.load_local(ir_fn, *src);
                let t = self.tmp();
                let callee = match op {
                    IrMathF64UnaryOp::Sqrt => "@llvm.sqrt.f64",
                    IrMathF64UnaryOp::Cbrt => "@gob_math_cbrt",
                    IrMathF64UnaryOp::Floor => "@llvm.floor.f64",
                    IrMathF64UnaryOp::Ceil => "@llvm.ceil.f64",
                    IrMathF64UnaryOp::Round => "@llvm.round.f64",
                    IrMathF64UnaryOp::Abs => "@llvm.fabs.f64",
                    IrMathF64UnaryOp::Ln => "@gob_math_ln",
                    IrMathF64UnaryOp::Log2 => "@gob_math_log2",
                    IrMathF64UnaryOp::Log10 => "@gob_math_log10",
                    IrMathF64UnaryOp::Exp => "@gob_math_exp",
                    IrMathF64UnaryOp::Sin => "@gob_math_sin",
                    IrMathF64UnaryOp::Cos => "@gob_math_cos",
                    IrMathF64UnaryOp::Tan => "@gob_math_tan",
                };
                let _ = writeln!(self.out, "  {t} = call double {callee}(double {v})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::MathF64Binary { dst, op, lhs, rhs } => {
                let l = self.load_local(ir_fn, *lhs);
                let r = self.load_local(ir_fn, *rhs);
                let t = self.tmp();
                let callee = match op {
                    IrMathF64BinaryOp::Hypot => "@gob_math_hypot",
                    IrMathF64BinaryOp::Atan2 => "@gob_math_atan2",
                };
                let _ = writeln!(
                    self.out,
                    "  {t} = call double {callee}(double {l}, double {r})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::StructNew {
                dst,
                struct_id,
                fields,
            } => {
                let nl = self.layouts.structs[struct_id.0 as usize].clone();
                let sl = self.ir.structs[struct_id.0 as usize].clone();
                let (ptr_sym, rc_init) = if stack_promotable.contains_key(dst) {
                    (format!("%obj_stk_{}", dst.0), -1i64)
                } else {
                    let p = self.tmp();
                    // `StructNew` immediately writes `rc`, header size/drop_fn, and every non-`Unit` field.
                    let _ = writeln!(
                        self.out,
                        "  {p} = call noalias ptr @gob_alloc_uninit(i64 {})",
                        nl.total_size
                    );
                    (p, 1i64)
                };
                let _ = writeln!(self.out, "  store i64 {rc_init}, ptr {ptr_sym}");
                let sz_p = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {sz_p} = getelementptr i8, ptr {ptr_sym}, i64 8"
                );
                if sl.is_closure_env {
                    let drop_sym = self
                        .env_drop_names
                        .get(struct_id)
                        .map(String::as_str)
                        .unwrap_or("null");
                    let _ = writeln!(self.out, "  store ptr {drop_sym}, ptr {sz_p}");
                } else {
                    let _ = writeln!(self.out, "  store i64 {}, ptr {sz_p}", nl.total_size);
                }
                let mut fi = 0usize;
                for (idx, f) in sl.fields.iter().enumerate() {
                    if f.ty == IrType::Unit {
                        continue;
                    }
                    let fv = self.load_local(ir_fn, fields[fi]);
                    fi += 1;
                    self.store_mem_at(&ptr_sym, nl.field_offsets[idx], f.ty, &fv);
                }
                self.store_local(ir_fn, *dst, &ptr_sym);
            }
            IrInst::StructGet {
                dst,
                base,
                struct_id,
                field_idx,
            } => {
                let fty = self.ir.structs[struct_id.0 as usize].fields[*field_idx].ty;
                if fty == IrType::Unit {
                    return;
                }
                let off = self.layouts.structs[struct_id.0 as usize].field_offsets[*field_idx];
                let bp = self.load_local(ir_fn, *base);
                let v = self.load_mem_at(&bp, off, fty);
                self.store_local(ir_fn, *dst, &v);
            }
            IrInst::StructSetInPlace {
                base,
                struct_id,
                field_idx,
                value,
            } => {
                let fty = self.ir.structs[struct_id.0 as usize].fields[*field_idx].ty;
                if fty == IrType::Unit {
                    return;
                }
                let off = self.layouts.structs[struct_id.0 as usize].field_offsets[*field_idx];
                let bp = self.load_local(ir_fn, *base);
                let v = self.load_local(ir_fn, *value);
                self.store_mem_at(&bp, off, fty, &v);
            }
            IrInst::EnumNew {
                dst,
                enum_id,
                tag,
                payloads,
            } => {
                let nel = self.layouts.enums[enum_id.0 as usize].clone();
                if nel.is_unit_only {
                    self.store_local(ir_fn, *dst, &tag.to_string());
                    return;
                }
                let el = self.ir.enums[enum_id.0 as usize].clone();
                let vl = &el.variants[*tag as usize];
                if vl.payloads.iter().all(|p| p.ty == IrType::Unit) {
                    self.store_local(
                        ir_fn,
                        *dst,
                        &format!("@.gob_enum_sentinel.{}.{tag}", enum_id.0),
                    );
                    return;
                }
                let nvl = &nel.variants[*tag as usize];
                let (ptr_sym, rc_init) = if stack_promotable.contains_key(dst) {
                    (format!("%obj_stk_{}", dst.0), -1i64)
                } else {
                    let p = self.tmp();
                    // `EnumNew` immediately writes `rc`, `tag`, and every non-`Unit` payload field.
                    let _ = writeln!(
                        self.out,
                        "  {p} = call noalias ptr @gob_alloc_uninit(i64 {})",
                        nvl.total_size
                    );
                    (p, 1i64)
                };
                let _ = writeln!(self.out, "  store i64 {rc_init}, ptr {ptr_sym}");
                let tp = self.tmp();
                let _ = writeln!(self.out, "  {tp} = getelementptr i8, ptr {ptr_sym}, i64 8");
                let _ = writeln!(self.out, "  store i64 {tag}, ptr {tp}");
                let mut pi = 0usize;
                for (idx, pf) in vl.payloads.iter().enumerate() {
                    if pf.ty == IrType::Unit {
                        continue;
                    }
                    let pv = self.load_local(ir_fn, payloads[pi]);
                    pi += 1;
                    self.store_mem_at(&ptr_sym, nvl.payload_offsets[idx], pf.ty, &pv);
                }
                self.store_local(ir_fn, *dst, &ptr_sym);
            }
            IrInst::EnumTag { dst, enum_id, base } => {
                if self.layouts.enums[enum_id.0 as usize].is_unit_only {
                    let v = self.load_local(ir_fn, *base);
                    self.store_local(ir_fn, *dst, &v);
                } else {
                    let bp = self.load_local(ir_fn, *base);
                    let tp = self.tmp();
                    let raw = self.tmp();
                    let tr = self.tmp();
                    let _ = writeln!(self.out, "  {tp} = getelementptr i8, ptr {bp}, i64 8");
                    let _ = writeln!(self.out, "  {raw} = load i64, ptr {tp}");
                    let _ = writeln!(self.out, "  {tr} = trunc i64 {raw} to i32");
                    self.store_local(ir_fn, *dst, &tr);
                }
            }
            IrInst::EnumPayloadGet {
                dst,
                base,
                enum_id,
                tag,
                field_idx,
            } => {
                let pty = self.ir.enums[enum_id.0 as usize].variants[*tag as usize].payloads
                    [*field_idx]
                    .ty;
                if pty == IrType::Unit {
                    return;
                }
                let off = self.layouts.enums[enum_id.0 as usize].variants[*tag as usize]
                    .payload_offsets[*field_idx];
                let bp = self.load_local(ir_fn, *base);
                let v = self.load_mem_at(&bp, off, pty);
                self.store_local(ir_fn, *dst, &v);
            }

            // ===== Inline Fixed-Size Array[T, N] (Option B1: Stack `rc=-1`, Heap RC `rc=1` on escape) =====
            IrInst::InlineArrayNew {
                dst,
                layout_id,
                elems,
                heap,
            } => {
                let al = self.ir.inline_arrays[layout_id.0 as usize].clone();
                let esz = native_container_elem_size(al.elem_ty);
                let total = 16 + (al.len as u64 * esz).max(16);
                let (ptr_sym, rc_init) = if *heap {
                    let p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {p} = call noalias ptr @gob_alloc_uninit(i64 {total})"
                    );
                    (p, 1i64)
                } else {
                    (format!("%arr_stk_{}", dst.0), -1i64)
                };
                let _ = writeln!(self.out, "  store i64 {rc_init}, ptr {ptr_sym}");
                let sz_p = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {sz_p} = getelementptr i8, ptr {ptr_sym}, i64 8"
                );
                let _ = writeln!(self.out, "  store i64 {total}, ptr {sz_p}");
                for (i, &elid) in elems.iter().enumerate() {
                    let v = self.load_local(ir_fn, elid);
                    self.store_mem_at(&ptr_sym, 16 + (i as u64) * esz, al.elem_ty, &v);
                }
                self.store_local(ir_fn, *dst, &ptr_sym);
            }
            IrInst::InlineArrayGetConst {
                dst,
                base,
                layout_id,
                idx,
            } => {
                let al = self.ir.inline_arrays[layout_id.0 as usize].clone();
                let esz = native_container_elem_size(al.elem_ty);
                let bp = self.load_local(ir_fn, *base);
                let v = self.load_mem_at(&bp, 16 + (*idx as u64) * esz, al.elem_ty);
                self.store_local(ir_fn, *dst, &v);
            }
            IrInst::InlineArrayGetDyn {
                dst,
                base,
                layout_id,
                index,
                ..
            } => {
                let al = self.ir.inline_arrays[layout_id.0 as usize].clone();
                let esz = native_container_elem_size(al.elem_ty);
                let bp = self.load_local(ir_fn, *base);
                let idx64 = self.load_as_i64(ir_fn, *index);
                let oob = self.tmp();
                let trap_bb = self.tmp().trim_start_matches('%').to_string();
                let ok_bb = self.tmp().trim_start_matches('%').to_string();
                let _ = writeln!(self.out, "  {oob} = icmp uge i64 {idx64}, {}", al.len);
                let _ = writeln!(self.out, "  br i1 {oob}, label %{trap_bb}, label %{ok_bb}");
                let _ = writeln!(self.out, "{trap_bb}:");
                let _ = writeln!(self.out, "  call void @llvm.trap()");
                let _ = writeln!(self.out, "  unreachable");
                let _ = writeln!(self.out, "{ok_bb}:");
                let off = self.tmp();
                let gep = self.tmp();
                let _ = writeln!(self.out, "  {off} = mul i64 {idx64}, {esz}");
                let _ = writeln!(self.out, "  {gep} = getelementptr i8, ptr {bp}, i64 {off}");
                let v = self.load_mem_at(&gep, 16, al.elem_ty);
                self.store_local(ir_fn, *dst, &v);
            }
            IrInst::InlineArraySet {
                dst,
                base,
                layout_id,
                index,
                value,
                heap,
                ..
            } => {
                let al = self.ir.inline_arrays[layout_id.0 as usize].clone();
                let esz = native_container_elem_size(al.elem_ty);
                let data_bytes = al.len as u64 * esz;
                let total = 16 + data_bytes.max(16);
                let bp = self.load_local(ir_fn, *base);
                let idx64 = self.load_as_i64(ir_fn, *index);
                let oob = self.tmp();
                let trap_bb = self.tmp().trim_start_matches('%').to_string();
                let ok_bb = self.tmp().trim_start_matches('%').to_string();
                let _ = writeln!(self.out, "  {oob} = icmp uge i64 {idx64}, {}", al.len);
                let _ = writeln!(self.out, "  br i1 {oob}, label %{trap_bb}, label %{ok_bb}");
                let _ = writeln!(self.out, "{trap_bb}:");
                let _ = writeln!(self.out, "  call void @llvm.trap()");
                let _ = writeln!(self.out, "  unreachable");
                let _ = writeln!(self.out, "{ok_bb}:");
                let (dst_p, rc_init) = if *heap {
                    let p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {p} = call noalias ptr @gob_alloc_uninit(i64 {total})"
                    );
                    (p, 1i64)
                } else {
                    (format!("%arr_stk_{}", dst.0), -1i64)
                };
                let _ = writeln!(self.out, "  store i64 {rc_init}, ptr {dst_p}");
                let sz_p = self.tmp();
                let _ = writeln!(self.out, "  {sz_p} = getelementptr i8, ptr {dst_p}, i64 8");
                let _ = writeln!(self.out, "  store i64 {total}, ptr {sz_p}");
                if data_bytes > 0 {
                    let dst_data = self.tmp();
                    let src_data = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {dst_data} = getelementptr i8, ptr {dst_p}, i64 16"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {src_data} = getelementptr i8, ptr {bp}, i64 16"
                    );
                    let _ = writeln!(
                        self.out,
                        "  call void @llvm.memcpy.p0.p0.i64(ptr {dst_data}, ptr {src_data}, i64 {data_bytes}, i1 false)"
                    );
                }
                if gobln_ir::inline_array_elem_needs_drop(*layout_id, &self.ir.inline_arrays) {
                    self.emit_llvm_inline_array_rc_inc_elems(&dst_p, *layout_id, Some(&idx64));
                }
                let val = self.load_local(ir_fn, *value);
                let off = self.tmp();
                let gep = self.tmp();
                let _ = writeln!(self.out, "  {off} = mul i64 {idx64}, {esz}");
                let _ = writeln!(
                    self.out,
                    "  {gep} = getelementptr i8, ptr {dst_p}, i64 {off}"
                );
                self.store_mem_at(&gep, 16, al.elem_ty, &val);
                self.store_local(ir_fn, *dst, &dst_p);
            }
            IrInst::InlineArrayDropElems { arr, layout_id } => {
                let ap = self.load_local(ir_fn, *arr);
                self.emit_llvm_inline_array_drop_elems(&ap, *layout_id);
            }
            IrInst::InlineArrayFromVec {
                dst,
                vec,
                layout_id,
                opt_enum_id,
            } => {
                let al = self.ir.inline_arrays[layout_id.0 as usize].clone();
                let esz = native_container_elem_size(al.elem_ty);
                let vp = self.load_local(ir_fn, *vec);
                let len = self.emit_vec_len_inline(&vp, true);
                let eq = self.tmp();
                let _ = writeln!(self.out, "  {eq} = icmp eq i64 {len}, {}", al.len);
                let ok_lbl = self.tmp();
                let no_lbl = self.tmp();
                let done_lbl = self.tmp();
                let ok_l = &ok_lbl[1..];
                let no_l = &no_lbl[1..];
                let done_l = &done_lbl[1..];
                let _ = writeln!(self.out, "  br i1 {eq}, label %{ok_l}, label %{no_l}");
                let _ = writeln!(self.out, "{ok_l}:");
                if let Some(pod_sid) = gobln_ir::is_inline_pod_struct(&self.ir.structs, al.elem_ty)
                {
                    let pod = gobln_ir::pod_vec_elem_layout(
                        &self.ir.structs,
                        pod_sid,
                        gobln_ir::PodTarget::Native64,
                    )
                    .expect("pod layout");
                    let nl = self.layouts.structs[pod_sid.0 as usize].clone();
                    let sl = self.ir.structs[pod_sid.0 as usize].clone();
                    let bytes = 16 + (al.len as u64 * esz).max(16);
                    let arr_buf = self.tmp();
                    let sz_p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {arr_buf} = call noalias ptr @gob_alloc_uninit(i64 {bytes})"
                    );
                    let _ = writeln!(self.out, "  store i64 1, ptr {arr_buf}");
                    let _ = writeln!(
                        self.out,
                        "  {sz_p} = getelementptr i8, ptr {arr_buf}, i64 8"
                    );
                    let _ = writeln!(self.out, "  store i64 {bytes}, ptr {sz_p}");
                    for i in 0..al.len {
                        let p = self.tmp();
                        let psz_p = self.tmp();
                        let payload_p = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {p} = call noalias ptr @gob_alloc_uninit(i64 {})",
                            nl.total_size
                        );
                        let _ = writeln!(self.out, "  store i64 1, ptr {p}");
                        let _ = writeln!(self.out, "  {psz_p} = getelementptr i8, ptr {p}, i64 8");
                        let _ = writeln!(self.out, "  store i64 {}, ptr {psz_p}", nl.total_size);
                        let _ = writeln!(
                            self.out,
                            "  {payload_p} = getelementptr i8, ptr {p}, i64 16"
                        );
                        let _ = writeln!(
                            self.out,
                            "  call void @gob_vec_get_bytes(ptr {vp}, i64 {i}, ptr {payload_p})"
                        );
                        let _ = (pod.stride, sl.fields.len());
                        self.store_mem_at(&arr_buf, 16 + (i as u64) * esz, al.elem_ty, &p);
                    }
                    let some_v = self.emit_alloc_enum(
                        *opt_enum_id,
                        OPTION_TAG_SOME,
                        Some((&arr_buf, IrType::RawPtr)),
                    );
                    self.store_local(ir_fn, *dst, &some_v);
                    let _ = writeln!(self.out, "  br label %{done_l}");
                    let _ = writeln!(self.out, "{no_l}:");
                    let none_v = self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_NONE, None);
                    self.store_local(ir_fn, *dst, &none_v);
                    let _ = writeln!(self.out, "  br label %{done_l}");
                    let _ = writeln!(self.out, "{done_l}:");
                } else {
                    let bytes = 16 + (al.len as u64 * esz).max(16);
                    let arr_buf = self.tmp();
                    let sz_p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {arr_buf} = call noalias ptr @gob_alloc_uninit(i64 {bytes})"
                    );
                    let _ = writeln!(self.out, "  store i64 1, ptr {arr_buf}");
                    let _ = writeln!(
                        self.out,
                        "  {sz_p} = getelementptr i8, ptr {arr_buf}, i64 8"
                    );
                    let _ = writeln!(self.out, "  store i64 {bytes}, ptr {sz_p}");
                    for i in 0..al.len {
                        let raw = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {raw} = call i64 @gob_vec_get_raw(ptr {vp}, i64 {i})"
                        );
                        let ev = self.unpack_from_i64(&raw, al.elem_ty);
                        if is_rc_or_inline_array(al.elem_ty) && al.elem_ty != IrType::FnPtr {
                            let _ = writeln!(self.out, "  call void @gob_rc_inc(ptr {ev})");
                        }
                        self.store_mem_at(&arr_buf, 16 + (i as u64) * esz, al.elem_ty, &ev);
                    }
                    let some_v = self.emit_alloc_enum(
                        *opt_enum_id,
                        OPTION_TAG_SOME,
                        Some((&arr_buf, IrType::RawPtr)),
                    );
                    self.store_local(ir_fn, *dst, &some_v);
                    let _ = writeln!(self.out, "  br label %{done_l}");
                    let _ = writeln!(self.out, "{no_l}:");
                    let none_v = self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_NONE, None);
                    self.store_local(ir_fn, *dst, &none_v);
                    let _ = writeln!(self.out, "  br label %{done_l}");
                    let _ = writeln!(self.out, "{done_l}:");
                }
            }

            // ===== Strings =====
            IrInst::StringLen { dst, s } => {
                let sp = self.load_local(ir_fn, *s);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call i64 @gob_str_len(ptr {sp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::StringConcat { dst, a, b } => {
                let ap = self.load_local(ir_fn, *a);
                let bp = self.load_local(ir_fn, *b);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_str_concat(ptr {ap}, ptr {bp})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::StringEq { dst, a, b } => {
                let ap = self.load_local(ir_fn, *a);
                let bp = self.load_local(ir_fn, *b);
                let r = self.tmp();
                let c = self.tmp();
                let _ = writeln!(self.out, "  {r} = call i32 @gob_str_eq(ptr {ap}, ptr {bp})");
                let _ = writeln!(self.out, "  {c} = icmp ne i32 {r}, 0");
                self.store_local(ir_fn, *dst, &c);
            }
            IrInst::StringCmp { dst, a, b } => {
                let ap = self.load_local(ir_fn, *a);
                let bp = self.load_local(ir_fn, *b);
                let r = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {r} = call i64 @gob_str_cmp(ptr {ap}, ptr {bp})"
                );
                self.store_local(ir_fn, *dst, &r);
            }
            IrInst::StringWithCapacity { dst, cap } => {
                let c = self.load_as_i64(ir_fn, *cap);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_str_with_cap(i64 {c})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::StringAppend { dst, base, suffix } => {
                let bp = self.load_local(ir_fn, *base);
                let sp = self.load_local(ir_fn, *suffix);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_str_append(ptr {bp}, ptr {sp})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::StringPushChar { dst, base, ch } => {
                let bp = self.load_local(ir_fn, *base);
                let cv = self.load_local(ir_fn, *ch);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_str_push_char(ptr {bp}, i32 {cv})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::StringFromUtf8Bytes { dst, vec } => {
                let vp = self.load_local(ir_fn, *vec);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_str_from_u8_vec_unchecked(ptr {vp})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::U8VecFromString { dst, s } => {
                let sp = self.load_local(ir_fn, *s);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_u8_vec_from_str(ptr {sp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::StringJoin { dst, vec, sep } => {
                let vp = self.load_local(ir_fn, *vec);
                let sp = self.load_local(ir_fn, *sep);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_str_join(ptr {vp}, ptr {sp})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::StringLines { dst, s } => {
                let sp = self.load_local(ir_fn, *s);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_str_lines(ptr {sp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::StringByteAt { dst, s, index } => {
                let sp = self.load_local(ir_fn, *s);
                let iv = self.load_as_i64(ir_fn, *index);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call i8 @gob_str_byte_at(ptr {sp}, i64 {iv})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::StringDecodeChar { dst, s, pos } => {
                let sp = self.load_local(ir_fn, *s);
                let pv = self.load_as_i64(ir_fn, *pos);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call i64 @gob_str_decode_char(ptr {sp}, i64 {pv})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::StringParseFloat {
                dst_err,
                dst_val,
                s,
                is_f32,
            } => {
                let sp = self.load_local(ir_fn, *s);
                let out_slot = self.tmp();
                let err_v = self.tmp();
                let val_v = self.tmp();
                if *is_f32 {
                    let _ = writeln!(self.out, "  {out_slot} = alloca float, align 4");
                    let _ = writeln!(self.out, "  store float 0.0, ptr {out_slot}");
                    let _ = writeln!(
                        self.out,
                        "  {err_v} = call i32 @gob_str_parse_f32(ptr {sp}, ptr {out_slot})"
                    );
                    let _ = writeln!(self.out, "  {val_v} = load float, ptr {out_slot}");
                } else {
                    let _ = writeln!(self.out, "  {out_slot} = alloca double, align 8");
                    let _ = writeln!(self.out, "  store double 0.0, ptr {out_slot}");
                    let _ = writeln!(
                        self.out,
                        "  {err_v} = call i32 @gob_str_parse_f64(ptr {sp}, ptr {out_slot})"
                    );
                    let _ = writeln!(self.out, "  {val_v} = load double, ptr {out_slot}");
                }
                self.store_local(ir_fn, *dst_err, &err_v);
                self.store_local(ir_fn, *dst_val, &val_v);
            }

            // ===== Show / Hash / FromStr / Assert =====
            IrInst::ShowPrim {
                dst,
                val,
                val_ty,
                is_char,
            } => {
                let res = match *val_ty {
                    IrType::Unit => "@.str.unit".to_string(),
                    IrType::Bool => {
                        let b = self.load_local(ir_fn, *val);
                        let s = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {s} = select i1 {b}, ptr @.str.true, ptr @.str.false"
                        );
                        s
                    }
                    IrType::I32 if *is_char => {
                        let c = self.load_local(ir_fn, *val);
                        let t = self.tmp();
                        let _ = writeln!(self.out, "  {t} = call ptr @gob_str_from_char(i32 {c})");
                        t
                    }
                    IrType::I32 => {
                        let v = self.load_local(ir_fn, *val);
                        let e = self.tmp();
                        let t = self.tmp();
                        let _ = writeln!(self.out, "  {e} = sext i32 {v} to i64");
                        let _ = writeln!(
                            self.out,
                            "  {t} = call ptr @gob_str_from_i64(i64 {e}, i32 0)"
                        );
                        t
                    }
                    IrType::I64 => {
                        let v = self.load_local(ir_fn, *val);
                        let t = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {t} = call ptr @gob_str_from_i64(i64 {v}, i32 0)"
                        );
                        t
                    }
                    IrType::U8 | IrType::U16 | IrType::U32 => {
                        let v = self.load_local(ir_fn, *val);
                        let lt = llvm_ty(*val_ty);
                        let e = self.tmp();
                        let t = self.tmp();
                        let _ = writeln!(self.out, "  {e} = zext {lt} {v} to i64");
                        let _ = writeln!(
                            self.out,
                            "  {t} = call ptr @gob_str_from_i64(i64 {e}, i32 1)"
                        );
                        t
                    }
                    IrType::U64 | IrType::Usize => {
                        let v = self.load_local(ir_fn, *val);
                        let t = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {t} = call ptr @gob_str_from_i64(i64 {v}, i32 1)"
                        );
                        t
                    }
                    IrType::F32 => {
                        let v = self.load_local(ir_fn, *val);
                        let d = self.tmp();
                        let t = self.tmp();
                        let _ = writeln!(self.out, "  {d} = fpext float {v} to double");
                        let _ =
                            writeln!(self.out, "  {t} = call ptr @gob_str_from_f64(double {d})");
                        t
                    }
                    IrType::F64 => {
                        let v = self.load_local(ir_fn, *val);
                        let t = self.tmp();
                        let _ =
                            writeln!(self.out, "  {t} = call ptr @gob_str_from_f64(double {v})");
                        t
                    }
                    _ => "@.str.unit".to_string(),
                };
                self.store_local(ir_fn, *dst, &res);
            }
            IrInst::FloatFormatFixed {
                dst,
                val,
                val_ty,
                digits,
            } => {
                let v = self.load_local(ir_fn, *val);
                let fv = if *val_ty == IrType::F32 {
                    let d = self.tmp();
                    let _ = writeln!(self.out, "  {d} = fpext float {v} to double");
                    d
                } else {
                    v
                };
                let dig = self.load_local(ir_fn, *digits);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_str_format_fixed_f64(double {fv}, i64 {dig})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::HashPrim { dst, val, val_ty } => {
                let t = self.tmp();
                if *val_ty == IrType::StringPtr {
                    let sp = self.load_local(ir_fn, *val);
                    let _ = writeln!(self.out, "  {t} = call i64 @gob_hash_bytes(ptr {sp})");
                } else {
                    let v = self.load_local(ir_fn, *val);
                    let p = self.pack_to_i64(&v, *val_ty);
                    let _ = writeln!(self.out, "  {t} = call i64 @gob_hash_i64(i64 {p})");
                }
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::HashCombine { dst, h1, h2 } => {
                let a = self.load_local(ir_fn, *h1);
                let b = self.load_local(ir_fn, *h2);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call i64 @gob_hash_combine(i64 {a}, i64 {b})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::FromStrPrim {
                dst,
                s,
                target_ty,
                opt_enum_id,
            } => {
                let sp = self.load_local(ir_fn, *s);
                let out_slot = self.tmp();
                let _ = writeln!(self.out, "  {out_slot} = alloca i64, align 8");
                let is_u = i32::from(target_ty.is_unsigned_int());
                let ok = self.tmp();
                if *target_ty == IrType::Bool {
                    let eq_t = self.tmp();
                    let eq_f = self.tmp();
                    let is_t = self.tmp();
                    let is_f = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {eq_t} = call i32 @gob_str_eq(ptr {sp}, ptr @.str.true)"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {eq_f} = call i32 @gob_str_eq(ptr {sp}, ptr @.str.false)"
                    );
                    let _ = writeln!(self.out, "  {is_t} = icmp ne i32 {eq_t}, 0");
                    let _ = writeln!(self.out, "  {is_f} = icmp ne i32 {eq_f}, 0");
                    let bval = self.tmp();
                    let _ = writeln!(self.out, "  {bval} = select i1 {is_t}, i64 1, i64 0");
                    let _ = writeln!(self.out, "  store i64 {bval}, ptr {out_slot}");
                    let any = self.tmp();
                    let _ = writeln!(self.out, "  {any} = or i1 {is_t}, {is_f}");
                    let _ = writeln!(self.out, "  {ok} = zext i1 {any} to i32");
                } else {
                    let _ = writeln!(
                        self.out,
                        "  {ok} = call i32 @gob_str_try_parse_i64(ptr {sp}, i32 {is_u}, ptr {out_slot})"
                    );
                }
                let cond_raw = self.tmp();
                let _ = writeln!(self.out, "  {cond_raw} = icmp ne i32 {ok}, 0");
                let cond = if matches!(target_ty, IrType::U8 | IrType::U16 | IrType::U32) {
                    let max_u: u64 = match target_ty {
                        IrType::U8 => u64::from(u8::MAX),
                        IrType::U16 => u64::from(u16::MAX),
                        IrType::U32 => u64::from(u32::MAX),
                        _ => unreachable!(),
                    };
                    let vchk = self.tmp();
                    let inr = self.tmp();
                    let both = self.tmp();
                    let _ = writeln!(self.out, "  {vchk} = load i64, ptr {out_slot}");
                    let _ = writeln!(self.out, "  {inr} = icmp ule i64 {vchk}, {max_u}");
                    let _ = writeln!(self.out, "  {both} = and i1 {cond_raw}, {inr}");
                    both
                } else {
                    cond_raw
                };
                let ok_lbl = self.tmp();
                let no_lbl = self.tmp();
                let done_lbl = self.tmp();
                let (ok_l, no_l, done_l) = (&ok_lbl[1..], &no_lbl[1..], &done_lbl[1..]);
                let _ = writeln!(self.out, "  br i1 {cond}, label %{ok_l}, label %{no_l}");
                let _ = writeln!(self.out, "{ok_l}:");
                let raw = self.tmp();
                let _ = writeln!(self.out, "  {raw} = load i64, ptr {out_slot}");
                let unpacked = self.unpack_from_i64(&raw, *target_ty);
                let some_v = self.emit_alloc_enum(
                    *opt_enum_id,
                    OPTION_TAG_SOME,
                    Some((&unpacked, *target_ty)),
                );
                self.store_local(ir_fn, *dst, &some_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{no_l}:");
                let none_v = self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_NONE, None);
                self.store_local(ir_fn, *dst, &none_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{done_l}:");
            }
            IrInst::Assert { cond, msg } => {
                let c = self.load_local(ir_fn, *cond);
                let ok_lbl = self.tmp();
                let fail_lbl = self.tmp();
                let (ok_l, fail_l) = (&ok_lbl[1..], &fail_lbl[1..]);
                let _ = writeln!(self.out, "  br i1 {c}, label %{ok_l}, label %{fail_l}");
                let _ = writeln!(self.out, "{fail_l}:");
                if let Some(m) = msg {
                    let sp = self.load_local(ir_fn, *m);
                    let rc_v = self.tmp();
                    let is_static = self.tmp();
                    let len_p = self.tmp();
                    let len_v = self.tmp();
                    let stat_lbl = self.tmp();
                    let dyn_lbl = self.tmp();
                    let (stat_l, dyn_l) = (&stat_lbl[1..], &dyn_lbl[1..]);
                    let _ = writeln!(self.out, "  {rc_v} = load i64, ptr {sp}");
                    let _ = writeln!(self.out, "  {is_static} = icmp slt i64 {rc_v}, 0");
                    let _ = writeln!(self.out, "  {len_p} = getelementptr i8, ptr {sp}, i64 8");
                    let _ = writeln!(self.out, "  {len_v} = load i64, ptr {len_p}");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {is_static}, label %{stat_l}, label %{dyn_l}"
                    );
                    let _ = writeln!(self.out, "{stat_l}:");
                    let stat_dp = self.tmp();
                    let _ = writeln!(self.out, "  {stat_dp} = getelementptr i8, ptr {sp}, i64 16");
                    let _ = writeln!(
                        self.out,
                        "  call void @gob_assert_fail_msg(ptr {stat_dp}, i64 {len_v})"
                    );
                    self.out.push_str("  unreachable\n");
                    let _ = writeln!(self.out, "{dyn_l}:");
                    let dyn_slot = self.tmp();
                    let dyn_dp = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {dyn_slot} = getelementptr i8, ptr {sp}, i64 24"
                    );
                    let _ = writeln!(self.out, "  {dyn_dp} = load ptr, ptr {dyn_slot}");
                    let _ = writeln!(
                        self.out,
                        "  call void @gob_assert_fail_msg(ptr {dyn_dp}, i64 {len_v})"
                    );
                    self.out.push_str("  unreachable\n");
                } else {
                    self.out
                        .push_str("  call void @gob_assert_fail()\n  unreachable\n");
                }
                let _ = writeln!(self.out, "{ok_l}:");
            }

            // ===== Trait Dictionaries =====
            IrInst::DictNew { dst, dict_id } => {
                self.store_local(ir_fn, *dst, &format!("@.dict.{}", dict_id.0));
            }
            IrInst::DictCall {
                dst,
                dict,
                method_idx,
                args,
                arg_tys,
                ret_ty,
            } => {
                let dp = self.load_local(ir_fn, *dict);
                let fp_slot = self.tmp();
                let fn_ptr = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {fp_slot} = getelementptr ptr, ptr {dp}, i64 {method_idx}"
                );
                let _ = writeln!(self.out, "  {fn_ptr} = load ptr, ptr {fp_slot}");
                let mut packed = Vec::new();
                for (&a, &aty) in args.iter().zip(arg_tys.iter()) {
                    if aty == IrType::Unit {
                        continue;
                    }
                    let av = self.load_local(ir_fn, a);
                    let p = self.pack_to_i64(&av, aty);
                    packed.push(format!("i64 {p}"));
                }
                let raw_ret = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw_ret} = call i64 {fn_ptr}({})",
                    packed.join(", ")
                );
                if *ret_ty != IrType::Unit
                    && let Some(d) = dst
                {
                    let u = self.unpack_from_i64(&raw_ret, *ret_ty);
                    self.store_local(ir_fn, *d, &u);
                }
            }

            // ===== Vec[T] =====
            IrInst::VecNew { dst, elem_ty } => {
                let esz = native_vec_elem_meta(
                    *elem_ty,
                    &self.ir.structs,
                    &self.ir.enums,
                    &self.ir.inline_arrays,
                );
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_vec_new(i64 {esz}, i64 4)");
                self.emit_set_vec_drop_fn(&t, *elem_ty);
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::VecWithCapacity { dst, elem_ty, cap } => {
                let esz = native_vec_elem_meta(
                    *elem_ty,
                    &self.ir.structs,
                    &self.ir.enums,
                    &self.ir.inline_arrays,
                );
                let cv = self.load_as_i64(ir_fn, *cap);
                let ov = self.tmp();
                let ov_trap_bb = self.tmp().trim_start_matches('%').to_string();
                let ov_ok_bb = self.tmp().trim_start_matches('%').to_string();
                let _ = writeln!(self.out, "  {ov} = icmp ugt i64 {cv}, 9223372036854775807");
                let _ = writeln!(
                    self.out,
                    "  br i1 {ov}, label %{ov_trap_bb}, label %{ov_ok_bb}"
                );
                let _ = writeln!(self.out, "{ov_trap_bb}:");
                let _ = writeln!(self.out, "  call void @llvm.trap()");
                let _ = writeln!(self.out, "  unreachable");
                let _ = writeln!(self.out, "{ov_ok_bb}:");
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_vec_new(i64 {esz}, i64 {cv})"
                );
                self.emit_set_vec_drop_fn(&t, *elem_ty);
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::VecRepeatByte { dst, val, count } => {
                let cv = self.load_as_i64(ir_fn, *count);
                let vb = self.load_local(ir_fn, *val);
                let ov = self.tmp();
                let ov_trap_bb = self.tmp().trim_start_matches('%').to_string();
                let ov_ok_bb = self.tmp().trim_start_matches('%').to_string();
                let _ = writeln!(self.out, "  {ov} = icmp ugt i64 {cv}, 9223372036854775807");
                let _ = writeln!(
                    self.out,
                    "  br i1 {ov}, label %{ov_trap_bb}, label %{ov_ok_bb}"
                );
                let _ = writeln!(self.out, "{ov_trap_bb}:");
                let _ = writeln!(self.out, "  call void @llvm.trap()");
                let _ = writeln!(self.out, "  unreachable");
                let _ = writeln!(self.out, "{ov_ok_bb}:");
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_vec_new(i64 1, i64 {cv})");
                let pos = self.tmp();
                let fill_bb = self.tmp().trim_start_matches('%').to_string();
                let done_bb = self.tmp().trim_start_matches('%').to_string();
                let _ = writeln!(self.out, "  {pos} = icmp sgt i64 {cv}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {pos}, label %{fill_bb}, label %{done_bb}"
                );
                let _ = writeln!(self.out, "{fill_bb}:");
                let dp_slot = self.tmp();
                let dp = self.tmp();
                let len_slot = self.tmp();
                let _ = writeln!(self.out, "  {dp_slot} = getelementptr i8, ptr {t}, i64 32");
                let _ = writeln!(
                    self.out,
                    "  {dp} = load ptr, ptr {dp_slot}, align 8, !tbaa {TBAA_VEC_DATA}"
                );
                let _ = writeln!(
                    self.out,
                    "  call void @llvm.memset.p0.i64(ptr {dp}, i8 {vb}, i64 {cv}, i1 false)"
                );
                let _ = writeln!(self.out, "  {len_slot} = getelementptr i8, ptr {t}, i64 8");
                let _ = writeln!(
                    self.out,
                    "  store i64 {cv}, ptr {len_slot}, align 8, !tbaa {TBAA_VEC_LEN}"
                );
                let _ = writeln!(self.out, "  br label %{done_bb}");
                let _ = writeln!(self.out, "{done_bb}:");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::VecFromElems {
                dst,
                elem_ty,
                elems,
            } => {
                let esz = native_vec_elem_meta(
                    *elem_ty,
                    &self.ir.structs,
                    &self.ir.enums,
                    &self.ir.inline_arrays,
                );
                let cap = elems.len().max(4);
                let mut cur = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {cur} = call ptr @gob_vec_new(i64 {esz}, i64 {cap})"
                );
                self.emit_set_vec_drop_fn(&cur, *elem_ty);
                for &e in elems {
                    let ev = self.load_local(ir_fn, e);
                    let nxt = self.tmp();
                    if gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty).is_some() {
                        let payload_p = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {payload_p} = getelementptr i8, ptr {ev}, i64 16"
                        );
                        let _ = writeln!(
                            self.out,
                            "  {nxt} = call ptr @gob_vec_push_bytes(ptr {cur}, ptr {payload_p})"
                        );
                        let _ = writeln!(self.out, "  call void @gob_rc_dec(ptr {ev}, i32 0)");
                    } else if *elem_ty == IrType::FnPtr {
                        let c = self.tmp();
                        let ep = self.tmp();
                        let _ = writeln!(self.out, "  {c} = extractvalue {{ ptr, ptr }} {ev}, 0");
                        let _ = writeln!(self.out, "  {ep} = extractvalue {{ ptr, ptr }} {ev}, 1");
                        let _ = writeln!(
                            self.out,
                            "  {nxt} = call ptr @gob_vec_push128(ptr {cur}, ptr {c}, ptr {ep})"
                        );
                    } else {
                        let p = self.pack_to_i64(&ev, *elem_ty);
                        let _ = writeln!(
                            self.out,
                            "  {nxt} = call ptr @gob_vec_push64(ptr {cur}, i64 {p})"
                        );
                    }
                    cur = nxt;
                }
                self.store_local(ir_fn, *dst, &cur);
            }
            IrInst::VecFromInlineArray {
                dst,
                arr,
                layout_id,
            } => {
                let al = self.ir.inline_arrays[layout_id.0 as usize].clone();
                let esz = native_container_elem_size(al.elem_ty);
                let meta = native_vec_elem_meta(
                    al.elem_ty,
                    &self.ir.structs,
                    &self.ir.enums,
                    &self.ir.inline_arrays,
                );
                let ap = self.load_local(ir_fn, *arr);
                let mut cur = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {cur} = call ptr @gob_vec_new(i64 {meta}, i64 {})",
                    al.len
                );
                self.emit_set_vec_drop_fn(&cur, al.elem_ty);
                let is_pod = gobln_ir::is_inline_pod_struct(&self.ir.structs, al.elem_ty).is_some();
                for i in 0..al.len {
                    let ev = self.load_mem_at(&ap, 16 + (i as u64) * esz, al.elem_ty);
                    let nxt = self.tmp();
                    if is_pod {
                        let payload_p = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {payload_p} = getelementptr i8, ptr {ev}, i64 16"
                        );
                        let _ = writeln!(
                            self.out,
                            "  {nxt} = call ptr @gob_vec_push_bytes(ptr {cur}, ptr {payload_p})"
                        );
                    } else {
                        if is_rc_or_inline_array(al.elem_ty) && al.elem_ty != IrType::FnPtr {
                            let _ = writeln!(self.out, "  call void @gob_rc_inc(ptr {ev})");
                        }
                        let p = self.pack_to_i64(&ev, al.elem_ty);
                        let _ = writeln!(
                            self.out,
                            "  {nxt} = call ptr @gob_vec_push64(ptr {cur}, i64 {p})"
                        );
                    }
                    cur = nxt;
                }
                self.store_local(ir_fn, *dst, &cur);
            }
            IrInst::VecLen { dst, vec } => {
                let vp = self.load_local(ir_fn, *vec);
                let t = self.emit_vec_len_inline(&vp, true);
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::VecGetRaw {
                dst,
                vec,
                index,
                elem_ty,
                ..
            } => {
                let vp = self.load_local(ir_fn, *vec);
                let idx = self.load_as_i64(ir_fn, *index);
                let len_p = self.tmp();
                let len = self.tmp();
                let oob = self.tmp();
                let trap_bb = self.tmp().trim_start_matches('%').to_string();
                let ok_bb = self.tmp().trim_start_matches('%').to_string();
                let _ = writeln!(self.out, "  {len_p} = getelementptr i8, ptr {vp}, i64 8");
                let _ = writeln!(
                    self.out,
                    "  {len} = load i64, ptr {len_p}, align 8, !tbaa {TBAA_VEC_LEN}"
                );
                let _ = writeln!(self.out, "  {oob} = icmp uge i64 {idx}, {len}");
                let _ = writeln!(self.out, "  br i1 {oob}, label %{trap_bb}, label %{ok_bb}");
                let _ = writeln!(self.out, "{trap_bb}:");
                let _ = writeln!(self.out, "  call void @llvm.trap()");
                let _ = writeln!(self.out, "  unreachable");
                let _ = writeln!(self.out, "{ok_bb}:");
                if let Some(pod_sid) = gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty) {
                    let nl = self.layouts.structs[pod_sid.0 as usize].clone();
                    let p = self.tmp();
                    let sz_p = self.tmp();
                    let payload_p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {p} = call noalias ptr @gob_alloc_uninit(i64 {})",
                        nl.total_size
                    );
                    let _ = writeln!(self.out, "  store i64 1, ptr {p}");
                    let _ = writeln!(self.out, "  {sz_p} = getelementptr i8, ptr {p}, i64 8");
                    let _ = writeln!(self.out, "  store i64 {}, ptr {sz_p}", nl.total_size);
                    let _ = writeln!(
                        self.out,
                        "  {payload_p} = getelementptr i8, ptr {p}, i64 16"
                    );
                    let _ = writeln!(
                        self.out,
                        "  call void @gob_vec_get_bytes(ptr {vp}, i64 {idx}, ptr {payload_p})"
                    );
                    self.store_local(ir_fn, *dst, &p);
                } else if *elem_ty == IrType::FnPtr {
                    let oc = self.tmp();
                    let oe = self.tmp();
                    let c = self.tmp();
                    let ep = self.tmp();
                    let p1 = self.tmp();
                    let p2 = self.tmp();
                    let _ = writeln!(self.out, "  {oc} = alloca ptr, align 8");
                    let _ = writeln!(self.out, "  {oe} = alloca ptr, align 8");
                    let _ = writeln!(
                        self.out,
                        "  call void @gob_vec_get128(ptr {vp}, i64 {idx}, ptr {oc}, ptr {oe})"
                    );
                    let _ = writeln!(self.out, "  {c} = load ptr, ptr {oc}");
                    let _ = writeln!(self.out, "  {ep} = load ptr, ptr {oe}");
                    let _ = writeln!(
                        self.out,
                        "  {p1} = insertvalue {{ ptr, ptr }} undef, ptr {c}, 0"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {p2} = insertvalue {{ ptr, ptr }} {p1}, ptr {ep}, 1"
                    );
                    self.store_local(ir_fn, *dst, &p2);
                } else if let Some(sw) = static_scalar_vec_width(*elem_ty) {
                    // Static non-RC scalar fast path: skip `[v+24]` meta load, mul, and `es==8` branch.
                    let data_p = self.tmp();
                    let data = self.tmp();
                    let elem_p = self.tmp();
                    let et = sw.llvm_elem_ty();
                    let al = sw.align();
                    let _ = writeln!(self.out, "  {data_p} = getelementptr i8, ptr {vp}, i64 32");
                    let _ = writeln!(
                        self.out,
                        "  {data} = load ptr, ptr {data_p}, align 8, !tbaa {TBAA_VEC_DATA}"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {elem_p} = getelementptr {et}, ptr {data}, i64 {idx}"
                    );
                    let raw = match sw {
                        StaticVecScalarWidth::OneByte => {
                            let v1 = self.tmp();
                            let v1z = self.tmp();
                            let _ = writeln!(
                                self.out,
                                "  {v1} = load i8, ptr {elem_p}, align {al}, !tbaa {TBAA_VEC_SCALAR_PAYLOAD}"
                            );
                            let _ = writeln!(self.out, "  {v1z} = zext i8 {v1} to i64");
                            v1z
                        }
                        StaticVecScalarWidth::FourBytes => {
                            let v4 = self.tmp();
                            let v4z = self.tmp();
                            let _ = writeln!(
                                self.out,
                                "  {v4} = load i32, ptr {elem_p}, align {al}, !tbaa {TBAA_VEC_SCALAR_PAYLOAD}"
                            );
                            let _ = writeln!(self.out, "  {v4z} = zext i32 {v4} to i64");
                            v4z
                        }
                        StaticVecScalarWidth::EightBytes => {
                            let v8 = self.tmp();
                            let _ = writeln!(
                                self.out,
                                "  {v8} = load i64, ptr {elem_p}, align {al}, !tbaa {TBAA_VEC_SCALAR_PAYLOAD}"
                            );
                            v8
                        }
                    };
                    let v = self.unpack_from_i64(&raw, *elem_ty);
                    self.store_local(ir_fn, *dst, &v);
                } else {
                    // Inline `gob_vec_get_raw`: load `elem_size` low 16 bits, `data` at +32, index, and load element.
                    let meta_p = self.tmp();
                    let meta = self.tmp();
                    let es = self.tmp();
                    let data_p = self.tmp();
                    let data = self.tmp();
                    let off = self.tmp();
                    let elem_p = self.tmp();
                    let is8 = self.tmp();
                    let l8 = self.tmp();
                    let l4 = self.tmp();
                    let ld = self.tmp();
                    let (l8_l, l4_l, ld_l) = (&l8[1..], &l4[1..], &ld[1..]);
                    let _ = writeln!(self.out, "  {meta_p} = getelementptr i8, ptr {vp}, i64 24");
                    let _ = writeln!(self.out, "  {meta} = load i64, ptr {meta_p}, align 8");
                    let _ = writeln!(self.out, "  {es} = and i64 {meta}, 65535");
                    let _ = writeln!(self.out, "  {data_p} = getelementptr i8, ptr {vp}, i64 32");
                    let _ = writeln!(self.out, "  {data} = load ptr, ptr {data_p}, align 8");
                    let _ = writeln!(self.out, "  {off} = mul i64 {idx}, {es}");
                    let _ = writeln!(
                        self.out,
                        "  {elem_p} = getelementptr i8, ptr {data}, i64 {off}"
                    );
                    let _ = writeln!(self.out, "  {is8} = icmp eq i64 {es}, 8");
                    let _ = writeln!(self.out, "  br i1 {is8}, label %{l8_l}, label %{l4_l}");
                    let _ = writeln!(self.out, "{l8_l}:");
                    let v8 = self.tmp();
                    let _ = writeln!(self.out, "  {v8} = load i64, ptr {elem_p}, align 8");
                    let _ = writeln!(self.out, "  br label %{ld_l}");
                    let _ = writeln!(self.out, "{l4_l}:");
                    let v4 = self.tmp();
                    let v4z = self.tmp();
                    let _ = writeln!(self.out, "  {v4} = load i32, ptr {elem_p}, align 4");
                    let _ = writeln!(self.out, "  {v4z} = zext i32 {v4} to i64");
                    let _ = writeln!(self.out, "  br label %{ld_l}");
                    let _ = writeln!(self.out, "{ld_l}:");
                    let raw = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {raw} = phi i64 [ {v8}, %{l8_l} ], [ {v4z}, %{l4_l} ]"
                    );
                    let v = self.unpack_from_i64(&raw, *elem_ty);
                    self.store_local(ir_fn, *dst, &v);
                }
            }
            IrInst::VecFieldGet {
                dst,
                vec,
                index,
                struct_id,
                field_idx,
                check_bounds,
                ..
            } => {
                let vp = self.load_local(ir_fn, *vec);
                let idx = self.load_as_i64(ir_fn, *index);
                let pod = gobln_ir::pod_vec_elem_layout(
                    &self.ir.structs,
                    *struct_id,
                    gobln_ir::PodTarget::Native64,
                )
                .expect("pod layout");
                let f_ty = self.ir.structs[struct_id.0 as usize].fields[*field_idx].ty;
                if *check_bounds {
                    let len_p = self.tmp();
                    let len = self.tmp();
                    let oob = self.tmp();
                    let l_trap = self.tmp();
                    let l_ok = self.tmp();
                    let (trap_l, ok_l) = (&l_trap[1..], &l_ok[1..]);
                    let _ = writeln!(self.out, "  {len_p} = getelementptr i8, ptr {vp}, i64 8");
                    let _ = writeln!(
                        self.out,
                        "  {len} = load i64, ptr {len_p}, align 8, !tbaa {TBAA_VEC_LEN}"
                    );
                    let _ = writeln!(self.out, "  {oob} = icmp uge i64 {idx}, {len}");
                    let _ = writeln!(self.out, "  br i1 {oob}, label %{trap_l}, label %{ok_l}");
                    let _ = writeln!(self.out, "{trap_l}:");
                    let _ = writeln!(self.out, "  call void @llvm.trap()");
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{ok_l}:");
                }
                let dp = self.tmp();
                let data = self.tmp();
                let off = self.tmp();
                let ep = self.tmp();
                let _ = writeln!(self.out, "  {dp} = getelementptr i8, ptr {vp}, i64 32");
                let _ = writeln!(
                    self.out,
                    "  {data} = load ptr, ptr {dp}, align 8, !tbaa {TBAA_VEC_DATA}"
                );
                let _ = writeln!(self.out, "  {off} = mul i64 {idx}, {}", pod.stride);
                let _ = writeln!(self.out, "  {ep} = getelementptr i8, ptr {data}, i64 {off}");
                let v = self.load_mem_at_tbaa(
                    &ep,
                    pod.field_offsets[*field_idx] as u64,
                    f_ty,
                    Some(TBAA_VEC_POD_PAYLOAD),
                );
                self.store_local(ir_fn, *dst, &v);
            }
            IrInst::SliceFieldGet {
                dst,
                slice,
                index,
                struct_id,
                field_idx,
                check_bounds,
                ..
            } => {
                let sp = self.load_local(ir_fn, *slice);
                let idx = self.load_as_i64(ir_fn, *index);
                let pod = gobln_ir::pod_vec_elem_layout(
                    &self.ir.structs,
                    *struct_id,
                    gobln_ir::PodTarget::Native64,
                )
                .expect("pod layout");
                let f_ty = self.ir.structs[struct_id.0 as usize].fields[*field_idx].ty;
                if *check_bounds {
                    let len_p = self.tmp();
                    let len = self.tmp();
                    let oob = self.tmp();
                    let l_trap = self.tmp();
                    let l_ok = self.tmp();
                    let (trap_l, ok_l) = (&l_trap[1..], &l_ok[1..]);
                    let _ = writeln!(self.out, "  {len_p} = getelementptr i8, ptr {sp}, i64 24");
                    let _ = writeln!(self.out, "  {len} = load i64, ptr {len_p}, align 8");
                    let _ = writeln!(self.out, "  {oob} = icmp uge i64 {idx}, {len}");
                    let _ = writeln!(self.out, "  br i1 {oob}, label %{trap_l}, label %{ok_l}");
                    let _ = writeln!(self.out, "{trap_l}:");
                    let _ = writeln!(self.out, "  call void @llvm.trap()");
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{ok_l}:");
                }
                let dp = self.tmp();
                let data = self.tmp();
                let off = self.tmp();
                let ep = self.tmp();
                let _ = writeln!(self.out, "  {dp} = getelementptr i8, ptr {sp}, i64 16");
                let _ = writeln!(self.out, "  {data} = load ptr, ptr {dp}, align 8");
                let _ = writeln!(self.out, "  {off} = mul i64 {idx}, {}", pod.stride);
                let _ = writeln!(self.out, "  {ep} = getelementptr i8, ptr {data}, i64 {off}");
                let v = self.load_mem_at(&ep, pod.field_offsets[*field_idx] as u64, f_ty);
                self.store_local(ir_fn, *dst, &v);
            }
            IrInst::VecGetOpt {
                dst,
                vec,
                index,
                elem_ty,
                opt_enum_id,
                ..
            } => {
                let vp = self.load_local(ir_fn, *vec);
                let idx = self.load_as_i64(ir_fn, *index);
                let len = self.emit_vec_len_inline(&vp, true);
                let ge0 = self.tmp();
                let ltl = self.tmp();
                let inb = self.tmp();
                let _ = writeln!(self.out, "  {ge0} = icmp sge i64 {idx}, 0");
                let _ = writeln!(self.out, "  {ltl} = icmp slt i64 {idx}, {len}");
                let _ = writeln!(self.out, "  {inb} = and i1 {ge0}, {ltl}");
                let ok_lbl = self.tmp();
                let no_lbl = self.tmp();
                let done_lbl = self.tmp();
                let (ok_l, no_l, done_l) = (&ok_lbl[1..], &no_lbl[1..], &done_lbl[1..]);
                let _ = writeln!(self.out, "  br i1 {inb}, label %{ok_l}, label %{no_l}");
                let _ = writeln!(self.out, "{ok_l}:");
                let ev = if let Some(pod_sid) =
                    gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty)
                {
                    let nl = self.layouts.structs[pod_sid.0 as usize].clone();
                    let p = self.tmp();
                    let sz_p = self.tmp();
                    let payload_p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {p} = call noalias ptr @gob_alloc_uninit(i64 {})",
                        nl.total_size
                    );
                    let _ = writeln!(self.out, "  store i64 1, ptr {p}");
                    let _ = writeln!(self.out, "  {sz_p} = getelementptr i8, ptr {p}, i64 8");
                    let _ = writeln!(self.out, "  store i64 {}, ptr {sz_p}", nl.total_size);
                    let _ = writeln!(
                        self.out,
                        "  {payload_p} = getelementptr i8, ptr {p}, i64 16"
                    );
                    let _ = writeln!(
                        self.out,
                        "  call void @gob_vec_get_bytes(ptr {vp}, i64 {idx}, ptr {payload_p})"
                    );
                    p
                } else if *elem_ty == IrType::FnPtr {
                    let oc = self.tmp();
                    let oe = self.tmp();
                    let c = self.tmp();
                    let ep = self.tmp();
                    let p1 = self.tmp();
                    let p2 = self.tmp();
                    let _ = writeln!(self.out, "  {oc} = alloca ptr, align 8");
                    let _ = writeln!(self.out, "  {oe} = alloca ptr, align 8");
                    let _ = writeln!(
                        self.out,
                        "  call void @gob_vec_get128(ptr {vp}, i64 {idx}, ptr {oc}, ptr {oe})"
                    );
                    let _ = writeln!(self.out, "  {c} = load ptr, ptr {oc}");
                    let _ = writeln!(self.out, "  {ep} = load ptr, ptr {oe}");
                    let _ = writeln!(self.out, "  call void @gob_rc_inc(ptr {ep})");
                    let _ = writeln!(
                        self.out,
                        "  {p1} = insertvalue {{ ptr, ptr }} undef, ptr {c}, 0"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {p2} = insertvalue {{ ptr, ptr }} {p1}, ptr {ep}, 1"
                    );
                    p2
                } else {
                    let raw = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {raw} = call i64 @gob_vec_get_raw(ptr {vp}, i64 {idx})"
                    );
                    let v = self.unpack_from_i64(&raw, *elem_ty);
                    if is_rc_or_inline_array(*elem_ty) {
                        let _ = writeln!(self.out, "  call void @gob_rc_inc(ptr {v})");
                    }
                    v
                };
                let some_v =
                    self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_SOME, Some((&ev, *elem_ty)));
                self.store_local(ir_fn, *dst, &some_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{no_l}:");
                let none_v = self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_NONE, None);
                self.store_local(ir_fn, *dst, &none_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{done_l}:");
            }
            IrInst::VecPush {
                dst,
                vec,
                val,
                elem_ty,
            } => {
                let vp = self.load_local(ir_fn, *vec);
                let vv = self.load_local(ir_fn, *val);
                let t = self.tmp();
                if gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty).is_some() {
                    let payload_p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {payload_p} = getelementptr i8, ptr {vv}, i64 16"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {t} = call ptr @gob_vec_push_bytes(ptr {vp}, ptr {payload_p})"
                    );
                    let _ = writeln!(self.out, "  call void @gob_rc_dec(ptr {vv}, i32 0)");
                } else if *elem_ty == IrType::FnPtr {
                    let c = self.tmp();
                    let ep = self.tmp();
                    let _ = writeln!(self.out, "  {c} = extractvalue {{ ptr, ptr }} {vv}, 0");
                    let _ = writeln!(self.out, "  {ep} = extractvalue {{ ptr, ptr }} {vv}, 1");
                    let _ = writeln!(
                        self.out,
                        "  {t} = call ptr @gob_vec_push128(ptr {vp}, ptr {c}, ptr {ep})"
                    );
                } else {
                    let p = self.pack_to_i64(&vv, *elem_ty);
                    let _ = writeln!(
                        self.out,
                        "  {t} = call ptr @gob_vec_push64(ptr {vp}, i64 {p})"
                    );
                }
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::VecSet {
                dst,
                vec,
                index,
                val,
                elem_ty,
                ..
            } => {
                let vp = self.load_local(ir_fn, *vec);
                let idx = self.load_as_i64(ir_fn, *index);
                let vv = self.load_local(ir_fn, *val);
                let t = self.tmp();
                if gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty).is_some() {
                    let len_p = self.tmp();
                    let len = self.tmp();
                    let oob = self.tmp();
                    let l_trap = self.tmp();
                    let l_ok = self.tmp();
                    let (trap_l, ok_l) = (&l_trap[1..], &l_ok[1..]);
                    let _ = writeln!(self.out, "  {len_p} = getelementptr i8, ptr {vp}, i64 8");
                    let _ = writeln!(self.out, "  {len} = load i64, ptr {len_p}, align 8");
                    let _ = writeln!(self.out, "  {oob} = icmp uge i64 {idx}, {len}");
                    let _ = writeln!(self.out, "  br i1 {oob}, label %{trap_l}, label %{ok_l}");
                    let _ = writeln!(self.out, "{trap_l}:");
                    let _ = writeln!(self.out, "  call void @llvm.trap()");
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{ok_l}:");
                    let payload_p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {payload_p} = getelementptr i8, ptr {vv}, i64 16"
                    );
                    let _ = writeln!(
                        self.out,
                        "  {t} = call ptr @gob_vec_set_bytes(ptr {vp}, i64 {idx}, ptr {payload_p})"
                    );
                    let _ = writeln!(self.out, "  call void @gob_rc_dec(ptr {vv}, i32 0)");
                } else if *elem_ty == IrType::FnPtr {
                    let c = self.tmp();
                    let ep = self.tmp();
                    let _ = writeln!(self.out, "  {c} = extractvalue {{ ptr, ptr }} {vv}, 0");
                    let _ = writeln!(self.out, "  {ep} = extractvalue {{ ptr, ptr }} {vv}, 1");
                    let _ = writeln!(
                        self.out,
                        "  {t} = call ptr @gob_vec_set128(ptr {vp}, i64 {idx}, ptr {c}, ptr {ep})"
                    );
                } else if let Some(sw) = static_scalar_vec_width(*elem_ty) {
                    // Static non-RC scalar fast path: keep `rc == 1 && idx < len`, drop `[v+24]` meta
                    // reload, `meta >> 32` switch, dead RC-drop blocks, `mul`, and `es == 8` branch.
                    let p = self.pack_to_i64(&vv, *elem_ty);
                    let rc = self.tmp();
                    let is_uniq = self.tmp();
                    let len_p = self.tmp();
                    let len = self.tmp();
                    let inb = self.tmp();
                    let ok_fast = self.tmp();
                    let l_fast = self.tmp();
                    let l_slow = self.tmp();
                    let l_done = self.tmp();
                    let (fast_l, slow_l, done_l) = (&l_fast[1..], &l_slow[1..], &l_done[1..]);
                    let _ = writeln!(
                        self.out,
                        "  {rc} = load i64, ptr {vp}, align 8, !tbaa {TBAA_VEC_RC}"
                    );
                    let _ = writeln!(self.out, "  {is_uniq} = icmp eq i64 {rc}, 1");
                    let _ = writeln!(self.out, "  {len_p} = getelementptr i8, ptr {vp}, i64 8");
                    let _ = writeln!(
                        self.out,
                        "  {len} = load i64, ptr {len_p}, align 8, !tbaa {TBAA_VEC_LEN}"
                    );
                    let _ = writeln!(self.out, "  {inb} = icmp ult i64 {idx}, {len}");
                    let _ = writeln!(self.out, "  {ok_fast} = and i1 {is_uniq}, {inb}");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {ok_fast}, label %{fast_l}, label %{slow_l}"
                    );

                    let _ = writeln!(self.out, "{fast_l}:");
                    let dp = self.tmp();
                    let d = self.tmp();
                    let ep = self.tmp();
                    let et = sw.llvm_elem_ty();
                    let al = sw.align();
                    let _ = writeln!(self.out, "  {dp} = getelementptr i8, ptr {vp}, i64 32");
                    let _ = writeln!(
                        self.out,
                        "  {d} = load ptr, ptr {dp}, align 8, !tbaa {TBAA_VEC_DATA}"
                    );
                    let _ = writeln!(self.out, "  {ep} = getelementptr {et}, ptr {d}, i64 {idx}");
                    match sw {
                        StaticVecScalarWidth::OneByte => {
                            let p8 = self.tmp();
                            let _ = writeln!(self.out, "  {p8} = trunc i64 {p} to i8");
                            let _ = writeln!(
                                self.out,
                                "  store i8 {p8}, ptr {ep}, align {al}, !tbaa {TBAA_VEC_SCALAR_PAYLOAD}"
                            );
                        }
                        StaticVecScalarWidth::FourBytes => {
                            let p32 = self.tmp();
                            let _ = writeln!(self.out, "  {p32} = trunc i64 {p} to i32");
                            let _ = writeln!(
                                self.out,
                                "  store i32 {p32}, ptr {ep}, align {al}, !tbaa {TBAA_VEC_SCALAR_PAYLOAD}"
                            );
                        }
                        StaticVecScalarWidth::EightBytes => {
                            let _ = writeln!(
                                self.out,
                                "  store i64 {p}, ptr {ep}, align {al}, !tbaa {TBAA_VEC_SCALAR_PAYLOAD}"
                            );
                        }
                    }
                    let _ = writeln!(self.out, "  br label %{done_l}");

                    let _ = writeln!(self.out, "{slow_l}:");
                    let slow_v = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {slow_v} = call ptr @gob_vec_set64(ptr {vp}, i64 {idx}, i64 {p})"
                    );
                    let _ = writeln!(self.out, "  br label %{done_l}");

                    let _ = writeln!(self.out, "{done_l}:");
                    let _ = writeln!(
                        self.out,
                        "  {t} = phi ptr [ {vp}, %{fast_l} ], [ {slow_v}, %{slow_l} ]"
                    );
                } else {
                    let p = self.pack_to_i64(&vv, *elem_ty);
                    // Fast path when `vec.rc == 1 && idx < len` (unsigned check enforces `idx >= 0`):
                    // - tag == 0 (primitive/non-RC): overwrite slot directly
                    // - tag == 1 (shallow Simple StructPtr/EnumPtr, kind == 0): store-new-before-drop-old + inline rc_dec
                    // - tag > 1 (containers / FnPtr / drop_fn thunk) or shared/OOB: cold fallback to `@gob_vec_set64`
                    let rc = self.tmp();
                    let is_uniq = self.tmp();
                    let len_p = self.tmp();
                    let len = self.tmp();
                    let inb = self.tmp();
                    let ok_fast = self.tmp();
                    let l_fast = self.tmp();
                    let l_tag0 = self.tmp();
                    let l_tag1 = self.tmp();
                    let l_tag_chk = self.tmp();
                    let l_slow = self.tmp();
                    let l_done = self.tmp();
                    let (fast_l, tag0_l, tag1_l, tagchk_l, slow_l, done_l) = (
                        &l_fast[1..],
                        &l_tag0[1..],
                        &l_tag1[1..],
                        &l_tag_chk[1..],
                        &l_slow[1..],
                        &l_done[1..],
                    );
                    let _ = writeln!(self.out, "  {rc} = load i64, ptr {vp}, align 8");
                    let _ = writeln!(self.out, "  {is_uniq} = icmp eq i64 {rc}, 1");
                    let _ = writeln!(self.out, "  {len_p} = getelementptr i8, ptr {vp}, i64 8");
                    let _ = writeln!(self.out, "  {len} = load i64, ptr {len_p}, align 8");
                    let _ = writeln!(self.out, "  {inb} = icmp ult i64 {idx}, {len}");
                    let _ = writeln!(self.out, "  {ok_fast} = and i1 {is_uniq}, {inb}");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {ok_fast}, label %{fast_l}, label %{slow_l}"
                    );

                    let _ = writeln!(self.out, "{fast_l}:");
                    let meta_p = self.tmp();
                    let meta = self.tmp();
                    let tag = self.tmp();
                    let is_t0 = self.tmp();
                    let _ = writeln!(self.out, "  {meta_p} = getelementptr i8, ptr {vp}, i64 24");
                    let _ = writeln!(self.out, "  {meta} = load i64, ptr {meta_p}, align 8");
                    let _ = writeln!(self.out, "  {tag} = ashr i64 {meta}, 32");
                    let _ = writeln!(self.out, "  {is_t0} = icmp eq i64 {tag}, 0");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {is_t0}, label %{tag0_l}, label %{tagchk_l}"
                    );

                    let _ = writeln!(self.out, "{tagchk_l}:");
                    let is_t1 = self.tmp();
                    let _ = writeln!(self.out, "  {is_t1} = icmp eq i64 {tag}, 1");
                    let _ = writeln!(
                        self.out,
                        "  br i1 {is_t1}, label %{tag1_l}, label %{slow_l}"
                    );

                    // Fast path: non-RC element (`tag == 0`).
                    let _ = writeln!(self.out, "{tag0_l}:");
                    let es0 = self.tmp();
                    let dp0 = self.tmp();
                    let d0 = self.tmp();
                    let off0 = self.tmp();
                    let ep0 = self.tmp();
                    let is80 = self.tmp();
                    let l0_8 = self.tmp();
                    let l0_4 = self.tmp();
                    let (l08, l04) = (&l0_8[1..], &l0_4[1..]);
                    let _ = writeln!(self.out, "  {es0} = and i64 {meta}, 65535");
                    let _ = writeln!(self.out, "  {dp0} = getelementptr i8, ptr {vp}, i64 32");
                    let _ = writeln!(self.out, "  {d0} = load ptr, ptr {dp0}, align 8");
                    let _ = writeln!(self.out, "  {off0} = mul i64 {idx}, {es0}");
                    let _ = writeln!(self.out, "  {ep0} = getelementptr i8, ptr {d0}, i64 {off0}");
                    let _ = writeln!(self.out, "  {is80} = icmp eq i64 {es0}, 8");
                    let _ = writeln!(self.out, "  br i1 {is80}, label %{l08}, label %{l04}");
                    let _ = writeln!(self.out, "{l08}:");
                    let _ = writeln!(self.out, "  store i64 {p}, ptr {ep0}, align 8");
                    let _ = writeln!(self.out, "  br label %{done_l}");
                    let _ = writeln!(self.out, "{l04}:");
                    let p32_0 = self.tmp();
                    let _ = writeln!(self.out, "  {p32_0} = trunc i64 {p} to i32");
                    let _ = writeln!(self.out, "  store i32 {p32_0}, ptr {ep0}, align 4");
                    let _ = writeln!(self.out, "  br label %{done_l}");

                    // Fast path: shallow Simple RC element (`tag == 1`, `kind == 0`).
                    // Store new value BEFORE dropping old value (safe under self-overwrite).
                    let _ = writeln!(self.out, "{tag1_l}:");
                    let es1 = self.tmp();
                    let dp1 = self.tmp();
                    let d1 = self.tmp();
                    let off1 = self.tmp();
                    let ep1 = self.tmp();
                    let is81 = self.tmp();
                    let l1_8 = self.tmp();
                    let l1_4 = self.tmp();
                    let l1_dec = self.tmp();
                    let (l18, l14, l1d) = (&l1_8[1..], &l1_4[1..], &l1_dec[1..]);
                    let _ = writeln!(self.out, "  {es1} = and i64 {meta}, 65535");
                    let _ = writeln!(self.out, "  {dp1} = getelementptr i8, ptr {vp}, i64 32");
                    let _ = writeln!(self.out, "  {d1} = load ptr, ptr {dp1}, align 8");
                    let _ = writeln!(self.out, "  {off1} = mul i64 {idx}, {es1}");
                    let _ = writeln!(self.out, "  {ep1} = getelementptr i8, ptr {d1}, i64 {off1}");
                    let _ = writeln!(self.out, "  {is81} = icmp eq i64 {es1}, 8");
                    let _ = writeln!(self.out, "  br i1 {is81}, label %{l18}, label %{l14}");
                    let _ = writeln!(self.out, "{l18}:");
                    let old8 = self.tmp();
                    let _ = writeln!(self.out, "  {old8} = load i64, ptr {ep1}, align 8");
                    let _ = writeln!(self.out, "  store i64 {p}, ptr {ep1}, align 8");
                    let _ = writeln!(self.out, "  br label %{l1d}");
                    let _ = writeln!(self.out, "{l14}:");
                    let old4 = self.tmp();
                    let old4z = self.tmp();
                    let p32_1 = self.tmp();
                    let _ = writeln!(self.out, "  {old4} = load i32, ptr {ep1}, align 4");
                    let _ = writeln!(self.out, "  {old4z} = zext i32 {old4} to i64");
                    let _ = writeln!(self.out, "  {p32_1} = trunc i64 {p} to i32");
                    let _ = writeln!(self.out, "  store i32 {p32_1}, ptr {ep1}, align 4");
                    let _ = writeln!(self.out, "  br label %{l1d}");
                    let _ = writeln!(self.out, "{l1d}:");
                    let old_i = self.tmp();
                    let old_p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {old_i} = phi i64 [ {old8}, %{l18} ], [ {old4z}, %{l14} ]"
                    );
                    let _ = writeln!(self.out, "  {old_p} = inttoptr i64 {old_i} to ptr");
                    let l1_end = self.emit_inline_rc_dec_simple(&old_p);
                    let _ = writeln!(self.out, "  br label %{done_l}");

                    // Cold path: shared CoW clone, OOB, or container/drop_fn element drop.
                    let _ = writeln!(self.out, "{slow_l}:");
                    let slow_v = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {slow_v} = call ptr @gob_vec_set64(ptr {vp}, i64 {idx}, i64 {p})"
                    );
                    let _ = writeln!(self.out, "  br label %{done_l}");

                    let _ = writeln!(self.out, "{done_l}:");
                    let _ = writeln!(
                        self.out,
                        "  {t} = phi ptr [ {vp}, %{l08} ], [ {vp}, %{l04} ], [ {vp}, %{l1_end} ], [ {slow_v}, %{slow_l} ]"
                    );
                }
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::VecDataPtr { dst, vec, .. } => {
                let vp = self.load_local(ir_fn, *vec);
                let dp = self.tmp();
                let data = self.tmp();
                let _ = writeln!(self.out, "  {dp} = getelementptr i8, ptr {vp}, i64 32");
                let _ = writeln!(
                    self.out,
                    "  {data} = load ptr, ptr {dp}, align 8, !tbaa {TBAA_VEC_DATA}"
                );
                self.store_local(ir_fn, *dst, &data);
            }
            IrInst::VecGetUnchecked {
                dst,
                data_ptr,
                index,
                elem_ty,
                ..
            } => {
                let sw = static_scalar_vec_width(*elem_ty)
                    .expect("VecGetUnchecked requires static scalar elem_ty");
                let data = self.load_local(ir_fn, *data_ptr);
                let idx = self.load_as_i64(ir_fn, *index);
                let elem_p = self.tmp();
                let et = sw.llvm_elem_ty();
                let al = sw.align();
                let _ = writeln!(
                    self.out,
                    "  {elem_p} = getelementptr {et}, ptr {data}, i64 {idx}"
                );
                let raw = match sw {
                    StaticVecScalarWidth::OneByte => {
                        let v1 = self.tmp();
                        let v1z = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {v1} = load i8, ptr {elem_p}, align {al}, !tbaa {TBAA_VEC_SCALAR_PAYLOAD}"
                        );
                        let _ = writeln!(self.out, "  {v1z} = zext i8 {v1} to i64");
                        v1z
                    }
                    StaticVecScalarWidth::FourBytes => {
                        let v4 = self.tmp();
                        let v4z = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {v4} = load i32, ptr {elem_p}, align {al}, !tbaa {TBAA_VEC_SCALAR_PAYLOAD}"
                        );
                        let _ = writeln!(self.out, "  {v4z} = zext i32 {v4} to i64");
                        v4z
                    }
                    StaticVecScalarWidth::EightBytes => {
                        let v8 = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {v8} = load i64, ptr {elem_p}, align {al}, !tbaa {TBAA_VEC_SCALAR_PAYLOAD}"
                        );
                        v8
                    }
                };
                let v = self.unpack_from_i64(&raw, *elem_ty);
                self.store_local(ir_fn, *dst, &v);
            }
            IrInst::VecSetUnchecked {
                dst,
                vec,
                data_ptr,
                index,
                val,
                elem_ty,
                ..
            } => {
                let sw = static_scalar_vec_width(*elem_ty)
                    .expect("VecSetUnchecked requires static scalar elem_ty");
                let vp = self.load_local(ir_fn, *vec);
                let data = self.load_local(ir_fn, *data_ptr);
                let idx = self.load_as_i64(ir_fn, *index);
                let vv = self.load_local(ir_fn, *val);
                let p = self.pack_to_i64(&vv, *elem_ty);
                let ep = self.tmp();
                let et = sw.llvm_elem_ty();
                let al = sw.align();
                let _ = writeln!(self.out, "  {ep} = getelementptr {et}, ptr {data}, i64 {idx}");
                match sw {
                    StaticVecScalarWidth::OneByte => {
                        let p8 = self.tmp();
                        let _ = writeln!(self.out, "  {p8} = trunc i64 {p} to i8");
                        let _ = writeln!(
                            self.out,
                            "  store i8 {p8}, ptr {ep}, align {al}, !tbaa {TBAA_VEC_SCALAR_PAYLOAD}"
                        );
                    }
                    StaticVecScalarWidth::FourBytes => {
                        let p32 = self.tmp();
                        let _ = writeln!(self.out, "  {p32} = trunc i64 {p} to i32");
                        let _ = writeln!(
                            self.out,
                            "  store i32 {p32}, ptr {ep}, align {al}, !tbaa {TBAA_VEC_SCALAR_PAYLOAD}"
                        );
                    }
                    StaticVecScalarWidth::EightBytes => {
                        let _ = writeln!(
                            self.out,
                            "  store i64 {p}, ptr {ep}, align {al}, !tbaa {TBAA_VEC_SCALAR_PAYLOAD}"
                        );
                    }
                }
                self.store_local(ir_fn, *dst, &vp);
            }
            IrInst::VecSetFields {
                dst,
                vec,
                index,
                struct_id,
                fields,
                check_bounds,
                assume_unique,
                ..
            } => {
                let vp = self.load_local(ir_fn, *vec);
                let idx = self.load_as_i64(ir_fn, *index);
                let pod = gobln_ir::pod_vec_elem_layout(
                    &self.ir.structs,
                    *struct_id,
                    gobln_ir::PodTarget::Native64,
                )
                .expect("pod layout");
                let sl = self.ir.structs[struct_id.0 as usize].clone();
                // Pre-load only modified field values before any potential mutation or CoW.
                let field_vals: Vec<(usize, String)> = fields
                    .iter()
                    .enumerate()
                    .filter_map(|(fi, fl_opt)| fl_opt.map(|fl| (fi, self.load_local(ir_fn, fl))))
                    .collect();
                if *check_bounds {
                    let len_p = self.tmp();
                    let len = self.tmp();
                    let oob = self.tmp();
                    let l_trap = self.tmp();
                    let l_ok = self.tmp();
                    let (trap_l, ok_l) = (&l_trap[1..], &l_ok[1..]);
                    let _ = writeln!(self.out, "  {len_p} = getelementptr i8, ptr {vp}, i64 8");
                    let _ = writeln!(
                        self.out,
                        "  {len} = load i64, ptr {len_p}, align 8, !tbaa {TBAA_VEC_LEN}"
                    );
                    let _ = writeln!(self.out, "  {oob} = icmp uge i64 {idx}, {len}");
                    let _ = writeln!(self.out, "  br i1 {oob}, label %{trap_l}, label %{ok_l}");
                    let _ = writeln!(self.out, "{trap_l}:");
                    let _ = writeln!(self.out, "  call void @llvm.trap()");
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{ok_l}:");
                }
                if field_vals.is_empty() {
                    self.store_local(ir_fn, *dst, &vp);
                } else {
                    let u = if *assume_unique {
                        vp.clone()
                    } else {
                        let l_cow = self.tmp();
                        let l_write = self.tmp();
                        let l_from = self.tmp();
                        let (cow_l, write_l, from_l) = (&l_cow[1..], &l_write[1..], &l_from[1..]);
                        let _ = writeln!(self.out, "  br label %{from_l}");
                        let _ = writeln!(self.out, "{from_l}:");
                        let rc = self.tmp();
                        let is_uniq = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {rc} = load i64, ptr {vp}, align 8, !tbaa {TBAA_VEC_RC}"
                        );
                        let _ = writeln!(self.out, "  {is_uniq} = icmp eq i64 {rc}, 1");
                        let _ = writeln!(
                            self.out,
                            "  br i1 {is_uniq}, label %{write_l}, label %{cow_l}"
                        );
                        let _ = writeln!(self.out, "{cow_l}:");
                        let cow_v = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {cow_v} = call ptr @gob_vec_ensure_unique(ptr {vp}, i64 0)"
                        );
                        let _ = writeln!(self.out, "  br label %{write_l}");
                        let _ = writeln!(self.out, "{write_l}:");
                        let u = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {u} = phi ptr [ {vp}, %{from_l} ], [ {cow_v}, %{cow_l} ]"
                        );
                        u
                    };
                    let dp = self.tmp();
                    let data = self.tmp();
                    let off = self.tmp();
                    let ep = self.tmp();
                    let _ = writeln!(self.out, "  {dp} = getelementptr i8, ptr {u}, i64 32");
                    let _ = writeln!(
                        self.out,
                        "  {data} = load ptr, ptr {dp}, align 8, !tbaa {TBAA_VEC_DATA}"
                    );
                    let _ = writeln!(self.out, "  {off} = mul i64 {idx}, {}", pod.stride);
                    let _ = writeln!(self.out, "  {ep} = getelementptr i8, ptr {data}, i64 {off}");
                    for (fi, fval) in &field_vals {
                        self.store_mem_at_tbaa(
                            &ep,
                            pod.field_offsets[*fi] as u64,
                            sl.fields[*fi].ty,
                            fval,
                            Some(TBAA_VEC_POD_PAYLOAD),
                        );
                    }
                    self.store_local(ir_fn, *dst, &u);
                }
            }
            IrInst::VecPop {
                dst,
                vec,
                elem_ty,
                tuple_sid,
                opt_enum_id,
            } => {
                let vp = self.load_local(ir_fn, *vec);
                if let Some(pod_sid) = gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty) {
                    let pod = gobln_ir::pod_vec_elem_layout(
                        &self.ir.structs,
                        pod_sid,
                        gobln_ir::PodTarget::Native64,
                    )
                    .expect("pod layout");
                    let nl = self.layouts.structs[pod_sid.0 as usize].clone();
                    let sl = self.ir.structs[pod_sid.0 as usize].clone();
                    let ov = self.tmp();
                    let oh = self.tmp();
                    let _ = writeln!(self.out, "  {ov} = alloca [{} x i8], align 8", pod.stride);
                    let _ = writeln!(self.out, "  {oh} = alloca i32, align 4");
                    let nv = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {nv} = call ptr @gob_vec_pop_bytes(ptr {vp}, ptr {ov}, ptr {oh})"
                    );
                    let res_slot = self.tmp();
                    let _ = writeln!(self.out, "  {res_slot} = alloca ptr, align 8");
                    let has = self.tmp();
                    let cond = self.tmp();
                    let _ = writeln!(self.out, "  {has} = load i32, ptr {oh}");
                    let _ = writeln!(self.out, "  {cond} = icmp ne i32 {has}, 0");
                    let ok_lbl = self.tmp();
                    let no_lbl = self.tmp();
                    let done_lbl = self.tmp();
                    let (ok_l, no_l, done_l) = (&ok_lbl[1..], &no_lbl[1..], &done_lbl[1..]);
                    let _ = writeln!(self.out, "  br i1 {cond}, label %{ok_l}, label %{no_l}");
                    let _ = writeln!(self.out, "{ok_l}:");
                    let p = self.tmp();
                    let sz_p = self.tmp();
                    let payload_p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {p} = call noalias ptr @gob_alloc_uninit(i64 {})",
                        nl.total_size
                    );
                    let _ = writeln!(self.out, "  store i64 1, ptr {p}");
                    let _ = writeln!(self.out, "  {sz_p} = getelementptr i8, ptr {p}, i64 8");
                    let _ = writeln!(self.out, "  store i64 {}, ptr {sz_p}", nl.total_size);
                    let _ = writeln!(
                        self.out,
                        "  {payload_p} = getelementptr i8, ptr {p}, i64 16"
                    );
                    for (fi, f) in sl.fields.iter().enumerate() {
                        let fv = self.load_mem_at(&ov, pod.field_offsets[fi] as u64, f.ty);
                        self.store_mem_at(&payload_p, pod.field_offsets[fi] as u64, f.ty, &fv);
                    }
                    let some_v =
                        self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_SOME, Some((&p, *elem_ty)));
                    let _ = writeln!(self.out, "  store ptr {some_v}, ptr {res_slot}");
                    let _ = writeln!(self.out, "  br label %{done_l}");
                    let _ = writeln!(self.out, "{no_l}:");
                    let none_v = self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_NONE, None);
                    let _ = writeln!(self.out, "  store ptr {none_v}, ptr {res_slot}");
                    let _ = writeln!(self.out, "  br label %{done_l}");
                    let _ = writeln!(self.out, "{done_l}:");
                    let opt_val = self.tmp();
                    let _ = writeln!(self.out, "  {opt_val} = load ptr, ptr {res_slot}");
                    let tup = self.emit_pair_struct(
                        *tuple_sid,
                        &nv,
                        IrType::VecPtr,
                        &opt_val,
                        IrType::EnumPtr(*opt_enum_id),
                    );
                    self.store_local(ir_fn, *dst, &tup);
                } else {
                    let ov = self.tmp();
                    let oh = self.tmp();
                    let _ = writeln!(self.out, "  {ov} = alloca i64, align 8");
                    let _ = writeln!(self.out, "  {oh} = alloca i32, align 4");
                    let nv = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {nv} = call ptr @gob_vec_pop64(ptr {vp}, ptr {ov}, ptr {oh})"
                    );
                    let opt_val = self.emit_pop_option(&ov, &oh, *elem_ty, *opt_enum_id);
                    let tup = self.emit_pair_struct(
                        *tuple_sid,
                        &nv,
                        IrType::VecPtr,
                        &opt_val,
                        IrType::EnumPtr(*opt_enum_id),
                    );
                    self.store_local(ir_fn, *dst, &tup);
                }
            }
            IrInst::VecReverse { dst, vec, .. } => {
                let vp = self.load_local(ir_fn, *vec);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_vec_reverse(ptr {vp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::VecEnsureUnique {
                dst,
                vec,
                extra_cap,
                ..
            } => {
                let vp = self.load_local(ir_fn, *vec);
                let ec = self.load_as_i64(ir_fn, *extra_cap);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_vec_ensure_unique(ptr {vp}, i64 {ec})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::VecSwap { dst, vec, i, j, .. } => {
                let vp = self.load_local(ir_fn, *vec);
                let iv = self.load_as_i64(ir_fn, *i);
                let jv = self.load_as_i64(ir_fn, *j);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_vec_swap(ptr {vp}, i64 {iv}, i64 {jv})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::VecAppend {
                dst,
                xs,
                ys,
                elem_ty,
            } => {
                let xp = self.load_local(ir_fn, *xs);
                let yp = self.load_local(ir_fn, *ys);
                let is_rc = i32::from(
                    is_rc_or_inline_array(*elem_ty)
                        && gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty).is_none(),
                );
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_vec_append(ptr {xp}, ptr {yp}, i32 {is_rc})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::VecTruncate {
                dst, vec, new_len, ..
            } => {
                let vp = self.load_local(ir_fn, *vec);
                let nl = self.load_as_i64(ir_fn, *new_len);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_vec_truncate(ptr {vp}, i64 {nl})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::VecDropElems { vec, elem_kind } => {
                let vp = self.load_local(ir_fn, *vec);
                let _ = writeln!(
                    self.out,
                    "  call void @gob_vec_drop_elems(ptr {vp}, i32 {})",
                    rc_kind_code(*elem_kind)
                );
            }

            // ===== Slice[T] =====
            IrInst::SliceFromVec {
                dst,
                vec,
                start,
                end,
            } => {
                let vp = self.load_local(ir_fn, *vec);
                let sv = self.load_as_i64(ir_fn, *start);
                let ev = self.load_as_i64(ir_fn, *end);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_slice_from_vec(ptr {vp}, i64 {sv}, i64 {ev})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SliceFromSlice {
                dst,
                slice,
                start,
                end,
            } => {
                let sp = self.load_local(ir_fn, *slice);
                let sv = self.load_as_i64(ir_fn, *start);
                let ev = self.load_as_i64(ir_fn, *end);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_slice_from_slice(ptr {sp}, i64 {sv}, i64 {ev})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SliceLen { dst, slice } => {
                let sp = self.load_local(ir_fn, *slice);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call i64 @gob_slice_len(ptr {sp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SliceGetRaw {
                dst,
                slice,
                index,
                elem_ty,
                ..
            } => {
                let sp = self.load_local(ir_fn, *slice);
                let idx = self.load_as_i64(ir_fn, *index);
                if let Some(pod_sid) = gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty) {
                    let pod = gobln_ir::pod_vec_elem_layout(
                        &self.ir.structs,
                        pod_sid,
                        gobln_ir::PodTarget::Native64,
                    )
                    .expect("pod layout");
                    let nl = self.layouts.structs[pod_sid.0 as usize].clone();
                    let sl = self.ir.structs[pod_sid.0 as usize].clone();
                    let len_p = self.tmp();
                    let len = self.tmp();
                    let oob = self.tmp();
                    let l_trap = self.tmp();
                    let l_ok = self.tmp();
                    let (trap_l, ok_l) = (&l_trap[1..], &l_ok[1..]);
                    let _ = writeln!(self.out, "  {len_p} = getelementptr i8, ptr {sp}, i64 24");
                    let _ = writeln!(self.out, "  {len} = load i64, ptr {len_p}, align 8");
                    let _ = writeln!(self.out, "  {oob} = icmp uge i64 {idx}, {len}");
                    let _ = writeln!(self.out, "  br i1 {oob}, label %{trap_l}, label %{ok_l}");
                    let _ = writeln!(self.out, "{trap_l}:");
                    let _ = writeln!(self.out, "  call void @llvm.trap()");
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{ok_l}:");
                    let dp = self.tmp();
                    let data = self.tmp();
                    let off = self.tmp();
                    let ep = self.tmp();
                    let _ = writeln!(self.out, "  {dp} = getelementptr i8, ptr {sp}, i64 16");
                    let _ = writeln!(self.out, "  {data} = load ptr, ptr {dp}, align 8");
                    let _ = writeln!(self.out, "  {off} = mul i64 {idx}, {}", pod.stride);
                    let _ = writeln!(self.out, "  {ep} = getelementptr i8, ptr {data}, i64 {off}");
                    let p = self.tmp();
                    let sz_p = self.tmp();
                    let payload_p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {p} = call noalias ptr @gob_alloc_uninit(i64 {})",
                        nl.total_size
                    );
                    let _ = writeln!(self.out, "  store i64 1, ptr {p}");
                    let _ = writeln!(self.out, "  {sz_p} = getelementptr i8, ptr {p}, i64 8");
                    let _ = writeln!(self.out, "  store i64 {}, ptr {sz_p}", nl.total_size);
                    let _ = writeln!(
                        self.out,
                        "  {payload_p} = getelementptr i8, ptr {p}, i64 16"
                    );
                    for (fi, f) in sl.fields.iter().enumerate() {
                        let fv = self.load_mem_at(&ep, pod.field_offsets[fi] as u64, f.ty);
                        self.store_mem_at(&payload_p, pod.field_offsets[fi] as u64, f.ty, &fv);
                    }
                    self.store_local(ir_fn, *dst, &p);
                } else if let Some(sw) = static_scalar_vec_width(*elem_ty) {
                    // Direct non-RC scalar slice read: skip `backing_vec -> meta` chase and call.
                    let is_null = self.tmp();
                    let l_trap = self.tmp();
                    let l_chk = self.tmp();
                    let l_ok = self.tmp();
                    let (trap_l, chk_l, ok_l) = (&l_trap[1..], &l_chk[1..], &l_ok[1..]);
                    let _ = writeln!(self.out, "  {is_null} = icmp eq ptr {sp}, null");
                    let _ = writeln!(self.out, "  br i1 {is_null}, label %{trap_l}, label %{chk_l}");
                    let _ = writeln!(self.out, "{chk_l}:");
                    let len_p = self.tmp();
                    let len = self.tmp();
                    let oob = self.tmp();
                    let _ = writeln!(self.out, "  {len_p} = getelementptr i8, ptr {sp}, i64 24");
                    let _ = writeln!(self.out, "  {len} = load i64, ptr {len_p}, align 8");
                    let _ = writeln!(self.out, "  {oob} = icmp uge i64 {idx}, {len}");
                    let _ = writeln!(self.out, "  br i1 {oob}, label %{trap_l}, label %{ok_l}");
                    let _ = writeln!(self.out, "{trap_l}:");
                    let _ = writeln!(self.out, "  call void @llvm.trap()");
                    let _ = writeln!(self.out, "  unreachable");
                    let _ = writeln!(self.out, "{ok_l}:");
                    let dp = self.tmp();
                    let data = self.tmp();
                    let ep = self.tmp();
                    let et = sw.llvm_elem_ty();
                    let al = sw.align();
                    let _ = writeln!(self.out, "  {dp} = getelementptr i8, ptr {sp}, i64 16");
                    let _ = writeln!(self.out, "  {data} = load ptr, ptr {dp}, align 8");
                    let _ = writeln!(
                        self.out,
                        "  {ep} = getelementptr {et}, ptr {data}, i64 {idx}"
                    );
                    let raw = match sw {
                        StaticVecScalarWidth::OneByte => {
                            let v1 = self.tmp();
                            let v1z = self.tmp();
                            let _ = writeln!(self.out, "  {v1} = load i8, ptr {ep}, align {al}");
                            let _ = writeln!(self.out, "  {v1z} = zext i8 {v1} to i64");
                            v1z
                        }
                        StaticVecScalarWidth::FourBytes => {
                            let v4 = self.tmp();
                            let v4z = self.tmp();
                            let _ =
                                writeln!(self.out, "  {v4} = load i32, ptr {ep}, align {al}");
                            let _ = writeln!(self.out, "  {v4z} = zext i32 {v4} to i64");
                            v4z
                        }
                        StaticVecScalarWidth::EightBytes => {
                            let v8 = self.tmp();
                            let _ =
                                writeln!(self.out, "  {v8} = load i64, ptr {ep}, align {al}");
                            v8
                        }
                    };
                    let v = self.unpack_from_i64(&raw, *elem_ty);
                    self.store_local(ir_fn, *dst, &v);
                } else {
                    let raw = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {raw} = call i64 @gob_slice_get_raw(ptr {sp}, i64 {idx})"
                    );
                    let v = self.unpack_from_i64(&raw, *elem_ty);
                    self.store_local(ir_fn, *dst, &v);
                }
            }
            IrInst::SliceGetOpt {
                dst,
                slice,
                index,
                elem_ty,
                opt_enum_id,
                ..
            } => {
                let sp = self.load_local(ir_fn, *slice);
                let idx = self.load_as_i64(ir_fn, *index);
                let len = self.tmp();
                let ge0 = self.tmp();
                let ltl = self.tmp();
                let inb = self.tmp();
                let _ = writeln!(self.out, "  {len} = call i64 @gob_slice_len(ptr {sp})");
                let _ = writeln!(self.out, "  {ge0} = icmp sge i64 {idx}, 0");
                let _ = writeln!(self.out, "  {ltl} = icmp slt i64 {idx}, {len}");
                let _ = writeln!(self.out, "  {inb} = and i1 {ge0}, {ltl}");
                let ok_lbl = self.tmp();
                let no_lbl = self.tmp();
                let done_lbl = self.tmp();
                let (ok_l, no_l, done_l) = (&ok_lbl[1..], &no_lbl[1..], &done_lbl[1..]);
                let _ = writeln!(self.out, "  br i1 {inb}, label %{ok_l}, label %{no_l}");
                let _ = writeln!(self.out, "{ok_l}:");
                let ev = if let Some(pod_sid) =
                    gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty)
                {
                    let pod = gobln_ir::pod_vec_elem_layout(
                        &self.ir.structs,
                        pod_sid,
                        gobln_ir::PodTarget::Native64,
                    )
                    .expect("pod layout");
                    let nl = self.layouts.structs[pod_sid.0 as usize].clone();
                    let sl = self.ir.structs[pod_sid.0 as usize].clone();
                    let dp = self.tmp();
                    let data = self.tmp();
                    let off = self.tmp();
                    let ep = self.tmp();
                    let _ = writeln!(self.out, "  {dp} = getelementptr i8, ptr {sp}, i64 16");
                    let _ = writeln!(self.out, "  {data} = load ptr, ptr {dp}, align 8");
                    let _ = writeln!(self.out, "  {off} = mul i64 {idx}, {}", pod.stride);
                    let _ = writeln!(self.out, "  {ep} = getelementptr i8, ptr {data}, i64 {off}");
                    let p = self.tmp();
                    let sz_p = self.tmp();
                    let payload_p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {p} = call noalias ptr @gob_alloc_uninit(i64 {})",
                        nl.total_size
                    );
                    let _ = writeln!(self.out, "  store i64 1, ptr {p}");
                    let _ = writeln!(self.out, "  {sz_p} = getelementptr i8, ptr {p}, i64 8");
                    let _ = writeln!(self.out, "  store i64 {}, ptr {sz_p}", nl.total_size);
                    let _ = writeln!(
                        self.out,
                        "  {payload_p} = getelementptr i8, ptr {p}, i64 16"
                    );
                    for (fi, f) in sl.fields.iter().enumerate() {
                        let fv = self.load_mem_at(&ep, pod.field_offsets[fi] as u64, f.ty);
                        self.store_mem_at(&payload_p, pod.field_offsets[fi] as u64, f.ty, &fv);
                    }
                    p
                } else {
                    let raw = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {raw} = call i64 @gob_slice_get_raw(ptr {sp}, i64 {idx})"
                    );
                    let ev = self.unpack_from_i64(&raw, *elem_ty);
                    if is_rc_or_inline_array(*elem_ty) {
                        let _ = writeln!(self.out, "  call void @gob_rc_inc(ptr {ev})");
                    }
                    ev
                };
                let some_v =
                    self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_SOME, Some((&ev, *elem_ty)));
                self.store_local(ir_fn, *dst, &some_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{no_l}:");
                let none_v = self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_NONE, None);
                self.store_local(ir_fn, *dst, &none_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{done_l}:");
            }
            IrInst::SliceToVec {
                dst,
                slice,
                elem_ty,
            } => {
                let sp = self.load_local(ir_fn, *slice);
                let is_rc = i32::from(
                    is_rc_or_inline_array(*elem_ty)
                        && gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty).is_none(),
                );
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_slice_to_vec(ptr {sp}, i32 {is_rc})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SliceViewAlloc { dst } => {
                let stk = format!("%slice_stk_{}", dst.0);
                let _ = writeln!(self.out, "  store i64 -1, ptr {stk}, align 8");
                self.store_local(ir_fn, *dst, &stk);
            }
            IrInst::SliceViewSet {
                view,
                src,
                start,
                len,
                from_slice,
            } => {
                let vp = self.load_local(ir_fn, *view);
                let sp = self.load_local(ir_fn, *src);
                let sv = self.load_as_i64(ir_fn, *start);
                let lv = self.load_as_i64(ir_fn, *len);
                let fs = i32::from(*from_slice);
                let _ = writeln!(
                    self.out,
                    "  call void @gob_slice_view_set(ptr {vp}, ptr {sp}, i64 {sv}, i64 {lv}, i32 {fs})"
                );
            }

            // ===== Deque[T] =====
            IrInst::DequeNew { dst, elem_ty } => {
                let esz = native_vec_elem_meta(
                    *elem_ty,
                    &self.ir.structs,
                    &self.ir.enums,
                    &self.ir.inline_arrays,
                );
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_deque_new(i64 {esz})");
                match elem_ty {
                    IrType::StructPtr(sid)
                        if !self.ir.structs[sid.0 as usize].is_closure_env
                            && self.struct_has_rc_fields(*sid) =>
                    {
                        let _ = writeln!(
                            self.out,
                            "  call void @gob_deque_set_drop_fn(ptr {t}, ptr @__gob_drop_struct_{})",
                            sid.0
                        );
                    }
                    IrType::EnumPtr(eid) if self.enum_has_rc_payloads(*eid) => {
                        let _ = writeln!(
                            self.out,
                            "  call void @gob_deque_set_drop_fn(ptr {t}, ptr @__gob_drop_enum_{})",
                            eid.0
                        );
                    }
                    IrType::InlineArray(aid)
                        if gobln_ir::inline_array_elem_needs_drop(*aid, &self.ir.inline_arrays) =>
                    {
                        let _ = writeln!(
                            self.out,
                            "  call void @gob_deque_set_drop_fn(ptr {t}, ptr @__gob_drop_array_{})",
                            aid.0
                        );
                    }
                    _ => {}
                }
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::DequeLen { dst, deque } => {
                let dp = self.load_local(ir_fn, *deque);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call i64 @gob_deque_len(ptr {dp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::DequePush {
                dst,
                deque,
                val,
                elem_ty,
                front,
            } => {
                let dp = self.load_local(ir_fn, *deque);
                let vv = self.load_local(ir_fn, *val);
                let p = self.pack_to_i64(&vv, *elem_ty);
                let f_flag = i32::from(*front);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_deque_push64(ptr {dp}, i64 {p}, i32 {f_flag})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::DequePop {
                dst,
                deque,
                elem_ty,
                front,
                tuple_sid,
                opt_enum_id,
            } => {
                let dp = self.load_local(ir_fn, *deque);
                let ov = self.tmp();
                let oh = self.tmp();
                let _ = writeln!(self.out, "  {ov} = alloca i64, align 8");
                let _ = writeln!(self.out, "  {oh} = alloca i32, align 4");
                let f_flag = i32::from(*front);
                let nd = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {nd} = call ptr @gob_deque_pop64(ptr {dp}, i32 {f_flag}, ptr {ov}, ptr {oh})"
                );
                let opt_val = self.emit_pop_option(&ov, &oh, *elem_ty, *opt_enum_id);
                let tup = self.emit_pair_struct(
                    *tuple_sid,
                    &nd,
                    IrType::DequePtr,
                    &opt_val,
                    IrType::EnumPtr(*opt_enum_id),
                );
                self.store_local(ir_fn, *dst, &tup);
            }
            IrInst::DequeGetRaw {
                dst,
                deque,
                index,
                elem_ty,
                ..
            } => {
                let dp = self.load_local(ir_fn, *deque);
                let idx = self.load_as_i64(ir_fn, *index);
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_deque_get_raw(ptr {dp}, i64 {idx})"
                );
                let ev = self.unpack_from_i64(&raw, *elem_ty);
                self.store_local(ir_fn, *dst, &ev);
            }
            IrInst::DequeGetOpt {
                dst,
                deque,
                index,
                elem_ty,
                opt_enum_id,
                ..
            } => {
                let dp = self.load_local(ir_fn, *deque);
                let idx = self.load_as_i64(ir_fn, *index);
                let len = self.tmp();
                let ge0 = self.tmp();
                let ltl = self.tmp();
                let inb = self.tmp();
                let _ = writeln!(self.out, "  {len} = call i64 @gob_deque_len(ptr {dp})");
                let _ = writeln!(self.out, "  {ge0} = icmp sge i64 {idx}, 0");
                let _ = writeln!(self.out, "  {ltl} = icmp slt i64 {idx}, {len}");
                let _ = writeln!(self.out, "  {inb} = and i1 {ge0}, {ltl}");
                let ok_lbl = self.tmp();
                let no_lbl = self.tmp();
                let done_lbl = self.tmp();
                let (ok_l, no_l, done_l) = (&ok_lbl[1..], &no_lbl[1..], &done_lbl[1..]);
                let _ = writeln!(self.out, "  br i1 {inb}, label %{ok_l}, label %{no_l}");
                let _ = writeln!(self.out, "{ok_l}:");
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_deque_get_raw(ptr {dp}, i64 {idx})"
                );
                let ev = self.unpack_from_i64(&raw, *elem_ty);
                if is_rc_or_inline_array(*elem_ty) {
                    let _ = writeln!(self.out, "  call void @gob_rc_inc(ptr {ev})");
                }
                let some_v =
                    self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_SOME, Some((&ev, *elem_ty)));
                self.store_local(ir_fn, *dst, &some_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{no_l}:");
                let none_v = self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_NONE, None);
                self.store_local(ir_fn, *dst, &none_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{done_l}:");
            }

            // ===== Map[K, V] / Set[T] =====
            IrInst::MapNew {
                dst,
                key_is_str,
                key_ty,
                val_ty,
                hash_fn,
                eq_fn,
            } => {
                let (kk, hf_i64, ef_i64) = if let (Some(hf), Some(ef)) = (hash_fn, eq_fn) {
                    let hname = self.thunk_names[&(*hf, true)].clone();
                    let ename = self.thunk_names[&(*ef, true)].clone();
                    let ht = self.tmp();
                    let et = self.tmp();
                    let _ = writeln!(self.out, "  {ht} = ptrtoint ptr {hname} to i64");
                    let _ = writeln!(self.out, "  {et} = ptrtoint ptr {ename} to i64");
                    (2i64, ht, et)
                } else if *key_is_str {
                    (1i64, "0".to_string(), "0".to_string())
                } else {
                    (0i64, "0".to_string(), "0".to_string())
                };
                let (k_tag, k_drop) = self.native_map_rc_tag_and_drop(*key_ty);
                let (v_tag, v_drop) = self.native_map_rc_tag_and_drop(*val_ty);
                let kk_meta = kk | (k_tag << 8) | (v_tag << 16);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_map_new(i64 {kk_meta}, i64 {hf_i64}, i64 {ef_i64})"
                );
                if k_drop != "null" || v_drop != "null" {
                    let _ = writeln!(
                        self.out,
                        "  call void @gob_map_set_drop_fns(ptr {t}, ptr {k_drop}, ptr {v_drop})"
                    );
                }
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::MapLen { dst, map } => {
                let mp = self.load_local(ir_fn, *map);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call i64 @gob_map_len(ptr {mp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::MapInsert {
                dst,
                map,
                key,
                val,
                key_ty,
                val_ty,
            } => {
                let mp = self.load_local(ir_fn, *map);
                let kv = self.load_local(ir_fn, *key);
                let kp = self.pack_to_i64(&kv, *key_ty);
                let vp = if *val_ty == IrType::Unit {
                    "0".to_string()
                } else {
                    let vv = self.load_local(ir_fn, *val);
                    self.pack_to_i64(&vv, *val_ty)
                };
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_map_insert(ptr {mp}, i64 {kp}, i64 {vp})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::MapGet {
                dst,
                map,
                key,
                key_ty,
                val_ty,
                opt_enum_id,
            } => {
                let mp = self.load_local(ir_fn, *map);
                let kv = self.load_local(ir_fn, *key);
                let kp = self.pack_to_i64(&kv, *key_ty);
                let slot = self.tmp();
                let found = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {slot} = call i64 @gob_map_find_slot(ptr {mp}, i64 {kp})"
                );
                let _ = writeln!(self.out, "  {found} = icmp sge i64 {slot}, 0");
                let ok_lbl = self.tmp();
                let no_lbl = self.tmp();
                let done_lbl = self.tmp();
                let (ok_l, no_l, done_l) = (&ok_lbl[1..], &no_lbl[1..], &done_lbl[1..]);
                let _ = writeln!(self.out, "  br i1 {found}, label %{ok_l}, label %{no_l}");
                let _ = writeln!(self.out, "{ok_l}:");
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_map_entry_val(ptr {mp}, i64 {slot})"
                );
                let vv = self.unpack_from_i64(&raw, *val_ty);
                if is_rc_or_inline_array(*val_ty) {
                    let _ = writeln!(self.out, "  call void @gob_rc_inc(ptr {vv})");
                }
                let some_v =
                    self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_SOME, Some((&vv, *val_ty)));
                self.store_local(ir_fn, *dst, &some_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{no_l}:");
                let none_v = self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_NONE, None);
                self.store_local(ir_fn, *dst, &none_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{done_l}:");
            }
            IrInst::MapContains {
                dst,
                map,
                key,
                key_ty,
            } => {
                let mp = self.load_local(ir_fn, *map);
                let kv = self.load_local(ir_fn, *key);
                let kp = self.pack_to_i64(&kv, *key_ty);
                let slot = self.tmp();
                let c = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {slot} = call i64 @gob_map_find_slot(ptr {mp}, i64 {kp})"
                );
                let _ = writeln!(self.out, "  {c} = icmp sge i64 {slot}, 0");
                self.store_local(ir_fn, *dst, &c);
            }
            IrInst::MapRemove {
                dst,
                map,
                key,
                key_ty,
            } => {
                let mp = self.load_local(ir_fn, *map);
                let kv = self.load_local(ir_fn, *key);
                let kp = self.pack_to_i64(&kv, *key_ty);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_map_remove(ptr {mp}, i64 {kp})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::MapKeys { dst, map, key_ty } => {
                let mp = self.load_local(ir_fn, *map);
                let esz = native_vec_elem_meta(
                    *key_ty,
                    &self.ir.structs,
                    &self.ir.enums,
                    &self.ir.inline_arrays,
                );
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_map_keys_or_vals(ptr {mp}, i32 0, i64 {esz})"
                );
                self.emit_set_vec_drop_fn(&t, *key_ty);
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::MapValues { dst, map, val_ty } => {
                let mp = self.load_local(ir_fn, *map);
                let esz = native_vec_elem_meta(
                    *val_ty,
                    &self.ir.structs,
                    &self.ir.enums,
                    &self.ir.inline_arrays,
                );
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_map_keys_or_vals(ptr {mp}, i32 1, i64 {esz})"
                );
                self.emit_set_vec_drop_fn(&t, *val_ty);
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::MapUsedEntries { dst, map } => {
                let mp = self.load_local(ir_fn, *map);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call i64 @gob_map_used_entries(ptr {mp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::MapEntryLive { dst, map, slot } => {
                let mp = self.load_local(ir_fn, *map);
                let sl = self.load_as_i64(ir_fn, *slot);
                let r = self.tmp();
                let c = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {r} = call i32 @gob_map_entry_live(ptr {mp}, i64 {sl})"
                );
                let _ = writeln!(self.out, "  {c} = icmp ne i32 {r}, 0");
                self.store_local(ir_fn, *dst, &c);
            }
            IrInst::MapEntryKey {
                dst,
                map,
                slot,
                key_ty,
            } => {
                let mp = self.load_local(ir_fn, *map);
                let sl = self.load_as_i64(ir_fn, *slot);
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_map_entry_key(ptr {mp}, i64 {sl})"
                );
                let v = self.unpack_from_i64(&raw, *key_ty);
                self.store_local(ir_fn, *dst, &v);
            }
            IrInst::MapEntryVal {
                dst,
                map,
                slot,
                val_ty,
            } => {
                let mp = self.load_local(ir_fn, *map);
                let sl = self.load_as_i64(ir_fn, *slot);
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_map_entry_val(ptr {mp}, i64 {sl})"
                );
                let v = self.unpack_from_i64(&raw, *val_ty);
                self.store_local(ir_fn, *dst, &v);
            }

            // ===== SortedMap[K, V] =====
            IrInst::SortedMapNew {
                dst,
                key_is_str,
                key_ty,
                val_ty,
                cmp_fn,
            } => {
                let (kk, cf_i64) = if let Some(cf) = cmp_fn {
                    let cname = self.thunk_names[&(*cf, true)].clone();
                    let ct = self.tmp();
                    let _ = writeln!(self.out, "  {ct} = ptrtoint ptr {cname} to i64");
                    (2i64, ct)
                } else if *key_is_str {
                    (1i64, "0".to_string())
                } else {
                    (0i64, "0".to_string())
                };
                let (k_tag, k_drop) = self.native_map_rc_tag_and_drop(*key_ty);
                let (v_tag, v_drop) = self.native_map_rc_tag_and_drop(*val_ty);
                let kk_meta = kk | (k_tag << 8) | (v_tag << 16);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_smap_new(i64 {kk_meta}, i64 {cf_i64})"
                );
                if k_drop != "null" || v_drop != "null" {
                    let _ = writeln!(
                        self.out,
                        "  call void @gob_smap_set_drop_fns(ptr {t}, ptr {k_drop}, ptr {v_drop})"
                    );
                }
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SortedMapLen { dst, map } => {
                let mp = self.load_local(ir_fn, *map);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call i64 @gob_smap_len(ptr {mp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SortedMapInsert {
                dst,
                map,
                key,
                val,
                key_ty,
                val_ty,
            } => {
                let mp = self.load_local(ir_fn, *map);
                let kv = self.load_local(ir_fn, *key);
                let kp = self.pack_to_i64(&kv, *key_ty);
                let vv = self.load_local(ir_fn, *val);
                let vp = self.pack_to_i64(&vv, *val_ty);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_smap_insert(ptr {mp}, i64 {kp}, i64 {vp})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SortedMapGet {
                dst,
                map,
                key,
                key_ty,
                val_ty,
                opt_enum_id,
            } => {
                let mp = self.load_local(ir_fn, *map);
                let kv = self.load_local(ir_fn, *key);
                let kp = self.pack_to_i64(&kv, *key_ty);
                let pos = self.tmp();
                let found = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {pos} = call i64 @gob_smap_bsearch(ptr {mp}, i64 {kp})"
                );
                let _ = writeln!(self.out, "  {found} = icmp sge i64 {pos}, 0");
                let ok_lbl = self.tmp();
                let no_lbl = self.tmp();
                let done_lbl = self.tmp();
                let (ok_l, no_l, done_l) = (&ok_lbl[1..], &no_lbl[1..], &done_lbl[1..]);
                let _ = writeln!(self.out, "  br i1 {found}, label %{ok_l}, label %{no_l}");
                let _ = writeln!(self.out, "{ok_l}:");
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_smap_entry_val(ptr {mp}, i64 {pos})"
                );
                let vv = self.unpack_from_i64(&raw, *val_ty);
                if is_rc_or_inline_array(*val_ty) {
                    let _ = writeln!(self.out, "  call void @gob_rc_inc(ptr {vv})");
                }
                let some_v =
                    self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_SOME, Some((&vv, *val_ty)));
                self.store_local(ir_fn, *dst, &some_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{no_l}:");
                let none_v = self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_NONE, None);
                self.store_local(ir_fn, *dst, &none_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{done_l}:");
            }
            IrInst::SortedMapMinKey {
                dst,
                map,
                key_ty,
                opt_enum_id,
            } => {
                let mp = self.load_local(ir_fn, *map);
                let len = self.tmp();
                let has = self.tmp();
                let _ = writeln!(self.out, "  {len} = call i64 @gob_smap_len(ptr {mp})");
                let _ = writeln!(self.out, "  {has} = icmp sgt i64 {len}, 0");
                let ok_lbl = self.tmp();
                let no_lbl = self.tmp();
                let done_lbl = self.tmp();
                let (ok_l, no_l, done_l) = (&ok_lbl[1..], &no_lbl[1..], &done_lbl[1..]);
                let _ = writeln!(self.out, "  br i1 {has}, label %{ok_l}, label %{no_l}");
                let _ = writeln!(self.out, "{ok_l}:");
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_smap_entry_key(ptr {mp}, i64 0)"
                );
                let kv = self.unpack_from_i64(&raw, *key_ty);
                if is_rc_or_inline_array(*key_ty) {
                    let _ = writeln!(self.out, "  call void @gob_rc_inc(ptr {kv})");
                }
                let some_v =
                    self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_SOME, Some((&kv, *key_ty)));
                self.store_local(ir_fn, *dst, &some_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{no_l}:");
                let none_v = self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_NONE, None);
                self.store_local(ir_fn, *dst, &none_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{done_l}:");
            }
            IrInst::SortedMapKeys { dst, map, key_ty } => {
                let mp = self.load_local(ir_fn, *map);
                let esz = native_vec_elem_meta(
                    *key_ty,
                    &self.ir.structs,
                    &self.ir.enums,
                    &self.ir.inline_arrays,
                );
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_smap_keys(ptr {mp}, i64 {esz})"
                );
                self.emit_set_vec_drop_fn(&t, *key_ty);
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SortedMapEntryKey {
                dst,
                map,
                idx,
                key_ty,
            } => {
                let mp = self.load_local(ir_fn, *map);
                let i = self.load_as_i64(ir_fn, *idx);
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_smap_entry_key(ptr {mp}, i64 {i})"
                );
                let v = self.unpack_from_i64(&raw, *key_ty);
                self.store_local(ir_fn, *dst, &v);
            }
            IrInst::SortedMapEntryVal {
                dst,
                map,
                idx,
                val_ty,
            } => {
                let mp = self.load_local(ir_fn, *map);
                let i = self.load_as_i64(ir_fn, *idx);
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_smap_entry_val(ptr {mp}, i64 {i})"
                );
                let v = self.unpack_from_i64(&raw, *val_ty);
                self.store_local(ir_fn, *dst, &v);
            }

            // ===== Heap[T], Grid[T], BitSet =====
            IrInst::HeapNew { dst, elem_ty } => {
                // Heap always stores 8-byte slots in Vec layout for uniform I64 comparisons,
                // while retaining the upper-32-bit RC element tag and optional drop_fn.
                let meta = native_vec_elem_meta(
                    *elem_ty,
                    &self.ir.structs,
                    &self.ir.enums,
                    &self.ir.inline_arrays,
                );
                let tagged = 8i64 | (meta & !0xFFFF_FFFFi64);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_vec_new(i64 {tagged}, i64 8)"
                );
                self.emit_set_vec_drop_fn(&t, *elem_ty);
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::HeapLen { dst, heap } => {
                let hp = self.load_local(ir_fn, *heap);
                let t = self.emit_vec_len_inline(&hp, false);
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::HeapPush {
                dst,
                heap,
                val,
                elem_ty,
            } => {
                let hp = self.load_local(ir_fn, *heap);
                let vv = self.load_local(ir_fn, *val);
                let p = if *elem_ty == IrType::I32 {
                    let t = self.tmp();
                    let _ = writeln!(self.out, "  {t} = sext i32 {vv} to i64");
                    t
                } else {
                    self.pack_to_i64(&vv, *elem_ty)
                };
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_heap_push(ptr {hp}, i64 {p})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::HeapPeek {
                dst,
                heap,
                elem_ty,
                opt_enum_id,
            } => {
                let hp = self.load_local(ir_fn, *heap);
                let len = self.emit_vec_len_inline(&hp, false);
                let has = self.tmp();
                let _ = writeln!(self.out, "  {has} = icmp sgt i64 {len}, 0");
                let ok_lbl = self.tmp();
                let no_lbl = self.tmp();
                let done_lbl = self.tmp();
                let (ok_l, no_l, done_l) = (&ok_lbl[1..], &no_lbl[1..], &done_lbl[1..]);
                let _ = writeln!(self.out, "  br i1 {has}, label %{ok_l}, label %{no_l}");
                let _ = writeln!(self.out, "{ok_l}:");
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_vec_get_raw(ptr {hp}, i64 0)"
                );
                let ev = self.unpack_from_i64(&raw, *elem_ty);
                if *elem_ty == IrType::FnPtr {
                    let ep = self.tmp();
                    let _ = writeln!(self.out, "  {ep} = extractvalue {{ ptr, ptr }} {ev}, 1");
                    self.emit_inline_rc_inc(&ep);
                } else if is_rc_or_inline_array(*elem_ty) {
                    self.emit_inline_rc_inc(&ev);
                }
                let some_v =
                    self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_SOME, Some((&ev, *elem_ty)));
                self.store_local(ir_fn, *dst, &some_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{no_l}:");
                let none_v = self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_NONE, None);
                self.store_local(ir_fn, *dst, &none_v);
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{done_l}:");
            }
            IrInst::HeapPop {
                dst,
                heap,
                elem_ty,
                tuple_sid,
                opt_enum_id,
            } => {
                let hp = self.load_local(ir_fn, *heap);
                let ov = self.tmp();
                let oh = self.tmp();
                let _ = writeln!(self.out, "  {ov} = alloca i64, align 8");
                let _ = writeln!(self.out, "  {oh} = alloca i32, align 4");
                let nh = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {nh} = call ptr @gob_heap_pop(ptr {hp}, ptr {ov}, ptr {oh})"
                );
                let opt_val = self.emit_pop_option(&ov, &oh, *elem_ty, *opt_enum_id);
                let tup = self.emit_pair_struct(
                    *tuple_sid,
                    &nh,
                    IrType::HeapPtr,
                    &opt_val,
                    IrType::EnumPtr(*opt_enum_id),
                );
                self.store_local(ir_fn, *dst, &tup);
            }
            IrInst::GridNew {
                dst,
                width,
                height,
                fill,
                elem_ty,
            } => {
                let w = self.load_as_i64(ir_fn, *width);
                let h = self.load_as_i64(ir_fn, *height);
                let fv = self.load_local(ir_fn, *fill);
                let fp = self.pack_to_i64(&fv, *elem_ty);
                let base_esz = native_size(*elem_ty).max(4) as i64;
                // Grid keeps POD structs boxed (never hits Vec[POD] inline-stride paths),
                // so tag boxed POD structs as Simple RC (tag = 1) instead of tag = 0.
                let tagged = if gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty).is_some()
                {
                    base_esz | ((0i64 + 1) << 32)
                } else {
                    let meta = native_vec_elem_meta(
                        *elem_ty,
                        &self.ir.structs,
                        &self.ir.enums,
                        &self.ir.inline_arrays,
                    );
                    base_esz | (meta & !0xFFFF_FFFFi64)
                };
                let drop_fn = match *elem_ty {
                    IrType::StructPtr(sid)
                        if !self.ir.structs[sid.0 as usize].is_closure_env
                            && gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty)
                                .is_none()
                            && self.struct_has_rc_fields(sid) =>
                    {
                        format!("@__gob_drop_struct_{}", sid.0)
                    }
                    IrType::EnumPtr(eid) if self.enum_has_rc_payloads(eid) => {
                        format!("@__gob_drop_enum_{}", eid.0)
                    }
                    IrType::InlineArray(aid)
                        if gobln_ir::inline_array_elem_needs_drop(aid, &self.ir.inline_arrays) =>
                    {
                        format!("@__gob_drop_array_{}", aid.0)
                    }
                    _ => "null".to_string(),
                };
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_grid_new(i64 {w}, i64 {h}, i64 {fp}, i64 {tagged}, ptr {drop_fn})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::GridWidth { dst, grid } => {
                let gp = self.load_local(ir_fn, *grid);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call i64 @gob_grid_width(ptr {gp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::GridHeight { dst, grid } => {
                let gp = self.load_local(ir_fn, *grid);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call i64 @gob_grid_height(ptr {gp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::GridGet {
                dst,
                grid,
                x,
                y,
                elem_ty,
                opt_enum_id,
            } => {
                let gp = self.load_local(ir_fn, *grid);
                let xv = self.load_as_i64(ir_fn, *x);
                let yv = self.load_as_i64(ir_fn, *y);
                let ov = self.tmp();
                let _ = writeln!(self.out, "  {ov} = alloca i64, align 8");
                let ok = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {ok} = call i32 @gob_grid_get(ptr {gp}, i64 {xv}, i64 {yv}, ptr {ov})"
                );
                let res_ty = if self.layouts.enums[opt_enum_id.0 as usize].is_unit_only {
                    "i32"
                } else {
                    "ptr"
                };
                let res_slot = self.tmp();
                let _ = writeln!(self.out, "  {res_slot} = alloca {res_ty}, align 8");
                let cond = self.tmp();
                let _ = writeln!(self.out, "  {cond} = icmp ne i32 {ok}, 0");
                let ok_lbl = self.tmp();
                let no_lbl = self.tmp();
                let done_lbl = self.tmp();
                let (ok_l, no_l, done_l) = (&ok_lbl[1..], &no_lbl[1..], &done_lbl[1..]);
                let _ = writeln!(self.out, "  br i1 {cond}, label %{ok_l}, label %{no_l}");
                let _ = writeln!(self.out, "{ok_l}:");
                let raw = self.tmp();
                let _ = writeln!(self.out, "  {raw} = load i64, ptr {ov}");
                let ev = self.unpack_from_i64(&raw, *elem_ty);
                if is_rc_or_inline_array(*elem_ty) {
                    self.emit_inline_rc_inc(&ev);
                }
                let some_v =
                    self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_SOME, Some((&ev, *elem_ty)));
                let _ = writeln!(self.out, "  store {res_ty} {some_v}, ptr {res_slot}");
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{no_l}:");
                let none_v = self.emit_alloc_enum(*opt_enum_id, OPTION_TAG_NONE, None);
                let _ = writeln!(self.out, "  store {res_ty} {none_v}, ptr {res_slot}");
                let _ = writeln!(self.out, "  br label %{done_l}");
                let _ = writeln!(self.out, "{done_l}:");
                let out = self.tmp();
                let _ = writeln!(self.out, "  {out} = load {res_ty}, ptr {res_slot}");
                self.store_local(ir_fn, *dst, &out);
            }
            IrInst::GridGetRaw {
                dst,
                grid,
                index,
                elem_ty,
            } => {
                let gp = self.load_local(ir_fn, *grid);
                let iv = self.load_as_i64(ir_fn, *index);
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_grid_get_raw(ptr {gp}, i64 {iv})"
                );
                let unpacked = self.unpack_from_i64(&raw, *elem_ty);
                self.store_local(ir_fn, *dst, &unpacked);
            }
            IrInst::GridSet {
                dst,
                grid,
                x,
                y,
                val,
                elem_ty,
            } => {
                let gp = self.load_local(ir_fn, *grid);
                let xv = self.load_as_i64(ir_fn, *x);
                let yv = self.load_as_i64(ir_fn, *y);
                let vv = self.load_local(ir_fn, *val);
                let vp = self.pack_to_i64(&vv, *elem_ty);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_grid_set(ptr {gp}, i64 {xv}, i64 {yv}, i64 {vp})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::BitSetNew { dst } => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_bitset_new()");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::BitSetInsert { dst, bs, bit } => {
                let bp = self.load_local(ir_fn, *bs);
                let bv = self.load_as_i64(ir_fn, *bit);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_bitset_mutate(ptr {bp}, i64 {bv}, i32 1)"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::BitSetRemove { dst, bs, bit } => {
                let bp = self.load_local(ir_fn, *bs);
                let bv = self.load_as_i64(ir_fn, *bit);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_bitset_mutate(ptr {bp}, i64 {bv}, i32 0)"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::BitSetContains { dst, bs, bit } => {
                let bp = self.load_local(ir_fn, *bs);
                let bv = self.load_as_i64(ir_fn, *bit);
                let r = self.tmp();
                let c = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {r} = call i32 @gob_bitset_contains(ptr {bp}, i64 {bv})"
                );
                let _ = writeln!(self.out, "  {c} = icmp ne i32 {r}, 0");
                self.store_local(ir_fn, *dst, &c);
            }
            IrInst::BitSetLen { dst, bs } => {
                let bp = self.load_local(ir_fn, *bs);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call i64 @gob_bitset_len(ptr {bp})");
                self.store_local(ir_fn, *dst, &t);
            }

            // ===== Perceus / FBIP Precise Reference Counting =====
            IrInst::RcInc { ptr } => {
                if stack_promotable.contains_key(ptr) {
                    return; // Stack-promoted SROA object needs zero RC ops!
                }
                let p = self.load_local(ir_fn, *ptr);
                if ir_fn.locals[ptr.0 as usize] == IrType::FnPtr {
                    let ep = self.tmp();
                    let _ = writeln!(self.out, "  {ep} = extractvalue {{ ptr, ptr }} {p}, 1");
                    self.emit_inline_rc_inc(&ep);
                } else {
                    self.emit_inline_rc_inc(&p);
                }
            }
            IrInst::RcDec { ptr, kind } => {
                if stack_promotable.contains_key(ptr) {
                    return; // Stack-promoted SROA object needs zero RC ops!
                }
                let p = self.load_local(ir_fn, *ptr);
                let ty = ir_fn.locals[ptr.0 as usize];
                if ty == IrType::FnPtr {
                    let ep = self.tmp();
                    let _ = writeln!(self.out, "  {ep} = extractvalue {{ ptr, ptr }} {p}, 1");
                    let slow_call = format!("call void @gob_rc_dec(ptr {ep}, i32 9)");
                    self.emit_inline_rc_dec_with_slow(&ep, &slow_call);
                } else if let IrType::StructPtr(sid) = ty
                    && self.ir.structs[sid.0 as usize].is_closure_env
                {
                    let slow_call = format!("call void @gob_rc_dec(ptr {p}, i32 9)");
                    self.emit_inline_rc_dec_with_slow(&p, &slow_call);
                } else if let IrType::StructPtr(sid) = ty
                    && self.struct_has_rc_fields(sid)
                {
                    let slow_call = format!("call void @__gob_drop_struct_{}(ptr {p})", sid.0);
                    self.emit_inline_rc_dec_with_slow(&p, &slow_call);
                } else if let IrType::EnumPtr(eid) = ty
                    && self.enum_has_rc_payloads(eid)
                {
                    let slow_call = format!("call void @__gob_drop_enum_{}(ptr {p})", eid.0);
                    self.emit_inline_rc_dec_with_slow(&p, &slow_call);
                } else if let IrType::InlineArray(aid) = ty {
                    if gobln_ir::inline_array_elem_needs_drop(aid, &self.ir.inline_arrays) {
                        let slow_call = format!("call void @__gob_drop_array_{}(ptr {p})", aid.0);
                        self.emit_inline_rc_dec_with_slow(&p, &slow_call);
                    } else {
                        let _ = self.emit_inline_rc_dec_simple(&p);
                    }
                } else {
                    let k = rc_kind_code(*kind);
                    if k == 0 {
                        let _ = self.emit_inline_rc_dec_simple(&p);
                    } else {
                        let slow_call = format!("call void @gob_rc_dec(ptr {p}, i32 {k})");
                        self.emit_inline_rc_dec_with_slow(&p, &slow_call);
                    }
                }
            }
            IrInst::RcIsUnique { dst, ptr } => {
                let p = self.load_local(ir_fn, *ptr);
                let rc = self.tmp();
                let c = self.tmp();
                let _ = writeln!(self.out, "  {rc} = load i64, ptr {p}");
                let _ = writeln!(self.out, "  {c} = icmp eq i64 {rc}, 1");
                self.store_local(ir_fn, *dst, &c);
            }

            // ===== Tier 2 Fat Closures =====
            IrInst::FnMake { dst, func } => {
                let thunk = self.closure_thunk_names[func].clone();
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = insertvalue {{ ptr, ptr }} zeroinitializer, ptr {thunk}, 0"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::ClosureMake { dst, func, env } => {
                let sym = self.fn_sym(*func);
                let ep = self.load_local(ir_fn, *env);
                let t1 = self.tmp();
                let t2 = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t1} = insertvalue {{ ptr, ptr }} undef, ptr {sym}, 0"
                );
                let _ = writeln!(
                    self.out,
                    "  {t2} = insertvalue {{ ptr, ptr }} {t1}, ptr {ep}, 1"
                );
                self.store_local(ir_fn, *dst, &t2);
            }
            IrInst::CallIndirect {
                dst,
                callee,
                args,
                arg_tys,
                ret_ty,
            } => {
                let cal = self.load_local(ir_fn, *callee);
                let code = self.tmp();
                let env = self.tmp();
                let _ = writeln!(self.out, "  {code} = extractvalue {{ ptr, ptr }} {cal}, 0");
                let _ = writeln!(self.out, "  {env} = extractvalue {{ ptr, ptr }} {cal}, 1");
                let mut call_args = vec![format!("ptr {env}")];
                for (&a, &aty) in args.iter().zip(arg_tys.iter()) {
                    if aty == IrType::Unit {
                        continue;
                    }
                    let av = self.load_local(ir_fn, a);
                    call_args.push(format!("{} {av}", llvm_ty(aty)));
                }
                let rt = llvm_ty(*ret_ty);
                if let Some(d) = dst
                    && *ret_ty != IrType::Unit
                {
                    let res = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {res} = call {rt} {code}({})",
                        call_args.join(", ")
                    );
                    self.store_local(ir_fn, *d, &res);
                } else {
                    let _ = writeln!(self.out, "  call {rt} {code}({})", call_args.join(", "));
                }
            }

            // ===== Direct Function Call =====
            IrInst::Call { dst, func, args } => {
                let target = &self.ir.functions[func.0 as usize];
                let callee = self.fn_sym(*func);
                let cc = self.fn_call_cc(*func);
                let mut call_args = Vec::new();
                for &a in args {
                    let aty = ir_fn.locals[a.0 as usize];
                    if aty == IrType::Unit {
                        continue;
                    }
                    let av = self.load_local(ir_fn, a);
                    call_args.push(format!("{} {av}", llvm_ty(aty)));
                }
                let rty = llvm_ty(target.ret_type);
                if target.ret_type == IrType::Unit {
                    let _ = writeln!(
                        self.out,
                        "  call {cc}void {callee}({})",
                        call_args.join(", ")
                    );
                } else {
                    let t = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {t} = call {cc}{rty} {callee}({})",
                        call_args.join(", ")
                    );
                    if let Some(d) = dst {
                        self.store_local(ir_fn, *d, &t);
                    }
                }
            }
            IrInst::CallMulti { dsts, func, args } => {
                let target = &self.ir.functions[func.0 as usize];
                let tys = target
                    .ret_multi_types(&self.ir.structs)
                    .expect("CallMulti target must have ret_multi");
                let callee = self.fn_sym(*func);
                let cc = self.fn_call_cc(*func);
                let mut call_args = Vec::new();
                for &a in args {
                    let aty = ir_fn.locals[a.0 as usize];
                    if aty == IrType::Unit {
                        continue;
                    }
                    let av = self.load_local(ir_fn, a);
                    call_args.push(format!("{} {av}", llvm_ty(aty)));
                }
                let parts: Vec<&str> = tys.iter().map(|&t| llvm_ty(t)).collect();
                let rty = format!("{{ {} }}", parts.join(", "));
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call {cc}{rty} {callee}({})",
                    call_args.join(", ")
                );
                for (i, &dst_id) in dsts.iter().enumerate() {
                    let ei = self.tmp();
                    let _ = writeln!(self.out, "  {ei} = extractvalue {rty} {t}, {i}");
                    self.store_local(ir_fn, dst_id, &ei);
                }
            }

            // ===== Algebraic Effect Dictionaries =====
            // Layout: [rc(+0), n_ops(+8), env_ptr(+16), env_drop_fn(+24), op_0(+32), ...]
            IrInst::EffectDictNew {
                dst,
                env_ptr,
                op_funcs,
            } => {
                let total_size = 32 + 8 * op_funcs.len() as u64;
                let p = self.tmp();
                let _ = writeln!(self.out, "  {p} = call ptr @gob_alloc(i64 {total_size})");
                let _ = writeln!(self.out, "  store i64 1, ptr {p}");
                let np = self.tmp();
                let _ = writeln!(self.out, "  {np} = getelementptr i8, ptr {p}, i64 8");
                let _ = writeln!(self.out, "  store i64 {}, ptr {np}", op_funcs.len());
                let ep_slot = self.tmp();
                let _ = writeln!(self.out, "  {ep_slot} = getelementptr i8, ptr {p}, i64 16");
                let df_slot = self.tmp();
                let _ = writeln!(self.out, "  {df_slot} = getelementptr i8, ptr {p}, i64 24");
                if let Some(ep) = env_ptr {
                    let ep_ty = ir_fn.locals[ep.0 as usize];
                    debug_assert!(
                        matches!(ep_ty, IrType::StructPtr(sid) if !self.ir.structs[sid.0 as usize].is_closure_env),
                        "EffectDictNew env_ptr must be a non-closure-env StructPtr, found {ep_ty:?}"
                    );
                    let ev = self.load_local(ir_fn, *ep);
                    let _ = writeln!(self.out, "  store ptr {ev}, ptr {ep_slot}");
                    if let IrType::StructPtr(sid) = ep_ty
                        && !self.ir.structs[sid.0 as usize].is_closure_env
                        && self.struct_has_rc_fields(sid)
                    {
                        let _ = writeln!(
                            self.out,
                            "  store ptr @__gob_drop_struct_{}, ptr {df_slot}",
                            sid.0
                        );
                    } else {
                        let _ = writeln!(self.out, "  store ptr null, ptr {df_slot}");
                    }
                } else {
                    let _ = writeln!(self.out, "  store ptr null, ptr {ep_slot}");
                    let _ = writeln!(self.out, "  store ptr null, ptr {df_slot}");
                }
                for (i, &of) in op_funcs.iter().enumerate() {
                    let tname = self.thunk_names[&(of, false)].clone();
                    let sp = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {sp} = getelementptr i8, ptr {p}, i64 {}",
                        32 + 8 * i as u64
                    );
                    let _ = writeln!(self.out, "  store ptr {tname}, ptr {sp}");
                }
                self.store_local(ir_fn, *dst, &p);
            }
            IrInst::EffectCall {
                dst,
                dict,
                op_idx,
                args,
                arg_tys,
                ret_ty,
            } => {
                let dp = self.load_local(ir_fn, *dict);
                let ep_slot = self.tmp();
                let ep_ptr = self.tmp();
                let ep_i64 = self.tmp();
                let _ = writeln!(self.out, "  {ep_slot} = getelementptr i8, ptr {dp}, i64 16");
                let _ = writeln!(self.out, "  {ep_ptr} = load ptr, ptr {ep_slot}");
                let _ = writeln!(self.out, "  {ep_i64} = ptrtoint ptr {ep_ptr} to i64");
                let mut call_args = vec![format!("i64 {ep_i64}")];
                let mut fn_arg_slot = 0usize;
                for (&a, &aty) in args.iter().zip(arg_tys.iter()) {
                    if aty == IrType::Unit {
                        continue;
                    }
                    let av = self.load_local(ir_fn, a);
                    let p = if aty == IrType::FnPtr {
                        let slot = format!("%_eff_fn_arg_{fn_arg_slot}");
                        fn_arg_slot += 1;
                        let _ = writeln!(self.out, "  store {{ ptr, ptr }} {av}, ptr {slot}");
                        let t = self.tmp();
                        let _ = writeln!(self.out, "  {t} = ptrtoint ptr {slot} to i64");
                        t
                    } else {
                        self.pack_to_i64(&av, aty)
                    };
                    call_args.push(format!("i64 {p}"));
                }
                let fp_slot = self.tmp();
                let fn_ptr = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {fp_slot} = getelementptr i8, ptr {dp}, i64 {}",
                    32 + 8 * (*op_idx as u64)
                );
                let _ = writeln!(self.out, "  {fn_ptr} = load ptr, ptr {fp_slot}");
                let raw_ret = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw_ret} = call i64 {fn_ptr}({})",
                    call_args.join(", ")
                );
                if *ret_ty != IrType::Unit
                    && let Some(d) = dst
                {
                    let u = self.unpack_from_i64(&raw_ret, *ret_ty);
                    self.store_local(ir_fn, *d, &u);
                }
            }

            // ===== Native Direct-Style Host I/O =====
            IrInst::HostCall {
                dst,
                op,
                args,
                aux_enum_id,
                aux_struct_id,
            } => {
                self.emit_host_call(ir_fn, *op, args, *dst, *aux_enum_id, *aux_struct_id);
            }

            // ===== C ABI `extern "C"` Call (with `CRepr` struct conversion) =====
            IrInst::ExternCall {
                dst,
                extern_idx,
                args,
            } => {
                let ef = self.ir.extern_fns[*extern_idx as usize].clone();
                let mut call_args = Vec::new();
                let mut ai = 0usize;
                for &pty in &ef.params {
                    if pty == IrType::Unit {
                        continue;
                    }
                    let av = self.load_local(ir_fn, args[ai]);
                    ai += 1;
                    match pty {
                        IrType::StructPtr(sid)
                            if self.layouts.structs[sid.0 as usize].is_c_repr =>
                        {
                            let cval = self.pack_gobln_to_crepr(sid, &av);
                            call_args.push(format!("{} {cval}", Self::crepr_ty_name(sid)));
                        }
                        IrType::Bool => {
                            let b8 = self.tmp();
                            let _ = writeln!(self.out, "  {b8} = zext i1 {av} to i8");
                            call_args.push(format!("i8 {b8}"));
                        }
                        _ => {
                            call_args.push(format!("{} {av}", llvm_ty(pty)));
                        }
                    }
                }
                let ret_c_ty = self.c_abi_ty(ef.ret_type);
                if ef.ret_type == IrType::Unit {
                    let _ = writeln!(
                        self.out,
                        "  call void @{}({})",
                        ef.name,
                        call_args.join(", ")
                    );
                } else {
                    let raw = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {raw} = call {ret_c_ty} @{}({})",
                        ef.name,
                        call_args.join(", ")
                    );
                    if let Some(d) = dst {
                        match ef.ret_type {
                            IrType::StructPtr(sid)
                                if self.layouts.structs[sid.0 as usize].is_c_repr =>
                            {
                                let gptr = self.unpack_crepr_to_gobln(sid, &raw);
                                self.store_local(ir_fn, *d, &gptr);
                            }
                            IrType::Bool => {
                                let b1 = self.tmp();
                                let _ = writeln!(self.out, "  {b1} = icmp ne i8 {raw}, 0");
                                self.store_local(ir_fn, *d, &b1);
                            }
                            _ => {
                                self.store_local(ir_fn, *d, &raw);
                            }
                        }
                    }
                }
            }

            // ===== Contract Violation Trap =====
            IrInst::ContractTrap { msg } => {
                let len = self.ir.strings[msg.0 as usize].len();
                let bp = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {bp} = getelementptr i8, ptr @.str.{}, i64 16",
                    msg.0
                );
                let _ = writeln!(
                    self.out,
                    "  call void @gob_contract_trap(ptr {bp}, i64 {len})"
                );
            }

            // ===== Phase 5: C ABI FFI Primitives =====
            IrInst::FfiStrToCStr { dst, s } => {
                let sp = self.load_local(ir_fn, *s);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_ffi_str_to_cstr(ptr {sp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::FfiFreeCStr { ptr } => {
                let p = self.load_local(ir_fn, *ptr);
                let _ = writeln!(self.out, "  call void @gob_ffi_free_cstr(ptr {p})");
            }
            IrInst::FfiVecDataPtr { dst, vec } => {
                let vp = self.load_local(ir_fn, *vec);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_vec_data_ptr(ptr {vp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::FfiOutPtr { dst, elem_ty } => {
                let sz = match *elem_ty {
                    IrType::StructPtr(sid) if self.layouts.structs[sid.0 as usize].is_c_repr => {
                        self.layouts.structs[sid.0 as usize].c_total_size
                    }
                    other => native_size(other).max(8),
                };
                let buf = self.tmp();
                let _ = writeln!(self.out, "  {buf} = alloca [{sz} x i8], align 16");
                let _ = writeln!(
                    self.out,
                    "  call void @llvm.memset.p0.i64(ptr {buf}, i8 0, i64 {sz}, i1 false)"
                );
                self.store_local(ir_fn, *dst, &buf);
            }
            IrInst::FfiReadOut { dst, buf, elem_ty } => {
                let bp = self.load_local(ir_fn, *buf);
                match *elem_ty {
                    IrType::StructPtr(sid) if self.layouts.structs[sid.0 as usize].is_c_repr => {
                        let cty = Self::crepr_ty_name(sid);
                        let cv = self.tmp();
                        let _ = writeln!(self.out, "  {cv} = load {cty}, ptr {bp}");
                        let gp = self.unpack_crepr_to_gobln(sid, &cv);
                        self.store_local(ir_fn, *dst, &gp);
                    }
                    IrType::Bool => {
                        let b8 = self.tmp();
                        let b1 = self.tmp();
                        let _ = writeln!(self.out, "  {b8} = load i8, ptr {bp}");
                        let _ = writeln!(self.out, "  {b1} = icmp ne i8 {b8}, 0");
                        self.store_local(ir_fn, *dst, &b1);
                    }
                    other => {
                        let v = self.load_mem_at(&bp, 0, other);
                        self.store_local(ir_fn, *dst, &v);
                    }
                }
            }
            IrInst::FfiManage {
                dst,
                raw_ptr,
                free_extern_idx,
            } => {
                let rp = self.load_local(ir_fn, *raw_ptr);
                let free_name = self.ir.extern_fns[*free_extern_idx as usize].name.clone();
                let fp = self.tmp();
                let t = self.tmp();
                let _ = writeln!(self.out, "  {fp} = ptrtoint ptr @{free_name} to i64");
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_ffi_manage(ptr {rp}, i64 {fp})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::FfiManagedRaw { dst, managed } => {
                let mp = self.load_local(ir_fn, *managed);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_ffi_managed_raw(ptr {mp})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::FfiPtrIsNull { dst, ptr } => {
                let p = self.load_local(ir_fn, *ptr);
                let c = self.tmp();
                let _ = writeln!(self.out, "  {c} = icmp eq ptr {p}, null");
                self.store_local(ir_fn, *dst, &c);
            }

            // ===== Phase 5: Multi-Threaded Structured Concurrency =====
            IrInst::AsyncAllCall {
                dst,
                fn_a,
                fn_b,
                ty_a,
                ty_b,
                tuple_sid,
            } => {
                let wa = self.async0_names[fn_a].clone();
                let wb = self.async0_names[fn_b].clone();
                let pa = self.tmp();
                let pb = self.tmp();
                let oa = self.tmp();
                let ob = self.tmp();
                let _ = writeln!(self.out, "  {pa} = ptrtoint ptr {wa} to i64");
                let _ = writeln!(self.out, "  {pb} = ptrtoint ptr {wb} to i64");
                let _ = writeln!(self.out, "  {oa} = alloca i64, align 8");
                let _ = writeln!(self.out, "  {ob} = alloca i64, align 8");
                let _ = writeln!(
                    self.out,
                    "  call void @gob_async_all(i64 {pa}, i64 {pb}, ptr {oa}, ptr {ob})"
                );
                let ra = self.tmp();
                let rb = self.tmp();
                let _ = writeln!(self.out, "  {ra} = load i64, ptr {oa}");
                let _ = writeln!(self.out, "  {rb} = load i64, ptr {ob}");
                let va = self.unpack_from_i64(&ra, *ty_a);
                let vb = self.unpack_from_i64(&rb, *ty_b);
                let tup = self.emit_pair_struct(*tuple_sid, &va, *ty_a, &vb, *ty_b);
                self.store_local(ir_fn, *dst, &tup);
            }
            IrInst::AsyncRaceCall {
                dst,
                fn_a,
                fn_b,
                ret_ty,
            } => {
                let wa = self.async0_names[fn_a].clone();
                let wb = self.async0_names[fn_b].clone();
                let pa = self.tmp();
                let pb = self.tmp();
                let raw = self.tmp();
                let _ = writeln!(self.out, "  {pa} = ptrtoint ptr {wa} to i64");
                let _ = writeln!(self.out, "  {pb} = ptrtoint ptr {wb} to i64");
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_async_race(i64 {pa}, i64 {pb})"
                );
                if *ret_ty != IrType::Unit
                    && let Some(d) = dst
                {
                    let u = self.unpack_from_i64(&raw, *ret_ty);
                    self.store_local(ir_fn, *d, &u);
                }
            }
            IrInst::AsyncOffloadCall {
                dst,
                body_fn,
                env_ptr,
                ret_ty,
            } => {
                let w = self.async1_names[body_fn].clone();
                let pf = self.tmp();
                let _ = writeln!(self.out, "  {pf} = ptrtoint ptr {w} to i64");
                let env_i64 = if let Some(ep) = env_ptr {
                    let ev = self.load_local(ir_fn, *ep);
                    self.pack_to_i64(&ev, IrType::RawPtr)
                } else {
                    "0".to_string()
                };
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_async_offload(i64 {pf}, i64 {env_i64})"
                );
                if *ret_ty != IrType::Unit
                    && let Some(d) = dst
                {
                    let u = self.unpack_from_i64(&raw, *ret_ty);
                    self.store_local(ir_fn, *d, &u);
                }
            }
            IrInst::AsyncTimeoutCall {
                dst,
                ms,
                body_fn,
                env_ptr,
                inner_ty,
                opt_enum_id,
            } => {
                let w = self.async1_names[body_fn].clone();
                let pf = self.tmp();
                let _ = writeln!(self.out, "  {pf} = ptrtoint ptr {w} to i64");
                let msv = self.load_as_i64(ir_fn, *ms);
                let env_i64 = if let Some(ep) = env_ptr {
                    let ev = self.load_local(ir_fn, *ep);
                    self.pack_to_i64(&ev, IrType::RawPtr)
                } else {
                    "0".to_string()
                };
                let ov = self.tmp();
                let oh = self.tmp();
                let _ = writeln!(self.out, "  {ov} = alloca i64, align 8");
                let _ = writeln!(self.out, "  {oh} = alloca i32, align 4");
                let ok = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {ok} = call i32 @gob_async_timeout(i64 {msv}, i64 {pf}, i64 {env_i64}, ptr {ov})"
                );
                let _ = writeln!(self.out, "  store i32 {ok}, ptr {oh}");
                let opt_v = self.emit_pop_option(&ov, &oh, *inner_ty, *opt_enum_id);
                self.store_local(ir_fn, *dst, &opt_v);
            }

            // ===== Optional Runtime Feature: Arbitrary-Precision BigInt (`"bigint"`) =====
            IrInst::BigIntFromI64 { dst, val } => {
                let v = self.load_local(ir_fn, *val);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_bigint_from_i64(i64 {v})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::BigIntFromU64 { dst, val } => {
                let v = self.load_local(ir_fn, *val);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_bigint_from_u64(i64 {v})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::BigIntToI64 {
                dst_ok,
                dst_val,
                src,
            } => {
                let s = self.load_local(ir_fn, *src);
                let slot = self.tmp();
                let _ = writeln!(self.out, "  {slot} = alloca i64, align 8");
                let _ = writeln!(self.out, "  store i64 0, ptr {slot}");
                let ok32 = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {ok32} = call i32 @gob_bigint_to_i64(ptr {s}, ptr {slot})"
                );
                let ok = self.tmp();
                let _ = writeln!(self.out, "  {ok} = icmp ne i32 {ok32}, 0");
                let v = self.tmp();
                let _ = writeln!(self.out, "  {v} = load i64, ptr {slot}");
                self.store_local(ir_fn, *dst_ok, &ok);
                self.store_local(ir_fn, *dst_val, &v);
            }
            IrInst::BigIntToU64 {
                dst_ok,
                dst_val,
                src,
            } => {
                let s = self.load_local(ir_fn, *src);
                let slot = self.tmp();
                let _ = writeln!(self.out, "  {slot} = alloca i64, align 8");
                let _ = writeln!(self.out, "  store i64 0, ptr {slot}");
                let ok32 = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {ok32} = call i32 @gob_bigint_to_u64(ptr {s}, ptr {slot})"
                );
                let ok = self.tmp();
                let _ = writeln!(self.out, "  {ok} = icmp ne i32 {ok32}, 0");
                let v = self.tmp();
                let _ = writeln!(self.out, "  {v} = load i64, ptr {slot}");
                self.store_local(ir_fn, *dst_ok, &ok);
                self.store_local(ir_fn, *dst_val, &v);
            }
            IrInst::BigIntToF64 { dst, src } => {
                let s = self.load_local(ir_fn, *src);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call double @gob_bigint_to_f64(ptr {s})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::BigIntUnary { dst, op, src } => {
                let s = self.load_local(ir_fn, *src);
                match op {
                    IrBigIntUnaryOp::Neg => {
                        let t = self.tmp();
                        let _ = writeln!(self.out, "  {t} = call ptr @gob_bigint_neg(ptr {s})");
                        self.store_local(ir_fn, *dst, &t);
                    }
                    IrBigIntUnaryOp::Abs => {
                        let t = self.tmp();
                        let _ = writeln!(self.out, "  {t} = call ptr @gob_bigint_abs(ptr {s})");
                        self.store_local(ir_fn, *dst, &t);
                    }
                    IrBigIntUnaryOp::BitLen => {
                        let t = self.tmp();
                        let _ = writeln!(self.out, "  {t} = call i64 @gob_bigint_bit_len(ptr {s})");
                        self.store_local(ir_fn, *dst, &t);
                    }
                    IrBigIntUnaryOp::Signum => {
                        let t = self.tmp();
                        let _ = writeln!(self.out, "  {t} = call i32 @gob_bigint_signum(ptr {s})");
                        self.store_local(ir_fn, *dst, &t);
                    }
                    IrBigIntUnaryOp::IsZero => {
                        let r = self.tmp();
                        let b = self.tmp();
                        let _ = writeln!(self.out, "  {r} = call i32 @gob_bigint_is_zero(ptr {s})");
                        let _ = writeln!(self.out, "  {b} = icmp ne i32 {r}, 0");
                        self.store_local(ir_fn, *dst, &b);
                    }
                    IrBigIntUnaryOp::Hash => {
                        let t = self.tmp();
                        let _ = writeln!(self.out, "  {t} = call i64 @gob_bigint_hash(ptr {s})");
                        self.store_local(ir_fn, *dst, &t);
                    }
                    IrBigIntUnaryOp::ToString => {
                        let t = self.tmp();
                        let _ =
                            writeln!(self.out, "  {t} = call ptr @gob_bigint_to_string(ptr {s})");
                        self.store_local(ir_fn, *dst, &t);
                    }
                }
            }
            IrInst::BigIntBinary { dst, op, lhs, rhs } => {
                let a = self.load_local(ir_fn, *lhs);
                let b = self.load_local(ir_fn, *rhs);
                match op {
                    IrBigIntBinaryOp::Add
                    | IrBigIntBinaryOp::Sub
                    | IrBigIntBinaryOp::Mul
                    | IrBigIntBinaryOp::Div
                    | IrBigIntBinaryOp::Rem
                    | IrBigIntBinaryOp::Gcd => {
                        let sym = match op {
                            IrBigIntBinaryOp::Add => "@gob_bigint_add",
                            IrBigIntBinaryOp::Sub => "@gob_bigint_sub",
                            IrBigIntBinaryOp::Mul => "@gob_bigint_mul",
                            IrBigIntBinaryOp::Div => "@gob_bigint_div",
                            IrBigIntBinaryOp::Rem => "@gob_bigint_rem",
                            IrBigIntBinaryOp::Gcd => "@gob_bigint_gcd",
                            _ => unreachable!(),
                        };
                        let t = self.tmp();
                        let _ = writeln!(self.out, "  {t} = call ptr {sym}(ptr {a}, ptr {b})");
                        self.store_local(ir_fn, *dst, &t);
                    }
                    IrBigIntBinaryOp::Eq => {
                        let r = self.tmp();
                        let eq = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {r} = call i32 @gob_bigint_eq(ptr {a}, ptr {b})"
                        );
                        let _ = writeln!(self.out, "  {eq} = icmp ne i32 {r}, 0");
                        self.store_local(ir_fn, *dst, &eq);
                    }
                    IrBigIntBinaryOp::Cmp => {
                        let t = self.tmp();
                        let _ = writeln!(
                            self.out,
                            "  {t} = call i64 @gob_bigint_cmp(ptr {a}, ptr {b})"
                        );
                        self.store_local(ir_fn, *dst, &t);
                    }
                }
            }
            IrInst::BigIntPow { dst, base, exp } => {
                let b = self.load_local(ir_fn, *base);
                let e = self.load_local(ir_fn, *exp);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_bigint_pow(ptr {b}, i32 {e})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::BigIntModPow {
                dst,
                base,
                exp,
                modulus,
            } => {
                let b = self.load_local(ir_fn, *base);
                let e = self.load_local(ir_fn, *exp);
                let m = self.load_local(ir_fn, *modulus);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_bigint_mod_pow(ptr {b}, ptr {e}, ptr {m})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::BigIntParseRadix {
                dst_err,
                dst_val,
                s,
                radix,
            } => {
                let sv = self.load_local(ir_fn, *s);
                let rv = self.load_local(ir_fn, *radix);
                let slot = self.tmp();
                let _ = writeln!(self.out, "  {slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {slot}");
                let err = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {err} = call i32 @gob_bigint_parse_radix(ptr {sv}, i32 {rv}, ptr {slot})"
                );
                let val = self.tmp();
                let _ = writeln!(self.out, "  {val} = load ptr, ptr {slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::RegexCompile {
                dst_err,
                dst_val,
                pattern,
            } => {
                let pv = self.load_local(ir_fn, *pattern);
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {val} = call ptr @gob_regex_compile(ptr {pv}, ptr {err_slot})"
                );
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::RegexIsMatch { dst, re, text } => {
                let rv = self.load_local(ir_fn, *re);
                let tv = self.load_local(ir_fn, *text);
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i32 @gob_regex_is_match(ptr {rv}, ptr {tv})"
                );
                let b = self.tmp();
                let _ = writeln!(self.out, "  {b} = icmp ne i32 {raw}, 0");
                self.store_local(ir_fn, *dst, &b);
            }
            IrInst::RegexFind {
                dst_found,
                dst_start,
                dst_end,
                re,
                text,
            } => {
                let rv = self.load_local(ir_fn, *re);
                let tv = self.load_local(ir_fn, *text);
                let s_slot = self.tmp();
                let e_slot = self.tmp();
                let _ = writeln!(self.out, "  {s_slot} = alloca i64, align 8");
                let _ = writeln!(self.out, "  {e_slot} = alloca i64, align 8");
                let _ = writeln!(self.out, "  store i64 0, ptr {s_slot}");
                let _ = writeln!(self.out, "  store i64 0, ptr {e_slot}");
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i32 @gob_regex_find(ptr {rv}, ptr {tv}, ptr {s_slot}, ptr {e_slot})"
                );
                let found = self.tmp();
                let _ = writeln!(self.out, "  {found} = icmp ne i32 {raw}, 0");
                let sv = self.tmp();
                let ev = self.tmp();
                let _ = writeln!(self.out, "  {sv} = load i64, ptr {s_slot}");
                let _ = writeln!(self.out, "  {ev} = load i64, ptr {e_slot}");
                self.store_local(ir_fn, *dst_found, &found);
                self.store_local(ir_fn, *dst_start, &sv);
                self.store_local(ir_fn, *dst_end, &ev);
            }
            IrInst::RegexFindAllPairs { dst, re, text } => {
                let rv = self.load_local(ir_fn, *re);
                let tv = self.load_local(ir_fn, *text);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_regex_find_all_pairs(ptr {rv}, ptr {tv})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::RegexCapturesFlat { dst, re, text } => {
                let rv = self.load_local(ir_fn, *re);
                let tv = self.load_local(ir_fn, *text);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_regex_captures_flat(ptr {rv}, ptr {tv})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::RegexCapturesAllFlat {
                dst_vec,
                dst_groups,
                re,
                text,
            } => {
                let rv = self.load_local(ir_fn, *re);
                let tv = self.load_local(ir_fn, *text);
                let g_slot = self.tmp();
                let _ = writeln!(self.out, "  {g_slot} = alloca i64, align 8");
                let _ = writeln!(self.out, "  store i64 0, ptr {g_slot}");
                let vec = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {vec} = call ptr @gob_regex_captures_all_flat(ptr {rv}, ptr {tv}, ptr {g_slot})"
                );
                let groups = self.tmp();
                let _ = writeln!(self.out, "  {groups} = load i64, ptr {g_slot}");
                self.store_local(ir_fn, *dst_vec, &vec);
                self.store_local(ir_fn, *dst_groups, &groups);
            }
            IrInst::RegexReplace { dst, re, text, rep } => {
                let rv = self.load_local(ir_fn, *re);
                let tv = self.load_local(ir_fn, *text);
                let pv = self.load_local(ir_fn, *rep);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_regex_replace(ptr {rv}, ptr {tv}, ptr {pv})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::RegexReplaceAll { dst, re, text, rep } => {
                let rv = self.load_local(ir_fn, *re);
                let tv = self.load_local(ir_fn, *text);
                let pv = self.load_local(ir_fn, *rep);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_regex_replace_all(ptr {rv}, ptr {tv}, ptr {pv})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::RegexSplit { dst, re, text } => {
                let rv = self.load_local(ir_fn, *re);
                let tv = self.load_local(ir_fn, *text);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_regex_split(ptr {rv}, ptr {tv})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::RegexEscape { dst, text } => {
                let tv = self.load_local(ir_fn, *text);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_regex_escape(ptr {tv})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::RegexSliceUtf8 {
                dst,
                text,
                start,
                end,
            } => {
                let tv = self.load_local(ir_fn, *text);
                let sv = self.load_local(ir_fn, *start);
                let ev = self.load_local(ir_fn, *end);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_regex_slice_utf8(ptr {tv}, i64 {sv}, i64 {ev})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SqliteOpenInMemory { dst_err, dst_val } => {
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {val} = call ptr @gob_sqlite_open_in_memory(ptr {err_slot})"
                );
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::SqliteOpen {
                dst_err,
                dst_val,
                path,
            }
            | IrInst::SqliteOpenCached {
                dst_err,
                dst_val,
                path,
            } => {
                let pv = self.load_local(ir_fn, *path);
                let sym = if matches!(inst, IrInst::SqliteOpenCached { .. }) {
                    "@gob_sqlite_open_cached"
                } else {
                    "@gob_sqlite_open"
                };
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {val} = call ptr {sym}(ptr {pv}, ptr {err_slot})"
                );
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::SqliteExecute {
                dst_err,
                dst_val,
                db,
                sql,
                params,
            } => {
                let dv = self.load_local(ir_fn, *db);
                let sv = self.load_local(ir_fn, *sql);
                let pv = self.load_local(ir_fn, *params);
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {val} = call i64 @gob_sqlite_execute(ptr {dv}, ptr {sv}, ptr {pv}, ptr {err_slot})"
                );
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::SqliteQuery {
                dst_err,
                dst_val,
                db,
                sql,
                params,
            } => {
                let dv = self.load_local(ir_fn, *db);
                let sv = self.load_local(ir_fn, *sql);
                let pv = self.load_local(ir_fn, *params);
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {val} = call ptr @gob_sqlite_query(ptr {dv}, ptr {sv}, ptr {pv}, ptr {err_slot})"
                );
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::SqliteTx {
                dst_err,
                dst_val,
                db,
                op,
            } => {
                let dv = self.load_local(ir_fn, *db);
                let sym = match op {
                    gobln_ir::IrDbTxOp::Begin => "@gob_sqlite_begin",
                    gobln_ir::IrDbTxOp::Commit => "@gob_sqlite_commit",
                    gobln_ir::IrDbTxOp::Rollback => "@gob_sqlite_rollback",
                };
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(self.out, "  {val} = call i64 {sym}(ptr {dv}, ptr {err_slot})");
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::SqliteClose { db } => {
                let dv = self.load_local(ir_fn, *db);
                let _ = writeln!(self.out, "  call void @gob_sqlite_close(ptr {dv})");
            }
            IrInst::PgConnect {
                dst_err,
                dst_val,
                dsn,
            }
            | IrInst::PgConnectCached {
                dst_err,
                dst_val,
                dsn,
            } => {
                let dv = self.load_local(ir_fn, *dsn);
                let sym = if matches!(inst, IrInst::PgConnectCached { .. }) {
                    "@gob_pg_connect_cached"
                } else {
                    "@gob_pg_connect"
                };
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {val} = call ptr {sym}(ptr {dv}, ptr {err_slot})"
                );
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::PgExecute {
                dst_err,
                dst_val,
                db,
                sql,
                params,
            } => {
                let dv = self.load_local(ir_fn, *db);
                let sv = self.load_local(ir_fn, *sql);
                let pv = self.load_local(ir_fn, *params);
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {val} = call i64 @gob_pg_execute(ptr {dv}, ptr {sv}, ptr {pv}, ptr {err_slot})"
                );
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::PgQuery {
                dst_err,
                dst_val,
                db,
                sql,
                params,
            } => {
                let dv = self.load_local(ir_fn, *db);
                let sv = self.load_local(ir_fn, *sql);
                let pv = self.load_local(ir_fn, *params);
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {val} = call ptr @gob_pg_query(ptr {dv}, ptr {sv}, ptr {pv}, ptr {err_slot})"
                );
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::PgTx {
                dst_err,
                dst_val,
                db,
                op,
            } => {
                let dv = self.load_local(ir_fn, *db);
                let sym = match op {
                    gobln_ir::IrDbTxOp::Begin => "@gob_pg_begin",
                    gobln_ir::IrDbTxOp::Commit => "@gob_pg_commit",
                    gobln_ir::IrDbTxOp::Rollback => "@gob_pg_rollback",
                };
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(self.out, "  {val} = call i64 {sym}(ptr {dv}, ptr {err_slot})");
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::PgClose { db } => {
                let dv = self.load_local(ir_fn, *db);
                let _ = writeln!(self.out, "  call void @gob_pg_close(ptr {dv})");
            }
            IrInst::HobCreate {
                dst_err,
                dst_val,
                cfg,
            } => {
                let cv = self.load_local(ir_fn, *cfg);
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {val} = call ptr @gob_hob_create(ptr {cv}, ptr {err_slot})"
                );
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::HobDestroy { h } => {
                let hv = self.load_local(ir_fn, *h);
                let _ = writeln!(self.out, "  call void @gob_hob_destroy(ptr {hv})");
            }
            IrInst::HobPollEvent {
                dst_err,
                dst_val,
                h,
                timeout_ms,
            } => {
                let hv = self.load_local(ir_fn, *h);
                let tv = self.load_local(ir_fn, *timeout_ms);
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {val} = call ptr @gob_hob_poll_event(ptr {hv}, i64 {tv}, ptr {err_slot})"
                );
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::HobSubmitFrame {
                dst_err,
                dst_val,
                h,
                frame,
            } => {
                let hv = self.load_local(ir_fn, *h);
                let fv = self.load_local(ir_fn, *frame);
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {val} = call i64 @gob_hob_submit_frame(ptr {hv}, ptr {fv}, ptr {err_slot})"
                );
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::HobMeasureText {
                dst_err,
                dst_val,
                h,
                text,
                font_size,
            } => {
                let hv = self.load_local(ir_fn, *h);
                let tv = self.load_local(ir_fn, *text);
                let sv = self.load_local(ir_fn, *font_size);
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {val} = call ptr @gob_hob_measure_text(ptr {hv}, ptr {tv}, double {sv}, ptr {err_slot})"
                );
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            IrInst::HobWake {
                dst_err,
                dst_val,
                h,
            } => {
                let hv = self.load_local(ir_fn, *h);
                let err_slot = self.tmp();
                let _ = writeln!(self.out, "  {err_slot} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {err_slot}");
                let val = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {val} = call i64 @gob_hob_wake(ptr {hv}, ptr {err_slot})"
                );
                let err = self.tmp();
                let _ = writeln!(self.out, "  {err} = load ptr, ptr {err_slot}");
                self.store_local(ir_fn, *dst_err, &err);
                self.store_local(ir_fn, *dst_val, &val);
            }
            // ===== SoaVec[T] (Phase 1) =====
            IrInst::SoaNew { dst, struct_id } => {
                let fields = &self.ir.structs[struct_id.0 as usize].fields;
                let ncols = fields.len() as i64;
                let sizes = match self.soa_entry_slots.get(&(inst as *const IrInst as usize)) {
                    Some(slot) => slot.clone(),
                    None => {
                        let slot = self.tmp();
                        let _ = writeln!(self.out, "  {slot} = alloca [{ncols} x i64], align 8");
                        slot
                    }
                };
                for (c, f) in fields.iter().enumerate() {
                    let sz = native_size(f.ty).max(1);
                    let p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {p} = getelementptr [{ncols} x i64], ptr {sizes}, i64 0, i64 {c}"
                    );
                    let _ = writeln!(self.out, "  store i64 {sz}, ptr {p}, align 8");
                }
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_soa_new(i64 {ncols}, ptr {sizes})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SoaWithCapacity {
                dst,
                struct_id,
                cap,
            } => {
                let fields = &self.ir.structs[struct_id.0 as usize].fields;
                let ncols = fields.len() as i64;
                let sizes = match self.soa_entry_slots.get(&(inst as *const IrInst as usize)) {
                    Some(slot) => slot.clone(),
                    None => {
                        let slot = self.tmp();
                        let _ = writeln!(self.out, "  {slot} = alloca [{ncols} x i64], align 8");
                        slot
                    }
                };
                for (c, f) in fields.iter().enumerate() {
                    let sz = native_size(f.ty).max(1);
                    let p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {p} = getelementptr [{ncols} x i64], ptr {sizes}, i64 0, i64 {c}"
                    );
                    let _ = writeln!(self.out, "  store i64 {sz}, ptr {p}, align 8");
                }
                let cap_v = self.load_as_i64(ir_fn, *cap);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_soa_with_capacity(i64 {ncols}, ptr {sizes}, i64 {cap_v})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SoaLen { dst, vec } => {
                let v = self.load_local(ir_fn, *vec);
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call i64 @gob_soa_len(ptr {v})");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SoaPush { dst, vec, vals } => {
                let v = self.load_local(ir_fn, *vec);
                let n = vals.len();
                let slot = match self.soa_entry_slots.get(&(inst as *const IrInst as usize)) {
                    Some(slot) => slot.clone(),
                    None => {
                        let slot = self.tmp();
                        let _ = writeln!(self.out, "  {slot} = alloca [{n} x i64], align 8");
                        slot
                    }
                };
                for (i, lid) in vals.iter().enumerate() {
                    let fty = ir_fn.locals[lid.0 as usize];
                    let raw = self.load_local(ir_fn, *lid);
                    let packed = self.pack_to_i64(&raw, fty);
                    let p = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {p} = getelementptr [{n} x i64], ptr {slot}, i64 0, i64 {i}"
                    );
                    let _ = writeln!(self.out, "  store i64 {packed}, ptr {p}, align 8");
                }
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_soa_push_value(ptr {v}, ptr {slot})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SoaSwapRemove { dst, vec, index } => {
                let v = self.load_local(ir_fn, *vec);
                let ix = self.load_as_i64(ir_fn, *index);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_soa_swap_remove(ptr {v}, i64 {ix})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SoaColGet {
                dst,
                vec,
                col,
                index,
                elem_ty,
            } => {
                let v = self.load_local(ir_fn, *vec);
                let ix = self.load_as_i64(ir_fn, *index);
                let raw = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {raw} = call i64 @gob_soa_col_get(ptr {v}, i64 {col}, i64 {ix})"
                );
                let val = self.unpack_from_i64(&raw, *elem_ty);
                self.store_local(ir_fn, *dst, &val);
            }
            IrInst::SoaColSet {
                dst,
                vec,
                col,
                index,
                val,
                elem_ty,
            } => {
                let v = self.load_local(ir_fn, *vec);
                let ix = self.load_as_i64(ir_fn, *index);
                let vv = self.load_local(ir_fn, *val);
                let packed = self.pack_to_i64(&vv, *elem_ty);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_soa_col_set(ptr {v}, i64 {col}, i64 {ix}, i64 {packed})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::SoaMapCol {
                dst,
                vec,
                dst_col,
                src_col,
                func,
                capture_args,
            } => {
                // FBIP write into the destination column requires a uniquely-owned header;
                // `gob_soa_ensure_unique` clones the columns when `rc != 1`, so `noalias` on
                // the outlined loop's column pointers is sound.
                let v0 = self.load_local(ir_fn, *vec);
                let v = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {v} = call ptr @gob_soa_ensure_unique(ptr {v0})"
                );
                let n = self.tmp();
                let _ = writeln!(self.out, "  {n} = call i64 @gob_soa_len(ptr {v})");
                let dp = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {dp} = call ptr @gob_soa_col_ptr(ptr {v}, i64 {dst_col})"
                );
                let sp = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {sp} = call ptr @gob_soa_col_ptr(ptr {v}, i64 {src_col})"
                );
                let mut arg_strs = vec![format!("i64 {n}"), format!("ptr {dp}"), format!("ptr {sp}")];
                for lid in capture_args.iter() {
                    let ty = ir_fn.locals[lid.0 as usize];
                    let lt = llvm_ty(ty);
                    let cv = self.load_local(ir_fn, *lid);
                    arg_strs.push(format!("{lt} {cv}"));
                }
                let fname = self.fn_sym(*func);
                let _ = writeln!(
                    self.out,
                    "  call fastcc void {fname}({})",
                    arg_strs.join(", ")
                );
                self.store_local(ir_fn, *dst, &v);
            }
            IrInst::SoaFusedMapCol {
                dst,
                dst_kind,
                dst_vec,
                dst_col: _,
                src_vecs,
                src_vec_kinds,
                cols,
                ranges,
                func,
                capture_args,
            } => {
                // Ensure `dst_vec` is uniquely owned before writing.
                let v0 = self.load_local(ir_fn, *dst_vec);
                let v_dst = self.tmp();
                let mut trip = match dst_kind {
                    gobln_ir::FusedBufKind::SoaCol => {
                        let _ = writeln!(
                            self.out,
                            "  {v_dst} = call ptr @gob_soa_ensure_unique(ptr {v0})"
                        );
                        let n = self.tmp();
                        let _ = writeln!(self.out, "  {n} = call i64 @gob_soa_len(ptr {v_dst})");
                        n
                    }
                    gobln_ir::FusedBufKind::VecBuf => {
                        let _ = writeln!(
                            self.out,
                            "  {v_dst} = call ptr @gob_vec_ensure_unique(ptr {v0}, i64 0)"
                        );
                        self.emit_vec_len_inline(&v_dst, true)
                    }
                };
                let mut vec_ptrs = Vec::with_capacity(1 + src_vecs.len());
                vec_ptrs.push(v_dst.clone());
                for (&sv, &kind) in src_vecs.iter().zip(src_vec_kinds.iter()) {
                    let svp = self.load_local(ir_fn, sv);
                    let slen = match kind {
                        gobln_ir::FusedBufKind::SoaCol => {
                            let n = self.tmp();
                            let _ = writeln!(self.out, "  {n} = call i64 @gob_soa_len(ptr {svp})");
                            n
                        }
                        gobln_ir::FusedBufKind::VecBuf => self.emit_vec_len_inline(&svp, true),
                    };
                    let is_lt = self.tmp();
                    let next_trip = self.tmp();
                    let _ = writeln!(self.out, "  {is_lt} = icmp slt i64 {slen}, {trip}");
                    let _ = writeln!(
                        self.out,
                        "  {next_trip} = select i1 {is_lt}, i64 {slen}, i64 {trip}"
                    );
                    trip = next_trip;
                    vec_ptrs.push(svp);
                }
                let mut range_start_vals = Vec::with_capacity(ranges.len());
                for &(st, en) in ranges {
                    let sv = self.load_local(ir_fn, st);
                    let ev = self.load_local(ir_fn, en);
                    let ok = self.tmp();
                    let diff = self.tmp();
                    let rlen = self.tmp();
                    let _ = writeln!(self.out, "  {ok} = icmp sgt i64 {ev}, {sv}");
                    let _ = writeln!(self.out, "  {diff} = sub i64 {ev}, {sv}");
                    let _ = writeln!(self.out, "  {rlen} = select i1 {ok}, i64 {diff}, i64 0");
                    let is_lt = self.tmp();
                    let next_trip = self.tmp();
                    let _ = writeln!(self.out, "  {is_lt} = icmp slt i64 {rlen}, {trip}");
                    let _ = writeln!(
                        self.out,
                        "  {next_trip} = select i1 {is_lt}, i64 {rlen}, i64 {trip}"
                    );
                    trip = next_trip;
                    range_start_vals.push(sv);
                }
                let mut arg_strs =
                    Vec::with_capacity(1 + cols.len() + ranges.len() + capture_args.len());
                arg_strs.push(format!("i64 {trip}"));
                for col in cols {
                    let base = &vec_ptrs[col.vec_slot as usize];
                    let cp = self.tmp();
                    match col.kind {
                        gobln_ir::FusedBufKind::SoaCol => {
                            let _ = writeln!(
                                self.out,
                                "  {cp} = call ptr @gob_soa_col_ptr(ptr {base}, i64 {})",
                                col.col_idx
                            );
                        }
                        gobln_ir::FusedBufKind::VecBuf => {
                            let _ = writeln!(self.out, "  {cp} = call ptr @gob_vec_data_ptr(ptr {base})");
                        }
                    }
                    arg_strs.push(format!("ptr {cp}"));
                }
                for sv in &range_start_vals {
                    arg_strs.push(format!("i64 {sv}"));
                }
                for lid in capture_args.iter() {
                    let ty = ir_fn.locals[lid.0 as usize];
                    let lt = llvm_ty(ty);
                    let cv = self.load_local(ir_fn, *lid);
                    arg_strs.push(format!("{lt} {cv}"));
                }
                let fname = self.fn_sym(*func);
                let _ = writeln!(
                    self.out,
                    "  call fastcc void {fname}({})",
                    arg_strs.join(", ")
                );
                self.store_local(ir_fn, *dst, &v_dst);
            }
            IrInst::SoaFusedFold {
                dst,
                src_vecs,
                src_vec_kinds,
                cols,
                ranges,
                init,
                func,
                capture_args,
                reassoc: _,
            } => {
                // Read-only reduction: no `ensure_unique` call is emitted.
                let mut vec_ptrs = Vec::with_capacity(src_vecs.len());
                let mut trip: Option<String> = None;
                for (&sv, &kind) in src_vecs.iter().zip(src_vec_kinds.iter()) {
                    let svp = self.load_local(ir_fn, sv);
                    let slen = match kind {
                        gobln_ir::FusedBufKind::SoaCol => {
                            let n = self.tmp();
                            let _ = writeln!(self.out, "  {n} = call i64 @gob_soa_len(ptr {svp})");
                            n
                        }
                        gobln_ir::FusedBufKind::VecBuf => self.emit_vec_len_inline(&svp, true),
                    };
                    trip = Some(match trip {
                        None => slen,
                        Some(prev) => {
                            let is_lt = self.tmp();
                            let next_trip = self.tmp();
                            let _ = writeln!(self.out, "  {is_lt} = icmp slt i64 {slen}, {prev}");
                            let _ = writeln!(
                                self.out,
                                "  {next_trip} = select i1 {is_lt}, i64 {slen}, i64 {prev}"
                            );
                            next_trip
                        }
                    });
                    vec_ptrs.push(svp);
                }
                let mut range_start_vals = Vec::with_capacity(ranges.len());
                for &(st, en) in ranges {
                    let sv = self.load_local(ir_fn, st);
                    let ev = self.load_local(ir_fn, en);
                    let ok = self.tmp();
                    let diff = self.tmp();
                    let rlen = self.tmp();
                    let _ = writeln!(self.out, "  {ok} = icmp sgt i64 {ev}, {sv}");
                    let _ = writeln!(self.out, "  {diff} = sub i64 {ev}, {sv}");
                    let _ = writeln!(self.out, "  {rlen} = select i1 {ok}, i64 {diff}, i64 0");
                    trip = Some(match trip {
                        None => rlen,
                        Some(prev) => {
                            let is_lt = self.tmp();
                            let next_trip = self.tmp();
                            let _ = writeln!(self.out, "  {is_lt} = icmp slt i64 {rlen}, {prev}");
                            let _ = writeln!(
                                self.out,
                                "  {next_trip} = select i1 {is_lt}, i64 {rlen}, i64 {prev}"
                            );
                            next_trip
                        }
                    });
                    range_start_vals.push(sv);
                }
                let trip = trip.unwrap_or_else(|| "0".to_string());
                let mut arg_strs =
                    Vec::with_capacity(2 + cols.len() + ranges.len() + capture_args.len());
                arg_strs.push(format!("i64 {trip}"));
                for col in cols {
                    let base = &vec_ptrs[col.vec_slot as usize];
                    let cp = self.tmp();
                    match col.kind {
                        gobln_ir::FusedBufKind::SoaCol => {
                            let _ = writeln!(
                                self.out,
                                "  {cp} = call ptr @gob_soa_col_ptr(ptr {base}, i64 {})",
                                col.col_idx
                            );
                        }
                        gobln_ir::FusedBufKind::VecBuf => {
                            let _ = writeln!(self.out, "  {cp} = call ptr @gob_vec_data_ptr(ptr {base})");
                        }
                    }
                    arg_strs.push(format!("ptr {cp}"));
                }
                for sv in &range_start_vals {
                    arg_strs.push(format!("i64 {sv}"));
                }
                let init_ty = llvm_ty(ir_fn.locals[init.0 as usize]);
                let init_v = self.load_local(ir_fn, *init);
                arg_strs.push(format!("{init_ty} {init_v}"));
                for lid in capture_args.iter() {
                    let ty = ir_fn.locals[lid.0 as usize];
                    let lt = llvm_ty(ty);
                    let cv = self.load_local(ir_fn, *lid);
                    arg_strs.push(format!("{lt} {cv}"));
                }
                let rty = llvm_ty(ir_fn.locals[dst.0 as usize]);
                let fname = self.fn_sym(*func);
                let res = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {res} = call fastcc {rty} {fname}({})",
                    arg_strs.join(", ")
                );
                self.store_local(ir_fn, *dst, &res);
            }
            IrInst::SoaColLoad {
                dst,
                ptr,
                index,
                elem_ty,
                is_vec_buf,
            } => {
                let bp = self.load_local(ir_fn, *ptr);
                let ix = self.load_as_i64(ir_fn, *index);
                if *is_vec_buf && *elem_ty == IrType::Bool {
                    // `Vec[bool]` stores 4-byte `i32` slots (not `i1`).
                    let ep = self.tmp();
                    let raw = self.tmp();
                    let val = self.tmp();
                    let _ = writeln!(self.out, "  {ep} = getelementptr i32, ptr {bp}, i64 {ix}");
                    let _ = writeln!(self.out, "  {raw} = load i32, ptr {ep}, align 4");
                    let _ = writeln!(self.out, "  {val} = icmp ne i32 {raw}, 0");
                    self.store_local(ir_fn, *dst, &val);
                } else {
                    let lt = llvm_ty(*elem_ty);
                    let al = native_align(*elem_ty);
                    let ep = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {ep} = getelementptr {lt}, ptr {bp}, i64 {ix}"
                    );
                    let val = self.tmp();
                    let _ = writeln!(self.out, "  {val} = load {lt}, ptr {ep}, align {al}");
                    self.store_local(ir_fn, *dst, &val);
                }
            }
            IrInst::SoaColStore {
                ptr,
                index,
                val,
                elem_ty,
                is_vec_buf,
            } => {
                let bp = self.load_local(ir_fn, *ptr);
                let ix = self.load_as_i64(ir_fn, *index);
                let vv = self.load_local(ir_fn, *val);
                if *is_vec_buf && *elem_ty == IrType::Bool {
                    // `Vec[bool]` stores 4-byte `i32` slots (not `i1`).
                    let ep = self.tmp();
                    let v32 = self.tmp();
                    let _ = writeln!(self.out, "  {ep} = getelementptr i32, ptr {bp}, i64 {ix}");
                    let _ = writeln!(self.out, "  {v32} = zext i1 {vv} to i32");
                    let _ = writeln!(self.out, "  store i32 {v32}, ptr {ep}, align 4");
                } else {
                    let lt = llvm_ty(*elem_ty);
                    let al = native_align(*elem_ty);
                    let ep = self.tmp();
                    let _ = writeln!(
                        self.out,
                        "  {ep} = getelementptr {lt}, ptr {bp}, i64 {ix}"
                    );
                    let _ = writeln!(self.out, "  store {lt} {vv}, ptr {ep}, align {al}");
                }
            }
            IrInst::IndexAddNuw { dst, lhs, rhs } => {
                let a = self.load_as_i64(ir_fn, *lhs);
                let b = self.load_as_i64(ir_fn, *rhs);
                let pre = self.ssa_locals.as_ref().and_then(|m| m.get(&dst.0).cloned());
                let t = match pre {
                    Some(n) => n,
                    None => self.tmp(),
                };
                let _ = writeln!(self.out, "  {t} = add nuw i64 {a}, {b}");
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::Fma { dst, a, b, c, ty } => {
                let av = self.load_local(ir_fn, *a);
                let bv = self.load_local(ir_fn, *b);
                let cv = self.load_local(ir_fn, *c);
                let lt = llvm_ty(*ty);
                let suffix = if *ty == IrType::F32 { "f32" } else { "f64" };
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call {lt} @llvm.fma.{suffix}({lt} {av}, {lt} {bv}, {lt} {cv})"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::Select {
                dst,
                cond,
                then_val,
                else_val,
                ty,
            } => {
                let cv = self.load_local(ir_fn, *cond);
                let tv = self.load_local(ir_fn, *then_val);
                let ev = self.load_local(ir_fn, *else_val);
                let lt = llvm_ty(*ty);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = select i1 {cv}, {lt} {tv}, {lt} {ev}"
                );
                self.store_local(ir_fn, *dst, &t);
            }
            IrInst::RsqrtApprox { dst, val, ty } => {
                // On x86_64 + f32, emit `fdiv arcp afn float 1.0, sqrt(val)` (no `reassoc`,
                // `contract`, or `fast` flags). Unlike scalar `@llvm.x86.sse.rsqrt.ss` (which
                // blocks LLVM's loop vectorizer), LLVM widens this cleanly to `vrsqrtps %ymm` +
                // 1 Newton-Raphson step on AVX/AVX2 targets and `rsqrtps %xmm` + NR1 on SSE2.
                // `f64` and non-x86_64 targets stay on strict `1.0 / sqrt(val)`.
                let vv = self.load_local(ir_fn, *val);
                let lt = llvm_ty(*ty);
                let suffix = if *ty == IrType::F32 { "f32" } else { "f64" };
                let sq = self.tmp();
                let t = self.tmp();
                let _ = writeln!(self.out, "  {sq} = call {lt} @llvm.sqrt.{suffix}({lt} {vv})");
                if *ty == IrType::F32 && is_x86_64_target() {
                    let _ = writeln!(self.out, "  {t} = fdiv arcp afn {lt} 1.0, {sq}");
                } else {
                    let _ = writeln!(self.out, "  {t} = fdiv {lt} 1.0, {sq}");
                }
                self.store_local(ir_fn, *dst, &t);
            }
        }
    }

    fn emit_pop_option(
        &mut self,
        ov_ptr: &str,
        oh_ptr: &str,
        elem_ty: IrType,
        opt_enum_id: EnumId,
    ) -> String {
        let res_slot = self.tmp();
        let res_ty = if self.layouts.enums[opt_enum_id.0 as usize].is_unit_only {
            "i32"
        } else {
            "ptr"
        };
        let _ = writeln!(self.out, "  {res_slot} = alloca {res_ty}, align 8");
        let has = self.tmp();
        let cond = self.tmp();
        let _ = writeln!(self.out, "  {has} = load i32, ptr {oh_ptr}");
        let _ = writeln!(self.out, "  {cond} = icmp ne i32 {has}, 0");
        let ok_lbl = self.tmp();
        let no_lbl = self.tmp();
        let done_lbl = self.tmp();
        let (ok_l, no_l, done_l) = (&ok_lbl[1..], &no_lbl[1..], &done_lbl[1..]);
        let _ = writeln!(self.out, "  br i1 {cond}, label %{ok_l}, label %{no_l}");
        let _ = writeln!(self.out, "{ok_l}:");
        let raw = self.tmp();
        let _ = writeln!(self.out, "  {raw} = load i64, ptr {ov_ptr}");
        let ev = self.unpack_from_i64(&raw, elem_ty);
        let some_v = self.emit_alloc_enum(opt_enum_id, OPTION_TAG_SOME, Some((&ev, elem_ty)));
        let _ = writeln!(self.out, "  store {res_ty} {some_v}, ptr {res_slot}");
        let _ = writeln!(self.out, "  br label %{done_l}");
        let _ = writeln!(self.out, "{no_l}:");
        let none_v = self.emit_alloc_enum(opt_enum_id, OPTION_TAG_NONE, None);
        let _ = writeln!(self.out, "  store {res_ty} {none_v}, ptr {res_slot}");
        let _ = writeln!(self.out, "  br label %{done_l}");
        let _ = writeln!(self.out, "{done_l}:");
        let out = self.tmp();
        let _ = writeln!(self.out, "  {out} = load {res_ty}, ptr {res_slot}");
        out
    }

    fn emit_pair_struct(
        &mut self,
        sid: StructId,
        a: &str,
        ta: IrType,
        b: &str,
        tb: IrType,
    ) -> String {
        let nl = self.layouts.structs[sid.0 as usize].clone();
        let p = self.tmp();
        let _ = writeln!(
            self.out,
            "  {p} = call ptr @gob_alloc(i64 {})",
            nl.total_size
        );
        let _ = writeln!(self.out, "  store i64 1, ptr {p}");
        let szp = self.tmp();
        let _ = writeln!(self.out, "  {szp} = getelementptr i8, ptr {p}, i64 8");
        let _ = writeln!(self.out, "  store i64 {}, ptr {szp}", nl.total_size);
        let mut fi = 0usize;
        if ta != IrType::Unit {
            self.store_mem_at(&p, nl.field_offsets[fi], ta, a);
            fi += 1;
        }
        if tb != IrType::Unit {
            self.store_mem_at(&p, nl.field_offsets[fi], tb, b);
        }
        p
    }

    fn pack_gobln_to_crepr(&mut self, sid: StructId, gob_ptr: &str) -> String {
        let nl = self.layouts.structs[sid.0 as usize].clone();
        let sl = self.ir.structs[sid.0 as usize].clone();
        let cty = Self::crepr_ty_name(sid);
        let mut cur = "undef".to_string();
        let mut ci = 0usize;
        for (idx, f) in sl.fields.iter().enumerate() {
            if f.ty == IrType::Unit {
                continue;
            }
            let fv = self.load_mem_at(gob_ptr, nl.field_offsets[idx], f.ty);
            let (fty_s, fval_s) = match f.ty {
                IrType::StructPtr(sub_sid)
                    if self.layouts.structs[sub_sid.0 as usize].is_c_repr =>
                {
                    (
                        Self::crepr_ty_name(sub_sid),
                        self.pack_gobln_to_crepr(sub_sid, &fv),
                    )
                }
                IrType::Bool => {
                    let b8 = self.tmp();
                    let _ = writeln!(self.out, "  {b8} = zext i1 {fv} to i8");
                    ("i8".to_string(), b8)
                }
                other => (llvm_ty(other).to_string(), fv),
            };
            let nxt = self.tmp();
            let _ = writeln!(
                self.out,
                "  {nxt} = insertvalue {cty} {cur}, {fty_s} {fval_s}, {ci}"
            );
            cur = nxt;
            ci += 1;
        }
        cur
    }

    fn unpack_crepr_to_gobln(&mut self, sid: StructId, cval: &str) -> String {
        let nl = self.layouts.structs[sid.0 as usize].clone();
        let sl = self.ir.structs[sid.0 as usize].clone();
        let cty = Self::crepr_ty_name(sid);
        let p = self.tmp();
        let _ = writeln!(
            self.out,
            "  {p} = call ptr @gob_alloc(i64 {})",
            nl.total_size
        );
        let _ = writeln!(self.out, "  store i64 1, ptr {p}");
        let szp = self.tmp();
        let _ = writeln!(self.out, "  {szp} = getelementptr i8, ptr {p}, i64 8");
        let _ = writeln!(self.out, "  store i64 {}, ptr {szp}", nl.total_size);
        let mut ci = 0usize;
        for (idx, f) in sl.fields.iter().enumerate() {
            if f.ty == IrType::Unit {
                continue;
            }
            let ext = self.tmp();
            let _ = writeln!(self.out, "  {ext} = extractvalue {cty} {cval}, {ci}");
            let gval = match f.ty {
                IrType::StructPtr(sub_sid)
                    if self.layouts.structs[sub_sid.0 as usize].is_c_repr =>
                {
                    self.unpack_crepr_to_gobln(sub_sid, &ext)
                }
                IrType::Bool => {
                    let b1 = self.tmp();
                    let _ = writeln!(self.out, "  {b1} = icmp ne i8 {ext}, 0");
                    b1
                }
                _ => ext,
            };
            self.store_mem_at(&p, nl.field_offsets[idx], f.ty, &gval);
            ci += 1;
        }
        p
    }

    fn emit_store_fs_raw_err(&mut self, eid: EnumId, ep: &str, okind: &str, eptr: &str) {
        let err_sid = match self.ir.enums[eid.0 as usize].variants[1].payloads[0].ty {
            IrType::StructPtr(s) => s,
            _ => panic!("Fs raw err payload must be StructPtr"),
        };
        let err_nl = self.layouts.structs[err_sid.0 as usize].clone();
        let err_p = self.tmp();
        let _ = writeln!(
            self.out,
            "  {err_p} = call noalias ptr @gob_alloc_uninit(i64 {})",
            err_nl.total_size
        );
        let _ = writeln!(self.out, "  store i64 1, ptr {err_p}");
        let esz_p = self.tmp();
        let _ = writeln!(self.out, "  {esz_p} = getelementptr i8, ptr {err_p}, i64 8");
        let _ = writeln!(self.out, "  store i64 {}, ptr {esz_p}", err_nl.total_size);
        let kind_v = self.tmp();
        let _ = writeln!(self.out, "  {kind_v} = load i32, ptr {okind}");
        self.store_mem_at(&err_p, err_nl.field_offsets[0], IrType::I32, &kind_v);
        self.store_mem_at(&err_p, err_nl.field_offsets[1], IrType::StringPtr, eptr);
        self.store_mem_at(ep, NATIVE_HDR_SIZE, IrType::StructPtr(err_sid), &err_p);
    }

    fn emit_host_call(
        &mut self,
        ir_fn: &IrFunction,
        op: HostOp,
        args: &[LocalId],
        dst: Option<LocalId>,
        aux_enum_id: Option<EnumId>,
        aux_struct_id: Option<StructId>,
    ) {
        match op {
            HostOp::ConsolePrint => {
                let s = self.load_local(ir_fn, args[0]);
                let _ = writeln!(self.out, "  call void @gob_console_print(ptr {s})");
            }
            HostOp::ConsolePrintln => {
                let s = self.load_local(ir_fn, args[0]);
                let _ = writeln!(self.out, "  call void @gob_console_println(ptr {s})");
            }
            HostOp::ConsoleEprint => {
                let s = self.load_local(ir_fn, args[0]);
                let _ = writeln!(self.out, "  call void @gob_console_eprint(ptr {s})");
            }
            HostOp::ConsoleEprintln => {
                let s = self.load_local(ir_fn, args[0]);
                let _ = writeln!(self.out, "  call void @gob_console_eprintln(ptr {s})");
            }
            HostOp::ConsoleReadLine => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_console_read_line()");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &t);
                }
            }
            HostOp::ConsoleReadLineOpt => {
                let s = self.tmp();
                let _ = writeln!(self.out, "  {s} = call ptr @gob_console_read_line_opt()");
                let eid = aux_enum_id.expect("Option[String] enum");
                let is_null = self.tmp();
                let none_lbl = self.label("readline_none");
                let some_lbl = self.label("readline_some");
                let done_lbl = self.label("readline_done");
                let res_alloca = self.tmp();
                let _ = writeln!(self.out, "  {res_alloca} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  {is_null} = icmp eq ptr {s}, null");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_null}, label %{none_lbl}, label %{some_lbl}"
                );
                let _ = writeln!(self.out, "{none_lbl}:");
                let none_v = self.emit_alloc_enum(eid, OPTION_TAG_NONE, None);
                let _ = writeln!(self.out, "  store ptr {none_v}, ptr {res_alloca}");
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{some_lbl}:");
                let some_v =
                    self.emit_alloc_enum(eid, OPTION_TAG_SOME, Some((&s, IrType::StringPtr)));
                let _ = writeln!(self.out, "  store ptr {some_v}, ptr {res_alloca}");
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{done_lbl}:");
                if let Some(d) = dst {
                    let r = self.tmp();
                    let _ = writeln!(self.out, "  {r} = load ptr, ptr {res_alloca}");
                    self.store_local(ir_fn, d, &r);
                }
            }
            HostOp::ConsoleFlush => {
                let _ = writeln!(self.out, "  call void @gob_console_flush()");
            }
            HostOp::ConsoleReadBytes => {
                let max_v = self.load_as_i64(ir_fn, args[0]);
                let t = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {t} = call ptr @gob_console_read_bytes(i64 {max_v})"
                );
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &t);
                }
            }
            HostOp::ConsoleReadAllBytes => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_console_read_all_bytes()");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &t);
                }
            }
            HostOp::ConsoleReadAll => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_console_read_all()");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &t);
                }
            }
            HostOp::FsReadToString | HostOp::FsRead | HostOp::FsReadDir => {
                let fn_sym = match op {
                    HostOp::FsReadToString => "@gob_fs_read_to_string",
                    HostOp::FsRead => "@gob_fs_read",
                    HostOp::FsReadDir => "@gob_fs_read_dir",
                    _ => unreachable!(),
                };
                let p = self.load_local(ir_fn, args[0]);
                let os = self.tmp();
                let okind = self.tmp();
                let _ = writeln!(self.out, "  {os} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  {okind} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 9, ptr {okind}");
                let tag = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {tag} = call i32 {fn_sym}(ptr {p}, ptr {os}, ptr {okind})"
                );
                let res_ptr = self.tmp();
                let _ = writeln!(self.out, "  {res_ptr} = load ptr, ptr {os}");
                let eid = aux_enum_id.expect("Result[ptr, (ErrorKind, String)] enum");
                let sz = self.layouts.enums[eid.0 as usize].max_size;
                let ep = self.tmp();
                let _ = writeln!(self.out, "  {ep} = call ptr @gob_alloc(i64 {sz})");
                let _ = writeln!(self.out, "  store i64 1, ptr {ep}");
                let tag64 = self.tmp();
                let _ = writeln!(self.out, "  {tag64} = zext i32 {tag} to i64");
                let tp = self.tmp();
                let _ = writeln!(self.out, "  {tp} = getelementptr i8, ptr {ep}, i64 8");
                let _ = writeln!(self.out, "  store i64 {tag64}, ptr {tp}");
                let is_ok = self.tmp();
                let ok_lbl = self.label("fsptr_ok");
                let err_lbl = self.label("fsptr_err");
                let done_lbl = self.label("fsptr_done");
                let _ = writeln!(self.out, "  {is_ok} = icmp eq i32 {tag}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_ok}, label %{ok_lbl}, label %{err_lbl}"
                );
                let _ = writeln!(self.out, "{ok_lbl}:");
                self.store_mem_at(&ep, NATIVE_HDR_SIZE, IrType::StringPtr, &res_ptr);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{err_lbl}:");
                self.emit_store_fs_raw_err(eid, &ep, &okind, &res_ptr);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{done_lbl}:");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &ep);
                }
            }
            HostOp::FsWrite
            | HostOp::FsWriteString
            | HostOp::FsAppend
            | HostOp::FsAppendString
            | HostOp::FsRename => {
                let fn_sym = match op {
                    HostOp::FsWrite => "@gob_fs_write",
                    HostOp::FsWriteString => "@gob_fs_write_string",
                    HostOp::FsAppend => "@gob_fs_append",
                    HostOp::FsAppendString => "@gob_fs_append_string",
                    HostOp::FsRename => "@gob_fs_rename",
                    _ => unreachable!(),
                };
                let a0 = self.load_local(ir_fn, args[0]);
                let a1 = self.load_local(ir_fn, args[1]);
                let oe = self.tmp();
                let okind = self.tmp();
                let _ = writeln!(self.out, "  {oe} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {oe}");
                let _ = writeln!(self.out, "  {okind} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 9, ptr {okind}");
                let tag = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {tag} = call i32 {fn_sym}(ptr {a0}, ptr {a1}, ptr {oe}, ptr {okind})"
                );
                let eid = aux_enum_id.expect("Result[(), (ErrorKind, String)] enum");
                let sz = self.layouts.enums[eid.0 as usize].max_size;
                let ep = self.tmp();
                let _ = writeln!(self.out, "  {ep} = call ptr @gob_alloc(i64 {sz})");
                let _ = writeln!(self.out, "  store i64 1, ptr {ep}");
                let tag64 = self.tmp();
                let _ = writeln!(self.out, "  {tag64} = zext i32 {tag} to i64");
                let tp = self.tmp();
                let _ = writeln!(self.out, "  {tp} = getelementptr i8, ptr {ep}, i64 8");
                let _ = writeln!(self.out, "  store i64 {tag64}, ptr {tp}");
                let is_err = self.tmp();
                let err_lbl = self.label("fsu2_err");
                let done_lbl = self.label("fsu2_done");
                let _ = writeln!(self.out, "  {is_err} = icmp ne i32 {tag}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_err}, label %{err_lbl}, label %{done_lbl}"
                );
                let _ = writeln!(self.out, "{err_lbl}:");
                let eptr = self.tmp();
                let _ = writeln!(self.out, "  {eptr} = load ptr, ptr {oe}");
                self.emit_store_fs_raw_err(eid, &ep, &okind, &eptr);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{done_lbl}:");
                let _ = (RESULT_TAG_OK, RESULT_TAG_ERR);
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &ep);
                }
            }
            HostOp::FsRemoveFile
            | HostOp::FsCreateDir
            | HostOp::FsCreateDirAll
            | HostOp::FsRemoveDir
            | HostOp::FsRemoveDirAll => {
                let fn_sym = match op {
                    HostOp::FsRemoveFile => "@gob_fs_remove_file",
                    HostOp::FsCreateDir => "@gob_fs_create_dir",
                    HostOp::FsCreateDirAll => "@gob_fs_create_dir_all",
                    HostOp::FsRemoveDir => "@gob_fs_remove_dir",
                    HostOp::FsRemoveDirAll => "@gob_fs_remove_dir_all",
                    _ => unreachable!(),
                };
                let p = self.load_local(ir_fn, args[0]);
                let oe = self.tmp();
                let okind = self.tmp();
                let _ = writeln!(self.out, "  {oe} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {oe}");
                let _ = writeln!(self.out, "  {okind} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 9, ptr {okind}");
                let tag = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {tag} = call i32 {fn_sym}(ptr {p}, ptr {oe}, ptr {okind})"
                );
                let eid = aux_enum_id.expect("Result[(), (ErrorKind, String)] enum");
                let sz = self.layouts.enums[eid.0 as usize].max_size;
                let ep = self.tmp();
                let _ = writeln!(self.out, "  {ep} = call ptr @gob_alloc(i64 {sz})");
                let _ = writeln!(self.out, "  store i64 1, ptr {ep}");
                let tag64 = self.tmp();
                let _ = writeln!(self.out, "  {tag64} = zext i32 {tag} to i64");
                let tp = self.tmp();
                let _ = writeln!(self.out, "  {tp} = getelementptr i8, ptr {ep}, i64 8");
                let _ = writeln!(self.out, "  store i64 {tag64}, ptr {tp}");
                let is_err = self.tmp();
                let err_lbl = self.label("fsu1_err");
                let done_lbl = self.label("fsu1_done");
                let _ = writeln!(self.out, "  {is_err} = icmp ne i32 {tag}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_err}, label %{err_lbl}, label %{done_lbl}"
                );
                let _ = writeln!(self.out, "{err_lbl}:");
                let eptr = self.tmp();
                let _ = writeln!(self.out, "  {eptr} = load ptr, ptr {oe}");
                self.emit_store_fs_raw_err(eid, &ep, &okind, &eptr);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{done_lbl}:");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &ep);
                }
            }
            HostOp::FsCopy => {
                let f = self.load_local(ir_fn, args[0]);
                let t = self.load_local(ir_fn, args[1]);
                let ob = self.tmp();
                let oe = self.tmp();
                let okind = self.tmp();
                let _ = writeln!(self.out, "  {ob} = alloca i64, align 8");
                let _ = writeln!(self.out, "  store i64 0, ptr {ob}");
                let _ = writeln!(self.out, "  {oe} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {oe}");
                let _ = writeln!(self.out, "  {okind} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 9, ptr {okind}");
                let tag = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {tag} = call i32 @gob_fs_copy(ptr {f}, ptr {t}, ptr {ob}, ptr {oe}, ptr {okind})"
                );
                let eid = aux_enum_id.expect("Result[u64, (ErrorKind, String)] enum");
                let sz = self.layouts.enums[eid.0 as usize].max_size;
                let ep = self.tmp();
                let _ = writeln!(self.out, "  {ep} = call ptr @gob_alloc(i64 {sz})");
                let _ = writeln!(self.out, "  store i64 1, ptr {ep}");
                let tag64 = self.tmp();
                let _ = writeln!(self.out, "  {tag64} = zext i32 {tag} to i64");
                let tp = self.tmp();
                let _ = writeln!(self.out, "  {tp} = getelementptr i8, ptr {ep}, i64 8");
                let _ = writeln!(self.out, "  store i64 {tag64}, ptr {tp}");
                let is_ok = self.tmp();
                let ok_lbl = self.label("fscopy_ok");
                let err_lbl = self.label("fscopy_err");
                let done_lbl = self.label("fscopy_done");
                let _ = writeln!(self.out, "  {is_ok} = icmp eq i32 {tag}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_ok}, label %{ok_lbl}, label %{err_lbl}"
                );
                let _ = writeln!(self.out, "{ok_lbl}:");
                let bytes = self.tmp();
                let _ = writeln!(self.out, "  {bytes} = load i64, ptr {ob}");
                self.store_mem_at(&ep, NATIVE_HDR_SIZE, IrType::U64, &bytes);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{err_lbl}:");
                let eptr = self.tmp();
                let _ = writeln!(self.out, "  {eptr} = load ptr, ptr {oe}");
                self.emit_store_fs_raw_err(eid, &ep, &okind, &eptr);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{done_lbl}:");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &ep);
                }
            }
            HostOp::FsExists => {
                let p = self.load_local(ir_fn, args[0]);
                let ob = self.tmp();
                let oe = self.tmp();
                let okind = self.tmp();
                let _ = writeln!(self.out, "  {ob} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 0, ptr {ob}");
                let _ = writeln!(self.out, "  {oe} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {oe}");
                let _ = writeln!(self.out, "  {okind} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 9, ptr {okind}");
                let tag = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {tag} = call i32 @gob_fs_exists(ptr {p}, ptr {ob}, ptr {oe}, ptr {okind})"
                );
                let eid = aux_enum_id.expect("Result[bool, (ErrorKind, String)] enum");
                let sz = self.layouts.enums[eid.0 as usize].max_size;
                let ep = self.tmp();
                let _ = writeln!(self.out, "  {ep} = call ptr @gob_alloc(i64 {sz})");
                let _ = writeln!(self.out, "  store i64 1, ptr {ep}");
                let tag64 = self.tmp();
                let _ = writeln!(self.out, "  {tag64} = zext i32 {tag} to i64");
                let tp = self.tmp();
                let _ = writeln!(self.out, "  {tp} = getelementptr i8, ptr {ep}, i64 8");
                let _ = writeln!(self.out, "  store i64 {tag64}, ptr {tp}");
                let is_ok = self.tmp();
                let ok_lbl = self.label("fsexists_ok");
                let err_lbl = self.label("fsexists_err");
                let done_lbl = self.label("fsexists_done");
                let _ = writeln!(self.out, "  {is_ok} = icmp eq i32 {tag}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_ok}, label %{ok_lbl}, label %{err_lbl}"
                );
                let _ = writeln!(self.out, "{ok_lbl}:");
                let raw_b = self.tmp();
                let b1 = self.tmp();
                let _ = writeln!(self.out, "  {raw_b} = load i32, ptr {ob}");
                let _ = writeln!(self.out, "  {b1} = icmp ne i32 {raw_b}, 0");
                self.store_mem_at(&ep, NATIVE_HDR_SIZE, IrType::Bool, &b1);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{err_lbl}:");
                let eptr = self.tmp();
                let _ = writeln!(self.out, "  {eptr} = load ptr, ptr {oe}");
                self.emit_store_fs_raw_err(eid, &ep, &okind, &eptr);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{done_lbl}:");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &ep);
                }
            }
            HostOp::FsMetadata => {
                let p = self.load_local(ir_fn, args[0]);
                let oft = self.tmp();
                let olen = self.tmp();
                let ohm = self.tmp();
                let omt = self.tmp();
                let oe = self.tmp();
                let okind = self.tmp();
                let _ = writeln!(self.out, "  {oft} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 3, ptr {oft}");
                let _ = writeln!(self.out, "  {olen} = alloca i64, align 8");
                let _ = writeln!(self.out, "  store i64 0, ptr {olen}");
                let _ = writeln!(self.out, "  {ohm} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 0, ptr {ohm}");
                let _ = writeln!(self.out, "  {omt} = alloca i64, align 8");
                let _ = writeln!(self.out, "  store i64 0, ptr {omt}");
                let _ = writeln!(self.out, "  {oe} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {oe}");
                let _ = writeln!(self.out, "  {okind} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 9, ptr {okind}");
                let tag = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {tag} = call i32 @gob_fs_metadata(ptr {p}, ptr {oft}, ptr {olen}, ptr {ohm}, ptr {omt}, ptr {oe}, ptr {okind})"
                );
                let eid = aux_enum_id.expect("Result[raw_meta, (ErrorKind, String)] enum");
                let sz = self.layouts.enums[eid.0 as usize].max_size;
                let ep = self.tmp();
                let _ = writeln!(self.out, "  {ep} = call ptr @gob_alloc(i64 {sz})");
                let _ = writeln!(self.out, "  store i64 1, ptr {ep}");
                let tag64 = self.tmp();
                let _ = writeln!(self.out, "  {tag64} = zext i32 {tag} to i64");
                let tp = self.tmp();
                let _ = writeln!(self.out, "  {tp} = getelementptr i8, ptr {ep}, i64 8");
                let _ = writeln!(self.out, "  store i64 {tag64}, ptr {tp}");
                let is_ok = self.tmp();
                let ok_lbl = self.label("fsmeta_ok");
                let err_lbl = self.label("fsmeta_err");
                let done_lbl = self.label("fsmeta_done");
                let _ = writeln!(self.out, "  {is_ok} = icmp eq i32 {tag}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_ok}, label %{ok_lbl}, label %{err_lbl}"
                );
                let _ = writeln!(self.out, "{ok_lbl}:");
                let ok_sid = match self.ir.enums[eid.0 as usize].variants[0].payloads[0].ty {
                    IrType::StructPtr(s) => s,
                    _ => panic!("FsMetadata raw ok payload must be StructPtr"),
                };
                let ok_nl = self.layouts.structs[ok_sid.0 as usize].clone();
                let mp = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {mp} = call noalias ptr @gob_alloc_uninit(i64 {})",
                    ok_nl.total_size
                );
                let _ = writeln!(self.out, "  store i64 1, ptr {mp}");
                let msz_p = self.tmp();
                let _ = writeln!(self.out, "  {msz_p} = getelementptr i8, ptr {mp}, i64 8");
                let _ = writeln!(self.out, "  store i64 {}, ptr {msz_p}", ok_nl.total_size);
                let ft_v = self.tmp();
                let hm_v = self.tmp();
                let len_v = self.tmp();
                let mt_v = self.tmp();
                let _ = writeln!(self.out, "  {ft_v} = load i32, ptr {oft}");
                let _ = writeln!(self.out, "  {hm_v} = load i32, ptr {ohm}");
                let _ = writeln!(self.out, "  {len_v} = load i64, ptr {olen}");
                let _ = writeln!(self.out, "  {mt_v} = load i64, ptr {omt}");
                self.store_mem_at(&mp, ok_nl.field_offsets[0], IrType::I32, &ft_v);
                self.store_mem_at(&mp, ok_nl.field_offsets[1], IrType::I32, &hm_v);
                self.store_mem_at(&mp, ok_nl.field_offsets[2], IrType::U64, &len_v);
                self.store_mem_at(&mp, ok_nl.field_offsets[3], IrType::I64, &mt_v);
                self.store_mem_at(&ep, NATIVE_HDR_SIZE, IrType::StructPtr(ok_sid), &mp);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{err_lbl}:");
                let eptr = self.tmp();
                let _ = writeln!(self.out, "  {eptr} = load ptr, ptr {oe}");
                self.emit_store_fs_raw_err(eid, &ep, &okind, &eptr);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{done_lbl}:");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &ep);
                }
            }
            HostOp::ClockNowMs => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call i64 @gob_clock_now_ms()");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &t);
                }
            }
            HostOp::ClockMonotonicNs => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call i64 @gob_clock_monotonic_ns()");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &t);
                }
            }
            HostOp::ClockSleepMs => {
                let ms = self.load_as_i64(ir_fn, args[0]);
                let _ = writeln!(self.out, "  call void @gob_clock_sleep_ms(i64 {ms})");
            }
            HostOp::ShellRun | HostOp::ShellRunWith => {
                let ohas = self.tmp();
                let ocode = self.tmp();
                let oout = self.tmp();
                let oerr = self.tmp();
                let okind = self.tmp();
                let omsg = self.tmp();
                let _ = writeln!(self.out, "  {ohas} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 0, ptr {ohas}");
                let _ = writeln!(self.out, "  {ocode} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 0, ptr {ocode}");
                let _ = writeln!(self.out, "  {oout} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {oout}");
                let _ = writeln!(self.out, "  {oerr} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {oerr}");
                let _ = writeln!(self.out, "  {okind} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 9, ptr {okind}");
                let _ = writeln!(self.out, "  {omsg} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {omsg}");
                let prog = self.load_local(ir_fn, args[0]);
                let av = self.load_local(ir_fn, args[1]);
                let tag = self.tmp();
                if op == HostOp::ShellRun {
                    let _ = writeln!(
                        self.out,
                        "  {tag} = call i32 @gob_shell_run(ptr {prog}, ptr {av}, ptr {ohas}, ptr {ocode}, ptr {oout}, ptr {oerr}, ptr {okind}, ptr {omsg})"
                    );
                } else {
                    let has_cwd = self.load_local(ir_fn, args[2]);
                    let cwd = self.load_local(ir_fn, args[3]);
                    let ek = self.load_local(ir_fn, args[4]);
                    let ev = self.load_local(ir_fn, args[5]);
                    let er = self.load_local(ir_fn, args[6]);
                    let has_si = self.load_local(ir_fn, args[7]);
                    let si = self.load_local(ir_fn, args[8]);
                    let _ = writeln!(
                        self.out,
                        "  {tag} = call i32 @gob_shell_run_with(ptr {prog}, ptr {av}, i32 {has_cwd}, ptr {cwd}, ptr {ek}, ptr {ev}, ptr {er}, i32 {has_si}, ptr {si}, ptr {ohas}, ptr {ocode}, ptr {oout}, ptr {oerr}, ptr {okind}, ptr {omsg})"
                    );
                }
                let eid = aux_enum_id.expect("Result[raw_ok, (ErrorKind, String)] enum");
                let sz = self.layouts.enums[eid.0 as usize].max_size;
                let ep = self.tmp();
                let _ = writeln!(self.out, "  {ep} = call ptr @gob_alloc(i64 {sz})");
                let _ = writeln!(self.out, "  store i64 1, ptr {ep}");
                let tag64 = self.tmp();
                let _ = writeln!(self.out, "  {tag64} = zext i32 {tag} to i64");
                let tp = self.tmp();
                let _ = writeln!(self.out, "  {tp} = getelementptr i8, ptr {ep}, i64 8");
                let _ = writeln!(self.out, "  store i64 {tag64}, ptr {tp}");
                let is_ok = self.tmp();
                let ok_lbl = self.label("shell_ok");
                let err_lbl = self.label("shell_err");
                let done_lbl = self.label("shell_done");
                let _ = writeln!(self.out, "  {is_ok} = icmp eq i32 {tag}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_ok}, label %{ok_lbl}, label %{err_lbl}"
                );
                let _ = writeln!(self.out, "{ok_lbl}:");
                let ok_sid = match self.ir.enums[eid.0 as usize].variants[0].payloads[0].ty {
                    IrType::StructPtr(s) => s,
                    _ => panic!("Shell raw ok payload must be StructPtr"),
                };
                let ok_nl = self.layouts.structs[ok_sid.0 as usize].clone();
                let sp = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {sp} = call noalias ptr @gob_alloc_uninit(i64 {})",
                    ok_nl.total_size
                );
                let _ = writeln!(self.out, "  store i64 1, ptr {sp}");
                let szp = self.tmp();
                let _ = writeln!(self.out, "  {szp} = getelementptr i8, ptr {sp}, i64 8");
                let _ = writeln!(self.out, "  store i64 {}, ptr {szp}", ok_nl.total_size);
                let sh = self.tmp();
                let sc = self.tmp();
                let so = self.tmp();
                let se = self.tmp();
                let _ = writeln!(self.out, "  {sh} = load i32, ptr {ohas}");
                let _ = writeln!(self.out, "  {sc} = load i32, ptr {ocode}");
                let _ = writeln!(self.out, "  {so} = load ptr, ptr {oout}");
                let _ = writeln!(self.out, "  {se} = load ptr, ptr {oerr}");
                self.store_mem_at(&sp, ok_nl.field_offsets[0], IrType::I32, &sh);
                self.store_mem_at(&sp, ok_nl.field_offsets[1], IrType::I32, &sc);
                self.store_mem_at(&sp, ok_nl.field_offsets[2], IrType::StringPtr, &so);
                self.store_mem_at(&sp, ok_nl.field_offsets[3], IrType::StringPtr, &se);
                self.store_mem_at(&ep, NATIVE_HDR_SIZE, IrType::StructPtr(ok_sid), &sp);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{err_lbl}:");
                let eptr = self.tmp();
                let _ = writeln!(self.out, "  {eptr} = load ptr, ptr {omsg}");
                self.emit_store_fs_raw_err(eid, &ep, &okind, &eptr);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{done_lbl}:");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &ep);
                }
            }
            HostOp::ShellStreamSpawn => {
                let ohandle = self.tmp();
                let okind = self.tmp();
                let omsg = self.tmp();
                let _ = writeln!(self.out, "  {ohandle} = alloca i64, align 8");
                let _ = writeln!(self.out, "  store i64 0, ptr {ohandle}");
                let _ = writeln!(self.out, "  {okind} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 9, ptr {okind}");
                let _ = writeln!(self.out, "  {omsg} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {omsg}");
                let prog = self.load_local(ir_fn, args[0]);
                let av = self.load_local(ir_fn, args[1]);
                let has_cwd = self.load_local(ir_fn, args[2]);
                let cwd = self.load_local(ir_fn, args[3]);
                let ek = self.load_local(ir_fn, args[4]);
                let ev = self.load_local(ir_fn, args[5]);
                let er = self.load_local(ir_fn, args[6]);
                let has_si = self.load_local(ir_fn, args[7]);
                let si = self.load_local(ir_fn, args[8]);
                let tag = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {tag} = call i32 @gob_shell_stream_spawn(ptr {prog}, ptr {av}, i32 {has_cwd}, ptr {cwd}, ptr {ek}, ptr {ev}, ptr {er}, i32 {has_si}, ptr {si}, ptr {ohandle}, ptr {okind}, ptr {omsg})"
                );
                let eid = aux_enum_id.expect("Result[i64, (ErrorKind, String)] enum");
                let sz = self.layouts.enums[eid.0 as usize].max_size;
                let ep = self.tmp();
                let _ = writeln!(self.out, "  {ep} = call ptr @gob_alloc(i64 {sz})");
                let _ = writeln!(self.out, "  store i64 1, ptr {ep}");
                let tag64 = self.tmp();
                let _ = writeln!(self.out, "  {tag64} = zext i32 {tag} to i64");
                let tp = self.tmp();
                let _ = writeln!(self.out, "  {tp} = getelementptr i8, ptr {ep}, i64 8");
                let _ = writeln!(self.out, "  store i64 {tag64}, ptr {tp}");
                let is_ok = self.tmp();
                let ok_lbl = self.label("shell_spawn_ok");
                let err_lbl = self.label("shell_spawn_err");
                let done_lbl = self.label("shell_spawn_done");
                let _ = writeln!(self.out, "  {is_ok} = icmp eq i32 {tag}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_ok}, label %{ok_lbl}, label %{err_lbl}"
                );
                let _ = writeln!(self.out, "{ok_lbl}:");
                let hv = self.tmp();
                let _ = writeln!(self.out, "  {hv} = load i64, ptr {ohandle}");
                self.store_mem_at(&ep, NATIVE_HDR_SIZE, IrType::I64, &hv);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{err_lbl}:");
                let eptr = self.tmp();
                let _ = writeln!(self.out, "  {eptr} = load ptr, ptr {omsg}");
                self.emit_store_fs_raw_err(eid, &ep, &okind, &eptr);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{done_lbl}:");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &ep);
                }
            }
            HostOp::ShellStreamPoll => {
                let ovec = self.tmp();
                let ohas = self.tmp();
                let ocode = self.tmp();
                let okind = self.tmp();
                let omsg = self.tmp();
                let _ = writeln!(self.out, "  {ovec} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {ovec}");
                let _ = writeln!(self.out, "  {ohas} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 0, ptr {ohas}");
                let _ = writeln!(self.out, "  {ocode} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 0, ptr {ocode}");
                let _ = writeln!(self.out, "  {okind} = alloca i32, align 4");
                let _ = writeln!(self.out, "  store i32 9, ptr {okind}");
                let _ = writeln!(self.out, "  {omsg} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {omsg}");
                let handle = self.load_as_i64(ir_fn, args[0]);
                let tag = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {tag} = call i32 @gob_shell_stream_poll(i64 {handle}, ptr {ovec}, ptr {ohas}, ptr {ocode}, ptr {okind}, ptr {omsg})"
                );
                let sid = aux_struct_id.expect("ShellStreamPoll struct");
                let nl = self.layouts.structs[sid.0 as usize].clone();
                let sp = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {sp} = call noalias ptr @gob_alloc_uninit(i64 {})",
                    nl.total_size
                );
                let _ = writeln!(self.out, "  store i64 1, ptr {sp}");
                let szp = self.tmp();
                let _ = writeln!(self.out, "  {szp} = getelementptr i8, ptr {sp}, i64 8");
                let _ = writeln!(self.out, "  store i64 {}, ptr {szp}", nl.total_size);
                let vv = self.tmp();
                let hv = self.tmp();
                let cv = self.tmp();
                let kv = self.tmp();
                let mv = self.tmp();
                let _ = writeln!(self.out, "  {vv} = load ptr, ptr {ovec}");
                let _ = writeln!(self.out, "  {hv} = load i32, ptr {ohas}");
                let _ = writeln!(self.out, "  {cv} = load i32, ptr {ocode}");
                let _ = writeln!(self.out, "  {kv} = load i32, ptr {okind}");
                let _ = writeln!(self.out, "  {mv} = load ptr, ptr {omsg}");
                self.store_mem_at(&sp, nl.field_offsets[0], IrType::I32, &tag);
                self.store_mem_at(&sp, nl.field_offsets[1], IrType::VecPtr, &vv);
                self.store_mem_at(&sp, nl.field_offsets[2], IrType::I32, &hv);
                self.store_mem_at(&sp, nl.field_offsets[3], IrType::I32, &cv);
                self.store_mem_at(&sp, nl.field_offsets[4], IrType::I32, &kv);
                self.store_mem_at(&sp, nl.field_offsets[5], IrType::StringPtr, &mv);
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &sp);
                }
            }
            HostOp::ShellStreamStop => {
                let handle = self.load_as_i64(ir_fn, args[0]);
                let _ = writeln!(self.out, "  call void @gob_shell_stream_stop(i64 {handle})");
            }
            HostOp::SystemExit => {
                let code = self.load_local(ir_fn, args[0]);
                let _ = writeln!(self.out, "  call void @gob_system_exit(i32 {code})");
            }
            HostOp::SysArgs => {
                let t = self.tmp();
                let _ = writeln!(self.out, "  {t} = call ptr @gob_sys_args()");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &t);
                }
            }
            HostOp::SysEnv => {
                let key = self.load_local(ir_fn, args[0]);
                let ov = self.tmp();
                let _ = writeln!(self.out, "  {ov} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {ov}");
                let has = self.tmp();
                let _ = writeln!(
                    self.out,
                    "  {has} = call i32 @gob_sys_env(ptr {key}, ptr {ov})"
                );
                let eid = aux_enum_id.expect("Option[String] enum");
                let sz = self.layouts.enums[eid.0 as usize].max_size;
                let ep = self.tmp();
                let _ = writeln!(self.out, "  {ep} = call ptr @gob_alloc(i64 {sz})");
                let _ = writeln!(self.out, "  store i64 1, ptr {ep}");
                let tag64 = self.tmp();
                let _ = writeln!(self.out, "  {tag64} = zext i32 {has} to i64");
                let tp = self.tmp();
                let _ = writeln!(self.out, "  {tp} = getelementptr i8, ptr {ep}, i64 8");
                let _ = writeln!(self.out, "  store i64 {tag64}, ptr {tp}");
                let vptr = self.tmp();
                let _ = writeln!(self.out, "  {vptr} = load ptr, ptr {ov}");
                self.store_mem_at(&ep, NATIVE_HDR_SIZE, IrType::StringPtr, &vptr);
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &ep);
                }
            }
            HostOp::SysCwd => {
                let os = self.tmp();
                let _ = writeln!(self.out, "  {os} = alloca ptr, align 8");
                let _ = writeln!(self.out, "  store ptr null, ptr {os}");
                let code = self.tmp();
                let _ = writeln!(self.out, "  {code} = call i32 @gob_sys_cwd(ptr {os})");
                let eid = aux_enum_id.expect("Result[String, (i32, String)] enum");
                let pair_sid = aux_struct_id.expect("(i32, String) tuple struct");
                let sz = self.layouts.enums[eid.0 as usize].max_size;
                let ep = self.tmp();
                let _ = writeln!(self.out, "  {ep} = call ptr @gob_alloc(i64 {sz})");
                let _ = writeln!(self.out, "  store i64 1, ptr {ep}");
                let sptr = self.tmp();
                let _ = writeln!(self.out, "  {sptr} = load ptr, ptr {os}");
                let is_ok = self.tmp();
                let ok_lbl = self.label("syscwd_ok");
                let err_lbl = self.label("syscwd_err");
                let done_lbl = self.label("syscwd_done");
                let _ = writeln!(self.out, "  {is_ok} = icmp eq i32 {code}, 0");
                let _ = writeln!(
                    self.out,
                    "  br i1 {is_ok}, label %{ok_lbl}, label %{err_lbl}"
                );
                let _ = writeln!(self.out, "{ok_lbl}:");
                let tp_ok = self.tmp();
                let _ = writeln!(self.out, "  {tp_ok} = getelementptr i8, ptr {ep}, i64 8");
                let _ = writeln!(self.out, "  store i64 {}, ptr {tp_ok}", RESULT_TAG_OK);
                self.store_mem_at(&ep, NATIVE_HDR_SIZE, IrType::StringPtr, &sptr);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{err_lbl}:");
                let tp_err = self.tmp();
                let _ = writeln!(self.out, "  {tp_err} = getelementptr i8, ptr {ep}, i64 8");
                let _ = writeln!(self.out, "  store i64 {}, ptr {tp_err}", RESULT_TAG_ERR);
                let pair =
                    self.emit_pair_struct(pair_sid, &code, IrType::I32, &sptr, IrType::StringPtr);
                self.store_mem_at(&ep, NATIVE_HDR_SIZE, IrType::StructPtr(pair_sid), &pair);
                let _ = writeln!(self.out, "  br label %{done_lbl}");
                let _ = writeln!(self.out, "{done_lbl}:");
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, &ep);
                }
            }
            HostOp::SysOs => {
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, "@.str.sys_os");
                }
            }
            HostOp::SysArch => {
                if let Some(d) = dst {
                    self.store_local(ir_fn, d, "@.str.sys_arch");
                }
            }
            HostOp::AsyncYield => {
                self.out.push_str("  call void @gob_async_yield()\n");
            }
        }
    }

    fn emit_term(&mut self, ir_fn: &IrFunction, term: &Terminator) {
        match term {
            Terminator::Jump { target } => {
                let _ = writeln!(self.out, "  br label %bb{}", target.0);
            }
            Terminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => {
                let c = self.load_local(ir_fn, *cond);
                let _ = writeln!(
                    self.out,
                    "  br i1 {c}, label %bb{}, label %bb{}",
                    then_bb.0, else_bb.0
                );
            }
            Terminator::Switch {
                scrutinee,
                scrutinee_ty,
                cases,
                default,
            } => {
                let sv = self.load_local(ir_fn, *scrutinee);
                let lt = llvm_ty(*scrutinee_ty);
                let _ = writeln!(self.out, "  switch {lt} {sv}, label %bb{} [", default.0);
                for &(val, target) in cases {
                    let _ = writeln!(self.out, "    {lt} {val}, label %bb{}", target.0);
                }
                self.out.push_str("  ]\n");
            }
            Terminator::Return { value } => {
                if ir_fn.ret_type == IrType::Unit {
                    self.out.push_str("  ret void\n");
                } else if let Some(v) = value {
                    let val = self.load_local(ir_fn, *v);
                    let _ = writeln!(self.out, "  ret {} {val}", llvm_ty(ir_fn.ret_type));
                } else {
                    let z = zero_literal(ir_fn.ret_type);
                    let _ = writeln!(self.out, "  ret {} {z}", llvm_ty(ir_fn.ret_type));
                }
            }
            Terminator::ReturnMulti { values } => {
                let tys = ir_fn
                    .ret_multi_types(&self.ir.structs)
                    .expect("ReturnMulti requires ret_multi");
                let parts: Vec<&str> = tys.iter().map(|&t| llvm_ty(t)).collect();
                let rty = format!("{{ {} }}", parts.join(", "));
                let mut acc = "poison".to_string();
                for (i, (&ti, &val_id)) in tys.iter().zip(values.iter()).enumerate() {
                    let lti = llvm_ty(ti);
                    let vi = self.load_local(ir_fn, val_id);
                    let next = self.tmp();
                    let _ = writeln!(self.out, "  {next} = insertvalue {rty} {acc}, {lti} {vi}, {i}");
                    acc = next;
                }
                let _ = writeln!(self.out, "  ret {rty} {acc}");
            }
            Terminator::Trap { .. } => {
                self.out
                    .push_str("  call void @llvm.trap()\n  unreachable\n");
            }
            Terminator::Unreachable => {
                self.out.push_str("  unreachable\n");
            }
        }
    }

    fn emit_thunk(&mut self, fid: FuncId, retain_params: bool) {
        let target = self.ir.functions[fid.0 as usize].clone();
        let tname = self.thunk_names[&(fid, retain_params)].clone();
        let target_sym = self.fn_sym(fid);
        let non_unit: Vec<IrType> = target
            .params
            .iter()
            .map(|(_, t, _)| *t)
            .filter(|&t| t != IrType::Unit)
            .collect();
        let pdecls: Vec<String> = (0..non_unit.len()).map(|i| format!("i64 %a{i}")).collect();
        let _ = writeln!(
            self.out,
            "define internal i64 {tname}({}) {{",
            pdecls.join(", ")
        );
        self.out.push_str("entry:\n");
        let mut call_args = Vec::with_capacity(non_unit.len());
        for (i, &ty) in non_unit.iter().enumerate() {
            let u = if ty == IrType::FnPtr {
                let p = self.tmp();
                let v = self.tmp();
                let _ = writeln!(self.out, "  {p} = inttoptr i64 %a{i} to ptr");
                let _ = writeln!(self.out, "  {v} = load {{ ptr, ptr }}, ptr {p}");
                v
            } else {
                self.unpack_from_i64(&format!("%a{i}"), ty)
            };
            if retain_params && is_rc_or_inline_array(ty) {
                if ty == IrType::FnPtr {
                    let env = self.tmp();
                    let _ = writeln!(self.out, "  {env} = extractvalue {{ ptr, ptr }} {u}, 1");
                    let _ = writeln!(self.out, "  call void @gob_rc_inc(ptr {env})");
                } else {
                    let _ = writeln!(self.out, "  call void @gob_rc_inc(ptr {u})");
                }
            }
            call_args.push(format!("{} {u}", llvm_ty(ty)));
        }
        let cc = self.fn_call_cc(fid);
        if target.ret_type == IrType::Unit {
            let _ = writeln!(
                self.out,
                "  call {cc}void {target_sym}({})",
                call_args.join(", ")
            );
            self.out.push_str("  ret i64 0\n}\n\n");
        } else {
            let r = self.tmp();
            let _ = writeln!(
                self.out,
                "  {r} = call {cc}{} {target_sym}({})",
                llvm_ty(target.ret_type),
                call_args.join(", ")
            );
            let p = self.pack_to_i64(&r, target.ret_type);
            let _ = writeln!(self.out, "  ret i64 {p}\n}}\n");
        }
    }

    fn emit_async0_wrapper(&mut self, fid: FuncId) {
        let target = self.ir.functions[fid.0 as usize].clone();
        let wname = self.async0_names[&fid].clone();
        let tsym = self.fn_sym(fid);
        let cc = self.fn_call_cc(fid);
        let _ = writeln!(self.out, "define internal i64 {wname}() {{\nentry:");
        if target.ret_type == IrType::Unit {
            let _ = writeln!(self.out, "  call {cc}void {tsym}()\n  ret i64 0\n}}\n");
        } else {
            let r = self.tmp();
            let _ = writeln!(
                self.out,
                "  {r} = call {cc}{} {tsym}()",
                llvm_ty(target.ret_type)
            );
            let p = self.pack_to_i64(&r, target.ret_type);
            let _ = writeln!(self.out, "  ret i64 {p}\n}}\n");
        }
    }

    fn emit_async1_wrapper(&mut self, fid: FuncId) {
        let target = self.ir.functions[fid.0 as usize].clone();
        let wname = self.async1_names[&fid].clone();
        let tsym = self.fn_sym(fid);
        let cc = self.fn_call_cc(fid);
        let _ = writeln!(self.out, "define internal i64 {wname}(i64 %env) {{\nentry:");
        let has_param = target.params.iter().any(|(_, t, _)| *t != IrType::Unit);
        let arg = if has_param {
            let pty = target
                .params
                .iter()
                .find(|(_, t, _)| *t != IrType::Unit)
                .unwrap()
                .1;
            let u = self.unpack_from_i64("%env", pty);
            format!("{} {u}", llvm_ty(pty))
        } else {
            String::new()
        };
        if target.ret_type == IrType::Unit {
            let _ = writeln!(self.out, "  call {cc}void {tsym}({arg})\n  ret i64 0\n}}\n");
        } else {
            let r = self.tmp();
            let _ = writeln!(
                self.out,
                "  {r} = call {cc}{} {tsym}({arg})",
                llvm_ty(target.ret_type)
            );
            let p = self.pack_to_i64(&r, target.ret_type);
            let _ = writeln!(self.out, "  ret i64 {p}\n}}\n");
        }
    }

    fn struct_has_rc_fields(&self, sid: StructId) -> bool {
        struct_has_rc_fields_in(&self.ir.structs, sid)
    }

    fn enum_has_rc_payloads(&self, eid: EnumId) -> bool {
        enum_has_rc_payloads_in(&self.ir.enums, eid)
    }

    fn native_map_rc_tag_and_drop(&self, ty: IrType) -> (i64, String) {
        let tag =
            native_vec_elem_meta(ty, &self.ir.structs, &self.ir.enums, &self.ir.inline_arrays)
                >> 32;
        let drop_fn = match ty {
            IrType::StructPtr(sid)
                if !self.ir.structs[sid.0 as usize].is_closure_env
                    && self.struct_has_rc_fields(sid) =>
            {
                format!("@__gob_drop_struct_{}", sid.0)
            }
            IrType::EnumPtr(eid) if self.enum_has_rc_payloads(eid) => {
                format!("@__gob_drop_enum_{}", eid.0)
            }
            IrType::InlineArray(aid)
                if gobln_ir::inline_array_elem_needs_drop(aid, &self.ir.inline_arrays) =>
            {
                format!("@__gob_drop_array_{}", aid.0)
            }
            _ => "null".to_string(),
        };
        (tag, drop_fn)
    }

    fn emit_llvm_rc_dec_elem(&mut self, val: &str, ty: IrType) {
        if let IrType::InlineArray(inner_id) = ty {
            if gobln_ir::inline_array_elem_needs_drop(inner_id, &self.ir.inline_arrays) {
                let slow_call = format!("call void @__gob_drop_array_{}(ptr {val})", inner_id.0);
                self.emit_inline_rc_dec_with_slow(val, &slow_call);
            } else {
                let _ = self.emit_inline_rc_dec_simple(val);
            }
        } else if ty == IrType::FnPtr {
            let ep = self.tmp();
            let _ = writeln!(self.out, "  {ep} = extractvalue {{ ptr, ptr }} {val}, 1");
            let slow_call = format!("call void @gob_rc_dec(ptr {ep}, i32 9)");
            self.emit_inline_rc_dec_with_slow(&ep, &slow_call);
        } else if let IrType::StructPtr(sid) = ty
            && self.ir.structs[sid.0 as usize].is_closure_env
        {
            let slow_call = format!("call void @gob_rc_dec(ptr {val}, i32 9)");
            self.emit_inline_rc_dec_with_slow(val, &slow_call);
        } else if let IrType::StructPtr(sid) = ty
            && self.struct_has_rc_fields(sid)
        {
            let slow_call = format!("call void @__gob_drop_struct_{}(ptr {val})", sid.0);
            self.emit_inline_rc_dec_with_slow(val, &slow_call);
        } else if let IrType::EnumPtr(eid) = ty
            && self.enum_has_rc_payloads(eid)
        {
            let slow_call = format!("call void @__gob_drop_enum_{}(ptr {val})", eid.0);
            self.emit_inline_rc_dec_with_slow(val, &slow_call);
        } else if let Some(kind) = ty.rc_kind() {
            let k = rc_kind_code(kind);
            if k == 0 {
                let _ = self.emit_inline_rc_dec_simple(val);
            } else {
                let slow_call = format!("call void @gob_rc_dec(ptr {val}, i32 {k})");
                self.emit_inline_rc_dec_with_slow(val, &slow_call);
            }
        }
    }

    fn emit_llvm_inline_array_drop_elems(
        &mut self,
        arr_ptr: &str,
        layout_id: gobln_ir::ArrayLayoutId,
    ) {
        let al = self.ir.inline_arrays[layout_id.0 as usize].clone();
        if al.len == 0 || !gobln_ir::inline_array_elem_needs_drop(layout_id, &self.ir.inline_arrays)
        {
            return;
        }
        let esz = native_container_elem_size(al.elem_ty);
        if al.len <= 8 || matches!(al.elem_ty, IrType::InlineArray(_)) {
            for i in 0..al.len {
                let ev = self.load_mem_at(arr_ptr, 16 + (i as u64) * esz, al.elem_ty);
                self.emit_llvm_rc_dec_elem(&ev, al.elem_ty);
            }
        } else {
            let pre_l = self.tmp();
            let hdr_l = self.tmp();
            let body_l = self.tmp();
            let latch_l = self.tmp();
            let done_l = self.tmp();
            let (pre, hdr, body, latch, done) = (
                &pre_l[1..],
                &hdr_l[1..],
                &body_l[1..],
                &latch_l[1..],
                &done_l[1..],
            );
            let _ = writeln!(self.out, "  br label %{pre}");
            let _ = writeln!(self.out, "{pre}:");
            let _ = writeln!(self.out, "  br label %{hdr}");
            let _ = writeln!(self.out, "{hdr}:");
            let idx = self.tmp();
            let next_idx = self.tmp();
            let cmp = self.tmp();
            let _ = writeln!(
                self.out,
                "  {idx} = phi i64 [ 0, %{pre} ], [ {next_idx}, %{latch} ]"
            );
            let _ = writeln!(self.out, "  {cmp} = icmp ult i64 {idx}, {}", al.len);
            let _ = writeln!(self.out, "  br i1 {cmp}, label %{body}, label %{done}");
            let _ = writeln!(self.out, "{body}:");
            let off = self.tmp();
            let gep = self.tmp();
            let _ = writeln!(self.out, "  {off} = mul i64 {idx}, {esz}");
            let _ = writeln!(
                self.out,
                "  {gep} = getelementptr i8, ptr {arr_ptr}, i64 {off}"
            );
            let ev = self.load_mem_at(&gep, 16, al.elem_ty);
            self.emit_llvm_rc_dec_elem(&ev, al.elem_ty);
            let _ = writeln!(self.out, "  br label %{latch}");
            let _ = writeln!(self.out, "{latch}:");
            let _ = writeln!(self.out, "  {next_idx} = add i64 {idx}, 1");
            let _ = writeln!(self.out, "  br label %{hdr}");
            let _ = writeln!(self.out, "{done}:");
        }
    }

    fn emit_llvm_inline_array_rc_inc_elems(
        &mut self,
        arr_ptr: &str,
        layout_id: gobln_ir::ArrayLayoutId,
        skip_idx: Option<&str>,
    ) {
        let al = self.ir.inline_arrays[layout_id.0 as usize].clone();
        if al.len == 0 || !gobln_ir::inline_array_elem_needs_drop(layout_id, &self.ir.inline_arrays)
        {
            return;
        }
        let esz = native_container_elem_size(al.elem_ty);
        if al.len <= 8 || matches!(al.elem_ty, IrType::InlineArray(_)) {
            for i in 0..al.len {
                let end_lbl = if let Some(sk) = skip_idx {
                    let is_skip = self.tmp();
                    let do_l = self.tmp();
                    let end_l = self.tmp();
                    let (d_l, e_l) = (&do_l[1..], &end_l[1..]);
                    let _ = writeln!(self.out, "  {is_skip} = icmp eq i64 {sk}, {i}");
                    let _ = writeln!(self.out, "  br i1 {is_skip}, label %{e_l}, label %{d_l}");
                    let _ = writeln!(self.out, "{d_l}:");
                    Some(e_l.to_string())
                } else {
                    None
                };
                let ev = self.load_mem_at(arr_ptr, 16 + (i as u64) * esz, al.elem_ty);
                if is_rc_or_inline_array(al.elem_ty) && al.elem_ty != IrType::FnPtr {
                    let _ = writeln!(self.out, "  call void @gob_rc_inc(ptr {ev})");
                }
                if let Some(e_l) = end_lbl {
                    let _ = writeln!(self.out, "  br label %{e_l}");
                    let _ = writeln!(self.out, "{e_l}:");
                }
            }
        } else {
            let pre_l = self.tmp();
            let hdr_l = self.tmp();
            let body_l = self.tmp();
            let do_l = self.tmp();
            let latch_l = self.tmp();
            let done_l = self.tmp();
            let (pre, hdr, body, dol, latch, done) = (
                &pre_l[1..],
                &hdr_l[1..],
                &body_l[1..],
                &do_l[1..],
                &latch_l[1..],
                &done_l[1..],
            );
            let _ = writeln!(self.out, "  br label %{pre}");
            let _ = writeln!(self.out, "{pre}:");
            let _ = writeln!(self.out, "  br label %{hdr}");
            let _ = writeln!(self.out, "{hdr}:");
            let idx = self.tmp();
            let next_idx = self.tmp();
            let cmp = self.tmp();
            let _ = writeln!(
                self.out,
                "  {idx} = phi i64 [ 0, %{pre} ], [ {next_idx}, %{latch} ]"
            );
            let _ = writeln!(self.out, "  {cmp} = icmp ult i64 {idx}, {}", al.len);
            let _ = writeln!(self.out, "  br i1 {cmp}, label %{body}, label %{done}");
            let _ = writeln!(self.out, "{body}:");
            if let Some(sk) = skip_idx {
                let is_skip = self.tmp();
                let _ = writeln!(self.out, "  {is_skip} = icmp eq i64 {idx}, {sk}");
                let _ = writeln!(self.out, "  br i1 {is_skip}, label %{latch}, label %{dol}");
                let _ = writeln!(self.out, "{dol}:");
            }
            let off = self.tmp();
            let gep = self.tmp();
            let _ = writeln!(self.out, "  {off} = mul i64 {idx}, {esz}");
            let _ = writeln!(
                self.out,
                "  {gep} = getelementptr i8, ptr {arr_ptr}, i64 {off}"
            );
            let ev = self.load_mem_at(&gep, 16, al.elem_ty);
            if is_rc_or_inline_array(al.elem_ty) && al.elem_ty != IrType::FnPtr {
                let _ = writeln!(self.out, "  call void @gob_rc_inc(ptr {ev})");
            }
            let _ = writeln!(self.out, "  br label %{latch}");
            let _ = writeln!(self.out, "{latch}:");
            let _ = writeln!(self.out, "  {next_idx} = add i64 {idx}, 1");
            let _ = writeln!(self.out, "  br label %{hdr}");
            let _ = writeln!(self.out, "{done}:");
        }
    }

    fn emit_set_vec_drop_fn(&mut self, vec_ptr: &str, elem_ty: IrType) {
        match elem_ty {
            IrType::StructPtr(sid)
                if !self.ir.structs[sid.0 as usize].is_closure_env
                    && self.struct_has_rc_fields(sid) =>
            {
                let _ = writeln!(
                    self.out,
                    "  call void @gob_vec_set_drop_fn(ptr {vec_ptr}, ptr @__gob_drop_struct_{})",
                    sid.0
                );
            }
            IrType::EnumPtr(eid) if self.enum_has_rc_payloads(eid) => {
                let _ = writeln!(
                    self.out,
                    "  call void @gob_vec_set_drop_fn(ptr {vec_ptr}, ptr @__gob_drop_enum_{})",
                    eid.0
                );
            }
            IrType::InlineArray(aid)
                if gobln_ir::inline_array_elem_needs_drop(aid, &self.ir.inline_arrays) =>
            {
                let _ = writeln!(
                    self.out,
                    "  call void @gob_vec_set_drop_fn(ptr {vec_ptr}, ptr @__gob_drop_array_{})",
                    aid.0
                );
            }
            _ => {}
        }
    }

    fn emit_array_drop_helpers(&mut self) {
        for aid_idx in 0..self.ir.inline_arrays.len() {
            let aid = gobln_ir::ArrayLayoutId(aid_idx as u32);
            if !gobln_ir::inline_array_elem_needs_drop(aid, &self.ir.inline_arrays) {
                continue;
            }
            let _ = writeln!(
                self.out,
                "define internal void @__gob_drop_array_{aid_idx}(ptr %p) {{"
            );
            let _ = writeln!(self.out, "entry:");
            let _ = writeln!(self.out, "  %is_null = icmp eq ptr %p, null");
            let _ = writeln!(self.out, "  br i1 %is_null, label %done, label %check");
            let _ = writeln!(self.out, "check:");
            let _ = writeln!(self.out, "  %rc = load i64, ptr %p");
            let _ = writeln!(self.out, "  %immortal = icmp sle i64 %rc, 0");
            let _ = writeln!(self.out, "  br i1 %immortal, label %done, label %dec");
            let _ = writeln!(self.out, "dec:");
            let _ = writeln!(self.out, "  %next = sub i64 %rc, 1");
            let _ = writeln!(self.out, "  store i64 %next, ptr %p");
            let _ = writeln!(self.out, "  %is_zero = icmp eq i64 %next, 0");
            let _ = writeln!(self.out, "  br i1 %is_zero, label %drop_elems, label %done");
            let _ = writeln!(self.out, "drop_elems:");
            self.emit_llvm_inline_array_drop_elems("%p", aid);
            let _ = writeln!(self.out, "  call void @gob_free(ptr %p)");
            let _ = writeln!(self.out, "  br label %done");
            let _ = writeln!(self.out, "done:");
            let _ = writeln!(self.out, "  ret void");
            let _ = writeln!(self.out, "}}\n");
        }
    }

    fn emit_enum_drop_helpers(&mut self) {
        for eid_idx in 0..self.ir.enums.len() {
            let eid = EnumId(eid_idx as u32);
            if !self.enum_has_rc_payloads(eid) {
                continue;
            }
            let el = &self.ir.enums[eid_idx];
            if el.is_unit_only {
                continue;
            }
            let rc_variants: Vec<(u32, Vec<(u64, IrType)>)> = el
                .variants
                .iter()
                .enumerate()
                .filter_map(|(vi, v)| {
                    let fields: Vec<(u64, IrType)> = v
                        .payloads
                        .iter()
                        .enumerate()
                        .filter(|(_, p)| is_rc_or_inline_array(p.ty))
                        .map(|(pi, p)| {
                            (
                                self.layouts.enums[eid_idx].variants[vi].payload_offsets[pi],
                                p.ty,
                            )
                        })
                        .collect();
                    if fields.is_empty() {
                        None
                    } else {
                        Some((v.tag, fields))
                    }
                })
                .collect();
            let _ = writeln!(
                self.out,
                "define internal void @__gob_drop_enum_{eid_idx}(ptr %p) {{"
            );
            let _ = writeln!(self.out, "entry:");
            let _ = writeln!(self.out, "  %is_null = icmp eq ptr %p, null");
            let _ = writeln!(self.out, "  br i1 %is_null, label %done, label %check");
            let _ = writeln!(self.out, "check:");
            let _ = writeln!(self.out, "  %rc = load i64, ptr %p");
            let _ = writeln!(self.out, "  %immortal = icmp sle i64 %rc, 0");
            let _ = writeln!(self.out, "  br i1 %immortal, label %done, label %dec");
            let _ = writeln!(self.out, "dec:");
            let _ = writeln!(self.out, "  %next = sub i64 %rc, 1");
            let _ = writeln!(self.out, "  store i64 %next, ptr %p");
            let _ = writeln!(self.out, "  %is_zero = icmp eq i64 %next, 0");
            let _ = writeln!(self.out, "  br i1 %is_zero, label %drop_tag, label %done");
            let _ = writeln!(self.out, "drop_tag:");
            let _ = writeln!(self.out, "  %tp = getelementptr i8, ptr %p, i64 8");
            let _ = writeln!(self.out, "  %tag = load i64, ptr %tp");
            let _ = writeln!(self.out, "  switch i64 %tag, label %free_box [");
            for (tag, _) in &rc_variants {
                let _ = writeln!(self.out, "    i64 {tag}, label %v_{tag}");
            }
            let _ = writeln!(self.out, "  ]");
            for (tag, fields) in rc_variants {
                let _ = writeln!(self.out, "v_{tag}:");
                for (fi, (off, fty)) in fields.into_iter().enumerate() {
                    if fty == IrType::FnPtr {
                        let _ = writeln!(
                            self.out,
                            "  %efp_{tag}_{fi} = getelementptr i8, ptr %p, i64 {}",
                            off + 8
                        );
                        let _ = writeln!(
                            self.out,
                            "  %efv_{tag}_{fi} = load ptr, ptr %efp_{tag}_{fi}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  call void @gob_rc_dec(ptr %efv_{tag}_{fi}, i32 9)"
                        );
                    } else if let IrType::StructPtr(child_sid) = fty
                        && self.ir.structs[child_sid.0 as usize].is_closure_env
                    {
                        let _ = writeln!(
                            self.out,
                            "  %efp_{tag}_{fi} = getelementptr i8, ptr %p, i64 {off}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  %efv_{tag}_{fi} = load ptr, ptr %efp_{tag}_{fi}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  call void @gob_rc_dec(ptr %efv_{tag}_{fi}, i32 9)"
                        );
                    } else if let IrType::StructPtr(child_sid) = fty
                        && self.struct_has_rc_fields(child_sid)
                    {
                        let _ = writeln!(
                            self.out,
                            "  %efp_{tag}_{fi} = getelementptr i8, ptr %p, i64 {off}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  %efv_{tag}_{fi} = load ptr, ptr %efp_{tag}_{fi}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  call void @__gob_drop_struct_{}(ptr %efv_{tag}_{fi})",
                            child_sid.0
                        );
                    } else if let IrType::EnumPtr(child_eid) = fty
                        && self.enum_has_rc_payloads(child_eid)
                    {
                        let _ = writeln!(
                            self.out,
                            "  %efp_{tag}_{fi} = getelementptr i8, ptr %p, i64 {off}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  %efv_{tag}_{fi} = load ptr, ptr %efp_{tag}_{fi}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  call void @__gob_drop_enum_{}(ptr %efv_{tag}_{fi})",
                            child_eid.0
                        );
                    } else if let IrType::InlineArray(child_aid) = fty {
                        let _ = writeln!(
                            self.out,
                            "  %efp_{tag}_{fi} = getelementptr i8, ptr %p, i64 {off}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  %efv_{tag}_{fi} = load ptr, ptr %efp_{tag}_{fi}"
                        );
                        if gobln_ir::inline_array_elem_needs_drop(child_aid, &self.ir.inline_arrays)
                        {
                            let _ = writeln!(
                                self.out,
                                "  call void @__gob_drop_array_{}(ptr %efv_{tag}_{fi})",
                                child_aid.0
                            );
                        } else {
                            let _ = writeln!(
                                self.out,
                                "  call void @gob_rc_dec(ptr %efv_{tag}_{fi}, i32 0)"
                            );
                        }
                    } else if let Some(kind) = fty.rc_kind() {
                        let k = rc_kind_code(kind);
                        let _ = writeln!(
                            self.out,
                            "  %efp_{tag}_{fi} = getelementptr i8, ptr %p, i64 {off}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  %efv_{tag}_{fi} = load ptr, ptr %efp_{tag}_{fi}"
                        );
                        let _ = writeln!(
                            self.out,
                            "  call void @gob_rc_dec(ptr %efv_{tag}_{fi}, i32 {k})"
                        );
                    }
                }
                let _ = writeln!(self.out, "  br label %free_box");
            }
            let _ = writeln!(self.out, "free_box:");
            let _ = writeln!(self.out, "  call void @gob_free(ptr %p)");
            let _ = writeln!(self.out, "  br label %done");
            let _ = writeln!(self.out, "done:");
            let _ = writeln!(self.out, "  ret void");
            let _ = writeln!(self.out, "}}\n");
        }
    }

    fn emit_struct_drop_helpers(&mut self) {
        for sid_idx in 0..self.ir.structs.len() {
            let sid = StructId(sid_idx as u32);
            if !self.struct_has_rc_fields(sid) {
                continue;
            }
            let fields: Vec<(u64, IrType)> = self.ir.structs[sid_idx]
                .fields
                .iter()
                .enumerate()
                .filter(|(_, f)| is_rc_or_inline_array(f.ty))
                .map(|(i, f)| (self.layouts.structs[sid_idx].field_offsets[i], f.ty))
                .collect();
            let _ = writeln!(
                self.out,
                "define internal void @__gob_drop_struct_{sid_idx}(ptr %p) {{"
            );
            let _ = writeln!(self.out, "entry:");
            let _ = writeln!(self.out, "  %is_null = icmp eq ptr %p, null");
            let _ = writeln!(self.out, "  br i1 %is_null, label %done, label %check");
            let _ = writeln!(self.out, "check:");
            let _ = writeln!(self.out, "  %rc = load i64, ptr %p");
            let _ = writeln!(self.out, "  %immortal = icmp sle i64 %rc, 0");
            let _ = writeln!(self.out, "  br i1 %immortal, label %done, label %dec");
            let _ = writeln!(self.out, "dec:");
            let _ = writeln!(self.out, "  %next = sub i64 %rc, 1");
            let _ = writeln!(self.out, "  store i64 %next, ptr %p");
            let _ = writeln!(self.out, "  %is_zero = icmp eq i64 %next, 0");
            let _ = writeln!(
                self.out,
                "  br i1 %is_zero, label %drop_fields, label %done"
            );
            let _ = writeln!(self.out, "drop_fields:");
            for (fi, (off, fty)) in fields.into_iter().enumerate() {
                if fty == IrType::FnPtr {
                    let _ = writeln!(
                        self.out,
                        "  %fp_{fi} = getelementptr i8, ptr %p, i64 {}",
                        off + 8
                    );
                    let _ = writeln!(self.out, "  %fv_{fi} = load ptr, ptr %fp_{fi}");
                    let _ = writeln!(self.out, "  call void @gob_rc_dec(ptr %fv_{fi}, i32 9)");
                } else if let IrType::StructPtr(child_sid) = fty
                    && self.ir.structs[child_sid.0 as usize].is_closure_env
                {
                    let _ = writeln!(self.out, "  %fp_{fi} = getelementptr i8, ptr %p, i64 {off}");
                    let _ = writeln!(self.out, "  %fv_{fi} = load ptr, ptr %fp_{fi}");
                    let _ = writeln!(self.out, "  call void @gob_rc_dec(ptr %fv_{fi}, i32 9)");
                } else if let IrType::StructPtr(child_sid) = fty
                    && self.struct_has_rc_fields(child_sid)
                {
                    let _ = writeln!(self.out, "  %fp_{fi} = getelementptr i8, ptr %p, i64 {off}");
                    let _ = writeln!(self.out, "  %fv_{fi} = load ptr, ptr %fp_{fi}");
                    let _ = writeln!(
                        self.out,
                        "  call void @__gob_drop_struct_{}(ptr %fv_{fi})",
                        child_sid.0
                    );
                } else if let IrType::EnumPtr(child_eid) = fty
                    && self.enum_has_rc_payloads(child_eid)
                {
                    let _ = writeln!(self.out, "  %fp_{fi} = getelementptr i8, ptr %p, i64 {off}");
                    let _ = writeln!(self.out, "  %fv_{fi} = load ptr, ptr %fp_{fi}");
                    let _ = writeln!(
                        self.out,
                        "  call void @__gob_drop_enum_{}(ptr %fv_{fi})",
                        child_eid.0
                    );
                } else if let IrType::InlineArray(child_aid) = fty {
                    let _ = writeln!(self.out, "  %fp_{fi} = getelementptr i8, ptr %p, i64 {off}");
                    let _ = writeln!(self.out, "  %fv_{fi} = load ptr, ptr %fp_{fi}");
                    if gobln_ir::inline_array_elem_needs_drop(child_aid, &self.ir.inline_arrays) {
                        let _ = writeln!(
                            self.out,
                            "  call void @__gob_drop_array_{}(ptr %fv_{fi})",
                            child_aid.0
                        );
                    } else {
                        let _ = writeln!(self.out, "  call void @gob_rc_dec(ptr %fv_{fi}, i32 0)");
                    }
                } else if let Some(kind) = fty.rc_kind() {
                    let k = rc_kind_code(kind);
                    let _ = writeln!(self.out, "  %fp_{fi} = getelementptr i8, ptr %p, i64 {off}");
                    let _ = writeln!(self.out, "  %fv_{fi} = load ptr, ptr %fp_{fi}");
                    let _ = writeln!(self.out, "  call void @gob_rc_dec(ptr %fv_{fi}, i32 {k})");
                }
            }
            let _ = writeln!(self.out, "  call void @gob_free(ptr %p)");
            let _ = writeln!(self.out, "  br label %done");
            let _ = writeln!(self.out, "done:");
            let _ = writeln!(self.out, "  ret void");
            let _ = writeln!(self.out, "}}\n");
        }
    }

    fn emit_env_drop_helpers(&mut self) {
        for &sid in &self.env_drop_structs.clone() {
            let sid_idx = sid.0 as usize;
            let sym = self.env_drop_names[&sid].clone();
            let fields: Vec<(u64, IrType)> = self.ir.structs[sid_idx]
                .fields
                .iter()
                .enumerate()
                .filter(|(_, f)| is_rc_or_inline_array(f.ty))
                .map(|(i, f)| (self.layouts.structs[sid_idx].field_offsets[i], f.ty))
                .collect();
            let _ = writeln!(self.out, "define internal void {sym}(ptr %p) {{");
            let _ = writeln!(self.out, "entry:");
            for (fi, (off, fty)) in fields.into_iter().enumerate() {
                if fty == IrType::FnPtr {
                    let _ = writeln!(
                        self.out,
                        "  %fp_{fi} = getelementptr i8, ptr %p, i64 {}",
                        off + 8
                    );
                    let _ = writeln!(self.out, "  %fv_{fi} = load ptr, ptr %fp_{fi}");
                    let _ = writeln!(self.out, "  call void @gob_rc_dec(ptr %fv_{fi}, i32 9)");
                } else if let IrType::StructPtr(child_sid) = fty
                    && self.ir.structs[child_sid.0 as usize].is_closure_env
                {
                    let _ = writeln!(self.out, "  %fp_{fi} = getelementptr i8, ptr %p, i64 {off}");
                    let _ = writeln!(self.out, "  %fv_{fi} = load ptr, ptr %fp_{fi}");
                    let _ = writeln!(self.out, "  call void @gob_rc_dec(ptr %fv_{fi}, i32 9)");
                } else if let IrType::StructPtr(child_sid) = fty
                    && self.struct_has_rc_fields(child_sid)
                {
                    let _ = writeln!(self.out, "  %fp_{fi} = getelementptr i8, ptr %p, i64 {off}");
                    let _ = writeln!(self.out, "  %fv_{fi} = load ptr, ptr %fp_{fi}");
                    let _ = writeln!(
                        self.out,
                        "  call void @__gob_drop_struct_{}(ptr %fv_{fi})",
                        child_sid.0
                    );
                } else if let IrType::EnumPtr(child_eid) = fty
                    && self.enum_has_rc_payloads(child_eid)
                {
                    let _ = writeln!(self.out, "  %fp_{fi} = getelementptr i8, ptr %p, i64 {off}");
                    let _ = writeln!(self.out, "  %fv_{fi} = load ptr, ptr %fp_{fi}");
                    let _ = writeln!(
                        self.out,
                        "  call void @__gob_drop_enum_{}(ptr %fv_{fi})",
                        child_eid.0
                    );
                } else if let IrType::InlineArray(child_aid) = fty {
                    let _ = writeln!(self.out, "  %fp_{fi} = getelementptr i8, ptr %p, i64 {off}");
                    let _ = writeln!(self.out, "  %fv_{fi} = load ptr, ptr %fp_{fi}");
                    if gobln_ir::inline_array_elem_needs_drop(child_aid, &self.ir.inline_arrays) {
                        let _ = writeln!(
                            self.out,
                            "  call void @__gob_drop_array_{}(ptr %fv_{fi})",
                            child_aid.0
                        );
                    } else {
                        let _ = writeln!(self.out, "  call void @gob_rc_dec(ptr %fv_{fi}, i32 0)");
                    }
                } else if let Some(kind) = fty.rc_kind() {
                    let k = rc_kind_code(kind);
                    let _ = writeln!(self.out, "  %fp_{fi} = getelementptr i8, ptr %p, i64 {off}");
                    let _ = writeln!(self.out, "  %fv_{fi} = load ptr, ptr %fp_{fi}");
                    let _ = writeln!(self.out, "  call void @gob_rc_dec(ptr %fv_{fi}, i32 {k})");
                }
            }
            let _ = writeln!(self.out, "  ret void");
            let _ = writeln!(self.out, "}}\n");
        }
    }

    fn emit_closure_thunk(&mut self, fid: FuncId) {
        let target = &self.ir.functions[fid.0 as usize];
        let sym = self.fn_sym(fid);
        let tsym = self.closure_thunk_names[&fid].clone();
        let mut param_sigs = vec!["ptr %_env".to_string()];
        let mut call_args = Vec::new();
        for (idx, &(_, ty, _)) in target.params.iter().enumerate() {
            if ty == IrType::Unit {
                continue;
            }
            let lt = llvm_ty(ty);
            param_sigs.push(format!("{lt} %a{idx}"));
            call_args.push(format!("{lt} %a{idx}"));
        }
        let rt = llvm_ty(target.ret_type);
        let cc = self.fn_call_cc(fid);
        let _ = writeln!(
            self.out,
            "define internal {rt} {tsym}({}) {{",
            param_sigs.join(", ")
        );
        let _ = writeln!(self.out, "entry:");
        if target.ret_type == IrType::Unit {
            let _ = writeln!(
                self.out,
                "  call {cc}void {sym}({})",
                call_args.join(", ")
            );
            let _ = writeln!(self.out, "  ret void");
        } else {
            let _ = writeln!(
                self.out,
                "  %r = call {cc}{rt} {sym}({})",
                call_args.join(", ")
            );
            let _ = writeln!(self.out, "  ret {rt} %r");
        }
        let _ = writeln!(self.out, "}}\n");
    }

    fn emit_c_main(&mut self) {
        match self.mode {
            EmitMode::Executable => {
                self.out
                    .push_str("define i32 @main(i32 %argc, ptr %argv) {\nentry:\n");
                self.out
                    .push_str("  call void @gob_sys_init_args(i32 %argc, ptr %argv)\n");
                if let Some(entry_id) = self.ir.entry_func {
                    let ret_ty = self.ir.functions[entry_id.0 as usize].ret_type;
                    let sym = self.fn_sym(entry_id);
                    match ret_ty {
                        IrType::Unit => {
                            let _ = writeln!(self.out, "  call void {sym}()\n  ret i32 0");
                        }
                        IrType::I32 | IrType::U32 | IrType::EnumScalar(_) => {
                            let _ = writeln!(self.out, "  %rv = call i32 {sym}()\n  ret i32 %rv");
                        }
                        IrType::U8 => {
                            let _ = writeln!(
                                self.out,
                                "  %rv = call i8 {sym}()\n  %c = zext i8 %rv to i32\n  ret i32 %c"
                            );
                        }
                        IrType::U16 => {
                            let _ = writeln!(
                                self.out,
                                "  %rv = call i16 {sym}()\n  %c = zext i16 %rv to i32\n  ret i32 %c"
                            );
                        }
                        IrType::Bool => {
                            let _ = writeln!(
                                self.out,
                                "  %rv = call i1 {sym}()\n  %c = zext i1 %rv to i32\n  ret i32 %c"
                            );
                        }
                        IrType::I64 | IrType::U64 | IrType::Usize => {
                            let _ = writeln!(
                                self.out,
                                "  %rv = call i64 {sym}()\n  %c = trunc i64 %rv to i32\n  ret i32 %c"
                            );
                        }
                        IrType::F32 => {
                            let _ = writeln!(
                                self.out,
                                "  %rv = call float {sym}()\n  %c = fptosi float %rv to i32\n  ret i32 %c"
                            );
                        }
                        IrType::F64 => {
                            let _ = writeln!(
                                self.out,
                                "  %rv = call double {sym}()\n  %c = fptosi double %rv to i32\n  ret i32 %c"
                            );
                        }
                        _ => {
                            let _ = writeln!(self.out, "  %_ = call ptr {sym}()\n  ret i32 0");
                        }
                    }
                } else {
                    self.out.push_str("  ret i32 0\n");
                }
                self.out.push_str("}\n");
            }
            EmitMode::TestRunner => {
                self.out
                    .push_str("define i32 @main(i32 %argc, ptr %argv) {\nentry:\n");
                self.out
                    .push_str("  call void @gob_sys_init_args(i32 %argc, ptr %argv)\n");
                self.out.push_str("  %has_arg = icmp sgt i32 %argc, 1\n");
                self.out
                    .push_str("  br i1 %has_arg, label %run_one, label %run_all\n");
                self.out.push_str("run_one:\n");
                self.out
                    .push_str("  %arg1_slot = getelementptr ptr, ptr %argv, i64 1\n");
                self.out.push_str("  %arg1 = load ptr, ptr %arg1_slot\n");
                self.out.push_str("  %idx = call i32 @atoi(ptr %arg1)\n");
                self.out.push_str("  switch i32 %idx, label %bad_idx [\n");
                for (i, _) in self.ir.tests.iter().enumerate() {
                    let _ = writeln!(self.out, "    i32 {i}, label %test_{i}");
                }
                self.out.push_str("  ]\n");
                for (i, t) in self.ir.tests.iter().enumerate() {
                    let sym = self.fn_sym(t.func);
                    let _ = writeln!(self.out, "test_{i}:\n  call void {sym}()\n  ret i32 0");
                }
                self.out.push_str("bad_idx:\n  ret i32 1\n");
                self.out.push_str("run_all:\n");
                for t in &self.ir.tests {
                    let sym = self.fn_sym(t.func);
                    let _ = writeln!(self.out, "  call void {sym}()");
                }
                self.out.push_str("  ret i32 0\n}\n");
            }
        }
    }
}

/// Identifies non-escaping local `StructNew`/`EnumNew` definitions that can be stack-allocated
/// in the function entry block so LLVM SROA promotes their fields straight into CPU registers.
fn find_stack_promotable_allocs(
    ir_fn: &IrFunction,
    layouts: &NativeLayouts,
) -> HashMap<LocalId, u64> {
    // Find blocks that are part of loops (any block with >= 2 predecessors or backward jump target).
    let mut pred_counts = vec![0usize; ir_fn.blocks.len()];
    let mut back_edge_targets = HashSet::new();
    for (bi, bb) in ir_fn.blocks.iter().enumerate() {
        let mut add = |t: u32| {
            if (t as usize) < pred_counts.len() {
                pred_counts[t as usize] += 1;
            }
            if (t as usize) <= bi {
                back_edge_targets.insert(t);
            }
        };
        match &bb.term {
            Terminator::Jump { target } => add(target.0),
            Terminator::Branch {
                then_bb, else_bb, ..
            } => {
                add(then_bb.0);
                add(else_bb.0);
            }
            Terminator::Switch { cases, default, .. } => {
                for &(_, t) in cases {
                    add(t.0);
                }
                add(default.0);
            }
            Terminator::Return { .. }
            | Terminator::ReturnMulti { .. }
            | Terminator::Trap { .. }
            | Terminator::Unreachable => {}
        }
    }

    let mut candidates: HashMap<LocalId, u64> = HashMap::new();
    let mut def_count: HashMap<LocalId, usize> = HashMap::new();
    let mut disqualified: HashSet<LocalId> = HashSet::new();
    for &(lid, _, _) in &ir_fn.params {
        disqualified.insert(lid);
    }

    for (bi, bb) in ir_fn.blocks.iter().enumerate() {
        let in_potential_loop = back_edge_targets.contains(&(bi as u32));
        for inst in &bb.insts {
            // Count ALL definitions of every local (not just StructNew/EnumNew) so a local
            // defined by both a StructNew/EnumNew and another instruction (e.g. Copy on a
            // sibling branch) is never misclassified as stack-promotable (which would elide
            // RcDec on heap values flowing in along the other branch).
            for d in gobln_ir::effects::inst_defs(inst) {
                *def_count.entry(d).or_insert(0) += 1;
            }
            match inst {
                IrInst::StructNew { dst, struct_id, .. } => {
                    let is_env = layouts.structs[struct_id.0 as usize].is_closure_env;
                    let has_rc_fields = ir_fn
                        .locals
                        .get(dst.0 as usize)
                        .is_some_and(|_| layouts.structs[struct_id.0 as usize].has_rc_fields);
                    if !in_potential_loop && !has_rc_fields && !is_env {
                        candidates.insert(*dst, layouts.structs[struct_id.0 as usize].total_size);
                    } else {
                        disqualified.insert(*dst);
                    }
                }
                IrInst::EnumNew {
                    dst,
                    enum_id,
                    tag,
                    payloads,
                } => {
                    if !in_potential_loop
                        && !layouts.enums[enum_id.0 as usize].is_unit_only
                        && !payloads.is_empty()
                    {
                        candidates.insert(
                            *dst,
                            layouts.enums[enum_id.0 as usize].variants[*tag as usize].total_size,
                        );
                    } else {
                        disqualified.insert(*dst);
                    }
                }
                _ => {}
            }

            // Disqualify any local that escapes into another aggregate, collection, call, copy, or return.
            match inst {
                IrInst::StructGet { .. }
                | IrInst::EnumTag { .. }
                | IrInst::EnumPayloadGet { .. }
                | IrInst::RcInc { .. }
                | IrInst::RcDec { .. }
                | IrInst::RcIsUnique { .. } => {}
                IrInst::Copy { src, .. } => {
                    disqualified.insert(*src);
                }
                IrInst::StructNew { fields, .. } => {
                    for &f in fields {
                        disqualified.insert(f);
                    }
                }
                IrInst::EnumNew { payloads, .. } => {
                    for &p in payloads {
                        disqualified.insert(p);
                    }
                }
                IrInst::StructSetInPlace { base, value, .. } => {
                    disqualified.insert(*base);
                    disqualified.insert(*value);
                }
                IrInst::ClosureMake { env, .. } => {
                    disqualified.insert(*env);
                }
                IrInst::Call { args, .. }
                | IrInst::CallMulti { args, .. }
                | IrInst::CallIndirect { args, .. }
                | IrInst::DictCall { args, .. }
                | IrInst::EffectCall { args, .. }
                | IrInst::ExternCall { args, .. }
                | IrInst::HostCall { args, .. } => {
                    for &a in args {
                        disqualified.insert(a);
                    }
                }
                IrInst::EffectDictNew { env_ptr, .. }
                | IrInst::AsyncOffloadCall { env_ptr, .. }
                | IrInst::AsyncTimeoutCall { env_ptr, .. } => {
                    if let Some(ep) = env_ptr {
                        disqualified.insert(*ep);
                    }
                }
                IrInst::VecFromElems { elems, .. } | IrInst::InlineArrayNew { elems, .. } => {
                    for &e in elems {
                        disqualified.insert(e);
                    }
                }
                IrInst::VecPush { val, .. }
                | IrInst::VecSet { val, .. }
                | IrInst::DequePush { val, .. }
                | IrInst::HeapPush { val, .. }
                | IrInst::GridSet { val, .. } => {
                    disqualified.insert(*val);
                }
                IrInst::GridNew { fill, .. } => {
                    disqualified.insert(*fill);
                }
                IrInst::MapInsert { key, val, .. } | IrInst::SortedMapInsert { key, val, .. } => {
                    disqualified.insert(*key);
                    disqualified.insert(*val);
                }
                IrInst::MapGet { key, .. }
                | IrInst::MapContains { key, .. }
                | IrInst::MapRemove { key, .. }
                | IrInst::SortedMapGet { key, .. } => {
                    disqualified.insert(*key);
                }
                _ => {}
            }
        }
        match &bb.term {
            Terminator::Return { value: Some(v) } => {
                disqualified.insert(*v);
            }
            Terminator::ReturnMulti { values } => {
                for v in values {
                    disqualified.insert(*v);
                }
            }
            _ => {}
        }
    }

    candidates
        .into_iter()
        .filter(|(lid, _)| {
            !disqualified.contains(lid) && def_count.get(lid).copied().unwrap_or(0) == 1
        })
        .collect()
}

fn rc_kind_code(kind: RcKind) -> i32 {
    match kind {
        RcKind::Simple => 0,
        RcKind::WithDataAt16 => 1,
        RcKind::WithDataAt20 => 2,
        RcKind::WithDataAt12 => 3,
        RcKind::Map => 4,
        RcKind::EffectDict => 5,
        RcKind::ManagedPtr => 6,
        RcKind::Slice => 7,
        RcKind::BigInt => 8,
        RcKind::ClosureEnv => 9,
        RcKind::SortedMap => 10,
        RcKind::Grid => 11,
        RcKind::Regex => 12,
        RcKind::SoaVec => 13,
    }
}

fn zero_literal(ty: IrType) -> &'static str {
    match ty {
        IrType::Unit => "",
        IrType::Bool => "false",
        IrType::I32
        | IrType::I64
        | IrType::U8
        | IrType::U16
        | IrType::U32
        | IrType::U64
        | IrType::Usize
        | IrType::EnumScalar(_) => "0",
        IrType::F32 | IrType::F64 => "0.0",
        IrType::FnPtr => "zeroinitializer",
        _ => "null",
    }
}

#[inline]
fn is_rc_or_inline_array(ty: IrType) -> bool {
    ty.is_heap_rc() || matches!(ty, IrType::InlineArray(_))
}

fn struct_has_rc_fields_in(structs: &[gobln_ir::StructLayout], sid: StructId) -> bool {
    structs
        .get(sid.0 as usize)
        .is_some_and(|s| s.fields.iter().any(|f| is_rc_or_inline_array(f.ty)))
}

fn enum_has_rc_payloads_in(enums: &[gobln_ir::EnumLayout], eid: EnumId) -> bool {
    enums.get(eid.0 as usize).is_some_and(|e| {
        !e.is_unit_only
            && e.variants
                .iter()
                .any(|v| v.payloads.iter().any(|p| is_rc_or_inline_array(p.ty)))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StaticVecScalarWidth {
    OneByte,
    FourBytes,
    EightBytes,
}

impl StaticVecScalarWidth {
    fn llvm_elem_ty(self) -> &'static str {
        match self {
            Self::OneByte => "i8",
            Self::FourBytes => "i32",
            Self::EightBytes => "i64",
        }
    }

    fn align(self) -> u32 {
        match self {
            Self::OneByte => 1,
            Self::FourBytes => 4,
            Self::EightBytes => 8,
        }
    }
}

/// Returns the container element byte size: `1 B` for `U8`, otherwise floored at `4 B`.
/// `Grid` intentionally keeps `.max(4)` because `gob_grid_*` uses 4/8-byte slots.
fn native_container_elem_size(ty: IrType) -> u64 {
    if ty == IrType::U8 {
        1
    } else {
        native_size(ty).max(4)
    }
}

/// Returns a static element width strictly for unambiguous non-RC scalar primitives
/// (`1 B` for `u8`, `4 B` for `i32/u16/u32/f32/bool`, `8 B` for `i64/u64/usize/f64`).
/// Excludes `FnPtr`, pointers, containers, POD structs, enums, and any RC/erased slot.
fn static_scalar_vec_width(ty: IrType) -> Option<StaticVecScalarWidth> {
    match ty {
        IrType::U8 => Some(StaticVecScalarWidth::OneByte),
        IrType::I32 | IrType::U16 | IrType::U32 | IrType::F32 | IrType::Bool => {
            Some(StaticVecScalarWidth::FourBytes)
        }
        IrType::I64 | IrType::U64 | IrType::Usize | IrType::F64 => {
            Some(StaticVecScalarWidth::EightBytes)
        }
        _ => None,
    }
}

fn native_vec_elem_meta(
    elem_ty: IrType,
    structs: &[gobln_ir::StructLayout],
    enums: &[gobln_ir::EnumLayout],
    inline_arrays: &[gobln_ir::InlineArrayLayout],
) -> i64 {
    let base = native_container_elem_size(elem_ty) as i64;
    match elem_ty {
        IrType::StructPtr(sid) => {
            if structs[sid.0 as usize].is_closure_env {
                base | ((9i64 + 1) << 32)
            } else if let Some(pod) =
                gobln_ir::pod_vec_elem_layout(structs, sid, gobln_ir::PodTarget::Native64)
            {
                pod.stride as i64
            } else if struct_has_rc_fields_in(structs, sid) {
                base | (13i64 << 32)
            } else {
                base | ((0i64 + 1) << 32)
            }
        }
        IrType::EnumPtr(eid) => {
            if enum_has_rc_payloads_in(enums, eid) {
                base | (13i64 << 32)
            } else {
                base | ((0i64 + 1) << 32)
            }
        }
        IrType::InlineArray(aid) => {
            if gobln_ir::inline_array_elem_needs_drop(aid, inline_arrays) {
                base | (13i64 << 32)
            } else {
                base | ((0i64 + 1) << 32)
            }
        }
        _ => {
            if let Some(kind) = elem_ty.rc_kind() {
                let k = rc_kind_code(kind) as i64;
                base | ((k + 1) << 32)
            } else {
                base
            }
        }
    }
}

fn format_llvm_f32(v: f32) -> String {
    // LLVM requires exact IEEE-754 double hex representation for float constants.
    let d = v as f64;
    format!("0x{:016X}", d.to_bits())
}

fn format_llvm_f64(v: f64) -> String {
    format!("0x{:016X}", v.to_bits())
}

fn escape_llvm_bytes(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        if b.is_ascii_graphic() && b != b'"' && b != b'\\' {
            s.push(b as char);
        } else {
            let _ = write!(s, "\\{b:02X}");
        }
    }
    s
}

/// Returns the destination local for pure, single-destination instructions that cannot have
/// side effects or mutate other locals. Returns `None` conservatively for everything else.
fn pure_def_dst(inst: &IrInst) -> Option<LocalId> {
    match inst {
        IrInst::ConstI32 { dst, .. }
        | IrInst::ConstI64 { dst, .. }
        | IrInst::ConstU8 { dst, .. }
        | IrInst::ConstU16 { dst, .. }
        | IrInst::ConstU32 { dst, .. }
        | IrInst::ConstU64 { dst, .. }
        | IrInst::ConstUsize { dst, .. }
        | IrInst::Copy { dst, .. }
        | IrInst::UnOp { dst, .. }
        | IrInst::BinOp { dst, .. } => Some(*dst),
        _ => None,
    }
}

fn find_pure_def(
    bb_insts: &[IrInst],
    before_idx: usize,
    target: LocalId,
) -> Option<(usize, &IrInst)> {
    for i in (0..before_idx).rev() {
        let dst = pure_def_dst(&bb_insts[i])?;
        if dst == target {
            return Some((i, &bb_insts[i]));
        }
    }
    None
}

fn find_pure_def_through_copies(
    bb_insts: &[IrInst],
    mut before_idx: usize,
    mut target: LocalId,
) -> Option<(usize, &IrInst)> {
    for _ in 0..8 {
        let (def_idx, inst) = find_pure_def(bb_insts, before_idx, target)?;
        match inst {
            IrInst::Copy { src, .. } => {
                before_idx = def_idx;
                target = *src;
            }
            _ => return Some((def_idx, inst)),
        }
    }
    None
}

fn pure_window_preserves(bb_insts: &[IrInst], from: usize, to: usize, target: LocalId) -> bool {
    for inst in &bb_insts[from..to] {
        let Some(dst) = pure_def_dst(inst) else {
            return false;
        };
        if dst == target {
            return false;
        }
    }
    true
}

fn resolve_copy_root(
    bb_insts: &[IrInst],
    mut before_idx: usize,
    mut lid: LocalId,
) -> Option<(usize, LocalId)> {
    for _ in 0..8 {
        match find_pure_def(bb_insts, before_idx, lid) {
            Some((def_idx, IrInst::Copy { src, .. })) => {
                before_idx = def_idx;
                lid = *src;
            }
            Some((def_idx, _)) => return Some((def_idx, lid)),
            None => {
                if bb_insts[..before_idx]
                    .iter()
                    .all(|i| pure_def_dst(i).is_some())
                {
                    return Some((0, lid));
                }
                return None;
            }
        }
    }
    None
}

fn is_same_unmodified_local(
    bb_insts: &[IrInst],
    use_idx: usize,
    cand: LocalId,
    sub_idx: usize,
    x: LocalId,
) -> bool {
    if cand == x && pure_window_preserves(bb_insts, use_idx, sub_idx, x) {
        return true;
    }
    match (
        resolve_copy_root(bb_insts, use_idx, cand),
        resolve_copy_root(bb_insts, sub_idx, x),
    ) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

fn unsigned_all_ones(ty: IrType) -> Option<u64> {
    match ty {
        IrType::U8 => Some(u8::MAX as u64),
        IrType::U16 => Some(u16::MAX as u64),
        IrType::U32 => Some(u32::MAX as u64),
        IrType::U64 | IrType::Usize => Some(u64::MAX),
        _ => None,
    }
}

fn is_unsigned_const(
    bb_insts: &[IrInst],
    before_idx: usize,
    ty: IrType,
    lid: LocalId,
    expected: u64,
) -> bool {
    let Some((_, inst)) = find_pure_def_through_copies(bb_insts, before_idx, lid) else {
        return false;
    };
    match (ty, inst) {
        (IrType::U8, IrInst::ConstU8 { val, .. }) => u64::from(*val) == expected,
        (IrType::U16, IrInst::ConstU16 { val, .. }) => u64::from(*val) == expected,
        (IrType::U32, IrInst::ConstU32 { val, .. }) => u64::from(*val) == expected,
        (IrType::U64, IrInst::ConstU64 { val, .. }) => *val == expected,
        (IrType::Usize, IrInst::ConstUsize { val, .. }) => *val == expected,
        _ => false,
    }
}

fn is_bitnot_of(
    bb_insts: &[IrInst],
    before_idx: usize,
    ty: IrType,
    cand: LocalId,
    sub_idx: usize,
    x: LocalId,
) -> bool {
    let Some((not_idx, inst)) = find_pure_def_through_copies(bb_insts, before_idx, cand) else {
        return false;
    };
    match inst {
        IrInst::UnOp {
            op: IrUnOp::BitNot,
            operand_ty,
            operand,
            ..
        } => {
            *operand_ty == ty && is_same_unmodified_local(bb_insts, not_idx, *operand, sub_idx, x)
        }
        IrInst::BinOp {
            op: IrBinOp::BitXor,
            operand_ty,
            lhs,
            rhs,
            ..
        } => {
            let Some(all_ones) = unsigned_all_ones(ty) else {
                return false;
            };
            *operand_ty == ty
                && ((is_unsigned_const(bb_insts, not_idx, ty, *rhs, all_ones)
                    && is_same_unmodified_local(bb_insts, not_idx, *lhs, sub_idx, x))
                    || (is_unsigned_const(bb_insts, not_idx, ty, *lhs, all_ones)
                        && is_same_unmodified_local(bb_insts, not_idx, *rhs, sub_idx, x)))
        }
        _ => false,
    }
}

fn is_twos_comp_neg_of(
    bb_insts: &[IrInst],
    before_idx: usize,
    ty: IrType,
    cand: LocalId,
    sub_idx: usize,
    x: LocalId,
) -> bool {
    let Some((neg_idx, inst)) = find_pure_def_through_copies(bb_insts, before_idx, cand) else {
        return false;
    };
    match inst {
        IrInst::UnOp {
            op: IrUnOp::Neg,
            operand_ty,
            operand,
            ..
        } => {
            *operand_ty == ty && is_same_unmodified_local(bb_insts, neg_idx, *operand, sub_idx, x)
        }
        IrInst::BinOp {
            op: IrBinOp::Sub,
            operand_ty,
            lhs,
            rhs,
            ..
        } => {
            *operand_ty == ty
                && is_unsigned_const(bb_insts, neg_idx, ty, *lhs, 0)
                && is_same_unmodified_local(bb_insts, neg_idx, *rhs, sub_idx, x)
        }
        IrInst::BinOp {
            op: IrBinOp::Add,
            operand_ty,
            lhs,
            rhs,
            ..
        } => {
            *operand_ty == ty
                && ((is_unsigned_const(bb_insts, neg_idx, ty, *rhs, 1)
                    && is_bitnot_of(bb_insts, neg_idx, ty, *lhs, sub_idx, x))
                    || (is_unsigned_const(bb_insts, neg_idx, ty, *lhs, 1)
                        && is_bitnot_of(bb_insts, neg_idx, ty, *rhs, sub_idx, x)))
        }
        _ => false,
    }
}

/// Matches unsigned isolate-lowest-set-bit subtraction `x - (x & neg)` (either operand order
/// for `&`, and `neg` = `Neg(x)`, `0 - x`, `~x + 1`, `1 + ~x`, `(x ^ ALL_ONES) + 1`, or
/// `(ALL_ONES ^ x) + 1`) within the same basic block, strictly over pure single-def windows.
fn is_isolate_lowest_set_bit_sub(
    bb_insts: &[IrInst],
    sub_idx: usize,
    ty: IrType,
    x: LocalId,
    bit: LocalId,
) -> bool {
    if !ty.is_unsigned_int() {
        return false;
    }
    let Some((bit_idx, inst)) = find_pure_def_through_copies(bb_insts, sub_idx, bit) else {
        return false;
    };
    let IrInst::BinOp {
        op: IrBinOp::BitAnd,
        operand_ty,
        lhs,
        rhs,
        ..
    } = inst
    else {
        return false;
    };
    if *operand_ty != ty {
        return false;
    }
    (is_same_unmodified_local(bb_insts, bit_idx, *lhs, sub_idx, x)
        && is_twos_comp_neg_of(bb_insts, bit_idx, ty, *rhs, sub_idx, x))
        || (is_same_unmodified_local(bb_insts, bit_idx, *rhs, sub_idx, x)
            && is_twos_comp_neg_of(bb_insts, bit_idx, ty, *lhs, sub_idx, x))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gobln_ir::{BasicBlock, BlockId, IrFunction, IrModule, Ownership};

    fn make_module(
        locals: Vec<IrType>,
        params: Vec<(LocalId, IrType)>,
        insts: Vec<IrInst>,
        ret: LocalId,
    ) -> IrModule {
        let inst_locs = vec![None; insts.len()];
        let f = IrFunction {
            id: FuncId(0),
            name: "test_fn".to_string(),
            params: params
                .into_iter()
                .map(|(l, t)| (l, t, Ownership::Owned))
                .collect(),
            ret_type: locals[ret.0 as usize],
            locals,
            blocks: vec![BasicBlock {
                id: BlockId(0),
                insts,
                inst_locs,
                term: Terminator::Return { value: Some(ret) },
            }],
            effects: Default::default(),
        };
        IrModule {
            module_name: None,
            source_locs: Vec::new(),
            structs: Vec::new(),
            enums: Vec::new(),
            inline_arrays: Vec::new(),
            dicts: Vec::new(),
            extern_fns: Vec::new(),
            strings: Vec::new(),
            functions: vec![f],
            entry_func: Some(FuncId(0)),
            exports: Vec::new(),
            tests: Vec::new(),
            required_runtime_features: Default::default(),
        }
    }

    fn fn_body(ll: &str) -> &str {
        let start = ll.find("define ").expect("define");
        let end = ll[start..].find("\n}\n").expect("end brace") + start + 3;
        &ll[start..end]
    }

    #[test]
    fn isolate_lsb_sub_elides_overflow_check_for_all_valid_forms() {
        let l = |i| LocalId(i);
        // 1. x - (x & (0 - x)) with wrapping UnOp::Neg
        let insts_neg = vec![
            IrInst::UnOp { dst: l(1), op: IrUnOp::Neg, operand_ty: IrType::U64, operand: l(0) },
            IrInst::BinOp { dst: l(2), op: IrBinOp::BitAnd, operand_ty: IrType::U64, lhs: l(0), rhs: l(1) },
            IrInst::BinOp { dst: l(3), op: IrBinOp::Sub, operand_ty: IrType::U64, lhs: l(0), rhs: l(2) },
        ];
        let ir = make_module(vec![IrType::U64; 4], vec![(l(0), IrType::U64)], insts_neg, l(3));
        let ll = emit_llvm_ir(&ir, EmitMode::Executable);
        let body = fn_body(&ll);
        assert!(
            !body.contains("usub.with.overflow") && !body.contains("llvm.trap"),
            "expected no usub overflow check or trap for x - (x & -x):\n{body}"
        );

        // 2. x - ((1 + ~x) & x) (swapped add and and operands)
        let insts_not_add = vec![
            IrInst::UnOp { dst: l(1), op: IrUnOp::BitNot, operand_ty: IrType::U64, operand: l(0) },
            IrInst::ConstU64 { dst: l(2), val: 1 },
            IrInst::BinOp { dst: l(3), op: IrBinOp::Add, operand_ty: IrType::U64, lhs: l(2), rhs: l(1) },
            IrInst::BinOp { dst: l(4), op: IrBinOp::BitAnd, operand_ty: IrType::U64, lhs: l(3), rhs: l(0) },
            IrInst::BinOp { dst: l(5), op: IrBinOp::Sub, operand_ty: IrType::U64, lhs: l(0), rhs: l(4) },
        ];
        let ir = make_module(vec![IrType::U64; 6], vec![(l(0), IrType::U64)], insts_not_add, l(5));
        let ll = emit_llvm_ir(&ir, EmitMode::Executable);
        let body = fn_body(&ll);
        assert!(
            !body.contains("usub.with.overflow"),
            "expected no usub overflow check for x - ((1 + ~x) & x):\n{body}"
        );

        // 3. x - (x & ((x ^ u64::MAX) + 1)) with copy indirection
        let insts_xor = vec![
            IrInst::Copy { dst: l(1), src: l(0) },
            IrInst::ConstU64 { dst: l(2), val: u64::MAX },
            IrInst::BinOp { dst: l(3), op: IrBinOp::BitXor, operand_ty: IrType::U64, lhs: l(2), rhs: l(1) },
            IrInst::ConstU64 { dst: l(4), val: 1 },
            IrInst::BinOp { dst: l(5), op: IrBinOp::Add, operand_ty: IrType::U64, lhs: l(3), rhs: l(4) },
            IrInst::BinOp { dst: l(6), op: IrBinOp::BitAnd, operand_ty: IrType::U64, lhs: l(0), rhs: l(5) },
            IrInst::Copy { dst: l(7), src: l(6) },
            IrInst::BinOp { dst: l(8), op: IrBinOp::Sub, operand_ty: IrType::U64, lhs: l(0), rhs: l(7) },
        ];
        let ir = make_module(vec![IrType::U64; 9], vec![(l(0), IrType::U64)], insts_xor, l(8));
        let ll = emit_llvm_ir(&ir, EmitMode::Executable);
        let body = fn_body(&ll);
        assert!(
            !body.contains("usub.with.overflow"),
            "expected no usub overflow check for xor+1 form:\n{body}"
        );

        // 4. x - (x & (0 - x)) — only the outer subtraction is elided (no second usub call).
        let insts_zero_sub = vec![
            IrInst::ConstU64 { dst: l(1), val: 0 },
            IrInst::BinOp { dst: l(2), op: IrBinOp::Sub, operand_ty: IrType::U64, lhs: l(1), rhs: l(0) },
            IrInst::BinOp { dst: l(3), op: IrBinOp::BitAnd, operand_ty: IrType::U64, lhs: l(0), rhs: l(2) },
            IrInst::BinOp { dst: l(4), op: IrBinOp::Sub, operand_ty: IrType::U64, lhs: l(0), rhs: l(3) },
        ];
        let ir = make_module(vec![IrType::U64; 5], vec![(l(0), IrType::U64)], insts_zero_sub, l(4));
        let ll = emit_llvm_ir(&ir, EmitMode::Executable);
        let body = fn_body(&ll);
        assert_eq!(
            body.matches("call { i64, i1 } @llvm.usub.with.overflow.i64").count(),
            1,
            "outer x - bit must not emit usub.with.overflow:\n{body}"
        );
    }

    #[test]
    fn isolate_lsb_sub_keeps_overflow_check_on_non_matching_cases() {
        let l = |i| LocalId(i);
        // x - (y & -y) where x != y
        let insts_diff_xy = vec![
            IrInst::UnOp { dst: l(2), op: IrUnOp::Neg, operand_ty: IrType::U64, operand: l(1) },
            IrInst::BinOp { dst: l(3), op: IrBinOp::BitAnd, operand_ty: IrType::U64, lhs: l(1), rhs: l(2) },
            IrInst::BinOp { dst: l(4), op: IrBinOp::Sub, operand_ty: IrType::U64, lhs: l(0), rhs: l(3) },
        ];
        let ir = make_module(
            vec![IrType::U64; 5],
            vec![(l(0), IrType::U64), (l(1), IrType::U64)],
            insts_diff_xy,
            l(4),
        );
        let ll = emit_llvm_ir(&ir, EmitMode::Executable);
        assert!(
            ll.contains("call { i64, i1 } @llvm.usub.with.overflow.i64"),
            "expected usub check for x - (y & -y):\n{ll}"
        );

        // x - (x & -y) where x != y
        let insts_mixed_neg = vec![
            IrInst::UnOp { dst: l(2), op: IrUnOp::Neg, operand_ty: IrType::U64, operand: l(1) },
            IrInst::BinOp { dst: l(3), op: IrBinOp::BitAnd, operand_ty: IrType::U64, lhs: l(0), rhs: l(2) },
            IrInst::BinOp { dst: l(4), op: IrBinOp::Sub, operand_ty: IrType::U64, lhs: l(0), rhs: l(3) },
        ];
        let ir = make_module(
            vec![IrType::U64; 5],
            vec![(l(0), IrType::U64), (l(1), IrType::U64)],
            insts_mixed_neg,
            l(4),
        );
        let ll = emit_llvm_ir(&ir, EmitMode::Executable);
        assert!(
            ll.contains("call { i64, i1 } @llvm.usub.with.overflow.i64"),
            "expected usub check for x - (x & -y):\n{ll}"
        );

        // x overwritten between bit computation and subtraction
        let insts_clobber = vec![
            IrInst::UnOp { dst: l(1), op: IrUnOp::Neg, operand_ty: IrType::U64, operand: l(0) },
            IrInst::BinOp { dst: l(2), op: IrBinOp::BitAnd, operand_ty: IrType::U64, lhs: l(0), rhs: l(1) },
            IrInst::ConstU64 { dst: l(0), val: 0 },
            IrInst::BinOp { dst: l(3), op: IrBinOp::Sub, operand_ty: IrType::U64, lhs: l(0), rhs: l(2) },
        ];
        let ir = make_module(vec![IrType::U64; 4], vec![(l(0), IrType::U64)], insts_clobber, l(3));
        let ll = emit_llvm_ir(&ir, EmitMode::Executable);
        assert!(
            ll.contains("call { i64, i1 } @llvm.usub.with.overflow.i64"),
            "expected usub check when x is overwritten:\n{ll}"
        );

        // Signed subtraction stays plain (no unsigned check matching)
        let insts_signed = vec![
            IrInst::UnOp { dst: l(1), op: IrUnOp::Neg, operand_ty: IrType::I64, operand: l(0) },
            IrInst::BinOp { dst: l(2), op: IrBinOp::BitAnd, operand_ty: IrType::I64, lhs: l(0), rhs: l(1) },
            IrInst::BinOp { dst: l(3), op: IrBinOp::Sub, operand_ty: IrType::I64, lhs: l(0), rhs: l(2) },
        ];
        assert!(!is_isolate_lowest_set_bit_sub(&insts_signed, 2, IrType::I64, l(0), l(2)));
    }

    #[test]
    fn isolate_lsb_sub_runtime_edge_values() {
        let l = |i| LocalId(i);
        // Function test_fn(x: u64) -> u64 { x - (x & -x) } compiled via LLVM O2 + llc + cc
        let insts = vec![
            IrInst::UnOp { dst: l(1), op: IrUnOp::Neg, operand_ty: IrType::U64, operand: l(0) },
            IrInst::BinOp { dst: l(2), op: IrBinOp::BitAnd, operand_ty: IrType::U64, lhs: l(0), rhs: l(1) },
            IrInst::BinOp { dst: l(3), op: IrBinOp::Sub, operand_ty: IrType::U64, lhs: l(0), rhs: l(2) },
        ];
        let mut ir = make_module(vec![IrType::U64; 4], vec![(l(0), IrType::U64)], insts, l(3));
        // Keep test_fn externally callable with default C CC for the C test harness.
        ir.entry_func = None;
        ir.exports = vec![("test_fn".to_string(), FuncId(0))];
        let ll = emit_llvm_ir(&ir, EmitMode::Executable);
        let opt = crate::optimize_llvm_ir(&ll, crate::OptLevel::O2).expect("opt ok");
        assert!(
            !opt.contains("usub.with.overflow") && !opt.contains("llvm.trap"),
            "optimized IR must contain no overflow check or trap:\n{opt}"
        );
        // Strip @main from emitted IR so our C harness can provide main().
        let no_main = opt
            .split("define noundef i32 @main(")
            .next()
            .unwrap()
            .to_string();
        let tmp_dir = std::env::temp_dir().join(format!("gobln_lsb_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let ll_path = tmp_dir.join("fn.ll");
        let obj_path = tmp_dir.join("fn.o");
        let c_path = tmp_dir.join("driver.c");
        let bin_path = tmp_dir.join("driver");
        std::fs::write(&ll_path, &no_main).expect("write ll");
        let llc = std::process::Command::new("llc")
            .args(["-O2", "-filetype=obj", ll_path.to_str().unwrap(), "-o", obj_path.to_str().unwrap()])
            .output()
            .expect("llc");
        assert!(llc.status.success(), "llc failed: {}", String::from_utf8_lossy(&llc.stderr));
        let c_src = r#"
#include <stdint.h>
#include <stdio.h>
extern uint64_t __gob_fn_0_test_fn(uint64_t x);
int main(void) {
    struct { uint64_t in; uint64_t exp; } cases[] = {
        { 0ULL, 0ULL },
        { 1ULL, 0ULL },
        { UINT64_MAX, UINT64_MAX - 1ULL },
        { 1ULL << 63, 0ULL },
    };
    for (int i = 0; i < 4; i++) {
        uint64_t got = __gob_fn_0_test_fn(cases[i].in);
        if (got != cases[i].exp) {
            fprintf(stderr, "case %d: in=%llu got=%llu exp=%llu\n",
                i, (unsigned long long)cases[i].in, (unsigned long long)got, (unsigned long long)cases[i].exp);
            return 1;
        }
    }
    return 0;
}
"#;
        std::fs::write(&c_path, c_src).expect("write c");
        let link = std::process::Command::new("cc")
            .args([c_path.to_str().unwrap(), obj_path.to_str().unwrap(), "-o", bin_path.to_str().unwrap()])
            .output()
            .expect("cc link");
        assert!(link.status.success(), "cc failed: {}", String::from_utf8_lossy(&link.stderr));
        let run = std::process::Command::new(&bin_path).output().expect("run driver");
        let _ = std::fs::remove_dir_all(&tmp_dir);
        assert!(run.status.success(), "driver failed: {}", String::from_utf8_lossy(&run.stderr));
    }
}
