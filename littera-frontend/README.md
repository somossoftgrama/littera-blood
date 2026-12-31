# littera-frontend

Thin Rust frontend over the Blood terminal core ([`../littera-vt`](../littera-vt)).

## Division of labour

- **Blood** (`littera-vt`): parser, cell grid, terminal state. Compiled to a
  static library and linked in through `build.rs`.
- **Rust** (this crate): the embedding layer. It creates the terminal handle,
  feeds bytes into it, pulls a flat snapshot of the visible cells and draws
  them.

## ABI

| Symbol | Signature | Notes |
| --- | --- | --- |
| `littera_vt_new` | `(rows: u64, cols: u64) -> u64` | Returns a handle, `0` on failure |
| `littera_vt_feed` | `(handle: u64, bytes: *const u8, bytes_len: u64, len: u64) -> ()` | `[u8]` arrives as `(ptr, size_t)`; `len` follows it |
| `littera_vt_snapshot` | `(handle: u64, out: *mut u8, out_len: u64) -> u64` | Writes 16-byte cells, returns the cell count |
| `littera_vt_free` | `(handle: u64)` | Releases the terminal |

Cell layout (little endian, 16 bytes): `ch: u32 | fg: u32 | bg: u32 | flags: u16 | pad: u16`.

A foreign thread must register with the Blood runtime before the first call:
`blood_thread_enter()`, and `blood_thread_leave()` before it exits (see
`Runtime` in `src/lib.rs`).

## Build and run

```bash
# Build the Blood core first (from ../littera-vt)
blood build littera_vt.littera_vt_new --emit staticlib -o liblittera_vt.a

# Then the frontend
cargo test
cargo run -- /tmp/littera-blood.png
```

`cargo run -- --window [shell]` opens a live window: winit event loop, wgpu
surface, `portable-pty` feeding the Blood terminal, keyboard input forwarded
back to the shell.

`cargo run` draws the grid snapshot with the wgpu pipeline (`src/gpu.rs`:
atlas of glyphs, one textured quad per background cell and per glyph) and
writes a PNG. If no GPU adapter is available it falls back to the CPU
renderer (`src/render.rs`, cosmic-text shaping plus swash rasterization).

`src/gpu.rs` currently renders to an offscreen texture; wiring the same
pipeline to a `wgpu::Surface` is the next step for a live window.

## Fonts

The renderer resolves the monospace family per platform, like the rust build:
Cascadia Mono / Cascadia Code / Consolas on Windows, Menlo / Monaco / SF Mono
on macOS (SF Mono is loaded from the Terminal.app bundle when present), and
DejaVu Sans Mono / Liberation Mono / Ubuntu Mono on Linux. An empty family name
means "pick the platform default".

## Tabs and shortcuts

| Action | macOS | Linux / Windows |
|---|---|---|
| New tab | Cmd+T | Ctrl+Shift+T |
| Close tab | Cmd+W | Ctrl+Shift+W |
| Next tab | Ctrl+Tab, Cmd+Shift+], Ctrl+PageDown | Ctrl+Tab, Ctrl+PageDown |
| Previous tab | Ctrl+Shift+Tab, Cmd+Shift+[, Ctrl+PageUp | Ctrl+Shift+Tab, Ctrl+PageUp |
| Rename tab | F2 | F2 |
| Quit | Cmd+Q | Ctrl+Shift+Q |
| Copy selection | Cmd+C | Ctrl+Shift+C, Ctrl+Insert |
| Paste | Cmd+V | Ctrl+V, Ctrl+Shift+V, Shift+Insert |
| Zoom in / out / reset | Cmd+=, Cmd+-, Cmd+0 | Ctrl+= or Ctrl++, Ctrl+-, Ctrl+0 |
| Scroll one page | Shift+PageUp / Shift+PageDown | Shift+PageUp / Shift+PageDown |
| Scroll half a page | Ctrl+Shift+PageUp / PageDown | Ctrl+Shift+PageUp / PageDown |
| Scroll to top / bottom | Ctrl+Shift+Home / End | Ctrl+Shift+Home / End |
| Clear scrollback | Ctrl+Shift+K | Ctrl+Shift+K |
| Fullscreen | F11 | F11 |
| Move tab left / right | Ctrl+Shift+Alt+Left / Right | Ctrl+Shift+Alt+Left / Right |
| Search scrollback | Cmd+F / Ctrl+Shift+F | Ctrl+Shift+F (next) / Ctrl+Shift+B (previous) |
| Hints (open URLs, copy paths) | Ctrl+Shift+O | Ctrl+Shift+O |
| Vi mode | Ctrl+Shift+Space | Ctrl+Shift+Space |

The config file is watched: editing it applies the new font, colours, padding,
cursor and scrollback without restarting.

Search, rename, hint, vi and paste prompts are drawn in a footer line over the
bottom row, so the window title stays the shell's own title.

Bells (`\a`) and OSC 9/777 notifications follow the `[bell]` table: an optional
command runs (rate limited, with `LITTERA_NOTIFY` for notifications) and
`duration_ms` flashes the background with `bell.color`. Multiline pastes go
through bracketed paste when the program enabled `?2004h`, and otherwise ask
for confirmation first.

Vi mode moves a keyboard cursor over the screen and scrollback: `h j k l` move,
`w b e` skip words, `0 ^ $` go to the line edges, `gg` / `G` to the top and
bottom, `H M L` to the viewport, `u d` half a page, `v` and `V` start a
character or line selection, `y` copies and leaves, `o` opens the link under the
cursor, `/` and `?` start a search, and `q` or `Esc` leaves.

Clicking a tab switches to it and clicking its `x` closes it. Closing the window
or the last tab while a shell is still running asks for a second press within
three seconds.
