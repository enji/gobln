use wasm_encoder::{
    BlockType, CodeSection, Function, FunctionSection, Instruction, MemArg, TypeSection, ValType,
};

use crate::math_rt;

pub const GLOBAL_HEAP_PTR: u32 = 0;
pub const GLOBAL_FREE_LIST: u32 = 1;
pub const GLOBAL_STACK_PTR: u32 = 2;
pub const GLOBAL_ALLOC_COUNT: u32 = 3;
pub const GLOBAL_LIVE_ALLOCS: u32 = 4;

pub const FUNC_IDX_PROC_EXIT: u32 = 0;
pub const RT_ALLOC: u32 = 1;
pub const RT_FREE: u32 = 2;
pub const RT_STACK_ALLOC: u32 = 3;
pub const RT_MEMCPY: u32 = 4;
pub const RT_RC_DEC: u32 = 5;
pub const RT_STR_EQ: u32 = 6;
pub const RT_STR_CONCAT: u32 = 7;
pub const RT_HASH_KEY: u32 = 8;
pub const RT_KEY_EQ: u32 = 9;
pub const RT_VEC_NEW: u32 = 10;
pub const RT_VEC_ENSURE_UNIQUE: u32 = 11;
pub const RT_VEC_PUSH64: u32 = 12;
pub const RT_VEC_SET64: u32 = 13;
pub const RT_DEQUE_NEW: u32 = 14;
pub const RT_DEQUE_ENSURE_UNIQUE: u32 = 15;
pub const RT_DEQUE_PUSH64: u32 = 16;
pub const RT_MAP_NEW: u32 = 17;
pub const RT_MAP_CLONE_OR_UNIQUE: u32 = 18;
pub const RT_MAP_REHASH: u32 = 19;
pub const RT_MAP_FIND_SLOT: u32 = 20;
pub const RT_MAP_INSERT: u32 = 21;
pub const RT_MAP_REMOVE: u32 = 22;
pub const RT_MAP_KEYS_OR_VALS: u32 = 23;
pub const RT_SMAP_NEW: u32 = 24;
pub const RT_SMAP_BSEARCH: u32 = 25;
pub const RT_SMAP_INSERT: u32 = 26;
pub const RT_HEAP_PUSH: u32 = 27;
pub const RT_HEAP_POP_INPLACE: u32 = 28;
pub const RT_GRID_NEW: u32 = 29;
pub const RT_GRID_SET: u32 = 30;
pub const RT_BITSET_NEW: u32 = 31;
pub const RT_BITSET_MUTATE: u32 = 32;
pub const RT_BITSET_CONTAINS: u32 = 33;
pub const RT_GET_ALLOC_COUNT: u32 = 34;
pub const RT_GET_LIVE_ALLOCS: u32 = 35;
pub const RT_STR_DATA_PTR: u32 = 36;
pub const RT_STR_WITH_CAP: u32 = 37;
pub const RT_STR_APPEND: u32 = 38;
pub const RT_STR_PUSH_CHAR: u32 = 39;
pub const RT_STR_JOIN: u32 = 40;
pub const RT_STR_CMP: u32 = 41;
pub const RT_STR_FROM_I64: u32 = 42;
pub const RT_STR_FROM_F64: u32 = 43;
pub const RT_STR_TRY_PARSE_I64: u32 = 44;
pub const RT_VEC_REVERSE: u32 = 45;
pub const RT_STR_LINES: u32 = 46;
pub const RT_VEC_DROP_ELEMS: u32 = 47;
pub const RT_STR_DECODE_CHAR: u32 = 48;
pub const RT_SLICE_FROM_VEC: u32 = 49;
pub const RT_SLICE_FROM_SLICE: u32 = 50;
pub const RT_SLICE_TO_VEC: u32 = 51;
pub const RT_VEC_SWAP: u32 = 52;
pub const RT_VEC_APPEND: u32 = 53;
pub const RT_VEC_TRUNCATE: u32 = 54;
pub const RT_MUL_MOD_U64: u32 = 55;
pub const RT_F64_ROUND: u32 = 56;
pub const RT_F64_HYPOT: u32 = 57;
pub const RT_F64_CBRT: u32 = 58;
pub const RT_F64_EXP: u32 = 59;
pub const RT_F64_LN: u32 = 60;
pub const RT_F64_LOG2: u32 = 61;
pub const RT_F64_LOG10: u32 = 62;
pub const RT_F64_SIN: u32 = 63;
pub const RT_F64_COS: u32 = 64;
pub const RT_F64_TAN: u32 = 65;
pub const RT_F64_ATAN2: u32 = 66;
pub const RT_STR_PARSE_F64: u32 = 67;
pub const RT_VEC_PUSH_BYTES: u32 = 68;
pub const RT_VEC_SET_BYTES: u32 = 69;
pub const RT_VEC_POP_BYTES: u32 = 70;
pub const RT_VEC_GET_BYTES: u32 = 71;
pub const RT_STR_FORMAT_FIXED_F64: u32 = 72;
pub const RT_STR_FROM_U8_VEC: u32 = 73;
pub const RT_U8_VEC_FROM_STR: u32 = 74;

pub const USER_FUNC_BASE: u32 = 75;

/// Readable names for every internal Wasm runtime function (`RT_ALLOC..USER_FUNC_BASE`),
/// emitted into the WebAssembly `name` custom section.
pub const RUNTIME_FUNC_NAMES: &[&str] = &[
    "__rt_alloc",
    "__rt_free",
    "__rt_stack_alloc",
    "__rt_memcpy",
    "__rt_rc_dec",
    "__rt_str_eq",
    "__rt_str_concat",
    "__rt_hash_key",
    "__rt_key_eq",
    "__rt_vec_new",
    "__rt_vec_ensure_unique",
    "__rt_vec_push64",
    "__rt_vec_set64",
    "__rt_deque_new",
    "__rt_deque_ensure_unique",
    "__rt_deque_push64",
    "__rt_map_new",
    "__rt_map_clone_or_unique",
    "__rt_map_rehash",
    "__rt_map_find_slot",
    "__rt_map_insert",
    "__rt_map_remove",
    "__rt_map_keys_or_vals",
    "__rt_smap_new",
    "__rt_smap_bsearch",
    "__rt_smap_insert",
    "__rt_heap_push",
    "__rt_heap_pop_inplace",
    "__rt_grid_new",
    "__rt_grid_set",
    "__rt_bitset_new",
    "__rt_bitset_mutate",
    "__rt_bitset_contains",
    "__rt_get_alloc_count",
    "__rt_get_live_allocs",
    "__rt_str_data_ptr",
    "__rt_str_with_cap",
    "__rt_str_append",
    "__rt_str_push_char",
    "__rt_str_join",
    "__rt_str_cmp",
    "__rt_str_from_i64",
    "__rt_str_from_f64",
    "__rt_str_try_parse_i64",
    "__rt_vec_reverse",
    "__rt_str_lines",
    "__rt_vec_drop_elems",
    "__rt_str_decode_char",
    "__rt_slice_from_vec",
    "__rt_slice_from_slice",
    "__rt_slice_to_vec",
    "__rt_vec_swap",
    "__rt_vec_append",
    "__rt_vec_truncate",
    "__rt_mul_mod_u64",
    "__rt_f64_round",
    "__rt_f64_hypot",
    "__rt_f64_cbrt",
    "__rt_f64_exp",
    "__rt_f64_ln",
    "__rt_f64_log2",
    "__rt_f64_log10",
    "__rt_f64_sin",
    "__rt_f64_cos",
    "__rt_f64_tan",
    "__rt_f64_atan2",
    "__rt_str_parse_f64",
    "__rt_vec_push_bytes",
    "__rt_vec_set_bytes",
    "__rt_vec_pop_bytes",
    "__rt_vec_get_bytes",
    "__rt_str_format_fixed_f64",
    "__rt_str_from_u8_vec",
    "__rt_u8_vec_from_str",
];
pub const TYPE_START: u32 = 75;
pub const TYPE_THUNK_1: u32 = 76;
pub const TYPE_THUNK_2: u32 = 77;
pub const TYPE_THUNK_3: u32 = 78;
pub const TYPE_THUNK_4: u32 = 79;
pub const USER_TYPE_BASE: u32 = 80;

pub fn ma(offset: u32, align: u32) -> MemArg {
    MemArg {
        offset: offset as u64,
        align,
        memory_index: 0,
    }
}

pub fn emit_runtime_types(types: &mut TypeSection) {
    // 0: proc_exit (i32) -> ()
    types.ty().function([ValType::I32], []);
    // 1: RT_ALLOC (i32) -> i32
    types.ty().function([ValType::I32], [ValType::I32]);
    // 2: RT_FREE (i32) -> ()
    types.ty().function([ValType::I32], []);
    // 3: RT_STACK_ALLOC (i32) -> i32
    types.ty().function([ValType::I32], [ValType::I32]);
    // 4: RT_MEMCPY (i32, i32, i32) -> ()
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], []);
    // 5: RT_RC_DEC (i32, i32) -> ()
    types.ty().function([ValType::I32, ValType::I32], []);
    // 6: RT_STR_EQ (i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 7: RT_STR_CONCAT (i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 8: RT_HASH_KEY (i64, i32, i32) -> i32
    types
        .ty()
        .function([ValType::I64, ValType::I32, ValType::I32], [ValType::I32]);
    // 9: RT_KEY_EQ (i64, i64, i32, i32) -> i32
    types.ty().function(
        [ValType::I64, ValType::I64, ValType::I32, ValType::I32],
        [ValType::I32],
    );
    // 10: RT_VEC_NEW (i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 11: RT_VEC_ENSURE_UNIQUE (i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 12: RT_VEC_PUSH64 (i32, i64) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I64], [ValType::I32]);
    // 13: RT_VEC_SET64 (i32, i32, i64) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I64], [ValType::I32]);
    // 14: RT_DEQUE_NEW (i32) -> i32
    types.ty().function([ValType::I32], [ValType::I32]);
    // 15: RT_DEQUE_ENSURE_UNIQUE (i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 16: RT_DEQUE_PUSH64 (i32, i64, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I64, ValType::I32], [ValType::I32]);
    // 17: RT_MAP_NEW (i32, i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
    // 18: RT_MAP_CLONE_OR_UNIQUE (i32) -> i32
    types.ty().function([ValType::I32], [ValType::I32]);
    // 19: RT_MAP_REHASH (i32, i32) -> ()
    types.ty().function([ValType::I32, ValType::I32], []);
    // 20: RT_MAP_FIND_SLOT (i32, i64) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I64], [ValType::I32]);
    // 21: RT_MAP_INSERT (i32, i64, i64) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I64, ValType::I64], [ValType::I32]);
    // 22: RT_MAP_REMOVE (i32, i64) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I64], [ValType::I32]);
    // 23: RT_MAP_KEYS_OR_VALS (i32, i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
    // 24: RT_SMAP_NEW (i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 25: RT_SMAP_BSEARCH (i32, i64) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I64], [ValType::I32]);
    // 26: RT_SMAP_INSERT (i32, i64, i64) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I64, ValType::I64], [ValType::I32]);
    // 27: RT_HEAP_PUSH (i32, i64) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I64], [ValType::I32]);
    // 28: RT_HEAP_POP_INPLACE (i32) -> i32
    types.ty().function([ValType::I32], [ValType::I32]);
    // 29: RT_GRID_NEW (i32, i32, i64, i32, i32) -> i32
    types.ty().function(
        [
            ValType::I32,
            ValType::I32,
            ValType::I64,
            ValType::I32,
            ValType::I32,
        ],
        [ValType::I32],
    );
    // 30: RT_GRID_SET (i32, i32, i32, i64) -> i32
    types.ty().function(
        [ValType::I32, ValType::I32, ValType::I32, ValType::I64],
        [ValType::I32],
    );
    // 31: RT_BITSET_NEW () -> i32
    types.ty().function([], [ValType::I32]);
    // 32: RT_BITSET_MUTATE (i32, i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
    // 33: RT_BITSET_CONTAINS (i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 34: RT_GET_ALLOC_COUNT () -> i32
    types.ty().function([], [ValType::I32]);
    // 35: RT_GET_LIVE_ALLOCS () -> i32
    types.ty().function([], [ValType::I32]);
    // 36: RT_STR_DATA_PTR (i32) -> i32
    types.ty().function([ValType::I32], [ValType::I32]);
    // 37: RT_STR_WITH_CAP (i32) -> i32
    types.ty().function([ValType::I32], [ValType::I32]);
    // 38: RT_STR_APPEND (i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 39: RT_STR_PUSH_CHAR (i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 40: RT_STR_JOIN (i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 41: RT_STR_CMP (i32, i32) -> i64
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I64]);
    // 42: RT_STR_FROM_I64 (i64, i32) -> i32
    types
        .ty()
        .function([ValType::I64, ValType::I32], [ValType::I32]);
    // 43: RT_STR_FROM_F64 (f64) -> i32
    types.ty().function([ValType::F64], [ValType::I32]);
    // 44: RT_STR_TRY_PARSE_I64 (i32, i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
    // 45: RT_VEC_REVERSE (i32) -> i32
    types.ty().function([ValType::I32], [ValType::I32]);
    // 46: RT_STR_LINES (i32) -> i32
    types.ty().function([ValType::I32], [ValType::I32]);
    // 47: RT_VEC_DROP_ELEMS (i32, i32) -> ()
    types.ty().function([ValType::I32, ValType::I32], []);
    // 48: RT_STR_DECODE_CHAR (i32, i32) -> i64
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I64]);
    // 49: RT_SLICE_FROM_VEC (i32, i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
    // 50: RT_SLICE_FROM_SLICE (i32, i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
    // 51: RT_SLICE_TO_VEC (i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 52: RT_VEC_SWAP (i32, i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
    // 53: RT_VEC_APPEND (i32, i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
    // 54: RT_VEC_TRUNCATE (i32, i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 55: RT_MUL_MOD_U64 (i64, i64, i64) -> i64
    types
        .ty()
        .function([ValType::I64, ValType::I64, ValType::I64], [ValType::I64]);
    // 56: RT_F64_ROUND (f64) -> f64
    types.ty().function([ValType::F64], [ValType::F64]);
    // 57: RT_F64_HYPOT (f64, f64) -> f64
    types
        .ty()
        .function([ValType::F64, ValType::F64], [ValType::F64]);
    // 58: RT_F64_CBRT (f64) -> f64
    types.ty().function([ValType::F64], [ValType::F64]);
    // 59: RT_F64_EXP (f64) -> f64
    types.ty().function([ValType::F64], [ValType::F64]);
    // 60: RT_F64_LN (f64) -> f64
    types.ty().function([ValType::F64], [ValType::F64]);
    // 61: RT_F64_LOG2 (f64) -> f64
    types.ty().function([ValType::F64], [ValType::F64]);
    // 62: RT_F64_LOG10 (f64) -> f64
    types.ty().function([ValType::F64], [ValType::F64]);
    // 63: RT_F64_SIN (f64) -> f64
    types.ty().function([ValType::F64], [ValType::F64]);
    // 64: RT_F64_COS (f64) -> f64
    types.ty().function([ValType::F64], [ValType::F64]);
    // 65: RT_F64_TAN (f64) -> f64
    types.ty().function([ValType::F64], [ValType::F64]);
    // 66: RT_F64_ATAN2 (f64, f64) -> f64
    types
        .ty()
        .function([ValType::F64, ValType::F64], [ValType::F64]);
    // 67: RT_STR_PARSE_F64 (s: i32, out_ptr: i32, is_f32: i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
    // 68: RT_VEC_PUSH_BYTES (v: i32, src: i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 69: RT_VEC_SET_BYTES (v: i32, idx: i32, src: i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
    // 70: RT_VEC_POP_BYTES (v: i32, out_ptr: i32, out_has_ptr: i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], [ValType::I32]);
    // 71: RT_VEC_GET_BYTES (v: i32, idx: i32, out_ptr: i32) -> ()
    types
        .ty()
        .function([ValType::I32, ValType::I32, ValType::I32], []);
    // 72: RT_STR_FORMAT_FIXED_F64 (val: f64, digits: i64) -> i32
    types
        .ty()
        .function([ValType::F64, ValType::I64], [ValType::I32]);
    // 73: RT_STR_FROM_U8_VEC (v: i32, empty_str: i32) -> i32
    types
        .ty()
        .function([ValType::I32, ValType::I32], [ValType::I32]);
    // 74: RT_U8_VEC_FROM_STR (s: i32) -> i32
    types.ty().function([ValType::I32], [ValType::I32]);
    // 75: TYPE_START () -> ()
    types.ty().function([], []);
    // 76: TYPE_THUNK_1 (i64) -> i64
    types.ty().function([ValType::I64], [ValType::I64]);
    // 77: TYPE_THUNK_2 (i64, i64) -> i64
    types
        .ty()
        .function([ValType::I64, ValType::I64], [ValType::I64]);
    // 78: TYPE_THUNK_3 (i64, i64, i64) -> i64
    types
        .ty()
        .function([ValType::I64, ValType::I64, ValType::I64], [ValType::I64]);
    // 79: TYPE_THUNK_4 (i64, i64, i64, i64) -> i64
    types.ty().function(
        [ValType::I64, ValType::I64, ValType::I64, ValType::I64],
        [ValType::I64],
    );
}

pub fn emit_runtime_func_decls(funcs: &mut FunctionSection) {
    for idx in RT_ALLOC..USER_FUNC_BASE {
        funcs.function(idx);
    }
}

pub fn emit_runtime_bodies(codes: &mut CodeSection, off: u32) {
    emit_runtime_bodies_with_heap_floor(codes, off, 0x0100);
}

pub fn emit_runtime_bodies_with_heap_floor(
    codes: &mut CodeSection,
    off: u32,
    init_heap_floor: u32,
) {
    emit_runtime_bodies_with_options(codes, off, init_heap_floor, None);
}

pub fn emit_runtime_bodies_with_options(
    codes: &mut CodeSection,
    off: u32,
    init_heap_floor: u32,
    regex_drop_fn_idx: Option<u32>,
) {
    codes.function(&fn_alloc(off));
    codes.function(&fn_free(off, init_heap_floor));
    codes.function(&fn_stack_alloc(off));
    codes.function(&fn_memcpy(off));
    codes.function(&fn_rc_dec(off, regex_drop_fn_idx));
    codes.function(&fn_str_eq(off));
    codes.function(&fn_str_concat(off));
    codes.function(&fn_hash_key(off));
    codes.function(&fn_key_eq(off));
    codes.function(&fn_vec_new(off));
    codes.function(&fn_vec_ensure_unique(off));
    codes.function(&fn_vec_push64(off));
    codes.function(&fn_vec_set64(off));
    codes.function(&fn_deque_new(off));
    codes.function(&fn_deque_ensure_unique(off));
    codes.function(&fn_deque_push64(off));
    codes.function(&fn_map_new(off));
    codes.function(&fn_map_clone_or_unique(off));
    codes.function(&fn_map_rehash(off));
    codes.function(&fn_map_find_slot(off));
    codes.function(&fn_map_insert(off));
    codes.function(&fn_map_remove(off));
    codes.function(&fn_map_keys_or_vals(off));
    codes.function(&fn_smap_new(off));
    codes.function(&fn_smap_bsearch(off));
    codes.function(&fn_smap_insert(off));
    codes.function(&fn_heap_push(off));
    codes.function(&fn_heap_pop_inplace(off));
    codes.function(&fn_grid_new(off));
    codes.function(&fn_grid_set(off));
    codes.function(&fn_bitset_new(off));
    codes.function(&fn_bitset_mutate(off));
    codes.function(&fn_bitset_contains(off));
    codes.function(&fn_get_global(GLOBAL_ALLOC_COUNT));
    codes.function(&fn_get_global(GLOBAL_LIVE_ALLOCS));
    codes.function(&fn_str_data_ptr(off));
    codes.function(&fn_str_with_cap(off));
    codes.function(&fn_str_append(off));
    codes.function(&fn_str_push_char(off));
    codes.function(&fn_str_join(off));
    codes.function(&fn_str_cmp(off));
    codes.function(&fn_str_from_i64(off));
    codes.function(&math_rt::fn_str_from_f64(off));
    codes.function(&fn_str_try_parse_i64(off));
    codes.function(&fn_vec_reverse(off));
    codes.function(&fn_str_lines(off));
    codes.function(&fn_vec_drop_elems(off));
    codes.function(&fn_str_decode_char(off));
    codes.function(&fn_slice_from_vec(off));
    codes.function(&fn_slice_from_slice(off));
    codes.function(&fn_slice_to_vec(off));
    codes.function(&fn_vec_swap(off));
    codes.function(&fn_vec_append(off));
    codes.function(&fn_vec_truncate(off));
    codes.function(&math_rt::fn_mul_mod_u64());
    codes.function(&math_rt::fn_f64_round());
    codes.function(&math_rt::fn_f64_hypot());
    codes.function(&math_rt::fn_f64_cbrt());
    codes.function(&math_rt::fn_f64_exp());
    codes.function(&math_rt::fn_f64_ln());
    codes.function(&math_rt::fn_f64_log2(off));
    codes.function(&math_rt::fn_f64_log10(off));
    codes.function(&math_rt::fn_f64_sin());
    codes.function(&math_rt::fn_f64_cos());
    codes.function(&math_rt::fn_f64_tan(off));
    codes.function(&math_rt::fn_f64_atan2());
    codes.function(&math_rt::fn_str_parse_f64(off));
    codes.function(&fn_vec_push_bytes(off));
    codes.function(&fn_vec_set_bytes(off));
    codes.function(&fn_vec_pop_bytes(off));
    codes.function(&fn_vec_get_bytes(off));
    codes.function(&math_rt::fn_str_format_fixed_f64(off));
    codes.function(&fn_str_from_u8_vec(off));
    codes.function(&fn_u8_vec_from_str(off));
}

/// Converts a `String` into a `Vec[u8]` (`elem_size = 1`), consuming `s`.
/// - `s == 0`: returns fresh empty `Vec[u8]`.
/// - `len <= 0`: calls `$rc_dec(s, 3)` (no-op on `rc == -1`, frees `data` + header on heap
///   `rc == 1 && cap > 0`) and returns fresh empty `Vec[u8]`.
/// - `rc == 1 && data != 0 && cap >= len`: allocates 24 B `Vec[u8]` header, steals
///   `(len, cap, data)` in `O(1)`, and frees `s`'s 16 B header via `$free(s)`.
/// - Otherwise (`rc == -1` inline bytes at `s + 8`, or `rc >= 2` heap bytes at `[s + 12]`):
///   allocates fresh `Vec[u8]` (`elem_size = 1`), copies `len` bytes, calls `$rc_dec(s, 3)`.
fn fn_u8_vec_from_str(off: u32) -> Function {
    // params: 0=s
    // locals: 1=len, 2=rc, 3=cap, 4=data_or_src, 5=v, 6=dst_data
    let mut f = Function::new([(6, ValType::I32)]);

    // if s == 0 { return $vec_new(1, 0) }
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(off + RT_VEC_NEW));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // len = [s + 4]
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalTee(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(off + RT_VEC_NEW));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // rc = [s + 0]
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    // load cap=[s+8], data=[s+12]
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalTee(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(20, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Fallback: src = (rc < 0) ? (s + 8) : [s + 12]
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalTee(4));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(off + RT_VEC_NEW));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_VEC_NEW));
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalTee(6));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::End);
    f
}

/// Consumes a UTF-8-validated `Vec[u8]` (`elem_size = 1`) and returns a `String`.
/// - `v == 0`: returns `empty_str`.
/// - `len <= 0`: calls `$rc_dec(v, 1)` (freeing any `cap > 0` data buffer) and returns `empty_str`.
/// - `rc == 1 && data != 0 && elem_size == 1`: allocates 16 B `String` header, steals
///   `(len, cap, data)` in `O(1)`, and frees `v`'s 24 B header via `$free(v)`.
/// - Otherwise (`rc >= 2`): allocates 16 B header + `max(len, 16)` data, copies `len` bytes,
///   and calls `$rc_dec(v, 1)`.
fn fn_str_from_u8_vec(off: u32) -> Function {
    // params: 0=v, 1=empty_str
    // locals: 2=len, 3=rc, 4=cap, 5=es, 6=data, 7=hdr, 8=new_cap, 9=new_data
    let mut f = Function::new([(8, ValType::I32)]);

    // if v == 0 { return empty_str }
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // len = [v + 4]
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // load rc, cap, es, data
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(6));

    // if rc == 1 && data != 0 && (es & 0xFFFF) == 1 -> O(1) data_ptr steal
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(0xFFFF));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalTee(7));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // Fallback (rc >= 2): allocate header + max(len, 16) data, memcpy, $rc_dec(v, 1)
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Store(ma(12, 2)));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::End);
    f
}

fn fn_get_global(g: u32) -> Function {
    let mut f = Function::new([]);
    f.instruction(&Instruction::GlobalGet(g));
    f.instruction(&Instruction::End);
    f
}

/// Two-tier segregated free-list + bump linear-memory allocator (8-byte aligned, no WasmGC).
///
/// Header invariant: every allocated or free block stores its exact **payload size** (multiple of 8,
/// `>= 8`, no flag bits) at `[ptr - 8]`, and free blocks store `next_free` (payload pointer or `0`)
/// at `[ptr - 4]`.
///
/// Fixed low-memory address for the zero-initialized segregated allocator head table
/// (`[0x0008..0x0090]`, 136 B, strictly inside unused `0x0000..STATIC_DATA_BASE=0x0100`).
/// Fresh Wasm linear memory starts zero-filled, so no data segment or lazy init is needed.
/// - `[ALLOC_TABLE_ADDR + 0]`: address-ordered large free list (`payload > 256`), with splitting,
///   forward+backward coalescing, and bump-tail reclaim.
/// - `[ALLOC_TABLE_ADDR + 4..132]`: 32 exact-size small bins (`payload = 8, 16, ..., 256`),
///   O(1) LIFO, indexed directly via `MemArg { offset: ALLOC_TABLE_ADDR }` + `(payload >> 1)`.
pub const ALLOC_TABLE_ADDR: u32 = 0x0008;
const ALLOC_MAX_SMALL: i32 = 256;

fn emit_grow_memory_for(f: &mut Function, end_local: u32, cur_bytes_local: u32) {
    f.instruction(&Instruction::MemorySize(0));
    f.instruction(&Instruction::I32Const(65536));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalSet(cur_bytes_local));

    f.instruction(&Instruction::LocalGet(end_local));
    f.instruction(&Instruction::LocalGet(cur_bytes_local));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    // pages = ((end - cur_bytes) - 1) / 65536 + 1 (overflow-safe since end > cur_bytes)
    f.instruction(&Instruction::LocalGet(end_local));
    f.instruction(&Instruction::LocalGet(cur_bytes_local));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::MemoryGrow(0));
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
}

fn fn_alloc(_off: u32) -> Function {
    // param 0: size
    // locals: 1=req, 2=prev, 3=cur, 4=next, 5=ptr/rem_total, 6=end/rem_ptr, 7=cur_bytes, 8=slot_or_sz
    let mut f = Function::new([(8, ValType::I32)]);

    // req = max(8, (size + 7) & -8)
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(7));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(-8));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalTee(1));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::LocalSet(1));
    f.instruction(&Instruction::End);

    // telemetry: alloc_count += 1; live_allocs += 1
    f.instruction(&Instruction::GlobalGet(GLOBAL_ALLOC_COUNT));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::GlobalSet(GLOBAL_ALLOC_COUNT));

    f.instruction(&Instruction::GlobalGet(GLOBAL_LIVE_ALLOCS));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::GlobalSet(GLOBAL_LIVE_ALLOCS));

    // Tier A: exact-size small bins (payload 8..=256), O(1) LIFO pop; miss falls through to bump.
    // Head sits at ALLOC_TABLE_ADDR + (req >> 1) (maps 8->+4, 16->+8, ..., 256->+128).
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(ALLOC_MAX_SMALL));
    f.instruction(&Instruction::I32LeU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::LocalTee(8));
    f.instruction(&Instruction::I32Load(ma(ALLOC_TABLE_ADDR, 2)));
    f.instruction(&Instruction::LocalTee(3));
    f.instruction(&Instruction::If(BlockType::Empty));
    // Pop cur: [ALLOC_TABLE_ADDR + slot] = [cur - 4]; return cur
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Store(ma(ALLOC_TABLE_ADDR, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Else);
    // Tier B: large free list (payload > 256), first-fit with splitting.
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(2)); // prev = 0
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Load(ma(ALLOC_TABLE_ADDR, 2)));
    f.instruction(&Instruction::LocalSet(3)); // cur = large_head

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));

    // next = [cur - 4]; cur_sz = [cur - 8]
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(8));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::If(BlockType::Empty));
    // rem_total (local 5) = cur_sz - req. Split only when remainder payload (rem_total - 8) > ALLOC_MAX_SMALL.
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::I32Const(8 + ALLOC_MAX_SMALL));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    // rem_ptr (local 6) = cur + req + 8; [rem_ptr - 8] = rem_total - 8; [rem_ptr - 4] = next
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(6));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    // Replace cur with rem_ptr in list
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Store(ma(ALLOC_TABLE_ADDR, 2)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);

    // Shrink allocated block header to exact req
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::Else);
    // Hand out whole block without splitting (header keeps full cur_sz)
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(ALLOC_TABLE_ADDR, 2)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Bump allocate: ptr = $heap_ptr + 8; end = ptr + req (with unsigned overflow checks)
    f.instruction(&Instruction::GlobalGet(GLOBAL_HEAP_PTR));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(6));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    emit_grow_memory_for(&mut f, 6, 7);

    // Store payload size at [ptr - 8]
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::GlobalSet(GLOBAL_HEAP_PTR));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::End);
    f
}

/// Deterministic free `$free(ptr: i32)`.
/// Small blocks (`payload <= 256`) push onto their exact-size bin in O(1).
/// Large blocks (`payload > 256`) insert into the address-ordered large list with forward +
/// backward adjacent coalescing and bump-tail reclaim against `init_heap_floor`.
fn fn_free(_off: u32, init_heap_floor: u32) -> Function {
    // param 0: ptr
    // locals:
    //   1=sz, 2=slot_or_tmp, 3=prev_prev, 4=prev, 5=cur, 6=merged, 7=merged_sz, 8=merged_next, 9=unlink_pred
    let mut f = Function::new([(9, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::GlobalGet(GLOBAL_LIVE_ALLOCS));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::GlobalSet(GLOBAL_LIVE_ALLOCS));

    // sz = [ptr - 8]
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(1));

    // Tier A: small exact-size bin LIFO push (O(1)): head at ALLOC_TABLE_ADDR + (sz >> 1)
    f.instruction(&Instruction::I32Const(ALLOC_MAX_SMALL));
    f.instruction(&Instruction::I32LeU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::I32Load(ma(ALLOC_TABLE_ADDR, 2)));
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Store(ma(ALLOC_TABLE_ADDR, 2)));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // Tier B: walk address-ordered large free list until cur == 0 || cur >= ptr
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(3)); // prev_prev = 0
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(4)); // prev = 0
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Load(ma(ALLOC_TABLE_ADDR, 2)));
    f.instruction(&Instruction::LocalSet(5)); // cur = large_head

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalSet(3)); // prev_prev = prev
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalSet(4)); // prev = cur
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(5)); // cur = [cur - 4]
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Step 1: Forward coalesce with cur if ptr + sz + 8 == cur
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(1));
    // [ptr - 8] = sz
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    // cur = [cur - 4]
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Step 2: Backward coalesce with prev if prev != 0 && prev + [prev - 8] + 8 == ptr
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalSet(6)); // merged = ptr
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalSet(7)); // merged_sz = sz
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalSet(8)); // merged_next = cur
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalSet(9)); // unlink_pred = prev

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    // Merge into prev
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(7));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalSet(6)); // merged = prev
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalSet(9)); // unlink_pred = prev_prev
    f.instruction(&Instruction::Else);
    // Link ptr after prev
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Else);
    // Link ptr at head
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Store(ma(ALLOC_TABLE_ADDR, 2)));
    f.instruction(&Instruction::End);

    // Step 3: Bump-tail reclaim if merged block ends exactly at GLOBAL_HEAP_PTR
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::GlobalGet(GLOBAL_HEAP_PTR));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalTee(2)); // new_heap = merged - 8
    f.instruction(&Instruction::I32Const(init_heap_floor as i32));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Store(ma(ALLOC_TABLE_ADDR, 2)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::GlobalSet(GLOBAL_HEAP_PTR));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::End);
    f
}

/// Inline stack allocation `$stack_alloc(size: i32) -> i32` for `Array[T, N]` (ZERO heap allocation!).
fn fn_stack_alloc(_off: u32) -> Function {
    // param 0: size; local 1: ptr
    let mut f = Function::new([(1, ValType::I32)]);
    f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
    f.instruction(&Instruction::LocalTee(1));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(7));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(-8));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::End);
    f
}

/// Bulk memory copy `$memcpy(dst: i32, src: i32, len: i32)` via Wasm `memory.copy`.
fn fn_memcpy(_off: u32) -> Function {
    // params: 0=dst, 1=src, 2=len
    let mut f = Function::new([]);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::MemoryCopy {
        src_mem: 0,
        dst_mem: 0,
    });
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f
}

/// Element RC tag value stored at `GobVec + 20` on Wasm for `Vec[FnPtr]` (`ClosureEnv = 9`, stored as `9 + 1`).
pub const VEC_TAG_FN_PTR: i32 = 10;
/// High bit set on `GobVec + 20` when it encodes a `funcref` table index (`type 2: (i32) -> ()`) for dropping elements.
pub const VEC_TAG_DROP_FN_BIT: i32 = 0x4000_0000;

/// Emits Wasm instructions to drop one RC-managed element at `data_local + idx_local * es_local`
/// using the non-zero `tag_local` stored at `GobVec + 20`.
fn emit_drop_vec_elem_at_data(
    f: &mut Function,
    off: u32,
    tag_local: u32,
    data_local: u32,
    es_local: u32,
    idx_local: u32,
    tmp_local: u32,
) {
    // if tag == 10 (FnPtr): rc_dec([data + idx*8 + 4], 9)
    f.instruction(&Instruction::LocalGet(tag_local));
    f.instruction(&Instruction::I32Const(VEC_TAG_FN_PTR));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(data_local));
    f.instruction(&Instruction::LocalGet(idx_local));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Const(9));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::Else);
    // else if (tag & VEC_TAG_DROP_FN_BIT) != 0: elem = [data + idx*es]; if elem != 0 { call_indirect type 2 (elem, tag & 0x3FFF_FFFF) }
    f.instruction(&Instruction::LocalGet(tag_local));
    f.instruction(&Instruction::I32Const(VEC_TAG_DROP_FN_BIT));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(data_local));
    f.instruction(&Instruction::LocalGet(idx_local));
    f.instruction(&Instruction::LocalGet(es_local));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(tmp_local));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(tmp_local));
    f.instruction(&Instruction::LocalGet(tag_local));
    f.instruction(&Instruction::I32Const(0x3FFF_FFFF));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::CallIndirect {
        type_index: 2,
        table_index: 0,
    });
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Else);
    // else (1..=11): elem = [data + idx*es]; if elem != 0 && [elem] > 0 { rc_dec(elem, tag - 1) }
    f.instruction(&Instruction::LocalGet(data_local));
    f.instruction(&Instruction::LocalGet(idx_local));
    f.instruction(&Instruction::LocalGet(es_local));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(tmp_local));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(tmp_local));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(tmp_local));
    f.instruction(&Instruction::LocalGet(tag_local));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
}

/// Emits Wasm instructions to drop one `i64`-encoded `Map`/`SortedMap` key or value using `tag_local`.
fn emit_drop_tagged_i64(
    f: &mut Function,
    off: u32,
    tag_local: u32,
    val_i64_local: u32,
    tmp_local: u32,
) {
    f.instruction(&Instruction::LocalGet(tag_local));
    f.instruction(&Instruction::I32Const(VEC_TAG_FN_PTR));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    // FnPtr: env_ptr is packed in high 32 bits of i64
    f.instruction(&Instruction::LocalGet(val_i64_local));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Const(9));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(tag_local));
    f.instruction(&Instruction::I32Const(VEC_TAG_DROP_FN_BIT));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(val_i64_local));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalTee(tmp_local));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(tmp_local));
    f.instruction(&Instruction::LocalGet(tag_local));
    f.instruction(&Instruction::I32Const(0x3FFF_FFFF));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::CallIndirect {
        type_index: 2,
        table_index: 0,
    });
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(val_i64_local));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalGet(tag_local));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
}

/// Emits Wasm instructions to `rc_inc` an `i64`-encoded heap-RC pointer if non-null and `rc > 0`.
fn emit_inc_i64_ptr(f: &mut Function, val_i64_local: u32, tmp_local: u32) {
    f.instruction(&Instruction::LocalGet(val_i64_local));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalTee(tmp_local));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(tmp_local));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(tmp_local));
    f.instruction(&Instruction::LocalGet(tmp_local));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
}

/// Perceus RC decrement & deterministic deallocation `$rc_dec(ptr: i32, kind: i32)`.
/// kind: 0=Simple, 1=WithDataAt16, 2=WithDataAt20, 3=WithDataAt12, 4=Map(16+20),
///       5=EffectDict, 6=ManagedPtr, 7=Slice, 8=BigInt, 9=ClosureEnv, 10=SortedMap, 11=Grid,
///       12=Regex (emitted only when `regex_drop_fn_idx` is `Some`).
fn fn_rc_dec(off: u32, regex_drop_fn_idx: Option<u32>) -> Function {
    // params: 0=ptr, 1=kind; locals: 2=rc/tmp, 3=i, 4=data_ptr, 5=tag, 6=es, 7=val64(i64)
    let mut f = Function::new([(5, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Return); // rc == -1 (static immortal) or already 0
    f.instruction(&Instruction::End);

    // rc -= 1
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    // kind == 1 -> Vec: if [ptr+20] != 0, drop each element in 0..len BEFORE freeing data buffer and header.
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    emit_drop_vec_elem_at_data(&mut f, off, 5, 4, 6, 3, 2);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::End);

    // kind == 2 -> Deque: drop live elements in logical 0..len ring order BEFORE freeing data/header.
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalTee(4));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(24, 2)));
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(6)); // esize
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(3)); // i = 0
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2))); // len
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    // phys = (head + i) % cap
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::I32RemU);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalSet(7));
    emit_drop_tagged_i64(&mut f, off, 5, 7, 2);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::End);

    // kind == 3 -> free([ptr+12])
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::End);

    // kind == 4 -> Map: drop live keys/vals in 0..used_entries BEFORE freeing entries/buckets/header.
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalTee(4));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(40, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(44, 2)));
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(24, 2)));
    f.instruction(&Instruction::LocalSet(6)); // used_entries
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(3)); // i = 0
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    // if entries[i].live != 0
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(40, 2)));
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(7));
    emit_drop_tagged_i64(&mut f, off, 5, 7, 2);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(44, 2)));
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(8, 3)));
    f.instruction(&Instruction::LocalSet(7));
    emit_drop_tagged_i64(&mut f, off, 5, 7, 2);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::End);

    // kind == 10 -> SortedMap: drop live keys/vals in 0..len BEFORE freeing data/header.
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(10));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalTee(4));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(24, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(28, 2)));
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(6)); // len
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(3)); // i = 0
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(24, 2)));
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(7));
    emit_drop_tagged_i64(&mut f, off, 5, 7, 2);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(28, 2)));
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(8, 3)));
    f.instruction(&Instruction::LocalSet(7));
    emit_drop_tagged_i64(&mut f, off, 5, 7, 2);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::End);

    // kind == 5 -> EffectDict: if [ptr+12] != 0 { call_indirect (type 2: i32->())([ptr+8], [ptr+12]) } else { rc_dec([ptr+8], 0) }
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(5));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::CallIndirect {
        type_index: 2,
        table_index: 0,
    });
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // kind == 7 -> Slice: rc_dec([ptr+4], 1) (backing Vec)
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(7));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::End);

    // kind == 9 -> ClosureEnv: drop_idx = [ptr+4]; if drop_idx != 0 { call_indirect (type 2: i32->())(ptr, drop_idx) }
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(9));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::CallIndirect {
        type_index: 2,
        table_index: 0,
    });
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // kind == 11 -> Grid: drop width*height RC elements at [ptr+16] using tag [ptr+20] BEFORE freeing data/header.
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(11));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    emit_drop_vec_elem_at_data(&mut f, off, 5, 4, 6, 3, 2);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::End);

    // kind == 12 -> Regex: emitted strictly when `regex_drop_fn_idx` is `Some` (post-DCE).
    if let Some(drop_fn_idx) = regex_drop_fn_idx {
        f.instruction(&Instruction::LocalGet(1));
        f.instruction(&Instruction::I32Const(12));
        f.instruction(&Instruction::I32Eq);
        f.instruction(&Instruction::If(BlockType::Empty));
        f.instruction(&Instruction::LocalGet(0));
        f.instruction(&Instruction::I32Load(ma(4, 2)));
        f.instruction(&Instruction::Call(drop_fn_idx));
        f.instruction(&Instruction::End);
    }

    // Free header itself
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::End);
    f
}

/// String equality `$str_eq(a: i32, b: i32) -> i32`.
fn fn_str_eq(off: u32) -> Function {
    // params: 0=a, 1=b; locals: 2=len, 3=i, 4=da, 5=db
    let mut f = Function::new([(4, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::End);
    f
}

/// String concatenation `$str_concat(a: i32, b: i32) -> i32` (allocates dynamic FBIP string `[rc, len, cap, data_ptr]`).
fn fn_str_concat(off: u32) -> Function {
    // params: 0=a, 1=b; locals: 2=la, 3=lb, 4=out, 5=data
    let mut f = Function::new([(4, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::Call(off + RT_STR_WITH_CAP));
    f.instruction(&Instruction::LocalTee(4));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    // copy a
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));

    // copy b
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::End);
    f
}

/// Fixed-seed FNV-1a 32-bit hash `$hash_key(key: i64, key_is_str: i32, hash_fn_idx: i32) -> i32`.
/// When `hash_fn_idx != 0`, calls the user/derived `Hash.hash` thunk via `CallIndirect`.
fn fn_hash_key(off: u32) -> Function {
    // params: 0=key(i64), 1=key_is_str(i32), 2=hash_fn_idx(i32)
    // locals: 3=h(i32), 4=i(i32), 5=len(i32), 6=dptr(i32), 7=h64(i64)
    let mut f = Function::new([(4, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::CallIndirect {
        type_index: TYPE_THUNK_1,
        table_index: 0,
    });
    f.instruction(&Instruction::LocalTee(7));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I64Xor);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::I32Const(0x811c_9dc5_u32 as i32));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::If(BlockType::Empty));
    // Hash string bytes
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalTee(6));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::I32Xor);
    f.instruction(&Instruction::I32Const(0x0100_0193_u32 as i32));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Else);
    // Hash 8 bytes of scalar i64
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(64));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64ShrU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Const(0xff));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Xor);
    f.instruction(&Instruction::I32Const(0x0100_0193_u32 as i32));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::End);
    f
}

/// Key equality `$key_eq(a: i64, b: i64, key_is_str: i32, eq_fn_idx: i32) -> i32`.
fn fn_key_eq(off: u32) -> Function {
    let mut f = Function::new([]);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::CallIndirect {
        type_index: TYPE_THUNK_2,
        table_index: 0,
    });
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::Call(off + RT_STR_EQ));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64Eq);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f
}

/// `$vec_new(elem_size: i32, init_cap: i32) -> i32`
/// Layout (24B): `[rc(+0), len(+4), cap(+8), elem_size(+12), data_ptr(+16)]`
fn fn_vec_new(off: u32) -> Function {
    // params: 0=elem_size, 1=init_cap; locals: 2=v, 3=data
    let mut f = Function::new([(2, ValType::I32)]);
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(2));

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    // Trap if `(init_cap as u64) * (elem_size as u64) > i32::MAX` (prevents 32-bit byte-size wrap).
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Mul);
    f.instruction(&Instruction::I64Const(0x7FFF_FFFF));
    f.instruction(&Instruction::I64GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Store(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(20, 2)));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::End);
    f
}

/// Core FBIP helper `$vec_ensure_unique(v: i32, extra: i32) -> i32`.
/// When `rc == 1`, mutates/grows in-place; when `rc > 1`, performs CoW clone + `$rc_dec(v, 1)`.
fn fn_vec_ensure_unique(off: u32) -> Function {
    // params: 0=v, 1=extra
    // locals: 2=len, 3=cap, 4=elem_size, 5=old_data, 6=new_cap, 7=new_data, 8=new_v, 9=i, 10=ep, 11=tag
    let mut f = Function::new([(10, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(5));

    // if rc == 1 -> IN-PLACE path!
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    // Grow buffer in-place only if len + extra > cap
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    // new_cap = max(4, max(cap * 2, len + extra))
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalTee(6));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::Call(off + RT_FREE));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Store(ma(16, 2)));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // Shared (rc > 1) -> Copy-on-Write clone!
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(6));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::Call(off + RT_VEC_NEW));
    f.instruction(&Instruction::LocalSet(8));

    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    // Preserve element RC tag ([v+20]) on CoW clone.
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::I32Store(ma(20, 2)));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalTee(7));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    // If element RC tag ([v+20]) != 0, RcInc each copied element in 0..len.
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalTee(11));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I32Const(VEC_TAG_FN_PTR));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));

    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::End);
    f
}

/// FBIP `$vec_push64(v: i32, val: i64) -> i32`.
fn fn_vec_push64(off: u32) -> Function {
    // params: 0=v, 1=val(i64); locals: 2=u, 3=len, 4=esize, 5=addr
    let mut f = Function::new([(4, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(off + RT_VEC_ENSURE_UNIQUE));
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::End);
    f
}

/// FBIP `$vec_set64(v: i32, idx: i32, val: i64) -> i32`.
fn fn_vec_set64(off: u32) -> Function {
    // params: 0=v, 1=idx, 2=val(i64); locals: 3=u, 4=esize, 5=addr/data, 6=tag, 7=tmp
    let mut f = Function::new([(5, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(off + RT_VEC_ENSURE_UNIQUE));
    f.instruction(&Instruction::LocalTee(3));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(5));

    // Drop displaced RC element before overwriting slot `idx`.
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalTee(6));
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_drop_vec_elem_at_data(&mut f, off, 6, 5, 4, 1, 7);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::End);
    f
}

/// FBIP `$vec_reverse(v: i32) -> i32`: reverses in-place when `rc == 1`, CoW when `rc > 1`.
fn fn_vec_reverse(off: u32) -> Function {
    // param: 0=v
    // locals (i32): 1=u, 2=len, 3=esize, 4=data, 5=lo, 6=hi, 7=p_lo, 8=p_hi, 9=tmp32
    // local (i64): 10=tmp64
    let mut f = Function::new([(9, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalTee(2)); // len
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(off + RT_VEC_ENSURE_UNIQUE));
    f.instruction(&Instruction::LocalTee(1)); // u
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(3)); // esize
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(4)); // data

    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(5)); // lo = 0
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(6)); // hi = len - 1

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    // p_lo = data + lo * esize
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(7));

    // p_hi = data + hi * esize
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(8));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::Else);
    emit_swap_bytes_loop(&mut f, 7, 8, 3, 9, 10);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End); // loop
    f.instruction(&Instruction::End); // block

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::End);
    f
}

/// `$deque_new(elem_size: i32) -> i32`
/// Layout (32B): `[rc(+0), len(+4), cap(+8), head(+12), elem_size(+16), data_ptr(+20), elem_rc_tag(+24), pad(+28)]`
fn fn_deque_new(off: u32) -> Function {
    // param 0: elem_size; local 1: d
    let mut f = Function::new([(1, ValType::I32)]);
    f.instruction(&Instruction::I32Const(32));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(1));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Store(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(20, 2)));
    // Explicitly zero trailing tag & pad words (RT_ALLOC does not zero reused free-list blocks).
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(24, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(28, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::End);
    f
}

/// FBIP `$deque_ensure_unique(d: i32, extra: i32) -> i32` (linearizes ring buffer when growing or cloning).
fn fn_deque_ensure_unique(off: u32) -> Function {
    // params: 0=d, 1=extra
    // locals: 2=len, 3=cap, 4=head, 5=esize, 6=old_data, 7=new_cap, 8=new_data, 9=i, 10=phys/tmp, 11=out_d, 12=tag, 13=val64(i64)
    let mut f = Function::new([(11, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalSet(6));

    // Fast in-place path: rc == 1 && len + extra <= cap
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // Compute new_cap = max(4, max(cap * 2, len + extra))
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalTee(7));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::End);

    // Allocate new_data and linearize 0..len
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(8));

    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    // phys = (head + i) % cap
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32RemU);
    f.instruction(&Instruction::LocalSet(10));

    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));

    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // If rc == 1, update d in-place and free old_data; else allocate new header + rc_dec(d)
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Store(ma(20, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::Call(off + RT_DEQUE_NEW));
    f.instruction(&Instruction::LocalSet(11));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Store(ma(20, 2)));
    // Preserve elem_rc_tag ([d+24]) and retain live elements in linearized new_data[0..len].
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(24, 2)));
    f.instruction(&Instruction::LocalTee(12));
    f.instruction(&Instruction::I32Store(ma(24, 2)));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalSet(13));
    emit_inc_i64_ptr(&mut f, 13, 10);
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::End);
    f
}

/// FBIP `$deque_push64(d: i32, val: i64, front: i32) -> i32`.
fn fn_deque_push64(off: u32) -> Function {
    // params: 0=d, 1=val(i64), 2=front; locals: 3=u, 4=len, 5=cap, 6=head, 7=esize, 8=slot, 9=addr
    let mut f = Function::new([(7, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(off + RT_DEQUE_ENSURE_UNIQUE));
    f.instruction(&Instruction::LocalTee(3));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::If(BlockType::Empty));
    // push_front: head = (head + cap - 1) % cap; slot = head
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32RemU);
    f.instruction(&Instruction::LocalTee(8));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::Else);
    // push_back: slot = (head + len) % cap
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32RemU);
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(9));

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::End);
    f
}

/// Deterministic Fixed-Seed Flat Hash Map/Set (IndexMap contiguous insertion-order layout).
/// Header (40B):
///   +0:  rc
///   +4:  len (live count)
///   +8:  entry_cap
///   +12: bucket_cap (power of 2, >= 8)
///   +16: entries_ptr (24B per slot: [key: i64(+0), val: i64(+8), hash: i32(+16), live: i32(+20)])
///   +20: buckets_ptr (4B per bucket: -1 empty, -2 tombstone, >=0 entry_idx)
///   +24: used_entries
///   +28: key_is_str
///   +32: hash_fn_idx (0 = built-in, >0 = Wasm funcref table index)
///   +36: eq_fn_idx   (0 = built-in, >0 = Wasm funcref table index)
///   +40: key_rc_tag  (0 = non-RC skip, 1..=11 = rc_kind + 1, 0x4000_0000 | slot = drop thunk)
///   +44: val_rc_tag
fn fn_map_new(off: u32) -> Function {
    // params: 0=key_is_str, 1=hash_fn_idx, 2=eq_fn_idx; locals: 3=m, 4=entries, 5=buckets, 6=i
    let mut f = Function::new([(4, ValType::I32)]);
    f.instruction(&Instruction::I32Const(48));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(3));

    // entry_cap = 8 (8 * 24 = 192B), bucket_cap = 16 (16 * 4 = 64B)
    f.instruction(&Instruction::I32Const(192));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::I32Const(64));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(5));

    // Fill buckets with -1
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Store(ma(20, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(24, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Store(ma(28, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(32, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Store(ma(36, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(40, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(44, 2)));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::End);
    f
}

/// FBIP `$map_clone_or_unique(m: i32) -> i32`.
fn fn_map_clone_or_unique(off: u32) -> Function {
    // param 0: m; locals: 1=nm, 2=ecap, 3=bcap, 4=ne, 5=nb, 6=i, 7=used, 8=tmp, 9=val64(i64)
    let mut f = Function::new([(8, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::I32Const(48));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(1));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(48));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(16, 2)));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Store(ma(20, 2)));

    // Retain live keys and values on CoW clone.
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(40, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(44, 2)));
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(24, 2)));
    f.instruction(&Instruction::LocalSet(7)); // used_entries
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(6)); // i = 0
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(40, 2)));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(9));
    emit_inc_i64_ptr(&mut f, 9, 8);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(44, 2)));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(8, 3)));
    f.instruction(&Instruction::LocalSet(9));
    emit_inc_i64_ptr(&mut f, 9, 8);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::End);
    f
}

/// `$map_rehash(m: i32, new_bucket_cap: i32)`
fn fn_map_rehash(off: u32) -> Function {
    // params: 0=m, 1=nbcap
    // locals: 2=nb, 3=i, 4=used, 5=entries, 6=mask, 7=bidx, 8=entry_addr
    let mut f = Function::new([(7, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(2));

    // Fill nb with -1
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(24, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(6)); // mask

    // Re-insert all live entries
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(8));
    f.instruction(&Instruction::I32Load(ma(20, 2))); // live?
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Load(ma(16, 2))); // hash
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Free old buckets, install new buckets & cap
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Store(ma(20, 2)));
    f.instruction(&Instruction::End);
    f
}

/// O(1) flat-hash lookup `$map_find_slot(m: i32, key: i64) -> i32` (entry idx >= 0, or -1).
fn fn_map_find_slot(off: u32) -> Function {
    // params: 0=m, 1=key(i64)
    // locals: 2=key_is_str, 3=hash, 4=mask, 5=buckets, 6=entries, 7=bidx, 8=slot, 9=eaddr, 10=probes
    let mut f = Function::new([(9, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(28, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(32, 2)));
    f.instruction(&Instruction::Call(off + RT_HASH_KEY));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(6));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(10));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(8));
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::BrIf(1)); // empty bucket -> not found

    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(9));
    f.instruction(&Instruction::I32Load(ma(16, 2))); // entry hash
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(36, 2)));
    f.instruction(&Instruction::Call(off + RT_KEY_EQ));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::End);
    f
}

/// FBIP deterministic insertion-order `$map_insert(m: i32, key: i64, val: i64) -> i32`.
fn fn_map_insert(off: u32) -> Function {
    // params: 0=m, 1=key(i64), 2=val(i64)
    // locals: 3=u, 4=slot, 5=eaddr, 6=used, 7=ecap, 8=ne, 9=bcap, 10=hash/tag, 11=mask/tmp, 12=bidx, 13=buckets, 14=old_val(i64)
    let mut f = Function::new([(11, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(off + RT_MAP_CLONE_OR_UNIQUE));
    f.instruction(&Instruction::LocalSet(3));

    // If key already exists, update value in-place (preserves insertion order!)
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_MAP_FIND_SLOT));
    f.instruction(&Instruction::LocalTee(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    // eaddr = u.entries + slot * 24
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(5));
    // Drop incoming duplicate owned key
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(40, 2)));
    f.instruction(&Instruction::LocalTee(10));
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_drop_tagged_i64(&mut f, off, 10, 1, 11);
    f.instruction(&Instruction::End);
    // Load displaced old val, store new val FIRST, then drop old val (safe on self-overwrite with rc >= 2)
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I64Load(ma(8, 3)));
    f.instruction(&Instruction::LocalSet(14));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I64Store(ma(8, 3)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(44, 2)));
    f.instruction(&Instruction::LocalTee(10));
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_drop_tagged_i64(&mut f, off, 10, 14, 11);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // Grow entries array if used_entries == entry_cap
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(24, 2)));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Store(ma(16, 2)));
    f.instruction(&Instruction::End);

    // Rehash if (used + 1) * 10 >= bucket_cap * 7
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(10));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(7));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_MAP_REHASH));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::End);

    // Write entry at entries[used]
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(28, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(32, 2)));
    f.instruction(&Instruction::Call(off + RT_HASH_KEY));
    f.instruction(&Instruction::LocalSet(10));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I64Store(ma(8, 3)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Store(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(20, 2)));

    // Insert slot `used` into first empty (-1) or tombstone (-2) bucket
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(11));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(12));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalSet(13));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(13));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(12));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(13));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    // len += 1; used_entries += 1
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(24, 2)));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::End);
    f
}

/// FBIP `$map_remove(m: i32, key: i64) -> i32`.
fn fn_map_remove(off: u32) -> Function {
    // params: 0=m, 1=key(i64)
    // locals: 2=u, 3=slot, 4=hash, 5=mask, 6=bidx, 7=buckets, 8=eaddr, 9=tag, 10=dead_key(i64), 11=dead_val(i64)
    let mut f = Function::new([(8, ValType::I32), (2, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(off + RT_MAP_CLONE_OR_UNIQUE));
    f.instruction(&Instruction::LocalSet(2));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_MAP_FIND_SLOT));
    f.instruction(&Instruction::LocalTee(3));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // Save dead key/val and mark entry dead: entries[slot].live = 0
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(8));
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I64Load(ma(8, 3)));
    f.instruction(&Instruction::LocalSet(11));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(20, 2)));

    // Mark bucket tombstone (-2)
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(28, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(32, 2)));
    f.instruction(&Instruction::Call(off + RT_HASH_KEY));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(-2));
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    // len -= 1
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    // Drop removed key and val AFTER marking slot dead and decrementing len.
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(40, 2)));
    f.instruction(&Instruction::LocalTee(9));
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_drop_tagged_i64(&mut f, off, 9, 10, 8);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(44, 2)));
    f.instruction(&Instruction::LocalTee(9));
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_drop_tagged_i64(&mut f, off, 9, 11, 8);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::End);
    f
}

/// Deterministic insertion-order `$map_keys_or_vals(m: i32, want_vals: i32, elem_size: i32) -> Vec`.
fn fn_map_keys_or_vals(off: u32) -> Function {
    // params: 0=m, 1=want_vals, 2=elem_size
    // locals: 3=out_vec, 4=used, 5=entries, 6=i, 7=eaddr
    let mut f = Function::new([(5, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::Call(off + RT_VEC_NEW));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(24, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(6));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(7));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I64Load(ma(8, 3)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Call(off + RT_VEC_PUSH64));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::End);
    f
}

/// `SortedMap[K, V]` header (32B): `[rc(+0), len(+4), cap(+8), data_ptr(+12), key_is_str(+16), cmp_fn_idx(+20), key_rc_tag(+24), val_rc_tag(+28)]`
/// Each entry is 16B `[key: i64(+0), val: i64(+8)]` kept strictly sorted by key.
fn fn_smap_new(off: u32) -> Function {
    // params: 0=key_is_str, 1=cmp_fn_idx; local 2: m
    let mut f = Function::new([(1, ValType::I32)]);
    f.instruction(&Instruction::I32Const(32));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Store(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(20, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(24, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(28, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::End);
    f
}

/// O(log N) binary search `$smap_bsearch(m: i32, key: i64) -> i32` (>=0 found, -(pos+1) not found).
fn fn_smap_bsearch(off: u32) -> Function {
    // params: 0=m, 1=key(i64)
    // locals: 2=lo, 3=hi, 4=mid, 5=data, 6=key_is_str, 7=cmp_fn_idx, 8=mid_key(i64), 9=cmp(i64)
    let mut f = Function::new([(6, ValType::I32), (2, ValType::I64)]);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    // mid = lo + ((hi - lo) >> 1)
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(8));

    // Compute cmp(mid_key, key) -> local 9 (<0, 0, >0)
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::CallIndirect {
        type_index: TYPE_THUNK_2,
        table_index: 0,
    });
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::Call(off + RT_STR_CMP));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64Eq);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64LtS);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I64)));
    f.instruction(&Instruction::I64Const(-1));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalTee(9));

    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Return -(lo + 1)
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::End);
    f
}

/// FBIP `$smap_insert(m: i32, key: i64, val: i64) -> i32`.
fn fn_smap_insert(off: u32) -> Function {
    // params: 0=m, 1=key(i64), 2=val(i64)
    // locals: 3=u, 4=len, 5=cap, 6=data, 7=pos, 8=ncap, 9=ndata, 10=i, 11=tag, 12=tmp64(i64)
    let mut f = Function::new([(9, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(6));

    // Ensure unique (CoW if rc > 1)
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::Call(off + RT_SMAP_NEW));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(8));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    // Copy key/val RC tags to cloned header and retain live keys/vals in 0..len.
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(24, 2)));
    f.instruction(&Instruction::I32Store(ma(24, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(28, 2)));
    f.instruction(&Instruction::I32Store(ma(28, 2)));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(24, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(28, 2)));
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(24, 2)));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(12));
    emit_inc_i64_ptr(&mut f, 12, 11);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(28, 2)));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(8, 3)));
    f.instruction(&Instruction::LocalSet(12));
    emit_inc_i64_ptr(&mut f, 12, 11);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(10));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::End);

    // Binary search
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_SMAP_BSEARCH));
    f.instruction(&Instruction::LocalTee(7));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    // Existing key -> drop incoming duplicate key, overwrite val, then drop displaced old val.
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(24, 2)));
    f.instruction(&Instruction::LocalTee(11));
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_drop_tagged_i64(&mut f, off, 11, 1, 10);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(10));
    f.instruction(&Instruction::I64Load(ma(8, 3)));
    f.instruction(&Instruction::LocalSet(12));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I64Store(ma(8, 3)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(28, 2)));
    f.instruction(&Instruction::LocalTee(11));
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_drop_tagged_i64(&mut f, off, 11, 12, 10);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // insert_pos = (-pos) - 1
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(7));

    // Grow buffer if len == cap
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalTee(8));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::End);

    // Shift elements [pos..len] right by 1 (backwards loop)
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // Write (key, val) at pos
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I64Store(ma(8, 3)));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::End);
    f
}

/// FBIP binary min-heap `$heap_push(h: i32, val: i64) -> i32` (uses 8B-element Vec layout).
fn fn_heap_push(off: u32) -> Function {
    // params: 0=h, 1=val(i64)
    // locals: 2=u, 3=i, 4=parent, 5=data, 6=cur_v(i64), 7=par_v(i64)
    let mut f = Function::new([(4, ValType::I32), (2, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_VEC_PUSH64));
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(3)); // i = len - 1
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(5)); // data

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));

    // parent = (i - 1) >> 1
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(6));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I64GeS);
    f.instruction(&Instruction::BrIf(1));

    // swap
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I64Store(ma(0, 3)));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I64Store(ma(0, 3)));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::End);
    f
}

/// FBIP binary min-heap pop `$heap_pop_inplace(h: i32) -> i32` (removes root and sifts down).
fn fn_heap_pop_inplace(off: u32) -> Function {
    // param 0: h
    // locals: 1=u, 2=len, 3=data, 4=i, 5=left, 6=right, 7=smallest, 8=vi(i64), 9=vs(i64)
    let mut f = Function::new([(7, ValType::I32), (2, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(off + RT_VEC_ENSURE_UNIQUE));
    f.instruction(&Instruction::LocalTee(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(3));

    // Move last element to root
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::I64Store(ma(0, 3)));

    // Sift down
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(6));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::I64LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::I64LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::BrIf(1));

    // Swap i and smallest
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(9));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I64Store(ma(0, 3)));

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::End);
    f
}

/// `Grid[T]` header (24B): `[rc(+0), width(+4), height(+8), elem_size(+12), data_ptr(+16), elem_tag(+20)]`
fn fn_grid_new(off: u32) -> Function {
    // params: 0=width, 1=height, 2=fill(i64), 3=elem_size, 4=elem_tag
    // locals: 5=g, 6=total, 7=data, 8=i, 9=addr
    let mut f = Function::new([(5, ValType::I32)]);
    // Guard negative dimensions (when passed from signed conversions) and unsigned overflow.
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(5));
    // Guard unsigned `width * height` and `total * elem_size` against overflowing i32 linear-memory bounds.
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0x7FFF_FFF0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32DivU);
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(0x7FFF_FFF0));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32DivU);
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(7));

    // If total == 0, `fill` is owned by GridNew and must be dropped once if RC-managed.
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_drop_tagged_i64(&mut f, off, 4, 2, 9);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    // Move caller's ref into cell 0; `rc_inc` for cells 1..total (skips null & rc <= 0).
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_inc_i64_ptr(&mut f, 2, 9);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Store(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(20, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::End);
    f
}

/// FBIP `$grid_set(g: i32, x: i32, y: i32, val: i64) -> i32` (row-major: `index = y * width + x`).
fn fn_grid_set(off: u32) -> Function {
    // params: 0=g, 1=x, 2=y, 3=val(i64)
    // locals: 4=u, 5=width, 6=height, 7=esize, 8=bytes/total, 9=ndata/i, 10=addr, 11=tag, 12=old_val(i64)
    let mut f = Function::new([(8, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalSet(11));

    // Bounds check before CoW cloning
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    // FBIP unique check
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalTee(8));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Store(ma(16, 2)));
    // If tag != 0, `rc_inc` every copied RC element (0..width*height) in the new buffer.
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(12));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::LocalSet(12));
    f.instruction(&Instruction::End);
    emit_inc_i64_ptr(&mut f, 12, 10);
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // addr = data + (y * width + x) * esize
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(10));

    // Read old value, store new value FIRST (safe on self-overwrite), then drop old value.
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(12));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::LocalSet(12));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::If(BlockType::Empty));
    emit_drop_tagged_i64(&mut f, off, 11, 12, 10);
    f.instruction(&Instruction::End);

    // Decrement old shared grid refcount LAST (only if CoW cloned).
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(11));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::End);
    f
}

/// `BitSet` header (16B): `[rc(+0), word_cap(+4), count(+8), words_ptr(+12)]`
fn fn_bitset_new(off: u32) -> Function {
    // locals: 0=bs, 1=words
    let mut f = Function::new([(2, ValType::I32)]);
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(0));
    // Initial 2 words (128 bits = 16B), zero-initialized
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(1));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64Store(ma(8, 3)));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::End);
    f
}

/// FBIP `$bitset_mutate(bs: i32, bit: i32, set_flag: i32) -> i32`.
fn fn_bitset_mutate(off: u32) -> Function {
    // params: 0=bs, 1=bit, 2=set_flag
    // locals: 3=u, 4=widx, 5=wcap, 6=words, 7=nwcap, 8=nwords, 9=i, 10=word(i64), 11=mask(i64)
    let mut f = Function::new([(7, ValType::I32), (2, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(6));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::LocalSet(4)); // widx = bit / 64

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(6));

    // Ensure unique (CoW if rc > 1)
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::End);

    // Grow words if widx >= wcap (only needed when setting bit)
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    // Zero-fill new words [wcap..nwcap]
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::End);

    // mask = 1u64 << (bit & 63)
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(63));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Shl);
    f.instruction(&Instruction::LocalSet(11));

    // word = words[widx]
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(10));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::If(BlockType::Empty));
    // insert: if (word & mask) == 0 -> count += 1
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I64And);
    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I64Or);
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::Else);
    // remove: if (word & mask) != 0 -> count -= 1
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I64And);
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I64Const(-1));
    f.instruction(&Instruction::I64Xor);
    f.instruction(&Instruction::I64And);
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::End);
    f
}

/// `$bitset_contains(bs: i32, bit: i32) -> i32`.
fn fn_bitset_contains(_off: u32) -> Function {
    // params: 0=bs, 1=bit; local 2=widx
    let mut f = Function::new([(1, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(6));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(63));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Shl);
    f.instruction(&Instruction::I64And);
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64Ne);
    f.instruction(&Instruction::End);
    f
}

/// Returns byte data pointer for a `String`:
/// - Static immortal literal (`[s+0] < 0`): inline at `s + 8`
/// - Dynamic FBIP string (`[s+0] >= 0`): `[s + 12]`
fn fn_str_data_ptr(_off: u32) -> Function {
    // param 0: s
    let mut f = Function::new([]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Result(ValType::I32)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f
}

/// Allocates an empty dynamic FBIP `String` with capacity `max(cap, 16)`.
/// Layout (16B): `[rc(+0)=1, len(+4)=0, cap(+8), data_ptr(+12)]`
fn fn_str_with_cap(off: u32) -> Function {
    // param 0: cap; locals: 1=rcap, 2=hdr, 3=buf
    let mut f = Function::new([(3, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::LocalSet(1));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalSet(1));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Store(ma(12, 2)));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::End);
    f
}

/// FBIP `$str_append(dst: i32, src: i32) -> i32`:
/// - If `dst` is unique (`[dst+0] == 1`): appends IN-PLACE (zero alloc if `len + slen <= cap`, else 2x grow).
/// - If `dst` is static (`rc == -1`) or shared (`rc > 1`): allocates new dynamic string, copies `dst+src`, `$rc_dec(dst, 3)`.
fn fn_str_append(off: u32) -> Function {
    // params: 0=dst, 1=src
    // locals: 2=dlen, 3=slen, 4=nlen, 5=cap, 6=ncap, 7=ndata, 8=odata, 9=out
    let mut f = Function::new([(8, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalTee(3));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(4)); // nlen

    // Fast FBIP unique path: [dst + 0] == 1
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalSet(5)); // cap
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(8)); // odata

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    // ncap = max(cap * 2, nlen)
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::LocalTee(6));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::Call(off + RT_FREE));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Store(ma(12, 2)));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::End);

    // Copy src into odata + dlen
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // Shared or static literal -> CoW into new dynamic FBIP string
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_STR_CONCAT));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::End);
    f
}

/// FBIP `$str_push_char(dst: i32, ch: i32) -> i32` (UTF-8 1..4 byte encode + in-place append).
fn fn_str_push_char(off: u32) -> Function {
    // params: 0=dst, 1=ch
    // locals: 2=tmp, 3=buf, 4=len
    let mut f = Function::new([(3, ValType::I32)]);
    // Encode UTF-8 into a tiny temporary 4B stack-allocated static-style string `[rc=-1, len, bytes...]`
    // and delegate to `RT_STR_APPEND` so FBIP in-place growth on `dst` is 100% shared and zero heap churn!
    f.instruction(&Instruction::GlobalGet(GLOBAL_STACK_PTR));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(off + RT_STACK_ALLOC));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(-1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    // UTF-8 encoding
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0x80));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Store8(ma(8, 0)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0x800));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0xC0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(6));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::I32Store8(ma(8, 0)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0x80));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0x3F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::I32Store8(ma(9, 0)));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0x10000));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0xE0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(12));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::I32Store8(ma(8, 0)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0x80));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(6));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::I32Const(0x3F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::I32Store8(ma(9, 0)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0x80));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0x3F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::I32Store8(ma(10, 0)));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0xF0));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(18));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::I32Store8(ma(8, 0)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0x80));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(12));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::I32Const(0x3F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::I32Store8(ma(9, 0)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0x80));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(6));
    f.instruction(&Instruction::I32ShrU);
    f.instruction(&Instruction::I32Const(0x3F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::I32Store8(ma(10, 0)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(0x80));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0x3F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::I32Store8(ma(11, 0)));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(off + RT_STR_APPEND));

    // Restore shadow stack pointer
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::GlobalSet(GLOBAL_STACK_PTR));
    f.instruction(&Instruction::End);
    f
}

/// Single-buffer `$str_join(vec: i32, sep: i32) -> i32`.
fn fn_str_join(off: u32) -> Function {
    // params: 0=vec, 1=sep; locals: 2=len, 3=data, 4=out, 5=i
    let mut f = Function::new([(4, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::I32Const(32));
    f.instruction(&Instruction::Call(off + RT_STR_WITH_CAP));
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_STR_APPEND));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::Call(off + RT_STR_APPEND));
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::End);
    f
}

/// Lexicographical UTF-8 comparison `$str_cmp(a: i32, b: i32) -> i64` (-1 / 0 / 1).
fn fn_str_cmp(off: u32) -> Function {
    // params: 0=a, 1=b; locals: 2=la, 3=lb, 4=minl, 5=da, 6=db, 7=i, 8=ba, 9=bb
    let mut f = Function::new([(8, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalSet(6));

    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::LocalSet(9));

    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I64Const(-1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I64Const(-1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I64Const(1));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::End);
    f
}

/// Decimal formatting `$str_from_i64(n: i64, unsigned: i32) -> i32`.
fn fn_str_from_i64(off: u32) -> Function {
    // params: 0=n(i64), 1=unsigned(i32)
    // locals: 2=out(i32), 3=data(i32), 4=neg(i32), 5=len(i32), 6=i(i32), 7=j(i32), 8=tmp(i32), 9=u(i64)
    let mut f = Function::new([(7, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::I32Const(24));
    f.instruction(&Instruction::Call(off + RT_STR_WITH_CAP));
    f.instruction(&Instruction::LocalTee(2));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::I64LtS);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I64Sub);
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I64Eqz);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I64Const(10));
    f.instruction(&Instruction::I64RemU);
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));

    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I64Const(10));
    f.instruction(&Instruction::I64DivU);
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Const(b'-' as i32));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::End);

    // Reverse digits [0..len-1]
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::LocalSet(8));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::End);
    f
}

/// Checked decimal parser `$str_try_parse_i64(s: i32, unsigned: i32, out_ptr: i32) -> i32` (1=ok, 0=err).
fn fn_str_try_parse_i64(off: u32) -> Function {
    // params: 0=s, 1=unsigned, 2=out_ptr
    // locals: 3=len, 4=data, 5=i, 6=neg, 7=ch, 8=acc(i64)
    let mut f = Function::new([(5, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalTee(3));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalSet(8));

    // Optional leading '-'
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::I32Const(b'-' as i32));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32LeS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GeS);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::LocalTee(7));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(b'9' as i32));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I64Const(10));
    f.instruction(&Instruction::I64Mul);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Const(b'0' as i32));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Add);
    f.instruction(&Instruction::LocalSet(8));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I64Const(0));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I64Sub);
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::End);
    f
}

/// Splits a `String` into lines matching Rust `str::lines()` (`\n` and `\r\n`, omitting trailing empty line after final `\n`).
/// `$str_lines(s: i32) -> Vec[String] (i32)`
fn fn_str_lines(off: u32) -> Function {
    // param: 0 = s
    // locals: 1 = s_len, 2 = s_data, 3 = out_vec, 4 = pos, 5 = line_start, 6 = line_end,
    //         7 = sub_len, 8 = cap, 9 = str_hdr, 10 = str_buf
    let mut f = Function::new([(10, ValType::I32)]);

    // s_len = [s + 4]
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(1));
    // s_data = RT_STR_DATA_PTR(s)
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalSet(2));
    // out_vec = RT_VEC_NEW(elem_size=4, cap=4); tag = StringPtr (WithDataAt12 + 1 = 4)
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::Call(off + RT_VEC_NEW));
    f.instruction(&Instruction::LocalTee(3));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Store(ma(20, 2)));
    // pos = 0
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(4));

    // while pos < s_len
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));

    // line_start = pos
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalSet(5));

    // scan pos until pos >= s_len or mem[s_data + pos] == '\n'
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::I32Const(b'\n' as i32));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // line_end = pos
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalSet(6));
    // if pos < s_len && line_end > line_start && mem[s_data + line_end - 1] == '\r' => line_end -= 1
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::I32Const(b'\r' as i32));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // sub_len = line_end - line_start
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalTee(7));
    // cap = max(sub_len, 1)
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::End);

    // str_hdr = RT_ALLOC(16); str_buf = RT_ALLOC(cap)
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(10));

    // [str_hdr + 0] = 1 (rc), [+4] = sub_len, [+8] = cap, [+12] = str_buf
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Store(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Store(ma(12, 2)));

    // if sub_len > 0: memcpy(str_buf, s_data + line_start, sub_len)
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::Call(off + RT_MEMCPY));
    f.instruction(&Instruction::End);

    // out_vec = RT_VEC_PUSH64(out_vec, i64.extend_i32_u(str_hdr))
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::Call(off + RT_VEC_PUSH64));
    f.instruction(&Instruction::LocalSet(3));

    // if pos < s_len: pos += 1 (skip '\n')
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::End);
    f
}

/// Drops all heap-RC elements stored in `v` when `v.rc == 1`, then resets `v.len = 0`.
/// `$vec_drop_elems(v: i32, elem_kind: i32)`
fn fn_vec_drop_elems(off: u32) -> Function {
    // params: 0 = v, 1 = elem_kind
    // locals: 2 = len, 3 = elem_size, 4 = data_ptr, 5 = i
    let mut f = Function::new([(4, ValType::I32)]);

    // if v == 0 || [v + 0] != 1: return
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // v.len = 0
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::End);
    f
}

/// Decodes one UTF-8 scalar value from `s` at byte offset `pos`.
/// `$str_decode_char(s: i32, pos: i32) -> i64` returning `(byte_len << 32) | codepoint`.
fn fn_str_decode_char(off: u32) -> Function {
    // params: 0 = s, 1 = pos
    // locals: 2 = data_ptr, 3 = len, 4 = b0, 5 = cp, 6 = step
    let mut f = Function::new([(5, ValType::I32)]);

    // len = [s + 4]
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(3));

    // if pos >= len: return (1 << 32) | 0xFFFD
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I64Const((1i64 << 32) | 0xFFFD));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // data_ptr = RT_STR_DATA_PTR(s)
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Call(off + RT_STR_DATA_PTR));
    f.instruction(&Instruction::LocalSet(2));

    // b0 = data_ptr[pos]
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::LocalSet(4));

    // default fallback: cp = 0xFFFD, step = 1
    f.instruction(&Instruction::I32Const(0xFFFD));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(6));

    // if b0 < 0x80: 1-byte ASCII
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0x80));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::Else);

    // else if (b0 & 0xE0) == 0xC0 && pos + 1 < len: 2-byte UTF-8
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0xE0));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(0xC0));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0x1F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(6));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(1, 0)));
    f.instruction(&Instruction::I32Const(0x3F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::Else);

    // else if (b0 & 0xF0) == 0xE0 && pos + 2 < len: 3-byte UTF-8
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0xF0));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(0xE0));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(2));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0x0F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(12));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(1, 0)));
    f.instruction(&Instruction::I32Const(0x3F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(6));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(2, 0)));
    f.instruction(&Instruction::I32Const(0x3F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::Else);

    // else if (b0 & 0xF8) == 0xF0 && pos + 3 < len: 4-byte UTF-8
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0xF8));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(0xF0));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(3));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0x07));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(18));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(1, 0)));
    f.instruction(&Instruction::I32Const(0x3F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(12));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(2, 0)));
    f.instruction(&Instruction::I32Const(0x3F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Const(6));
    f.instruction(&Instruction::I32Shl);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(3, 0)));
    f.instruction(&Instruction::I32Const(0x3F));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::LocalSet(5));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // return (i64.extend_i32_u(step) << 32) | i64.extend_i32_u(cp)
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Const(32));
    f.instruction(&Instruction::I64Shl);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::I64Or);
    f.instruction(&Instruction::End);
    f
}

/// Creates a heap-allocated `Slice[T]` from `vec[start..end]`, retaining `vec.rc`.
/// Layout (16B): `[rc(+0), backing_vec(+4), data_ptr(+8), len(+12)]`.
/// `$slice_from_vec(vec: i32, start: i32, end: i32) -> i32`
fn fn_slice_from_vec(off: u32) -> Function {
    // params: 0 = vec, 1 = start, 2 = end
    // locals: 3 = vlen, 4 = s, 5 = rc
    let mut f = Function::new([(3, ValType::I32)]);

    // if vec == 0: trap
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    // vlen = [vec + 4]
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(3));

    // if start > end || end > vlen (unsigned): trap
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    // s = alloc(16)
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(4));

    // [s + 0] = 1 (rc)
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    // [s + 4] = vec (backing_vec)
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    // [s + 8] = [vec + 16] + start * [vec + 12]
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(8, 2)));

    // [s + 12] = end - start
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Store(ma(12, 2)));

    // rc_inc(vec) if [vec + 0] > 0
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::End);
    f
}

/// Creates a heap-allocated sub-slice from `slice[start..end]`, retaining `slice.backing_vec`.
/// `$slice_from_slice(slice: i32, start: i32, end: i32) -> i32`
fn fn_slice_from_slice(off: u32) -> Function {
    // params: 0 = slice, 1 = start, 2 = end
    // locals: 3 = slen, 4 = backing, 5 = s, 6 = rc
    let mut f = Function::new([(4, ValType::I32)]);

    // if slice == 0: trap
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    // slen = [slice + 12]
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(3));

    // if start > end || end > slen (unsigned): trap
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    // backing = [slice + 4]
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(4));

    // s = alloc(16)
    f.instruction(&Instruction::I32Const(16));
    f.instruction(&Instruction::Call(off + RT_ALLOC));
    f.instruction(&Instruction::LocalSet(5));

    // [s + 0] = 1
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));

    // [s + 4] = backing
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    // [s + 8] = [slice + 8] + start * [backing + 12]
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(8, 2)));

    // [s + 12] = end - start
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::I32Store(ma(12, 2)));

    // rc_inc(backing) if backing != 0 && [backing + 0] > 0
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(6));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::End);
    f
}

/// Copies a `Slice[T]` into a detached owned `Vec[T]`, incrementing RC on heap-RC elements.
/// `$slice_to_vec(slice: i32, is_rc: i32) -> i32`
fn fn_slice_to_vec(off: u32) -> Function {
    // params: 0 = slice, 1 = is_rc
    // locals: 2 = backing, 3 = es, 4 = len, 5 = out, 6 = i, 7 = elem, 8 = rc, 9 = tag
    let mut f = Function::new([(8, ValType::I32)]);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(4));

    // out = vec_new(es, max(len, 4))
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::Select);
    f.instruction(&Instruction::Call(off + RT_VEC_NEW));
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalTee(9));
    f.instruction(&Instruction::I32Store(ma(20, 2)));

    // if len > 0
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::If(BlockType::Empty));

    // [out + 4] = len
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    // memcpy([out + 16], [slice + 8], len * es)
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(8, 2)));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_MEMCPY));

    // if is_rc != 0 || tag != 0: rc_inc every element pointer (or env_ptr at +4 for FnPtr)
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(VEC_TAG_FN_PTR));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(8));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::End);
    f
}

/// `$vec_swap(v: i32, i: i32, j: i32) -> i32` (bounds checked by caller; FBIP in-place when rc == 1).
fn fn_vec_swap(off: u32) -> Function {
    // params: 0=v, 1=i, 2=j
    // locals (i32): 3=u, 4=esize, 5=data, 6=p_i, 7=p_j, 8=tmp32
    // local (i64): 9=tmp64
    let mut f = Function::new([(6, ValType::I32), (1, ValType::I64)]);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(off + RT_VEC_ENSURE_UNIQUE));
    f.instruction(&Instruction::LocalTee(3));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(5));

    // p_i = data + i * esize
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(6));

    // p_j = data + j * esize
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I64Load(ma(0, 3)));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I64Store(ma(0, 3)));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(4));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::Else);
    emit_swap_bytes_loop(&mut f, 6, 7, 4, 8, 9);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::End);
    f
}

/// `$vec_append(xs: i32, ys: i32, is_rc: i32) -> i32` (FBIP buffer reuse when xs.rc == 1; consumes both).
fn fn_vec_append(off: u32) -> Function {
    // params: 0=xs, 1=ys, 2=is_rc
    // locals (i32): 3=ys_len, 4=ys_shared, 5=xs_len, 6=u, 7=es, 8=dst_base, 9=k, 10=elem, 11=rc, 12=tag
    let mut f = Function::new([(10, ValType::I32)]);

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalTee(3)); // ys_len
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    // ys_shared = (ys.rc > 1) BEFORE vec_ensure_unique (handles Vec.append(v, v)!)
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(5)); // xs_len

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::Call(off + RT_VEC_ENSURE_UNIQUE));
    f.instruction(&Instruction::LocalTee(6)); // u
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(7)); // es

    // dst_base = u.data + xs_len * es
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalTee(8));

    // memcpy(dst_base, ys.data, ys_len * es)
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::Call(off + RT_MEMCPY));

    // if (is_rc || tag != 0) && ys_shared: rc_inc every copied element (env_ptr at +4 for FnPtr)
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalSet(12));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Or);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(12));
    f.instruction(&Instruction::I32Const(VEC_TAG_FN_PTR));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::I32Load(ma(0, 2)));
    f.instruction(&Instruction::LocalTee(11));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(10));
    f.instruction(&Instruction::LocalGet(11));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(9));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    // u.len = xs_len + ys_len
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    // If !ys_shared, ownership moved out of unique `ys` -> zero `ys.len` before `rc_dec(ys, 1)`
    // so moved elements are not double-dropped.
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::End);

    // rc_dec(ys, 1)
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(off + RT_RC_DEC));

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::End);
    f
}

/// `$vec_truncate(v: i32, new_len: i32) -> i32`
fn fn_vec_truncate(off: u32) -> Function {
    // params: 0=v, 1=new_len; locals: 2=old_len, 3=clamped, 4=u, 5=tag, 6=es, 7=data, 8=i, 9=tmp
    let mut f = Function::new([(8, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));

    // clamped = clamp(new_len, 0, old_len)
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32LtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32GtS);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Eq);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(off + RT_VEC_ENSURE_UNIQUE));
    f.instruction(&Instruction::LocalTee(4));
    // Drop truncated RC elements in clamped..old_len before updating len.
    f.instruction(&Instruction::I32Load(ma(20, 2)));
    f.instruction(&Instruction::LocalTee(5));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(6));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(7));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    emit_drop_vec_elem_at_data(&mut f, off, 5, 7, 6, 8, 9);
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(8));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Store(ma(4, 2)));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::End);
    f
}

/// Emits an in-place chunked swap of `es` bytes between `p_a` and `p_b` using Wasm locals only
/// (`i64` 8-byte chunks followed by single-byte tail; zero heap allocation, pure Wasm MVP).
/// Note: Wasm permits unaligned `i64.load`/`i64.store` (`align=0` hint) without trapping.
fn emit_swap_bytes_loop(f: &mut Function, p_a: u32, p_b: u32, es: u32, off_l: u32, tmp64: u32) {
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(off_l));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(off_l));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(es));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(p_a));
    f.instruction(&Instruction::LocalGet(off_l));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 0)));
    f.instruction(&Instruction::LocalSet(tmp64));

    f.instruction(&Instruction::LocalGet(p_a));
    f.instruction(&Instruction::LocalGet(off_l));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(p_b));
    f.instruction(&Instruction::LocalGet(off_l));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I64Load(ma(0, 0)));
    f.instruction(&Instruction::I64Store(ma(0, 0)));

    f.instruction(&Instruction::LocalGet(p_b));
    f.instruction(&Instruction::LocalGet(off_l));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(tmp64));
    f.instruction(&Instruction::I64Store(ma(0, 0)));

    f.instruction(&Instruction::LocalGet(off_l));
    f.instruction(&Instruction::I32Const(8));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(off_l));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(off_l));
    f.instruction(&Instruction::LocalGet(es));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));

    f.instruction(&Instruction::LocalGet(p_a));
    f.instruction(&Instruction::LocalGet(off_l));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::I64ExtendI32U);
    f.instruction(&Instruction::LocalSet(tmp64));

    f.instruction(&Instruction::LocalGet(p_a));
    f.instruction(&Instruction::LocalGet(off_l));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(p_b));
    f.instruction(&Instruction::LocalGet(off_l));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));

    f.instruction(&Instruction::LocalGet(p_b));
    f.instruction(&Instruction::LocalGet(off_l));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(tmp64));
    f.instruction(&Instruction::I32WrapI64);
    f.instruction(&Instruction::I32Store8(ma(0, 0)));

    f.instruction(&Instruction::LocalGet(off_l));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(off_l));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
}

/// Emits an overlap-safe byte copy (`memmove`) in pure Wasm MVP (no `bulk-memory` required).
fn emit_memmove_loop(f: &mut Function, dst: u32, src: u32, len: u32, i: u32) {
    f.instruction(&Instruction::LocalGet(dst));
    f.instruction(&Instruction::LocalGet(src));
    f.instruction(&Instruction::I32GtU);
    f.instruction(&Instruction::LocalGet(dst));
    f.instruction(&Instruction::LocalGet(src));
    f.instruction(&Instruction::LocalGet(len));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(len));
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::LocalGet(dst));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(src));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Block(BlockType::Empty));
    f.instruction(&Instruction::Loop(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::LocalGet(len));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::BrIf(1));
    f.instruction(&Instruction::LocalGet(dst));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalGet(src));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Load8U(ma(0, 0)));
    f.instruction(&Instruction::I32Store8(ma(0, 0)));
    f.instruction(&Instruction::LocalGet(i));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(i));
    f.instruction(&Instruction::Br(0));
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
    f.instruction(&Instruction::End);
}

/// `$vec_push_bytes(v: i32, src: i32) -> i32` for plain-bytes (`tag == 0`) elements.
/// Alias-safe when `src` points inside `v.data` across grow or CoW clone.
fn fn_vec_push_bytes(off: u32) -> Function {
    // params: 0=v, 1=src
    // locals: 2=len, 3=es, 4=old_data, 5=in_old, 6=src_off, 7=u, 8=dst, 9=eff_src, 10=i
    let mut f = Function::new([(9, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(2));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(6));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::Call(off + RT_VEC_ENSURE_UNIQUE));
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(8));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalSet(9));
    f.instruction(&Instruction::End);

    emit_memmove_loop(&mut f, 8, 9, 3, 10);

    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::End);
    f
}

/// `$vec_set_bytes(v: i32, idx: i32, src: i32) -> i32` for plain-bytes (`tag == 0`) elements.
/// Bounds-checks matching `fn_vec_set64` (traps if OOB) and handles overlapping `src`.
fn fn_vec_set_bytes(off: u32) -> Function {
    // params: 0=v, 1=idx, 2=src
    // locals: 3=len, 4=es, 5=old_data, 6=in_old, 7=src_off, 8=u, 9=dst, 10=eff_src, 11=i
    let mut f = Function::new([(9, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalSet(3));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(4));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Ne);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::I32LtU);
    f.instruction(&Instruction::I32And);
    f.instruction(&Instruction::LocalSet(6));

    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(7));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(off + RT_VEC_ENSURE_UNIQUE));
    f.instruction(&Instruction::LocalSet(8));

    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(9));

    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(7));
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::Else);
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::LocalSet(10));
    f.instruction(&Instruction::End);

    emit_memmove_loop(&mut f, 9, 10, 4, 11);

    f.instruction(&Instruction::LocalGet(8));
    f.instruction(&Instruction::End);
    f
}

/// `$vec_pop_bytes(v: i32, out_ptr: i32, out_has_ptr: i32) -> i32` for plain-bytes (`tag == 0`) elements.
/// Mirrors `gob_vec_pop64` empty & CoW semantics.
fn fn_vec_pop_bytes(off: u32) -> Function {
    // params: 0=v, 1=out_ptr, 2=out_has_ptr
    // locals: 3=len, 4=u, 5=new_len, 6=es, 7=src, 8=i
    let mut f = Function::new([(6, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::LocalTee(3));
    f.instruction(&Instruction::I32Eqz);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::Return);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Const(0));
    f.instruction(&Instruction::Call(off + RT_VEC_ENSURE_UNIQUE));
    f.instruction(&Instruction::LocalSet(4));

    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Sub);
    f.instruction(&Instruction::LocalSet(5));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(6));

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::LocalGet(6));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(7));

    emit_memmove_loop(&mut f, 1, 7, 6, 8);

    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::LocalGet(5));
    f.instruction(&Instruction::I32Store(ma(4, 2)));
    f.instruction(&Instruction::LocalGet(2));
    f.instruction(&Instruction::I32Const(1));
    f.instruction(&Instruction::I32Store(ma(0, 2)));
    f.instruction(&Instruction::LocalGet(4));
    f.instruction(&Instruction::End);
    f
}

/// `$vec_get_bytes(v: i32, idx: i32, out_ptr: i32)` for plain-bytes (`tag == 0`) elements (traps if OOB).
fn fn_vec_get_bytes(_off: u32) -> Function {
    // params: 0=v, 1=idx, 2=out_ptr
    // locals: 3=es, 4=src, 5=i
    let mut f = Function::new([(3, ValType::I32)]);
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(4, 2)));
    f.instruction(&Instruction::I32GeU);
    f.instruction(&Instruction::If(BlockType::Empty));
    f.instruction(&Instruction::Unreachable);
    f.instruction(&Instruction::End);

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(12, 2)));
    f.instruction(&Instruction::LocalSet(3));

    f.instruction(&Instruction::LocalGet(0));
    f.instruction(&Instruction::I32Load(ma(16, 2)));
    f.instruction(&Instruction::LocalGet(1));
    f.instruction(&Instruction::LocalGet(3));
    f.instruction(&Instruction::I32Mul);
    f.instruction(&Instruction::I32Add);
    f.instruction(&Instruction::LocalSet(4));

    emit_memmove_loop(&mut f, 2, 4, 3, 5);
    f.instruction(&Instruction::End);
    f
}
