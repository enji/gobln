//! Regression and soundness tests for scalar `Vec` TBAA metadata (Option 3)
//! and pre-RC inner scalar-`Vec` loop versioning (`version_scalar_vec_loops`, Option 1).

use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fmt, fs};

use gobln::{
    EmitMode, OptLevel, check_program, emit_llvm_ir, emit_wasm, lower_program, optimize_llvm_ir,
    parse_source,
};
use gobln_ir::IrInst;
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
    let dir = std::env::temp_dir().join(format!(
        "gobln_loop_ver_{name}_{}_{seq}",
        std::process::id()
    ));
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
    live_allocs: i32,
    trapped: bool,
    stdout: String,
}

fn run_wasm_telemetry(source: &str) -> RunStats {
    let ast = parse_source("loop_ver_telem.gob", source).expect("parse ok");
    let typed = check_program("loop_ver_telem.gob", source, &ast).expect("typecheck ok");
    let ir = lower_program(&typed);
    let wasm = emit_wasm(&ir);
    let engine = Engine::default();
    let module = Module::new(&engine, &wasm).expect("compile wasm");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_c: Caller<'_, String>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, String>,
             _fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten_ptr: i32|
             -> Result<i32, wasmtime::Error> {
                let mem = caller.get_export("memory").unwrap().into_memory().unwrap();
                let mut total = 0u32;
                let mut captured = Vec::new();
                {
                    let data = mem.data(&caller);
                    for i in 0..iovs_len {
                        let base = (iovs + i * 8) as usize;
                        let ptr =
                            u32::from_le_bytes(data[base..base + 4].try_into().unwrap()) as usize;
                        let len =
                            u32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap())
                                as usize;
                        captured.extend_from_slice(&data[ptr..ptr + len]);
                        total += len as u32;
                    }
                }
                caller
                    .data_mut()
                    .push_str(&String::from_utf8_lossy(&captured));
                mem.data_mut(&mut caller)[nwritten_ptr as usize..nwritten_ptr as usize + 4]
                    .copy_from_slice(&total.to_le_bytes());
                Ok(0)
            },
        )
        .expect("fd_write");

    let mut store = Store::new(&engine, String::new());
    let inst = linker.instantiate(&mut store, &module).expect("instantiate");
    let start = inst
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let mut trapped = false;
    let exit_code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => {
            if let Some(pe) = err.downcast_ref::<ProcExit>() {
                pe.0
            } else {
                trapped = true;
                -1
            }
        }
    };
    let live_allocs = inst
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .map(|f| f.call(&mut store, ()).unwrap_or(-1))
        .unwrap_or(-1);
    let stdout = store.into_data();
    RunStats {
        exit_code,
        live_allocs,
        trapped,
        stdout,
    }
}

fn run_native_and_wasi(name: &str, source: &str) -> (String, String, i32, i32) {
    let gob = gob_binary();
    let dir = fresh_temp_dir(name);
    let src_path = dir.join("main.gob");
    fs::write(&src_path, source).expect("write source");

    let n_bin = dir.join("main_native");
    let w_bin = dir.join("main_wasi.wasm");
    let n_build = Command::new(gob)
        .args(["build", "--target", "native", "-o"])
        .arg(&n_bin)
        .arg(&src_path)
        .output()
        .expect("native build");
    assert!(
        n_build.status.success(),
        "native build failed:\n{}",
        String::from_utf8_lossy(&n_build.stderr)
    );
    let w_build = Command::new(gob)
        .args(["build", "--target", "wasi", "-o"])
        .arg(&w_bin)
        .arg(&src_path)
        .output()
        .expect("wasi build");
    assert!(
        w_build.status.success(),
        "wasi build failed:\n{}",
        String::from_utf8_lossy(&w_build.stderr)
    );

    let n_run = Command::new(&n_bin).output().expect("native run");
    let w_run = Command::new("wasmtime")
        .arg("run")
        .arg(&w_bin)
        .output()
        .expect("wasmtime run");
    let n_code = n_run.status.code().unwrap_or(-1);
    let w_code = w_run.status.code().unwrap_or(-1);
    let _ = fs::remove_dir_all(&dir);
    (
        String::from_utf8_lossy(&n_run.stdout).into_owned(),
        String::from_utf8_lossy(&w_run.stdout).into_owned(),
        n_code,
        w_code,
    )
}

fn lower_and_opt_llvm(source: &str) -> (gobln::IrModule, String) {
    let ast = parse_source("test.gob", source).expect("parse ok");
    let typed = check_program("test.gob", source, &ast).expect("typecheck ok");
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let opt_ll = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("llvm opt O2 ok");
    (ir, opt_ll)
}

fn wasmprinter_or_tools(wasm: &[u8]) -> String {
    let dir = fresh_temp_dir("wat");
    let p = dir.join("m.wasm");
    fs::write(&p, wasm).expect("write wasm");
    let out = Command::new("wasm-tools")
        .args(["print"])
        .arg(&p)
        .output()
        .expect("wasm-tools print");
    let _ = fs::remove_dir_all(&dir);
    assert!(out.status.success(), "wasm-tools print failed");
    String::from_utf8(out.stdout).expect("utf8 wat")
}

fn count_ir_ops(ir: &gobln::IrModule) -> (usize, usize, usize) {
    let (mut dp, mut get_u, mut set_u) = (0, 0, 0);
    for f in &ir.functions {
        for bb in &f.blocks {
            for inst in &bb.insts {
                match inst {
                    IrInst::VecDataPtr { .. } => dp += 1,
                    IrInst::VecGetUnchecked { .. } => get_u += 1,
                    IrInst::VecSetUnchecked { .. } => set_u += 1,
                    _ => {}
                }
            }
        }
    }
    (dp, get_u, set_u)
}

#[test]
fn tbaa_and_versioning_in_sieve_and_fannkuch_and_negative_cases() {
    let sieve_src = fs::read_to_string("bench/gob/sieve.gob").expect("read sieve.gob");
    let (sieve_ir, sieve_ll) = lower_and_opt_llvm(&sieve_src);
    let (dp, get_u, set_u) = count_ir_ops(&sieve_ir);
    assert_eq!(dp, 2, "sieve should version counting + marking loops");
    assert_eq!(get_u, 1, "sieve counting fast loop should emit VecGetUnchecked");
    assert_eq!(set_u, 1, "sieve marking fast loop should emit VecSetUnchecked");
    // Slow fallback preserved + TBAA metadata attached.
    assert!(sieve_ll.contains("gob_vec_set64"), "slow fallback preserved");
    assert!(sieve_ll.contains("gob_vec_rc"), "TBAA rc node emitted");
    assert!(sieve_ll.contains("gob_vec_len"), "TBAA len node emitted");
    assert!(sieve_ll.contains("gob_vec_data"), "TBAA data node emitted");
    assert!(
        sieve_ll.contains("gob_vec_scalar_payload"),
        "TBAA scalar payload node emitted"
    );
    assert!(
        sieve_ll.contains("store i8 0, ptr %") && sieve_ll.contains("align 1, !tbaa"),
        "sieve fast store is packed i8 with TBAA"
    );

    let fk_src = fs::read_to_string("bench/gob/fannkuch_redux.gob").expect("read fannkuch");
    let (fk_ir, fk_ll) = lower_and_opt_llvm(&fk_src);
    let (fk_dp, fk_get, fk_set) = count_ir_ops(&fk_ir);
    assert_eq!(fk_dp, 6, "fannkuch should version all 5 inner loops (6 VecDataPtr)");
    assert_eq!(fk_get, 4, "fannkuch fast loops emit 4 VecGetUnchecked");
    assert_eq!(fk_set, 6, "fannkuch fast loops emit 6 VecSetUnchecked");
    assert!(
        fk_ll.contains("gob_vec_scalar_payload"),
        "fannkuch LLVM IR emits scalar payload TBAA"
    );
    // Target 3: reverse_prefix fast clone uses wrapping I64 Sub (only slow clone keeps usub.with.overflow).
    let usub_calls = fk_ll
        .matches("call { i64, i1 } @llvm.usub.with.overflow.i64(")
        .count();
    assert_eq!(
        usub_calls, 1,
        "only the slow reverse_prefix fallback should keep usub.with.overflow (got {usub_calls})"
    );
    let fk_wasm = emit_wasm(&fk_ir);
    let fk_wat = wasmprinter_or_tools(&fk_wasm);
    let dp_local_for = |fname: &str| -> u32 {
        let f = fk_ir.functions.iter().find(|f| f.name == fname).unwrap();
        f.blocks
            .iter()
            .flat_map(|b| &b.insts)
            .find_map(|i| match *i {
                IrInst::VecDataPtr { dst, .. } => Some(dst.0),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no VecDataPtr in {fname}"))
    };
    let cf_rev_dp = fk_ir
        .functions
        .iter()
        .find(|f| f.name == "count_flips")
        .unwrap()
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter_map(|i| match *i {
            IrInst::VecDataPtr { dst, .. } => Some(dst.0),
            _ => None,
        })
        .last()
        .expect("reverse_prefix fast dp");
    let np_rot_dp = dp_local_for("next_perm");
    let cf_wat = fk_wat
        .split("(func $count_flips")
        .nth(1)
        .unwrap()
        .split("(func $next_perm")
        .next()
        .unwrap();
    let rev_needle = format!("local.get {cf_rev_dp}");
    let rev_fast_idx = cf_wat.find(&rev_needle).expect("reverse_prefix fast dp");
    let rev_fast_win = &cf_wat[rev_fast_idx.saturating_sub(260)..rev_fast_idx + 120];
    assert!(
        rev_fast_win.contains("i64.sub") && !rev_fast_win.contains("call $__gobln_trap"),
        "reverse_prefix fast loop on Wasm must use wrapping i64.sub without trap:\n{rev_fast_win}"
    );
    let np_wat = fk_wat
        .split("(func $next_perm")
        .nth(1)
        .unwrap()
        .split("(func $main")
        .next()
        .unwrap();
    let rot_needle = format!("local.get {np_rot_dp}");
    let rot_fast_idx = np_wat.find(&rot_needle).expect("rotate_left fast dp");
    let rot_fast_win = &np_wat[rot_fast_idx.saturating_sub(260)..rot_fast_idx + 120];
    assert!(
        rot_fast_win.contains("i64.add") && !rot_fast_win.contains("call $__gobln_trap"),
        "rotate_left fast loop on Wasm must use wrapping i64.add without trap:\n{rot_fast_win}"
    );

    // Non-versioned scalar VecSet outside loops must still retain TBAA metadata.
    let single_set_src = r#"
fn touch(xs: Vec[i64], i: usize, v: i64) -> Vec[i64] {
  xs.set(i, v)
}
fn main() with(Console) {
  let v: Vec[i64] = vec::repeat(0i64, 4);
  let v2 = touch(v, 2, 42i64);
  println("{v2[2]}");
}
"#;
    let (ss_ir, ss_ll) = lower_and_opt_llvm(single_set_src);
    assert_eq!(count_ir_ops(&ss_ir), (0, 0, 0), "no loop -> no versioning");
    assert!(
        ss_ll.contains("gob_vec_rc")
            && ss_ll.contains("gob_vec_len")
            && ss_ll.contains("gob_vec_data")
            && ss_ll.contains("gob_vec_scalar_payload"),
        "non-versioned scalar VecSet retains full TBAA tags"
    );

    // Negative soundness checks: Vec[String], Vec[Vec[i64]], Vec[PodStruct], and call-in-loop.
    let neg_cases = [
        (
            "vec_string",
            r#"
fn main() with(Console) {
  let xs: Vec[String] = vec::repeat("a", 5);
  let ys = (0..5).fold(xs, |acc, i| acc.set(i, "b"));
  println("{ys[0]}");
}
"#,
        ),
        (
            "vec_vec",
            r#"
fn main() with(Console) {
  let inner: Vec[i64] = vec::repeat(1i64, 2);
  let xs: Vec[Vec[i64]] = vec::repeat(inner, 4);
  let ys = (0..4).fold(xs, |acc, i| acc.set(i, vec::repeat(i as i64, 2)));
  println("{ys[3][0]}");
}
"#,
        ),
        (
            "vec_pod",
            r#"
type Pair = (x: i64, y: i64);
fn main() with(Console) {
  let xs: Vec[Pair] = vec::repeat(Pair(x: 1i64, y: 2i64), 4);
  let ys = (0..4).fold(xs, |acc, i| acc.set(i, Pair(x: i as i64, y: 9i64)));
  println("{ys[2].x}");
}
"#,
        ),
        (
            "call_in_loop",
            r#"
fn step_fn(x: i64) -> i64 { x + 1i64 }
fn fill_with_call(xs: Vec[i64], n: usize) -> Vec[i64] with(Console) {
  (0..n).fold(xs, |acc, i| {
    let v = step_fn(i as i64);
    println("{v}");
    acc.set(i, v)
  })
}
fn main() with(Console) {
  let xs: Vec[i64] = vec::repeat(0i64, 3);
  let ys = fill_with_call(xs, 3);
  println("{ys[2]}");
}
"#,
        ),
    ];
    for (label, src) in neg_cases {
        let (ir, _) = lower_and_opt_llvm(src);
        let counts = count_ir_ops(&ir);
        assert_eq!(
            counts,
            (0, 0, 0),
            "negative case `{label}` must NOT be versioned, got {counts:?}"
        );
    }
}

#[test]
fn soundness_cow_alias_lifetime_empty_and_types_parity() {
    let src = r#"
fn copy_into(dst: Vec[i32], src: Vec[i32], n: usize) -> Vec[i32] {
  (0..n).fold(dst, |acc, i| acc.set(i, src[i]))
}

fn sum_dead_vec(n: usize) -> usize {
  let buf: Vec[u8] = (0..n).fold(vec::repeat(0u8, n), |acc, i| acc.set(i, ((i * 7 + 3) % 256) as u8));
  (0..n).fold(0, |acc, i| (acc + (buf[i] as usize)) % 256)
}

fn mark_step(flags: Vec[u8], p: usize, limit: usize) -> Vec[u8] {
  ((p * p)..=limit).step_by(p).fold(flags, |acc, j| acc.set(j, 0u8))
}

fn reverse_prefix(p: Vec[i64], k: usize) -> Vec[i64] {
  let half = (k + 1) / 2;
  (0..half).fold(p, |acc, lo| {
    let hi = k - lo;
    let vl = acc[lo];
    let vh = acc[hi];
    acc.set(lo, vh).set(hi, vl)
  })
}

fn rotate_left(p: Vec[f64], r: usize) -> Vec[f64] {
  let p0 = p[0];
  let s = (0..r).fold(p, |acc, i| {
    let nxt = acc[i + 1];
    acc.set(i, nxt)
  });
  s.set(r, p0)
}

fn main() with(Console) {
  // 1. Shared rc > 1 CoW fallback: `orig` must stay untouched.
  let orig: Vec[i32] = (0..6).fold(vec::repeat(0i32, 6), |acc, i| acc.set(i, (i + 10) as i32));
  let src_ro: Vec[i32] = (0..6).fold(vec::repeat(0i32, 6), |acc, i| acc.set(i, (i + 100) as i32));
  let updated = copy_into(orig, src_ro, 6);
  println("cow:{orig[0]},{orig[5]},{updated[0]},{updated[5]}");

  // 2. Alias M == R (same Vec as both dst and src) triggers M != R slow path safely.
  let same: Vec[i32] = (0..5).fold(vec::repeat(0i32, 5), |acc, i| acc.set(i, (i * 2 + 1) as i32));
  let same_out = copy_into(same, same, 5);
  println("alias:{same[0]},{same[4]},{same_out[0]},{same_out[4]}");

  // 3. Read-only versioned loop whose Vec dies immediately after the loop + u8 high bits.
  let s = sum_dead_vec(20);
  println("ro_dead:{s}");

  // 4. Empty & boundary cases: len == 0, p*p > limit, k == 0, r == 0.
  let empty: Vec[i32] = [];
  let empty2 = copy_into(empty, empty, 0);
  let empty_len = empty2.len();
  let f: Vec[u8] = vec::repeat(255u8, 10);
  let f2 = mark_step(f, 5, 10);
  let rev0 = reverse_prefix(vec::repeat(7i64, 3), 0);
  let rot0 = rotate_left(vec::repeat(1.5, 3), 0);
  println("empty:{empty_len},{f2[0]},{f2[9]},{rev0[0]},{rot0[0]}");
}
"#;
    let (n_out, w_out, n_code, w_code) = run_native_and_wasi("soundness_parity", src);
    assert_eq!(n_code, 0, "native exit non-zero");
    assert_eq!(w_code, 0, "wasi exit non-zero");
    assert_eq!(n_out, w_out, "native vs wasi mismatch");
    assert_eq!(
        n_out,
        "cow:10,15,100,105\nalias:1,9,1,9\nro_dead:110\nempty:0,255,255,7,1.5\n"
    );

    let stats = run_wasm_telemetry(src);
    assert_eq!(stats.exit_code, 0);
    assert!(!stats.trapped);
    assert_eq!(stats.live_allocs, 0, "zero leaks in soundness suite");
    assert_eq!(stats.stdout, n_out);
}

#[test]
fn signed_negative_index_and_wasm_u64_wraparound_hit_slow_path() {
    // Signed lower bound < 0 must NOT enter fast loop or wrap into u64::MAX.
    let signed_src = r#"
fn fill_signed(xs: Vec[i32], start: i32, end: i32) -> Vec[i32] {
  (start..end).fold(xs, |acc, i| acc.set(i as usize, 99i32))
}
fn main() with(Console) {
  let xs: Vec[i32] = vec::repeat(1i32, 5);
  let ys = fill_signed(xs, -1i32, 4i32);
  println("{ys[0]},{ys[3]}");
}
"#;
    let stats_s = run_wasm_telemetry(signed_src);
    assert!(
        stats_s.trapped,
        "signed -1 index must fall back to slow path and trap on Wasm"
    );

    // Bound >= 2^32 (0x1_0000_0001) on a 4-element Vec must fail the u64 guard and trap on Wasm,
    // never wrapping via i32.wrap_i64 to index 0 or 1.
    let wrap_src = r#"
fn read_huge(xs: Vec[i32], n: usize) -> i32 {
  (0..n).fold(0i32, |acc, i| acc + xs[i])
}
fn main() with(Console) {
  let xs: Vec[i32] = vec::repeat(7i32, 4);
  let big: usize = 4294967297;
  let total = read_huge(xs, big);
  println("{total}");
}
"#;
    let stats_w = run_wasm_telemetry(wrap_src);
    assert!(
        stats_w.trapped,
        "u64 bound >= 2^32 must fail preheader guard and trap on Wasm"
    );

    // Dynamic limit >= flags.len() in step_by marking loop must hit slow path and trap on Wasm.
    let oob_mark_src = r#"
fn mark_step(flags: Vec[u8], p: usize, limit: usize) -> Vec[u8] {
  ((p * p)..=limit).step_by(p).fold(flags, |acc, j| acc.set(j, 0u8))
}
fn main() with(Console) {
  let f: Vec[u8] = vec::repeat(1u8, 8);
  let f2 = mark_step(f, 2, 10);
  println("{f2[4]}");
}
"#;
    let stats_m = run_wasm_telemetry(oob_mark_src);
    assert!(
        stats_m.trapped,
        "step_by limit >= flags.len() must fail guard and trap on Wasm"
    );
}

#[test]
fn wasm_telemetry_zero_leaks_scaled_sieve_and_fannkuch() {
    let sieve_scaled = r#"
fn mark_multiples(flags: Vec[u8], p: usize, limit: usize) -> Vec[u8] {
  ((p * p)..=limit).step_by(p).fold(flags, |acc, j| acc.set(j, 0u8))
}
fn main() with(Console) {
  let n: usize = 10000;
  let init = vec::repeat(1u8, n + 1).set(0, 0u8).set(1, 0u8);
  let sieved = (2..).foldb(init, |flags, p| {
    if p * p > n {
      Stop(flags)
    } else if flags[p] != 0u8 {
      Continue(mark_multiples(flags, p, n))
    } else {
      Continue(flags)
    }
  });
  let count = (2..=n).filter(|i| sieved[i] != 0u8).count();
  println("{count}");
}
"#;
    let s = run_wasm_telemetry(sieve_scaled);
    assert_eq!(s.exit_code, 0);
    assert!(!s.trapped);
    assert_eq!(s.live_allocs, 0, "scaled sieve leaks == 0");
    assert_eq!(s.stdout, "1229\n");

    let fk_scaled = fs::read_to_string("bench/gob/fannkuch_redux.gob")
        .expect("read fannkuch")
        .replace("const N: usize = 10;", "const N: usize = 7;");
    let fk = run_wasm_telemetry(&fk_scaled);
    assert_eq!(fk.exit_code, 0);
    assert!(!fk.trapped);
    assert_eq!(fk.live_allocs, 0, "scaled fannkuch leaks == 0");
    assert_eq!(fk.stdout, "228\nPfannkuchen(7) = 16\n");
}

#[test]
fn target2_forward_copy_vec_reads_elides_rc_and_keeps_negative_cases_sound() {
    // 1. Verify ZERO RcInc/RcDec inside count_flips (bb10/bb11) and next_perm (bb4),
    //    and ZERO call $__rt_rc_dec in either Wasm function.
    let fk_src = fs::read_to_string("bench/gob/fannkuch_redux.gob").expect("read fannkuch");
    let (fk_ir, _) = lower_and_opt_llvm(&fk_src);
    for fname in ["count_flips", "next_perm"] {
        let f = fk_ir
            .functions
            .iter()
            .find(|f| f.name == fname)
            .unwrap_or_else(|| panic!("missing fn {fname}"));
        let rc_count = f
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .filter(|i| matches!(i, IrInst::RcInc { .. } | IrInst::RcDec { .. }))
            .count();
        assert_eq!(
            rc_count, 0,
            "{fname} must have zero RcInc/RcDec after Copy->VecGetRaw forwarding (got {rc_count})"
        );
    }
    let fk_wat = wasmprinter_or_tools(&emit_wasm(&fk_ir));
    let cf_wat = fk_wat
        .split("(func $count_flips")
        .nth(1)
        .unwrap()
        .split("(func $next_perm")
        .next()
        .unwrap();
    let np_wat = fk_wat
        .split("(func $next_perm")
        .nth(1)
        .unwrap()
        .split("(func $main")
        .next()
        .unwrap();
    assert!(!cf_wat.contains("__rt_rc_dec"), "count_flips has zero __rt_rc_dec");
    assert!(!np_wat.contains("__rt_rc_dec"), "next_perm has zero __rt_rc_dec");

    // 2. Negative soundness cases:
    //    - Copy followed by CoW mutation on `b`, then reading `a[0]` (must keep `a` intact!)
    //    - Copy followed by opaque call, then reading `a[0]`
    //    - Copy where `a` is returned/used in a successor block
    let neg_src = r#"
fn touch_opaque(v: Vec[i32]) -> i32 with(Console) {
  let n = v.len();
  if n > 99999 {
    println("big");
  }
  v[0]
}

fn copy_then_mutate_then_read(a: Vec[i32]) -> (i32, i32) {
  let b = a;
  let b2 = b.set(0, 99i32);
  (a[0], b2[0])
}

fn copy_then_call_then_read(a: Vec[i32]) -> (i32, i32) with(Console) {
  let b = a;
  let r = touch_opaque(b);
  (a[0], r)
}

fn copy_live_across_branch(a: Vec[i32], cond: bool) -> (Vec[i32], i32) {
  let b = a;
  let x = if cond { b[0] } else { a[0] };
  (a, x)
}

fn main() with(Console) {
  let v: Vec[i32] = vec::repeat(7i32, 3);
  let (old1, new1) = copy_then_mutate_then_read(v);
  let (old2, new2) = copy_then_call_then_read(vec::repeat(5i32, 3));
  let (v3, x3) = copy_live_across_branch(vec::repeat(11i32, 3), false);
  let (v4, x4) = copy_live_across_branch(vec::repeat(13i32, 3), true);
  println("mut:{old1},{new1} call:{old2},{new2} br:{v3[0]},{x3},{v4[0]},{x4}");
}
"#;
    let (n_out, w_out, n_code, w_code) = run_native_and_wasi("target2_neg", neg_src);
    assert_eq!(n_code, 0);
    assert_eq!(w_code, 0);
    assert_eq!(n_out, w_out);
    assert_eq!(n_out, "mut:7,99 call:5,5 br:11,11,13,13\n");

    let stats = run_wasm_telemetry(neg_src);
    assert_eq!(stats.exit_code, 0);
    assert!(!stats.trapped);
    assert_eq!(stats.live_allocs, 0, "target2 negative cases zero leaks");
    assert_eq!(stats.stdout, n_out);
}

#[test]
fn range_interval_versioning_guards_and_trap_preservation() {
    // 1. spectral_norm: IR/WAT proof + strict IEEE FP (zero `fadd reassoc`) + dual-backend parity.
    let sn_src = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bench/gob/spectral_norm.gob"),
    )
    .expect("read spectral_norm.gob");
    let (sn_ir, sn_ll) = lower_and_opt_llvm(&sn_src);
    assert!(
        !sn_ll.contains("reassoc"),
        "range versioning must NOT introduce `reassoc` fast-math flags"
    );
    let sn_eval = sn_ir
        .functions
        .iter()
        .find(|f| f.name == "eval_a_times_u")
        .expect("eval_a_times_u in IR");
    let fast_has_wrapping_mul = sn_eval.blocks.iter().any(|bb| {
        bb.insts
            .iter()
            .any(|i| matches!(i, IrInst::VecGetUnchecked { .. }))
            && bb.insts.iter().any(|i| {
                matches!(
                    i,
                    IrInst::BinOp {
                        op: gobln_ir::IrBinOp::Mul,
                        operand_ty: gobln_ir::IrType::I64,
                        ..
                    }
                )
            })
    });
    assert!(
        fast_has_wrapping_mul,
        "eval_a_times_u fast clone must hoist checked Usize Mul to wrapping I64 Mul"
    );
    let (sn_nat, sn_wasi, sn_nc, sn_wc) = run_native_and_wasi("range_sn_parity", &sn_src);
    assert_eq!(sn_nc, 0);
    assert_eq!(sn_wc, 0);
    assert_eq!(sn_nat, "1.274224152\n");
    assert_eq!(sn_wasi, sn_nat);

    // 2. Small-array guard threshold tests (no large allocation):
    //    k = 0x7FFF_FFFF (fast path), 0x8000_0000 (slow non-overflowing), u32::MAX (exact max
    //    where k * (k + 1) fits in u64), len == 0, len == 1.
    let ok_src = r#"
fn tri_sum(xs: Vec[usize], k: usize) -> usize {
  let n = xs.len();
  (0..n).fold(0usize, |acc, j| {
    let t = k + j;
    let p = t * (t + 1usize);
    acc + (p / 2usize) + xs[j]
  })
}

fn main() with(Console) {
  let xs: Vec[usize] = [3usize, 5usize];
  let e0: Vec[usize] = vec::new[usize]();
  let e1: Vec[usize] = [7usize];
  let r_max_fast = tri_sum(xs, 0x7FFF_FFFFusize);
  let r_above = tri_sum(xs, 0x8000_0000usize);
  let r_u32_max = tri_sum(e1, 4_294_967_295usize);
  let r_empty = tri_sum(e0, 0xFFFF_FFFF_FFFF_FFFFusize);
  println("{r_max_fast},{r_above},{r_u32_max},{r_empty}");
}
"#;
    let (ok_ir, ok_ll) = lower_and_opt_llvm(ok_src);
    assert!(
        ok_ll.contains("icmp ule i64") || ok_ll.contains("2147483647"),
        "expected unsigned range guard `<= 0x7FFF_FFFF` in LLVM IR"
    );
    assert!(
        ok_ir.functions.iter().any(|f| {
            f.blocks.iter().any(|bb| {
                bb.insts
                    .iter()
                    .any(|i| matches!(i, IrInst::VecGetUnchecked { .. }))
            })
        }),
        "tri_sum loop must be versioned"
    );
    let (ok_nat, ok_wasi, ok_nc, ok_wc) = run_native_and_wasi("range_ok_bounds", ok_src);
    assert_eq!(ok_nc, 0);
    assert_eq!(ok_wc, 0);
    assert_eq!(ok_nat, ok_wasi);
    let t0 = 0x7FFF_FFFFu128;
    let exp_fast = (t0 * (t0 + 1) / 2 + 3) + ((t0 + 1) * (t0 + 2) / 2 + 5);
    let t1 = 0x8000_0000u128;
    let exp_above = (t1 * (t1 + 1) / 2 + 3) + ((t1 + 1) * (t1 + 2) / 2 + 5);
    let tm = 4_294_967_295u128;
    let exp_u32 = tm * (tm + 1) / 2 + 7;
    assert_eq!(ok_nat, format!("{exp_fast},{exp_above},{exp_u32},0\n"));

    let ok_stats = run_wasm_telemetry(ok_src);
    assert_eq!(ok_stats.exit_code, 0);
    assert!(!ok_stats.trapped);
    assert_eq!(ok_stats.live_allocs, 0, "range boundary test zero leaks");

    // 3. Overflow trap preservation: k = u32::MAX + 1 overflows `k * (k + 1)` -> MUST trap!
    let trap_u32p1 = r#"
fn tri_sum(xs: Vec[usize], k: usize) -> usize {
  let n = xs.len();
  (0..n).fold(0usize, |acc, j| {
    let t = k + j;
    let p = t * (t + 1usize);
    acc + (p / 2usize) + xs[j]
  })
}
fn main() with(Console) {
  let xs: Vec[usize] = [1usize, 2usize];
  println("{tri_sum(xs, 4_294_967_296usize)}");
}
"#;
    let (_, _, n_c1, w_c1) = run_native_and_wasi("range_trap_u32p1", trap_u32p1);
    assert_ne!(n_c1, 0, "k = u32::MAX + 1 must trap on Native");
    assert_ne!(w_c1, 0, "k = u32::MAX + 1 must trap on WASI");

    // 4. High-bit unsigned guard test: k = 1 << 63 MUST take slow path (unsigned `<=`), NOT wrap!
    let trap_hibits = r#"
fn add_sum(xs: Vec[usize], k: usize) -> usize {
  let n = xs.len();
  (0..n).fold(0usize, |acc, j| acc + (k + k) + xs[j])
}
fn main() with(Console) {
  let xs: Vec[usize] = [1usize, 2usize];
  let big = 1usize << 63usize;
  println("{add_sum(xs, big)}");
}
"#;
    let (_, _, n_c2, w_c2) = run_native_and_wasi("range_trap_hibit", trap_hibits);
    assert_ne!(n_c2, 0, "k = 1 << 63 must take slow path and trap on Native");
    assert_ne!(w_c2, 0, "k = 1 << 63 must take slow path and trap on WASI");

    // 5. Negative check: non-monotonic loop-carried recurrence (`acc = acc * 2 + xs[j]`) must NOT
    //    emit a pointless `<= 0x7FFF_FFFF` range-overflow guard!
    let no_guard_src = r#"
fn rec_sum(xs: Vec[usize]) -> usize {
  let n = xs.len();
  (0..n).fold(1usize, |acc, j| acc * 2usize + xs[j])
}
fn main() with(Console) {
  let xs: Vec[usize] = [1usize, 2usize, 3usize];
  println("{rec_sum(xs)}");
}
"#;
    let (ng_ir, _) = lower_and_opt_llvm(no_guard_src);
    let has_guard_const = ng_ir.functions.iter().any(|f| {
        f.blocks.iter().any(|bb| {
            bb.insts.iter().any(|i| {
                matches!(
                    i,
                    IrInst::ConstUsize {
                        val: 0x7FFF_FFFF,
                        ..
                    }
                )
            })
        })
    });
    assert!(
        !has_guard_const,
        "loop-carried recurrence with Top operand must NOT emit a 0x7FFF_FFFF range guard"
    );
}
