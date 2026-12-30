# littera-pty (Blood)

Cross-platform pseudoterminal (PTY) implementation written in the [Blood](https://github.com/anomalyco/blood) systems programming language.

This package provides the backend for spawning and communicating with shell processes in [littera-blood](https://github.com/somossoftgrama/littera-blood).

## Platforms

- **Linux & macOS:** Uses POSIX `posix_openpt`, `fork`, and `exec`.
- **Windows:** Uses the ConPTY API (`CreatePseudoConsole`).

## Development

Requires the Blood compiler (`blood` >= 0.0.23) and Clang 16+.

```bash
# Check syntax and ownership
blood check

# Run tests
blood test
```
