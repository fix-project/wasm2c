**Required packages (on Debian/Ubuntu) include**: 

`build-essential` `llvm-22` `llvm-22-dev` `clang-22` `libclang-cpp22`
`libclang-22-dev` `libclang-cpp22-dev`

## Memory modes

`wasm2c`, `wast2c`, and `wast2c-jit` require `--memory-mode`:

- `bounds`: checks every access in software and traps if it is out of bounds.
- `guard`: relies on guard pages to trap instead of explicit checks. Most performant option, but not fully compliant with the WebAssembly spec: the compiler may optimize out an out-of-bounds load whose value is unused, so it won't trap, and may reorder memory operations, so memory or globals may not match the spec exactly when a trap happens.
- `strict-guard`: also relies on guard pages, with every out-of-bounds access trapping in conformance to the spec.

The guard modes reserve 8 GiB of address space per memory and support Linux and macOS on x86-64 and arm64.

The generated code includes its runtime files from `src/runtime`, so compile it with that directory on the include path and link `wasm-rt-impl.cc`. Guard modes also need `wasm-rt-guard-impl.cc`, and the generated code must be compiled with `-fasynchronous-unwind-tables`.

## Testing

`cargo run -p wast2c-jit` runs `.wast` files and reports their outcomes.

`git submodule update --init` will set up the testsuite submodule.

Pass a memory mode and a file or directory with
`cargo run -p wast2c-jit -- --memory-mode bounds path/to/*`.

## Test suite

The WebAssembly 1.0 tests come from the WebAssembly/testsuite repository
pinned to the first commit after the release of WebAssembly 1.0 from
December 5th, 2019.
