//! Focused Core Wasm tests for structured CFG lowering (natural loops,
//! `if`/`else` diamonds, short-circuit `&&`/`||`, `Switch`, early `return`,
//! Perceus RC cleanup across loop exits, and irreducible flat fallback).

use gobln::{check_program, parse_source};
use gobln_ir::{
    BasicBlock, BlockId, FnEffectFlags, FuncId, IrBinOp, IrFunction, IrInst, IrModule, IrType,
    LocalId, Terminator, lower_program,
};
use gobln_wasm::emit_wasm;
use wasmtime::{Caller, Engine, Linker, Module, Store};

fn run_wasm_with_live(wasm_bytes: &[u8]) -> (String, i32) {
    wasmparser::Validator::new()
        .validate_all(wasm_bytes)
        .expect("emitted .wasm must pass wasmparser validation");

    let engine = Engine::default();
    let module = Module::new(&engine, wasm_bytes).expect("wasmtime compile");
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "gobln_host",
            "console_println",
            |mut caller: Caller<'_, String>, ptr: i32, len: i32| {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .expect("memory export");
                let bytes = mem
                    .data(&caller)
                    .get(ptr as usize..(ptr as usize) + (len as usize))
                    .expect("string bounds");
                let s = std::str::from_utf8(bytes).expect("utf8").to_string();
                let out = caller.data_mut();
                out.push_str(&s);
                out.push('\n');
            },
        )
        .expect("link console_println");

    let mut store = Store::new(&engine, String::new());
    linker
        .func_wrap("wasi_snapshot_preview1", "proc_exit", |_: i32| {})
        .expect("link proc_exit");
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |mut caller: Caller<'_, String>,
             _fd: i32,
             iovs: i32,
             iovs_len: i32,
             nwritten: i32|
             -> i32 {
                let mem = caller
                    .get_export("memory")
                    .and_then(|e| e.into_memory())
                    .expect("memory export");
                let mut total = 0u32;
                for idx in 0..iovs_len as usize {
                    let base = iovs as usize + idx * 8;
                    let buf =
                        u32::from_le_bytes(mem.data(&caller)[base..base + 4].try_into().unwrap());
                    let len = u32::from_le_bytes(
                        mem.data(&caller)[base + 4..base + 8].try_into().unwrap(),
                    );
                    let s =
                        std::str::from_utf8(&mem.data(&caller)[buf as usize..(buf + len) as usize])
                            .expect("utf8")
                            .to_string();
                    caller.data_mut().push_str(&s);
                    total += len;
                }
                mem.data_mut(&mut caller)[nwritten as usize..nwritten as usize + 4]
                    .copy_from_slice(&total.to_le_bytes());
                0
            },
        )
        .expect("link fd_write");
    let inst = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let main_fn = inst
        .get_typed_func::<(), ()>(&mut store, "main")
        .expect("main");
    main_fn.call(&mut store, ()).expect("call main");
    let live = inst
        .get_typed_func::<(), i32>(&mut store, "__gob_live_allocs")
        .expect("__gob_live_allocs")
        .call(&mut store, ())
        .expect("call __gob_live_allocs");
    (store.into_data(), live)
}

fn compile_wasm(src: &str) -> Vec<u8> {
    let ast = parse_source("cfg_test.gob", src).expect("parse ok");
    let typed =
        check_program("cfg_test.gob", src, &ast).unwrap_or_else(|e| panic!("typeck failed: {e:?}"));
    let ir = lower_program(&typed);
    emit_wasm(&ir)
}

fn count_br_tables(wasm_bytes: &[u8]) -> usize {
    let mut count = 0usize;
    for payload in wasmparser::Parser::new(0).parse_all(wasm_bytes) {
        if let Ok(wasmparser::Payload::CodeSectionEntry(body)) = payload {
            let mut reader = body.get_operators_reader().expect("ops reader");
            while !reader.eof() {
                if let Ok(wasmparser::Operator::BrTable { .. }) = reader.read() {
                    count += 1;
                }
            }
        }
    }
    count
}

#[test]
fn structured_cfg_nested_loops_early_return_and_rc_cleanup() {
    let src = r#"
fn search(limit: i64) -> String {
  let hit = (1i64..20i64).foldb(0i64, |acc, i| {
    let tag = "row-{i}";
    let inner = (1i64..20i64).foldb(0i64, |s, j| {
      let val = i * 10i64 + j;
      if i > 2i64 && j > 3i64 && val > limit {
        Stop(val)
      } else if (i + j) % 2i64 == 0i64 || j == 1i64 {
        Continue(s + (if tag == "row-3" { 5i64 } else { 1i64 }))
      } else {
        Continue(s)
      }
    });
    if inner > limit {
      Stop(inner)
    } else if i == 10i64 {
      Stop(acc + inner)
    } else {
      Continue(acc + inner)
    }
  });
  if hit > limit && limit < 100i64 {
    return "early:{hit}";
  }
  "miss:{hit}"
}

fn classify(x: i64) -> i64 {
  match x {
    0i64 -> 10i64,
    1i64 -> 20i64,
    2i64 -> 30i64,
    3i64 -> 40i64,
    4i64 -> 50i64,
    _ -> 99i64,
  }
}

fn main() with(Console) {
  let a = search(35i64);
  let b = search(9999i64);
  let c = classify(0i64) + classify(2i64) + classify(4i64) + classify(7i64);
  Console::println("{a}|{b}|{c}");
}
"#;
    let wasm = compile_wasm(src);
    assert_eq!(
        count_br_tables(&wasm),
        0,
        "reducible CFG must emit zero br_table dispatchers"
    );
    let (out, live) = run_wasm_with_live(&wasm);
    assert_eq!(out.trim(), "early:36|miss:140|189");
    assert_eq!(live, 0, "must leave zero live allocations");
}

#[test]
fn irreducible_cfg_falls_back_to_flat_dispatcher_and_executes_correctly() {
    // Hand-built irreducible 2-entry cycle:
    //   bb0: if flag -> bb1 else -> bb2
    //   bb1: acc += 1; if acc < 5 -> bb2 else -> bb3
    //   bb2: acc += 2; if acc < 5 -> bb1 else -> bb3
    //   bb3: return acc
    // With flag = true: 0 -> bb1 (1) -> bb2 (3) -> bb1 (4) -> bb2 (6) -> bb3 (6).
    let ir = IrModule {
        module_name: Some("irred.gob".to_string()),
        source_locs: vec![],
        structs: vec![],
        enums: vec![],
        inline_arrays: vec![],
        dicts: vec![],
        extern_fns: vec![],
        strings: vec![],
        functions: vec![IrFunction {
            id: FuncId(0),
            name: "main".to_string(),
            params: vec![],
            ret_type: IrType::I64,
            locals: vec![
                IrType::Bool,
                IrType::I64,
                IrType::I64,
                IrType::I64,
                IrType::Bool,
            ],
            blocks: vec![
                BasicBlock {
                    id: BlockId(0),
                    insts: vec![
                        IrInst::ConstBool {
                            dst: LocalId(0),
                            val: true,
                        },
                        IrInst::ConstI64 {
                            dst: LocalId(1),
                            val: 0,
                        },
                        IrInst::ConstI64 {
                            dst: LocalId(2),
                            val: 1,
                        },
                        IrInst::ConstI64 {
                            dst: LocalId(3),
                            val: 5,
                        },
                    ],
                    inst_locs: vec![],
                    term: Terminator::Branch {
                        cond: LocalId(0),
                        then_bb: BlockId(1),
                        else_bb: BlockId(2),
                    },
                },
                BasicBlock {
                    id: BlockId(1),
                    insts: vec![
                        IrInst::BinOp {
                            dst: LocalId(1),
                            op: IrBinOp::Add,
                            operand_ty: IrType::I64,
                            lhs: LocalId(1),
                            rhs: LocalId(2),
                        },
                        IrInst::BinOp {
                            dst: LocalId(4),
                            op: IrBinOp::Lt,
                            operand_ty: IrType::I64,
                            lhs: LocalId(1),
                            rhs: LocalId(3),
                        },
                    ],
                    inst_locs: vec![],
                    term: Terminator::Branch {
                        cond: LocalId(4),
                        then_bb: BlockId(2),
                        else_bb: BlockId(3),
                    },
                },
                BasicBlock {
                    id: BlockId(2),
                    insts: vec![
                        IrInst::ConstI64 {
                            dst: LocalId(2),
                            val: 2,
                        },
                        IrInst::BinOp {
                            dst: LocalId(1),
                            op: IrBinOp::Add,
                            operand_ty: IrType::I64,
                            lhs: LocalId(1),
                            rhs: LocalId(2),
                        },
                        IrInst::ConstI64 {
                            dst: LocalId(2),
                            val: 1,
                        },
                        IrInst::BinOp {
                            dst: LocalId(4),
                            op: IrBinOp::Lt,
                            operand_ty: IrType::I64,
                            lhs: LocalId(1),
                            rhs: LocalId(3),
                        },
                    ],
                    inst_locs: vec![],
                    term: Terminator::Branch {
                        cond: LocalId(4),
                        then_bb: BlockId(1),
                        else_bb: BlockId(3),
                    },
                },
                BasicBlock {
                    id: BlockId(3),
                    insts: vec![],
                    inst_locs: vec![],
                    term: Terminator::Return {
                        value: Some(LocalId(1)),
                    },
                },
            ],
            effects: FnEffectFlags::empty(),
        }],
        entry_func: Some(FuncId(0)),
        exports: vec![],
        tests: vec![],
        required_runtime_features: Default::default(),
    };

    let wasm = emit_wasm(&ir);
    wasmparser::Validator::new()
        .validate_all(&wasm)
        .expect("fallback .wasm must pass wasmparser validation");
    assert!(
        count_br_tables(&wasm) >= 1,
        "irreducible CFG must fall back to flat br_table dispatcher"
    );

    let engine = Engine::default();
    let module = Module::new(&engine, &wasm).expect("wasmtime load");
    let mut store = Store::new(&engine, ());
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap("wasi_snapshot_preview1", "proc_exit", |_: i32| {})
        .expect("link proc_exit");
    let inst = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");
    let res = inst
        .get_typed_func::<(), i64>(&mut store, "main")
        .expect("main")
        .call(&mut store, ())
        .expect("call main");
    assert_eq!(res, 6);
}
