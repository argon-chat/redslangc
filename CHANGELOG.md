# Changelog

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
