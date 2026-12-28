#!/usr/bin/env bash
# Build once per target and pack the tested binaries into release archives.
set -euo pipefail

archive() {
  local name="onlyifasked-$VERSION-$1"
  mkdir -p "out/dist/$name"
  cp "$2" LICENSE README.md "out/dist/$name/"
  if [[ $1 == *-windows-* ]]; then
    (cd out/dist && 7z a -tzip "$name.zip" "$name" >/dev/null)
  else
    tar -C out/dist -czf "out/dist/$name.tar.gz" "$name"
  fi
  rm -r "out/dist/$name"
}

case "$RUNNER_OS" in
  Linux)
    case "$RUNNER_ARCH" in
      X64) arch=amd64; target=x86_64-unknown-linux-musl ;;
      ARM64) arch=arm64; target=aarch64-unknown-linux-musl ;;
      *) exit 1 ;;
    esac
    image="onlyifasked:$arch"
    docker build -t "$image" \
      --label "org.opencontainers.image.source=$GITHUB_SERVER_URL/$GITHUB_REPOSITORY" \
      --label "org.opencontainers.image.revision=$COMMIT" \
      --label "org.opencontainers.image.version=$VERSION" \
      --label "org.opencontainers.image.licenses=MIT" .
    docker run --rm --network none "$image" --version
    container=$(docker create "$image")
    trap 'docker rm -v "$container" >/dev/null' EXIT
    docker cp "$container:/onlyifasked" ./onlyifasked
    file onlyifasked | grep -E 'static(ally|-pie) linked'
    archive "$target" onlyifasked
    mkdir out/images
    docker save -o "out/images/$arch.tar" "$image"
    ;;
  macOS)
    bash .github/scripts/install-rust.sh --target aarch64-apple-darwin,x86_64-apple-darwin
    for target in aarch64-apple-darwin x86_64-apple-darwin; do
      cargo build --release --locked --target "$target"
      binary="target/$target/release/onlyifasked"
      file "$binary" | grep "Mach-O 64-bit executable"
      "$binary" --version
      archive "$target" "$binary"
    done
    ;;
  Windows)
    case "$RUNNER_ARCH" in
      X64) target=x86_64-pc-windows-msvc ;;
      ARM64) target=aarch64-pc-windows-msvc ;;
      *) exit 1 ;;
    esac
    bash .github/scripts/install-rust.sh --target "$target"
    # rustup-init may have installed Cargo in this step.
    export PATH="$HOME/.cargo/bin:$PATH"
    cargo build --release --locked --target "$target"
    binary="target/$target/release/onlyifasked.exe"
    "$binary" --version
    archive "$target" "$binary"
    ;;
  *) exit 1 ;;
esac
