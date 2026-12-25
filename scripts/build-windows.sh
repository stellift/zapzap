#!/bin/sh
exec env RUSTFLAGS="-C linker=rust-lld -C panic=abort -C link-arg=/SUBSYSTEM:WINDOWS -C link-arg=/ENTRY:zapzap_entry -C link-arg=/NODEFAULTLIB" \
    cargo build --release -p zapzap-ui --target x86_64-pc-windows-msvc \
    -Z build-std=core,compiler_builtins -Z build-std-features=compiler-builtins-mem "$@"
