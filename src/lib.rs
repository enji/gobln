pub use gobln_doc;
pub use gobln_ir::{IrModule, lower_program, lower_program_for_reactor, lower_program_for_tests};
pub use gobln_llvm::{EmitMode, OptLevel, emit_llvm_ir, emit_native_object, optimize_llvm_ir};
pub use gobln_syntax::{Diagnostic, format_diagnostics_json, parse_source};
pub use gobln_typeck::{TypedProgram, check_program};
pub use gobln_wasm::{emit_wasm, emit_wasm_reactor};

/// Full compilation pipeline for `gob build` / `gob run` (Wasm targets):
/// Source -> AST -> Typed AST -> Typed IR (with Borrow Inference, RC & Reachability DCE) -> Wasm binary.
pub fn compile_to_wasm(file: &str, source: &str) -> Result<Vec<u8>, Vec<Diagnostic>> {
    let ast = parse_source(file, source)?;
    let typed = check_program(file, source, &ast)?;
    let ir = lower_program(&typed);
    Ok(emit_wasm(&ir))
}

/// Full compilation pipeline for `gob test` (Wasm targets):
/// Keeps all `test "..." { ... }` blocks and exports `__gob_test_<idx>` entrypoints.
pub fn compile_tests_to_wasm(
    file: &str,
    source: &str,
) -> Result<(IrModule, Vec<u8>), Vec<Diagnostic>> {
    let ast = parse_source(file, source)?;
    let typed = check_program(file, source, &ast)?;
    let ir = lower_program_for_tests(&typed);
    let wasm = emit_wasm(&ir);
    Ok((ir, wasm))
}

/// Full compilation pipeline for `--target native` LLVM IR inspection:
/// Source -> AST -> Typed AST -> Typed IR (Borrow Inference + RC + DCE) -> LLVM IR -> LLVM `opt`.
pub fn compile_to_llvm_ir(
    file: &str,
    source: &str,
    opt: OptLevel,
) -> Result<(IrModule, String), Vec<Diagnostic>> {
    let ast = parse_source(file, source)?;
    let typed = check_program(file, source, &ast)?;
    let ir = lower_program(&typed);
    let raw_ll = emit_llvm_ir(&ir, EmitMode::Executable);
    let opt_ll = optimize_llvm_ir(&raw_ll, opt).expect("LLVM opt must succeed on emitted IR");
    Ok((ir, opt_ll))
}
