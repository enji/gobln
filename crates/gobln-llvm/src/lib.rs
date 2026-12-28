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
    #[default]
    O2,
    O3,
}

impl OptLevel {
    fn opt_passes(self) -> &'static str {
        match self {
            Self::O0 => "verify",
            Self::O2 => "default<O2>",
            Self::O3 => "default<O3>",
        }
    }

    fn llc_flag(self) -> &'static str {
        match self {
            Self::O0 => "-O0",
            Self::O2 => "-O2",
            Self::O3 => "-O3",
        }
    }
}

/// Runs LLVM's `opt` optimization pipeline (`default<O2>` / `default<O3>` including SROA, LICM, GVN,
/// inlining, and loop optimization) on emitted textual LLVM IR and returns the optimized IR.
pub fn optimize_llvm_ir(ir_text: &str, opt: OptLevel) -> Result<String, String> {
    let mut child = Command::new("opt")
        .args(["-S", &format!("-passes={}", opt.opt_passes())])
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
    let raw_ll = emit_llvm_ir(ir, mode);
    let opt_ll = optimize_llvm_ir(&raw_ll, opt)?;

    let mut child = Command::new("llc")
        .args([
            "-filetype=obj",
            "-relocation-model=pic",
            opt.llc_flag(),
            "-o",
            obj_path
                .to_str()
                .ok_or_else(|| "non-UTF-8 object output path".to_string())?,
        ])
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
}
