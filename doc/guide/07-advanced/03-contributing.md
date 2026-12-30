# Contributing and Documentation Sync

This chapter covers building the compiler offline, commit and privacy hygiene, and the documentation workflow for this guide.

## Offline builds

- Build with `--offline` when the Cargo dependency cache is populated:

```sh
cargo build --release --offline -p gobln-cli --bin gob
cargo build --release --offline -p gobln-runtime
cargo build --release --offline -p gobln-rt-bigint
cargo build --release --offline -p gobln-rt-regex
```

- `cargo build --offline -p gobln-cli --bin gob` does not rebuild `libgobln_runtime.a`. After changing `crates/gobln-runtime`, rebuild the runtime crate explicitly:

```sh
cargo build --offline -p gobln-runtime
cargo build --offline --release -p gobln-runtime
```

- Native builds resolve runtime archives from `<repo>/target/release/`. Override with `GOBLN_RUNTIME_LIB`, `GOBLN_RT_BIGINT_LIB`, or `GOBLN_RT_REGEX_LIB` when relocating the binary.
- Telemetry-only benchmarks build into an isolated target directory:

```sh
cargo build --offline --release -p gobln-runtime --features alloc-telemetry --target-dir target/rt-telemetry
```

- Keep `target/` flat and do not bump versions, create tags, or run `cargo install` as part of documentation-only changes.

## Verification after changes

After modifying compiler code, standard-library stubs, `spec/`, or `doc/ai/`, run:

```sh
cargo test
gob doc --check
rake docs:check_templates
```

- `gob doc --check` validates the compiler repository's stdlib docs, builtin-stub synchronization, and doctests without modifying files. `--skip-doctests` is the fast drift/sync variant.
- `rake docs:check_templates` verifies `doc/ai/` and `templates/project/doc/ai/` are in sync.
- `rake docs:sync_templates` copies the selected files from `doc/ai/` to `templates/project/doc/ai/gobln-<name>.md` and rewrites cross-document links.

## Documentation synchronization for this guide

This guide lives in `doc/guide/` as portable Markdown plus `SUMMARY.md` with relative links, so it can be synced directly into an external `github.io` mdBook repository (`src/`):

- No `book.toml` and no build output directory live inside `doc/guide/`.
- Every page is listed in `SUMMARY.md` with a relative path; inside subdirectories, numbering restarts (`01-`, `02-`, ...).

To preview locally, copy the directory into a scratch location with a throwaway `book.toml`:

```sh
mkdir -p /tmp/guide-preview/src
cp -r doc/guide/. /tmp/guide-preview/src/
cat > /tmp/guide-preview/book.toml <<'EOF'
[book]
title = "Gobln Guide"
src = "src"
EOF
mdbook build /tmp/guide-preview
```

Keep the scratch directory outside the repository. Check Markdown formatting with `dprint check` on the authored files.

## Privacy and commit hygiene

- Commit authors and committers use `enji <1651514+enji@users.noreply.github.com>`. Do not add a personal email address in commits, trailers, or tracked files.
- Avoid committing machine-specific absolute paths (for example `/home/<user>/...` or `file:///home/...`) in docs, tests, or manifests; use workspace-relative paths or generic examples.
- Keep secrets, tokens, and credentials out of tracked files and examples.

## Non-release notes

- `v0.1.2` is an early-stage development line; breaking changes are expected between releases. Re-verify this guide against `spec/` and `stdlib/` after API changes.
- Counts quoted in this guide are snapshots at v0.1.2: 31 documented standard-library modules, 70 Prelude symbols, 498 `gob query --list` rows (243 `builtin` + 255 `stdlib`, 39 `effect_op`), 243 builtin stubs, 161 stdlib doctests, and 34 `gobln_host` operations (23 core + 11 `regex_*`).
