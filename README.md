# littera on Blood

A port of [Littera](https://github.com/somossoftgrama/littera) where the
terminal core is written in [Blood](https://github.com/anomalyco/blood) and the
window, renderer and shell plumbing stay in Rust.

```
littera-vt/        Blood package: parser, grid, terminal state machine, C ABI
littera-frontend/  Rust crate: winit window, wgpu renderer, PTY, config
scripts/           build-core.sh, package-linux.sh, package-macos.sh
.github/workflows  CI: blood tests, rust tests, packaging for three targets
```

## Build and test

```sh
# Blood core
cd littera-vt
blood check
blood test
blood build littera_vt.littera_vt_new --release --emit staticlib --target linux-x64 -o ../dist/core/linux-x64/liblittera_vt.a

# Rust frontend against the built core
cd ../littera-frontend
LITTERA_VT_DIR=$PWD/../dist/core/linux-x64 cargo test
LITTERA_VT_DIR=$PWD/../dist/core/linux-x64 cargo run -- --window
```

`cargo test` links the static library from `../littera-vt` by default; set
`LITTERA_VT_DIR` when the archive lives somewhere else. Rebuild the Blood
archive after changing the core, or the host tests run against stale code.

## Features

- Blood core: VT parser (CSI, OSC, SGR with 256 colours and truecolor, OSC 4/8/52,
  mouse modes, bracketed paste), scrollback, alternate screen, wide and
  zero-width characters, UTF-8.
- Rust frontend: winit window + wgpu renderer (Vulkan / Metal / DX12), PTY per
  tab, tabs with a tab bar, selection, copy and paste, search, hints, vi mode,
  config.toml shared with the Rust build (hot reload), bell and notifications,
  footer status line, OSC 8 links, mouse reporting, per-platform fonts.

## Platform support

Continuous integration builds and packages the core + frontend for:

| Target | Status |
|---|---|
| Linux x86_64 | tested and packaged (`littera-blood-<version>-x86_64-unknown-linux-gnu.tar.gz`) |
| Linux arm64 | tested and packaged (`littera-blood-<version>-aarch64-unknown-linux-gnu.tar.gz`) |
| macOS arm64 | tested and packaged (`littera-blood-<version>-arm64-apple-darwin.dmg`) |
| Windows x86_64 | blocked by the Blood toolchain: 0.0.23 ships no Windows toolchain, and `--emit staticlib` supports Linux ELF and arm64 Apple only |
| macOS x86_64 | blocked by the Blood toolchain: `--emit staticlib` refuses `macos-x64` |

When Blood adds a Windows toolchain and an x86_64 Apple staticlib, the matrix in
`.github/workflows/ci.yml` gets those two entries and the packaging scripts pick
them up with no code changes.
