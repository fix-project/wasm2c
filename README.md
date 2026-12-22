**Required packages (on Debian/Ubuntu) include**: 

`build-essential` `llvm-22` `llvm-22-dev` `clang-22` `libclang-cpp22`
`libclang-22-dev` `libclang-cpp22-dev`

## Memory modes

`wasm2c`, `wast2c`, and `wast2c-jit` require `--memory-mode`:

- `bounds`: checks every access in software and traps if it is out of bounds.
- `guard`: relies on guard pages to trap instead of explicit checks. Most performant option, but not fully compliant with the WebAssembly spec: the compiler may optimize out an out-of-bounds load whose value is unused, so it won't trap, and may reorder memory operations, so memory or globals may not match the spec exactly when a trap happens.
- `strict-guard`: also relies on guard pages, with every out-of-bounds access trapping in conformance to the spec.

The guard modes reserve 8 GiB of address space per memory and support Linux and macOS on x86-64 and arm64.

Compile the generated C++ with `-Isrc/runtime` and link `wasm-rt-impl.cc`. Guard modes also need `wasm-rt-guard-impl.cc` and `-fasynchronous-unwind-tables`.

To customize the runtime, keep the declarations in `wasm-rt.hh` and link your own implementation of the functions in `wasm-rt-impl.cc`. The header defines the templates that depend on the generated module's types, including loads, stores, and indirect calls.

## Recursion

The default runtime gives each thread a budget of 1024 × 64 units across
all module instances. Each active Wasm call uses 64 units, plus one for
every parameter and local. Exceeding the budget throws `w2c::runtime::stack_exhaustion`. Budget values can be modified in `wasm-rt-impl.cc`.

## Imports

Imports need no extra flags. By default, an import from `"foo"` generates
`#include "foo.hh"` and expects the class `w2c::module_foo`. If the headers
have different names, put `--import-header` after the filenames and list
one or more `MODULE=HEADER` pairs.

```sh
wasm2c app.wasm app.hh app.cc --memory-mode bounds --import-header foo=new_foo.hh bar=new_bar.hh
```

This changes only the includes. Pass one instance per imported module to
the constructor in order of first appearance. Keep those instances alive
while the importing module uses them.

### Header filenames

For split output headers and import overrides, only ASCII letters, digits,
spaces, `.`, `_`, `-` and `%` are supported in filenames. Use single `/`
separators in override paths.

## Testing

`cargo run -p wast2c-jit` runs `.wast` files and reports their outcomes.

`git submodule update --init` will set up the testsuite submodule.

Pass a memory mode and a file or directory with
`cargo run -p wast2c-jit -- tests/* --memory-mode bounds`.

## Test suite

The WebAssembly 1.0 tests come from the WebAssembly/testsuite repository
pinned to the first commit after the release of WebAssembly 1.0 from
December 5th, 2019.

## Compiler Flags

Compile with `-fno-finite-loops` (Clang/GCC). Unlike WebAssembly, C++23 considers infinite loops without side effects undefined behavior, and optimizer may change program behavior by assuming the loops terminate.
