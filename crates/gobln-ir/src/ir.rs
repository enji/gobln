use std::collections::BTreeSet;
use std::fmt::Write as _;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FuncId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StructId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EnumId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ArrayLayoutId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StringId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DictId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourceLocId(pub u32);

/// 1-based source location metadata for runtime panic diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceLoc {
    pub file: String,
    pub line: u32,
    pub col: u32,
}

/// Ownership annotation for GC-free implicit unique ownership & borrow inference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ownership {
    Owned,
    Borrowed,
}

/// Deallocation layout category for deterministic Perceus `RcDec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RcKind {
    /// Plain single-allocation object (`StructPtr`, `EnumPtr`, `StringPtr`).
    Simple,
    /// Header + `data_ptr` at offset +16 (`VecPtr`, `HeapPtr`).
    WithDataAt16,
    /// Header + `data_ptr` at offset +20 (`DequePtr`).
    WithDataAt20,
    /// Header + `data_ptr` at offset +12 (`StringPtr`, `BitSetPtr`).
    WithDataAt12,
    /// Flat hash map/set header + `entries_ptr` (+16) + `buckets_ptr` (+20).
    Map,
    /// Dynamic effect dictionary header `[rc(+0), n_ops(+4), env_ptr(+8), slots...]`.
    /// When freed, also `RcDec`s non-null `env_ptr` (Simple).
    EffectDict,
    /// Managed FFI handle `[rc, 0, raw_ptr, free_fn]`; invokes `free_fn(raw_ptr)` when `rc == 0`.
    ManagedPtr,
    /// Immutable slice view `[rc, backing_vec, data_ptr, len]`; calls `rc_dec(backing_vec, WithDataAt16)` when `rc == 0`.
    Slice,
    /// Arbitrary-precision `BigInt` handle (`[rc, pad, payload, drop_fn]` on native; `[rc, sign, len, cap, limbs_ptr]` on Wasm).
    BigInt,
    /// Tier 2 closure environment block (`[rc, drop_fn, captured_fields...]`, code `9`).
    ClosureEnv,
    /// Sorted contiguous map header + `data_ptr` + key/val RC drop tags (code `10`).
    SortedMap,
    /// Rectangular 2D grid (code `11`).
    /// - Native (48B): `[rc(+0), width(+8), height(+16), elem_size(+24), data(+32), drop_fn(+40)]`
    /// - Wasm (24B): `[rc(+0), width(+4), height(+8), elem_size(+12), data_ptr(+16), elem_tag(+20)]`
    Grid,
    /// Compiled immutable `Regex` handle (`[rc, pad, payload, drop_fn]` on native, code `12`).
    Regex,
    /// Structure-of-arrays vector `SoaVec[T]` (code `13`): `[rc(+0), len(+8), cap(+16), ncols(+24),
    /// col_ptrs(+32), col_sizes(+32+8*ncols)]`; every column buffer is 32-byte aligned.
    SoaVec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IrType {
    Unit,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    Usize,
    F32,
    F64,
    Bool,
    StringPtr,
    StructPtr(StructId),
    /// Heap-allocated tagged union with 8-byte `[rc: i32, tag: i32]` header.
    EnumPtr(EnumId),
    /// Zero-payload enum lowered to a plain `i32` integer tag (zero heap allocation).
    EnumScalar(EnumId),
    /// Stack/inline fixed-size `Array[T, N]` (zero heap allocation, shadow-stack pointer).
    InlineArray(ArrayLayoutId),
    /// Heap FBIP contiguous `Vec[T]` / `Arena[T]` / `NonEmpty[T]`.
    VecPtr,
    /// FBIP RC-backed immutable view `Slice[T]` (`[rc, backing_vec, data_ptr, len]`).
    SlicePtr,
    /// Heap FBIP ring-buffer `Deque[T]`.
    DequePtr,
    /// Heap FBIP deterministic fixed-seed flat hash `Map[K, V]` / `Set[T]`.
    MapPtr,
    /// Heap FBIP sorted contiguous `SortedMap[K, V]`.
    SortedMapPtr,
    /// Heap FBIP binary min-heap `Heap[T]`.
    HeapPtr,
    /// Heap FBIP 2D flat row-major `Grid[T]`.
    GridPtr,
    /// Heap FBIP structure-of-arrays `SoaVec[T]` (one 32-byte aligned buffer per flat POD field).
    SoaVecPtr,
    /// Raw 32-byte aligned pointer to a single `SoaVec[T]` column buffer (loop parameter type).
    SoaColPtr,
    /// Heap FBIP dense `BitSet`.
    BitSetPtr,
    /// Static immortal trait dictionary pointer (`i32` offset in linear memory).
    DictPtr,
    /// Reference-counted algebraic effect dictionary pointer (`[rc, n_ops, env_ptr, slot_0, ...]`).
    EffectDictPtr,
    /// Opaque C ABI raw pointer (`std.ffi.RawPtr`).
    RawPtr,
    /// C ABI out-parameter buffer pointer (`std.ffi.OutBuf[T]`).
    OutBufPtr,
    /// FBIP reference-counted C handle (`std.ffi.ManagedPtr`).
    ManagedPtr,
    /// RC-managed arbitrary-precision signed integer (`std.bigint.BigInt`).
    BigIntPtr,
    /// RC-managed compiled UTF-8 regular expression handle (`std::regex::Regex`).
    RegexPtr,
    /// RC-managed SQLite handle (`sqlite::SqliteDb`, indirect drop via `RcKind::ManagedPtr`).
    SqlitePtr,
    /// RC-managed PostgreSQL handle (`postgres::PgClient`, indirect drop via `RcKind::ManagedPtr`).
    PgPtr,
    /// RC-managed hob backend handle (`hob::HobHandle`, indirect drop via `RcKind::ManagedPtr`).
    HobPtr,
    /// 2-word fat pointer `(code, env_ptr)` for Tier 2 erased `fn(A) -> B` values.
    /// - Wasm (`wasm32`): packed `i64` (`code: u32` low 32, `env_ptr: u32` high 32; `0` = non-capturing).
    /// - LLVM (64-bit): `{ ptr, ptr }` (`code: ptr`, `env_ptr: ptr`; `null` = non-capturing).
    FnPtr,
}

impl IrType {
    pub fn is_unsigned_int(self) -> bool {
        matches!(
            self,
            Self::U8 | Self::U16 | Self::U32 | Self::U64 | Self::Usize
        )
    }

    pub fn is_int(self) -> bool {
        matches!(
            self,
            Self::I32 | Self::I64 | Self::U8 | Self::U16 | Self::U32 | Self::U64 | Self::Usize
        )
    }

    pub fn is_heap_rc(self) -> bool {
        self.rc_kind().is_some()
    }

    /// True strictly for unambiguous non-RC scalar primitives whose `Vec[T]` storage layout is
    /// fixed at compile time (`1 B` for `u8`, `4 B` for `i32/u16/u32/f32/bool`, `8 B` for
    /// `i64/u64/usize/f64`). Excludes `FnPtr`, pointers, containers, POD structs, enums, and RC slots.
    pub fn is_static_scalar_vec_elem(self) -> bool {
        matches!(
            self,
            Self::U8
                | Self::I32
                | Self::U16
                | Self::U32
                | Self::F32
                | Self::Bool
                | Self::I64
                | Self::U64
                | Self::Usize
                | Self::F64
        )
    }

    pub fn rc_kind(self) -> Option<RcKind> {
        match self {
            Self::StructPtr(_) | Self::EnumPtr(_) => Some(RcKind::Simple),
            Self::VecPtr | Self::HeapPtr => Some(RcKind::WithDataAt16),
            Self::GridPtr => Some(RcKind::Grid),
            Self::SoaVecPtr => Some(RcKind::SoaVec),
            Self::DequePtr => Some(RcKind::WithDataAt20),
            Self::StringPtr | Self::BitSetPtr => Some(RcKind::WithDataAt12),
            Self::SortedMapPtr => Some(RcKind::SortedMap),
            Self::MapPtr => Some(RcKind::Map),
            Self::EffectDictPtr => Some(RcKind::EffectDict),
            Self::ManagedPtr | Self::SqlitePtr | Self::PgPtr | Self::HobPtr => {
                Some(RcKind::ManagedPtr)
            }
            Self::SlicePtr => Some(RcKind::Slice),
            Self::BigIntPtr => Some(RcKind::BigInt),
            Self::RegexPtr => Some(RcKind::Regex),
            Self::FnPtr => Some(RcKind::ClosureEnv),
            Self::Unit
            | Self::I32
            | Self::I64
            | Self::U8
            | Self::U16
            | Self::U32
            | Self::U64
            | Self::Usize
            | Self::F32
            | Self::F64
            | Self::Bool
            | Self::EnumScalar(_)
            | Self::InlineArray(_)
            | Self::DictPtr
            | Self::SoaColPtr
            | Self::RawPtr
            | Self::OutBufPtr => None,
        }
    }

    /// Byte size when stored inside a heap object (struct/enum/collection element).
    pub fn storage_size(self) -> u32 {
        match self {
            Self::Unit => 0,
            Self::U8 => 1,
            Self::I64 | Self::U64 | Self::Usize | Self::F64 | Self::FnPtr => 8,
            Self::I32
            | Self::U16
            | Self::U32
            | Self::F32
            | Self::Bool
            | Self::StringPtr
            | Self::StructPtr(_)
            | Self::EnumPtr(_)
            | Self::EnumScalar(_)
            | Self::InlineArray(_)
            | Self::VecPtr
            | Self::SlicePtr
            | Self::DequePtr
            | Self::MapPtr
            | Self::SortedMapPtr
            | Self::HeapPtr
            | Self::GridPtr
            | Self::SoaVecPtr
            | Self::SoaColPtr
            | Self::BitSetPtr
            | Self::DictPtr
            | Self::EffectDictPtr
            | Self::RawPtr
            | Self::OutBufPtr
            | Self::ManagedPtr
            | Self::BigIntPtr
            | Self::RegexPtr
            | Self::SqlitePtr
            | Self::PgPtr
            | Self::HobPtr => 4,
        }
    }

    pub fn storage_align(self) -> u32 {
        match self {
            Self::Unit | Self::U8 => 1,
            Self::I64 | Self::U64 | Self::Usize | Self::F64 | Self::FnPtr => 8,
            _ => 4,
        }
    }
}

#[derive(Debug, Clone)]
pub struct InlineArrayLayout {
    pub id: ArrayLayoutId,
    pub elem_ty: IrType,
    pub len: u32,
    pub elem_size: u32,
    pub total_size: u32,
}

#[derive(Debug, Clone)]
pub struct FieldLayout {
    pub name: String,
    pub ty: IrType,
    pub offset: u32,
    pub size: u32,
}

#[derive(Debug, Clone)]
pub struct StructLayout {
    pub id: StructId,
    pub name: String,
    /// True when annotated with `derive(CRepr)` for C ABI interop.
    pub is_c_repr: bool,
    /// True when this struct is a Tier 2 boxed closure environment (`RcKind::ClosureEnv`).
    pub is_closure_env: bool,
    /// Total allocation size in bytes (including 8-byte `[rc: i32, size: i32]` header, 8-byte aligned).
    pub total_size: u32,
    pub fields: Vec<FieldLayout>,
}

#[derive(Debug, Clone)]
pub struct VariantLayout {
    pub tag: u32,
    pub name: String,
    /// Total allocation size in bytes (including 8-byte `[rc: i32, tag: i32]` header, 8-byte aligned).
    pub total_size: u32,
    pub payloads: Vec<FieldLayout>,
}

#[derive(Debug, Clone)]
pub struct EnumLayout {
    pub id: EnumId,
    pub name: String,
    /// True when all variants have zero payloads (lowers to plain `i32` tags with zero allocation).
    pub is_unit_only: bool,
    pub variants: Vec<VariantLayout>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Udiv,
    Rem,
    Urem,
    BitAnd,
    BitXor,
    BitOr,
    Shl,
    Shr,
    Lshr,
    Eq,
    Ne,
    Lt,
    Ult,
    Le,
    Ule,
    Gt,
    Ugt,
    Ge,
    Uge,
    /// IEEE 754-2019 `minimum` (propagates `NaN`, orders `-0.0 < +0.0`).
    FloatMin,
    /// IEEE 754-2019 `maximum` (propagates `NaN`, orders `-0.0 < +0.0`).
    FloatMax,
    /// Opt-in reassociative floating-point addition (`fadd reassoc`), emitted solely on the
    /// accumulator reduction step of `.sum_reassoc()` (no `contract`/`nnan`/`ninf`/`fast`).
    FaddReassoc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrBitUnaryOp {
    Popcount,
    LeadingZeros,
    TrailingZeros,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrMathF64UnaryOp {
    Sqrt,
    Cbrt,
    Floor,
    Ceil,
    Round,
    Abs,
    Ln,
    Log2,
    Log10,
    Exp,
    Sin,
    Cos,
    Tan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrMathF64BinaryOp {
    Hypot,
    Atan2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrBigIntUnaryOp {
    Neg,
    Abs,
    BitLen,
    Signum,
    IsZero,
    Hash,
    ToString,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrBigIntBinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Gcd,
    Eq,
    Cmp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrUnOp {
    Neg,
    Not,
    BitNot,
    FloatAbs,
    FloatFloor,
    FloatCeil,
    FloatRound,
    FloatTrunc,
    FloatSqrt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrDbTxOp {
    Begin,
    Commit,
    Rollback,
}

/// Backing buffer kind for a fused loop pointer parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FusedBufKind {
    /// 32-byte aligned `SoaVec[T]` column buffer (`align 32`, natural element size incl. `i1` for `bool`).
    SoaCol,
    /// 16-byte aligned `Vec[T]` data buffer (NO `align 32`; 4-byte `i32` slot for `bool`).
    VecBuf,
}

/// Deduplicated buffer/column argument descriptor for `IrInst::SoaFusedMapCol` / `SoaFusedFold`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoaColArg {
    pub kind: FusedBufKind,
    /// `0` = uniqued `dst_vec` (for `SoaFusedMapCol`), `k >= 1` = `src_vecs[k - 1]`.
    /// For `SoaFusedFold`, indexes `src_vecs[vec_slot]`.
    pub vec_slot: u32,
    pub col_idx: u32,
    /// `true` only for slot 0 of `SoaFusedMapCol` (the overwritten destination buffer/column).
    pub is_writable: bool,
    /// `true` when guaranteed not to alias any other buffer parameter.
    pub noalias: bool,
}

#[derive(Debug, Clone)]
pub enum IrInst {
    ConstI32 {
        dst: LocalId,
        val: i32,
    },
    ConstI64 {
        dst: LocalId,
        val: i64,
    },
    ConstU8 {
        dst: LocalId,
        val: u8,
    },
    ConstU16 {
        dst: LocalId,
        val: u16,
    },
    ConstU32 {
        dst: LocalId,
        val: u32,
    },
    ConstU64 {
        dst: LocalId,
        val: u64,
    },
    ConstUsize {
        dst: LocalId,
        val: u64,
    },
    ConstF32 {
        dst: LocalId,
        val: f32,
    },
    ConstF64 {
        dst: LocalId,
        val: f64,
    },
    ConstBool {
        dst: LocalId,
        val: bool,
    },
    ConstStr {
        dst: LocalId,
        str_id: StringId,
    },
    Copy {
        dst: LocalId,
        src: LocalId,
    },
    /// Same-bit-width primitive bit reinterpretation (`bitcast[Target](expr)`).
    Bitcast {
        dst: LocalId,
        src: LocalId,
        from_ty: IrType,
        to_ty: IrType,
    },
    /// Lossless numeric widening (`i32->i64`, `f32->f64`, `i32->f64`).
    Widen {
        dst: LocalId,
        src: LocalId,
        from_ty: IrType,
        to_ty: IrType,
    },
    /// Checked numeric narrowing primitive cast emitted inside a range-checked `narrow[T]` branch.
    NarrowCast {
        dst: LocalId,
        src: LocalId,
        from_ty: IrType,
        to_ty: IrType,
    },
    /// Explicit primitive numeric cast (`expr as Target`).
    IntCast {
        dst: LocalId,
        src: LocalId,
        from_ty: IrType,
        to_ty: IrType,
    },
    /// Saturating subtraction (`saturating_sub(lhs, rhs)`), clamping to 0 (unsigned) or MIN/MAX (signed).
    SaturatingSub {
        dst: LocalId,
        operand_ty: IrType,
        lhs: LocalId,
        rhs: LocalId,
    },
    BinOp {
        dst: LocalId,
        op: IrBinOp,
        operand_ty: IrType,
        lhs: LocalId,
        rhs: LocalId,
    },
    UnOp {
        dst: LocalId,
        op: IrUnOp,
        operand_ty: IrType,
        operand: LocalId,
    },
    StructNew {
        dst: LocalId,
        struct_id: StructId,
        fields: Vec<LocalId>,
    },
    StructGet {
        dst: LocalId,
        base: LocalId,
        struct_id: StructId,
        field_idx: usize,
    },
    StructSetInPlace {
        base: LocalId,
        struct_id: StructId,
        field_idx: usize,
        value: LocalId,
    },
    EnumNew {
        dst: LocalId,
        enum_id: EnumId,
        tag: u32,
        payloads: Vec<LocalId>,
    },
    EnumTag {
        dst: LocalId,
        enum_id: EnumId,
        base: LocalId,
    },
    EnumPayloadGet {
        dst: LocalId,
        base: LocalId,
        enum_id: EnumId,
        tag: u32,
        field_idx: usize,
    },

    // ===== Inline Fixed-Size Stack Array[T, N] (Stack `rc = -1`, Heap RC `rc = 1` on escape) =====
    InlineArrayNew {
        dst: LocalId,
        layout_id: ArrayLayoutId,
        elems: Vec<LocalId>,
        heap: bool,
    },
    /// Static bounds-checked constant index load (ZERO runtime bounds check).
    InlineArrayGetConst {
        dst: LocalId,
        base: LocalId,
        layout_id: ArrayLayoutId,
        idx: u32,
    },
    InlineArrayGetDyn {
        dst: LocalId,
        base: LocalId,
        layout_id: ArrayLayoutId,
        index: LocalId,
        index_ty: IrType,
    },
    InlineArraySet {
        dst: LocalId,
        base: LocalId,
        layout_id: ArrayLayoutId,
        index: LocalId,
        index_ty: IrType,
        value: LocalId,
        heap: bool,
    },
    InlineArrayFromVec {
        dst: LocalId,
        vec: LocalId,
        layout_id: ArrayLayoutId,
        opt_enum_id: EnumId,
    },
    /// Drops all heap-RC elements inside a non-escaping stack-allocated `InlineArray[T, N]`
    /// without freeing the stack slot itself.
    InlineArrayDropElems {
        arr: LocalId,
        layout_id: ArrayLayoutId,
    },

    // ===== String (FBIP Single-Buffer Construction) =====
    StringLen {
        dst: LocalId,
        s: LocalId,
    },
    StringConcat {
        dst: LocalId,
        a: LocalId,
        b: LocalId,
    },
    StringEq {
        dst: LocalId,
        a: LocalId,
        b: LocalId,
    },
    StringCmp {
        dst: LocalId,
        a: LocalId,
        b: LocalId,
    },
    StringWithCapacity {
        dst: LocalId,
        cap: LocalId,
    },
    /// FBIP: appends `suffix` into `base` in-place when `rc == 1`, CoW when `rc > 1` or static.
    StringAppend {
        dst: LocalId,
        base: LocalId,
        suffix: LocalId,
    },
    /// FBIP: appends a Unicode scalar `ch` into `base` in-place when `rc == 1`.
    StringPushChar {
        dst: LocalId,
        base: LocalId,
        ch: LocalId,
    },
    /// Consumes a UTF-8-validated `Vec[u8]` (`elem_size = 1`) and returns a `String`.
    /// Steals `(len, cap, data)` in `O(1)` when `rc == 1`, returns static empty sentinel when
    /// `len == 0` (calling `rc_dec` on `vec` so `cap > 0` buffers never leak), and falls back to
    /// `O(N)` `memcpy` + `rc_dec(vec)` when `rc >= 2`.
    StringFromUtf8Bytes {
        dst: LocalId,
        vec: LocalId,
    },
    /// Consumes a `String` and returns a `Vec[u8]` (`elem_size = 1`) for non-fused `string::bytes`.
    /// Steals `(len, cap, data)` in `O(1)` when heap-allocated with `rc == 1`, returns an empty
    /// `Vec[u8]` when `len == 0` (calling `rc_dec` on `s`), and falls back to `O(N)` `memcpy` +
    /// `rc_dec(s)` for static literals (`rc == -1`, inline bytes) and shared strings (`rc >= 2`).
    U8VecFromString {
        dst: LocalId,
        s: LocalId,
    },
    StringJoin {
        dst: LocalId,
        vec: LocalId,
        sep: LocalId,
    },
    StringLines {
        dst: LocalId,
        s: LocalId,
    },
    /// Load raw UTF-8 byte (`u8`) at byte offset `index` (`i64`).
    StringByteAt {
        dst: LocalId,
        s: LocalId,
        index: LocalId,
    },
    /// Decode one UTF-8 scalar value at byte offset `pos` (`i64`).
    /// Returns packed `i64`: `(byte_len << 32) | (unicode_scalar_u32)`.
    StringDecodeChar {
        dst: LocalId,
        s: LocalId,
        pos: LocalId,
    },
    /// Strictly parse UTF-8 `String` into `f64` or `f32`.
    /// Writes `dst_err: I32` (`-1` on `Ok`, else `ParseError` tag: `0=Empty, 1=InvalidDigit, 2=Overflow`)
    /// and `dst_val: F64`/`F32`.
    StringParseFloat {
        dst_err: LocalId,
        dst_val: LocalId,
        s: LocalId,
        is_f32: bool,
    },

    // ===== Built-in Show / Hash / FromStr / Testing =====
    ShowPrim {
        dst: LocalId,
        val: LocalId,
        val_ty: IrType,
        is_char: bool,
    },
    /// Exact fixed-point decimal formatting (`digits <= 1024`, traps if exceeded).
    FloatFormatFixed {
        dst: LocalId,
        val: LocalId,
        val_ty: IrType,
        digits: LocalId,
    },
    HashPrim {
        dst: LocalId,
        val: LocalId,
        val_ty: IrType,
    },
    HashCombine {
        dst: LocalId,
        h1: LocalId,
        h2: LocalId,
    },
    FromStrPrim {
        dst: LocalId,
        s: LocalId,
        target_ty: IrType,
        opt_enum_id: EnumId,
    },
    Assert {
        cond: LocalId,
        msg: Option<LocalId>,
    },

    // ===== Trait Dictionary Passing =====
    DictNew {
        dst: LocalId,
        dict_id: DictId,
    },
    DictCall {
        dst: Option<LocalId>,
        dict: LocalId,
        method_idx: usize,
        args: Vec<LocalId>,
        arg_tys: Vec<IrType>,
        ret_ty: IrType,
    },

    // ===== FBIP Dynamic Vec[T] / Arena[T] / NonEmpty[T] =====
    VecNew {
        dst: LocalId,
        elem_ty: IrType,
    },
    VecWithCapacity {
        dst: LocalId,
        elem_ty: IrType,
        cap: LocalId,
    },
    /// Allocates a packed `Vec[u8]` (`elem_size = 1`, `rc = 1`) filled with `val` when `count > 0`
    /// (signed `i64`), lowering to `@llvm.memset.p0.i64` on LLVM and `memory.fill` on Core Wasm.
    /// Non-positive `count` returns an empty `Vec[u8]` matching `VecWithCapacity` + `VecPush` loop.
    VecRepeatByte {
        dst: LocalId,
        val: LocalId,
        count: LocalId,
    },
    VecFromElems {
        dst: LocalId,
        elem_ty: IrType,
        elems: Vec<LocalId>,
    },
    VecFromInlineArray {
        dst: LocalId,
        arr: LocalId,
        layout_id: ArrayLayoutId,
    },
    VecLen {
        dst: LocalId,
        vec: LocalId,
    },
    VecGetRaw {
        dst: LocalId,
        vec: LocalId,
        index: LocalId,
        index_ty: IrType,
        elem_ty: IrType,
    },
    VecGetOpt {
        dst: LocalId,
        vec: LocalId,
        index: LocalId,
        index_ty: IrType,
        elem_ty: IrType,
        opt_enum_id: EnumId,
    },
    /// FBIP: mutates in-place when `rc == 1`, CoW when `rc > 1`.
    VecPush {
        dst: LocalId,
        vec: LocalId,
        val: LocalId,
        elem_ty: IrType,
    },
    /// FBIP: mutates in-place when `rc == 1`, CoW when `rc > 1`.
    VecSet {
        dst: LocalId,
        vec: LocalId,
        index: LocalId,
        index_ty: IrType,
        val: LocalId,
        elem_ty: IrType,
    },
    /// Loads the raw element buffer pointer (`data_ptr`, non-RC `RawPtr`) of a `Vec[T]`.
    /// Emitted strictly inside a versioned fast-loop entry block after guard checks pass.
    VecDataPtr {
        dst: LocalId,
        vec: LocalId,
        elem_ty: IrType,
    },
    /// Unchecked scalar element read from a pre-extracted `data_ptr`.
    /// Retains `vec` as a non-consuming borrowed use so `rc.rs` never drops `vec` while `data_ptr` is live.
    VecGetUnchecked {
        dst: LocalId,
        vec: LocalId,
        data_ptr: LocalId,
        index: LocalId,
        index_ty: IrType,
        elem_ty: IrType,
    },
    /// Unchecked scalar element write into a pre-extracted `data_ptr` on a uniquely owned (`rc == 1`) `Vec`.
    /// Consumes `vec` and returns `dst` (= `vec`), mirroring `VecSet` ownership threading.
    VecSetUnchecked {
        dst: LocalId,
        vec: LocalId,
        data_ptr: LocalId,
        index: LocalId,
        index_ty: IrType,
        val: LocalId,
        elem_ty: IrType,
    },
    /// Fused inline field read from a `Vec[POD]` element (avoids boxing a temporary `StructPtr`).
    VecFieldGet {
        dst: LocalId,
        vec: LocalId,
        index: LocalId,
        index_ty: IrType,
        struct_id: StructId,
        field_idx: usize,
        check_bounds: bool,
    },
    /// Fused inline field read from a `Slice[POD]` element (avoids boxing a temporary `StructPtr`).
    SliceFieldGet {
        dst: LocalId,
        slice: LocalId,
        index: LocalId,
        index_ty: IrType,
        struct_id: StructId,
        field_idx: usize,
        check_bounds: bool,
    },
    /// Fused inline field write into a `Vec[POD]` element (FBIP in-place when `rc == 1`, CoW when `rc > 1`, zero temp alloc).
    VecSetFields {
        dst: LocalId,
        vec: LocalId,
        index: LocalId,
        index_ty: IrType,
        struct_id: StructId,
        /// `None` entries are proven unchanged from the same `(vec, index)` cell and skipped by backends.
        fields: Vec<Option<LocalId>>,
        /// When `false`, strictly dominated by a bounds check on the same length-equivalent `(vec, index)`.
        check_bounds: bool,
        /// When `true`, uniqueness (`rc == 1`) is guaranteed by a hoisted preheader `VecEnsureUnique`.
        assume_unique: bool,
    },
    /// FBIP: mutates in-place when `rc == 1`, CoW when `rc > 1`. Returns `(Vec[T], Option[T])`.
    VecPop {
        dst: LocalId,
        vec: LocalId,
        elem_ty: IrType,
        tuple_sid: StructId,
        opt_enum_id: EnumId,
    },
    /// FBIP: reverses `Vec[T]` in-place when `rc == 1`, CoW allocates reversed copy when `rc > 1`.
    VecReverse {
        dst: LocalId,
        vec: LocalId,
        elem_ty: IrType,
    },
    /// FBIP: ensures `vec` is uniquely owned (`rc == 1`) with room for `len + extra_cap` elements.
    VecEnsureUnique {
        dst: LocalId,
        vec: LocalId,
        extra_cap: LocalId,
        elem_ty: IrType,
    },
    /// FBIP: swaps `vec[i]` and `vec[j]` in-place when `rc == 1` (CoW when `rc > 1`, traps if OOB).
    VecSwap {
        dst: LocalId,
        vec: LocalId,
        i: LocalId,
        j: LocalId,
        elem_ty: IrType,
    },
    /// FBIP: appends `ys` onto `xs` reusing `xs`'s buffer when `rc == 1` (consumes both `xs` and `ys`).
    VecAppend {
        dst: LocalId,
        xs: LocalId,
        ys: LocalId,
        elem_ty: IrType,
    },
    /// FBIP: truncates `vec` length to `new_len` in-place when `rc == 1` (CoW when `rc > 1`).
    VecTruncate {
        dst: LocalId,
        vec: LocalId,
        new_len: LocalId,
        elem_ty: IrType,
    },
    /// FBIP cleanup: when `vec`'s `rc == 1`, decrements the refcount of every heap-RC element and resets `len = 0`.
    VecDropElems {
        vec: LocalId,
        elem_kind: RcKind,
    },

    // ===== FBIP Slice[T] (RC-Backed Immutable View) =====
    /// Creates a heap-allocated `Slice[T]` from `vec[start..end]`, incrementing `vec.rc` (traps if `start > end || end > len`).
    SliceFromVec {
        dst: LocalId,
        vec: LocalId,
        start: LocalId,
        end: LocalId,
    },
    /// Creates a heap-allocated sub-slice from `slice[start..end]`, retaining `slice.backing_vec` (traps if out of bounds).
    SliceFromSlice {
        dst: LocalId,
        slice: LocalId,
        start: LocalId,
        end: LocalId,
    },
    SliceLen {
        dst: LocalId,
        slice: LocalId,
    },
    /// Bounds-checked element read from `slice[index]` (traps if out of bounds).
    SliceGetRaw {
        dst: LocalId,
        slice: LocalId,
        index: LocalId,
        index_ty: IrType,
        elem_ty: IrType,
    },
    SliceGetOpt {
        dst: LocalId,
        slice: LocalId,
        index: LocalId,
        index_ty: IrType,
        elem_ty: IrType,
        opt_enum_id: EnumId,
    },
    /// Copies slice elements into a fresh owned `Vec[T]` (incrementing RC on heap-RC elements).
    SliceToVec {
        dst: LocalId,
        slice: LocalId,
        elem_ty: IrType,
    },
    /// Allocates a single reusable stack-backed `Slice` header (`rc = -1`) for zero-alloc fused `windows` loops.
    SliceViewAlloc {
        dst: LocalId,
    },
    /// Updates a reusable stack-backed `Slice` header in-place (`backing_vec`, `data_ptr`, `len`) without heap allocation.
    SliceViewSet {
        view: LocalId,
        src: LocalId,
        start: LocalId,
        len: LocalId,
        from_slice: bool,
    },

    // ===== FBIP Deque[T] =====
    DequeNew {
        dst: LocalId,
        elem_ty: IrType,
    },
    DequeLen {
        dst: LocalId,
        deque: LocalId,
    },
    DequePush {
        dst: LocalId,
        deque: LocalId,
        val: LocalId,
        elem_ty: IrType,
        front: bool,
    },
    DequePop {
        dst: LocalId,
        deque: LocalId,
        elem_ty: IrType,
        front: bool,
        tuple_sid: StructId,
        opt_enum_id: EnumId,
    },
    DequeGetRaw {
        dst: LocalId,
        deque: LocalId,
        index: LocalId,
        elem_ty: IrType,
    },
    DequeGetOpt {
        dst: LocalId,
        deque: LocalId,
        index: LocalId,
        elem_ty: IrType,
        opt_enum_id: EnumId,
    },

    // ===== Deterministic Fixed-Seed Flat Hash Map[K, V] & Set[T] =====
    MapNew {
        dst: LocalId,
        key_is_str: bool,
        key_ty: IrType,
        val_ty: IrType,
        hash_fn: Option<FuncId>,
        eq_fn: Option<FuncId>,
    },
    MapLen {
        dst: LocalId,
        map: LocalId,
    },
    MapInsert {
        dst: LocalId,
        map: LocalId,
        key: LocalId,
        val: LocalId,
        key_ty: IrType,
        val_ty: IrType,
    },
    MapGet {
        dst: LocalId,
        map: LocalId,
        key: LocalId,
        key_ty: IrType,
        val_ty: IrType,
        opt_enum_id: EnumId,
    },
    MapContains {
        dst: LocalId,
        map: LocalId,
        key: LocalId,
        key_ty: IrType,
    },
    MapRemove {
        dst: LocalId,
        map: LocalId,
        key: LocalId,
        key_ty: IrType,
    },
    MapKeys {
        dst: LocalId,
        map: LocalId,
        key_ty: IrType,
    },
    MapValues {
        dst: LocalId,
        map: LocalId,
        val_ty: IrType,
    },
    /// Low-level deterministic insertion-order iteration hooks for loop fusion.
    MapUsedEntries {
        dst: LocalId,
        map: LocalId,
    },
    MapEntryLive {
        dst: LocalId,
        map: LocalId,
        slot: LocalId,
    },
    MapEntryKey {
        dst: LocalId,
        map: LocalId,
        slot: LocalId,
        key_ty: IrType,
    },
    MapEntryVal {
        dst: LocalId,
        map: LocalId,
        slot: LocalId,
        val_ty: IrType,
    },

    // ===== SortedMap[K, V] =====
    SortedMapNew {
        dst: LocalId,
        key_is_str: bool,
        key_ty: IrType,
        val_ty: IrType,
        cmp_fn: Option<FuncId>,
    },
    SortedMapLen {
        dst: LocalId,
        map: LocalId,
    },
    SortedMapInsert {
        dst: LocalId,
        map: LocalId,
        key: LocalId,
        val: LocalId,
        key_ty: IrType,
        val_ty: IrType,
    },
    SortedMapGet {
        dst: LocalId,
        map: LocalId,
        key: LocalId,
        key_ty: IrType,
        val_ty: IrType,
        opt_enum_id: EnumId,
    },
    SortedMapMinKey {
        dst: LocalId,
        map: LocalId,
        key_ty: IrType,
        opt_enum_id: EnumId,
    },
    SortedMapKeys {
        dst: LocalId,
        map: LocalId,
        key_ty: IrType,
    },
    SortedMapEntryKey {
        dst: LocalId,
        map: LocalId,
        idx: LocalId,
        key_ty: IrType,
    },
    SortedMapEntryVal {
        dst: LocalId,
        map: LocalId,
        idx: LocalId,
        val_ty: IrType,
    },

    // ===== Binary Min-Heap Heap[T] =====
    HeapNew {
        dst: LocalId,
        elem_ty: IrType,
    },
    HeapLen {
        dst: LocalId,
        heap: LocalId,
    },
    HeapPush {
        dst: LocalId,
        heap: LocalId,
        val: LocalId,
        elem_ty: IrType,
    },
    HeapPeek {
        dst: LocalId,
        heap: LocalId,
        elem_ty: IrType,
        opt_enum_id: EnumId,
    },
    HeapPop {
        dst: LocalId,
        heap: LocalId,
        elem_ty: IrType,
        tuple_sid: StructId,
        opt_enum_id: EnumId,
    },

    // ===== Grid[T] =====
    GridNew {
        dst: LocalId,
        width: LocalId,
        height: LocalId,
        fill: LocalId,
        elem_ty: IrType,
    },
    GridWidth {
        dst: LocalId,
        grid: LocalId,
    },
    GridHeight {
        dst: LocalId,
        grid: LocalId,
    },
    GridGet {
        dst: LocalId,
        grid: LocalId,
        x: LocalId,
        y: LocalId,
        elem_ty: IrType,
        opt_enum_id: EnumId,
    },
    /// Unchecked flat row-major read from `Grid[T]` backing storage (used by fused `grid.entries()`).
    GridGetRaw {
        dst: LocalId,
        grid: LocalId,
        index: LocalId,
        elem_ty: IrType,
    },
    GridSet {
        dst: LocalId,
        grid: LocalId,
        x: LocalId,
        y: LocalId,
        val: LocalId,
        elem_ty: IrType,
    },

    // ===== SoaVec[T] (Phase 1: flat POD, 32-byte aligned columns) =====
    /// Allocates an empty `SoaVec[T]` header whose columns have the byte sizes of `struct_id`'s fields.
    SoaNew {
        dst: LocalId,
        struct_id: StructId,
    },
    /// Allocates an empty `SoaVec[T]` with pre-allocated 32-byte aligned column buffers of
    /// `cap` elements each (`len = 0`), avoiding repeated doubling reallocs during init.
    SoaWithCapacity {
        dst: LocalId,
        struct_id: StructId,
        cap: LocalId,
    },
    /// Reads the shared element count of a `SoaVec[T]`.
    SoaLen {
        dst: LocalId,
        vec: LocalId,
    },
    /// FBIP push of one flat POD value (field values passed individually in declaration order).
    SoaPush {
        dst: LocalId,
        vec: LocalId,
        vals: Vec<LocalId>,
    },
    /// FBIP `swap_remove(idx)`; traps when `idx >= len`.
    SoaSwapRemove {
        dst: LocalId,
        vec: LocalId,
        index: LocalId,
    },
    /// Checked single-column read `s.field[idx]` (traps when out of bounds).
    SoaColGet {
        dst: LocalId,
        vec: LocalId,
        col: u32,
        index: LocalId,
        elem_ty: IrType,
    },
    /// FBIP checked single-column write `s.field.set(idx, val)`.
    SoaColSet {
        dst: LocalId,
        vec: LocalId,
        col: u32,
        index: LocalId,
        val: LocalId,
        elem_ty: IrType,
    },
    /// FBIP vectorized column update: `s.<dst_col>[i] = f(s.<dst_col>[i], s.<src_col>[i], captures...)`
    /// over `0..s.len()`, dispatched to the outlined `func` loop (hoisted length guard, unchecked body).
    SoaMapCol {
        dst: LocalId,
        vec: LocalId,
        dst_col: u32,
        src_col: u32,
        func: FuncId,
        capture_args: Vec<LocalId>,
    },
    /// FBIP fused multi-column `SoaVec` / `Vec` loop (`zip` + `map` + `write_col` / `write_vec`).
    /// Buffers are deduplicated; slot 0 is always the overwritten destination buffer/column.
    SoaFusedMapCol {
        dst: LocalId,
        dst_kind: FusedBufKind,
        dst_vec: LocalId,
        dst_col: u32,
        src_vecs: Vec<LocalId>,
        src_vec_kinds: Vec<FusedBufKind>,
        cols: Vec<SoaColArg>,
        ranges: Vec<(LocalId, LocalId)>,
        func: FuncId,
        capture_args: Vec<LocalId>,
    },
    /// Read-only fused `SoaVec` / `Vec` / `Range` scalar reduction (`zip` + `filter` + `map` + `fold` / `sum`).
    /// No `ensure_unique` is emitted; all source buffers are read-only.
    SoaFusedFold {
        dst: LocalId,
        src_vecs: Vec<LocalId>,
        src_vec_kinds: Vec<FusedBufKind>,
        cols: Vec<SoaColArg>,
        ranges: Vec<(LocalId, LocalId)>,
        init: LocalId,
        func: FuncId,
        capture_args: Vec<LocalId>,
        /// `true` only for opt-in `.sum_reassoc()`.
        reassoc: bool,
    },
    /// Unchecked scalar load from a raw column / `Vec` data pointer (outlined loop body only).
    SoaColLoad {
        dst: LocalId,
        ptr: LocalId,
        index: LocalId,
        elem_ty: IrType,
        is_vec_buf: bool,
    },
    /// Unchecked scalar store into a raw column / `Vec` data pointer (outlined loop body only).
    SoaColStore {
        ptr: LocalId,
        index: LocalId,
        val: LocalId,
        elem_ty: IrType,
        is_vec_buf: bool,
    },
    /// Induction-variable increment emitted as `add nuw i64` (outlined SoaVec loop body only).
    IndexAddNuw {
        dst: LocalId,
        lhs: LocalId,
        rhs: LocalId,
    },
    /// Strict IEEE 754 single-rounding fused multiply-add: `a * b + c` (`f32` / `f64`).
    Fma {
        dst: LocalId,
        a: LocalId,
        b: LocalId,
        c: LocalId,
        ty: IrType,
    },
    /// Branchless eager scalar selection: `if cond { then_val } else { else_val }`.
    Select {
        dst: LocalId,
        cond: LocalId,
        then_val: LocalId,
        else_val: LocalId,
        ty: IrType,
    },
    /// Portable approximate reciprocal square root: `1.0 / sqrt(val)` (`f32` / `f64`).
    RsqrtApprox {
        dst: LocalId,
        val: LocalId,
        ty: IrType,
    },

    // ===== BitSet =====
    BitSetNew {
        dst: LocalId,
    },
    BitSetInsert {
        dst: LocalId,
        bs: LocalId,
        bit: LocalId,
    },
    BitSetRemove {
        dst: LocalId,
        bs: LocalId,
        bit: LocalId,
    },
    BitSetContains {
        dst: LocalId,
        bs: LocalId,
        bit: LocalId,
    },
    BitSetLen {
        dst: LocalId,
        bs: LocalId,
    },

    // ===== Math & Bit Intrinsics (`std.math`) =====
    /// Widened 128-bit modular multiplication `((a as u128) * (b as u128)) % (modulus as u128)` as `u64`.
    MulModU64 {
        dst: LocalId,
        a: LocalId,
        b: LocalId,
        modulus: LocalId,
    },
    /// Hardware bit-count / zero-count intrinsics (`popcount`, `leading_zeros`, `trailing_zeros`) returning `u32`.
    BitUnary {
        dst: LocalId,
        op: IrBitUnaryOp,
        operand_ty: IrType,
        src: LocalId,
    },
    /// Hardware / libm unary `f64 -> f64` math primitives (`sqrt`, `cbrt`, `floor`, `ceil`, `round`, `abs`, `ln`, `log2`, `log10`, `exp`, `sin`, `cos`, `tan`).
    MathF64Unary {
        dst: LocalId,
        op: IrMathF64UnaryOp,
        src: LocalId,
    },
    /// Hardware / libm binary `(f64, f64) -> f64` math primitives (`hypot`, `atan2`).
    MathF64Binary {
        dst: LocalId,
        op: IrMathF64BinaryOp,
        lhs: LocalId,
        rhs: LocalId,
    },

    // ===== Perceus / FBIP Precise Reference Counting =====
    RcInc {
        ptr: LocalId,
    },
    RcDec {
        ptr: LocalId,
        kind: RcKind,
    },
    RcIsUnique {
        dst: LocalId,
        ptr: LocalId,
    },

    Call {
        dst: Option<LocalId>,
        func: FuncId,
        args: Vec<LocalId>,
    },
    /// Direct call to a function with multi-value return (`ret_multi == Some([t0, t1])`).
    CallMulti {
        dsts: Vec<LocalId>,
        func: FuncId,
        args: Vec<LocalId>,
    },
    /// Constructs a 2-word fat pointer `(thunk(func), 0)` for a non-capturing function.
    FnMake {
        dst: LocalId,
        func: FuncId,
    },
    /// Constructs a 2-word fat pointer `(func, env)` consuming `env` (`is_closure_env == true`).
    ClosureMake {
        dst: LocalId,
        func: FuncId,
        env: LocalId,
    },
    /// Unified indirect call through a 2-word fat pointer `(code, env_ptr)` using ABI `(env_ptr, args...) -> ret`.
    CallIndirect {
        dst: Option<LocalId>,
        callee: LocalId,
        args: Vec<LocalId>,
        arg_tys: Vec<IrType>,
        ret_ty: IrType,
    },

    // ===== Phase 4: Algebraic Effect Dictionaries, Host I/O, Extern FFI, Contracts =====
    /// Allocates an effect handler dictionary `[rc=1, n_ops, env_ptr, slot_0, ...]`.
    EffectDictNew {
        dst: LocalId,
        env_ptr: Option<LocalId>,
        op_funcs: Vec<FuncId>,
    },
    /// Indirect call to an effect operation via its handler dictionary.
    EffectCall {
        dst: Option<LocalId>,
        dict: LocalId,
        op_idx: u32,
        args: Vec<LocalId>,
        arg_tys: Vec<IrType>,
        ret_ty: IrType,
    },
    /// Direct-style WASI / host I/O & Async hook call.
    HostCall {
        dst: Option<LocalId>,
        op: HostOp,
        args: Vec<LocalId>,
        aux_enum_id: Option<EnumId>,
        aux_struct_id: Option<StructId>,
    },
    /// `extern "C"` FFI call.
    ExternCall {
        dst: Option<LocalId>,
        extern_idx: u32,
        args: Vec<LocalId>,
    },
    /// Contract violation: writes diagnostic string to stderr via WASI `fd_write` and traps.
    ContractTrap {
        msg: StringId,
    },

    // ===== Phase 5: C ABI FFI Primitives & Multi-Threaded Structured Concurrency =====
    FfiStrToCStr {
        dst: LocalId,
        s: LocalId,
    },
    FfiFreeCStr {
        ptr: LocalId,
    },
    FfiVecDataPtr {
        dst: LocalId,
        vec: LocalId,
    },
    FfiOutPtr {
        dst: LocalId,
        elem_ty: IrType,
    },
    FfiReadOut {
        dst: LocalId,
        buf: LocalId,
        elem_ty: IrType,
    },
    FfiManage {
        dst: LocalId,
        raw_ptr: LocalId,
        free_extern_idx: u32,
    },
    FfiManagedRaw {
        dst: LocalId,
        managed: LocalId,
    },
    FfiPtrIsNull {
        dst: LocalId,
        ptr: LocalId,
    },
    AsyncOffloadCall {
        dst: Option<LocalId>,
        body_fn: FuncId,
        env_ptr: Option<LocalId>,
        ret_ty: IrType,
    },
    AsyncAllCall {
        dst: LocalId,
        fn_a: FuncId,
        fn_b: FuncId,
        ty_a: IrType,
        ty_b: IrType,
        tuple_sid: StructId,
    },
    AsyncRaceCall {
        dst: Option<LocalId>,
        fn_a: FuncId,
        fn_b: FuncId,
        ret_ty: IrType,
    },
    AsyncTimeoutCall {
        dst: LocalId,
        ms: LocalId,
        body_fn: FuncId,
        env_ptr: Option<LocalId>,
        inner_ty: IrType,
        opt_enum_id: EnumId,
    },

    // ===== Optional Runtime Feature: Arbitrary-Precision BigInt (`"bigint"`) =====
    BigIntFromI64 {
        dst: LocalId,
        val: LocalId,
    },
    BigIntFromU64 {
        dst: LocalId,
        val: LocalId,
    },
    BigIntToI64 {
        dst_ok: LocalId,
        dst_val: LocalId,
        src: LocalId,
    },
    BigIntToU64 {
        dst_ok: LocalId,
        dst_val: LocalId,
        src: LocalId,
    },
    BigIntToF64 {
        dst: LocalId,
        src: LocalId,
    },
    BigIntUnary {
        dst: LocalId,
        op: IrBigIntUnaryOp,
        src: LocalId,
    },
    BigIntBinary {
        dst: LocalId,
        op: IrBigIntBinaryOp,
        lhs: LocalId,
        rhs: LocalId,
    },
    BigIntPow {
        dst: LocalId,
        base: LocalId,
        exp: LocalId,
    },
    BigIntModPow {
        dst: LocalId,
        base: LocalId,
        exp: LocalId,
        modulus: LocalId,
    },
    BigIntParseRadix {
        dst_err: LocalId,
        dst_val: LocalId,
        s: LocalId,
        radix: LocalId,
    },

    // ===== Optional Runtime Feature: Linear-Time UTF-8 Regular Expressions (`"regex"`) =====
    RegexCompile {
        dst_err: LocalId,
        dst_val: LocalId,
        pattern: LocalId,
    },
    RegexIsMatch {
        dst: LocalId,
        re: LocalId,
        text: LocalId,
    },
    RegexFind {
        dst_found: LocalId,
        dst_start: LocalId,
        dst_end: LocalId,
        re: LocalId,
        text: LocalId,
    },
    RegexFindAllPairs {
        dst: LocalId,
        re: LocalId,
        text: LocalId,
    },
    RegexCapturesFlat {
        dst: LocalId,
        re: LocalId,
        text: LocalId,
    },
    RegexCapturesAllFlat {
        dst_vec: LocalId,
        dst_groups: LocalId,
        re: LocalId,
        text: LocalId,
    },
    RegexReplace {
        dst: LocalId,
        re: LocalId,
        text: LocalId,
        rep: LocalId,
    },
    RegexReplaceAll {
        dst: LocalId,
        re: LocalId,
        text: LocalId,
        rep: LocalId,
    },
    RegexSplit {
        dst: LocalId,
        re: LocalId,
        text: LocalId,
    },
    RegexEscape {
        dst: LocalId,
        text: LocalId,
    },
    RegexSliceUtf8 {
        dst: LocalId,
        text: LocalId,
        start: LocalId,
        end: LocalId,
    },
    // ===== Optional Runtime Feature: SQLite (`"sqlite"`) =====
    SqliteOpenInMemory {
        dst_err: LocalId,
        dst_val: LocalId,
    },
    SqliteOpen {
        dst_err: LocalId,
        dst_val: LocalId,
        path: LocalId,
    },
    SqliteOpenCached {
        dst_err: LocalId,
        dst_val: LocalId,
        path: LocalId,
    },
    SqliteExecute {
        dst_err: LocalId,
        dst_val: LocalId,
        db: LocalId,
        sql: LocalId,
        params: LocalId,
    },
    SqliteQuery {
        dst_err: LocalId,
        dst_val: LocalId,
        db: LocalId,
        sql: LocalId,
        params: LocalId,
    },
    SqliteTx {
        dst_err: LocalId,
        dst_val: LocalId,
        db: LocalId,
        op: IrDbTxOp,
    },
    SqliteClose {
        db: LocalId,
    },
    // ===== Optional Runtime Feature: PostgreSQL (`"postgres"`) =====
    PgConnect {
        dst_err: LocalId,
        dst_val: LocalId,
        dsn: LocalId,
    },
    PgConnectCached {
        dst_err: LocalId,
        dst_val: LocalId,
        dsn: LocalId,
    },
    PgExecute {
        dst_err: LocalId,
        dst_val: LocalId,
        db: LocalId,
        sql: LocalId,
        params: LocalId,
    },
    PgQuery {
        dst_err: LocalId,
        dst_val: LocalId,
        db: LocalId,
        sql: LocalId,
        params: LocalId,
    },
    PgTx {
        dst_err: LocalId,
        dst_val: LocalId,
        db: LocalId,
        op: IrDbTxOp,
    },
    PgClose {
        db: LocalId,
    },
    // ===== Optional Runtime Feature: hob UI backend (`"hob"`) =====
    HobCreate {
        dst_err: LocalId,
        dst_val: LocalId,
        cfg: LocalId,
    },
    HobDestroy {
        h: LocalId,
    },
    HobPollEvent {
        dst_err: LocalId,
        dst_val: LocalId,
        h: LocalId,
        timeout_ms: LocalId,
    },
    HobSubmitFrame {
        dst_err: LocalId,
        dst_val: LocalId,
        h: LocalId,
        frame: LocalId,
    },
    HobMeasureText {
        dst_err: LocalId,
        dst_val: LocalId,
        h: LocalId,
        text: LocalId,
        font_size: LocalId,
    },
    HobWake {
        dst_err: LocalId,
        dst_val: LocalId,
        h: LocalId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostOp {
    ConsolePrint,
    ConsolePrintln,
    ConsoleEprint,
    ConsoleEprintln,
    ConsoleReadLine,
    ConsoleReadLineOpt,
    ConsoleFlush,
    ConsoleReadBytes,
    ConsoleReadAllBytes,
    ConsoleReadAll,
    FsReadToString,
    FsRead,
    FsWrite,
    FsWriteString,
    FsCopy,
    FsRename,
    FsRemoveFile,
    FsExists,
    FsCreateDir,
    FsCreateDirAll,
    FsRemoveDir,
    FsRemoveDirAll,
    FsReadDir,
    FsMetadata,
    FsAppend,
    FsAppendString,
    ClockNowMs,
    ClockMonotonicNs,
    ClockSleepMs,
    ShellRun,
    ShellRunWith,
    ShellStreamSpawn,
    ShellStreamPoll,
    ShellStreamStop,
    SystemExit,
    SysArgs,
    SysEnv,
    SysCwd,
    SysOs,
    SysArch,
    AsyncYield,
}

#[derive(Debug, Clone)]
pub struct IrExternFn {
    pub name: String,
    pub params: Vec<IrType>,
    pub ret_type: IrType,
}

#[derive(Debug, Clone)]
pub enum Terminator {
    Jump {
        target: BlockId,
    },
    Branch {
        cond: LocalId,
        then_bb: BlockId,
        else_bb: BlockId,
    },
    Switch {
        scrutinee: LocalId,
        scrutinee_ty: IrType,
        cases: Vec<(i64, BlockId)>,
        default: BlockId,
    },
    Return {
        value: Option<LocalId>,
    },
    /// Multi-value return matching `IrFunction::ret_multi`.
    ReturnMulti {
        values: Vec<LocalId>,
    },
    Trap {
        reason: Option<String>,
        loc: Option<SourceLocId>,
    },
    /// Diverging control-flow point following an expression of bottom type `!`.
    Unreachable,
}

#[derive(Debug, Clone)]
pub struct BasicBlock {
    pub id: BlockId,
    pub insts: Vec<IrInst>,
    /// Parallel source location table indexed identically to `insts` (empty or `None` for synthetic instructions).
    pub inst_locs: Vec<Option<SourceLocId>>,
    pub term: Terminator,
}

impl BasicBlock {
    pub fn inst_loc(&self, idx: usize) -> Option<SourceLocId> {
        self.inst_locs.get(idx).copied().flatten()
    }
}

#[derive(Debug, Clone)]
pub struct IrFunction {
    pub id: FuncId,
    pub name: String,
    pub params: Vec<(LocalId, IrType, Ownership)>,
    pub ret_type: IrType,
    /// Type of every local indexed by `LocalId.0` (parameters come first).
    pub locals: Vec<IrType>,
    pub blocks: Vec<BasicBlock>,
    /// Conservative purity / effect summary computed by `effects::compute_fn_effect_flags`.
    pub effects: crate::effects::FnEffectFlags,
}

impl IrFunction {
    /// Returns field types if this function has been lowered to a `2..=4`-tuple multi-value return.
    pub fn ret_multi_types(&self, structs: &[StructLayout]) -> Option<Vec<IrType>> {
        if !self
            .blocks
            .iter()
            .any(|b| matches!(b.term, Terminator::ReturnMulti { .. }))
        {
            return None;
        }
        let IrType::StructPtr(sid) = self.ret_type else {
            return None;
        };
        let sl = structs.get(sid.0 as usize)?;
        if (2..=4).contains(&sl.fields.len()) {
            Some(sl.fields.iter().map(|f| f.ty).collect())
        } else {
            None
        }
    }
}

#[derive(Debug, Clone)]
pub struct TraitDict {
    pub id: DictId,
    pub trait_name: String,
    pub methods: Vec<FuncId>,
}

#[derive(Debug, Clone)]
pub struct IrTest {
    pub name: String,
    pub func: FuncId,
}

#[derive(Debug, Clone)]
pub struct IrModule {
    pub module_name: Option<String>,
    pub source_locs: Vec<SourceLoc>,
    pub structs: Vec<StructLayout>,
    pub enums: Vec<EnumLayout>,
    pub inline_arrays: Vec<InlineArrayLayout>,
    pub dicts: Vec<TraitDict>,
    pub extern_fns: Vec<IrExternFn>,
    pub strings: Vec<String>,
    pub functions: Vec<IrFunction>,
    pub entry_func: Option<FuncId>,
    /// Reactor-mode exported `(public_name, wrapper_func_id)` roots (empty in Command mode).
    pub exports: Vec<(String, FuncId)>,
    pub tests: Vec<IrTest>,
    /// Optional runtime features required by reachable IR instructions (e.g. `"bigint"`).
    /// Populated strictly from post-DCE reachable IR so unused runtime crates are never linked.
    pub required_runtime_features: BTreeSet<String>,
}

impl IrModule {
    pub fn dump(&self) -> String {
        let mut out = String::new();
        if !self.required_runtime_features.is_empty() {
            let feats: Vec<&str> = self
                .required_runtime_features
                .iter()
                .map(String::as_str)
                .collect();
            let _ = writeln!(out, "; runtime_features: {}", feats.join(", "));
        }
        for s in &self.structs {
            let _ = writeln!(
                out,
                "struct #{} {} (size={}B) {{",
                s.id.0, s.name, s.total_size
            );
            for f in &s.fields {
                let _ = writeln!(out, "  +{} {}: {:?} ({}B)", f.offset, f.name, f.ty, f.size);
            }
            out.push_str("}\n");
        }
        for e in &self.enums {
            let repr = if e.is_unit_only {
                "scalar-tag"
            } else {
                "heap-tagged"
            };
            let _ = writeln!(out, "enum #{} {} ({repr}) {{", e.id.0, e.name);
            for v in &e.variants {
                let _ = writeln!(out, "  tag={} {} (size={}B)", v.tag, v.name, v.total_size);
            }
            out.push_str("}\n");
        }
        for a in &self.inline_arrays {
            let _ = writeln!(
                out,
                "inline_array #{} [{:?}; {}] (stack_size={}B)",
                a.id.0, a.elem_ty, a.len, a.total_size
            );
        }
        for f in &self.functions {
            let ret_str = if let Some(tys) = f.ret_multi_types(&self.structs) {
                let parts: Vec<String> = tys.iter().map(|t| format!("{t:?}")).collect();
                format!("({})", parts.join(", "))
            } else {
                format!("{:?}", f.ret_type)
            };
            let _ = writeln!(
                out,
                "fn #{} {}({:?}) -> {ret_str} [{}] {{",
                f.id.0,
                f.name,
                f.params,
                f.effects.format_short()
            );
            for bb in &f.blocks {
                let _ = writeln!(out, "  bb{}:", bb.id.0);
                for inst in &bb.insts {
                    let _ = writeln!(out, "    {inst:?}");
                }
                let _ = writeln!(out, "    term {:?}", bb.term);
            }
            out.push_str("}\n");
        }
        out
    }
}
