# littera-vt (Blood)

High-performance, zero-allocation ANSI/VT100 terminal parser written in the [Blood](https://github.com/anomalyco/blood) systems programming language.

This package is the first phase of porting the core engine of [littera](https://github.com/somossoftgrama/littera) to Blood.

## Features

- **Zero-allocation state machine**: Processes raw terminal bytes with minimal memory overhead.
- **Strict ownership**: Built with Blood's ownership model to guarantee memory safety without a garbage collector.
- **Property-tested**: Uses Blood's built-in `std.Tape` fuzzing engine to verify state transitions against malformed or malicious byte streams.

## Development

Requires the Blood compiler (`blood` >= 0.0.23) and Clang 16+.

```bash
# Check syntax and ownership
blood check

# Run tests
blood test

# Run statistical benchmarks
blood bench
```
