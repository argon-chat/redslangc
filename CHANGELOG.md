# Changelog

## 0.1.2 (2026-11-30)

- Prebuilt Slang and release binaries for Linux arm64 (`aarch64-unknown-linux-gnu`), built
  against the same glibc as the x86_64 ones.

## 0.1.1 (2026-11-15)

- `redslangc --import NAME=FILE` and `--file PATH=FILE` serve modules and include files from
  other files under the names the source uses, without a search path.
- `redslangc --request FILE` (or `-` for stdin) reads the source, its modules and files and the
  compile options as one JSON object.
- In-memory modules and files keep their own name in `#line` directives and diagnostics
  (`sk.slang`, not `effects/sk.slang` when imported from `effects/glow.slang`).
- `redslangc` exits with 2, not 3, when `-o` gets several targets or a target is repeated.
- Prebuilt Slang and release binaries for macOS x86_64.

## 0.1.0 (2026-11-15)

First release.

- `redslang`: compile one Slang source to HLSL, WGSL, Metal, SPIR-V and GLSL in one call, with
  reflection JSON per target and diagnostics parsed into items.
- Sources, `import`ed modules and `#include`d files can come from memory.
- `#line` directives and diagnostics use a source name you choose instead of a file path.
- Reflection JSON is repaired where Slang 2026.12 copies C escapes such as `\'` into it.
- Matrix layout is explicit and defaults to row-major.
- `redslangc`: reads a file or stdin, prints JSON or writes files, distinct exit codes for shader
  errors and tool errors.
- Slang 2026.12 is linked statically from prebuilt archives checked by sha256.
