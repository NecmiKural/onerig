#!/usr/bin/env bash
set -euo pipefail

CARGO_BIN="${CARGO_HOME:-$HOME/.cargo}/bin"
export PATH="$HOME/.local/bin:$CARGO_BIN:$PATH"

# 1. Rust toolchain components needed for formatting, linting, and Rust coverage.
if command -v rustup >/dev/null 2>&1; then
  installed="$(rustup component list --installed)"
  grep -q '^clippy' <<< "$installed" || rustup component add clippy
  grep -q '^rustfmt' <<< "$installed" || rustup component add rustfmt
  grep -q '^llvm-tools' <<< "$installed" || rustup component add llvm-tools-preview
fi

# 2. cargo-llvm-cov (used by crapper for Rust coverage).
if ! command -v cargo-llvm-cov >/dev/null 2>&1; then
  mkdir -p "$CARGO_BIN"
  if [ "$(uname -s)" = "Linux" ] && [ "$(uname -m)" = "x86_64" ] && command -v curl >/dev/null 2>&1; then
    curl -fsSL "https://github.com/taiki-e/cargo-llvm-cov/releases/latest/download/cargo-llvm-cov-x86_64-unknown-linux-gnu.tar.gz" \
      | tar -xz -C "$CARGO_BIN"
  else
    cargo install cargo-llvm-cov --locked
  fi
fi

# 3. Quality-gate CLIs (crapper, dryer, mutator) in one shared uv tool venv
#    so mutator can import crapper without manual PYTHONPATH wiring.
#    Cap tree-sitter-language-pack<2 because unclebob/crapper and unclebob/dryer
#    import download/get_parser removed in tree-sitter-language-pack 2.0.0.
if ! command -v crapper >/dev/null 2>&1 || ! command -v dryer >/dev/null 2>&1 || ! command -v mutator >/dev/null 2>&1; then
  if ! command -v uv >/dev/null 2>&1; then
    curl -LsSf https://astral.sh/uv/install.sh | sh
  fi
  uv tool install --force \
    --with "crapper @ git+https://github.com/unclebob/crapper.git" \
    --with "dryer @ git+https://github.com/unclebob/dryer.git" \
    --with "tree-sitter-language-pack<2" \
    --with-executables-from crapper \
    --with-executables-from dryer \
    "mutator @ git+https://github.com/unclebob/mutator.git"
fi

# 4. Pre-fetch the Rust tree-sitter grammar so offline runs work immediately.
mutator --scan crates/onerig-core/src/lib.rs >/dev/null

# 5. Fetch locked Rust crates and warm workspace + test build artifacts.
cargo fetch --locked
cargo build --workspace
cargo test --workspace --no-run
