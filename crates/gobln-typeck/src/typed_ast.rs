use gobln_syntax::ast::{BinaryOp, UnaryOp};
use gobln_syntax::{LineIndex, Span};

use crate::types::{
    EffectDef, EffectId, EnumDef, EnumId, ExternFnDef, ExternFnId, FnId, ImplId, StructDef,
    TraitImpl, Ty, TypeId,
};

#[derive(Debug, Clone)]
pub struct TypedTest {
    pub name: String,
    pub fn_id: FnId,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TypedContract {
    pub cond: TypedExpr,
    pub message: String,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TypedProgram {
    pub file: String,
    pub line_index: LineIndex,
    pub structs: Vec<StructDef>,
    pub enums: Vec<EnumDef>,
    pub effects: Vec<EffectDef>,
    pub extern_fns: Vec<ExternFnDef>,
    pub functions: Vec<TypedFn>,
    pub trait_impls: Vec<TraitImpl>,
    pub tests: Vec<TypedTest>,
}

#[derive(Debug, Clone)]
pub struct TypedFn {
    pub id: FnId,
    pub name: String,
    pub params: Vec<(String, Ty)>,
    pub ret_ty: Ty,
    pub effects: Vec<String>,
    /// Concrete error payload types `E` for each `Failed[E]` in `effects` (in declaration order, deduplicated).
    pub failed_err_tys: Vec<Ty>,
    pub requires: Vec<TypedContract>,
    pub ensures: Vec<TypedContract>,
    pub body: TypedBlock,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TypedBlock {
    pub stmts: Vec<TypedStmt>,
    pub tail: Option<Box<TypedExpr>>,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum TypedStmt {
    Let {
        pattern: TypedPattern,
        value: TypedExpr,
        span: Span,
    },
    /// Allowed only inside bounded traversal lambdas (`collect`, `fold`, `scan`, `each`, `eachb`, `foldb`, `scanb`).
    Guard {
        cond: TypedExpr,
        span: Span,
    },
    Expr {
        expr: TypedExpr,
        span: Span,
    },
}

#[derive(Debug, Clone)]
pub struct TypedCallIndirect {
    pub callee: TypedExpr,
    pub args: Vec<TypedExpr>,
    pub param_tys: Vec<Ty>,
    pub ret_ty: Ty,
}

#[derive(Debug, Clone)]
pub struct TypedLambda {
    pub params: Vec<(String, Ty)>,
    pub body: TypedBlock,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntrinsicOp {
    // Inline Array[T, N]
    ArrayLen(usize),
    ArrayGetConst(usize),
    ArrayGetDyn,
    ArraySet,
    ArrayFromVec(usize),

    // Dynamic FBIP Vec[T]
    VecNew,
    VecWithCapacity,
    VecRepeat,
    VecLen,
    VecGet,
    VecPush,
    VecSet,
    VecPop,
    VecSwap,
    VecAppend,
    VecReverse,
    VecPermutations,
    VecCombinations,
    VecFromArray(usize),

    // FBIP Slice[T]
    SliceFromVec,
    SliceFromSlice,
    SliceLen,
    SliceIsEmpty,
    SliceGet,
    SliceToVec,

    // FBIP Deque[T]
    DequeNew,
    DequeLen,
    DequePushBack,
    DequePushFront,
    DequePopFront,
    DequePopBack,
    DequeGet,

    // String (FBIP single-buffer construction, no StringBuilder)
    StringLen,
    StringConcat,
    StringEq,
    StringCmp,
    StringWithCapacity,
    StringAppend,
    StringPushChar,
    StringJoin,
    StringLines,
    StringFromBytes,
    StringFromChars,
    StringContains,
    StringStartsWith,
    StringEndsWith,
    StringReplace,
    StringSplitOnce,
    StringStripPrefix,
    StringStripSuffix,
    StringParse,
    StringParseRadix,

    // Built-in Show / Hash / FromStr / Testing / Arithmetic intrinsics
    ShowI32,
    ShowI64,
    ShowU8,
    ShowU16,
    ShowU32,
    ShowU64,
    ShowUsize,
    ShowF32,
    ShowF64,
    ShowBool,
    ShowChar,
    ShowUnit,
    HashI32,
    HashI64,
    HashU8,
    HashU16,
    HashU32,
    HashU64,
    HashUsize,
    HashBool,
    HashChar,
    HashString,
    HashCombine,
    FromStrI64,
    FromStrI32,
    FromStrU8,
    FromStrU16,
    FromStrU32,
    FromStrU64,
    FromStrUsize,
    FromStrBool,
    SaturatingSub,
    /// Raw IEEE 754 floating-point equality (`f32.eq` / `f64.eq`, `NaN != NaN`, `-0.0 == +0.0`).
    FloatIeeeEq,
    /// IEEE 754-2019 `minimum` (propagates `NaN`, orders `-0.0 < +0.0`).
    FloatMin,
    /// IEEE 754-2019 `maximum` (propagates `NaN`, orders `-0.0 < +0.0`).
    FloatMax,
    /// Strict IEEE 754 single-rounding fused multiply-add: `x.fma(a, b)`.
    Fma,
    /// Branchless eager scalar selection: `cond.select(a, b)`.
    Select,
    /// Portable approximate reciprocal square root: `x.rsqrt_approx()` (`f32` / `f64`).
    RsqrtApprox,
    /// Exact fixed-point decimal formatting of `f32`/`f64` (`digits <= 1024`, round-half-to-even).
    FloatFormatFixed,
    FloatAbs,
    FloatFloor,
    FloatCeil,
    FloatRound,
    FloatTrunc,
    FloatSqrt,
    SignedAbs,
    SignedIsNegative,
    SignedIsPositive,
    SignedSignum,
    Assert,

    // Deterministic Fixed-Seed Flat Hash Map[K, V] (IndexMap layout)
    MapNew,
    MapLen,
    MapInsert,
    MapGet,
    MapContains,
    MapRemove,
    MapKeys,
    MapValues,

    // Deterministic Fixed-Seed Flat Hash Set[T]
    SetNew,
    SetLen,
    SetInsert,
    SetContains,
    SetRemove,
    SetToVec,
    SetUnion,
    SetIntersection,
    SetDifference,

    // Ordered SortedMap[K, V] & Heap[T]
    SortedMapNew,
    SortedMapLen,
    SortedMapInsert,
    SortedMapGet,
    SortedMapMinKey,
    SortedMapKeys,
    HeapNew,
    HeapLen,
    HeapPush,
    HeapPeek,
    HeapPop,

    // Domain Wrappers: Arena[T] + Id[T], Grid[T], NonEmpty[T], BitSet
    ArenaNew,
    ArenaAlloc,
    ArenaGet,
    ArenaSet,
    ArenaLen,
    GridNew,
    GridWidth,
    GridHeight,
    GridGet,
    GridSet,
    // Structure-of-arrays vector `SoaVec[T]` (Phase 1: flat POD struct, 32-byte aligned columns).
    SoaNew,
    SoaWithCapacity,
    SoaLen,
    SoaPush,
    SoaSwapRemove,
    SoaColGet(u32),
    SoaColSet(u32),
    NonEmptyNew,
    NonEmptyFromVec,
    NonEmptyHead,
    NonEmptyLen,
    NonEmptyPush,
    NonEmptyGet,
    BitSetNew,
    BitSetInsert,
    BitSetRemove,
    BitSetContains,
    BitSetLen,

    // Math & Bit Intrinsics (`std.math`)
    MathMulModU64,
    BitPopcount,
    BitLeadingZeros,
    BitTrailingZeros,
    MathSqrt,
    MathCbrt,
    MathHypot,
    MathFloor,
    MathCeil,
    MathRound,
    MathAbs,
    MathLn,
    MathLog2,
    MathLog10,
    MathExp,
    MathSin,
    MathCos,
    MathTan,
    MathAtan2,
    // System & host intrinsics (`std.sys`)
    SysArgs,
    SysEnv,
    SysExit,
    SysCwd,
    SysOs,
    SysArch,
    // Arbitrary-precision integer intrinsics (`bigint`, optional runtime feature `"bigint"`)
    BigIntFromI64,
    BigIntFromU64,
    BigIntToI64,
    BigIntToU64,
    BigIntToF64,
    BigIntAdd,
    BigIntSub,
    BigIntMul,
    BigIntDiv,
    BigIntRem,
    BigIntNeg,
    BigIntAbs,
    BigIntPow,
    BigIntGcd,
    BigIntModPow,
    BigIntBitLen,
    BigIntSignum,
    BigIntIsZero,
    BigIntEq,
    BigIntCmp,
    BigIntHash,
    BigIntToString,
    // Linear-time UTF-8 regular expressions (`regex`, optional runtime feature `"regex"`)
    RegexCompile,
    RegexIsMatch,
    RegexFind,
    RegexFindAll,
    RegexCaptures,
    RegexCapturesAll,
    RegexReplace,
    RegexReplaceAll,
    RegexSplit,
    RegexEscape,
    // Optional native SQLite client (`sqlite`, runtime feature `"sqlite"`)
    SqliteOpenInMemory,
    SqliteOpen,
    SqliteOpenCached,
    SqliteExecute,
    SqliteQuery,
    SqliteBegin,
    SqliteCommit,
    SqliteRollback,
    SqliteClose,
    // Optional native PostgreSQL client (`postgres`, runtime feature `"postgres"`)
    PgConnect,
    PgConnectCached,
    PgExecute,
    PgQuery,
    PgBegin,
    PgCommit,
    PgRollback,
    PgClose,
    // Optional native hob backend (`hob`, runtime feature `"hob"`)
    HobCreate,
    HobDestroy,
    HobPollEvent,
    HobSubmitFrame,
    HobMeasureText,
    HobWake,
}

#[derive(Debug, Clone)]
pub enum TypedTraversal {
    Collect {
        source: Box<TypedExpr>,
        body: TypedLambda,
    },
    CollectIdentity {
        source: Box<TypedExpr>,
    },
    Map {
        source: Box<TypedExpr>,
        body: TypedLambda,
    },
    Filter {
        source: Box<TypedExpr>,
        pred: TypedLambda,
    },
    FilterMap {
        source: Box<TypedExpr>,
        body: TypedLambda,
    },
    FlatMap {
        source: Box<TypedExpr>,
        body: TypedLambda,
    },
    Flatten {
        source: Box<TypedExpr>,
    },
    StepBy {
        source: Box<TypedExpr>,
        step: Box<TypedExpr>,
    },
    Chain {
        first: Box<TypedExpr>,
        second: Box<TypedExpr>,
    },
    Zip {
        first: Box<TypedExpr>,
        second: Box<TypedExpr>,
    },
    /// `cartesian(xs, ys)` yields `(a, b)` in lexicographic order (outer `xs`, restartable bounded inner `ys`).
    Cartesian {
        first: Box<TypedExpr>,
        second: Box<TypedExpr>,
    },
    /// `unfold(seed, |s| Some((item, next_state)) | None)` lazy fused source (`MayTerminate`).
    Unfold {
        seed: Box<TypedExpr>,
        step: TypedLambda,
    },
    /// `grid.coords(g)` yields `(x, y)` coordinates in row-major order (outer `y`, inner `x`).
    GridCoords {
        grid: Box<TypedExpr>,
    },
    /// `grid.entries(g)` yields `(x, y, val)` triples in a single row-major pass without bounds checks.
    GridEntries {
        grid: Box<TypedExpr>,
    },
    ZipWithIndex {
        source: Box<TypedExpr>,
    },
    Rev {
        source: Box<TypedExpr>,
    },
    Fold {
        source: Box<TypedExpr>,
        init: Box<TypedExpr>,
        body: TypedLambda,
    },
    Sum {
        source: Box<TypedExpr>,
    },
    Product {
        source: Box<TypedExpr>,
    },
    Max {
        source: Box<TypedExpr>,
        cmp: TypedLambda,
    },
    Min {
        source: Box<TypedExpr>,
        cmp: TypedLambda,
    },
    Count {
        source: Box<TypedExpr>,
    },
    Scan {
        source: Box<TypedExpr>,
        init: Box<TypedExpr>,
        body: TypedLambda,
    },
    Scanb {
        source: Box<TypedExpr>,
        init: Box<TypedExpr>,
        body: TypedLambda,
    },
    Each {
        source: Box<TypedExpr>,
        body: TypedLambda,
    },
    Eachb {
        source: Box<TypedExpr>,
        body: TypedLambda,
    },
    Foldb {
        source: Box<TypedExpr>,
        init: Box<TypedExpr>,
        body: TypedLambda,
    },
    TakeWhile {
        source: Box<TypedExpr>,
        pred: TypedLambda,
    },
    SkipWhile {
        source: Box<TypedExpr>,
        pred: TypedLambda,
    },
    Take {
        source: Box<TypedExpr>,
        count: Box<TypedExpr>,
    },
    Drop {
        source: Box<TypedExpr>,
        count: Box<TypedExpr>,
    },
    Find {
        source: Box<TypedExpr>,
        pred: TypedLambda,
    },
    FindMap {
        source: Box<TypedExpr>,
        body: TypedLambda,
    },
    Position {
        source: Box<TypedExpr>,
        pred: TypedLambda,
    },
    Nth {
        source: Box<TypedExpr>,
        index: Box<TypedExpr>,
    },
    Any {
        source: Box<TypedExpr>,
        pred: TypedLambda,
    },
    All {
        source: Box<TypedExpr>,
        pred: TypedLambda,
    },
    Converge {
        init: Box<TypedExpr>,
        max_steps: Box<TypedExpr>,
        body: TypedLambda,
    },
    EventLoop {
        init: Box<TypedExpr>,
        body: TypedLambda,
    },
    StringBytes {
        source: Box<TypedExpr>,
    },
    StringChars {
        source: Box<TypedExpr>,
    },
    Windows {
        source: Box<TypedExpr>,
        size: Box<TypedExpr>,
    },
    Chunks {
        source: Box<TypedExpr>,
        size: Box<TypedExpr>,
    },
}

#[derive(Debug, Clone)]
pub struct TypedExpr {
    pub kind: TypedExprKind,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum TypedInterpPart {
    Literal(String),
    /// Already resolved to a `String` expression via `Show.show(expr)`.
    ShowExpr(Box<TypedExpr>),
}

#[derive(Debug, Clone)]
pub enum TypedExprKind {
    IntLit(i64),
    FloatLit(f64),
    CharLit(char),
    BoolLit(bool),
    StringLit(String),
    /// Single-buffer FBIP string interpolation (`"Prefix {a} mid {b}"`).
    StringInterp {
        parts: Vec<TypedInterpPart>,
    },
    UnitLit,
    Var(String),
    FnRef(FnId),
    /// Allocates the unique nominal environment struct for a Tier 1 capturing lambda.
    ClosureNew {
        env_type_id: TypeId,
        fn_id: FnId,
        captures: Vec<TypedExpr>,
    },
    /// Direct call to a Tier 1 capturing lambda's static function with its borrowed env struct.
    ClosureCall {
        fn_id: FnId,
        env: Box<TypedExpr>,
        args: Vec<TypedExpr>,
    },
    /// Boxes a Tier 1 capturing lambda (`Ty::Closure`) into a Tier 2 2-word fat pointer `Ty::Fn`.
    ClosureErase {
        env_type_id: TypeId,
        fn_id: FnId,
        closure: Box<TypedExpr>,
    },
    /// Unified indirect call through a Tier 2 2-word fat pointer `Ty::Fn` (`(env_ptr, args...) -> ret`).
    CallIndirect(Box<TypedCallIndirect>),
    Tuple(Vec<TypedExpr>),
    /// Bidirectional coercion of an anonymous tuple literal `(e1, e2)` (plus default fields) into a nominal `type`.
    NominalTuple {
        type_id: TypeId,
        fields: Vec<TypedExpr>,
    },
    /// `[e1, e2, ...]` inferred as inline `Array[T, N]` or coerced to `Vec[T]`.
    ArrayLit {
        elems: Vec<TypedExpr>,
        is_vec: bool,
    },
    Index {
        base: Box<TypedExpr>,
        index: Box<TypedExpr>,
    },
    Range {
        start: Box<TypedExpr>,
        end: Box<TypedExpr>,
        inclusive: bool,
    },
    RangeFrom {
        start: Box<TypedExpr>,
    },
    EnumCtor {
        enum_id: EnumId,
        tag: u32,
        args: Vec<TypedExpr>,
    },
    OptionSome(Box<TypedExpr>),
    OptionNone,
    ResultOk(Box<TypedExpr>),
    ResultErr(Box<TypedExpr>),
    /// `Result.or_fail(res)` / postfix `res?` promotes `Result[T, E]` into `T with(Failed[E])`.
    ResultOrFail {
        res: Box<TypedExpr>,
        ok_ty: Ty,
        err_ty: Ty,
    },
    /// `Option.ok_or(opt, err)` converts `Option[T]` into `Result[T, E]`.
    OptionOkOr {
        opt: Box<TypedExpr>,
        err: Box<TypedExpr>,
        ok_ty: Ty,
        err_ty: Ty,
    },
    /// `Option.get_or(opt, default)` / `get_or(opt, default)` unwraps `Option[T]` or returns `default: T`.
    OptionGetOr {
        opt: Box<TypedExpr>,
        default: Box<TypedExpr>,
        inner_ty: Ty,
    },
    /// `Option.get_or_else(opt, || expr)` / `get_or_else(opt, || expr)` unwraps `Option[T]` or lazily runs `fallback`.
    OptionGetOrElse {
        opt: Box<TypedExpr>,
        fallback: Box<TypedLambda>,
        inner_ty: Ty,
    },
    /// `Result.get_or(res, default)` / `get_or(res, default)` unwraps `Result[T, E]` or returns `default: T`.
    ResultGetOr {
        res: Box<TypedExpr>,
        default: Box<TypedExpr>,
        ok_ty: Ty,
        err_ty: Ty,
    },
    /// `Result.get_or_else(res, |e| expr)` / `get_or_else(res, |e| expr)` unwraps `Result[T, E]` or lazily runs `fallback(e)`.
    ResultGetOrElse {
        res: Box<TypedExpr>,
        fallback: Box<TypedLambda>,
        ok_ty: Ty,
        err_ty: Ty,
    },
    /// `Option.and_then(opt, |v| ...)` / `and_then(opt, |v| ...)` flat-maps `Option[T]` into `Option[U]` lazily.
    OptionAndThen {
        opt: Box<TypedExpr>,
        f: Box<TypedLambda>,
        out_ty: Ty,
    },
    /// `Result.and_then(res, |v| ...)` / `and_then(res, |v| ...)` flat-maps `Result[T, E]` into `Result[U, E]` lazily.
    ResultAndThen {
        res: Box<TypedExpr>,
        f: Box<TypedLambda>,
        out_ok_ty: Ty,
        err_ty: Ty,
    },
    /// `Result.map_err(res, |e| ...)` transforms the error payload of `Result[T, E]` into `Result[T, F]` lazily.
    ResultMapErr {
        res: Box<TypedExpr>,
        f: Box<TypedLambda>,
        ok_ty: Ty,
        out_err_ty: Ty,
    },
    /// `Option.map(opt, |v| ...)` / `opt.map(|v| ...)` transforms `Option[T]` into `Option[U]` lazily.
    OptionMap {
        opt: Box<TypedExpr>,
        f: Box<TypedLambda>,
        out_ty: Ty,
    },
    /// `Result.map(res, |v| ...)` / `res.map(|v| ...)` transforms `Result[T, E]` into `Result[U, E]` lazily.
    ResultMap {
        res: Box<TypedExpr>,
        f: Box<TypedLambda>,
        out_ok_ty: Ty,
        err_ty: Ty,
    },
    /// `Option.or_else(opt, || ...)` / `or_else(opt, || ...)` returns `opt` if `Some`, or lazily runs `fallback`.
    OptionOrElse {
        opt: Box<TypedExpr>,
        fallback: Box<TypedLambda>,
        inner_ty: Ty,
    },
    /// `Result.or_else(res, |e| ...)` / `or_else(res, |e| ...)` returns `res` if `Ok`, or lazily runs `fallback(e)`.
    ResultOrElse {
        res: Box<TypedExpr>,
        fallback: Box<TypedLambda>,
        ok_ty: Ty,
        out_err_ty: Ty,
    },
    /// `Vec.update(xs, idx, f)` updates element at `idx` in-place when `rc == 1` (CoW when `rc > 1`, traps if OOB).
    VecUpdate {
        vec: Box<TypedExpr>,
        index: Box<TypedExpr>,
        body: Box<TypedLambda>,
    },
    /// `Map.update(m, k, default, f)` inserts `default` if absent or updates existing value with `f(v)` in-place when `rc == 1`.
    MapUpdate {
        map: Box<TypedExpr>,
        key: Box<TypedExpr>,
        default: Box<TypedExpr>,
        body: Box<TypedLambda>,
    },
    /// `Vec.sort_by_key(xs, key)` stably sorts `xs` ascending by `K: Ord` (FBIP in-place when `rc == 1`).
    VecSortByKey {
        vec: Box<TypedExpr>,
        key: Box<TypedLambda>,
        cmp: Box<TypedLambda>,
    },
    /// `Vec.dedup(xs)` removes consecutive duplicates using `T: Eq` (FBIP in-place when `rc == 1`).
    VecDedup {
        vec: Box<TypedExpr>,
        eq: Box<TypedLambda>,
    },
    /// `Vec.binary_search(xs, target)` searches sorted `xs` in `O(log n)` using `T: Ord`.
    VecBinarySearch {
        vec: Box<TypedExpr>,
        target: Box<TypedExpr>,
        cmp: Box<TypedLambda>,
    },
    /// `Vec.next_permutation(xs)` advances `xs` to the next lexicographical permutation under `T: Ord`.
    VecNextPermutation {
        vec: Box<TypedExpr>,
        cmp: Box<TypedLambda>,
    },
    /// Transient `s.field` column handle on a `SoaVec[T]` (typed as `Ty::SoaCol`).
    SoaColAccess {
        vec: Box<TypedExpr>,
        col: u32,
    },
    /// `soa::map_col(s, s.dst, s.src, |d, src| ...)`: outlined column update loop.
    SoaMapCol {
        vec: Box<TypedExpr>,
        dst_col: u32,
        src_col: u32,
        body: Box<TypedLambda>,
        captures: Vec<(String, Ty)>,
    },
    /// Transient `SoaVec` column zip `left.zip(right)` (2..=4 columns) for loop fusion.
    SoaZip {
        left: Box<TypedExpr>,
        right: Box<TypedExpr>,
    },
    /// Transient `SoaVec` stream map `.map(|a, b, ...| expr)` (pure closure only).
    SoaMap {
        input: Box<TypedExpr>,
        body: Box<TypedLambda>,
        captures: Vec<(String, Ty)>,
    },
    /// Fused `SoaVec` stream sink `.write_col(dst_vec, dst_col)`.
    SoaWriteCol {
        stream: Box<TypedExpr>,
        dst_vec: Box<TypedExpr>,
        dst_col: u32,
    },
    /// Fused flat-POD `Vec[T]` stream sink `.write_vec(dst_vec)`.
    SoaWriteVec {
        stream: Box<TypedExpr>,
        dst_vec: Box<TypedExpr>,
        elem_ty: Ty,
    },
    /// Transient `SoaVec` stream filter `.filter(|a, b, ...| pred)` (pure `Bool` closure only).
    /// Allowed only before `.fold(...)` / `.sum()` (rejected before `.write_col(...)`).
    SoaFilter {
        input: Box<TypedExpr>,
        pred: Box<TypedLambda>,
        captures: Vec<(String, Ty)>,
    },
    /// Fused `SoaVec` stream reduction sink `.fold(init, |acc, v| step)` (and desugared `.sum()` / `.sum_reassoc()`).
    SoaFold {
        stream: Box<TypedExpr>,
        init: Box<TypedExpr>,
        step: Box<TypedLambda>,
        captures: Vec<(String, Ty)>,
        /// `true` only for opt-in `.sum_reassoc()` (attaches LLVM `reassoc` solely to the
        /// reduction accumulator `fadd`). Always `false` for `.sum()` and `.fold()`.
        reassoc: bool,
    },
    /// `Failed.raise(err)` raises `Failed[E]` (lowered to zero-cost early return).
    FailedRaise {
        err: Box<TypedExpr>,
        err_ty: Ty,
    },
    /// Direct-style effect operation invocation (`Effect.op(args)`), lowered via dictionary passing.
    EffectOpCall {
        effect_id: EffectId,
        effect_name: String,
        op_idx: usize,
        op_name: String,
        args: Vec<TypedExpr>,
    },
    /// `handle body { Effect.op(args) -> resume(val), Failed[E].raise(e) -> fallback }`.
    Handle {
        body: Box<TypedExpr>,
        effect_handlers: Vec<TypedEffectHandler>,
        failed_handlers: Vec<TypedFailedHandler>,
    },
    /// `context("msg") { ... }` unifying heterogeneous `Failed[E]` (`E: Show`) into `Failed[Error]`.
    ContextBlock {
        message: Box<TypedExpr>,
        body: TypedBlock,
        error_struct_id: TypeId,
        /// `(err_ty, show_fn_id)` for every distinct `Failed[E]` raised inside `body`.
        captured_errs: Vec<(Ty, FnId)>,
    },
    /// `catch { ... }` converting `T with(Failed[E])` into `Result[T, E]`.
    CatchBlock {
        body: TypedBlock,
        ok_ty: Ty,
        err_ty: Ty,
    },
    /// `extern "C"` FFI call requiring `with(Ffi)`.
    ExternCall {
        extern_id: ExternFnId,
        args: Vec<TypedExpr>,
    },
    /// Structured concurrency primitives under `with(Async)`.
    AsyncAll {
        task_a: FnId,
        task_b: FnId,
        ty_a: Ty,
        ty_b: Ty,
    },
    AsyncRace {
        task_a: FnId,
        task_b: FnId,
    },
    AsyncTimeout {
        ms: Box<TypedExpr>,
        body: TypedBlock,
    },
    AsyncOffload {
        task_fn: Option<FnId>,
        body: Option<TypedBlock>,
    },
    /// `std.ffi` safe C ABI primitives (isolated under `with(Ffi)`).
    FfiWithCStr {
        s: Box<TypedExpr>,
        ptr_param: String,
        body: TypedBlock,
    },
    FfiWithSlice {
        vec: Box<TypedExpr>,
        elem_ty: Ty,
        ptr_param: String,
        len_param: String,
        body: TypedBlock,
    },
    FfiOutPtr {
        elem_ty: Ty,
    },
    FfiReadOut {
        buf: Box<TypedExpr>,
        elem_ty: Ty,
    },
    FfiManage {
        raw_ptr: Box<TypedExpr>,
        free_extern_id: ExternFnId,
    },
    FfiManagedRaw {
        managed: Box<TypedExpr>,
    },
    FfiPtrIsNull {
        ptr: Box<TypedExpr>,
    },
    StepContinue(Box<TypedExpr>),
    StepStop(Box<TypedExpr>),
    /// Same-bit-width primitive bit reinterpretation (`bitcast[Target](expr)`).
    Bitcast {
        expr: Box<TypedExpr>,
    },
    /// Zero-cost type-tag / nominal-wrapper / phantom-type reinterpretation (`retag[Target](expr)`).
    Retag {
        expr: Box<TypedExpr>,
    },
    /// Lossless primitive numeric widening (`widen[T](expr)`).
    Widen {
        expr: Box<TypedExpr>,
    },
    /// Checked primitive numeric narrowing returning `Option[T]` (`narrow[T](expr)`).
    Narrow {
        expr: Box<TypedExpr>,
    },
    /// Explicit primitive numeric cast (`expr as Target`).
    Cast {
        expr: Box<TypedExpr>,
        from_ty: Ty,
        to_ty: Ty,
    },
    Unary {
        op: UnaryOp,
        operand: Box<TypedExpr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<TypedExpr>,
        rhs: Box<TypedExpr>,
    },
    Call {
        func: FnId,
        args: Vec<TypedExpr>,
    },
    /// User/derived trait method invocation lowered via dictionary passing (`DictNew` + `CallIndirect`).
    TraitMethodCall {
        impl_id: ImplId,
        method_idx: usize,
        func: FnId,
        args: Vec<TypedExpr>,
    },
    /// Custom user-defined `Iterable` conversion via dictionary passing (built-in collections never use this).
    IterableToVec {
        impl_id: ImplId,
        func: FnId,
        source: Box<TypedExpr>,
    },
    /// Custom user-defined `FromIter` construction via dictionary passing.
    FromIterFromVec {
        impl_id: ImplId,
        func: FnId,
        vec: Box<TypedExpr>,
    },
    IntrinsicCall {
        op: IntrinsicOp,
        args: Vec<TypedExpr>,
    },
    Traversal(TypedTraversal),
    FieldAccess {
        base: Box<TypedExpr>,
        type_id: TypeId,
        field_idx: usize,
    },
    TupleIndex {
        base: Box<TypedExpr>,
        index: usize,
    },
    If {
        cond: Box<TypedExpr>,
        then_branch: TypedBlock,
        else_branch: Box<TypedExpr>,
    },
    Match {
        scrutinee: Box<TypedExpr>,
        arms: Vec<TypedMatchArm>,
    },
    Block(TypedBlock),
    Return {
        value: Option<Box<TypedExpr>>,
    },
    Error,
}

#[derive(Debug, Clone)]
pub struct TypedMatchArm {
    pub pattern: TypedPattern,
    pub body: TypedExpr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TypedPattern {
    pub kind: TypedPatternKind,
    pub ty: Ty,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum TypedPatternKind {
    Wildcard,
    Var(String),
    IntLit(i64),
    CharLit(char),
    BoolLit(bool),
    StringLit(String),
    Unit,
    Tuple(Vec<TypedPattern>),
    /// Tuple pattern `(a, b)` matching a nominal `type` record.
    NominalTuple {
        type_id: TypeId,
        fields: Vec<TypedPattern>,
    },
    Enum {
        enum_id: EnumId,
        tag: u32,
        args: Vec<TypedPattern>,
    },
    OptionSome(Box<TypedPattern>),
    OptionNone,
    ResultOk(Box<TypedPattern>),
    ResultErr(Box<TypedPattern>),
    StepContinue(Box<TypedPattern>),
    StepStop(Box<TypedPattern>),
}

/// Tail-resumptive handler implementation for one effect (`Effect.op` arms).
#[derive(Debug, Clone)]
pub struct TypedEffectHandler {
    pub effect_id: EffectId,
    pub effect_name: String,
    /// Free local variables captured from enclosing scope by any arm of this handler.
    pub captures: Vec<(String, Ty)>,
    /// Outer effects (non-Failed, non-Diverge, non-Ffi) captured from enclosing scope for handler arm calls.
    pub outer_effects: Vec<String>,
    /// One handler arm per operation of `effect_id` (ordered by `op_idx`).
    pub op_arms: Vec<TypedEffectOpArm>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TypedEffectOpArm {
    pub op_idx: usize,
    pub op_name: String,
    pub params: Vec<(String, Ty)>,
    /// Expression computing the value passed to tail `resume(val)` (has type `op.ret`).
    pub body: TypedExpr,
    pub span: Span,
}

/// Abortive (0-shot) handler for `Failed[err_ty].raise(err_param) -> fallback`.
#[derive(Debug, Clone)]
pub struct TypedFailedHandler {
    pub err_ty: Ty,
    pub err_param: String,
    pub body: TypedExpr,
    pub span: Span,
}
