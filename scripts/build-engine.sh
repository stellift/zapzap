#!/bin/sh
set -eu
target=x86_64-unknown-linux-gnu
if command -v musl-gcc >/dev/null 2>&1 && [ -d "$(rustc --print target-libdir --target x86_64-unknown-linux-musl)/self-contained" ]; then
    target=x86_64-unknown-linux-musl
fi
out="${CARGO_TARGET_DIR:-target}"
packages="${ZAPZAP_PACKAGE:-zapzap-lite}"
if [ -z "${ZAPZAP_PACKAGE:-}" ] && [ $# -eq 0 ]; then
    packages="zapzap-lite zapzap-call"
fi
link="-C link-arg=-no-pie"
if [ -n "${ZAPZAP_ORDER:-}" ]; then
    link="-C linker=rust-lld -C linker-flavor=ld.lld -C link-arg=--symbol-ordering-file=$ZAPZAP_ORDER -C link-arg=--no-warn-symbol-ordering"
fi
for package in $packages; do
    env \
        RUSTFLAGS="-C force-unwind-tables=no -C relocation-model=static $link -Z location-detail=none" \
        LIBSQLITE3_FLAGS="-USQLITE_ENABLE_FTS3 -USQLITE_ENABLE_FTS3_PARENTHESIS -USQLITE_ENABLE_FTS5 -USQLITE_ENABLE_JSON1 -USQLITE_ENABLE_RTREE -USQLITE_ENABLE_STAT4 -USQLITE_SOUNDEX -USQLITE_ENABLE_DBSTAT_VTAB -USQLITE_ENABLE_COLUMN_METADATA -USQLITE_ENABLE_LOAD_EXTENSION -USQLITE_ENABLE_MEMORY_MANAGEMENT -USQLITE_ENABLE_API_ARMOR -DSQLITE_OMIT_LOAD_EXTENSION -DSQLITE_OMIT_DEPRECATED -DSQLITE_OMIT_SHARED_CACHE -DSQLITE_OMIT_PROGRESS_CALLBACK -DSQLITE_OMIT_JSON -DSQLITE_OMIT_TRACE -DSQLITE_DEFAULT_MEMSTATUS=0 -DSQLITE_DEFAULT_LOOKASIDE=0,0 -DSQLITE_DEFAULT_PCACHE_INITSZ=0 -DSQLITE_DQS=0" \
        CFLAGS="-fno-unwind-tables -fno-asynchronous-unwind-tables" \
        cargo build --release -p "$package" --target "$target" \
        -Z build-std=std,panic_abort -Z build-std-features=optimize_for_size "$@"
    cp "$out/$target/release/$package" "$out/$package"
done
