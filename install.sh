#!/usr/bin/env sh
set -eu

PREFIX="${PREFIX:-$HOME/.local}"
LIB_DIR="${GOBLN_LIB_DIR:-$PREFIX/lib/gobln}"
USE_CARGO_INSTALL=1

usage() {
  cat <<EOF
Usage: ./install.sh [options]

Options:
  --local, --no-cargo-install   Build inside this repository only (target/release/). Do not write files outside the repo.
  --prefix <dir>                Install prefix for runtime libraries (default mode only). Default: ~/.local
  --lib-dir <dir>               Override library install directory (default mode only). Default: <prefix>/lib/gobln
  -h, --help                    Show this help
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --local|--no-cargo-install)
      USE_CARGO_INSTALL=0
      shift
      ;;
    --prefix)
      [ "$#" -ge 2 ] || { echo "error: $1 requires an argument" >&2; exit 1; }
      PREFIX="$2"
      LIB_DIR="$PREFIX/lib/gobln"
      shift 2
      ;;
    --lib-dir)
      [ "$#" -ge 2 ] || { echo "error: $1 requires an argument" >&2; exit 1; }
      LIB_DIR="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
cd "$SCRIPT_DIR"

echo "==> Building native runtime static libraries..."
cargo build --release -p gobln-runtime
cargo build --release -p gobln-rt-bigint
cargo build --release -p gobln-rt-regex
cargo build --release -p gobln-rt-sqlite
cargo build --release -p gobln-rt-postgres

if [ "$USE_CARGO_INSTALL" -eq 1 ]; then
  echo "==> Installing static libraries to $LIB_DIR..."
  mkdir -p "$LIB_DIR"
  for lib in libgobln_runtime.a libgobln_rt_bigint.a libgobln_rt_regex.a libgobln_rt_sqlite.a libgobln_rt_postgres.a; do
    if [ -f "target/release/$lib" ]; then
      install -m 0644 "target/release/$lib" "$LIB_DIR/$lib"
    else
      echo "warning: target/release/$lib not found, skipping" >&2
    fi
  done

  echo "==> Installing gob CLI with cargo install..."
  cargo install --path crates/gobln-cli --force

  cat <<EOF

Done!
- Binary:    ~/.cargo/bin/gob (or \$CARGO_HOME/bin/gob)
- Libraries: $LIB_DIR

If 'gob' does not auto-detect $LIB_DIR, export:
  export GOBLN_RUNTIME_LIB="$LIB_DIR/libgobln_runtime.a"
  export GOBLN_RT_BIGINT_LIB="$LIB_DIR/libgobln_rt_bigint.a"
  export GOBLN_RT_REGEX_LIB="$LIB_DIR/libgobln_rt_regex.a"
  export GOBLN_RT_SQLITE_LIB="$LIB_DIR/libgobln_rt_sqlite.a"
  export GOBLN_RT_POSTGRES_LIB="$LIB_DIR/libgobln_rt_postgres.a"
EOF
else
  echo "==> Building gob CLI inside repository (target/release/gob)..."
  cargo build --release -p gobln-cli --bin gob

  cat <<EOF

Done (repo-local only; nothing written outside this repository)!
- Binary:    $SCRIPT_DIR/target/release/gob
- Libraries: $SCRIPT_DIR/target/release/libgobln_{runtime,rt_bigint,rt_regex,rt_sqlite,rt_postgres}.a
- Run with:  ./target/release/gob <command>
  (or add $SCRIPT_DIR/target/release to PATH)
EOF
fi
