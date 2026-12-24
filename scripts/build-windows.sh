#!/bin/sh
# The Windows ui (no_std, no C runtime): builds on Linux or Windows with nightly + rust-src, linking with the
# rust-lld that comes with Rust. Output: target/x86_64-pc-windows-msvc/release/zapzap-ui.exe
# The core it starts is built on Windows: cargo build --release -p zapzap-engine
exec env RUSTFLAGS="-C linker=rust-lld -C panic=abort -C link-arg=/SUBSYSTEM:WINDOWS -C link-arg=/ENTRY:zapzap_entry -C link-arg=/NODEFAULTLIB" \
    cargo build --release -p zapzap-ui --target x86_64-pc-windows-msvc \
    -Z build-std=core,compiler_builtins -Z build-std-features=compiler-builtins-mem "$@"
