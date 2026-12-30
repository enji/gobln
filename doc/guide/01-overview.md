# Overview

Gobln (file extension `.gob`, CLI `gob`) is a statically typed, purely functional programming language with algebraic effects, Perceus/FBIP reference counting, and two backends: LLVM for native executables and WebAssembly for WASI and browser targets. It is an early-stage `v0.1.2` implementation; breaking changes are expected between releases.

## Design goals

1. **Canonical form.** Every semantic construct has one valid syntactic representation: `::` for static paths, `.` for value operations, `[T]` for generics, `->` for match arms. There is no `while`, no `for`, no `null`, no macros, and no user-defined traits.
2. **Total, statically verified code.** Unbounded loops are replaced by bounded traversal primitives, recursion is checked for termination, side effects are tracked in effect rows (`with(...)`), and contracts (`requires`/`ensures`) are available on functions.
3. **GC-free value semantics.** There is no tracing GC and no explicit references or smart pointers. Immutable values have an acyclic heap and are updated in place when uniquely owned (FBIP).
4. **Dual targets.** `--target llvm` (native, default) and `--target wasi` / `--target web` share one Typed IR. Unused runtime features are pruned by reachability analysis.
5. **AI-friendly tooling.** `gob query` looks up standard-library signatures and notes; `gob doc` generates and verifies documentation with zero-cost doctests.

## Reading map

This guide is organized into five parts:

- **Getting Started** — installation (Rust + LLVM 23), `gob new`, and the first program.
- **Language** — syntax, types, functions, control flow, modules, algebraic effects, data structures, and the memory model.
- **Standard Library** — the Prelude, the 31 standard-library modules, and how to browse them with `gob query`.
- **`gob` CLI** — `gob build`, `gob run`, `gob exec`, `gob clean`, `gob doc`, and `gob query`.
- **Advanced** — the Wasm host ABI (`wasi-abi-v4`), `tree-sitter-gobln`, known caveats, and contribution/sync workflows.

## Source of truth

The normative references live in the repository: `spec/syntax_and_grammar.md`, `spec/type_and_effect_system.md`, `spec/typed_ir_and_wasm.md`, `spec/wasm-host-abi.md`, and `spec/docgen.md`. The generated standard-library reference is `doc/ai/stdlib.md`; this guide summarizes it for human readers.

## Conventions used in this guide

- Generic arguments use square brackets: `Vec[u8]`, `Option[i32]`, `Result[String, IoError]`.
- Static paths use `::`: `std::io::Fs`, `Shell::run`, `ErrorKind::NotFound`, `Step::Continue`.
- Effects are written `with(Shell)` or `with(Shell, Console)`; a pure function omits `with(...)`, and empty `with()` is a syntax error.
- Loop and stream control uses `Continue(x)` and `Stop(x)` (or `Step::Continue(x)` / `Step::Stop(x)`). The dotted form `Step.Continue` fails with `E0109_FORBIDDEN_CONSTRUCT`.
- There is no pipeline operator: `|>` is rejected with `E0109_FORBIDDEN_CONSTRUCT`. Chains use dot-call sugar (`xs.filter(f).sum()`).
