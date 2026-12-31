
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
