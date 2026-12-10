#!/bin/sh
# Cargo's runner for the x86_64-pc-windows-gnullvm target (.cargo/config.toml).
# `cargo run` and `cargo test` call it with the .exe and its arguments; it
# starts the program on Windows through WSL interop (docs/DECISIONS.md D23).
#
# Windows programs don't see WSL's environment variables unless WSLENV lists
# them, so this passes on the ones kiln and its libraries read.
# WSL_DISTRO_NAME lets a program find its shader files through
# \\wsl.localhost\<distro>\..., for hot reload (docs/DECISIONS.md D40).
for name in RUST_BACKTRACE RUST_LOG RUST_TEST_THREADS RUST_MIN_STACK \
    WGPU_BACKEND WGPU_ADAPTER_NAME WGPU_POWER_PREF WGPU_DEBUG WGPU_VALIDATION \
    KILN_REQUIRE_GPU KILN_UNCAPPED KILN_FRAMES KILN_SHADER_RELOAD \
    KILN_MAX_FPS KILN_LOSE_GPU_AT KILN_WINDOW_TEST KILN_OVERLAY \
    KILN_SEED KILN_REPLAY KILN_WORKERS KILN_MSAA KILN_NO_FIRST_INSTANCE KILN_ASSETS \
    KILN_BENCH_ASSETS KILN_AUDIO KILN_AUDIO_DEVICE KILN_SCORES \
    WSL_DISTRO_NAME; do
    if [ -n "$(printenv "$name")" ]; then
        WSLENV="${WSLENV:+$WSLENV:}$name"
    fi
done
export WSLENV
exec "$@"
