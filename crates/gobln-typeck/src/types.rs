use std::fmt;

use gobln_syntax::Span;
use gobln_syntax::ast::PrimType;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TypeId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EnumId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FnId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TraitId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ImplId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExternFnId(pub usize);

/// Three-state boundedness lattice for compile-time fused iteration recipes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecipeBoundedness {
    Bounded,
    Unbounded,
    MayTerminate,
}

/// Compile-time-only metadata for a non-first-class fused iteration recipe (`FusedRecipe#<id>[T]`).
/// Boxed inside `Ty::FusedRecipe` so `size_of::<Ty>()` stays compact.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RecipeMeta {
    pub id: u32,
    pub elem_ty: Ty,
    pub boundedness: RecipeBoundedness,
    pub delayed_effects: Vec<String>,
}

/// Unique nominal type metadata for a non-escaping Tier 1 capturing lambda.
/// Boxed inside `Ty::Closure` so `size_of::<Ty>()` stays compact.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClosureTy {
    pub id: u32,
    pub env_ty_id: TypeId,
    pub fn_id: FnId,
    pub params: Vec<Ty>,
    pub ret: Ty,
    pub effects: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ty {
    Unit,
    /// Bottom / uninhabited diverging type `!`.
    Never,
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
    Char,
    String,
    Tuple(Vec<Ty>),
    Array(Box<Ty>, usize),
    Vec(Box<Ty>),
    Slice(Box<Ty>),
    Deque(Box<Ty>),
    Map(Box<Ty>, Box<Ty>),
    Set(Box<Ty>),
    SortedMap(Box<Ty>, Box<Ty>),
    Heap(Box<Ty>),
    Arena(Box<Ty>),
    Id(Box<Ty>),
    Grid(Box<Ty>),
    /// Structure-of-arrays vector `SoaVec[T]`: one 32-byte aligned heap buffer per flat POD struct field.
    SoaVec(Box<Ty>),
    /// Compiler-internal handle to one column of a `SoaVec[T]` (`s.field`), only valid as a
    /// transient expression for `s.field[i]` / `s.field.set(i, v)` / `soa::map_col(s, s.field, f)`.
    SoaCol(TypeId, u32),
    /// Compiler-internal transient stream over 1..=4 fused sources (`SoaVec` columns, flat-POD
    /// `Vec[T]`, or `i64` half-open `Range`) produced by `.zip(...)` / `.map(...)` / `.filter(...)`,
    /// which must be terminated with `.write_col(...)`, `.write_vec(...)`, `.fold(...)`, or `.sum()`.
    FusedStream(Vec<Ty>),
    NonEmpty(Box<Ty>),
    BitSet,
    Range(Box<Ty>),
    RangeFrom(Box<Ty>),
    Struct(TypeId),
    Enum(EnumId),
    Option(Box<Ty>),
    Result(Box<Ty>, Box<Ty>),
    Step(Box<Ty>),
    /// Opaque C ABI pointer (`std.ffi.RawPtr`).
    RawPtr,
    /// C ABI out-parameter buffer (`std.ffi.OutBuf[T]`, passed as `T*`).
    OutBuf(Box<Ty>),
    /// FBIP reference-counted C handle with destructor (`std.ffi.ManagedPtr`).
    ManagedPtr,
    /// Arbitrary-precision signed integer (`bigint::BigInt`).
    BigInt,
    /// Compiled immutable linear-time UTF-8 regular expression handle (`regex::Regex`).
    Regex,
    /// RC-managed SQLite database handle (`sqlite::SqliteDb`).
    SqliteDb,
    /// RC-managed PostgreSQL client handle (`postgres::PgClient`).
    PgClient,
    /// RC-managed hob backend handle (`hob::HobHandle`).
    HobHandle,
    /// Pure deterministic streaming hasher state (`std.hasher.Hasher`, lowered to scalar `u64`).
    Hasher,
    Fn {
        params: Vec<Ty>,
        ret: Box<Ty>,
        effects: Vec<String>,
    },
    /// Unique nominal type of a non-escaping Tier 1 capturing lambda (`ClosureEnv#<id>[captured_types]`).
    /// Kept strictly distinct from `Ty::Fn` so the erasure/coercion boundary can later be upgraded
    /// to Tier 2 fat-closure boxing without rewriting capture analysis or Tier 1 specialization.
    Closure(Box<ClosureTy>),
    /// Compile-time-only, non-first-class, affine (single-use) fused iteration recipe.
    FusedRecipe(Box<RecipeMeta>),
    /// Generic type parameter inside a polymorphic function/trait template.
    TypeParam(String),
    /// Fresh unification type variable (`?T0`, `?T1`, ...) resolved before IR lowering.
    Var(u32),
    /// Placeholder for partial bidirectional inference (e.g. `Continue(s)` before `Stop(r)` on `Step`).
    Unknown,
    Error,
}

impl Ty {
    pub fn from_prim(p: PrimType) -> Self {
        match p {
            PrimType::I32 => Self::I32,
            PrimType::I64 => Self::I64,
            PrimType::U8 => Self::U8,
            PrimType::U16 => Self::U16,
            PrimType::U32 => Self::U32,
            PrimType::U64 => Self::U64,
            PrimType::Usize => Self::Usize,
            PrimType::F32 => Self::F32,
            PrimType::F64 => Self::F64,
            PrimType::Bool => Self::Bool,
            PrimType::Char => Self::Char,
            PrimType::String => Self::String,
        }
    }

    pub fn is_integer(&self) -> bool {
        matches!(
            self,
            Self::I32 | Self::I64 | Self::U8 | Self::U16 | Self::U32 | Self::U64 | Self::Usize
        )
    }

    pub fn is_unsigned_integer(&self) -> bool {
        matches!(
            self,
            Self::U8 | Self::U16 | Self::U32 | Self::U64 | Self::Usize
        )
    }

    pub fn is_numeric(&self) -> bool {
        matches!(
            self,
            Self::I32
                | Self::I64
                | Self::U8
                | Self::U16
                | Self::U32
                | Self::U64
                | Self::Usize
                | Self::F32
                | Self::F64
                | Self::BigInt
        )
    }

    pub fn is_signed_numeric(&self) -> bool {
        matches!(
            self,
            Self::I32 | Self::I64 | Self::F32 | Self::F64 | Self::BigInt
        )
    }

    /// Returns the yielded element type for iterable collections and ranges.
    pub fn iter_elem_ty(&self) -> Option<Self> {
        match self {
            Self::Array(t, _)
            | Self::Vec(t)
            | Self::Slice(t)
            | Self::Deque(t)
            | Self::NonEmpty(t)
            | Self::Range(t)
            | Self::RangeFrom(t)
            | Self::Set(t) => Some((**t).clone()),
            Self::Map(k, v) | Self::SortedMap(k, v) => {
                Some(Self::Tuple(vec![(**k).clone(), (**v).clone()]))
            }
            Self::FusedRecipe(r) => Some(r.elem_ty.clone()),
            _ => None,
        }
    }

    /// Returns the three-state boundedness of an iterable or fused recipe type.
    pub fn recipe_boundedness(&self) -> Option<RecipeBoundedness> {
        match self {
            Self::RangeFrom(_) => Some(RecipeBoundedness::Unbounded),
            Self::FusedRecipe(r) => Some(r.boundedness),
            other if other.iter_elem_ty().is_some() => Some(RecipeBoundedness::Bounded),
            _ => None,
        }
    }

    pub fn is_unbounded_iter(&self) -> bool {
        matches!(self, Self::RangeFrom(_))
            || matches!(self, Self::FusedRecipe(r) if r.boundedness == RecipeBoundedness::Unbounded)
    }

    /// Unifies two types that may contain `Ty::Unknown` placeholders (e.g. `Step(i64, Unknown)` + `Step(Unknown, bool)`).
    pub fn unify(a: &Self, b: &Self) -> Option<Self> {
        if a == b {
            return Some(a.clone());
        }
        match (a, b) {
            (Self::Error, _) | (_, Self::Error) => Some(Self::Error),
            (Self::Unknown, other) | (other, Self::Unknown) => Some(other.clone()),
            (Self::Option(x), Self::Option(y)) => {
                Self::unify(x, y).map(|t| Self::Option(Box::new(t)))
            }
            (Self::Result(ok1, err1), Self::Result(ok2, err2)) => {
                let ok = Self::unify(ok1, ok2)?;
                let err = Self::unify(err1, err2)?;
                Some(Self::Result(Box::new(ok), Box::new(err)))
            }
            (Self::Step(t1), Self::Step(t2)) => {
                Self::unify(t1, t2).map(|t| Self::Step(Box::new(t)))
            }
            (Self::Slice(t1), Self::Slice(t2)) => {
                Self::unify(t1, t2).map(|t| Self::Slice(Box::new(t)))
            }
            (Self::RangeFrom(t1), Self::RangeFrom(t2)) => {
                Self::unify(t1, t2).map(|t| Self::RangeFrom(Box::new(t)))
            }
            (Self::Tuple(xs), Self::Tuple(ys)) if xs.len() == ys.len() => {
                let mut out = Vec::with_capacity(xs.len());
                for (x, y) in xs.iter().zip(ys.iter()) {
                    out.push(Self::unify(x, y)?);
                }
                Some(Self::Tuple(out))
            }
            _ => None,
        }
    }

    pub fn display(&self, structs: &[StructDef], enums: &[EnumDef]) -> String {
        match self {
            Self::Unit => "()".to_string(),
            Self::Never => "!".to_string(),
            Self::I32 => "i32".to_string(),
            Self::I64 => "i64".to_string(),
            Self::U8 => "u8".to_string(),
            Self::U16 => "u16".to_string(),
            Self::U32 => "u32".to_string(),
            Self::U64 => "u64".to_string(),
            Self::Usize => "usize".to_string(),
            Self::F32 => "f32".to_string(),
            Self::F64 => "f64".to_string(),
            Self::Bool => "bool".to_string(),
            Self::Char => "char".to_string(),
            Self::String => "String".to_string(),
            Self::Tuple(elems) => {
                let parts: Vec<_> = elems.iter().map(|t| t.display(structs, enums)).collect();
                format!("({})", parts.join(", "))
            }
            Self::Array(elem, len) => format!("Array[{}, {len}]", elem.display(structs, enums)),
            Self::Vec(elem) => format!("Vec[{}]", elem.display(structs, enums)),
            Self::Slice(elem) => format!("Slice[{}]", elem.display(structs, enums)),
            Self::Deque(elem) => format!("Deque[{}]", elem.display(structs, enums)),
            Self::Map(k, v) => format!(
                "Map[{}, {}]",
                k.display(structs, enums),
                v.display(structs, enums)
            ),
            Self::Set(elem) => format!("Set[{}]", elem.display(structs, enums)),
            Self::SortedMap(k, v) => format!(
                "SortedMap[{}, {}]",
                k.display(structs, enums),
                v.display(structs, enums)
            ),
            Self::Heap(elem) => format!("Heap[{}]", elem.display(structs, enums)),
            Self::Arena(elem) => format!("Arena[{}]", elem.display(structs, enums)),
            Self::Id(elem) => format!("Id[{}]", elem.display(structs, enums)),
            Self::Grid(elem) => format!("Grid[{}]", elem.display(structs, enums)),
            Self::SoaVec(elem) => format!("SoaVec[{}]", elem.display(structs, enums)),
            Self::SoaCol(sid, fidx) => {
                let base = structs
                    .get(sid.0)
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| format!("Struct#{}", sid.0));
                format!("SoaCol[{base}#{fidx}]")
            }
            Self::FusedStream(cols) => {
                let parts: Vec<String> = cols.iter().map(|t| t.display(structs, enums)).collect();
                format!("FusedStream[{}]", parts.join(", "))
            }
            Self::NonEmpty(elem) => format!("NonEmpty[{}]", elem.display(structs, enums)),
            Self::BitSet => "BitSet".to_string(),
            Self::Range(elem) => format!("Range[{}]", elem.display(structs, enums)),
            Self::RangeFrom(elem) => format!("RangeFrom[{}]", elem.display(structs, enums)),
            Self::Struct(id) => structs
                .get(id.0)
                .map(|s| s.name.clone())
                .unwrap_or_else(|| format!("Struct#{}", id.0)),
            Self::Enum(id) => enums
                .get(id.0)
                .map(|e| e.name.clone())
                .unwrap_or_else(|| format!("Enum#{}", id.0)),
            Self::Option(inner) => format!("Option[{}]", inner.display(structs, enums)),
            Self::Result(ok, err) => format!(
                "Result[{}, {}]",
                ok.display(structs, enums),
                err.display(structs, enums)
            ),
            Self::Step(inner) => format!("Step[{}]", inner.display(structs, enums)),
            Self::RawPtr => "RawPtr".to_string(),
            Self::OutBuf(inner) => format!("OutBuf[{}]", inner.display(structs, enums)),
            Self::ManagedPtr => "ManagedPtr".to_string(),
            Self::BigInt => "BigInt".to_string(),
            Self::Regex => "Regex".to_string(),
            Self::SqliteDb => "SqliteDb".to_string(),
            Self::PgClient => "PgClient".to_string(),
            Self::HobHandle => "HobHandle".to_string(),
            Self::Hasher => "Hasher".to_string(),
            Self::Fn {
                params,
                ret,
                effects,
            } => {
                let ps: Vec<_> = params.iter().map(|t| t.display(structs, enums)).collect();
                let r = ret.display(structs, enums);
                if effects.is_empty() {
                    format!("fn({}) -> {r}", ps.join(", "))
                } else {
                    format!("fn({}) -> {r} with({})", ps.join(", "), effects.join(", "))
                }
            }
            Self::Closure(c) => {
                let ps: Vec<_> = c.params.iter().map(|t| t.display(structs, enums)).collect();
                let r = c.ret.display(structs, enums);
                format!("ClosureEnv#{}[fn({}) -> {r}]", c.id, ps.join(", "))
            }
            Self::FusedRecipe(r) => {
                format!(
                    "FusedRecipe#{}[{}]",
                    r.id,
                    r.elem_ty.display(structs, enums)
                )
            }
            Self::TypeParam(name) => name.clone(),
            Self::Var(id) => format!("?T{id}"),
            Self::Unknown => "_".to_string(),
            Self::Error => "<error>".to_string(),
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.display(&[], &[]))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructDef {
    pub id: TypeId,
    pub name: String,
    pub fields: Vec<(String, Ty)>,
    pub is_c_repr: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumDef {
    pub id: EnumId,
    pub name: String,
    pub variants: Vec<VariantDef>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantDef {
    pub tag: u32,
    pub name: String,
    pub field_names: Vec<Option<String>>,
    pub payloads: Vec<Ty>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnSig {
    pub id: FnId,
    pub name: String,
    pub params: Vec<(String, Ty)>,
    pub ret: Ty,
    pub effects: Vec<String>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraitMethodSig {
    pub name: String,
    pub params: Vec<(String, Ty)>,
    pub ret: Ty,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraitDef {
    pub id: TraitId,
    pub name: String,
    pub is_builtin: bool,
    pub type_params: Vec<String>,
    pub methods: Vec<TraitMethodSig>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraitImpl {
    pub id: ImplId,
    pub trait_name: String,
    pub trait_args: Vec<Ty>,
    pub target_ty: Ty,
    pub methods: Vec<(String, FnId)>,
    pub is_derived: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectOpSig {
    pub name: String,
    pub params: Vec<(String, Ty)>,
    pub ret: Ty,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectDef {
    pub id: EffectId,
    pub name: String,
    pub is_builtin: bool,
    pub ops: Vec<EffectOpSig>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternFnDef {
    pub id: ExternFnId,
    pub abi: String,
    pub name: String,
    pub params: Vec<(String, Ty)>,
    pub ret: Ty,
    pub span: Span,
}
