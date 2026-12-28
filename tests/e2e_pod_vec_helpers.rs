//! Wasmtime execution tests for Stage 1 byte-stride `Vec[POD]` runtime helpers
//! (`__rt_vec_push_bytes`, `__rt_vec_set_bytes`, `__rt_vec_pop_bytes`,
//! `__rt_vec_get_bytes`, and `es`-generalized `__rt_vec_swap` / `__rt_vec_reverse`).

use gobln_wasm::runtime::{
    FUNC_IDX_PROC_EXIT, GLOBAL_ALLOC_COUNT, GLOBAL_FREE_LIST, GLOBAL_HEAP_PTR, GLOBAL_LIVE_ALLOCS,
    GLOBAL_STACK_PTR, RT_ALLOC, RT_FREE, RT_GET_LIVE_ALLOCS, RT_RC_DEC, RT_VEC_GET_BYTES,
    RT_VEC_NEW, RT_VEC_POP_BYTES, RT_VEC_PUSH_BYTES, RT_VEC_REVERSE, RT_VEC_SET_BYTES, RT_VEC_SWAP,
    emit_runtime_bodies, emit_runtime_func_decls, emit_runtime_types,
};
use wasm_encoder::{
    CodeSection, ConstExpr, EntityType, ExportKind, ExportSection, FunctionSection, GlobalSection,
    GlobalType, ImportSection, MemorySection, MemoryType, Module, TableSection, TableType,
    TypeSection, ValType,
};
use wasmtime::{Engine, Linker, Store};

fn build_runtime_only_wasm() -> Vec<u8> {
    let mut m = Module::new();

    let mut types = TypeSection::new();
    emit_runtime_types(&mut types);
    m.section(&types);

    let mut imports = ImportSection::new();
    imports.import(
        "wasi_snapshot_preview1",
        "proc_exit",
        EntityType::Function(FUNC_IDX_PROC_EXIT),
    );
    m.section(&imports);

    let mut funcs = FunctionSection::new();
    emit_runtime_func_decls(&mut funcs);
    m.section(&funcs);

    let mut tables = TableSection::new();
    tables.table(TableType {
        element_type: wasm_encoder::RefType::FUNCREF,
        minimum: 1,
        maximum: None,
        table64: false,
        shared: false,
    });
    m.section(&tables);

    let mut mem = MemorySection::new();
    mem.memory(MemoryType {
        minimum: 16,
        maximum: None,
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    m.section(&mem);

    let mut globals = GlobalSection::new();
    // Match runtime.rs globals: 0=HEAP_TOP, 1=FREE_LIST, 2=STACK_PTR, 3=ALLOC_COUNT, 4=LIVE_ALLOCS
    let mut add_g = |idx: u32, init: i32| {
        let _ = idx;
        globals.global(
            GlobalType {
                val_type: ValType::I32,
                mutable: true,
                shared: false,
            },
            &ConstExpr::i32_const(init),
        );
    };
    add_g(GLOBAL_HEAP_PTR, 65536);
    add_g(GLOBAL_FREE_LIST, 0);
    add_g(GLOBAL_STACK_PTR, 4096);
    add_g(GLOBAL_ALLOC_COUNT, 0);
    add_g(GLOBAL_LIVE_ALLOCS, 0);
    m.section(&globals);

    let mut exports = ExportSection::new();
    exports.export("memory", ExportKind::Memory, 0);
    exports.export("alloc", ExportKind::Func, RT_ALLOC);
    exports.export("free", ExportKind::Func, RT_FREE);
    exports.export("rc_dec", ExportKind::Func, RT_RC_DEC);
    exports.export("live_allocs", ExportKind::Func, RT_GET_LIVE_ALLOCS);
    exports.export("vec_new", ExportKind::Func, RT_VEC_NEW);
    exports.export("vec_push_bytes", ExportKind::Func, RT_VEC_PUSH_BYTES);
    exports.export("vec_set_bytes", ExportKind::Func, RT_VEC_SET_BYTES);
    exports.export("vec_pop_bytes", ExportKind::Func, RT_VEC_POP_BYTES);
    exports.export("vec_get_bytes", ExportKind::Func, RT_VEC_GET_BYTES);
    exports.export("vec_swap", ExportKind::Func, RT_VEC_SWAP);
    exports.export("vec_reverse", ExportKind::Func, RT_VEC_REVERSE);
    m.section(&exports);

    let mut codes = CodeSection::new();
    emit_runtime_bodies(&mut codes, 0);
    m.section(&codes);

    let bytes = m.finish();
    wasmparser::Validator::new()
        .validate_all(&bytes)
        .expect("runtime module must validate");
    bytes
}

fn pattern(es: usize, seed: u8) -> Vec<u8> {
    (0..es)
        .map(|i| seed.wrapping_mul(31).wrapping_add(i as u8))
        .collect()
}

#[test]
fn wasm_pod_vec_byte_stride_helpers_and_cow_zero_leak() {
    let wasm = build_runtime_only_wasm();
    let engine = Engine::default();
    let module = wasmtime::Module::new(&engine, &wasm).expect("compile");
    let mut store = Store::new(&engine, ());
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap("wasi_snapshot_preview1", "proc_exit", |code: i32| -> () {
            panic!("unexpected proc_exit({code})");
        })
        .unwrap();
    let inst = linker
        .instantiate(&mut store, &module)
        .expect("instantiate");

    let mem = inst.get_memory(&mut store, "memory").unwrap();
    let alloc = inst
        .get_typed_func::<i32, i32>(&mut store, "alloc")
        .unwrap();
    let free = inst.get_typed_func::<i32, ()>(&mut store, "free").unwrap();
    let rc_dec = inst
        .get_typed_func::<(i32, i32), ()>(&mut store, "rc_dec")
        .unwrap();
    let live = inst
        .get_typed_func::<(), i32>(&mut store, "live_allocs")
        .unwrap();
    let vec_new = inst
        .get_typed_func::<(i32, i32), i32>(&mut store, "vec_new")
        .unwrap();
    let push_b = inst
        .get_typed_func::<(i32, i32), i32>(&mut store, "vec_push_bytes")
        .unwrap();
    let set_b = inst
        .get_typed_func::<(i32, i32, i32), i32>(&mut store, "vec_set_bytes")
        .unwrap();
    let pop_b = inst
        .get_typed_func::<(i32, i32, i32), i32>(&mut store, "vec_pop_bytes")
        .unwrap();
    let get_b = inst
        .get_typed_func::<(i32, i32, i32), ()>(&mut store, "vec_get_bytes")
        .unwrap();
    let swap = inst
        .get_typed_func::<(i32, i32, i32), i32>(&mut store, "vec_swap")
        .unwrap();
    let rev = inst
        .get_typed_func::<i32, i32>(&mut store, "vec_reverse")
        .unwrap();

    let read_i32 = |s: &Store<()>, addr: i32| -> i32 {
        let b = &mem.data(s)[addr as usize..addr as usize + 4];
        i32::from_le_bytes(b.try_into().unwrap())
    };
    let read_bytes = |s: &Store<()>, addr: i32, len: usize| -> Vec<u8> {
        mem.data(s)[addr as usize..addr as usize + len].to_vec()
    };

    let scratch = alloc.call(&mut store, 256).unwrap();
    let out_ptr = alloc.call(&mut store, 256).unwrap();
    let has_ptr = alloc.call(&mut store, 8).unwrap();

    for es in [4usize, 8, 12, 24, 56, 128] {
        let mut v = vec_new.call(&mut store, (es as i32, 1)).unwrap();
        assert_eq!(read_i32(&store, v + 12), es as i32);
        assert_eq!(read_i32(&store, v + 20), 0, "tag must stay 0");

        // Push 10 elements across multiple grows.
        for k in 0..10u8 {
            let pat = pattern(es, k + 1);
            mem.data_mut(&mut store)[scratch as usize..scratch as usize + es].copy_from_slice(&pat);
            v = push_b.call(&mut store, (v, scratch)).unwrap();
        }
        assert_eq!(read_i32(&store, v + 4), 10);

        // Alias push across grow (`src` inside old `v.data`).
        let mut av = vec_new.call(&mut store, (es as i32, 2)).unwrap();
        let p7 = pattern(es, 7);
        mem.data_mut(&mut store)[scratch as usize..scratch as usize + es].copy_from_slice(&p7);
        av = push_b.call(&mut store, (av, scratch)).unwrap();
        let p9 = pattern(es, 9);
        mem.data_mut(&mut store)[scratch as usize..scratch as usize + es].copy_from_slice(&p9);
        av = push_b.call(&mut store, (av, scratch)).unwrap();
        let old_data = read_i32(&store, av + 16);
        av = push_b.call(&mut store, (av, old_data)).unwrap();
        get_b.call(&mut store, (av, 2, out_ptr)).unwrap();
        assert_eq!(
            read_bytes(&store, out_ptr, es),
            p7,
            "alias push across grow es={es}"
        );
        rc_dec.call(&mut store, (av, 1)).unwrap();

        // Alias set + self-set.
        let vdata = read_i32(&store, v + 16);
        v = set_b.call(&mut store, (v, 3, vdata)).unwrap();
        get_b.call(&mut store, (v, 3, out_ptr)).unwrap();
        assert_eq!(
            read_bytes(&store, out_ptr, es),
            pattern(es, 1),
            "alias set es={es}"
        );
        let p2 = read_i32(&store, v + 16) + (2 * es) as i32;
        v = set_b.call(&mut store, (v, 2, p2)).unwrap();
        get_b.call(&mut store, (v, 2, out_ptr)).unwrap();
        assert_eq!(
            read_bytes(&store, out_ptr, es),
            pattern(es, 3),
            "self-set es={es}"
        );

        // Swap normal + self-swap.
        v = swap.call(&mut store, (v, 1, 8)).unwrap();
        get_b.call(&mut store, (v, 1, out_ptr)).unwrap();
        assert_eq!(
            read_bytes(&store, out_ptr, es),
            pattern(es, 9),
            "swap es={es}"
        );
        get_b.call(&mut store, (v, 8, out_ptr)).unwrap();
        assert_eq!(
            read_bytes(&store, out_ptr, es),
            pattern(es, 2),
            "swap es={es}"
        );
        assert_eq!(swap.call(&mut store, (v, 4, 4)).unwrap(), v);

        // CoW reverse (`rc == 2`).
        let cur_rc = read_i32(&store, v);
        mem.data_mut(&mut store)[v as usize..v as usize + 4]
            .copy_from_slice(&(cur_rc + 1).to_le_bytes());
        let vc = rev.call(&mut store, v).unwrap();
        assert_ne!(vc, v, "reverse must CoW when rc > 1");
        assert_eq!(read_i32(&store, vc + 20), 0);
        get_b.call(&mut store, (v, 0, out_ptr)).unwrap();
        assert_eq!(read_bytes(&store, out_ptr, es), pattern(es, 1));
        get_b.call(&mut store, (vc, 0, out_ptr)).unwrap();
        assert_eq!(read_bytes(&store, out_ptr, es), pattern(es, 10));

        // Pop on cloned vec.
        let vc2 = pop_b.call(&mut store, (vc, out_ptr, has_ptr)).unwrap();
        assert_eq!(read_i32(&store, has_ptr), 1);
        assert_eq!(read_bytes(&store, out_ptr, es), pattern(es, 1));
        assert_eq!(read_i32(&store, vc2 + 4), 9);

        // Empty pop + len 0/1 reverse.
        let mut e = vec_new.call(&mut store, (es as i32, 0)).unwrap();
        e = pop_b.call(&mut store, (e, out_ptr, has_ptr)).unwrap();
        assert_eq!(read_i32(&store, has_ptr), 0);
        e = rev.call(&mut store, e).unwrap();
        let p42 = pattern(es, 42);
        mem.data_mut(&mut store)[scratch as usize..scratch as usize + es].copy_from_slice(&p42);
        e = push_b.call(&mut store, (e, scratch)).unwrap();
        e = rev.call(&mut store, e).unwrap();
        get_b.call(&mut store, (e, 0, out_ptr)).unwrap();
        assert_eq!(read_bytes(&store, out_ptr, es), p42);

        rc_dec.call(&mut store, (e, 1)).unwrap();
        rc_dec.call(&mut store, (vc2, 1)).unwrap();
        rc_dec.call(&mut store, (v, 1)).unwrap();
    }

    free.call(&mut store, scratch).unwrap();
    free.call(&mut store, out_ptr).unwrap();
    free.call(&mut store, has_ptr).unwrap();
    assert_eq!(
        live.call(&mut store, ()).unwrap(),
        0,
        "must leave zero live allocations"
    );
}
