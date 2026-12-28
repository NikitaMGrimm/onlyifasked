#!/usr/bin/env bash
# Keep CI and the native release builds on the image's compiler.
set -euo pipefail

if ! command -v rustup >/dev/null; then
  # The Windows Arm runner ships without rustup.
  curl -fsSL -o rustup-init.exe "https://static.rust-lang.org/rustup/dist/aarch64-pc-windows-msvc/rustup-init.exe"
  ./rustup-init.exe -y --profile minimal --default-toolchain none
  echo "$USERPROFILE/.cargo/bin" >> "$GITHUB_PATH"
  export PATH="$HOME/.cargo/bin:$PATH"
fi

toolchain=$(sed -n 's/^FROM rust:\([0-9.]*\)-alpine.*/\1/p' Dockerfile)
rustup toolchain install "$toolchain" --profile minimal "$@"
rustup default "$toolchain"
