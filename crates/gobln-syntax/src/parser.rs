use crate::ast::{
    BinaryOp, Block, BuiltinTraitDecl, ConstDecl, ConvKind, EffectAliasDecl, EffectDecl, EffectRef,
    EnumDecl, Expr, ExprKind, ExternBlock, FieldDecl, FnDecl, FnSig, GenericParam, HandleArm,
    ImplDecl, InterpPart, Item, Lambda, MatchArm, ModDecl, Param, Pattern, PatternKind, PrimType,
    Program, Stmt, TestDecl, TraitBound, TypeDecl, TypeExpr, TypeExprKind, UnaryOp, UseDecl,
    UseItem, UseKind, VariantDecl, VariantField,
};
use crate::diagnostic::{
    Diagnostic, E0101_UNEXPECTED_TOKEN, E0103_INVALID_LITERAL, E0107_CHAINED_COMPARISON,
    E0109_FORBIDDEN_CONSTRUCT, E0110_EMPTY_EFFECT_CLAUSE, E0111_NON_CANONICAL_UNIT_PARAM,
    E0112_MISPLACED_DOC_COMMENT, E0113_MISPLACED_USE, E0114_NON_CANONICAL_UNIT_RETURN,
    E0115_REFUTABLE_PARAM_PATTERN,
};
use crate::lexer::Lexer;
use crate::span::{LineIndex, Span};
use crate::token::{RawStringPart, Token, TokenKind};

/// Parses user source code. `builtin fn` stubs are rejected (`E0109_FORBIDDEN_CONSTRUCT`).
pub fn parse_source(file: &str, source: &str) -> Result<Program, Vec<Diagnostic>> {
    parse_with_mode(file, source, false)
}

/// Parses a standard library module under `stdlib/`, where bodyless `builtin fn` stubs are permitted.
pub fn parse_stdlib_source(file: &str, source: &str) -> Result<Program, Vec<Diagnostic>> {
    parse_with_mode(file, source, true)
}

fn parse_with_mode(
    file: &str,
    source: &str,
    allow_builtin: bool,
) -> Result<Program, Vec<Diagnostic>> {
    let line_index = LineIndex::new(source);
    let (tokens, mut diagnostics) = Lexer::new(file, source, &line_index).tokenize();
    let mut parser = Parser {
        file,
        tokens,
        pos: 0,
        line_index: &line_index,
        ast_path: vec!["module".to_string()],
        diagnostics: Vec::new(),
        synth_param_counter: 0,
        allow_builtin,
    };
    let program = parser.parse_program();
    diagnostics.extend(parser.diagnostics);
    if diagnostics.is_empty() {
        Ok(program)
    } else {
        Err(diagnostics)
    }
}

struct Parser<'a> {
    file: &'a str,
    tokens: Vec<Token>,
    pos: usize,
    line_index: &'a LineIndex,
    ast_path: Vec<String>,
    diagnostics: Vec<Diagnostic>,
    synth_param_counter: u32,
    /// `builtin fn` stubs are only accepted when parsing `stdlib/` modules.
    allow_builtin: bool,
}

impl<'a> Parser<'a> {
    fn current(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("EOF token always present"))
    }

    fn peek_kind(&self, offset: usize) -> &TokenKind {
        self.tokens
            .get(self.pos + offset)
            .map(|t| &t.kind)
            .unwrap_or(&TokenKind::Eof)
    }

    fn advance(&mut self) -> Token {
        let tok = self.current().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn at(&self, kind: &TokenKind) -> bool {
        &self.current().kind == kind
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.at(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    /// `builtin` is a contextual keyword: it is only special when directly followed by `fn` at item level.
    fn at_builtin_fn(&self) -> bool {
        matches!(&self.current().kind, TokenKind::LowerIdent(s) if s == "builtin")
            && *self.peek_kind(1) == TokenKind::Fn
    }

    fn at_builtin_trait(&self) -> bool {
        matches!(&self.current().kind, TokenKind::LowerIdent(s) if s == "builtin")
            && *self.peek_kind(1) == TokenKind::Trait
    }

    fn current_path(&self) -> String {
        self.ast_path.join("/")
    }

    fn error(&mut self, code: &str, message: impl Into<String>, span: Span) -> Diagnostic {
        Diagnostic::new(
            code,
            message,
            self.file,
            span,
            self.line_index,
            self.current_path(),
        )
    }

    fn expect(&mut self, expected: &TokenKind) -> Result<Token, ()> {
        if self.at(expected) {
            Ok(self.advance())
        } else {
            let cur = self.current().clone();
            let diag = self
                .error(
                    E0101_UNEXPECTED_TOKEN,
                    format!(
                        "expected {}, found {}",
                        expected.description(),
                        cur.kind.description()
                    ),
                    cur.span,
                )
                .with_expected(expected.description())
                .with_actual(cur.kind.description());
            self.diagnostics.push(diag);
            Err(())
        }
    }

    fn expect_lower_ident(&mut self) -> Result<(String, Span), ()> {
        let cur = self.current().clone();
        match cur.kind {
            TokenKind::LowerIdent(name) => {
                self.advance();
                Ok((name, cur.span))
            }
            _ => {
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        format!(
                            "expected snake_case identifier, found {}",
                            cur.kind.description()
                        ),
                        cur.span,
                    )
                    .with_expected("snake_case identifier")
                    .with_actual(cur.kind.description());
                self.diagnostics.push(diag);
                Err(())
            }
        }
    }

    fn expect_upper_ident(&mut self) -> Result<(String, Span), ()> {
        let cur = self.current().clone();
        match cur.kind {
            TokenKind::UpperIdent(name) => {
                self.advance();
                Ok((name, cur.span))
            }
            _ => {
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        format!(
                            "expected PascalCase identifier, found {}",
                            cur.kind.description()
                        ),
                        cur.span,
                    )
                    .with_expected("PascalCase identifier")
                    .with_actual(cur.kind.description());
                self.diagnostics.push(diag);
                Err(())
            }
        }
    }

    fn expect_any_ident(&mut self) -> Result<(String, Span), ()> {
        let cur = self.current().clone();
        match cur.kind {
            TokenKind::LowerIdent(name) | TokenKind::UpperIdent(name) => {
                self.advance();
                Ok((name, cur.span))
            }
            _ => {
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        format!("expected identifier, found {}", cur.kind.description()),
                        cur.span,
                    )
                    .with_expected("identifier")
                    .with_actual(cur.kind.description());
                self.diagnostics.push(diag);
                Err(())
            }
        }
    }

    fn parse_program(&mut self) -> Program {
        let module_doc = self.collect_module_doc_comments();
        let mut items = Vec::new();
        let mut seen_non_use = false;
        while !self.at(&TokenKind::Eof) {
            if matches!(self.current().kind, TokenKind::ModuleDocComment(_)) {
                let mspan = self.advance().span;
                let diag = self
          .error(
            E0112_MISPLACED_DOC_COMMENT,
            "module doc comment `//!` must appear as a contiguous block at the very top of the file",
            mspan,
          )
          .with_hint("Move `//!` lines to the top of the file (with no blank lines in between), or use `///` / `//`.");
                self.diagnostics.push(diag);
                continue;
            }
            let (doc, doc_span, doc_last_line) = self.collect_doc_comments();
            if self.at(&TokenKind::Eof) {
                if let Some(dspan) = doc_span {
                    let diag = self
            .error(
              E0112_MISPLACED_DOC_COMMENT,
              "floating doc comment `///` is not attached to any top-level declaration",
              dspan,
            )
            .with_hint(
              "Place `///` directly above `fn`, `builtin fn`, `type`, `enum`, or `effect` with no blank lines, or use `//`.",
            );
                    self.diagnostics.push(diag);
                }
                break;
            }

            // Verify doc comment adjacency (no blank line) and valid target declaration.
            let attached_doc = if let (Some(text), Some(dspan), Some(last_line)) =
                (doc, doc_span, doc_last_line)
            {
                let (next_line, _) = self.line_index.line_col(self.current().span.start);
                let valid_target = self.at_builtin_fn()
                    || self.at_builtin_trait()
                    || matches!(
                        self.current().kind,
                        TokenKind::Pub
                            | TokenKind::Fn
                            | TokenKind::Type
                            | TokenKind::Enum
                            | TokenKind::Effect
                            | TokenKind::Const
                            | TokenKind::Let
                            | TokenKind::Mod
                    );
                if next_line > last_line + 1 {
                    let diag = self
            .error(
              E0112_MISPLACED_DOC_COMMENT,
              "doc comment `///` must appear immediately before a declaration with no blank line in between",
              dspan,
            )
            .with_hint("Remove blank lines between `///` and the declaration, or use regular `//` comments.");
                    self.diagnostics.push(diag);
                    None
                } else if !valid_target {
                    let diag = self
            .error(
              E0112_MISPLACED_DOC_COMMENT,
              format!("doc comment `///` cannot attach to {}", self.current().kind.description()),
              dspan,
            )
            .with_hint(
              "Doc comments `///` are only allowed directly above `fn`, `builtin fn`, `type`, `enum`, `effect`, `mod`, or `let`.",
            );
                    self.diagnostics.push(diag);
                    None
                } else {
                    Some(text)
                }
            } else {
                None
            };

            if self.at(&TokenKind::Use) {
                if seen_non_use {
                    let use_span = self.current().span;
                    let diag = self
            .error(
              E0113_MISPLACED_USE,
              "`use` imports must appear at the top of the file before any other declaration",
              use_span,
            )
            .with_hint("Move all `use ...;` statements to the top of the file.");
                    self.diagnostics.push(diag);
                }
                match self.parse_use_decl() {
                    Ok(u) => items.push(Item::Use(u)),
                    Err(()) => self.sync_to_next_item(),
                }
                continue;
            }

            seen_non_use = true;
            match self.parse_item(attached_doc) {
                Ok(item) => items.push(item),
                Err(()) => self.sync_to_next_item(),
            }
        }
        Program {
            doc: module_doc,
            items,
        }
    }

    fn collect_module_doc_comments(&mut self) -> Option<String> {
        let mut lines: Vec<String> = Vec::new();
        let mut prev_line: Option<usize> = None;

        while let TokenKind::ModuleDocComment(text) = self.current().kind.clone() {
            let span = self.current().span;
            let (line, _) = self.line_index.line_col(span.start);
            if let Some(pl) = prev_line
                && line > pl + 1
            {
                // A blank line ends the leading module doc block; subsequent `//!` will trigger E0112.
                break;
            }
            self.advance();
            prev_line = Some(line);
            lines.push(text);
        }

        if lines.is_empty() {
            None
        } else {
            Some(lines.join("\n"))
        }
    }

    fn collect_member_doc_comments(&mut self, container: &str) -> Option<String> {
        let (doc, doc_span, doc_last_line) = self.collect_doc_comments();
        let (Some(text), Some(dspan), Some(last_line)) = (doc, doc_span, doc_last_line) else {
            return None;
        };
        if self.at(&TokenKind::RBrace) || self.at(&TokenKind::Eof) {
            let diag = self
        .error(
          E0112_MISPLACED_DOC_COMMENT,
          format!("floating doc comment `///` inside `{container}` block is not attached to any `fn` declaration"),
          dspan,
        )
        .with_hint("Place `///` directly above a `fn` signature with no blank line, or use `//`.");
            self.diagnostics.push(diag);
            return None;
        }
        let (next_line, _) = self.line_index.line_col(self.current().span.start);
        if next_line > last_line + 1 {
            let diag = self
        .error(
          E0112_MISPLACED_DOC_COMMENT,
          "doc comment `///` must appear immediately before a `fn` declaration with no blank line in between",
          dspan,
        )
        .with_hint("Remove blank lines between `///` and the `fn` declaration, or use `//`.");
            self.diagnostics.push(diag);
            return None;
        }
        Some(text)
    }

    fn collect_doc_comments(&mut self) -> (Option<String>, Option<Span>, Option<usize>) {
        let mut lines: Vec<String> = Vec::new();
        let mut first_span: Option<Span> = None;
        let mut last_span: Option<Span> = None;
        let mut prev_line: Option<usize> = None;

        while let TokenKind::DocComment(text) = self.current().kind.clone() {
            let span = self.advance().span;
            let (line, _) = self.line_index.line_col(span.start);
            if let Some(pl) = prev_line
                && line > pl + 1
            {
                // Blank line broke the previous doc comment block -> it is floating!
                let floating_span = first_span.unwrap().merge(last_span.unwrap());
                let diag = self
                    .error(
                        E0112_MISPLACED_DOC_COMMENT,
                        "floating doc comment `///` separated by a blank line is forbidden",
                        floating_span,
                    )
                    .with_hint(
                        "Remove blank lines between `///` lines and the declaration, or use `//`.",
                    );
                self.diagnostics.push(diag);
                lines.clear();
                first_span = None;
            }
            if first_span.is_none() {
                first_span = Some(span);
            }
            last_span = Some(span);
            prev_line = Some(line);
            lines.push(text);
        }

        if lines.is_empty() {
            (None, None, None)
        } else {
            (
                Some(lines.join("\n")),
                Some(first_span.unwrap().merge(last_span.unwrap())),
                prev_line,
            )
        }
    }

    fn sync_to_next_item(&mut self) {
        while !self.at_builtin_fn()
            && !self.at_builtin_trait()
            && !matches!(
                self.current().kind,
                TokenKind::Eof
                    | TokenKind::Use
                    | TokenKind::Pub
                    | TokenKind::Fn
                    | TokenKind::Type
                    | TokenKind::Enum
                    | TokenKind::Impl
                    | TokenKind::Trait
                    | TokenKind::Effect
                    | TokenKind::Extern
                    | TokenKind::Test
                    | TokenKind::DocComment(_)
            )
        {
            self.advance();
        }
    }

    fn parse_item(&mut self, doc: Option<String>) -> Result<Item, ()> {
        if self.at_builtin_fn() {
            return self.parse_builtin_fn(doc).map(Item::BuiltinFn);
        }
        if self.at_builtin_trait() {
            return self.parse_builtin_trait(doc).map(Item::BuiltinTrait);
        }
        if self.allow_builtin && self.current().kind == TokenKind::Pub {
            let span = self.current().span;
            let diag = self
        .error(
          E0101_UNEXPECTED_TOKEN,
          "`pub` is not allowed in `stdlib/*.gob`; top-level stdlib items are public unless prefixed with `_`",
          span,
        )
        .with_expected("`fn`, `builtin fn`, `type`, `enum`, `effect`, or `const`")
        .with_actual("`pub`");
            self.diagnostics.push(diag);
            self.advance();
            return Err(());
        }
        let is_pub = self.eat(&TokenKind::Pub);
        match self.current().kind {
            TokenKind::Fn => self.parse_fn_decl(doc, is_pub).map(Item::Fn),
            TokenKind::Type => self.parse_type_decl(doc, is_pub).map(Item::Type),
            TokenKind::Enum => self.parse_enum_decl(doc, is_pub).map(Item::Enum),
            TokenKind::Mod if !is_pub => self.parse_mod_decl(doc).map(Item::Mod),
            TokenKind::Mod => {
                let sp = self.advance().span;
                let diag = self
          .error(
            E0101_UNEXPECTED_TOKEN,
            "`pub` is not allowed on `mod` declarations",
            sp,
          )
          .with_hint("Write `mod name { ... }` without `pub`; items in inline modules are accessible via `name.*`.");
                self.diagnostics.push(diag);
                Err(())
            }
            TokenKind::Impl if !is_pub => self.parse_impl_decl(doc).map(Item::Impl),
            TokenKind::Impl => {
                let sp = self.advance().span;
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        "`pub` is not allowed on `impl` blocks",
                        sp,
                    )
                    .with_hint("Write `impl Trait for Type { ... }` without `pub`.");
                self.diagnostics.push(diag);
                Err(())
            }
            TokenKind::Trait => {
                let sp = self.advance().span;
                let diag = self
          .error(
            E0109_FORBIDDEN_CONSTRUCT,
            "forbidden construct `trait` is not allowed in gobln",
            sp,
          )
          .with_hint(
            "User-defined `trait` declarations are not supported in gobln. Use `derive(...)` or `impl <BuiltinTrait> for <Type>` for the closed built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath`, `Float`, `Signed`).",
          );
                self.diagnostics.push(diag);
                Err(())
            }
            TokenKind::For => {
                let sp = self.advance().span;
                let diag = self
          .error(
            E0109_FORBIDDEN_CONSTRUCT,
            "`for` loops are forbidden in gobln",
            sp,
          )
          .with_hint(
            "Use bounded traversals (`collect`, `each`, `eachb`, `fold`, `foldb`, `scan`, `scanb`) instead. `for` is only allowed in `impl <BuiltinTrait> for <Type>`.",
          );
                self.diagnostics.push(diag);
                Err(())
            }
            TokenKind::Effect => self.parse_effect_or_alias_decl(doc),
            TokenKind::Const => self.parse_const_decl(doc, is_pub).map(Item::Const),
            TokenKind::Let => {
                let lspan = self.current().span;
                let diag = self
          .error(
            E0109_FORBIDDEN_CONSTRUCT,
            "top-level `let` declarations are removed; use `const NAME: Type = expr;` instead",
            lspan,
          )
          .with_expected("`const NAME: Type = expr;`")
          .with_actual("`let`")
          .with_hint("Use `const NAME: Type = expr;` for module-level constants (pure expressions allowed, explicit type annotation required).");
                self.diagnostics.push(diag);
                self.parse_const_decl_with_kw(TokenKind::Let, doc, is_pub)
                    .map(Item::Const)
            }
            TokenKind::Extern if !is_pub => self.parse_extern_block().map(Item::Extern),
            TokenKind::Test if !is_pub => self.parse_test_decl().map(Item::Test),
            _ => {
                let cur = self.current().clone();
                let diag = self
          .error(
            E0101_UNEXPECTED_TOKEN,
            format!(
              "expected top-level item (`use`, `fn`, `type`, `enum`, `effect`, `extern`, or `test`), found {}",
              cur.kind.description()
            ),
            cur.span,
          )
          .with_expected("`use`, `fn`, `type`, `enum`, `effect`, `extern`, or `test`")
          .with_actual(cur.kind.description());
                self.diagnostics.push(diag);
                self.advance();
                Err(())
            }
        }
    }

    fn parse_const_decl(&mut self, doc: Option<String>, is_pub: bool) -> Result<ConstDecl, ()> {
        self.parse_const_decl_with_kw(TokenKind::Const, doc, is_pub)
    }

    fn parse_const_decl_with_kw(
        &mut self,
        kw: TokenKind,
        doc: Option<String>,
        is_pub: bool,
    ) -> Result<ConstDecl, ()> {
        let start = self.expect(&kw)?.span;
        let cur = self.current().clone();
        let name = match cur.kind {
            TokenKind::UpperIdent(n) | TokenKind::LowerIdent(n) => {
                self.advance();
                n
            }
            _ => {
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        format!(
                            "expected constant identifier after `const`, found {}",
                            cur.kind.description()
                        ),
                        cur.span,
                    )
                    .with_expected("identifier (e.g. `PI`)")
                    .with_actual(cur.kind.description());
                self.diagnostics.push(diag);
                return Err(());
            }
        };
        if !self.eat(&TokenKind::Colon) {
            let cspan = self.current().span;
            let diag = self
                .error(
                    E0101_UNEXPECTED_TOKEN,
                    format!("constant `{name}` requires an explicit type annotation `: Type`"),
                    cspan,
                )
                .with_expected("`: Type`")
                .with_actual(self.current().kind.description())
                .with_hint(format!("Write `const {name}: Type = expr;`."));
            self.diagnostics.push(diag);
            return Err(());
        }
        let ty = self.parse_type_expr()?;
        self.expect(&TokenKind::Eq)?;
        let value = self.parse_expr()?;
        let end = self.expect(&TokenKind::Semi)?.span;
        Ok(ConstDecl {
            doc,
            is_pub,
            name,
            ty,
            value,
            span: start.merge(end),
        })
    }

    /// Parses `builtin fn name[T](params) -> R with(E);` (bodyless compiler/runtime stub).
    fn parse_builtin_fn(&mut self, doc: Option<String>) -> Result<FnSig, ()> {
        let builtin_span = self.advance().span;
        if !self.allow_builtin {
            let diag = self
        .error(
          E0109_FORBIDDEN_CONSTRUCT,
          "`builtin fn` declarations are only allowed in standard library modules under `stdlib/`",
          builtin_span,
        )
        .with_expected("`fn name(...) { ... }` with a body")
        .with_actual("`builtin fn`")
        .with_hint("Remove `builtin` and provide a function body, or use `extern \"C\" { ... }` for FFI.");
            self.diagnostics.push(diag);
        }
        let mut sig = self.parse_fn_sig(doc)?;
        sig.span = builtin_span.merge(sig.span);
        Ok(sig)
    }

    /// Parses `builtin trait Name { fn method(...); ... }` (documentation-only stdlib stub).
    fn parse_builtin_trait(&mut self, doc: Option<String>) -> Result<BuiltinTraitDecl, ()> {
        let builtin_span = self.advance().span;
        let trait_span = self.expect(&TokenKind::Trait)?.span;
        if !self.allow_builtin {
            let diag = self
        .error(
          E0109_FORBIDDEN_CONSTRUCT,
          "`builtin trait` declarations are only allowed in `stdlib/traits.gob`",
          builtin_span.merge(trait_span),
        )
        .with_expected("closed built-in trait bound or `impl <BuiltinTrait> for <Type>`")
        .with_actual("`builtin trait`")
        .with_hint(
          "User-defined `trait` declarations are not supported in gobln. Use `derive(...)` or `impl <BuiltinTrait> for <Type>` for the closed built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath`, `Float`, `Signed`).",
        );
            self.diagnostics.push(diag);
        }
        let (name, _) = self.expect_upper_ident()?;
        self.expect(&TokenKind::LBrace)?;
        let mut methods = Vec::new();
        while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
            let mdoc = self.collect_member_doc_comments("trait");
            if self.at(&TokenKind::RBrace) {
                break;
            }
            methods.push(self.parse_fn_sig(mdoc)?);
        }
        let end = self.expect(&TokenKind::RBrace)?.span;
        Ok(BuiltinTraitDecl {
            doc,
            name,
            methods,
            span: builtin_span.merge(end),
        })
    }

    fn parse_extern_block(&mut self) -> Result<ExternBlock, ()> {
        let start = self.expect(&TokenKind::Extern)?.span;
        let cur = self.current().clone();
        let abi = match cur.kind {
            TokenKind::StringLit(s) => {
                self.advance();
                s
            }
            _ => {
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        format!(
                            "expected ABI string literal (e.g. `\"C\"`) after `extern`, found {}",
                            cur.kind.description()
                        ),
                        cur.span,
                    )
                    .with_expected("`\"C\"`")
                    .with_actual(cur.kind.description());
                self.diagnostics.push(diag);
                return Err(());
            }
        };
        self.expect(&TokenKind::LBrace)?;
        let mut fns = Vec::new();
        while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
            let fdoc = self.collect_member_doc_comments("extern");
            if self.at(&TokenKind::RBrace) {
                break;
            }
            fns.push(self.parse_fn_sig(fdoc)?);
        }
        let end = self.expect(&TokenKind::RBrace)?.span;
        Ok(ExternBlock {
            abi,
            fns,
            span: start.merge(end),
        })
    }

    fn parse_generic_params(&mut self) -> Result<Vec<GenericParam>, ()> {
        let mut params = Vec::new();
        if !self.eat(&TokenKind::LBracket) {
            return Ok(params);
        }
        while !self.at(&TokenKind::RBracket) && !self.at(&TokenKind::Eof) {
            let (name, start) = self.expect_upper_ident()?;
            let mut end = start;
            let mut bounds = Vec::new();
            if self.eat(&TokenKind::Colon) {
                loop {
                    let (bname, bstart) = self.expect_upper_ident()?;
                    let mut bend = bstart;
                    let mut args = Vec::new();
                    if self.eat(&TokenKind::LBracket) {
                        while !self.at(&TokenKind::RBracket) && !self.at(&TokenKind::Eof) {
                            args.push(self.parse_type_expr()?);
                            if !self.eat(&TokenKind::Comma) {
                                break;
                            }
                        }
                        bend = self.expect(&TokenKind::RBracket)?.span;
                    }
                    end = bend;
                    bounds.push(TraitBound {
                        name: bname,
                        args,
                        span: bstart.merge(bend),
                    });
                    if !self.eat(&TokenKind::Plus) {
                        break;
                    }
                }
            }
            params.push(GenericParam {
                name,
                bounds,
                span: start.merge(end),
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RBracket)?;
        Ok(params)
    }

    /// Parses `use std::collections::map::Map;`, `use std::collections::vec::{collect, fold};`, `use net::http::Client as HttpClient;`
    fn parse_use_decl(&mut self) -> Result<UseDecl, ()> {
        let start = self.expect(&TokenKind::Use)?.span;
        self.ast_path.push("use".to_string());
        let res = (|| {
            let mut path = Vec::new();
            let (first, _) = self.expect_any_ident()?;
            path.push(first);

            let mut kind = UseKind::Qualified { alias: None };
            while self.eat(&TokenKind::ColonColon) || self.at(&TokenKind::Dot) {
                if self.at(&TokenKind::Dot) {
                    let dspan = self.advance().span;
                    let diag = self
                        .error(
                            E0109_FORBIDDEN_CONSTRUCT,
                            "`.` separator in `use` path is not allowed; use `::`",
                            start.merge(dspan),
                        )
                        .with_expected("`::`")
                        .with_actual("`.`")
                        .with_hint("use '::' for module, type, and enum paths");
                    self.diagnostics.push(diag);
                    return Err(());
                }
                if self.at(&TokenKind::Star) {
                    let sspan = self.advance().span;
                    let diag = self
            .error(
              E0109_FORBIDDEN_CONSTRUCT,
              "wildcard imports (`use ...*`) are strictly forbidden in gobln",
              start.merge(sspan),
            )
            .with_hint("Use qualified imports (`use mod::Type;`) or explicit selective imports (`use mod::{a, b};`).");
                    self.diagnostics.push(diag);
                    return Err(());
                }
                if self.eat(&TokenKind::LBrace) {
                    let mut items = Vec::new();
                    while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
                        let (item, ispan) = self.expect_any_ident()?;
                        if item == "self" {
                            items.push(UseItem::SelfModule { span: ispan });
                        } else {
                            items.push(UseItem::Named {
                                name: item,
                                span: ispan,
                            });
                        }
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    self.expect(&TokenKind::RBrace)?;
                    kind = UseKind::Selective(items);
                    break;
                }
                let (seg, _) = self.expect_any_ident()?;
                path.push(seg);
            }

            if matches!(kind, UseKind::Qualified { .. }) && self.eat(&TokenKind::As) {
                let (alias, _) = self.expect_any_ident()?;
                kind = UseKind::Qualified { alias: Some(alias) };
            }

            let end = self.expect(&TokenKind::Semi)?.span;
            Ok(UseDecl {
                path,
                kind,
                span: start.merge(end),
            })
        })();
        self.ast_path.pop();
        res
    }

    fn parse_mod_decl(&mut self, doc: Option<String>) -> Result<ModDecl, ()> {
        let start = self.expect(&TokenKind::Mod)?.span;
        let cur = self.current().clone();
        let (name, name_span) = match &cur.kind {
            TokenKind::LowerIdent(n) => {
                let n = n.clone();
                self.advance();
                (n, cur.span)
            }
            TokenKind::UpperIdent(bad) => {
                let lower = bad.to_ascii_lowercase();
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        format!("module name `{bad}` must be lowercase `snake_case`"),
                        cur.span,
                    )
                    .with_expected("lowercase `snake_case` module name")
                    .with_actual(format!("`{bad}`"))
                    .with_hint(format!("Write `mod {lower} {{ ... }}`."));
                self.diagnostics.push(diag);
                self.advance();
                return Err(());
            }
            _ => {
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        format!(
                            "expected lowercase module name after `mod`, found {}",
                            cur.kind.description()
                        ),
                        cur.span,
                    )
                    .with_expected("lowercase `snake_case` module name")
                    .with_actual(cur.kind.description());
                self.diagnostics.push(diag);
                return Err(());
            }
        };

        if self.at(&TokenKind::Semi) {
            let semi_span = self.advance().span;
            let diag = self
        .error(
          E0109_FORBIDDEN_CONSTRUCT,
          format!("external module declaration `mod {name};` is not supported in gobln"),
          start.merge(semi_span),
        )
        .with_expected(format!("`mod {name} {{ ... }}`"))
        .with_actual(format!("`mod {name};`"))
        .with_hint(format!(
          "External submodules are discovered automatically from `<stem>/{name}.gob`; inline `mod {name}` requires a `{{ ... }}` body."
        ));
            self.diagnostics.push(diag);
            return Err(());
        }

        self.expect(&TokenKind::LBrace)?;
        self.ast_path.push(format!("mod:{name}"));
        let inner_doc = self.collect_module_doc_comments();
        let mut items = Vec::new();
        let mut seen_non_use = false;
        while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
            let (attached_doc, _, _) = self.collect_doc_comments();
            if self.at(&TokenKind::RBrace) || self.at(&TokenKind::Eof) {
                break;
            }
            if self.at(&TokenKind::Use) {
                if seen_non_use {
                    let use_span = self.current().span;
                    let diag = self
            .error(
              E0113_MISPLACED_USE,
              "`use` imports must appear at the top of the module before any other declaration",
              use_span,
            )
            .with_hint("Move all `use ...;` statements to the top of the `mod { ... }` block.");
                    self.diagnostics.push(diag);
                }
                match self.parse_use_decl() {
                    Ok(u) => items.push(Item::Use(u)),
                    Err(()) => self.sync_to_next_item(),
                }
                continue;
            }
            seen_non_use = true;
            match self.parse_item(attached_doc) {
                Ok(item) => items.push(item),
                Err(()) => self.sync_to_next_item(),
            }
        }
        let end = self.expect(&TokenKind::RBrace)?.span;
        self.ast_path.pop();
        Ok(ModDecl {
            doc,
            inner_doc,
            name,
            name_span,
            items,
            span: start.merge(end),
        })
    }

    fn parse_fn_decl(&mut self, doc: Option<String>, is_pub: bool) -> Result<FnDecl, ()> {
        let start = self.expect(&TokenKind::Fn)?.span;
        let (name, _) = self.expect_lower_ident()?;
        self.ast_path.push(format!("fn:{name}"));
        let result = self.parse_fn_decl_body(doc, is_pub, name, start);
        self.ast_path.pop();
        result
    }

    fn fresh_synth_param(&mut self) -> String {
        let id = self.synth_param_counter;
        self.synth_param_counter += 1;
        format!("__param{id}")
    }

    fn parse_param_pattern(&mut self, is_lambda: bool) -> Result<Pattern, ()> {
        let pat = self.parse_pattern()?;
        self.validate_irrefutable_param_pattern(&pat, is_lambda);
        Ok(pat)
    }

    fn validate_irrefutable_param_pattern(&mut self, pat: &Pattern, is_lambda: bool) {
        let ctx = if is_lambda { "lambda" } else { "function" };
        match &pat.kind {
            PatternKind::Var(_) | PatternKind::Wildcard | PatternKind::Unit => {}
            PatternKind::Tuple(elems) => {
                for elem in elems {
                    self.validate_irrefutable_param_pattern(elem, is_lambda);
                }
            }
            PatternKind::Enum {
                enum_name,
                variant_name,
                ..
            } => {
                let diag = self
          .error(
            E0115_REFUTABLE_PARAM_PATTERN,
            format!("refutable enum pattern `{enum_name}.{variant_name}` is not allowed in {ctx} parameter position"),
            pat.span,
          )
          .with_expected("irrefutable pattern (identifier, `_`, or tuple `(a, b)`)")
          .with_actual(format!("`{enum_name}.{variant_name}(...)`"))
          .with_hint(format!(
            "Bind the parameter to an identifier and match on `{enum_name}.{variant_name}` inside the {ctx} body using `match`."
          ));
                self.diagnostics.push(diag);
            }
            PatternKind::IntLit(_)
            | PatternKind::CharLit(_)
            | PatternKind::BoolLit(_)
            | PatternKind::StringLit(_) => {
                let diag = self
          .error(
            E0115_REFUTABLE_PARAM_PATTERN,
            format!("refutable literal pattern is not allowed in {ctx} parameter position"),
            pat.span,
          )
          .with_expected("irrefutable pattern (identifier, `_`, or tuple `(a, b)`)")
          .with_actual("literal pattern")
          .with_hint(format!(
            "Bind the parameter to an identifier and use `match` inside the {ctx} body instead."
          ));
                self.diagnostics.push(diag);
            }
        }
    }

    fn parse_fn_decl_body(
        &mut self,
        doc: Option<String>,
        is_pub: bool,
        name: String,
        start: Span,
    ) -> Result<FnDecl, ()> {
        let type_params = self.parse_generic_params()?;
        self.expect(&TokenKind::LParen)?;
        let mut params = Vec::new();
        let mut desugared_lets = Vec::new();
        while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
            let pat = self.parse_param_pattern(false)?;
            let (ty, span) = if matches!(&pat.kind, PatternKind::Var(v) if v == "self")
                && !self.at(&TokenKind::Colon)
            {
                (
                    TypeExpr {
                        kind: TypeExprKind::Named {
                            name: "Self".to_string(),
                            args: Vec::new(),
                        },
                        span: pat.span,
                    },
                    pat.span,
                )
            } else {
                self.expect(&TokenKind::Colon)?;
                let ty = self.parse_type_expr()?;
                let span = pat.span.merge(ty.span);
                (ty, span)
            };
            let pname = match pat.kind {
                PatternKind::Var(v) => v,
                PatternKind::Wildcard => "_".to_string(),
                _ => {
                    let synth = self.fresh_synth_param();
                    desugared_lets.push(Stmt::Let {
                        pattern: pat.clone(),
                        ty: None,
                        value: Expr {
                            kind: ExprKind::Var(synth.clone()),
                            span: pat.span,
                        },
                        span: pat.span,
                    });
                    synth
                }
            };
            params.push(Param {
                name: pname,
                ty,
                span,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let rparen_span = self.expect(&TokenKind::RParen)?.span;

        // Empty Parameter Canonicalization: `fn foo(_: ())` is a syntax error.
        if params.len() == 1 && params[0].ty.kind == TypeExprKind::Unit {
            let pspan = params[0].span;
            let diag = self
        .error(
          E0111_NON_CANONICAL_UNIT_PARAM,
          format!("zero-argument function `{name}` must not declare an explicit `()` parameter"),
          pspan,
        )
        .with_expected(format!("`fn {name}()`"))
        .with_actual(format!("`fn {name}({}: ())`", params[0].name))
        .with_hint(format!("Remove the `()` parameter and write `fn {name}()`."));
            self.diagnostics.push(diag);
        }

        let ret_type = self.parse_decl_return_type(&name, rparen_span)?;
        let effects = if self.at(&TokenKind::With) {
            self.parse_effect_clause()?
        } else {
            Vec::new()
        };
        let mut requires = Vec::new();
        let mut ensures = Vec::new();
        while self.at(&TokenKind::Requires) || self.at(&TokenKind::Ensures) {
            let is_req = self.at(&TokenKind::Requires);
            self.advance();
            let expr = self.parse_expr()?;
            if is_req {
                requires.push(expr);
            } else {
                ensures.push(expr);
            }
        }
        let mut body = self.parse_block()?;
        if !desugared_lets.is_empty() {
            desugared_lets.extend(body.stmts);
            body.stmts = desugared_lets;
        }
        let span = start.merge(body.span);
        Ok(FnDecl {
            doc,
            is_pub,
            name,
            type_params,
            params,
            ret_type,
            effects,
            requires,
            ensures,
            body,
            span,
        })
    }

    fn parse_fn_sig(&mut self, doc: Option<String>) -> Result<FnSig, ()> {
        let start = self.expect(&TokenKind::Fn)?.span;
        let (name, _) = self.expect_lower_ident()?;
        let type_params = self.parse_generic_params()?;
        self.expect(&TokenKind::LParen)?;
        let mut params = Vec::new();
        while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
            let (pname, pspan) = if self.at(&TokenKind::Underscore) {
                let tok = self.advance();
                ("_".to_string(), tok.span)
            } else {
                self.expect_lower_ident()?
            };
            let (ty, span) = if pname == "self" && !self.at(&TokenKind::Colon) {
                (
                    TypeExpr {
                        kind: TypeExprKind::Named {
                            name: "Self".to_string(),
                            args: Vec::new(),
                        },
                        span: pspan,
                    },
                    pspan,
                )
            } else {
                self.expect(&TokenKind::Colon)?;
                let ty = self.parse_type_expr()?;
                let span = pspan.merge(ty.span);
                (ty, span)
            };
            params.push(Param {
                name: pname,
                ty,
                span,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let rparen_span = self.expect(&TokenKind::RParen)?.span;
        let ret_type = self.parse_decl_return_type(&name, rparen_span)?;
        let effects = if self.at(&TokenKind::With) {
            self.parse_effect_clause()?
        } else {
            Vec::new()
        };
        let end = self.expect(&TokenKind::Semi)?.span;
        Ok(FnSig {
            doc,
            name,
            type_params,
            params,
            ret_type,
            effects,
            span: start.merge(end),
        })
    }

    /// Parses the optional return type on `fn`, `trait`, `effect`, and `extern "C"` declarations.
    /// Canonical form omits `-> ()` when returning Unit; explicitly writing `-> ()` is a syntax error.
    fn parse_decl_return_type(&mut self, name: &str, rparen_span: Span) -> Result<TypeExpr, ()> {
        if self.at(&TokenKind::Arrow) {
            let arrow_span = self.advance().span;
            let ret_type = self.parse_type_expr()?;
            if ret_type.kind == TypeExprKind::Unit {
                let diag = self
          .error(
            E0114_NON_CANONICAL_UNIT_RETURN,
            format!("declaration `{name}` must omit explicit `-> ()` unit return type"),
            arrow_span.merge(ret_type.span),
          )
          .with_expected("omit `-> ()` for Unit-returning declarations")
          .with_actual("`-> ()`")
          .with_hint("Remove `-> ()`. Explicit `-> ()` is only used inside function types like `fn(i64) -> ()`.");
                self.diagnostics.push(diag);
            }
            Ok(ret_type)
        } else {
            Ok(TypeExpr {
                kind: TypeExprKind::Unit,
                span: rparen_span,
            })
        }
    }

    fn parse_effect_or_alias_decl(&mut self, doc: Option<String>) -> Result<Item, ()> {
        let start = self.expect(&TokenKind::Effect)?.span;
        let (name, _) = self.expect_upper_ident()?;
        self.ast_path.push(format!("effect:{name}"));
        let res = (|| {
            if self.eat(&TokenKind::Eq) {
                let mut members = Vec::new();
                members.push(self.parse_effect_ref()?);
                while self.eat(&TokenKind::Plus) {
                    members.push(self.parse_effect_ref()?);
                }
                let end = self.expect(&TokenKind::Semi)?.span;
                return Ok(Item::EffectAlias(EffectAliasDecl {
                    doc,
                    name,
                    members,
                    span: start.merge(end),
                }));
            }
            let type_params = self.parse_generic_params()?;
            self.expect(&TokenKind::LBrace)?;
            let mut ops = Vec::new();
            while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
                let odoc = self.collect_member_doc_comments("effect");
                if self.at(&TokenKind::RBrace) {
                    break;
                }
                ops.push(self.parse_fn_sig(odoc)?);
            }
            let end = self.expect(&TokenKind::RBrace)?.span;
            Ok(Item::Effect(EffectDecl {
                doc,
                name,
                type_params,
                ops,
                span: start.merge(end),
            }))
        })();
        self.ast_path.pop();
        res
    }

    fn parse_effect_ref(&mut self) -> Result<EffectRef, ()> {
        let cur = self.current().clone();
        let (name, nspan) = match &cur.kind {
            TokenKind::UpperIdent(u) => {
                let u = u.clone();
                self.advance();
                if self.at(&TokenKind::Dot)
                    && matches!(
                        self.peek_kind(1),
                        TokenKind::UpperIdent(_) | TokenKind::LowerIdent(_)
                    )
                {
                    let dspan = self.advance().span;
                    let diag = self
                        .error(
                            E0109_FORBIDDEN_CONSTRUCT,
                            "`.` path separator in effect reference is not allowed; use `::`",
                            cur.span.merge(dspan),
                        )
                        .with_expected("`::`")
                        .with_actual("`.`")
                        .with_hint("use '::' for module, type, and enum paths");
                    self.diagnostics.push(diag);
                    return Err(());
                }
                (u, cur.span)
            }
            TokenKind::LowerIdent(first)
                if matches!(self.peek_kind(1), TokenKind::ColonColon | TokenKind::Dot) =>
            {
                let mut segments = vec![first.clone()];
                self.advance();
                if self.at(&TokenKind::Dot) {
                    let dspan = self.advance().span;
                    let diag = self
                        .error(
                            E0109_FORBIDDEN_CONSTRUCT,
                            "`.` path separator in effect reference is not allowed; use `::`",
                            cur.span.merge(dspan),
                        )
                        .with_expected("`::`")
                        .with_actual("`.`")
                        .with_hint("use '::' for module, type, and enum paths");
                    self.diagnostics.push(diag);
                    return Err(());
                }
                let mut end = cur.span;
                while self.eat(&TokenKind::ColonColon) {
                    let next = self.current().clone();
                    match &next.kind {
                        TokenKind::LowerIdent(seg) => {
                            segments.push(seg.clone());
                            end = next.span;
                            self.advance();
                        }
                        TokenKind::UpperIdent(eff_name) => {
                            segments.push(eff_name.clone());
                            end = next.span;
                            self.advance();
                            break;
                        }
                        _ => {
                            let diag = self
                                .error(
                                    E0101_UNEXPECTED_TOKEN,
                                    format!(
                                        "expected effect name after `::`, found {}",
                                        next.kind.description()
                                    ),
                                    next.span,
                                )
                                .with_expected("effect name")
                                .with_actual(next.kind.description());
                            self.diagnostics.push(diag);
                            return Err(());
                        }
                    }
                }
                (
                    segments.last().cloned().unwrap_or_default(),
                    cur.span.merge(end),
                )
            }
            _ => self.expect_upper_ident()?,
        };
        let mut args = Vec::new();
        let mut end = nspan;
        if self.eat(&TokenKind::LBracket) {
            while !self.at(&TokenKind::RBracket) && !self.at(&TokenKind::Eof) {
                args.push(self.parse_type_expr()?);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            end = self.expect(&TokenKind::RBracket)?.span;
        }
        Ok(EffectRef {
            name,
            args,
            span: nspan.merge(end),
        })
    }

    fn parse_test_decl(&mut self) -> Result<TestDecl, ()> {
        let start = self.expect(&TokenKind::Test)?.span;
        let cur = self.current().clone();
        let name = match cur.kind {
            TokenKind::StringLit(s) => {
                self.advance();
                s
            }
            _ => {
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        format!(
                            "expected test description string literal after `test`, found {}",
                            cur.kind.description()
                        ),
                        cur.span,
                    )
                    .with_expected("string literal")
                    .with_actual(cur.kind.description())
                    .with_hint("Write `test \"description\" { ... }`.");
                self.diagnostics.push(diag);
                return Err(());
            }
        };
        self.ast_path.push(format!("test:{name}"));
        let body = self.parse_block();
        self.ast_path.pop();
        let body = body?;
        let span = start.merge(body.span);
        Ok(TestDecl { name, body, span })
    }

    fn parse_effect_clause(&mut self) -> Result<Vec<EffectRef>, ()> {
        let with_span = self.expect(&TokenKind::With)?.span;
        if self.at(&TokenKind::LBrace) {
            let brace_span = self.current().span;
            let diag = self
        .error(
          E0109_FORBIDDEN_CONSTRUCT,
          "effect clause must use parentheses `with(...)`, not braces `with { ... }`",
          with_span.merge(brace_span),
        )
        .with_expected("`with(Effect1, Effect2)`")
        .with_actual("`with { ... }`")
        .with_hint("`{ ... }` is reserved exclusively for executable code blocks. Use `with(Console, Failed[Err])`.");
            self.diagnostics.push(diag);
            return Err(());
        }
        self.expect(&TokenKind::LParen)?;
        if self.at(&TokenKind::RParen) {
            let rparen = self.advance().span;
            let diag = self
                .error(
                    E0110_EMPTY_EFFECT_CLAUSE,
                    "empty `with()` effect clause is forbidden",
                    with_span.merge(rparen),
                )
                .with_expected(
                    "at least one effect inside `with(...)` or omit `with(...)` entirely",
                )
                .with_actual("`with()`")
                .with_hint("Pure functions must omit `with(...)` completely.");
            self.diagnostics.push(diag);
            return Err(());
        }

        let mut effects = Vec::new();
        while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
            effects.push(self.parse_effect_ref()?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen)?;
        Ok(effects)
    }

    fn parse_derive_clause(&mut self) -> Result<Vec<String>, ()> {
        let mut derives = Vec::new();
        if self.eat(&TokenKind::Derive) {
            self.expect(&TokenKind::LParen)?;
            while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                let (tr, _) = self.expect_upper_ident()?;
                derives.push(tr);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen)?;
        }
        Ok(derives)
    }

    /// Parses `type Name[T] = (field: Type [= default], ...) derive(...);`
    fn parse_type_decl(&mut self, doc: Option<String>, is_pub: bool) -> Result<TypeDecl, ()> {
        let start = self.expect(&TokenKind::Type)?.span;
        let (name, _) = self.expect_upper_ident()?;
        self.ast_path.push(format!("type:{name}"));
        let res = (|| {
            let type_params = self.parse_generic_params()?;
            if self.at(&TokenKind::LBrace) || self.at(&TokenKind::Derive) {
                let cur_span = self.current().span;
                let diag = self
          .error(
            E0109_FORBIDDEN_CONSTRUCT,
            format!("brace-style record declaration for `{name}` is forbidden"),
            start.merge(cur_span),
          )
          .with_expected(format!("`type {name} = (field: Type, ...) derive(...);`"))
          .with_hint("Use unified tuple record syntax `type Point = (x: i64, y: i64) derive(Eq, Show);`.");
                self.diagnostics.push(diag);
                return Err(());
            }
            self.expect(&TokenKind::Eq)?;
            self.expect(&TokenKind::LParen)?;
            let mut fields = Vec::new();
            while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                let (fname, fspan) = self.expect_lower_ident()?;
                self.expect(&TokenKind::Colon)?;
                let ty = self.parse_type_expr()?;
                let default = if self.eat(&TokenKind::Eq) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                let end_span = default.as_ref().map_or(ty.span, |d| d.span);
                let span = fspan.merge(end_span);
                fields.push(FieldDecl {
                    name: fname,
                    ty,
                    default,
                    span,
                });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            self.expect(&TokenKind::RParen)?;
            let derives = self.parse_derive_clause()?;
            let end = self.expect(&TokenKind::Semi)?.span;
            Ok(TypeDecl {
                doc,
                is_pub,
                name,
                type_params,
                derives,
                fields,
                span: start.merge(end),
            })
        })();
        self.ast_path.pop();
        res
    }

    /// Parses `impl[T: Bound] Trait for TargetType { fn method(...) -> R { ... } }`
    fn parse_impl_decl(&mut self, doc: Option<String>) -> Result<ImplDecl, ()> {
        let start = self.expect(&TokenKind::Impl)?.span;
        let type_params = self.parse_generic_params()?;
        let (first_name, first_span) = self.expect_upper_ident()?;
        if !self.eat(&TokenKind::For) {
            let cur_span = self.current().span;
            let diag = self
        .error(
          E0109_FORBIDDEN_CONSTRUCT,
          format!("inherent `impl {first_name} {{ ... }}` blocks are not supported in gobln"),
          start.merge(cur_span),
        )
        .with_expected(format!("`impl <BuiltinTrait> for {first_name} {{ ... }}`"))
        .with_hint(
          "Define methods as top-level functions (callable with dot-call sugar `x.foo()`), or use `impl <BuiltinTrait> for <Type>` for the closed built-in traits (excluding built-in-only `AsPath`, `Float`, and `Signed`).",
        );
            self.diagnostics.push(diag);
            while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
                self.advance();
            }
            let _ = self.eat(&TokenKind::RBrace);
            return Err(());
        }
        let target_type = self.parse_type_expr()?;
        self.expect(&TokenKind::LBrace)?;
        let mut methods = Vec::new();
        while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
            while matches!(self.current().kind, TokenKind::DocComment(_)) {
                self.advance();
            }
            if self.at(&TokenKind::RBrace) || self.at(&TokenKind::Eof) {
                break;
            }
            if self.at(&TokenKind::Pub) {
                let sp = self.advance().span;
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        "`pub` is not allowed on methods inside `impl` blocks",
                        sp,
                    )
                    .with_hint("Remove `pub` from the `impl` method.");
                self.diagnostics.push(diag);
                return Err(());
            }
            let mstart = self.expect(&TokenKind::Fn)?.span;
            let (mname, _) = self.expect_lower_ident()?;
            let m_type_params = self.parse_generic_params()?;
            if !m_type_params.is_empty() {
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        format!(
                            "generic type parameters are not allowed on `impl` method `{mname}`"
                        ),
                        mstart,
                    )
                    .with_hint("Declare generic parameters on the `impl[T: ...]` header instead.");
                self.diagnostics.push(diag);
                return Err(());
            }
            self.expect(&TokenKind::LParen)?;
            // Reject `self` / `&self` cleanly inside `impl` method parameter lists.
            if matches!(&self.current().kind, TokenKind::LowerIdent(s) if s == "self")
                && matches!(
                    self.peek_kind(1),
                    TokenKind::Comma | TokenKind::RParen | TokenKind::Colon
                )
                || (self.at(&TokenKind::Amp)
                    && matches!(self.peek_kind(1), TokenKind::LowerIdent(s) if s == "self"))
            {
                let bad_sp = self.current().span;
                let diag = self
          .error(
            E0109_FORBIDDEN_CONSTRUCT,
            format!("`self` / `&self` parameters are forbidden in `impl` method `{mname}`"),
            bad_sp,
          )
          .with_expected("explicit typed parameter, e.g. `a: MyType`")
          .with_actual("`self` / `&self`")
          .with_hint("Gobln has no `self` or references; write explicit typed parameters such as `fn eq(a: MyType, b: MyType) -> bool`.");
                self.diagnostics.push(diag);
                return Err(());
            }
            self.ast_path.push(format!("impl:{first_name}::{mname}"));
            let mut params = Vec::new();
            while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                let pstart = self.current().span;
                let pname = if self.eat(&TokenKind::Underscore) {
                    "_".to_string()
                } else {
                    self.expect_lower_ident()?.0
                };
                if pname == "self" {
                    let diag = self
                        .error(
                            E0109_FORBIDDEN_CONSTRUCT,
                            format!("`self` parameter is forbidden in `impl` method `{mname}`"),
                            pstart,
                        )
                        .with_hint("Use an explicit parameter name such as `a`, `b`, or `x`.");
                    self.diagnostics.push(diag);
                    self.ast_path.pop();
                    return Err(());
                }
                self.expect(&TokenKind::Colon)?;
                let pty = self.parse_type_expr()?;
                let pspan = pstart.merge(pty.span);
                params.push(Param {
                    name: pname,
                    ty: pty,
                    span: pspan,
                });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            let rparen_span = self.expect(&TokenKind::RParen)?.span;
            let ret_type = self.parse_decl_return_type(&mname, rparen_span)?;
            let effects = if self.at(&TokenKind::With) {
                self.parse_effect_clause()?
            } else {
                Vec::new()
            };
            let body = self.parse_block()?;
            let mspan = mstart.merge(body.span);
            self.ast_path.pop();
            methods.push(FnDecl {
                doc: None,
                is_pub: false,
                name: mname,
                type_params: Vec::new(),
                params,
                ret_type,
                effects,
                requires: Vec::new(),
                ensures: Vec::new(),
                body,
                span: mspan,
            });
        }
        let end = self.expect(&TokenKind::RBrace)?.span;
        Ok(ImplDecl {
            doc,
            type_params,
            trait_name: first_name,
            trait_span: first_span,
            target_type,
            methods,
            span: start.merge(end),
        })
    }

    /// Parses `enum Name[T] derive(...) { Quit, Move(x: i64, y: i64), Echo(String), }`
    fn parse_enum_decl(&mut self, doc: Option<String>, is_pub: bool) -> Result<EnumDecl, ()> {
        let start = self.expect(&TokenKind::Enum)?.span;
        let (name, _) = self.expect_upper_ident()?;
        self.ast_path.push(format!("enum:{name}"));
        let res = (|| {
            let type_params = self.parse_generic_params()?;
            let derives = self.parse_derive_clause()?;
            self.expect(&TokenKind::LBrace)?;
            let mut variants = Vec::new();
            while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
                let (vname, vspan) = self.expect_upper_ident()?;
                if self.at(&TokenKind::LBrace) {
                    let bspan = self.current().span;
                    let diag = self
            .error(
              E0109_FORBIDDEN_CONSTRUCT,
              format!("struct-style `{{ ... }}` variant `{vname}` is forbidden in enum `{name}`"),
              vspan.merge(bspan),
            )
            .with_expected(format!("tuple variant `{vname}(...)`"))
            .with_hint(format!(
              "Replace `{vname} {{ field: Type }}` with tuple syntax `{vname}(field: Type)`."
            ));
                    self.diagnostics.push(diag);
                    return Err(());
                }
                let mut payloads = Vec::new();
                let mut end = vspan;
                if self.eat(&TokenKind::LParen) {
                    while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                        if matches!(self.current().kind, TokenKind::LowerIdent(_))
                            && *self.peek_kind(1) == TokenKind::Colon
                        {
                            let (fname, fspan) = self.expect_lower_ident()?;
                            self.expect(&TokenKind::Colon)?;
                            let ty = self.parse_type_expr()?;
                            let span = fspan.merge(ty.span);
                            payloads.push(VariantField {
                                name: Some(fname),
                                ty,
                                span,
                            });
                        } else {
                            let ty = self.parse_type_expr()?;
                            let span = ty.span;
                            payloads.push(VariantField {
                                name: None,
                                ty,
                                span,
                            });
                        }
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    end = self.expect(&TokenKind::RParen)?.span;
                }
                variants.push(VariantDecl {
                    name: vname,
                    payloads,
                    span: vspan.merge(end),
                });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            let end = self.expect(&TokenKind::RBrace)?.span;
            Ok(EnumDecl {
                doc,
                is_pub,
                name,
                type_params,
                derives,
                variants,
                span: start.merge(end),
            })
        })();
        self.ast_path.pop();
        res
    }

    fn parse_type_expr(&mut self) -> Result<TypeExpr, ()> {
        let cur = self.current().clone();
        match &cur.kind {
            TokenKind::Bang => {
                self.advance();
                Ok(TypeExpr {
                    kind: TypeExprKind::Never,
                    span: cur.span,
                })
            }
            TokenKind::IntLit(n, None) => {
                self.advance();
                Ok(TypeExpr {
                    kind: TypeExprKind::ConstInt(*n as usize),
                    span: cur.span,
                })
            }
            TokenKind::LParen => {
                self.advance();
                if self.at(&TokenKind::RParen) {
                    let end = self.advance().span;
                    return Ok(TypeExpr {
                        kind: TypeExprKind::Unit,
                        span: cur.span.merge(end),
                    });
                }
                let first = self.parse_type_expr()?;
                if self.eat(&TokenKind::Comma) {
                    let mut elems = vec![first];
                    while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                        elems.push(self.parse_type_expr()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Ok(TypeExpr {
                        kind: TypeExprKind::Tuple(elems),
                        span: cur.span.merge(end),
                    })
                } else {
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Ok(TypeExpr {
                        kind: first.kind,
                        span: cur.span.merge(end),
                    })
                }
            }
            TokenKind::Fn => {
                self.advance();
                self.expect(&TokenKind::LParen)?;
                let mut params = Vec::new();
                while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                    params.push(self.parse_type_expr()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RParen)?;
                self.expect(&TokenKind::Arrow)?;
                let ret = self.parse_type_expr()?;
                let effects = if self.at(&TokenKind::With) {
                    self.parse_effect_clause()?
                } else {
                    Vec::new()
                };
                let span = cur.span.merge(ret.span);
                Ok(TypeExpr {
                    kind: TypeExprKind::Fn {
                        params,
                        ret: Box::new(ret),
                        effects,
                    },
                    span,
                })
            }
            TokenKind::LowerIdent(name) => {
                if *self.peek_kind(1) == TokenKind::Dot {
                    let diag = self
                        .error(
                            E0109_FORBIDDEN_CONSTRUCT,
                            format!(
                                "`.` separator in type path `{name}.` is not allowed; use `::`"
                            ),
                            cur.span,
                        )
                        .with_expected("`::`")
                        .with_actual("`.`")
                        .with_hint("use '::' for module, type, and enum paths");
                    self.diagnostics.push(diag);
                    self.advance();
                    return Err(());
                }
                if *self.peek_kind(1) == TokenKind::ColonColon {
                    let mut segments = vec![name.clone()];
                    self.advance();
                    while self.eat(&TokenKind::ColonColon) {
                        let next = self.current().clone();
                        match &next.kind {
                            TokenKind::LowerIdent(seg)
                                if *self.peek_kind(1) == TokenKind::ColonColon =>
                            {
                                segments.push(seg.clone());
                                self.advance();
                            }
                            TokenKind::LowerIdent(seg) if *self.peek_kind(1) == TokenKind::Dot => {
                                let diag = self
                  .error(
                    E0109_FORBIDDEN_CONSTRUCT,
                    format!("`.` separator in type path `{}::{seg}.` is not allowed; use `::`", segments.join("::")),
                    next.span,
                  )
                  .with_expected("`::`")
                  .with_actual("`.`")
                  .with_hint("use '::' for module, type, and enum paths");
                                self.diagnostics.push(diag);
                                self.advance();
                                return Err(());
                            }
                            TokenKind::UpperIdent(type_name) => {
                                segments.push(type_name.clone());
                                let mut end = next.span;
                                self.advance();
                                let mut args = Vec::new();
                                if self.eat(&TokenKind::LBracket) {
                                    while !self.at(&TokenKind::RBracket)
                                        && !self.at(&TokenKind::Eof)
                                    {
                                        args.push(self.parse_type_expr()?);
                                        if !self.eat(&TokenKind::Comma) {
                                            break;
                                        }
                                    }
                                    end = self.expect(&TokenKind::RBracket)?.span;
                                }
                                return Ok(TypeExpr {
                                    kind: TypeExprKind::Named {
                                        name: segments.join("::"),
                                        args,
                                    },
                                    span: cur.span.merge(end),
                                });
                            }
                            TokenKind::LowerIdent(bad_tail) => {
                                let diag = self
                  .error(
                    E0101_UNEXPECTED_TOKEN,
                    format!(
                      "expected a `PascalCase` type name at the end of qualified type path, found lowercase `{bad_tail}`"
                    ),
                    next.span,
                  )
                  .with_expected("`PascalCase` type name")
                  .with_actual(format!("`{bad_tail}`"))
                  .with_hint(format!(
                    "Types are `PascalCase` in gobln; write `{}::TypeName` instead of `{}::{bad_tail}`.",
                    segments.join("::"),
                    segments.join("::")
                  ));
                                self.diagnostics.push(diag);
                                self.advance();
                                return Err(());
                            }
                            _ => {
                                let diag = self
                  .error(
                    E0101_UNEXPECTED_TOKEN,
                    format!(
                      "expected a `PascalCase` type name or lowercase module segment after `::`, found {}",
                      next.kind.description()
                    ),
                    next.span,
                  )
                  .with_expected("`PascalCase` type name or lowercase module segment")
                  .with_actual(next.kind.description())
                  .with_hint(format!(
                    "Write a qualified type like `{}::TypeName`.",
                    segments.join("::")
                  ));
                                self.diagnostics.push(diag);
                                return Err(());
                            }
                        }
                    }
                    unreachable!(
                        "qualified type loop only enters on ColonColon and returns on UpperIdent or error"
                    );
                }
                let prim = match name.as_str() {
                    "i32" => PrimType::I32,
                    "i64" => PrimType::I64,
                    "u8" => PrimType::U8,
                    "u16" => PrimType::U16,
                    "u32" => PrimType::U32,
                    "u64" => PrimType::U64,
                    "usize" => PrimType::Usize,
                    "f32" => PrimType::F32,
                    "f64" => PrimType::F64,
                    "bool" => PrimType::Bool,
                    "char" => PrimType::Char,
                    _ => {
                        let diag = self
              .error(E0101_UNEXPECTED_TOKEN, format!("unknown primitive type `{name}`"), cur.span)
              .with_expected(
                "a valid type (`i32`, `i64`, `u8`, `u16`, `u32`, `u64`, `usize`, `f32`, `f64`, `bool`, `char`, `String`, `()`, or `PascalCase`)",
              )
              .with_actual(name);
                        self.diagnostics.push(diag);
                        self.advance();
                        return Err(());
                    }
                };
                self.advance();
                Ok(TypeExpr {
                    kind: TypeExprKind::Prim(prim),
                    span: cur.span,
                })
            }
            TokenKind::UpperIdent(name) => {
                let name = name.clone();
                self.advance();
                if name == "String" && !self.at(&TokenKind::LBracket) {
                    return Ok(TypeExpr {
                        kind: TypeExprKind::Prim(PrimType::String),
                        span: cur.span,
                    });
                }
                let mut args = Vec::new();
                let mut end = cur.span;
                if self.eat(&TokenKind::LBracket) {
                    while !self.at(&TokenKind::RBracket) && !self.at(&TokenKind::Eof) {
                        args.push(self.parse_type_expr()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    end = self.expect(&TokenKind::RBracket)?.span;
                }
                Ok(TypeExpr {
                    kind: TypeExprKind::Named { name, args },
                    span: cur.span.merge(end),
                })
            }
            _ => {
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        format!("expected type expression, found {}", cur.kind.description()),
                        cur.span,
                    )
                    .with_expected("type expression")
                    .with_actual(cur.kind.description());
                self.diagnostics.push(diag);
                Err(())
            }
        }
    }

    fn parse_block(&mut self) -> Result<Block, ()> {
        let start = self.expect(&TokenKind::LBrace)?.span;
        self.parse_block_rest(start)
    }

    fn parse_block_rest(&mut self, start: Span) -> Result<Block, ()> {
        self.ast_path.push("block".to_string());
        let mut stmts = Vec::new();
        let mut tail = None;

        while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
            match self.current().kind {
                TokenKind::DocComment(_) | TokenKind::ModuleDocComment(_) => {
                    let dspan = self.advance().span;
                    let diag = self
            .error(
              E0112_MISPLACED_DOC_COMMENT,
              "doc comments (`///` / `//!`) are not allowed inside functions or blocks",
              dspan,
            )
            .with_hint(
              "Use single-line `//` comments inside blocks; `///` is only valid immediately above declarations.",
            );
                    self.diagnostics.push(diag);
                }
                TokenKind::Use => {
                    let uspan = self.current().span;
                    let diag = self
                        .error(
                            E0113_MISPLACED_USE,
                            "`use` imports are not allowed inside functions or blocks",
                            uspan,
                        )
                        .with_hint(
                            "Move `use ...;` to the top of the file before all declarations.",
                        );
                    self.diagnostics.push(diag);
                    while !self.at(&TokenKind::Semi)
                        && !self.at(&TokenKind::RBrace)
                        && !self.at(&TokenKind::Eof)
                    {
                        self.advance();
                    }
                    self.eat(&TokenKind::Semi);
                }
                TokenKind::Fn => {
                    let f = self.parse_fn_decl(None, false)?;
                    stmts.push(Stmt::Fn(f));
                }
                TokenKind::Pub => {
                    let pspan = self.current().span;
                    if self.peek_kind(1) == &TokenKind::Fn {
                        self.advance();
                        let diag = self
              .error(
                E0109_FORBIDDEN_CONSTRUCT,
                "`pub` is not allowed on local `fn` declarations inside blocks",
                pspan,
              )
              .with_hint("Remove `pub`; local `fn` items are always private to their declaring block.");
                        self.diagnostics.push(diag);
                        let f = self.parse_fn_decl(None, false)?;
                        stmts.push(Stmt::Fn(f));
                    } else {
                        let diag = self
                            .error(
                                E0109_FORBIDDEN_CONSTRUCT,
                                "`pub` is not allowed inside functions or blocks",
                                pspan,
                            )
                            .with_hint("Remove `pub`.");
                        self.diagnostics.push(diag);
                        self.advance();
                    }
                }
                TokenKind::Const => {
                    let cspan = self.current().span;
                    let diag = self
                        .error(
                            E0109_FORBIDDEN_CONSTRUCT,
                            "`const` declarations are only allowed at module scope",
                            cspan,
                        )
                        .with_expected("`let`")
                        .with_actual("`const`")
                        .with_hint(
                            "Use `let x = expr;` for local bindings inside functions and blocks.",
                        );
                    self.diagnostics.push(diag);
                    self.advance();
                }
                TokenKind::Let => {
                    let let_start = self.advance().span;
                    let pattern = self.parse_pattern()?;
                    let ty = if self.eat(&TokenKind::Colon) {
                        Some(self.parse_type_expr()?)
                    } else {
                        None
                    };
                    self.expect(&TokenKind::Eq)?;
                    let value = self.parse_expr()?;
                    let semi = self.expect(&TokenKind::Semi)?.span;
                    stmts.push(Stmt::Let {
                        pattern,
                        ty,
                        value,
                        span: let_start.merge(semi),
                    });
                }
                TokenKind::Guard => {
                    let g_start = self.advance().span;
                    let cond = self.parse_expr()?;
                    let semi = self.expect(&TokenKind::Semi)?.span;
                    stmts.push(Stmt::Guard {
                        cond,
                        span: g_start.merge(semi),
                    });
                }
                _ => {
                    let expr = self.parse_expr()?;
                    if self.eat(&TokenKind::Eq) {
                        let rhs = self.parse_expr()?;
                        let end_span = if self.at(&TokenKind::Semi) {
                            self.advance().span
                        } else {
                            rhs.span
                        };
                        let diag = self
              .error(
                E0109_FORBIDDEN_CONSTRUCT,
                "variable reassignment (`x = expr`) is forbidden in gobln; all bindings are strictly immutable",
                expr.span.merge(end_span),
              )
              .with_expected("`let x = ...;`")
              .with_hint("Use shadowing (`let x = ...;`) instead of reassigning an existing variable.");
                        self.diagnostics.push(diag);
                    } else if self.eat(&TokenKind::Semi) {
                        let span = expr.span;
                        stmts.push(Stmt::Expr { expr, span });
                    } else if !self.at(&TokenKind::RBrace)
                        && !self.at(&TokenKind::Eof)
                        && matches!(
                            expr.kind,
                            ExprKind::If { .. }
                                | ExprKind::Match { .. }
                                | ExprKind::Block(_)
                                | ExprKind::Handle { .. }
                        )
                    {
                        let span = expr.span;
                        stmts.push(Stmt::Expr { expr, span });
                    } else {
                        tail = Some(Box::new(expr));
                        break;
                    }
                }
            }
        }

        let end = self.expect(&TokenKind::RBrace)?.span;
        self.ast_path.pop();
        Ok(Block {
            stmts,
            tail,
            span: start.merge(end),
        })
    }

    /// Detects removed legacy arrow-lambda syntax `{ -> ... }` or `{ x -> ... }` so we emit a helpful error.
    fn is_legacy_arrow_lambda_block(&self) -> bool {
        if !self.at(&TokenKind::LBrace) {
            return false;
        }
        self.scan_lambda_params(1)
    }

    /// Parses a Rust-style lambda:
    /// - `|| expr` / `|| { ... }` / `|| -> T { ... }`
    /// - `|x| expr` / `|x, y| { ... }`
    /// - `|x: i64| -> i64 { ... }`
    /// - `|(acc, a, b), _| { ... }` (irrefutable tuple destructuring)
    fn parse_pipe_lambda(&mut self, start: Span, empty_params: bool) -> Result<Lambda, ()> {
        let mut params = Vec::new();
        let mut param_tys = Vec::new();
        let mut desugared_lets = Vec::new();

        if !empty_params {
            if self.at(&TokenKind::LParen)
                && *self.peek_kind(1) == TokenKind::RParen
                && *self.peek_kind(2) == TokenKind::Pipe
            {
                let ustart = self.advance().span;
                let uend = self.advance().span;
                self.advance(); // consume closing `|`
                let diag = self
                    .error(
                        E0111_NON_CANONICAL_UNIT_PARAM,
                        "zero-argument lambda must be written `|| expr`, not `|()| expr`",
                        ustart.merge(uend),
                    )
                    .with_expected("`|| expr`")
                    .with_actual("`|()| expr`")
                    .with_hint("Remove `()` and write `|| ...`.");
                self.diagnostics.push(diag);
            } else {
                while !self.at(&TokenKind::Pipe) && !self.at(&TokenKind::Eof) {
                    let pat = self.parse_param_pattern(true)?;
                    let pty = if self.eat(&TokenKind::Colon) {
                        Some(self.parse_type_expr()?)
                    } else {
                        None
                    };
                    let pname = match pat.kind {
                        PatternKind::Var(name) => name,
                        PatternKind::Wildcard => "_".to_string(),
                        _ => {
                            let synth = self.fresh_synth_param();
                            desugared_lets.push(Stmt::Let {
                                pattern: pat.clone(),
                                ty: None,
                                value: Expr {
                                    kind: ExprKind::Var(synth.clone()),
                                    span: pat.span,
                                },
                                span: pat.span,
                            });
                            synth
                        }
                    };
                    params.push(pname);
                    param_tys.push(pty);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::Pipe)?;
            }
        }

        let ret_type = if self.eat(&TokenKind::Arrow) {
            Some(self.parse_type_expr()?)
        } else {
            None
        };

        let mut body = if self.at(&TokenKind::LBrace) {
            self.parse_block()?
        } else {
            let expr = self.parse_expr()?;
            let espan = expr.span;
            Block {
                stmts: Vec::new(),
                tail: Some(Box::new(expr)),
                span: espan,
            }
        };

        if !desugared_lets.is_empty() {
            desugared_lets.extend(body.stmts);
            body.stmts = desugared_lets;
        }

        let span = start.merge(body.span);
        Ok(Lambda {
            params,
            param_tys,
            ret_type,
            body,
            span,
        })
    }

    fn scan_lambda_params(&self, start_idx: usize) -> bool {
        let mut i = start_idx;
        if *self.peek_kind(i) == TokenKind::Arrow {
            return true;
        }
        loop {
            if !self.scan_one_lambda_param(&mut i) {
                return false;
            }
            match self.peek_kind(i) {
                TokenKind::Comma => i += 1,
                TokenKind::Arrow => return true,
                _ => return false,
            }
        }
    }

    fn scan_one_lambda_param(&self, i: &mut usize) -> bool {
        match self.peek_kind(*i) {
            TokenKind::LowerIdent(_) | TokenKind::Underscore => {
                *i += 1;
                true
            }
            TokenKind::LParen => {
                *i += 1;
                if *self.peek_kind(*i) == TokenKind::RParen {
                    *i += 1;
                    return true;
                }
                loop {
                    if !self.scan_one_lambda_param(i) {
                        return false;
                    }
                    match self.peek_kind(*i) {
                        TokenKind::Comma => {
                            *i += 1;
                            if *self.peek_kind(*i) == TokenKind::RParen {
                                *i += 1;
                                return true;
                            }
                        }
                        TokenKind::RParen => {
                            *i += 1;
                            return true;
                        }
                        _ => return false,
                    }
                }
            }
            // Also recognize refutable enum/literal patterns followed by `->` so we emit E0115 cleanly.
            TokenKind::UpperIdent(_) => {
                *i += 1;
                if matches!(self.peek_kind(*i), TokenKind::ColonColon | TokenKind::Dot) {
                    *i += 1;
                    if !matches!(self.peek_kind(*i), TokenKind::UpperIdent(_)) {
                        return false;
                    }
                    *i += 1;
                }
                if *self.peek_kind(*i) == TokenKind::LParen {
                    *i += 1;
                    let mut depth = 1usize;
                    while depth > 0 {
                        match self.peek_kind(*i) {
                            TokenKind::LParen => {
                                depth += 1;
                                *i += 1;
                            }
                            TokenKind::RParen => {
                                depth -= 1;
                                *i += 1;
                            }
                            TokenKind::Eof
                            | TokenKind::LBrace
                            | TokenKind::RBrace
                            | TokenKind::Semi => return false,
                            _ => *i += 1,
                        }
                    }
                }
                true
            }
            TokenKind::IntLit(_, _)
            | TokenKind::CharLit(_)
            | TokenKind::ByteLit(_)
            | TokenKind::True
            | TokenKind::False
            | TokenKind::StringLit(_) => {
                *i += 1;
                true
            }
            _ => false,
        }
    }

    /// Returns true when `expr` is a lexical identifier or `::` module-qualified path
    /// (`ident`, `Type::func`, `mod::func`, `a::b::func`), eligible for explicit generic type arguments.
    fn is_static_path(expr: &Expr) -> bool {
        matches!(expr.kind, ExprKind::Var(_) | ExprKind::Path(_))
    }

    /// Returns true when `[` (not followed by `(` after its matching `]`) unambiguously starts
    /// a postfix type-argument list rather than a collection index expression.
    fn looks_like_non_call_type_args(&self) -> bool {
        if !self.at(&TokenKind::LBracket) {
            return false;
        }
        match self.peek_kind(1) {
            TokenKind::RBracket => true,
            TokenKind::LowerIdent(s) => {
                matches!(
                    s.as_str(),
                    "i32"
                        | "i64"
                        | "u8"
                        | "u16"
                        | "u32"
                        | "u64"
                        | "usize"
                        | "f32"
                        | "f64"
                        | "bool"
                        | "char"
                ) && matches!(self.peek_kind(2), TokenKind::RBracket | TokenKind::Comma)
            }
            TokenKind::UpperIdent(s) => {
                s != "None"
                    && matches!(
                        self.peek_kind(2),
                        TokenKind::RBracket | TokenKind::Comma | TokenKind::LBracket
                    )
            }
            TokenKind::Bang => matches!(self.peek_kind(2), TokenKind::RBracket | TokenKind::Comma),
            _ => false,
        }
    }

    /// Looks ahead from `[` to see if matching `]` is immediately followed by `(`.
    fn is_generic_call_start(&self) -> bool {
        if !self.at(&TokenKind::LBracket) {
            return false;
        }
        let mut depth = 0usize;
        let mut i = 0usize;
        loop {
            match self.peek_kind(i) {
                TokenKind::LBracket => depth += 1,
                TokenKind::RBracket => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return *self.peek_kind(i + 1) == TokenKind::LParen;
                    }
                }
                TokenKind::Eof => return false,
                _ => {}
            }
            i += 1;
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, ()> {
        self.parse_range()
    }

    fn parse_range(&mut self) -> Result<Expr, ()> {
        let lhs = self.parse_or()?;
        if self.eat(&TokenKind::DotDotEq) {
            let rhs = self.parse_or()?;
            let span = lhs.span.merge(rhs.span);
            return Ok(Expr {
                kind: ExprKind::Range {
                    start: Box::new(lhs),
                    end: Box::new(rhs),
                    inclusive: true,
                },
                span,
            });
        }
        if self.at(&TokenKind::DotDot) {
            let dd_span = self.advance().span;
            // Unbounded range `start..` (`RangeFrom[T]`) when not followed by an expression start.
            let ends_here = matches!(
                self.current().kind,
                TokenKind::Comma
                    | TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::RBrace
                    | TokenKind::Semi
                    | TokenKind::Arrow
                    | TokenKind::Eof
            );
            if ends_here {
                let span = lhs.span.merge(dd_span);
                return Ok(Expr {
                    kind: ExprKind::RangeFrom {
                        start: Box::new(lhs),
                    },
                    span,
                });
            }
            let rhs = self.parse_or()?;
            let span = lhs.span.merge(rhs.span);
            return Ok(Expr {
                kind: ExprKind::Range {
                    start: Box::new(lhs),
                    end: Box::new(rhs),
                    inclusive: false,
                },
                span,
            });
        }
        Ok(lhs)
    }

    fn parse_or(&mut self) -> Result<Expr, ()> {
        let mut lhs = self.parse_and()?;
        while self.eat(&TokenKind::PipePipe) {
            let rhs = self.parse_and()?;
            let span = lhs.span.merge(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::Or,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, ()> {
        let mut lhs = self.parse_cmp()?;
        while self.eat(&TokenKind::AmpAmp) {
            let rhs = self.parse_cmp()?;
            let span = lhs.span.merge(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::And,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        Ok(lhs)
    }

    fn parse_cmp(&mut self) -> Result<Expr, ()> {
        let lhs = self.parse_bit_or()?;
        let Some(op) = self.peek_cmp_op() else {
            return Ok(lhs);
        };
        self.advance();
        let rhs = self.parse_bit_or()?;
        let span = lhs.span.merge(rhs.span);
        let expr = Expr {
            kind: ExprKind::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            span,
        };

        if self.peek_cmp_op().is_some() {
            let tok = self.current().clone();
            let diag = self
                .error(
                    E0107_CHAINED_COMPARISON,
                    "comparison operators cannot be chained",
                    tok.span,
                )
                .with_hint("Use explicit logical AND (`&&`), e.g. `a < b && b < c`.");
            self.diagnostics.push(diag);
            return Err(());
        }

        Ok(expr)
    }

    fn parse_bit_or(&mut self) -> Result<Expr, ()> {
        let mut lhs = self.parse_bit_xor()?;
        while self.eat(&TokenKind::Pipe) {
            let rhs = self.parse_bit_xor()?;
            let span = lhs.span.merge(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::BitOr,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        Ok(lhs)
    }

    fn parse_bit_xor(&mut self) -> Result<Expr, ()> {
        let mut lhs = self.parse_bit_and()?;
        while self.eat(&TokenKind::Caret) {
            let rhs = self.parse_bit_and()?;
            let span = lhs.span.merge(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::BitXor,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        Ok(lhs)
    }

    fn parse_bit_and(&mut self) -> Result<Expr, ()> {
        let mut lhs = self.parse_shift()?;
        while self.eat(&TokenKind::Amp) {
            let rhs = self.parse_shift()?;
            let span = lhs.span.merge(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::BitAnd,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        Ok(lhs)
    }

    fn parse_shift(&mut self) -> Result<Expr, ()> {
        let mut lhs = self.parse_add()?;
        loop {
            let op = match self.current().kind {
                TokenKind::Shl => BinaryOp::Shl,
                TokenKind::Shr => BinaryOp::Shr,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_add()?;
            let span = lhs.span.merge(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        Ok(lhs)
    }

    fn peek_cmp_op(&self) -> Option<BinaryOp> {
        match self.current().kind {
            TokenKind::EqEq => Some(BinaryOp::Eq),
            TokenKind::BangEq => Some(BinaryOp::Ne),
            TokenKind::Lt => Some(BinaryOp::Lt),
            TokenKind::LtEq => Some(BinaryOp::Le),
            TokenKind::Gt => Some(BinaryOp::Gt),
            TokenKind::GtEq => Some(BinaryOp::Ge),
            _ => None,
        }
    }

    fn parse_add(&mut self) -> Result<Expr, ()> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.current().kind {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_mul()?;
            let span = lhs.span.merge(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<Expr, ()> {
        let mut lhs = self.parse_cast()?;
        loop {
            let op = match self.current().kind {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Rem,
                _ => break,
            };
            self.advance();
            let rhs = self.parse_cast()?;
            let span = lhs.span.merge(rhs.span);
            lhs = Expr {
                kind: ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                span,
            };
        }
        Ok(lhs)
    }

    fn parse_cast(&mut self) -> Result<Expr, ()> {
        let mut expr = self.parse_unary()?;
        while self.eat(&TokenKind::As) {
            let target = self.parse_type_expr()?;
            let span = expr.span.merge(target.span);
            expr = Expr {
                kind: ExprKind::Cast {
                    expr: Box::new(expr),
                    target,
                },
                span,
            };
        }
        Ok(expr)
    }

    fn parse_unary(&mut self) -> Result<Expr, ()> {
        let start = self.current().span;
        match self.current().kind {
            TokenKind::Minus => {
                self.advance();
                let operand = self.parse_unary()?;
                let span = start.merge(operand.span);
                Ok(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Neg,
                        operand: Box::new(operand),
                    },
                    span,
                })
            }
            TokenKind::Bang => {
                self.advance();
                let operand = self.parse_unary()?;
                let span = start.merge(operand.span);
                Ok(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Not,
                        operand: Box::new(operand),
                    },
                    span,
                })
            }
            TokenKind::Tilde => {
                self.advance();
                let operand = self.parse_unary()?;
                let span = start.merge(operand.span);
                Ok(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::BitNot,
                        operand: Box::new(operand),
                    },
                    span,
                })
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr, ()> {
        let mut expr = self.parse_primary()?;
        loop {
            let is_generic_call = self.is_generic_call_start();
            let has_generic_call = matches!(
                expr.kind,
                ExprKind::Var(_) | ExprKind::Path(_) | ExprKind::FieldAccess { .. }
            ) && is_generic_call;
            let is_block_expr = matches!(
                expr.kind,
                ExprKind::If { .. }
                    | ExprKind::Match { .. }
                    | ExprKind::Block(_)
                    | ExprKind::Handle { .. }
            );
            if has_generic_call || (!is_block_expr && self.at(&TokenKind::LParen)) {
                let mut type_args = Vec::new();
                if has_generic_call {
                    let lb = self.expect(&TokenKind::LBracket)?.span;
                    if self.at(&TokenKind::RBracket) {
                        let rb = self.advance().span;
                        let diag = self
              .error(
                E0101_UNEXPECTED_TOKEN,
                "explicit type argument list `[]` cannot be empty",
                lb.merge(rb),
              )
              .with_expected("at least one type argument")
              .with_hint("Either omit `[]` to infer type arguments or specify e.g. `vec.new[i64]()`.");
                        self.diagnostics.push(diag);
                        return Err(());
                    }
                    while !self.at(&TokenKind::RBracket) && !self.at(&TokenKind::Eof) {
                        type_args.push(self.parse_type_expr()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    self.expect(&TokenKind::RBracket)?;
                }
                self.expect(&TokenKind::LParen)?;
                if let ExprKind::Var(ref name) = expr.kind
                    && name == "range"
                {
                    let diag = self
            .error(
              E0109_FORBIDDEN_CONSTRUCT,
              "function `range(a, b)` is forbidden in gobln",
              expr.span,
            )
            .with_hint("Use discrete interval literals `a..b` (half-open) or `a..=b` (closed).");
                    self.diagnostics.push(diag);
                    return Err(());
                }
                let (args, arg_labels) = self.parse_call_args()?;
                let end = self.expect(&TokenKind::RParen)?.span;
                let span = expr.span.merge(end);
                expr = Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(expr),
                        type_args,
                        args,
                        arg_labels,
                    },
                    span,
                };
            } else if is_generic_call {
                let lb = self.current().span;
                let diag = self
          .error(
            E0101_UNEXPECTED_TOKEN,
            "explicit type arguments `[...]` are only valid on function or module-qualified calls",
            expr.span.merge(lb),
          )
          .with_expected("function or module-qualified call target")
          .with_actual("`[...](...)` on non-path expression")
          .with_hint("Specify explicit type arguments on a function or module-qualified call, e.g. `func[T](args)` or `mod.func[T](args)`.");
                self.diagnostics.push(diag);
                return Err(());
            } else if self.at(&TokenKind::LBracket) && self.looks_like_non_call_type_args() {
                let lb = self.current().span;
                let diag = self
          .error(
            E0101_UNEXPECTED_TOKEN,
            "postfix type arguments `[...]` must be followed by a call `(...)`",
            expr.span.merge(lb),
          )
          .with_expected("`(` after type arguments")
          .with_actual("`[...]` without call arguments")
          .with_hint("Pass call arguments, e.g. `mod.func[T](args)` (or use `vec.get(xs, i)` for element access).");
                self.diagnostics.push(diag);
                return Err(());
            } else if self.eat(&TokenKind::LBracket) {
                let index = self.parse_expr()?;
                let end = self.expect(&TokenKind::RBracket)?.span;
                let span = expr.span.merge(end);
                expr = Expr {
                    kind: ExprKind::Index {
                        base: Box::new(expr),
                        index: Box::new(index),
                    },
                    span,
                };
            } else if self.at(&TokenKind::Hole(None)) {
                let qspan = self.advance().span;
                let span = expr.span.merge(qspan);
                expr = Expr {
                    kind: ExprKind::Try(Box::new(expr)),
                    span,
                };
            } else if self.eat(&TokenKind::ColonColon) {
                let cur = self.current().clone();
                match cur.kind {
                    TokenKind::LowerIdent(seg) | TokenKind::UpperIdent(seg) => {
                        if !Self::is_static_path(&expr) {
                            let diag = self
                                .error(
                                    E0101_UNEXPECTED_TOKEN,
                                    "`::` can only qualify a module, type, or enum path",
                                    expr.span.merge(cur.span),
                                )
                                .with_expected("static path before `::`")
                                .with_hint(
                                    "Use `.` for field access or dot-calls on value expressions.",
                                );
                            self.diagnostics.push(diag);
                            return Err(());
                        }
                        self.advance();
                        let span = expr.span.merge(cur.span);
                        let mut segments = match expr.kind {
                            ExprKind::Var(v) => vec![v],
                            ExprKind::Path(s) => s,
                            _ => unreachable!(),
                        };
                        segments.push(seg);
                        expr = Expr {
                            kind: ExprKind::Path(segments),
                            span,
                        };
                    }
                    _ => {
                        let diag = self
                            .error(
                                E0101_UNEXPECTED_TOKEN,
                                format!(
                                    "expected identifier after `::`, found {}",
                                    cur.kind.description()
                                ),
                                cur.span,
                            )
                            .with_expected("identifier")
                            .with_actual(cur.kind.description());
                        self.diagnostics.push(diag);
                        return Err(());
                    }
                }
            } else if self.eat(&TokenKind::Dot) {
                let cur = self.current().clone();
                match cur.kind {
                    TokenKind::LowerIdent(field) | TokenKind::UpperIdent(field) => {
                        self.advance();
                        if self.at(&TokenKind::ColonColon) {
                            let diag = self
                .error(
                  E0109_FORBIDDEN_CONSTRUCT,
                  format!("qualified dot-call `expr.{field}::...` is not allowed in gobln"),
                  expr.span.merge(self.current().span),
                )
                .with_expected(format!("`expr.({field}::fn)(args)` or `{field}::fn(expr, args)`"))
                .with_actual(format!("`.{field}::`"))
                .with_hint(format!(
                  "Use `expr.({field}::fn)(args)` or `{field}::fn(expr, args)`."
                ));
                            self.diagnostics.push(diag);
                            return Err(());
                        }
                        let span = expr.span.merge(cur.span);
                        expr = Expr {
                            kind: ExprKind::FieldAccess {
                                base: Box::new(expr),
                                field,
                            },
                            span,
                        };
                    }
                    TokenKind::LParen => {
                        let lp = self.advance().span;
                        let path_expr = self.parse_expr()?;
                        if matches!(path_expr.kind, ExprKind::FieldAccess { .. }) {
                            let diag = self
                .error(
                  E0109_FORBIDDEN_CONSTRUCT,
                  "`.` separator in parenthesized dot-call `expr.(...)` is not allowed; use `::`",
                  lp.merge(path_expr.span),
                )
                .with_expected("`::`-qualified function path like `math::gcd` or `string::parse`")
                .with_hint("use '::' for module, type, and enum paths");
                            self.diagnostics.push(diag);
                            return Err(());
                        }
                        if !Self::is_static_path(&path_expr) {
                            let diag = self
                .error(
                  E0101_UNEXPECTED_TOKEN,
                  "parenthesized dot-call `expr.(...)` requires a function or module-qualified path",
                  lp.merge(path_expr.span),
                )
                .with_expected("qualified function path like `math::gcd` or `string::parse`")
                .with_hint("Use `expr.(mod::fn)(args)` for qualified dot-calls.");
                            self.diagnostics.push(diag);
                            return Err(());
                        }
                        self.expect(&TokenKind::RParen)?;
                        let mut type_args = Vec::new();
                        if self.is_generic_call_start() {
                            let lb = self.expect(&TokenKind::LBracket)?.span;
                            if self.at(&TokenKind::RBracket) {
                                let rb = self.advance().span;
                                let diag = self
                                    .error(
                                        E0101_UNEXPECTED_TOKEN,
                                        "explicit type argument list `[]` cannot be empty",
                                        lb.merge(rb),
                                    )
                                    .with_expected("at least one type argument");
                                self.diagnostics.push(diag);
                                return Err(());
                            }
                            while !self.at(&TokenKind::RBracket) && !self.at(&TokenKind::Eof) {
                                type_args.push(self.parse_type_expr()?);
                                if !self.eat(&TokenKind::Comma) {
                                    break;
                                }
                            }
                            self.expect(&TokenKind::RBracket)?;
                        } else if self.at(&TokenKind::LBracket)
                            && self.looks_like_non_call_type_args()
                        {
                            let lb = self.current().span;
                            let diag = self
                .error(
                  E0101_UNEXPECTED_TOKEN,
                  "postfix type arguments `[...]` must be followed by a call `(...)`",
                  lb,
                )
                .with_expected("`(` after type arguments");
                            self.diagnostics.push(diag);
                            return Err(());
                        }
                        if !self.eat(&TokenKind::LParen) {
                            let bad_tok = self.current().clone();
                            let diag = self
                .error(
                  E0101_UNEXPECTED_TOKEN,
                  format!(
                    "parenthesized dot-call `expr.(mod::fn)` must be followed by `(args)`, found {}",
                    bad_tok.kind.description()
                  ),
                  bad_tok.span,
                )
                .with_expected("`(`")
                .with_actual(bad_tok.kind.description());
                            self.diagnostics.push(diag);
                            return Err(());
                        }
                        let (mut rest_args, mut rest_labels) = self.parse_call_args()?;
                        let end = self.expect(&TokenKind::RParen)?.span;
                        let span = expr.span.merge(end);
                        let mut args = Vec::with_capacity(rest_args.len() + 1);
                        args.push(expr);
                        args.append(&mut rest_args);
                        let mut arg_labels = Vec::with_capacity(rest_labels.len() + 1);
                        arg_labels.push(None);
                        arg_labels.append(&mut rest_labels);
                        expr = Expr {
                            kind: ExprKind::Call {
                                callee: Box::new(path_expr),
                                type_args,
                                args,
                                arg_labels,
                            },
                            span,
                        };
                    }
                    TokenKind::IntLit(idx, None) => {
                        self.advance();
                        let span = expr.span.merge(cur.span);
                        expr = Expr {
                            kind: ExprKind::TupleIndex {
                                base: Box::new(expr),
                                index: idx as usize,
                            },
                            span,
                        };
                    }
                    _ => {
                        let diag = self
                            .error(
                                E0101_UNEXPECTED_TOKEN,
                                format!(
                                    "expected field name or tuple index after `.`, found {}",
                                    cur.kind.description()
                                ),
                                cur.span,
                            )
                            .with_expected("field name or integer tuple index")
                            .with_actual(cur.kind.description());
                        self.diagnostics.push(diag);
                        return Err(());
                    }
                }
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_call_args(&mut self) -> Result<(Vec<Expr>, Vec<Option<(String, Span)>>), ()> {
        let mut args = Vec::new();
        let mut labels = Vec::new();
        while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
            let label = if let TokenKind::LowerIdent(lbl) = self.current().kind.clone()
                && *self.peek_kind(1) == TokenKind::Colon
            {
                let lspan = self.advance().span;
                self.advance(); // consume `:`
                Some((lbl, lspan))
            } else {
                None
            };
            let arg = self.parse_expr()?;
            args.push(arg);
            labels.push(label);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        Ok((args, labels))
    }

    fn parse_primary(&mut self) -> Result<Expr, ()> {
        let cur = self.current().clone();
        match cur.kind {
            TokenKind::Trait => {
                let sp = self.advance().span;
                let diag = self
          .error(
            E0109_FORBIDDEN_CONSTRUCT,
            "forbidden construct `trait` is not allowed in gobln",
            sp,
          )
          .with_hint(
            "User-defined `trait` declarations are not supported in gobln. Use `derive(...)` or `impl <BuiltinTrait> for <Type>` for the closed built-in traits (`Eq`, `Ord`, `Hash`, `Show`, `Numeric`, `Parse`, `ParseRadix`, `AsPath`, `Float`, `Signed`).",
          );
                self.diagnostics.push(diag);
                Err(())
            }
            TokenKind::For => {
                self.advance();
                let diag = self
          .error(
            E0109_FORBIDDEN_CONSTRUCT,
            "`for` loops are forbidden in gobln",
            cur.span,
          )
          .with_hint(
            "Use bounded traversals (`collect`, `each`, `eachb`, `fold`, `foldb`, `scan`, `scanb`) instead. `for` is only allowed in `impl <BuiltinTrait> for <Type>`.",
          );
                self.diagnostics.push(diag);
                Err(())
            }
            TokenKind::Dot if matches!(self.peek_kind(1), TokenKind::IntLit(_, _)) => {
                self.advance();
                let num = self.advance();
                let diag = self
          .error(
            E0103_INVALID_LITERAL,
            "float literal must have digits on both sides of `.` (leading `.` is forbidden)",
            cur.span.merge(num.span),
          )
          .with_hint("Write `0.5` instead of `.5`.");
                self.diagnostics.push(diag);
                Err(())
            }
            TokenKind::IntLit(v, suf) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::IntLit(v, suf),
                    span: cur.span,
                })
            }
            TokenKind::FloatLit(v, suf) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::FloatLit(v, suf),
                    span: cur.span,
                })
            }
            TokenKind::CharLit(c) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::CharLit(c),
                    span: cur.span,
                })
            }
            TokenKind::ByteLit(b) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::IntLit(b as u64, Some(PrimType::U8)),
                    span: cur.span,
                })
            }
            TokenKind::True => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::BoolLit(true),
                    span: cur.span,
                })
            }
            TokenKind::False => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::BoolLit(false),
                    span: cur.span,
                })
            }
            TokenKind::StringLit(s) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::StringLit(s),
                    span: cur.span,
                })
            }
            TokenKind::InterpString(raw_parts) => {
                self.advance();
                let mut parts = Vec::with_capacity(raw_parts.len());
                for part in raw_parts {
                    match part {
                        RawStringPart::Literal(lit) => parts.push(InterpPart::Literal(lit)),
                        RawStringPart::ExprSource { src, span } => {
                            let (sub_tokens, lex_diags) =
                                Lexer::with_offset(self.file, &src, span.start, self.line_index)
                                    .tokenize();
                            self.diagnostics.extend(lex_diags);
                            let mut sub_parser = Parser {
                                file: self.file,
                                tokens: sub_tokens,
                                pos: 0,
                                line_index: self.line_index,
                                ast_path: self.ast_path.clone(),
                                diagnostics: Vec::new(),
                                synth_param_counter: self.synth_param_counter,
                                allow_builtin: self.allow_builtin,
                            };
                            match sub_parser.parse_expr() {
                                Ok(expr) => {
                                    if !sub_parser.at(&TokenKind::Eof) {
                                        let extra = sub_parser.current().clone();
                                        let diag = sub_parser.error(
                      E0101_UNEXPECTED_TOKEN,
                      format!(
                        "unexpected trailing token {} inside string interpolation",
                        extra.kind.description()
                      ),
                      extra.span,
                    );
                                        sub_parser.diagnostics.push(diag);
                                    }
                                    self.diagnostics.extend(sub_parser.diagnostics);
                                    parts.push(InterpPart::Expr(expr));
                                }
                                Err(()) => {
                                    self.diagnostics.extend(sub_parser.diagnostics);
                                    return Err(());
                                }
                            }
                        }
                    }
                }
                Ok(Expr {
                    kind: ExprKind::StringInterp(parts),
                    span: cur.span,
                })
            }
            TokenKind::Hole(name) => {
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Hole(name),
                    span: cur.span,
                })
            }
            TokenKind::LowerIdent(name) => {
                if name == "convert" && *self.peek_kind(1) == TokenKind::LBracket {
                    self.advance();
                    self.expect(&TokenKind::LBracket)?;
                    let _target = self.parse_type_expr()?;
                    self.expect(&TokenKind::RBracket)?;
                    self.expect(&TokenKind::LParen)?;
                    if !self.at(&TokenKind::RParen) {
                        let _ = self.parse_expr()?;
                    }
                    let end = self.expect(&TokenKind::RParen)?.span;
                    let diag = self
            .error(
              E0109_FORBIDDEN_CONSTRUCT,
              "`convert[T](expr)` has been removed in favor of explicit `bitcast[T](expr)` and `retag[T](expr)`",
              cur.span.merge(end),
            )
            .with_expected("`bitcast[T](expr)` or `retag[T](expr)`")
            .with_actual("`convert[T](...)`")
            .with_hint(
              "Use `bitcast[T](expr)` for same-bit-width primitive reinterpretation (e.g. `f32 <-> u32`, `i64 <-> u64`) or `retag[T](expr)` for zero-cost nominal/phantom type retagging.",
            );
                    self.diagnostics.push(diag);
                    return Err(());
                }
                let conv_kind = match name.as_str() {
                    "bitcast" => Some(ConvKind::Bitcast),
                    "retag" => Some(ConvKind::Retag),
                    "widen" => Some(ConvKind::Widen),
                    "narrow" => Some(ConvKind::Narrow),
                    _ => None,
                };
                if let Some(kind) = conv_kind
                    && *self.peek_kind(1) == TokenKind::LBracket
                {
                    self.advance();
                    self.expect(&TokenKind::LBracket)?;
                    let target = self.parse_type_expr()?;
                    self.expect(&TokenKind::RBracket)?;
                    self.expect(&TokenKind::LParen)?;
                    if self.at(&TokenKind::RParen) {
                        let end = self.advance().span;
                        // Zero-argument conversion form (for dot-call desugaring): `x.bitcast[u64]()` / `id.retag[Id[Admin]]()`.
                        return Ok(Expr {
                            kind: ExprKind::Call {
                                callee: Box::new(Expr {
                                    kind: ExprKind::Var(name),
                                    span: cur.span,
                                }),
                                type_args: vec![target],
                                args: Vec::new(),
                                arg_labels: Vec::new(),
                            },
                            span: cur.span.merge(end),
                        });
                    }
                    let inner = self.parse_expr()?;
                    let end = self.expect(&TokenKind::RParen)?.span;
                    return Ok(Expr {
                        kind: ExprKind::Conv {
                            kind,
                            target,
                            expr: Box::new(inner),
                        },
                        span: cur.span.merge(end),
                    });
                }
                self.advance();
                Ok(Expr {
                    kind: ExprKind::Var(name),
                    span: cur.span,
                })
            }
            TokenKind::UpperIdent(name) => {
                self.advance();
                if self.eat(&TokenKind::ColonColon) {
                    let next = self.current().clone();
                    match next.kind {
                        TokenKind::UpperIdent(variant_name) => {
                            self.advance();
                            if self.at(&TokenKind::LBrace)
                                && matches!(self.peek_kind(1), TokenKind::LowerIdent(_))
                                && *self.peek_kind(2) == TokenKind::Colon
                            {
                                let bspan = self.current().span;
                                let diag = self
                  .error(
                    E0109_FORBIDDEN_CONSTRUCT,
                    format!("brace variant literal `{name}::{variant_name} {{ ... }}` is forbidden"),
                    cur.span.merge(bspan),
                  )
                  .with_expected(format!("`{name}::{variant_name}(...)`"))
                  .with_actual(format!("{name}::{variant_name} {{ ... }}"))
                  .with_hint(format!(
                    "`{{ ... }}` is reserved for code blocks. Construct `{name}::{variant_name}` with parentheses, e.g. `{name}::{variant_name}(a, b)` or `{name}::{variant_name}(x: a, y: b)`."
                  ));
                                self.diagnostics.push(diag);
                                return Err(());
                            }
                            let mut args = Vec::new();
                            let mut arg_labels = Vec::new();
                            let mut end = next.span;
                            if self.eat(&TokenKind::LParen) {
                                let (parsed_args, parsed_labels) = self.parse_call_args()?;
                                args = parsed_args;
                                arg_labels = parsed_labels;
                                end = self.expect(&TokenKind::RParen)?.span;
                            }
                            Ok(Expr {
                                kind: ExprKind::EnumCtor {
                                    enum_name: name,
                                    variant_name,
                                    args,
                                    arg_labels,
                                },
                                span: cur.span.merge(end),
                            })
                        }
                        TokenKind::LowerIdent(func_name) => {
                            self.advance();
                            Ok(Expr {
                                kind: ExprKind::Var(format!("{name}::{func_name}")),
                                span: cur.span.merge(next.span),
                            })
                        }
                        _ => {
                            let diag = self
                .error(
                  E0101_UNEXPECTED_TOKEN,
                  format!(
                    "expected variant (`PascalCase`) or function (`snake_case`) after `{name}::`, found {}",
                    next.kind.description()
                  ),
                  next.span,
                )
                .with_expected("PascalCase variant or snake_case function")
                .with_actual(next.kind.description());
                            self.diagnostics.push(diag);
                            Err(())
                        }
                    }
                } else if (name == "Ok" || name == "Err") && self.eat(&TokenKind::LParen) {
                    let (args, arg_labels) = self.parse_call_args()?;
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Ok(Expr {
                        kind: ExprKind::EnumCtor {
                            enum_name: "Result".to_string(),
                            variant_name: name,
                            args,
                            arg_labels,
                        },
                        span: cur.span.merge(end),
                    })
                } else if (name == "Continue" || name == "Stop") && self.eat(&TokenKind::LParen) {
                    let (args, arg_labels) = self.parse_call_args()?;
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Ok(Expr {
                        kind: ExprKind::EnumCtor {
                            enum_name: "Step".to_string(),
                            variant_name: name,
                            args,
                            arg_labels,
                        },
                        span: cur.span.merge(end),
                    })
                } else if name == "Some" && self.eat(&TokenKind::LParen) {
                    let (args, arg_labels) = self.parse_call_args()?;
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Ok(Expr {
                        kind: ExprKind::EnumCtor {
                            enum_name: "Option".to_string(),
                            variant_name: "Some".to_string(),
                            args,
                            arg_labels,
                        },
                        span: cur.span.merge(end),
                    })
                } else if name == "None"
                    && !self.at(&TokenKind::LParen)
                    && !self.at(&TokenKind::LBrace)
                {
                    Ok(Expr {
                        kind: ExprKind::EnumCtor {
                            enum_name: "Option".to_string(),
                            variant_name: "None".to_string(),
                            args: Vec::new(),
                            arg_labels: Vec::new(),
                        },
                        span: cur.span,
                    })
                } else if self.at(&TokenKind::LParen) || self.at(&TokenKind::LBracket) {
                    let mut type_args = Vec::new();
                    if self.at(&TokenKind::LBracket) {
                        let lb = self.expect(&TokenKind::LBracket)?.span;
                        if self.at(&TokenKind::RBracket) {
                            let rb = self.advance().span;
                            let diag = self
                .error(
                  E0101_UNEXPECTED_TOKEN,
                  "explicit type argument list `[]` cannot be empty",
                  lb.merge(rb),
                )
                .with_expected("at least one type argument")
                .with_hint(format!("Either omit `[]` or specify type arguments, e.g. `{name}[i64](...)`."));
                            self.diagnostics.push(diag);
                            return Err(());
                        }
                        while !self.at(&TokenKind::RBracket) && !self.at(&TokenKind::Eof) {
                            type_args.push(self.parse_type_expr()?);
                            if !self.eat(&TokenKind::Comma) {
                                break;
                            }
                        }
                        self.expect(&TokenKind::RBracket)?;
                    }
                    if self.at(&TokenKind::LBrace) {
                        let bspan = self.current().span;
                        let diag = self
              .error(
                E0109_FORBIDDEN_CONSTRUCT,
                format!("brace struct literal `{name} {{ ... }}` is forbidden"),
                cur.span.merge(bspan),
              )
              .with_expected(format!("`{name}(...)` or `{name}(field: val, ...)`"))
              .with_actual(format!("{name} {{ ... }}"))
              .with_hint(format!(
                "`{{ ... }}` is reserved for code blocks. Construct `{name}` with parentheses, e.g. `{name}(a, b)` or `{name}(x: a, y: b)`."
              ));
                        self.diagnostics.push(diag);
                        return Err(());
                    }
                    self.expect(&TokenKind::LParen)?;
                    let (args, arg_labels) = self.parse_call_args()?;
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Ok(Expr {
                        kind: ExprKind::TypeCtor {
                            type_name: name,
                            type_args,
                            args,
                            arg_labels,
                        },
                        span: cur.span.merge(end),
                    })
                } else if self.at(&TokenKind::LBrace) {
                    let bspan = self.current().span;
                    let diag = self
            .error(
              E0109_FORBIDDEN_CONSTRUCT,
              format!("brace struct literal `{name} {{ ... }}` is forbidden"),
              cur.span.merge(bspan),
            )
            .with_expected(format!("`{name}(...)` or `{name}(field: val, ...)`"))
            .with_actual(format!("{name} {{ ... }}"))
            .with_hint(format!(
              "`{{ ... }}` is reserved for code blocks. Construct `{name}` with parentheses, e.g. `{name}(a, b)` or `{name}(x: a, y: b)`."
            ));
                    self.diagnostics.push(diag);
                    Err(())
                } else {
                    Ok(Expr {
                        kind: ExprKind::Var(name),
                        span: cur.span,
                    })
                }
            }
            TokenKind::LBracket => {
                self.advance();
                let mut elems = Vec::new();
                while !self.at(&TokenKind::RBracket) && !self.at(&TokenKind::Eof) {
                    elems.push(self.parse_expr()?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let end = self.expect(&TokenKind::RBracket)?.span;
                Ok(Expr {
                    kind: ExprKind::ArrayLit(elems),
                    span: cur.span.merge(end),
                })
            }
            TokenKind::LParen => {
                self.advance();
                if self.at(&TokenKind::RParen) {
                    let end = self.advance().span;
                    return Ok(Expr {
                        kind: ExprKind::UnitLit,
                        span: cur.span.merge(end),
                    });
                }
                if let TokenKind::LowerIdent(lbl) = self.current().kind.clone()
                    && *self.peek_kind(1) == TokenKind::Colon
                {
                    let lspan = self.current().span;
                    let diag = self
            .error(
              E0109_FORBIDDEN_CONSTRUCT,
              format!("anonymous named tuple `({lbl}: ...)` is forbidden in gobln"),
              cur.span.merge(lspan),
            )
            .with_expected("positional tuple `(a, b)` or nominal constructor `Type(field: val, ...)`")
            .with_actual(format!("({lbl}: ...)"))
            .with_hint(
              "Use a nominal `type` constructor such as `Point(x: 1, y: 2)` or an unlabeled positional tuple `(1, 2)`.",
            );
                    self.diagnostics.push(diag);
                    return Err(());
                }
                let first = self.parse_expr()?;
                if self.eat(&TokenKind::Comma) {
                    let mut elems = vec![first];
                    while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                        elems.push(self.parse_expr()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Ok(Expr {
                        kind: ExprKind::Tuple(elems),
                        span: cur.span.merge(end),
                    })
                } else {
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Ok(Expr {
                        kind: first.kind,
                        span: cur.span.merge(end),
                    })
                }
            }
            TokenKind::PipePipe => {
                self.advance();
                let lam = self.parse_pipe_lambda(cur.span, true)?;
                let span = lam.span;
                Ok(Expr {
                    kind: ExprKind::Lambda(lam),
                    span,
                })
            }
            TokenKind::Pipe => {
                self.advance();
                let lam = self.parse_pipe_lambda(cur.span, false)?;
                let span = lam.span;
                Ok(Expr {
                    kind: ExprKind::Lambda(lam),
                    span,
                })
            }
            TokenKind::If => self.parse_if_expr(),
            TokenKind::Match => self.parse_match_expr(),
            TokenKind::Handle => self.parse_handle_expr(),
            TokenKind::Return => {
                let rspan = self.advance().span;
                let is_bare = matches!(
                    self.peek_kind(0),
                    TokenKind::Semi
                        | TokenKind::RBrace
                        | TokenKind::RParen
                        | TokenKind::Comma
                        | TokenKind::RBracket
                        | TokenKind::Arrow
                        | TokenKind::Eof
                );
                if is_bare {
                    Ok(Expr {
                        kind: ExprKind::Return(None),
                        span: rspan,
                    })
                } else {
                    let val = self.parse_expr()?;
                    let span = rspan.merge(val.span);
                    Ok(Expr {
                        kind: ExprKind::Return(Some(Box::new(val))),
                        span,
                    })
                }
            }
            TokenKind::LBrace => {
                if self.is_legacy_arrow_lambda_block() {
                    let diag = self
            .error(
              E0109_FORBIDDEN_CONSTRUCT,
              "legacy arrow lambda syntax `{ x -> ... }` is forbidden in gobln",
              cur.span,
            )
            .with_expected("Rust-style lambda `|x| { ... }` or `|x| expr`")
            .with_actual("`{ ... -> ... }`")
            .with_hint("Use Rust-style closure syntax `|x| expr`, `|acc, x| { ... }`, or `|| { ... }`.");
                    self.diagnostics.push(diag);
                    return Err(());
                }
                let block = self.parse_block()?;
                let span = block.span;
                Ok(Expr {
                    kind: ExprKind::Block(block),
                    span,
                })
            }
            _ => {
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        format!("expected expression, found {}", cur.kind.description()),
                        cur.span,
                    )
                    .with_expected("expression")
                    .with_actual(cur.kind.description());
                self.diagnostics.push(diag);
                Err(())
            }
        }
    }

    fn parse_if_expr(&mut self) -> Result<Expr, ()> {
        let start = self.expect(&TokenKind::If)?.span;
        self.ast_path.push("if".to_string());
        let res = (|| {
            let cond = self.parse_expr()?;
            let then_branch = self.parse_block()?;
            let else_branch = if self.eat(&TokenKind::Else) {
                if self.at(&TokenKind::If) {
                    self.parse_if_expr()?
                } else {
                    let b = self.parse_block()?;
                    let bspan = b.span;
                    Expr {
                        kind: ExprKind::Block(b),
                        span: bspan,
                    }
                }
            } else {
                let bspan = then_branch.span;
                Expr {
                    kind: ExprKind::Block(Block {
                        stmts: Vec::new(),
                        tail: None,
                        span: bspan,
                    }),
                    span: bspan,
                }
            };
            let span = start.merge(else_branch.span);
            Ok(Expr {
                kind: ExprKind::If {
                    cond: Box::new(cond),
                    then_branch,
                    else_branch: Box::new(else_branch),
                },
                span,
            })
        })();
        self.ast_path.pop();
        res
    }

    fn parse_match_expr(&mut self) -> Result<Expr, ()> {
        let start = self.expect(&TokenKind::Match)?.span;
        self.ast_path.push("match".to_string());
        let res = (|| {
            let scrutinee = self.parse_expr()?;
            self.expect(&TokenKind::LBrace)?;
            let mut arms = Vec::new();
            while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
                let pattern = self.parse_pattern()?;
                let guard = if self.eat(&TokenKind::If) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                if self.at(&TokenKind::FatArrow) {
                    let bad = self.advance();
                    let diag = self
                        .error(
                            E0101_UNEXPECTED_TOKEN,
                            "expected `->` in match arm, found `=>`",
                            bad.span,
                        )
                        .with_expected("`->`")
                        .with_actual("`=>`")
                        .with_hint("Match arms use `->` instead of `=>`.");
                    self.diagnostics.push(diag);
                    return Err(());
                }
                self.expect(&TokenKind::Arrow)?;
                let body = self.parse_expr()?;
                let span = pattern.span.merge(body.span);
                arms.push(MatchArm {
                    pattern,
                    guard,
                    body,
                    span,
                });
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            let end = self.expect(&TokenKind::RBrace)?.span;
            Ok(Expr {
                kind: ExprKind::Match {
                    scrutinee: Box::new(scrutinee),
                    arms,
                },
                span: start.merge(end),
            })
        })();
        self.ast_path.pop();
        res
    }

    fn parse_handle_expr(&mut self) -> Result<Expr, ()> {
        let start = self.expect(&TokenKind::Handle)?.span;
        self.ast_path.push("handle".to_string());
        let res = (|| {
            let body = self.parse_expr()?;
            self.expect(&TokenKind::LBrace)?;
            let mut arms = Vec::new();
            while !self.at(&TokenKind::RBrace) && !self.at(&TokenKind::Eof) {
                let (effect_name, eff_span) = self.expect_upper_ident()?;
                let mut effect_args = Vec::new();
                if self.eat(&TokenKind::LBracket) {
                    while !self.at(&TokenKind::RBracket) && !self.at(&TokenKind::Eof) {
                        effect_args.push(self.parse_type_expr()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    self.expect(&TokenKind::RBracket)?;
                }
                if self.at(&TokenKind::Dot) {
                    let dspan = self.advance().span;
                    let diag = self
            .error(
              E0109_FORBIDDEN_CONSTRUCT,
              format!("`.` separator in `handle` arm `{effect_name}.` is not allowed; use `::`"),
              eff_span.merge(dspan),
            )
            .with_expected("`::`")
            .with_actual("`.`")
            .with_hint("use '::' for module, type, and enum paths");
                    self.diagnostics.push(diag);
                    return Err(());
                }
                self.expect(&TokenKind::ColonColon)?;
                let (op_name, _) = self.expect_lower_ident()?;
                self.expect(&TokenKind::LParen)?;
                let mut params = Vec::new();
                while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                    let pname = if self.at(&TokenKind::Underscore) {
                        self.advance();
                        "_".to_string()
                    } else {
                        self.expect_lower_ident()?.0
                    };
                    params.push(pname);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RParen)?;
                self.expect(&TokenKind::Arrow)?;
                let arm_body = self.parse_expr()?;
                let arm_span = eff_span.merge(arm_body.span);
                let ended_with_block = matches!(arm_body.kind, ExprKind::Block(_));
                arms.push(HandleArm {
                    effect_name,
                    effect_args,
                    op_name,
                    params,
                    body: arm_body,
                    span: arm_span,
                });
                if !self.eat(&TokenKind::Comma) && !ended_with_block {
                    break;
                }
            }
            let end = self.expect(&TokenKind::RBrace)?.span;
            Ok(Expr {
                kind: ExprKind::Handle {
                    body: Box::new(body),
                    arms,
                },
                span: start.merge(end),
            })
        })();
        self.ast_path.pop();
        res
    }

    #[inline(never)]
    fn parse_qualified_lower_pattern(&mut self, first: String, start: Span) -> Result<Pattern, ()> {
        let mut segments = vec![first];
        let mut last_span = start;
        while self.eat(&TokenKind::ColonColon) {
            let next = self.current().clone();
            match next.kind {
                TokenKind::LowerIdent(seg) => {
                    segments.push(seg);
                    last_span = next.span;
                    self.advance();
                }
                TokenKind::UpperIdent(seg) => {
                    segments.push(seg);
                    last_span = next.span;
                    self.advance();
                }
                _ => {
                    let diag = self
                        .error(
                            E0101_UNEXPECTED_TOKEN,
                            format!(
                                "expected identifier after `::` in pattern, found {}",
                                next.kind.description()
                            ),
                            next.span,
                        )
                        .with_expected("module segment or `PascalCase` enum variant")
                        .with_actual(next.kind.description());
                    self.diagnostics.push(diag);
                    return Err(());
                }
            }
        }
        let last = segments
            .pop()
            .expect("qualified pattern has at least 2 segments");
        if !last.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
            let full = format!("{}::{last}", segments.join("::"));
            let diag = self
        .error(
          E0101_UNEXPECTED_TOKEN,
          format!("expected a `PascalCase` enum variant at the end of pattern path `{full}`"),
          last_span,
        )
        .with_expected("`PascalCase` enum variant")
        .with_actual(format!("`{last}`"))
        .with_hint(format!(
          "Match patterns must end with an enum variant name, e.g. `{}::EnumName::Variant`.",
          segments.join("::")
        ));
            self.diagnostics.push(diag);
            return Err(());
        }
        let mut args = Vec::new();
        let mut end = last_span;
        if self.eat(&TokenKind::LParen) {
            while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                args.push(self.parse_pattern()?);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            end = self.expect(&TokenKind::RParen)?.span;
        }
        Ok(Pattern {
            kind: PatternKind::Enum {
                enum_name: segments.join("::"),
                variant_name: last,
                args,
            },
            span: start.merge(end),
        })
    }

    fn parse_pattern(&mut self) -> Result<Pattern, ()> {
        let cur = self.current().clone();
        match cur.kind {
            TokenKind::Underscore => {
                self.advance();
                Ok(Pattern {
                    kind: PatternKind::Wildcard,
                    span: cur.span,
                })
            }
            TokenKind::LowerIdent(name) => {
                self.advance();
                if self.at(&TokenKind::ColonColon) {
                    return self.parse_qualified_lower_pattern(name, cur.span);
                }
                Ok(Pattern {
                    kind: PatternKind::Var(name),
                    span: cur.span,
                })
            }
            TokenKind::IntLit(v, _) => {
                self.advance();
                Ok(Pattern {
                    kind: PatternKind::IntLit(v as i64),
                    span: cur.span,
                })
            }
            TokenKind::CharLit(c) => {
                self.advance();
                Ok(Pattern {
                    kind: PatternKind::CharLit(c),
                    span: cur.span,
                })
            }
            TokenKind::ByteLit(b) => {
                self.advance();
                Ok(Pattern {
                    kind: PatternKind::IntLit(b as i64),
                    span: cur.span,
                })
            }
            TokenKind::Minus => {
                self.advance();
                let next = self.current().clone();
                match next.kind {
                    TokenKind::IntLit(v, _) => {
                        self.advance();
                        Ok(Pattern {
                            kind: PatternKind::IntLit((v as i64).wrapping_neg()),
                            span: cur.span.merge(next.span),
                        })
                    }
                    _ => {
                        let diag = self
                            .error(
                                E0101_UNEXPECTED_TOKEN,
                                format!(
                                    "expected integer literal after `-` in pattern, found {}",
                                    next.kind.description()
                                ),
                                next.span,
                            )
                            .with_expected("integer literal")
                            .with_actual(next.kind.description());
                        self.diagnostics.push(diag);
                        Err(())
                    }
                }
            }
            TokenKind::True => {
                self.advance();
                Ok(Pattern {
                    kind: PatternKind::BoolLit(true),
                    span: cur.span,
                })
            }
            TokenKind::False => {
                self.advance();
                Ok(Pattern {
                    kind: PatternKind::BoolLit(false),
                    span: cur.span,
                })
            }
            TokenKind::StringLit(s) => {
                self.advance();
                Ok(Pattern {
                    kind: PatternKind::StringLit(s),
                    span: cur.span,
                })
            }
            TokenKind::LParen => {
                self.advance();
                if self.at(&TokenKind::RParen) {
                    let end = self.advance().span;
                    return Ok(Pattern {
                        kind: PatternKind::Unit,
                        span: cur.span.merge(end),
                    });
                }
                let first = self.parse_pattern()?;
                if self.at(&TokenKind::Colon) {
                    let colon_span = self.advance().span;
                    let _ = self.parse_type_expr();
                    let diag = self
            .error(
              E0109_FORBIDDEN_CONSTRUCT,
              "per-element type annotations inside tuple patterns are not allowed",
              first.span.merge(colon_span),
            )
            .with_expected("single type annotation outside tuple pattern, e.g. `(x1, y1): (f64, f64)`")
            .with_actual("type annotation inside tuple pattern")
            .with_hint("Move the type annotation outside the tuple pattern: `(a, b): (T, U)`.");
                    self.diagnostics.push(diag);
                }
                if self.eat(&TokenKind::Comma) {
                    let mut pats = vec![first];
                    while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                        let elem = self.parse_pattern()?;
                        if self.at(&TokenKind::Colon) {
                            let colon_span = self.advance().span;
                            let _ = self.parse_type_expr();
                            let diag = self
                .error(
                  E0109_FORBIDDEN_CONSTRUCT,
                  "per-element type annotations inside tuple patterns are not allowed",
                  elem.span.merge(colon_span),
                )
                .with_expected("single type annotation outside tuple pattern, e.g. `(x1, y1): (f64, f64)`")
                .with_actual("type annotation inside tuple pattern")
                .with_hint("Move the type annotation outside the tuple pattern: `(a, b): (T, U)`.");
                            self.diagnostics.push(diag);
                        }
                        pats.push(elem);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Ok(Pattern {
                        kind: PatternKind::Tuple(pats),
                        span: cur.span.merge(end),
                    })
                } else {
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Ok(Pattern {
                        kind: first.kind,
                        span: cur.span.merge(end),
                    })
                }
            }
            TokenKind::UpperIdent(name) => {
                self.advance();
                if self.at(&TokenKind::Dot) {
                    let dspan = self.advance().span;
                    let diag = self
                        .error(
                            E0109_FORBIDDEN_CONSTRUCT,
                            format!(
                                "`.` separator in enum pattern `{name}.` is not allowed; use `::`"
                            ),
                            cur.span.merge(dspan),
                        )
                        .with_expected("`::`")
                        .with_actual("`.`")
                        .with_hint("use '::' for module, type, and enum paths");
                    self.diagnostics.push(diag);
                    return Err(());
                }
                if self.eat(&TokenKind::ColonColon) {
                    let (variant_name, vspan) = self.expect_upper_ident()?;
                    let mut args = Vec::new();
                    let mut end = vspan;
                    if self.eat(&TokenKind::LParen) {
                        while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                            args.push(self.parse_pattern()?);
                            if !self.eat(&TokenKind::Comma) {
                                break;
                            }
                        }
                        end = self.expect(&TokenKind::RParen)?.span;
                    }
                    Ok(Pattern {
                        kind: PatternKind::Enum {
                            enum_name: name,
                            variant_name,
                            args,
                        },
                        span: cur.span.merge(end),
                    })
                } else if (name == "Ok" || name == "Err") && self.eat(&TokenKind::LParen) {
                    let mut args = Vec::new();
                    while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                        args.push(self.parse_pattern()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Ok(Pattern {
                        kind: PatternKind::Enum {
                            enum_name: "Result".to_string(),
                            variant_name: name,
                            args,
                        },
                        span: cur.span.merge(end),
                    })
                } else if (name == "Continue" || name == "Stop") && self.eat(&TokenKind::LParen) {
                    let mut args = Vec::new();
                    while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                        args.push(self.parse_pattern()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Ok(Pattern {
                        kind: PatternKind::Enum {
                            enum_name: "Step".to_string(),
                            variant_name: name,
                            args,
                        },
                        span: cur.span.merge(end),
                    })
                } else if name == "Some" && self.eat(&TokenKind::LParen) {
                    let mut args = Vec::new();
                    while !self.at(&TokenKind::RParen) && !self.at(&TokenKind::Eof) {
                        args.push(self.parse_pattern()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let end = self.expect(&TokenKind::RParen)?.span;
                    Ok(Pattern {
                        kind: PatternKind::Enum {
                            enum_name: "Option".to_string(),
                            variant_name: "Some".to_string(),
                            args,
                        },
                        span: cur.span.merge(end),
                    })
                } else if self.at(&TokenKind::LBrace) || self.at(&TokenKind::LParen) {
                    let diag = self
            .error(
              E0109_FORBIDDEN_CONSTRUCT,
              format!("type-name pattern `{name}` is forbidden for records"),
              cur.span.merge(self.current().span),
            )
            .with_expected("tuple pattern `(a, b)` or enum variant pattern `Enum::Variant(...)`")
            .with_hint("Destructure nominal tuple records with anonymous tuple patterns, e.g. `(x, y)`.");
                    self.diagnostics.push(diag);
                    Err(())
                } else {
                    // Case-independent parsing: bare identifiers parse as `PatternKind::Var` and are
                    // resolved as unit variants vs shadowing errors vs bindings in `gobln-typeck`.
                    Ok(Pattern {
                        kind: PatternKind::Var(name),
                        span: cur.span,
                    })
                }
            }
            _ => {
                let diag = self
                    .error(
                        E0101_UNEXPECTED_TOKEN,
                        format!("expected pattern, found {}", cur.kind.description()),
                        cur.span,
                    )
                    .with_expected("pattern")
                    .with_actual(cur.kind.description());
                self.diagnostics.push(diag);
                Err(())
            }
        }
    }
}
