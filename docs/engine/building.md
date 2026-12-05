# Building Aired

Written 2026-12-05 (Task 13 of the engine plan).

## Build from the `aired/` directory

Run every `cargo` command from `aired/` (or a directory below it):

```bash
cd aired
cargo build --workspace
cargo test --workspace
```

Cargo reads `aired/.cargo/config.toml` only when it runs from there. That file tells
`audiopus_sys` (Opus decoding in `aired-media`) to skip pkg-config and to build and statically
link the libopus 1.3.1 it vendors, so every machine decodes Opus with the same library and
nothing has to be installed. Its values are set with `force = true`, so they win over the same
variables in your environment.

`aired-media`'s build script stops the build, with the reason, when:

- `LIBOPUS_NO_PKG` or `LIBOPUS_STATIC` is missing (cargo was run from outside `aired/`, for
  example with `--manifest-path` from another directory); or
- `LIBOPUS_LIB_DIR` or `OPUS_LIB_DIR` is set (`audiopus_sys` would link the libopus in that
  directory instead of its own; cargo cannot unset a variable, so unset it yourself).

The test `opus::tests::the_vendored_libopus_is_linked` checks that the vendored libopus is the
one linked. The vendored source is libopus 1.3.1, but it ships without the `package_version`
file or git history its CMake build takes the version from, so it reports itself as
`libopus unknown`; every packaged libopus reports its real version (`libopus 1.5.2`, say).

## Prerequisites

- **Rust 1.87 or newer** (the workspace's `rust-version`), installed with rustup.
- **A C compiler** (gcc or clang on Linux and macOS) and **CMake** (3.5 or newer; CMake 4
  works because the config sets `CMAKE_POLICY_VERSION_MINIMUM`): `audiopus_sys` builds the
  vendored libopus from source with them.
- **On native Windows:** the Microsoft C++ build tools (Visual Studio Build Tools, "Desktop
  development with C++"), which give both the MSVC compiler the Rust toolchain links with and
  the compiler CMake builds libopus with, plus CMake (the build tools include one).

No system libopus, pkg-config or other audio library is needed.

## Cross-building for Windows from Linux

The Windows build is checked from Linux with cargo-zigbuild and the GNU target:

```bash
cargo zigbuild --workspace --all-targets --target x86_64-pc-windows-gnu
```

CMake then builds libopus with zig's C compiler.
