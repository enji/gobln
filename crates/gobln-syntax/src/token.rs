use crate::ast::PrimType;
use crate::span::Span;

#[derive(Debug, Clone, PartialEq)]
pub enum RawStringPart {
    Literal(String),
    ExprSource { src: String, span: Span },
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    // Keywords
    Pub,
    Fn,
    Let,
    Const,
    Type,
    Enum,
    Mod,
    Impl,
    For,
    Trait,
    Effect,
    With,
    Handle,
    Match,
    If,
    Else,
    Guard,
    Return,
    Derive,
    Use,
    As,
    Test,
    Extern,
    Requires,
    Ensures,
    True,
    False,

    // Doc comments (`/// ...` and `//! ...`)
    DocComment(String),
    ModuleDocComment(String),

    // Identifiers
    LowerIdent(String),
    UpperIdent(String),
    Underscore,

    // Literals & Holes
    IntLit(u64, Option<PrimType>),
    FloatLit(f64, Option<PrimType>),
    CharLit(char),
    ByteLit(u8),
    StringLit(String),
    InterpString(Vec<RawStringPart>),
    Hole(Option<String>),

    // Operators
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    EqEq,
    BangEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Amp,      // &
    AmpAmp,   // &&
    Pipe,     // |
    PipePipe, // ||
    Caret,    // ^
    Tilde,    // ~
    Shl,      // <<
    Shr,      // >>
    Bang,     // !
    Eq,
    Arrow,    // ->
    FatArrow, // =>
    DotDot,   // ..
    DotDotEq, // ..=

    // Delimiters & punctuation
    ColonColon, // ::
    Colon,
    Semi,
    Comma,
    Dot,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,

    Eof,
}

impl TokenKind {
    pub fn description(&self) -> &'static str {
        match self {
            Self::Pub => "`pub`",
            Self::Fn => "`fn`",
            Self::Let => "`let`",
            Self::Const => "`const`",
            Self::Type => "`type`",
            Self::Enum => "`enum`",
            Self::Mod => "`mod`",
            Self::Impl => "`impl`",
            Self::For => "`for`",
            Self::Trait => "`trait`",
            Self::Effect => "`effect`",
            Self::With => "`with`",
            Self::Handle => "`handle`",
            Self::Match => "`match`",
            Self::If => "`if`",
            Self::Else => "`else`",
            Self::Guard => "`guard`",
            Self::Return => "`return`",
            Self::Derive => "`derive`",
            Self::Use => "`use`",
            Self::As => "`as`",
            Self::Test => "`test`",
            Self::Extern => "`extern`",
            Self::Requires => "`requires`",
            Self::Ensures => "`ensures`",
            Self::True => "`true`",
            Self::False => "`false`",
            Self::DocComment(_) => "doc comment (`///`)",
            Self::ModuleDocComment(_) => "module doc comment (`//!`)",
            Self::LowerIdent(_) => "snake_case identifier",
            Self::UpperIdent(_) => "PascalCase identifier",
            Self::Underscore => "`_`",
            Self::IntLit(_, _) => "integer literal",
            Self::FloatLit(_, _) => "float literal",
            Self::CharLit(_) => "char literal",
            Self::ByteLit(_) => "byte literal",
            Self::StringLit(_) => "string literal",
            Self::InterpString(_) => "interpolated string literal",
            Self::Hole(_) => "typed hole",
            Self::Plus => "`+`",
            Self::Minus => "`-`",
            Self::Star => "`*`",
            Self::Slash => "`/`",
            Self::Percent => "`%`",
            Self::EqEq => "`==`",
            Self::BangEq => "`!=`",
            Self::Lt => "`<`",
            Self::LtEq => "`<=`",
            Self::Gt => "`>`",
            Self::GtEq => "`>=`",
            Self::Amp => "`&`",
            Self::AmpAmp => "`&&`",
            Self::Pipe => "`|`",
            Self::PipePipe => "`||`",
            Self::Caret => "`^`",
            Self::Tilde => "`~`",
            Self::Shl => "`<<`",
            Self::Shr => "`>>`",
            Self::Bang => "`!`",
            Self::Eq => "`=`",
            Self::Arrow => "`->`",
            Self::FatArrow => "`=>`",
            Self::DotDot => "`..`",
            Self::DotDotEq => "`..=`",
            Self::ColonColon => "`::`",
            Self::Colon => "`:`",
            Self::Semi => "`;`",
            Self::Comma => "`,`",
            Self::Dot => "`.`",
            Self::LParen => "`(`",
            Self::RParen => "`)`",
            Self::LBrace => "`{`",
            Self::RBrace => "`}`",
            Self::LBracket => "`[`",
            Self::RBracket => "`]`",
            Self::Eof => "end of file",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}
