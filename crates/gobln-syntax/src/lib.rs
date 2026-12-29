pub mod ast;
pub mod diagnostic;
pub mod lexer;
pub mod parser;
pub mod span;
pub mod stdlib;
pub mod token;

pub use diagnostic::{Diagnostic, DiagnosticSpan, format_diagnostics_json};
pub use parser::{parse_source, parse_stdlib_source};
pub use span::{LineIndex, Span};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::{
        E0101_UNEXPECTED_TOKEN, E0102_UNTERMINATED_STRING, E0103_INVALID_LITERAL,
        E0107_CHAINED_COMPARISON, E0109_FORBIDDEN_CONSTRUCT, E0110_EMPTY_EFFECT_CLAUSE,
        E0111_NON_CANONICAL_UNIT_PARAM, E0112_MISPLACED_DOC_COMMENT, E0113_MISPLACED_USE,
        E0114_NON_CANONICAL_UNIT_RETURN,
    };

    #[test]
    fn parses_shebang_use_defaults_dot_paths_ranges_and_pipeline() {
        let src = r#"#!/usr/bin/env -S gob run
      use std::collections::map::Map;
      use std::collections::vec::{collect, fold};
      use net::http::Client as HttpClient;

      type Point = (x: i64, y: i64) derive(Eq, Ord, Show);
      type OptSpec = (short: Option[char] = None, help: String = "");

      enum Command derive(Eq, Show) {
        Quit,
        Move(x: i64, y: i64),
        Echo(String),
      }

      fn step(cmd: Command) -> i64 with(Console, Failed[i32]) {
        let p: Point = (3, 4);
        let arr: Array[i64, 3] = [1, 2, 3];
        let r1 = 0..10;
        let r2 = 0..=10;
        let x = 5.add(3);
        let f = 0.5;
        match cmd {
          Command::Quit -> p.x + arr[0] + x,
          Command::Move(mx, my) -> mx + my,
          Command::Echo(_) -> 0,
        }
      }
    "#;
        let prog = parse_source("test.gob", src).expect("should parse cleanly");
        assert_eq!(prog.items.len(), 7);
    }

    #[test]
    fn rejects_forbidden_constructs_and_strict_literals() {
        let cases = [
            (
                "fn main() -> i64 { while true { 1 } }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            ("fn main() -> i64 { break }", E0109_FORBIDDEN_CONSTRUCT),
            ("fn main() -> i64 { continue }", E0109_FORBIDDEN_CONSTRUCT),
            ("use std.string;", E0109_FORBIDDEN_CONSTRUCT),
            ("use std::collections::vec.*;", E0109_FORBIDDEN_CONSTRUCT),
            (
                "fn main() -> i64 { range(0, 10) }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            ("type Point { x: i64, y: i64 }", E0109_FORBIDDEN_CONSTRUCT),
            (
                "enum Bad { Move { x: i64, y: i64 } }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            (
                "fn f() -> i64 { Point { x: 1, y: 2 } }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            (
                "fn f() -> i64 { Command::Move { x: 1, y: 2 } }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            (
                "fn f() -> i64 { let p = (x: 1, y: 2); 0 }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            ("fn f() -> i64 with() { 1 }", E0110_EMPTY_EFFECT_CLAUSE),
            (
                "fn f() -> i64 with { Console } { 1 }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            ("fn f(_: ()) -> i64 { 1 }", E0111_NON_CANONICAL_UNIT_PARAM),
            ("fn f() -> f64 { 0. }", E0103_INVALID_LITERAL),
            ("fn f() -> f64 { .5 }", E0103_INVALID_LITERAL),
            (
                "fn f(x: i64) -> i64 { match x { 1 => 2, _ => 3 } }",
                E0101_UNEXPECTED_TOKEN,
            ),
        ];
        for (src, expected_code) in cases {
            let errs =
                parse_source("bad.gob", src).expect_err(&format!("expected error for `{src}`"));
            assert!(
                errs.iter().any(|e| e.error_code == expected_code),
                "for `{src}`, expected {expected_code}, got {errs:?}"
            );
        }
    }

    #[test]
    fn rejects_chained_comparisons() {
        let src = "fn f(a: i64, b: i64, c: i64) -> bool { a < b < c }";
        let errs = parse_source("test.gob", src).expect_err("should reject chained comparison");
        assert!(
            errs.iter()
                .any(|e| e.error_code == E0107_CHAINED_COMPARISON)
        );
    }

    #[test]
    fn parses_rust_style_lambdas_range_from_bitor_and_all_embedded_stdlib() {
        let src = r#"
      fn demo(xs: Vec[i64]) -> i64 {
        let a = array.from_vec[3](xs);
        let mask = 1 | 2;
        let inf = 0..;
        let _ = inf.foldb(0, |acc: i64, x: i64| -> Step[i64] {
          if x > 5 { Step::Stop(acc) } else { Step::Continue(acc + x) }
        });
        if any(xs, |x| x > 0 || x == mask) {
          xs.collect(|x| { guard x > 0; x * 2 }).fold(0, |acc, y| acc + y)
        } else {
          0
        }
      }
    "#;
        parse_source("lambdas.gob", src)
            .expect("Rust-style lambdas, RangeFrom, and bitwise OR should parse");

        parse_stdlib_source("library/std/prelude.gob", stdlib::STDLIB_PRELUDE)
            .unwrap_or_else(|e| panic!("library/std/prelude.gob failed to parse: {e:?}"));
        for &(mod_path, source) in stdlib::STDLIB_MODULES {
            let file_name = stdlib::stdlib_display_path_for_module(mod_path);
            parse_stdlib_source(&file_name, source).unwrap_or_else(|e| {
                panic!("stdlib {mod_path} ({file_name}) failed to parse: {e:?}")
            });
        }

        let err_legacy = parse_source(
            "bad.gob",
            "fn f(xs: Vec[i64]) -> Vec[i64] { collect(xs, { x -> x }) }",
        )
        .expect_err("legacy arrow lambda must fail");
        assert!(
            err_legacy
                .iter()
                .any(|e| e.error_code == E0109_FORBIDDEN_CONSTRUCT)
        );

        let err_unit_lam = parse_source("bad.gob", "fn f() -> i64 { run(|()| 1) }")
            .expect_err("|()| ... must fail");
        assert!(
            err_unit_lam
                .iter()
                .any(|e| e.error_code == E0111_NON_CANONICAL_UNIT_PARAM)
        );
    }

    #[test]
    fn parses_phase3_derives_doc_comments_interpolation_and_tests() {
        let src = r#"use std::testing::{assert, assert_eq};

/// A 2D point.
/// Supports ordering and hashing.
type Point = (x: i64, y: i64) derive(Eq, Ord, Hash, Show);

/// Describes a point using string interpolation.
fn describe(p: Point) -> String {
  "Point(\{literal\} x={p.x}, y={p.y})"
}

/// Computes sum.
fn sum(p: Point) -> i64 {
  let x = p.x;
  let x = x + p.y;
  x
}

test "point sum and describe" {
  let p: Point = (3, 4);
  assert_eq(sum(p), 7);
}
"#;
        let prog = parse_source("p3.gob", src).expect("Phase 3 valid syntax must parse cleanly");
        assert_eq!(prog.items.len(), 5);
        if let ast::Item::Type(td) = &prog.items[1] {
            assert_eq!(
                td.doc.as_deref(),
                Some("A 2D point.\nSupports ordering and hashing.")
            );
        } else {
            panic!("expected Type item");
        }

        let bad_cases = [
            (
                "/* block comment */ fn main() -> i64 { 0 }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            (
                "fn main() -> i64 { mut x = 1; x }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            (
                "fn main() -> i64 { var x = 1; x }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            (
                "fn main() -> i64 { const x = 1; x }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            (
                "fn main() -> i64 { let x = 1; x = 2; x }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            (
                "fn main() -> i64 { use std::collections::vec::{collect}; 0 }",
                E0113_MISPLACED_USE,
            ),
            (
                "fn main() -> i64 { 0 }\nuse std::collections::vec::{collect};",
                E0113_MISPLACED_USE,
            ),
            (
                "/// floating doc\n\nfn main() -> i64 { 0 }",
                E0112_MISPLACED_DOC_COMMENT,
            ),
            (
                "fn main() -> i64 {\n  /// inside fn\n  0\n}",
                E0112_MISPLACED_DOC_COMMENT,
            ),
            ("/// trailing doc at eof", E0112_MISPLACED_DOC_COMMENT),
            (
                "trait Foo { fn bar(x: Self) -> i64; }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            (
                "impl Point { fn foo(p: Point) -> i64 { p.x } }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            (
                "fn main() -> i64 { for x in xs { x } }",
                E0109_FORBIDDEN_CONSTRUCT,
            ),
            (
                "fn log(msg: String) -> () { }",
                E0114_NON_CANONICAL_UNIT_RETURN,
            ),
            (
                "effect Logger { fn write(s: String) -> (); }",
                E0114_NON_CANONICAL_UNIT_RETURN,
            ),
            (
                "extern \"C\" { fn c_free(p: RawPtr) -> (); }",
                E0114_NON_CANONICAL_UNIT_RETURN,
            ),
        ];
        for (bad, code) in bad_cases {
            let errs =
                parse_source("bad.gob", bad).expect_err(&format!("expected error for `{bad}`"));
            assert!(
                errs.iter().any(|e| e.error_code == code),
                "for `{bad}`, expected {code}, got {errs:?}"
            );
        }

        // Omitting `-> ()` on declarations is canonical, while `fn(T) -> ()` remains required in function types.
        let canonical_unit = r#"
      effect Logger {
        fn write(s: String);
      }
      extern "C" {
        fn c_free(p: RawPtr);
      }
      fn run_cb(x: i64, cb: fn(i64) -> ()) {
        cb(x)
      }
      fn main() with(Logger) {
        Logger.write("ok")
      }
    "#;
        let prog = parse_source("unit_ret.gob", canonical_unit)
            .expect("canonical omitted unit returns must parse");
        assert_eq!(prog.items.len(), 4);
        if let ast::Item::Fn(f) = &prog.items[2] {
            assert_eq!(f.ret_type.kind, ast::TypeExprKind::Unit);
        } else {
            panic!("expected Fn item");
        }
    }

    #[test]
    fn parses_phase4_effects_handle_extern_contracts_and_error_stdlib() {
        let src = r#"
use std::error::{Error, Result, context, catch};
use std::io::{Console, Fs, Clock, Shell};
use std::async::Async;

type CPoint = (x: i32, y: i32) derive(CRepr, Eq);

extern "C" {
  fn c_add(a: i32, b: i32) -> i32;
}

effect KvStore {
  fn get(key: String) -> Option[i64];
}

fn clamp_pos(x: i64) -> i64
  requires x >= 0
  ensures result >= x
{
  x + 1
}

fn run_demo() -> i64 with(KvStore, Failed[Error]) {
  let r = catch(|| {
    context("loading", || {
      match KvStore::get("a") {
        Option::Some(v) -> v,
        Option::None -> Failed::raise("missing"),
      }
    })
  });
  let v = handle { KvStore::get("k") } {
    KvStore::get(k) -> resume(Option::Some(42)),
  };
  match v {
    Option::Some(n) -> n,
    Option::None -> 0,
  }
}
"#;
        let prog = parse_source("p4.gob", src).expect("Phase 4 syntax must parse cleanly");
        assert_eq!(prog.items.len(), 8);
        if let ast::Item::Fn(f) = &prog.items[6] {
            assert_eq!(f.requires.len(), 1);
            assert_eq!(f.ensures.len(), 1);
        } else {
            panic!("expected Fn item");
        }
    }

    #[test]
    fn parses_bitwise_operator_precedence_and_rejects_compound_assign() {
        // `n & 1 == 0` MUST parse as `(n & 1) == 0` (bitwise tighter than comparison).
        let src = r#"
      fn f(a: i64, b: i64, c: i64, d: i64) -> bool {
        let _x = a | b ^ c & d << 1 + 2;
        let _y = ~a & 255;
        let _z = (0..4).map(|x| x | 1).filter(|x| x & 1 == 1).rev();
        a & 1 == 0 || b | 2 == 3
      }
    "#;
        let prog = parse_source("bit.gob", src).expect("bitwise ops must parse cleanly");
        let ast::Item::Fn(f) = &prog.items[0] else {
            panic!("expected Fn");
        };
        // Verify tail expression: `(a & 1 == 0) || (b | 2 == 3)`, where LHS is `(a & 1) == 0`!
        let tail = f.body.tail.as_ref().expect("tail expr");
        let ast::ExprKind::Binary {
            op: ast::BinaryOp::Or,
            lhs,
            rhs,
        } = &tail.kind
        else {
            panic!("expected top-level `||`, got {:?}", tail.kind);
        };
        let ast::ExprKind::Binary {
            op: ast::BinaryOp::Eq,
            lhs: eq_l,
            ..
        } = &lhs.kind
        else {
            panic!("expected `(a & 1) == 0` on LHS of `||`, got {:?}", lhs.kind);
        };
        assert!(
            matches!(
                eq_l.kind,
                ast::ExprKind::Binary {
                    op: ast::BinaryOp::BitAnd,
                    ..
                }
            ),
            "expected `a & 1` as LHS of `==`, got {:?}",
            eq_l.kind
        );
        let ast::ExprKind::Binary {
            op: ast::BinaryOp::Eq,
            lhs: eq_r_l,
            ..
        } = &rhs.kind
        else {
            panic!("expected `(b | 2) == 3` on RHS of `||`, got {:?}", rhs.kind);
        };
        assert!(
            matches!(
                eq_r_l.kind,
                ast::ExprKind::Binary {
                    op: ast::BinaryOp::BitOr,
                    ..
                }
            ),
            "expected `b | 2` as LHS of `==`, got {:?}",
            eq_r_l.kind
        );

        // Compound assignment operators must be rejected with E0109_FORBIDDEN_CONSTRUCT.
        for bad in [
            "fn f(x: i64) { x &= 1; }",
            "fn f(x: i64) { x |= 1; }",
            "fn f(x: i64) { x ^= 1; }",
            "fn f(x: i64) { x <<= 1; }",
            "fn f(x: i64) { x >>= 1; }",
        ] {
            let errs = parse_source("bad_assign.gob", bad)
                .expect_err(&format!("expected error for `{bad}`"));
            assert!(
                errs.iter()
                    .any(|e| e.error_code == E0109_FORBIDDEN_CONSTRUCT),
                "expected E0109_FORBIDDEN_CONSTRUCT for `{bad}`, got {errs:?}"
            );
        }
    }

    #[test]
    fn parses_explicit_type_args_vs_index_unambiguously() {
        let src = r#"
      fn demo(arr: Array[i64, 3]) -> i64 {
        let _v = vec.new[i64]();
        let _d = deque.new[u64]();
        let _m = map.new[String, Vec[i64]]();
        let _x = id[i64](arr[0] + arr[1]);
        arr[2]
      }
    "#;
        let prog = parse_source("targs.gob", src)
            .expect("explicit type args & indexing must parse cleanly");
        assert_eq!(prog.items.len(), 1);

        let bad = "fn f() { let _ = vec.new[](); }";
        let errs = parse_source("bad_targs.gob", bad).expect_err("empty type arg list must error");
        assert!(errs.iter().any(|e| e.error_code == E0101_UNEXPECTED_TOKEN));
    }

    #[test]
    fn parses_unsigned_types_suffixes_as_casts_and_pub_decls() {
        let src = r#"
      type Buf = (n: usize) derive(Eq, Show);

      fn buf_size(b: Buf) -> usize {
        b.n
      }

      fn demo(a: u8, b: u16, c: u32, d: u64, e: usize) -> usize {
        let _x = 0u8 + 255u8;
        let _y = 65535u16;
        let _z = 4294967295u32;
        let _w = 42usize;
        (a as usize) + (b as usize) + (c as usize) + (d as usize) + e
      }
    "#;
        let prog = parse_source("unsigned_syntax.gob", src)
            .expect("unsigned types, suffixes, and as casts must parse");
        assert_eq!(prog.items.len(), 3);

        for bad in [
            "fn f() -> u8 { 256u8 }",
            "fn f() -> u16 { 65536u16 }",
            "fn f() -> u32 { 4294967296u32 }",
        ] {
            let errs = parse_source("bad_lit.gob", bad)
                .expect_err(&format!("expected out-of-range error for `{bad}`"));
            assert!(errs.iter().any(|e| e.error_code == E0103_INVALID_LITERAL));
        }
    }

    #[test]
    fn parses_effect_aliases_and_std_io() {
        let src = r#"
      /// Combined I/O alias.
      effect Io = Console + Fs;
      effect AppIo = Fs + Clock;
      fn run() with(AppIo, Diverge) {
        Console::println("hi");
      }
    "#;
        let prog = parse_source("effect_alias.gob", src).expect("effect aliases must parse");
        assert_eq!(prog.items.len(), 3);
        match &prog.items[0] {
            ast::Item::EffectAlias(ea) => {
                assert_eq!(ea.name, "Io");
                assert_eq!(ea.members.len(), 2);
                assert_eq!(ea.members[0].name, "Console");
                assert_eq!(ea.members[1].name, "Fs");
            }
            other => panic!("expected EffectAlias, got {other:?}"),
        }
        let std_io_src = stdlib::load_stdlib_module_source("std::io")
            .expect("load std::io")
            .expect("std::io must exist");
        let parsed_io = parse_stdlib_source("library/std/io.gob", &std_io_src)
            .expect("library/std/io.gob must parse cleanly");
        assert!(
            parsed_io.items.iter().any(
                |it| matches!(it, ast::Item::Effect(e) if e.name == "Fs" && e.ops.len() == 16)
            )
        );
        assert!(
            parsed_io
                .items
                .iter()
                .any(|it| matches!(it, ast::Item::EffectAlias(ea) if ea.name == "Io"))
        );
    }

    #[test]
    fn parses_multiline_and_raw_strings_dedent_escapes_and_errors() {
        let parse_single_str = |src: &str| -> String {
            let prog = parse_source("ml.gob", src).expect("expected valid program");
            let ast::Item::Fn(f) = &prog.items[0] else {
                panic!("expected fn");
            };
            let tail = f.body.tail.as_ref().expect("tail expr");
            match &tail.kind {
                ast::ExprKind::StringLit(s) => s.clone(),
                other => panic!("expected StringLit, got {other:?}"),
            }
        };

        // 1. Standard dedent, relative indent, blank line (shorter than base), and opening-line spaces.
        let s1 = parse_single_str(
            "fn f() -> String {\n  \"\"\"   \n    line 1\n      indented\n  \n    line 3\n    \"\"\"\n}\n",
        );
        assert_eq!(s1, "line 1\n  indented\n\nline 3");

        // 2. CRLF normalization & empty multi-line string.
        let s_crlf = parse_single_str(
            "fn f() -> String {\r\n  \"\"\"\r\n    a\r\n    b\r\n    \"\"\"\r\n}\r\n",
        );
        assert_eq!(s_crlf, "a\nb");
        let s_empty = parse_single_str("fn f() -> String {\n  \"\"\"\n    \"\"\"\n}\n");
        assert_eq!(s_empty, "");

        // 3. Line-ending backslash continuation (with/without trailing spaces) vs escaped `\\`.
        let s_cont = parse_single_str(
            "fn f() -> String {\n  \"\"\"\n    Hello, \\\n    world!\\  \n    End\\\\\n    Next\n    \"\"\"\n}\n",
        );
        assert_eq!(s_cont, "Hello, world!End\\\nNext");

        // 4. Unescaped `"` and `""`, escaped `\"` at end / `\"\"\"`, and post-dedent escapes (`\n`, `\'`, `\0`, `{{`, `}}`).
        let s_quotes = parse_single_str(
            "fn f() -> String {\n  \"\"\"\n    say \"hi\" and \"\"wow\"\"\n    triple: \\\"\\\"\\\"\n    a\\n  b \\' \\0 {{ok}}\n    end\\\"\n    \"\"\"\n}\n",
        );
        assert_eq!(
            s_quotes,
            "say \"hi\" and \"\"wow\"\"\ntriple: \"\"\"\na\n  b ' \0 {ok}\nend\""
        );

        // 5. Raw multi-line string `r"""..."""` and raw single-line string `r"..."`.
        let s_raw_ml = parse_single_str(
            "fn f() -> String {\n  r\"\"\"\n    path\\to\\file\n    {not_interp} \\n \"quoted\"\n\n    end\n    \"\"\"\n}\n",
        );
        assert_eq!(
            s_raw_ml,
            "path\\to\\file\n{not_interp} \\n \"quoted\"\n\nend"
        );
        let s_raw_single = parse_single_str("fn f() -> String { r\"a\\nb {x}\" }");
        assert_eq!(s_raw_single, "a\\nb {x}");

        // 6. Interpolation inside multi-line string preserves dedented literal parts & multi-line exprs.
        let interp_src = "fn f(name: String, a: i64, b: i64) -> String {\n  \"\"\"\n    Hello {name}!\n    Sum = {\n      a + b\n    }\n    \"\"\"\n}\n";
        let prog = parse_source("ml_interp.gob", interp_src).expect("interp multiline must parse");
        let ast::Item::Fn(f) = &prog.items[0] else {
            panic!("expected fn");
        };
        match &f.body.tail.as_ref().unwrap().kind {
            ast::ExprKind::StringInterp(parts) => {
                assert_eq!(parts.len(), 4);
                assert!(matches!(&parts[0], ast::InterpPart::Literal(s) if s == "Hello "));
                assert!(matches!(&parts[1], ast::InterpPart::Expr(_)));
                assert!(matches!(&parts[2], ast::InterpPart::Literal(s) if s == "!\nSum = "));
                assert!(matches!(&parts[3], ast::InterpPart::Expr(_)));
            }
            other => panic!("expected StringInterp, got {other:?}"),
        }

        // 7. Error cases:
        // (a) Shallower indent than closing `"""`
        let shallow = "fn f() -> String {\n  \"\"\"\n    ok\n  too_shallow\n    \"\"\"\n}\n";
        let errs = parse_source("shallow.gob", shallow).expect_err("shallow indent must fail");
        assert!(
            errs.iter()
                .any(|e| e.error_code == E0103_INVALID_LITERAL
                    && e.message.contains("浅くなっています")),
            "got {errs:?}"
        );

        // (b) Tab vs space indent mismatch
        let mixed = "fn f() -> String {\n  \"\"\"\n\ttab_line\n    \"\"\"\n}\n";
        let errs = parse_source("mixed.gob", mixed).expect_err("mixed tab/space indent must fail");
        assert!(
            errs.iter().any(|e| e.error_code == E0103_INVALID_LITERAL),
            "got {errs:?}"
        );

        // (c) Non-whitespace before closing `"""`
        let bad_close = "fn f() -> String {\n  \"\"\"\n    hello\"\"\"\n}\n";
        let errs =
            parse_source("bad_close.gob", bad_close).expect_err("non-ws before closing must fail");
        assert!(
            errs.iter()
                .any(|e| e.error_code == E0103_INVALID_LITERAL && e.message.contains("空白のみ")),
            "got {errs:?}"
        );

        // (d) Raw multi-line shallow indent & bad close
        let raw_shallow = "fn f() -> String {\n  r\"\"\"\n  bad\n    \"\"\"\n}\n";
        let errs =
            parse_source("raw_shallow.gob", raw_shallow).expect_err("raw shallow indent must fail");
        assert!(
            errs.iter().any(|e| e.error_code == E0103_INVALID_LITERAL),
            "got {errs:?}"
        );

        // (e) Single-line `"..."` cannot contain unescaped newlines
        let nl_single = "fn f() -> String { \"hello\nworld\" }";
        let errs = parse_source("nl_single.gob", nl_single)
            .expect_err("newline in single-line string must fail");
        assert!(
            errs.iter()
                .any(|e| e.error_code == E0102_UNTERMINATED_STRING),
            "got {errs:?}"
        );
    }

    #[test]
    fn parses_postfix_try_operator_chaining_dot_calls_and_preserves_holes() {
        let src = r#"
      fn demo(path: String, x: i64, y: i64) -> i64 with(Fs, Failed[IoError]) {
        let _lines = Fs::read_to_string(path)?.(string::lines)();
        let _txt = path.(Fs::read_to_string)()?;
        let _chain = get_config()?.parse()?;
        let _field = get_config()?.port;
        let _idx = get_vec()?[0];
        let _sum = parse_a(x)? + parse_b(y)?;
        let _hole1: i64 = ?;
        let _hole2: i64 = ?named_hole;
        1 + ?
      }
    "#;
        let prog = parse_source("try_op.gob", src)
            .expect("postfix `?` and holes must parse unambiguously");
        let ast::Item::Fn(f) = &prog.items[0] else {
            panic!("expected fn");
        };
        assert_eq!(f.body.stmts.len(), 8);
        // `get_config()?.parse()?` -> Try(Call(FieldAccess(Try(Call(get_config)), "parse"), []))
        let ast::Stmt::Let {
            value: chain_expr, ..
        } = &f.body.stmts[2]
        else {
            panic!("expected let");
        };
        assert!(matches!(chain_expr.kind, ast::ExprKind::Try(_)));
        // `parse_a(x)? + parse_b(y)?` -> Binary(Add, Try(...), Try(...))
        let ast::Stmt::Let {
            value: sum_expr, ..
        } = &f.body.stmts[5]
        else {
            panic!("expected let");
        };
        assert!(matches!(
          &sum_expr.kind,
          ast::ExprKind::Binary {
            op: ast::BinaryOp::Add,
            lhs,
            rhs,
          } if matches!(lhs.kind, ast::ExprKind::Try(_)) && matches!(rhs.kind, ast::ExprKind::Try(_))
        ));
        // `1 + ?` still parses as Binary(Add, IntLit(1), Hole(None))
        let tail = f.body.tail.as_ref().expect("tail");
        assert!(matches!(
          &tail.kind,
          ast::ExprKind::Binary { rhs, .. } if matches!(rhs.kind, ast::ExprKind::Hole(None))
        ));
    }

    #[test]
    fn lexes_and_parses_ascii_byte_literals_and_rejects_invalid() {
        let ok_src = r#"
      fn bytes() -> u8 {
        let a = b'0';
        let b = b'A';
        let c = b'\n';
        let d = b'\r';
        let e = b'\t';
        let f = b'\\';
        let g = b'\'';
        let h = b'\0';
        let i = b'\x7F';
        let j = b'\x00';
        let k = b'\xFF';
        let _m = match a {
          b'0' -> 0u8,
          _ -> b'1',
        };
        (b - a) + c + d + e + f + g + h + i + j + (k - 255u8)
      }
    "#;
        let prog =
            parse_source("byte_lit.gob", ok_src).expect("valid byte literals must parse cleanly");
        let ast::Item::Fn(f) = &prog.items[0] else {
            panic!("expected Fn");
        };
        let ast::Stmt::Let { value, .. } = &f.body.stmts[0] else {
            panic!("expected let");
        };
        assert!(matches!(
            value.kind,
            ast::ExprKind::IntLit(48, Some(ast::PrimType::U8))
        ));

        // Non-ASCII byte literal must fail at lex time
        let non_ascii = "fn bad() -> u8 { b'あ' }";
        let errs =
            parse_source("bad_byte.gob", non_ascii).expect_err("non-ASCII b'あ' must be rejected");
        assert!(
            errs.iter().any(|e| e.error_code == "E0103_INVALID_LITERAL"),
            "expected E0103_INVALID_LITERAL, got {errs:?}"
        );

        // Invalid hex escape, empty, and unterminated byte literals must fail
        for bad in [
            "fn bad() -> u8 { b'' }",
            "fn bad() -> u8 { b'ab' }",
            "fn bad() -> u8 { b'\\x8' }",
            "fn bad() -> u8 { b'\\xZZ' }",
            "fn bad() -> u8 { b'\\q' }",
            "fn bad() -> u8 { b'a }",
        ] {
            let errs =
                parse_source("bad.gob", bad).expect_err(&format!("expected error for `{bad}`"));
            assert!(
                errs.iter().any(|e| e.error_code == "E0103_INVALID_LITERAL"),
                "expected E0103_INVALID_LITERAL for `{bad}`, got {errs:?}"
            );
        }
    }

    #[test]
    fn attaches_doc_comments_to_all_valid_declarations_and_module_doc() {
        let stdlib_src = r#"//! Module overview line 1.
//! Module overview line 2.

/// A documented helper function.
fn helper(x: i64) -> i64 {
  x + 1
}

/// A documented builtin stub.
///
/// # Complexity
/// `O(1)`.
builtin fn stub_op[T: Eq](xs: Vec[T], x: T) -> bool with(Diverge);

/// A documented nominal record.
type Pair = (a: i64, b: i64) derive(Eq);

/// A documented sum type.
enum Flag {
  On,
  Off,
}

/// A documented effect.
effect Log {
  /// Emits a log message.
  fn write(msg: String);
}

/// A documented effect alias.
effect LogAll = Log;
"#;

        let prog = parse_stdlib_source("library/std/sample.gob", stdlib_src)
            .expect("valid stdlib doc comments must parse");
        assert_eq!(
            prog.doc.as_deref(),
            Some("Module overview line 1.\nModule overview line 2.")
        );
        assert_eq!(prog.items.len(), 6);

        let ast::Item::Fn(f) = &prog.items[0] else {
            panic!("expected Fn")
        };
        assert_eq!(f.doc.as_deref(), Some("A documented helper function."));

        let ast::Item::BuiltinFn(b) = &prog.items[1] else {
            panic!("expected BuiltinFn")
        };
        assert_eq!(b.name, "stub_op");
        assert_eq!(b.type_params.len(), 1);
        assert_eq!(b.params.len(), 2);
        assert_eq!(b.effects.len(), 1);
        assert_eq!(b.effects[0].name, "Diverge");
        assert_eq!(
            b.doc.as_deref(),
            Some("A documented builtin stub.\n\n# Complexity\n`O(1)`.")
        );

        let ast::Item::Type(t) = &prog.items[2] else {
            panic!("expected Type")
        };
        assert_eq!(t.doc.as_deref(), Some("A documented nominal record."));

        let ast::Item::Enum(e) = &prog.items[3] else {
            panic!("expected Enum")
        };
        assert_eq!(e.doc.as_deref(), Some("A documented sum type."));

        let ast::Item::Effect(ef) = &prog.items[4] else {
            panic!("expected Effect")
        };
        assert_eq!(ef.doc.as_deref(), Some("A documented effect."));
        assert_eq!(ef.ops[0].doc.as_deref(), Some("Emits a log message."));

        let ast::Item::EffectAlias(ea) = &prog.items[5] else {
            panic!("expected EffectAlias")
        };
        assert_eq!(ea.doc.as_deref(), Some("A documented effect alias."));

        // `builtin fn` MUST be rejected in user code (`parse_source`), while `builtin` remains usable as an identifier.
        let user_err = parse_source("user.gob", "builtin fn bad(x: i64) -> i64;\n")
            .expect_err("user builtin fn must fail");
        assert!(
            user_err
                .iter()
                .any(|d| d.error_code == "E0109_FORBIDDEN_CONSTRUCT"),
            "expected E0109_FORBIDDEN_CONSTRUCT, got {user_err:?}"
        );
        parse_source(
            "user_ident.gob",
            "fn ok() -> i64 { let builtin = 42; builtin }\n",
        )
        .expect("`builtin` as a local variable name must remain valid");
    }

    #[test]
    fn rejects_misplaced_doc_comments_with_e0112() {
        let cases = [
            // Blank line between `///` and declaration
            "/// detached\n\nfn f() -> i64 { 1 }\n",
            // Blank line inside a `///` block
            "/// part 1\n\n/// part 2\nfn f() -> i64 { 1 }\n",
            // Floating `///` at EOF
            "fn f() -> i64 { 1 }\n/// trailing\n",
            // `///` before `use`
            "/// bad\nuse std::io.Io;\nfn f() -> i64 { 1 }\n",
            // `///` before `test`
            "/// bad\ntest \"t\" { assert(true); }\n",
            // `///` inside a function block
            "fn f() -> i64 {\n  /// inside\n  1\n}\n",
            // Blank line before effect operation `fn`
            "effect E {\n  /// detached\n\n  fn m() -> i64;\n}\n",
            // Floating `///` before `}` in effect
            "effect E {\n  fn op();\n  /// floating\n}\n",
            // `//!` after a declaration
            "fn f() -> i64 { 1 }\n//! late module doc\n",
            // `//!` separated by blank line
            "//! line 1\n\n//! line 2\nfn f() -> i64 { 1 }\n",
        ];
        for case in cases {
            let errs =
                parse_source("bad_doc.gob", case).expect_err(&format!("must reject:\n{case}"));
            assert!(
                errs.iter()
                    .any(|d| d.error_code == "E0112_MISPLACED_DOC_COMMENT"),
                "expected E0112_MISPLACED_DOC_COMMENT for:\n{case}\ngot: {errs:?}"
            );
        }
    }

    #[test]
    fn parses_explicit_type_args_on_module_qualified_calls_and_rejects_invalid_postfix() {
        let src = r#"
      use cmdopt;
      use a::b;

      fn demo(sub: Matches) {
        let _file = cmdopt::require_pos[String](sub, "file");
        let _pair = cmdopt::make_pair[i64, String](1, "two");
        let _nested = a::b::parse_val[Vec[i64]](sub);
        let _piped = sub.(cmdopt::require_pos)[String]("file");
        let _piped_nested = sub.(a::b::parse_val)[i64, String]("k");
        let _trailing_comma = cmdopt::make_pair[i64, String,](1, "two");
      }
    "#;
        let prog = parse_source("mod_generic.gob", src)
            .expect("module-qualified generic calls must parse cleanly");
        let ast::Item::Fn(f) = &prog.items[2] else {
            panic!("expected Fn item");
        };
        assert_eq!(f.body.stmts.len(), 6);

        // 1. `cmdopt::require_pos[String](sub, "file")`
        let ast::Stmt::Let { value: v0, .. } = &f.body.stmts[0] else {
            panic!("expected let");
        };
        let ast::ExprKind::Call {
            callee,
            type_args,
            args,
            ..
        } = &v0.kind
        else {
            panic!("expected Call, got {:?}", v0.kind);
        };
        assert!(
            matches!(
              &callee.kind,
              ast::ExprKind::Path(segs) if segs == &["cmdopt", "require_pos"]
            ),
            "unexpected callee: {:?}",
            callee.kind
        );
        assert_eq!(type_args.len(), 1);
        assert_eq!(args.len(), 2);

        // 2. `cmdopt::make_pair[i64, String](1, "two")`
        let ast::Stmt::Let { value: v1, .. } = &f.body.stmts[1] else {
            panic!("expected let");
        };
        let ast::ExprKind::Call { type_args: ta1, .. } = &v1.kind else {
            panic!("expected Call");
        };
        assert_eq!(ta1.len(), 2);

        // 3. Nested `a::b::parse_val[Vec[i64]](sub)`
        let ast::Stmt::Let { value: v2, .. } = &f.body.stmts[2] else {
            panic!("expected let");
        };
        let ast::ExprKind::Call {
            callee: c2,
            type_args: ta2,
            ..
        } = &v2.kind
        else {
            panic!("expected Call");
        };
        assert!(
            matches!(
              &c2.kind,
              ast::ExprKind::Path(segs) if segs == &["a", "b", "parse_val"]
            ),
            "unexpected nested callee: {:?}",
            c2.kind
        );
        assert_eq!(ta2.len(), 1);

        // Invalid postfix `[...]` forms must be rejected with clear E0101 diagnostics.
        let invalid_cases = [
            (
                "fn bad() { let _ = cmdopt::require_pos[](1); }",
                "cannot be empty",
            ),
            (
                "fn bad() { let _ = (1 + 2)[i64](3); }",
                "only valid on function or module-qualified calls",
            ),
            (
                "fn bad() { let _ = get_fn()[String](1); }",
                "only valid on function or module-qualified calls",
            ),
            (
                "fn bad() { let _ = cmdopt::require_pos[String]; }",
                "must be followed by a call",
            ),
            (
                "fn bad() { let _ = a::b::func[i64, String]; }",
                "must be followed by a call",
            ),
        ];
        for (bad_src, expected_substr) in invalid_cases {
            let errs = parse_source("bad_generic_call.gob", bad_src)
                .expect_err(&format!("expected parse error for `{bad_src}`"));
            assert!(
                errs.iter().any(|e| e.error_code == "E0101_UNEXPECTED_TOKEN"
                    && e.message.contains(expected_substr)),
                "for `{bad_src}`, expected E0101 containing `{expected_substr}`, got: {errs:?}"
            );
        }
    }

    #[test]
    fn parses_lowercase_module_consts_and_koka_dot_calls() {
        let src = r#"
      use std::math;

      fn demo(s: String, x: u64) -> i64 {
        let _pi = math::PI;
        let _tau = std::math::TAU;
        let _parsed = s.trim().parse[i64]();
        let _g = x.(math::gcd)(18u64);
        let _q = s.(string::parse)[i64]();
        let _chain = x.(std::math::gcd)(12u64).to_string();
        0
      }
    "#;
        let prog = parse_source("koka_dot.gob", src)
            .expect("lowercase module consts and Koka dot calls must parse");
        let ast::Item::Fn(f) = &prog.items[1] else {
            panic!("expected fn");
        };
        assert_eq!(f.body.stmts.len(), 6);

        let ast::Stmt::Let { value: v_pi, .. } = &f.body.stmts[0] else {
            panic!("expected let");
        };
        assert!(matches!(
          &v_pi.kind,
          ast::ExprKind::Path(segs) if segs == &["math", "PI"]
        ));

        let ast::Stmt::Let { value: v_parse, .. } = &f.body.stmts[2] else {
            panic!("expected let");
        };
        let ast::ExprKind::Call {
            callee,
            type_args,
            args,
            ..
        } = &v_parse.kind
        else {
            panic!("expected Call");
        };
        assert_eq!(type_args.len(), 1);
        assert!(args.is_empty());
        assert!(
            matches!(&callee.kind, ast::ExprKind::FieldAccess { field, .. } if field == "parse")
        );

        let ast::Stmt::Let { value: v_gcd, .. } = &f.body.stmts[3] else {
            panic!("expected let");
        };
        let ast::ExprKind::Call {
            callee: gcd_callee,
            args: gcd_args,
            ..
        } = &v_gcd.kind
        else {
            panic!("expected Call");
        };
        assert_eq!(gcd_args.len(), 2);
        assert!(matches!(&gcd_args[0].kind, ast::ExprKind::Var(v) if v == "x"));
        assert!(matches!(
          &gcd_callee.kind,
          ast::ExprKind::Path(segs) if segs == &["math", "gcd"]
        ));

        let ast::Stmt::Let { value: v_qp, .. } = &f.body.stmts[4] else {
            panic!("expected let");
        };
        let ast::ExprKind::Call {
            callee: qp_callee,
            type_args: qp_ta,
            args: qp_args,
            ..
        } = &v_qp.kind
        else {
            panic!("expected Call");
        };
        assert_eq!(qp_ta.len(), 1);
        assert_eq!(qp_args.len(), 1);
        assert!(
            matches!(&qp_callee.kind, ast::ExprKind::Path(segs) if segs.last().map(String::as_str) == Some("parse"))
        );

        for bad in [
            "fn bad(x: u64) { let _ = x.(math::gcd)[](); }",
            "fn bad(x: u64) { let _ = x.(math::gcd); }",
            "fn bad(x: u64) { let _ = x.(1 + 2)(3); }",
        ] {
            let errs = parse_source("bad_koka.gob", bad)
                .expect_err(&format!("expected error for `{bad}`"));
            assert!(
                errs.iter()
                    .any(|e| e.error_code == "E0101_UNEXPECTED_TOKEN"),
                "expected E0101 for `{bad}`, got: {errs:?}"
            );
        }
    }

    #[test]
    fn rejects_pipeline_operator_with_e0109_and_preserves_pipe_tokens() {
        let errs1 = parse_source("pipe1.gob", "fn f(x: i64) -> i64 { x |> g() }")
            .expect_err("`|>` must be rejected");
        assert!(
            errs1.iter().any(|e| {
                e.error_code == E0109_FORBIDDEN_CONSTRUCT
                    && e.hint
                        .as_deref()
                        .is_some_and(|h| h.contains("expr.fn(args)"))
            }),
            "expected E0109 with dot-call hint, got {errs1:?}"
        );

        let errs2 = parse_source("pipe2.gob", "fn f(x: i64) -> i64 { x |> mod::f(1) }")
            .expect_err("`|>` with module call must be rejected");
        assert!(
            errs2.iter().any(|e| {
                e.error_code == E0109_FORBIDDEN_CONSTRUCT
                    && e.hint
                        .as_deref()
                        .is_some_and(|h| h.contains(".(mod::fn)(args)"))
            }),
            "expected E0109 with .(mod::fn)(args) hint, got {errs2:?}"
        );

        // Closures `|x|`, logical OR `||`, enum variants, `>`, `>=`, parenthesized binary/range dot calls,
        // and multiline `.fn()` chains inside and outside `match` arms must parse cleanly.
        let ok_src = r#"
      enum Kind { A, B }
      fn ok(k: Kind, xs: Vec[i64], a: i64, b: i64) -> bool {
        let f = |n: i64| n + 1;
        let _r = (a + b)
          .f();
        let _s = (0..10)
          .map(|n| n | 1)
          .filter(|n| n > 2 || n >= 5)
          .sum();
        let _m = match k {
          Kind::A -> xs
            .map(|n| n + 1)
            .sum(),
          Kind::B -> 0,
        };
        a > 0 || b >= 0
      }
    "#;
        parse_source("pipe_preserved.gob", ok_src)
            .expect("preserved operators and multiline dot calls must parse");
    }

    #[test]
    fn parses_qualified_type_paths_as_lookahead_and_rejects_malformed_tails() {
        let ok_src = r#"
      use std::collections::bitset;

      type Sieve = (bits: bitset::BitSet);
      enum Holder {
        Pos(bitset::BitSet),
        Named(b: bitset::BitSet),
      }

      fn demo(b: bitset::BitSet, f: fn(bitset::BitSet) -> bool) -> Option[bitset::BitSet] {
        let _r: Result[bitset::BitSet, Error] = Ok(b);
        let _v: Vec[bitset::BitSet] = [b];
        let _full: std::collections::bitset::BitSet = b;
        let _gen: pkg::Wrap[i64] = x as pkg::Wrap[i64];
        let _cast = b as bitset::BitSet;
        let _cast_call = (b as bitset::BitSet).count_ones();
        let _cast_foo = (b as Foo).to_string();
        let _cast_gen_call = (b as pkg::Type[i64]).len();
        let _cl = |x: bitset::BitSet| -> bool { f(x) };
        Some(b)
      }
    "#;
        let prog = parse_source("qual_types.gob", ok_src)
            .expect("qualified type paths must parse cleanly");
        assert_eq!(prog.items.len(), 4);

        // `as` cast lookahead stops at `Type` / `Type[i64]` so trailing `.method()` stays outside the type.
        for bad_after_as in [
            "fn f(x: i64) { let _ = x as Foo.to_string(); }",
            "fn f(x: i64) { let _ = x as pkg::Type.to_string(); }",
            "fn f(x: i64) { let _ = x as pkg::Type.(other::fn)(); }",
            "fn f(x: i64) { let _ = x as pkg::Type[i64].len(); }",
            "fn f(x: i64) { let _ = x as Foo.Bar; }",
        ] {
            let errs = parse_source("bad_as.gob", bad_after_as).expect_err(&format!(
                "expected trailing postfix after `as` to stay outside type: `{bad_after_as}`"
            ));
            assert!(
                errs.iter().any(|e| e.error_code == E0101_UNEXPECTED_TOKEN),
                "for `{bad_after_as}`, expected E0101_UNEXPECTED_TOKEN, got {errs:?}"
            );
            assert!(
                !errs
                    .iter()
                    .any(|e| e.message.contains("unknown primitive type")),
                "for `{bad_after_as}`, must not report unknown primitive type, got {errs:?}"
            );
        }

        // Static `.` in type position fails with E0109_FORBIDDEN_CONSTRUCT pointing to `::`.
        for dot_type in ["fn f(x: std.path.Path) {}", "fn f(x: bitset.BitSet) {}"] {
            let errs = parse_source("dot_type.gob", dot_type).expect_err(&format!(
                "static `.` in type position must fail: `{dot_type}`"
            ));
            assert!(
                errs.iter()
                    .any(|e| e.error_code == E0109_FORBIDDEN_CONSTRUCT
                        && e.hint.as_deref().is_some_and(|h| h.contains("::"))),
                "for `{dot_type}`, expected E0109 with `::` hint, got {errs:?}"
            );
        }

        // Malformed qualified type tails (`bitset::new`, `bitset::`) fail with clear E0101 expecting PascalCase.
        for bad_qual in [
            "fn f(x: bitset::new) {}",
            "fn f(x: bitset::) {}",
            "fn f(x: a::b::lower) {}",
        ] {
            let errs = parse_source("bad_qual.gob", bad_qual)
                .expect_err(&format!("malformed qualified type must fail: `{bad_qual}`"));
            assert!(
                errs.iter()
                    .any(|e| e.error_code == E0101_UNEXPECTED_TOKEN
                        && e.message.contains("PascalCase")),
                "for `{bad_qual}`, expected PascalCase E0101, got {errs:?}"
            );
        }

        // Bare lowercase unknown types keep the existing `unknown primitive type` diagnostic.
        for bad_prim in ["fn f(x: i65) {}", "fn f(x: str) {}", "fn f(x: int) {}"] {
            let errs = parse_source("bad_prim.gob", bad_prim)
                .expect_err(&format!("unknown primitive type must fail: `{bad_prim}`"));
            assert!(
                errs.iter().any(|e| e.error_code == E0101_UNEXPECTED_TOKEN
                    && e.message.contains("unknown primitive type")),
                "for `{bad_prim}`, expected unknown primitive type E0101, got {errs:?}"
            );
        }
    }

    #[test]
    fn parses_contextual_self_in_braced_use_and_keeps_self_unreserved() {
        let src = r#"
      use std::collections::bitset::{self, BitSet};
      use std::collections::bitset::{BitSet, self};
      use std::collections::bitset::{self, BitSet,};
      use std::collections::bitset::{self};
      use std::collections::bitset::{self,};
      use self::foo;
      use foo::self;

      type Wrap = (self: i64);

      fn identity(self: i64) -> i64 {
        let _w = Wrap(self: self);
        self
      }
    "#;
        let prog = parse_source("use_self.gob", src)
            .expect("contextual self imports and identifiers must parse");
        // Verify `use std::collections::bitset::{self, BitSet};` produces [SelfModule, Named("BitSet")] with exact `self` span.
        let ast::Item::Use(u0) = &prog.items[0] else {
            panic!("expected Use item");
        };
        let ast::UseKind::Selective(items0) = &u0.kind else {
            panic!("expected Selective use");
        };
        assert_eq!(items0.len(), 2);
        match &items0[0] {
            ast::UseItem::SelfModule { span } => assert_eq!(&src[span.start..span.end], "self"),
            other => panic!("expected SelfModule, got {other:?}"),
        }
        assert!(matches!(&items0[1], ast::UseItem::Named { name, .. } if name == "BitSet"));

        // Outside braces, `use self::foo;` and `use foo::self;` stay plain Qualified paths.
        for idx in [5, 6] {
            let ast::Item::Use(u) = &prog.items[idx] else {
                panic!("expected Use item");
            };
            assert!(matches!(u.kind, ast::UseKind::Qualified { alias: None }));
        }

        // Aliasing `self` inside braces (`self as bs`) is rejected cleanly.
        let errs = parse_source(
            "bad_alias.gob",
            "use std::collections::bitset::{self as bs};\n",
        )
        .expect_err("`self as bs` inside braced use must fail");
        assert!(
            errs.iter().any(|e| e.error_code == E0101_UNEXPECTED_TOKEN),
            "expected E0101_UNEXPECTED_TOKEN, got {errs:?}"
        );
    }

    #[test]
    fn parses_inline_mod_declarations_and_rejects_invalid_forms() {
        let src = r#"
      /// Outer module doc.
      mod helper {
        //! Inner module doc.
        use std::math;

        type Pair = (left: i64, right: i64);

        /// Doubles an integer.
        fn double(x: i64) -> i64 {
          x * 2
        }

        mod inner {
          fn triple(x: i64) -> i64 {
            x * 3
          }
        }
      }
    "#;
        let prog = parse_source("app.gob", src).expect("inline mod declaration must parse cleanly");
        assert_eq!(prog.items.len(), 1);
        let ast::Item::Mod(m) = &prog.items[0] else {
            panic!("expected Item::Mod, got {:?}", prog.items[0]);
        };
        assert_eq!(m.name, "helper");
        assert_eq!(m.doc.as_deref(), Some("Outer module doc."));
        assert_eq!(m.inner_doc.as_deref(), Some("Inner module doc."));
        assert_eq!(m.items.len(), 4);
        assert!(matches!(&m.items[0], ast::Item::Use(_)));
        assert!(matches!(&m.items[1], ast::Item::Type(_)));
        assert!(
            matches!(&m.items[2], ast::Item::Fn(f) if f.name == "double" && f.doc.as_deref() == Some("Doubles an integer."))
        );
        assert!(matches!(&m.items[3], ast::Item::Mod(inner) if inner.name == "inner"));

        // External declaration `mod foo;` is forbidden (E0109).
        let ext_errs =
            parse_source("app.gob", "mod foo;").expect_err("`mod foo;` must be rejected");
        assert!(
            ext_errs
                .iter()
                .any(|e| e.error_code == "E0109_FORBIDDEN_CONSTRUCT"
                    && e.hint
                        .as_deref()
                        .is_some_and(|h| h.contains("<stem>/foo.gob"))),
            "expected E0109 with <stem>/foo.gob hint, got {ext_errs:?}"
        );

        // PascalCase module name is rejected (E0101).
        let upper_errs =
            parse_source("app.gob", "mod Helper {}").expect_err("`mod Helper {}` must be rejected");
        assert!(
            upper_errs
                .iter()
                .any(|e| e.error_code == E0101_UNEXPECTED_TOKEN),
            "expected E0101 for PascalCase mod name, got {upper_errs:?}"
        );

        // `pub mod` is forbidden (E0101).
        let pub_errs =
            parse_source("app.gob", "pub mod helper {}").expect_err("`pub mod` must be rejected");
        assert!(
            pub_errs
                .iter()
                .any(|e| e.error_code == E0101_UNEXPECTED_TOKEN),
            "expected E0101 for `pub mod`, got {pub_errs:?}"
        );

        // `use` after non-`use` inside `mod` is rejected (E0113).
        let use_errs = parse_source("app.gob", "mod h { fn f() {} use std::math; }")
            .expect_err("misplaced `use` inside `mod` must be rejected");
        assert!(
            use_errs
                .iter()
                .any(|e| e.error_code == "E0113_MISPLACED_USE"),
            "expected E0113 for misplaced `use` inside `mod`, got {use_errs:?}"
        );
    }

    #[test]
    fn stdlib_pub_error_mentions_const_not_let() {
        let errs = parse_stdlib_source("library/std/sample.gob", "pub fn f() {}")
            .expect_err("`pub` modifier in stdlib must be rejected");
        let diag = errs
            .iter()
            .find(|e| e.error_code == E0101_UNEXPECTED_TOKEN)
            .expect("expected E0101_UNEXPECTED_TOKEN");
        let expected = diag.expected.as_deref().expect("expected field");
        assert!(
            expected.contains("or `const`"),
            "expected `or \\`const\\``, got {expected:?}"
        );
        assert!(
            !expected.contains("or `let`"),
            "unexpected `or \\`let\\`` in {expected:?}"
        );
    }

    #[test]
    fn builtin_trait_allowed_only_in_stdlib_and_embedded_traits_parse() {
        let ok = parse_stdlib_source(
      "library/std/traits.gob",
      "//! Built-in traits.\n/// Marker.\nbuiltin trait Empty {}\n/// Eq.\nbuiltin trait MyEq {\n  /// Compare.\n  fn eq(a: Self, b: Self) -> bool;\n}\n",
    )
    .expect("builtin trait must parse in stdlib mode");
        assert_eq!(ok.items.len(), 2);
        assert!(
            matches!(&ok.items[0], ast::Item::BuiltinTrait(t) if t.name == "Empty" && t.methods.is_empty())
        );
        assert!(
            matches!(&ok.items[1], ast::Item::BuiltinTrait(t) if t.name == "MyEq" && t.methods.len() == 1)
        );

        let user_err = parse_source("app.gob", "builtin trait Foo {}")
            .expect_err("builtin trait must fail in user code");
        assert!(
            user_err
                .iter()
                .any(|e| e.error_code == E0109_FORBIDDEN_CONSTRUCT)
        );

        let bare_stdlib_err = parse_stdlib_source("library/std/sample.gob", "trait Foo {}")
            .expect_err("plain trait must fail in stdlib mode");
        assert!(
            bare_stdlib_err
                .iter()
                .any(|e| e.error_code == E0109_FORBIDDEN_CONSTRUCT)
        );

        let pub_err = parse_stdlib_source("library/std/sample.gob", "pub builtin trait Foo {}")
            .expect_err("pub builtin trait must fail in stdlib mode");
        assert!(
            pub_err
                .iter()
                .any(|e| e.error_code == E0101_UNEXPECTED_TOKEN)
        );

        let ident_ok = parse_source("pub_ident.gob", "fn pub(pub: i64) -> i64 { pub }")
            .expect("`pub` must parse as an ordinary identifier");
        assert_eq!(ident_ok.items.len(), 1);

        let traits_src = stdlib::load_traits_source().expect("load_traits_source");
        let parsed = parse_stdlib_source("library/std/traits.gob", &traits_src)
            .expect("library/std/traits.gob must parse");
        assert_eq!(parsed.items.len(), 10);
        assert!(
            stdlib::STDLIB_MODULES
                .iter()
                .all(|&(m, _)| m != "traits" && m != "std::traits"),
            "traits.gob must be separated into STDLIB_TRAITS, not STDLIB_MODULES"
        );
        assert!(matches!(
            stdlib::load_stdlib_module_source("std::traits"),
            Ok(None)
        ));
    }

    #[test]
    fn lexes_raw_quotes_and_escaped_braces_in_interpolation_and_rejects_unterminated() {
        let ok_src = r#"
      use std::string;
      fn fmt(xs: Vec[String], a: String) -> String {
        let s1 = "{string::join(xs, "\n")}\n";
        let s2 = "eq={a == "\u{FFFD}\u{FFFD}"}";
        let s3 = "brace=${{VAR:-unset}}";
        let s4 = "{{literal}}";
        let s5 = "raw={r"a\nb"}";
        "{s1}{s2}|{s3}|{s4}|{s5}"
      }
    "#;
        let prog = parse_source("interp_quotes.gob", ok_src)
            .expect("raw unescaped quotes and doubled braces inside interpolation must parse");
        assert_eq!(prog.items.len(), 2);

        // Genuine unterminated string literals still fail with E0102_UNTERMINATED_STRING.
        for bad in [
            "fn f() -> String { \"hello\nworld\" }\n",
            "fn f(foo: i64) -> String { \"x={foo\" }\n",
        ] {
            let errs = parse_source("bad_str.gob", bad)
                .expect_err(&format!("expected unterminated string error for `{bad}`"));
            assert!(
                errs.iter()
                    .any(|e| e.error_code == "E0102_UNTERMINATED_STRING"),
                "for `{bad}`, expected E0102_UNTERMINATED_STRING, got {errs:?}"
            );
        }
    }
}
