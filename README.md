**Required packages (on Debian/Ubuntu) include**: 

`build-essential` `llvm-22` `llvm-22-dev` `clang-22` `libclang-cpp22`
`libclang-22-dev` `libclang-cpp22-dev`

## Testing

`cargo run -p wast2c-jit` runs `.wast` files and reports their outcomes.

`git submodule update --init` will set up the testsuite submodule.

Pass a file or directory with `cargo run -p wast2c-jit -- path/to/*`. 

## Runtime traps

If Wasm code traps, the exported function called throws `w2cc::trap_error`:

```cpp
try {
  instance.run();
} catch (const w2cc::trap_error& e) {
  // e.what() is "out of bounds memory access"
}
```

Compile generated code as C++23 with exceptions and `-fasynchronous-unwind-tables` (already done in jit). 

Out-of-bounds memory accesses use guard pages on 64-bit x86 POSIX hosts and
macOS arm64. Other targets use bounds checks. The signal handler returns into a throw bridge, so a guard-page trap reaches the caller as a C++ exception.
Guard mode reserves memory and keeps unused loads from being optimized away, and C++ runtime throws after the signal handler returns to allow host destructors to run.

## Test suite

The WebAssembly 1.0 tests come from the WebAssembly/testsuite repository
pinned to the first commit after the release of WebAssembly 1.0 from
December 5th, 2019.
