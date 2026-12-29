# Ideas

Nothing here is built. Estimates are guesses until measured.

## Feature set builder

The user picks what they need and gets a client specialized for them. If they do not want calls, their build has no call code.

### Variants

1. **Cargo features, for developers.** `cargo build` with `calls`, `status`, `media` and so on as features.
2. **Prebuilt pieces, linked on the user's machine.** No compiler: only a linker (`rust-lld` is about 12 MB). It can leave features out and also order functions by how the user actually uses the app.
3. **Compiler on the user's machine.** Builds from source. `librustc_driver` plus LLVM is about 360 MB, a whole nightly toolchain about 1.8 GB. An optional download, not something to embed in the binary.
4. **A binary that adapts at runtime.** Switches in the app turn features off. Reordering its own code would turn the binary into a linker.
5. **Compiler in the browser.** There are experiments running `rustc` on WebAssembly, none tried here. SQLite and `ring` also need a C compiler. A practical variation is a web page with checkboxes that starts a GitHub Actions build and hands back the binary.
6. **Desktop builder kit.** A friendly interface: tick the options, it downloads the pieces or the compiler, builds and installs.

### What to expect

- **Resident memory:** close to nothing from removing features. Code that never runs is never loaded, and the minimal engine now loads it 4 KiB at a time. Calls already live in a separate program, `zapzap-call`, which only runs during a call.
- **Disk:** removing features does shrink the download.
- **Language data:** the app does not use ICU, and the baked font already holds only ASCII and Brazilian Portuguese.
- **Profile-guided function order:** the part that may save memory, by packing the functions a user runs into the same pages. Not measured.
- **Trade-offs:** splitting into linkable pieces gives up some whole-program optimization. A binary built on the user's machine carries no official signature, so the builder has to verify what it downloads.

### Order to try

1. Cargo features, and measure what each one saves.
2. Function order from a profile of the sync benchmark (`bench` feature of `zapzap-lite`).
3. Switches in the app.
4. The web page backed by GitHub Actions.
5. The builder kit, only if the numbers justify it.

The compiler in the browser is a weekend toy.

### Related work

- [Razor: post-deployment software debloating](https://www.usenix.org/conference/usenixsecurity19/presentation/qian)
- [Piece-wise compilation and loading](https://usenix.org/conference/usenixsecurity18/presentation/quach)
- [Function layout for mobile apps](https://arxiv.org/abs/2211.09285)
- [Unikraft](https://usenix.org/sites/default/files/unikraft.pdf)
