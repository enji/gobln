# Project AI Agent Guidelines

This project may include multiple components, tools, or documents alongside Gobln code.
Customize **Project Context & Custom Rules** for your product.

## Project Context & Custom Rules

<!-- Customize this section for your product, architecture, and project-specific conventions. -->

- **Product / Scope:** <!-- Describe what this project builds and how .gob code fits in. -->
- **Project Docs:** <!-- Add project-local docs under docs/ai/ if needed. -->
- **Workflow / Constraints:** <!-- Add repository-specific build, test, or operational rules. -->

## Writing Gobln (`.gob`)

When creating, editing, or reviewing Gobln source files (`.gob`), read the reference docs under `doc/ai/`:

- `doc/ai/gobln-cautions.md` — Syntax guardrails, common pitfalls, and code-generation cautions.
- `doc/ai/gobln-language.md` — Language grammar, types, effects, and termination rules.
- `doc/ai/gobln-stdlib.md` — Standard library signatures and modules.
- `doc/ai/gobln-idioms.md` — Idiomatic patterns and examples.
- `doc/ai/gobln-coding-standard.md` — Formatting and style rules.

After editing `.gob` files, run `gob check` and `gob run` (and `gob test` when tests are present) and fix any diagnostics before finishing.
