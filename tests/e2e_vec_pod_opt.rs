//! Focused IR, Core Wasm, and Native LLVM tests for Commit 1 (`VecSetFields` partial stores &
//! dominated bounds-check elimination) and Commit 2 (preheader `VecEnsureUnique` hoisting).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use gobln::{check_program, parse_source};
use gobln_ir::{
    BasicBlock, BlockId, FuncId, IrFunction, IrInst, IrModule, IrType, LocalId, Ownership,
    StructId, Terminator, layout::build_struct_layout, lower_program,
    optimize_vec_set_fields_and_bounds,
};
use gobln_llvm::{EmitMode, OptLevel, emit_llvm_ir, optimize_llvm_ir};
use gobln_wasm::emit_wasm;
use wasmtime::{Caller, Engine, Linker, Module, Store};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static GOB_BIN: OnceLock<PathBuf> = OnceLock::new();

#[derive(Debug)]
struct ProcExit(i32);

impl std::fmt::Display for ProcExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "proc_exit({})", self.0)
    }
}

impl std::error::Error for ProcExit {}

fn fresh_temp_dir(tag: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "gobln_vec_pod_opt_{tag}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn gob_binary() -> &'static PathBuf {
    GOB_BIN.get_or_init(|| {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let rt_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-runtime"])
            .current_dir(&manifest_dir)
            .status()
            .expect("build gobln-runtime");
        assert!(rt_status.success());
        let cli_status = Command::new("cargo")
            .args(["build", "--offline", "-p", "gobln-cli", "--bin", "gob"])
            .current_dir(&manifest_dir)
            .status()
            .expect("build gob");
        assert!(cli_status.success());
        manifest_dir.join("target/debug/gob")
    })
}

fn compile_ir(src: &str) -> IrModule {
    let ast = parse_source("test.gob", src).expect("parse ok");
    let typed =
        check_program("test.gob", src, &ast).unwrap_or_else(|e| panic!("typeck failed: {e:?}"));
    lower_program(&typed)
}

fn run_wasm_checked(src: &str) -> Result<(i32, String, i32), wasmtime::Error> {
    let ir = compile_ir(src);
    let wasm_bytes = emit_wasm(&ir);
    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("emitted .wasm must pass wasmparser validation");

    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).expect("wasmtime load");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "proc_exit",
            |_caller: Caller<'_, Vec<u8>>, code: i32| -> Result<(), wasmtime::Error> {
                Err(wasmtime::Error::new(ProcExit(code)))
            },
        )
        .expect("proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, Vec<u8>>,
             _fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten: i32|
             -> i32 {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .unwrap();
                let mut total = 0u32;
                for i in 0..iovs_len {
                    let base = (iovs + i * 8) as usize;
                    let mut buf = [0u8; 8];
                    mem.read(&caller, base, &mut buf).unwrap();
                    let ptr = u32::from_le_bytes(buf[0..4].try_into().unwrap()) as usize;
                    let len = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as usize;
                    let mut data = vec![0u8; len];
                    mem.read(&caller, ptr, &mut data).unwrap();
                    caller.data_mut().extend_from_slice(&data);
                    total += len as u32;
                }
                mem.write(&mut caller, nwritten as usize, &total.to_le_bytes())
                    .unwrap();
                0
            },
        )
        .expect("fd_write");

    let mut store = Store::new(&engine, Vec::new());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let start = instance
        .get_typed_func::<(), ()>(&mut store, "_start")
        .expect("_start");
    let live_fn = instance
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs");
    let code = match start.call(&mut store, ()) {
        Ok(()) => 0,
        Err(err) => match err.downcast_ref::<ProcExit>() {
            Some(ProcExit(c)) => *c,
            None => return Err(err),
        },
    };
    let live = live_fn.call(&mut store, ()).expect("live_allocs");
    let stdout = String::from_utf8(store.into_data()).expect("utf8 stdout");
    Ok((code, stdout, live))
}

fn verify_dual_backend(tag: &str, uses: &str, body_and_helpers: &str, expected_stdout: &str) {
    let wasm_src =
        format!("{uses}\n{body_and_helpers}\nfn main() with(Console) {{ run_all(); }}\n");
    let (code, wasm_out, live) = run_wasm_checked(&wasm_src).expect("wasm must not trap");
    assert_eq!(
        code, 0,
        "`{tag}` wasm exited with {code}, stdout:\n{wasm_out}"
    );
    assert_eq!(wasm_out, expected_stdout, "`{tag}` wasm stdout mismatch");
    assert_eq!(live, 0, "`{tag}` wasm leaked {live} allocations");

    let ir = compile_ir(&wasm_src);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let _ = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("LLVM opt -O2 verifier must pass");

    let native_src = format!(
        r#"{uses}
extern "C" {{
  fn gob_alloc_telemetry_enabled() -> i32;
  fn gob_get_live_allocs() -> i64;
}}
{body_and_helpers}
fn main() with(Console, Ffi) {{
  if gob_alloc_telemetry_enabled() != 1i32 {{
    Console::println("TELEMETRY_DISABLED");
  }} else {{
    let before = gob_get_live_allocs();
    run_all();
    let after = gob_get_live_allocs();
    if after != before {{
      Console::println("NATIVE_LEAK={{after - before}}");
    }} else {{
      Console::println("NATIVE_ZERO_LEAK");
    }}
  }}
}}
"#
    );
    let bin = gob_binary();
    let dir = fresh_temp_dir(tag);
    let file = dir.join(format!("{tag}.gob"));
    fs::write(&file, &native_src).expect("write source");
    let out = Command::new(bin)
        .args(["exec", "--no-cache", "--target", "native"])
        .arg(&file)
        .output()
        .expect("run gob native");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        out.status.success(),
        "native `{tag}` failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let expected_native = format!("{expected_stdout}NATIVE_ZERO_LEAK\n");
    assert_eq!(
        stdout, expected_native,
        "`{tag}` native stdout/leak mismatch"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn nbody_partial_vec_set_fields_and_bounds_elision() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = manifest_dir.join("bench/gob/nbody.gob");
    let src = fs::read_to_string(&path).expect("read nbody.gob");
    let ast = parse_source("nbody.gob", &src).expect("parse nbody");
    let typed = check_program("nbody.gob", &src, &ast).expect("typeck nbody");
    let ir = lower_program(&typed);

    let main_fn = ir
        .functions
        .iter()
        .find(|f| f.name == "main")
        .expect("main fn");
    let mut sets = Vec::new();
    let mut checked_gets = 0usize;
    let mut unchecked_gets = 0usize;
    for bb in &main_fn.blocks {
        for inst in &bb.insts {
            match inst {
                IrInst::VecSetFields {
                    fields,
                    check_bounds,
                    ..
                } => sets.push((
                    fields.iter().map(|f| f.is_some()).collect::<Vec<_>>(),
                    *check_bounds,
                )),
                IrInst::VecFieldGet {
                    check_bounds: true, ..
                } => checked_gets += 1,
                IrInst::VecFieldGet {
                    check_bounds: false,
                    ..
                } => unchecked_gets += 1,
                _ => {}
            }
        }
    }
    assert_eq!(
        sets.len(),
        3,
        "expected 3 VecSetFields in nbody main (2 in bb14, 1 in bb20)"
    );
    // All 3 VecSetFields are dominated by VecFieldGet(check_bounds: true).
    for (mask, cb) in &sets {
        assert!(
            !cb,
            "VecSetFields bounds check should be elided in nbody: {sets:?}"
        );
        assert_eq!(mask.len(), 7);
    }
    // bb14 updates only vx,vy,vz (fields 3,4,5); bb20 updates only x,y,z (fields 0,1,2).
    assert_eq!(
        sets[0].0,
        vec![false, false, false, true, true, true, false]
    );
    assert_eq!(
        sets[1].0,
        vec![false, false, false, true, true, true, false]
    );
    assert_eq!(
        sets[2].0,
        vec![true, true, true, false, false, false, false]
    );
    // 2 checked VecFieldGets in bb14 (bi.x, bj.x) + 1 in bb20 (b.x).
    assert_eq!(checked_gets, 3, "expected exactly 3 checked VecFieldGets");
    // Dead pass-through reads (8 in bb14 + 4 in bb20) swept AND 4 dup mass reads CSE'd (l67,l72,l87,l92).
    // Remaining unchecked reads in bb14: bi.{y,z,vx,vy,vz,m} (6) + bj.{y,z,vx,vy,vz,m} (6) = 12;
    // in bb20: b.{y,z,vx,vy,vz} (5) -> total 17 (bb14 total: 14, bb20 total: 6).
    assert_eq!(
        unchecked_gets, 17,
        "expected 17 live unchecked VecFieldGets after sweep + CSE"
    );
}

#[test]
fn aliasing_i_eq_j_does_not_skip_overwritten_field() {
    let uses = "use std::testing::assert;";
    let src = r#"
type Pair = (x: i64, y: i64, z: i64);

fn update_pair(xs: Vec[Pair], i: usize, j: usize) -> Vec[Pair] {
  let a = xs[i];
  let b = xs[j];
  // Force `b` fields to be read before `xs1` is created (matches nbody's fused read order).
  let bx = b.x;
  let by = b.y;
  let bz = b.z;
  let ax = a.x + 100i64;
  let ay = a.y;
  let az = a.z;
  let xs1 = vec::set(xs, i, Pair(x: ax, y: ay, z: az));
  // `bx` was read BEFORE xs1 wrote field 0! When i == j, field 0 MUST NOT be skipped;
  // field 2 (z) was NOT written by xs1, so it IS safely skipped.
  vec::set(xs1, j, Pair(x: bx, y: by + 10i64, z: bz))
}

fn run_all() with(Console) {
  let xs: Vec[Pair] = [Pair(x: 1i64, y: 2i64, z: 3i64), Pair(x: 4i64, y: 5i64, z: 6i64)];
  let same = update_pair(xs, 0usize, 0usize);
  assert(same[0usize].x == 1i64 && same[0usize].y == 12i64 && same[0usize].z == 3i64);
  let diff = update_pair(xs, 0usize, 1usize);
  assert(diff[0usize].x == 101i64 && diff[0usize].y == 2i64 && diff[0usize].z == 3i64);
  assert(diff[1usize].x == 4i64 && diff[1usize].y == 15i64 && diff[1usize].z == 6i64);
  Console::println("ok_alias_i_eq_j");
}
"#;
    verify_dual_backend("alias_i_eq_j", uses, src, "ok_alias_i_eq_j\n");

    let ir = compile_ir(&format!(
        "{uses}\n{src}\nfn main() with(Console) {{ run_all(); }}\n"
    ));
    let sets: Vec<_> = ir
        .functions
        .iter()
        .filter(|f| {
            f.name.contains("update_pair") || f.name.contains("run_all") || f.name == "main"
        })
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts)
        .filter_map(|i| match i {
            IrInst::VecSetFields { fields, .. } => {
                Some(fields.iter().map(|x| x.is_some()).collect::<Vec<_>>())
            }
            _ => None,
        })
        .collect();
    assert!(
        sets.len() >= 2 && sets.len() % 2 == 0,
        "expected pairs of VecSetFields in {:?}: {sets:?}",
        ir.functions.iter().map(|f| &f.name).collect::<Vec<_>>()
    );
    // Each pair: first writes only x (0); second MUST write both x (0) AND y (1), skipping only z (2).
    for pair in sets.chunks_exact(2) {
        assert_eq!(pair[0], vec![true, false, false]);
        assert_eq!(pair[1], vec![true, true, false]);
    }
}

#[test]
fn cow_partial_vec_set_fields_and_bounds_check_after_push_pop() {
    let uses = "use std::testing::assert;";
    let src = r#"
type Pair = (x: i64, y: i64, z: i64);

fn bump_y_after_push(xs: Vec[Pair], i: usize) -> Vec[Pair] {
  let a = xs[i];
  let xs1 = vec::push(xs, Pair(x: 9i64, y: 9i64, z: 9i64));
  let (xs2, _popped) = vec::pop(xs1);
  vec::set(xs2, i, Pair(x: a.x, y: a.y + 1i64, z: a.z))
}

fn cow_partial(xs: Vec[Pair]) -> (Vec[Pair], Vec[Pair]) {
  let a = xs[0usize];
  let ys = vec::set(xs, 0usize, Pair(x: a.x, y: a.y + 50i64, z: a.z));
  (xs, ys)
}

fn run_all() with(Console) {
  let xs: Vec[Pair] = [Pair(x: 1i64, y: 2i64, z: 3i64)];
  let (orig, upd) = cow_partial(xs);
  assert(orig[0usize].x == 1i64 && orig[0usize].y == 2i64 && orig[0usize].z == 3i64);
  assert(upd[0usize].x == 1i64 && upd[0usize].y == 52i64 && upd[0usize].z == 3i64);
  let bp = bump_y_after_push(orig, 0usize);
  assert(bp[0usize].x == 1i64 && bp[0usize].y == 3i64 && bp[0usize].z == 3i64);
  Console::println("ok_cow_push_pop");
}
"#;
    verify_dual_backend("cow_push_pop", uses, src, "ok_cow_push_pop\n");

    let ir = compile_ir(&format!(
        "{uses}\n{src}\nfn main() with(Console) {{ run_all(); }}\n"
    ));
    let all_insts: Vec<_> = ir
        .functions
        .iter()
        .filter(|f| {
            f.name.contains("bump_y_after_push") || f.name.contains("run_all") || f.name == "main"
        })
        .flat_map(|f| &f.blocks)
        .flat_map(|b| &b.insts)
        .collect();
    let pop_pos = all_insts
        .iter()
        .position(|i| matches!(i, IrInst::VecPop { .. }))
        .unwrap_or_else(|| {
            panic!(
                "VecPop not found in {:?}",
                ir.functions.iter().map(|f| &f.name).collect::<Vec<_>>()
            )
        });
    let set = all_insts[pop_pos + 1..]
        .iter()
        .find_map(|i| match i {
            IrInst::VecSetFields {
                fields,
                check_bounds,
                ..
            } => Some((
                fields.iter().map(|x| x.is_some()).collect::<Vec<_>>(),
                *check_bounds,
            )),
            _ => None,
        })
        .expect("VecSetFields after VecPop");
    // push/pop invalidates both `checked_groups` and `field_origin`!
    assert!(
        set.1,
        "VecSetFields after push/pop must keep check_bounds: true"
    );
    assert_eq!(set.0, vec![true, true, true]);
}

#[test]
fn oob_vec_set_fields_traps_on_wasm() {
    let src = r#"
type Pair = (x: i64, y: i64);
fn main() with(Console) {
  let xs: Vec[Pair] = [Pair(x: 1i64, y: 2i64)];
  let ys = vec::set(xs, 5usize, Pair(x: 3i64, y: 4i64));
  Console::println("{len(ys)}");
}
"#;
    let res = run_wasm_checked(src);
    assert!(res.is_err(), "OOB VecSetFields must trap on Wasm");
}

#[test]
fn swap_reverse_and_reassigned_index_invalidate_origins() {
    let sid = StructId(0);
    let sl = build_struct_layout(
        sid,
        "Pair".into(),
        vec![("x".into(), IrType::I64), ("y".into(), IrType::I64)],
    );
    let mk_module = |insts: Vec<IrInst>| IrModule {
        functions: vec![IrFunction {
            id: FuncId(0),
            name: "test".into(),
            params: vec![
                (LocalId(0), IrType::VecPtr, Ownership::Owned),
                (LocalId(1), IrType::Usize, Ownership::Borrowed),
                (LocalId(2), IrType::Usize, Ownership::Borrowed),
            ],
            ret_type: IrType::VecPtr,
            locals: vec![
                IrType::VecPtr, // 0: v
                IrType::Usize,  // 1: i
                IrType::Usize,  // 2: j
                IrType::I64,    // 3: f0
                IrType::I64,    // 4: f1
                IrType::VecPtr, // 5: v1
                IrType::VecPtr, // 6: v2
            ],
            blocks: vec![BasicBlock {
                id: BlockId(0),
                insts,
                inst_locs: Vec::new(),
                term: Terminator::Return {
                    value: Some(LocalId(6)),
                },
            }],
            effects: gobln_ir::FnEffectFlags::empty(),
        }],
        module_name: None,
        source_locs: Vec::new(),
        structs: vec![sl.clone()],
        enums: Vec::new(),
        inline_arrays: Vec::new(),
        dicts: Vec::new(),
        extern_fns: Vec::new(),
        strings: Vec::new(),
        entry_func: None,
        exports: Vec::new(),
        tests: Vec::new(),
        required_runtime_features: Default::default(),
    };

    // Case 1: VecSwap invalidates field_origin but preserves len (check_bounds -> false).
    let mut m_swap = mk_module(vec![
        IrInst::VecFieldGet {
            dst: LocalId(3),
            vec: LocalId(0),
            index: LocalId(1),
            index_ty: IrType::Usize,
            struct_id: sid,
            field_idx: 0,
            check_bounds: true,
        },
        IrInst::VecFieldGet {
            dst: LocalId(4),
            vec: LocalId(0),
            index: LocalId(1),
            index_ty: IrType::Usize,
            struct_id: sid,
            field_idx: 1,
            check_bounds: false,
        },
        IrInst::VecSwap {
            dst: LocalId(5),
            vec: LocalId(0),
            i: LocalId(1),
            j: LocalId(2),
            elem_ty: IrType::StructPtr(sid),
        },
        IrInst::VecSetFields {
            dst: LocalId(6),
            vec: LocalId(5),
            index: LocalId(1),
            index_ty: IrType::Usize,
            struct_id: sid,
            fields: vec![Some(LocalId(3)), Some(LocalId(4))],
            check_bounds: true,
            assume_unique: false,
        },
    ]);
    optimize_vec_set_fields_and_bounds(&mut m_swap);
    match &m_swap.functions[0].blocks[0].insts[3] {
        IrInst::VecSetFields {
            fields,
            check_bounds,
            ..
        } => {
            assert_eq!(*fields, vec![Some(LocalId(3)), Some(LocalId(4))]);
            assert!(
                !*check_bounds,
                "VecSwap preserves len so bounds check stays elided"
            );
        }
        other => panic!("unexpected inst: {other:?}"),
    }

    // Case 2: VecReverse invalidates field_origin but preserves len (check_bounds -> false).
    let mut m_rev = mk_module(vec![
        IrInst::VecFieldGet {
            dst: LocalId(3),
            vec: LocalId(0),
            index: LocalId(1),
            index_ty: IrType::Usize,
            struct_id: sid,
            field_idx: 0,
            check_bounds: true,
        },
        IrInst::VecReverse {
            dst: LocalId(5),
            vec: LocalId(0),
            elem_ty: IrType::StructPtr(sid),
        },
        IrInst::VecSetFields {
            dst: LocalId(6),
            vec: LocalId(5),
            index: LocalId(1),
            index_ty: IrType::Usize,
            struct_id: sid,
            fields: vec![Some(LocalId(3)), None],
            check_bounds: true,
            assume_unique: false,
        },
    ]);
    optimize_vec_set_fields_and_bounds(&mut m_rev);
    match &m_rev.functions[0].blocks[0].insts[2] {
        IrInst::VecSetFields {
            fields,
            check_bounds,
            ..
        } => {
            assert_eq!(fields[0], Some(LocalId(3)));
            assert!(!*check_bounds);
        }
        other => panic!("unexpected inst: {other:?}"),
    }

    // Case 3: Reassigned index invalidates both field_origin and checked_groups.
    let mut m_reidx = mk_module(vec![
        IrInst::VecFieldGet {
            dst: LocalId(3),
            vec: LocalId(0),
            index: LocalId(1),
            index_ty: IrType::Usize,
            struct_id: sid,
            field_idx: 0,
            check_bounds: true,
        },
        IrInst::Copy {
            dst: LocalId(1),
            src: LocalId(2),
        },
        IrInst::VecSetFields {
            dst: LocalId(6),
            vec: LocalId(0),
            index: LocalId(1),
            index_ty: IrType::Usize,
            struct_id: sid,
            fields: vec![Some(LocalId(3)), None],
            check_bounds: true,
            assume_unique: false,
        },
    ]);
    optimize_vec_set_fields_and_bounds(&mut m_reidx);
    match &m_reidx.functions[0].blocks[0].insts[2] {
        IrInst::VecSetFields {
            fields,
            check_bounds,
            ..
        } => {
            assert_eq!(fields[0], Some(LocalId(3)));
            assert!(
                *check_bounds,
                "reassigned index must keep check_bounds: true"
            );
        }
        other => panic!("unexpected inst: {other:?}"),
    }

    // Case 4: All-unchanged VecSetFields with check_bounds: false becomes Copy; with check_bounds: true stays.
    let mut m_noop = mk_module(vec![
        IrInst::VecFieldGet {
            dst: LocalId(3),
            vec: LocalId(0),
            index: LocalId(1),
            index_ty: IrType::Usize,
            struct_id: sid,
            field_idx: 0,
            check_bounds: true,
        },
        IrInst::VecFieldGet {
            dst: LocalId(4),
            vec: LocalId(0),
            index: LocalId(1),
            index_ty: IrType::Usize,
            struct_id: sid,
            field_idx: 1,
            check_bounds: false,
        },
        IrInst::VecSetFields {
            dst: LocalId(6),
            vec: LocalId(0),
            index: LocalId(1),
            index_ty: IrType::Usize,
            struct_id: sid,
            fields: vec![Some(LocalId(3)), Some(LocalId(4))],
            check_bounds: true,
            assume_unique: false,
        },
    ]);
    optimize_vec_set_fields_and_bounds(&mut m_noop);
    assert!(
        matches!(
            m_noop.functions[0].blocks[0].insts[1],
            IrInst::Copy {
                dst: LocalId(6),
                src: LocalId(0)
            }
        ),
        "all-unchanged dominated VecSetFields should become Copy, got {:?}",
        m_noop.functions[0].blocks[0].insts
    );
}

#[test]
fn nbody_hoists_vec_ensure_unique_to_outer_preheader() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = manifest_dir.join("bench/gob/nbody.gob");
    let src = fs::read_to_string(&path).expect("read nbody.gob");
    let ast = parse_source("nbody.gob", &src).expect("parse nbody");
    let typed = check_program("nbody.gob", &src, &ast).expect("typeck nbody");
    let ir = lower_program(&typed);

    let main_fn = ir
        .functions
        .iter()
        .find(|f| f.name == "main")
        .expect("main fn");
    let mut ensure_unique = 0usize;
    let mut rc_incs = 0usize;
    let mut rc_decs = 0usize;
    let mut assume_flags = Vec::new();
    for bb in &main_fn.blocks {
        for inst in &bb.insts {
            match inst {
                IrInst::VecEnsureUnique { .. } => ensure_unique += 1,
                IrInst::RcInc { .. } => rc_incs += 1,
                IrInst::RcDec { .. } => rc_decs += 1,
                IrInst::VecSetFields { assume_unique, .. } => assume_flags.push(*assume_unique),
                _ => {}
            }
        }
    }
    assert_eq!(
        ensure_unique, 1,
        "nbody main must hoist exactly 1 VecEnsureUnique"
    );
    assert_eq!(
        assume_flags,
        vec![true, true, true],
        "all 3 VecSetFields must have assume_unique: true"
    );
    assert_eq!(rc_incs, 0, "nbody main must have zero RcInc");
    assert_eq!(rc_decs, 1, "nbody main must have exactly 1 RcDec at exit");

    let wasm_bytes = emit_wasm(&ir);
    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("nbody.wasm must validate");
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let _ = optimize_llvm_ir(&raw_ll, OptLevel::O2).expect("nbody LLVM opt -O2 must pass");
}

#[test]
fn hoisted_cow_empty_and_rc_vec_dual_backend() {
    let uses = "use std::testing::assert;";
    let src = r#"
type Pair = (x: i64, y: i64);

fn bump_all(xs: Vec[Pair]) -> Vec[Pair] {
  (0usize..len(xs)).fold(xs, |acc, i| {
    let p = acc[i];
    vec::set(acc, i, Pair(x: p.x + 10i64, y: p.y))
  })
}

fn bump_n(xs: Vec[Pair], n: usize) -> Vec[Pair] {
  (0usize..n).fold(xs, |acc, i| {
    let p = acc[i];
    vec::set(acc, i, Pair(x: p.x + 1i64, y: p.y))
  })
}

fn bump_if(xs: Vec[Pair], flag: bool) -> Vec[Pair] {
  (0usize..len(xs)).fold(xs, |acc, i| {
    if flag {
      let p = acc[i];
      vec::set(acc, i, Pair(x: p.x + 5i64, y: p.y))
    } else {
      acc
    }
  })
}

fn bump_stop(xs: Vec[Pair], stop_at: usize) -> Vec[Pair] {
  (0usize..len(xs)).foldb(xs, |acc, i| {
    if i == stop_at {
      Step::Stop(acc)
    } else {
      let p = acc[i];
      Step::Continue(vec::set(acc, i, Pair(x: p.x + 2i64, y: p.y)))
    }
  })
}

fn bump_rc_vec(xs: Vec[String]) -> Vec[String] {
  (0usize..len(xs)).fold(xs, |acc, i| {
    vec::set(acc, i, "{acc[i]}!")
  })
}

fn run_all() with(Console) {
  // Shared Vec (rc == 2) entering hoisted mutation loop: original intact, copy updated.
  let xs: Vec[Pair] = [Pair(x: 1i64, y: 2i64), Pair(x: 3i64, y: 4i64)];
  let ys = bump_all(xs);
  assert(xs[0usize].x == 1i64 && xs[1usize].x == 3i64);
  assert(ys[0usize].x == 11i64 && ys[1usize].x == 13i64);
  assert(ys[0usize].y == 2i64 && ys[1usize].y == 4i64);

  // Empty Vec (len == 0): guarded preheader skips VecEnsureUnique.
  let empty: Vec[Pair] = [];
  let empty2 = bump_all(empty);
  assert(len(empty2) == 0usize);

  // Runtime 0-trip loop (n == 0, len > 0): no clone, original unchanged.
  let z0 = bump_n(xs, 0usize);
  assert(z0[0usize].x == 1i64 && xs[0usize].x == 1i64);

  // Conditional write loop: exact results for both false and true.
  let c0 = bump_if(xs, false);
  let c1 = bump_if(xs, true);
  assert(c0[0usize].x == 1i64 && c1[0usize].x == 6i64 && xs[0usize].x == 1i64);

  // Early exit via Step::Stop.
  let s1 = bump_stop(xs, 1usize);
  assert(s1[0usize].x == 3i64 && s1[1usize].x == 3i64 && xs[0usize].x == 1i64);

  // Vec[RC] (Vec[String]) unaffected & leak-free.
  let ss: Vec[String] = ["a", "b"];
  let ss2 = bump_rc_vec(ss);
  assert(ss[0usize] == "a" && ss2[0usize] == "a!" && ss2[1usize] == "b!");

  Console::println("ok_hoist_all");
}
"#;
    verify_dual_backend("hoist_all", uses, src, "ok_hoist_all\n");

    let check_standalone = |_fn_src: &str, call_src: &str| -> (usize, Vec<bool>) {
        let snippet = format!(
            "type Pair = (x: i64, y: i64);\nfn work(xs: Vec[Pair], n: usize, flag: bool, stop_at: usize) -> Vec[Pair] {{ {call_src} }}\nfn main() {{ }}\n"
        );
        let ast = parse_source("test.gob", &snippet).expect("parse ok");
        let typed = check_program("test.gob", &snippet, &ast)
            .unwrap_or_else(|e| panic!("typeck failed: {e:?}"));
        let mut ir = gobln_ir::lower_program_raw(&typed);
        gobln_ir::optimize_pre_rc(&mut ir, &gobln_ir::OptOptions::default());
        gobln_ir::fuse_pod_vec_accesses(&mut ir);
        gobln_ir::optimize_vec_set_fields_and_bounds(&mut ir);
        gobln_ir::hoist_vec_uniqueness_out_of_loops(&mut ir);
        let work_fn = ir
            .functions
            .iter()
            .find(|f| f.name == "work")
            .expect("work");
        let eu = work_fn
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .filter(|i| matches!(i, IrInst::VecEnsureUnique { .. }))
            .count();
        let flags = work_fn
            .blocks
            .iter()
            .flat_map(|b| &b.insts)
            .filter_map(|i| match i {
                IrInst::VecSetFields { assume_unique, .. } => Some(*assume_unique),
                _ => None,
            })
            .collect();
        (eu, flags)
    };
    assert_eq!(
        check_standalone(
            "",
            "(0usize..len(xs)).fold(xs, |acc, i| { let p = acc[i]; vec::set(acc, i, Pair(x: p.x + 10i64, y: p.y)) })"
        ),
        (1, vec![true]),
        "0..len(xs) unconditional loop must hoist VecEnsureUnique"
    );
    assert_eq!(
        check_standalone(
            "",
            "(0usize..n).fold(xs, |acc, i| { let p = acc[i]; vec::set(acc, i, Pair(x: p.x + 1i64, y: p.y)) })"
        ),
        (0, vec![false]),
        "runtime 0-trip 0..n loop must NOT hoist"
    );
    assert_eq!(
        check_standalone(
            "",
            "(0usize..len(xs)).fold(xs, |acc, i| { if flag { let p = acc[i]; vec::set(acc, i, Pair(x: p.x + 5i64, y: p.y)) } else { acc } })"
        ),
        (0, vec![false]),
        "conditional write loop must NOT hoist"
    );
    assert_eq!(
        check_standalone(
            "",
            "(0usize..len(xs)).foldb(xs, |acc, i| { if i == stop_at { Step::Stop(acc) } else { let p = acc[i]; Step::Continue(vec::set(acc, i, Pair(x: p.x + 2i64, y: p.y))) } })"
        ),
        (0, vec![false]),
        "early-exit foldb loop must NOT hoist"
    );
}

#[test]
fn hoist_negative_opaque_call_and_escape_stay_false() {
    let uses = "use std::testing::assert;";
    let src = r#"
type Pair = (x: i64, y: i64);

fn observe(xs: Vec[Pair]) -> i64 {
  xs[0usize].x
}

fn mutate_with_call(xs: Vec[Pair]) -> Vec[Pair] {
  (0usize..len(xs)).fold(xs, |acc, i| {
    let _o = observe(acc);
    let p = acc[i];
    vec::set(acc, i, Pair(x: p.x + 1i64, y: p.y))
  })
}

fn run_all() with(Console) {
  let xs: Vec[Pair] = [Pair(x: 1i64, y: 2i64), Pair(x: 3i64, y: 4i64)];
  let ys = mutate_with_call(xs);
  assert(xs[0usize].x == 1i64 && ys[0usize].x == 2i64 && ys[1usize].x == 4i64);
  Console::println("ok_neg_hoist");
}
"#;
    verify_dual_backend("neg_hoist", uses, src, "ok_neg_hoist\n");

    let neg_src = r#"
type Pair = (x: i64, y: i64);
fn work(xs: Vec[Pair]) -> Vec[Pair] with(Console) {
  (0usize..len(xs)).fold(xs, |acc, i| {
    Console::println("{acc[0usize].x}");
    let p = acc[i];
    vec::set(acc, i, Pair(x: p.x + 1i64, y: p.y))
  })
}
fn main() { }
"#;
    let ast = parse_source("test.gob", neg_src).expect("parse ok");
    let typed =
        check_program("test.gob", neg_src, &ast).unwrap_or_else(|e| panic!("typeck failed: {e:?}"));
    let mut neg_ir = gobln_ir::lower_program_raw(&typed);
    gobln_ir::optimize_pre_rc(&mut neg_ir, &gobln_ir::OptOptions::default());
    gobln_ir::fuse_pod_vec_accesses(&mut neg_ir);
    gobln_ir::optimize_vec_set_fields_and_bounds(&mut neg_ir);
    gobln_ir::hoist_vec_uniqueness_out_of_loops(&mut neg_ir);
    let main_fn = neg_ir
        .functions
        .iter()
        .find(|f| f.name == "work")
        .expect("work");
    let eu = main_fn
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| matches!(i, IrInst::VecEnsureUnique { .. }))
        .count();
    let flags: Vec<_> = main_fn
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter_map(|i| match i {
            IrInst::VecSetFields { assume_unique, .. } => Some(*assume_unique),
            _ => None,
        })
        .collect();
    assert_eq!(eu, 0, "loop with effect call must NOT hoist");
    assert!(
        flags.iter().all(|&a| !a),
        "assume_unique must stay false when loop has effect call"
    );
}

#[test]
fn vec_field_get_cse_aliasing_invalidation_and_cross_block_copy() {
    let sid = StructId(0);
    let sl = build_struct_layout(
        sid,
        "Pair".into(),
        vec![("x".into(), IrType::I64), ("y".into(), IrType::I64)],
    );
    let mk_mod = |blocks: Vec<BasicBlock>, _ret_local: LocalId| IrModule {
        functions: vec![IrFunction {
            id: FuncId(0),
            name: "cse_test".into(),
            params: vec![
                (LocalId(0), IrType::VecPtr, Ownership::Owned),
                (LocalId(1), IrType::Usize, Ownership::Borrowed),
                (LocalId(2), IrType::Usize, Ownership::Borrowed),
            ],
            ret_type: IrType::I64,
            locals: vec![
                IrType::VecPtr, // 0: v
                IrType::Usize,  // 1: i
                IrType::Usize,  // 2: j
                IrType::I64,    // 3: a
                IrType::I64,    // 4: b
                IrType::I64,    // 5: c
                IrType::VecPtr, // 6: v1
                IrType::Usize,  // 7: i_alias
                IrType::I64,    // 8: d
                IrType::I64,    // 9: out
            ],
            blocks,
            effects: gobln_ir::FnEffectFlags::empty(),
        }],
        module_name: None,
        source_locs: Vec::new(),
        structs: vec![sl.clone()],
        enums: Vec::new(),
        inline_arrays: Vec::new(),
        dicts: Vec::new(),
        extern_fns: Vec::new(),
        strings: Vec::new(),
        entry_func: None,
        exports: Vec::new(),
        tests: Vec::new(),
        required_runtime_features: Default::default(),
    };

    // Case 1: i == j aliasing: writing field 0 invalidates cached field 0 across ALL indices,
    // while field 1 (None / unchanged) stays CSE-able!
    let mut m_alias = mk_mod(
        vec![BasicBlock {
            id: BlockId(0),
            insts: vec![
                IrInst::VecFieldGet {
                    dst: LocalId(3),
                    vec: LocalId(0),
                    index: LocalId(2),
                    index_ty: IrType::Usize,
                    struct_id: sid,
                    field_idx: 0,
                    check_bounds: true,
                },
                IrInst::VecFieldGet {
                    dst: LocalId(4),
                    vec: LocalId(0),
                    index: LocalId(2),
                    index_ty: IrType::Usize,
                    struct_id: sid,
                    field_idx: 1,
                    check_bounds: false,
                },
                IrInst::VecSetFields {
                    dst: LocalId(6),
                    vec: LocalId(0),
                    index: LocalId(1),
                    index_ty: IrType::Usize,
                    struct_id: sid,
                    fields: vec![Some(LocalId(4)), None],
                    check_bounds: true,
                    assume_unique: false,
                },
                IrInst::VecFieldGet {
                    dst: LocalId(5),
                    vec: LocalId(6),
                    index: LocalId(2),
                    index_ty: IrType::Usize,
                    struct_id: sid,
                    field_idx: 0,
                    check_bounds: false,
                },
                IrInst::VecFieldGet {
                    dst: LocalId(8),
                    vec: LocalId(6),
                    index: LocalId(2),
                    index_ty: IrType::Usize,
                    struct_id: sid,
                    field_idx: 1,
                    check_bounds: false,
                },
                IrInst::BinOp {
                    dst: LocalId(9),
                    op: gobln_ir::IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: LocalId(5),
                    rhs: LocalId(8),
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return {
                value: Some(LocalId(9)),
            },
        }],
        LocalId(9),
    );
    optimize_vec_set_fields_and_bounds(&mut m_alias);
    let gets: Vec<_> = m_alias.functions[0].blocks[0]
        .insts
        .iter()
        .filter_map(|i| match *i {
            IrInst::VecFieldGet {
                dst,
                field_idx,
                check_bounds,
                ..
            } => Some((dst, field_idx, check_bounds)),
            _ => None,
        })
        .collect();
    // Field 0 read after VecSetFields MUST stay (not CSE'd); field 1 duplicate MUST be CSE'd away.
    assert_eq!(
        gets,
        vec![
            (LocalId(3), 0, true),
            (LocalId(4), 1, false),
            (LocalId(5), 0, false)
        ]
    );

    // Case 2: Copy alias + index redefinition (`i_alias = i; i = j`) must NOT confuse `i_alias` with new `i`.
    let mut m_reidx = mk_mod(
        vec![BasicBlock {
            id: BlockId(0),
            insts: vec![
                IrInst::Copy {
                    dst: LocalId(7),
                    src: LocalId(1),
                },
                IrInst::VecFieldGet {
                    dst: LocalId(3),
                    vec: LocalId(0),
                    index: LocalId(7),
                    index_ty: IrType::Usize,
                    struct_id: sid,
                    field_idx: 0,
                    check_bounds: true,
                },
                IrInst::Copy {
                    dst: LocalId(1),
                    src: LocalId(2),
                },
                IrInst::VecFieldGet {
                    dst: LocalId(4),
                    vec: LocalId(0),
                    index: LocalId(1),
                    index_ty: IrType::Usize,
                    struct_id: sid,
                    field_idx: 0,
                    check_bounds: true,
                },
                IrInst::BinOp {
                    dst: LocalId(9),
                    op: gobln_ir::IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: LocalId(3),
                    rhs: LocalId(4),
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return {
                value: Some(LocalId(9)),
            },
        }],
        LocalId(9),
    );
    optimize_vec_set_fields_and_bounds(&mut m_reidx);
    let gets2: Vec<_> = m_reidx.functions[0].blocks[0]
        .insts
        .iter()
        .filter_map(|i| match *i {
            IrInst::VecFieldGet {
                dst, check_bounds, ..
            } => Some((dst, check_bounds)),
            _ => None,
        })
        .collect();
    assert_eq!(gets2, vec![(LocalId(3), true), (LocalId(4), true)]);

    // Case 3: Cross-block use of duplicate dst emits `Copy` instead of deleting `dst`.
    let mut m_xblk = mk_mod(
        vec![
            BasicBlock {
                id: BlockId(0),
                insts: vec![
                    IrInst::VecFieldGet {
                        dst: LocalId(3),
                        vec: LocalId(0),
                        index: LocalId(1),
                        index_ty: IrType::Usize,
                        struct_id: sid,
                        field_idx: 0,
                        check_bounds: true,
                    },
                    IrInst::VecFieldGet {
                        dst: LocalId(4),
                        vec: LocalId(0),
                        index: LocalId(1),
                        index_ty: IrType::Usize,
                        struct_id: sid,
                        field_idx: 0,
                        check_bounds: false,
                    },
                ],
                inst_locs: Vec::new(),
                term: Terminator::Jump { target: BlockId(1) },
            },
            BasicBlock {
                id: BlockId(1),
                insts: vec![IrInst::BinOp {
                    dst: LocalId(9),
                    op: gobln_ir::IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: LocalId(3),
                    rhs: LocalId(4),
                }],
                inst_locs: Vec::new(),
                term: Terminator::Return {
                    value: Some(LocalId(9)),
                },
            },
        ],
        LocalId(9),
    );
    optimize_vec_set_fields_and_bounds(&mut m_xblk);
    assert!(
        matches!(
            m_xblk.functions[0].blocks[0].insts[1],
            IrInst::Copy {
                dst: LocalId(4),
                src: LocalId(3)
            }
        ),
        "cross-block duplicate must fall back to Copy, got {:?}",
        m_xblk.functions[0].blocks[0].insts
    );
    // Case 4: `prev_dst` redefined before last use of `dst` falls back to `Copy`.
    let mut m_clob = mk_mod(
        vec![BasicBlock {
            id: BlockId(0),
            insts: vec![
                IrInst::VecFieldGet {
                    dst: LocalId(3),
                    vec: LocalId(0),
                    index: LocalId(1),
                    index_ty: IrType::Usize,
                    struct_id: sid,
                    field_idx: 0,
                    check_bounds: true,
                },
                IrInst::VecFieldGet {
                    dst: LocalId(4),
                    vec: LocalId(0),
                    index: LocalId(1),
                    index_ty: IrType::Usize,
                    struct_id: sid,
                    field_idx: 0,
                    check_bounds: false,
                },
                IrInst::ConstI64 {
                    dst: LocalId(3),
                    val: 99,
                },
                IrInst::BinOp {
                    dst: LocalId(9),
                    op: gobln_ir::IrBinOp::Add,
                    operand_ty: IrType::I64,
                    lhs: LocalId(3),
                    rhs: LocalId(4),
                },
            ],
            inst_locs: Vec::new(),
            term: Terminator::Return {
                value: Some(LocalId(9)),
            },
        }],
        LocalId(9),
    );
    optimize_vec_set_fields_and_bounds(&mut m_clob);
    assert!(
        matches!(
            m_clob.functions[0].blocks[0].insts[1],
            IrInst::Copy {
                dst: LocalId(4),
                src: LocalId(3)
            }
        ),
        "redefined prev_dst must fall back to Copy, got {:?}",
        m_clob.functions[0].blocks[0].insts
    );
    // Case 5: VecSwap / VecReverse / VecPush invalidate cached_get.
    for mut_inst in [
        IrInst::VecSwap {
            dst: LocalId(6),
            vec: LocalId(0),
            i: LocalId(1),
            j: LocalId(2),
            elem_ty: IrType::StructPtr(sid),
        },
        IrInst::VecReverse {
            dst: LocalId(6),
            vec: LocalId(0),
            elem_ty: IrType::StructPtr(sid),
        },
        IrInst::VecPush {
            dst: LocalId(6),
            vec: LocalId(0),
            val: LocalId(3),
            elem_ty: IrType::StructPtr(sid),
        },
    ] {
        let mut m_inv = mk_mod(
            vec![BasicBlock {
                id: BlockId(0),
                insts: vec![
                    IrInst::VecFieldGet {
                        dst: LocalId(3),
                        vec: LocalId(0),
                        index: LocalId(1),
                        index_ty: IrType::Usize,
                        struct_id: sid,
                        field_idx: 0,
                        check_bounds: true,
                    },
                    mut_inst,
                    IrInst::VecFieldGet {
                        dst: LocalId(4),
                        vec: LocalId(6),
                        index: LocalId(1),
                        index_ty: IrType::Usize,
                        struct_id: sid,
                        field_idx: 0,
                        check_bounds: false,
                    },
                    IrInst::BinOp {
                        dst: LocalId(9),
                        op: gobln_ir::IrBinOp::Add,
                        operand_ty: IrType::I64,
                        lhs: LocalId(3),
                        rhs: LocalId(4),
                    },
                ],
                inst_locs: Vec::new(),
                term: Terminator::Return {
                    value: Some(LocalId(9)),
                },
            }],
            LocalId(9),
        );
        optimize_vec_set_fields_and_bounds(&mut m_inv);
        let cnt = m_inv.functions[0].blocks[0]
            .insts
            .iter()
            .filter(|i| matches!(i, IrInst::VecFieldGet { .. }))
            .count();
        assert_eq!(cnt, 2, "mutation must invalidate cached VecFieldGet");
    }
}

#[test]
fn vec_field_get_cse_runtime_dual_backend() {
    let uses = "use std::testing::assert;";
    let src = r#"
type Pair = (x: i64, y: i64);

fn read_twice_and_mutate(xs: Vec[Pair], i: usize, j: usize) -> i64 {
  let a0 = xs[j].x;
  let a1 = xs[j].y;
  let xs1 = vec::set(xs, i, Pair(x: 99i64, y: a1));
  let b0 = xs1[j].x;
  let b1 = xs1[j].y;
  a0 * 1000i64 + b0 * 10i64 + b1
}

fn run_all() with(Console) {
  let xs: Vec[Pair] = [Pair(x: 1i64, y: 2i64), Pair(x: 3i64, y: 4i64)];
  // i == j: a0=1, b0=99, b1=2 -> 1992
  assert(read_twice_and_mutate(xs, 0usize, 0usize) == 1992i64);
  // i != j: a0=3, b0=3, b1=4 -> 3034
  assert(read_twice_and_mutate(xs, 0usize, 1usize) == 3034i64);
  Console::println("ok_cse_rt");
}
"#;
    verify_dual_backend("cse_rt", uses, src, "ok_cse_rt\n");
}

#[test]
fn wasm_nbody_caches_data_ptr_and_row_ptr_with_zero_br_table() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = manifest_dir.join("bench/gob/nbody.gob");
    let src = fs::read_to_string(&path).expect("read nbody.gob");
    let ast = parse_source("nbody.gob", &src).expect("parse nbody");
    let typed = check_program("nbody.gob", &src, &ast).expect("typeck nbody");
    let ir = lower_program(&typed);

    let wasm_bytes = emit_wasm(&ir);
    wasmparser::Validator::new()
        .validate_all(&wasm_bytes)
        .expect("nbody.wasm must validate");

    // Find `func $main` (the function body containing `f64.sqrt` and `br_table == 0`).
    let mut br_tables = 0usize;
    let mut main_ops: Option<Vec<wasmparser::Operator<'_>>> = None;
    for payload in wasmparser::Parser::new(0).parse_all(&wasm_bytes) {
        if let Ok(wasmparser::Payload::CodeSectionEntry(body)) = payload {
            let mut reader = body.get_operators_reader().expect("ops");
            let mut ops = Vec::new();
            let mut has_sqrt = false;
            let mut has_const_50m = false;
            while !reader.eof() {
                let op = reader.read().expect("op");
                if matches!(op, wasmparser::Operator::BrTable { .. }) {
                    br_tables += 1;
                }
                if matches!(op, wasmparser::Operator::F64Sqrt) {
                    has_sqrt = true;
                }
                if matches!(op, wasmparser::Operator::I64Const { value: 50_000_000 }) {
                    has_const_50m = true;
                }
                ops.push(op);
            }
            if has_sqrt && has_const_50m {
                main_ops = Some(ops);
            }
        }
    }
    assert_eq!(br_tables, 0, "nbody.wasm must keep 0 br_table instructions");
    let ops = main_ops.expect("found main func body in nbody.wasm");

    // Locate bb14 (innermost loop containing F64Sqrt) and bb20 (subsequent loop containing F64Store).
    let sq = ops
        .iter()
        .position(|o| matches!(o, wasmparser::Operator::F64Sqrt))
        .expect("F64Sqrt");
    let b14_s = ops[..sq]
        .iter()
        .rposition(|o| matches!(o, wasmparser::Operator::Loop { .. }))
        .expect("bb14 loop");
    let b14_e = sq
        + ops[sq..]
            .iter()
            .position(|o| matches!(o, wasmparser::Operator::Br { relative_depth: 0 }))
            .expect("bb14 end");
    let b20_s = b14_e
        + ops[b14_e..]
            .iter()
            .position(|o| matches!(o, wasmparser::Operator::Loop { .. }))
            .expect("bb20 loop");
    let b20_e = b20_s
        + ops[b20_s..]
            .iter()
            .position(|o| matches!(o, wasmparser::Operator::Br { relative_depth: 0 }))
            .expect("bb20 end");

    let stats = |slice: &[wasmparser::Operator<'_>]| {
        let mut u16_loads = 0usize;
        let mut wraps = 0usize;
        let mut muls = 0usize;
        let mut adds = 0usize;
        let mut f64_loads = 0usize;
        let mut f64_stores = 0usize;
        let mut ge_us = 0usize;
        let mut eqs = 0usize;
        for op in slice {
            match op {
                wasmparser::Operator::I32Load { memarg } if memarg.offset == 16 => u16_loads += 1,
                wasmparser::Operator::I32WrapI64 => wraps += 1,
                wasmparser::Operator::I32Mul => muls += 1,
                wasmparser::Operator::I32Add => adds += 1,
                wasmparser::Operator::F64Load { .. } => f64_loads += 1,
                wasmparser::Operator::F64Store { .. } => f64_stores += 1,
                wasmparser::Operator::I32GeU => ge_us += 1,
                wasmparser::Operator::I32Eq => eqs += 1,
                _ => {}
            }
        }
        (
            u16_loads, wraps, muls, adds, f64_loads, f64_stores, ge_us, eqs,
        )
    };
    let s14 = stats(&ops[b14_s..=b14_e]);
    let s20 = stats(&ops[b20_s..=b20_e]);
    assert_eq!(
        s14,
        (1, 2, 2, 2, 14, 6, 2, 0),
        "bb14 Wasm ops mismatch (u16,wrap,mul,add,f64l,f64s,ge_u,eq)"
    );
    assert_eq!(
        s20,
        (1, 1, 1, 1, 6, 3, 1, 0),
        "bb20 Wasm ops mismatch (u16,wrap,mul,add,f64l,f64s,ge_u,eq)"
    );
}

#[test]
fn wasm_cache_invalidation_cow_push_call_swap_and_mixed_pod() {
    let uses = "use std::testing::assert;";
    let src = r#"
type Mixed = (a: u8, b: u16, c: usize, d: i32, e: f64);

fn check_mixed_and_cow() {
  let xs: Vec[Mixed] = [
    Mixed(a: 7u8, b: 300u16, c: 11usize, d: -5i32, e: 1.5),
    Mixed(a: 9u8, b: 400u16, c: 22usize, d: 13i32, e: 2.5),
  ];
  let m0 = xs[0usize];
  let sum0 = (m0.a as i64) + (m0.b as i64) + (m0.c as i64) + (m0.d as i64);
  assert(sum0 == 313i64 && m0.e == 1.5);

  // CoW (`rc == 2`) partial VecSetFields (`assume_unique: false`): alias stays intact.
  let ys = vec::set(xs, 0usize, Mixed(a: m0.a, b: m0.b, c: m0.c, d: 99i32, e: 9.5));
  assert(xs[0usize].d == -5i32 && xs[0usize].e == 1.5);
  assert(ys[0usize].a == 7u8 && ys[0usize].b == 300u16 && ys[0usize].c == 11usize);
  assert(ys[0usize].d == 99i32 && ys[0usize].e == 9.5);

  // Swap invalidates cached row_ptr / data_ptr.
  let zs = vec::swap(ys, 0usize, 1usize);
  assert(zs[0usize].d == 13i32 && zs[1usize].d == 99i32 && zs[1usize].e == 9.5);

  // Push growth reallocates backing buffer; reads before and after growth must match new buffer.
  let g0 = zs[0usize].d;
  let grown = (0i32..40i32).fold(zs, |acc, k| {
    vec::push(acc, Mixed(a: 1u8, b: 2u16, c: 3usize, d: k, e: 0.25))
  });
  assert(g0 == 13i32 && grown[0usize].d == 13i32 && grown[1usize].d == 99i32);
  assert(grown[41usize].d == 39i32 && grown[41usize].e == 0.25);
}

fn observe_d(v: Vec[Mixed]) -> i32 {
  v[0usize].d
}

fn check_call_and_branch_invalidation(flag: bool) {
  let xs: Vec[Mixed] = [Mixed(a: 1u8, b: 2u16, c: 3usize, d: 42i32, e: 3.0)];
  let d0 = xs[0usize].d;
  let _o = observe_d(xs);
  let xs2 = if flag {
    vec::set(xs, 0usize, Mixed(a: 1u8, b: 2u16, c: 3usize, d: 77i32, e: 3.0))
  } else {
    xs
  };
  assert(d0 == 42i32);
  if flag {
    assert(xs2[0usize].d == 77i32 && xs[0usize].d == 42i32);
  } else {
    assert(xs2[0usize].d == 42i32);
  }
}

fn run_all() with(Console) {
  check_mixed_and_cow();
  check_call_and_branch_invalidation(true);
  check_call_and_branch_invalidation(false);
  Console::println("ok_wasm_rowptr");
}
"#;
    verify_dual_backend("wasm_rowptr", uses, src, "ok_wasm_rowptr\n");
}

#[test]
fn llvm_emits_target_header_tbaa_and_inlines_vec_len_zero_warnings() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = manifest_dir.join("bench/gob/nbody.gob");
    let src = fs::read_to_string(&path).expect("read nbody.gob");
    let ast = parse_source("nbody.gob", &src).expect("parse nbody");
    let typed = check_program("nbody.gob", &src, &ast).expect("typeck nbody");
    let ir = lower_program(&typed);

    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    if gobln_llvm::host_target_header().is_some() {
        assert!(
            raw_ll.contains("target datalayout = \""),
            "missing target datalayout"
        );
        assert!(
            raw_ll.contains("target triple = \""),
            "missing target triple"
        );
    }
    assert!(
        raw_ll.contains("\"gob_vec_hdr\""),
        "missing gob_vec_hdr TBAA node"
    );
    assert!(
        raw_ll.contains("\"gob_vec_pod_payload\""),
        "missing gob_vec_pod_payload TBAA node"
    );
    assert!(
        !raw_ll.contains("@gob_vec_len"),
        "gob_vec_len should be fully inlined and undeclared"
    );

    let dir = fresh_temp_dir("llvm_tbaa");
    let raw_path = dir.join("nbody.raw.ll");
    let opt_path = dir.join("nbody.opt.ll");
    let obj_path = dir.join("nbody.o");
    fs::write(&raw_path, &raw_ll).expect("write raw ll");

    let opt_out = Command::new("opt")
        .args(["-S", "-passes=default<O2>"])
        .arg(&raw_path)
        .args(["-o"])
        .arg(&opt_path)
        .output()
        .expect("run opt");
    assert!(
        opt_out.status.success(),
        "opt failed:\n{}",
        String::from_utf8_lossy(&opt_out.stderr)
    );
    assert!(
        opt_out.stderr.is_empty(),
        "opt emitted warnings:\n{}",
        String::from_utf8_lossy(&opt_out.stderr)
    );

    let llc_out = Command::new("llc")
        .args(["-filetype=obj", "-relocation-model=pic", "-O2"])
        .arg(&opt_path)
        .args(["-o"])
        .arg(&obj_path)
        .output()
        .expect("run llc");
    assert!(
        llc_out.status.success(),
        "llc failed:\n{}",
        String::from_utf8_lossy(&llc_out.stderr)
    );
    assert!(
        llc_out.stderr.is_empty(),
        "llc emitted warnings:\n{}",
        String::from_utf8_lossy(&llc_out.stderr)
    );

    // Confirm zero `u.data` `load ptr` reloads remain inside nbody's bb14..bb20 loops.
    let opt_ll = fs::read_to_string(&opt_path).expect("read opt ll");
    let mut in_hot = false;
    let mut hot_load_ptrs = Vec::new();
    for line in opt_ll.lines() {
        if line.starts_with("bb14:") {
            in_hot = true;
        } else if in_hot && line.starts_with("bb21:") {
            break;
        }
        if in_hot && line.contains("load ptr, ptr") {
            hot_load_ptrs.push(line.to_string());
        }
    }
    assert!(
        hot_load_ptrs.is_empty(),
        "expected zero u.data load ptr reloads inside bb14..bb20, found: {hot_load_ptrs:?}"
    );

    // Verify untagged loads/stores still conservatively MayAlias both TBAA subtrees.
    let probe_path = dir.join("tbaa_probe.ll");
    let hdr = gobln_llvm::host_target_header().unwrap_or("");
    let probe = format!(
        r#"{hdr}
define void @probe(ptr %p, ptr %q) {{
  %a = load i64, ptr %p, align 8, !tbaa !13
  %b = load double, ptr %q, align 8, !tbaa !18
  %c = load i64, ptr %p, align 8
  store i64 %a, ptr %p, align 8
  store double %b, ptr %q, align 8, !tbaa !18
  ret void
}}
!0 = !{{!"gob_tbaa_root"}}
!1 = !{{!"gob_vec_hdr", !0, i64 0}}
!3 = !{{!"gob_vec_len", !1, i64 0}}
!8 = !{{!"gob_vec_pod_payload", !0, i64 0}}
!13 = !{{!3, !3, i64 0}}
!18 = !{{!8, !8, i64 0}}
"#
    );
    fs::write(&probe_path, probe).expect("write probe");
    let aa_out = Command::new("opt")
        .args([
            "-passes=print<alias-sets>",
            "-aa-pipeline=basic-aa,tbaa",
            "-disable-output",
        ])
        .arg(&probe_path)
        .output()
        .expect("run opt alias-sets");
    assert!(aa_out.status.success());
    let aa_txt = String::from_utf8_lossy(&aa_out.stderr);
    assert!(
        aa_txt.contains("1 alias sets") && aa_txt.contains("may alias"),
        "expected untagged load/store to merge TBAA subtrees into 1 may-alias set, got:\n{aa_txt}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn llvm_inline_vec_len_and_containers_safety_dual_backend() {
    let uses = r#"
use std::testing::assert;
use std::collections::deque;
use std::collections::grid;
use std::collections::slice;
use std::collections::heap;
"#;
    let src = r#"
type Pair = (x: i64, y: i64);

fn run_all() with(Console) {
  let empty: Vec[Pair] = [];
  assert(len(empty) == 0usize);
  assert(match vec::get(empty, 0usize) { Some(_) -> false, None -> true });

  let xs: Vec[Pair] = [Pair(x: 1i64, y: 2i64), Pair(x: 3i64, y: 4i64)];
  assert(len(xs) == 2usize);
  let ys = vec::set(xs, 0usize, Pair(x: 10i64, y: xs[0usize].y));
  assert(xs[0usize].x == 1i64 && ys[0usize].x == 10i64 && ys[0usize].y == 2i64);

  let grown = (0i64..20i64).fold(ys, |acc, k| vec::push(acc, Pair(x: k, y: k * 2i64)));
  assert(len(grown) == 22usize && grown[21usize].y == 38i64);

  // Verify Slice, Grid, Deque, and Heap (which uses inline len without Vec TBAA) stay unaffected.
  let sl = vec::slice(grown, 0usize, 2usize);
  assert(len(sl) == 2usize && sl[0usize].x == 10i64);

  let g = grid::new(2usize, 3usize, 5i64);
  let g2 = grid::set(g, 1usize, 2usize, 42i64);
  assert(grid::get(g, 1usize, 2usize) == 5i64 && grid::get(g2, 1usize, 2usize) == 42i64);

  let d = deque::push_back(deque::new[i64](), 7i64);
  assert(deque::len(d) == 1usize);

  let h = heap::push(heap::new[i64](), 11i64);
  assert(heap::len(h) == 1usize && match heap::peek(h) { Some(v) -> v == 11i64, None -> false });

  Console::println("ok_llvm_tbaa_containers");
}
"#;
    verify_dual_backend(
        "llvm_tbaa_containers",
        uses,
        src,
        "ok_llvm_tbaa_containers\n",
    );
}
