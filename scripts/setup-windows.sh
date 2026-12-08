#!/usr/bin/env bash
# One-time setup for building kiln as native Windows programs from WSL2
# (docs/DECISIONS.md D23, D33). Safe to run again: it skips what is done.
#
#   scripts/setup-windows.sh
#
# What it does:
#   1. adds the x86_64-pc-windows-gnullvm target to the pinned Rust toolchain;
#   2. downloads llvm-mingw (a clang-based Windows linker and C compiler, no
#      root and no Microsoft licence needed), checks its SHA-256, and unpacks
#      it OUTSIDE the repository, under ~/.local/share/kiln/;
#   3. links it into the repository as .toolchains/llvm-mingw (git ignores
#      that folder), which is where .cargo/config.toml looks for it.
#
# Afterwards:
#   cargo win -p sandbox              build and open the sandbox on Windows
#   cargo wtest --workspace           run the test suite on Windows
set -euo pipefail

# Pinned release. To upgrade: change both lines (the checksum is the
# `digest` of the asset on the GitHub release page), run this script, and
# run the Windows test suite.
LLVM_MINGW_VERSION="20261202"
LLVM_MINGW_SHA256="a6e2251b0e80035795726afe6b8f5be7c095826ff28434188ce18c4b82f0802b"

TARGET="x86_64-pc-windows-gnullvm"
NAME="llvm-mingw-${LLVM_MINGW_VERSION}-ucrt-ubuntu-22.04-x86_64"
URL="https://github.com/mstorsjo/llvm-mingw/releases/download/${LLVM_MINGW_VERSION}/${NAME}.tar.xz"
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
STORE="${XDG_DATA_HOME:-$HOME/.local/share}/kiln"
DEST="$STORE/$NAME"

cd "$REPO"

echo "1/3 Rust target $TARGET"
# Run inside the repository so rustup uses the toolchain pinned in
# rust-toolchain.toml.
rustup target add "$TARGET"

echo "2/3 llvm-mingw $LLVM_MINGW_VERSION"
if [ -x "$DEST/bin/x86_64-w64-mingw32-clang" ]; then
    echo "    already in $DEST"
else
    mkdir -p "$STORE"
    tmp="$(mktemp -d "$STORE/download.XXXXXX")"
    trap 'rm -rf "$tmp"' EXIT
    echo "    downloading $URL"
    curl -fL --progress-bar -o "$tmp/llvm-mingw.tar.xz" "$URL"
    echo "$LLVM_MINGW_SHA256  $tmp/llvm-mingw.tar.xz" | sha256sum -c --quiet -
    tar -xJf "$tmp/llvm-mingw.tar.xz" -C "$tmp"
    rm -rf "$DEST"
    mv "$tmp/$NAME" "$DEST"
    echo "    unpacked to $DEST"
fi

echo "3/3 .toolchains/llvm-mingw -> $DEST"
mkdir -p "$REPO/.toolchains"
ln -sfn "$DEST" "$REPO/.toolchains/llvm-mingw"

# Windows programs are started through WSL's interop, which must be on.
if [ ! -e /proc/sys/fs/binfmt_misc/WSLInterop ] && [ ! -e /proc/sys/fs/binfmt_misc/WSLInterop-late ]; then
    echo "warning: WSL interop looks off, so .exe files won't run from WSL." >&2
    echo "         See [interop] in /etc/wsl.conf." >&2
fi

echo
echo "Done. Try:  cargo win -p sandbox"
