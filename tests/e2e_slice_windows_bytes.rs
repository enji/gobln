use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fmt, fs};

use gobln::{check_program, emit_wasm, format_diagnostics_json, lower_program, parse_source};
use wasmtime::{Caller, Engine, Linker, Module, Store};

static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let rt_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build gobln-runtime");
        assert!(rt_status.success(), "cargo build -p gobln-runtime failed");

        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("failed to build gob binary");
        assert!(cli_status.success(), "cargo build --bin gob failed");

        manifest_dir.join("target").join("debug").join("gob")
    })
}

fn fresh_temp_dir(name: &str) -> PathBuf {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("gobln_swb_{name}_{}_{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[derive(Debug)]
struct ProcExit(i32);

impl fmt::Display for ProcExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}

impl std::error::Error for ProcExit {}

struct RunStats {
    exit_code: i32,
    alloc_count: i32,
    live_allocs: i32,
}

fn run_wasm_telemetry(source: &str) -> RunStats {
    let owned = source.to_string();
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || run_wasm_telemetry_inner(&owned))
        .expect("spawn telemetry thread")
        .join()
        .expect("telemetry thread panicked")
}

fn run_wasm_telemetry_inner(source: &str) -> RunStats {
    let ast = parse_source("swb_tel.gob", source)
        .unwrap_or_else(|diags| panic!("parse failed:\n{}", format_diagnostics_json(&diags)));
    let typed = check_program("swb_tel.gob", source, &ast)
        .unwrap_or_else(|diags| panic!("typeck failed:\n{}", format_diagnostics_json(&diags)));
    let ir = lower_program(&typed);
    let wasm_bytes = emit_wasm(&ir);

    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("emitted .wasm binary must pass wasmparser validation");

    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).expect("wasmtime must load module");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, ()>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("register proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, ()>,
             _fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten: i32|
             -> i32 {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
                let data = mem.data_mut(&mut caller);
                let mut total = 0u32;
                for i in 0..iovs_len as usize {
                    let base = iovs as usize + i * 8;
                    let len = u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap());
                    total += len;
                }
                data[nwritten as usize..nwritten as usize + 4]
                    .copy_from_slice(&total.to_le_bytes());
                0
            },
        )
        .expect("register fd_write");

    let mut store = Store::new(&engine, ());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate Wasm module");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start export");
    let get_alloc_count = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_alloc_count")
        .expect("__gob_alloc_count export");
    let get_live_allocs = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs export");

    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => err
            .downcast_ref::<ProcExit>()
            .map(|p| p.0)
            .unwrap_or_else(|| panic!("unexpected trap: {err}")),
    };
    let alloc_count = get_alloc_count.call(&mut store, ()).unwrap();
    let live_allocs = get_live_allocs.call(&mut store, ()).unwrap();
    RunStats {
        exit_code,
        alloc_count,
        live_allocs,
    }
}

fn run_both_targets(name: &str, src: &str, expected_stdout: &str) {
    let bin = gob_binary();
    let dir = fresh_temp_dir(name);
    let file = dir.join(format!("{name}.gob"));
    fs::write(&file, src).expect("write source");

    for target in ["wasi", "native"] {
        let out = Command::new(bin)
            .args(["exec", "--no-cache", "--target", target])
            .arg(&file)
            .output()
            .expect("run gob");
        assert!(
            out.status.success(),
            "[{name}][target={target}] failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            expected_stdout,
            "[{name}][target={target}] stdout mismatch"
        );
    }
}

fn assert_traps_on_both_targets(name: &str, src: &str) {
    let bin = gob_binary();
    let dir = fresh_temp_dir(name);
    let file = dir.join(format!("{name}.gob"));
    fs::write(&file, src).expect("write source");

    for target in ["wasi", "native"] {
        let out = Command::new(bin)
            .args(["exec", "--no-cache", "--target", target])
            .arg(&file)
            .output()
            .expect("run gob");
        assert!(
            !out.status.success(),
            "[{name}][target={target}] expected runtime trap, but exited cleanly with stdout: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

fn assert_native_zero_leak(name: &str, src_with_run_work: &str) {
    let bin = gob_binary();
    let dir = fresh_temp_dir(&format!("{name}_nat_tel"));
    let file = dir.join(format!("{name}_nat_tel.gob"));
    let mut uses = Vec::new();
    let mut rest = Vec::new();
    for line in src_with_run_work.lines() {
        if rest.is_empty() && (line.trim().is_empty() || line.trim_start().starts_with("use ")) {
            uses.push(line);
        } else {
            rest.push(line);
        }
    }
    let uses_block = uses.join("\n");
    let rest_block = rest.join("\n");
    let native_src = format!(
        r#"{uses_block}
extern "C" {{
  fn gob_alloc_telemetry_enabled() -> i32;
  fn gob_get_live_allocs() -> i64;
}}
{rest_block}
fn main() with(Console, Ffi) {{
  assert(gob_alloc_telemetry_enabled() == 1i32);
  let before = gob_get_live_allocs();
  run_work();
  let after = gob_get_live_allocs();
  assert(after == before);
  Console::println("NATIVE_ZERO_LEAK");
}}
"#
    );
    fs::write(&file, native_src).expect("write source");
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .output()
        .expect("run gob native");
    assert!(
        out.status.success(),
        "[{name}] native zero-leak test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "NATIVE_ZERO_LEAK\n",
        "[{name}] native zero-leak stdout mismatch"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_byte_literals_and_string_bytes_chars_wasi_and_native() {
    let src = r#"
use std::testing::assert;

fn main() with(Console) {
  // Task 1: Byte literals (strict u8) + escapes + match patterns
  let b0: u8 = b'0';
  let b9: u8 = b'9';
  assert(b0 == 48u8);
  assert(b9 - b0 == 9u8);
  assert(b'\n' == 10u8);
  assert(b'\r' == 13u8);
  assert(b'\t' == 9u8);
  assert(b'\\' == 92u8);
  assert(b'\'' == 39u8);
  assert(b'\0' == 0u8);
  assert(b'\x7F' == 127u8);
  assert(b'\x00' == 0u8);
  let matched = match b'5' {
    b'0' -> 0,
    b'5' -> 55,
    _ -> -1,
  };
  assert(matched == 55);

  // Task 2: string::bytes and string::chars on ASCII, multi-byte UTF-8, and empty string
  let empty = "";
  assert((empty.(string::bytes)().count()) == 0);
  assert((empty.(string::chars)().count()) == 0);
  assert(len(string::bytes(empty)) == 0);
  assert(len(string::chars(empty)) == 0);

  let ascii = "a09z";
  let digit_sum = ascii
    .(string::bytes)()
    .filter(|b| b'0' <= b && b <= b'9')
    .map(|b| (b - b'0') as u64)
    .sum();
  assert(digit_sum == 9u64);

  // 1-byte ('a'), 2-byte ('é'), 3-byte ('あ'), 4-byte ('🦀') = 10 UTF-8 bytes, 4 chars!
  let utf8 = "aéあ🦀";
  let byte_cnt = utf8.(string::bytes)().count();
  let char_cnt = utf8.(string::chars)().count();
  assert(byte_cnt == 10);
  assert(char_cnt == 4);

  let chars = utf8.(string::chars)().collect();
  assert(len(chars) == 4);
  assert(chars[0] == 'a');
  assert(chars[1] == 'é');
  assert(chars[2] == 'あ');
  assert(chars[3] == '🦀');

  // Reversed bytes & chars
  let rev_bytes = "ABC".(string::bytes)().rev();
  assert(len(rev_bytes) == 3);
  assert(rev_bytes[0] == b'C' && rev_bytes[1] == b'B' && rev_bytes[2] == b'A');
  let rev_chars = "aéあ🦀".(string::chars)().rev();
  assert(rev_chars[0] == '🦀' && rev_chars[1] == 'あ' && rev_chars[2] == 'é' && rev_chars[3] == 'a');

  Console::println("bytes={byte_cnt} chars={char_cnt} sum={digit_sum}");
}
"#;
    run_both_targets("bytes_chars", src, "bytes=10 chars=4 sum=9\n");

    // Verify ZERO heap allocations when string.bytes / string.chars fuse into fold / count!
    let zero_alloc_src = r#"
use std::testing::assert;

fn main() {
  let s = "hello 12345 world aéあ🦀";
  let digit_sum = s
    .(string::bytes)()
    .filter(|b| b'0' <= b && b <= b'9')
    .map(|b| (b - b'0') as i64)
    .sum();
  let c_cnt = s.(string::chars)().count();
  assert(digit_sum == 15);
  assert(c_cnt == 22);
}
"#;
    let st = run_wasm_telemetry(zero_alloc_src);
    assert_eq!(st.exit_code, 0);
    assert_eq!(
        st.alloc_count, 0,
        "fused string::bytes / string::chars must do 0 heap allocs"
    );
    assert_eq!(st.live_allocs, 0, "must leave 0 live allocs");
    assert_native_zero_leak(
        "bytes_chars_zero_alloc",
        &zero_alloc_src.replace("fn main()", "fn run_work()"),
    );
}

#[test]
fn e2e_zip_with_index_aggregations_ord_helpers_and_overflow_traps() {
    let src = r#"
use std::testing::assert;

type Score = (pts: i64) derive(Eq, Ord, Show);

fn main() with(Console) {
  // Task 3: zip_with_index yields (item, index: usize)
  let ws: Vec[String] = ["x", "yy", "zzz"];
  let zscore = ws
    .zip_with_index()
    .fold(0usize, |acc, (s, idx)| acc + (idx + 1) * len(s));
  // ("x", 0)->1*1=1, ("yy", 1)->2*2=4, ("zzz", 2)->3*3=9 => 14
  assert(zscore == 14);

  // Task 4: sum, product, max, min on empty, single, negative i64, u64, f64, String, custom Ord
  let empty_i64: Vec[i64] = [];
  let empty_f64: Vec[f64] = [];
  assert((empty_i64.sum()) == 0);
  assert((empty_i64.product()) == 1);
  assert((empty_i64.max()) == None);
  assert((empty_i64.min()) == None);
  assert((empty_f64.sum()) == 0.0);
  assert((empty_f64.product()) == 1.0);
  assert((empty_f64.max()) == None);
  assert((empty_f64.min()) == None);

  // Single element & negative i64 (must NOT default to 0!)
  assert(([42].sum()) == 42);
  assert(([42].product()) == 42);
  assert(([-7].max()) == Some(-7));
  assert(([-7].min()) == Some(-7));
  assert(([-5, -2, -10, -3].max()) == Some(-2));
  assert(([-5, -2, -10, -3].min()) == Some(-10));
  assert((1..=5).product() == 120);

  // u64 and f64
  let us: Vec[u64] = [2, 3, 5, 7];
  assert((us.sum()) == 17u64);
  assert((us.product()) == 210u64);
  assert((us.max().get_or(0)) == 7u64);
  assert((us.min().get_or(99)) == 2u64);

  let fs: Vec[f64] = [1.5, 2.0, 4.0];
  assert((fs.sum()) == 7.5);
  assert((fs.product()) == 12.0);
  assert((fs.max()) == Some(4.0));
  assert((fs.min()) == Some(1.5));

  // String and derived Ord
  let strs: Vec[String] = ["pear", "apple", "banana"];
  assert((strs.max()) == Some("pear"));
  assert((strs.min()) == Some("apple"));

  let s1: Score = (10,);
  let s2: Score = (25,);
  let s3: Score = (7,);
  let scores: Vec[Score] = [s1, s2, s3];
  assert((scores.max()) == Some(s2));
  assert((scores.min()) == Some(s3));

  // Ord::max and Ord::min binary helpers
  assert(Ord::max(3, 9) == 9);
  assert(Ord::min(3, 9) == 3);
  assert(Ord::max(-10, -2) == -2);
  assert(Ord::min(-10, -2) == -10);
  assert(Ord::max("cat", "dog") == "dog");
  assert(Ord::min("cat", "dog") == "cat");

  // Option::get_or and unqualified get_or
  let none_i: Option[i64] = None;
  assert(Option::get_or(Some(99), 0) == 99);
  assert(Option::get_or(none_i, 77) == 77);
  assert((Some(99).get_or(0)) == 99);
  assert((none_i.get_or(77)) == 77);

  Console::println("ok zscore={zscore}");
}
"#;
    run_both_targets("agg_ord", src, "ok zscore=14\n");

    // Checked integer overflow traps on BOTH WASI and Native:
    assert_traps_on_both_targets(
        "sum_i64_ov",
        "fn main() { let xs: Vec[i64] = [9223372036854775807, 1]; let _ = xs.sum(); }",
    );
    assert_traps_on_both_targets(
        "prod_i64_ov",
        "fn main() { let xs: Vec[i64] = [3037000500, 3037000500]; let _ = xs.product(); }",
    );
    assert_traps_on_both_targets(
        "sum_u64_ov",
        "fn main() { let xs: Vec[u64] = [18446744073709551615u64, 1u64]; let _ = xs.sum(); }",
    );
    assert_traps_on_both_targets(
        "prod_u64_ov",
        "fn main() { let xs: Vec[u64] = [4294967296u64, 4294967296u64]; let _ = xs.product(); }",
    );
}

#[test]
fn e2e_slice_fbip_cow_traversals_and_bounds_traps() {
    let src = r#"
use std::testing::assert;

fn sum_slice(s: Slice[i64]) -> i64 {
  s.sum()
}

fn main() with(Console) {
  let xs: Vec[i64] = [10, 20, 30, 40, 50];
  let s = vec::slice(xs, 1, 4); // [20, 30, 40]
  assert(len(s) == 3);
  assert(!is_empty(s));
  assert(s[0] == 20 && s[1] == 30 && s[2] == 40);
  assert(slice::get(s, 1) == Some(30));
  assert(slice::get(s, 3) == None);

  // FBIP CoW: mutating original Vec after slicing MUST NOT alter the Slice!
  let xs2 = vec::push(xs, 60);
  let xs3 = vec::set(xs2, 1, 999);
  assert(xs3[1] == 999 && len(xs3) == 6);
  assert(s[0] == 20 && s[1] == 30 && s[2] == 40);

  // Sub-slice and slice::to_vec
  let sub = slice::slice(s, 1, 3); // [30, 40]
  assert(len(sub) == 2 && sub[0] == 30 && sub[1] == 40);
  let empty_s = slice::slice(s, 2, 2);
  assert(len(empty_s) == 0 && is_empty(empty_s));
  let detached = slice::to_vec(sub);
  assert(len(detached) == 2 && detached[0] == 30 && detached[1] == 40);

  // Unified traversal primitives over Slice[T]
  assert(sum_slice(s) == 90);
  assert((s.product()) == 24000);
  assert((s.max()) == Some(40));
  assert((s.min()) == Some(20));
  assert((s.count()) == 3);
  assert((s.filter(|x| x >= 30).map(|x| x * 2).sum()) == 140);
  assert((s.zip_with_index().fold(0, |acc, (v, i)| acc + v * ((i as i64) + 1))) == 20 + 60 + 120);
  assert((s.rev().collect()) == [40, 30, 20]);
  assert((s.find(|x| x > 25)) == Some(30));
  assert(s.any(|x| x == 40));
  assert(s.all(|x| x >= 20));
  assert((s.scan(0, |a, x| a + x).collect()) == [20, 50, 90]);
  let fb = s.foldb(0, |acc, x| if x == 30 { Stop(acc) } else { Continue(acc + x) });
  assert(fb == 20);

  Console::println("slice_ok");
}
"#;
    run_both_targets("slice_cow", src, "slice_ok\n");

    // Verify ZERO leaked allocations after Slice creation + CoW mutation + slice.to_vec!
    let leak_src = r#"
use std::testing::assert;

fn main() {
  let xs: Vec[i64] = [1, 2, 3, 4, 5];
  let s = vec::slice(xs, 1, 4);
  let xs2 = vec::push(xs, 6);
  let sub = slice::slice(s, 1, 3);
  let v = slice::to_vec(sub);
  assert(s[0] == 2 && xs2[5] == 6 && v[0] == 3 && v[1] == 4);
}
"#;
    let st = run_wasm_telemetry(leak_src);
    assert_eq!(st.exit_code, 0);
    assert_eq!(
        st.live_allocs, 0,
        "Slice + CoW + slice::to_vec must leave 0 live allocs"
    );
    assert_native_zero_leak(
        "slice_cow_leak",
        &leak_src.replace("fn main()", "fn run_work()"),
    );

    // Bounds-check traps on BOTH WASI and Native:
    assert_traps_on_both_targets(
        "slice_oob_idx",
        "fn main() { let xs: Vec[i64] = [1, 2, 3]; let s = vec::slice(xs, 1, 3); let _ = s[2]; }",
    );
    assert_traps_on_both_targets(
        "slice_oob_range",
        "fn main() { let xs: Vec[i64] = [1, 2, 3]; let _ = vec::slice(xs, 2, 1); }",
    );
    assert_traps_on_both_targets(
        "slice_oob_end",
        "fn main() { let xs: Vec[i64] = [1, 2, 3]; let _ = vec::slice(xs, 0, 4); }",
    );
}

#[test]
fn e2e_windows_edge_cases_early_exit_and_project_euler_8_wasi_and_native() {
    // Full Project Euler #8 (1000-digit series) using the EXACT acceptance-criterion function!
    let euler8_src = r#"
use std::testing::assert;

fn max_adjacent_product(input: String, width: usize) -> u64 {
  input
    .(string::bytes)()
    .filter(|b| b'0' <= b && b <= b'9')
    .map(|b| (b - b'0') as u64)
    .collect()
    .windows(width)
    .map(|win| win.product())
    .max()
    .get_or(0)
}

fn early_fail_windows(xs: Vec[i64]) -> i64 with(Failed[String]) {
  let sums = xs
    .windows(3)
    .map(|w| {
      let s = w.sum();
      if s > 10 {
        Failed::raise("too big")
      } else {
        s
      }
    })
    .collect();
  sums.sum()
}

fn main() with(Console) {
  let series = """
      73167176531330624919225119674426574742355349194934
      96983520312774506326239578318016984801869478851843
      85861560789112949495459501737958331952853208805511
      12540698747158523863050715693290963295227443043557
      66896648950445244523161731856403098711121722383113
      62229893423380308135336276614282806444486645238749
      30358907296290491560440772390713810515859307960866
      70172427121883998797908792274921901699720888093776
      65727333001053367881220235421809751254540594752243
      52584907711670556013604839586446706324415722155397
      53697817977846174064955149290862569321978468622482
      83972241375657056057490261407972968652414535100474
      82166370484403199890008895243450658541227588666881
      16427171479924442928230863465674813919123162824586
      17866458359124566529476545682848912883142607690042
      24219022671055626321111109370544217506941658960408
      07198403850962455444362981230987879927244284909188
      84580156166097919133875499200524063689912560717606
      05886116467109405077541002256983155200055935729725
      71636269561882670428252483600823257530420752963450
      """;

  let p4 = max_adjacent_product(series, 4);
  let p13 = max_adjacent_product(series, 13);
  assert(p4 == 5832u64);
  assert(p13 == 23514624000u64);

  // Edge cases: size > len (0 windows), size == len (1 window), 1000-element Vec windows(13) == 988
  let digits = series
    .(string::bytes)()
    .filter(|b| b'0' <= b && b <= b'9')
    .map(|b| (b - b'0') as u64)
    .collect();
  assert(len(digits) == 1000);
  assert((digits.windows(13).count()) == 988);
  assert((digits.windows(1000).count()) == 1);
  assert((digits.windows(1001).count()) == 0);

  // windows on Slice[T]
  let sub = vec::slice(digits, 0, 5); // [7, 3, 1, 6, 7]
  let sub_sums = sub.windows(2).map(|w| w.sum()).collect();
  assert(len(sub_sums) == 4);
  assert(sub_sums[0] == 10u64 && sub_sums[1] == 4u64 && sub_sums[2] == 7u64 && sub_sums[3] == 13u64);

  // Materialized escaping windows (`.collect()` -> `Vec[Slice[i64]]`)
  let small: Vec[i64] = [1, 2, 3, 4];
  let mat = small.windows(2).collect();
  assert(len(mat) == 3);
  assert(mat[0][0] == 1 && mat[0][1] == 2);
  assert(mat[2][0] == 3 && mat[2][1] == 4);

  // Early exit via foldb and via Failed[E]
  let fb = [1, 2, 3, 4, 5].windows(2).foldb(0, |acc, w| {
    if w[0] == 3 {
      Stop(acc)
    } else {
      Continue(acc + w[0] + w[1])
    }
  });
  // [1,2]->3, [2,3]->5, [3,4]->Stop(8)
  assert(fb == 8);

  let handled = handle { early_fail_windows([1, 2, 3, 4, 5]) } {
    Failed[String]::raise(_) -> -1,
  };
  assert(handled == -1);

  Console::println("euler8 p4={p4} p13={p13}");
}
"#;
    run_both_targets(
        "euler8_windows",
        euler8_src,
        "euler8 p4=5832 p13=23514624000\n",
    );

    // Verify ZERO per-window heap allocations AND ZERO leaks on Project Euler #8 (988 windows) + early exit!
    let euler8_tel = r#"
use std::testing::assert;

fn max_adjacent_product(input: String, width: usize) -> u64 {
  input
    .(string::bytes)()
    .filter(|b| b'0' <= b && b <= b'9')
    .map(|b| (b - b'0') as u64)
    .collect()
    .windows(width)
    .map(|win| win.product())
    .max()
    .get_or(0)
}

fn early_fail_windows(xs: Vec[i64]) -> i64 with(Failed[String]) {
  let sums = xs
    .windows(3)
    .map(|w| {
      let s = w.sum();
      if s > 10 {
        Failed::raise("too big")
      } else {
        s
      }
    })
    .collect();
  sums.sum()
}

fn main() {
  let series = """
      73167176531330624919225119674426574742355349194934
      96983520312774506326239578318016984801869478851843
      85861560789112949495459501737958331952853208805511
      12540698747158523863050715693290963295227443043557
      66896648950445244523161731856403098711121722383113
      62229893423380308135336276614282806444486645238749
      30358907296290491560440772390713810515859307960866
      70172427121883998797908792274921901699720888093776
      65727333001053367881220235421809751254540594752243
      52584907711670556013604839586446706324415722155397
      53697817977846174064955149290862569321978468622482
      83972241375657056057490261407972968652414535100474
      82166370484403199890008895243450658541227588666881
      16427171479924442928230863465674813919123162824586
      17866458359124566529476545682848912883142607690042
      24219022671055626321111109370544217506941658960408
      07198403850962455444362981230987879927244284909188
      84580156166097919133875499200524063689912560717606
      05886116467109405077541002256983155200055935729725
      71636269561882670428252483600823257530420752963450
      """;
  assert(max_adjacent_product(series, 13) == 23514624000u64);
  let r = handle { early_fail_windows([1, 2, 3, 4, 5]) } {
    Failed[String]::raise(_) -> -1,
  };
  assert(r == -1);
}
"#;
    let st = run_wasm_telemetry(euler8_tel);
    assert_eq!(st.exit_code, 0);
    assert_eq!(
        st.live_allocs, 0,
        "Project Euler #8 + early-fail windows must leave 0 live allocs"
    );
    assert!(
        st.alloc_count < 30,
        "988 sliding windows must NOT allocate per window (got alloc_count={})",
        st.alloc_count
    );
    assert_native_zero_leak(
        "euler8_windows_leak",
        &euler8_tel.replace("fn main()", "fn run_work()"),
    );

    // `windows(0)` MUST trap on both WASI and Native!
    assert_traps_on_both_targets(
        "windows_zero",
        "fn main() { let xs: Vec[i64] = [1, 2, 3]; let _ = xs.windows(0).count(); }",
    );
}

#[test]
fn e2e_get_or_get_or_else_and_zip_with_index_range_from() {
    let src = r#"
fn fallback_zero() -> i64 {
  42
}

fn err_len(e: String) -> usize {
  len(e)
}

fn noisy_opt_fallback() -> i64 with(Console) {
  Console::println("opt-fallback-ran");
  -1
}

fn noisy_res_fallback(e: String) -> i64 with(Console) {
  Console::println("res-fallback-ran:{e}");
  -2
}

fn main() with(Console) {
  // 1. zip_with_index preserves RangeFrom and yields (T, usize)
  let rf_sum = (10..)
    .zip_with_index()
    .take(4)
    .map(|(v, i)| {
      let idx: usize = i;
      v + (idx as i64)
    })
    .sum();
  // (10+0) + (11+1) + (12+2) + (13+3) = 52
  assert(rf_sum == 52);

  // zip_with_index on Array, Range, string::bytes
  let arr_sum = [100, 200, 300]
    .zip_with_index()
    .map(|(v, i)| v + (i as i64))
    .sum();
  assert(arr_sum == 603);

  let byte_idx = "abc"
    .(string::bytes)()
    .zip_with_index()
    .fold(0usize, |acc, (_, i)| acc + i);
  assert(byte_idx == 3usize);

  // 2. Option::get_or / Option::get_or_else / unqualified get_or / get_or_else
  let some_v: Option[i64] = Some(10);
  let none_v: Option[i64] = None;
  assert(Option::get_or(some_v, 99) == 10);
  assert(Option::get_or(none_v, 99) == 99);
  assert(get_or(some_v, 99) == 10);
  assert(get_or(none_v, 99) == 99);
  assert((some_v.get_or(99)) == 10);
  assert((none_v.get_or(99)) == 99);

  assert(Option::get_or_else(some_v, || 99) == 10);
  assert(Option::get_or_else(none_v, || 99) == 99);
  assert(Option::get_or_else(none_v, fallback_zero) == 42);
  assert((some_v.get_or_else(|| 99)) == 10);
  assert((none_v.get_or_else(|| 99)) == 99);

  // 3. Result::get_or / Result::get_or_else / unqualified get_or / get_or_else
  let ok_v: Result[i64, String] = Ok(25);
  let err_v: Result[i64, String] = Err("boom");
  assert(Result::get_or(ok_v, 7) == 25);
  assert(Result::get_or(err_v, 7) == 7);
  assert(get_or(ok_v, 7) == 25);
  assert(get_or(err_v, 7) == 7);
  assert((ok_v.get_or(7)) == 25);
  assert((err_v.get_or(7)) == 7);

  assert(Result::get_or_else(ok_v, |e| len(e) as i64) == 25);
  assert(Result::get_or_else(err_v, |e| len(e) as i64) == 4);
  assert((ok_v.get_or_else(|e| len(e) as i64)) == 25);
  assert((err_v.get_or_else(|e| len(e) as i64)) == 4);
  let err_u: Result[usize, String] = Err("hello");
  assert(Result::get_or_else(err_u, err_len) == 5usize);

  // 4. Short-circuit laziness + effect propagation:
  //    Side effects MUST NOT run on Some/Ok, and MUST run on None/Err.
  let a = some_v.get_or_else(noisy_opt_fallback);
  let b = ok_v.get_or_else(noisy_res_fallback);
  assert(a == 10 && b == 25);

  let c = none_v.get_or_else(noisy_opt_fallback);
  let d = err_v.get_or_else(noisy_res_fallback);
  assert(c == -1 && d == -2);

  // Also test lazy `Failed::raise` inside `get_or_else`: must NOT raise on Some/Ok.
  let no_fail = handle {
    let x = some_v.get_or_else(|| Failed::raise("should-not-happen"));
    let y = ok_v.get_or_else(|e| Failed::raise(e));
    x + y
  } {
    Failed[String]::raise(_) -> -999,
  };
  assert(no_fail == 35);

  let did_fail = handle {
    err_v.get_or_else(|e| Failed::raise(e))
  } {
    Failed[String]::raise(e) -> len(e) as i64,
  };
  assert(did_fail == 4);

  // 5. Heap-RC payloads (`Option[String]`, `Result[String, String]`)
  let os: Option[String] = Some("kept");
  let ns: Option[String] = None;
  assert((os.get_or("def")) == "kept");
  assert((ns.get_or_else(|| "lazy")) == "lazy");
  let rs: Result[String, String] = Err("err");
  assert((rs.get_or_else(|e| string::concat("got:", e))) == "got:err");

  Console::println("all-ok");
}
"#;
    // Notice: `noisy_opt_fallback` and `noisy_res_fallback` must ONLY print for `none_v` and `err_v` (never for `some_v`/`ok_v`)!
    run_both_targets(
        "get_or_lazy",
        src,
        "opt-fallback-ran\nres-fallback-ran:boom\nall-ok\n",
    );

    // 6. Verify ZERO heap leaks on heap-RC Option/Result `get_or` / `get_or_else` + fused `zip_with_index`!
    let tel_src = r#"
fn main() {
  let rf = (0..).zip_with_index().take(10).map(|(v, i)| v + (i as i64)).sum();
  assert(rf == 90);

  let s1 = string::concat("hel", "lo");
  let o1: Option[String] = Some(s1);
  let r1 = o1.get_or_else(|| string::concat("fall", "back"));
  assert(r1 == "hello");

  let o2: Option[String] = None;
  let r2 = o2.get_or_else(|| string::concat("fall", "back"));
  assert(r2 == "fallback");

  let e1 = string::concat("er", "r!");
  let res1: Result[String, String] = Err(e1);
  let r3 = res1.get_or_else(|e| string::concat("handled:", e));
  assert(r3 == "handled:err!");
}
"#;
    let st = run_wasm_telemetry(tel_src);
    assert_eq!(st.exit_code, 0);
    assert_eq!(
        st.live_allocs, 0,
        "heap-RC Option/Result get_or_else + zip_with_index must leave 0 live allocs (got {})",
        st.live_allocs
    );
    assert_native_zero_leak(
        "get_or_lazy_rc_leak",
        &tel_src.replace("fn main()", "fn run_work()"),
    );
}

#[test]
fn wasm_loop_slice_view_and_host_op_stack_alloc_no_overflow() {
    // 10,000 iterations of `windows(2)` (16B each = 160 KB > 64 KB shadow stack without hoisting),
    // nested `windows(3)` -> `windows(2)` (must not alias slots), and 10,000 `Console.print` calls.
    let wasm_src = r#"
fn main() with(Console) {
  let xs = vec::from_array([1, 2, 3, 4, 5, 6, 7, 8]);
  let acc = (0..10000).fold(0 as usize, |sum, _| {
    sum + xs.windows(2).fold(0 as usize, |a, w| a + w.len())
  });
  assert(acc == 140000 as usize);

  let nested = (0..500).fold(0, |sum, _| {
    sum + xs.windows(3).fold(0, |a, outer| {
      let outer_first = outer.get(0).get_or(0);
      let inner_sum = outer.windows(2).fold(0, |b, inner| {
        b + outer_first + inner.get(0).get_or(0) + inner.get(1).get_or(0)
      });
      a + inner_sum
    })
  });
  // For xs = [1..8], windows(3) has 6 windows [k, k+1, k+2] for k=1..6.
  // Each window yields inner [k,k+1] and [k+1,k+2]:
  // sum = (k + k + k+1) + (k + k+1 + k+2) = 6k + 4.
  // Sum_{k=1..6} (6k + 4) = 6*21 + 24 = 150. 150 * 500 = 75000.
  assert(nested == 75000);

  let i = (0..10000).fold(0, |c, _| {
    Console::print("x");
    c + 1
  });
  assert(i == 10000);
}
"#;
    let st = run_wasm_telemetry(wasm_src);
    assert_eq!(st.exit_code, 0);
    assert_eq!(
        st.live_allocs, 0,
        "10k-iter windows/nested-windows/Console::print must leave 0 live allocs (got {})",
        st.live_allocs
    );

    // Dual-backend Native telemetry check for `windows(2)` + nested `windows` + `Slice` CoW.
    let native_src = r#"
extern "C" {
  fn gob_alloc_telemetry_enabled() -> i64;
  fn gob_get_live_allocs() -> i64;
}

fn work() -> i64 {
  let xs = vec::from_array([1, 2, 3, 4, 5, 6, 7, 8]);
  let acc = (0..1000).fold(0 as usize, |sum, _| {
    sum + xs.windows(2).fold(0 as usize, |a, w| a + w.len())
  });
  let nested = xs.windows(3).fold(0, |a, outer| {
    let outer_first = outer.get(0).get_or(0);
    a + outer.windows(2).fold(0, |b, inner| {
      b + outer_first + inner.get(0).get_or(0) + inner.get(1).get_or(0)
    })
  });
  (acc as i64) + nested
}

fn main() with(Console, Ffi) {
  let en = gob_alloc_telemetry_enabled();
  let before = gob_get_live_allocs();
  let res = work();
  let after = gob_get_live_allocs();
  Console::println("en={en} res={res} delta={after - before}");
}
"#;
    let bin = gob_binary();
    let dir = fresh_temp_dir("slice_view_native_tel");
    let file = dir.join("slice_view_native_tel.gob");
    fs::write(&file, native_src).expect("write source");
    let out = Command::new(bin)
        .args([
            "exec",
            "--no-cache",
            "--target",
            "native",
            file.to_str().unwrap(),
        ])
        .output()
        .expect("run native slice view telemetry");
    assert!(
        out.status.success(),
        "native slice view telemetry failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "en=1 res=14150 delta=0\n",
        "native slice view telemetry mismatch"
    );
    let _ = fs::remove_dir_all(&dir);
}
