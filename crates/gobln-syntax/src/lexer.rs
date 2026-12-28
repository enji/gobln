use crate::ast::PrimType;
use crate::diagnostic::{
    Diagnostic, E0101_UNEXPECTED_TOKEN, E0102_UNTERMINATED_STRING, E0103_INVALID_LITERAL,
    E0109_FORBIDDEN_CONSTRUCT,
};
use crate::span::{LineIndex, Span};
use crate::token::{RawStringPart, Token, TokenKind};

pub struct Lexer<'a> {
    file: &'a str,
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    base_offset: usize,
    line_index: &'a LineIndex,
    pub diagnostics: Vec<Diagnostic>,
}

impl<'a> Lexer<'a> {
    pub fn new(file: &'a str, src: &'a str, line_index: &'a LineIndex) -> Self {
        Self {
            file,
            src,
            bytes: src.as_bytes(),
            pos: 0,
            base_offset: 0,
            line_index,
            diagnostics: Vec::new(),
        }
    }

    pub fn with_offset(
        file: &'a str,
        src: &'a str,
        base_offset: usize,
        line_index: &'a LineIndex,
    ) -> Self {
        Self {
            file,
            src,
            bytes: src.as_bytes(),
            pos: 0,
            base_offset,
            line_index,
            diagnostics: Vec::new(),
        }
    }

    fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.base_offset + start, self.base_offset + end)
    }

    pub fn tokenize(mut self) -> (Vec<Token>, Vec<Diagnostic>) {
        // Ignore leading `#!` shebang line at byte offset 0 so `.gob` scripts execute directly.
        if self.base_offset == 0
            && self.pos == 0
            && self.peek() == Some(b'#')
            && self.peek_at(1) == Some(b'!')
        {
            self.pos += 2;
            while let Some(b) = self.peek() {
                self.pos += 1;
                if b == b'\n' {
                    break;
                }
            }
        }

        let mut tokens = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.pos >= self.bytes.len() {
                tokens.push(Token {
                    kind: TokenKind::Eof,
                    span: self.span(self.pos, self.pos),
                });
                break;
            }
            if let Some(tok) = self.next_token() {
                tokens.push(tok);
            }
        }
        (tokens, self.diagnostics)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(b) = self.peek() {
                if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                    self.pos += 1;
                } else {
                    break;
                }
            }

            if self.peek() == Some(b'/') && self.peek_at(1) == Some(b'/') {
                // `///` (not `////`) and `//!` are doc comment tokens validated by the parser.
                if (self.peek_at(2) == Some(b'/') && self.peek_at(3) != Some(b'/'))
                    || self.peek_at(2) == Some(b'!')
                {
                    break;
                }
                self.pos += 2;
                while let Some(b) = self.peek() {
                    if b == b'\n' {
                        break;
                    }
                    self.pos += 1;
                }
                continue;
            }

            if self.peek() == Some(b'/') && self.peek_at(1) == Some(b'*') {
                let start = self.pos;
                self.pos += 2;
                let mut depth = 1usize;
                while depth > 0 && self.pos < self.bytes.len() {
                    if self.peek() == Some(b'/') && self.peek_at(1) == Some(b'*') {
                        depth += 1;
                        self.pos += 2;
                    } else if self.peek() == Some(b'*') && self.peek_at(1) == Some(b'/') {
                        depth -= 1;
                        self.pos += 2;
                    } else {
                        self.pos += 1;
                    }
                }
                let span = self.span(start, self.pos);
                self.diagnostics.push(
          Diagnostic::new(
            E0109_FORBIDDEN_CONSTRUCT,
            "block comments `/* ... */` are forbidden in gobln",
            self.file,
            span,
            self.line_index,
            "lexer",
          )
          .with_expected("single-line `//` comment")
          .with_actual("`/* ... */`")
          .with_hint("Use single-line `//` comments (or `///` doc comments directly above top-level declarations)."),
        );
                continue;
            }

            break;
        }
    }

    fn next_token(&mut self) -> Option<Token> {
        let start = self.pos;
        let b = self.peek()?;

        if b == b'/'
            && self.peek_at(1) == Some(b'/')
            && ((self.peek_at(2) == Some(b'/') && self.peek_at(3) != Some(b'/'))
                || self.peek_at(2) == Some(b'!'))
        {
            let is_module_doc = self.peek_at(2) == Some(b'!');
            self.pos += 3;
            let content_start = self.pos;
            while let Some(c) = self.peek() {
                if c == b'\n' || c == b'\r' {
                    break;
                }
                self.pos += 1;
            }
            let raw = &self.src[content_start..self.pos];
            let text = raw.strip_prefix(' ').unwrap_or(raw).to_string();
            return Some(Token {
                kind: if is_module_doc {
                    TokenKind::ModuleDocComment(text)
                } else {
                    TokenKind::DocComment(text)
                },
                span: self.span(start, self.pos),
            });
        }

        if b == b'b' && self.peek_at(1) == Some(b'\'') {
            return self.lex_byte(start);
        }

        if b == b'r' {
            if self.peek_at(1) == Some(b'"')
                && self.peek_at(2) == Some(b'"')
                && self.peek_at(3) == Some(b'"')
            {
                return self.lex_multiline_string(start, true);
            }
            if self.peek_at(1) == Some(b'"') {
                return self.lex_raw_single_string(start);
            }
        }

        if b.is_ascii_alphabetic() || b == b'_' {
            return self.lex_ident(start);
        }

        if b.is_ascii_digit() {
            return self.lex_number(start);
        }

        if b == b'"' {
            if self.peek_at(1) == Some(b'"') && self.peek_at(2) == Some(b'"') {
                return self.lex_multiline_string(start, false);
            }
            return self.lex_string(start);
        }

        if b == b'\'' {
            return self.lex_char(start);
        }

        if b == b'?' {
            self.pos += 1;
            if let Some(next) = self.peek()
                && (next.is_ascii_lowercase() || next == b'_')
            {
                let name_start = self.pos;
                while let Some(c) = self.peek() {
                    if c.is_ascii_alphanumeric() || c == b'_' {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                let name = self.src[name_start..self.pos].to_string();
                return Some(Token {
                    kind: TokenKind::Hole(Some(name)),
                    span: self.span(start, self.pos),
                });
            }
            return Some(Token {
                kind: TokenKind::Hole(None),
                span: self.span(start, self.pos),
            });
        }

        self.pos += 1;
        let kind = match b {
            b'+' => TokenKind::Plus,
            b'-' => {
                if self.peek() == Some(b'>') {
                    self.pos += 1;
                    TokenKind::Arrow
                } else {
                    TokenKind::Minus
                }
            }
            b'*' => TokenKind::Star,
            b'/' => TokenKind::Slash,
            b'%' => TokenKind::Percent,
            b'=' => {
                if self.peek() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::EqEq
                } else if self.peek() == Some(b'>') {
                    self.pos += 1;
                    TokenKind::FatArrow
                } else {
                    TokenKind::Eq
                }
            }
            b'!' => {
                if self.peek() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::BangEq
                } else {
                    TokenKind::Bang
                }
            }
            b'<' => {
                if self.peek() == Some(b'<') {
                    self.pos += 1;
                    if self.peek() == Some(b'=') {
                        self.pos += 1;
                        self.diagnostics.push(
                            Diagnostic::new(
                                E0109_FORBIDDEN_CONSTRUCT,
                                "compound assignment `<<=` is forbidden in gobln",
                                self.file,
                                self.span(start, self.pos),
                                self.line_index,
                                "lexer",
                            )
                            .with_hint(
                                "Bindings are immutable in gobln; use `let x = x << n;` instead.",
                            ),
                        );
                        return None;
                    }
                    TokenKind::Shl
                } else if self.peek() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::LtEq
                } else {
                    TokenKind::Lt
                }
            }
            b'>' => {
                if self.peek() == Some(b'>') {
                    self.pos += 1;
                    if self.peek() == Some(b'=') {
                        self.pos += 1;
                        self.diagnostics.push(
                            Diagnostic::new(
                                E0109_FORBIDDEN_CONSTRUCT,
                                "compound assignment `>>=` is forbidden in gobln",
                                self.file,
                                self.span(start, self.pos),
                                self.line_index,
                                "lexer",
                            )
                            .with_hint(
                                "Bindings are immutable in gobln; use `let x = x >> n;` instead.",
                            ),
                        );
                        return None;
                    }
                    TokenKind::Shr
                } else if self.peek() == Some(b'=') {
                    self.pos += 1;
                    TokenKind::GtEq
                } else {
                    TokenKind::Gt
                }
            }
            b'&' => {
                if self.peek() == Some(b'&') {
                    self.pos += 1;
                    TokenKind::AmpAmp
                } else if self.peek() == Some(b'=') {
                    self.pos += 1;
                    self.diagnostics.push(
                        Diagnostic::new(
                            E0109_FORBIDDEN_CONSTRUCT,
                            "compound assignment `&=` is forbidden in gobln",
                            self.file,
                            self.span(start, self.pos),
                            self.line_index,
                            "lexer",
                        )
                        .with_hint(
                            "Bindings are immutable in gobln; use `let x = x & mask;` instead.",
                        ),
                    );
                    return None;
                } else {
                    TokenKind::Amp
                }
            }
            b'|' if self.peek() == Some(b'>') => {
                self.pos += 1;
                self.diagnostics.push(
          Diagnostic::new(
            E0109_FORBIDDEN_CONSTRUCT,
            "pipeline operator `|>` is not supported in gobln",
            self.file,
            self.span(start, self.pos),
            self.line_index,
            "lexer",
          )
          .with_hint(
            "Use dot-call chaining instead: `expr.fn(args)` or `expr.(mod::fn)(args)` for module-qualified functions.",
          ),
        );
                return None;
            }
            b'|' if self.peek() == Some(b'|') => {
                self.pos += 1;
                TokenKind::PipePipe
            }
            b'|' if self.peek() == Some(b'=') => {
                self.pos += 1;
                self.diagnostics.push(
                    Diagnostic::new(
                        E0109_FORBIDDEN_CONSTRUCT,
                        "compound assignment `|=` is forbidden in gobln",
                        self.file,
                        self.span(start, self.pos),
                        self.line_index,
                        "lexer",
                    )
                    .with_hint("Bindings are immutable in gobln; use `let x = x | mask;` instead."),
                );
                return None;
            }
            b'|' => TokenKind::Pipe,
            b'^' => {
                if self.peek() == Some(b'=') {
                    self.pos += 1;
                    self.diagnostics.push(
                        Diagnostic::new(
                            E0109_FORBIDDEN_CONSTRUCT,
                            "compound assignment `^=` is forbidden in gobln",
                            self.file,
                            self.span(start, self.pos),
                            self.line_index,
                            "lexer",
                        )
                        .with_hint(
                            "Bindings are immutable in gobln; use `let x = x ^ mask;` instead.",
                        ),
                    );
                    return None;
                }
                TokenKind::Caret
            }
            b'~' => TokenKind::Tilde,
            b':' => {
                if self.peek() == Some(b':') {
                    self.pos += 1;
                    TokenKind::ColonColon
                } else {
                    TokenKind::Colon
                }
            }
            b'.' => {
                if self.peek() == Some(b'.') {
                    self.pos += 1;
                    if self.peek() == Some(b'=') {
                        self.pos += 1;
                        TokenKind::DotDotEq
                    } else {
                        TokenKind::DotDot
                    }
                } else {
                    TokenKind::Dot
                }
            }
            b';' => TokenKind::Semi,
            b',' => TokenKind::Comma,
            b'(' => TokenKind::LParen,
            b')' => TokenKind::RParen,
            b'{' => TokenKind::LBrace,
            b'}' => TokenKind::RBrace,
            b'[' => TokenKind::LBracket,
            b']' => TokenKind::RBracket,
            _ => {
                while self.pos < self.bytes.len() && !self.src.is_char_boundary(self.pos) {
                    self.pos += 1;
                }
                let ch = &self.src[start..self.pos];
                self.diagnostics.push(Diagnostic::new(
                    E0101_UNEXPECTED_TOKEN,
                    format!("unexpected character `{ch}`"),
                    self.file,
                    self.span(start, self.pos),
                    self.line_index,
                    "lexer",
                ));
                return None;
            }
        };

        Some(Token {
            kind,
            span: self.span(start, self.pos),
        })
    }

    fn lex_ident(&mut self, start: usize) -> Option<Token> {
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let text = &self.src[start..self.pos];
        let span = self.span(start, self.pos);

        if let Some(hint) = forbidden_keyword_hint(text) {
            self.diagnostics.push(
                Diagnostic::new(
                    E0109_FORBIDDEN_CONSTRUCT,
                    format!("forbidden construct `{text}` is not allowed in gobln"),
                    self.file,
                    span,
                    self.line_index,
                    "lexer",
                )
                .with_hint(hint),
            );
            return None;
        }

        let kind = match text {
            "pub" => TokenKind::Pub,
            "fn" => TokenKind::Fn,
            "let" => TokenKind::Let,
            "const" => TokenKind::Const,
            "type" => TokenKind::Type,
            "enum" => TokenKind::Enum,
            "mod" => TokenKind::Mod,
            "effect" => TokenKind::Effect,
            "impl" => TokenKind::Impl,
            "for" => TokenKind::For,
            "trait" => TokenKind::Trait,
            "with" => TokenKind::With,
            "handle" => TokenKind::Handle,
            "match" => TokenKind::Match,
            "if" => TokenKind::If,
            "else" => TokenKind::Else,
            "guard" => TokenKind::Guard,
            "return" => TokenKind::Return,
            "derive" => TokenKind::Derive,
            "use" => TokenKind::Use,
            "as" => TokenKind::As,
            "test" => TokenKind::Test,
            "extern" => TokenKind::Extern,
            "requires" => TokenKind::Requires,
            "ensures" => TokenKind::Ensures,
            "true" => TokenKind::True,
            "false" => TokenKind::False,
            "_" => TokenKind::Underscore,
            _ => {
                if text.as_bytes()[0].is_ascii_uppercase() {
                    TokenKind::UpperIdent(text.to_string())
                } else {
                    TokenKind::LowerIdent(text.to_string())
                }
            }
        };

        Some(Token { kind, span })
    }

    fn lex_number(&mut self, start: usize) -> Option<Token> {
        let mut radix = 10u32;
        let mut digit_start = start;

        if self.peek() == Some(b'0') {
            match self.peek_at(1) {
                Some(b'x') | Some(b'X') => {
                    radix = 16;
                    self.pos += 2;
                    digit_start = self.pos;
                }
                Some(b'b') | Some(b'B') => {
                    radix = 2;
                    self.pos += 2;
                    digit_start = self.pos;
                }
                _ => {}
            }
        }

        while let Some(b) = self.peek() {
            let valid = match radix {
                16 => b.is_ascii_hexdigit() || b == b'_',
                2 => b == b'0' || b == b'1' || b == b'_',
                _ => b.is_ascii_digit() || b == b'_',
            };
            if valid {
                self.pos += 1;
            } else {
                break;
            }
        }

        // Strict float literal rule:
        // - `0..10` / `0..=10`: `.` followed by `.` is a range operator, NOT a float.
        // - `5.add(3)` / `5.(math.gcd)(3)`: `.` followed by ident start or `(` is a dot call, NOT a float.
        // - `0.0` / `0.5`: `.` followed by a digit is a valid float literal.
        // - `0.`: trailing `.` not followed by `.`, digit, ident start, or `(` is a syntax error!
        let mut is_float = false;
        if radix == 10
            && self.peek() == Some(b'.')
            && !matches!(
                self.peek_at(1),
                Some(b'.' | b'(' | b'a'..=b'z' | b'A'..=b'Z' | b'_')
            )
        {
            if self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
                is_float = true;
                self.pos += 1;
                while let Some(b) = self.peek() {
                    if b.is_ascii_digit() || b == b'_' {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                if matches!(self.peek(), Some(b'e') | Some(b'E')) {
                    self.pos += 1;
                    if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                        self.pos += 1;
                    }
                    while let Some(b) = self.peek() {
                        if b.is_ascii_digit() || b == b'_' {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                }
            } else {
                // Consume the stray `.` and emit strict float literal diagnostic.
                self.pos += 1;
                self.diagnostics.push(
                    Diagnostic::new(
                        E0103_INVALID_LITERAL,
                        format!(
                            "float literal `{}` must have digits on both sides of `.`",
                            &self.src[start..self.pos]
                        ),
                        self.file,
                        self.span(start, self.pos),
                        self.line_index,
                        "lexer",
                    )
                    .with_hint(format!(
                        "Write `{}0` instead of `{}`.",
                        &self.src[start..self.pos],
                        &self.src[start..self.pos]
                    )),
                );
                return None;
            }
        }

        if is_float {
            let float_end = self.pos;
            let suffix = if self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
                let suf_start = self.pos;
                while let Some(c) = self.peek() {
                    if c.is_ascii_alphanumeric() {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                let suf_str = &self.src[suf_start..self.pos];
                match suf_str {
                    "f32" => Some(PrimType::F32),
                    "f64" => Some(PrimType::F64),
                    _ => {
                        self.diagnostics.push(
                            Diagnostic::new(
                                E0103_INVALID_LITERAL,
                                format!("unknown float suffix `{suf_str}`"),
                                self.file,
                                self.span(start, self.pos),
                                self.line_index,
                                "lexer",
                            )
                            .with_hint("Valid float suffixes are `f32` and `f64`."),
                        );
                        return None;
                    }
                }
            } else {
                None
            };

            let span = self.span(start, self.pos);
            let cleaned: String = self.src[start..float_end]
                .chars()
                .filter(|&c| c != '_')
                .collect();
            match cleaned.parse::<f64>() {
                Ok(val) => Some(Token {
                    kind: TokenKind::FloatLit(val, suffix),
                    span,
                }),
                Err(_) => {
                    self.diagnostics.push(Diagnostic::new(
                        E0103_INVALID_LITERAL,
                        format!("invalid float literal `{}`", &self.src[start..self.pos]),
                        self.file,
                        span,
                        self.line_index,
                        "lexer",
                    ));
                    None
                }
            }
        } else {
            let num_end = self.pos;
            let suffix = if self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
                let suf_start = self.pos;
                while let Some(c) = self.peek() {
                    if c.is_ascii_alphanumeric() {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                let suf_str = &self.src[suf_start..self.pos];
                match suf_str {
                    "i32" => Some(PrimType::I32),
                    "i64" => Some(PrimType::I64),
                    "u8" => Some(PrimType::U8),
                    "u16" => Some(PrimType::U16),
                    "u32" => Some(PrimType::U32),
                    "u64" => Some(PrimType::U64),
                    "usize" => Some(PrimType::Usize),
                    _ => {
                        self.diagnostics.push(
              Diagnostic::new(
                E0103_INVALID_LITERAL,
                format!("unknown integer suffix `{suf_str}`"),
                self.file,
                self.span(start, self.pos),
                self.line_index,
                "lexer",
              )
              .with_hint("Valid integer suffixes are `i32`, `i64`, `u8`, `u16`, `u32`, `u64`, and `usize`."),
            );
                        return None;
                    }
                }
            } else {
                None
            };

            let span = self.span(start, self.pos);
            let cleaned: String = self.src[digit_start..num_end]
                .chars()
                .filter(|&c| c != '_')
                .collect();
            if cleaned.is_empty() {
                self.diagnostics.push(Diagnostic::new(
                    E0103_INVALID_LITERAL,
                    format!("invalid integer literal `{}`", &self.src[start..self.pos]),
                    self.file,
                    span,
                    self.line_index,
                    "lexer",
                ));
                return None;
            }

            let parsed = u64::from_str_radix(&cleaned, radix);
            match parsed {
                Ok(val) => {
                    let in_range = match suffix {
                        Some(PrimType::U8) => val <= u8::MAX as u64,
                        Some(PrimType::U16) => val <= u16::MAX as u64,
                        Some(PrimType::U32) => val <= u32::MAX as u64,
                        Some(PrimType::U64 | PrimType::Usize) => true,
                        // Allow `i32::MAX + 1` / `i64::MAX + 1` here so `-2147483648i32` / `-9223372036854775808i64`
                        // can be checked cleanly in typeck; positive out-of-range values are rejected in typeck.
                        Some(PrimType::I32) => val <= (i32::MAX as u64) + 1,
                        Some(PrimType::I64) => val <= (i64::MAX as u64) + 1,
                        _ => true,
                    };
                    if !in_range {
                        self.diagnostics.push(Diagnostic::new(
                            E0103_INVALID_LITERAL,
                            format!(
                                "integer literal `{}` out of range",
                                &self.src[start..self.pos]
                            ),
                            self.file,
                            span,
                            self.line_index,
                            "lexer",
                        ));
                        return None;
                    }
                    Some(Token {
                        kind: TokenKind::IntLit(val, suffix),
                        span,
                    })
                }
                Err(_) => {
                    self.diagnostics.push(Diagnostic::new(
                        E0103_INVALID_LITERAL,
                        format!(
                            "integer literal `{}` out of range",
                            &self.src[start..self.pos]
                        ),
                        self.file,
                        span,
                        self.line_index,
                        "lexer",
                    ));
                    None
                }
            }
        }
    }

    fn lex_unicode_escape(&mut self, start: usize) -> Option<char> {
        if self.peek() != Some(b'{') {
            self.diagnostics.push(Diagnostic::new(
                E0103_INVALID_LITERAL,
                "unicode escape must be written as `\\u{HEX}`",
                self.file,
                self.span(start, self.pos),
                self.line_index,
                "lexer",
            ));
            return None;
        }
        self.pos += 1; // '{'
        let hex_start = self.pos;
        while let Some(b) = self.peek() {
            if b == b'}' {
                break;
            }
            self.pos += 1;
        }
        let hex_end = self.pos;
        if self.peek() != Some(b'}') || hex_start == hex_end || hex_end - hex_start > 6 {
            self.diagnostics.push(Diagnostic::new(
                E0103_INVALID_LITERAL,
                "invalid unicode escape sequence",
                self.file,
                self.span(start, self.pos),
                self.line_index,
                "lexer",
            ));
            return None;
        }
        self.pos += 1; // '}'
        let hex_str = &self.src[hex_start..hex_end];
        match u32::from_str_radix(hex_str, 16)
            .ok()
            .and_then(char::from_u32)
        {
            Some(c) => Some(c),
            None => {
                self.diagnostics.push(Diagnostic::new(
                    E0103_INVALID_LITERAL,
                    format!("invalid unicode scalar value `\\u{{{hex_str}}}`"),
                    self.file,
                    self.span(start, self.pos),
                    self.line_index,
                    "lexer",
                ));
                None
            }
        }
    }

    fn lex_char(&mut self, start: usize) -> Option<Token> {
        self.pos += 1; // opening '\''
        let ch = match self.peek() {
            Some(b'\\') => {
                self.pos += 1;
                match self.advance() {
                    Some(b'n') => '\n',
                    Some(b'r') => '\r',
                    Some(b't') => '\t',
                    Some(b'\\') => '\\',
                    Some(b'\'') => '\'',
                    Some(b'0') => '\0',
                    Some(b'u') => self.lex_unicode_escape(start)?,
                    Some(other) => {
                        self.diagnostics.push(Diagnostic::new(
                            E0103_INVALID_LITERAL,
                            format!("invalid char escape `\\{}`", other as char),
                            self.file,
                            self.span(start, self.pos),
                            self.line_index,
                            "lexer",
                        ));
                        return None;
                    }
                    None => {
                        self.diagnostics.push(Diagnostic::new(
                            E0103_INVALID_LITERAL,
                            "unterminated char literal",
                            self.file,
                            self.span(start, self.pos),
                            self.line_index,
                            "lexer",
                        ));
                        return None;
                    }
                }
            }
            Some(b'\'') | None => {
                self.diagnostics.push(Diagnostic::new(
                    E0103_INVALID_LITERAL,
                    "empty or unterminated char literal",
                    self.file,
                    self.span(start, self.pos),
                    self.line_index,
                    "lexer",
                ));
                return None;
            }
            Some(_) => {
                let c = self.src[self.pos..].chars().next()?;
                self.pos += c.len_utf8();
                c
            }
        };

        if self.peek() != Some(b'\'') {
            self.diagnostics.push(Diagnostic::new(
                E0103_INVALID_LITERAL,
                "unterminated char literal",
                self.file,
                self.span(start, self.pos),
                self.line_index,
                "lexer",
            ));
            return None;
        }
        self.pos += 1;
        Some(Token {
            kind: TokenKind::CharLit(ch),
            span: self.span(start, self.pos),
        })
    }

    /// Lexes ASCII byte literals `b'...'` (fixed prefix `b'`), supporting ASCII chars (`0x00..=0x7F`)
    /// and escapes `b'\n'`, `b'\r'`, `b'\t'`, `b'\\'`, `b'\''`, `b'\0'`, and `b'\xNN'`.
    fn lex_byte(&mut self, start: usize) -> Option<Token> {
        self.pos += 2; // opening `b'`
        let byte: u8 = match self.peek() {
            Some(b'\\') => {
                self.pos += 1;
                match self.advance() {
                    Some(b'n') => b'\n',
                    Some(b'r') => b'\r',
                    Some(b't') => b'\t',
                    Some(b'\\') => b'\\',
                    Some(b'\'') => b'\'',
                    Some(b'0') => b'\0',
                    Some(b'x') => {
                        let h1 = self.advance();
                        let h2 = self.advance();
                        let hex_val = |b: Option<u8>| -> Option<u8> {
                            match b? {
                                c @ b'0'..=b'9' => Some(c - b'0'),
                                c @ b'a'..=b'f' => Some(c - b'a' + 10),
                                c @ b'A'..=b'F' => Some(c - b'A' + 10),
                                _ => None,
                            }
                        };
                        match (hex_val(h1), hex_val(h2)) {
                            (Some(hi), Some(lo)) => (hi << 4) | lo,
                            _ => {
                                self.diagnostics.push(
                  Diagnostic::new(
                    E0103_INVALID_LITERAL,
                    "invalid hex byte escape in `b'...'` (expected exactly 2 hex digits after `\\x`)",
                    self.file,
                    self.span(start, self.pos),
                    self.line_index,
                    "lexer",
                  )
                  .with_hint("Use two hex digits, e.g. `b'\\x7F'` or `b'\\x0A'`."),
                );
                                while let Some(c) = self.peek() {
                                    if c == b'\'' {
                                        self.pos += 1;
                                        break;
                                    }
                                    if c == b'\n' || c == b'\r' {
                                        break;
                                    }
                                    self.pos += 1;
                                }
                                return None;
                            }
                        }
                    }
                    Some(other) => {
                        self.diagnostics.push(Diagnostic::new(
                            E0103_INVALID_LITERAL,
                            format!("invalid byte escape `\\{}`", other as char),
                            self.file,
                            self.span(start, self.pos),
                            self.line_index,
                            "lexer",
                        ));
                        while let Some(c) = self.peek() {
                            if c == b'\'' {
                                self.pos += 1;
                                break;
                            }
                            if c == b'\n' || c == b'\r' {
                                break;
                            }
                            self.pos += 1;
                        }
                        return None;
                    }
                    None => {
                        self.diagnostics.push(Diagnostic::new(
                            E0103_INVALID_LITERAL,
                            "unterminated byte literal",
                            self.file,
                            self.span(start, self.pos),
                            self.line_index,
                            "lexer",
                        ));
                        return None;
                    }
                }
            }
            Some(b'\'') | None => {
                if self.peek() == Some(b'\'') {
                    self.pos += 1;
                }
                self.diagnostics.push(Diagnostic::new(
                    E0103_INVALID_LITERAL,
                    "empty or unterminated byte literal",
                    self.file,
                    self.span(start, self.pos),
                    self.line_index,
                    "lexer",
                ));
                return None;
            }
            Some(_) => {
                let c = self.src[self.pos..].chars().next()?;
                self.pos += c.len_utf8();
                if !c.is_ascii() {
                    if self.peek() == Some(b'\'') {
                        self.pos += 1;
                    }
                    self.diagnostics.push(
            Diagnostic::new(
              E0103_INVALID_LITERAL,
              format!("non-ASCII character `{c}` is not allowed in byte literal `b'...'`"),
              self.file,
              self.span(start, self.pos),
              self.line_index,
              "lexer",
            )
            .with_hint("Byte literals `b'...'` only accept ASCII characters (`0x00`..=`0x7F`) or `\\xNN` hex escapes."),
          );
                    return None;
                }
                c as u8
            }
        };

        if self.peek() != Some(b'\'') {
            self.diagnostics.push(Diagnostic::new(
                E0103_INVALID_LITERAL,
                "unterminated byte literal (expected closing `'`)",
                self.file,
                self.span(start, self.pos),
                self.line_index,
                "lexer",
            ));
            return None;
        }
        self.pos += 1;
        Some(Token {
            kind: TokenKind::ByteLit(byte),
            span: self.span(start, self.pos),
        })
    }

    fn lex_raw_single_string(&mut self, start: usize) -> Option<Token> {
        self.pos += 2; // opening `r"`
        let content_start = self.pos;
        while let Some(b) = self.peek() {
            if b == b'"' {
                let lit = self.src[content_start..self.pos].to_string();
                self.pos += 1;
                return Some(Token {
                    kind: TokenKind::StringLit(lit),
                    span: self.span(start, self.pos),
                });
            }
            if b == b'\n' || b == b'\r' {
                self.diagnostics.push(
          Diagnostic::new(
            E0102_UNTERMINATED_STRING,
            "unterminated raw string literal (newlines are not allowed in single-line `r\"...\"`)",
            self.file,
            self.span(start, self.pos),
            self.line_index,
            "lexer",
          )
          .with_hint("Close the string on the same line or use `r\"\"\"...\"\"\"` for a multi-line raw string."),
        );
                return None;
            }
            self.pos += 1;
        }
        self.diagnostics.push(Diagnostic::new(
            E0102_UNTERMINATED_STRING,
            "unterminated raw string literal",
            self.file,
            self.span(start, self.pos),
            self.line_index,
            "lexer",
        ));
        None
    }

    /// Scans a balanced `{ ... }` interpolation expression starting at `brace_start` (where `bytes[brace_start] == b'{'`)
    /// within `bytes[..limit]`. Handles nested strings, raw strings, multi-line strings, char literals, comments, and braces.
    /// Returns `Ok((expr_start, expr_end, next_pos_after_rbrace))` or `Err(end_pos)` if unterminated.
    fn scan_interp_brace(
        bytes: &[u8],
        brace_start: usize,
        limit: usize,
    ) -> Result<(usize, usize, usize), usize> {
        let expr_start = brace_start + 1;
        let mut p = expr_start;
        let mut depth = 1usize;
        while p < limit {
            let c = bytes[p];
            // Skip line comments `// ...` inside multi-line interpolation expressions.
            if c == b'/' && p + 1 < limit && bytes[p + 1] == b'/' {
                p += 2;
                while p < limit && bytes[p] != b'\n' {
                    p += 1;
                }
                continue;
            }
            // Skip nested raw multi-line string `r"""..."""`
            if c == b'r' && p + 3 < limit && &bytes[p + 1..p + 4] == b"\"\"\"" {
                p += 4;
                while p + 2 < limit {
                    if &bytes[p..p + 3] == b"\"\"\"" {
                        p += 3;
                        break;
                    }
                    p += 1;
                }
                continue;
            }
            // Skip nested raw single-line string `r"..."`
            if c == b'r' && p + 1 < limit && bytes[p + 1] == b'"' {
                p += 2;
                while p < limit && bytes[p] != b'"' && bytes[p] != b'\n' {
                    p += 1;
                }
                if p < limit && bytes[p] == b'"' {
                    p += 1;
                }
                continue;
            }
            // Skip nested multi-line string `"""..."""`
            if c == b'"' && p + 2 < limit && &bytes[p..p + 3] == b"\"\"\"" {
                p += 3;
                while p < limit {
                    if bytes[p] == b'\\' {
                        p = (p + 2).min(limit);
                        continue;
                    }
                    if p + 2 < limit && &bytes[p..p + 3] == b"\"\"\"" {
                        p += 3;
                        break;
                    }
                    p += 1;
                }
                continue;
            }
            // Skip nested single-line string `"..."`
            if c == b'"' {
                p += 1;
                while p < limit {
                    if bytes[p] == b'\\' {
                        p = (p + 2).min(limit);
                    } else if bytes[p] == b'"' {
                        p += 1;
                        break;
                    } else if bytes[p] == b'\n' || bytes[p] == b'\r' {
                        break;
                    } else {
                        p += 1;
                    }
                }
                continue;
            }
            // Skip char literal `'...'`
            if c == b'\'' {
                p += 1;
                while p < limit {
                    if bytes[p] == b'\\' {
                        p = (p + 2).min(limit);
                    } else if bytes[p] == b'\'' {
                        p += 1;
                        break;
                    } else if bytes[p] == b'\n' || bytes[p] == b'\r' {
                        break;
                    } else {
                        p += 1;
                    }
                }
                continue;
            }
            if c == b'{' {
                depth += 1;
                p += 1;
            } else if c == b'}' {
                depth -= 1;
                if depth == 0 {
                    return Ok((expr_start, p, p + 1));
                }
                p += 1;
            } else {
                p += 1;
            }
        }
        Err(p)
    }

    /// Unescapes a literal slice from `self.src[base_offset..base_offset + text.len()]` into `out`,
    /// handling `\\`, `\"`, `\'`, `\n`, `\r`, `\t`, `\0`, `\{`, `\}`, `{{`, and `}}`.
    fn unescape_literal_into(&mut self, text: &str, base_offset: usize, out: &mut String) {
        let bytes = text.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'\\' {
                if i + 1 >= bytes.len() {
                    self.diagnostics.push(Diagnostic::new(
                        E0103_INVALID_LITERAL,
                        "trailing unescaped backslash `\\` in string literal",
                        self.file,
                        self.span(base_offset + i, base_offset + i + 1),
                        self.line_index,
                        "lexer",
                    ));
                    break;
                }
                match bytes[i + 1] {
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'0' => out.push('\0'),
                    b'\\' => out.push('\\'),
                    b'"' => out.push('"'),
                    b'\'' => out.push('\''),
                    b'{' => out.push('{'),
                    b'}' => out.push('}'),
                    other => {
                        self.diagnostics.push(Diagnostic::new(
                            E0103_INVALID_LITERAL,
                            format!("invalid escape sequence `\\{}`", other as char),
                            self.file,
                            self.span(base_offset + i, base_offset + i + 2),
                            self.line_index,
                            "lexer",
                        ));
                    }
                }
                i += 2;
            } else if b == b'{' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                out.push('{');
                i += 2;
            } else if b == b'}' && i + 1 < bytes.len() && bytes[i + 1] == b'}' {
                out.push('}');
                i += 2;
            } else if b == b'}' {
                self.diagnostics.push(
                    Diagnostic::new(
                        E0103_INVALID_LITERAL,
                        "unescaped `}` in string literal",
                        self.file,
                        self.span(base_offset + i, base_offset + i + 1),
                        self.line_index,
                        "lexer",
                    )
                    .with_hint("Escape literal closing braces as `\\}` or `}}`."),
                );
                i += 1;
            } else {
                let ch = text[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }

    /// Checks if `bytes[p..limit]` starts with `[ \t]*(\r\n|\n)` and returns the index right after the newline.
    fn match_line_continuation_after_backslash(
        bytes: &[u8],
        p: usize,
        limit: usize,
    ) -> Option<usize> {
        let mut q = p;
        while q < limit && (bytes[q] == b' ' || bytes[q] == b'\t') {
            q += 1;
        }
        if q < limit && bytes[q] == b'\r' && q + 1 < limit && bytes[q + 1] == b'\n' {
            Some(q + 2)
        } else if q < limit && bytes[q] == b'\n' {
            Some(q + 1)
        } else {
            None
        }
    }

    /// Lexes Swift / C# 11-compliant multi-line strings (`""" ... """` and raw `r""" ... """`)
    /// with opening-newline stripping, closing-delimiter-anchored dedenting, line-continuation `\`,
    /// and post-dedent escape/interpolation handling.
    fn lex_multiline_string(&mut self, start: usize, is_raw: bool) -> Option<Token> {
        self.pos += if is_raw { 4 } else { 3 };
        let body_start = self.pos;

        // Phase A: Locate the closing `"""` delimiter.
        let mut p = body_start;
        let body_end = loop {
            if p >= self.bytes.len() {
                self.pos = self.bytes.len();
                self.diagnostics.push(Diagnostic::new(
                    E0102_UNTERMINATED_STRING,
                    if is_raw {
                        "unterminated raw multi-line string literal (`r\"\"\"`)"
                    } else {
                        "unterminated multi-line string literal (`\"\"\"`)"
                    },
                    self.file,
                    self.span(start, self.pos),
                    self.line_index,
                    "lexer",
                ));
                return None;
            }
            if is_raw {
                if self.bytes[p..].starts_with(b"\"\"\"") {
                    break p;
                }
                p += 1;
            } else {
                let b = self.bytes[p];
                if b == b'\\' {
                    p = (p + 2).min(self.bytes.len());
                    continue;
                }
                if b == b'{' {
                    if p + 1 < self.bytes.len() && self.bytes[p + 1] == b'{' {
                        p += 2;
                        continue;
                    }
                    match Self::scan_interp_brace(self.bytes, p, self.bytes.len()) {
                        Ok((_, _, next_p)) => {
                            p = next_p;
                            continue;
                        }
                        Err(end_p) => {
                            self.pos = end_p;
                            self.diagnostics.push(
                Diagnostic::new(
                  E0102_UNTERMINATED_STRING,
                  "unterminated interpolation `{` in multi-line string literal",
                  self.file,
                  self.span(p, end_p),
                  self.line_index,
                  "lexer",
                )
                .with_hint("Close the interpolation with `}` or escape a literal brace with `\\{` or `{{`."),
              );
                            return None;
                        }
                    }
                }
                if self.bytes[p..].starts_with(b"\"\"\"") {
                    break p;
                }
                p += 1;
            }
        };

        self.pos = body_end + 3;
        let token_span = self.span(start, self.pos);

        // Phase B: Strip opening newline (with optional horizontal whitespace on opening line)
        // and determine base indent from the closing `"""` line.
        let raw_body = &self.src[body_start..body_end];
        let raw_bytes = raw_body.as_bytes();

        // Check if the opening line has only horizontal whitespace followed by `\n` or `\r\n`.
        let mut open_ws = 0usize;
        while open_ws < raw_bytes.len()
            && (raw_bytes[open_ws] == b' ' || raw_bytes[open_ws] == b'\t')
        {
            open_ws += 1;
        }
        let (after_open_rel, had_opening_nl) =
            if open_ws < raw_bytes.len() && raw_bytes[open_ws] == b'\n' {
                (open_ws + 1, true)
            } else if open_ws + 1 < raw_bytes.len()
                && raw_bytes[open_ws] == b'\r'
                && raw_bytes[open_ws + 1] == b'\n'
            {
                (open_ws + 2, true)
            } else {
                (0, false)
            };

        let after_open = &raw_body[after_open_rel..];
        let after_open_abs = body_start + after_open_rel;

        // Locate the closing delimiter line (everything after the last `\n` in `after_open`).
        let (content_rel_end, base_indent, has_content) = if let Some(last_nl) =
            after_open.rfind('\n')
        {
            let closing_prefix = &after_open[last_nl + 1..];
            if !closing_prefix.bytes().all(|b| b == b' ' || b == b'\t') {
                let err_start = after_open_abs + last_nl + 1;
                self.diagnostics.push(
          Diagnostic::new(
            E0103_INVALID_LITERAL,
            "終了デリミタ `\"\"\"` の前には空白のみ配置できます (only whitespace may precede the closing `\"\"\"` delimiter)",
            self.file,
            self.span(err_start, body_end + 3),
            self.line_index,
            "lexer",
          )
          .with_hint("Place the closing `\"\"\"` on its own line with only leading spaces or tabs."),
        );
                return Some(Token {
                    kind: TokenKind::StringLit(String::new()),
                    span: token_span,
                });
            }
            // Strip the `\n` (or `\r\n`) immediately preceding the closing `"""` line.
            let c_end = if last_nl > 0 && after_open.as_bytes()[last_nl - 1] == b'\r' {
                last_nl - 1
            } else {
                last_nl
            };
            (c_end, closing_prefix, true)
        } else if had_opening_nl {
            // Example: `"""\n    """` -> empty multi-line string; `after_open` IS the closing line prefix.
            if !after_open.bytes().all(|b| b == b' ' || b == b'\t') {
                self.diagnostics.push(
          Diagnostic::new(
            E0103_INVALID_LITERAL,
            "終了デリミタ `\"\"\"` の前には空白のみ配置できます (only whitespace may precede the closing `\"\"\"` delimiter)",
            self.file,
            self.span(after_open_abs, body_end + 3),
            self.line_index,
            "lexer",
          )
          .with_hint("Place the closing `\"\"\"` on its own line with only leading spaces or tabs."),
        );
                return Some(Token {
                    kind: TokenKind::StringLit(String::new()),
                    span: token_span,
                });
            }
            (0, after_open, false)
        } else {
            // No newline anywhere inside `"""..."""` -> closing `"""` shares line with opening `"""` / text.
            self.diagnostics.push(
        Diagnostic::new(
          E0103_INVALID_LITERAL,
          "終了デリミタ `\"\"\"` の前には空白のみ配置できます (multi-line string closing `\"\"\"` must appear on its own line)",
          self.file,
          token_span,
          self.line_index,
          "lexer",
        )
        .with_hint("Put a newline after opening `\"\"\"` and place closing `\"\"\"` on its own line."),
      );
            return Some(Token {
                kind: TokenKind::StringLit(String::new()),
                span: token_span,
            });
        };

        if !has_content {
            return Some(Token {
                kind: TokenKind::StringLit(String::new()),
                span: token_span,
            });
        }

        let content_start = after_open_abs;
        let content_end = after_open_abs + content_rel_end;
        let base_indent_owned = base_indent.to_string();

        // Phase C (Raw mode): Dedent each physical line without escapes or interpolation.
        if is_raw {
            let content = &self.src[content_start..content_end];
            let mut result = String::with_capacity(content.len());
            let mut line_off = 0usize;
            let mut first_line = true;
            let cbytes = content.as_bytes();
            while line_off <= cbytes.len() {
                let mut line_end = line_off;
                while line_end < cbytes.len() && cbytes[line_end] != b'\n' {
                    line_end += 1;
                }
                let stripped_end = if line_end > line_off && cbytes[line_end - 1] == b'\r' {
                    line_end - 1
                } else {
                    line_end
                };
                let line = &content[line_off..stripped_end];
                if !first_line {
                    result.push('\n');
                }
                first_line = false;

                if line.bytes().all(|b| b == b' ' || b == b'\t') {
                    if let Some(extra_ws) = line.strip_prefix(&base_indent_owned) {
                        result.push_str(extra_ws);
                    }
                } else if let Some(rest) = line.strip_prefix(&base_indent_owned) {
                    result.push_str(rest);
                } else {
                    self.diagnostics.push(
            Diagnostic::new(
              E0103_INVALID_LITERAL,
              "複数行文字列のインデントが終了デリミタ `\"\"\"` より浅くなっています (line indentation does not match closing `\"\"\"` prefix)",
              self.file,
              self.span(content_start + line_off, content_start + stripped_end),
              self.line_index,
              "lexer",
            )
            .with_hint("Indent every non-empty line at least as deeply as the closing `\"\"\"` using matching spaces/tabs."),
          );
                    result.push_str(line);
                }

                if line_end >= cbytes.len() {
                    break;
                }
                line_off = line_end + 1;
            }
            return Some(Token {
                kind: TokenKind::StringLit(result),
                span: token_span,
            });
        }

        // Phase C (Normal mode):
        // Stage 1: Split `content_start..content_end` into physical lines of raw literal segments & `{expr}` segments.
        enum RawSeg {
            Lit { start: usize, end: usize },
            Expr { src: String, span: Span },
        }
        struct PhysLine {
            start: usize,
            end: usize,
            segs: Vec<RawSeg>,
            line_continuation: bool,
        }

        let mut lines: Vec<PhysLine> = Vec::new();
        let mut cur_segs: Vec<RawSeg> = Vec::new();
        let mut cur_line_start = content_start;
        let mut lit_start = content_start;
        let mut q = content_start;

        while q < content_end {
            let b = self.bytes[q];
            if b == b'\\' {
                if let Some(after_nl) =
                    Self::match_line_continuation_after_backslash(self.bytes, q + 1, content_end)
                {
                    if q > lit_start {
                        cur_segs.push(RawSeg::Lit {
                            start: lit_start,
                            end: q,
                        });
                    }
                    lines.push(PhysLine {
                        start: cur_line_start,
                        end: q + 1,
                        segs: std::mem::take(&mut cur_segs),
                        line_continuation: true,
                    });
                    q = after_nl;
                    cur_line_start = q;
                    lit_start = q;
                    continue;
                }
                q = (q + 2).min(content_end);
                continue;
            }
            if b == b'\r' && q + 1 < content_end && self.bytes[q + 1] == b'\n' {
                if q > lit_start {
                    cur_segs.push(RawSeg::Lit {
                        start: lit_start,
                        end: q,
                    });
                }
                lines.push(PhysLine {
                    start: cur_line_start,
                    end: q,
                    segs: std::mem::take(&mut cur_segs),
                    line_continuation: false,
                });
                q += 2;
                cur_line_start = q;
                lit_start = q;
                continue;
            }
            if b == b'\n' {
                if q > lit_start {
                    cur_segs.push(RawSeg::Lit {
                        start: lit_start,
                        end: q,
                    });
                }
                lines.push(PhysLine {
                    start: cur_line_start,
                    end: q,
                    segs: std::mem::take(&mut cur_segs),
                    line_continuation: false,
                });
                q += 1;
                cur_line_start = q;
                lit_start = q;
                continue;
            }
            if b == b'{' {
                if q + 1 < content_end && self.bytes[q + 1] == b'{' {
                    q += 2;
                    continue;
                }
                if q > lit_start {
                    cur_segs.push(RawSeg::Lit {
                        start: lit_start,
                        end: q,
                    });
                }
                match Self::scan_interp_brace(self.bytes, q, content_end) {
                    Ok((es, ee, next_q)) => {
                        let expr_src = self.src[es..ee].to_string();
                        let expr_span = self.span(es, ee);
                        if expr_src.trim().is_empty() {
                            self.diagnostics.push(
                Diagnostic::new(
                  E0103_INVALID_LITERAL,
                  "empty string interpolation `{}` is not allowed",
                  self.file,
                  self.span(q, next_q),
                  self.line_index,
                  "lexer",
                )
                .with_hint("Provide an expression inside `{...}` or escape literal braces with `\\{`/`\\}` or `{{`/`}}`."),
              );
                        } else {
                            cur_segs.push(RawSeg::Expr {
                                src: expr_src,
                                span: expr_span,
                            });
                        }
                        q = next_q;
                        lit_start = q;
                        continue;
                    }
                    Err(end_q) => {
                        self.diagnostics.push(Diagnostic::new(
                            E0102_UNTERMINATED_STRING,
                            "unterminated interpolation `{` in multi-line string literal",
                            self.file,
                            self.span(q, end_q),
                            self.line_index,
                            "lexer",
                        ));
                        return None;
                    }
                }
            }
            if b == b'}' && q + 1 < content_end && self.bytes[q + 1] == b'}' {
                q += 2;
                continue;
            }
            q += 1;
        }

        if content_end > lit_start {
            cur_segs.push(RawSeg::Lit {
                start: lit_start,
                end: content_end,
            });
        }
        lines.push(PhysLine {
            start: cur_line_start,
            end: content_end,
            segs: cur_segs,
            line_continuation: false,
        });

        // Stage 2: Dedent each physical line's leading literal fragment against `base_indent_owned`.
        // Stage 3: Unescape literal segments AFTER dedenting and assemble `RawStringPart`s.
        let mut parts: Vec<RawStringPart> = Vec::new();
        let mut current_lit = String::new();
        let mut has_interp = false;
        let total_lines = lines.len();

        for (line_idx, mut line) in lines.into_iter().enumerate() {
            let is_ws_only = !line.line_continuation
                && line.segs.iter().all(|seg| match seg {
                    RawSeg::Lit { start, end } => self.src[*start..*end]
                        .bytes()
                        .all(|b| b == b' ' || b == b'\t'),
                    RawSeg::Expr { .. } => false,
                });

            if is_ws_only {
                if let Some(RawSeg::Lit { start, end }) = line.segs.first() {
                    let ws = &self.src[*start..*end];
                    if let Some(extra) = ws.strip_prefix(&base_indent_owned) {
                        current_lit.push_str(extra);
                    }
                }
            } else {
                if !base_indent_owned.is_empty() {
                    let dedent_ok = match line.segs.first_mut() {
                        Some(RawSeg::Lit { start, end }) => {
                            let lead = &self.src[*start..*end];
                            if lead.starts_with(&base_indent_owned) {
                                *start += base_indent_owned.len();
                                true
                            } else {
                                false
                            }
                        }
                        _ => false,
                    };
                    if !dedent_ok {
                        self.diagnostics.push(
              Diagnostic::new(
                E0103_INVALID_LITERAL,
                "複数行文字列のインデントが終了デリミタ `\"\"\"` より浅くなっています (line indentation does not match closing `\"\"\"` prefix)",
                self.file,
                self.span(line.start, line.end),
                self.line_index,
                "lexer",
              )
              .with_hint("Indent every non-empty line at least as deeply as the closing `\"\"\"` using matching spaces/tabs."),
            );
                    }
                }

                for seg in line.segs {
                    match seg {
                        RawSeg::Lit { start, end } => {
                            if start < end {
                                let slice = self.src[start..end].to_string();
                                self.unescape_literal_into(&slice, start, &mut current_lit);
                            }
                        }
                        RawSeg::Expr { src, span } => {
                            has_interp = true;
                            if !current_lit.is_empty() {
                                parts
                                    .push(RawStringPart::Literal(std::mem::take(&mut current_lit)));
                            }
                            parts.push(RawStringPart::ExprSource { src, span });
                        }
                    }
                }
            }

            if line_idx + 1 < total_lines && !line.line_continuation {
                current_lit.push('\n');
            }
        }

        if !has_interp {
            Some(Token {
                kind: TokenKind::StringLit(current_lit),
                span: token_span,
            })
        } else {
            if !current_lit.is_empty() {
                parts.push(RawStringPart::Literal(current_lit));
            }
            Some(Token {
                kind: TokenKind::InterpString(parts),
                span: token_span,
            })
        }
    }

    fn lex_string(&mut self, start: usize) -> Option<Token> {
        self.pos += 1; // opening '"'
        let mut parts: Vec<RawStringPart> = Vec::new();
        let mut current_lit = String::new();
        let mut has_interp = false;

        while let Some(b) = self.peek() {
            if b == b'"' {
                self.pos += 1;
                let span = self.span(start, self.pos);
                if !has_interp {
                    return Some(Token {
                        kind: TokenKind::StringLit(current_lit),
                        span,
                    });
                }
                if !current_lit.is_empty() {
                    parts.push(RawStringPart::Literal(current_lit));
                }
                return Some(Token {
                    kind: TokenKind::InterpString(parts),
                    span,
                });
            }
            if b == b'\n' || b == b'\r' {
                self.diagnostics.push(
          Diagnostic::new(
            E0102_UNTERMINATED_STRING,
            "unterminated single-line string literal (newlines are not allowed in `\"...\"`)",
            self.file,
            self.span(start, self.pos),
            self.line_index,
            "lexer",
          )
          .with_hint("Close the string on the same line or use `\"\"\"...\"\"\"` for a multi-line string."),
        );
                return None;
            }
            if b == b'\\' {
                self.pos += 1;
                match self.advance() {
                    Some(b'n') => current_lit.push('\n'),
                    Some(b'r') => current_lit.push('\r'),
                    Some(b't') => current_lit.push('\t'),
                    Some(b'0') => current_lit.push('\0'),
                    Some(b'\\') => current_lit.push('\\'),
                    Some(b'"') => current_lit.push('"'),
                    Some(b'\'') => current_lit.push('\''),
                    Some(b'{') => current_lit.push('{'),
                    Some(b'}') => current_lit.push('}'),
                    Some(b'u') => {
                        if let Some(c) = self.lex_unicode_escape(self.pos.saturating_sub(2)) {
                            current_lit.push(c);
                        }
                    }
                    Some(other) => {
                        self.diagnostics.push(Diagnostic::new(
                            E0103_INVALID_LITERAL,
                            format!("invalid escape sequence `\\{}`", other as char),
                            self.file,
                            self.span(self.pos.saturating_sub(2), self.pos),
                            self.line_index,
                            "lexer",
                        ));
                    }
                    None => break,
                }
            } else if b == b'{' {
                if self.peek_at(1) == Some(b'{') {
                    current_lit.push('{');
                    self.pos += 2;
                    continue;
                }
                has_interp = true;
                if !current_lit.is_empty() {
                    parts.push(RawStringPart::Literal(std::mem::take(&mut current_lit)));
                }
                let brace_start = self.pos;
                match Self::scan_interp_brace(self.bytes, brace_start, self.bytes.len()) {
                    Ok((expr_start, expr_end, next_pos)) => {
                        let expr_src = self.src[expr_start..expr_end].to_string();
                        let expr_span = self.span(expr_start, expr_end);
                        self.pos = next_pos;
                        if expr_src.trim().is_empty() {
                            self.diagnostics.push(
                Diagnostic::new(
                  E0103_INVALID_LITERAL,
                  "empty string interpolation `{}` is not allowed",
                  self.file,
                  self.span(brace_start, self.pos),
                  self.line_index,
                  "lexer",
                )
                .with_hint("Provide an expression inside `{...}` or escape literal braces with `\\{`/`\\}` or `{{`/`}}`."),
              );
                        } else {
                            parts.push(RawStringPart::ExprSource {
                                src: expr_src,
                                span: expr_span,
                            });
                        }
                    }
                    Err(end_pos) => {
                        self.pos = end_pos;
                        self.diagnostics.push(
              Diagnostic::new(
                E0102_UNTERMINATED_STRING,
                "unterminated interpolation `{` in string literal",
                self.file,
                self.span(brace_start, self.pos),
                self.line_index,
                "lexer",
              )
              .with_hint("Close the interpolation with `}` or escape a literal brace with `\\{` or `{{`."),
            );
                        return None;
                    }
                }
            } else if b == b'}' {
                if self.peek_at(1) == Some(b'}') {
                    current_lit.push('}');
                    self.pos += 2;
                    continue;
                }
                let bspan = self.span(self.pos, self.pos + 1);
                self.pos += 1;
                self.diagnostics.push(
                    Diagnostic::new(
                        E0103_INVALID_LITERAL,
                        "unescaped `}` in string literal",
                        self.file,
                        bspan,
                        self.line_index,
                        "lexer",
                    )
                    .with_hint("Escape literal closing braces as `\\}` or `}}`."),
                );
            } else {
                let ch = self.src[self.pos..].chars().next()?;
                current_lit.push(ch);
                self.pos += ch.len_utf8();
            }
        }

        self.diagnostics.push(Diagnostic::new(
            E0102_UNTERMINATED_STRING,
            "unterminated string literal",
            self.file,
            self.span(start, self.pos),
            self.line_index,
            "lexer",
        ));
        None
    }
}

fn forbidden_keyword_hint(word: &str) -> Option<&'static str> {
    match word {
        "while" | "loop" => Some(
            "Imperative loops are forbidden. Use `collect`, `each`, `eachb`, `fold`, `foldb`, `scan`, `scanb`, or `converge(init, max_steps, |s| ...)`.",
        ),
        "break" | "continue" => Some(
            "`break` and `continue` are forbidden. Use `guard cond;` to skip elements or `eachb`/`foldb`/`scanb` with `Stop(...)` for early exit.",
        ),
        "goto" => {
            Some("`goto` is forbidden. Use structured expressions (`if`, `match`, or `converge`).")
        }
        "null" | "nil" => Some("Null values are forbidden. Use `None` and `Some(v)` instead."),
        "do" => Some(
            "`do`-notation is forbidden. Use algebraic effects (`with(...)`) and explicit statements.",
        ),
        "mut" | "var" => Some(
            "Mutable binding keywords (`mut`, `var`) are forbidden. Use `const NAME: Type = expr;` at module scope or strictly immutable `let x = expr;` inside functions.",
        ),
        _ => None,
    }
}
