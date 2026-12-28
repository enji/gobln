use crate::span::Span;

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub doc: Option<String>,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Use(UseDecl),
    Fn(FnDecl),
    /// Bodyless `builtin fn name[T](..) -> R with(E);` stub (only valid under `stdlib/`).
    BuiltinFn(FnSig),
    /// Documentation-only `builtin trait Name { ... }` stub (only valid under `stdlib/`).
    BuiltinTrait(BuiltinTraitDecl),
    Type(TypeDecl),
    Enum(EnumDecl),
    Mod(ModDecl),
    Impl(ImplDecl),
    Effect(EffectDecl),
    EffectAlias(EffectAliasDecl),
    Const(ConstDecl),
    Extern(ExternBlock),
    Test(TestDecl),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExternBlock {
    pub abi: String,
    pub fns: Vec<FnSig>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GenericParam {
    pub name: String,
    pub bounds: Vec<TraitBound>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraitBound {
    pub name: String,
    pub args: Vec<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnSig {
    pub doc: Option<String>,
    pub name: String,
    pub type_params: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub ret_type: TypeExpr,
    pub effects: Vec<EffectRef>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BuiltinTraitDecl {
    pub doc: Option<String>,
    pub name: String,
    pub methods: Vec<FnSig>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EffectDecl {
    pub doc: Option<String>,
    pub name: String,
    pub type_params: Vec<GenericParam>,
    pub ops: Vec<FnSig>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EffectAliasDecl {
    pub doc: Option<String>,
    pub name: String,
    pub members: Vec<EffectRef>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConstDecl {
    pub doc: Option<String>,
    pub is_pub: bool,
    pub name: String,
    pub ty: TypeExpr,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TestDecl {
    pub name: String,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModDecl {
    pub doc: Option<String>,
    pub inner_doc: Option<String>,
    pub name: String,
    pub name_span: Span,
    pub items: Vec<Item>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UseDecl {
    pub path: Vec<String>,
    pub kind: UseKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UseItem {
    /// Contextual `self` inside braced `use path.{self, Item};`.
    SelfModule { span: Span },
    /// Named item inside braced `use path.{Item, ...};`.
    Named { name: String, span: Span },
}

#[derive(Debug, Clone, PartialEq)]
pub enum UseKind {
    /// `use std.collections.map.Map;` or `use net.http.Client as HttpClient;`
    Qualified { alias: Option<String> },
    /// `use std.collections.vec.{collect, fold};` or `use std.collections.bitset.{self, BitSet};`
    Selective(Vec<UseItem>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImplDecl {
    pub doc: Option<String>,
    pub type_params: Vec<GenericParam>,
    pub trait_name: String,
    pub trait_span: Span,
    pub target_type: TypeExpr,
    pub methods: Vec<FnDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EffectRef {
    pub name: String,
    pub args: Vec<TypeExpr>,
    pub span: Span,
}

impl EffectRef {
    pub fn display_name(&self) -> String {
        if self.args.is_empty() {
            self.name.clone()
        } else {
            let args: Vec<_> = self.args.iter().map(TypeExpr::display_raw).collect();
            format!("{}[{}]", self.name, args.join(", "))
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnDecl {
    pub doc: Option<String>,
    pub is_pub: bool,
    pub name: String,
    pub type_params: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub ret_type: TypeExpr,
    pub effects: Vec<EffectRef>,
    pub requires: Vec<Expr>,
    pub ensures: Vec<Expr>,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    pub ty: TypeExpr,
    pub span: Span,
}

/// Nominal named product tuple with optional default field values:
/// `type OptSpec = (short: Option[char] = None, help: String = "") derive(Eq, Show);`
#[derive(Debug, Clone, PartialEq)]
pub struct TypeDecl {
    pub doc: Option<String>,
    pub is_pub: bool,
    pub name: String,
    pub type_params: Vec<GenericParam>,
    pub derives: Vec<String>,
    pub fields: Vec<FieldDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDecl {
    pub name: String,
    pub ty: TypeExpr,
    pub default: Option<Expr>,
    pub span: Span,
}

/// Tuple-only sum type: `enum Command derive(Eq, Show) { Quit, Move(x: i64, y: i64), Echo(String) }`
#[derive(Debug, Clone, PartialEq)]
pub struct EnumDecl {
    pub doc: Option<String>,
    pub is_pub: bool,
    pub name: String,
    pub type_params: Vec<GenericParam>,
    pub derives: Vec<String>,
    pub variants: Vec<VariantDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VariantDecl {
    pub name: String,
    pub payloads: Vec<VariantField>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VariantField {
    pub name: Option<String>,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrimType {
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
}

impl PrimType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::Usize => "usize",
            Self::F32 => "f32",
            Self::F64 => "f64",
            Self::Bool => "bool",
            Self::Char => "char",
            Self::String => "String",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeExpr {
    pub kind: TypeExprKind,
    pub span: Span,
}

impl TypeExpr {
    pub fn display_raw(&self) -> String {
        match &self.kind {
            TypeExprKind::Unit => "()".to_string(),
            TypeExprKind::Never => "!".to_string(),
            TypeExprKind::Prim(p) => p.as_str().to_string(),
            TypeExprKind::ConstInt(n) => n.to_string(),
            TypeExprKind::Named { name, args } => {
                if args.is_empty() {
                    name.clone()
                } else {
                    let rendered: Vec<_> = args.iter().map(Self::display_raw).collect();
                    format!("{name}[{}]", rendered.join(", "))
                }
            }
            TypeExprKind::Tuple(elems) => {
                let rendered: Vec<_> = elems.iter().map(Self::display_raw).collect();
                format!("({})", rendered.join(", "))
            }
            TypeExprKind::Fn {
                params,
                ret,
                effects,
            } => {
                let ps: Vec<_> = params.iter().map(Self::display_raw).collect();
                let r = ret.display_raw();
                if effects.is_empty() {
                    format!("fn({}) -> {r}", ps.join(", "))
                } else {
                    let es: Vec<_> = effects.iter().map(EffectRef::display_name).collect();
                    format!("fn({}) -> {r} with({})", ps.join(", "), es.join(", "))
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeExprKind {
    Unit,
    /// Bottom / uninhabited diverging type `!`.
    Never,
    Prim(PrimType),
    ConstInt(usize),
    Named {
        name: String,
        args: Vec<TypeExpr>,
    },
    Tuple(Vec<TypeExpr>),
    Fn {
        params: Vec<TypeExpr>,
        ret: Box<TypeExpr>,
        effects: Vec<EffectRef>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Let {
        pattern: Pattern,
        ty: Option<TypeExpr>,
        value: Expr,
        span: Span,
    },
    Guard {
        cond: Expr,
        span: Span,
    },
    /// Non-capturing local `fn` item declared inside a block.
    Fn(FnDecl),
    Expr {
        expr: Expr,
        span: Span,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitXor,
    BitOr,
    Shl,
    Shr,
}

impl BinaryOp {
    pub fn symbol(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Rem => "%",
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::And => "&&",
            Self::Or => "||",
            Self::BitAnd => "&",
            Self::BitXor => "^",
            Self::BitOr => "|",
            Self::Shl => "<<",
            Self::Shr => ">>",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConvKind {
    Bitcast,
    Retag,
    Widen,
    Narrow,
}

impl ConvKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bitcast => "bitcast",
            Self::Retag => "retag",
            Self::Widen => "widen",
            Self::Narrow => "narrow",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Lambda {
    pub params: Vec<String>,
    pub param_tys: Vec<Option<TypeExpr>>,
    pub ret_type: Option<TypeExpr>,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum InterpPart {
    Literal(String),
    Expr(Expr),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    IntLit(u64, Option<PrimType>),
    FloatLit(f64, Option<PrimType>),
    CharLit(char),
    BoolLit(bool),
    StringLit(String),
    StringInterp(Vec<InterpPart>),
    UnitLit,
    Hole(Option<String>),
    Var(String),
    Tuple(Vec<Expr>),
    ArrayLit(Vec<Expr>),
    Lambda(Lambda),
    EnumCtor {
        enum_name: String,
        variant_name: String,
        args: Vec<Expr>,
        arg_labels: Vec<Option<(String, Span)>>,
    },
    /// Nominal `type` record constructor (or imported unqualified enum variant):
    /// `Point(1, 2)`, `Point(x: 1, y: 2)`, `Pair[i64, String](1, "a")`, `Class("card")`.
    TypeCtor {
        type_name: String,
        type_args: Vec<TypeExpr>,
        args: Vec<Expr>,
        arg_labels: Vec<Option<(String, Span)>>,
    },
    Conv {
        kind: ConvKind,
        target: TypeExpr,
        expr: Box<Expr>,
    },
    Cast {
        expr: Box<Expr>,
        target: TypeExpr,
    },
    Range {
        start: Box<Expr>,
        end: Box<Expr>,
        inclusive: bool,
    },
    RangeFrom {
        start: Box<Expr>,
    },
    Unary {
        op: UnaryOp,
        operand: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        type_args: Vec<TypeExpr>,
        args: Vec<Expr>,
        arg_labels: Vec<Option<(String, Span)>>,
    },
    FieldAccess {
        base: Box<Expr>,
        field: String,
    },
    /// Static `::`-separated path (e.g. `vec::push`, `std::math::PI`, `math::gcd`).
    Path(Vec<String>),
    TupleIndex {
        base: Box<Expr>,
        index: usize,
    },
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    /// Postfix try/propagate operator: `expr?` (promotes `Result[T, E]` to `T with(Failed[E])`).
    Try(Box<Expr>),
    If {
        cond: Box<Expr>,
        then_branch: Block,
        else_branch: Box<Expr>,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    Handle {
        body: Box<Expr>,
        arms: Vec<HandleArm>,
    },
    Block(Block),
    Return(Option<Box<Expr>>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct HandleArm {
    pub effect_name: String,
    pub effect_args: Vec<TypeExpr>,
    pub op_name: String,
    pub params: Vec<String>,
    pub body: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PatternKind {
    Wildcard,
    Var(String),
    IntLit(i64),
    CharLit(char),
    BoolLit(bool),
    StringLit(String),
    Unit,
    Tuple(Vec<Pattern>),
    Enum {
        enum_name: String,
        variant_name: String,
        args: Vec<Pattern>,
    },
}
