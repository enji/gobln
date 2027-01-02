pub mod codegen;
pub mod layout;
pub mod runtime_link;

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

pub use codegen::{EmitMode, emit_llvm_ir};
use gobln_ir::IrModule;
pub use runtime_link::{
    RUNTIME_FEATURE_SPECS, RuntimeFeatureSpec, find_feature_spec,
    find_or_build_feature_runtime_lib, resolve_runtime_feature_libs,
};

/// Returns cached host `target datalayout` + `target triple` lines probed once from `clang`,
/// or `None` if `clang` is unavailable, exits non-zero, or emits unexpected output.
pub fn host_target_header() -> Option<&'static str> {
    static CACHE: OnceLock<Option<String>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let mut child = Command::new("clang")
                .args(["-x", "c", "-", "-S", "-emit-llvm", "-o", "-"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            // Close stdin immediately (empty EOF) so clang never blocks waiting for input.
            drop(child.stdin.take());
            let output = child.wait_with_output().ok()?;
            if !output.status.success() {
                return None;
            }
            let text = String::from_utf8(output.stdout).ok()?;
            let mut datalayout: Option<String> = None;
            let mut triple: Option<String> = None;
            let is_valid_quoted = |rest: &str| {
                rest.len() >= 2 && rest.starts_with('"') && rest.ends_with('"') && rest.len() > 2
            };
            for raw_line in text.lines() {
                let line = raw_line.trim_end_matches('\r');
                if let Some(rest) = line.strip_prefix("target datalayout = ")
                    && is_valid_quoted(rest)
                {
                    datalayout = Some(line.to_string());
                } else if let Some(rest) = line.strip_prefix("target triple = ")
                    && is_valid_quoted(rest)
                {
                    triple = Some(line.to_string());
                }
            }
            match (datalayout, triple) {
                (Some(dl), Some(tr)) => Some(format!("{dl}\n{tr}\n")),
                _ => None,
            }
        })
        .as_deref()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OptLevel {
    O0,
    O1,
    #[default]
    O2,
    O3,
}

impl OptLevel {
    fn opt_passes(self) -> &'static str {
        match self {
            Self::O0 => "verify",
            Self::O1 => "default<O1>",
            Self::O2 => "default<O2>",
            Self::O3 => "default<O3>",
        }
    }

    fn llc_flag(self) -> &'static str {
        match self {
            Self::O0 => "-O0",
            Self::O1 => "-O1",
            Self::O2 => "-O2",
            Self::O3 => "-O3",
        }
    }
}

/// Builds the `opt` argument list for a given opt level and optional `-mcpu=<cpu>`.
fn opt_args(opt: OptLevel, target_cpu: Option<&str>) -> Vec<String> {
    let mut args = vec!["-S".to_string(), format!("-passes={}", opt.opt_passes())];
    if let Some(cpu) = target_cpu {
        args.push(format!("-mcpu={cpu}"));
    }
    args
}

/// Builds the `llc` argument list for a given opt level and optional `-mcpu=<cpu>`.
fn llc_args(opt: OptLevel, target_cpu: Option<&str>, obj_path: &Path) -> Vec<String> {
    let mut args = vec![
        "-filetype=obj".to_string(),
        "-relocation-model=pic".to_string(),
        opt.llc_flag().to_string(),
    ];
    if let Some(cpu) = target_cpu {
        args.push(format!("-mcpu={cpu}"));
    }
    args.push("-o".to_string());
    args.push(obj_path.to_string_lossy().into_owned());
    args
}

/// Runs LLVM's `opt` optimization pipeline (`default<O2>` / `default<O3>` including SROA, LICM, GVN,
/// inlining, and loop optimization) on emitted textual LLVM IR and returns the optimized IR.
pub fn optimize_llvm_ir(ir_text: &str, opt: OptLevel) -> Result<String, String> {
    optimize_llvm_ir_with_cpu(ir_text, opt, None)
}

/// Like [`optimize_llvm_ir`], but forwards `-mcpu=<cpu>` to `opt` when `target_cpu` is `Some`.
/// This is required for the loop vectorizer to widen from SSE2 (`width 4`) to AVX2 (`width 8`).
pub fn optimize_llvm_ir_with_cpu(
    ir_text: &str,
    opt: OptLevel,
    target_cpu: Option<&str>,
) -> Result<String, String> {
    let mut child = Command::new("opt")
        .args(opt_args(opt, target_cpu))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to invoke LLVM `opt`: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(ir_text.as_bytes())
            .map_err(|e| format!("failed to pipe LLVM IR to `opt`: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for `opt`: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "LLVM `opt` failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    String::from_utf8(output.stdout).map_err(|e| format!("invalid UTF-8 from `opt`: {e}"))
}

/// Compiles `Typed IR` through LLVM IR -> `opt` (`O2`/`O3`) -> `llc -filetype=obj` into a native `.o` file.
pub fn emit_native_object(
    ir: &IrModule,
    mode: EmitMode,
    opt: OptLevel,
    obj_path: &Path,
) -> Result<String, String> {
    emit_native_object_with_cpu(ir, mode, opt, None, obj_path)
}

/// Like [`emit_native_object`], but forwards `-mcpu=<cpu>` to both `opt` and `llc` when
/// `target_cpu` is `Some`.
pub fn emit_native_object_with_cpu(
    ir: &IrModule,
    mode: EmitMode,
    opt: OptLevel,
    target_cpu: Option<&str>,
    obj_path: &Path,
) -> Result<String, String> {
    let raw_ll = emit_llvm_ir(ir, mode);
    let opt_ll = optimize_llvm_ir_with_cpu(&raw_ll, opt, target_cpu)?;

    let mut child = Command::new("llc")
        .args(llc_args(opt, target_cpu, obj_path))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to invoke LLVM `llc`: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(opt_ll.as_bytes())
            .map_err(|e| format!("failed to pipe LLVM IR to `llc`: {e}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for `llc`: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "LLVM `llc` failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(opt_ll)
}

#[cfg(test)]
mod tests {
    use gobln_ir::{
        BasicBlock, BlockId, FuncId, IrBinOp, IrFunction, IrInst, IrModule, IrType, LocalId,
        Ownership, Terminator,
    };

    use super::*;

    #[test]
    fn emits_valid_optimized_llvm_ir_and_object() {
        let ir = IrModule {
            module_name: None,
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
        let obj = std::env::temp_dir().join("gobln_llvm_unit_test.o");
        let opt_ir = emit_native_object(&ir, EmitMode::Executable, OptLevel::O2, &obj)
            .expect("LLVM opt+llc must succeed");
        assert!(obj.is_file());
        let _ = std::fs::remove_file(&obj);
        assert!(
            opt_ir.contains("ret i32 42") || opt_ir.contains("ret i64 42"),
            "O2 should constant-fold 20+22=42:\n{opt_ir}"
        );
    }

    #[test]
    fn opt_and_llc_args_default_omit_mcpu_and_forward_levels() {
        // Default invocation: O2 passes, no `-mcpu` anywhere.
        let a = opt_args(OptLevel::O2, None);
        assert_eq!(a, vec!["-S".to_string(), "-passes=default<O2>".to_string()]);
        assert!(!a.iter().any(|s| s.starts_with("-mcpu")));
        let o = Path::new("/tmp/out.o");
        let l = llc_args(OptLevel::O2, None, o);
        assert_eq!(
            l,
            vec![
                "-filetype=obj".to_string(),
                "-relocation-model=pic".to_string(),
                "-O2".to_string(),
                "-o".to_string(),
                "/tmp/out.o".to_string(),
            ]
        );
        assert!(!l.iter().any(|s| s.starts_with("-mcpu")));

        // O1 / O3 map to default<O1>/default<O3> and -O1/-O3.
        assert_eq!(opt_args(OptLevel::O1, None)[1], "-passes=default<O1>");
        assert_eq!(opt_args(OptLevel::O3, None)[1], "-passes=default<O3>");
        assert!(llc_args(OptLevel::O1, None, o).contains(&"-O1".to_string()));
        assert!(llc_args(OptLevel::O3, None, o).contains(&"-O3".to_string()));
        assert_eq!(opt_args(OptLevel::O0, None)[1], "-passes=verify");
        assert!(llc_args(OptLevel::O0, None, o).contains(&"-O0".to_string()));

        // Explicit target CPU is forwarded as `-mcpu=<cpu>` to both opt and llc.
        let a = opt_args(OptLevel::O3, Some("native"));
        assert!(a.contains(&"-mcpu=native".to_string()));
        let l = llc_args(OptLevel::O3, Some("znver3"), o);
        assert!(l.contains(&"-mcpu=znver3".to_string()));
        assert!(l.contains(&"-O3".to_string()));
    }

    #[test]
    fn native_object_with_cpu_accepts_native_and_other_cpus() {
        let ir = IrModule {
            module_name: None,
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
                locals: vec![IrType::I64],
                blocks: vec![BasicBlock {
                    id: BlockId(0),
                    insts: vec![IrInst::ConstI64 {
                        dst: LocalId(0),
                        val: 7,
                    }],
                    inst_locs: vec![],
                    term: Terminator::Return {
                        value: Some(LocalId(0)),
                    },
                }],
                effects: gobln_ir::FnEffectFlags::empty(),
            }],
            entry_func: Some(FuncId(0)),
            exports: vec![],
            tests: vec![],
            required_runtime_features: std::collections::BTreeSet::new(),
        };
        for cpu in ["native", "x86-64", "znver3"] {
            let obj = std::env::temp_dir().join(format!("gobln_llvm_cpu_{cpu}.o"));
            let opt_ir = emit_native_object_with_cpu(
                &ir,
                EmitMode::Executable,
                OptLevel::O3,
                Some(cpu),
                &obj,
            )
            .unwrap_or_else(|e| panic!("opt+llc with -mcpu={cpu} must succeed: {e}"));
            assert!(obj.is_file(), "object for -mcpu={cpu} must be emitted");
            let _ = std::fs::remove_file(&obj);
            assert!(opt_ir.contains("ret i64 7") || opt_ir.contains("ret i32 7"));
        }
    }
}
