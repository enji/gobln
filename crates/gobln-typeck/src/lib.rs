pub mod builtins;
pub mod checker;
pub mod closure;
pub mod custom_impl;
pub mod effects;
pub mod infer;
pub mod totality;
pub mod traits;
pub mod typed_ast;
pub mod types;

pub use builtins::{
    BUILTIN_FNS, BuiltinFnSpec, PRELUDE_SYMBOLS, PreludeKind, PreludeSymbol, find_builtin_fn,
    prelude_symbols,
};
pub use checker::check_program;
pub use typed_ast::{
    IntrinsicOp, TypedBlock, TypedContract, TypedEffectHandler, TypedEffectOpArm, TypedExpr,
    TypedExprKind, TypedFailedHandler, TypedFn, TypedInterpPart, TypedLambda, TypedMatchArm,
    TypedPattern, TypedPatternKind, TypedProgram, TypedStmt, TypedTest, TypedTraversal,
};
pub use types::{
    ClosureTy, EffectDef, EffectId, EffectOpSig, EnumDef, EnumId, ExternFnDef, ExternFnId, FnId,
    FnSig, ImplId, StructDef, TraitDef, TraitId, TraitImpl, Ty, TypeId, VariantDef,
};

#[cfg(test)]
mod tests {
    use gobln_syntax::diagnostic::{
        E0111_NON_CANONICAL_UNIT_PARAM, E0201_EFFECT_MISMATCH, E0202_TYPE_MISMATCH,
        E0205_NON_EXHAUSTIVE_MATCH, E0206_ARITY_MISMATCH, E0208_INVALID_OPERATION,
        E0209_INVALID_CONVERSION, E0211_INVALID_CONTINUATION, E0212_NON_STRUCTURAL_RECURSION,
        E0213_INVALID_CONTRACT, E0214_INVALID_FFI, E0303_UNSATISFIED_TRAIT_BOUND, E0501_TYPED_HOLE,
    };
    use gobln_syntax::parse_source;

    use super::*;

    #[test]
    fn checks_bidirectional_tuples_arrays_option_lift_defaults_and_pipes() {
        let src = r#"
      use std::collections::map::Map;

      type Point = (x: i64, y: i64) derive(Eq, Ord, Show);
      type Velocity = (dx: i64, dy: i64) derive(Eq, Show);
      type OptSpec = (short: Option[char] = None, help: String = "");

      enum Command derive(Eq, Show) {
        Quit,
        Move(x: i64, y: i64),
        Target(Point),
      }

      fn add(a: i64, b: i64) -> i64 {
        a + b
      }

      fn origin() -> Point {
        (0, 0)
      }

      fn eval(cmd: Command) -> i64 {
        let base: Point = (3, 4);
        let v = retag[Velocity](base);
        let opt_lifted: Option[i64] = 10;
        let spec: OptSpec = ();
        let spec2: OptSpec = ('v',);
        let arr = [1, 2, 3];
        let vec: Vec[i64] = [10, 20];
        let piped = 5.add(arr[2]).add(vec[1]);
        let n = match opt_lifted {
          Option::Some(x) -> x,
          Option::None -> 0,
        };
        match cmd {
          Command::Quit -> origin().x + v.dx + n + piped,
          Command::Move(x, y) -> x + y,
          Command::Target((a, b)) -> a + b,
        }
      }
    "#;
        let ast = parse_source("test.gob", src).expect("parse ok");
        let typed = check_program("test.gob", src, &ast).expect("typeck ok");
        // 3 user functions + 0 non-generic functions in `std.collections.map`
        // + 7 derived trait impl fns + 4 prelude `ErrorKind`/`Error` derives + 8 prelude `FileType`/`IoError`/`Metadata`/`DirEntry` derives
        // + 8 `std.io` fns (`path`, `file_name`, `file_type`, `to_error`, `print`, `println`, `eprint`, `eprintln`; generic `is_file`/`is_dir` are per call site)
        // + 5 prelude `Ordering` derives (`eq`, `cmp`, `hash_into`, `__hash_wrap`, `show`) + 2 prelude `ParseError` derives + 12 `std.string` fns
        // + 18 prelude `std.path` fns & `Path` derives/impl (`Eq`, `Ord`, `Hash`, `Show`; generic `strip_prefix` is instantiated per call site)
        // (all unused functions are pruned later by IR Reachability DCE)
        assert_eq!(typed.functions.len(), 68);
        assert!(typed.functions.iter().any(|f| f.name == "eval"));
    }

    #[test]
    fn checks_phase2_collections_traversals_and_static_array_bounds() {
        let src = r#"
      use std::collections::map::Map;
      use std::collections::set::Set;
      use std::collections::vec::{collect, fold, take_while, find, any, all};

      fn demo() -> i64 {
        let a = [10, 20, 30];
        let v: Vec[i64] = vec::from_array(a);
        let m: Map[i64, i64] = map::new().(map::insert)(1, 100);
        let s: Set[i64] = set::new().(set::insert)(1);
        let sum = (0..10)
          .collect(|x| { guard x % 2 == 0; x * 2 })
          .take_while(|y| y < 12)
          .fold(0, |acc, y| acc + y);
        let found = find(v, |x| x == 20);
        let ok = any(v, |x| x > 15) && all(v, |x| x > 0);
        let conv = converge(1, 10, |st| {
          if st >= 8 { Stop(st) } else { Continue(st * 2) }
        });
        if ok && set::contains(s, 1) {
          sum + array::get(a, 2) + (len(m) as i64)
        } else {
          0
        }
      }
    "#;
        let ast = parse_source("p2.gob", src).expect("parse ok");
        check_program("p2.gob", src, &ast).expect("phase 2 typeck ok");

        // Static bounds check on Array[T, N]
        let oob = "fn f() -> i64 { let a = [1, 2, 3]; a[5] }";
        let ast_oob = parse_source("oob.gob", oob).expect("parse ok");
        let errs = check_program("oob.gob", oob, &ast_oob).expect_err("static OOB must error");
        assert!(errs[0].message.contains("out of bounds"));
    }

    #[test]
    fn rejects_nested_option_auto_lift_and_unit_call_arg() {
        let src_nested = "fn f() -> Option[Option[i64]] { 42 }";
        let ast = parse_source("test.gob", src_nested).expect("parse ok");
        let errs = check_program("test.gob", src_nested, &ast)
            .expect_err("nested Option must not auto-lift");
        assert_eq!(errs[0].error_code, E0202_TYPE_MISMATCH);

        let src_unit_call = "fn zero() -> i64 { 1 } fn caller() -> i64 { zero(()) }";
        let ast2 = parse_source("test.gob", src_unit_call).expect("parse ok");
        let errs2 =
            check_program("test.gob", src_unit_call, &ast2).expect_err("zero(()) must fail");
        assert_eq!(errs2[0].error_code, E0111_NON_CANONICAL_UNIT_PARAM);

        // `main` must have Unit return and no parameters.
        let bad_main_ret = "fn main() -> i64 { 0 }";
        let ast3 = parse_source("bad_main.gob", bad_main_ret).expect("parse ok");
        let errs3 = check_program("bad_main.gob", bad_main_ret, &ast3)
            .expect_err("fn main() -> i64 must fail");
        assert_eq!(errs3[0].error_code, E0202_TYPE_MISMATCH);

        let bad_main_param = "fn main(x: i64) { let _ = x; }";
        let ast4 = parse_source("bad_main_p.gob", bad_main_param).expect("parse ok");
        let errs4 = check_program("bad_main_p.gob", bad_main_param, &ast4)
            .expect_err("fn main(x: i64) must fail");
        assert_eq!(errs4[0].error_code, E0206_ARITY_MISMATCH);
    }

    #[test]
    fn enforces_nominal_separation_and_conversion_rules() {
        let src = r#"
      type Point = (x: i64, y: i64);
      type Velocity = (dx: i64, dy: i64);
      fn bad(p: Point) -> Velocity {
        p
      }
    "#;
        let ast = parse_source("test.gob", src).expect("parse ok");
        let errs = check_program("test.gob", src, &ast)
            .expect_err("Point must not coerce implicitly to Velocity");
        assert_eq!(errs[0].error_code, E0202_TYPE_MISMATCH);

        let src_bad_widen = "fn f(x: i64) -> i32 { widen[i32](x) }";
        let ast2 = parse_source("test.gob", src_bad_widen).expect("parse ok");
        let errs2 =
            check_program("test.gob", src_bad_widen, &ast2).expect_err("widen i64->i32 must fail");
        assert_eq!(errs2[0].error_code, E0209_INVALID_CONVERSION);
    }

    #[test]
    fn detects_non_exhaustive_enum_match() {
        let src = r#"
      enum Color { Red, Green, Blue }
      fn code(c: Color) -> i64 {
        match c {
          Color::Red -> 1,
          Color::Green -> 2,
        }
      }
    "#;
        let ast = parse_source("test.gob", src).expect("parse ok");
        let errs = check_program("test.gob", src, &ast).expect_err("should fail exhaustiveness");
        assert_eq!(errs[0].error_code, E0205_NON_EXHAUSTIVE_MATCH);
        assert!(
            errs[0]
                .hint
                .as_deref()
                .unwrap_or("")
                .contains("Color::Blue")
        );
    }

    #[test]
    fn detects_type_mismatch_and_typed_hole() {
        let src = r#"
      fn f(x: i64) -> i64 {
        let b: bool = x;
        ?missing
      }
    "#;
        let ast = parse_source("test.gob", src).expect("parse ok");
        let errs = check_program("test.gob", src, &ast).expect_err("should report errors");
        assert!(errs.iter().any(|e| e.error_code == E0202_TYPE_MISMATCH));
        let hole = errs
            .iter()
            .find(|e| e.error_code == E0501_TYPED_HOLE)
            .expect("hole diagnostic");
        assert_eq!(hole.expected.as_deref(), Some("i64"));
        assert!(hole.hint.as_deref().unwrap_or("").contains("x: i64"));
    }

    #[test]
    fn checks_phase3_closed_traits_derives_holes_and_test_blocks() {
        let bad_bound = "fn f[T: Iterable](x: T) -> T { x }";
        let ast = parse_source("bb.gob", bad_bound).unwrap();
        let errs = check_program("bb.gob", bad_bound, &ast).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND)
        );

        let derive_only_bound = "fn f[T: Discriminant](x: T) -> T { x }";
        let ast = parse_source("dob.gob", derive_only_bound).unwrap();
        let errs = check_program("dob.gob", derive_only_bound, &ast).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND)
        );

        let bad_derive = r#"
      type NoEq = (x: i64);
      type Wrap = (inner: NoEq) derive(Eq);
    "#;
        let ast = parse_source("bd.gob", bad_derive).unwrap();
        let errs = check_program("bd.gob", bad_derive, &ast).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND)
        );

        let bad_interp = r#"
      type Secret = (x: i64);
      fn f(s: Secret) -> String { "val={s}" }
    "#;
        let ast = parse_source("bi.gob", bad_interp).unwrap();
        let errs = check_program("bi.gob", bad_interp, &ast).unwrap_err();
        assert!(
            errs.iter()
                .any(|e| e.error_code == E0303_UNSATISFIED_TRAIT_BOUND)
        );

        let hole_src = r#"
      fn helper(a: i64) -> i64 { a + 1 }
      fn other() -> bool { true }
      fn compute() -> i64 {
        let count: i64 = 42;
        let flag: bool = false;
        ?answer
      }
    "#;
        let ast = parse_source("hole.gob", hole_src).unwrap();
        let errs = check_program("hole.gob", hole_src, &ast).unwrap_err();
        let h = errs
            .iter()
            .find(|e| e.error_code == E0501_TYPED_HOLE)
            .unwrap();
        assert_eq!(h.expected.as_deref(), Some("i64"));
        assert!(h.suggestions.iter().any(|s| s.contains("count: i64")));
        assert!(
            h.suggestions
                .iter()
                .any(|s| s.contains("helper(a: i64) -> i64"))
        );
        assert!(!h.suggestions.iter().any(|s| s.contains("flag")));
    }

    #[test]
    fn checks_phase4_effects_ffi_totality_and_contracts() {
        let ok_src = r#"
      use std::error::{Error, Result, context, catch};
      use std::io::{Console};

      type CPoint = (x: i32, y: i32) derive(CRepr, Eq);
      extern "C" {
        fn c_add(a: i32, b: i32) -> i32;
      }

      effect Store {
        fn read(k: i64) -> i64;
      }

      enum Tree {
        Leaf(i64),
        Node(Tree, Tree),
      }

      fn tree_sum(t: Tree) -> i64 {
        match t {
          Tree::Leaf(v) -> v,
          Tree::Node(l, r) -> tree_sum(l) + tree_sum(r),
        }
      }

      fn mutual_a(t: Tree) -> i64 {
        match t {
          Tree::Leaf(v) -> v,
          Tree::Node(l, r) -> mutual_b(l) + mutual_b(r),
        }
      }

      fn mutual_b(t: Tree) -> i64 {
        match t {
          Tree::Leaf(v) -> v + 1,
          Tree::Node(l, r) -> mutual_a(l) + mutual_a(r),
        }
      }

      fn safe_div(a: i64, b: i64) -> i64
        requires b != 0
        ensures result * b <= a || result * b >= a
      {
        a / b
      }

      fn call_ffi() -> i32 with(Ffi) {
        c_add(1i32, 2i32)
      }

      fn run_all() -> i64 {
        let base = 10;
        let x = handle { Store::read(5) } {
          Store::read(k) -> resume(k + base),
        };
        x + safe_div(20, 4)
      }
    "#;
        let ast = parse_source("p4_ok.gob", ok_src).expect("parse ok");
        check_program("p4_ok.gob", ok_src, &ast)
            .expect("Phase 4 valid program must type-check cleanly");

        let bad_cases = [
            // Unhandled effect
            (
                "effect E { fn op() -> i64; } fn f() -> i64 { E::op() }",
                E0201_EFFECT_MISMATCH,
            ),
            // Multi-shot resume
            (
                "effect E { fn op() -> i64; } fn f() -> i64 { handle { E::op() } { E::op() -> resume(1) + resume(2) } }",
                E0211_INVALID_CONTINUATION,
            ),
            // Non-tail resume
            (
                "effect E { fn op() -> i64; } fn f() -> i64 { handle { E::op() } { E::op() -> { let a = resume(1); a + 1 } } }",
                E0211_INVALID_CONTINUATION,
            ),
            // Escaping resume
            (
                "effect E { fn op() -> i64; } fn f() -> i64 { handle { E::op() } { E::op() -> { let f = resume; 1 } } }",
                E0211_INVALID_CONTINUATION,
            ),
            // Missing with(Ffi) on extern "C" call
            (
                "extern \"C\" { fn c_f(x: i32) -> i32; } fn f() -> i32 { c_f(1i32) }",
                E0201_EFFECT_MISMATCH,
            ),
            // Non-CRepr type in extern "C"
            (
                "type Bad = (s: String); extern \"C\" { fn c_f(b: Bad) -> i32; }",
                E0214_INVALID_FFI,
            ),
            // Non-terminating self-recursion without with(Diverge) (`n == 0` guard underflows on negative `n`)
            (
                "fn bad_rec(n: i64) -> i64 { if n == 0 { 0 } else { bad_rec(n - 1) } }",
                E0212_NON_STRUCTURAL_RECURSION,
            ),
            // Non-structural mutual recursion without with(Diverge)
            (
                "fn ma(n: i64) -> i64 { mb(n) } fn mb(n: i64) -> i64 { ma(n) }",
                E0212_NON_STRUCTURAL_RECURSION,
            ),
            // Effectful contract
            (
                "effect E { fn op() -> bool; } fn f(x: i64) -> i64 requires E::op() { x }",
                E0213_INVALID_CONTRACT,
            ),
            // Non-bool contract
            (
                "fn f(x: i64) -> i64 requires x + 1 { x }",
                E0213_INVALID_CONTRACT,
            ),
        ];

        for (src, expected_code) in bad_cases {
            let ast = parse_source("bad.gob", src).expect("parse ok");
            let errs = check_program("bad.gob", src, &ast)
                .expect_err(&format!("expected error for `{src}`"));
            assert!(
                errs.iter().any(|e| e.error_code == expected_code),
                "for `{src}`, expected {expected_code}, got {errs:?}"
            );
        }
    }

    #[test]
    fn checks_rev_and_bitwise_type_rules() {
        let ok_src = r#"
      fn demo() -> i64 {
        let a: i32 = (~5i32 & 0xFFi32) ^ (1i32 << 3i32) | (-16i32 >> 2i32);
        let b: u64 = ((1u64 << 63u64) >> 63u64) | (~0u64 & 7u64);
        let c: i64 = (0..5).rev().sum() + (0..).take(4).rev().sum() + [1, 2, 3].rev().sum();
        widen[i64](a) + c + if b > 0u64 { 1 } else { 0 }
      }
    "#;
        let ast = parse_source("ok_rev_bit.gob", ok_src).expect("parse ok");
        check_program("ok_rev_bit.gob", ok_src, &ast).expect("typeck ok");

        let bad_cases = [
            // Unbounded RangeFrom cannot be reversed
            (
                "fn f() -> Vec[i64] { (0..).rev() }",
                E0208_INVALID_OPERATION,
            ),
            (
                "fn f() -> Vec[i64] { (0..).map(|x| x * 2).rev() }",
                E0208_INVALID_OPERATION,
            ),
            // Bitwise NOT `~` rejects bool and floats (`!` is for bool)
            ("fn f() -> bool { ~true }", E0208_INVALID_OPERATION),
            ("fn f() -> f64 { ~1.5 }", E0208_INVALID_OPERATION),
            // Logical NOT `!` stays bool-only
            ("fn f() -> bool { !42 }", E0202_TYPE_MISMATCH),
            // Bitwise binary ops reject floats and mismatched integer widths
            ("fn f() -> f64 { 1.5 & 2.5 }", E0208_INVALID_OPERATION),
            ("fn f() -> f64 { 1.5 | 2.5 }", E0208_INVALID_OPERATION),
            ("fn f() -> f64 { 1.5 ^ 2.5 }", E0208_INVALID_OPERATION),
            ("fn f() -> f64 { 1.5 << 1.0 }", E0208_INVALID_OPERATION),
            ("fn f() -> f64 { 1.5 >> 1.0 }", E0208_INVALID_OPERATION),
            ("fn f() -> i32 { 1i32 & 1i64 }", E0202_TYPE_MISMATCH),
            ("fn f() -> u64 { 1u64 << 2i64 }", E0202_TYPE_MISMATCH),
        ];
        for (src, code) in bad_cases {
            let ast = parse_source("bad_rev_bit.gob", src).expect("parse ok");
            let errs = check_program("bad_rev_bit.gob", src, &ast)
                .expect_err(&format!("expected error for `{src}`"));
            assert!(
                errs.iter().any(|e| e.error_code == code),
                "for `{src}`, expected {code}, got {errs:?}"
            );
        }
    }

    #[test]
    fn checks_arithmetic_termination_rules_and_rejects_unsafe_recursion() {
        // 1. Provably terminating arithmetic recursions MUST pass WITHOUT `with(Diverge)`!
        let ok_src = r#"
      fn reverse_num(n: i64, acc: i64) -> i64 {
        if n == 0 { acc } else { reverse_num(n / 10, acc * 10 + n % 10) }
      }

      fn gcd(a: i64, b: i64) -> i64 {
        if b == 0 { a } else { gcd(b, a % b) }
      }

      fn count_bits_u64(n: u64) -> u64 {
        if n != 0u64 { (n & 1u64) + count_bits_u64(n >> 1u64) } else { 0u64 }
      }

      fn count_bits_pos_i64(n: i64) -> i64 {
        if n > 0 { (n & 1) + count_bits_pos_i64(n >> 1) } else { 0 }
      }

      fn count_bits_pos_i32(n: i32) -> i32 {
        if n >= 1i32 { (n & 1i32) + count_bits_pos_i32(n >> 1i32) } else { 0i32 }
      }

      fn countdown3(n: i64) -> i64 {
        if n > 0 { 1 + countdown3(n - 3) } else { 0 }
      }

      fn countdown_else(n: i64) -> i64 {
        if n <= 0 { 0 } else { n + countdown_else(n - 1) }
      }

      fn fib_pos(n: i64) -> i64 {
        if n > 1 { fib_pos(n - 1) + fib_pos(n - 2) } else { n }
      }

      fn logical_guards(n: i64, flag: bool) -> i64 {
        if !(n <= 0) && flag {
          logical_guards(n - 1, flag)
        } else if n == 0 || flag {
          0
        } else {
          logical_guards(n / 2, flag)
        }
      }

      fn match_zero_div(n: i64) -> i64 {
        match n {
          0 -> 0,
          _ -> 1 + match_zero_div(n / 10),
        }
      }
    "#;
        let ast = parse_source("arith_ok.gob", ok_src).expect("parse ok");
        check_program("arith_ok.gob", ok_src, &ast)
            .expect("all provably terminating arithmetic recursions must pass");

        // 2. Unsafe recursions MUST be rejected with E0212_NON_STRUCTURAL_RECURSION!
        let bad_cases = [
            // Missing base case on division
            "fn bad1(n: i64) -> i64 { bad1(n / 10) }",
            // Signed arithmetic right shift with only `n != 0` guard (loops forever on -1!)
            "fn bad2(n: i64) -> i64 { if n == 0 { 0 } else { bad2(n >> 1) } }",
            "fn bad2_i32(n: i32) -> i32 { if n != 0i32 { bad2_i32(n >> 1i32) } else { 0i32 } }",
            // Division by 1 or variable divisor
            "fn bad_div1(n: i64) -> i64 { if n == 0 { 0 } else { bad_div1(n / 1) } }",
            "fn bad_divk(n: i64, k: i64) -> i64 { if n == 0 { 0 } else { bad_divk(n / k, k) } }",
            // Subtraction with only `n != 0` guard (underflows on negative n!)
            "fn bad3(n: i64) -> i64 { if n == 0 { 0 } else { bad3(n - 1) } }",
            // Shift by 0 or >= bitwidth
            "fn bad_sh0(n: u64) -> u64 { if n != 0u64 { bad_sh0(n >> 0u64) } else { 0u64 } }",
            "fn bad_sh64(n: u64) -> u64 { if n != 0u64 { bad_sh64(n >> 64u64) } else { 0u64 } }",
            "fn bad_sh32(n: i32) -> i32 { if n > 0i32 { bad_sh32(n >> 32i32) } else { 0i32 } }",
            // Shadowing `n` inside branch invalidates guard/parameter identity
            "fn bad_shadow_in(n: i64) -> i64 { if n == 0 { 0 } else { let n = n + 1; bad_shadow_in(n / 10) } }",
            "fn bad_shadow_pre(n: i64) -> i64 { let n = n + 1; if n > 0 { bad_shadow_pre(n - 1) } else { 0 } }",
            // Multiple recursive calls shrinking DIFFERENT parameters
            "fn bad_multi(a: i64, b: i64) -> i64 { if a > 0 && b > 0 { bad_multi(a - 1, b + 1) + bad_multi(a + 1, b - 1) } else { 0 } }",
            // Incompatible measures (n=1 -> -9 -> 100 % -9 = 1 -> infinite loop!)
            "fn bad_mix(n: i64) -> i64 { if n > 0 { bad_mix(n - 10) } else if n < 0 { bad_mix(100 % n) } else { 0 } }",
            // Unsigned subtraction underflow (`1u64 - 3u64` wraps!)
            "fn bad_u_sub(n: u64) -> u64 { if n > 0u64 { bad_u_sub(n - 3u64) } else { 0u64 } }",
            // Modulo without `b != 0` guard
            "fn bad_gcd(a: i64, b: i64) -> i64 { bad_gcd(b, a % b) }",
        ];
        for src in bad_cases {
            let ast = parse_source("arith_bad.gob", src).expect("parse ok");
            let errs = check_program("arith_bad.gob", src, &ast)
                .expect_err(&format!("expected E0212 for `{src}`"));
            assert!(
                errs.iter()
                    .any(|e| e.error_code == E0212_NON_STRUCTURAL_RECURSION),
                "for `{src}`, expected E0212_NON_STRUCTURAL_RECURSION, got {errs:?}"
            );
        }
    }

    #[test]
    fn checks_bidirectional_empty_array_unification_and_explicit_type_args() {
        let ok_src = r#"
      use std::collections::deque::Deque;
      use std::collections::map::Map;

      fn id[T](x: T) -> T { x }
      fn push_one[T](xs: Vec[T], x: T) -> Vec[T] { vec::push(xs, x) }

      fn demo() -> i64 {
        // 1. Cross-arg unification in `foldb` (no annotation on `[]`!)
        let (last, primes) = (2..).foldb((2, []), |(last, primes), p| {
          if p > 10 {
            Stop((last, primes))
          } else {
            Continue((p, vec::push(primes, p)))
          }
        });

        // 2. Cross-arg unification in `fold`, `scan`, `scanb`
        let f_vec = (1..4).fold([], |acc, x| vec::push(acc, x));
        let s_vec = (1..3).scan([], |acc, x| vec::push(acc, x)).collect();
        let sb_vec = (1..5).scanb([], |acc, x| {
          let next = vec::push(acc, x);
          if x >= 2 { Stop(next) } else { Continue(next) }
        }).collect();

        // 3. Deferred unification across `let` + generic calls
        let empty = [];
        let pushed = push_one(empty, 99);
        let v_inferred = vec::new();
        let v_inferred2 = vec::push(v_inferred, 7);
        let d_inferred = deque::new();
        let d_inferred2 = deque::push_back(d_inferred, 5u64);

        // 4. Explicit type args on `vec::new[T]()`, `deque::new[T]()`, `map::new[K, V]()`, `id[T](x)`
        let v_exp = vec::new[i64]();
        let d_exp = deque::new[u64]();
        let m_exp = map::new[String, i64]();
        let x = id[i64](last);

        let total_len = len(primes) + len(f_vec) + len(s_vec) + len(sb_vec)
          + len(pushed) + len(v_inferred2) + len(d_inferred2)
          + len(v_exp) + len(d_exp) + len(m_exp);
        x + (total_len as i64)
      }
    "#;
        let ast = parse_source("bidir_ok.gob", ok_src).expect("parse ok");
        check_program("bidir_ok.gob", ok_src, &ast)
            .expect("bidirectional unification and explicit type args must pass");

        // Unconstrained empty `[]` or `vec.new()` must report clear E0202 at function end.
        for bad in [
            "fn f() { let _xs = []; }",
            "fn f() { let _v = vec::new(); }",
        ] {
            let ast = parse_source("unconstrained.gob", bad).expect("parse ok");
            let errs = check_program("unconstrained.gob", bad, &ast)
                .expect_err(&format!("expected error for `{bad}`"));
            assert!(
                errs.iter().any(|e| e.error_code == E0202_TYPE_MISMATCH),
                "expected E0202 for `{bad}`, got {errs:?}"
            );
        }

        // Type argument arity mismatches must fail with E0206_ARITY_MISMATCH.
        let arity_bad = [
            "fn f() { let _ = vec::new[i64, i32](); }",
            "use std::collections::deque::Deque; fn f() { let _ = deque::new[i64, i32](); }",
            "fn f() { let _ = map::new[i64](); }",
            "fn id[T](x: T) -> T { x } fn f() -> i64 { id[i64, i32](1) }",
            "fn plain(x: i64) -> i64 { x } fn f() -> i64 { plain[i64](1) }",
        ];
        for bad in arity_bad {
            let ast = parse_source("arity_bad.gob", bad).expect("parse ok");
            let errs = check_program("arity_bad.gob", bad, &ast)
                .expect_err(&format!("expected error for `{bad}`"));
            assert!(
                errs.iter().any(|e| e.error_code == E0206_ARITY_MISMATCH),
                "expected E0206 for `{bad}`, got {errs:?}"
            );
        }
    }

    #[test]
    fn checks_unsigned_types_static_len_and_prelude_variant_typo_errors() {
        let ok_src = r#"
      use std::collections::deque::Deque;
      use std::collections::map::Map;
      use std::collections::set::Set;

      type RingBuf = (size: usize);

      fn ring_len(rb: RingBuf) -> usize {
        rb.size
      }

      fn demo(xs: Vec[u8]) -> usize {
        let a: u8 = 255u8;
        let b: u16 = 60000;
        let c: u32 = 4000000000u32;
        let d: u64 = 100u64;
        let _sh = a >> 1;
        let _cmp = 200u8 > 100u8;
        let _sat = 0usize.saturating_sub(1);
        let _cast = (a as usize) + (b as usize) + (c as usize) + (d as usize);
        let _first = xs[0];
        let _sum_idx = (0..len(xs)).fold(0usize, |acc, i| acc + i);
        let rb: RingBuf = (7,);
        let _tl = ring_len(rb) + rb.ring_len();
        let _emp = is_empty(xs);
        let opt: Option[usize] = Some(1);
        let v1 = match opt {
          Some(x) -> x,
          None -> 0,
        };
        let res: Result[usize, String] = Ok(2);
        let v2 = match res {
          Ok(x) -> x,
          Err(_) -> 0,
        };
        let st: Step[usize] = Continue(3);
        let v3 = match st {
          Continue(x) -> x,
          Stop(x) -> x,
        };
        v1 + v2 + v3 + ring_len(rb)
      }
    "#;
        let ast = parse_source("u_len_ok.gob", ok_src).expect("parse ok");
        check_program("u_len_ok.gob", ok_src, &ast)
            .expect("unsigned types, static len, and prelude variants must typecheck");

        // Calling prelude `len` on an unsupported custom type reports E0208_INVALID_OPERATION.
        let bad_len = "type RingBuf = (size: usize);\nfn f(rb: RingBuf) -> usize { len(rb) }";
        let ast = parse_source("bad_len.gob", bad_len).expect("parse bad_len");
        let errs = check_program("bad_len.gob", bad_len, &ast).expect_err("len(RingBuf) must fail");
        assert!(errs.iter().any(|e| e.error_code == E0208_INVALID_OPERATION));

        // Implicit conversion / signed-unsigned mixing / unary neg on unsigned / non-usize index must error.
        let bad_type_cases = [
            (
                "fn f(a: u8, b: u16) -> u16 { a + b }",
                "E0202_TYPE_MISMATCH",
            ),
            (
                "fn f(a: i64, b: usize) -> i64 { a + b }",
                "E0202_TYPE_MISMATCH",
            ),
            (
                "fn f(a: u32, b: i32) -> u32 { a + b }",
                "E0202_TYPE_MISMATCH",
            ),
            (
                "fn f(xs: Vec[i64], i: i64) -> i64 { xs[i] }",
                "E0202_TYPE_MISMATCH",
            ),
            ("fn f(x: u8) -> u8 { -x }", "E0208_INVALID_OPERATION"),
            ("fn f(x: usize) -> usize { -x }", "E0208_INVALID_OPERATION"),
            ("fn f() -> u8 { 256 }", "E0103_INVALID_LITERAL"),
            ("fn f() -> u16 { 70000 }", "E0103_INVALID_LITERAL"),
            (
                "enum Color { Red } fn f() -> usize { Color::Red as usize }",
                "E0209_INVALID_CONVERSION",
            ),
        ];
        for (bad, code) in bad_type_cases {
            let ast = parse_source("u_bad.gob", bad).expect("parse ok");
            let errs = check_program("u_bad.gob", bad, &ast)
                .expect_err(&format!("expected {code} for `{bad}`"));
            assert!(
                errs.iter().any(|e| e.error_code == code),
                "expected {code} for `{bad}`, got {errs:?}"
            );
        }

        // Lowercase prelude variant typos in `match` arm patterns MUST fail compilation!
        let typo_cases = [
            "fn f(x: Option[i64]) -> i64 { match x { Some(v) -> v, none -> 0 } }",
            "fn f(x: Option[i64]) -> i64 { match x { None -> 0, some -> 1 } }",
            "fn f(x: Result[i64, String]) -> i64 { match x { Ok(v) -> v, err -> 0 } }",
            "fn f(x: Result[i64, String]) -> i64 { match x { Err(_) -> 0, ok -> 1 } }",
            "fn f(x: Step[i64]) -> i64 { match x { Continue(v) -> v, stop -> 0 } }",
        ];
        for bad in typo_cases {
            let ast = parse_source("typo.gob", bad).expect("parse ok");
            let errs = check_program("typo.gob", bad, &ast)
                .expect_err(&format!("expected typo error for `{bad}`"));
            assert!(
                errs.iter()
                    .any(|e| e.error_code == "E0203_UNDEFINED_SYMBOL"),
                "expected E0203 for `{bad}`, got {errs:?}"
            );
        }
        // Lowercase `continue` in `match` is also rejected at compile time (lexer forbidden keyword).
        let cont_bad = "fn f(x: Step[i64]) -> i64 { match x { Stop(v) -> v, continue -> 0 } }";
        assert!(
            parse_source("typo_cont.gob", cont_bad).is_err(),
            "lowercase `continue` in match arm must fail compilation"
        );
    }

    #[test]
    fn checks_fs_prelude_api_and_effect_aliases() {
        let src = r#"
      use std::io::{{Clock, file_name, path}};
      effect CustomNet {{
        fn ping(host: String) -> bool;
      }}
      effect AppIo = Fs + CustomNet + Clock;
      effect SuperIo = Io + Clock;"#
            .replace("{{", "{")
            .replace("}}", "}");
        let src = format!(
            "{src}\n{}",
            r#"
      fn helper_fs(p: String) -> Result[String, IoError] with(Fs) {
        Fs::read_to_string(p)
      }

      fn helper_console(s: String) with(Console) {
        Console::println(s);
      }

      fn uses_explicit_pair(p: String) with(Console, Fs) {
        uses_prelude_io(p);
      }

      fn uses_prelude_io(p: String) with(Io) {
        match helper_fs(p) {
          Ok(s) -> helper_console(s),
          Err(e) -> helper_console(Show::show(e)),
        };
      }

      fn uses_app_io(p: String) with(AppIo, Diverge) {
        let _b = CustomNet::ping(p);
        let _t = Clock::now_ms();
        let _r = Fs::exists(p);
        let _rd = Fs::read_dir(p);
      }

      fn uses_dir_entry(e: DirEntry) -> String {
        let _a = e.path;
        let _b = e.file_name;
        let _c = path(e);
        let _d = file_name(e);
        let _e = DirEntry::path(e);
        DirEntry::file_name(e)
      }

      fn uses_super_io(p: String) with(SuperIo) {
        uses_explicit_pair(p);
        uses_prelude_io(p);
        let _t = Clock::now_ms();
      }
    "#
        );
        let ast = parse_source("fs_alias.gob", &src).expect("parse ok");
        let typed = check_program("fs_alias.gob", &src, &ast).expect("typeck ok");

        // Verify all effect aliases are completely flattened/erased in TypedFn.effects.
        let io_fn = typed
            .functions
            .iter()
            .find(|f| f.name == "uses_prelude_io")
            .unwrap();
        assert_eq!(io_fn.effects, vec!["Console".to_string(), "Fs".to_string()]);
        let super_fn = typed
            .functions
            .iter()
            .find(|f| f.name == "uses_super_io")
            .unwrap();
        assert_eq!(
            super_fn.effects,
            vec!["Clock".to_string(), "Console".to_string(), "Fs".to_string()]
        );
        let app_fn = typed
            .functions
            .iter()
            .find(|f| f.name == "uses_app_io")
            .unwrap();
        assert_eq!(
            app_fn.effects,
            vec![
                "Clock".to_string(),
                "CustomNet".to_string(),
                "Diverge".to_string(),
                "Fs".to_string()
            ]
        );

        // Pure function calling Fs.* must fail with E0201_EFFECT_MISMATCH.
        let pure_bad = r#"
      fn bad(p: String) -> Result[bool, IoError] {
        Fs::exists(p)
      }
    "#;
        let ast_bad = parse_source("pure_fs.gob", pure_bad).expect("parse ok");
        let errs =
            check_program("pure_fs.gob", pure_bad, &ast_bad).expect_err("pure Fs call must fail");
        assert!(
            errs.iter().any(|e| e.error_code == "E0201_EFFECT_MISMATCH"),
            "got {errs:?}"
        );

        // Cyclic effect alias must fail with a clear cycle error.
        let cyc = r#"
      effect A = B + Console;
      effect B = A;
      fn f() with(A) {
        Console::println("x");
      }
    "#;
        let ast_cyc = parse_source("cyc.gob", cyc).expect("parse ok");
        let errs =
            check_program("cyc.gob", cyc, &ast_cyc).expect_err("cyclic effect alias must fail");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("cyclic effect alias")),
            "expected cyclic effect alias error, got {errs:?}"
        );

        // Undefined effect in effect alias must fail with E0203_UNDEFINED_SYMBOL.
        let undef = r#"
      effect Bad = Fs + DoesNotExist;
      fn f() with(Bad) {
        let _ = Fs::exists("a");
      }
    "#;
        let ast_undef = parse_source("undef.gob", undef).expect("parse ok");
        let errs = check_program("undef.gob", undef, &ast_undef)
            .expect_err("undefined effect in alias must fail");
        assert!(
            errs.iter()
                .any(|e| e.error_code == "E0203_UNDEFINED_SYMBOL"),
            "expected E0203, got {errs:?}"
        );
    }

    #[test]
    fn checks_postfix_try_option_ok_or_multi_failed_and_diagnostics() {
        let ok_src = r#"
      type NumParseError = (msg: String) derive(Eq, Show);

      fn parse_num(s: String) -> Result[i64, NumParseError] {
        if s == "42" { Ok(42) } else { Err(("bad",)) }
      }

      fn read_and_parse(path: String, opt: Option[i64]) -> i64 with(Fs, Failed[IoError], Failed[NumParseError]) {
        let lines = Fs::read_to_string(path)?.(string::lines)();
        let _raw = path.(Fs::read_to_string)()?;
        let _or_fail = Fs::read_to_string(path).(Result::or_fail)();
        let a = parse_num(lines[0])?;
        let miss: NumParseError = ("missing",);
        let b = opt.(Option::ok_or)(miss)?;
        a + b
      }
    "#;
        let ast = parse_source("try_ok.gob", ok_src).expect("parse ok");
        let typed = check_program("try_ok.gob", ok_src, &ast).expect("typeck ok");
        let f = typed
            .functions
            .iter()
            .find(|f| f.name == "read_and_parse")
            .unwrap();
        assert_eq!(
            f.failed_err_tys.len(),
            2,
            "must collect both IoError and ParseError"
        );

        // 1. Missing `with(Failed[E])` must fail with E0201_EFFECT_MISMATCH.
        let no_eff = r#"
      fn bad(r: Result[i64, String]) -> i64 {
        r?
      }
    "#;
        let ast1 = parse_source("no_eff.gob", no_eff).expect("parse ok");
        let errs1 =
            check_program("no_eff.gob", no_eff, &ast1).expect_err("missing Failed[E] must fail");
        assert!(
            errs1
                .iter()
                .any(|e| e.error_code == "E0201_EFFECT_MISMATCH"),
            "got {errs1:?}"
        );

        // 2. Applying `?` directly to `Option[T]` must fail with explicit `Option.ok_or(opt, err)?` guidance.
        let opt_try = r#"
      fn bad_opt(o: Option[i64]) -> i64 with(Failed[String]) {
        o?
      }
    "#;
        let ast2 = parse_source("opt_try.gob", opt_try).expect("parse ok");
        let errs2 = check_program("opt_try.gob", opt_try, &ast2).expect_err("Option? must fail");
        assert!(
            errs2.iter().any(|e| e.error_code == "E0202_TYPE_MISMATCH"
                && e.message.contains("Option::ok_or(opt, err)?")),
            "got {errs2:?}"
        );

        // 3. Applying `?` to non-Result primitive (`i64`) must fail with E0202_TYPE_MISMATCH.
        let int_try = r#"
      fn bad_int(x: i64) -> i64 with(Failed[String]) {
        x?
      }
    "#;
        let ast3 = parse_source("int_try.gob", int_try).expect("parse ok");
        let errs3 = check_program("int_try.gob", int_try, &ast3).expect_err("i64? must fail");
        assert!(
            errs3.iter().any(|e| e.error_code == "E0202_TYPE_MISMATCH"),
            "got {errs3:?}"
        );
    }

    #[test]
    fn typechecks_byte_literals_enumerate_removal_aggregations_and_windows_errors() {
        // 1. `b'0'` is strictly `u8` (never coerces implicitly to `i64`).
        let bad_byte_coerce = "fn bad() -> i64 { b'0' }";
        let ast = parse_source("b_coerce.gob", bad_byte_coerce).expect("parse ok");
        let errs = check_program("b_coerce.gob", bad_byte_coerce, &ast)
            .expect_err("b'0' as i64 must fail");
        assert!(
            errs.iter().any(|e| e.error_code == "E0202_TYPE_MISMATCH"),
            "got {errs:?}"
        );

        // 2. `char` arithmetic `'9' - '0'` remains disallowed.
        let bad_char_arith = "fn bad() -> i64 { '9' - '0' }";
        let ast = parse_source("c_arith.gob", bad_char_arith).expect("parse ok");
        assert!(check_program("c_arith.gob", bad_char_arith, &ast).is_err());

        // 3. `enumerate` is removed and emits a helpful `zip_with_index` hint.
        let bad_enum = "fn bad(xs: Vec[i64]) { let _ = xs.enumerate(); }";
        let ast = parse_source("enum_err.gob", bad_enum).expect("parse ok");
        let errs = check_program("enum_err.gob", bad_enum, &ast).expect_err("enumerate must fail");
        assert!(
            errs.iter().any(|e| {
                e.error_code == "E0203_UNDEFINED_SYMBOL"
                    && e.hint.as_deref().is_some_and(|h| {
                        h.contains("zip_with_index") && h.contains("(item, index)")
                    })
            }),
            "expected zip_with_index hint for enumerate, got {errs:?}"
        );

        // 4. `sum`, `product`, `max`, `min` reject unbounded `RangeFrom[T]`.
        for op in ["sum", "product", "max", "min"] {
            let src = format!("fn bad() {{ let _ = (0..).{op}(); }}");
            let ast = parse_source("unbounded.gob", &src).expect("parse ok");
            let errs = check_program("unbounded.gob", &src, &ast)
                .expect_err(&format!("{op} on 0.. must fail"));
            assert!(
                errs.iter()
                    .any(|e| e.error_code == "E0208_INVALID_OPERATION"),
                "{op} expected E0208_INVALID_OPERATION, got {errs:?}"
            );
        }

        // 5. `windows` rejects non-Vec/Slice inputs (e.g. `Range`).
        let bad_win = "fn bad() { let _ = (0..10).windows(3); }";
        let ast = parse_source("bad_win.gob", bad_win).expect("parse ok");
        let errs =
            check_program("bad_win.gob", bad_win, &ast).expect_err("windows on Range must fail");
        assert!(
            errs.iter()
                .any(|e| e.error_code == "E0208_INVALID_OPERATION"),
            "got {errs:?}"
        );
    }

    #[test]
    fn typechecks_get_or_get_or_else_hints_effects_and_zip_with_index_range_from() {
        // 1. Removed `unwrap_or` / `unwrap_or_else` emit helpful `get_or` / `get_or_else` hints.
        for (bad, expected_hint) in [
            (
                "fn bad(o: Option[i64]) -> i64 { Option::unwrap_or(o, 0) }",
                "get_or",
            ),
            (
                "fn bad(r: Result[i64, String]) -> i64 { Result::unwrap_or(r, 0) }",
                "get_or",
            ),
            (
                "fn bad(o: Option[i64]) -> i64 { unwrap_or(o, 0) }",
                "get_or",
            ),
            (
                "fn bad(o: Option[i64]) -> i64 { Option::unwrap_or_else(o, || 0) }",
                "get_or_else",
            ),
            (
                "fn bad(o: Option[i64]) -> i64 { unwrap_or_else(o, || 0) }",
                "get_or_else",
            ),
        ] {
            let ast = parse_source("bad_unwrap.gob", bad).expect("parse ok");
            let errs = check_program("bad_unwrap.gob", bad, &ast)
                .expect_err(&format!("must reject: {bad}"));
            assert!(
                errs.iter().any(|e| {
                    e.error_code == "E0203_UNDEFINED_SYMBOL"
                        && e.hint.as_deref().is_some_and(|h| h.contains(expected_hint))
                }),
                "expected {expected_hint} hint for `{bad}`, got {errs:?}"
            );
        }

        // 2. Unqualified `get_or` / `get_or_else` reject non-Option/Result receivers.
        let bad_recv = "fn bad(x: i64) -> i64 { get_or(x, 0) }";
        let ast = parse_source("bad_recv.gob", bad_recv).expect("parse ok");
        let errs =
            check_program("bad_recv.gob", bad_recv, &ast).expect_err("get_or on i64 must fail");
        assert!(
            errs.iter().any(|e| e.error_code == "E0202_TYPE_MISMATCH"),
            "got {errs:?}"
        );

        // 3. `get_or_else` propagates effects from its fallback closure (unhandled Console -> E0201).
        let unhandled_eff = r#"
      fn pure_bad(o: Option[i64]) -> i64 {
        o.get_or_else(|| {
          Console::println("missing");
          0
        })
      }
    "#;
        let ast = parse_source("unhandled_eff.gob", unhandled_eff).expect("parse ok");
        let errs = check_program("unhandled_eff.gob", unhandled_eff, &ast)
            .expect_err("unhandled Console must fail");
        assert!(
            errs.iter().any(|e| e.error_code == "E0201_EFFECT_MISMATCH"),
            "expected E0201_EFFECT_MISMATCH, got {errs:?}"
        );

        // 4. `zip_with_index` preserves `RangeFrom[(T, usize)]`:
        //    - unbounded `(0..).zip_with_index().collect()` is rejected with E0208_INVALID_OPERATION
        //    - bounded `(0..).zip_with_index().take(5)` typechecks and yields `(i64, usize)`
        let bad_unbounded = "fn bad() { let _ = (0..).zip_with_index().collect(); }";
        let ast = parse_source("unbounded_zwi.gob", bad_unbounded).expect("parse ok");
        let errs = check_program("unbounded_zwi.gob", bad_unbounded, &ast)
            .expect_err("unbounded zip_with_index collect must fail");
        assert!(
            errs.iter()
                .any(|e| e.error_code == "E0208_INVALID_OPERATION"),
            "got {errs:?}"
        );

        let good_zwi = r#"
      fn good() -> Vec[(i64, usize)] {
        (10..).zip_with_index().take(5)
      }
      fn bad_idx_type() -> i64 {
        let pairs = (10..).zip_with_index().take(2);
        let (_, idx) = pairs[0];
        let _ok: usize = idx;
        idx
      }
    "#;
        let ast = parse_source("good_zwi.gob", good_zwi).expect("parse ok");
        let errs = check_program("good_zwi.gob", good_zwi, &ast)
            .expect_err("returning usize as i64 must fail");
        assert!(
            errs.iter().any(|e| e.error_code == "E0202_TYPE_MISMATCH"),
            "index of zip_with_index must be strict usize, got {errs:?}"
        );
    }

    #[test]
    fn rejects_static_dot_paths_and_qualified_dot_calls_and_keeps_value_dots() {
        // 1. Parse-time rejections (`use std.string;`, `x: std.path.Path`, `x.mod::foo(y)`).
        for (src, hint_needle) in [
            (
                "use std.string;",
                "use '::' for module, type, and enum paths",
            ),
            (
                "fn f(x: std.path.Path) {}",
                "use '::' for module, type, and enum paths",
            ),
            (
                "fn f(x: i64) -> i64 { x.my_mod::foo(1) }",
                "expr.(my_mod::fn)(args)",
            ),
            (
                "fn f(x: i64) -> i64 { x |> foo(1) }",
                "expr.(mod::fn)(args)",
            ),
        ] {
            let errs = parse_source("bad_sep.gob", src)
                .expect_err(&format!("expected parse error for `{src}`"));
            assert!(
                errs.iter()
                    .any(|e| e.error_code == "E0109_FORBIDDEN_CONSTRUCT"
                        && e.hint.as_deref().is_some_and(|h| h.contains(hint_needle))),
                "for `{src}`, expected E0109 with hint containing `{hint_needle}`, got {errs:?}"
            );
        }

        // 2. Typeck-time rejections (`heap.new[i64]()`, `Option.Some(1)`).
        for src in [
            "use std::collections::heap; fn f() { let _ = heap.new[i64](); }",
            "fn f() -> Option[i64] { Option.Some(1) }",
        ] {
            let ast = parse_source("bad_dot.gob", src).expect("parse ok");
            let errs = check_program("bad_dot.gob", src, &ast)
                .expect_err(&format!("expected typeck error for `{src}`"));
            assert!(
                errs.iter()
                    .any(|e| e.error_code == "E0109_FORBIDDEN_CONSTRUCT"
                        && e.hint.as_deref().is_some_and(
                            |h| h.contains("use '::' for module, type, and enum paths")
                        )),
                "for `{src}`, expected E0109 with `::` hint, got {errs:?}"
            );
        }

        // 3. Valid `.` value operations, `:`, named args, floats, ranges, and `::` static paths still pass.
        let ok_src = r#"
      use std::collections::heap;
      type Body = (mass: f64);
      fn check_ok(x: i64, xs: Vec[i64], b: Body) -> usize {
        let _h = heap::new[i64]();
        let _opt: Option[i64] = Option::Some(x);
        let _b2 = Body(mass: 1.0);
        let _m = b.mass;
        let _n = "  hi  ".(string::trim)();
        let _r1 = (0..5).sum();
        let _r2 = (0..=5).sum();
        let _ = _m + _b2.mass + widen[f64](narrow[i32](_r1 + _r2).get_or(0));
        xs.len()
      }
    "#;
        let ast = parse_source("ok_dots.gob", ok_src).expect("valid dots and :: must parse");
        check_program("ok_dots.gob", ok_src, &ast).expect("valid dots and :: must typecheck");
    }

    #[test]
    fn resolves_nested_nullary_variants_and_keeps_let_shadowing_rejected() {
        let ok_src = r#"
      type Wrap = (opt: Option[i64]);
      fn f(r: Result[Option[String], String], o: Option[Option[i64]], t: (i64, Option[i64]), w: Wrap) -> i64 {
        let a = match r {
          Ok(Some(s)) -> len(s) as i64,
          Ok(None) -> 0,
          Err(_) -> -1,
        };
        let b = match o {
          Some(Some(x)) -> x,
          Some(None) -> 1,
          None -> 2,
        };
        let c = match t {
          (x, None) -> x,
          (x, Some(y)) -> x + y,
        };
        let d = match w {
          (None,) -> 0,
          (Some(x),) -> x,
        };
        a + b + c + d
      }
    "#;
        let ast = parse_source("nested_none.gob", ok_src).expect("parse ok");
        check_program("nested_none.gob", ok_src, &ast)
            .expect("nested None patterns must not trigger E0204");

        // Genuine shadowing in `let` / tuple `let` must still fail with E0204.
        for (label, bad_src) in [
            ("let_none", "fn f(x: Option[i64]) { let None = x; () }"),
            (
                "let_tuple_none",
                "fn f(x: (i64, Option[i64])) { let (_, None) = x; () }",
            ),
        ] {
            let ast = parse_source("bad_shadow.gob", bad_src).expect("parse ok");
            let errs =
                check_program("bad_shadow.gob", bad_src, &ast).expect_err("must reject shadowing");
            assert!(
                errs.iter()
                    .any(|e| e.error_code == gobln_syntax::diagnostic::E0204_DUPLICATE_DEFINITION),
                "{label}: expected E0204_DUPLICATE_DEFINITION, got {errs:?}"
            );
        }
    }

    #[test]
    fn checks_nested_finite_domain_exhaustiveness() {
        let ok_src = r#"
      enum Color { Red, Blue }
      fn f(
        rb: Result[bool, String],
        ob: Option[bool],
        bt: (bool, bool),
        rc: Result[Color, String],
        rt: Result[(bool, Option[i64]), String],
      ) -> i64 {
        let a = match rb {
          Ok(false) -> 0,
          Ok(true) -> 1,
          Err(_) -> 2,
        };
        let b = match ob {
          Some(true) -> 1,
          Some(false) -> 0,
          None -> 2,
        };
        let c = match bt {
          (true, false) -> 1,
          (true, true) -> 2,
          (false, _) -> 3,
        };
        let d = match rc {
          Ok(Color::Red) -> 0,
          Ok(Color::Blue) -> 1,
          Err(_) -> 2,
        };
        let e = match rt {
          Ok((true, Some(_))) -> 1,
          Ok((true, None)) -> 2,
          Ok((false, _)) -> 3,
          Err(_) -> 4,
        };
        a + b + c + d + e
      }
    "#;
        let ast = parse_source("nested_exh_ok.gob", ok_src).expect("parse ok");
        check_program("nested_exh_ok.gob", ok_src, &ast)
            .expect("nested finite domains must be exhaustive");

        for (label, bad_src) in [
            (
                "ok_true_only",
                "fn f(r: Result[bool, String]) -> i64 { match r { Ok(true) -> 1, Err(_) -> 0 } }",
            ),
            (
                "ok_none_only",
                "fn f(r: Result[Option[i64], String]) -> i64 { match r { Ok(None) -> 0, Err(_) -> 1 } }",
            ),
            (
                "guarded_ok_true",
                "fn f(r: Result[bool, String], g: bool) -> i64 { match r { Ok(true) if g -> 1, Ok(false) -> 0, Err(_) -> 2 } }",
            ),
            (
                "tuple_bool_missing",
                "fn f(t: (bool, bool)) -> i64 { match t { (true, true) -> 1, (false, false) -> 0 } }",
            ),
            (
                "ok_int_lits",
                "fn f(r: Result[i64, String]) -> i64 { match r { Ok(0) -> 0, Ok(1) -> 1, Err(_) -> 2 } }",
            ),
        ] {
            let ast = parse_source("nested_exh_bad.gob", bad_src).expect("parse ok");
            let errs = check_program("nested_exh_bad.gob", bad_src, &ast)
                .expect_err("must reject non-exhaustive");
            assert!(
                errs.iter()
                    .any(|e| e.error_code == gobln_syntax::diagnostic::E0205_NON_EXHAUSTIVE_MATCH),
                "{label}: expected E0205_NON_EXHAUSTIVE_MATCH, got {errs:?}"
            );
        }
    }
}
