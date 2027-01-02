use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};

use gobln_ir::{
    ArrayLayoutId, EnumId, FuncId, HostOp, IrBigIntBinaryOp, IrBigIntUnaryOp, IrBinOp,
    IrBitUnaryOp, IrFunction, IrInst, IrMathF64BinaryOp, IrMathF64UnaryOp, IrModule, IrType,
    IrUnOp, LocalId, OPTION_TAG_NONE, OPTION_TAG_SOME, Ownership, RESULT_TAG_ERR, RESULT_TAG_OK,
    RcKind, SourceLocId, StructId, Terminator,
};
use wasm_encoder::{
    BlockType, CodeSection, ConstExpr, CustomSection, DataSection, ElementSection, Elements,
    EntityType, ExportKind, ExportSection, Function, FunctionSection, GlobalSection, GlobalType,
    ImportSection, Instruction, MemArg, MemorySection, MemoryType, Module, NameMap, NameSection,
    RefType, TableSection, TableType, TypeSection, ValType,
};

use crate::bigint_rt::{
    BI_ABS, BI_ADD, BI_BIT_LEN, BI_CMP, BI_DIV, BI_EQ, BI_FROM_I64, BI_FROM_U64, BI_GCD, BI_HASH,
    BI_IS_ZERO, BI_MOD_POW, BI_MUL, BI_NEG, BI_PARSE_RADIX, BI_POW, BI_REM, BI_SIGNUM, BI_SUB,
    BI_TO_F64, BI_TO_I64, BI_TO_STRING, BI_TO_U64, BIGINT_RT_COUNT, BIGINT_RT_NAMES,
    emit_bigint_bodies, emit_bigint_func_decls, emit_bigint_types,
};

use crate::runtime::{
    FUNC_IDX_PROC_EXIT, GLOBAL_STACK_PTR, RT_ALLOC, RT_BITSET_CONTAINS, RT_BITSET_MUTATE,
    RT_BITSET_NEW, RT_DEQUE_ENSURE_UNIQUE, RT_DEQUE_NEW, RT_DEQUE_PUSH64, RT_F64_ATAN2,
    RT_F64_CBRT, RT_F64_COS, RT_F64_EXP, RT_F64_HYPOT, RT_F64_LN, RT_F64_LOG2, RT_F64_LOG10,
    RT_F64_ROUND, RT_F64_SIN, RT_F64_TAN, RT_FREE, RT_GET_ALLOC_COUNT, RT_GET_LIVE_ALLOCS,
    RT_GRID_NEW, RT_GRID_SET, RT_HASH_KEY, RT_HEAP_POP_INPLACE, RT_HEAP_PUSH, RT_MAP_FIND_SLOT,
    RT_MAP_INSERT, RT_MAP_KEYS_OR_VALS, RT_MAP_NEW, RT_MAP_REMOVE, RT_MEMCPY, RT_MUL_MOD_U64,
    RT_RC_DEC, RT_SLICE_FROM_SLICE, RT_SLICE_FROM_VEC, RT_SLICE_TO_VEC, RT_SMAP_BSEARCH,
    RT_SMAP_INSERT, RT_SMAP_NEW, RT_STACK_ALLOC, RT_STR_APPEND, RT_STR_CMP, RT_STR_CONCAT,
    RT_STR_DATA_PTR, RT_STR_DECODE_CHAR, RT_STR_EQ, RT_STR_FORMAT_FIXED_F64, RT_STR_FROM_F64,
    RT_STR_FROM_I64, RT_STR_FROM_U8_VEC, RT_STR_JOIN, RT_STR_LINES, RT_STR_PARSE_F64, RT_STR_PUSH_CHAR,
    RT_STR_TRY_PARSE_I64, RT_STR_WITH_CAP, RT_U8_VEC_FROM_STR, RT_VEC_APPEND, RT_VEC_DROP_ELEMS, RT_VEC_ENSURE_UNIQUE,
    RT_VEC_NEW, RT_VEC_PUSH_BYTES, RT_VEC_PUSH64, RT_VEC_REVERSE, RT_VEC_SET_BYTES, RT_VEC_SET64,
    RT_VEC_SWAP, RT_VEC_TRUNCATE, RUNTIME_FUNC_NAMES, TYPE_START, TYPE_THUNK_1, TYPE_THUNK_2,
    TYPE_THUNK_3, TYPE_THUNK_4, USER_FUNC_BASE, USER_TYPE_BASE, VEC_TAG_DROP_FN_BIT,
    VEC_TAG_FN_PTR, emit_runtime_bodies_with_options, emit_runtime_func_decls,
    emit_runtime_types, ma,
};

const STATIC_DATA_BASE: u32 = 0x0100;
const SHADOW_STACK_SIZE: u32 = 65536;
const STDIN_BUF_SIZE: u32 = 4096;
const GLOBAL_STDIN_POS: u32 = 5;
const GLOBAL_STDIN_LEN: u32 = 6;

pub fn emit_wasm(ir: &IrModule) -> Vec<u8> {
    let mut emitter = WasmEmitter::new(ir, false);
    emitter.emit()
}

/// Emits a Core Wasm Reactor module exposing `memory`, minimal host/Perceus lifetime
/// helpers (`gob_init`, `gob_alloc`, `gob_free`, `gob_string_new`, `gob_string_ptr`,
/// `gob_string_len`, `gob_drop`), and uniform borrowed-`String`-arg export shims
/// for every `(name, wrapper_fid)` in `ir.exports`.
pub fn emit_wasm_reactor(ir: &IrModule) -> Vec<u8> {
    let mut emitter = WasmEmitter::new(ir, true);
    emitter.emit()
}

struct ScratchLocals {
    s0: u32,
    s1: u32,
    s2: u32,
    s64: u32,
}

const MAX_VEC_DATA_CACHE_SLOTS: usize = 16;
const MAX_VEC_ROW_CACHE_SLOTS: usize = 16;

/// Block-local cache of `GobVec` `data_ptr` (`load(vec + 16)`) and `row_ptr` (`data_ptr + wrap(idx) * stride`)
/// backed by dedicated Wasm `i32` pool locals (distinct from `scratch.s0..s2`).
/// Uses monotonic `u32` IDs for `vec_root` and `idx_root` so redefining a `LocalId` never collides with
/// earlier `Copy` aliases.
struct VecPtrCache {
    data_pool: Vec<u32>,
    row_pool: Vec<u32>,
    next_data_slot: usize,
    next_row_slot: usize,
    next_vec_root: u32,
    next_idx_root: u32,
    vec_root: HashMap<LocalId, u32>,
    idx_root: HashMap<LocalId, u32>,
    data_cache: HashMap<u32, u32>,
    row_cache: HashMap<(u32, u32, StructId), u32>,
}

impl VecPtrCache {
    fn new(data_pool: Vec<u32>, row_pool: Vec<u32>) -> Self {
        Self {
            data_pool,
            row_pool,
            next_data_slot: 0,
            next_row_slot: 0,
            next_vec_root: 1,
            next_idx_root: 1,
            vec_root: HashMap::new(),
            idx_root: HashMap::new(),
            data_cache: HashMap::new(),
            row_cache: HashMap::new(),
        }
    }

    fn reset(&mut self) {
        self.next_data_slot = 0;
        self.next_row_slot = 0;
        self.vec_root.clear();
        self.idx_root.clear();
        self.data_cache.clear();
        self.row_cache.clear();
    }

    fn get_or_alloc_vec_root(&mut self, l: LocalId) -> u32 {
        if let Some(&r) = self.vec_root.get(&l) {
            r
        } else {
            let r = self.next_vec_root;
            self.next_vec_root += 1;
            self.vec_root.insert(l, r);
            r
        }
    }

    fn get_or_alloc_idx_root(&mut self, l: LocalId) -> u32 {
        if let Some(&r) = self.idx_root.get(&l) {
            r
        } else {
            let r = self.next_idx_root;
            self.next_idx_root += 1;
            self.idx_root.insert(l, r);
            r
        }
    }

    fn invalidate_local(&mut self, l: LocalId) {
        self.vec_root.remove(&l);
        self.idx_root.remove(&l);
    }

    /// Returns a cached `data_ptr` local for `vroot`, or emits `i32.load offset=16` into a pool slot.
    /// Returns `None` if the data cache pool is exhausted (caller falls back to uncached emission).
    fn get_or_load_data_ptr(&mut self, f: &mut Function, vroot: u32, v_wl: u32) -> Option<u32> {
        if let Some(&dl) = self.data_cache.get(&vroot) {
            return Some(dl);
        }
        if self.next_data_slot >= self.data_pool.len() {
            return None;
        }
        let dl = self.data_pool[self.next_data_slot];
        self.next_data_slot += 1;
        f.instruction(&Instruction::LocalGet(v_wl));
        f.instruction(&Instruction::I32Load(ma(16, 2)));
        f.instruction(&Instruction::LocalSet(dl));
        self.data_cache.insert(vroot, dl);
        Some(dl)
    }

    /// Returns a cached `row_ptr` local for `(vroot, iroot, struct_id)`, or emits
    /// `data_ptr + idx_i32 * stride` into a pool slot (falling back to `scratch_out` if either pool is full).
    #[allow(clippy::too_many_arguments)]
    fn get_or_compute_row_ptr(
        &mut self,
        f: &mut Function,
        vroot: u32,
        iroot: u32,
        struct_id: StructId,
        v_wl: u32,
        idx_i32_wl: u32,
        stride: u32,
        scratch_out: u32,
    ) -> u32 {
        let key = (vroot, iroot, struct_id);
        if let Some(&rl) = self.row_cache.get(&key) {
            return rl;
        }
        let data_wl_opt = self.get_or_load_data_ptr(f, vroot, v_wl);
        if let Some(rl) =
            (self.next_row_slot < self.row_pool.len()).then(|| self.row_pool[self.next_row_slot])
        {
            self.next_row_slot += 1;
            if let Some(data_wl) = data_wl_opt {
                f.instruction(&Instruction::LocalGet(data_wl));
            } else {
                f.instruction(&Instruction::LocalGet(v_wl));
                f.instruction(&Instruction::I32Load(ma(16, 2)));
            }
            f.instruction(&Instruction::LocalGet(idx_i32_wl));
            f.instruction(&Instruction::I32Const(stride as i32));
            f.instruction(&Instruction::I32Mul);
            f.instruction(&Instruction::I32Add);
            f.instruction(&Instruction::LocalSet(rl));
            self.row_cache.insert(key, rl);
            rl
        } else {
            if let Some(data_wl) = data_wl_opt {
                f.instruction(&Instruction::LocalGet(data_wl));
            } else {
                f.instruction(&Instruction::LocalGet(v_wl));
                f.instruction(&Instruction::I32Load(ma(16, 2)));
            }
            f.instruction(&Instruction::LocalGet(idx_i32_wl));
            f.instruction(&Instruction::I32Const(stride as i32));
            f.instruction(&Instruction::I32Mul);
            f.instruction(&Instruction::I32Add);
            f.instruction(&Instruction::LocalSet(scratch_out));
            scratch_out
        }
    }
}

/// Conservative check: returns `true` for any instruction that may call user/runtime code,
/// reallocate/free heap memory, mutate a `GobVec` header, or expose a raw pointer.
fn may_invalidate_wasm_vec_cache(inst: &IrInst) -> bool {
    matches!(
        inst,
        IrInst::Call { .. }
            | IrInst::CallMulti { .. }
            | IrInst::CallIndirect { .. }
            | IrInst::DictCall { .. }
            | IrInst::EffectCall { .. }
            | IrInst::ExternCall { .. }
            | IrInst::HostCall { .. }
            | IrInst::AsyncAllCall { .. }
            | IrInst::AsyncRaceCall { .. }
            | IrInst::AsyncOffloadCall { .. }
            | IrInst::AsyncTimeoutCall { .. }
            | IrInst::RegexCompile { .. }
            | IrInst::RegexIsMatch { .. }
            | IrInst::RegexFind { .. }
            | IrInst::RegexFindAllPairs { .. }
            | IrInst::RegexCapturesFlat { .. }
            | IrInst::RegexCapturesAllFlat { .. }
            | IrInst::RegexReplace { .. }
            | IrInst::RegexReplaceAll { .. }
            | IrInst::RegexSplit { .. }
            | IrInst::RegexEscape { .. }
            | IrInst::RegexSliceUtf8 { .. }
            | IrInst::SqliteOpenInMemory { .. }
            | IrInst::SqliteOpen { .. }
            | IrInst::SqliteOpenCached { .. }
            | IrInst::SqliteExecute { .. }
            | IrInst::SqliteQuery { .. }
            | IrInst::SqliteTx { .. }
            | IrInst::SqliteClose { .. }
            | IrInst::PgConnect { .. }
            | IrInst::PgConnectCached { .. }
            | IrInst::PgExecute { .. }
            | IrInst::PgQuery { .. }
            | IrInst::PgTx { .. }
            | IrInst::PgClose { .. }
            | IrInst::HobCreate { .. }
            | IrInst::HobDestroy { .. }
            | IrInst::HobPollEvent { .. }
            | IrInst::HobSubmitFrame { .. }
            | IrInst::HobMeasureText { .. }
            | IrInst::HobWake { .. }
            | IrInst::VecSet { .. }
            | IrInst::VecSetUnchecked { .. }
            | IrInst::VecPush { .. }
            | IrInst::VecPop { .. }
            | IrInst::VecReverse { .. }
            | IrInst::VecEnsureUnique { .. }
            | IrInst::VecSwap { .. }
            | IrInst::VecAppend { .. }
            | IrInst::VecTruncate { .. }
            | IrInst::VecDropElems { .. }
            | IrInst::SliceViewSet { .. }
            | IrInst::StructSetInPlace { .. }
            | IrInst::InlineArraySet { .. }
            | IrInst::InlineArrayDropElems { .. }
            | IrInst::RcDec { .. }
            | IrInst::RcInc { .. }
            | IrInst::FfiFreeCStr { .. }
            | IrInst::FfiVecDataPtr { .. }
            | IrInst::FfiReadOut { .. }
            | IrInst::FfiManage { .. }
            | IrInst::DequePush { .. }
            | IrInst::DequePop { .. }
            | IrInst::MapInsert { .. }
            | IrInst::MapRemove { .. }
            | IrInst::SortedMapInsert { .. }
            | IrInst::HeapPush { .. }
            | IrInst::HeapPop { .. }
            | IrInst::GridSet { .. }
            | IrInst::BitSetInsert { .. }
            | IrInst::BitSetRemove { .. }
            | IrInst::Assert { .. }
    )
}

/// Pre-scans `ir_fn.blocks` to count the max `data_ptr` and `row_ptr` cache slots needed
/// inside any single basic block (capped at `MAX_VEC_DATA_CACHE_SLOTS` / `MAX_VEC_ROW_CACHE_SLOTS`).
fn count_max_vec_cache_slots(ir_fn: &IrFunction) -> (usize, usize) {
    let mut max_data = 0usize;
    let mut max_row = 0usize;
    for bb in &ir_fn.blocks {
        let mut vecs: std::collections::HashSet<LocalId> = std::collections::HashSet::new();
        let mut rows: std::collections::HashSet<(LocalId, LocalId, StructId)> =
            std::collections::HashSet::new();
        let mut copy_root: HashMap<LocalId, LocalId> = HashMap::new();
        for inst in &bb.insts {
            match *inst {
                IrInst::Copy { dst, src } => {
                    let r = copy_root.get(&src).copied().unwrap_or(src);
                    copy_root.insert(dst, r);
                }
                IrInst::VecFieldGet {
                    dst,
                    vec,
                    index,
                    struct_id,
                    ..
                } => {
                    let vr = copy_root.get(&vec).copied().unwrap_or(vec);
                    let ir = copy_root.get(&index).copied().unwrap_or(index);
                    vecs.insert(vr);
                    rows.insert((vr, ir, struct_id));
                    copy_root.remove(&dst);
                }
                IrInst::VecSetFields {
                    dst,
                    vec,
                    index,
                    struct_id,
                    assume_unique,
                    ref fields,
                    ..
                } => {
                    if assume_unique && fields.iter().any(|f| f.is_some()) {
                        let vr = copy_root.get(&vec).copied().unwrap_or(vec);
                        let ir = copy_root.get(&index).copied().unwrap_or(index);
                        vecs.insert(vr);
                        rows.insert((vr, ir, struct_id));
                        copy_root.insert(dst, vr);
                    } else {
                        copy_root.remove(&dst);
                    }
                }
                _ => {
                    for d in gobln_ir::effects::inst_defs(inst) {
                        copy_root.remove(&d);
                    }
                }
            }
        }
        max_data = max_data.max(vecs.len());
        max_row = max_row.max(rows.len());
    }
    (
        max_data.min(MAX_VEC_DATA_CACHE_SLOTS),
        max_row.min(MAX_VEC_ROW_CACHE_SLOTS),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum HostImport {
    WasiFdWrite,
    WasiFdRead,
    WasiClockTimeGet,
    WasiArgsSizesGet,
    WasiArgsGet,
    WasiEnvironSizesGet,
    WasiEnvironGet,
    HostSleepMs,
    HostFsReadToString,
    HostFsRead,
    HostFsWrite,
    HostFsWriteString,
    HostFsCopy,
    HostFsRename,
    HostFsRemoveFile,
    HostFsExists,
    HostFsCreateDir,
    HostFsCreateDirAll,
    HostFsRemoveDir,
    HostFsRemoveDirAll,
    HostFsReadDir,
    HostFsMetadata,
    HostFsAppend,
    HostFsAppendString,
    HostShellRun,
    HostShellRunWith,
    HostShellStreamSpawn,
    HostShellStreamPoll,
    HostShellStreamStop,
    HostAsyncYield,
    HostRegexDrop,
    HostRegexCompile,
    HostRegexIsMatch,
    HostRegexFind,
    HostRegexFindAllPairs,
    HostRegexCapturesFlat,
    HostRegexCapturesAllFlat,
    HostRegexReplace,
    HostRegexReplaceAll,
    HostRegexSplit,
    HostRegexEscape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum TableSlot {
    PackedThunk(usize),
    ClosureThunk(usize),
    ClosureBody(FuncId),
    EnvDrop(usize),
    VecStructDrop(usize),
    VecEnumDrop(usize),
    VecArrayDrop(usize),
}

struct WasmEmitter<'a> {
    ir: &'a IrModule,
    reactor: bool,
    string_offsets: Vec<u32>,
    str_empty_off: u32,
    str_true_off: u32,
    str_false_off: u32,
    str_unit_off: u32,
    str_newline_off: u32,
    str_sys_os_off: u32,
    str_sys_arch_off: u32,
    str_sys_pwd_off: u32,
    str_sys_cwd_err_off: u32,
    dict_offsets: Vec<u32>,
    enum_sentinel_offsets: HashMap<(EnumId, u32), u32>,
    thunk_funcs: Vec<(FuncId, bool)>,
    thunk_table_slot: HashMap<(FuncId, bool), u32>,
    closure_thunks: Vec<FuncId>,
    closure_thunk_slot: HashMap<FuncId, u32>,
    closure_body_slot: HashMap<FuncId, u32>,
    env_drop_structs: Vec<StructId>,
    env_drop_slot: HashMap<StructId, u32>,
    vec_drop_structs: Vec<StructId>,
    vec_drop_struct_slot: HashMap<StructId, u32>,
    vec_drop_enums: Vec<EnumId>,
    vec_drop_enum_slot: HashMap<EnumId, u32>,
    vec_drop_arrays: Vec<ArrayLayoutId>,
    vec_drop_array_slot: HashMap<ArrayLayoutId, u32>,
    table_entries: Vec<TableSlot>,
    indirect_sigs: Vec<(Vec<ValType>, Option<ValType>)>,
    indirect_sig_idx: HashMap<(Vec<ValType>, Option<ValType>), u32>,
    indirect_type_base: u32,
    extra_thunk_types: HashMap<usize, u32>,
    host_imports: Vec<HostImport>,
    host_import_idx: HashMap<HostImport, u32>,
    used_externs: Vec<u32>,
    extern_import_idx: HashMap<u32, u32>,
    extra_imports: u32,
    uses_trap: bool,
    trap_fn_idx: Option<u32>,
    wasi_args_fn_idx: Option<u32>,
    wasi_env_fn_idx: Option<u32>,
    wasi_utf8_validate_fn_idx: Option<u32>,
    wasi_read_line_fn_idx: Option<u32>,
    wasi_read_all_raw_fn_idx: Option<u32>,
    wasi_bytes_to_vec_fn_idx: Option<u32>,
    wasi_read_bytes_fn_idx: Option<u32>,
    bigint_fn_base: Option<u32>,
    trap_scratch_off: u32,
    trap_msgs: HashMap<String, (u32, u32)>,
    static_data: Vec<u8>,
    stdin_buf_off: Option<u32>,
    stack_base: u32,
    heap_base: u32,
}

impl<'a> WasmEmitter<'a> {
    fn rt(&self, id: u32) -> u32 {
        self.extra_imports + id
    }

    fn bi(&self, id: u32) -> u32 {
        self.bigint_fn_base
            .expect("bigint runtime emitted when feature required")
            + id
    }

    fn user_fn(&self, fid: FuncId) -> u32 {
        self.extra_imports + USER_FUNC_BASE + fid.0
    }

    fn thunk_type_idx(arity: usize) -> u32 {
        match arity {
            0 | 1 => TYPE_THUNK_1,
            2 => TYPE_THUNK_2,
            3 => TYPE_THUNK_3,
            _ => TYPE_THUNK_4,
        }
    }

    fn thunk_type_idx_for(&self, arity: usize) -> u32 {
        if arity <= 4 {
            Self::thunk_type_idx(arity)
        } else {
            *self
                .extra_thunk_types
                .get(&arity)
                .expect("extra thunk type registered for arity >= 5")
        }
    }

    fn push_static_str(static_data: &mut Vec<u8>, s: &str) -> u32 {
        let offset = STATIC_DATA_BASE + static_data.len() as u32;
        static_data.extend_from_slice(&(-1i32).to_le_bytes());
        static_data.extend_from_slice(&(s.len() as i32).to_le_bytes());
        static_data.extend_from_slice(s.as_bytes());
        while !static_data.len().is_multiple_of(8) {
            static_data.push(0);
        }
        offset
    }

    fn push_enum_sentinel(static_data: &mut Vec<u8>, tag: u32) -> u32 {
        while !static_data.len().is_multiple_of(8) {
            static_data.push(0);
        }
        let offset = STATIC_DATA_BASE + static_data.len() as u32;
        static_data.extend_from_slice(&(-1i32).to_le_bytes());
        static_data.extend_from_slice(&tag.to_le_bytes());
        offset
    }

    fn push_raw_bytes(static_data: &mut Vec<u8>, bytes: &[u8]) -> (u32, u32) {
        let offset = STATIC_DATA_BASE + static_data.len() as u32;
        let len = bytes.len() as u32;
        static_data.extend_from_slice(bytes);
        while !static_data.len().is_multiple_of(8) {
            static_data.push(0);
        }
        (offset, len)
    }

    fn format_trap_message(ir: &IrModule, reason: &str, loc: Option<SourceLocId>) -> String {
        if let Some(lid) = loc
            && let Some(sl) = ir.source_locs.get(lid.0 as usize)
        {
            return format!("panic: {reason} at {}:{}:{}\n", sl.file, sl.line, sl.col);
        }
        format!("panic: {reason}\n")
    }

    fn emit_trap_call(&self, f: &mut Function, reason: &str, loc: Option<SourceLocId>) {
        let msg = Self::format_trap_message(self.ir, reason, loc);
        let (ptr, len) = self.trap_msgs[&msg];
        f.instruction(&Instruction::I32Const(ptr as i32));
        f.instruction(&Instruction::I32Const(len as i32));
        f.instruction(&Instruction::Call(self.trap_fn_idx.expect("__gobln_trap")));
        f.instruction(&Instruction::Unreachable);
    }

    fn emit_trap_fn(&self) -> Function {
        // params: 0 = msg_ptr (i32), 1 = msg_len (i32)
        let mut f = Function::new([]);
        if self.reactor {
            f.instruction(&Instruction::Unreachable);
            f.instruction(&Instruction::End);
            return f;
        }
        let scratch = self.trap_scratch_off as i32;
        // Write ciovec [msg_ptr, msg_len] into static 16-byte scratch buffer (no heap/stack alloc!).
        f.instruction(&Instruction::I32Const(scratch));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::I32Const(scratch));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Store(ma(4, 2)));
        // fd_write(2 /* stderr */, scratch, 1, scratch + 8)
        f.instruction(&Instruction::I32Const(2));
        f.instruction(&Instruction::I32Const(scratch));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Const(scratch + 8));
        f.instruction(&Instruction::Call(
            self.host_import_idx[&HostImport::WasiFdWrite],
        ));
        f.instruction(&Instruction::Drop);
        f.instruction(&Instruction::Unreachable);
        f.instruction(&Instruction::End);
        f
    }

    /// Emits `__gob_wasi_args() -> i32 (Vec[String])` using standard WASI Preview 1
    /// `args_sizes_get` + `args_get`. Every string and the outer Vec have `rc = 1`.
    /// Reads one line from stdin (`fd == 0`) via `wasi_snapshot_preview1::fd_read`,
    /// reading 1 byte at a time so subsequent `Console::read_line*()` calls never lose over-read bytes.
    /// Returns `0` on immediate EOF (`saw_byte == 0`), or a `String` header (`rc = 1`) with trailing
    /// `\n` / `\r\n` stripped. Frees `buf` & `scratch` and traps on nonzero `fd_read` errno or
    /// invalid RFC 3629 UTF-8 (using the caller-supplied `(trap_msg_ptr, trap_msg_len)`).
    fn emit_wasi_read_line_fn(&self) -> Function {
        // params: 0=trap_msg_ptr, 1=trap_msg_len
        // locals: 2=scratch(16), 3=buf, 4=len, 5=cap, 6=nread, 7=byte, 8=new_buf, 9=pos, 10=shdr, 11=saw_byte
        let stdin_buf_off = self
            .stdin_buf_off
            .expect("stdin_buf_off allocated for read_line");
        let mut f = Function::new([(10, ValType::I32)]);

        // scratch = alloc(16); iov = [stdin_buf_off, STDIN_BUF_SIZE]
        f.instruction(&Instruction::I32Const(16));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalTee(2));
        f.instruction(&Instruction::I32Const(stdin_buf_off as i32));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::I32Const(STDIN_BUF_SIZE as i32));
        f.instruction(&Instruction::I32Store(ma(4, 2)));

        // cap = 64; len = 0; saw_byte = 0; buf = alloc(cap)
        f.instruction(&Instruction::I32Const(64));
        f.instruction(&Instruction::LocalSet(5));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(4));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(11));
        f.instruction(&Instruction::LocalGet(5));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(3));

        // Loop draining static 4096B stdin chunk buffer; refill via fd_read only when empty.
        f.instruction(&Instruction::Block(BlockType::Empty));
        f.instruction(&Instruction::Loop(BlockType::Empty));

        // if stdin_pos == stdin_len: refill chunk buffer
        f.instruction(&Instruction::GlobalGet(GLOBAL_STDIN_POS));
        f.instruction(&Instruction::GlobalGet(GLOBAL_STDIN_LEN));
        f.instruction(&Instruction::I32Eq);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::I32Const(8));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::Call(
            self.host_import_idx[&HostImport::WasiFdRead],
        ));
        f.instruction(&Instruction::If(BlockType::Empty));
        // Nonzero errno: free buffers and trap
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::Unreachable);
        f.instruction(&Instruction::End);

        // nread = i32.load(scratch + 8); if nread == 0 { break; }
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::I32Load(ma(8, 2)));
        f.instruction(&Instruction::LocalTee(6));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::BrIf(2));

        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::GlobalSet(GLOBAL_STDIN_POS));
        f.instruction(&Instruction::LocalGet(6));
        f.instruction(&Instruction::GlobalSet(GLOBAL_STDIN_LEN));
        f.instruction(&Instruction::End);

        // byte = stdin_buf[stdin_pos]; stdin_pos += 1; saw_byte = 1
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::LocalSet(11));
        f.instruction(&Instruction::GlobalGet(GLOBAL_STDIN_POS));
        f.instruction(&Instruction::LocalTee(9));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::GlobalSet(GLOBAL_STDIN_POS));
        f.instruction(&Instruction::I32Const(stdin_buf_off as i32));
        f.instruction(&Instruction::LocalGet(9));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Load8U(ma(0, 0)));
        f.instruction(&Instruction::LocalTee(7));

        // if byte == '\n' (10): strip optional preceding '\r' (13) and break
        f.instruction(&Instruction::I32Const(10));
        f.instruction(&Instruction::I32Eq);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32GtS);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Sub);
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Load8U(ma(0, 0)));
        f.instruction(&Instruction::I32Const(13));
        f.instruction(&Instruction::I32Eq);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Sub);
        f.instruction(&Instruction::LocalSet(4));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::Br(2));
        f.instruction(&Instruction::End);

        // if len == cap { grow buffer 2x via RT_MEMCPY }
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::LocalGet(5));
        f.instruction(&Instruction::I32Eq);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(5));
        f.instruction(&Instruction::I32Const(2));
        f.instruction(&Instruction::I32Mul);
        f.instruction(&Instruction::LocalTee(5));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalTee(8));
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::LocalSet(3));
        f.instruction(&Instruction::End);

        // buf[len] = byte; len += 1
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalGet(7));
        f.instruction(&Instruction::I32Store8(ma(0, 0)));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalSet(4));
        f.instruction(&Instruction::Br(0));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);

        // Immediate EOF (saw_byte == 0): free both buffers and return 0.
        f.instruction(&Instruction::LocalGet(11));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::Return);
        f.instruction(&Instruction::End);

        // Validate buf[0..len] as strict RFC 3629 UTF-8; free both buffers and trap if invalid.
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::Call(
            self.wasi_utf8_validate_fn_idx
                .expect("wasi_utf8_validate_fn_idx"),
        ));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::Call(self.trap_fn_idx.expect("__gobln_trap")));
        f.instruction(&Instruction::Unreachable);
        f.instruction(&Instruction::End);

        // free(scratch)
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));

        // shdr = alloc(16); [rc=1, len, cap, data=buf]
        f.instruction(&Instruction::I32Const(16));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalTee(10));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32Store(ma(4, 2)));
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::LocalGet(5));
        f.instruction(&Instruction::I32Store(ma(8, 2)));
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::I32Store(ma(12, 2)));

        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::End);
        f
    }

    /// Emits `__gob_wasi_read_all_raw(out_meta: i32) -> i32` reading stdin (`fd == 0`) to EOF
    /// in chunks (`4096` B initial, `2x` growth using bulk `memory.copy`). Writes `(len, cap)` to
    /// `[out_meta+0]` and `[out_meta+4]` and returns the heap-allocated raw byte buffer `buf`.
    fn emit_wasi_read_all_raw_fn(&self) -> Function {
        // param 0: out_meta; locals: 1=scratch(16), 2=buf, 3=len, 4=cap, 5=nread, 6=new_cap, 7=new_buf, 8=rem
        let stdin_buf_off = self
            .stdin_buf_off
            .expect("stdin_buf_off allocated for read_all_raw");
        let mut f = Function::new([(8, ValType::I32)]);

        f.instruction(&Instruction::I32Const(16));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(1));

        // rem = stdin_len - stdin_pos; cap = max(rem, 4096)
        f.instruction(&Instruction::GlobalGet(GLOBAL_STDIN_LEN));
        f.instruction(&Instruction::GlobalGet(GLOBAL_STDIN_POS));
        f.instruction(&Instruction::I32Sub);
        f.instruction(&Instruction::LocalTee(8));
        f.instruction(&Instruction::I32Const(4096));
        f.instruction(&Instruction::I32GtU);
        f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::Else);
        f.instruction(&Instruction::I32Const(4096));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalTee(4));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(2));

        // Seed buffer with any unconsumed bytes from the shared stdin chunk buffer.
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::I32Const(stdin_buf_off as i32));
        f.instruction(&Instruction::GlobalGet(GLOBAL_STDIN_POS));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::LocalSet(3));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::GlobalSet(GLOBAL_STDIN_POS));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::GlobalSet(GLOBAL_STDIN_LEN));
        f.instruction(&Instruction::Else);
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(3));
        f.instruction(&Instruction::End);

        f.instruction(&Instruction::Block(BlockType::Empty));
        f.instruction(&Instruction::Loop(BlockType::Empty));

        // Grow 2x when full.
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32Eq);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32Const(2));
        f.instruction(&Instruction::I32Mul);
        f.instruction(&Instruction::LocalTee(6));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalTee(7));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::LocalGet(7));
        f.instruction(&Instruction::LocalSet(2));
        f.instruction(&Instruction::LocalGet(6));
        f.instruction(&Instruction::LocalSet(4));
        f.instruction(&Instruction::End);

        // iov = [buf + len, cap - len]
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::I32Sub);
        f.instruction(&Instruction::I32Store(ma(4, 2)));

        // errno = fd_read(0, scratch, 1, scratch + 8)
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Const(8));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::Call(
            self.host_import_idx[&HostImport::WasiFdRead],
        ));
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::Unreachable);
        f.instruction(&Instruction::End);

        // nread = [scratch + 8]; if nread == 0 { break; }
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Load(ma(8, 2)));
        f.instruction(&Instruction::LocalTee(5));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::BrIf(1));

        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::LocalGet(5));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalSet(3));
        f.instruction(&Instruction::Br(0));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);

        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32Store(ma(4, 2)));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::End);
        f
    }

    /// Emits `__gob_wasi_bytes_to_vec_u8(buf: i32, len: i32) -> i32`.
    /// Copies `len` raw bytes from `buf` into packed `Vec[u8]` (`elem_size = 1`, `tag = 0`)
    /// via `RT_MEMCPY` and frees `buf`.
    fn emit_wasi_bytes_to_vec_fn(&self) -> Function {
        // params: 0=buf, 1=len; locals: 2=v
        let mut f = Function::new([(1, ValType::I32)]);

        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::Call(self.rt(RT_VEC_NEW)));
        f.instruction(&Instruction::Return);
        f.instruction(&Instruction::End);

        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::Call(self.rt(RT_VEC_NEW)));
        f.instruction(&Instruction::LocalTee(2));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Store(ma(4, 2)));

        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::I32Load(ma(16, 2)));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));

        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::End);
        f
    }

    /// Emits `__gob_wasi_read_bytes(max: i64) -> i32` (`Vec[u8]`, single short read capped at `65536`).
    /// Returns an empty `Vec[u8]` without touching the stdin buffer or calling `fd_read` when `max == 0`.
    fn emit_wasi_read_bytes_fn(&self) -> Function {
        // param 0: max (u64/usize as i64); locals: 1=req, 2=scratch(16), 3=buf, 4=nread, 5=rem
        let stdin_buf_off = self
            .stdin_buf_off
            .expect("stdin_buf_off allocated for read_bytes");
        let mut f = Function::new([(5, ValType::I32)]);

        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I64Eqz);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::Call(self.rt(RT_VEC_NEW)));
        f.instruction(&Instruction::Return);
        f.instruction(&Instruction::End);

        // req = min(max, 65536) using unsigned comparison
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I64Const(65536));
        f.instruction(&Instruction::I64GtU);
        f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
        f.instruction(&Instruction::I32Const(65536));
        f.instruction(&Instruction::Else);
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32WrapI64);
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalSet(1));

        // If shared stdin buffer has unconsumed bytes, drain min(rem, req) without calling fd_read.
        f.instruction(&Instruction::GlobalGet(GLOBAL_STDIN_LEN));
        f.instruction(&Instruction::GlobalGet(GLOBAL_STDIN_POS));
        f.instruction(&Instruction::I32Sub);
        f.instruction(&Instruction::LocalTee(5));
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(5));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32LtU);
        f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
        f.instruction(&Instruction::LocalGet(5));
        f.instruction(&Instruction::Else);
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalSet(4));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalTee(3));
        f.instruction(&Instruction::I32Const(stdin_buf_off as i32));
        f.instruction(&Instruction::GlobalGet(GLOBAL_STDIN_POS));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
        f.instruction(&Instruction::GlobalGet(GLOBAL_STDIN_POS));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::GlobalSet(GLOBAL_STDIN_POS));
        f.instruction(&Instruction::GlobalGet(GLOBAL_STDIN_POS));
        f.instruction(&Instruction::GlobalGet(GLOBAL_STDIN_LEN));
        f.instruction(&Instruction::I32Eq);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::GlobalSet(GLOBAL_STDIN_POS));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::GlobalSet(GLOBAL_STDIN_LEN));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::Call(
            self.wasi_bytes_to_vec_fn_idx
                .expect("wasi_bytes_to_vec_fn_idx"),
        ));
        f.instruction(&Instruction::Return);
        f.instruction(&Instruction::End);

        f.instruction(&Instruction::I32Const(16));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(2));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(3));

        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Store(ma(4, 2)));

        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::I32Const(8));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::Call(
            self.host_import_idx[&HostImport::WasiFdRead],
        ));
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::Unreachable);
        f.instruction(&Instruction::End);

        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::I32Load(ma(8, 2)));
        f.instruction(&Instruction::LocalSet(4));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));

        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::Call(
            self.wasi_bytes_to_vec_fn_idx
                .expect("wasi_bytes_to_vec_fn_idx"),
        ));
        f.instruction(&Instruction::End);
        f
    }

    /// Emits `__gob_wasi_utf8_validate(ptr: i32, len: i32) -> i32` (`1` = valid RFC 3629, `0` = invalid).
    fn emit_wasi_utf8_validate_fn(&self) -> Function {
        // params: 0=buf, 1=len; locals: 2=idx, 3=b0, 4=b1, 5=b2, 6=b3
        let mut f = Function::new([(5, ValType::I32)]);
        let buf = 0u32;
        let len = 1u32;
        let idx = 2u32;
        let b0 = 3u32;
        let b1 = 4u32;
        let b2 = 5u32;
        let b3 = 6u32;

        let load_byte = |f: &mut Function, off: i32, dst: u32| {
            f.instruction(&Instruction::LocalGet(buf));
            f.instruction(&Instruction::LocalGet(idx));
            f.instruction(&Instruction::I32Add);
            if off != 0 {
                f.instruction(&Instruction::I32Const(off));
                f.instruction(&Instruction::I32Add);
            }
            f.instruction(&Instruction::I32Load8U(ma(0, 0)));
            f.instruction(&Instruction::LocalSet(dst));
        };
        let check_cont = |f: &mut Function, reg: u32, br_invalid: u32| {
            f.instruction(&Instruction::LocalGet(reg));
            f.instruction(&Instruction::I32Const(0xC0));
            f.instruction(&Instruction::I32And);
            f.instruction(&Instruction::I32Const(0x80));
            f.instruction(&Instruction::I32Ne);
            f.instruction(&Instruction::If(BlockType::Empty));
            f.instruction(&Instruction::Br(br_invalid));
            f.instruction(&Instruction::End);
        };
        let check_rem = |f: &mut Function, need: i32, br_invalid: u32| {
            f.instruction(&Instruction::LocalGet(len));
            f.instruction(&Instruction::LocalGet(idx));
            f.instruction(&Instruction::I32Sub);
            f.instruction(&Instruction::I32Const(need));
            f.instruction(&Instruction::I32LtS);
            f.instruction(&Instruction::If(BlockType::Empty));
            f.instruction(&Instruction::Br(br_invalid));
            f.instruction(&Instruction::End);
        };
        let advance_and_continue = |f: &mut Function, step: i32| {
            f.instruction(&Instruction::LocalGet(idx));
            f.instruction(&Instruction::I32Const(step));
            f.instruction(&Instruction::I32Add);
            f.instruction(&Instruction::LocalSet(idx));
            f.instruction(&Instruction::Br(1));
        };

        // block $utf8_invalid {
        //   idx = 0
        //   loop $utf8_loop {
        f.instruction(&Instruction::Block(BlockType::Empty));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(idx));
        f.instruction(&Instruction::Loop(BlockType::Empty));

        // if idx >= len { return 1; }
        f.instruction(&Instruction::LocalGet(idx));
        f.instruction(&Instruction::LocalGet(len));
        f.instruction(&Instruction::I32GeS);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::Return);
        f.instruction(&Instruction::End);

        // b0 = buf[idx]
        load_byte(&mut f, 0, b0);

        // 1-byte ASCII: b0 < 0x80
        f.instruction(&Instruction::LocalGet(b0));
        f.instruction(&Instruction::I32Const(0x80));
        f.instruction(&Instruction::I32LtU);
        f.instruction(&Instruction::If(BlockType::Empty));
        advance_and_continue(&mut f, 1);
        f.instruction(&Instruction::End);

        // Reject lone continuation bytes (0x80..=0xBF) and overlong 2-byte leads (0xC0..=0xC1).
        f.instruction(&Instruction::LocalGet(b0));
        f.instruction(&Instruction::I32Const(0xC2));
        f.instruction(&Instruction::I32LtU);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::Br(2));
        f.instruction(&Instruction::End);

        // 2-byte sequence: 0xC2..=0xDF
        f.instruction(&Instruction::LocalGet(b0));
        f.instruction(&Instruction::I32Const(0xE0));
        f.instruction(&Instruction::I32LtU);
        f.instruction(&Instruction::If(BlockType::Empty));
        check_rem(&mut f, 2, 3);
        load_byte(&mut f, 1, b1);
        check_cont(&mut f, b1, 3);
        advance_and_continue(&mut f, 2);
        f.instruction(&Instruction::End);

        // 3-byte sequence: 0xE0..=0xEF
        f.instruction(&Instruction::LocalGet(b0));
        f.instruction(&Instruction::I32Const(0xF0));
        f.instruction(&Instruction::I32LtU);
        f.instruction(&Instruction::If(BlockType::Empty));
        check_rem(&mut f, 3, 3);
        load_byte(&mut f, 1, b1);
        load_byte(&mut f, 2, b2);
        check_cont(&mut f, b1, 3);
        check_cont(&mut f, b2, 3);
        // Reject overlong 3-byte (0xE0 with b1 < 0xA0).
        f.instruction(&Instruction::LocalGet(b0));
        f.instruction(&Instruction::I32Const(0xE0));
        f.instruction(&Instruction::I32Eq);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(b1));
        f.instruction(&Instruction::I32Const(0xA0));
        f.instruction(&Instruction::I32LtU);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::Br(4));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
        // Reject UTF-16 surrogates (0xED with b1 > 0x9F).
        f.instruction(&Instruction::LocalGet(b0));
        f.instruction(&Instruction::I32Const(0xED));
        f.instruction(&Instruction::I32Eq);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(b1));
        f.instruction(&Instruction::I32Const(0x9F));
        f.instruction(&Instruction::I32GtU);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::Br(4));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
        advance_and_continue(&mut f, 3);
        f.instruction(&Instruction::End);

        // 4-byte sequence: 0xF0..=0xF4
        f.instruction(&Instruction::LocalGet(b0));
        f.instruction(&Instruction::I32Const(0xF5));
        f.instruction(&Instruction::I32LtU);
        f.instruction(&Instruction::If(BlockType::Empty));
        check_rem(&mut f, 4, 3);
        load_byte(&mut f, 1, b1);
        load_byte(&mut f, 2, b2);
        load_byte(&mut f, 3, b3);
        check_cont(&mut f, b1, 3);
        check_cont(&mut f, b2, 3);
        check_cont(&mut f, b3, 3);
        // Reject overlong 4-byte (0xF0 with b1 < 0x90).
        f.instruction(&Instruction::LocalGet(b0));
        f.instruction(&Instruction::I32Const(0xF0));
        f.instruction(&Instruction::I32Eq);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(b1));
        f.instruction(&Instruction::I32Const(0x90));
        f.instruction(&Instruction::I32LtU);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::Br(4));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
        // Reject code points above U+10FFFF (0xF4 with b1 > 0x8F).
        f.instruction(&Instruction::LocalGet(b0));
        f.instruction(&Instruction::I32Const(0xF4));
        f.instruction(&Instruction::I32Eq);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(b1));
        f.instruction(&Instruction::I32Const(0x8F));
        f.instruction(&Instruction::I32GtU);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::Br(4));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
        advance_and_continue(&mut f, 4);
        f.instruction(&Instruction::End);

        // 0xF5..=0xFF: always invalid.
        f.instruction(&Instruction::Br(1));

        f.instruction(&Instruction::End); // end $utf8_loop
        f.instruction(&Instruction::End); // end $utf8_invalid
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::End);
        f
    }

    fn emit_wasi_args_fn(&self) -> Function {
        // locals: 0=scratch8, 1=argc, 2=buf_sz, 3=argv_buf, 4=str_buf, 5=vec, 6=i, 7=cstr, 8=slen, 9=cap, 10=shdr, 11=sdata
        let mut f = Function::new([(12, ValType::I32)]);

        // scratch8 = alloc(8); args_sizes_get(scratch8, scratch8 + 4)
        f.instruction(&Instruction::I32Const(8));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalTee(0));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32Const(4));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::Call(
            self.host_import_idx[&HostImport::WasiArgsSizesGet],
        ));
        f.instruction(&Instruction::Drop);

        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::LocalSet(1)); // argc
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32Load(ma(4, 2)));
        f.instruction(&Instruction::LocalSet(2)); // buf_sz
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));

        // vec = RT_VEC_NEW(4, max(argc, 4))  (StringPtr is 4-byte i32 on wasm32)
        f.instruction(&Instruction::I32Const(4));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Const(4));
        f.instruction(&Instruction::I32GtS);
        f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::Else);
        f.instruction(&Instruction::I32Const(4));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::Call(self.rt(RT_VEC_NEW)));
        f.instruction(&Instruction::LocalTee(5));
        f.instruction(&Instruction::I32Const(4)); // StringPtr = WithDataAt12 (3) + 1
        f.instruction(&Instruction::I32Store(ma(20, 2)));

        // if argc > 0
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32GtS);
        f.instruction(&Instruction::If(BlockType::Empty));

        // argv_buf = alloc(argc * 4); str_buf = alloc(max(buf_sz, 1))
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Const(4));
        f.instruction(&Instruction::I32Mul);
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(3));

        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32GtS);
        f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::Else);
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(4));

        // args_get(argv_buf, str_buf)
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::Call(
            self.host_import_idx[&HostImport::WasiArgsGet],
        ));
        f.instruction(&Instruction::Drop);

        // for i in 0..argc
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(6));
        f.instruction(&Instruction::Block(BlockType::Empty));
        f.instruction(&Instruction::Loop(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(6));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32GeS);
        f.instruction(&Instruction::BrIf(1));

        // cstr = load(argv_buf + i * 4)
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::LocalGet(6));
        f.instruction(&Instruction::I32Const(4));
        f.instruction(&Instruction::I32Mul);
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::LocalSet(7));

        // slen = strlen(cstr)
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(8));
        f.instruction(&Instruction::Block(BlockType::Empty));
        f.instruction(&Instruction::Loop(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(7));
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Load8U(ma(0, 0)));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::BrIf(1));
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalSet(8));
        f.instruction(&Instruction::Br(0));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);

        // cap = max(slen, 1); shdr = alloc(16); sdata = alloc(cap)
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32GtS);
        f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::Else);
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalSet(9));

        f.instruction(&Instruction::I32Const(16));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(10));
        f.instruction(&Instruction::LocalGet(9));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(11));

        // shdr = [rc=1, len=slen, cap=cap, data=sdata]
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::I32Store(ma(4, 2)));
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::LocalGet(9));
        f.instruction(&Instruction::I32Store(ma(8, 2)));
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::LocalGet(11));
        f.instruction(&Instruction::I32Store(ma(12, 2)));

        // if slen > 0 { memcpy(sdata, cstr, slen) }
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32GtS);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(11));
        f.instruction(&Instruction::LocalGet(7));
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
        f.instruction(&Instruction::End);

        // vec = RT_VEC_PUSH64(vec, extend_u(shdr))
        f.instruction(&Instruction::LocalGet(5));
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::I64ExtendI32U);
        f.instruction(&Instruction::Call(self.rt(RT_VEC_PUSH64)));
        f.instruction(&Instruction::LocalSet(5));

        // i += 1
        f.instruction(&Instruction::LocalGet(6));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalSet(6));
        f.instruction(&Instruction::Br(0));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);

        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::End);

        f.instruction(&Instruction::LocalGet(5));
        f.instruction(&Instruction::End);
        f
    }

    /// Emits `__gob_wasi_env(key: i32) -> i32 (StringPtr or 0 if unset)` using standard WASI
    /// Preview 1 `environ_sizes_get` + `environ_get`.
    fn emit_wasi_env_fn(&self) -> Function {
        // param 0: key (StringPtr)
        // locals: 1=key_data, 2=key_len, 3=scratch8, 4=count, 5=buf_sz, 6=env_ptrs, 7=env_buf,
        //         8=i, 9=entry, 10=j, 11=matched, 12=val_start, 13=val_len, 14=shdr, 15=sdata, 16=result
        let mut f = Function::new([(16, ValType::I32)]);

        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(16)); // result = 0 (not found)

        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
        f.instruction(&Instruction::LocalSet(1));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32Load(ma(4, 2)));
        f.instruction(&Instruction::LocalSet(2));

        // scratch8 = alloc(8); environ_sizes_get(scratch8, scratch8 + 4)
        f.instruction(&Instruction::I32Const(8));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalTee(3));
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::I32Const(4));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::Call(
            self.host_import_idx[&HostImport::WasiEnvironSizesGet],
        ));
        f.instruction(&Instruction::Drop);

        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::LocalSet(4)); // count
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::I32Load(ma(4, 2)));
        f.instruction(&Instruction::LocalSet(5)); // buf_sz
        f.instruction(&Instruction::LocalGet(3));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));

        // if count > 0 && buf_sz > 0
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32GtS);
        f.instruction(&Instruction::LocalGet(5));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32GtS);
        f.instruction(&Instruction::I32And);
        f.instruction(&Instruction::If(BlockType::Empty));

        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32Const(4));
        f.instruction(&Instruction::I32Mul);
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(6)); // env_ptrs

        f.instruction(&Instruction::LocalGet(5));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(7)); // env_buf

        f.instruction(&Instruction::LocalGet(6));
        f.instruction(&Instruction::LocalGet(7));
        f.instruction(&Instruction::Call(
            self.host_import_idx[&HostImport::WasiEnvironGet],
        ));
        f.instruction(&Instruction::Drop);

        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(8)); // i = 0
        f.instruction(&Instruction::Block(BlockType::Empty));
        f.instruction(&Instruction::Loop(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::LocalGet(4));
        f.instruction(&Instruction::I32GeS);
        f.instruction(&Instruction::BrIf(1));

        // entry = load(env_ptrs + i * 4)
        f.instruction(&Instruction::LocalGet(6));
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::I32Const(4));
        f.instruction(&Instruction::I32Mul);
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::LocalSet(9));

        // Compare entry[0..key_len] == key_data[0..key_len]
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(10)); // j = 0
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::LocalSet(11)); // matched = 1
        f.instruction(&Instruction::Block(BlockType::Empty));
        f.instruction(&Instruction::Loop(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::I32GeS);
        f.instruction(&Instruction::BrIf(1));
        // If entry[j] == 0 or entry[j] != key_data[j] -> mismatch
        f.instruction(&Instruction::LocalGet(9));
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Load8U(ma(0, 0)));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Load8U(ma(0, 0)));
        f.instruction(&Instruction::I32Ne);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(11));
        f.instruction(&Instruction::Br(2));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalSet(10));
        f.instruction(&Instruction::Br(0));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);

        // Check matched == 1 && entry[key_len] == '=' (61)
        f.instruction(&Instruction::LocalGet(11));
        f.instruction(&Instruction::LocalGet(9));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Load8U(ma(0, 0)));
        f.instruction(&Instruction::I32Const(61));
        f.instruction(&Instruction::I32Eq);
        f.instruction(&Instruction::I32And);
        f.instruction(&Instruction::If(BlockType::Empty));

        // val_start = entry + key_len + 1
        f.instruction(&Instruction::LocalGet(9));
        f.instruction(&Instruction::LocalGet(2));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalSet(12));

        // val_len = strlen(val_start)
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(13));
        f.instruction(&Instruction::Block(BlockType::Empty));
        f.instruction(&Instruction::Loop(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(12));
        f.instruction(&Instruction::LocalGet(13));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Load8U(ma(0, 0)));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::BrIf(1));
        f.instruction(&Instruction::LocalGet(13));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalSet(13));
        f.instruction(&Instruction::Br(0));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);

        // Allocate dynamic String (reuse local 10 as cap)
        f.instruction(&Instruction::LocalGet(13));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32GtS);
        f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
        f.instruction(&Instruction::LocalGet(13));
        f.instruction(&Instruction::Else);
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalSet(10));

        f.instruction(&Instruction::I32Const(16));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(14));
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(15));

        f.instruction(&Instruction::LocalGet(14));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(14));
        f.instruction(&Instruction::LocalGet(13));
        f.instruction(&Instruction::I32Store(ma(4, 2)));
        f.instruction(&Instruction::LocalGet(14));
        f.instruction(&Instruction::LocalGet(10));
        f.instruction(&Instruction::I32Store(ma(8, 2)));
        f.instruction(&Instruction::LocalGet(14));
        f.instruction(&Instruction::LocalGet(15));
        f.instruction(&Instruction::I32Store(ma(12, 2)));

        f.instruction(&Instruction::LocalGet(13));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32GtS);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(15));
        f.instruction(&Instruction::LocalGet(12));
        f.instruction(&Instruction::LocalGet(13));
        f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
        f.instruction(&Instruction::End);

        f.instruction(&Instruction::LocalGet(14));
        f.instruction(&Instruction::LocalSet(16));
        f.instruction(&Instruction::Br(2)); // break out of outer loop
        f.instruction(&Instruction::End);

        // i += 1
        f.instruction(&Instruction::LocalGet(8));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalSet(8));
        f.instruction(&Instruction::Br(0));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);

        f.instruction(&Instruction::LocalGet(6));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::LocalGet(7));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::End);

        f.instruction(&Instruction::LocalGet(16));
        f.instruction(&Instruction::End);
        f
    }

    fn new(ir: &'a IrModule, reactor: bool) -> Self {
        let mut thunk_funcs: Vec<(FuncId, bool)> = Vec::new();
        let mut thunk_table_slot: HashMap<(FuncId, bool), u32> = HashMap::new();
        let mut closure_thunks: Vec<FuncId> = Vec::new();
        let mut closure_thunk_slot: HashMap<FuncId, u32> = HashMap::new();
        let mut closure_body_slot: HashMap<FuncId, u32> = HashMap::new();
        let mut env_drop_structs: Vec<StructId> = Vec::new();
        let mut env_drop_slot: HashMap<StructId, u32> = HashMap::new();
        let mut vec_drop_structs: Vec<StructId> = Vec::new();
        let mut vec_drop_struct_slot: HashMap<StructId, u32> = HashMap::new();
        let mut vec_drop_enums: Vec<EnumId> = Vec::new();
        let mut vec_drop_enum_slot: HashMap<EnumId, u32> = HashMap::new();
        let mut vec_drop_arrays: Vec<ArrayLayoutId> = Vec::new();
        let mut vec_drop_array_slot: HashMap<ArrayLayoutId, u32> = HashMap::new();
        let mut table_entries: Vec<TableSlot> = Vec::new();
        let mut indirect_sigs: Vec<(Vec<ValType>, Option<ValType>)> = Vec::new();
        let mut indirect_sig_idx: HashMap<(Vec<ValType>, Option<ValType>), u32> = HashMap::new();
        let mut register_thunk =
            |fid: FuncId, retain_params: bool, entries: &mut Vec<TableSlot>| {
                let key = (fid, retain_params);
                thunk_table_slot.entry(key).or_insert_with(|| {
                    let tidx = thunk_funcs.len();
                    thunk_funcs.push(key);
                    let slot = (entries.len() + 1) as u32;
                    entries.push(TableSlot::PackedThunk(tidx));
                    slot
                });
            };
        let mut register_closure_thunk = |fid: FuncId, entries: &mut Vec<TableSlot>| {
            closure_thunk_slot.entry(fid).or_insert_with(|| {
                let cidx = closure_thunks.len();
                closure_thunks.push(fid);
                let slot = (entries.len() + 1) as u32;
                entries.push(TableSlot::ClosureThunk(cidx));
                slot
            });
        };
        let mut register_closure_body = |fid: FuncId, entries: &mut Vec<TableSlot>| {
            closure_body_slot.entry(fid).or_insert_with(|| {
                let slot = (entries.len() + 1) as u32;
                entries.push(TableSlot::ClosureBody(fid));
                slot
            });
        };
        let mut register_env_drop = |sid: StructId, entries: &mut Vec<TableSlot>| {
            env_drop_slot.entry(sid).or_insert_with(|| {
                let eidx = env_drop_structs.len();
                env_drop_structs.push(sid);
                let slot = (entries.len() + 1) as u32;
                entries.push(TableSlot::EnvDrop(eidx));
                slot
            });
        };
        let mut register_vec_drop_struct = |sid: StructId, entries: &mut Vec<TableSlot>| {
            vec_drop_struct_slot.entry(sid).or_insert_with(|| {
                let idx = vec_drop_structs.len();
                vec_drop_structs.push(sid);
                let slot = (entries.len() + 1) as u32;
                entries.push(TableSlot::VecStructDrop(idx));
                slot
            });
        };
        let mut register_vec_drop_enum = |eid: EnumId, entries: &mut Vec<TableSlot>| {
            vec_drop_enum_slot.entry(eid).or_insert_with(|| {
                let idx = vec_drop_enums.len();
                vec_drop_enums.push(eid);
                let slot = (entries.len() + 1) as u32;
                entries.push(TableSlot::VecEnumDrop(idx));
                slot
            });
        };
        let mut register_vec_drop_array = |aid: ArrayLayoutId, entries: &mut Vec<TableSlot>| {
            vec_drop_array_slot.entry(aid).or_insert_with(|| {
                let idx = vec_drop_arrays.len();
                vec_drop_arrays.push(aid);
                let slot = (entries.len() + 1) as u32;
                entries.push(TableSlot::VecArrayDrop(idx));
                slot
            });
        };
        let mut register_indirect_sig = |arg_tys: &[IrType], ret_ty: IrType| {
            let mut params = Vec::with_capacity(1 + arg_tys.len());
            params.push(ValType::I32);
            for &aty in arg_tys {
                if let Some(vt) = ir_to_wasm_ty(aty) {
                    params.push(vt);
                }
            }
            let ret = ir_to_wasm_ty(ret_ty);
            let key = (params, ret);
            indirect_sig_idx.entry(key.clone()).or_insert_with(|| {
                let idx = indirect_sigs.len() as u32;
                indirect_sigs.push(key);
                idx
            });
        };
        for s in &ir.structs {
            if s.is_closure_env && s.fields.iter().any(|fl| is_rc_or_inline_array(fl.ty)) {
                register_env_drop(s.id, &mut table_entries);
            }
        }
        // Register recursive drop thunks for any StructPtr / EnumPtr / InlineArray with RC fields/payloads
        // reachable in a container, closure, or `RcDec`.
        let mut drop_work_s: Vec<StructId> = Vec::new();
        let mut drop_work_e: Vec<EnumId> = Vec::new();
        let mut drop_work_a: Vec<ArrayLayoutId> = Vec::new();
        let mut seen_drop_s = vec![false; ir.structs.len()];
        let mut seen_drop_e = vec![false; ir.enums.len()];
        let mut seen_drop_a = vec![false; ir.inline_arrays.len()];
        let enqueue_ty = |ty: IrType,
                          ws: &mut Vec<StructId>,
                          we: &mut Vec<EnumId>,
                          wa: &mut Vec<ArrayLayoutId>,
                          ss: &mut [bool],
                          se: &mut [bool],
                          sa: &mut [bool]| {
            match ty {
                IrType::StructPtr(sid) => {
                    let s = &ir.structs[sid.0 as usize];
                    if !s.is_closure_env
                        && !ss[sid.0 as usize]
                        && s.fields.iter().any(|fl| is_rc_or_inline_array(fl.ty))
                    {
                        ss[sid.0 as usize] = true;
                        ws.push(sid);
                    }
                }
                IrType::EnumPtr(eid) => {
                    let e = &ir.enums[eid.0 as usize];
                    if !e.is_unit_only
                        && !se[eid.0 as usize]
                        && e.variants
                            .iter()
                            .any(|v| v.payloads.iter().any(|p| is_rc_or_inline_array(p.ty)))
                    {
                        se[eid.0 as usize] = true;
                        we.push(eid);
                    }
                }
                IrType::InlineArray(aid) => {
                    if !sa[aid.0 as usize]
                        && gobln_ir::inline_array_elem_needs_drop(aid, &ir.inline_arrays)
                    {
                        sa[aid.0 as usize] = true;
                        wa.push(aid);
                    }
                }
                _ => {}
            }
        };
        for s in &ir.structs {
            if s.is_closure_env {
                for fl in &s.fields {
                    enqueue_ty(
                        fl.ty,
                        &mut drop_work_s,
                        &mut drop_work_e,
                        &mut drop_work_a,
                        &mut seen_drop_s,
                        &mut seen_drop_e,
                        &mut seen_drop_a,
                    );
                }
            }
        }
        for f in &ir.functions {
            for bb in &f.blocks {
                for inst in &bb.insts {
                    match inst {
                        IrInst::VecNew { elem_ty, .. }
                        | IrInst::VecWithCapacity { elem_ty, .. }
                        | IrInst::VecFromElems { elem_ty, .. }
                        | IrInst::DequeNew { elem_ty, .. }
                        | IrInst::HeapNew { elem_ty, .. }
                        | IrInst::HeapPush { elem_ty, .. }
                        | IrInst::GridNew { elem_ty, .. }
                        | IrInst::GridSet { elem_ty, .. } => {
                            enqueue_ty(
                                *elem_ty,
                                &mut drop_work_s,
                                &mut drop_work_e,
                                &mut drop_work_a,
                                &mut seen_drop_s,
                                &mut seen_drop_e,
                                &mut seen_drop_a,
                            );
                        }
                        IrInst::VecFromInlineArray { layout_id, .. }
                        | IrInst::InlineArrayNew { layout_id, .. }
                        | IrInst::InlineArraySet { layout_id, .. }
                        | IrInst::InlineArrayFromVec { layout_id, .. } => {
                            enqueue_ty(
                                IrType::InlineArray(*layout_id),
                                &mut drop_work_s,
                                &mut drop_work_e,
                                &mut drop_work_a,
                                &mut seen_drop_s,
                                &mut seen_drop_e,
                                &mut seen_drop_a,
                            );
                        }
                        IrInst::MapNew { key_ty, val_ty, .. }
                        | IrInst::SortedMapNew { key_ty, val_ty, .. } => {
                            enqueue_ty(
                                *key_ty,
                                &mut drop_work_s,
                                &mut drop_work_e,
                                &mut drop_work_a,
                                &mut seen_drop_s,
                                &mut seen_drop_e,
                                &mut seen_drop_a,
                            );
                            enqueue_ty(
                                *val_ty,
                                &mut drop_work_s,
                                &mut drop_work_e,
                                &mut drop_work_a,
                                &mut seen_drop_s,
                                &mut seen_drop_e,
                                &mut seen_drop_a,
                            );
                        }
                        IrInst::MapKeys { key_ty, .. } | IrInst::SortedMapKeys { key_ty, .. } => {
                            enqueue_ty(
                                *key_ty,
                                &mut drop_work_s,
                                &mut drop_work_e,
                                &mut drop_work_a,
                                &mut seen_drop_s,
                                &mut seen_drop_e,
                                &mut seen_drop_a,
                            );
                        }
                        IrInst::MapValues { val_ty, .. } => {
                            enqueue_ty(
                                *val_ty,
                                &mut drop_work_s,
                                &mut drop_work_e,
                                &mut drop_work_a,
                                &mut seen_drop_s,
                                &mut seen_drop_e,
                                &mut seen_drop_a,
                            );
                        }
                        IrInst::EffectDictNew { env_ptr, .. } => {
                            if let Some(ep) = env_ptr {
                                enqueue_ty(
                                    f.locals[ep.0 as usize],
                                    &mut drop_work_s,
                                    &mut drop_work_e,
                                    &mut drop_work_a,
                                    &mut seen_drop_s,
                                    &mut seen_drop_e,
                                    &mut seen_drop_a,
                                );
                            }
                        }
                        IrInst::RcDec { ptr, .. } => {
                            enqueue_ty(
                                f.locals[ptr.0 as usize],
                                &mut drop_work_s,
                                &mut drop_work_e,
                                &mut drop_work_a,
                                &mut seen_drop_s,
                                &mut seen_drop_e,
                                &mut seen_drop_a,
                            );
                        }
                        IrInst::InlineArrayDropElems { layout_id, .. } => {
                            let et = ir.inline_arrays[layout_id.0 as usize].elem_ty;
                            enqueue_ty(
                                et,
                                &mut drop_work_s,
                                &mut drop_work_e,
                                &mut drop_work_a,
                                &mut seen_drop_s,
                                &mut seen_drop_e,
                                &mut seen_drop_a,
                            );
                        }
                        _ => {}
                    }
                }
            }
        }
        while !drop_work_s.is_empty() || !drop_work_e.is_empty() || !drop_work_a.is_empty() {
            while let Some(sid) = drop_work_s.pop() {
                register_vec_drop_struct(sid, &mut table_entries);
                for fl in &ir.structs[sid.0 as usize].fields {
                    enqueue_ty(
                        fl.ty,
                        &mut drop_work_s,
                        &mut drop_work_e,
                        &mut drop_work_a,
                        &mut seen_drop_s,
                        &mut seen_drop_e,
                        &mut seen_drop_a,
                    );
                }
            }
            while let Some(eid) = drop_work_e.pop() {
                register_vec_drop_enum(eid, &mut table_entries);
                for v in &ir.enums[eid.0 as usize].variants {
                    for p in &v.payloads {
                        enqueue_ty(
                            p.ty,
                            &mut drop_work_s,
                            &mut drop_work_e,
                            &mut drop_work_a,
                            &mut seen_drop_s,
                            &mut seen_drop_e,
                            &mut seen_drop_a,
                        );
                    }
                }
            }
            while let Some(aid) = drop_work_a.pop() {
                register_vec_drop_array(aid, &mut table_entries);
                let et = ir.inline_arrays[aid.0 as usize].elem_ty;
                enqueue_ty(
                    et,
                    &mut drop_work_s,
                    &mut drop_work_e,
                    &mut drop_work_a,
                    &mut seen_drop_s,
                    &mut seen_drop_e,
                    &mut seen_drop_a,
                );
            }
        }
        for dict in &ir.dicts {
            for &m in &dict.methods {
                register_thunk(m, false, &mut table_entries);
            }
        }
        let mut needed_hosts: BTreeSet<HostImport> = BTreeSet::new();
        let mut needed_externs: BTreeSet<u32> = BTreeSet::new();
        let mut needed_trap_msgs: BTreeSet<String> = BTreeSet::new();
        let mut has_contract_trap = false;
        let mut uses_wasi_read_line = false;
        let mut uses_wasi_read_all = false;
        let mut uses_wasi_bytes_to_vec = false;
        let mut uses_wasi_read_bytes = false;
        let mut uses_wasi_utf8_validate = false;
        let mut record_trap = |reason: &str, loc: Option<SourceLocId>| {
            needed_trap_msgs.insert(Self::format_trap_message(ir, reason, loc));
        };
        for f in &ir.functions {
            for bb in &f.blocks {
                for (idx, inst) in bb.insts.iter().enumerate() {
                    let loc = bb.inst_loc(idx);
                    match inst {
                        IrInst::MapNew { hash_fn, eq_fn, .. } => {
                            if let Some(hf) = hash_fn {
                                register_thunk(*hf, true, &mut table_entries);
                            }
                            if let Some(ef) = eq_fn {
                                register_thunk(*ef, true, &mut table_entries);
                            }
                        }
                        IrInst::SortedMapNew {
                            cmp_fn: Some(cf), ..
                        } => {
                            register_thunk(*cf, true, &mut table_entries);
                        }
                        IrInst::EffectDictNew { op_funcs, .. } => {
                            for &of in op_funcs {
                                register_thunk(of, false, &mut table_entries);
                            }
                        }
                        IrInst::FnMake { func, .. } => {
                            register_closure_thunk(*func, &mut table_entries);
                        }
                        IrInst::ClosureMake { func, .. } => {
                            register_closure_body(*func, &mut table_entries);
                        }
                        IrInst::CallIndirect {
                            arg_tys, ret_ty, ..
                        } => {
                            register_indirect_sig(arg_tys, *ret_ty);
                        }
                        IrInst::HostCall { op, .. } => {
                            let hi = match op {
                                HostOp::ConsolePrint
                                | HostOp::ConsolePrintln
                                | HostOp::ConsoleEprint
                                | HostOp::ConsoleEprintln => Some(HostImport::WasiFdWrite),
                                HostOp::ConsoleReadLine => {
                                    uses_wasi_read_line = true;
                                    uses_wasi_utf8_validate = true;
                                    record_trap("invalid UTF-8 in Console::read_line()", None);
                                    Some(HostImport::WasiFdRead)
                                }
                                HostOp::ConsoleReadLineOpt => {
                                    uses_wasi_read_line = true;
                                    uses_wasi_utf8_validate = true;
                                    record_trap("invalid UTF-8 in Console::read_line_opt()", None);
                                    Some(HostImport::WasiFdRead)
                                }
                                HostOp::ConsoleFlush => None,
                                HostOp::ConsoleReadBytes => {
                                    uses_wasi_read_bytes = true;
                                    uses_wasi_bytes_to_vec = true;
                                    Some(HostImport::WasiFdRead)
                                }
                                HostOp::ConsoleReadAllBytes => {
                                    uses_wasi_read_all = true;
                                    uses_wasi_bytes_to_vec = true;
                                    Some(HostImport::WasiFdRead)
                                }
                                HostOp::ConsoleReadAll => {
                                    uses_wasi_read_all = true;
                                    uses_wasi_utf8_validate = true;
                                    record_trap("invalid UTF-8 in Console::read_all()", None);
                                    Some(HostImport::WasiFdRead)
                                }
                                HostOp::ClockNowMs | HostOp::ClockMonotonicNs => {
                                    Some(HostImport::WasiClockTimeGet)
                                }
                                HostOp::ClockSleepMs => Some(HostImport::HostSleepMs),
                                HostOp::FsReadToString => Some(HostImport::HostFsReadToString),
                                HostOp::FsRead => Some(HostImport::HostFsRead),
                                HostOp::FsWrite => Some(HostImport::HostFsWrite),
                                HostOp::FsWriteString => Some(HostImport::HostFsWriteString),
                                HostOp::FsCopy => Some(HostImport::HostFsCopy),
                                HostOp::FsRename => Some(HostImport::HostFsRename),
                                HostOp::FsRemoveFile => Some(HostImport::HostFsRemoveFile),
                                HostOp::FsExists => Some(HostImport::HostFsExists),
                                HostOp::FsCreateDir => Some(HostImport::HostFsCreateDir),
                                HostOp::FsCreateDirAll => Some(HostImport::HostFsCreateDirAll),
                                HostOp::FsRemoveDir => Some(HostImport::HostFsRemoveDir),
                                HostOp::FsRemoveDirAll => Some(HostImport::HostFsRemoveDirAll),
                                HostOp::FsReadDir => Some(HostImport::HostFsReadDir),
                                HostOp::FsMetadata => Some(HostImport::HostFsMetadata),
                                HostOp::FsAppend => Some(HostImport::HostFsAppend),
                                HostOp::FsAppendString => Some(HostImport::HostFsAppendString),
                                HostOp::ShellRun => Some(HostImport::HostShellRun),
                                HostOp::ShellRunWith => Some(HostImport::HostShellRunWith),
                                HostOp::ShellStreamSpawn => Some(HostImport::HostShellStreamSpawn),
                                HostOp::ShellStreamPoll => Some(HostImport::HostShellStreamPoll),
                                HostOp::ShellStreamStop => Some(HostImport::HostShellStreamStop),
                                HostOp::SystemExit => None, // uses always-imported `wasi_snapshot_preview1::proc_exit`
                                HostOp::SysArgs => {
                                    needed_hosts.insert(HostImport::WasiArgsSizesGet);
                                    needed_hosts.insert(HostImport::WasiArgsGet);
                                    None
                                }
                                HostOp::SysEnv | HostOp::SysCwd => {
                                    needed_hosts.insert(HostImport::WasiEnvironSizesGet);
                                    needed_hosts.insert(HostImport::WasiEnvironGet);
                                    None
                                }
                                HostOp::SysOs | HostOp::SysArch => None,
                                HostOp::AsyncYield => Some(HostImport::HostAsyncYield),
                            };
                            if let Some(hi) = hi {
                                needed_hosts.insert(hi);
                            }
                        }
                        IrInst::ContractTrap { .. } => {
                            has_contract_trap = true;
                        }
                        IrInst::BinOp { op, operand_ty, .. } => {
                            if operand_ty.is_unsigned_int() {
                                match op {
                                    IrBinOp::Add => record_trap("integer overflow in add", loc),
                                    IrBinOp::Sub => record_trap("integer underflow in sub", loc),
                                    IrBinOp::Mul => record_trap("integer overflow in mul", loc),
                                    IrBinOp::Div | IrBinOp::Udiv | IrBinOp::Rem | IrBinOp::Urem => {
                                        record_trap("division by zero", loc)
                                    }
                                    _ => {}
                                }
                            } else if matches!(operand_ty, IrType::I32 | IrType::I64) {
                                match op {
                                    IrBinOp::Div => {
                                        record_trap("division by zero", loc);
                                        record_trap("integer overflow in div", loc);
                                    }
                                    IrBinOp::Rem => record_trap("division by zero", loc),
                                    _ => {}
                                }
                            }
                        }
                        IrInst::UnOp {
                            op: IrUnOp::Neg,
                            operand_ty: IrType::I32 | IrType::I64,
                            ..
                        } => {
                            record_trap("integer overflow in neg", loc);
                        }
                        IrInst::MulModU64 { .. } => {
                            record_trap("division by zero", loc);
                        }
                        IrInst::VecWithCapacity { .. } | IrInst::VecRepeatByte { .. } => {
                            record_trap("capacity overflow", loc);
                        }
                        IrInst::InlineArrayGetDyn { .. }
                        | IrInst::InlineArraySet { .. }
                        | IrInst::VecGetRaw { .. }
                        | IrInst::VecFieldGet {
                            check_bounds: true, ..
                        }
                        | IrInst::VecSet { .. }
                        | IrInst::VecSetFields {
                            check_bounds: true, ..
                        }
                        | IrInst::VecSwap { .. }
                        | IrInst::SliceGetRaw { .. }
                        | IrInst::SliceFieldGet {
                            check_bounds: true, ..
                        }
                        | IrInst::DequeGetRaw { .. } => {
                            record_trap("index out of bounds", loc);
                        }
                        IrInst::SliceFromVec { .. } | IrInst::SliceFromSlice { .. } => {
                            record_trap("slice range invalid (start > end)", loc);
                            record_trap("slice range out of bounds", loc);
                        }
                        IrInst::Assert { msg, .. } => {
                            if msg.is_some() {
                                has_contract_trap = true;
                            } else {
                                record_trap("assertion failed", loc);
                            }
                        }
                        IrInst::ExternCall { extern_idx, .. } => {
                            needed_externs.insert(*extern_idx);
                        }
                        IrInst::RegexCompile { .. } => {
                            needed_hosts.insert(HostImport::HostRegexCompile);
                        }
                        IrInst::RegexIsMatch { .. } => {
                            needed_hosts.insert(HostImport::HostRegexIsMatch);
                        }
                        IrInst::RegexFind { .. } => {
                            needed_hosts.insert(HostImport::HostRegexFind);
                        }
                        IrInst::RegexFindAllPairs { .. } => {
                            needed_hosts.insert(HostImport::HostRegexFindAllPairs);
                        }
                        IrInst::RegexCapturesFlat { .. } => {
                            needed_hosts.insert(HostImport::HostRegexCapturesFlat);
                        }
                        IrInst::RegexCapturesAllFlat { .. } => {
                            needed_hosts.insert(HostImport::HostRegexCapturesAllFlat);
                        }
                        IrInst::RegexReplace { .. } => {
                            needed_hosts.insert(HostImport::HostRegexReplace);
                        }
                        IrInst::RegexReplaceAll { .. } => {
                            needed_hosts.insert(HostImport::HostRegexReplaceAll);
                        }
                        IrInst::RegexSplit { .. } => {
                            needed_hosts.insert(HostImport::HostRegexSplit);
                        }
                        IrInst::RegexEscape { .. } => {
                            needed_hosts.insert(HostImport::HostRegexEscape);
                        }
                        IrInst::RegexSliceUtf8 { .. } => {
                            record_trap("invalid regex slice bounds", None);
                        }
                        _ => {}
                    }
                }
                if let Terminator::Trap { reason, loc } = &bb.term {
                    record_trap(reason.as_deref().unwrap_or("unreachable"), *loc);
                }
            }
        }
        if ir.required_runtime_features.contains("regex") {
            needed_hosts.insert(HostImport::HostRegexDrop);
        }
        let uses_trap = has_contract_trap || !needed_trap_msgs.is_empty();
        if uses_trap && !reactor {
            needed_hosts.insert(HostImport::WasiFdWrite);
        }

        let host_imports: Vec<HostImport> = needed_hosts.into_iter().collect();
        let used_externs: Vec<u32> = needed_externs.into_iter().collect();
        let mut host_import_idx = HashMap::new();
        let mut extern_import_idx = HashMap::new();
        // Command mode reserves func index 0 for `wasi_snapshot_preview1::proc_exit`.
        // Reactor mode omits `proc_exit` from imports and defines a local trapping stub at
        // `extra_imports + 0`, so `RT_*` and `USER_FUNC_BASE` offsets stay identical.
        let mut next_imp = if reactor { 0u32 } else { 1u32 };
        for &hi in &host_imports {
            host_import_idx.insert(hi, next_imp);
            next_imp += 1;
        }
        for &eidx in &used_externs {
            extern_import_idx.insert(eidx, next_imp);
            next_imp += 1;
        }
        let extra_imports = if reactor { next_imp } else { next_imp - 1 };

        let mut static_data = Vec::new();
        let mut string_offsets = Vec::with_capacity(ir.strings.len());
        for s in &ir.strings {
            string_offsets.push(Self::push_static_str(&mut static_data, s));
        }
        let str_empty_off = Self::push_static_str(&mut static_data, "");
        let str_true_off = Self::push_static_str(&mut static_data, "true");
        let str_false_off = Self::push_static_str(&mut static_data, "false");
        let str_unit_off = Self::push_static_str(&mut static_data, "()");
        let str_newline_off = Self::push_static_str(&mut static_data, "\n");
        let str_sys_os_off = Self::push_static_str(&mut static_data, "wasi");
        let str_sys_arch_off = Self::push_static_str(&mut static_data, "wasm32");
        let str_sys_pwd_off = Self::push_static_str(&mut static_data, "PWD");
        let str_sys_cwd_err_off =
            Self::push_static_str(&mut static_data, "cwd is not supported on wasi");

        let mut dict_offsets = Vec::with_capacity(ir.dicts.len());
        for dict in &ir.dicts {
            let off = STATIC_DATA_BASE + static_data.len() as u32;
            dict_offsets.push(off);
            for &m in &dict.methods {
                let slot = thunk_table_slot.get(&(m, false)).copied().unwrap_or(0);
                static_data.extend_from_slice(&(slot as i32).to_le_bytes());
            }
            if dict.methods.is_empty() {
                static_data.extend_from_slice(&0i32.to_le_bytes());
            }
            while !static_data.len().is_multiple_of(8) {
                static_data.push(0);
            }
        }

        let mut enum_sentinel_offsets: HashMap<(EnumId, u32), u32> = HashMap::new();
        for el in &ir.enums {
            if el.is_unit_only {
                continue;
            }
            for v in &el.variants {
                if v.payloads.iter().all(|p| p.ty == IrType::Unit) {
                    let off = Self::push_enum_sentinel(&mut static_data, v.tag);
                    enum_sentinel_offsets.insert((el.id, v.tag), off);
                }
            }
        }

        // Reserve fixed 16-byte static scratch buffer for `__gobln_trap` `fd_write` ciovec + nwritten,
        // and pre-intern all formatted panic messages as raw UTF-8 bytes (zero runtime allocation).
        let mut trap_msgs = HashMap::with_capacity(needed_trap_msgs.len());
        let trap_scratch_off = if uses_trap {
            let (off, _) = Self::push_raw_bytes(&mut static_data, &[0u8; 16]);
            for msg in needed_trap_msgs {
                let slice = Self::push_raw_bytes(&mut static_data, msg.as_bytes());
                trap_msgs.insert(msg, slice);
            }
            off
        } else {
            0
        };

        let uses_wasi_args = host_import_idx.contains_key(&HostImport::WasiArgsSizesGet);
        let uses_wasi_env = host_import_idx.contains_key(&HostImport::WasiEnvironSizesGet);
        let thunk_func_base = extra_imports + USER_FUNC_BASE + ir.functions.len() as u32;
        let mut next_extra_fn = thunk_func_base
            + thunk_funcs.len() as u32
            + closure_thunks.len() as u32
            + env_drop_structs.len() as u32
            + vec_drop_structs.len() as u32
            + vec_drop_enums.len() as u32
            + vec_drop_arrays.len() as u32;
        let trap_fn_idx = if uses_trap {
            let idx = next_extra_fn;
            next_extra_fn += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_args_fn_idx = if uses_wasi_args {
            let idx = next_extra_fn;
            next_extra_fn += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_env_fn_idx = if uses_wasi_env {
            let idx = next_extra_fn;
            next_extra_fn += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_utf8_validate_fn_idx = if uses_wasi_utf8_validate {
            let idx = next_extra_fn;
            next_extra_fn += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_read_line_fn_idx = if uses_wasi_read_line {
            let idx = next_extra_fn;
            next_extra_fn += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_read_all_raw_fn_idx = if uses_wasi_read_all {
            let idx = next_extra_fn;
            next_extra_fn += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_bytes_to_vec_fn_idx = if uses_wasi_bytes_to_vec {
            let idx = next_extra_fn;
            next_extra_fn += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_read_bytes_fn_idx = if uses_wasi_read_bytes {
            let idx = next_extra_fn;
            next_extra_fn += 1;
            Some(idx)
        } else {
            None
        };
        let bigint_fn_base = if ir.required_runtime_features.contains("bigint") {
            let base = next_extra_fn;
            next_extra_fn += BIGINT_RT_COUNT;
            Some(base)
        } else {
            None
        };
        let _ = next_extra_fn;

        let raw_end = STATIC_DATA_BASE + static_data.len() as u32;
        let uses_stdin_buf = uses_wasi_read_line || uses_wasi_read_all || uses_wasi_read_bytes;
        let stdin_buf_off = if uses_stdin_buf { Some(raw_end) } else { None };
        let after_stdin = if uses_stdin_buf {
            raw_end + STDIN_BUF_SIZE
        } else {
            raw_end
        };
        let stack_base = (after_stdin + 7) & !7;
        let heap_base = stack_base + SHADOW_STACK_SIZE;

        Self {
            ir,
            reactor,
            string_offsets,
            str_empty_off,
            str_true_off,
            str_false_off,
            str_unit_off,
            str_newline_off,
            str_sys_os_off,
            str_sys_arch_off,
            str_sys_pwd_off,
            str_sys_cwd_err_off,
            dict_offsets,
            enum_sentinel_offsets,
            thunk_funcs,
            thunk_table_slot,
            closure_thunks,
            closure_thunk_slot,
            closure_body_slot,
            env_drop_structs,
            env_drop_slot,
            vec_drop_structs,
            vec_drop_struct_slot,
            vec_drop_enums,
            vec_drop_enum_slot,
            vec_drop_arrays,
            vec_drop_array_slot,
            table_entries,
            indirect_sigs,
            indirect_sig_idx,
            indirect_type_base: 0,
            extra_thunk_types: HashMap::new(),
            host_imports,
            host_import_idx,
            used_externs,
            extern_import_idx,
            extra_imports,
            uses_trap,
            trap_fn_idx,
            wasi_args_fn_idx,
            wasi_env_fn_idx,
            wasi_utf8_validate_fn_idx,
            wasi_read_line_fn_idx,
            wasi_read_all_raw_fn_idx,
            wasi_bytes_to_vec_fn_idx,
            wasi_read_bytes_fn_idx,
            bigint_fn_base,
            trap_scratch_off,
            trap_msgs,
            static_data,
            stdin_buf_off,
            stack_base,
            heap_base,
        }
    }

    fn emit(&mut self) -> Vec<u8> {
        let mut module = Module::new();

        // 1. Type Section
        let mut types = TypeSection::new();
        emit_runtime_types(&mut types);
        for f in &self.ir.functions {
            let params: Vec<ValType> = f
                .params
                .iter()
                .filter_map(|(_, ty, _)| ir_to_wasm_ty(*ty))
                .collect();
            let results: Vec<ValType> = if let Some(tys) = f.ret_multi_types(&self.ir.structs) {
                tys.into_iter().filter_map(ir_to_wasm_ty).collect()
            } else {
                ir_to_wasm_ty(f.ret_type).into_iter().collect()
            };
            types.ty().function(params, results);
        }
        let host_type_base = USER_TYPE_BASE + self.ir.functions.len() as u32;
        let mut host_type_indices = Vec::with_capacity(self.host_imports.len());
        let mut next_ty_idx = host_type_base;
        for &hi in &self.host_imports {
            match hi {
                HostImport::WasiFdWrite | HostImport::WasiFdRead => {
                    types.ty().function(
                        [ValType::I32, ValType::I32, ValType::I32, ValType::I32],
                        [ValType::I32],
                    );
                }
                HostImport::WasiClockTimeGet => {
                    types
                        .ty()
                        .function([ValType::I32, ValType::I64, ValType::I32], [ValType::I32]);
                }
                HostImport::WasiArgsSizesGet
                | HostImport::WasiArgsGet
                | HostImport::WasiEnvironSizesGet
                | HostImport::WasiEnvironGet => {
                    types
                        .ty()
                        .function([ValType::I32, ValType::I32], [ValType::I32]);
                }
                HostImport::HostSleepMs => {
                    types.ty().function([ValType::I64], []);
                }
                HostImport::HostFsReadToString
                | HostImport::HostFsRead
                | HostImport::HostFsRemoveFile
                | HostImport::HostFsExists
                | HostImport::HostFsCreateDir
                | HostImport::HostFsCreateDirAll
                | HostImport::HostFsRemoveDir
                | HostImport::HostFsRemoveDirAll
                | HostImport::HostFsReadDir
                | HostImport::HostFsMetadata => {
                    types
                        .ty()
                        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
                }
                HostImport::HostFsWrite | HostImport::HostFsAppend => {
                    types.ty().function(
                        [ValType::I32, ValType::I32, ValType::I32, ValType::I32],
                        [ValType::I32],
                    );
                }
                HostImport::HostFsWriteString
                | HostImport::HostFsAppendString
                | HostImport::HostFsCopy
                | HostImport::HostFsRename => {
                    types.ty().function(
                        [
                            ValType::I32,
                            ValType::I32,
                            ValType::I32,
                            ValType::I32,
                            ValType::I32,
                        ],
                        [ValType::I32],
                    );
                }
                HostImport::HostShellRun => {
                    types.ty().function(
                        [ValType::I32, ValType::I32, ValType::I32, ValType::I32],
                        [ValType::I32],
                    );
                }
                HostImport::HostShellRunWith | HostImport::HostShellStreamSpawn => {
                    types.ty().function(
                        [
                            ValType::I32, // prog_ptr
                            ValType::I32, // prog_len
                            ValType::I32, // args_vec
                            ValType::I32, // has_cwd
                            ValType::I32, // cwd_ptr
                            ValType::I32, // cwd_len
                            ValType::I32, // env_keys_vec
                            ValType::I32, // env_vals_vec
                            ValType::I32, // env_remove_vec
                            ValType::I32, // has_stdin
                            ValType::I32, // stdin_ptr
                            ValType::I32, // stdin_len
                            ValType::I32, // out_slot
                        ],
                        [ValType::I32],
                    );
                }
                HostImport::HostShellStreamPoll => {
                    types
                        .ty()
                        .function([ValType::I64, ValType::I32], [ValType::I32]);
                }
                HostImport::HostShellStreamStop => {
                    types.ty().function([ValType::I64], []);
                }
                HostImport::HostAsyncYield => {
                    types.ty().function([], []);
                }
                HostImport::HostRegexDrop => {
                    types.ty().function([ValType::I32], []);
                }
                HostImport::HostRegexCompile => {
                    types
                        .ty()
                        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
                }
                HostImport::HostRegexIsMatch
                | HostImport::HostRegexFindAllPairs
                | HostImport::HostRegexCapturesFlat
                | HostImport::HostRegexSplit => {
                    types
                        .ty()
                        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
                }
                HostImport::HostRegexFind | HostImport::HostRegexCapturesAllFlat => {
                    types.ty().function(
                        [ValType::I32, ValType::I32, ValType::I32, ValType::I32],
                        [ValType::I32],
                    );
                }
                HostImport::HostRegexReplace | HostImport::HostRegexReplaceAll => {
                    types.ty().function(
                        [
                            ValType::I32,
                            ValType::I32,
                            ValType::I32,
                            ValType::I32,
                            ValType::I32,
                        ],
                        [ValType::I32],
                    );
                }
                HostImport::HostRegexEscape => {
                    types
                        .ty()
                        .function([ValType::I32, ValType::I32], [ValType::I32]);
                }
            }
            host_type_indices.push(next_ty_idx);
            next_ty_idx += 1;
        }
        let mut extern_type_indices = Vec::with_capacity(self.used_externs.len());
        for &eidx in &self.used_externs {
            let ef = &self.ir.extern_fns[eidx as usize];
            let params: Vec<ValType> = ef
                .params
                .iter()
                .filter_map(|&ty| ir_to_wasm_ty(ty))
                .collect();
            let results: Vec<ValType> = ir_to_wasm_ty(ef.ret_type).into_iter().collect();
            types.ty().function(params, results);
            extern_type_indices.push(next_ty_idx);
            next_ty_idx += 1;
        }
        let trap_type_idx = if self.uses_trap {
            types.ty().function([ValType::I32, ValType::I32], []);
            let idx = next_ty_idx;
            next_ty_idx += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_args_type_idx = if self.wasi_args_fn_idx.is_some() {
            types.ty().function([], [ValType::I32]);
            let idx = next_ty_idx;
            next_ty_idx += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_env_type_idx = if self.wasi_env_fn_idx.is_some() {
            types.ty().function([ValType::I32], [ValType::I32]);
            let idx = next_ty_idx;
            next_ty_idx += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_utf8_validate_type_idx = if self.wasi_utf8_validate_fn_idx.is_some() {
            types
                .ty()
                .function([ValType::I32, ValType::I32], [ValType::I32]);
            let idx = next_ty_idx;
            next_ty_idx += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_read_line_type_idx = if self.wasi_read_line_fn_idx.is_some() {
            types
                .ty()
                .function([ValType::I32, ValType::I32], [ValType::I32]);
            let idx = next_ty_idx;
            next_ty_idx += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_read_all_raw_type_idx = if self.wasi_read_all_raw_fn_idx.is_some() {
            types.ty().function([ValType::I32], [ValType::I32]);
            let idx = next_ty_idx;
            next_ty_idx += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_bytes_to_vec_type_idx = if self.wasi_bytes_to_vec_fn_idx.is_some() {
            types
                .ty()
                .function([ValType::I32, ValType::I32], [ValType::I32]);
            let idx = next_ty_idx;
            next_ty_idx += 1;
            Some(idx)
        } else {
            None
        };
        let wasi_read_bytes_type_idx = if self.wasi_read_bytes_fn_idx.is_some() {
            types.ty().function([ValType::I64], [ValType::I32]);
            let idx = next_ty_idx;
            next_ty_idx += 1;
            Some(idx)
        } else {
            None
        };
        let bigint_ty_base = if self.bigint_fn_base.is_some() {
            Some(emit_bigint_types(&mut types, &mut next_ty_idx))
        } else {
            None
        };
        let indirect_type_base = next_ty_idx;
        self.indirect_type_base = indirect_type_base;
        for (params, ret) in &self.indirect_sigs {
            let res: Vec<ValType> = (*ret).into_iter().collect();
            types.ty().function(params.iter().copied(), res);
            next_ty_idx += 1;
        }
        let closure_thunk_type_indices: Vec<u32> = self
            .closure_thunks
            .iter()
            .map(|&fid| {
                let target = &self.ir.functions[fid.0 as usize];
                let mut params = Vec::with_capacity(1 + target.params.len());
                params.push(ValType::I32);
                for &(_, ty, _) in &target.params {
                    if let Some(vt) = ir_to_wasm_ty(ty) {
                        params.push(vt);
                    }
                }
                let res: Vec<ValType> = ir_to_wasm_ty(target.ret_type).into_iter().collect();
                types.ty().function(params, res);
                let idx = next_ty_idx;
                next_ty_idx += 1;
                idx
            })
            .collect();
        let reactor_ty_base = if self.reactor {
            let base = next_ty_idx;
            types.ty().function([], []); // +0: gob_init() -> ()
            types
                .ty()
                .function([ValType::I32, ValType::I32], [ValType::I32]); // +1: gob_alloc / gob_string_new
            types
                .ty()
                .function([ValType::I32, ValType::I32, ValType::I32], []); // +2: gob_free
            types.ty().function([ValType::I32], [ValType::I32]); // +3: gob_string_ptr / gob_string_len
            types.ty().function([ValType::I32], []); // +4: gob_drop
            next_ty_idx += 5;
            Some(base)
        } else {
            None
        };
        let reactor_export_types: Vec<u32> = if self.reactor {
            self.ir
                .exports
                .iter()
                .map(|(_, exp_fid)| {
                    let ir_fn = &self.ir.functions[exp_fid.0 as usize];
                    let has_vec_param = ir_fn
                        .params
                        .iter()
                        .any(|(_, ty, _)| *ty == IrType::VecPtr);
                    let is_vec_ret = ir_fn.ret_type == IrType::VecPtr;
                    if is_vec_ret || has_vec_param {
                        let mut params: Vec<ValType> = Vec::new();
                        for &(_, ty, _) in &ir_fn.params {
                            if ty == IrType::VecPtr {
                                params.push(ValType::I32);
                                params.push(ValType::I32);
                            } else if let Some(wt) = ir_to_wasm_ty(ty) {
                                params.push(wt);
                            }
                        }
                        let results: Vec<ValType> = if is_vec_ret {
                            vec![ValType::I64]
                        } else {
                            ir_to_wasm_ty(ir_fn.ret_type).into_iter().collect()
                        };
                        let ty_idx = next_ty_idx;
                        types.ty().function(params, results);
                        next_ty_idx += 1;
                        ty_idx
                    } else {
                        USER_TYPE_BASE + exp_fid.0
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut extra_arities: Vec<usize> = Vec::new();
        for &(fid, _) in &self.thunk_funcs {
            let target = &self.ir.functions[fid.0 as usize];
            let arity = target
                .params
                .iter()
                .filter(|(_, ty, _)| *ty != IrType::Unit)
                .count();
            if arity > 4 && !extra_arities.contains(&arity) {
                extra_arities.push(arity);
            }
        }
        for func in &self.ir.functions {
            for bb in &func.blocks {
                for inst in &bb.insts {
                    if let IrInst::EffectCall { arg_tys, .. } = inst {
                        let arity = 1 + arg_tys.iter().filter(|&&t| t != IrType::Unit).count();
                        if arity > 4 && !extra_arities.contains(&arity) {
                            extra_arities.push(arity);
                        }
                    }
                }
            }
        }
        extra_arities.sort_unstable();
        for arity in extra_arities {
            types
                .ty()
                .function(std::iter::repeat_n(ValType::I64, arity), [ValType::I64]);
            self.extra_thunk_types.insert(arity, next_ty_idx);
            next_ty_idx += 1;
        }
        let _ = next_ty_idx;
        module.section(&types);

        // 2. Import Section: WASI Preview 1 proc_exit (command mode only) + on-demand imports
        let mut imports = ImportSection::new();
        if !self.reactor {
            imports.import(
                "wasi_snapshot_preview1",
                "proc_exit",
                EntityType::Function(FUNC_IDX_PROC_EXIT),
            );
        }
        for (&hi, &ty_idx) in self.host_imports.iter().zip(host_type_indices.iter()) {
            let (mod_name, fn_name) = match hi {
                HostImport::WasiFdWrite => ("wasi_snapshot_preview1", "fd_write"),
                HostImport::WasiFdRead => ("wasi_snapshot_preview1", "fd_read"),
                HostImport::WasiClockTimeGet => ("wasi_snapshot_preview1", "clock_time_get"),
                HostImport::WasiArgsSizesGet => ("wasi_snapshot_preview1", "args_sizes_get"),
                HostImport::WasiArgsGet => ("wasi_snapshot_preview1", "args_get"),
                HostImport::WasiEnvironSizesGet => ("wasi_snapshot_preview1", "environ_sizes_get"),
                HostImport::WasiEnvironGet => ("wasi_snapshot_preview1", "environ_get"),
                HostImport::HostSleepMs => ("gobln_host", "sleep_ms"),
                HostImport::HostFsReadToString => ("gobln_host", "fs_read_to_string"),
                HostImport::HostFsRead => ("gobln_host", "fs_read"),
                HostImport::HostFsWrite => ("gobln_host", "fs_write"),
                HostImport::HostFsWriteString => ("gobln_host", "fs_write_string"),
                HostImport::HostFsCopy => ("gobln_host", "fs_copy"),
                HostImport::HostFsRename => ("gobln_host", "fs_rename"),
                HostImport::HostFsRemoveFile => ("gobln_host", "fs_remove_file"),
                HostImport::HostFsExists => ("gobln_host", "fs_exists"),
                HostImport::HostFsCreateDir => ("gobln_host", "fs_create_dir"),
                HostImport::HostFsCreateDirAll => ("gobln_host", "fs_create_dir_all"),
                HostImport::HostFsRemoveDir => ("gobln_host", "fs_remove_dir"),
                HostImport::HostFsRemoveDirAll => ("gobln_host", "fs_remove_dir_all"),
                HostImport::HostFsReadDir => ("gobln_host", "fs_read_dir"),
                HostImport::HostFsMetadata => ("gobln_host", "fs_metadata"),
                HostImport::HostFsAppend => ("gobln_host", "fs_append"),
                HostImport::HostFsAppendString => ("gobln_host", "fs_append_string"),
                HostImport::HostShellRun => ("gobln_host", "shell_run"),
                HostImport::HostShellRunWith => ("gobln_host", "shell_run_with"),
                HostImport::HostShellStreamSpawn => ("gobln_host", "shell_stream_spawn"),
                HostImport::HostShellStreamPoll => ("gobln_host", "shell_stream_poll"),
                HostImport::HostShellStreamStop => ("gobln_host", "shell_stream_stop"),
                HostImport::HostAsyncYield => ("gobln_host", "async_yield"),
                HostImport::HostRegexDrop => ("gobln_host", "regex_drop"),
                HostImport::HostRegexCompile => ("gobln_host", "regex_compile"),
                HostImport::HostRegexIsMatch => ("gobln_host", "regex_is_match"),
                HostImport::HostRegexFind => ("gobln_host", "regex_find"),
                HostImport::HostRegexFindAllPairs => ("gobln_host", "regex_find_all_pairs"),
                HostImport::HostRegexCapturesFlat => ("gobln_host", "regex_captures_flat"),
                HostImport::HostRegexCapturesAllFlat => ("gobln_host", "regex_captures_all_flat"),
                HostImport::HostRegexReplace => ("gobln_host", "regex_replace"),
                HostImport::HostRegexReplaceAll => ("gobln_host", "regex_replace_all"),
                HostImport::HostRegexSplit => ("gobln_host", "regex_split"),
                HostImport::HostRegexEscape => ("gobln_host", "regex_escape"),
            };
            imports.import(mod_name, fn_name, EntityType::Function(ty_idx));
        }
        for (&eidx, &ty_idx) in self.used_externs.iter().zip(extern_type_indices.iter()) {
            let ef = &self.ir.extern_fns[eidx as usize];
            imports.import("env", &ef.name, EntityType::Function(ty_idx));
        }
        if !self.reactor || !self.host_imports.is_empty() || !self.used_externs.is_empty() {
            module.section(&imports);
        }

        // 3. Function Section
        let mut funcs = FunctionSection::new();
        if self.reactor {
            // Local trapping stub occupying slot `extra_imports + 0` (reserved for `proc_exit`).
            funcs.function(FUNC_IDX_PROC_EXIT);
        }
        emit_runtime_func_decls(&mut funcs);
        for i in 0..self.ir.functions.len() {
            funcs.function(USER_TYPE_BASE + i as u32);
        }
        let thunk_func_base = self.extra_imports + USER_FUNC_BASE + self.ir.functions.len() as u32;
        for &(fid, _) in &self.thunk_funcs {
            let target = &self.ir.functions[fid.0 as usize];
            let arity = target
                .params
                .iter()
                .filter(|(_, ty, _)| *ty != IrType::Unit)
                .count();
            funcs.function(self.thunk_type_idx_for(arity));
        }
        let closure_thunk_func_base = thunk_func_base + self.thunk_funcs.len() as u32;
        for &cty in &closure_thunk_type_indices {
            funcs.function(cty);
        }
        let env_drop_func_base = closure_thunk_func_base + self.closure_thunks.len() as u32;
        for _ in &self.env_drop_structs {
            funcs.function(2); // RT_FREE type index: (i32) -> ()
        }
        let vec_drop_struct_func_base = env_drop_func_base + self.env_drop_structs.len() as u32;
        for _ in &self.vec_drop_structs {
            funcs.function(2); // (i32) -> ()
        }
        let vec_drop_enum_func_base =
            vec_drop_struct_func_base + self.vec_drop_structs.len() as u32;
        for _ in &self.vec_drop_enums {
            funcs.function(2); // (i32) -> ()
        }
        let vec_drop_array_func_base = vec_drop_enum_func_base + self.vec_drop_enums.len() as u32;
        for _ in &self.vec_drop_arrays {
            funcs.function(2); // (i32) -> ()
        }
        let tier2_extra_funcs = (self.closure_thunks.len()
            + self.env_drop_structs.len()
            + self.vec_drop_structs.len()
            + self.vec_drop_enums.len()
            + self.vec_drop_arrays.len()) as u32;
        if let Some(tty) = trap_type_idx {
            funcs.function(tty);
        }
        if let Some(aty) = wasi_args_type_idx {
            funcs.function(aty);
        }
        if let Some(ety) = wasi_env_type_idx {
            funcs.function(ety);
        }
        if let Some(uty) = wasi_utf8_validate_type_idx {
            funcs.function(uty);
        }
        if let Some(rty) = wasi_read_line_type_idx {
            funcs.function(rty);
        }
        if let Some(aty) = wasi_read_all_raw_type_idx {
            funcs.function(aty);
        }
        if let Some(vty) = wasi_bytes_to_vec_type_idx {
            funcs.function(vty);
        }
        if let Some(bty) = wasi_read_bytes_type_idx {
            funcs.function(bty);
        }
        if let Some(bty) = bigint_ty_base {
            emit_bigint_func_decls(&mut funcs, bty);
        }
        let extra_helper_count = tier2_extra_funcs
            + u32::from(self.uses_trap)
            + u32::from(self.wasi_args_fn_idx.is_some())
            + u32::from(self.wasi_env_fn_idx.is_some())
            + u32::from(self.wasi_utf8_validate_fn_idx.is_some())
            + u32::from(self.wasi_read_line_fn_idx.is_some())
            + u32::from(self.wasi_read_all_raw_fn_idx.is_some())
            + u32::from(self.wasi_bytes_to_vec_fn_idx.is_some())
            + u32::from(self.wasi_read_bytes_fn_idx.is_some())
            + if self.bigint_fn_base.is_some() {
                BIGINT_RT_COUNT
            } else {
                0
            };
        let start_fn_idx = if self.reactor {
            None
        } else {
            self.ir.entry_func.map(|_| {
                funcs.function(TYPE_START);
                thunk_func_base + self.thunk_funcs.len() as u32 + extra_helper_count
            })
        };
        let reactor_fn_base = if let Some(rty) = reactor_ty_base {
            let base = thunk_func_base + self.thunk_funcs.len() as u32 + extra_helper_count;
            funcs.function(rty); // +0: gob_init
            funcs.function(rty + 1); // +1: gob_alloc
            funcs.function(rty + 2); // +2: gob_free
            funcs.function(rty + 1); // +3: gob_string_new
            funcs.function(rty + 3); // +4: gob_string_ptr
            funcs.function(rty + 3); // +5: gob_string_len
            funcs.function(rty + 4); // +6: gob_drop
            for &ty_idx in &reactor_export_types {
                funcs.function(ty_idx);
            }
            Some(base)
        } else {
            None
        };
        module.section(&funcs);

        // 4. Table Section (funcref table for dictionary passing & closures; index 0 permanently reserved)
        let mut tables = TableSection::new();
        let table_len = (1 + self.table_entries.len()) as u64;
        tables.table(TableType {
            element_type: RefType::FUNCREF,
            minimum: table_len,
            maximum: Some(table_len),
            table64: false,
            shared: false,
        });
        module.section(&tables);

        // 5. Memory Section (32 pages = 2 MiB initial, linear memory without WasmGC)
        let mut memories = MemorySection::new();
        memories.memory(MemoryType {
            minimum: 32,
            maximum: None,
            memory64: false,
            shared: false,
            page_size_log2: None,
        });
        module.section(&memories);

        // 6. Global Section (heap_ptr, free_list, stack_ptr, alloc_count, live_allocs)
        let mut globals = GlobalSection::new();
        let mut_i32 = GlobalType {
            val_type: ValType::I32,
            mutable: true,
            shared: false,
        };
        globals.global(mut_i32, &ConstExpr::i32_const(self.heap_base as i32)); // GLOBAL_HEAP_PTR = 0
        globals.global(mut_i32, &ConstExpr::i32_const(0)); // GLOBAL_FREE_LIST = 1
        globals.global(mut_i32, &ConstExpr::i32_const(self.stack_base as i32)); // GLOBAL_STACK_PTR = 2
        globals.global(mut_i32, &ConstExpr::i32_const(0)); // GLOBAL_ALLOC_COUNT = 3
        globals.global(mut_i32, &ConstExpr::i32_const(0)); // GLOBAL_LIVE_ALLOCS = 4
        if self.stdin_buf_off.is_some() {
            globals.global(mut_i32, &ConstExpr::i32_const(0)); // GLOBAL_STDIN_POS = 5
            globals.global(mut_i32, &ConstExpr::i32_const(0)); // GLOBAL_STDIN_LEN = 6
        }
        module.section(&globals);

        // 7. Export Section
        let mut exports = ExportSection::new();
        exports.export("memory", ExportKind::Memory, 0);
        if let (Some(entry_id), Some(start_idx)) = (self.ir.entry_func, start_fn_idx) {
            exports.export("_start", ExportKind::Func, start_idx);
            exports.export("main", ExportKind::Func, self.user_fn(entry_id));
        }
        for (idx, t) in self.ir.tests.iter().enumerate() {
            exports.export(
                &format!("__gob_test_{idx}"),
                ExportKind::Func,
                self.user_fn(t.func),
            );
        }
        if let Some(rbase) = reactor_fn_base {
            exports.export("gob_init", ExportKind::Func, rbase);
            exports.export("gob_alloc", ExportKind::Func, rbase + 1);
            exports.export("gob_free", ExportKind::Func, rbase + 2);
            exports.export("gob_string_new", ExportKind::Func, rbase + 3);
            exports.export("gob_string_ptr", ExportKind::Func, rbase + 4);
            exports.export("gob_string_len", ExportKind::Func, rbase + 5);
            exports.export("gob_drop", ExportKind::Func, rbase + 6);
            for (i, (name, _)) in self.ir.exports.iter().enumerate() {
                exports.export(name, ExportKind::Func, rbase + 7 + i as u32);
            }
        }
        exports.export("__gob_alloc", ExportKind::Func, self.rt(RT_ALLOC));
        exports.export(
            "__gob_alloc_count",
            ExportKind::Func,
            self.rt(RT_GET_ALLOC_COUNT),
        );
        exports.export(
            "__gob_live_allocs",
            ExportKind::Func,
            self.rt(RT_GET_LIVE_ALLOCS),
        );
        module.section(&exports);

        // 8. Element Section
        if !self.table_entries.is_empty() {
            let mut elements = ElementSection::new();
            let table_fn_indices: Vec<u32> = self
                .table_entries
                .iter()
                .map(|entry| match *entry {
                    TableSlot::PackedThunk(i) => thunk_func_base + i as u32,
                    TableSlot::ClosureThunk(i) => closure_thunk_func_base + i as u32,
                    TableSlot::ClosureBody(fid) => self.user_fn(fid),
                    TableSlot::EnvDrop(i) => env_drop_func_base + i as u32,
                    TableSlot::VecStructDrop(i) => vec_drop_struct_func_base + i as u32,
                    TableSlot::VecEnumDrop(i) => vec_drop_enum_func_base + i as u32,
                    TableSlot::VecArrayDrop(i) => vec_drop_array_func_base + i as u32,
                })
                .collect();
            elements.active(
                Some(0),
                &ConstExpr::i32_const(1),
                Elements::Functions(Cow::Borrowed(&table_fn_indices)),
            );
            module.section(&elements);
        }

        // 9. Code Section
        let mut codes = CodeSection::new();
        if self.reactor {
            let mut f_abort = Function::new([]);
            f_abort.instruction(&Instruction::Unreachable);
            f_abort.instruction(&Instruction::End);
            codes.function(&f_abort);
        }
        let regex_drop_fn_idx = self.host_import_idx.get(&HostImport::HostRegexDrop).copied();
        emit_runtime_bodies_with_options(
            &mut codes,
            self.extra_imports,
            self.heap_base,
            regex_drop_fn_idx,
        );
        for f in &self.ir.functions {
            codes.function(&self.emit_user_fn(f));
        }
        for &(fid, retain_params) in &self.thunk_funcs {
            codes.function(&self.emit_thunk_fn(fid, retain_params));
        }
        for &fid in &self.closure_thunks {
            codes.function(&self.emit_closure_thunk_fn(fid));
        }
        for &sid in &self.env_drop_structs {
            codes.function(&self.emit_env_drop_fn(sid));
        }
        for &sid in &self.vec_drop_structs {
            codes.function(&self.emit_vec_struct_drop_fn(sid));
        }
        for &eid in &self.vec_drop_enums {
            codes.function(&self.emit_vec_enum_drop_fn(eid));
        }
        for &aid in &self.vec_drop_arrays {
            codes.function(&self.emit_vec_array_drop_fn(aid));
        }
        if self.uses_trap {
            codes.function(&self.emit_trap_fn());
        }
        if self.wasi_args_fn_idx.is_some() {
            codes.function(&self.emit_wasi_args_fn());
        }
        if self.wasi_env_fn_idx.is_some() {
            codes.function(&self.emit_wasi_env_fn());
        }
        if self.wasi_utf8_validate_fn_idx.is_some() {
            codes.function(&self.emit_wasi_utf8_validate_fn());
        }
        if self.wasi_read_line_fn_idx.is_some() {
            codes.function(&self.emit_wasi_read_line_fn());
        }
        if self.wasi_read_all_raw_fn_idx.is_some() {
            codes.function(&self.emit_wasi_read_all_raw_fn());
        }
        if self.wasi_bytes_to_vec_fn_idx.is_some() {
            codes.function(&self.emit_wasi_bytes_to_vec_fn());
        }
        if self.wasi_read_bytes_fn_idx.is_some() {
            codes.function(&self.emit_wasi_read_bytes_fn());
        }
        if let Some(bi_base) = self.bigint_fn_base {
            emit_bigint_bodies(&mut codes, self.extra_imports, bi_base);
        }
        if !self.reactor
            && let Some(entry_id) = self.ir.entry_func
        {
            let entry_ret = self.ir.functions[entry_id.0 as usize].ret_type;
            codes.function(&emit_start_fn(self.user_fn(entry_id), entry_ret));
        }
        if reactor_fn_base.is_some() {
            self.emit_reactor_helper_bodies(&mut codes);
            for (_, exp_fid) in &self.ir.exports {
                codes.function(&self.emit_reactor_export_shim(*exp_fid));
            }
        }
        module.section(&codes);

        // 10. Data Section (static string literals + static trait dictionaries + trap strings/scratch)
        if !self.static_data.is_empty() {
            let mut data = DataSection::new();
            data.active(
                0,
                &ConstExpr::i32_const(STATIC_DATA_BASE as i32),
                self.static_data.iter().copied(),
            );
            module.section(&data);
        }

        // 11. Custom `name` Section (strictly ascending function indices for readable Wasmtime backtraces)
        debug_assert_eq!(RUNTIME_FUNC_NAMES.len() as u32, USER_FUNC_BASE - RT_ALLOC);
        let mut func_names = NameMap::new();
        let mut fn_idx = 0u32;
        if !self.reactor {
            func_names.append(fn_idx, "proc_exit");
            fn_idx += 1;
        }
        for &hi in &self.host_imports {
            let imp_name = match hi {
                HostImport::WasiFdWrite => "fd_write",
                HostImport::WasiFdRead => "fd_read",
                HostImport::WasiClockTimeGet => "clock_time_get",
                HostImport::WasiArgsSizesGet => "args_sizes_get",
                HostImport::WasiArgsGet => "args_get",
                HostImport::WasiEnvironSizesGet => "environ_sizes_get",
                HostImport::WasiEnvironGet => "environ_get",
                HostImport::HostSleepMs => "sleep_ms",
                HostImport::HostFsReadToString => "fs_read_to_string",
                HostImport::HostFsRead => "fs_read",
                HostImport::HostFsWrite => "fs_write",
                HostImport::HostFsWriteString => "fs_write_string",
                HostImport::HostFsCopy => "fs_copy",
                HostImport::HostFsRename => "fs_rename",
                HostImport::HostFsRemoveFile => "fs_remove_file",
                HostImport::HostFsExists => "fs_exists",
                HostImport::HostFsCreateDir => "fs_create_dir",
                HostImport::HostFsCreateDirAll => "fs_create_dir_all",
                HostImport::HostFsRemoveDir => "fs_remove_dir",
                HostImport::HostFsRemoveDirAll => "fs_remove_dir_all",
                HostImport::HostFsReadDir => "fs_read_dir",
                HostImport::HostFsMetadata => "fs_metadata",
                HostImport::HostFsAppend => "fs_append",
                HostImport::HostFsAppendString => "fs_append_string",
                HostImport::HostShellRun => "shell_run",
                HostImport::HostShellRunWith => "shell_run_with",
                HostImport::HostShellStreamSpawn => "shell_stream_spawn",
                HostImport::HostShellStreamPoll => "shell_stream_poll",
                HostImport::HostShellStreamStop => "shell_stream_stop",
                HostImport::HostAsyncYield => "async_yield",
                HostImport::HostRegexDrop => "regex_drop",
                HostImport::HostRegexCompile => "regex_compile",
                HostImport::HostRegexIsMatch => "regex_is_match",
                HostImport::HostRegexFind => "regex_find",
                HostImport::HostRegexFindAllPairs => "regex_find_all_pairs",
                HostImport::HostRegexCapturesFlat => "regex_captures_flat",
                HostImport::HostRegexCapturesAllFlat => "regex_captures_all_flat",
                HostImport::HostRegexReplace => "regex_replace",
                HostImport::HostRegexReplaceAll => "regex_replace_all",
                HostImport::HostRegexSplit => "regex_split",
                HostImport::HostRegexEscape => "regex_escape",
            };
            func_names.append(fn_idx, imp_name);
            fn_idx += 1;
        }
        for &eidx in &self.used_externs {
            func_names.append(fn_idx, &self.ir.extern_fns[eidx as usize].name);
            fn_idx += 1;
        }
        if self.reactor {
            func_names.append(fn_idx, "__gob_reactor_abort");
            fn_idx += 1;
        }
        for &rt_name in RUNTIME_FUNC_NAMES {
            func_names.append(fn_idx, rt_name);
            fn_idx += 1;
        }
        for f in &self.ir.functions {
            func_names.append(fn_idx, &f.name);
            fn_idx += 1;
        }
        for &(fid, _) in &self.thunk_funcs {
            let target = &self.ir.functions[fid.0 as usize];
            func_names.append(fn_idx, &format!("__thunk_{}", target.name));
            fn_idx += 1;
        }
        for &fid in &self.closure_thunks {
            let target = &self.ir.functions[fid.0 as usize];
            func_names.append(fn_idx, &format!("__cthunk_{}", target.name));
            fn_idx += 1;
        }
        for &sid in &self.env_drop_structs {
            func_names.append(fn_idx, &format!("__drop_env_{}", sid.0));
            fn_idx += 1;
        }
        for &sid in &self.vec_drop_structs {
            func_names.append(fn_idx, &format!("__drop_elem_struct_{}", sid.0));
            fn_idx += 1;
        }
        for &eid in &self.vec_drop_enums {
            func_names.append(fn_idx, &format!("__drop_elem_enum_{}", eid.0));
            fn_idx += 1;
        }
        for &aid in &self.vec_drop_arrays {
            func_names.append(fn_idx, &format!("__drop_elem_array_{}", aid.0));
            fn_idx += 1;
        }
        if let Some(tidx) = self.trap_fn_idx {
            debug_assert_eq!(fn_idx, tidx);
            func_names.append(fn_idx, "__gobln_trap");
            fn_idx += 1;
        }
        if let Some(aidx) = self.wasi_args_fn_idx {
            debug_assert_eq!(fn_idx, aidx);
            func_names.append(fn_idx, "__gob_wasi_args");
            fn_idx += 1;
        }
        if let Some(eidx) = self.wasi_env_fn_idx {
            debug_assert_eq!(fn_idx, eidx);
            func_names.append(fn_idx, "__gob_wasi_env");
            fn_idx += 1;
        }
        if let Some(uidx) = self.wasi_utf8_validate_fn_idx {
            debug_assert_eq!(fn_idx, uidx);
            func_names.append(fn_idx, "__gob_wasi_utf8_validate");
            fn_idx += 1;
        }
        if let Some(ridx) = self.wasi_read_line_fn_idx {
            debug_assert_eq!(fn_idx, ridx);
            func_names.append(fn_idx, "__gob_wasi_read_line_raw");
            fn_idx += 1;
        }
        if let Some(aidx) = self.wasi_read_all_raw_fn_idx {
            debug_assert_eq!(fn_idx, aidx);
            func_names.append(fn_idx, "__gob_wasi_read_all_raw");
            fn_idx += 1;
        }
        if let Some(vidx) = self.wasi_bytes_to_vec_fn_idx {
            debug_assert_eq!(fn_idx, vidx);
            func_names.append(fn_idx, "__gob_wasi_bytes_to_vec_u8");
            fn_idx += 1;
        }
        if let Some(bidx) = self.wasi_read_bytes_fn_idx {
            debug_assert_eq!(fn_idx, bidx);
            func_names.append(fn_idx, "__gob_wasi_read_bytes");
            fn_idx += 1;
        }
        if let Some(bi_base) = self.bigint_fn_base {
            debug_assert_eq!(fn_idx, bi_base);
            for &bname in BIGINT_RT_NAMES {
                func_names.append(fn_idx, bname);
                fn_idx += 1;
            }
        }
        if let Some(sidx) = start_fn_idx {
            debug_assert_eq!(fn_idx, sidx);
            func_names.append(fn_idx, "_start");
            fn_idx += 1;
        }
        if let Some(rbase) = reactor_fn_base {
            debug_assert_eq!(fn_idx, rbase);
            for name in [
                "gob_init",
                "gob_alloc",
                "gob_free",
                "gob_string_new",
                "gob_string_ptr",
                "gob_string_len",
                "gob_drop",
            ] {
                func_names.append(fn_idx, name);
                fn_idx += 1;
            }
            for (name, _) in &self.ir.exports {
                func_names.append(fn_idx, &format!("__gob_export_shim_{name}"));
                fn_idx += 1;
            }
        }
        let mut name_section = NameSection::new();
        if let Some(ref mod_name) = self.ir.module_name {
            name_section.module(mod_name);
        }
        name_section.functions(&func_names);
        module.section(&name_section);

        // 12. Custom `gobln_abi` Section (lightweight ABI compatibility tag)
        module.section(&CustomSection {
            name: Cow::Borrowed("gobln_abi"),
            data: Cow::Borrowed(b"wasi-abi-v4"),
        });

        module.finish()
    }

    fn emit_thunk_fn(&self, fid: FuncId, retain_params: bool) -> Function {
        let target = &self.ir.functions[fid.0 as usize];
        let arity = target
            .params
            .iter()
            .filter(|(_, ty, _)| *ty != IrType::Unit)
            .count();
        let scratch_p = arity.max(1) as u32;
        let mut f = if retain_params {
            Function::new([(1, ValType::I32)])
        } else {
            Function::new([])
        };
        let mut param_slot = 0u32;
        for &(_, ty, _) in &target.params {
            if ty == IrType::Unit {
                continue;
            }
            f.instruction(&Instruction::LocalGet(param_slot));
            emit_unpack_from_i64(&mut f, ty);
            if retain_params && is_rc_or_inline_array(ty) {
                // Borrowed callback from runtime (e.g. Map/SortedMap key hash/eq/cmp):
                // retain heap param before handing owned reference to callee.
                f.instruction(&Instruction::LocalTee(scratch_p));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32Ne);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(scratch_p));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32GtS);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(scratch_p));
                f.instruction(&Instruction::LocalGet(scratch_p));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(scratch_p));
            }
            param_slot += 1;
        }
        f.instruction(&Instruction::Call(self.user_fn(fid)));
        match target.ret_type {
            IrType::Unit => {
                f.instruction(&Instruction::I64Const(0));
            }
            IrType::I64 | IrType::U64 | IrType::Usize | IrType::FnPtr => {}
            IrType::F64 => {
                f.instruction(&Instruction::I64ReinterpretF64);
            }
            IrType::F32 => {
                f.instruction(&Instruction::I32ReinterpretF32);
                f.instruction(&Instruction::I64ExtendI32U);
            }
            _ => {
                f.instruction(&Instruction::I64ExtendI32U);
            }
        }
        f.instruction(&Instruction::End);
        f
    }

    /// Emits a Tier 2 closure thunk `(env_ptr: i32, args...) -> ret` wrapping a non-capturing function.
    /// Uses a regular `call` (no `return_call`).
    fn emit_closure_thunk_fn(&self, fid: FuncId) -> Function {
        let target = &self.ir.functions[fid.0 as usize];
        let mut f = Function::new([]);
        let mut param_slot = 1u32; // param 0 is ignored `_env_ptr: i32`
        for &(_, ty, _) in &target.params {
            if ir_to_wasm_ty(ty).is_none() {
                continue;
            }
            f.instruction(&Instruction::LocalGet(param_slot));
            param_slot += 1;
        }
        f.instruction(&Instruction::Call(self.user_fn(fid)));
        f.instruction(&Instruction::End);
        f
    }

    /// Emits a Tier 2 `env_drop(env_ptr: i32) -> ()` helper that drops all RC-managed captured fields
    /// (including nested `FnPtr`s) without calling `RT_FREE(env_ptr)` (`fn_rc_dec` frees immediately after).
    fn emit_env_drop_fn(&self, sid: StructId) -> Function {
        let mut f = Function::new([(3, ValType::I32)]); // locals 1,2,3 = scratch s0,s1,s2
        let scratch = ScratchLocals {
            s0: 1,
            s1: 2,
            s2: 3,
            s64: 0,
        };
        let fields: Vec<(u32, IrType)> = self.ir.structs[sid.0 as usize]
            .fields
            .iter()
            .filter(|fl| is_rc_or_inline_array(fl.ty))
            .map(|fl| (fl.offset, fl.ty))
            .collect();
        for (off, fty) in fields {
            if fty == IrType::FnPtr {
                f.instruction(&Instruction::LocalGet(0));
                f.instruction(&Instruction::I32Load(ma(off + 4, 2)));
                f.instruction(&Instruction::I32Const(9));
                f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
            } else if let IrType::StructPtr(child_sid) = fty
                && self.ir.structs[child_sid.0 as usize].is_closure_env
            {
                f.instruction(&Instruction::LocalGet(0));
                f.instruction(&Instruction::I32Load(ma(off, 2)));
                f.instruction(&Instruction::I32Const(9));
                f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
            } else if let IrType::StructPtr(child_sid) = fty
                && self.struct_has_rc_fields(child_sid)
            {
                f.instruction(&Instruction::LocalGet(0));
                f.instruction(&Instruction::I32Load(ma(off, 2)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                self.emit_wasm_rc_dec_ptr(&mut f, scratch.s0, fty, &scratch, 0);
            } else if let IrType::EnumPtr(child_eid) = fty
                && let Some(&slot) = self.vec_drop_enum_slot.get(&child_eid)
            {
                f.instruction(&Instruction::LocalGet(0));
                f.instruction(&Instruction::I32Load(ma(off, 2)));
                f.instruction(&Instruction::I32Const(slot as i32));
                f.instruction(&Instruction::CallIndirect {
                    type_index: 2,
                    table_index: 0,
                });
            } else if let IrType::InlineArray(child_aid) = fty
                && let Some(&slot) = self.vec_drop_array_slot.get(&child_aid)
            {
                f.instruction(&Instruction::LocalGet(0));
                f.instruction(&Instruction::I32Load(ma(off, 2)));
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Const(slot as i32));
                f.instruction(&Instruction::CallIndirect {
                    type_index: 2,
                    table_index: 0,
                });
                f.instruction(&Instruction::End);
            } else if matches!(fty, IrType::InlineArray(_)) {
                f.instruction(&Instruction::LocalGet(0));
                f.instruction(&Instruction::I32Load(ma(off, 2)));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
            } else if let Some(kind) = fty.rc_kind() {
                f.instruction(&Instruction::LocalGet(0));
                f.instruction(&Instruction::I32Load(ma(off, 2)));
                f.instruction(&Instruction::I32Const(rc_kind_to_i32(kind)));
                f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
            }
        }
        f.instruction(&Instruction::End);
        f
    }

    fn emit_drop_field_value(
        &self,
        f: &mut Function,
        base_local: u32,
        off: u32,
        fty: IrType,
        tmp_local: u32,
    ) {
        if fty == IrType::FnPtr {
            f.instruction(&Instruction::LocalGet(base_local));
            f.instruction(&Instruction::I32Load(ma(off + 4, 2)));
            f.instruction(&Instruction::I32Const(9));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
        } else if let IrType::StructPtr(child_sid) = fty
            && self.ir.structs[child_sid.0 as usize].is_closure_env
        {
            f.instruction(&Instruction::LocalGet(base_local));
            f.instruction(&Instruction::I32Load(ma(off, 2)));
            f.instruction(&Instruction::I32Const(9));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
        } else if let IrType::StructPtr(child_sid) = fty
            && let Some(&slot) = self.vec_drop_struct_slot.get(&child_sid)
        {
            f.instruction(&Instruction::LocalGet(base_local));
            f.instruction(&Instruction::I32Load(ma(off, 2)));
            f.instruction(&Instruction::LocalTee(tmp_local));
            f.instruction(&Instruction::If(BlockType::Empty));
            f.instruction(&Instruction::LocalGet(tmp_local));
            f.instruction(&Instruction::I32Const(slot as i32));
            f.instruction(&Instruction::CallIndirect {
                type_index: 2,
                table_index: 0,
            });
            f.instruction(&Instruction::End);
        } else if let IrType::EnumPtr(child_eid) = fty
            && let Some(&slot) = self.vec_drop_enum_slot.get(&child_eid)
        {
            f.instruction(&Instruction::LocalGet(base_local));
            f.instruction(&Instruction::I32Load(ma(off, 2)));
            f.instruction(&Instruction::LocalTee(tmp_local));
            f.instruction(&Instruction::If(BlockType::Empty));
            f.instruction(&Instruction::LocalGet(tmp_local));
            f.instruction(&Instruction::I32Const(slot as i32));
            f.instruction(&Instruction::CallIndirect {
                type_index: 2,
                table_index: 0,
            });
            f.instruction(&Instruction::End);
        } else if let IrType::InlineArray(child_aid) = fty
            && let Some(&slot) = self.vec_drop_array_slot.get(&child_aid)
        {
            f.instruction(&Instruction::LocalGet(base_local));
            f.instruction(&Instruction::I32Load(ma(off, 2)));
            f.instruction(&Instruction::LocalTee(tmp_local));
            f.instruction(&Instruction::If(BlockType::Empty));
            f.instruction(&Instruction::LocalGet(tmp_local));
            f.instruction(&Instruction::I32Const(slot as i32));
            f.instruction(&Instruction::CallIndirect {
                type_index: 2,
                table_index: 0,
            });
            f.instruction(&Instruction::End);
        } else if matches!(fty, IrType::InlineArray(_)) {
            f.instruction(&Instruction::LocalGet(base_local));
            f.instruction(&Instruction::I32Load(ma(off, 2)));
            f.instruction(&Instruction::I32Const(0));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
        } else if let Some(kind) = fty.rc_kind() {
            f.instruction(&Instruction::LocalGet(base_local));
            f.instruction(&Instruction::I32Load(ma(off, 2)));
            f.instruction(&Instruction::I32Const(rc_kind_to_i32(kind)));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
        }
    }

    fn emit_vec_struct_drop_fn(&self, sid: StructId) -> Function {
        // param: 0=ptr; locals: 1=rc, 2=tmp
        let mut f = Function::new([(2, ValType::I32)]);
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::Return);
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::LocalTee(1));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32LeS);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::Return);
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Sub);
        f.instruction(&Instruction::LocalTee(1));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::If(BlockType::Empty));
        let fields: Vec<(u32, IrType)> = self.ir.structs[sid.0 as usize]
            .fields
            .iter()
            .filter(|fl| is_rc_or_inline_array(fl.ty))
            .map(|fl| (fl.offset, fl.ty))
            .collect();
        for (off, fty) in fields {
            self.emit_drop_field_value(&mut f, 0, off, fty, 2);
        }
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
        f
    }

    fn emit_vec_enum_drop_fn(&self, eid: EnumId) -> Function {
        // param: 0=ptr; locals: 1=rc/tag, 2=tmp
        let mut f = Function::new([(2, ValType::I32)]);
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::Return);
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::LocalTee(1));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32LeS);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::Return);
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Sub);
        f.instruction(&Instruction::LocalTee(1));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32Load(ma(4, 2)));
        f.instruction(&Instruction::LocalSet(1));
        for v in &self.ir.enums[eid.0 as usize].variants {
            let rc_payloads: Vec<(u32, IrType)> = v
                .payloads
                .iter()
                .filter(|p| is_rc_or_inline_array(p.ty))
                .map(|p| (p.offset, p.ty))
                .collect();
            if rc_payloads.is_empty() {
                continue;
            }
            f.instruction(&Instruction::LocalGet(1));
            f.instruction(&Instruction::I32Const(v.tag as i32));
            f.instruction(&Instruction::I32Eq);
            f.instruction(&Instruction::If(BlockType::Empty));
            for (off, pty) in rc_payloads {
                self.emit_drop_field_value(&mut f, 0, off, pty, 2);
            }
            f.instruction(&Instruction::End);
        }
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
        f
    }

    fn emit_vec_array_drop_fn(&self, aid: ArrayLayoutId) -> Function {
        // param: 0=ptr; locals: 1=rc, 2=idx
        let mut f = Function::new([(2, ValType::I32)]);
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::Return);
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::LocalTee(1));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32LeS);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::Return);
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Sub);
        f.instruction(&Instruction::LocalTee(1));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::If(BlockType::Empty));
        let scratch = ScratchLocals {
            s0: 2,
            s1: 2,
            s2: 2,
            s64: 0,
        };
        self.emit_wasm_inline_array_drop_elems(&mut f, 0, aid, &scratch);
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
        f
    }

    fn wasm_vec_elem_size(&self, elem_ty: IrType) -> u32 {
        if let Some(pod_sid) = gobln_ir::is_inline_pod_struct(&self.ir.structs, elem_ty)
            && let Some(pod) = gobln_ir::pod_vec_elem_layout(
                &self.ir.structs,
                pod_sid,
                gobln_ir::PodTarget::Wasm32,
            )
        {
            return pod.stride as u32;
        }
        wasm_container_elem_size(elem_ty)
    }

    fn emit_wasm_pod_copy_to_inline(
        &self,
        f: &mut Function,
        pod_sid: StructId,
        dst_inline: u32,
        src_boxed: u32,
    ) {
        let sl = &self.ir.structs[pod_sid.0 as usize];
        let pod =
            gobln_ir::pod_vec_elem_layout(&self.ir.structs, pod_sid, gobln_ir::PodTarget::Wasm32)
                .expect("wasm pod layout");
        if wasm_pod_matches_boxed(sl) {
            f.instruction(&Instruction::LocalGet(dst_inline));
            f.instruction(&Instruction::LocalGet(src_boxed));
            f.instruction(&Instruction::I32Const(8));
            f.instruction(&Instruction::I32Add);
            f.instruction(&Instruction::I32Const(pod.size as i32));
            f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
        } else {
            for (fi, fl) in sl.fields.iter().enumerate() {
                f.instruction(&Instruction::LocalGet(dst_inline));
                f.instruction(&Instruction::LocalGet(src_boxed));
                emit_load(f, fl.ty, fl.offset);
                emit_wasm_pod_store_field(f, fl.ty, pod.field_offsets[fi] as u32);
            }
        }
    }

    fn emit_wasm_pod_alloc_and_copy_to_boxed(
        &self,
        f: &mut Function,
        pod_sid: StructId,
        dst_boxed: u32,
        src_inline: u32,
    ) {
        let sl = &self.ir.structs[pod_sid.0 as usize];
        let pod =
            gobln_ir::pod_vec_elem_layout(&self.ir.structs, pod_sid, gobln_ir::PodTarget::Wasm32)
                .expect("wasm pod layout");
        f.instruction(&Instruction::I32Const(sl.total_size as i32));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalTee(dst_boxed));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(dst_boxed));
        f.instruction(&Instruction::I32Const(sl.total_size as i32));
        f.instruction(&Instruction::I32Store(ma(4, 2)));
        if wasm_pod_matches_boxed(sl) {
            f.instruction(&Instruction::LocalGet(dst_boxed));
            f.instruction(&Instruction::I32Const(8));
            f.instruction(&Instruction::I32Add);
            f.instruction(&Instruction::LocalGet(src_inline));
            f.instruction(&Instruction::I32Const(pod.size as i32));
            f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
        } else {
            for (fi, fl) in sl.fields.iter().enumerate() {
                f.instruction(&Instruction::LocalGet(dst_boxed));
                f.instruction(&Instruction::LocalGet(src_inline));
                emit_wasm_pod_load_field(f, fl.ty, pod.field_offsets[fi] as u32);
                emit_store(f, fl.ty, fl.offset);
            }
        }
    }

    fn wasm_vec_elem_tag(&self, elem_ty: IrType) -> i32 {
        match elem_ty {
            IrType::FnPtr => VEC_TAG_FN_PTR,
            IrType::StructPtr(sid) => {
                if self.ir.structs[sid.0 as usize].is_closure_env {
                    VEC_TAG_FN_PTR
                } else if gobln_ir::is_inline_pod_struct(&self.ir.structs, elem_ty).is_some() {
                    0
                } else if let Some(&slot) = self.vec_drop_struct_slot.get(&sid) {
                    (slot as i32) | VEC_TAG_DROP_FN_BIT
                } else {
                    rc_kind_to_i32(RcKind::Simple) + 1
                }
            }
            IrType::EnumPtr(eid) => {
                if let Some(&slot) = self.vec_drop_enum_slot.get(&eid) {
                    (slot as i32) | VEC_TAG_DROP_FN_BIT
                } else {
                    rc_kind_to_i32(RcKind::Simple) + 1
                }
            }
            IrType::InlineArray(aid) => {
                if let Some(&slot) = self.vec_drop_array_slot.get(&aid) {
                    (slot as i32) | VEC_TAG_DROP_FN_BIT
                } else {
                    rc_kind_to_i32(RcKind::Simple) + 1
                }
            }
            _ => elem_ty.rc_kind().map_or(0, |k| rc_kind_to_i32(k) + 1),
        }
    }

    fn emit_set_vec_elem_tag(&self, f: &mut Function, vec_local: u32, elem_ty: IrType) {
        let tag = self.wasm_vec_elem_tag(elem_ty);
        if tag != 0 {
            f.instruction(&Instruction::LocalGet(vec_local));
            f.instruction(&Instruction::I32Const(tag));
            f.instruction(&Instruction::I32Store(ma(20, 2)));
        }
    }

    /// Increments RC for each copied heap-RC element in `vec_local` (clobbers `scratch.s1` and `scratch.s2` only).
    fn emit_rc_inc_vec_elems(
        &self,
        f: &mut Function,
        vec_local: u32,
        elem_ty: IrType,
        scratch: &ScratchLocals,
    ) {
        if !is_rc_or_inline_array(elem_ty) {
            return;
        }
        let esize = if elem_ty == IrType::FnPtr {
            8
        } else {
            elem_ty.storage_size().max(4)
        };
        let ptr_off = if elem_ty == IrType::FnPtr { 4 } else { 0 };
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(scratch.s1));
        f.instruction(&Instruction::Block(BlockType::Empty));
        f.instruction(&Instruction::Loop(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(scratch.s1));
        f.instruction(&Instruction::LocalGet(vec_local));
        f.instruction(&Instruction::I32Load(ma(4, 2))); // len
        f.instruction(&Instruction::I32GeU);
        f.instruction(&Instruction::BrIf(1));
        f.instruction(&Instruction::LocalGet(vec_local));
        f.instruction(&Instruction::I32Load(ma(16, 2))); // data
        f.instruction(&Instruction::LocalGet(scratch.s1));
        f.instruction(&Instruction::I32Const(esize as i32));
        f.instruction(&Instruction::I32Mul);
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Load(ma(ptr_off, 2)));
        f.instruction(&Instruction::LocalTee(scratch.s2));
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(scratch.s2));
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32GtS);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(scratch.s2));
        f.instruction(&Instruction::LocalGet(scratch.s2));
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::LocalGet(scratch.s1));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalSet(scratch.s1));
        f.instruction(&Instruction::Br(0));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
    }

    fn emit_user_fn(&self, ir_fn: &IrFunction) -> Function {
        let mut local_map: Vec<Option<u32>> = vec![None; ir_fn.locals.len()];
        let mut next_wasm_local = 0u32;

        for &(local_id, ty, _) in &ir_fn.params {
            if ir_to_wasm_ty(ty).is_some() {
                local_map[local_id.0 as usize] = Some(next_wasm_local);
                next_wasm_local += 1;
            }
        }

        let mut extra_locals: Vec<(u32, ValType)> = Vec::new();
        for (idx, &ty) in ir_fn.locals.iter().enumerate().skip(ir_fn.params.len()) {
            if let Some(wty) = ir_to_wasm_ty(ty) {
                local_map[idx] = Some(next_wasm_local);
                extra_locals.push((1, wty));
                next_wasm_local += 1;
            }
        }

        // Reserve scratch locals for compound collection & Option/Tuple instructions.
        let scratch = ScratchLocals {
            s0: next_wasm_local,
            s1: next_wasm_local + 1,
            s2: next_wasm_local + 2,
            s64: next_wasm_local + 3,
        };
        extra_locals.push((3, ValType::I32));
        extra_locals.push((1, ValType::I64));
        next_wasm_local += 4;

        // Allocate dedicated block-local `i32` pool locals for `Vec[POD]` `data_ptr` and `row_ptr` caching
        // (0 extra locals for functions without `VecFieldGet` / `VecSetFields`).
        let (data_slots, row_slots) = count_max_vec_cache_slots(ir_fn);
        let data_pool: Vec<u32> = (0..data_slots)
            .map(|i| next_wasm_local + i as u32)
            .collect();
        if data_slots > 0 {
            extra_locals.push((data_slots as u32, ValType::I32));
            next_wasm_local += data_slots as u32;
        }
        let row_pool: Vec<u32> = (0..row_slots).map(|i| next_wasm_local + i as u32).collect();
        if row_slots > 0 {
            extra_locals.push((row_slots as u32, ValType::I32));
            next_wasm_local += row_slots as u32;
        }
        let mut vec_cache = VecPtrCache::new(data_pool, row_pool);

        let multi_block = ir_fn.blocks.len() > 1;
        // Hoist shadow-stack slots for non-loop-carried `heap: false` InlineArrays into the prologue
        // so loops reuse a single fixed slot (matching LLVM entry `alloca`) instead of overflowing the
        // 64 KB shadow stack.
        let mut hoisted_arr_defs: Vec<(LocalId, u32, u32)> = Vec::new();
        let mut stack_arr_slots: HashMap<LocalId, u32> = HashMap::new();
        {
            let loop_carried: std::collections::HashSet<LocalId> = if multi_block {
                let mut copy_adj: HashMap<LocalId, Vec<LocalId>> = HashMap::new();
                let mut headers: Vec<usize> = Vec::new();
                for (bi, bb) in ir_fn.blocks.iter().enumerate() {
                    for inst in &bb.insts {
                        if let IrInst::Copy { dst, src } = *inst {
                            copy_adj.entry(dst).or_default().push(src);
                            copy_adj.entry(src).or_default().push(dst);
                        }
                    }
                    for s in block_succs(&bb.term) {
                        if s.0 as usize <= bi {
                            headers.push(s.0 as usize);
                        }
                    }
                }
                if headers.is_empty() {
                    std::collections::HashSet::new()
                } else {
                    let n = ir_fn.blocks.len();
                    let mut uses: Vec<std::collections::HashSet<LocalId>> =
                        vec![std::collections::HashSet::new(); n];
                    let mut defs: Vec<std::collections::HashSet<LocalId>> =
                        vec![std::collections::HashSet::new(); n];
                    for (bi, bb) in ir_fn.blocks.iter().enumerate() {
                        for inst in &bb.insts {
                            for u in inst_uses_for_hoist(inst) {
                                if !defs[bi].contains(&u) {
                                    uses[bi].insert(u);
                                }
                            }
                            if let Some(d) = inst_def_for_hoist(inst) {
                                defs[bi].insert(d);
                            }
                        }
                        for u in term_uses_for_hoist(&bb.term) {
                            if !defs[bi].contains(&u) {
                                uses[bi].insert(u);
                            }
                        }
                    }
                    let mut live_in: Vec<std::collections::HashSet<LocalId>> = uses.clone();
                    let mut changed = true;
                    while changed {
                        changed = false;
                        for bi in (0..n).rev() {
                            let mut live_out = std::collections::HashSet::new();
                            for s in block_succs(&ir_fn.blocks[bi].term) {
                                let si = s.0 as usize;
                                if si < n {
                                    for &l in &live_in[si] {
                                        live_out.insert(l);
                                    }
                                }
                            }
                            for l in live_out {
                                if !defs[bi].contains(&l) && live_in[bi].insert(l) {
                                    changed = true;
                                }
                            }
                        }
                    }
                    let mut carried = std::collections::HashSet::new();
                    let mut stack: Vec<LocalId> = Vec::new();
                    for h in headers {
                        for &l in &live_in[h] {
                            if carried.insert(l) {
                                stack.push(l);
                            }
                        }
                    }
                    while let Some(l) = stack.pop() {
                        if let Some(nbrs) = copy_adj.get(&l) {
                            for &nb in nbrs {
                                if carried.insert(nb) {
                                    stack.push(nb);
                                }
                            }
                        }
                    }
                    carried
                }
            } else {
                std::collections::HashSet::new()
            };
            let mut def_counts: HashMap<LocalId, usize> = HashMap::new();
            let mut stack_sizes: HashMap<LocalId, u32> = HashMap::new();
            let mut slice_view_dsts: std::collections::HashSet<LocalId> =
                std::collections::HashSet::new();
            for bb in &ir_fn.blocks {
                for inst in &bb.insts {
                    if let Some(d) = inst_def_for_hoist(inst) {
                        *def_counts.entry(d).or_insert(0) += 1;
                    }
                    match *inst {
                        IrInst::InlineArrayNew {
                            dst,
                            layout_id,
                            heap: false,
                            ..
                        }
                        | IrInst::InlineArraySet {
                            dst,
                            layout_id,
                            heap: false,
                            ..
                        } => {
                            let layout = &self.ir.inline_arrays[layout_id.0 as usize];
                            let total = 8 + layout.total_size.max(8);
                            let entry = stack_sizes.entry(dst).or_insert(0);
                            if total > *entry {
                                *entry = total;
                            }
                        }
                        IrInst::SliceViewAlloc { dst } => {
                            // `lower.rs` emits `SliceViewAlloc` only for non-escaping `windows`/`chunks` views.
                            // Its `dst` is single-def and overwritten before every use, so hoisting into a
                            // unique prologue slot per `LocalId` prevents outer-loop stack overflow and aliasing.
                            slice_view_dsts.insert(dst);
                            let entry = stack_sizes.entry(dst).or_insert(0);
                            if 16 > *entry {
                                *entry = 16;
                            }
                        }
                        IrInst::FfiOutPtr { dst, elem_ty } => {
                            let total = elem_ty.storage_size().max(8);
                            let entry = stack_sizes.entry(dst).or_insert(0);
                            if total > *entry {
                                *entry = total;
                            }
                        }
                        _ => {}
                    }
                }
            }
            let mut keys: Vec<LocalId> = stack_sizes.keys().copied().collect();
            keys.sort_by_key(|l| l.0);
            for l in keys {
                let can_hoist = def_counts.get(&l).copied().unwrap_or(0) == 1
                    && (slice_view_dsts.contains(&l) || !loop_carried.contains(&l));
                if can_hoist {
                    let total = stack_sizes[&l];
                    let slot_wl = next_wasm_local;
                    extra_locals.push((1, ValType::I32));
                    next_wasm_local += 1;
                    stack_arr_slots.insert(l, slot_wl);
                    hoisted_arr_defs.push((l, total, slot_wl));
                }
            }
        }
        // Save/restore shadow stack pointer only when this function can actually call `RT_STACK_ALLOC`.
        let restore_sp_local = if can_reclaim_shadow_stack(ir_fn.ret_type)
            && fn_uses_shadow_stack(ir_fn, !hoisted_arr_defs.is_empty())
        {
            let idx = next_wasm_local;
            extra_locals.push((1, ValType::I32));
            next_wasm_local += 1;
            Some(idx)
        } else {
            None
        };
        let def_counts = compute_local_def_counts(ir_fn);

        let structured_plan = if multi_block {
            crate::cfg::plan_structured_cfg(ir_fn)
        } else {
            None
        };
        let bb_local = if multi_block && structured_plan.is_none() {
            let idx = next_wasm_local;
            extra_locals.push((1, ValType::I32));
            Some(idx)
        } else {
            None
        };

        let mut f = Function::new(extra_locals);

        if let Some(sp_l) = restore_sp_local {
            f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
            f.instruction(&Instruction::LocalSet(sp_l));
        }
        for &(_l, total, slot_wl) in &hoisted_arr_defs {
            f.instruction(&Instruction::I32Const(total as i32));
            f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
            f.instruction(&Instruction::LocalSet(slot_wl));
        }

        if !multi_block {
            if let Some(bb) = ir_fn.blocks.first() {
                vec_cache.reset();
                let mut tag_cache: HashMap<(LocalId, EnumId), u32> = HashMap::new();
                for (idx, inst) in bb.insts.iter().enumerate() {
                    self.emit_inst(
                        &mut f,
                        ir_fn,
                        inst,
                        bb.inst_loc(idx),
                        &local_map,
                        &scratch,
                        &stack_arr_slots,
                        &mut vec_cache,
                        &mut tag_cache,
                        &def_counts,
                    );
                }
                match &bb.term {
                    Terminator::Return { value } => {
                        if let Some(sp_l) = restore_sp_local {
                            f.instruction(&Instruction::LocalGet(sp_l));
                            f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
                        }
                        if let Some(v) = value
                            && let Some(wl) = local_map[v.0 as usize]
                        {
                            f.instruction(&Instruction::LocalGet(wl));
                        }
                        f.instruction(&Instruction::Return);
                    }
                    Terminator::ReturnMulti { values } => {
                        if let Some(sp_l) = restore_sp_local {
                            f.instruction(&Instruction::LocalGet(sp_l));
                            f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
                        }
                        for v in values {
                            if let Some(wl) = local_map[v.0 as usize] {
                                f.instruction(&Instruction::LocalGet(wl));
                            }
                        }
                        f.instruction(&Instruction::Return);
                    }
                    Terminator::Trap { reason, loc } => {
                        self.emit_trap_call(
                            &mut f,
                            reason.as_deref().unwrap_or("unreachable"),
                            *loc,
                        );
                    }
                    _ => {
                        f.instruction(&Instruction::Unreachable);
                    }
                }
            }
            f.instruction(&Instruction::End);
            return f;
        }

        if let Some(plan) = structured_plan {
            let m = plan.order.len();
            let mut preds: Vec<Vec<usize>> = vec![Vec::new(); ir_fn.blocks.len()];
            for (bi, bb) in ir_fn.blocks.iter().enumerate() {
                for s in block_succs(&bb.term) {
                    if let Some(&ti) = plan.id_to_bb.get(&s.0) {
                        preds[ti].push(bi);
                    }
                }
            }
            let mut block_tag_caches: Vec<Option<HashMap<(LocalId, EnumId), u32>>> =
                vec![None; ir_fn.blocks.len()];
            let mut ctrl_stack: Vec<crate::cfg::FrameEvent> = Vec::new();
            for i in 0..m {
                for &ev in &plan.close_at[i] {
                    let popped = ctrl_stack.pop();
                    debug_assert_eq!(popped, Some(ev));
                    f.instruction(&Instruction::End);
                }
                for &ev in &plan.open_at[i] {
                    match ev.kind {
                        crate::cfg::FrameKind::ExitBlock => {
                            f.instruction(&Instruction::Block(BlockType::Empty))
                        }
                        crate::cfg::FrameKind::LoopHeader => {
                            f.instruction(&Instruction::Loop(BlockType::Empty))
                        }
                    };
                    ctrl_stack.push(ev);
                }

                let bb_idx = plan.order[i];
                let bb = &ir_fn.blocks[bb_idx];
                let next_bb = plan.order.get(i + 1).copied();

                // Inherit `EnumTag` cache strictly along single-predecessor, non-loop-header edges whose
                // predecessor was already emitted (dominates this block in structured Wasm emission).
                let mut tag_cache: HashMap<(LocalId, EnumId), u32> =
                    if bb_idx != 0 && preds[bb_idx].len() == 1 && !plan.loops.contains_key(&bb_idx)
                    {
                        let p = preds[bb_idx][0];
                        if plan.bb_to_pos.get(&p).copied().is_some_and(|pos| pos < i) {
                            block_tag_caches[p].clone().unwrap_or_default()
                        } else {
                            HashMap::new()
                        }
                    } else {
                        HashMap::new()
                    };

                vec_cache.reset();
                for (idx, inst) in bb.insts.iter().enumerate() {
                    self.emit_inst(
                        &mut f,
                        ir_fn,
                        inst,
                        bb.inst_loc(idx),
                        &local_map,
                        &scratch,
                        &stack_arr_slots,
                        &mut vec_cache,
                        &mut tag_cache,
                        &def_counts,
                    );
                }
                block_tag_caches[bb_idx] = Some(tag_cache);

                match &bb.term {
                    Terminator::Jump { target } => {
                        let t = plan.id_to_bb[&target.0];
                        let is_back = plan
                            .loops
                            .get(&t)
                            .is_some_and(|&(ls, le)| ls <= i && i < le);
                        if is_back || Some(t) != next_bb {
                            let depth = crate::cfg::resolve_br_depth(
                                &ctrl_stack,
                                bb_idx,
                                t,
                                &plan.loops,
                                &plan.bb_to_pos,
                            );
                            f.instruction(&Instruction::Br(depth));
                        }
                    }
                    Terminator::Branch {
                        cond,
                        then_bb,
                        else_bb,
                    } => {
                        let tb = plan.id_to_bb[&then_bb.0];
                        let eb = plan.id_to_bb[&else_bb.0];
                        let cond_wl = local_map[cond.0 as usize].expect("branch cond is non-unit");
                        let tb_back = plan
                            .loops
                            .get(&tb)
                            .is_some_and(|&(ls, le)| ls <= i && i < le);
                        let eb_back = plan
                            .loops
                            .get(&eb)
                            .is_some_and(|&(ls, le)| ls <= i && i < le);
                        if tb == eb {
                            if tb_back || Some(tb) != next_bb {
                                let d = crate::cfg::resolve_br_depth(
                                    &ctrl_stack,
                                    bb_idx,
                                    tb,
                                    &plan.loops,
                                    &plan.bb_to_pos,
                                );
                                f.instruction(&Instruction::Br(d));
                            }
                        } else if !tb_back && Some(tb) == next_bb {
                            let ed = crate::cfg::resolve_br_depth(
                                &ctrl_stack,
                                bb_idx,
                                eb,
                                &plan.loops,
                                &plan.bb_to_pos,
                            );
                            f.instruction(&Instruction::LocalGet(cond_wl));
                            f.instruction(&Instruction::I32Eqz);
                            f.instruction(&Instruction::BrIf(ed));
                        } else if !eb_back && Some(eb) == next_bb {
                            let td = crate::cfg::resolve_br_depth(
                                &ctrl_stack,
                                bb_idx,
                                tb,
                                &plan.loops,
                                &plan.bb_to_pos,
                            );
                            f.instruction(&Instruction::LocalGet(cond_wl));
                            f.instruction(&Instruction::BrIf(td));
                        } else {
                            let td = crate::cfg::resolve_br_depth(
                                &ctrl_stack,
                                bb_idx,
                                tb,
                                &plan.loops,
                                &plan.bb_to_pos,
                            );
                            let ed = crate::cfg::resolve_br_depth(
                                &ctrl_stack,
                                bb_idx,
                                eb,
                                &plan.loops,
                                &plan.bb_to_pos,
                            );
                            f.instruction(&Instruction::LocalGet(cond_wl));
                            f.instruction(&Instruction::BrIf(td));
                            f.instruction(&Instruction::Br(ed));
                        }
                    }
                    Terminator::Switch {
                        scrutinee,
                        scrutinee_ty,
                        cases,
                        default,
                    } => {
                        let scrut_wl =
                            local_map[scrutinee.0 as usize].expect("switch scrutinee is non-unit");
                        for &(val, target) in cases {
                            let tb = plan.id_to_bb[&target.0];
                            let td = crate::cfg::resolve_br_depth(
                                &ctrl_stack,
                                bb_idx,
                                tb,
                                &plan.loops,
                                &plan.bb_to_pos,
                            );
                            f.instruction(&Instruction::LocalGet(scrut_wl));
                            match scrutinee_ty {
                                IrType::I32
                                | IrType::U8
                                | IrType::U16
                                | IrType::U32
                                | IrType::Bool
                                | IrType::EnumScalar(_) => {
                                    f.instruction(&Instruction::I32Const(val as i32));
                                    f.instruction(&Instruction::I32Eq);
                                }
                                _ => {
                                    f.instruction(&Instruction::I64Const(val));
                                    f.instruction(&Instruction::I64Eq);
                                }
                            }
                            f.instruction(&Instruction::BrIf(td));
                        }
                        let db = plan.id_to_bb[&default.0];
                        let db_back = plan
                            .loops
                            .get(&db)
                            .is_some_and(|&(ls, le)| ls <= i && i < le);
                        if db_back || Some(db) != next_bb {
                            let dd = crate::cfg::resolve_br_depth(
                                &ctrl_stack,
                                bb_idx,
                                db,
                                &plan.loops,
                                &plan.bb_to_pos,
                            );
                            f.instruction(&Instruction::Br(dd));
                        }
                    }
                    Terminator::Return { value } => {
                        if let Some(sp_l) = restore_sp_local {
                            f.instruction(&Instruction::LocalGet(sp_l));
                            f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
                        }
                        if let Some(v) = value
                            && let Some(wl) = local_map[v.0 as usize]
                        {
                            f.instruction(&Instruction::LocalGet(wl));
                        }
                        f.instruction(&Instruction::Return);
                    }
                    Terminator::ReturnMulti { values } => {
                        if let Some(sp_l) = restore_sp_local {
                            f.instruction(&Instruction::LocalGet(sp_l));
                            f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
                        }
                        for v in values {
                            if let Some(wl) = local_map[v.0 as usize] {
                                f.instruction(&Instruction::LocalGet(wl));
                            }
                        }
                        f.instruction(&Instruction::Return);
                    }
                    Terminator::Trap { reason, loc } => {
                        self.emit_trap_call(
                            &mut f,
                            reason.as_deref().unwrap_or("unreachable"),
                            *loc,
                        );
                    }
                    Terminator::Unreachable => {
                        f.instruction(&Instruction::Unreachable);
                    }
                }
            }
            for &ev in &plan.close_at[m] {
                let popped = ctrl_stack.pop();
                debug_assert_eq!(popped, Some(ev));
                f.instruction(&Instruction::End);
            }
            debug_assert!(ctrl_stack.is_empty());
            f.instruction(&Instruction::Unreachable);
            f.instruction(&Instruction::End);
            return f;
        }

        self.emit_user_fn_flat_fallback(
            f,
            ir_fn,
            &local_map,
            &scratch,
            restore_sp_local,
            bb_local.expect("flat fallback function has $bb local"),
            &stack_arr_slots,
            &mut vec_cache,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_user_fn_flat_fallback(
        &self,
        mut f: Function,
        ir_fn: &IrFunction,
        local_map: &[Option<u32>],
        scratch: &ScratchLocals,
        restore_sp_local: Option<u32>,
        bb_var: u32,
        stack_arr_slots: &HashMap<LocalId, u32>,
        vec_cache: &mut VecPtrCache,
    ) -> Function {
        let n = ir_fn.blocks.len();

        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(bb_var));

        f.instruction(&Instruction::Loop(BlockType::Empty));
        for _ in 0..n {
            f.instruction(&Instruction::Block(BlockType::Empty));
        }

        f.instruction(&Instruction::LocalGet(bb_var));
        let targets: Vec<u32> = (0..n as u32).collect();
        f.instruction(&Instruction::BrTable(
            Cow::Borrowed(&targets),
            (n - 1) as u32,
        ));

        for (k, bb) in ir_fn.blocks.iter().enumerate() {
            f.instruction(&Instruction::End);

            vec_cache.reset();
            let mut tag_cache: HashMap<(LocalId, EnumId), u32> = HashMap::new();
            let empty_defs: HashMap<LocalId, usize> = HashMap::new();
            for (idx, inst) in bb.insts.iter().enumerate() {
                self.emit_inst(
                    &mut f,
                    ir_fn,
                    inst,
                    bb.inst_loc(idx),
                    local_map,
                    scratch,
                    stack_arr_slots,
                    vec_cache,
                    &mut tag_cache,
                    &empty_defs,
                );
            }

            let depth_to_loop = (n - 1 - k) as u32;
            match &bb.term {
                Terminator::Jump { target } => {
                    f.instruction(&Instruction::I32Const(target.0 as i32));
                    f.instruction(&Instruction::LocalSet(bb_var));
                    f.instruction(&Instruction::Br(depth_to_loop));
                }
                Terminator::Branch {
                    cond,
                    then_bb,
                    else_bb,
                } => {
                    let cond_wl = local_map[cond.0 as usize].expect("branch cond is non-unit");
                    f.instruction(&Instruction::LocalGet(cond_wl));
                    f.instruction(&Instruction::If(BlockType::Empty));
                    f.instruction(&Instruction::I32Const(then_bb.0 as i32));
                    f.instruction(&Instruction::LocalSet(bb_var));
                    f.instruction(&Instruction::Else);
                    f.instruction(&Instruction::I32Const(else_bb.0 as i32));
                    f.instruction(&Instruction::LocalSet(bb_var));
                    f.instruction(&Instruction::End);
                    f.instruction(&Instruction::Br(depth_to_loop));
                }
                Terminator::Switch {
                    scrutinee,
                    scrutinee_ty,
                    cases,
                    default,
                } => {
                    let scrut_wl =
                        local_map[scrutinee.0 as usize].expect("switch scrutinee is non-unit");
                    f.instruction(&Instruction::I32Const(default.0 as i32));
                    f.instruction(&Instruction::LocalSet(bb_var));
                    for &(val, target) in cases {
                        f.instruction(&Instruction::LocalGet(scrut_wl));
                        match scrutinee_ty {
                            IrType::I32
                            | IrType::U8
                            | IrType::U16
                            | IrType::U32
                            | IrType::Bool
                            | IrType::EnumScalar(_) => {
                                f.instruction(&Instruction::I32Const(val as i32));
                                f.instruction(&Instruction::I32Eq);
                            }
                            _ => {
                                f.instruction(&Instruction::I64Const(val));
                                f.instruction(&Instruction::I64Eq);
                            }
                        }
                        f.instruction(&Instruction::If(BlockType::Empty));
                        f.instruction(&Instruction::I32Const(target.0 as i32));
                        f.instruction(&Instruction::LocalSet(bb_var));
                        f.instruction(&Instruction::End);
                    }
                    f.instruction(&Instruction::Br(depth_to_loop));
                }
                Terminator::Return { value } => {
                    if let Some(sp_l) = restore_sp_local {
                        f.instruction(&Instruction::LocalGet(sp_l));
                        f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
                    }
                    if let Some(v) = value
                        && let Some(wl) = local_map[v.0 as usize]
                    {
                        f.instruction(&Instruction::LocalGet(wl));
                    }
                    f.instruction(&Instruction::Return);
                }
                Terminator::ReturnMulti { values } => {
                    if let Some(sp_l) = restore_sp_local {
                        f.instruction(&Instruction::LocalGet(sp_l));
                        f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
                    }
                    for v in values {
                        if let Some(wl) = local_map[v.0 as usize] {
                            f.instruction(&Instruction::LocalGet(wl));
                        }
                    }
                    f.instruction(&Instruction::Return);
                }
                Terminator::Trap { reason, loc } => {
                    self.emit_trap_call(&mut f, reason.as_deref().unwrap_or("unreachable"), *loc);
                }
                Terminator::Unreachable => {
                    f.instruction(&Instruction::Unreachable);
                }
            }
        }

        f.instruction(&Instruction::End);
        f.instruction(&Instruction::Unreachable);
        f.instruction(&Instruction::End);
        f
    }

    fn emit_option_none(&self, f: &mut Function, opt_enum_id: EnumId, dst: u32) {
        let layout = &self.ir.enums[opt_enum_id.0 as usize];
        if layout.is_unit_only {
            f.instruction(&Instruction::I32Const(0));
            f.instruction(&Instruction::LocalSet(dst));
            return;
        }
        if let Some(&off) = self.enum_sentinel_offsets.get(&(opt_enum_id, 0)) {
            f.instruction(&Instruction::I32Const(off as i32));
            f.instruction(&Instruction::LocalSet(dst));
            return;
        }
        let total_size = layout.variants[0].total_size;
        f.instruction(&Instruction::I32Const(total_size as i32));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalTee(dst));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(dst));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32Store(ma(4, 2)));
    }

    fn emit_rc_inc_i32_local(&self, f: &mut Function, p: u32) {
        // Only increment when ptr != 0 && rc > 0 (rc == -1 denotes static immortal data).
        f.instruction(&Instruction::LocalGet(p));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32Ne);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(p));
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32GtS);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(p));
        f.instruction(&Instruction::LocalGet(p));
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
    }

    fn emit_option_some_from_i64(
        &self,
        f: &mut Function,
        opt_enum_id: EnumId,
        inner_ty: IrType,
        val_i64: u32,
        dst: u32,
    ) {
        let layout = &self.ir.enums[opt_enum_id.0 as usize];
        if layout.is_unit_only {
            f.instruction(&Instruction::I32Const(1));
            f.instruction(&Instruction::LocalSet(dst));
            return;
        }
        let variant = &layout.variants[1];
        f.instruction(&Instruction::I32Const(variant.total_size as i32));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalTee(dst));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(dst));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Store(ma(4, 2)));
        if inner_ty != IrType::Unit {
            let off = variant.payloads[0].offset;
            f.instruction(&Instruction::LocalGet(dst));
            f.instruction(&Instruction::LocalGet(val_i64));
            emit_unpack_from_i64(f, inner_ty);
            emit_store(f, inner_ty, off);
        }
    }

    fn emit_option_some_from_i32_local(
        &self,
        f: &mut Function,
        opt_enum_id: EnumId,
        val_i32: u32,
        dst: u32,
    ) {
        let layout = &self.ir.enums[opt_enum_id.0 as usize];
        if layout.is_unit_only {
            f.instruction(&Instruction::I32Const(1));
            f.instruction(&Instruction::LocalSet(dst));
            return;
        }
        let variant = &layout.variants[1];
        f.instruction(&Instruction::I32Const(variant.total_size as i32));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalTee(dst));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(dst));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Store(ma(4, 2)));
        let off = variant.payloads[0].offset;
        f.instruction(&Instruction::LocalGet(dst));
        f.instruction(&Instruction::LocalGet(val_i32));
        f.instruction(&Instruction::I32Store(ma(off, 2)));
    }

    fn emit_tuple2_i32(&self, f: &mut Function, tuple_sid: StructId, f0: u32, f1: u32, dst: u32) {
        let layout = &self.ir.structs[tuple_sid.0 as usize];
        f.instruction(&Instruction::I32Const(layout.total_size as i32));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalTee(dst));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Store(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(dst));
        f.instruction(&Instruction::I32Const(layout.total_size as i32));
        f.instruction(&Instruction::I32Store(ma(4, 2)));

        f.instruction(&Instruction::LocalGet(dst));
        f.instruction(&Instruction::LocalGet(f0));
        f.instruction(&Instruction::I32Store(ma(layout.fields[0].offset, 2)));
        f.instruction(&Instruction::LocalGet(dst));
        f.instruction(&Instruction::LocalGet(f1));
        f.instruction(&Instruction::I32Store(ma(layout.fields[1].offset, 2)));
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn emit_inst(
        &self,
        f: &mut Function,
        ir_fn: &IrFunction,
        inst: &IrInst,
        loc: Option<SourceLocId>,
        local_map: &[Option<u32>],
        scratch: &ScratchLocals,
        stack_arr_slots: &HashMap<LocalId, u32>,
        vec_cache: &mut VecPtrCache,
        tag_cache: &mut HashMap<(LocalId, EnumId), u32>,
        def_counts: &HashMap<LocalId, usize>,
    ) {
        let get = |id: LocalId| local_map[id.0 as usize];
        match inst {
            IrInst::RcDec { ptr, .. } => {
                tag_cache.retain(|&(b, _), _| b != *ptr);
            }
            IrInst::StructSetInPlace { base, .. } => {
                tag_cache.retain(|&(b, _), _| b != *base);
            }
            _ => {}
        }
        for d in gobln_ir::effects::inst_defs(inst) {
            tag_cache.retain(|&(b, _), _| b != d);
        }
        // Update block-local `Vec[POD]` pointer cache after emitting unless handled explicitly.
        let mut cache_handled = false;
        match inst {
            IrInst::ConstI32 { dst, val } => {
                if let Some(d) = get(*dst) {
                    f.instruction(&Instruction::I32Const(*val));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::ConstI64 { dst, val } => {
                if let Some(d) = get(*dst) {
                    f.instruction(&Instruction::I64Const(*val));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::ConstU8 { dst, val } => {
                if let Some(d) = get(*dst) {
                    f.instruction(&Instruction::I32Const(i32::from(*val)));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::ConstU16 { dst, val } => {
                if let Some(d) = get(*dst) {
                    f.instruction(&Instruction::I32Const(i32::from(*val)));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::ConstU32 { dst, val } => {
                if let Some(d) = get(*dst) {
                    f.instruction(&Instruction::I32Const(*val as i32));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::ConstU64 { dst, val } | IrInst::ConstUsize { dst, val } => {
                if let Some(d) = get(*dst) {
                    f.instruction(&Instruction::I64Const(*val as i64));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::ConstF32 { dst, val } => {
                if let Some(d) = get(*dst) {
                    f.instruction(&Instruction::F32Const((*val).into()));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::ConstF64 { dst, val } => {
                if let Some(d) = get(*dst) {
                    f.instruction(&Instruction::F64Const((*val).into()));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::ConstBool { dst, val } => {
                if let Some(d) = get(*dst) {
                    f.instruction(&Instruction::I32Const(i32::from(*val)));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::ConstStr { dst, str_id } => {
                if let Some(d) = get(*dst) {
                    let offset = self.string_offsets[str_id.0 as usize] as i32;
                    f.instruction(&Instruction::I32Const(offset));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::Copy { dst, src } => {
                if let (Some(d), Some(s)) = (get(*dst), get(*src)) {
                    f.instruction(&Instruction::LocalGet(s));
                    f.instruction(&Instruction::LocalSet(d));
                }
                let src_vr = vec_cache.vec_root.get(src).copied();
                let src_ir = vec_cache.idx_root.get(src).copied();
                vec_cache.invalidate_local(*dst);
                if let Some(r) = src_vr {
                    vec_cache.vec_root.insert(*dst, r);
                }
                if let Some(r) = src_ir {
                    vec_cache.idx_root.insert(*dst, r);
                }
                cache_handled = true;
            }
            IrInst::Bitcast {
                dst,
                src,
                from_ty,
                to_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let s = get(*src).expect("bitcast src");
                f.instruction(&Instruction::LocalGet(s));
                match (from_ty, to_ty) {
                    (IrType::I32 | IrType::U32, IrType::F32) => {
                        f.instruction(&Instruction::F32ReinterpretI32);
                    }
                    (IrType::F32, IrType::I32 | IrType::U32) => {
                        f.instruction(&Instruction::I32ReinterpretF32);
                    }
                    (IrType::I64 | IrType::U64, IrType::F64) => {
                        f.instruction(&Instruction::F64ReinterpretI64);
                    }
                    (IrType::F64, IrType::I64 | IrType::U64) => {
                        f.instruction(&Instruction::I64ReinterpretF64);
                    }
                    (IrType::I32 | IrType::U32, IrType::I32 | IrType::U32)
                    | (IrType::I64 | IrType::U64, IrType::I64 | IrType::U64)
                    | (IrType::F32, IrType::F32)
                    | (IrType::F64, IrType::F64) => {}
                    _ => {
                        f.instruction(&Instruction::Unreachable);
                    }
                }
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::Widen {
                dst,
                src,
                from_ty,
                to_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let s = get(*src).expect("widen src");
                f.instruction(&Instruction::LocalGet(s));
                match (from_ty, to_ty) {
                    // Signed integer widening (sext)
                    (IrType::I32, IrType::I64) => {
                        f.instruction(&Instruction::I64ExtendI32S);
                    }
                    // Sub-32-bit unsigned zero-extension (defensive mask for u8/u16)
                    (IrType::U8, IrType::U16 | IrType::U32 | IrType::I32) => {
                        f.instruction(&Instruction::I32Const(0xFF));
                        f.instruction(&Instruction::I32And);
                    }
                    (IrType::U16, IrType::U32 | IrType::I32) => {
                        f.instruction(&Instruction::I32Const(0xFFFF));
                        f.instruction(&Instruction::I32And);
                    }
                    (IrType::U8, IrType::U64 | IrType::I64 | IrType::Usize) => {
                        f.instruction(&Instruction::I32Const(0xFF));
                        f.instruction(&Instruction::I32And);
                        f.instruction(&Instruction::I64ExtendI32U);
                    }
                    (IrType::U16, IrType::U64 | IrType::I64 | IrType::Usize) => {
                        f.instruction(&Instruction::I32Const(0xFFFF));
                        f.instruction(&Instruction::I32And);
                        f.instruction(&Instruction::I64ExtendI32U);
                    }
                    (IrType::U32, IrType::U64 | IrType::I64 | IrType::Usize) => {
                        f.instruction(&Instruction::I64ExtendI32U);
                    }
                    // `usize` is represented as `i64` in Wasm locals -> `usize -> u64` is a no-op copy.
                    (IrType::Usize, IrType::U64) => {}
                    // Exact integer -> IEEE 754 float
                    (IrType::U8, IrType::F32) => {
                        f.instruction(&Instruction::I32Const(0xFF));
                        f.instruction(&Instruction::I32And);
                        f.instruction(&Instruction::F32ConvertI32U);
                    }
                    (IrType::U16, IrType::F32) => {
                        f.instruction(&Instruction::I32Const(0xFFFF));
                        f.instruction(&Instruction::I32And);
                        f.instruction(&Instruction::F32ConvertI32U);
                    }
                    (IrType::U8, IrType::F64) => {
                        f.instruction(&Instruction::I32Const(0xFF));
                        f.instruction(&Instruction::I32And);
                        f.instruction(&Instruction::F64ConvertI32U);
                    }
                    (IrType::U16, IrType::F64) => {
                        f.instruction(&Instruction::I32Const(0xFFFF));
                        f.instruction(&Instruction::I32And);
                        f.instruction(&Instruction::F64ConvertI32U);
                    }
                    (IrType::U32, IrType::F64) => {
                        f.instruction(&Instruction::F64ConvertI32U);
                    }
                    (IrType::I32, IrType::F64) => {
                        f.instruction(&Instruction::F64ConvertI32S);
                    }
                    // Float widening (fpext)
                    (IrType::F32, IrType::F64) => {
                        f.instruction(&Instruction::F64PromoteF32);
                    }
                    _ => {
                        f.instruction(&Instruction::Unreachable);
                    }
                }
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::NarrowCast {
                dst,
                src,
                from_ty,
                to_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let s = get(*src).expect("narrow src");
                f.instruction(&Instruction::LocalGet(s));
                match (from_ty, to_ty) {
                    (IrType::I64, IrType::I32) => {
                        f.instruction(&Instruction::I32WrapI64);
                    }
                    (IrType::I64, IrType::U64) | (IrType::U64, IrType::I64) => {}
                    (IrType::F64, IrType::I64) => {
                        f.instruction(&Instruction::I64TruncF64S);
                    }
                    (IrType::F64, IrType::I32) => {
                        f.instruction(&Instruction::I32TruncF64S);
                    }
                    (IrType::F64, IrType::F32) => {
                        f.instruction(&Instruction::F32DemoteF64);
                    }
                    (IrType::F32, IrType::I32) => {
                        f.instruction(&Instruction::I32TruncF32S);
                    }
                    _ => {
                        f.instruction(&Instruction::Unreachable);
                    }
                }
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::IntCast {
                dst,
                src,
                from_ty,
                to_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let s = get(*src).expect("cast src");
                f.instruction(&Instruction::LocalGet(s));
                match (from_ty, to_ty) {
                    (
                        IrType::I64 | IrType::U64 | IrType::Usize,
                        IrType::I64 | IrType::U64 | IrType::Usize,
                    ) => {}
                    (IrType::I64 | IrType::U64 | IrType::Usize, IrType::I32 | IrType::U32) => {
                        f.instruction(&Instruction::I32WrapI64);
                    }
                    (IrType::I64 | IrType::U64 | IrType::Usize, IrType::U16) => {
                        f.instruction(&Instruction::I32WrapI64);
                        f.instruction(&Instruction::I32Const(0xFFFF));
                        f.instruction(&Instruction::I32And);
                    }
                    (IrType::I64 | IrType::U64 | IrType::Usize, IrType::U8) => {
                        f.instruction(&Instruction::I32WrapI64);
                        f.instruction(&Instruction::I32Const(0xFF));
                        f.instruction(&Instruction::I32And);
                    }
                    (
                        IrType::I32 | IrType::U8 | IrType::U16 | IrType::U32,
                        IrType::I32 | IrType::U32,
                    ) => {}
                    (IrType::I32 | IrType::U8 | IrType::U16 | IrType::U32, IrType::U16) => {
                        f.instruction(&Instruction::I32Const(0xFFFF));
                        f.instruction(&Instruction::I32And);
                    }
                    (IrType::I32 | IrType::U8 | IrType::U16 | IrType::U32, IrType::U8) => {
                        f.instruction(&Instruction::I32Const(0xFF));
                        f.instruction(&Instruction::I32And);
                    }
                    (IrType::I32, IrType::I64 | IrType::U64 | IrType::Usize) => {
                        f.instruction(&Instruction::I64ExtendI32S);
                    }
                    (
                        IrType::U8 | IrType::U16 | IrType::U32,
                        IrType::I64 | IrType::U64 | IrType::Usize,
                    ) => {
                        f.instruction(&Instruction::I64ExtendI32U);
                    }
                    (IrType::Bool, IrType::I64 | IrType::U64 | IrType::Usize) => {
                        f.instruction(&Instruction::I32Const(0));
                        f.instruction(&Instruction::I32Ne);
                        f.instruction(&Instruction::I64ExtendI32U);
                    }
                    (IrType::I32, IrType::F32) => {
                        f.instruction(&Instruction::F32ConvertI32S);
                    }
                    (IrType::I32, IrType::F64) => {
                        f.instruction(&Instruction::F64ConvertI32S);
                    }
                    (IrType::U8 | IrType::U16 | IrType::U32, IrType::F32) => {
                        f.instruction(&Instruction::F32ConvertI32U);
                    }
                    (IrType::U8 | IrType::U16 | IrType::U32, IrType::F64) => {
                        f.instruction(&Instruction::F64ConvertI32U);
                    }
                    (IrType::I64, IrType::F32) => {
                        f.instruction(&Instruction::F32ConvertI64S);
                    }
                    (IrType::I64, IrType::F64) => {
                        f.instruction(&Instruction::F64ConvertI64S);
                    }
                    (IrType::U64 | IrType::Usize, IrType::F32) => {
                        f.instruction(&Instruction::F32ConvertI64U);
                    }
                    (IrType::U64 | IrType::Usize, IrType::F64) => {
                        f.instruction(&Instruction::F64ConvertI64U);
                    }
                    (IrType::F32, IrType::F64) => {
                        f.instruction(&Instruction::F64PromoteF32);
                    }
                    (IrType::F64, IrType::F32) => {
                        f.instruction(&Instruction::F32DemoteF64);
                    }
                    (IrType::F32, IrType::I32) => {
                        f.instruction(&Instruction::I32TruncSatF32S);
                    }
                    (IrType::F32, IrType::U32) => {
                        f.instruction(&Instruction::I32TruncSatF32U);
                    }
                    (IrType::F32, IrType::U16) => {
                        f.instruction(&Instruction::I32TruncSatF32U);
                        f.instruction(&Instruction::I32Const(0xFFFF));
                        f.instruction(&Instruction::I32And);
                    }
                    (IrType::F32, IrType::U8) => {
                        f.instruction(&Instruction::I32TruncSatF32U);
                        f.instruction(&Instruction::I32Const(0xFF));
                        f.instruction(&Instruction::I32And);
                    }
                    (IrType::F32, IrType::I64) => {
                        f.instruction(&Instruction::I64TruncSatF32S);
                    }
                    (IrType::F32, IrType::U64 | IrType::Usize) => {
                        f.instruction(&Instruction::I64TruncSatF32U);
                    }
                    (IrType::F64, IrType::I32) => {
                        f.instruction(&Instruction::I32TruncSatF64S);
                    }
                    (IrType::F64, IrType::U32) => {
                        f.instruction(&Instruction::I32TruncSatF64U);
                    }
                    (IrType::F64, IrType::U16) => {
                        f.instruction(&Instruction::I32TruncSatF64U);
                        f.instruction(&Instruction::I32Const(0xFFFF));
                        f.instruction(&Instruction::I32And);
                    }
                    (IrType::F64, IrType::U8) => {
                        f.instruction(&Instruction::I32TruncSatF64U);
                        f.instruction(&Instruction::I32Const(0xFF));
                        f.instruction(&Instruction::I32And);
                    }
                    (IrType::F64, IrType::I64) => {
                        f.instruction(&Instruction::I64TruncSatF64S);
                    }
                    (IrType::F64, IrType::U64 | IrType::Usize) => {
                        f.instruction(&Instruction::I64TruncSatF64U);
                    }
                    _ => {}
                }
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::SaturatingSub {
                dst,
                operand_ty,
                lhs,
                rhs,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let l = get(*lhs).expect("sat_sub lhs");
                let r = get(*rhs).expect("sat_sub rhs");
                match operand_ty {
                    IrType::U8 | IrType::U16 | IrType::U32 => {
                        f.instruction(&Instruction::LocalGet(l));
                        f.instruction(&Instruction::LocalGet(r));
                        f.instruction(&Instruction::I32LtU);
                        f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
                        f.instruction(&Instruction::I32Const(0));
                        f.instruction(&Instruction::Else);
                        f.instruction(&Instruction::LocalGet(l));
                        f.instruction(&Instruction::LocalGet(r));
                        f.instruction(&Instruction::I32Sub);
                        f.instruction(&Instruction::End);
                    }
                    IrType::U64 | IrType::Usize => {
                        f.instruction(&Instruction::LocalGet(l));
                        f.instruction(&Instruction::LocalGet(r));
                        f.instruction(&Instruction::I64LtU);
                        f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
                        f.instruction(&Instruction::I64Const(0));
                        f.instruction(&Instruction::Else);
                        f.instruction(&Instruction::LocalGet(l));
                        f.instruction(&Instruction::LocalGet(r));
                        f.instruction(&Instruction::I64Sub);
                        f.instruction(&Instruction::End);
                    }
                    IrType::I32 => {
                        f.instruction(&Instruction::LocalGet(l));
                        f.instruction(&Instruction::I64ExtendI32S);
                        f.instruction(&Instruction::LocalGet(r));
                        f.instruction(&Instruction::I64ExtendI32S);
                        f.instruction(&Instruction::I64Sub);
                        f.instruction(&Instruction::LocalTee(scratch.s64));
                        f.instruction(&Instruction::I64Const(i64::from(i32::MAX)));
                        f.instruction(&Instruction::I64GtS);
                        f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
                        f.instruction(&Instruction::I32Const(i32::MAX));
                        f.instruction(&Instruction::Else);
                        f.instruction(&Instruction::LocalGet(scratch.s64));
                        f.instruction(&Instruction::I64Const(i64::from(i32::MIN)));
                        f.instruction(&Instruction::I64LtS);
                        f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
                        f.instruction(&Instruction::I32Const(i32::MIN));
                        f.instruction(&Instruction::Else);
                        f.instruction(&Instruction::LocalGet(scratch.s64));
                        f.instruction(&Instruction::I32WrapI64);
                        f.instruction(&Instruction::End);
                        f.instruction(&Instruction::End);
                    }
                    IrType::I64 => {
                        // res = l - r; overflow iff ((l ^ r) < 0) && ((l ^ res) < 0)
                        f.instruction(&Instruction::LocalGet(l));
                        f.instruction(&Instruction::LocalGet(r));
                        f.instruction(&Instruction::I64Sub);
                        f.instruction(&Instruction::LocalSet(scratch.s64));
                        f.instruction(&Instruction::LocalGet(l));
                        f.instruction(&Instruction::LocalGet(r));
                        f.instruction(&Instruction::I64Xor);
                        f.instruction(&Instruction::I64Const(0));
                        f.instruction(&Instruction::I64LtS);
                        f.instruction(&Instruction::LocalGet(l));
                        f.instruction(&Instruction::LocalGet(scratch.s64));
                        f.instruction(&Instruction::I64Xor);
                        f.instruction(&Instruction::I64Const(0));
                        f.instruction(&Instruction::I64LtS);
                        f.instruction(&Instruction::I32And);
                        f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
                        f.instruction(&Instruction::LocalGet(l));
                        f.instruction(&Instruction::I64Const(0));
                        f.instruction(&Instruction::I64LtS);
                        f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
                        f.instruction(&Instruction::I64Const(i64::MIN));
                        f.instruction(&Instruction::Else);
                        f.instruction(&Instruction::I64Const(i64::MAX));
                        f.instruction(&Instruction::End);
                        f.instruction(&Instruction::Else);
                        f.instruction(&Instruction::LocalGet(scratch.s64));
                        f.instruction(&Instruction::End);
                    }
                    _ => {
                        f.instruction(&Instruction::Unreachable);
                    }
                }
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::BinOp {
                dst,
                op,
                operand_ty,
                lhs,
                rhs,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let l = get(*lhs).expect("lhs local");
                let r = get(*rhs).expect("rhs local");

                // Checked unsigned Add / Sub / Mul (trap on overflow or underflow).
                if operand_ty.is_unsigned_int()
                    && matches!(op, IrBinOp::Add | IrBinOp::Sub | IrBinOp::Mul)
                {
                    match (operand_ty, op) {
                        (IrType::U8, IrBinOp::Add) => {
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I32Add);
                            f.instruction(&Instruction::LocalTee(scratch.s0));
                            f.instruction(&Instruction::I32Const(255));
                            f.instruction(&Instruction::I32GtU);
                            f.instruction(&Instruction::If(BlockType::Empty));
                            self.emit_trap_call(f, "integer overflow in add", loc);
                            f.instruction(&Instruction::End);
                            f.instruction(&Instruction::LocalGet(scratch.s0));
                        }
                        (IrType::U16, IrBinOp::Add) => {
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I32Add);
                            f.instruction(&Instruction::LocalTee(scratch.s0));
                            f.instruction(&Instruction::I32Const(65535));
                            f.instruction(&Instruction::I32GtU);
                            f.instruction(&Instruction::If(BlockType::Empty));
                            self.emit_trap_call(f, "integer overflow in add", loc);
                            f.instruction(&Instruction::End);
                            f.instruction(&Instruction::LocalGet(scratch.s0));
                        }
                        (IrType::U32, IrBinOp::Add) => {
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I32Add);
                            f.instruction(&Instruction::LocalTee(scratch.s0));
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::I32LtU);
                            f.instruction(&Instruction::If(BlockType::Empty));
                            self.emit_trap_call(f, "integer overflow in add", loc);
                            f.instruction(&Instruction::End);
                            f.instruction(&Instruction::LocalGet(scratch.s0));
                        }
                        (IrType::U64 | IrType::Usize, IrBinOp::Add) => {
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I64Add);
                            f.instruction(&Instruction::LocalTee(scratch.s64));
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::I64LtU);
                            f.instruction(&Instruction::If(BlockType::Empty));
                            self.emit_trap_call(f, "integer overflow in add", loc);
                            f.instruction(&Instruction::End);
                            f.instruction(&Instruction::LocalGet(scratch.s64));
                        }
                        (IrType::U8 | IrType::U16 | IrType::U32, IrBinOp::Sub) => {
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I32LtU);
                            f.instruction(&Instruction::If(BlockType::Empty));
                            self.emit_trap_call(f, "integer underflow in sub", loc);
                            f.instruction(&Instruction::End);
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I32Sub);
                        }
                        (IrType::U64 | IrType::Usize, IrBinOp::Sub) => {
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I64LtU);
                            f.instruction(&Instruction::If(BlockType::Empty));
                            self.emit_trap_call(f, "integer underflow in sub", loc);
                            f.instruction(&Instruction::End);
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I64Sub);
                        }
                        (IrType::U8, IrBinOp::Mul) => {
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I32Mul);
                            f.instruction(&Instruction::LocalTee(scratch.s0));
                            f.instruction(&Instruction::I32Const(255));
                            f.instruction(&Instruction::I32GtU);
                            f.instruction(&Instruction::If(BlockType::Empty));
                            self.emit_trap_call(f, "integer overflow in mul", loc);
                            f.instruction(&Instruction::End);
                            f.instruction(&Instruction::LocalGet(scratch.s0));
                        }
                        (IrType::U16, IrBinOp::Mul) => {
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I32Mul);
                            f.instruction(&Instruction::LocalTee(scratch.s0));
                            f.instruction(&Instruction::I32Const(65535));
                            f.instruction(&Instruction::I32GtU);
                            f.instruction(&Instruction::If(BlockType::Empty));
                            self.emit_trap_call(f, "integer overflow in mul", loc);
                            f.instruction(&Instruction::End);
                            f.instruction(&Instruction::LocalGet(scratch.s0));
                        }
                        (IrType::U32, IrBinOp::Mul) => {
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::I64ExtendI32U);
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I64ExtendI32U);
                            f.instruction(&Instruction::I64Mul);
                            f.instruction(&Instruction::LocalTee(scratch.s64));
                            f.instruction(&Instruction::I64Const(0xFFFF_FFFF));
                            f.instruction(&Instruction::I64GtU);
                            f.instruction(&Instruction::If(BlockType::Empty));
                            self.emit_trap_call(f, "integer overflow in mul", loc);
                            f.instruction(&Instruction::End);
                            f.instruction(&Instruction::LocalGet(scratch.s64));
                            f.instruction(&Instruction::I32WrapI64);
                        }
                        (IrType::U64 | IrType::Usize, IrBinOp::Mul) => {
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I64Mul);
                            f.instruction(&Instruction::LocalSet(scratch.s64));
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I64Const(0));
                            f.instruction(&Instruction::I64Ne);
                            f.instruction(&Instruction::If(BlockType::Empty));
                            f.instruction(&Instruction::LocalGet(scratch.s64));
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I64DivU);
                            f.instruction(&Instruction::LocalGet(l));
                            f.instruction(&Instruction::I64Ne);
                            f.instruction(&Instruction::If(BlockType::Empty));
                            self.emit_trap_call(f, "integer overflow in mul", loc);
                            f.instruction(&Instruction::End);
                            f.instruction(&Instruction::End);
                            f.instruction(&Instruction::LocalGet(scratch.s64));
                        }
                        _ => unreachable!(),
                    }
                    f.instruction(&Instruction::LocalSet(d));
                    return;
                }

                // Checked integer division / remainder: trap with source location on `rhs == 0`
                // (and on signed `MIN / -1` overflow).
                if operand_ty.is_int()
                    && matches!(
                        op,
                        IrBinOp::Div | IrBinOp::Udiv | IrBinOp::Rem | IrBinOp::Urem
                    )
                {
                    let is_64 = matches!(operand_ty, IrType::I64 | IrType::U64 | IrType::Usize);
                    f.instruction(&Instruction::LocalGet(r));
                    if is_64 {
                        f.instruction(&Instruction::I64Eqz);
                    } else {
                        f.instruction(&Instruction::I32Eqz);
                    }
                    f.instruction(&Instruction::If(BlockType::Empty));
                    self.emit_trap_call(f, "division by zero", loc);
                    f.instruction(&Instruction::End);

                    if *op == IrBinOp::Div && matches!(operand_ty, IrType::I32 | IrType::I64) {
                        f.instruction(&Instruction::LocalGet(l));
                        if is_64 {
                            f.instruction(&Instruction::I64Const(i64::MIN));
                            f.instruction(&Instruction::I64Eq);
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I64Const(-1));
                            f.instruction(&Instruction::I64Eq);
                        } else {
                            f.instruction(&Instruction::I32Const(i32::MIN));
                            f.instruction(&Instruction::I32Eq);
                            f.instruction(&Instruction::LocalGet(r));
                            f.instruction(&Instruction::I32Const(-1));
                            f.instruction(&Instruction::I32Eq);
                        }
                        f.instruction(&Instruction::I32And);
                        f.instruction(&Instruction::If(BlockType::Empty));
                        self.emit_trap_call(f, "integer overflow in div", loc);
                        f.instruction(&Instruction::End);
                    }
                }

                // Sub-32-bit shifts require explicit bitwidth masking (`rhs & (W - 1)`) and result masking on `Shl`.
                if matches!(op, IrBinOp::Shl | IrBinOp::Lshr)
                    && matches!(operand_ty, IrType::U8 | IrType::U16)
                {
                    let (shift_mask, val_mask) = if *operand_ty == IrType::U8 {
                        (7, 0xFF)
                    } else {
                        (15, 0xFFFF)
                    };
                    f.instruction(&Instruction::LocalGet(l));
                    f.instruction(&Instruction::LocalGet(r));
                    f.instruction(&Instruction::I32Const(shift_mask));
                    f.instruction(&Instruction::I32And);
                    if *op == IrBinOp::Shl {
                        f.instruction(&Instruction::I32Shl);
                        f.instruction(&Instruction::I32Const(val_mask));
                        f.instruction(&Instruction::I32And);
                    } else {
                        f.instruction(&Instruction::I32ShrU);
                    }
                    f.instruction(&Instruction::LocalSet(d));
                    return;
                }

                // Float `%` remainder: `a - trunc(a / b) * b` (matches LLVM `frem` / C `fmod`).
                if matches!(operand_ty, IrType::F32 | IrType::F64) && *op == IrBinOp::Rem {
                    f.instruction(&Instruction::LocalGet(l));
                    f.instruction(&Instruction::LocalGet(l));
                    f.instruction(&Instruction::LocalGet(r));
                    if *operand_ty == IrType::F32 {
                        f.instruction(&Instruction::F32Div);
                        f.instruction(&Instruction::F32Trunc);
                        f.instruction(&Instruction::LocalGet(r));
                        f.instruction(&Instruction::F32Mul);
                        f.instruction(&Instruction::F32Sub);
                    } else {
                        f.instruction(&Instruction::F64Div);
                        f.instruction(&Instruction::F64Trunc);
                        f.instruction(&Instruction::LocalGet(r));
                        f.instruction(&Instruction::F64Mul);
                        f.instruction(&Instruction::F64Sub);
                    }
                    f.instruction(&Instruction::LocalSet(d));
                    return;
                }

                f.instruction(&Instruction::LocalGet(l));
                f.instruction(&Instruction::LocalGet(r));
                let wasm_op = match (operand_ty, op) {
                    (IrType::I64, IrBinOp::Add) => Instruction::I64Add,
                    (IrType::I64, IrBinOp::Sub) => Instruction::I64Sub,
                    (IrType::I64, IrBinOp::Mul) => Instruction::I64Mul,
                    (IrType::I64, IrBinOp::Div) => Instruction::I64DivS,
                    (IrType::U64 | IrType::Usize, IrBinOp::Udiv | IrBinOp::Div) => {
                        Instruction::I64DivU
                    }
                    (IrType::I64, IrBinOp::Rem) => Instruction::I64RemS,
                    (IrType::U64 | IrType::Usize, IrBinOp::Urem | IrBinOp::Rem) => {
                        Instruction::I64RemU
                    }
                    (IrType::I64 | IrType::U64 | IrType::Usize, IrBinOp::BitAnd) => {
                        Instruction::I64And
                    }
                    (IrType::I64 | IrType::U64 | IrType::Usize, IrBinOp::BitXor) => {
                        Instruction::I64Xor
                    }
                    (IrType::I64 | IrType::U64 | IrType::Usize, IrBinOp::BitOr) => {
                        Instruction::I64Or
                    }
                    (IrType::I64 | IrType::U64 | IrType::Usize, IrBinOp::Shl) => {
                        Instruction::I64Shl
                    }
                    (IrType::I64, IrBinOp::Shr) => Instruction::I64ShrS,
                    (IrType::I64, IrBinOp::Lshr) => Instruction::I64ShrU,
                    (IrType::U64 | IrType::Usize, IrBinOp::Lshr | IrBinOp::Shr) => {
                        Instruction::I64ShrU
                    }
                    (IrType::I64 | IrType::U64 | IrType::Usize, IrBinOp::Eq) => Instruction::I64Eq,
                    (IrType::I64 | IrType::U64 | IrType::Usize, IrBinOp::Ne) => Instruction::I64Ne,
                    (IrType::I64, IrBinOp::Lt) => Instruction::I64LtS,
                    (IrType::U64 | IrType::Usize, IrBinOp::Ult | IrBinOp::Lt) => {
                        Instruction::I64LtU
                    }
                    (IrType::I64, IrBinOp::Le) => Instruction::I64LeS,
                    (IrType::U64 | IrType::Usize, IrBinOp::Ule | IrBinOp::Le) => {
                        Instruction::I64LeU
                    }
                    (IrType::I64, IrBinOp::Gt) => Instruction::I64GtS,
                    (IrType::U64 | IrType::Usize, IrBinOp::Ugt | IrBinOp::Gt) => {
                        Instruction::I64GtU
                    }
                    (IrType::I64, IrBinOp::Ge) => Instruction::I64GeS,
                    (IrType::U64 | IrType::Usize, IrBinOp::Uge | IrBinOp::Ge) => {
                        Instruction::I64GeU
                    }

                    (IrType::I32, IrBinOp::Add) => Instruction::I32Add,
                    (IrType::I32, IrBinOp::Sub) => Instruction::I32Sub,
                    (IrType::I32, IrBinOp::Mul) => Instruction::I32Mul,
                    (IrType::I32, IrBinOp::Div) => Instruction::I32DivS,
                    (IrType::U8 | IrType::U16 | IrType::U32, IrBinOp::Udiv | IrBinOp::Div) => {
                        Instruction::I32DivU
                    }
                    (IrType::I32, IrBinOp::Rem) => Instruction::I32RemS,
                    (IrType::U8 | IrType::U16 | IrType::U32, IrBinOp::Urem | IrBinOp::Rem) => {
                        Instruction::I32RemU
                    }
                    (
                        IrType::I32 | IrType::U8 | IrType::U16 | IrType::U32 | IrType::Bool,
                        IrBinOp::BitAnd,
                    ) => Instruction::I32And,
                    (
                        IrType::I32 | IrType::U8 | IrType::U16 | IrType::U32 | IrType::Bool,
                        IrBinOp::BitXor,
                    ) => Instruction::I32Xor,
                    (
                        IrType::I32 | IrType::U8 | IrType::U16 | IrType::U32 | IrType::Bool,
                        IrBinOp::BitOr,
                    ) => Instruction::I32Or,
                    (IrType::I32 | IrType::U32, IrBinOp::Shl) => Instruction::I32Shl,
                    (IrType::I32, IrBinOp::Shr) => Instruction::I32ShrS,
                    (IrType::U32, IrBinOp::Lshr | IrBinOp::Shr) => Instruction::I32ShrU,
                    (
                        IrType::I32
                        | IrType::U8
                        | IrType::U16
                        | IrType::U32
                        | IrType::Bool
                        | IrType::EnumScalar(_)
                        | IrType::VecPtr,
                        IrBinOp::Eq,
                    ) => Instruction::I32Eq,
                    (
                        IrType::I32
                        | IrType::U8
                        | IrType::U16
                        | IrType::U32
                        | IrType::Bool
                        | IrType::EnumScalar(_)
                        | IrType::VecPtr,
                        IrBinOp::Ne,
                    ) => Instruction::I32Ne,
                    (IrType::I32, IrBinOp::Lt) => Instruction::I32LtS,
                    (IrType::U8 | IrType::U16 | IrType::U32, IrBinOp::Ult | IrBinOp::Lt) => {
                        Instruction::I32LtU
                    }
                    (IrType::I32, IrBinOp::Le) => Instruction::I32LeS,
                    (IrType::U8 | IrType::U16 | IrType::U32, IrBinOp::Ule | IrBinOp::Le) => {
                        Instruction::I32LeU
                    }
                    (IrType::I32, IrBinOp::Gt) => Instruction::I32GtS,
                    (IrType::U8 | IrType::U16 | IrType::U32, IrBinOp::Ugt | IrBinOp::Gt) => {
                        Instruction::I32GtU
                    }
                    (IrType::I32, IrBinOp::Ge) => Instruction::I32GeS,
                    (IrType::U8 | IrType::U16 | IrType::U32, IrBinOp::Uge | IrBinOp::Ge) => {
                        Instruction::I32GeU
                    }

                    (IrType::F32, IrBinOp::Add) => Instruction::F32Add,
                    (IrType::F32, IrBinOp::Sub) => Instruction::F32Sub,
                    (IrType::F32, IrBinOp::Mul) => Instruction::F32Mul,
                    (IrType::F32, IrBinOp::Div) => Instruction::F32Div,
                    (IrType::F32, IrBinOp::Eq) => Instruction::F32Eq,
                    (IrType::F32, IrBinOp::Ne) => Instruction::F32Ne,
                    (IrType::F32, IrBinOp::Lt) => Instruction::F32Lt,
                    (IrType::F32, IrBinOp::Le) => Instruction::F32Le,
                    (IrType::F32, IrBinOp::Gt) => Instruction::F32Gt,
                    (IrType::F32, IrBinOp::Ge) => Instruction::F32Ge,
                    (IrType::F32, IrBinOp::FloatMin) => Instruction::F32Min,
                    (IrType::F32, IrBinOp::FloatMax) => Instruction::F32Max,
                    (IrType::F32, IrBinOp::FaddReassoc) => Instruction::F32Add,

                    (IrType::F64, IrBinOp::Add) => Instruction::F64Add,
                    (IrType::F64, IrBinOp::Sub) => Instruction::F64Sub,
                    (IrType::F64, IrBinOp::Mul) => Instruction::F64Mul,
                    (IrType::F64, IrBinOp::Div) => Instruction::F64Div,
                    (IrType::F64, IrBinOp::Eq) => Instruction::F64Eq,
                    (IrType::F64, IrBinOp::Ne) => Instruction::F64Ne,
                    (IrType::F64, IrBinOp::Lt) => Instruction::F64Lt,
                    (IrType::F64, IrBinOp::Le) => Instruction::F64Le,
                    (IrType::F64, IrBinOp::Gt) => Instruction::F64Gt,
                    (IrType::F64, IrBinOp::Ge) => Instruction::F64Ge,
                    (IrType::F64, IrBinOp::FloatMin) => Instruction::F64Min,
                    (IrType::F64, IrBinOp::FloatMax) => Instruction::F64Max,
                    (IrType::F64, IrBinOp::FaddReassoc) => Instruction::F64Add,
                    _ => Instruction::Unreachable,
                };
                f.instruction(&wasm_op);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::UnOp {
                dst,
                op,
                operand_ty,
                operand,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let src = get(*operand).expect("unary operand local");
                match (op, operand_ty) {
                    (IrUnOp::Neg, IrType::I64) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::I64Const(i64::MIN));
                        f.instruction(&Instruction::I64Eq);
                        f.instruction(&Instruction::If(BlockType::Empty));
                        self.emit_trap_call(f, "integer overflow in neg", loc);
                        f.instruction(&Instruction::End);
                        f.instruction(&Instruction::I64Const(0));
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::I64Sub);
                    }
                    (IrUnOp::Neg, IrType::I32) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::I32Const(i32::MIN));
                        f.instruction(&Instruction::I32Eq);
                        f.instruction(&Instruction::If(BlockType::Empty));
                        self.emit_trap_call(f, "integer overflow in neg", loc);
                        f.instruction(&Instruction::End);
                        f.instruction(&Instruction::I32Const(0));
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::I32Sub);
                    }
                    (IrUnOp::Neg, IrType::F32) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::F32Neg);
                    }
                    (IrUnOp::Neg, IrType::F64) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::F64Neg);
                    }
                    (IrUnOp::Not, IrType::Bool) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::I32Eqz);
                    }
                    (IrUnOp::BitNot, IrType::I64 | IrType::U64 | IrType::Usize) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::I64Const(-1));
                        f.instruction(&Instruction::I64Xor);
                    }
                    (IrUnOp::BitNot, IrType::I32 | IrType::U32) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::I32Const(-1));
                        f.instruction(&Instruction::I32Xor);
                    }
                    (IrUnOp::BitNot, IrType::U16) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::I32Const(0xFFFF));
                        f.instruction(&Instruction::I32Xor);
                    }
                    (IrUnOp::BitNot, IrType::U8) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::I32Const(0xFF));
                        f.instruction(&Instruction::I32Xor);
                    }
                    (IrUnOp::FloatAbs, IrType::F32) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::F32Abs);
                    }
                    (IrUnOp::FloatAbs, IrType::F64) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::F64Abs);
                    }
                    (IrUnOp::FloatFloor, IrType::F32) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::F32Floor);
                    }
                    (IrUnOp::FloatFloor, IrType::F64) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::F64Floor);
                    }
                    (IrUnOp::FloatCeil, IrType::F32) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::F32Ceil);
                    }
                    (IrUnOp::FloatCeil, IrType::F64) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::F64Ceil);
                    }
                    (IrUnOp::FloatTrunc, IrType::F32) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::F32Trunc);
                    }
                    (IrUnOp::FloatTrunc, IrType::F64) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::F64Trunc);
                    }
                    (IrUnOp::FloatSqrt, IrType::F32) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::F32Sqrt);
                    }
                    (IrUnOp::FloatSqrt, IrType::F64) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::F64Sqrt);
                    }
                    (IrUnOp::FloatRound, IrType::F32) => {
                        // Exact for all IEEE 754 f32 values; preserves half-away-from-zero and signed zero.
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::F64PromoteF32);
                        f.instruction(&Instruction::Call(self.rt(RT_F64_ROUND)));
                        f.instruction(&Instruction::F32DemoteF64);
                    }
                    (IrUnOp::FloatRound, IrType::F64) => {
                        f.instruction(&Instruction::LocalGet(src));
                        f.instruction(&Instruction::Call(self.rt(RT_F64_ROUND)));
                    }
                    _ => {
                        f.instruction(&Instruction::Unreachable);
                    }
                }
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::MulModU64 { dst, a, b, modulus } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let al = get(*a).expect("mul_mod_u64 a");
                let bl = get(*b).expect("mul_mod_u64 b");
                let ml = get(*modulus).expect("mul_mod_u64 m");
                f.instruction(&Instruction::LocalGet(ml));
                f.instruction(&Instruction::I64Eqz);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "division by zero", loc);
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(al));
                f.instruction(&Instruction::LocalGet(bl));
                f.instruction(&Instruction::LocalGet(ml));
                f.instruction(&Instruction::Call(self.rt(RT_MUL_MOD_U64)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::BitUnary {
                dst,
                op,
                operand_ty,
                src,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let s = get(*src).expect("bit unary operand");
                f.instruction(&Instruction::LocalGet(s));
                let is_32 = matches!(operand_ty, IrType::U32 | IrType::I32);
                match (op, is_32) {
                    (IrBitUnaryOp::Popcount, true) => {
                        f.instruction(&Instruction::I32Popcnt);
                    }
                    (IrBitUnaryOp::Popcount, false) => {
                        f.instruction(&Instruction::I64Popcnt);
                        f.instruction(&Instruction::I32WrapI64);
                    }
                    (IrBitUnaryOp::LeadingZeros, true) => {
                        f.instruction(&Instruction::I32Clz);
                    }
                    (IrBitUnaryOp::LeadingZeros, false) => {
                        f.instruction(&Instruction::I64Clz);
                        f.instruction(&Instruction::I32WrapI64);
                    }
                    (IrBitUnaryOp::TrailingZeros, true) => {
                        f.instruction(&Instruction::I32Ctz);
                    }
                    (IrBitUnaryOp::TrailingZeros, false) => {
                        f.instruction(&Instruction::I64Ctz);
                        f.instruction(&Instruction::I32WrapI64);
                    }
                }
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::MathF64Unary { dst, op, src } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let s = get(*src).expect("math f64 unary operand");
                f.instruction(&Instruction::LocalGet(s));
                match op {
                    IrMathF64UnaryOp::Sqrt => {
                        f.instruction(&Instruction::F64Sqrt);
                    }
                    IrMathF64UnaryOp::Floor => {
                        f.instruction(&Instruction::F64Floor);
                    }
                    IrMathF64UnaryOp::Ceil => {
                        f.instruction(&Instruction::F64Ceil);
                    }
                    IrMathF64UnaryOp::Abs => {
                        f.instruction(&Instruction::F64Abs);
                    }
                    IrMathF64UnaryOp::Round => {
                        f.instruction(&Instruction::Call(self.rt(RT_F64_ROUND)));
                    }
                    IrMathF64UnaryOp::Cbrt => {
                        f.instruction(&Instruction::Call(self.rt(RT_F64_CBRT)));
                    }
                    IrMathF64UnaryOp::Ln => {
                        f.instruction(&Instruction::Call(self.rt(RT_F64_LN)));
                    }
                    IrMathF64UnaryOp::Log2 => {
                        f.instruction(&Instruction::Call(self.rt(RT_F64_LOG2)));
                    }
                    IrMathF64UnaryOp::Log10 => {
                        f.instruction(&Instruction::Call(self.rt(RT_F64_LOG10)));
                    }
                    IrMathF64UnaryOp::Exp => {
                        f.instruction(&Instruction::Call(self.rt(RT_F64_EXP)));
                    }
                    IrMathF64UnaryOp::Sin => {
                        f.instruction(&Instruction::Call(self.rt(RT_F64_SIN)));
                    }
                    IrMathF64UnaryOp::Cos => {
                        f.instruction(&Instruction::Call(self.rt(RT_F64_COS)));
                    }
                    IrMathF64UnaryOp::Tan => {
                        f.instruction(&Instruction::Call(self.rt(RT_F64_TAN)));
                    }
                }
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::MathF64Binary { dst, op, lhs, rhs } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let l = get(*lhs).expect("math f64 binary lhs");
                let r = get(*rhs).expect("math f64 binary rhs");
                f.instruction(&Instruction::LocalGet(l));
                f.instruction(&Instruction::LocalGet(r));
                match op {
                    IrMathF64BinaryOp::Hypot => {
                        f.instruction(&Instruction::Call(self.rt(RT_F64_HYPOT)));
                    }
                    IrMathF64BinaryOp::Atan2 => {
                        f.instruction(&Instruction::Call(self.rt(RT_F64_ATAN2)));
                    }
                }
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StructNew {
                dst,
                struct_id,
                fields,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let layout = &self.ir.structs[struct_id.0 as usize];
                f.instruction(&Instruction::I32Const(layout.total_size as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalSet(d));

                // Header: rc = 1 at offset 0; for Tier 2 closure envs store drop_fn table slot at +4 (0 = free-only),
                // otherwise total_size at offset 4.
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));

                let word4 = if layout.is_closure_env {
                    self.env_drop_slot.get(&struct_id).copied().unwrap_or(0) as i32
                } else {
                    layout.total_size as i32
                };
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(word4));
                f.instruction(&Instruction::I32Store(ma(4, 2)));

                for (fl, &val_local) in layout.fields.iter().zip(fields.iter()) {
                    if let Some(vl) = get(val_local) {
                        f.instruction(&Instruction::LocalGet(d));
                        f.instruction(&Instruction::LocalGet(vl));
                        emit_store(f, fl.ty, fl.offset);
                    }
                }
            }
            IrInst::StructGet {
                dst,
                base,
                struct_id,
                field_idx,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let b = get(*base).expect("struct base");
                let fl = &self.ir.structs[struct_id.0 as usize].fields[*field_idx];
                f.instruction(&Instruction::LocalGet(b));
                emit_load(f, fl.ty, fl.offset);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StructSetInPlace {
                base,
                struct_id,
                field_idx,
                value,
            } => {
                let b = get(*base).expect("struct base");
                let fl = &self.ir.structs[struct_id.0 as usize].fields[*field_idx];
                if let Some(vl) = get(*value) {
                    f.instruction(&Instruction::LocalGet(b));
                    f.instruction(&Instruction::LocalGet(vl));
                    emit_store(f, fl.ty, fl.offset);
                }
            }
            IrInst::EnumNew {
                dst,
                enum_id,
                tag,
                payloads,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let enum_layout = &self.ir.enums[enum_id.0 as usize];
                if enum_layout.is_unit_only {
                    f.instruction(&Instruction::I32Const(*tag as i32));
                    f.instruction(&Instruction::LocalSet(d));
                    return;
                }
                if let Some(&off) = self.enum_sentinel_offsets.get(&(*enum_id, *tag)) {
                    f.instruction(&Instruction::I32Const(off as i32));
                    f.instruction(&Instruction::LocalSet(d));
                    return;
                }
                let variant = &enum_layout.variants[*tag as usize];
                f.instruction(&Instruction::I32Const(variant.total_size as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalSet(d));

                // Header: rc = 1 at offset 0, tag at offset 4
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));

                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(*tag as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));

                for (pl, &val_local) in variant.payloads.iter().zip(payloads.iter()) {
                    if let Some(vl) = get(val_local) {
                        f.instruction(&Instruction::LocalGet(d));
                        f.instruction(&Instruction::LocalGet(vl));
                        emit_store(f, pl.ty, pl.offset);
                    }
                }
            }
            IrInst::EnumTag { dst, enum_id, base } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                if let Some(&cached_wl) = tag_cache.get(&(*base, *enum_id)) {
                    f.instruction(&Instruction::LocalGet(cached_wl));
                    f.instruction(&Instruction::LocalSet(d));
                    return;
                }
                let b = get(*base).expect("enum base");
                let enum_layout = &self.ir.enums[enum_id.0 as usize];
                f.instruction(&Instruction::LocalGet(b));
                if !enum_layout.is_unit_only {
                    f.instruction(&Instruction::I32Load(ma(4, 2)));
                }
                f.instruction(&Instruction::LocalSet(d));
                if def_counts.get(base).copied().unwrap_or(0) <= 1
                    && def_counts.get(dst).copied().unwrap_or(0) == 1
                {
                    tag_cache.insert((*base, *enum_id), d);
                }
            }
            IrInst::EnumPayloadGet {
                dst,
                base,
                enum_id,
                tag,
                field_idx,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let b = get(*base).expect("enum base");
                let pl =
                    &self.ir.enums[enum_id.0 as usize].variants[*tag as usize].payloads[*field_idx];
                f.instruction(&Instruction::LocalGet(b));
                emit_load(f, pl.ty, pl.offset);
                f.instruction(&Instruction::LocalSet(d));
            }

            // ===== Fixed-Size Array[T, N] (stack `rc = -1` for non-escaping, heap `rc = 1` when escaping) =====
            IrInst::InlineArrayNew {
                dst,
                layout_id,
                elems,
                heap,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let layout = &self.ir.inline_arrays[layout_id.0 as usize];
                let total = 8 + layout.total_size.max(8);
                if !*heap && let Some(&slot_wl) = stack_arr_slots.get(dst) {
                    f.instruction(&Instruction::LocalGet(slot_wl));
                } else {
                    f.instruction(&Instruction::I32Const(total as i32));
                    f.instruction(&Instruction::Call(self.rt(if *heap {
                        RT_ALLOC
                    } else {
                        RT_STACK_ALLOC
                    })));
                }
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(if *heap { 1 } else { -1 }));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(total as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                for (i, &val_local) in elems.iter().enumerate() {
                    if let Some(vl) = get(val_local) {
                        f.instruction(&Instruction::LocalGet(d));
                        f.instruction(&Instruction::LocalGet(vl));
                        emit_store(f, layout.elem_ty, 8 + (i as u32) * layout.elem_size);
                    }
                }
            }
            IrInst::InlineArrayGetConst {
                dst,
                base,
                layout_id,
                idx,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let b = get(*base).expect("inline array base");
                let layout = &self.ir.inline_arrays[layout_id.0 as usize];
                // Static bounds check already passed in gobln-typeck -> ZERO runtime check!
                f.instruction(&Instruction::LocalGet(b));
                emit_load(f, layout.elem_ty, 8 + idx * layout.elem_size);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::InlineArrayGetDyn {
                dst,
                base,
                layout_id,
                index,
                index_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let b = get(*base).expect("inline array base");
                let layout = &self.ir.inline_arrays[layout_id.0 as usize];
                emit_index_as_i32(f, get(*index).expect("idx"), *index_ty);
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::I32Const(layout.len as i32));
                f.instruction(&Instruction::I32GeU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "index out of bounds", loc);
                f.instruction(&Instruction::End);

                f.instruction(&Instruction::LocalGet(b));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Const(layout.elem_size as i32));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                emit_load(f, layout.elem_ty, 8);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::InlineArraySet {
                dst,
                base,
                layout_id,
                index,
                index_ty,
                value,
                heap,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let b = get(*base).expect("inline array base");
                let layout = &self.ir.inline_arrays[layout_id.0 as usize];
                emit_index_as_i32(f, get(*index).expect("idx"), *index_ty);
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::I32Const(layout.len as i32));
                f.instruction(&Instruction::I32GeU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "index out of bounds", loc);
                f.instruction(&Instruction::End);

                let total = 8 + layout.total_size.max(8);
                if !*heap && let Some(&slot_wl) = stack_arr_slots.get(dst) {
                    f.instruction(&Instruction::LocalGet(slot_wl));
                } else {
                    f.instruction(&Instruction::I32Const(total as i32));
                    f.instruction(&Instruction::Call(self.rt(if *heap {
                        RT_ALLOC
                    } else {
                        RT_STACK_ALLOC
                    })));
                }
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(if *heap { 1 } else { -1 }));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(total as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                if layout.total_size > 0 {
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::I32Const(8));
                    f.instruction(&Instruction::I32Add);
                    f.instruction(&Instruction::LocalGet(b));
                    f.instruction(&Instruction::I32Const(8));
                    f.instruction(&Instruction::I32Add);
                    f.instruction(&Instruction::I32Const(layout.total_size as i32));
                    f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
                }
                if gobln_ir::inline_array_elem_needs_drop(*layout_id, &self.ir.inline_arrays) {
                    self.emit_wasm_inline_array_rc_inc_elems(
                        f,
                        d,
                        *layout_id,
                        Some(scratch.s0),
                        scratch,
                    );
                }
                if let Some(vl) = get(*value) {
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Const(layout.elem_size as i32));
                    f.instruction(&Instruction::I32Mul);
                    f.instruction(&Instruction::I32Add);
                    f.instruction(&Instruction::LocalGet(vl));
                    emit_store(f, layout.elem_ty, 8);
                }
            }
            IrInst::InlineArrayDropElems { arr, layout_id } => {
                let Some(a) = get(*arr) else {
                    return;
                };
                self.emit_wasm_inline_array_drop_elems(f, a, *layout_id, scratch);
            }
            IrInst::InlineArrayFromVec {
                dst,
                vec,
                layout_id,
                opt_enum_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let v = get(*vec).expect("vec");
                let layout = &self.ir.inline_arrays[layout_id.0 as usize];
                let total = 8 + layout.total_size.max(8);
                f.instruction(&Instruction::LocalGet(v));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Const(layout.len as i32));
                f.instruction(&Instruction::I32Eq);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::I32Const(total as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Const(total as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                if let Some(pod_sid) =
                    gobln_ir::is_inline_pod_struct(&self.ir.structs, layout.elem_ty)
                {
                    let pod = gobln_ir::pod_vec_elem_layout(
                        &self.ir.structs,
                        pod_sid,
                        gobln_ir::PodTarget::Wasm32,
                    )
                    .expect("wasm pod layout");
                    for i in 0..layout.len {
                        f.instruction(&Instruction::LocalGet(v));
                        f.instruction(&Instruction::I32Load(ma(16, 2)));
                        f.instruction(&Instruction::I32Const((i as i32) * (pod.stride as i32)));
                        f.instruction(&Instruction::I32Add);
                        f.instruction(&Instruction::LocalSet(scratch.s2));
                        self.emit_wasm_pod_alloc_and_copy_to_boxed(
                            f, pod_sid, scratch.s1, scratch.s2,
                        );
                        f.instruction(&Instruction::LocalGet(scratch.s0));
                        f.instruction(&Instruction::LocalGet(scratch.s1));
                        f.instruction(&Instruction::I32Store(ma(8 + i * 4, 2)));
                    }
                    self.emit_option_some_from_i32_local(f, *opt_enum_id, scratch.s0, d);
                } else {
                    let byte_len = layout
                        .len
                        .checked_mul(layout.elem_size)
                        .expect("inline array byte_len overflow");
                    if byte_len > 0 {
                        f.instruction(&Instruction::LocalGet(scratch.s0));
                        f.instruction(&Instruction::I32Const(8));
                        f.instruction(&Instruction::I32Add);
                        f.instruction(&Instruction::LocalGet(v));
                        f.instruction(&Instruction::I32Load(ma(16, 2)));
                        f.instruction(&Instruction::I32Const(byte_len as i32));
                        f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
                    }
                    if gobln_ir::inline_array_elem_needs_drop(*layout_id, &self.ir.inline_arrays) {
                        self.emit_wasm_inline_array_rc_inc_elems(
                            f, scratch.s0, *layout_id, None, scratch,
                        );
                    }
                    self.emit_option_some_from_i32_local(f, *opt_enum_id, scratch.s0, d);
                }
                f.instruction(&Instruction::Else);
                self.emit_option_none(f, *opt_enum_id, d);
                f.instruction(&Instruction::End);
            }

            // ===== String =====
            IrInst::StringLen { dst, s } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let sp = get(*s).expect("str");
                f.instruction(&Instruction::LocalGet(sp));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StringConcat { dst, a, b } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*a).expect("str a")));
                f.instruction(&Instruction::LocalGet(get(*b).expect("str b")));
                f.instruction(&Instruction::Call(self.rt(RT_STR_CONCAT)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StringEq { dst, a, b } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*a).expect("str a")));
                f.instruction(&Instruction::LocalGet(get(*b).expect("str b")));
                f.instruction(&Instruction::Call(self.rt(RT_STR_EQ)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StringCmp { dst, a, b } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*a).expect("str a")));
                f.instruction(&Instruction::LocalGet(get(*b).expect("str b")));
                f.instruction(&Instruction::Call(self.rt(RT_STR_CMP)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StringWithCapacity { dst, cap } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                emit_local_as_i32(f, ir_fn, local_map, *cap);
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32LeS);
                f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
                f.instruction(&Instruction::I32Const(self.str_empty_off as i32));
                f.instruction(&Instruction::Else);
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(self.rt(RT_STR_WITH_CAP)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StringAppend { dst, base, suffix } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*base).expect("str base")));
                f.instruction(&Instruction::LocalGet(get(*suffix).expect("str suffix")));
                f.instruction(&Instruction::Call(self.rt(RT_STR_APPEND)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StringPushChar { dst, base, ch } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*base).expect("str base")));
                emit_local_as_i32(f, ir_fn, local_map, *ch);
                f.instruction(&Instruction::Call(self.rt(RT_STR_PUSH_CHAR)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StringFromUtf8Bytes { dst, vec } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*vec).expect("utf8 bytes vec")));
                f.instruction(&Instruction::I32Const(self.str_empty_off as i32));
                f.instruction(&Instruction::Call(self.rt(RT_STR_FROM_U8_VEC)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::U8VecFromString { dst, s } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*s).expect("bytes source str")));
                f.instruction(&Instruction::Call(self.rt(RT_U8_VEC_FROM_STR)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StringJoin { dst, vec, sep } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*vec).expect("join vec")));
                f.instruction(&Instruction::LocalGet(get(*sep).expect("join sep")));
                f.instruction(&Instruction::Call(self.rt(RT_STR_JOIN)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StringLines { dst, s } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*s).expect("lines str")));
                f.instruction(&Instruction::Call(self.rt(RT_STR_LINES)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StringByteAt { dst, s, index } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*s).expect("byte_at str")));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                emit_local_as_i32(f, ir_fn, local_map, *index);
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I32Load8U(ma(0, 0)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StringDecodeChar { dst, s, pos } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*s).expect("decode_char str")));
                emit_local_as_i32(f, ir_fn, local_map, *pos);
                f.instruction(&Instruction::Call(self.rt(RT_STR_DECODE_CHAR)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::StringParseFloat {
                dst_err,
                dst_val,
                s,
                is_f32,
            } => {
                let sl = get(*s).expect("str parse_float s");
                // Reserve 8B scratch slot on shadow stack for output f64
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s1));
                f.instruction(&Instruction::I32Const(8));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));

                f.instruction(&Instruction::LocalGet(sl));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Const(i32::from(*is_f32)));
                f.instruction(&Instruction::Call(self.rt(RT_STR_PARSE_F64)));
                if let Some(de) = get(*dst_err) {
                    f.instruction(&Instruction::LocalSet(de));
                } else {
                    f.instruction(&Instruction::Drop);
                }
                if let Some(dv) = get(*dst_val) {
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::F64Load(ma(0, 3)));
                    if *is_f32 {
                        f.instruction(&Instruction::F32DemoteF64);
                    }
                    f.instruction(&Instruction::LocalSet(dv));
                }
                // Restore shadow stack pointer
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            IrInst::ShowPrim {
                dst,
                val,
                val_ty,
                is_char,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                if *is_char {
                    f.instruction(&Instruction::I32Const(16));
                    f.instruction(&Instruction::Call(self.rt(RT_STR_WITH_CAP)));
                    f.instruction(&Instruction::LocalGet(get(*val).expect("char")));
                    f.instruction(&Instruction::Call(self.rt(RT_STR_PUSH_CHAR)));
                    f.instruction(&Instruction::LocalSet(d));
                    return;
                }
                match val_ty {
                    IrType::I64 => {
                        f.instruction(&Instruction::LocalGet(get(*val).expect("i64")));
                        f.instruction(&Instruction::I32Const(0));
                        f.instruction(&Instruction::Call(self.rt(RT_STR_FROM_I64)));
                    }
                    IrType::U64 | IrType::Usize => {
                        f.instruction(&Instruction::LocalGet(get(*val).expect("u64")));
                        f.instruction(&Instruction::I32Const(1));
                        f.instruction(&Instruction::Call(self.rt(RT_STR_FROM_I64)));
                    }
                    IrType::U8 | IrType::U16 | IrType::U32 => {
                        f.instruction(&Instruction::LocalGet(get(*val).expect("u32")));
                        f.instruction(&Instruction::I64ExtendI32U);
                        f.instruction(&Instruction::I32Const(1));
                        f.instruction(&Instruction::Call(self.rt(RT_STR_FROM_I64)));
                    }
                    IrType::I32 => {
                        f.instruction(&Instruction::LocalGet(get(*val).expect("i32")));
                        f.instruction(&Instruction::I64ExtendI32S);
                        f.instruction(&Instruction::I32Const(0));
                        f.instruction(&Instruction::Call(self.rt(RT_STR_FROM_I64)));
                    }
                    IrType::F64 => {
                        f.instruction(&Instruction::LocalGet(get(*val).expect("f64")));
                        f.instruction(&Instruction::Call(self.rt(RT_STR_FROM_F64)));
                    }
                    IrType::F32 => {
                        f.instruction(&Instruction::LocalGet(get(*val).expect("f32")));
                        f.instruction(&Instruction::F64PromoteF32);
                        f.instruction(&Instruction::Call(self.rt(RT_STR_FROM_F64)));
                    }
                    IrType::Bool => {
                        f.instruction(&Instruction::LocalGet(get(*val).expect("bool")));
                        f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
                        f.instruction(&Instruction::I32Const(self.str_true_off as i32));
                        f.instruction(&Instruction::Else);
                        f.instruction(&Instruction::I32Const(self.str_false_off as i32));
                        f.instruction(&Instruction::End);
                    }
                    IrType::Unit => {
                        f.instruction(&Instruction::I32Const(self.str_unit_off as i32));
                    }
                    _ => {
                        // Char (encoded as I32 in IR, handled above) or fallback
                        f.instruction(&Instruction::I32Const(self.str_unit_off as i32));
                    }
                }
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::FloatFormatFixed {
                dst,
                val,
                val_ty,
                digits,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*val).expect("float")));
                if *val_ty == IrType::F32 {
                    f.instruction(&Instruction::F64PromoteF32);
                }
                f.instruction(&Instruction::LocalGet(get(*digits).expect("digits")));
                f.instruction(&Instruction::Call(self.rt(RT_STR_FORMAT_FIXED_F64)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::HashPrim { dst, val, val_ty } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let is_str = matches!(val_ty, IrType::StringPtr);
                emit_pack_to_i64(f, get(*val), *val_ty, false);
                f.instruction(&Instruction::I32Const(i32::from(is_str)));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::Call(self.rt(RT_HASH_KEY)));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::HashCombine { dst, h1, h2 } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                // Match native `gob_hash_combine`: h1.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ h2.wrapping_add(0x517c_c1b7_2722_0a95)
                f.instruction(&Instruction::LocalGet(get(*h1).expect("h1")));
                f.instruction(&Instruction::I64Const(0x9e37_79b9_7f4a_7c15_u64 as i64));
                f.instruction(&Instruction::I64Mul);
                f.instruction(&Instruction::LocalGet(get(*h2).expect("h2")));
                f.instruction(&Instruction::I64Const(0x517c_c1b7_2722_0a95_u64 as i64));
                f.instruction(&Instruction::I64Add);
                f.instruction(&Instruction::I64Xor);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::FromStrPrim {
                dst,
                s,
                target_ty,
                opt_enum_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let sl = get(*s).expect("from_str s");
                if *target_ty == IrType::Bool {
                    f.instruction(&Instruction::LocalGet(sl));
                    f.instruction(&Instruction::I32Const(self.str_true_off as i32));
                    f.instruction(&Instruction::Call(self.rt(RT_STR_EQ)));
                    f.instruction(&Instruction::If(BlockType::Empty));
                    f.instruction(&Instruction::I64Const(1));
                    f.instruction(&Instruction::LocalSet(scratch.s64));
                    self.emit_option_some_from_i64(f, *opt_enum_id, IrType::Bool, scratch.s64, d);
                    f.instruction(&Instruction::Else);
                    f.instruction(&Instruction::LocalGet(sl));
                    f.instruction(&Instruction::I32Const(self.str_false_off as i32));
                    f.instruction(&Instruction::Call(self.rt(RT_STR_EQ)));
                    f.instruction(&Instruction::If(BlockType::Empty));
                    f.instruction(&Instruction::I64Const(0));
                    f.instruction(&Instruction::LocalSet(scratch.s64));
                    self.emit_option_some_from_i64(f, *opt_enum_id, IrType::Bool, scratch.s64, d);
                    f.instruction(&Instruction::Else);
                    self.emit_option_none(f, *opt_enum_id, d);
                    f.instruction(&Instruction::End);
                    f.instruction(&Instruction::End);
                } else {
                    let unsigned = i32::from(target_ty.is_unsigned_int());
                    // Scratch 8B slot on shadow stack
                    f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                    f.instruction(&Instruction::I32Const(8));
                    f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                    f.instruction(&Instruction::LocalSet(scratch.s0));

                    f.instruction(&Instruction::LocalGet(sl));
                    f.instruction(&Instruction::I32Const(unsigned));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::Call(self.rt(RT_STR_TRY_PARSE_I64)));
                    f.instruction(&Instruction::If(BlockType::Empty));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I64Load(ma(0, 3)));
                    f.instruction(&Instruction::LocalSet(scratch.s64));
                    if *target_ty == IrType::I32 {
                        f.instruction(&Instruction::LocalGet(scratch.s64));
                        f.instruction(&Instruction::I64Const(i64::from(i32::MIN)));
                        f.instruction(&Instruction::I64GeS);
                        f.instruction(&Instruction::LocalGet(scratch.s64));
                        f.instruction(&Instruction::I64Const(i64::from(i32::MAX)));
                        f.instruction(&Instruction::I64LeS);
                        f.instruction(&Instruction::I32And);
                        f.instruction(&Instruction::If(BlockType::Empty));
                        self.emit_option_some_from_i64(
                            f,
                            *opt_enum_id,
                            IrType::I32,
                            scratch.s64,
                            d,
                        );
                        f.instruction(&Instruction::Else);
                        self.emit_option_none(f, *opt_enum_id, d);
                        f.instruction(&Instruction::End);
                    } else if matches!(target_ty, IrType::U8 | IrType::U16 | IrType::U32) {
                        let max_u: i64 = match target_ty {
                            IrType::U8 => i64::from(u8::MAX),
                            IrType::U16 => i64::from(u16::MAX),
                            IrType::U32 => i64::from(u32::MAX),
                            _ => unreachable!(),
                        };
                        f.instruction(&Instruction::LocalGet(scratch.s64));
                        f.instruction(&Instruction::I64Const(max_u));
                        f.instruction(&Instruction::I64LeU);
                        f.instruction(&Instruction::If(BlockType::Empty));
                        self.emit_option_some_from_i64(f, *opt_enum_id, *target_ty, scratch.s64, d);
                        f.instruction(&Instruction::Else);
                        self.emit_option_none(f, *opt_enum_id, d);
                        f.instruction(&Instruction::End);
                    } else {
                        self.emit_option_some_from_i64(f, *opt_enum_id, *target_ty, scratch.s64, d);
                    }
                    f.instruction(&Instruction::Else);
                    self.emit_option_none(f, *opt_enum_id, d);
                    f.instruction(&Instruction::End);

                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
                }
            }
            IrInst::Assert { cond, msg } => {
                f.instruction(&Instruction::LocalGet(get(*cond).expect("assert cond")));
                f.instruction(&Instruction::I32Eqz);
                f.instruction(&Instruction::If(BlockType::Empty));
                if let Some(m) = msg {
                    let ml = get(*m).expect("assert msg");
                    // msg_ptr = if load_i32(m + 0) < 0 { m + 8 } else { load_i32(m + 12) }
                    f.instruction(&Instruction::LocalGet(ml));
                    f.instruction(&Instruction::I32Load(ma(0, 2)));
                    f.instruction(&Instruction::I32Const(0));
                    f.instruction(&Instruction::I32LtS);
                    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
                    f.instruction(&Instruction::LocalGet(ml));
                    f.instruction(&Instruction::I32Const(8));
                    f.instruction(&Instruction::I32Add);
                    f.instruction(&Instruction::Else);
                    f.instruction(&Instruction::LocalGet(ml));
                    f.instruction(&Instruction::I32Load(ma(12, 2)));
                    f.instruction(&Instruction::End);
                    // msg_len = load_i32(m + 4)
                    f.instruction(&Instruction::LocalGet(ml));
                    f.instruction(&Instruction::I32Load(ma(4, 2)));
                    f.instruction(&Instruction::Call(self.trap_fn_idx.expect("__gobln_trap")));
                    f.instruction(&Instruction::Unreachable);
                } else {
                    self.emit_trap_call(f, "assertion failed", loc);
                }
                f.instruction(&Instruction::End);
            }
            IrInst::DictNew { dst, dict_id } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let off = self.dict_offsets[dict_id.0 as usize] as i32;
                f.instruction(&Instruction::I32Const(off));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::DictCall {
                dst,
                dict,
                method_idx,
                args,
                arg_tys,
                ret_ty,
            } => {
                let dl = get(*dict).expect("dict ptr");
                for (&arg, &aty) in args.iter().zip(arg_tys.iter()) {
                    emit_pack_to_i64(f, get(arg), aty, false);
                }
                if args.is_empty() {
                    f.instruction(&Instruction::I64Const(0));
                }
                // Load funcref table slot from static dictionary `[dict + method_idx * 4]`
                f.instruction(&Instruction::LocalGet(dl));
                f.instruction(&Instruction::I32Load(ma((*method_idx as u32) * 4, 2)));
                let type_index = if args.len() <= 1 {
                    TYPE_THUNK_1
                } else {
                    TYPE_THUNK_2
                };
                f.instruction(&Instruction::CallIndirect {
                    type_index,
                    table_index: 0,
                });
                if let Some(d_id) = dst
                    && let Some(d) = get(*d_id)
                {
                    emit_unpack_from_i64(f, *ret_ty);
                    f.instruction(&Instruction::LocalSet(d));
                } else {
                    f.instruction(&Instruction::Drop);
                }
            }

            // ===== FBIP Vec[T] / Arena[T] / NonEmpty[T] =====
            IrInst::VecNew { dst, elem_ty } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let esize = self.wasm_vec_elem_size(*elem_ty);
                f.instruction(&Instruction::I32Const(esize as i32));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::Call(self.rt(RT_VEC_NEW)));
                f.instruction(&Instruction::LocalSet(d));
                self.emit_set_vec_elem_tag(f, d, *elem_ty);
            }
            IrInst::VecWithCapacity { dst, elem_ty, cap } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let esize = self.wasm_vec_elem_size(*elem_ty);
                let cap_l = get(*cap).expect("vec capacity");
                f.instruction(&Instruction::LocalGet(cap_l));
                f.instruction(&Instruction::I64Const(0x7FFF_FFFF));
                f.instruction(&Instruction::I64GtU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "capacity overflow", loc);
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::I32Const(esize as i32));
                f.instruction(&Instruction::LocalGet(cap_l));
                f.instruction(&Instruction::I32WrapI64);
                f.instruction(&Instruction::Call(self.rt(RT_VEC_NEW)));
                f.instruction(&Instruction::LocalSet(d));
                self.emit_set_vec_elem_tag(f, d, *elem_ty);
            }
            IrInst::VecRepeatByte { dst, val, count } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let val_l = get(*val).expect("vec repeat byte val");
                let count_l = get(*count).expect("vec repeat byte count");
                f.instruction(&Instruction::LocalGet(count_l));
                f.instruction(&Instruction::I64Const(0x7FFF_FFFF));
                f.instruction(&Instruction::I64GtU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "capacity overflow", loc);
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::LocalGet(count_l));
                f.instruction(&Instruction::I32WrapI64);
                f.instruction(&Instruction::Call(self.rt(RT_VEC_NEW)));
                f.instruction(&Instruction::LocalSet(d));
                f.instruction(&Instruction::LocalGet(count_l));
                f.instruction(&Instruction::I64Const(0));
                f.instruction(&Instruction::I64GtS);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Load(ma(16, 2)));
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::LocalGet(val_l));
                f.instruction(&Instruction::LocalGet(count_l));
                f.instruction(&Instruction::I32WrapI64);
                f.instruction(&Instruction::MemoryFill(0));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(count_l));
                f.instruction(&Instruction::I32WrapI64);
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::End);
            }
            IrInst::VecFromElems {
                dst,
                elem_ty,
                elems,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let esize = self.wasm_vec_elem_size(*elem_ty);
                f.instruction(&Instruction::I32Const(esize as i32));
                f.instruction(&Instruction::I32Const(elems.len() as i32));
                f.instruction(&Instruction::Call(self.rt(RT_VEC_NEW)));
                f.instruction(&Instruction::LocalSet(d));
                self.emit_set_vec_elem_tag(f, d, *elem_ty);
                if !elems.is_empty() {
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::I32Const(elems.len() as i32));
                    f.instruction(&Instruction::I32Store(ma(4, 2)));
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::I32Load(ma(16, 2)));
                    f.instruction(&Instruction::LocalSet(scratch.s0));
                    if let Some(pod_sid) =
                        gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty)
                    {
                        for (i, &el) in elems.iter().enumerate() {
                            if let Some(vl) = get(el) {
                                f.instruction(&Instruction::LocalGet(scratch.s0));
                                f.instruction(&Instruction::I32Const(((i as u32) * esize) as i32));
                                f.instruction(&Instruction::I32Add);
                                f.instruction(&Instruction::LocalSet(scratch.s1));
                                self.emit_wasm_pod_copy_to_inline(f, pod_sid, scratch.s1, vl);
                                f.instruction(&Instruction::LocalGet(vl));
                                f.instruction(&Instruction::I32Const(0));
                                f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
                            }
                        }
                    } else {
                        for (i, &el) in elems.iter().enumerate() {
                            if let Some(vl) = get(el) {
                                f.instruction(&Instruction::LocalGet(scratch.s0));
                                f.instruction(&Instruction::LocalGet(vl));
                                emit_store(f, *elem_ty, (i as u32) * esize);
                            }
                        }
                    }
                }
            }
            IrInst::VecFromInlineArray {
                dst,
                arr,
                layout_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let a = get(*arr).expect("arr");
                let layout = &self.ir.inline_arrays[layout_id.0 as usize];
                if let Some(pod_sid) =
                    gobln_ir::is_inline_pod_struct(&self.ir.structs, layout.elem_ty)
                {
                    let pod = gobln_ir::pod_vec_elem_layout(
                        &self.ir.structs,
                        pod_sid,
                        gobln_ir::PodTarget::Wasm32,
                    )
                    .expect("wasm pod layout");
                    let esize = pod.stride as u32;
                    f.instruction(&Instruction::I32Const(esize as i32));
                    f.instruction(&Instruction::I32Const(layout.len as i32));
                    f.instruction(&Instruction::Call(self.rt(RT_VEC_NEW)));
                    f.instruction(&Instruction::LocalSet(d));
                    if layout.len > 0 {
                        f.instruction(&Instruction::LocalGet(d));
                        f.instruction(&Instruction::I32Const(layout.len as i32));
                        f.instruction(&Instruction::I32Store(ma(4, 2)));
                        f.instruction(&Instruction::LocalGet(d));
                        f.instruction(&Instruction::I32Load(ma(16, 2)));
                        f.instruction(&Instruction::LocalSet(scratch.s0));
                        for i in 0..layout.len {
                            f.instruction(&Instruction::LocalGet(a));
                            f.instruction(&Instruction::I32Load(ma(8 + i * 4, 2)));
                            f.instruction(&Instruction::LocalSet(scratch.s2));
                            f.instruction(&Instruction::LocalGet(scratch.s0));
                            f.instruction(&Instruction::I32Const((i * esize) as i32));
                            f.instruction(&Instruction::I32Add);
                            f.instruction(&Instruction::LocalSet(scratch.s1));
                            self.emit_wasm_pod_copy_to_inline(f, pod_sid, scratch.s1, scratch.s2);
                        }
                    }
                } else {
                    let esize = wasm_container_elem_size(layout.elem_ty);
                    f.instruction(&Instruction::I32Const(esize as i32));
                    f.instruction(&Instruction::I32Const(layout.len as i32));
                    f.instruction(&Instruction::Call(self.rt(RT_VEC_NEW)));
                    f.instruction(&Instruction::LocalSet(d));
                    self.emit_set_vec_elem_tag(f, d, layout.elem_ty);
                    if layout.len > 0 {
                        f.instruction(&Instruction::LocalGet(d));
                        f.instruction(&Instruction::I32Const(layout.len as i32));
                        f.instruction(&Instruction::I32Store(ma(4, 2)));
                        let byte_len = layout.len * esize;
                        if byte_len > 0 {
                            f.instruction(&Instruction::LocalGet(d));
                            f.instruction(&Instruction::I32Load(ma(16, 2)));
                            f.instruction(&Instruction::LocalGet(a));
                            f.instruction(&Instruction::I32Const(8));
                            f.instruction(&Instruction::I32Add);
                            f.instruction(&Instruction::I32Const(byte_len as i32));
                            f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
                        }
                        if is_rc_or_inline_array(layout.elem_ty) {
                            self.emit_rc_inc_vec_elems(f, d, layout.elem_ty, scratch);
                        }
                    }
                }
            }
            IrInst::VecLen { dst, vec } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*vec).expect("vec")));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::VecGetRaw {
                dst,
                vec,
                index,
                index_ty,
                elem_ty,
            } => {
                let v = get(*vec).expect("vec");
                let esize = self.wasm_vec_elem_size(*elem_ty);
                emit_index_as_i32(f, get(*index).expect("idx"), *index_ty);
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::LocalGet(v));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32GeU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "index out of bounds", loc);
                f.instruction(&Instruction::End);
                if let Some(d) = get(*dst) {
                    if let Some(pod_sid) =
                        gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty)
                    {
                        f.instruction(&Instruction::LocalGet(v));
                        f.instruction(&Instruction::I32Load(ma(16, 2)));
                        f.instruction(&Instruction::LocalGet(scratch.s0));
                        f.instruction(&Instruction::I32Const(esize as i32));
                        f.instruction(&Instruction::I32Mul);
                        f.instruction(&Instruction::I32Add);
                        f.instruction(&Instruction::LocalSet(scratch.s1));
                        self.emit_wasm_pod_alloc_and_copy_to_boxed(f, pod_sid, d, scratch.s1);
                    } else if let Some(sw) = static_scalar_vec_width(*elem_ty) {
                        f.instruction(&Instruction::LocalGet(v));
                        f.instruction(&Instruction::I32Load(ma(16, 2)));
                        f.instruction(&Instruction::LocalGet(scratch.s0));
                        let sh = sw.shift();
                        if sh > 0 {
                            f.instruction(&Instruction::I32Const(sh as i32));
                            f.instruction(&Instruction::I32Shl);
                        }
                        f.instruction(&Instruction::I32Add);
                        emit_load(f, *elem_ty, 0);
                        f.instruction(&Instruction::LocalSet(d));
                    } else {
                        f.instruction(&Instruction::LocalGet(v));
                        f.instruction(&Instruction::I32Load(ma(16, 2)));
                        f.instruction(&Instruction::LocalGet(scratch.s0));
                        f.instruction(&Instruction::I32Const(esize as i32));
                        f.instruction(&Instruction::I32Mul);
                        f.instruction(&Instruction::I32Add);
                        emit_load(f, *elem_ty, 0);
                        f.instruction(&Instruction::LocalSet(d));
                    }
                }
            }
            IrInst::VecFieldGet {
                dst,
                vec,
                index,
                index_ty,
                struct_id,
                field_idx,
                check_bounds,
            } => {
                cache_handled = true;
                let v = get(*vec).expect("vec");
                let pod = gobln_ir::pod_vec_elem_layout(
                    &self.ir.structs,
                    *struct_id,
                    gobln_ir::PodTarget::Wasm32,
                )
                .expect("wasm pod layout");
                let f_ty = self.ir.structs[struct_id.0 as usize].fields[*field_idx].ty;
                let vroot = vec_cache.get_or_alloc_vec_root(*vec);
                let iroot = vec_cache.get_or_alloc_idx_root(*index);
                let dst_wl = get(*dst);
                let have_row = dst_wl.is_some()
                    && vec_cache
                        .row_cache
                        .contains_key(&(vroot, iroot, *struct_id));
                if *check_bounds || (dst_wl.is_some() && !have_row) {
                    emit_index_as_i32(f, get(*index).expect("idx"), *index_ty);
                    f.instruction(&Instruction::LocalSet(scratch.s0));
                }
                if *check_bounds {
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::I32Load(ma(4, 2)));
                    f.instruction(&Instruction::I32GeU);
                    f.instruction(&Instruction::If(BlockType::Empty));
                    self.emit_trap_call(f, "index out of bounds", loc);
                    f.instruction(&Instruction::End);
                }
                if let Some(d) = dst_wl {
                    let row_wl = vec_cache.get_or_compute_row_ptr(
                        f,
                        vroot,
                        iroot,
                        *struct_id,
                        v,
                        scratch.s0,
                        pod.stride as u32,
                        scratch.s2,
                    );
                    f.instruction(&Instruction::LocalGet(row_wl));
                    emit_wasm_pod_load_field(f, f_ty, pod.field_offsets[*field_idx] as u32);
                    f.instruction(&Instruction::LocalSet(d));
                }
                vec_cache.invalidate_local(*dst);
            }
            IrInst::VecGetOpt {
                dst,
                vec,
                index,
                index_ty,
                elem_ty,
                opt_enum_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let v = get(*vec).expect("vec");
                let esize = self.wasm_vec_elem_size(*elem_ty);
                emit_index_as_i32(f, get(*index).expect("idx"), *index_ty);
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::LocalGet(v));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32LtU);
                f.instruction(&Instruction::If(BlockType::Empty));
                if let Some(pod_sid) = gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty) {
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::I32Load(ma(16, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Const(esize as i32));
                    f.instruction(&Instruction::I32Mul);
                    f.instruction(&Instruction::I32Add);
                    f.instruction(&Instruction::LocalSet(scratch.s2));
                    self.emit_wasm_pod_alloc_and_copy_to_boxed(f, pod_sid, scratch.s1, scratch.s2);
                    self.emit_option_some_from_i32_local(f, *opt_enum_id, scratch.s1, d);
                } else {
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::I32Load(ma(16, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Const(esize as i32));
                    f.instruction(&Instruction::I32Mul);
                    f.instruction(&Instruction::I32Add);
                    emit_load_packed_i64(f, *elem_ty);
                    f.instruction(&Instruction::LocalSet(scratch.s64));
                    if *elem_ty == IrType::FnPtr {
                        f.instruction(&Instruction::LocalGet(scratch.s64));
                        f.instruction(&Instruction::I64Const(32));
                        f.instruction(&Instruction::I64ShrU);
                        f.instruction(&Instruction::I32WrapI64);
                        f.instruction(&Instruction::LocalSet(scratch.s1));
                        self.emit_rc_inc_i32_local(f, scratch.s1);
                    } else if is_rc_or_inline_array(*elem_ty) {
                        f.instruction(&Instruction::LocalGet(scratch.s64));
                        f.instruction(&Instruction::I32WrapI64);
                        f.instruction(&Instruction::LocalSet(scratch.s1));
                        self.emit_rc_inc_i32_local(f, scratch.s1);
                    }
                    self.emit_option_some_from_i64(f, *opt_enum_id, *elem_ty, scratch.s64, d);
                }
                f.instruction(&Instruction::Else);
                self.emit_option_none(f, *opt_enum_id, d);
                f.instruction(&Instruction::End);
            }
            IrInst::VecPush {
                dst,
                vec,
                val,
                elem_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let v = get(*vec).expect("vec");
                if let Some(pod_sid) = gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty) {
                    let vl = get(*val).expect("pod val");
                    let sl = &self.ir.structs[pod_sid.0 as usize];
                    if wasm_pod_matches_boxed(sl) {
                        f.instruction(&Instruction::LocalGet(v));
                        f.instruction(&Instruction::LocalGet(vl));
                        f.instruction(&Instruction::I32Const(8));
                        f.instruction(&Instruction::I32Add);
                        f.instruction(&Instruction::Call(self.rt(RT_VEC_PUSH_BYTES)));
                        f.instruction(&Instruction::LocalSet(d));
                    } else {
                        let pod = gobln_ir::pod_vec_elem_layout(
                            &self.ir.structs,
                            pod_sid,
                            gobln_ir::PodTarget::Wasm32,
                        )
                        .expect("wasm pod layout");
                        f.instruction(&Instruction::LocalGet(v));
                        f.instruction(&Instruction::I32Const(1));
                        f.instruction(&Instruction::Call(self.rt(RT_VEC_ENSURE_UNIQUE)));
                        f.instruction(&Instruction::LocalTee(d));
                        f.instruction(&Instruction::I32Load(ma(4, 2)));
                        f.instruction(&Instruction::LocalTee(scratch.s0)); // old_len
                        f.instruction(&Instruction::I32Const(pod.stride as i32));
                        f.instruction(&Instruction::I32Mul);
                        f.instruction(&Instruction::LocalGet(d));
                        f.instruction(&Instruction::I32Load(ma(16, 2)));
                        f.instruction(&Instruction::I32Add);
                        f.instruction(&Instruction::LocalSet(scratch.s1));
                        self.emit_wasm_pod_copy_to_inline(f, pod_sid, scratch.s1, vl);
                        f.instruction(&Instruction::LocalGet(d));
                        f.instruction(&Instruction::LocalGet(scratch.s0));
                        f.instruction(&Instruction::I32Const(1));
                        f.instruction(&Instruction::I32Add);
                        f.instruction(&Instruction::I32Store(ma(4, 2)));
                    }
                    f.instruction(&Instruction::LocalGet(vl));
                    f.instruction(&Instruction::I32Const(0));
                    f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
                } else {
                    f.instruction(&Instruction::LocalGet(v));
                    emit_pack_to_i64(f, get(*val), *elem_ty, false);
                    f.instruction(&Instruction::Call(self.rt(RT_VEC_PUSH64)));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::VecSet {
                dst,
                vec,
                index,
                index_ty,
                val,
                elem_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let v = get(*vec).expect("vec");
                emit_index_as_i32(f, get(*index).expect("idx"), *index_ty);
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::LocalGet(v));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32GeU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "index out of bounds", loc);
                f.instruction(&Instruction::End);
                if let Some(pod_sid) = gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty) {
                    let vl = get(*val).expect("pod val");
                    let sl = &self.ir.structs[pod_sid.0 as usize];
                    if wasm_pod_matches_boxed(sl) {
                        f.instruction(&Instruction::LocalGet(v));
                        f.instruction(&Instruction::LocalGet(scratch.s0));
                        f.instruction(&Instruction::LocalGet(vl));
                        f.instruction(&Instruction::I32Const(8));
                        f.instruction(&Instruction::I32Add);
                        f.instruction(&Instruction::Call(self.rt(RT_VEC_SET_BYTES)));
                        f.instruction(&Instruction::LocalSet(d));
                    } else {
                        let pod = gobln_ir::pod_vec_elem_layout(
                            &self.ir.structs,
                            pod_sid,
                            gobln_ir::PodTarget::Wasm32,
                        )
                        .expect("wasm pod layout");
                        f.instruction(&Instruction::LocalGet(v));
                        f.instruction(&Instruction::I32Const(0));
                        f.instruction(&Instruction::Call(self.rt(RT_VEC_ENSURE_UNIQUE)));
                        f.instruction(&Instruction::LocalTee(d));
                        f.instruction(&Instruction::I32Load(ma(16, 2)));
                        f.instruction(&Instruction::LocalGet(scratch.s0));
                        f.instruction(&Instruction::I32Const(pod.stride as i32));
                        f.instruction(&Instruction::I32Mul);
                        f.instruction(&Instruction::I32Add);
                        f.instruction(&Instruction::LocalSet(scratch.s1));
                        self.emit_wasm_pod_copy_to_inline(f, pod_sid, scratch.s1, vl);
                    }
                    f.instruction(&Instruction::LocalGet(vl));
                    f.instruction(&Instruction::I32Const(0));
                    f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
                } else if let Some(sw) = static_scalar_vec_width(*elem_ty) {
                    // Single bounds check already ran above; inline `rc == 1` fast store
                    // and fall back to `$__rt_vec_set64` when shared (`rc > 1`) or immortal (`rc <= 0`).
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::I32Load(ma(0, 2)));
                    f.instruction(&Instruction::I32Const(1));
                    f.instruction(&Instruction::I32Eq);
                    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::I32Load(ma(16, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    let sh = sw.shift();
                    if sh > 0 {
                        f.instruction(&Instruction::I32Const(sh as i32));
                        f.instruction(&Instruction::I32Shl);
                    }
                    f.instruction(&Instruction::I32Add);
                    f.instruction(&Instruction::LocalGet(get(*val).expect("scalar vec set val")));
                    emit_store(f, *elem_ty, 0);
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::Else);
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    emit_pack_to_i64(f, get(*val), *elem_ty, false);
                    f.instruction(&Instruction::Call(self.rt(RT_VEC_SET64)));
                    f.instruction(&Instruction::End);
                    f.instruction(&Instruction::LocalSet(d));
                } else {
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    emit_pack_to_i64(f, get(*val), *elem_ty, false);
                    f.instruction(&Instruction::Call(self.rt(RT_VEC_SET64)));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::VecDataPtr { dst, vec, .. } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*vec).expect("vec")));
                f.instruction(&Instruction::I32Load(ma(16, 2)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::VecGetUnchecked {
                dst,
                data_ptr,
                index,
                index_ty,
                elem_ty,
                ..
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let sw = static_scalar_vec_width(*elem_ty)
                    .expect("VecGetUnchecked requires static scalar elem_ty");
                f.instruction(&Instruction::LocalGet(get(*data_ptr).expect("data_ptr")));
                emit_index_as_i32(f, get(*index).expect("idx"), *index_ty);
                let sh = sw.shift();
                if sh > 0 {
                    f.instruction(&Instruction::I32Const(sh as i32));
                    f.instruction(&Instruction::I32Shl);
                }
                f.instruction(&Instruction::I32Add);
                emit_load(f, *elem_ty, 0);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::VecSetUnchecked {
                dst,
                vec,
                data_ptr,
                index,
                index_ty,
                val,
                elem_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let sw = static_scalar_vec_width(*elem_ty)
                    .expect("VecSetUnchecked requires static scalar elem_ty");
                f.instruction(&Instruction::LocalGet(get(*data_ptr).expect("data_ptr")));
                emit_index_as_i32(f, get(*index).expect("idx"), *index_ty);
                let sh = sw.shift();
                if sh > 0 {
                    f.instruction(&Instruction::I32Const(sh as i32));
                    f.instruction(&Instruction::I32Shl);
                }
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::LocalGet(get(*val).expect("scalar val")));
                emit_store(f, *elem_ty, 0);
                f.instruction(&Instruction::LocalGet(get(*vec).expect("vec")));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::VecSetFields {
                dst,
                vec,
                index,
                index_ty,
                struct_id,
                fields,
                check_bounds,
                assume_unique,
            } => {
                cache_handled = true;
                let Some(d) = get(*dst) else {
                    return;
                };
                let v = get(*vec).expect("vec");
                let pod = gobln_ir::pod_vec_elem_layout(
                    &self.ir.structs,
                    *struct_id,
                    gobln_ir::PodTarget::Wasm32,
                )
                .expect("wasm pod layout");
                let sl = &self.ir.structs[struct_id.0 as usize];
                let has_writes = fields.iter().any(|fl| fl.is_some());
                let old_vroot = vec_cache.get_or_alloc_vec_root(*vec);
                let old_iroot = vec_cache.get_or_alloc_idx_root(*index);
                let have_row = has_writes
                    && *assume_unique
                    && vec_cache
                        .row_cache
                        .contains_key(&(old_vroot, old_iroot, *struct_id));
                if *check_bounds || (has_writes && !have_row) {
                    emit_index_as_i32(f, get(*index).expect("idx"), *index_ty);
                    f.instruction(&Instruction::LocalSet(scratch.s0));
                }
                if *check_bounds {
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::I32Load(ma(4, 2)));
                    f.instruction(&Instruction::I32GeU);
                    f.instruction(&Instruction::If(BlockType::Empty));
                    self.emit_trap_call(f, "index out of bounds", loc);
                    f.instruction(&Instruction::End);
                }
                if !has_writes {
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::LocalSet(d));
                    vec_cache.invalidate_local(*dst);
                    vec_cache.vec_root.insert(*dst, old_vroot);
                    return;
                }
                if *assume_unique {
                    let row_wl = vec_cache.get_or_compute_row_ptr(
                        f,
                        old_vroot,
                        old_iroot,
                        *struct_id,
                        v,
                        scratch.s0,
                        pod.stride as u32,
                        scratch.s2,
                    );
                    for (fi, fl_opt) in fields.iter().enumerate() {
                        if let Some(fl_id) = *fl_opt
                            && let Some(fv) = get(fl_id)
                        {
                            f.instruction(&Instruction::LocalGet(row_wl));
                            f.instruction(&Instruction::LocalGet(fv));
                            emit_wasm_pod_store_field(
                                f,
                                sl.fields[fi].ty,
                                pod.field_offsets[fi] as u32,
                            );
                        }
                    }
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::LocalSet(d));
                    // Invalidate `dst` first, then propagate `old_vroot` (safe even if `dst == vec` or `dst == index`).
                    vec_cache.invalidate_local(*dst);
                    vec_cache.vec_root.insert(*dst, old_vroot);
                } else {
                    // Fast path when rc == 1; cold CoW ensure_unique when rc > 1 (zero temp heap alloc).
                    // Do NOT reuse any pre-CoW cached `data_ptr`/`row_ptr`; clear cache after computing from `scratch.s1`.
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::I32Load(ma(0, 2)));
                    f.instruction(&Instruction::I32Const(1));
                    f.instruction(&Instruction::I32Eq);
                    f.instruction(&Instruction::If(BlockType::Empty));
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                    f.instruction(&Instruction::Else);
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::I32Const(0));
                    f.instruction(&Instruction::Call(self.rt(RT_VEC_ENSURE_UNIQUE)));
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                    f.instruction(&Instruction::End);
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::I32Load(ma(16, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Const(pod.stride as i32));
                    f.instruction(&Instruction::I32Mul);
                    f.instruction(&Instruction::I32Add);
                    f.instruction(&Instruction::LocalSet(scratch.s2));
                    for (fi, fl_opt) in fields.iter().enumerate() {
                        if let Some(fl_id) = *fl_opt
                            && let Some(fv) = get(fl_id)
                        {
                            f.instruction(&Instruction::LocalGet(scratch.s2));
                            f.instruction(&Instruction::LocalGet(fv));
                            emit_wasm_pod_store_field(
                                f,
                                sl.fields[fi].ty,
                                pod.field_offsets[fi] as u32,
                            );
                        }
                    }
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::LocalSet(d));
                    vec_cache.reset();
                }
            }
            IrInst::VecReverse { dst, vec, .. } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*vec).expect("vec")));
                f.instruction(&Instruction::Call(self.rt(RT_VEC_REVERSE)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::VecEnsureUnique {
                dst,
                vec,
                extra_cap,
                ..
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*vec).expect("vec")));
                emit_local_as_i32(f, ir_fn, local_map, *extra_cap);
                f.instruction(&Instruction::Call(self.rt(RT_VEC_ENSURE_UNIQUE)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::VecSwap { dst, vec, i, j, .. } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let v = get(*vec).expect("vec");
                emit_local_as_i32(f, ir_fn, local_map, *i);
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::LocalGet(v));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32GeU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "index out of bounds", loc);
                f.instruction(&Instruction::End);
                emit_local_as_i32(f, ir_fn, local_map, *j);
                f.instruction(&Instruction::LocalTee(scratch.s1));
                f.instruction(&Instruction::LocalGet(v));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32GeU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "index out of bounds", loc);
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(v));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::Call(self.rt(RT_VEC_SWAP)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::VecAppend {
                dst,
                xs,
                ys,
                elem_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let is_rc = i32::from(
                    is_rc_or_inline_array(*elem_ty)
                        && gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty).is_none(),
                );
                f.instruction(&Instruction::LocalGet(get(*xs).expect("xs")));
                f.instruction(&Instruction::LocalGet(get(*ys).expect("ys")));
                f.instruction(&Instruction::I32Const(is_rc));
                f.instruction(&Instruction::Call(self.rt(RT_VEC_APPEND)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::VecTruncate {
                dst, vec, new_len, ..
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*vec).expect("vec")));
                emit_local_as_i32(f, ir_fn, local_map, *new_len);
                f.instruction(&Instruction::Call(self.rt(RT_VEC_TRUNCATE)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::VecDropElems { vec, elem_kind } => {
                f.instruction(&Instruction::LocalGet(get(*vec).expect("vec")));
                f.instruction(&Instruction::I32Const(*elem_kind as i32));
                f.instruction(&Instruction::Call(self.rt(RT_VEC_DROP_ELEMS)));
            }
            IrInst::VecPop {
                dst,
                vec,
                elem_ty,
                tuple_sid,
                opt_enum_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let esize = self.wasm_vec_elem_size(*elem_ty);
                f.instruction(&Instruction::LocalGet(get(*vec).expect("vec")));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::Call(self.rt(RT_VEC_ENSURE_UNIQUE)));
                f.instruction(&Instruction::LocalTee(scratch.s0)); // u
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalTee(scratch.s1)); // len
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32GtS);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Sub);
                f.instruction(&Instruction::LocalSet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                if let Some(pod_sid) = gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty) {
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Load(ma(16, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::I32Const(esize as i32));
                    f.instruction(&Instruction::I32Mul);
                    f.instruction(&Instruction::I32Add);
                    f.instruction(&Instruction::LocalSet(scratch.s2));
                    self.emit_wasm_pod_alloc_and_copy_to_boxed(f, pod_sid, scratch.s1, scratch.s2);
                    self.emit_option_some_from_i32_local(f, *opt_enum_id, scratch.s1, scratch.s2);
                } else {
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Load(ma(16, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::I32Const(esize as i32));
                    f.instruction(&Instruction::I32Mul);
                    f.instruction(&Instruction::I32Add);
                    emit_load_packed_i64(f, *elem_ty);
                    f.instruction(&Instruction::LocalSet(scratch.s64));
                    self.emit_option_some_from_i64(
                        f,
                        *opt_enum_id,
                        *elem_ty,
                        scratch.s64,
                        scratch.s2,
                    );
                }
                f.instruction(&Instruction::Else);
                self.emit_option_none(f, *opt_enum_id, scratch.s2);
                f.instruction(&Instruction::End);
                self.emit_tuple2_i32(f, *tuple_sid, scratch.s0, scratch.s2, d);
            }

            // ===== FBIP Slice[T] =====
            IrInst::SliceFromVec {
                dst,
                vec,
                start,
                end,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let v = get(*vec).expect("slice vec");
                emit_local_as_i32(f, ir_fn, local_map, *start);
                f.instruction(&Instruction::LocalSet(scratch.s0));
                emit_local_as_i32(f, ir_fn, local_map, *end);
                f.instruction(&Instruction::LocalSet(scratch.s1));
                // Check `start > end`
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32GtU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "slice range invalid (start > end)", loc);
                f.instruction(&Instruction::End);
                // Check `end > len`
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(v));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32GtU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "slice range out of bounds", loc);
                f.instruction(&Instruction::End);

                f.instruction(&Instruction::LocalGet(v));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::Call(self.rt(RT_SLICE_FROM_VEC)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::SliceFromSlice {
                dst,
                slice,
                start,
                end,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let s = get(*slice).expect("slice src");
                emit_local_as_i32(f, ir_fn, local_map, *start);
                f.instruction(&Instruction::LocalSet(scratch.s0));
                emit_local_as_i32(f, ir_fn, local_map, *end);
                f.instruction(&Instruction::LocalSet(scratch.s1));
                // Check `start > end`
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32GtU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "slice range invalid (start > end)", loc);
                f.instruction(&Instruction::End);
                // Check `end > len`
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(s));
                f.instruction(&Instruction::I32Load(ma(12, 2)));
                f.instruction(&Instruction::I32GtU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "slice range out of bounds", loc);
                f.instruction(&Instruction::End);

                f.instruction(&Instruction::LocalGet(s));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::Call(self.rt(RT_SLICE_FROM_SLICE)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::SliceLen { dst, slice } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*slice).expect("slice")));
                f.instruction(&Instruction::I32Load(ma(12, 2)));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::SliceGetRaw {
                dst,
                slice,
                index,
                index_ty,
                elem_ty,
            } => {
                let s = get(*slice).expect("slice");
                let esize = self.wasm_vec_elem_size(*elem_ty);
                emit_index_as_i32(f, get(*index).expect("idx"), *index_ty);
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::LocalGet(s));
                f.instruction(&Instruction::I32Load(ma(12, 2)));
                f.instruction(&Instruction::I32GeU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "index out of bounds", loc);
                f.instruction(&Instruction::End);
                if let Some(d) = get(*dst) {
                    if let Some(pod_sid) =
                        gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty)
                    {
                        f.instruction(&Instruction::LocalGet(s));
                        f.instruction(&Instruction::I32Load(ma(8, 2)));
                        f.instruction(&Instruction::LocalGet(scratch.s0));
                        f.instruction(&Instruction::I32Const(esize as i32));
                        f.instruction(&Instruction::I32Mul);
                        f.instruction(&Instruction::I32Add);
                        f.instruction(&Instruction::LocalSet(scratch.s1));
                        self.emit_wasm_pod_alloc_and_copy_to_boxed(f, pod_sid, d, scratch.s1);
                    } else if let Some(sw) = static_scalar_vec_width(*elem_ty) {
                        f.instruction(&Instruction::LocalGet(s));
                        f.instruction(&Instruction::I32Load(ma(8, 2)));
                        f.instruction(&Instruction::LocalGet(scratch.s0));
                        let sh = sw.shift();
                        if sh > 0 {
                            f.instruction(&Instruction::I32Const(sh as i32));
                            f.instruction(&Instruction::I32Shl);
                        }
                        f.instruction(&Instruction::I32Add);
                        emit_load(f, *elem_ty, 0);
                        f.instruction(&Instruction::LocalSet(d));
                    } else {
                        f.instruction(&Instruction::LocalGet(s));
                        f.instruction(&Instruction::I32Load(ma(8, 2)));
                        f.instruction(&Instruction::LocalGet(scratch.s0));
                        f.instruction(&Instruction::I32Const(esize as i32));
                        f.instruction(&Instruction::I32Mul);
                        f.instruction(&Instruction::I32Add);
                        emit_load(f, *elem_ty, 0);
                        f.instruction(&Instruction::LocalSet(d));
                    }
                }
            }
            IrInst::SliceFieldGet {
                dst,
                slice,
                index,
                index_ty,
                struct_id,
                field_idx,
                check_bounds,
            } => {
                let s = get(*slice).expect("slice");
                let pod = gobln_ir::pod_vec_elem_layout(
                    &self.ir.structs,
                    *struct_id,
                    gobln_ir::PodTarget::Wasm32,
                )
                .expect("wasm pod layout");
                let f_ty = self.ir.structs[struct_id.0 as usize].fields[*field_idx].ty;
                emit_index_as_i32(f, get(*index).expect("idx"), *index_ty);
                f.instruction(&Instruction::LocalTee(scratch.s0));
                if *check_bounds {
                    f.instruction(&Instruction::LocalGet(s));
                    f.instruction(&Instruction::I32Load(ma(12, 2)));
                    f.instruction(&Instruction::I32GeU);
                    f.instruction(&Instruction::If(BlockType::Empty));
                    self.emit_trap_call(f, "index out of bounds", loc);
                    f.instruction(&Instruction::End);
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                }
                if let Some(d) = get(*dst) {
                    f.instruction(&Instruction::I32Const(pod.stride as i32));
                    f.instruction(&Instruction::I32Mul);
                    f.instruction(&Instruction::LocalGet(s));
                    f.instruction(&Instruction::I32Load(ma(8, 2)));
                    f.instruction(&Instruction::I32Add);
                    emit_wasm_pod_load_field(f, f_ty, pod.field_offsets[*field_idx] as u32);
                    f.instruction(&Instruction::LocalSet(d));
                } else {
                    f.instruction(&Instruction::Drop);
                }
            }
            IrInst::SliceGetOpt {
                dst,
                slice,
                index,
                index_ty,
                elem_ty,
                opt_enum_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let s = get(*slice).expect("slice");
                let esize = self.wasm_vec_elem_size(*elem_ty);
                emit_index_as_i32(f, get(*index).expect("idx"), *index_ty);
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::LocalGet(s));
                f.instruction(&Instruction::I32Load(ma(12, 2)));
                f.instruction(&Instruction::I32LtU);
                f.instruction(&Instruction::If(BlockType::Empty));
                if let Some(pod_sid) = gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty) {
                    f.instruction(&Instruction::LocalGet(s));
                    f.instruction(&Instruction::I32Load(ma(8, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Const(esize as i32));
                    f.instruction(&Instruction::I32Mul);
                    f.instruction(&Instruction::I32Add);
                    f.instruction(&Instruction::LocalSet(scratch.s2));
                    self.emit_wasm_pod_alloc_and_copy_to_boxed(f, pod_sid, scratch.s1, scratch.s2);
                    self.emit_option_some_from_i32_local(f, *opt_enum_id, scratch.s1, d);
                } else {
                    f.instruction(&Instruction::LocalGet(s));
                    f.instruction(&Instruction::I32Load(ma(8, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Const(esize as i32));
                    f.instruction(&Instruction::I32Mul);
                    f.instruction(&Instruction::I32Add);
                    emit_load_packed_i64(f, *elem_ty);
                    f.instruction(&Instruction::LocalSet(scratch.s64));
                    if *elem_ty == IrType::FnPtr {
                        f.instruction(&Instruction::LocalGet(scratch.s64));
                        f.instruction(&Instruction::I64Const(32));
                        f.instruction(&Instruction::I64ShrU);
                        f.instruction(&Instruction::I32WrapI64);
                        f.instruction(&Instruction::LocalSet(scratch.s1));
                        self.emit_rc_inc_i32_local(f, scratch.s1);
                    } else if is_rc_or_inline_array(*elem_ty) {
                        f.instruction(&Instruction::LocalGet(scratch.s64));
                        f.instruction(&Instruction::I32WrapI64);
                        f.instruction(&Instruction::LocalSet(scratch.s1));
                        self.emit_rc_inc_i32_local(f, scratch.s1);
                    }
                    self.emit_option_some_from_i64(f, *opt_enum_id, *elem_ty, scratch.s64, d);
                }
                f.instruction(&Instruction::Else);
                self.emit_option_none(f, *opt_enum_id, d);
                f.instruction(&Instruction::End);
            }
            IrInst::SliceToVec {
                dst,
                slice,
                elem_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let is_rc = i32::from(
                    is_rc_or_inline_array(*elem_ty)
                        && gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty).is_none(),
                );
                f.instruction(&Instruction::LocalGet(get(*slice).expect("slice")));
                f.instruction(&Instruction::I32Const(is_rc));
                f.instruction(&Instruction::Call(self.rt(RT_SLICE_TO_VEC)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::SliceViewAlloc { dst } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                if let Some(&slot_wl) = stack_arr_slots.get(dst) {
                    f.instruction(&Instruction::LocalGet(slot_wl));
                } else {
                    f.instruction(&Instruction::I32Const(16));
                    f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                }
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(-1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
            }
            IrInst::SliceViewSet {
                view,
                src,
                start,
                len,
                from_slice,
            } => {
                let v = get(*view).expect("slice view");
                let s = get(*src).expect("slice view src");
                // scratch.s0 = backing_vec, scratch.s1 = data_base
                if *from_slice {
                    f.instruction(&Instruction::LocalGet(s));
                    f.instruction(&Instruction::I32Load(ma(4, 2)));
                    f.instruction(&Instruction::LocalSet(scratch.s0));
                    f.instruction(&Instruction::LocalGet(s));
                    f.instruction(&Instruction::I32Load(ma(8, 2)));
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                } else {
                    f.instruction(&Instruction::LocalGet(s));
                    f.instruction(&Instruction::LocalSet(scratch.s0));
                    f.instruction(&Instruction::LocalGet(s));
                    f.instruction(&Instruction::I32Load(ma(16, 2)));
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                }
                // [v + 4] = backing_vec
                f.instruction(&Instruction::LocalGet(v));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                // [v + 8] = data_base + (start as i32) * [backing_vec + 12]
                f.instruction(&Instruction::LocalGet(v));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                emit_local_as_i32(f, ir_fn, local_map, *start);
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(12, 2)));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I32Store(ma(8, 2)));
                // [v + 12] = len as i32
                f.instruction(&Instruction::LocalGet(v));
                emit_local_as_i32(f, ir_fn, local_map, *len);
                f.instruction(&Instruction::I32Store(ma(12, 2)));
            }

            // ===== FBIP Deque[T] =====
            IrInst::DequeNew { dst, elem_ty } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::I32Const(
                    wasm_container_elem_size(*elem_ty) as i32
                ));
                f.instruction(&Instruction::Call(self.rt(RT_DEQUE_NEW)));
                f.instruction(&Instruction::LocalSet(d));
                let tag = self.wasm_vec_elem_tag(*elem_ty);
                if tag != 0 {
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::I32Const(tag));
                    f.instruction(&Instruction::I32Store(ma(24, 2)));
                }
            }
            IrInst::DequeLen { dst, deque } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*deque).expect("deque")));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::DequePush {
                dst,
                deque,
                val,
                elem_ty,
                front,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*deque).expect("deque")));
                emit_pack_to_i64(f, get(*val), *elem_ty, false);
                f.instruction(&Instruction::I32Const(i32::from(*front)));
                f.instruction(&Instruction::Call(self.rt(RT_DEQUE_PUSH64)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::DequePop {
                dst,
                deque,
                elem_ty,
                front,
                tuple_sid,
                opt_enum_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let esize = wasm_container_elem_size(*elem_ty);
                f.instruction(&Instruction::LocalGet(get(*deque).expect("deque")));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::Call(self.rt(RT_DEQUE_ENSURE_UNIQUE)));
                f.instruction(&Instruction::LocalTee(scratch.s0)); // u
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalTee(scratch.s1)); // len
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32GtS);
                f.instruction(&Instruction::If(BlockType::Empty));
                if *front {
                    // slot = head; head = (head + 1) % cap; len -= 1
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Load(ma(12, 2)));
                    f.instruction(&Instruction::LocalSet(scratch.s2));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::LocalGet(scratch.s2));
                    f.instruction(&Instruction::I32Const(1));
                    f.instruction(&Instruction::I32Add);
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Load(ma(8, 2)));
                    f.instruction(&Instruction::I32RemU);
                    f.instruction(&Instruction::I32Store(ma(12, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::I32Const(1));
                    f.instruction(&Instruction::I32Sub);
                    f.instruction(&Instruction::I32Store(ma(4, 2)));
                } else {
                    // len -= 1; slot = (head + len) % cap
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::I32Const(1));
                    f.instruction(&Instruction::I32Sub);
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::I32Store(ma(4, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Load(ma(12, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::I32Add);
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Load(ma(8, 2)));
                    f.instruction(&Instruction::I32RemU);
                    f.instruction(&Instruction::LocalSet(scratch.s2));
                }
                // Load element at data[slot]
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(20, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::I32Const(esize as i32));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                emit_load_packed_i64(f, *elem_ty);
                f.instruction(&Instruction::LocalSet(scratch.s64));
                self.emit_option_some_from_i64(f, *opt_enum_id, *elem_ty, scratch.s64, scratch.s2);
                f.instruction(&Instruction::Else);
                self.emit_option_none(f, *opt_enum_id, scratch.s2);
                f.instruction(&Instruction::End);
                self.emit_tuple2_i32(f, *tuple_sid, scratch.s0, scratch.s2, d);
            }
            IrInst::DequeGetRaw {
                dst,
                deque,
                index,
                elem_ty,
            } => {
                let dq = get(*deque).expect("deque");
                let esize = wasm_container_elem_size(*elem_ty);
                emit_local_as_i32(f, ir_fn, local_map, *index);
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::LocalGet(dq));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32GeU);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "index out of bounds", loc);
                f.instruction(&Instruction::End);
                if let Some(d) = get(*dst) {
                    // phys = (head + idx) % cap
                    f.instruction(&Instruction::LocalGet(dq));
                    f.instruction(&Instruction::I32Load(ma(12, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Add);
                    f.instruction(&Instruction::LocalGet(dq));
                    f.instruction(&Instruction::I32Load(ma(8, 2)));
                    f.instruction(&Instruction::I32RemU);
                    f.instruction(&Instruction::LocalSet(scratch.s1));

                    f.instruction(&Instruction::LocalGet(dq));
                    f.instruction(&Instruction::I32Load(ma(20, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::I32Const(esize as i32));
                    f.instruction(&Instruction::I32Mul);
                    f.instruction(&Instruction::I32Add);
                    emit_load(f, *elem_ty, 0);
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::DequeGetOpt {
                dst,
                deque,
                index,
                elem_ty,
                opt_enum_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let dq = get(*deque).expect("deque");
                let esize = wasm_container_elem_size(*elem_ty);
                emit_local_as_i32(f, ir_fn, local_map, *index);
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::LocalGet(dq));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32LtU);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(dq));
                f.instruction(&Instruction::I32Load(ma(12, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::LocalGet(dq));
                f.instruction(&Instruction::I32Load(ma(8, 2)));
                f.instruction(&Instruction::I32RemU);
                f.instruction(&Instruction::LocalSet(scratch.s1));

                f.instruction(&Instruction::LocalGet(dq));
                f.instruction(&Instruction::I32Load(ma(20, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(esize as i32));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                emit_load_packed_i64(f, *elem_ty);
                f.instruction(&Instruction::LocalSet(scratch.s64));
                if *elem_ty == IrType::FnPtr {
                    f.instruction(&Instruction::LocalGet(scratch.s64));
                    f.instruction(&Instruction::I64Const(32));
                    f.instruction(&Instruction::I64ShrU);
                    f.instruction(&Instruction::I32WrapI64);
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                    self.emit_rc_inc_i32_local(f, scratch.s1);
                } else if is_rc_or_inline_array(*elem_ty) {
                    f.instruction(&Instruction::LocalGet(scratch.s64));
                    f.instruction(&Instruction::I32WrapI64);
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                    self.emit_rc_inc_i32_local(f, scratch.s1);
                }
                self.emit_option_some_from_i64(f, *opt_enum_id, *elem_ty, scratch.s64, d);
                f.instruction(&Instruction::Else);
                self.emit_option_none(f, *opt_enum_id, d);
                f.instruction(&Instruction::End);
            }

            // ===== Deterministic Fixed-Seed Flat Hash Map[K, V] & Set[T] =====
            IrInst::MapNew {
                dst,
                key_is_str,
                key_ty,
                val_ty,
                hash_fn,
                eq_fn,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let hash_slot = hash_fn
                    .and_then(|fid| self.thunk_table_slot.get(&(fid, true)).copied())
                    .unwrap_or(0) as i32;
                let eq_slot = eq_fn
                    .and_then(|fid| self.thunk_table_slot.get(&(fid, true)).copied())
                    .unwrap_or(0) as i32;
                f.instruction(&Instruction::I32Const(i32::from(*key_is_str)));
                f.instruction(&Instruction::I32Const(hash_slot));
                f.instruction(&Instruction::I32Const(eq_slot));
                f.instruction(&Instruction::Call(self.rt(RT_MAP_NEW)));
                f.instruction(&Instruction::LocalSet(d));
                let k_tag = self.wasm_vec_elem_tag(*key_ty);
                if k_tag != 0 {
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::I32Const(k_tag));
                    f.instruction(&Instruction::I32Store(ma(40, 2)));
                }
                let v_tag = self.wasm_vec_elem_tag(*val_ty);
                if v_tag != 0 {
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::I32Const(v_tag));
                    f.instruction(&Instruction::I32Store(ma(44, 2)));
                }
            }
            IrInst::MapLen { dst, map } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("map")));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::MapInsert {
                dst,
                map,
                key,
                val,
                key_ty,
                val_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("map")));
                emit_pack_to_i64(f, get(*key), *key_ty, false);
                emit_pack_to_i64(f, get(*val), *val_ty, false);
                f.instruction(&Instruction::Call(self.rt(RT_MAP_INSERT)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::MapGet {
                dst,
                map,
                key,
                key_ty,
                val_ty,
                opt_enum_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let m = get(*map).expect("map");
                f.instruction(&Instruction::LocalGet(m));
                emit_pack_to_i64(f, get(*key), *key_ty, false);
                f.instruction(&Instruction::Call(self.rt(RT_MAP_FIND_SLOT)));
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32GeS);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(m));
                f.instruction(&Instruction::I32Load(ma(16, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Const(24));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I64Load(ma(8, 3)));
                f.instruction(&Instruction::LocalSet(scratch.s64));
                if is_rc_or_inline_array(*val_ty) {
                    f.instruction(&Instruction::LocalGet(scratch.s64));
                    f.instruction(&Instruction::I32WrapI64);
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                    self.emit_rc_inc_i32_local(f, scratch.s1);
                }
                self.emit_option_some_from_i64(f, *opt_enum_id, *val_ty, scratch.s64, d);
                f.instruction(&Instruction::Else);
                self.emit_option_none(f, *opt_enum_id, d);
                f.instruction(&Instruction::End);
            }
            IrInst::MapContains {
                dst,
                map,
                key,
                key_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("map")));
                emit_pack_to_i64(f, get(*key), *key_ty, false);
                f.instruction(&Instruction::Call(self.rt(RT_MAP_FIND_SLOT)));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32GeS);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::MapRemove {
                dst,
                map,
                key,
                key_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("map")));
                emit_pack_to_i64(f, get(*key), *key_ty, false);
                f.instruction(&Instruction::Call(self.rt(RT_MAP_REMOVE)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::MapKeys { dst, map, key_ty } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("map")));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32Const(key_ty.storage_size().max(4) as i32));
                f.instruction(&Instruction::Call(self.rt(RT_MAP_KEYS_OR_VALS)));
                f.instruction(&Instruction::LocalSet(d));
                self.emit_set_vec_elem_tag(f, d, *key_ty);
                self.emit_rc_inc_vec_elems(f, d, *key_ty, scratch);
            }
            IrInst::MapValues { dst, map, val_ty } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("map")));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Const(val_ty.storage_size().max(4) as i32));
                f.instruction(&Instruction::Call(self.rt(RT_MAP_KEYS_OR_VALS)));
                f.instruction(&Instruction::LocalSet(d));
                self.emit_set_vec_elem_tag(f, d, *val_ty);
                self.emit_rc_inc_vec_elems(f, d, *val_ty, scratch);
            }
            IrInst::MapUsedEntries { dst, map } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("map")));
                f.instruction(&Instruction::I32Load(ma(24, 2)));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::MapEntryLive { dst, map, slot } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("map")));
                f.instruction(&Instruction::I32Load(ma(16, 2)));
                emit_local_as_i32(f, ir_fn, local_map, *slot);
                f.instruction(&Instruction::I32Const(24));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I32Load(ma(20, 2)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::MapEntryKey {
                dst,
                map,
                slot,
                key_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("map")));
                f.instruction(&Instruction::I32Load(ma(16, 2)));
                emit_local_as_i32(f, ir_fn, local_map, *slot);
                f.instruction(&Instruction::I32Const(24));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I64Load(ma(0, 3)));
                emit_unpack_from_i64(f, *key_ty);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::MapEntryVal {
                dst,
                map,
                slot,
                val_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("map")));
                f.instruction(&Instruction::I32Load(ma(16, 2)));
                emit_local_as_i32(f, ir_fn, local_map, *slot);
                f.instruction(&Instruction::I32Const(24));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I64Load(ma(8, 3)));
                emit_unpack_from_i64(f, *val_ty);
                f.instruction(&Instruction::LocalSet(d));
            }

            // ===== SortedMap[K, V] =====
            IrInst::SortedMapNew {
                dst,
                key_is_str,
                key_ty,
                val_ty,
                cmp_fn,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let cmp_slot = cmp_fn
                    .and_then(|fid| self.thunk_table_slot.get(&(fid, true)).copied())
                    .unwrap_or(0) as i32;
                f.instruction(&Instruction::I32Const(i32::from(*key_is_str)));
                f.instruction(&Instruction::I32Const(cmp_slot));
                f.instruction(&Instruction::Call(self.rt(RT_SMAP_NEW)));
                f.instruction(&Instruction::LocalSet(d));
                let k_tag = self.wasm_vec_elem_tag(*key_ty);
                if k_tag != 0 {
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::I32Const(k_tag));
                    f.instruction(&Instruction::I32Store(ma(24, 2)));
                }
                let v_tag = self.wasm_vec_elem_tag(*val_ty);
                if v_tag != 0 {
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::I32Const(v_tag));
                    f.instruction(&Instruction::I32Store(ma(28, 2)));
                }
            }
            IrInst::SortedMapLen { dst, map } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("smap")));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::SortedMapInsert {
                dst,
                map,
                key,
                val,
                key_ty,
                val_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("smap")));
                emit_pack_to_i64(f, get(*key), *key_ty, true);
                emit_pack_to_i64(f, get(*val), *val_ty, false);
                f.instruction(&Instruction::Call(self.rt(RT_SMAP_INSERT)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::SortedMapGet {
                dst,
                map,
                key,
                key_ty,
                val_ty,
                opt_enum_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let m = get(*map).expect("smap");
                f.instruction(&Instruction::LocalGet(m));
                emit_pack_to_i64(f, get(*key), *key_ty, true);
                f.instruction(&Instruction::Call(self.rt(RT_SMAP_BSEARCH)));
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32GeS);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(m));
                f.instruction(&Instruction::I32Load(ma(12, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I64Load(ma(8, 3)));
                f.instruction(&Instruction::LocalSet(scratch.s64));
                if is_rc_or_inline_array(*val_ty) {
                    f.instruction(&Instruction::LocalGet(scratch.s64));
                    f.instruction(&Instruction::I32WrapI64);
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                    self.emit_rc_inc_i32_local(f, scratch.s1);
                }
                self.emit_option_some_from_i64(f, *opt_enum_id, *val_ty, scratch.s64, d);
                f.instruction(&Instruction::Else);
                self.emit_option_none(f, *opt_enum_id, d);
                f.instruction(&Instruction::End);
            }
            IrInst::SortedMapMinKey {
                dst,
                map,
                key_ty,
                opt_enum_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let m = get(*map).expect("smap");
                f.instruction(&Instruction::LocalGet(m));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32GtS);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(m));
                f.instruction(&Instruction::I32Load(ma(12, 2)));
                f.instruction(&Instruction::I64Load(ma(0, 3)));
                f.instruction(&Instruction::LocalSet(scratch.s64));
                if is_rc_or_inline_array(*key_ty) {
                    f.instruction(&Instruction::LocalGet(scratch.s64));
                    f.instruction(&Instruction::I32WrapI64);
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                    self.emit_rc_inc_i32_local(f, scratch.s1);
                }
                self.emit_option_some_from_i64(f, *opt_enum_id, *key_ty, scratch.s64, d);
                f.instruction(&Instruction::Else);
                self.emit_option_none(f, *opt_enum_id, d);
                f.instruction(&Instruction::End);
            }
            IrInst::SortedMapKeys { dst, map, key_ty } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let m = get(*map).expect("smap");
                let esize = key_ty.storage_size().max(4);
                // s2 = len
                f.instruction(&Instruction::LocalGet(m));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                // s0 = out_vec
                f.instruction(&Instruction::I32Const(esize as i32));
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::Call(self.rt(RT_VEC_NEW)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                self.emit_set_vec_elem_tag(f, scratch.s0, *key_ty);
                // s1 = i = 0
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::LocalSet(scratch.s1));
                f.instruction(&Instruction::Block(BlockType::Empty));
                f.instruction(&Instruction::Loop(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::I32GeS);
                f.instruction(&Instruction::BrIf(1));

                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::LocalGet(m));
                f.instruction(&Instruction::I32Load(ma(12, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I64Load(ma(0, 3)));
                f.instruction(&Instruction::Call(self.rt(RT_VEC_PUSH64)));
                f.instruction(&Instruction::LocalSet(scratch.s0));

                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::LocalSet(scratch.s1));
                f.instruction(&Instruction::Br(0));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::End);
                self.emit_rc_inc_vec_elems(f, scratch.s0, *key_ty, scratch);
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::SortedMapEntryKey {
                dst,
                map,
                idx,
                key_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("smap")));
                f.instruction(&Instruction::I32Load(ma(12, 2)));
                emit_local_as_i32(f, ir_fn, local_map, *idx);
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I64Load(ma(0, 3)));
                emit_unpack_from_i64(f, *key_ty);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::SortedMapEntryVal {
                dst,
                map,
                idx,
                val_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*map).expect("smap")));
                f.instruction(&Instruction::I32Load(ma(12, 2)));
                emit_local_as_i32(f, ir_fn, local_map, *idx);
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I64Load(ma(8, 3)));
                emit_unpack_from_i64(f, *val_ty);
                f.instruction(&Instruction::LocalSet(d));
            }

            // ===== Binary Min-Heap Heap[T] =====
            IrInst::HeapNew { dst, elem_ty } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                // Heap always stores 8-byte slots in Vec layout for uniform I64 comparisons.
                f.instruction(&Instruction::I32Const(8));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::Call(self.rt(RT_VEC_NEW)));
                f.instruction(&Instruction::LocalSet(d));
                self.emit_set_vec_elem_tag(f, d, *elem_ty);
            }
            IrInst::HeapLen { dst, heap } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*heap).expect("heap")));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::HeapPush {
                dst,
                heap,
                val,
                elem_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*heap).expect("heap")));
                emit_pack_to_i64(f, get(*val), *elem_ty, true);
                f.instruction(&Instruction::Call(self.rt(RT_HEAP_PUSH)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::HeapPeek {
                dst,
                heap,
                elem_ty,
                opt_enum_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let h = get(*heap).expect("heap");
                f.instruction(&Instruction::LocalGet(h));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32GtS);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(h));
                f.instruction(&Instruction::I32Load(ma(16, 2)));
                f.instruction(&Instruction::I64Load(ma(0, 3)));
                f.instruction(&Instruction::LocalSet(scratch.s64));
                if *elem_ty == IrType::FnPtr {
                    f.instruction(&Instruction::LocalGet(scratch.s64));
                    f.instruction(&Instruction::I64Const(32));
                    f.instruction(&Instruction::I64ShrU);
                    f.instruction(&Instruction::I32WrapI64);
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                    self.emit_rc_inc_i32_local(f, scratch.s1);
                } else if is_rc_or_inline_array(*elem_ty) {
                    f.instruction(&Instruction::LocalGet(scratch.s64));
                    f.instruction(&Instruction::I32WrapI64);
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                    self.emit_rc_inc_i32_local(f, scratch.s1);
                }
                self.emit_option_some_from_i64(f, *opt_enum_id, *elem_ty, scratch.s64, d);
                f.instruction(&Instruction::Else);
                self.emit_option_none(f, *opt_enum_id, d);
                f.instruction(&Instruction::End);
            }
            IrInst::HeapPop {
                dst,
                heap,
                elem_ty,
                tuple_sid,
                opt_enum_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let h = get(*heap).expect("heap");
                f.instruction(&Instruction::LocalGet(h));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32GtS);
                f.instruction(&Instruction::If(BlockType::Empty));
                // Read root before popping
                f.instruction(&Instruction::LocalGet(h));
                f.instruction(&Instruction::I32Load(ma(16, 2)));
                f.instruction(&Instruction::I64Load(ma(0, 3)));
                f.instruction(&Instruction::LocalSet(scratch.s64));
                f.instruction(&Instruction::LocalGet(h));
                f.instruction(&Instruction::Call(self.rt(RT_HEAP_POP_INPLACE)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                self.emit_option_some_from_i64(f, *opt_enum_id, *elem_ty, scratch.s64, scratch.s2);
                f.instruction(&Instruction::Else);
                f.instruction(&Instruction::LocalGet(h));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::Call(self.rt(RT_VEC_ENSURE_UNIQUE)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                self.emit_option_none(f, *opt_enum_id, scratch.s2);
                f.instruction(&Instruction::End);
                self.emit_tuple2_i32(f, *tuple_sid, scratch.s0, scratch.s2, d);
            }

            // ===== Grid[T] =====
            IrInst::GridNew {
                dst,
                width,
                height,
                fill,
                elem_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                emit_local_as_i32(f, ir_fn, local_map, *width);
                emit_local_as_i32(f, ir_fn, local_map, *height);
                emit_pack_to_i64(f, get(*fill), *elem_ty, false);
                f.instruction(&Instruction::I32Const(elem_ty.storage_size().max(4) as i32));
                // Grid keeps POD structs boxed (never hits Vec[POD] inline-stride paths),
                // so tag boxed POD structs as Simple RC (tag = 1) instead of tag = 0.
                let elem_tag =
                    if gobln_ir::is_inline_pod_struct(&self.ir.structs, *elem_ty).is_some() {
                        rc_kind_to_i32(RcKind::Simple) + 1
                    } else {
                        self.wasm_vec_elem_tag(*elem_ty)
                    };
                f.instruction(&Instruction::I32Const(elem_tag));
                f.instruction(&Instruction::Call(self.rt(RT_GRID_NEW)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::GridWidth { dst, grid } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*grid).expect("grid")));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::GridHeight { dst, grid } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*grid).expect("grid")));
                f.instruction(&Instruction::I32Load(ma(8, 2)));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::GridGet {
                dst,
                grid,
                x,
                y,
                elem_ty,
                opt_enum_id,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let g = get(*grid).expect("grid");
                let esize = elem_ty.storage_size().max(4);
                emit_local_as_i32(f, ir_fn, local_map, *x);
                f.instruction(&Instruction::LocalSet(scratch.s0));
                emit_local_as_i32(f, ir_fn, local_map, *y);
                f.instruction(&Instruction::LocalSet(scratch.s1));

                // x <u width (+4) && y <u height (+8)
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::LocalGet(g));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32LtU);
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(g));
                f.instruction(&Instruction::I32Load(ma(8, 2)));
                f.instruction(&Instruction::I32LtU);
                f.instruction(&Instruction::I32And);
                f.instruction(&Instruction::If(BlockType::Empty));

                // Row-major: data + (y * width + x) * esize
                f.instruction(&Instruction::LocalGet(g));
                f.instruction(&Instruction::I32Load(ma(16, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(g));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I32Const(esize as i32));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                emit_load_packed_i64(f, *elem_ty);
                f.instruction(&Instruction::LocalSet(scratch.s64));
                if *elem_ty == IrType::FnPtr {
                    f.instruction(&Instruction::LocalGet(scratch.s64));
                    f.instruction(&Instruction::I64Const(32));
                    f.instruction(&Instruction::I64ShrU);
                    f.instruction(&Instruction::I32WrapI64);
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                    self.emit_rc_inc_i32_local(f, scratch.s1);
                } else if is_rc_or_inline_array(*elem_ty) {
                    f.instruction(&Instruction::LocalGet(scratch.s64));
                    f.instruction(&Instruction::I32WrapI64);
                    f.instruction(&Instruction::LocalSet(scratch.s1));
                    self.emit_rc_inc_i32_local(f, scratch.s1);
                }
                self.emit_option_some_from_i64(f, *opt_enum_id, *elem_ty, scratch.s64, d);

                f.instruction(&Instruction::Else);
                self.emit_option_none(f, *opt_enum_id, d);
                f.instruction(&Instruction::End);
            }
            IrInst::GridGetRaw {
                dst,
                grid,
                index,
                elem_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let g = get(*grid).expect("grid");
                let esize = elem_ty.storage_size().max(4);
                f.instruction(&Instruction::LocalGet(g));
                f.instruction(&Instruction::I32Load(ma(16, 2)));
                emit_local_as_i32(f, ir_fn, local_map, *index);
                f.instruction(&Instruction::I32Const(esize as i32));
                f.instruction(&Instruction::I32Mul);
                f.instruction(&Instruction::I32Add);
                emit_load_packed_i64(f, *elem_ty);
                emit_unpack_from_i64(f, *elem_ty);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::GridSet {
                dst,
                grid,
                x,
                y,
                val,
                elem_ty,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*grid).expect("grid")));
                emit_local_as_i32(f, ir_fn, local_map, *x);
                emit_local_as_i32(f, ir_fn, local_map, *y);
                emit_pack_to_i64(f, get(*val), *elem_ty, false);
                f.instruction(&Instruction::Call(self.rt(RT_GRID_SET)));
                f.instruction(&Instruction::LocalSet(d));
            }

            // ===== BitSet =====
            IrInst::BitSetNew { dst } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::Call(self.rt(RT_BITSET_NEW)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::BitSetInsert { dst, bs, bit } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*bs).expect("bs")));
                emit_local_as_i32(f, ir_fn, local_map, *bit);
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::Call(self.rt(RT_BITSET_MUTATE)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::BitSetRemove { dst, bs, bit } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*bs).expect("bs")));
                emit_local_as_i32(f, ir_fn, local_map, *bit);
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::Call(self.rt(RT_BITSET_MUTATE)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::BitSetContains { dst, bs, bit } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*bs).expect("bs")));
                emit_local_as_i32(f, ir_fn, local_map, *bit);
                f.instruction(&Instruction::Call(self.rt(RT_BITSET_CONTAINS)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::BitSetLen { dst, bs } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*bs).expect("bs")));
                f.instruction(&Instruction::I32Load(ma(8, 2)));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::LocalSet(d));
            }

            // ===== Perceus / FBIP Precise Reference Counting =====
            IrInst::RcInc { ptr } => {
                let Some(p) = get(*ptr) else {
                    return;
                };
                let ty = ir_fn.locals[ptr.0 as usize];
                let p_i32 = if ty == IrType::FnPtr {
                    f.instruction(&Instruction::LocalGet(p));
                    f.instruction(&Instruction::I64Const(32));
                    f.instruction(&Instruction::I64ShrU);
                    f.instruction(&Instruction::I32WrapI64);
                    f.instruction(&Instruction::LocalSet(scratch.s0));
                    scratch.s0
                } else {
                    p
                };
                // Only increment when ptr != 0 && rc > 0 (rc == -1 denotes static immortal data).
                f.instruction(&Instruction::LocalGet(p_i32));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32Ne);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(p_i32));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32GtS);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(p_i32));
                f.instruction(&Instruction::LocalGet(p_i32));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::End);
            }
            IrInst::RcDec { ptr, kind } => {
                let Some(p) = get(*ptr) else {
                    return;
                };
                let ty = ir_fn.locals[ptr.0 as usize];
                if ty == IrType::FnPtr {
                    f.instruction(&Instruction::LocalGet(p));
                    f.instruction(&Instruction::I64Const(32));
                    f.instruction(&Instruction::I64ShrU);
                    f.instruction(&Instruction::I32WrapI64);
                    f.instruction(&Instruction::I32Const(9));
                    f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
                } else if let IrType::StructPtr(sid) = ty
                    && self.ir.structs[sid.0 as usize].is_closure_env
                {
                    f.instruction(&Instruction::LocalGet(p));
                    f.instruction(&Instruction::I32Const(9));
                    f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
                } else if let IrType::StructPtr(sid) = ty
                    && self.struct_has_rc_fields(sid)
                {
                    self.emit_wasm_rc_dec_ptr(f, p, ty, scratch, 0);
                } else if let IrType::EnumPtr(eid) = ty
                    && let Some(&slot) = self.vec_drop_enum_slot.get(&eid)
                {
                    f.instruction(&Instruction::LocalGet(p));
                    f.instruction(&Instruction::I32Const(slot as i32));
                    f.instruction(&Instruction::CallIndirect {
                        type_index: 2,
                        table_index: 0,
                    });
                } else if let IrType::InlineArray(aid) = ty
                    && let Some(&slot) = self.vec_drop_array_slot.get(&aid)
                {
                    f.instruction(&Instruction::LocalGet(p));
                    f.instruction(&Instruction::I32Const(slot as i32));
                    f.instruction(&Instruction::CallIndirect {
                        type_index: 2,
                        table_index: 0,
                    });
                } else {
                    f.instruction(&Instruction::LocalGet(p));
                    f.instruction(&Instruction::I32Const(rc_kind_to_i32(*kind)));
                    f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
                }
            }
            IrInst::RcIsUnique { dst, ptr } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let p = get(*ptr).expect("rc ptr");
                f.instruction(&Instruction::LocalGet(p));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Eq);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::FnMake { dst, func } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let slot = self.closure_thunk_slot[func];
                // Low 32 bits = table slot, high 32 bits = env_ptr (0 = non-capturing).
                f.instruction(&Instruction::I64Const(slot as i64));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::ClosureMake { dst, func, env } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let slot = self.closure_body_slot[func];
                let env_l = get(*env).expect("closure env local");
                // Low 32 bits = table slot, high 32 bits = env_ptr.
                f.instruction(&Instruction::LocalGet(env_l));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::I64Const(32));
                f.instruction(&Instruction::I64Shl);
                f.instruction(&Instruction::I64Const(slot as i64));
                f.instruction(&Instruction::I64Or);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::CallIndirect {
                dst,
                callee,
                args,
                arg_tys,
                ret_ty,
            } => {
                let cal = get(*callee).expect("indirect callee local");
                // Unified ABI: `(env_ptr: i32, args...) -> ret` (no branch on env_ptr == 0).
                f.instruction(&Instruction::LocalGet(cal));
                f.instruction(&Instruction::I64Const(32));
                f.instruction(&Instruction::I64ShrU);
                f.instruction(&Instruction::I32WrapI64);
                let mut params = Vec::with_capacity(1 + arg_tys.len());
                params.push(ValType::I32);
                for (&arg, &aty) in args.iter().zip(arg_tys.iter()) {
                    if let Some(vt) = ir_to_wasm_ty(aty) {
                        params.push(vt);
                        if let Some(al) = get(arg) {
                            f.instruction(&Instruction::LocalGet(al));
                        }
                    }
                }
                let ret = ir_to_wasm_ty(*ret_ty);
                let sig_offset = self.indirect_sig_idx[&(params, ret)];
                f.instruction(&Instruction::LocalGet(cal));
                f.instruction(&Instruction::I32WrapI64);
                f.instruction(&Instruction::CallIndirect {
                    type_index: self.indirect_type_base + sig_offset,
                    table_index: 0,
                });
                if let Some(d_id) = dst
                    && let Some(d) = get(*d_id)
                {
                    f.instruction(&Instruction::LocalSet(d));
                } else if ret.is_some() {
                    f.instruction(&Instruction::Drop);
                }
            }
            IrInst::Call { dst, func, args } => {
                for &arg in args {
                    if let Some(al) = get(arg) {
                        f.instruction(&Instruction::LocalGet(al));
                    }
                }
                f.instruction(&Instruction::Call(self.user_fn(*func)));
                if let Some(d_id) = dst
                    && let Some(d) = get(*d_id)
                {
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::CallMulti { dsts, func, args } => {
                for &arg in args {
                    if let Some(al) = get(arg) {
                        f.instruction(&Instruction::LocalGet(al));
                    }
                }
                f.instruction(&Instruction::Call(self.user_fn(*func)));
                for &d_id in dsts.iter().rev() {
                    if let Some(d) = get(d_id) {
                        f.instruction(&Instruction::LocalSet(d));
                    }
                }
            }
            // Layout: [rc(+0), n_ops(+4), env_ptr(+8), env_drop_slot(+12), slot_0(+16), ...]
            IrInst::EffectDictNew {
                dst,
                env_ptr,
                op_funcs,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let total_size = 16 + 4 * op_funcs.len() as i32;
                f.instruction(&Instruction::I32Const(total_size));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2))); // rc = 1

                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(op_funcs.len() as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2))); // n_ops

                let mut env_drop_slot = 0i32;
                f.instruction(&Instruction::LocalGet(d));
                if let Some(ep) = env_ptr
                    && let Some(el) = get(*ep)
                {
                    let ep_ty = ir_fn.locals[ep.0 as usize];
                    debug_assert!(
                        matches!(ep_ty, IrType::StructPtr(sid) if !self.ir.structs[sid.0 as usize].is_closure_env),
                        "EffectDictNew env_ptr must be a non-closure-env StructPtr, found {ep_ty:?}"
                    );
                    if let IrType::StructPtr(sid) = ep_ty
                        && !self.ir.structs[sid.0 as usize].is_closure_env
                        && self.struct_has_rc_fields(sid)
                    {
                        debug_assert!(
                            self.vec_drop_struct_slot.contains_key(&sid),
                            "EffectDictNew env struct {:?} with RC fields is missing from vec_drop_struct_slot",
                            sid
                        );
                        if let Some(&slot) = self.vec_drop_struct_slot.get(&sid) {
                            env_drop_slot = slot as i32;
                        }
                    }
                    f.instruction(&Instruction::LocalGet(el));
                } else {
                    f.instruction(&Instruction::I32Const(0));
                }
                f.instruction(&Instruction::I32Store(ma(8, 2))); // env_ptr

                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(env_drop_slot));
                f.instruction(&Instruction::I32Store(ma(12, 2))); // env_drop_slot

                for (i, &fid) in op_funcs.iter().enumerate() {
                    let slot = self
                        .thunk_table_slot
                        .get(&(fid, false))
                        .copied()
                        .unwrap_or(0);
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::I32Const(slot as i32));
                    f.instruction(&Instruction::I32Store(ma(16 + 4 * i as u32, 2)));
                }
            }
            IrInst::EffectCall {
                dst,
                dict,
                op_idx,
                args,
                arg_tys,
                ret_ty,
            } => {
                let dl = get(*dict).expect("effect dict local");
                // Param 0: env_ptr loaded from [dict + 8] packed to i64
                f.instruction(&Instruction::LocalGet(dl));
                f.instruction(&Instruction::I32Load(ma(8, 2)));
                f.instruction(&Instruction::I64ExtendI32U);
                let mut count = 1usize;
                for (&arg, &aty) in args.iter().zip(arg_tys.iter()) {
                    if aty == IrType::Unit {
                        continue;
                    }
                    if let Some(al) = get(arg) {
                        emit_pack_to_i64(f, Some(al), aty, false);
                        count += 1;
                    }
                }
                // Table slot at [dict + 16 + 4 * op_idx]
                f.instruction(&Instruction::LocalGet(dl));
                f.instruction(&Instruction::I32Load(ma(16 + 4 * op_idx, 2)));
                f.instruction(&Instruction::CallIndirect {
                    type_index: self.thunk_type_idx_for(count),
                    table_index: 0,
                });
                if *ret_ty == IrType::Unit {
                    f.instruction(&Instruction::Drop);
                } else {
                    emit_unpack_from_i64(f, *ret_ty);
                    if let Some(d_id) = dst
                        && let Some(d) = get(*d_id)
                    {
                        f.instruction(&Instruction::LocalSet(d));
                    } else {
                        f.instruction(&Instruction::Drop);
                    }
                }
            }
            IrInst::HostCall {
                dst,
                op,
                args,
                aux_enum_id,
                aux_struct_id,
            } => {
                self.emit_host_call(
                    f,
                    *op,
                    args,
                    *dst,
                    *aux_enum_id,
                    *aux_struct_id,
                    local_map,
                    scratch,
                );
            }
            IrInst::ExternCall {
                dst,
                extern_idx,
                args,
            } => {
                for &arg in args {
                    if let Some(al) = get(arg) {
                        f.instruction(&Instruction::LocalGet(al));
                    }
                }
                let imp_fn = self.extern_import_idx[extern_idx];
                f.instruction(&Instruction::Call(imp_fn));
                if let Some(d_id) = dst
                    && let Some(d) = get(*d_id)
                {
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::ContractTrap { msg } => {
                if self.reactor {
                    f.instruction(&Instruction::Unreachable);
                    return;
                }
                let msg_off = self.string_offsets[msg.0 as usize];
                let scratch = self.trap_scratch_off as i32;
                // Write contract violation diagnostic to stderr, then exit with status 102 (matching Native `gob_contract_trap`).
                f.instruction(&Instruction::I32Const(scratch));
                f.instruction(&Instruction::I32Const((msg_off + 8) as i32));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::I32Const(scratch));
                f.instruction(&Instruction::I32Const(msg_off as i32));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::I32Const(2));
                f.instruction(&Instruction::I32Const(scratch));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Const(scratch + 8));
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::WasiFdWrite],
                ));
                f.instruction(&Instruction::Drop);
                f.instruction(&Instruction::I32Const(102));
                f.instruction(&Instruction::Call(0)); // wasi_snapshot_preview1::proc_exit
                f.instruction(&Instruction::Unreachable);
            }
            IrInst::AsyncAllCall {
                dst,
                fn_a,
                fn_b,
                ty_a,
                ty_b,
                tuple_sid,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let slayout = &self.ir.structs[tuple_sid.0 as usize];
                f.instruction(&Instruction::I32Const(slayout.total_size as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(slayout.total_size as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                if *ty_a != IrType::Unit {
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::Call(self.user_fn(*fn_a)));
                    emit_store(f, *ty_a, slayout.fields[0].offset);
                } else {
                    f.instruction(&Instruction::Call(self.user_fn(*fn_a)));
                }
                if *ty_b != IrType::Unit {
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::Call(self.user_fn(*fn_b)));
                    let idx = usize::from(*ty_a != IrType::Unit);
                    emit_store(f, *ty_b, slayout.fields[idx].offset);
                } else {
                    f.instruction(&Instruction::Call(self.user_fn(*fn_b)));
                }
            }
            IrInst::AsyncRaceCall { dst, fn_a, .. } => {
                f.instruction(&Instruction::Call(self.user_fn(*fn_a)));
                if let Some(d_id) = dst
                    && let Some(d) = get(*d_id)
                {
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::AsyncOffloadCall {
                dst,
                body_fn,
                env_ptr,
                ..
            } => {
                if let Some(ep) = env_ptr
                    && let Some(el) = get(*ep)
                {
                    f.instruction(&Instruction::LocalGet(el));
                }
                f.instruction(&Instruction::Call(self.user_fn(*body_fn)));
                if let Some(d_id) = dst
                    && let Some(d) = get(*d_id)
                {
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            IrInst::AsyncTimeoutCall {
                dst,
                body_fn,
                env_ptr,
                inner_ty,
                opt_enum_id,
                ..
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                if let Some(ep) = env_ptr
                    && let Some(el) = get(*ep)
                {
                    f.instruction(&Instruction::LocalGet(el));
                }
                f.instruction(&Instruction::Call(self.user_fn(*body_fn)));
                let elayout = &self.ir.enums[opt_enum_id.0 as usize];
                let v_size = elayout.variants[OPTION_TAG_SOME as usize].total_size;
                if *inner_ty != IrType::Unit {
                    emit_pack_to_i64_top(f, *inner_ty);
                    f.instruction(&Instruction::LocalSet(scratch.s64));
                }
                f.instruction(&Instruction::I32Const(v_size as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(OPTION_TAG_SOME as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                if *inner_ty != IrType::Unit {
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::LocalGet(scratch.s64));
                    emit_unpack_from_i64(f, *inner_ty);
                    emit_store(
                        f,
                        *inner_ty,
                        elayout.variants[OPTION_TAG_SOME as usize].payloads[0].offset,
                    );
                }
            }
            IrInst::FfiStrToCStr { dst, s } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let sl = get(*s).expect("str");
                f.instruction(&Instruction::LocalGet(sl));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalTee(scratch.s1));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::LocalGet(sl));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32Store8(ma(0, 0)));
            }
            IrInst::FfiFreeCStr { ptr } => {
                if let Some(p) = get(*ptr) {
                    f.instruction(&Instruction::LocalGet(p));
                    f.instruction(&Instruction::Call(self.rt(RT_FREE)));
                }
            }
            IrInst::FfiVecDataPtr { dst, vec } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*vec).expect("vec")));
                f.instruction(&Instruction::I32Load(ma(16, 2)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::FfiOutPtr { dst, elem_ty } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                if let Some(&slot_wl) = stack_arr_slots.get(dst) {
                    f.instruction(&Instruction::LocalGet(slot_wl));
                } else {
                    let sz = elem_ty.storage_size().max(8) as i32;
                    f.instruction(&Instruction::I32Const(sz));
                    f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                }
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I64Const(0));
                f.instruction(&Instruction::I64Store(ma(0, 3)));
            }
            IrInst::FfiReadOut { dst, buf, elem_ty } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*buf).expect("out_buf")));
                emit_load(f, *elem_ty, 0);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::FfiManage { dst, raw_ptr, .. } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(get(*raw_ptr).expect("raw_ptr")));
                f.instruction(&Instruction::I32Store(ma(8, 2)));
            }
            IrInst::FfiManagedRaw { dst, managed } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*managed).expect("managed")));
                f.instruction(&Instruction::I32Load(ma(8, 2)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::FfiPtrIsNull { dst, ptr } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*ptr).expect("ptr")));
                f.instruction(&Instruction::I32Eqz);
                f.instruction(&Instruction::LocalSet(d));
            }

            // ===== Optional Runtime Feature: Arbitrary-Precision BigInt (`"bigint"`) =====
            IrInst::BigIntFromI64 { dst, val } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*val).expect("i64")));
                f.instruction(&Instruction::Call(self.bi(BI_FROM_I64)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::BigIntFromU64 { dst, val } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*val).expect("u64")));
                f.instruction(&Instruction::Call(self.bi(BI_FROM_U64)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::BigIntToI64 {
                dst_ok,
                dst_val,
                src,
            } => {
                let ok_l = get(*dst_ok).expect("dst_ok");
                let val_l = get(*dst_val).expect("dst_val");
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(8));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                f.instruction(&Instruction::LocalGet(get(*src).expect("src")));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(self.bi(BI_TO_I64)));
                f.instruction(&Instruction::LocalSet(ok_l));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I64Load(ma(0, 3)));
                f.instruction(&Instruction::LocalSet(val_l));
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            IrInst::BigIntToU64 {
                dst_ok,
                dst_val,
                src,
            } => {
                let ok_l = get(*dst_ok).expect("dst_ok");
                let val_l = get(*dst_val).expect("dst_val");
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(8));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                f.instruction(&Instruction::LocalGet(get(*src).expect("src")));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(self.bi(BI_TO_U64)));
                f.instruction(&Instruction::LocalSet(ok_l));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I64Load(ma(0, 3)));
                f.instruction(&Instruction::LocalSet(val_l));
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            IrInst::BigIntToF64 { dst, src } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*src).expect("src")));
                f.instruction(&Instruction::Call(self.bi(BI_TO_F64)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::BigIntUnary { dst, op, src } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let helper = match op {
                    IrBigIntUnaryOp::Neg => BI_NEG,
                    IrBigIntUnaryOp::Abs => BI_ABS,
                    IrBigIntUnaryOp::BitLen => BI_BIT_LEN,
                    IrBigIntUnaryOp::Signum => BI_SIGNUM,
                    IrBigIntUnaryOp::IsZero => BI_IS_ZERO,
                    IrBigIntUnaryOp::Hash => BI_HASH,
                    IrBigIntUnaryOp::ToString => BI_TO_STRING,
                };
                f.instruction(&Instruction::LocalGet(get(*src).expect("src")));
                f.instruction(&Instruction::Call(self.bi(helper)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::BigIntBinary { dst, op, lhs, rhs } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let helper = match op {
                    IrBigIntBinaryOp::Add => BI_ADD,
                    IrBigIntBinaryOp::Sub => BI_SUB,
                    IrBigIntBinaryOp::Mul => BI_MUL,
                    IrBigIntBinaryOp::Div => BI_DIV,
                    IrBigIntBinaryOp::Rem => BI_REM,
                    IrBigIntBinaryOp::Gcd => BI_GCD,
                    IrBigIntBinaryOp::Eq => BI_EQ,
                    IrBigIntBinaryOp::Cmp => BI_CMP,
                };
                f.instruction(&Instruction::LocalGet(get(*lhs).expect("lhs")));
                f.instruction(&Instruction::LocalGet(get(*rhs).expect("rhs")));
                f.instruction(&Instruction::Call(self.bi(helper)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::BigIntPow { dst, base, exp } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*base).expect("base")));
                f.instruction(&Instruction::LocalGet(get(*exp).expect("exp")));
                f.instruction(&Instruction::Call(self.bi(BI_POW)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::BigIntModPow {
                dst,
                base,
                exp,
                modulus,
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                f.instruction(&Instruction::LocalGet(get(*base).expect("base")));
                f.instruction(&Instruction::LocalGet(get(*exp).expect("exp")));
                f.instruction(&Instruction::LocalGet(get(*modulus).expect("modulus")));
                f.instruction(&Instruction::Call(self.bi(BI_MOD_POW)));
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::BigIntParseRadix {
                dst_err,
                dst_val,
                s,
                radix,
            } => {
                let err_l = get(*dst_err).expect("dst_err");
                let val_l = get(*dst_val).expect("dst_val");
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(8));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                f.instruction(&Instruction::LocalGet(get(*s).expect("s")));
                f.instruction(&Instruction::LocalGet(get(*radix).expect("radix")));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(self.bi(BI_PARSE_RADIX)));
                f.instruction(&Instruction::LocalSet(err_l));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::LocalSet(val_l));
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            IrInst::RegexCompile {
                dst_err,
                dst_val,
                pattern,
            } => {
                let pat = get(*pattern).expect("pattern");
                let err_l = get(*dst_err).expect("dst_err");
                let val_l = get(*dst_val).expect("dst_val");
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(8));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                f.instruction(&Instruction::LocalGet(pat));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(pat));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::HostRegexCompile],
                ));
                f.instruction(&Instruction::If(BlockType::Empty));
                // Ok: allocate 8 B wrapper [rc=1, handle_id]
                f.instruction(&Instruction::I32Const(8));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(val_l));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(val_l));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::LocalSet(err_l));
                f.instruction(&Instruction::Else);
                // Err: dst_val = 0, dst_err = guest String ptr at [out+0]
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::LocalSet(val_l));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::LocalSet(err_l));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            IrInst::RegexIsMatch { dst, re, text } => {
                let re_l = get(*re).expect("re");
                let txt = get(*text).expect("text");
                f.instruction(&Instruction::LocalGet(re_l));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::HostRegexIsMatch],
                ));
                f.instruction(&Instruction::LocalSet(get(*dst).expect("dst")));
            }
            IrInst::RegexFind {
                dst_found,
                dst_start,
                dst_end,
                re,
                text,
            } => {
                let re_l = get(*re).expect("re");
                let txt = get(*text).expect("text");
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                f.instruction(&Instruction::LocalGet(re_l));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::HostRegexFind],
                ));
                f.instruction(&Instruction::LocalSet(get(*dst_found).expect("dst_found")));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I64Load(ma(0, 3)));
                f.instruction(&Instruction::LocalSet(get(*dst_start).expect("dst_start")));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I64Load(ma(8, 3)));
                f.instruction(&Instruction::LocalSet(get(*dst_end).expect("dst_end")));
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            IrInst::RegexFindAllPairs { dst, re, text }
            | IrInst::RegexCapturesFlat { dst, re, text }
            | IrInst::RegexSplit { dst, re, text } => {
                let hi = match inst {
                    IrInst::RegexFindAllPairs { .. } => HostImport::HostRegexFindAllPairs,
                    IrInst::RegexCapturesFlat { .. } => HostImport::HostRegexCapturesFlat,
                    IrInst::RegexSplit { .. } => HostImport::HostRegexSplit,
                    _ => unreachable!(),
                };
                let re_l = get(*re).expect("re");
                let txt = get(*text).expect("text");
                f.instruction(&Instruction::LocalGet(re_l));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::Call(self.host_import_idx[&hi]));
                f.instruction(&Instruction::LocalSet(get(*dst).expect("dst")));
            }
            IrInst::RegexCapturesAllFlat {
                dst_vec,
                dst_groups,
                re,
                text,
            } => {
                let re_l = get(*re).expect("re");
                let txt = get(*text).expect("text");
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(8));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                f.instruction(&Instruction::LocalGet(re_l));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::HostRegexCapturesAllFlat],
                ));
                f.instruction(&Instruction::LocalSet(get(*dst_vec).expect("dst_vec")));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I64Load(ma(0, 3)));
                f.instruction(&Instruction::LocalSet(
                    get(*dst_groups).expect("dst_groups"),
                ));
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            IrInst::RegexReplace { dst, re, text, rep }
            | IrInst::RegexReplaceAll { dst, re, text, rep } => {
                let hi = if matches!(inst, IrInst::RegexReplace { .. }) {
                    HostImport::HostRegexReplace
                } else {
                    HostImport::HostRegexReplaceAll
                };
                let re_l = get(*re).expect("re");
                let txt = get(*text).expect("text");
                let rep_l = get(*rep).expect("rep");
                f.instruction(&Instruction::LocalGet(re_l));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(rep_l));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(rep_l));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::Call(self.host_import_idx[&hi]));
                f.instruction(&Instruction::LocalSet(get(*dst).expect("dst")));
            }
            IrInst::RegexEscape { dst, text } => {
                let txt = get(*text).expect("text");
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::HostRegexEscape],
                ));
                f.instruction(&Instruction::LocalSet(get(*dst).expect("dst")));
            }
            IrInst::RegexSliceUtf8 {
                dst,
                text,
                start,
                end,
            } => {
                let txt = get(*text).expect("text");
                let st = get(*start).expect("start");
                let en = get(*end).expect("end");
                // Bounds check: start >u end || end >u src_len -> trap
                f.instruction(&Instruction::LocalGet(st));
                f.instruction(&Instruction::LocalGet(en));
                f.instruction(&Instruction::I64GtU);
                f.instruction(&Instruction::LocalGet(en));
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I64ExtendI32U);
                f.instruction(&Instruction::I64GtU);
                f.instruction(&Instruction::I32Or);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_trap_call(f, "invalid regex slice bounds", None);
                f.instruction(&Instruction::End);
                // slice_len = wrap_i64(end - start)
                f.instruction(&Instruction::LocalGet(en));
                f.instruction(&Instruction::LocalGet(st));
                f.instruction(&Instruction::I64Sub);
                f.instruction(&Instruction::I32WrapI64);
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::Call(self.rt(RT_STR_WITH_CAP)));
                f.instruction(&Instruction::LocalTee(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(txt));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(st));
                f.instruction(&Instruction::I32WrapI64);
                f.instruction(&Instruction::I32Add);
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Load(ma(12, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalSet(get(*dst).expect("dst")));
            }
            IrInst::SqliteOpenInMemory { .. }
            | IrInst::SqliteOpen { .. }
            | IrInst::SqliteOpenCached { .. }
            | IrInst::SqliteExecute { .. }
            | IrInst::SqliteQuery { .. }
            | IrInst::SqliteTx { .. }
            | IrInst::SqliteClose { .. }
            | IrInst::PgConnect { .. }
            | IrInst::PgConnectCached { .. }
            | IrInst::PgExecute { .. }
            | IrInst::PgQuery { .. }
            | IrInst::PgTx { .. }
            | IrInst::PgClose { .. }
            | IrInst::HobCreate { .. }
            | IrInst::HobDestroy { .. }
            | IrInst::HobPollEvent { .. }
            | IrInst::HobSubmitFrame { .. }
            | IrInst::HobMeasureText { .. }
            | IrInst::HobWake { .. } => {
                // SQLite/PostgreSQL/hob staticlib runtimes are native-LLVM only.
                f.instruction(&Instruction::Unreachable);
            }
            // SoaVec[T] (Phase 1) is implemented on the native LLVM backend only.
            IrInst::SoaNew { .. }
            | IrInst::SoaWithCapacity { .. }
            | IrInst::SoaLen { .. }
            | IrInst::SoaPush { .. }
            | IrInst::SoaSwapRemove { .. }
            | IrInst::SoaColGet { .. }
            | IrInst::SoaColSet { .. }
            | IrInst::SoaMapCol { .. }
            | IrInst::SoaFusedMapCol { .. }
            | IrInst::SoaFusedFold { .. }
            | IrInst::SoaColLoad { .. }
            | IrInst::SoaColStore { .. }
            | IrInst::IndexAddNuw { .. } => {
                f.instruction(&Instruction::Unreachable);
            }
            IrInst::Fma { .. } => {
                // Core Wasm has no native single-rounding fma instruction; match repo convention
                // for unsupported native intrinsics rather than silently double-rounding.
                f.instruction(&Instruction::Unreachable);
            }
            IrInst::Select {
                dst,
                cond,
                then_val,
                else_val,
                ..
            } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let tv = get(*then_val).expect("select then_val");
                let ev = get(*else_val).expect("select else_val");
                let cv = get(*cond).expect("select cond");
                f.instruction(&Instruction::LocalGet(tv));
                f.instruction(&Instruction::LocalGet(ev));
                f.instruction(&Instruction::LocalGet(cv));
                f.instruction(&Instruction::Select);
                f.instruction(&Instruction::LocalSet(d));
            }
            IrInst::RsqrtApprox { dst, val, ty } => {
                let Some(d) = get(*dst) else {
                    return;
                };
                let v = get(*val).expect("rsqrt_approx val");
                if *ty == IrType::F32 {
                    f.instruction(&Instruction::F32Const(1.0.into()));
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::F32Sqrt);
                    f.instruction(&Instruction::F32Div);
                } else {
                    f.instruction(&Instruction::F64Const(1.0.into()));
                    f.instruction(&Instruction::LocalGet(v));
                    f.instruction(&Instruction::F64Sqrt);
                    f.instruction(&Instruction::F64Div);
                }
                f.instruction(&Instruction::LocalSet(d));
            }
        }
        if !cache_handled {
            if may_invalidate_wasm_vec_cache(inst) {
                vec_cache.reset();
            } else {
                for d in gobln_ir::effects::inst_defs(inst) {
                    vec_cache.invalidate_local(d);
                }
            }
        }
    }

    /// Loops `wasi_snapshot_preview1::fd_write(fd, iov, 1, iov + 8)` until `[iov + 4]` reaches 0.
    ///
    /// Uses `iov` in-place for `(ptr, len)` and `nwritten` at `iov + 8`. Traps on nonzero `errno`,
    /// zero-byte progress (`n == 0`), or out-of-range `n >u len`.
    fn emit_wasi_write_all(&self, f: &mut Function, fd: i32, iov: u32, scratch_n: u32) {
        let fd_write_idx = self.host_import_idx[&HostImport::WasiFdWrite];
        f.instruction(&Instruction::Block(BlockType::Empty));
        f.instruction(&Instruction::Loop(BlockType::Empty));
        // Break once remaining len == 0 (`print("")` makes 0 `fd_write` calls).
        f.instruction(&Instruction::LocalGet(iov));
        f.instruction(&Instruction::I32Load(ma(4, 2)));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::BrIf(1));

        // fd_write(fd, iov, 1, iov + 8)
        f.instruction(&Instruction::I32Const(fd));
        f.instruction(&Instruction::LocalGet(iov));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::LocalGet(iov));
        f.instruction(&Instruction::I32Const(8));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::Call(fd_write_idx));
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::I32Ne);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::Unreachable);
        f.instruction(&Instruction::End);

        // n = [iov + 8]; trap if n == 0 || n >u len
        f.instruction(&Instruction::LocalGet(iov));
        f.instruction(&Instruction::I32Load(ma(8, 2)));
        f.instruction(&Instruction::LocalTee(scratch_n));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::LocalGet(scratch_n));
        f.instruction(&Instruction::LocalGet(iov));
        f.instruction(&Instruction::I32Load(ma(4, 2)));
        f.instruction(&Instruction::I32GtU);
        f.instruction(&Instruction::I32Or);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::Unreachable);
        f.instruction(&Instruction::End);

        // ptr += n; len -= n
        f.instruction(&Instruction::LocalGet(iov));
        f.instruction(&Instruction::LocalGet(iov));
        f.instruction(&Instruction::I32Load(ma(0, 2)));
        f.instruction(&Instruction::LocalGet(scratch_n));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Store(ma(0, 2)));

        f.instruction(&Instruction::LocalGet(iov));
        f.instruction(&Instruction::LocalGet(iov));
        f.instruction(&Instruction::I32Load(ma(4, 2)));
        f.instruction(&Instruction::LocalGet(scratch_n));
        f.instruction(&Instruction::I32Sub);
        f.instruction(&Instruction::I32Store(ma(4, 2)));

        f.instruction(&Instruction::Br(0));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_host_call(
        &self,
        f: &mut Function,
        op: HostOp,
        args: &[LocalId],
        dst: Option<LocalId>,
        aux_enum_id: Option<EnumId>,
        aux_struct_id: Option<StructId>,
        local_map: &[Option<u32>],
        scratch: &ScratchLocals,
    ) {
        let get = |id: LocalId| local_map[id.0 as usize];
        match op {
            HostOp::ConsolePrint
            | HostOp::ConsolePrintln
            | HostOp::ConsoleEprint
            | HostOp::ConsoleEprintln => {
                let fd = if matches!(op, HostOp::ConsoleEprint | HostOp::ConsoleEprintln) {
                    2
                } else {
                    1
                };
                let with_nl = matches!(op, HostOp::ConsolePrintln | HostOp::ConsoleEprintln);
                let sl = get(args[0]).expect("console msg");
                // Allocate 16B on shadow stack: iov (0..8), nwritten (8..12), pad (12..16).
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                // Write payload via single-iovec loop (handles WASI short writes).
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::LocalGet(sl));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::LocalGet(sl));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                self.emit_wasi_write_all(f, fd, scratch.s0, scratch.s1);
                if with_nl {
                    // Separate single-iovec call for "\n" so hosts that write 1 iovec per fd_write never drop it.
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Const((self.str_newline_off + 8) as i32));
                    f.instruction(&Instruction::I32Store(ma(0, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Const(1));
                    f.instruction(&Instruction::I32Store(ma(4, 2)));
                    self.emit_wasi_write_all(f, fd, scratch.s0, scratch.s1);
                }
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            HostOp::ClockNowMs | HostOp::ClockMonotonicNs => {
                let Some(d) = dst.and_then(get) else {
                    return;
                };
                let clock_id = if matches!(op, HostOp::ClockNowMs) {
                    0
                } else {
                    1
                };
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(8));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                f.instruction(&Instruction::I32Const(clock_id));
                f.instruction(&Instruction::I64Const(1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::WasiClockTimeGet],
                ));
                f.instruction(&Instruction::Drop);
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I64Load(ma(0, 3)));
                if matches!(op, HostOp::ClockNowMs) {
                    f.instruction(&Instruction::I64Const(1_000_000));
                    f.instruction(&Instruction::I64DivS);
                }
                f.instruction(&Instruction::LocalSet(d));
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            HostOp::ConsoleReadLine => {
                let rl = self.wasi_read_line_fn_idx.expect("wasi_read_line_fn_idx");
                let msg = Self::format_trap_message(
                    self.ir,
                    "invalid UTF-8 in Console::read_line()",
                    None,
                );
                let (ptr, len) = self.trap_msgs[&msg];
                f.instruction(&Instruction::I32Const(ptr as i32));
                f.instruction(&Instruction::I32Const(len as i32));
                f.instruction(&Instruction::Call(rl));
                if let Some(d) = dst.and_then(get) {
                    f.instruction(&Instruction::LocalTee(d));
                    f.instruction(&Instruction::I32Eqz);
                    f.instruction(&Instruction::If(BlockType::Empty));
                    f.instruction(&Instruction::I32Const(self.str_empty_off as i32));
                    f.instruction(&Instruction::LocalSet(d));
                    f.instruction(&Instruction::End);
                } else {
                    f.instruction(&Instruction::Drop);
                }
            }
            HostOp::ConsoleReadLineOpt => {
                let rl = self.wasi_read_line_fn_idx.expect("wasi_read_line_fn_idx");
                let msg = Self::format_trap_message(
                    self.ir,
                    "invalid UTF-8 in Console::read_line_opt()",
                    None,
                );
                let (ptr, len) = self.trap_msgs[&msg];
                let opt_eid = aux_enum_id.expect("Option[String] enum");
                f.instruction(&Instruction::I32Const(ptr as i32));
                f.instruction(&Instruction::I32Const(len as i32));
                f.instruction(&Instruction::Call(rl));
                if let Some(d) = dst.and_then(get) {
                    f.instruction(&Instruction::LocalTee(scratch.s0));
                    f.instruction(&Instruction::I32Eqz);
                    f.instruction(&Instruction::If(BlockType::Empty));
                    self.emit_option_none(f, opt_eid, d);
                    f.instruction(&Instruction::Else);
                    self.emit_option_some_from_i32_local(f, opt_eid, scratch.s0, d);
                    f.instruction(&Instruction::End);
                } else {
                    f.instruction(&Instruction::LocalTee(scratch.s0));
                    f.instruction(&Instruction::If(BlockType::Empty));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Const(3));
                    f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
                    f.instruction(&Instruction::End);
                }
            }
            HostOp::ConsoleFlush => {
                // Core Wasm `fd_write` is already unbuffered; zero imports needed.
            }
            HostOp::ConsoleReadBytes => {
                let max_l = get(args[0]).expect("read_bytes max");
                let rb = self.wasi_read_bytes_fn_idx.expect("wasi_read_bytes_fn_idx");
                f.instruction(&Instruction::LocalGet(max_l));
                f.instruction(&Instruction::Call(rb));
                if let Some(d) = dst.and_then(get) {
                    f.instruction(&Instruction::LocalSet(d));
                } else {
                    f.instruction(&Instruction::I32Const(1));
                    f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
                }
            }
            HostOp::ConsoleReadAllBytes => {
                let ra = self
                    .wasi_read_all_raw_fn_idx
                    .expect("wasi_read_all_raw_fn_idx");
                let b2v = self
                    .wasi_bytes_to_vec_fn_idx
                    .expect("wasi_bytes_to_vec_fn_idx");
                // meta = alloc(8): [len(+0), cap(+4)]
                f.instruction(&Instruction::I32Const(8));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::Call(ra));
                f.instruction(&Instruction::LocalSet(scratch.s1)); // buf
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::LocalSet(scratch.s2)); // len
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(self.rt(RT_FREE)));
                if let Some(d) = dst.and_then(get) {
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::LocalGet(scratch.s2));
                    f.instruction(&Instruction::Call(b2v));
                    f.instruction(&Instruction::LocalSet(d));
                } else {
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::Call(self.rt(RT_FREE)));
                }
            }
            HostOp::ConsoleReadAll => {
                let ra = self
                    .wasi_read_all_raw_fn_idx
                    .expect("wasi_read_all_raw_fn_idx");
                let uv = self
                    .wasi_utf8_validate_fn_idx
                    .expect("wasi_utf8_validate_fn_idx");
                let msg = Self::format_trap_message(
                    self.ir,
                    "invalid UTF-8 in Console::read_all()",
                    None,
                );
                let (ptr, len) = self.trap_msgs[&msg];
                // meta = alloc(8): [len(+0), cap(+4)]
                f.instruction(&Instruction::I32Const(8));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::Call(ra));
                f.instruction(&Instruction::LocalSet(scratch.s1)); // buf
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::LocalSet(scratch.s2)); // len
                // Validate strict RFC 3629 UTF-8; free buf + meta and trap if invalid.
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::Call(uv));
                f.instruction(&Instruction::I32Eqz);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::Call(self.rt(RT_FREE)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(self.rt(RT_FREE)));
                f.instruction(&Instruction::I32Const(ptr as i32));
                f.instruction(&Instruction::I32Const(len as i32));
                f.instruction(&Instruction::Call(self.trap_fn_idx.expect("__gobln_trap")));
                f.instruction(&Instruction::Unreachable);
                f.instruction(&Instruction::End);
                if let Some(d) = dst.and_then(get) {
                    f.instruction(&Instruction::LocalGet(scratch.s2));
                    f.instruction(&Instruction::I32Eqz);
                    f.instruction(&Instruction::If(BlockType::Empty));
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::Call(self.rt(RT_FREE)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::Call(self.rt(RT_FREE)));
                    f.instruction(&Instruction::I32Const(self.str_empty_off as i32));
                    f.instruction(&Instruction::LocalSet(d));
                    f.instruction(&Instruction::Else);
                    f.instruction(&Instruction::I32Const(16));
                    f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                    f.instruction(&Instruction::LocalTee(d));
                    f.instruction(&Instruction::I32Const(1));
                    f.instruction(&Instruction::I32Store(ma(0, 2)));
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::LocalGet(scratch.s2));
                    f.instruction(&Instruction::I32Store(ma(4, 2)));
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::I32Load(ma(4, 2)));
                    f.instruction(&Instruction::I32Store(ma(8, 2)));
                    f.instruction(&Instruction::LocalGet(d));
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::I32Store(ma(12, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::Call(self.rt(RT_FREE)));
                    f.instruction(&Instruction::End);
                } else {
                    f.instruction(&Instruction::LocalGet(scratch.s1));
                    f.instruction(&Instruction::Call(self.rt(RT_FREE)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::Call(self.rt(RT_FREE)));
                }
            }
            HostOp::ClockSleepMs => {
                let ms = get(args[0]).expect("sleep ms");
                f.instruction(&Instruction::LocalGet(ms));
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::HostSleepMs],
                ));
            }
            HostOp::FsReadToString | HostOp::FsRead | HostOp::FsExists | HostOp::FsReadDir => {
                let Some(d) = dst.and_then(get) else {
                    return;
                };
                let hi = match op {
                    HostOp::FsReadToString => HostImport::HostFsReadToString,
                    HostOp::FsRead => HostImport::HostFsRead,
                    HostOp::FsExists => HostImport::HostFsExists,
                    HostOp::FsReadDir => HostImport::HostFsReadDir,
                    _ => unreachable!(),
                };
                let pl = get(args[0]).expect("path");
                let eid = aux_enum_id.expect("Result[i32, (ErrorKind, String)] enum id");
                let layout = &self.ir.enums[eid.0 as usize];
                let v_size = layout.variants[0]
                    .total_size
                    .max(layout.variants[1].total_size);
                let err_sid = match layout.variants[1].payloads[0].ty {
                    IrType::StructPtr(s) => s,
                    _ => panic!("Fs raw err payload must be StructPtr"),
                };
                let err_layout = &self.ir.structs[err_sid.0 as usize];
                let (err_sz, err_off0, err_off1) = (
                    err_layout.total_size,
                    err_layout.fields[0].offset,
                    err_layout.fields[1].offset,
                );
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                f.instruction(&Instruction::LocalGet(pl));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(pl));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(self.host_import_idx[&hi]));
                f.instruction(&Instruction::LocalSet(scratch.s1)); // tag: 0=Ok, 1=Err

                // Allocate Result enum [rc=1, tag=s1, payload=...]
                f.instruction(&Instruction::I32Const(v_size as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(RESULT_TAG_OK as i32));
                f.instruction(&Instruction::I32Eq);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(8, 2)));
                f.instruction(&Instruction::Else);
                // Allocate raw (ErrorKind, String) struct into scratch.s1
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(scratch.s1));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off1, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(8, 2)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            HostOp::FsMetadata => {
                let Some(d) = dst.and_then(get) else {
                    return;
                };
                let pl = get(args[0]).expect("path");
                let eid = aux_enum_id.expect("Result[raw_meta, (ErrorKind, String)] enum id");
                let layout = &self.ir.enums[eid.0 as usize];
                let v_size = layout.variants[0]
                    .total_size
                    .max(layout.variants[1].total_size);
                let ok_sid = match layout.variants[0].payloads[0].ty {
                    IrType::StructPtr(s) => s,
                    _ => panic!("FsMetadata raw ok payload must be StructPtr"),
                };
                let ok_layout = &self.ir.structs[ok_sid.0 as usize];
                let (ok_sz, ok_off0, ok_off1, ok_off2, ok_off3) = (
                    ok_layout.total_size,
                    ok_layout.fields[0].offset,
                    ok_layout.fields[1].offset,
                    ok_layout.fields[2].offset,
                    ok_layout.fields[3].offset,
                );
                let err_sid = match layout.variants[1].payloads[0].ty {
                    IrType::StructPtr(s) => s,
                    _ => panic!("FsMetadata raw err payload must be StructPtr"),
                };
                let err_layout = &self.ir.structs[err_sid.0 as usize];
                let (err_sz, err_off0, err_off1) = (
                    err_layout.total_size,
                    err_layout.fields[0].offset,
                    err_layout.fields[1].offset,
                );
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(24));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                f.instruction(&Instruction::LocalGet(pl));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(pl));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::HostFsMetadata],
                ));
                f.instruction(&Instruction::LocalSet(scratch.s1));

                f.instruction(&Instruction::I32Const(v_size as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(RESULT_TAG_OK as i32));
                f.instruction(&Instruction::I32Eq);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::I32Const(ok_sz as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(scratch.s1));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(ok_sz as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(ok_off0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(ok_off1, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I64Load(ma(8, 3)));
                f.instruction(&Instruction::I64Store(ma(ok_off2, 3)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I64Load(ma(16, 3)));
                f.instruction(&Instruction::I64Store(ma(ok_off3, 3)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(8, 2)));
                f.instruction(&Instruction::Else);
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(scratch.s1));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off1, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(8, 2)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            HostOp::FsWrite | HostOp::FsAppend => {
                let Some(d) = dst.and_then(get) else {
                    return;
                };
                let hi = match op {
                    HostOp::FsWrite => HostImport::HostFsWrite,
                    HostOp::FsAppend => HostImport::HostFsAppend,
                    _ => unreachable!(),
                };
                let pl = get(args[0]).expect("path");
                let vl = get(args[1]).expect("bytes vec");
                let eid = aux_enum_id.expect("Result[(), (ErrorKind, String)] enum id");
                let layout = &self.ir.enums[eid.0 as usize];
                let v_size = layout.variants[0]
                    .total_size
                    .max(layout.variants[1].total_size);
                let err_sid = match layout.variants[1].payloads[0].ty {
                    IrType::StructPtr(s) => s,
                    _ => panic!("Fs raw err payload must be StructPtr"),
                };
                let err_layout = &self.ir.structs[err_sid.0 as usize];
                let (err_sz, err_off0, err_off1) = (
                    err_layout.total_size,
                    err_layout.fields[0].offset,
                    err_layout.fields[1].offset,
                );
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                f.instruction(&Instruction::LocalGet(pl));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(pl));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(vl));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(self.host_import_idx[&hi]));
                f.instruction(&Instruction::LocalSet(scratch.s1));

                f.instruction(&Instruction::I32Const(v_size as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(RESULT_TAG_ERR as i32));
                f.instruction(&Instruction::I32Eq);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(scratch.s1));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off1, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(8, 2)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            HostOp::FsWriteString | HostOp::FsAppendString | HostOp::FsRename => {
                let Some(d) = dst.and_then(get) else {
                    return;
                };
                let hi = match op {
                    HostOp::FsWriteString => HostImport::HostFsWriteString,
                    HostOp::FsAppendString => HostImport::HostFsAppendString,
                    HostOp::FsRename => HostImport::HostFsRename,
                    _ => unreachable!(),
                };
                let a0 = get(args[0]).expect("arg0");
                let a1 = get(args[1]).expect("arg1");
                let eid = aux_enum_id.expect("Result[(), (ErrorKind, String)] enum id");
                let layout = &self.ir.enums[eid.0 as usize];
                let v_size = layout.variants[0]
                    .total_size
                    .max(layout.variants[1].total_size);
                let err_sid = match layout.variants[1].payloads[0].ty {
                    IrType::StructPtr(s) => s,
                    _ => panic!("Fs raw err payload must be StructPtr"),
                };
                let err_layout = &self.ir.structs[err_sid.0 as usize];
                let (err_sz, err_off0, err_off1) = (
                    err_layout.total_size,
                    err_layout.fields[0].offset,
                    err_layout.fields[1].offset,
                );
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                f.instruction(&Instruction::LocalGet(a0));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(a0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(a1));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(a1));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(self.host_import_idx[&hi]));
                f.instruction(&Instruction::LocalSet(scratch.s1));

                f.instruction(&Instruction::I32Const(v_size as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(RESULT_TAG_ERR as i32));
                f.instruction(&Instruction::I32Eq);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(scratch.s1));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off1, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(8, 2)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            HostOp::FsCopy => {
                let Some(d) = dst.and_then(get) else {
                    return;
                };
                let a0 = get(args[0]).expect("from");
                let a1 = get(args[1]).expect("to");
                let eid = aux_enum_id.expect("Result[u64, (ErrorKind, String)] enum id");
                let layout = &self.ir.enums[eid.0 as usize];
                let v_size = layout.variants[0]
                    .total_size
                    .max(layout.variants[1].total_size);
                let err_sid = match layout.variants[1].payloads[0].ty {
                    IrType::StructPtr(s) => s,
                    _ => panic!("Fs raw err payload must be StructPtr"),
                };
                let err_layout = &self.ir.structs[err_sid.0 as usize];
                let (err_sz, err_off0, err_off1) = (
                    err_layout.total_size,
                    err_layout.fields[0].offset,
                    err_layout.fields[1].offset,
                );
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                f.instruction(&Instruction::LocalGet(a0));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(a0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(a1));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(a1));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::HostFsCopy],
                ));
                f.instruction(&Instruction::LocalSet(scratch.s1));

                f.instruction(&Instruction::I32Const(v_size as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(RESULT_TAG_OK as i32));
                f.instruction(&Instruction::I32Eq);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I64Load(ma(0, 3)));
                f.instruction(&Instruction::I64Store(ma(8, 3)));
                f.instruction(&Instruction::Else);
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(scratch.s1));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off1, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(8, 2)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            HostOp::FsRemoveFile
            | HostOp::FsCreateDir
            | HostOp::FsCreateDirAll
            | HostOp::FsRemoveDir
            | HostOp::FsRemoveDirAll => {
                let Some(d) = dst.and_then(get) else {
                    return;
                };
                let hi = match op {
                    HostOp::FsRemoveFile => HostImport::HostFsRemoveFile,
                    HostOp::FsCreateDir => HostImport::HostFsCreateDir,
                    HostOp::FsCreateDirAll => HostImport::HostFsCreateDirAll,
                    HostOp::FsRemoveDir => HostImport::HostFsRemoveDir,
                    HostOp::FsRemoveDirAll => HostImport::HostFsRemoveDirAll,
                    _ => unreachable!(),
                };
                let pl = get(args[0]).expect("path");
                let eid = aux_enum_id.expect("Result[(), (ErrorKind, String)] enum id");
                let layout = &self.ir.enums[eid.0 as usize];
                let v_size = layout.variants[0]
                    .total_size
                    .max(layout.variants[1].total_size);
                let err_sid = match layout.variants[1].payloads[0].ty {
                    IrType::StructPtr(s) => s,
                    _ => panic!("Fs raw err payload must be StructPtr"),
                };
                let err_layout = &self.ir.structs[err_sid.0 as usize];
                let (err_sz, err_off0, err_off1) = (
                    err_layout.total_size,
                    err_layout.fields[0].offset,
                    err_layout.fields[1].offset,
                );
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                f.instruction(&Instruction::LocalGet(pl));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(pl));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(self.host_import_idx[&hi]));
                f.instruction(&Instruction::LocalSet(scratch.s1));

                f.instruction(&Instruction::I32Const(v_size as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(RESULT_TAG_ERR as i32));
                f.instruction(&Instruction::I32Eq);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(scratch.s1));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off1, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(8, 2)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            HostOp::ShellRun | HostOp::ShellRunWith => {
                let Some(d) = dst.and_then(get) else {
                    return;
                };
                let eid = aux_enum_id.expect("Result[raw_ok, (ErrorKind, String)] enum id");
                let layout = &self.ir.enums[eid.0 as usize];
                let v_size = layout.variants[0]
                    .total_size
                    .max(layout.variants[1].total_size);
                let ok_sid = match layout.variants[0].payloads[0].ty {
                    IrType::StructPtr(s) => s,
                    _ => panic!("Shell raw ok payload must be StructPtr"),
                };
                let ok_layout = &self.ir.structs[ok_sid.0 as usize];
                let (ok_sz, ok_off0, ok_off1, ok_off2, ok_off3) = (
                    ok_layout.total_size,
                    ok_layout.fields[0].offset,
                    ok_layout.fields[1].offset,
                    ok_layout.fields[2].offset,
                    ok_layout.fields[3].offset,
                );
                let err_sid = match layout.variants[1].payloads[0].ty {
                    IrType::StructPtr(s) => s,
                    _ => panic!("Shell raw err payload must be StructPtr"),
                };
                let err_layout = &self.ir.structs[err_sid.0 as usize];
                let (err_sz, err_off0, err_off1) = (
                    err_layout.total_size,
                    err_layout.fields[0].offset,
                    err_layout.fields[1].offset,
                );
                // out_slot (16B on shadow stack):
                //   Ok:  [0]=has_code:i32, [4]=code:i32, [8]=stdout:StringPtr, [12]=stderr:StringPtr
                //   Err: [0]=err_kind:i32, [4]=err_msg:StringPtr
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                let prog_l = get(args[0]).expect("shell program");
                let args_vec = get(args[1]).expect("shell args vec");
                f.instruction(&Instruction::LocalGet(prog_l));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(prog_l));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(args_vec));
                if op == HostOp::ShellRun {
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::Call(
                        self.host_import_idx[&HostImport::HostShellRun],
                    ));
                } else {
                    let has_cwd = get(args[2]).expect("has_cwd");
                    let cwd_l = get(args[3]).expect("cwd");
                    let ek_l = get(args[4]).expect("env_keys");
                    let ev_l = get(args[5]).expect("env_vals");
                    let er_l = get(args[6]).expect("env_remove");
                    let has_si = get(args[7]).expect("has_stdin");
                    let si_l = get(args[8]).expect("stdin");
                    f.instruction(&Instruction::LocalGet(has_cwd));
                    f.instruction(&Instruction::LocalGet(cwd_l));
                    f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                    f.instruction(&Instruction::LocalGet(cwd_l));
                    f.instruction(&Instruction::I32Load(ma(4, 2)));
                    f.instruction(&Instruction::LocalGet(ek_l));
                    f.instruction(&Instruction::LocalGet(ev_l));
                    f.instruction(&Instruction::LocalGet(er_l));
                    f.instruction(&Instruction::LocalGet(has_si));
                    f.instruction(&Instruction::LocalGet(si_l));
                    f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                    f.instruction(&Instruction::LocalGet(si_l));
                    f.instruction(&Instruction::I32Load(ma(4, 2)));
                    f.instruction(&Instruction::LocalGet(scratch.s0));
                    f.instruction(&Instruction::Call(
                        self.host_import_idx[&HostImport::HostShellRunWith],
                    ));
                }
                f.instruction(&Instruction::LocalSet(scratch.s1));

                f.instruction(&Instruction::I32Const(v_size as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(RESULT_TAG_OK as i32));
                f.instruction(&Instruction::I32Eq);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::I32Const(ok_sz as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(scratch.s1));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(ok_sz as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(ok_off0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(ok_off1, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(8, 2)));
                f.instruction(&Instruction::I32Store(ma(ok_off2, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(12, 2)));
                f.instruction(&Instruction::I32Store(ma(ok_off3, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(8, 2)));
                f.instruction(&Instruction::Else);
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(scratch.s1));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off1, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(8, 2)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            HostOp::ShellStreamSpawn => {
                let Some(d) = dst.and_then(get) else {
                    return;
                };
                let eid = aux_enum_id.expect("Result[i64, (ErrorKind, String)] enum id");
                let layout = &self.ir.enums[eid.0 as usize];
                let v_size = layout.variants[0]
                    .total_size
                    .max(layout.variants[1].total_size);
                let err_sid = match layout.variants[1].payloads[0].ty {
                    IrType::StructPtr(s) => s,
                    _ => panic!("ShellStreamSpawn err payload must be StructPtr"),
                };
                let err_layout = &self.ir.structs[err_sid.0 as usize];
                let (err_sz, err_off0, err_off1) = (
                    err_layout.total_size,
                    err_layout.fields[0].offset,
                    err_layout.fields[1].offset,
                );
                // out_slot (8B): Ok: [0]=handle:i64; Err: [0]=err_kind:i32, [4]=err_msg:StringPtr
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(8));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                let prog_l = get(args[0]).expect("shell program");
                let args_vec = get(args[1]).expect("shell args vec");
                let has_cwd = get(args[2]).expect("has_cwd");
                let cwd_l = get(args[3]).expect("cwd");
                let ek_l = get(args[4]).expect("env_keys");
                let ev_l = get(args[5]).expect("env_vals");
                let er_l = get(args[6]).expect("env_remove");
                let has_si = get(args[7]).expect("has_stdin");
                let si_l = get(args[8]).expect("stdin");
                f.instruction(&Instruction::LocalGet(prog_l));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(prog_l));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(args_vec));
                f.instruction(&Instruction::LocalGet(has_cwd));
                f.instruction(&Instruction::LocalGet(cwd_l));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(cwd_l));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(ek_l));
                f.instruction(&Instruction::LocalGet(ev_l));
                f.instruction(&Instruction::LocalGet(er_l));
                f.instruction(&Instruction::LocalGet(has_si));
                f.instruction(&Instruction::LocalGet(si_l));
                f.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
                f.instruction(&Instruction::LocalGet(si_l));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::HostShellStreamSpawn],
                ));
                f.instruction(&Instruction::LocalSet(scratch.s1));
                f.instruction(&Instruction::I32Const(v_size as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(RESULT_TAG_OK as i32));
                f.instruction(&Instruction::I32Eq);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I64Load(ma(0, 3)));
                f.instruction(&Instruction::I64Store(ma(8, 3)));
                f.instruction(&Instruction::Else);
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(scratch.s1));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(err_sz as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off0, 2)));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(err_off1, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(8, 2)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            HostOp::ShellStreamPoll => {
                let Some(d) = dst.and_then(get) else {
                    return;
                };
                let sid = aux_struct_id.expect("ShellStreamPoll struct");
                let sl = &self.ir.structs[sid.0 as usize];
                let (sz, o0, o1, o2, o3, o4, o5) = (
                    sl.total_size,
                    sl.fields[0].offset,
                    sl.fields[1].offset,
                    sl.fields[2].offset,
                    sl.fields[3].offset,
                    sl.fields[4].offset,
                    sl.fields[5].offset,
                );
                // out_slot (16B):
                //   0/1 (stdout/stderr): [0]=vec_ptr:i32
                //   2 (eof): [0]=has_code:i32, [4]=code:i32
                //   3 (err): [0]=err_kind:i32, [4]=err_msg:i32
                f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                f.instruction(&Instruction::I32Const(16));
                f.instruction(&Instruction::Call(self.rt(RT_STACK_ALLOC)));
                f.instruction(&Instruction::LocalSet(scratch.s0));
                let handle_l = get(args[0]).expect("stream handle");
                f.instruction(&Instruction::LocalGet(handle_l));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::HostShellStreamPoll],
                ));
                f.instruction(&Instruction::LocalSet(scratch.s1));
                f.instruction(&Instruction::I32Const(sz as i32));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(sz as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Store(ma(o0, 2)));
                // Zero-init all payload fields cleanly
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32Store(ma(o1, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32Store(ma(o2, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32Store(ma(o3, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(9));
                f.instruction(&Instruction::I32Store(ma(o4, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(0));
                f.instruction(&Instruction::I32Store(ma(o5, 2)));
                // Fill active fields
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(2));
                f.instruction(&Instruction::I32LtU);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(o1, 2)));
                f.instruction(&Instruction::Else);
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::I32Const(2));
                f.instruction(&Instruction::I32Eq);
                f.instruction(&Instruction::If(BlockType::Empty));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(o2, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(o3, 2)));
                f.instruction(&Instruction::Else);
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(0, 2)));
                f.instruction(&Instruction::I32Store(ma(o4, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Load(ma(4, 2)));
                f.instruction(&Instruction::I32Store(ma(o5, 2)));
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::End);
                f.instruction(&Instruction::LocalGet(scratch.s2));
                f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
            }
            HostOp::ShellStreamStop => {
                let handle_l = get(args[0]).expect("stream handle");
                f.instruction(&Instruction::LocalGet(handle_l));
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::HostShellStreamStop],
                ));
            }
            HostOp::SystemExit => {
                if self.reactor {
                    f.instruction(&Instruction::Unreachable);
                    return;
                }
                let code_l = get(args[0]).expect("system exit code");
                f.instruction(&Instruction::LocalGet(code_l));
                f.instruction(&Instruction::Call(FUNC_IDX_PROC_EXIT));
            }
            HostOp::SysArgs => {
                let Some(d) = dst.and_then(get) else {
                    return;
                };
                f.instruction(&Instruction::Call(
                    self.wasi_args_fn_idx.expect("wasi_args_fn_idx"),
                ));
                f.instruction(&Instruction::LocalSet(d));
            }
            HostOp::SysEnv => {
                let Some(d) = dst.and_then(get) else {
                    return;
                };
                let key_l = get(args[0]).expect("Sys.env key");
                let opt_eid = aux_enum_id.expect("Option[String] enum");
                f.instruction(&Instruction::LocalGet(key_l));
                f.instruction(&Instruction::Call(
                    self.wasi_env_fn_idx.expect("wasi_env_fn_idx"),
                ));
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::I32Eqz);
                f.instruction(&Instruction::If(BlockType::Empty));
                self.emit_option_none(f, opt_eid, d);
                f.instruction(&Instruction::Else);
                self.emit_option_some_from_i32_local(f, opt_eid, scratch.s0, d);
                f.instruction(&Instruction::End);
            }
            HostOp::SysCwd => {
                let Some(d) = dst.and_then(get) else {
                    return;
                };
                let res_eid = aux_enum_id.expect("Result[String, (i32, String)] enum");
                let pair_sid = aux_struct_id.expect("(i32, String) tuple struct");
                let layout = &self.ir.enums[res_eid.0 as usize];
                let ok_sz = layout.variants[RESULT_TAG_OK as usize].total_size as i32;
                let ok_off = layout.variants[RESULT_TAG_OK as usize].payloads[0].offset;
                let err_sz = layout.variants[RESULT_TAG_ERR as usize].total_size as i32;
                let err_off = layout.variants[RESULT_TAG_ERR as usize].payloads[0].offset;

                f.instruction(&Instruction::I32Const(self.str_sys_pwd_off as i32));
                f.instruction(&Instruction::Call(
                    self.wasi_env_fn_idx.expect("wasi_env_fn_idx"),
                ));
                f.instruction(&Instruction::LocalTee(scratch.s0));
                f.instruction(&Instruction::I32Eqz);
                f.instruction(&Instruction::If(BlockType::Empty));
                // Err((9i32 /* Unsupported */, "cwd is not supported on wasi"))
                f.instruction(&Instruction::I32Const(9));
                f.instruction(&Instruction::LocalSet(scratch.s1));
                f.instruction(&Instruction::I32Const(self.str_sys_cwd_err_off as i32));
                f.instruction(&Instruction::LocalSet(scratch.s2));
                self.emit_tuple2_i32(f, pair_sid, scratch.s1, scratch.s2, scratch.s0);
                f.instruction(&Instruction::I32Const(err_sz));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(RESULT_TAG_ERR as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Store(ma(err_off, 2)));
                f.instruction(&Instruction::Else);
                // Ok(pwd)
                f.instruction(&Instruction::I32Const(ok_sz));
                f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                f.instruction(&Instruction::LocalTee(d));
                f.instruction(&Instruction::I32Const(1));
                f.instruction(&Instruction::I32Store(ma(0, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::I32Const(RESULT_TAG_OK as i32));
                f.instruction(&Instruction::I32Store(ma(4, 2)));
                f.instruction(&Instruction::LocalGet(d));
                f.instruction(&Instruction::LocalGet(scratch.s0));
                f.instruction(&Instruction::I32Store(ma(ok_off, 2)));
                f.instruction(&Instruction::End);
            }
            HostOp::SysOs => {
                if let Some(d) = dst.and_then(get) {
                    f.instruction(&Instruction::I32Const(self.str_sys_os_off as i32));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            HostOp::SysArch => {
                if let Some(d) = dst.and_then(get) {
                    f.instruction(&Instruction::I32Const(self.str_sys_arch_off as i32));
                    f.instruction(&Instruction::LocalSet(d));
                }
            }
            HostOp::AsyncYield => {
                f.instruction(&Instruction::Call(
                    self.host_import_idx[&HostImport::HostAsyncYield],
                ));
            }
        }
        let _ = (OPTION_TAG_NONE, OPTION_TAG_SOME, RESULT_TAG_OK);
    }

    fn struct_has_rc_fields(&self, sid: gobln_ir::StructId) -> bool {
        self.ir
            .structs
            .get(sid.0 as usize)
            .is_some_and(|s| s.fields.iter().any(|fl| is_rc_or_inline_array(fl.ty)))
    }

    /// Emits the 7 Core Wasm Reactor ABI helper functions:
    /// `gob_init`, `gob_alloc`, `gob_free`, `gob_string_new`, `gob_string_ptr`, `gob_string_len`, `gob_drop`.
    fn emit_reactor_helper_bodies(&self, codes: &mut CodeSection) {
        let ma = |off: u64, align: u32| MemArg {
            offset: off,
            align,
            memory_index: 0,
        };

        // 1. gob_init() -> () — idempotent no-op (globals are statically initialized at instantiation).
        let mut f_init = Function::new([]);
        f_init.instruction(&Instruction::End);
        codes.function(&f_init);

        // 2. gob_alloc(size: i32, align: i32) -> i32
        //    Traps if size < 0 or align > 8. Uses RT_ALLOC (always 8-byte aligned; traps on OOM).
        let mut f_alloc = Function::new([]);
        f_alloc.instruction(&Instruction::LocalGet(0));
        f_alloc.instruction(&Instruction::I32Const(0));
        f_alloc.instruction(&Instruction::I32LtS);
        f_alloc.instruction(&Instruction::If(BlockType::Empty));
        f_alloc.instruction(&Instruction::Unreachable);
        f_alloc.instruction(&Instruction::End);
        f_alloc.instruction(&Instruction::LocalGet(1));
        f_alloc.instruction(&Instruction::I32Const(8));
        f_alloc.instruction(&Instruction::I32GtU);
        f_alloc.instruction(&Instruction::If(BlockType::Empty));
        f_alloc.instruction(&Instruction::Unreachable);
        f_alloc.instruction(&Instruction::End);
        f_alloc.instruction(&Instruction::LocalGet(0));
        f_alloc.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f_alloc.instruction(&Instruction::End);
        codes.function(&f_alloc);

        // 3. gob_free(ptr: i32, size: i32, align: i32) -> () — no-op if ptr == 0.
        let mut f_free = Function::new([]);
        f_free.instruction(&Instruction::LocalGet(0));
        f_free.instruction(&Instruction::Call(self.rt(RT_FREE)));
        f_free.instruction(&Instruction::End);
        codes.function(&f_free);

        // 4. gob_string_new(ptr: i32, len: i32) -> i32
        //    Allocates dynamic FBIP String [rc=1, len, cap=max(len,16), data_ptr] and copies UTF-8 bytes.
        //    Traps if len < 0.
        //    params: 0=ptr, 1=len; locals: 2=hdr, 3=data
        let mut f_snew = Function::new([(2, ValType::I32)]);
        f_snew.instruction(&Instruction::LocalGet(1));
        f_snew.instruction(&Instruction::I32Const(0));
        f_snew.instruction(&Instruction::I32LtS);
        f_snew.instruction(&Instruction::If(BlockType::Empty));
        f_snew.instruction(&Instruction::Unreachable);
        f_snew.instruction(&Instruction::End);
        f_snew.instruction(&Instruction::LocalGet(1));
        f_snew.instruction(&Instruction::Call(self.rt(RT_STR_WITH_CAP)));
        f_snew.instruction(&Instruction::LocalTee(2));
        f_snew.instruction(&Instruction::LocalGet(1));
        f_snew.instruction(&Instruction::I32Store(ma(4, 2)));
        f_snew.instruction(&Instruction::LocalGet(2));
        f_snew.instruction(&Instruction::I32Load(ma(12, 2)));
        f_snew.instruction(&Instruction::LocalSet(3));
        f_snew.instruction(&Instruction::LocalGet(1));
        f_snew.instruction(&Instruction::I32Const(0));
        f_snew.instruction(&Instruction::I32GtS);
        f_snew.instruction(&Instruction::If(BlockType::Empty));
        f_snew.instruction(&Instruction::LocalGet(3));
        f_snew.instruction(&Instruction::LocalGet(0));
        f_snew.instruction(&Instruction::LocalGet(1));
        f_snew.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
        f_snew.instruction(&Instruction::End);
        f_snew.instruction(&Instruction::LocalGet(2));
        f_snew.instruction(&Instruction::End);
        codes.function(&f_snew);

        // 5. gob_string_ptr(obj: i32) -> i32 — returns 0 if obj == 0, else RT_STR_DATA_PTR(obj).
        let mut f_sptr = Function::new([]);
        f_sptr.instruction(&Instruction::LocalGet(0));
        f_sptr.instruction(&Instruction::I32Eqz);
        f_sptr.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
        f_sptr.instruction(&Instruction::I32Const(0));
        f_sptr.instruction(&Instruction::Else);
        f_sptr.instruction(&Instruction::LocalGet(0));
        f_sptr.instruction(&Instruction::Call(self.rt(RT_STR_DATA_PTR)));
        f_sptr.instruction(&Instruction::End);
        f_sptr.instruction(&Instruction::End);
        codes.function(&f_sptr);

        // 6. gob_string_len(obj: i32) -> i32 — returns 0 if obj == 0, else [obj + 4].
        let mut f_slen = Function::new([]);
        f_slen.instruction(&Instruction::LocalGet(0));
        f_slen.instruction(&Instruction::I32Eqz);
        f_slen.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
        f_slen.instruction(&Instruction::I32Const(0));
        f_slen.instruction(&Instruction::Else);
        f_slen.instruction(&Instruction::LocalGet(0));
        f_slen.instruction(&Instruction::I32Load(ma(4, 2)));
        f_slen.instruction(&Instruction::End);
        f_slen.instruction(&Instruction::End);
        codes.function(&f_slen);

        // 7. gob_drop(obj: i32) -> () — Perceus RcDec for String (kind = 3; no-op for 0 or rc <= 0).
        let mut f_drop = Function::new([]);
        f_drop.instruction(&Instruction::LocalGet(0));
        f_drop.instruction(&Instruction::I32Const(3));
        f_drop.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
        f_drop.instruction(&Instruction::End);
        codes.function(&f_drop);
    }

    /// Emits a thin Reactor export shim guaranteeing uniform borrowed-`String`-arg semantics:
    /// for every `StringPtr` param whose wrapper ownership is `Owned`, retains (`rc += 1` when
    /// `ptr != 0 && rc >= 0`) before calling the wrapper so the host always drops `arg` in `finally`.
    /// For every `VecPtr` (`Vec[u8]`) param, expands the exported ABI to `(ptr: i32, len: i32)`,
    /// copies into a fresh `GobVec` (`elem_size = 1`, `meta = 0`), sets `rc = 2` if `Owned` (or `1`
    /// if borrowed), and calls `RT_RC_DEC(vec_ptr, 1)` immediately after the call returns.
    /// When the exported function returns `VecPtr` (`Vec[u8]`), copies its payload into a fresh
    /// contiguous byte buffer via `RT_ALLOC(len)`, decrements the returned vector RC, and returns
    /// packed `i64` `((out_ptr as u64) << 32) | (len as u64)` (or `0` when null/empty).
    fn emit_reactor_export_shim(&self, wrapper_fid: FuncId) -> Function {
        let ir_fn = &self.ir.functions[wrapper_fid.0 as usize];
        let is_vec_ret = ir_fn.ret_type == IrType::VecPtr;
        let vec_param_count = ir_fn
            .params
            .iter()
            .filter(|(_, ty, _)| *ty == IrType::VecPtr)
            .count() as u32;
        if !is_vec_ret && vec_param_count == 0 {
            let mut f = Function::new([]);
            let mut param_idx = 0u32;
            for &(_, ty, own) in &ir_fn.params {
                if ir_to_wasm_ty(ty).is_none() {
                    continue;
                }
                if ty == IrType::StringPtr && own == Ownership::Owned {
                    self.emit_rc_inc_i32_local(&mut f, param_idx);
                }
                param_idx += 1;
            }
            let mut arg_idx = 0u32;
            for &(_, ty, _) in &ir_fn.params {
                if ir_to_wasm_ty(ty).is_none() {
                    continue;
                }
                f.instruction(&Instruction::LocalGet(arg_idx));
                arg_idx += 1;
            }
            f.instruction(&Instruction::Call(self.user_fn(wrapper_fid)));
            f.instruction(&Instruction::End);
            return f;
        }

        enum ShimArg {
            Scalar {
                wasm_idx: u32,
                ty: IrType,
                own: Ownership,
            },
            Vec {
                ptr_idx: u32,
                len_idx: u32,
                vec_local: u32,
                own: Ownership,
            },
        }

        let mut wasm_param_count = 0u32;
        for &(_, ty, _) in &ir_fn.params {
            if ty == IrType::VecPtr {
                wasm_param_count += 2;
            } else if ir_to_wasm_ty(ty).is_some() {
                wasm_param_count += 1;
            }
        }

        let mut next_local = wasm_param_count;
        let mut next_param = 0u32;
        let mut shim_args = Vec::with_capacity(ir_fn.params.len());
        let mut input_vec_locals = Vec::with_capacity(vec_param_count as usize);
        for &(_, ty, own) in &ir_fn.params {
            if ty == IrType::VecPtr {
                let ptr_idx = next_param;
                let len_idx = next_param + 1;
                next_param += 2;
                let vec_local = next_local;
                next_local += 1;
                input_vec_locals.push(vec_local);
                shim_args.push(ShimArg::Vec {
                    ptr_idx,
                    len_idx,
                    vec_local,
                    own,
                });
            } else if ir_to_wasm_ty(ty).is_some() {
                let wasm_idx = next_param;
                next_param += 1;
                shim_args.push(ShimArg::Scalar { wasm_idx, ty, own });
            }
        }

        let mut i32_locals = vec_param_count;
        let data_tmp = if vec_param_count > 0 {
            let l = next_local;
            next_local += 1;
            i32_locals += 1;
            Some(l)
        } else {
            None
        };

        let (ret_vec_locals, scalar_ret_local, extra_scalar_decl) = if is_vec_ret {
            let base = next_local;
            i32_locals += 6;
            (Some(base), None, None)
        } else if let Some(ret_wt) = ir_to_wasm_ty(ir_fn.ret_type) {
            (None, Some(next_local), Some(ret_wt))
        } else {
            (None, None, None)
        };

        let mut local_decls: Vec<(u32, ValType)> = Vec::new();
        if i32_locals > 0 {
            local_decls.push((i32_locals, ValType::I32));
        }
        if let Some(wt) = extra_scalar_decl {
            local_decls.push((1, wt));
        }
        let mut f = Function::new(local_decls);

        // 1. Retain Owned StringPtr params and construct GobVec inputs for Vec[u8] params.
        for arg in &shim_args {
            match *arg {
                ShimArg::Scalar { wasm_idx, ty, own } => {
                    if ty == IrType::StringPtr && own == Ownership::Owned {
                        self.emit_rc_inc_i32_local(&mut f, wasm_idx);
                    }
                }
                ShimArg::Vec {
                    ptr_idx,
                    len_idx,
                    vec_local,
                    own,
                } => {
                    let dt = data_tmp.expect("data_tmp allocated when vec_param_count > 0");
                    let init_rc = if own == Ownership::Owned { 2 } else { 1 };
                    // GobVec header layout (24B): [rc(+0), len(+4), cap(+8), elem_size(+12), data_ptr(+16), meta(+20)]
                    f.instruction(&Instruction::I32Const(24));
                    f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                    f.instruction(&Instruction::LocalTee(vec_local));
                    f.instruction(&Instruction::I32Const(init_rc));
                    f.instruction(&Instruction::I32Store(ma(0, 2)));

                    f.instruction(&Instruction::LocalGet(vec_local));
                    f.instruction(&Instruction::LocalGet(len_idx));
                    f.instruction(&Instruction::I32Store(ma(4, 2)));

                    f.instruction(&Instruction::LocalGet(vec_local));
                    f.instruction(&Instruction::LocalGet(len_idx));
                    f.instruction(&Instruction::I32Store(ma(8, 2)));

                    f.instruction(&Instruction::LocalGet(vec_local));
                    f.instruction(&Instruction::I32Const(1));
                    f.instruction(&Instruction::I32Store(ma(12, 2)));

                    f.instruction(&Instruction::LocalGet(vec_local));
                    f.instruction(&Instruction::I32Const(0));
                    f.instruction(&Instruction::I32Store(ma(20, 2)));

                    f.instruction(&Instruction::LocalGet(len_idx));
                    f.instruction(&Instruction::I32Eqz);
                    f.instruction(&Instruction::If(BlockType::Empty));
                    f.instruction(&Instruction::LocalGet(vec_local));
                    f.instruction(&Instruction::I32Const(0));
                    f.instruction(&Instruction::I32Store(ma(16, 2)));
                    f.instruction(&Instruction::Else);
                    f.instruction(&Instruction::LocalGet(len_idx));
                    f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
                    f.instruction(&Instruction::LocalTee(dt));
                    f.instruction(&Instruction::LocalGet(ptr_idx));
                    f.instruction(&Instruction::LocalGet(len_idx));
                    f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
                    f.instruction(&Instruction::LocalGet(vec_local));
                    f.instruction(&Instruction::LocalGet(dt));
                    f.instruction(&Instruction::I32Store(ma(16, 2)));
                    f.instruction(&Instruction::End);
                }
            }
        }

        // 2. Forward scalar and constructed GobVec args to the internal wrapper function.
        for arg in &shim_args {
            match *arg {
                ShimArg::Scalar { wasm_idx, .. } => {
                    f.instruction(&Instruction::LocalGet(wasm_idx));
                }
                ShimArg::Vec { vec_local, .. } => {
                    f.instruction(&Instruction::LocalGet(vec_local));
                }
            }
        }
        f.instruction(&Instruction::Call(self.user_fn(wrapper_fid)));

        // 3. Save return value (if any) before dropping constructed input GobVecs.
        if let Some(base) = ret_vec_locals {
            f.instruction(&Instruction::LocalSet(base));
        } else if let Some(ret_local) = scalar_ret_local {
            f.instruction(&Instruction::LocalSet(ret_local));
        }

        // 4. Drop wrapper's reference to each constructed input GobVec (kind=1: WithDataAt16).
        for vec_local in input_vec_locals {
            f.instruction(&Instruction::LocalGet(vec_local));
            f.instruction(&Instruction::I32Const(1));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
        }

        // 5. Return scalar/unit directly, or pack Vec[u8] return value as (out_ptr << 32) | len.
        let Some(base) = ret_vec_locals else {
            if let Some(ret_local) = scalar_ret_local {
                f.instruction(&Instruction::LocalGet(ret_local));
            }
            f.instruction(&Instruction::End);
            return f;
        };

        let vec_ptr = base;
        let len = base + 1;
        let data_ptr = base + 2;
        let out_ptr = base + 3;
        let elem_sz = base + 4;
        let idx = base + 5;

        f.instruction(&Instruction::LocalGet(vec_ptr));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
        f.instruction(&Instruction::I64Const(0));
        f.instruction(&Instruction::Else);

        f.instruction(&Instruction::LocalGet(vec_ptr));
        f.instruction(&Instruction::I32Load(ma(4, 2)));
        f.instruction(&Instruction::LocalTee(len));
        f.instruction(&Instruction::I32Eqz);
        f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
        f.instruction(&Instruction::LocalGet(vec_ptr));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
        f.instruction(&Instruction::I64Const(0));
        f.instruction(&Instruction::Else);

        f.instruction(&Instruction::LocalGet(vec_ptr));
        f.instruction(&Instruction::I32Load(ma(16, 2)));
        f.instruction(&Instruction::LocalSet(data_ptr));
        f.instruction(&Instruction::LocalGet(vec_ptr));
        f.instruction(&Instruction::I32Load(ma(12, 2)));
        f.instruction(&Instruction::LocalSet(elem_sz));

        f.instruction(&Instruction::LocalGet(len));
        f.instruction(&Instruction::Call(self.rt(RT_ALLOC)));
        f.instruction(&Instruction::LocalSet(out_ptr));

        f.instruction(&Instruction::LocalGet(elem_sz));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Eq);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(out_ptr));
        f.instruction(&Instruction::LocalGet(data_ptr));
        f.instruction(&Instruction::LocalGet(len));
        f.instruction(&Instruction::Call(self.rt(RT_MEMCPY)));
        f.instruction(&Instruction::Else);
        f.instruction(&Instruction::I32Const(0));
        f.instruction(&Instruction::LocalSet(idx));
        f.instruction(&Instruction::Block(BlockType::Empty));
        f.instruction(&Instruction::Loop(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(idx));
        f.instruction(&Instruction::LocalGet(len));
        f.instruction(&Instruction::I32GeU);
        f.instruction(&Instruction::BrIf(1));
        f.instruction(&Instruction::LocalGet(out_ptr));
        f.instruction(&Instruction::LocalGet(idx));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalGet(data_ptr));
        f.instruction(&Instruction::LocalGet(idx));
        f.instruction(&Instruction::LocalGet(elem_sz));
        f.instruction(&Instruction::I32Mul);
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::I32Load8U(ma(0, 0)));
        f.instruction(&Instruction::I32Store8(ma(0, 0)));
        f.instruction(&Instruction::LocalGet(idx));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::I32Add);
        f.instruction(&Instruction::LocalSet(idx));
        f.instruction(&Instruction::Br(0));
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);

        f.instruction(&Instruction::LocalGet(vec_ptr));
        f.instruction(&Instruction::I32Const(1));
        f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));

        f.instruction(&Instruction::LocalGet(out_ptr));
        f.instruction(&Instruction::I64ExtendI32U);
        f.instruction(&Instruction::I64Const(32));
        f.instruction(&Instruction::I64Shl);
        f.instruction(&Instruction::LocalGet(len));
        f.instruction(&Instruction::I64ExtendI32U);
        f.instruction(&Instruction::I64Or);

        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
        f.instruction(&Instruction::End);
        f
    }

    fn emit_wasm_rc_dec_elem_on_stack(&self, f: &mut Function, ty: IrType) {
        if ty == IrType::FnPtr {
            f.instruction(&Instruction::I64Const(32));
            f.instruction(&Instruction::I64ShrU);
            f.instruction(&Instruction::I32WrapI64);
            f.instruction(&Instruction::I32Const(9));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
        } else if let IrType::StructPtr(sid) = ty
            && self.ir.structs[sid.0 as usize].is_closure_env
        {
            f.instruction(&Instruction::I32Const(9));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
        } else if let IrType::StructPtr(sid) = ty
            && self.struct_has_rc_fields(sid)
            && let Some(&slot) = self.vec_drop_struct_slot.get(&sid)
        {
            f.instruction(&Instruction::I32Const(slot as i32));
            f.instruction(&Instruction::CallIndirect {
                type_index: 2,
                table_index: 0,
            });
        } else if let IrType::EnumPtr(eid) = ty
            && let Some(&slot) = self.vec_drop_enum_slot.get(&eid)
        {
            f.instruction(&Instruction::I32Const(slot as i32));
            f.instruction(&Instruction::CallIndirect {
                type_index: 2,
                table_index: 0,
            });
        } else if let IrType::InlineArray(aid) = ty
            && let Some(&slot) = self.vec_drop_array_slot.get(&aid)
        {
            f.instruction(&Instruction::I32Const(slot as i32));
            f.instruction(&Instruction::CallIndirect {
                type_index: 2,
                table_index: 0,
            });
        } else if matches!(ty, IrType::InlineArray(_)) {
            f.instruction(&Instruction::I32Const(0));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
        } else if let Some(kind) = ty.rc_kind() {
            f.instruction(&Instruction::I32Const(rc_kind_to_i32(kind)));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
        }
    }

    fn emit_wasm_inline_array_drop_elems(
        &self,
        f: &mut Function,
        arr_local: u32,
        layout_id: gobln_ir::ArrayLayoutId,
        scratch: &ScratchLocals,
    ) {
        let layout = &self.ir.inline_arrays[layout_id.0 as usize];
        if layout.len == 0
            || !gobln_ir::inline_array_elem_needs_drop(layout_id, &self.ir.inline_arrays)
        {
            return;
        }
        if layout.len <= 8 || matches!(layout.elem_ty, IrType::InlineArray(_)) {
            for i in 0..layout.len {
                f.instruction(&Instruction::LocalGet(arr_local));
                emit_load(f, layout.elem_ty, 8 + i * layout.elem_size);
                self.emit_wasm_rc_dec_elem_on_stack(f, layout.elem_ty);
            }
        } else {
            f.instruction(&Instruction::I32Const(0));
            f.instruction(&Instruction::LocalSet(scratch.s0));
            f.instruction(&Instruction::Block(BlockType::Empty));
            f.instruction(&Instruction::Loop(BlockType::Empty));
            f.instruction(&Instruction::LocalGet(scratch.s0));
            f.instruction(&Instruction::I32Const(layout.len as i32));
            f.instruction(&Instruction::I32GeU);
            f.instruction(&Instruction::BrIf(1));
            f.instruction(&Instruction::LocalGet(arr_local));
            f.instruction(&Instruction::LocalGet(scratch.s0));
            f.instruction(&Instruction::I32Const(layout.elem_size as i32));
            f.instruction(&Instruction::I32Mul);
            f.instruction(&Instruction::I32Add);
            emit_load(f, layout.elem_ty, 8);
            self.emit_wasm_rc_dec_elem_on_stack(f, layout.elem_ty);
            f.instruction(&Instruction::LocalGet(scratch.s0));
            f.instruction(&Instruction::I32Const(1));
            f.instruction(&Instruction::I32Add);
            f.instruction(&Instruction::LocalSet(scratch.s0));
            f.instruction(&Instruction::Br(0));
            f.instruction(&Instruction::End);
            f.instruction(&Instruction::End);
        }
    }

    fn emit_wasm_inline_array_rc_inc_elems(
        &self,
        f: &mut Function,
        arr_local: u32,
        layout_id: gobln_ir::ArrayLayoutId,
        skip_idx_local: Option<u32>,
        scratch: &ScratchLocals,
    ) {
        let layout = &self.ir.inline_arrays[layout_id.0 as usize];
        if layout.len == 0
            || !gobln_ir::inline_array_elem_needs_drop(layout_id, &self.ir.inline_arrays)
        {
            return;
        }
        if layout.len <= 8 || matches!(layout.elem_ty, IrType::InlineArray(_)) {
            for i in 0..layout.len {
                if let Some(sk) = skip_idx_local {
                    f.instruction(&Instruction::LocalGet(sk));
                    f.instruction(&Instruction::I32Const(i as i32));
                    f.instruction(&Instruction::I32Ne);
                    f.instruction(&Instruction::If(BlockType::Empty));
                }
                f.instruction(&Instruction::LocalGet(arr_local));
                emit_load(f, layout.elem_ty, 8 + i * layout.elem_size);
                if layout.elem_ty == IrType::FnPtr {
                    f.instruction(&Instruction::I64Const(32));
                    f.instruction(&Instruction::I64ShrU);
                    f.instruction(&Instruction::I32WrapI64);
                }
                f.instruction(&Instruction::LocalSet(scratch.s2));
                self.emit_rc_inc_i32_local(f, scratch.s2);
                if skip_idx_local.is_some() {
                    f.instruction(&Instruction::End);
                }
            }
        } else {
            f.instruction(&Instruction::I32Const(0));
            f.instruction(&Instruction::LocalSet(scratch.s1));
            f.instruction(&Instruction::Block(BlockType::Empty));
            f.instruction(&Instruction::Loop(BlockType::Empty));
            f.instruction(&Instruction::LocalGet(scratch.s1));
            f.instruction(&Instruction::I32Const(layout.len as i32));
            f.instruction(&Instruction::I32GeU);
            f.instruction(&Instruction::BrIf(1));
            if let Some(sk) = skip_idx_local {
                f.instruction(&Instruction::LocalGet(scratch.s1));
                f.instruction(&Instruction::LocalGet(sk));
                f.instruction(&Instruction::I32Ne);
                f.instruction(&Instruction::If(BlockType::Empty));
            }
            f.instruction(&Instruction::LocalGet(arr_local));
            f.instruction(&Instruction::LocalGet(scratch.s1));
            f.instruction(&Instruction::I32Const(layout.elem_size as i32));
            f.instruction(&Instruction::I32Mul);
            f.instruction(&Instruction::I32Add);
            emit_load(f, layout.elem_ty, 8);
            if layout.elem_ty == IrType::FnPtr {
                f.instruction(&Instruction::I64Const(32));
                f.instruction(&Instruction::I64ShrU);
                f.instruction(&Instruction::I32WrapI64);
            }
            f.instruction(&Instruction::LocalSet(scratch.s2));
            self.emit_rc_inc_i32_local(f, scratch.s2);
            if skip_idx_local.is_some() {
                f.instruction(&Instruction::End);
            }
            f.instruction(&Instruction::LocalGet(scratch.s1));
            f.instruction(&Instruction::I32Const(1));
            f.instruction(&Instruction::I32Add);
            f.instruction(&Instruction::LocalSet(scratch.s1));
            f.instruction(&Instruction::Br(0));
            f.instruction(&Instruction::End);
            f.instruction(&Instruction::End);
        }
    }

    fn emit_wasm_rc_dec_ptr(
        &self,
        f: &mut Function,
        ptr_local: u32,
        ty: IrType,
        scratch: &ScratchLocals,
        depth: usize,
    ) {
        let ma = |off: u64, align: u32| MemArg {
            offset: off,
            align,
            memory_index: 0,
        };
        if ty == IrType::FnPtr {
            f.instruction(&Instruction::LocalGet(ptr_local));
            f.instruction(&Instruction::I64Const(32));
            f.instruction(&Instruction::I64ShrU);
            f.instruction(&Instruction::I32WrapI64);
            f.instruction(&Instruction::I32Const(9));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
            return;
        }
        if let IrType::StructPtr(sid) = ty
            && self.ir.structs[sid.0 as usize].is_closure_env
        {
            f.instruction(&Instruction::LocalGet(ptr_local));
            f.instruction(&Instruction::I32Const(9));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
            return;
        }
        if let IrType::StructPtr(sid) = ty
            && self.struct_has_rc_fields(sid)
            && depth < 3
        {
            let cur_p = match depth {
                0 => scratch.s0,
                1 => scratch.s1,
                _ => scratch.s2,
            };
            f.instruction(&Instruction::LocalGet(ptr_local));
            f.instruction(&Instruction::LocalTee(cur_p));
            f.instruction(&Instruction::If(BlockType::Empty));
            // When rc == 1, recursively decrement heap-RC fields before `RT_RC_DEC(cur_p, 0)` frees `cur_p`
            // and updates telemetry (`GLOBAL_LIVE_ALLOCS`).
            f.instruction(&Instruction::LocalGet(cur_p));
            f.instruction(&Instruction::I32Load(ma(0, 2)));
            f.instruction(&Instruction::I32Const(1));
            f.instruction(&Instruction::I32Eq);
            f.instruction(&Instruction::If(BlockType::Empty));
            let fields: Vec<(u32, IrType)> = self.ir.structs[sid.0 as usize]
                .fields
                .iter()
                .filter(|fl| is_rc_or_inline_array(fl.ty))
                .map(|fl| (fl.offset, fl.ty))
                .collect();
            for (off, fty) in fields {
                if fty == IrType::FnPtr {
                    f.instruction(&Instruction::LocalGet(cur_p));
                    f.instruction(&Instruction::I32Load(ma((off + 4) as u64, 2)));
                    f.instruction(&Instruction::I32Const(9));
                    f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
                } else if let IrType::StructPtr(child_sid) = fty
                    && self.ir.structs[child_sid.0 as usize].is_closure_env
                {
                    f.instruction(&Instruction::LocalGet(cur_p));
                    f.instruction(&Instruction::I32Load(ma(off as u64, 2)));
                    f.instruction(&Instruction::I32Const(9));
                    f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
                } else if let IrType::StructPtr(child_sid) = fty
                    && self.struct_has_rc_fields(child_sid)
                    && depth + 1 < 3
                {
                    let next_p = match depth + 1 {
                        1 => scratch.s1,
                        _ => scratch.s2,
                    };
                    f.instruction(&Instruction::LocalGet(cur_p));
                    f.instruction(&Instruction::I32Load(ma(off as u64, 2)));
                    f.instruction(&Instruction::LocalSet(next_p));
                    self.emit_wasm_rc_dec_ptr(f, next_p, fty, scratch, depth + 1);
                } else if let IrType::StructPtr(child_sid) = fty
                    && let Some(&slot) = self.vec_drop_struct_slot.get(&child_sid)
                {
                    f.instruction(&Instruction::LocalGet(cur_p));
                    f.instruction(&Instruction::I32Load(ma(off as u64, 2)));
                    f.instruction(&Instruction::I32Const(slot as i32));
                    f.instruction(&Instruction::CallIndirect {
                        type_index: 2,
                        table_index: 0,
                    });
                } else if let IrType::EnumPtr(child_eid) = fty
                    && let Some(&slot) = self.vec_drop_enum_slot.get(&child_eid)
                {
                    f.instruction(&Instruction::LocalGet(cur_p));
                    f.instruction(&Instruction::I32Load(ma(off as u64, 2)));
                    f.instruction(&Instruction::I32Const(slot as i32));
                    f.instruction(&Instruction::CallIndirect {
                        type_index: 2,
                        table_index: 0,
                    });
                } else if let IrType::InlineArray(child_aid) = fty
                    && let Some(&slot) = self.vec_drop_array_slot.get(&child_aid)
                {
                    f.instruction(&Instruction::LocalGet(cur_p));
                    f.instruction(&Instruction::I32Load(ma(off as u64, 2)));
                    f.instruction(&Instruction::I32Const(slot as i32));
                    f.instruction(&Instruction::CallIndirect {
                        type_index: 2,
                        table_index: 0,
                    });
                } else if matches!(fty, IrType::InlineArray(_)) {
                    f.instruction(&Instruction::LocalGet(cur_p));
                    f.instruction(&Instruction::I32Load(ma(off as u64, 2)));
                    f.instruction(&Instruction::I32Const(0));
                    f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
                } else if let Some(kind) = fty.rc_kind() {
                    f.instruction(&Instruction::LocalGet(cur_p));
                    f.instruction(&Instruction::I32Load(ma(off as u64, 2)));
                    f.instruction(&Instruction::I32Const(rc_kind_to_i32(kind)));
                    f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
                }
            }
            f.instruction(&Instruction::End);
            f.instruction(&Instruction::LocalGet(cur_p));
            f.instruction(&Instruction::I32Const(0));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
            f.instruction(&Instruction::End);
        } else if let IrType::StructPtr(sid) = ty
            && let Some(&slot) = self.vec_drop_struct_slot.get(&sid)
        {
            f.instruction(&Instruction::LocalGet(ptr_local));
            f.instruction(&Instruction::I32Const(slot as i32));
            f.instruction(&Instruction::CallIndirect {
                type_index: 2,
                table_index: 0,
            });
        } else if let IrType::EnumPtr(eid) = ty
            && let Some(&slot) = self.vec_drop_enum_slot.get(&eid)
        {
            f.instruction(&Instruction::LocalGet(ptr_local));
            f.instruction(&Instruction::I32Const(slot as i32));
            f.instruction(&Instruction::CallIndirect {
                type_index: 2,
                table_index: 0,
            });
        } else if let IrType::InlineArray(aid) = ty
            && let Some(&slot) = self.vec_drop_array_slot.get(&aid)
        {
            f.instruction(&Instruction::LocalGet(ptr_local));
            f.instruction(&Instruction::I32Const(slot as i32));
            f.instruction(&Instruction::CallIndirect {
                type_index: 2,
                table_index: 0,
            });
        } else if matches!(ty, IrType::InlineArray(_)) {
            f.instruction(&Instruction::LocalGet(ptr_local));
            f.instruction(&Instruction::I32Const(0));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
        } else if let Some(kind) = ty.rc_kind() {
            f.instruction(&Instruction::LocalGet(ptr_local));
            f.instruction(&Instruction::I32Const(rc_kind_to_i32(kind)));
            f.instruction(&Instruction::Call(self.rt(RT_RC_DEC)));
        }
    }
}

#[inline]
fn is_rc_or_inline_array(ty: IrType) -> bool {
    ty.is_heap_rc() || matches!(ty, IrType::InlineArray(_))
}

fn block_succs(term: &Terminator) -> Vec<gobln_ir::BlockId> {
    match term {
        Terminator::Jump { target } => vec![*target],
        Terminator::Branch {
            then_bb, else_bb, ..
        } => vec![*then_bb, *else_bb],
        Terminator::Switch { cases, default, .. } => {
            let mut out = Vec::with_capacity(cases.len() + 1);
            for &(_, bb) in cases {
                out.push(bb);
            }
            out.push(*default);
            out
        }
        Terminator::Return { .. }
        | Terminator::ReturnMulti { .. }
        | Terminator::Trap { .. }
        | Terminator::Unreachable => vec![],
    }
}

fn inst_def_for_hoist(inst: &IrInst) -> Option<LocalId> {
    match inst {
        IrInst::ConstI32 { dst, .. }
        | IrInst::ConstI64 { dst, .. }
        | IrInst::ConstU8 { dst, .. }
        | IrInst::ConstU16 { dst, .. }
        | IrInst::ConstU32 { dst, .. }
        | IrInst::ConstU64 { dst, .. }
        | IrInst::ConstUsize { dst, .. }
        | IrInst::ConstF32 { dst, .. }
        | IrInst::ConstF64 { dst, .. }
        | IrInst::ConstBool { dst, .. }
        | IrInst::ConstStr { dst, .. }
        | IrInst::Copy { dst, .. }
        | IrInst::BinOp { dst, .. }
        | IrInst::UnOp { dst, .. }
        | IrInst::StructNew { dst, .. }
        | IrInst::StructGet { dst, .. }
        | IrInst::EnumNew { dst, .. }
        | IrInst::EnumTag { dst, .. }
        | IrInst::EnumPayloadGet { dst, .. }
        | IrInst::InlineArrayNew { dst, .. }
        | IrInst::InlineArrayGetConst { dst, .. }
        | IrInst::InlineArrayGetDyn { dst, .. }
        | IrInst::InlineArraySet { dst, .. }
        | IrInst::InlineArrayFromVec { dst, .. }
        | IrInst::VecNew { dst, .. }
        | IrInst::VecWithCapacity { dst, .. }
        | IrInst::VecRepeatByte { dst, .. }
        | IrInst::VecFromElems { dst, .. }
        | IrInst::VecFromInlineArray { dst, .. }
        | IrInst::VecLen { dst, .. }
        | IrInst::VecGetRaw { dst, .. }
        | IrInst::VecDataPtr { dst, .. }
        | IrInst::VecGetUnchecked { dst, .. }
        | IrInst::VecFieldGet { dst, .. }
        | IrInst::VecGetOpt { dst, .. }
        | IrInst::VecPush { dst, .. }
        | IrInst::VecSet { dst, .. }
        | IrInst::VecSetUnchecked { dst, .. }
        | IrInst::VecSetFields { dst, .. }
        | IrInst::VecReverse { dst, .. }
        | IrInst::VecEnsureUnique { dst, .. }
        | IrInst::VecSwap { dst, .. }
        | IrInst::VecAppend { dst, .. }
        | IrInst::VecTruncate { dst, .. }
        | IrInst::VecPop { dst, .. }
        | IrInst::SliceFromVec { dst, .. }
        | IrInst::SliceFromSlice { dst, .. }
        | IrInst::SliceLen { dst, .. }
        | IrInst::SliceGetRaw { dst, .. }
        | IrInst::SliceFieldGet { dst, .. }
        | IrInst::SliceGetOpt { dst, .. }
        | IrInst::SliceToVec { dst, .. }
        | IrInst::SliceViewAlloc { dst }
        | IrInst::FfiOutPtr { dst, .. }
        | IrInst::DequeNew { dst, .. }
        | IrInst::DequePush { dst, .. }
        | IrInst::DequePop { dst, .. }
        | IrInst::DequeLen { dst, .. }
        | IrInst::DequeGetRaw { dst, .. }
        | IrInst::DequeGetOpt { dst, .. }
        | IrInst::MapNew { dst, .. }
        | IrInst::MapLen { dst, .. }
        | IrInst::MapInsert { dst, .. }
        | IrInst::MapGet { dst, .. }
        | IrInst::MapContains { dst, .. }
        | IrInst::MapRemove { dst, .. }
        | IrInst::MapKeys { dst, .. }
        | IrInst::MapValues { dst, .. }
        | IrInst::MapUsedEntries { dst, .. }
        | IrInst::MapEntryLive { dst, .. }
        | IrInst::MapEntryKey { dst, .. }
        | IrInst::MapEntryVal { dst, .. }
        | IrInst::SortedMapNew { dst, .. }
        | IrInst::SortedMapLen { dst, .. }
        | IrInst::SortedMapInsert { dst, .. }
        | IrInst::SortedMapGet { dst, .. }
        | IrInst::SortedMapMinKey { dst, .. }
        | IrInst::SortedMapKeys { dst, .. }
        | IrInst::HeapNew { dst, .. }
        | IrInst::HeapPush { dst, .. }
        | IrInst::HeapPop { dst, .. }
        | IrInst::HeapLen { dst, .. }
        | IrInst::GridNew { dst, .. }
        | IrInst::GridWidth { dst, .. }
        | IrInst::GridHeight { dst, .. }
        | IrInst::GridGet { dst, .. }
        | IrInst::GridGetRaw { dst, .. }
        | IrInst::GridSet { dst, .. }
        | IrInst::BitSetNew { dst }
        | IrInst::BitSetInsert { dst, .. }
        | IrInst::BitSetRemove { dst, .. }
        | IrInst::BitSetContains { dst, .. }
        | IrInst::BitSetLen { dst, .. }
        | IrInst::SoaNew { dst, .. }
        | IrInst::SoaWithCapacity { dst, .. }
        | IrInst::SoaLen { dst, .. }
        | IrInst::SoaPush { dst, .. }
        | IrInst::SoaSwapRemove { dst, .. }
        | IrInst::SoaColGet { dst, .. }
        | IrInst::SoaColSet { dst, .. }
        | IrInst::SoaMapCol { dst, .. }
        | IrInst::SoaFusedMapCol { dst, .. }
        | IrInst::SoaFusedFold { dst, .. }
        | IrInst::SoaColLoad { dst, .. }
        | IrInst::IndexAddNuw { dst, .. }
        | IrInst::Fma { dst, .. }
        | IrInst::Select { dst, .. }
        | IrInst::RsqrtApprox { dst, .. }
        | IrInst::DictNew { dst, .. }
        | IrInst::EffectDictNew { dst, .. }
        | IrInst::FnMake { dst, .. }
        | IrInst::ClosureMake { dst, .. }
        | IrInst::RcIsUnique { dst, .. } => Some(*dst),
        IrInst::Call { dst, .. }
        | IrInst::CallIndirect { dst, .. }
        | IrInst::DictCall { dst, .. }
        | IrInst::EffectCall { dst, .. }
        | IrInst::HostCall { dst, .. }
        | IrInst::ExternCall { dst, .. } => *dst,
        _ => None,
    }
}

fn inst_uses_for_hoist(inst: &IrInst) -> Vec<LocalId> {
    match inst {
        IrInst::Copy { src, .. } => vec![*src],
        IrInst::InlineArrayNew { elems, .. } => elems.clone(),
        IrInst::InlineArrayGetConst { base, .. } => vec![*base],
        IrInst::InlineArrayGetDyn { base, index, .. } => vec![*base, *index],
        IrInst::InlineArraySet {
            base, index, value, ..
        } => vec![*base, *index, *value],
        IrInst::InlineArrayFromVec { vec, .. } => vec![*vec],
        IrInst::InlineArrayDropElems { arr, .. } => vec![*arr],
        IrInst::VecFromInlineArray { arr, .. } => vec![*arr],
        IrInst::VecRepeatByte { val, count, .. } => vec![*val, *count],
        IrInst::StructNew { fields, .. } => fields.clone(),
        IrInst::StructGet { base, .. } => vec![*base],
        IrInst::StructSetInPlace { base, value, .. } => vec![*base, *value],
        IrInst::EnumNew { payloads, .. } => payloads.clone(),
        IrInst::EnumTag { base, .. } | IrInst::EnumPayloadGet { base, .. } => vec![*base],
        IrInst::Call { args, .. }
        | IrInst::CallMulti { args, .. }
        | IrInst::CallIndirect { args, .. }
        | IrInst::DictCall { args, .. }
        | IrInst::EffectCall { args, .. }
        | IrInst::HostCall { args, .. }
        | IrInst::ExternCall { args, .. } => args.clone(),
        IrInst::VecPush { vec, val, .. } => vec![*vec, *val],
        IrInst::VecSet {
            vec, index, val, ..
        } => vec![*vec, *index, *val],
        IrInst::VecSetUnchecked {
            vec,
            data_ptr,
            index,
            val,
            ..
        } => vec![*vec, *data_ptr, *index, *val],
        IrInst::VecDataPtr { vec, .. } => vec![*vec],
        IrInst::VecGetUnchecked {
            vec,
            data_ptr,
            index,
            ..
        } => vec![*vec, *data_ptr, *index],
        IrInst::VecGetRaw { vec, index, .. } | IrInst::VecGetOpt { vec, index, .. } => {
            vec![*vec, *index]
        }
        IrInst::VecAppend { xs, ys, .. } => vec![*xs, *ys],
        IrInst::RcInc { ptr } | IrInst::RcDec { ptr, .. } => vec![*ptr],
        _ => vec![],
    }
}

fn term_uses_for_hoist(term: &Terminator) -> Vec<LocalId> {
    match term {
        Terminator::Branch { cond, .. } => vec![*cond],
        Terminator::Switch { scrutinee, .. } => vec![*scrutinee],
        Terminator::Return { value: Some(v) } => vec![*v],
        Terminator::ReturnMulti { values } => values.clone(),
        _ => vec![],
    }
}

fn can_reclaim_shadow_stack(_ret_ty: IrType) -> bool {
    // Option B1 heap RC-promotes all escaping `InlineArray`s and `array.from_vec` results,
    // so no shadow-stack pointer ever escapes a function frame.
    true
}

/// Conservatively returns `true` if `ir_fn` can invoke `RT_STACK_ALLOC` directly.
/// Callees that allocate on the shadow stack save/restore `GLOBAL_STACK_PTR` themselves.
fn fn_uses_shadow_stack(ir_fn: &IrFunction, has_hoisted_arr_defs: bool) -> bool {
    if has_hoisted_arr_defs {
        return true;
    }
    for bb in &ir_fn.blocks {
        for inst in &bb.insts {
            if matches!(
                inst,
                IrInst::InlineArrayNew { heap: false, .. }
                    | IrInst::InlineArraySet { heap: false, .. }
                    | IrInst::StringParseFloat { .. }
                    | IrInst::FromStrPrim { .. }
                    | IrInst::SliceViewAlloc { .. }
                    | IrInst::FfiOutPtr { .. }
                    | IrInst::BigIntToI64 { .. }
                    | IrInst::BigIntToU64 { .. }
                    | IrInst::BigIntParseRadix { .. }
                    | IrInst::RegexCompile { .. }
                    | IrInst::RegexFind { .. }
                    | IrInst::RegexCapturesAllFlat { .. }
                    | IrInst::HostCall { .. }
            ) {
                return true;
            }
        }
    }
    false
}

fn compute_local_def_counts(ir_fn: &IrFunction) -> HashMap<LocalId, usize> {
    let mut counts: HashMap<LocalId, usize> = HashMap::new();
    for bb in &ir_fn.blocks {
        for inst in &bb.insts {
            for d in gobln_ir::effects::inst_defs(inst) {
                *counts.entry(d).or_insert(0) += 1;
            }
        }
    }
    counts
}

fn rc_kind_to_i32(kind: RcKind) -> i32 {
    match kind {
        RcKind::Simple | RcKind::ManagedPtr => 0,
        RcKind::WithDataAt16 | RcKind::BigInt => 1,
        RcKind::Regex => 12,
        RcKind::WithDataAt20 => 2,
        RcKind::WithDataAt12 => 3,
        RcKind::Map => 4,
        RcKind::EffectDict => 5,
        RcKind::Slice => 7,
        RcKind::ClosureEnv => 9,
        RcKind::SortedMap => 10,
        RcKind::Grid => 11,
        RcKind::SoaVec => 13,
    }
}

fn emit_pack_to_i64_top(f: &mut Function, ty: IrType) {
    match ty {
        IrType::Unit => {
            f.instruction(&Instruction::I64Const(0));
        }
        IrType::I64 | IrType::U64 | IrType::FnPtr => {}
        IrType::F64 => {
            f.instruction(&Instruction::I64ReinterpretF64);
        }
        IrType::F32 => {
            f.instruction(&Instruction::I32ReinterpretF32);
            f.instruction(&Instruction::I64ExtendI32U);
        }
        _ => {
            f.instruction(&Instruction::I64ExtendI32U);
        }
    }
}

fn ir_to_wasm_ty(ty: IrType) -> Option<ValType> {
    match ty {
        IrType::Unit => None,
        IrType::I64 | IrType::U64 | IrType::Usize | IrType::FnPtr => Some(ValType::I64),
        IrType::I32
        | IrType::U8
        | IrType::U16
        | IrType::U32
        | IrType::Bool
        | IrType::StringPtr
        | IrType::StructPtr(_)
        | IrType::EnumPtr(_)
        | IrType::EnumScalar(_)
        | IrType::InlineArray(_)
        | IrType::VecPtr
        | IrType::SlicePtr
        | IrType::DequePtr
        | IrType::MapPtr
        | IrType::SortedMapPtr
        | IrType::HeapPtr
        | IrType::GridPtr
        | IrType::SoaVecPtr
        | IrType::SoaColPtr
        | IrType::BitSetPtr
        | IrType::DictPtr
        | IrType::EffectDictPtr
        | IrType::RawPtr
        | IrType::OutBufPtr
        | IrType::ManagedPtr
        | IrType::BigIntPtr
        | IrType::RegexPtr
        | IrType::SqlitePtr
        | IrType::PgPtr
        | IrType::HobPtr => Some(ValType::I32),
        IrType::F32 => Some(ValType::F32),
        IrType::F64 => Some(ValType::F64),
    }
}

fn mem_arg(offset: u32, align: u32) -> MemArg {
    MemArg {
        offset: offset as u64,
        align,
        memory_index: 0,
    }
}

fn emit_index_as_i32(f: &mut Function, idx_local: u32, index_ty: IrType) {
    f.instruction(&Instruction::LocalGet(idx_local));
    if matches!(index_ty, IrType::I64 | IrType::U64 | IrType::Usize) {
        f.instruction(&Instruction::I32WrapI64);
    }
}

fn emit_local_as_i32(f: &mut Function, ir_fn: &IrFunction, local_map: &[Option<u32>], id: LocalId) {
    let wl = local_map[id.0 as usize].expect("i32/i64 index local");
    let ty = ir_fn.locals[id.0 as usize];
    emit_index_as_i32(f, wl, ty);
}

fn emit_pack_to_i64(f: &mut Function, local: Option<u32>, ty: IrType, signed_i32: bool) {
    let Some(wl) = local else {
        f.instruction(&Instruction::I64Const(0));
        return;
    };
    f.instruction(&Instruction::LocalGet(wl));
    match ty {
        IrType::Unit => {
            f.instruction(&Instruction::I64Const(0));
        }
        IrType::I64 | IrType::U64 | IrType::Usize | IrType::FnPtr => {}
        IrType::F64 => {
            f.instruction(&Instruction::I64ReinterpretF64);
        }
        IrType::F32 => {
            f.instruction(&Instruction::I32ReinterpretF32);
            f.instruction(&Instruction::I64ExtendI32U);
        }
        IrType::I32 if signed_i32 => {
            f.instruction(&Instruction::I64ExtendI32S);
        }
        _ => {
            f.instruction(&Instruction::I64ExtendI32U);
        }
    }
}

fn emit_unpack_from_i64(f: &mut Function, ty: IrType) {
    match ty {
        IrType::Unit => {
            f.instruction(&Instruction::Drop);
        }
        IrType::I64 | IrType::U64 | IrType::Usize | IrType::FnPtr => {}
        IrType::F64 => {
            f.instruction(&Instruction::F64ReinterpretI64);
        }
        IrType::F32 => {
            f.instruction(&Instruction::I32WrapI64);
            f.instruction(&Instruction::F32ReinterpretI32);
        }
        _ => {
            f.instruction(&Instruction::I32WrapI64);
        }
    }
}

/// Loads a value of `ty` from address on top of stack and packs it into `i64`.
fn emit_load_packed_i64(f: &mut Function, ty: IrType) {
    match ty {
        IrType::Unit => {
            f.instruction(&Instruction::Drop);
            f.instruction(&Instruction::I64Const(0));
        }
        IrType::I64 | IrType::U64 | IrType::Usize | IrType::FnPtr => {
            f.instruction(&Instruction::I64Load(mem_arg(0, 3)));
        }
        IrType::F64 => {
            f.instruction(&Instruction::F64Load(mem_arg(0, 3)));
            f.instruction(&Instruction::I64ReinterpretF64);
        }
        IrType::F32 => {
            f.instruction(&Instruction::F32Load(mem_arg(0, 2)));
            f.instruction(&Instruction::I32ReinterpretF32);
            f.instruction(&Instruction::I64ExtendI32U);
        }
        IrType::U8 => {
            f.instruction(&Instruction::I32Load8U(mem_arg(0, 0)));
            f.instruction(&Instruction::I64ExtendI32U);
        }
        _ => {
            f.instruction(&Instruction::I32Load(mem_arg(0, 2)));
            f.instruction(&Instruction::I64ExtendI32U);
        }
    }
}

fn wasm_pod_matches_boxed(sl: &gobln_ir::StructLayout) -> bool {
    !sl.fields
        .iter()
        .any(|f| matches!(f.ty, IrType::U8 | IrType::U16 | IrType::Usize))
}

fn emit_wasm_pod_store_field(f: &mut Function, ty: IrType, offset: u32) {
    match ty {
        IrType::U8 => {
            f.instruction(&Instruction::I32Store8(mem_arg(offset, 0)));
        }
        IrType::U16 => {
            f.instruction(&Instruction::I32Store16(mem_arg(offset, 1)));
        }
        IrType::I32 | IrType::U32 | IrType::Bool | IrType::EnumScalar(_) => {
            f.instruction(&Instruction::I32Store(mem_arg(offset, 2)));
        }
        IrType::Usize => {
            f.instruction(&Instruction::I32WrapI64);
            f.instruction(&Instruction::I32Store(mem_arg(offset, 2)));
        }
        IrType::F32 => {
            f.instruction(&Instruction::F32Store(mem_arg(offset, 2)));
        }
        IrType::I64 | IrType::U64 => {
            f.instruction(&Instruction::I64Store(mem_arg(offset, 3)));
        }
        IrType::F64 => {
            f.instruction(&Instruction::F64Store(mem_arg(offset, 3)));
        }
        _ => panic!("unexpected non-POD field type in emit_wasm_pod_store_field: {ty:?}"),
    }
}

fn emit_wasm_pod_load_field(f: &mut Function, ty: IrType, offset: u32) {
    match ty {
        IrType::U8 => {
            f.instruction(&Instruction::I32Load8U(mem_arg(offset, 0)));
        }
        IrType::U16 => {
            f.instruction(&Instruction::I32Load16U(mem_arg(offset, 1)));
        }
        IrType::I32 | IrType::U32 | IrType::Bool | IrType::EnumScalar(_) => {
            f.instruction(&Instruction::I32Load(mem_arg(offset, 2)));
        }
        IrType::Usize => {
            f.instruction(&Instruction::I32Load(mem_arg(offset, 2)));
            f.instruction(&Instruction::I64ExtendI32U);
        }
        IrType::F32 => {
            f.instruction(&Instruction::F32Load(mem_arg(offset, 2)));
        }
        IrType::I64 | IrType::U64 => {
            f.instruction(&Instruction::I64Load(mem_arg(offset, 3)));
        }
        IrType::F64 => {
            f.instruction(&Instruction::F64Load(mem_arg(offset, 3)));
        }
        _ => panic!("unexpected non-POD field type in emit_wasm_pod_load_field: {ty:?}"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StaticVecScalarWidth {
    OneByte,
    FourBytes,
    EightBytes,
}

impl StaticVecScalarWidth {
    fn shift(self) -> u32 {
        match self {
            Self::OneByte => 0,
            Self::FourBytes => 2,
            Self::EightBytes => 3,
        }
    }
}

/// Returns the container element byte size: `1 B` for `U8`, otherwise floored at `4 B`.
/// `Grid`, `Map`, and `Set` intentionally keep `.max(4)`.
fn wasm_container_elem_size(ty: IrType) -> u32 {
    if ty == IrType::U8 {
        1
    } else {
        ty.storage_size().max(4)
    }
}

/// Returns a static shift width strictly for unambiguous non-RC scalar primitives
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

fn emit_store(f: &mut Function, ty: IrType, offset: u32) {
    match ty {
        IrType::Unit => {}
        IrType::U8 => {
            f.instruction(&Instruction::I32Store8(mem_arg(offset, 0)));
        }
        IrType::I64 | IrType::U64 | IrType::Usize | IrType::FnPtr => {
            f.instruction(&Instruction::I64Store(mem_arg(offset, 3)));
        }
        IrType::F32 => {
            f.instruction(&Instruction::F32Store(mem_arg(offset, 2)));
        }
        IrType::F64 => {
            f.instruction(&Instruction::F64Store(mem_arg(offset, 3)));
        }
        IrType::I32
        | IrType::U16
        | IrType::U32
        | IrType::Bool
        | IrType::StringPtr
        | IrType::StructPtr(_)
        | IrType::EnumPtr(_)
        | IrType::EnumScalar(_)
        | IrType::InlineArray(_)
        | IrType::VecPtr
        | IrType::SlicePtr
        | IrType::DequePtr
        | IrType::MapPtr
        | IrType::SortedMapPtr
        | IrType::HeapPtr
        | IrType::GridPtr
        | IrType::SoaVecPtr
        | IrType::SoaColPtr
        | IrType::BitSetPtr
        | IrType::DictPtr
        | IrType::EffectDictPtr
        | IrType::RawPtr
        | IrType::OutBufPtr
        | IrType::ManagedPtr
        | IrType::BigIntPtr
        | IrType::RegexPtr
        | IrType::SqlitePtr
        | IrType::PgPtr
        | IrType::HobPtr => {
            f.instruction(&Instruction::I32Store(mem_arg(offset, 2)));
        }
    }
}

fn emit_load(f: &mut Function, ty: IrType, offset: u32) {
    match ty {
        IrType::Unit => {}
        IrType::U8 => {
            f.instruction(&Instruction::I32Load8U(mem_arg(offset, 0)));
        }
        IrType::I64 | IrType::U64 | IrType::Usize | IrType::FnPtr => {
            f.instruction(&Instruction::I64Load(mem_arg(offset, 3)));
        }
        IrType::F32 => {
            f.instruction(&Instruction::F32Load(mem_arg(offset, 2)));
        }
        IrType::F64 => {
            f.instruction(&Instruction::F64Load(mem_arg(offset, 3)));
        }
        IrType::I32
        | IrType::U16
        | IrType::U32
        | IrType::Bool
        | IrType::StringPtr
        | IrType::StructPtr(_)
        | IrType::EnumPtr(_)
        | IrType::EnumScalar(_)
        | IrType::InlineArray(_)
        | IrType::VecPtr
        | IrType::SlicePtr
        | IrType::DequePtr
        | IrType::MapPtr
        | IrType::SortedMapPtr
        | IrType::HeapPtr
        | IrType::GridPtr
        | IrType::SoaVecPtr
        | IrType::SoaColPtr
        | IrType::BitSetPtr
        | IrType::DictPtr
        | IrType::EffectDictPtr
        | IrType::RawPtr
        | IrType::OutBufPtr
        | IrType::ManagedPtr
        | IrType::BigIntPtr
        | IrType::RegexPtr
        | IrType::SqlitePtr
        | IrType::PgPtr
        | IrType::HobPtr => {
            f.instruction(&Instruction::I32Load(mem_arg(offset, 2)));
        }
    }
}

/// Emits WASI Preview 1 `_start() -> ()` invoking `main` and passing its exit code to `proc_exit`.
fn emit_start_fn(main_fn_idx: u32, main_ret: IrType) -> Function {
    let mut f = Function::new([]);
    f.instruction(&Instruction::Call(main_fn_idx));
    match main_ret {
        IrType::Unit => {
            f.instruction(&Instruction::I32Const(0));
        }
        IrType::I64 | IrType::U64 | IrType::Usize => {
            f.instruction(&Instruction::I32WrapI64);
        }
        IrType::I32
        | IrType::U8
        | IrType::U16
        | IrType::U32
        | IrType::Bool
        | IrType::EnumScalar(_) => {}
        IrType::F32 => {
            f.instruction(&Instruction::I32TruncF32S);
        }
        IrType::F64 => {
            f.instruction(&Instruction::I32TruncF64S);
        }
        _ => {
            f.instruction(&Instruction::Drop);
            f.instruction(&Instruction::I32Const(0));
        }
    }
    f.instruction(&Instruction::Call(FUNC_IDX_PROC_EXIT));
    f.instruction(&Instruction::End);
    f
}
