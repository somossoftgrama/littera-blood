# Littera Blood 0.1.0

First release of the terminal with the core written in Blood and the window,
renderer and PTY kept in Rust. Same behaviour as Littera 0.2.1 on the platforms
the Blood toolchain can build today.

## Downloads

| Platform | Asset |
|---|---|
| Linux x86_64 | `littera-blood-0.1.0-x86_64-unknown-linux-gnu.tar.gz` |
| Linux arm64 | `littera-blood-0.1.0-aarch64-unknown-linux-gnu.tar.gz` |
| macOS Apple Silicon | `littera-blood-0.1.0-arm64-apple-darwin.dmg` |
| Checksums | `SHA256SUMS` |

Each Linux tarball holds the `littera` binary and the README. The macOS disk
image holds `Littera Blood.app` with its icon, signed ad-hoc, so the first
launch needs right click > Open.

Run it with `./littera --window`, or just open the app on macOS. It reads the
same `config.toml` as the Rust build (`~/.config/littera/config.toml`,
`$LITTERA_CONFIG`, `~/Library/Application Support/littera/config.toml`).

## What is in it

- Blood core: VT parser (CSI, OSC, SGR 16/256/truecolor, OSC 4/8/52, mouse
  modes 1000/1002/1003/1006/1015, bracketed paste 2004), scrollback, alternate
  screen, scroll regions, wide and zero-width characters, UTF-8 with
  replacement, bell counter, OSC 9/777 notifications, 79 tests.
- Rust frontend: winit window and wgpu renderer (Vulkan, Metal, DX12), PTY per
  tab, tabs with a clickable bar, rename and exit confirmation, selection with
  drag, double click word and triple click line, copy and paste (including
  bracketed paste and multiline confirmation), scrollback search with
  highlight, hints for URLs and paths, vi mode, footer status line, bell and
  notifications, config hot reload, window and bundle icon, 85 tests.
- Shared with the Rust build: shortcuts, theme and config schema, footer
  layout, palette, cursor and selection behaviour.

## Not included

- Windows x86_64 and macOS x86_64: the Blood 0.0.23 toolchain ships no Windows
  compiler and its `--emit staticlib` accepts Linux ELF and Apple arm64 only.
  The Rust build covers both (Littera 0.2.1 universal DMG and Windows zip).
- Optional extras not ported yet: window opacity, Windows 11 backdrop, dropping
  files to paste their path. Kitty graphics and Sixel are not in the Rust build
  either.

## Verified before tagging

- Blood: `blood check` clean, 79 tests passing.
- Rust: 85 tests passing, no warnings,
  `cargo fmt --check` clean.
- CI green on this commit for the five jobs: blood tests, rust tests and
  package for linux-x64, linux-arm64 and macos-arm64.
- The packaged arm64 binary from this release was extracted and run: it draws
  the icon and starts the window.
