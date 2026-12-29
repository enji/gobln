mod bigint_rt;
mod cfg;
pub mod codegen;
mod math_rt;
pub mod runtime;

pub use codegen::{emit_wasm, emit_wasm_reactor};

#[cfg(test)]
mod tests {
    use gobln_ir::{
        BasicBlock, BlockId, FuncId, HostOp, IrBinOp, IrFunction, IrInst, IrModule, IrType,
        LocalId, Ownership, SourceLoc, SourceLocId, StringId, Terminator,
    };

    use super::*;

    #[test]
    fn emitted_wasm_passes_wasmparser_validation() {
        let ir = IrModule {
            module_name: Some("test.gob".to_string()),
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
                locals: vec![IrType::I64, IrType::I64, IrType::I64],
                blocks: vec![BasicBlock {
                    id: BlockId(0),
                    insts: vec![
                        IrInst::ConstI64 {
                            dst: LocalId(0),
                            val: 20,
                        },
                        IrInst::ConstI64 {
                            dst: LocalId(1),
                            val: 22,
                        },
                        IrInst::BinOp {
                            dst: LocalId(2),
                            op: IrBinOp::Add,
                            operand_ty: IrType::I64,
                            lhs: LocalId(0),
                            rhs: LocalId(1),
                        },
                    ],
                    inst_locs: vec![],
                    term: Terminator::Return {
                        value: Some(LocalId(2)),
                    },
                }],
                effects: gobln_ir::FnEffectFlags::empty(),
            }],
            entry_func: Some(FuncId(0)),
            exports: vec![],
            tests: vec![],
            required_runtime_features: std::collections::BTreeSet::new(),
        };
        let _ = Ownership::Owned;
        let wasm = emit_wasm(&ir);
        wasmparser::Validator::new()
            .validate_all(&wasm)
            .expect("generated Wasm must validate");
    }

    #[test]
    fn emitted_wasm_has_valid_name_section_trap_helper_and_deduped_fd_write() {
        // 1) Pure trapping module (no Console host calls) must still import fd_write once and emit __gobln_trap + name section.
        let pure_trap_ir = IrModule {
            module_name: Some("diag_test.gob".to_string()),
            source_locs: vec![SourceLoc {
                file: "diag_test.gob".to_string(),
                line: 12,
                col: 5,
            }],
            structs: vec![],
            enums: vec![],
            inline_arrays: vec![],
            dicts: vec![],
            extern_fns: vec![],
            strings: vec![],
            functions: vec![
                IrFunction {
                    id: FuncId(0),
                    name: "compute_product".to_string(),
                    params: vec![
                        (LocalId(0), IrType::U32, Ownership::Owned),
                        (LocalId(1), IrType::U32, Ownership::Owned),
                    ],
                    ret_type: IrType::U32,
                    locals: vec![IrType::U32, IrType::U32, IrType::U32],
                    blocks: vec![BasicBlock {
                        id: BlockId(0),
                        insts: vec![IrInst::BinOp {
                            dst: LocalId(2),
                            op: IrBinOp::Mul,
                            operand_ty: IrType::U32,
                            lhs: LocalId(0),
                            rhs: LocalId(1),
                        }],
                        inst_locs: vec![Some(SourceLocId(0))],
                        term: Terminator::Return {
                            value: Some(LocalId(2)),
                        },
                    }],
                    effects: gobln_ir::FnEffectFlags::empty(),
                },
                IrFunction {
                    id: FuncId(1),
                    name: "main".to_string(),
                    params: vec![],
                    ret_type: IrType::Unit,
                    locals: vec![IrType::U32, IrType::U32, IrType::U32],
                    blocks: vec![BasicBlock {
                        id: BlockId(0),
                        insts: vec![
                            IrInst::ConstU32 {
                                dst: LocalId(0),
                                val: 100_000,
                            },
                            IrInst::ConstU32 {
                                dst: LocalId(1),
                                val: 100_000,
                            },
                            IrInst::Call {
                                dst: Some(LocalId(2)),
                                func: FuncId(0),
                                args: vec![LocalId(0), LocalId(1)],
                            },
                        ],
                        inst_locs: vec![None, None, Some(SourceLocId(0))],
                        term: Terminator::Return { value: None },
                    }],
                    effects: gobln_ir::FnEffectFlags::empty(),
                },
            ],
            entry_func: Some(FuncId(1)),
            exports: vec![],
            tests: vec![],
            required_runtime_features: std::collections::BTreeSet::new(),
        };

        let wasm = emit_wasm(&pure_trap_ir);
        wasmparser::Validator::new()
            .validate_all(&wasm)
            .expect("pure trap Wasm must validate");

        let mut fd_write_imports = 0usize;
        let mut mod_name: Option<String> = None;
        let mut func_names: Vec<(u32, String)> = Vec::new();
        for payload in wasmparser::Parser::new(0).parse_all(&wasm) {
            match payload.expect("valid wasm payload") {
                wasmparser::Payload::ImportSection(reader) => {
                    for imp in reader.into_imports() {
                        let imp = imp.expect("valid import");
                        if imp.module == "wasi_snapshot_preview1" && imp.name == "fd_write" {
                            fd_write_imports += 1;
                        }
                    }
                }
                wasmparser::Payload::CustomSection(section) if section.name() == "name" => {
                    let reader = wasmparser::NameSectionReader::new(wasmparser::BinaryReader::new(
                        section.data(),
                        section.data_offset(),
                    ));
                    for name in reader {
                        match name.expect("valid name subsection") {
                            wasmparser::Name::Module { name, .. } => {
                                mod_name = Some(name.to_string());
                            }
                            wasmparser::Name::Function(map) => {
                                for entry in map {
                                    let entry = entry.expect("valid function name entry");
                                    func_names.push((entry.index, entry.name.to_string()));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }

        assert_eq!(
            fd_write_imports, 1,
            "pure trapping module must import fd_write exactly once"
        );
        assert_eq!(mod_name.as_deref(), Some("diag_test.gob"));
        assert!(
            !func_names.is_empty(),
            "name section must contain function names"
        );
        for w in func_names.windows(2) {
            assert!(
                w[0].0 < w[1].0,
                "function name indices must be strictly ascending: {w:?}"
            );
        }
        let names_only: Vec<&str> = func_names.iter().map(|(_, n)| n.as_str()).collect();
        assert!(
            names_only.contains(&"compute_product"),
            "missing compute_product in {names_only:?}"
        );
        assert!(
            names_only.contains(&"main"),
            "missing main in {names_only:?}"
        );
        assert!(
            names_only.contains(&"__gobln_trap"),
            "missing __gobln_trap in {names_only:?}"
        );
        assert!(
            names_only.contains(&"_start"),
            "missing _start in {names_only:?}"
        );

        // 2) Module with BOTH Console.println and a trap site must still import fd_write only once.
        let mut console_and_trap = pure_trap_ir;
        console_and_trap.strings.push("hello".to_string());
        let main_fn = &mut console_and_trap.functions[1];
        main_fn.locals.push(IrType::StringPtr);
        main_fn.blocks[0].insts.insert(
            0,
            IrInst::ConstStr {
                dst: LocalId(3),
                str_id: StringId(0),
            },
        );
        main_fn.blocks[0].inst_locs.insert(0, None);
        main_fn.blocks[0].insts.insert(
            1,
            IrInst::HostCall {
                dst: None,
                op: HostOp::ConsolePrintln,
                args: vec![LocalId(3)],
                aux_enum_id: None,
                aux_struct_id: None,
            },
        );
        main_fn.blocks[0].inst_locs.insert(1, None);

        let wasm2 = emit_wasm(&console_and_trap);
        wasmparser::Validator::new()
            .validate_all(&wasm2)
            .expect("console + trap Wasm must validate");
        let mut fd_write_imports_2 = 0usize;
        for payload in wasmparser::Parser::new(0).parse_all(&wasm2) {
            if let wasmparser::Payload::ImportSection(reader) = payload.expect("valid wasm payload")
            {
                for imp in reader.into_imports() {
                    let imp = imp.expect("valid import");
                    if imp.module == "wasi_snapshot_preview1" && imp.name == "fd_write" {
                        fd_write_imports_2 += 1;
                    }
                }
            }
        }
        assert_eq!(
            fd_write_imports_2, 1,
            "fd_write import must be deduplicated when Console and traps coexist"
        );
    }

    fn export_func_signature(wasm: &[u8], export_name: &str) -> (Vec<wasmparser::ValType>, Vec<wasmparser::ValType>) {
        let mut types: Vec<wasmparser::FuncType> = Vec::new();
        let mut import_func_count = 0u32;
        let mut func_type_indices: Vec<u32> = Vec::new();
        let mut target_func_idx: Option<u32> = None;

        for payload in wasmparser::Parser::new(0).parse_all(wasm) {
            match payload.expect("valid wasm payload") {
                wasmparser::Payload::TypeSection(reader) => {
                    for rg in reader {
                        for ty in rg.expect("valid rec group").into_types() {
                            if let wasmparser::CompositeInnerType::Func(ft) = ty.composite_type.inner {
                                types.push(ft);
                            }
                        }
                    }
                }
                wasmparser::Payload::ImportSection(reader) => {
                    for imp in reader.into_imports() {
                        if matches!(imp.expect("valid import").ty, wasmparser::TypeRef::Func(_)) {
                            import_func_count += 1;
                        }
                    }
                }
                wasmparser::Payload::FunctionSection(reader) => {
                    for idx in reader {
                        func_type_indices.push(idx.expect("valid func type idx"));
                    }
                }
                wasmparser::Payload::ExportSection(reader) => {
                    for exp in reader {
                        let exp = exp.expect("valid export");
                        if exp.kind == wasmparser::ExternalKind::Func && exp.name == export_name {
                            target_func_idx = Some(exp.index);
                        }
                    }
                }
                _ => {}
            }
        }

        let func_idx = target_func_idx.unwrap_or_else(|| panic!("missing export `{export_name}`"));
        let local_idx = (func_idx - import_func_count) as usize;
        let ty_idx = func_type_indices[local_idx] as usize;
        let ft = &types[ty_idx];
        (ft.params().to_vec(), ft.results().to_vec())
    }

    #[test]
    fn reactor_vec_export_wraps_to_packed_i64_and_preserves_scalar_exports() {
        let ir = IrModule {
            module_name: Some("reactor_vec.gob".to_string()),
            source_locs: vec![],
            structs: vec![],
            enums: vec![],
            inline_arrays: vec![],
            dicts: vec![],
            extern_fns: vec![],
            strings: vec![],
            functions: vec![
                IrFunction {
                    id: FuncId(0),
                    name: "gob_mount".to_string(),
                    params: vec![],
                    ret_type: IrType::VecPtr,
                    locals: vec![IrType::VecPtr, IrType::U8, IrType::I64],
                    blocks: vec![BasicBlock {
                        id: BlockId(0),
                        insts: vec![
                            IrInst::ConstI64 {
                                dst: LocalId(2),
                                val: 3,
                            },
                            IrInst::VecWithCapacity {
                                dst: LocalId(0),
                                elem_ty: IrType::U8,
                                cap: LocalId(2),
                            },
                            IrInst::ConstU8 {
                                dst: LocalId(1),
                                val: 0x92,
                            },
                            IrInst::VecPush {
                                dst: LocalId(0),
                                vec: LocalId(0),
                                val: LocalId(1),
                                elem_ty: IrType::U8,
                            },
                            IrInst::ConstU8 {
                                dst: LocalId(1),
                                val: 0x00,
                            },
                            IrInst::VecPush {
                                dst: LocalId(0),
                                vec: LocalId(0),
                                val: LocalId(1),
                                elem_ty: IrType::U8,
                            },
                            IrInst::ConstU8 {
                                dst: LocalId(1),
                                val: 0x90,
                            },
                            IrInst::VecPush {
                                dst: LocalId(0),
                                vec: LocalId(0),
                                val: LocalId(1),
                                elem_ty: IrType::U8,
                            },
                        ],
                        inst_locs: vec![],
                        term: Terminator::Return {
                            value: Some(LocalId(0)),
                        },
                    }],
                    effects: gobln_ir::FnEffectFlags::empty(),
                },
                IrFunction {
                    id: FuncId(1),
                    name: "ping".to_string(),
                    params: vec![(LocalId(0), IrType::I32, Ownership::Owned)],
                    ret_type: IrType::I32,
                    locals: vec![IrType::I32, IrType::I32, IrType::I32],
                    blocks: vec![BasicBlock {
                        id: BlockId(0),
                        insts: vec![
                            IrInst::ConstI32 {
                                dst: LocalId(1),
                                val: 1,
                            },
                            IrInst::BinOp {
                                dst: LocalId(2),
                                op: IrBinOp::Add,
                                operand_ty: IrType::I32,
                                lhs: LocalId(0),
                                rhs: LocalId(1),
                            },
                        ],
                        inst_locs: vec![],
                        term: Terminator::Return {
                            value: Some(LocalId(2)),
                        },
                    }],
                    effects: gobln_ir::FnEffectFlags::empty(),
                },
                IrFunction {
                    id: FuncId(2),
                    name: "gob_dispatch".to_string(),
                    params: vec![
                        (LocalId(0), IrType::VecPtr, Ownership::Owned),
                        (LocalId(1), IrType::VecPtr, Ownership::Owned),
                    ],
                    ret_type: IrType::VecPtr,
                    locals: vec![IrType::VecPtr, IrType::VecPtr],
                    blocks: vec![BasicBlock {
                        id: BlockId(0),
                        insts: vec![],
                        inst_locs: vec![],
                        term: Terminator::Return {
                            value: Some(LocalId(0)),
                        },
                    }],
                    effects: gobln_ir::FnEffectFlags::empty(),
                },
                IrFunction {
                    id: FuncId(3),
                    name: "gob_on_rpc".to_string(),
                    params: vec![
                        (LocalId(0), IrType::I32, Ownership::Owned),
                        (LocalId(1), IrType::I32, Ownership::Owned),
                        (LocalId(2), IrType::VecPtr, Ownership::Owned),
                        (LocalId(3), IrType::VecPtr, Ownership::Owned),
                    ],
                    ret_type: IrType::VecPtr,
                    locals: vec![IrType::I32, IrType::I32, IrType::VecPtr, IrType::VecPtr],
                    blocks: vec![BasicBlock {
                        id: BlockId(0),
                        insts: vec![],
                        inst_locs: vec![],
                        term: Terminator::Return {
                            value: Some(LocalId(2)),
                        },
                    }],
                    effects: gobln_ir::FnEffectFlags::empty(),
                },
            ],
            entry_func: None,
            exports: vec![
                ("gob_mount".to_string(), FuncId(0)),
                ("gob_dispatch".to_string(), FuncId(2)),
                ("gob_on_rpc".to_string(), FuncId(3)),
                ("ping".to_string(), FuncId(1)),
            ],
            tests: vec![],
            required_runtime_features: std::collections::BTreeSet::new(),
        };

        let wasm = emit_wasm_reactor(&ir);
        assert!(wasm.starts_with(b"\0asm"), "invalid wasm header");
        wasmparser::Validator::new()
            .validate_all(&wasm)
            .expect("reactor Wasm with Vec[u8] + scalar exports must validate");

        // Reactor mode must emit zero `wasi_snapshot_preview1` imports (`proc_exit`, `fd_write`).
        for payload in wasmparser::Parser::new(0).parse_all(&wasm) {
            if let wasmparser::Payload::ImportSection(reader) = payload.expect("valid wasm payload")
            {
                for imp in reader.into_imports() {
                    let imp = imp.expect("valid import");
                    assert_ne!(
                        imp.module, "wasi_snapshot_preview1",
                        "reactor module must not import {}::{}",
                        imp.module, imp.name
                    );
                }
            }
        }

        let mut export_names = Vec::new();
        for payload in wasmparser::Parser::new(0).parse_all(&wasm) {
            if let wasmparser::Payload::ExportSection(reader) = payload.expect("valid wasm payload")
            {
                for exp in reader {
                    export_names.push(exp.expect("valid export").name.to_string());
                }
            }
        }
        for required in [
            "gob_mount",
            "gob_dispatch",
            "gob_on_rpc",
            "ping",
            "gob_alloc",
            "gob_free",
            "memory",
        ] {
            assert!(
                export_names.iter().any(|n| n == required),
                "missing export `{required}` in {export_names:?}"
            );
        }

        // Vec[u8] exports expand params to (ptr, len) and return packed i64.
        assert_eq!(
            export_func_signature(&wasm, "gob_mount"),
            (vec![], vec![wasmparser::ValType::I64])
        );
        assert_eq!(
            export_func_signature(&wasm, "gob_dispatch"),
            (
                vec![
                    wasmparser::ValType::I32,
                    wasmparser::ValType::I32,
                    wasmparser::ValType::I32,
                    wasmparser::ValType::I32,
                ],
                vec![wasmparser::ValType::I64],
            )
        );
        assert_eq!(
            export_func_signature(&wasm, "gob_on_rpc"),
            (
                vec![
                    wasmparser::ValType::I32,
                    wasmparser::ValType::I32,
                    wasmparser::ValType::I32,
                    wasmparser::ValType::I32,
                    wasmparser::ValType::I32,
                    wasmparser::ValType::I32,
                ],
                vec![wasmparser::ValType::I64],
            )
        );
        // Scalar export remains (i32) -> i32.
        assert_eq!(
            export_func_signature(&wasm, "ping"),
            (vec![wasmparser::ValType::I32], vec![wasmparser::ValType::I32])
        );
    }
}
