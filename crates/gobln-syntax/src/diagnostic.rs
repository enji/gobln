use serde::{Deserialize, Serialize};

use crate::span::{LineIndex, Span};

pub const E0101_UNEXPECTED_TOKEN: &str = "E0101_UNEXPECTED_TOKEN";
pub const E0102_UNTERMINATED_STRING: &str = "E0102_UNTERMINATED_STRING";
pub const E0103_INVALID_LITERAL: &str = "E0103_INVALID_LITERAL";
pub const E0104_TRAILING_BLOCK_REQUIRED: &str = "E0104_TRAILING_BLOCK_REQUIRED";
pub const E0105_MISSING_CALL_PARENS: &str = "E0105_MISSING_CALL_PARENS";
pub const E0106_INVALID_GUARD_CONTEXT: &str = "E0106_INVALID_GUARD_CONTEXT";
pub const E0107_CHAINED_COMPARISON: &str = "E0107_CHAINED_COMPARISON";
pub const E0108_UNTERMINATED_COMMENT: &str = "E0108_UNTERMINATED_COMMENT";
pub const E0109_FORBIDDEN_CONSTRUCT: &str = "E0109_FORBIDDEN_CONSTRUCT";
pub const E0110_EMPTY_EFFECT_CLAUSE: &str = "E0110_EMPTY_EFFECT_CLAUSE";
pub const E0111_NON_CANONICAL_UNIT_PARAM: &str = "E0111_NON_CANONICAL_UNIT_PARAM";
pub const E0112_MISPLACED_DOC_COMMENT: &str = "E0112_MISPLACED_DOC_COMMENT";
pub const E0113_MISPLACED_USE: &str = "E0113_MISPLACED_USE";
pub const E0114_NON_CANONICAL_UNIT_RETURN: &str = "E0114_NON_CANONICAL_UNIT_RETURN";
pub const E0115_REFUTABLE_PARAM_PATTERN: &str = "E0115_REFUTABLE_PARAM_PATTERN";

pub const E0201_EFFECT_MISMATCH: &str = "E0201_EFFECT_MISMATCH";
pub const E0202_TYPE_MISMATCH: &str = "E0202_TYPE_MISMATCH";
pub const E0203_UNDEFINED_SYMBOL: &str = "E0203_UNDEFINED_SYMBOL";
pub const E0204_DUPLICATE_DEFINITION: &str = "E0204_DUPLICATE_DEFINITION";
pub const E0205_NON_EXHAUSTIVE_MATCH: &str = "E0205_NON_EXHAUSTIVE_MATCH";
pub const E0206_ARITY_MISMATCH: &str = "E0206_ARITY_MISMATCH";
pub const E0207_INVALID_FIELD: &str = "E0207_INVALID_FIELD";
pub const E0208_INVALID_OPERATION: &str = "E0208_INVALID_OPERATION";
pub const E0209_INVALID_CONVERSION: &str = "E0209_INVALID_CONVERSION";
pub const E0210_UNHANDLED_EFFECT: &str = "E0210_UNHANDLED_EFFECT";
pub const E0211_INVALID_CONTINUATION: &str = "E0211_INVALID_CONTINUATION";
pub const E0212_NON_STRUCTURAL_RECURSION: &str = "E0212_NON_STRUCTURAL_RECURSION";
pub const E0213_INVALID_CONTRACT: &str = "E0213_INVALID_CONTRACT";
pub const E0214_INVALID_FFI: &str = "E0214_INVALID_FFI";
pub const E0215_ESCAPING_CLOSURE: &str = "E0215_ESCAPING_CLOSURE";

pub const E0303_UNSATISFIED_TRAIT_BOUND: &str = "E0303_UNSATISFIED_TRAIT_BOUND";
pub const E0304_ORPHAN_IMPL: &str = "E0304_ORPHAN_IMPL";
pub const E0305_NON_DERIVABLE_TRAIT: &str = "E0305_NON_DERIVABLE_TRAIT";
pub const E0306_BUILTIN_IMPL_TARGET: &str = "E0306_BUILTIN_IMPL_TARGET";

pub const E0501_TYPED_HOLE: &str = "E0501_TYPED_HOLE";

// Documentation & stdlib sync gates (`gob doc --check`, see `spec/docgen.md`).
pub const E0601_MISSING_DOC_COMMENT: &str = "E0601_MISSING_DOC_COMMENT";
pub const E0602_INVALID_DOC_SUMMARY: &str = "E0602_INVALID_DOC_SUMMARY";
pub const E0603_UNKNOWN_DOC_HEADING: &str = "E0603_UNKNOWN_DOC_HEADING";
pub const E0604_BUILTIN_STUB_MISMATCH: &str = "E0604_BUILTIN_STUB_MISMATCH";
pub const E0605_PRELUDE_MISMATCH: &str = "E0605_PRELUDE_MISMATCH";
pub const E0606_STALE_GENERATED_DOC: &str = "E0606_STALE_GENERATED_DOC";
pub const E0607_DOCTEST_FAILED: &str = "E0607_DOCTEST_FAILED";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticSpan {
    pub file: String,
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub error_code: String,
    pub message: String,
    pub span: DiagnosticSpan,
    pub ast_path: String,
    pub expected: Option<String>,
    pub actual: Option<String>,
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<String>,
}

impl Diagnostic {
    pub fn new(
        error_code: impl Into<String>,
        message: impl Into<String>,
        file: impl Into<String>,
        span: Span,
        line_index: &LineIndex,
        ast_path: impl Into<String>,
    ) -> Self {
        let (line, col) = line_index.line_col(span.start);
        Self {
            error_code: error_code.into(),
            message: message.into(),
            span: DiagnosticSpan {
                file: file.into(),
                start: span.start,
                end: span.end,
                line,
                col,
            },
            ast_path: ast_path.into(),
            expected: None,
            actual: None,
            hint: None,
            suggestions: Vec::new(),
        }
    }

    pub fn with_expected(mut self, expected: impl Into<String>) -> Self {
        self.expected = Some(expected.into());
        self
    }

    pub fn with_actual(mut self, actual: impl Into<String>) -> Self {
        self.actual = Some(actual.into());
        self
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_suggestions(mut self, suggestions: Vec<String>) -> Self {
        self.suggestions = suggestions;
        self
    }

    pub fn format_human(&self) -> String {
        let mut out = format!(
            "error[{}]: {}\n  --> {}:{}:{} (at {})\n",
            self.error_code,
            self.message,
            self.span.file,
            self.span.line,
            self.span.col,
            self.ast_path
        );
        if let (Some(exp), Some(act)) = (&self.expected, &self.actual) {
            out.push_str(&format!("  expected: {exp}\n  actual:   {act}\n"));
        } else if let Some(exp) = &self.expected {
            out.push_str(&format!("  expected: {exp}\n"));
        }
        if !self.suggestions.is_empty() {
            out.push_str(&format!("  suggestions: {}\n", self.suggestions.join(", ")));
        }
        if let Some(hint) = &self.hint {
            out.push_str(&format!("  hint: {hint}\n"));
        }
        out
    }
}

pub fn format_diagnostics_json(diagnostics: &[Diagnostic]) -> String {
    serde_json::to_string_pretty(diagnostics).unwrap_or_else(|_| "[]".to_string())
}
