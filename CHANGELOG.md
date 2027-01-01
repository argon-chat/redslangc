# Changelog

## 0.12.1 (2027-01-01)

- Fix FXC error X8000 when `default.math`'s `atan2` or `fast_atan2` receives
  a negated argument, including through WGSL and HLSL.

## 0.12.0 (2027-01-01)

- `import default.math;` loads an embedded Slang module with `asin`, `acos`, `atan`,
  `atan2` and their `fast_*` variants for scalars and vectors of `half`, `float`
  and `double`. The fast variants allow fused multiply-add and preserve small
  angles at zero. Caller modules take precedence. The import cache
  tracks the module and reports it as an in-memory dependency.

## 0.11.0 (2026-12-28)

### Breaking changes

- Repeating an interface conformance on a struct or non-generic extension now produces
  error 56118 with both locations, even across imports and without `--declarations`.
  Slang handles conditional conformances on generic extensions.
- Declaration consumers can encounter five more values of `kind` — `enumCase`, `typeAlias`,
  `class`, `property` and `subscript`.
- A `generic` lists its inner declaration first in `children`. For a generic function this
  is the `func` with its signature and parameters. An interface method `X` with a body can
  also have a generated generic sibling named `X$defaultImpl`.

### Declaration reflection

- `--declarations` and `--serve` report qualified names, documentation, structured
  `returnType` and `typeInfo`, parameter directions, defaults and user attributes.
  The existing string-valued `type` remains available. Generic declarations expose
  `genericParameters` and `constraints`, including `where optional`.
- Definitions have an overload-aware `id`, direct `references` and a `fingerprint` of
  preprocessed tokens and transitive dependencies across loaded source modules.
  Types include all their loaded extensions to account for implicit dispatch.
  Cache compiled code with the compiler version, target, options, entry-point binding
  layout and binary module contents as separate inputs.
- Deep namespace trees retain their declarations in library, CLI and server responses.

### C++ target

- A kernel can take a `ParameterBlock<T>` of plain fixed-size data. The `parameterBlock`
  binding holds a pointer to the data. Unsupported nested resources produce a diagnostic
  naming the field and the reason.

## 0.10.3 (2026-12-24)

- The import cache of `redslangc --serve` keeps modules that compile with warnings and returns
  the warnings with their locations. One such module turned the cache off for every shader
  that imports it.
- When a diagnostic keeps a request from the cache, `reason` names it. Rust callers read it from
  `Compiler::uncached_diagnostic`.

## 0.10.2 (2026-12-24)

- `redslangc --serve` uses its import cache for requests with `declarations` or
  `dynamic-dispatch`. A dispatch site is still reported from source, with its location.
- Responses of `--serve` have a `cache` field: `hit`, `miss`, or `skipped` with the reason. Rust
  callers read the same from `Compiler::cache_use`.

## 0.10.1 (2026-12-24)

- `--declarations` lists what the files a module `__include`s declare, under that module and each
  with its own `file`. They were left out.

## 0.10.0 (2026-12-24)

- `redslangc --serve` answers many requests in one process. Each message in both directions is
  a 4-byte little-endian length and that many bytes of UTF-8 JSON: a `--request` object in, the
  usual output back. A request can name its `dxc`. A recompile of a small shader takes
  milliseconds instead of the third of a second a new process needs. Rust callers get the same
  cache with `Compiler::compile_cached`.
- The server keeps imported modules as checked IR, up to 32 MiB, and uses them only while every
  file and search result behind them is unchanged. It covers WGSL, and with
  `no-line-directives` also HLSL, Metal, GLSL, DXIL and DXBC.
- Every result lists `dependencies` (the files read), `missing` (the ones not found, with the
  line that asked) and `probed` (disk paths where a new file would take over an import).
- `--dynamic-dispatch warn|error` reports the places where Slang emits runtime dispatch,
  optionally only for modules with a `--dynamic-dispatch-prefix`.
- `--declarations` adds `visibility`, `interface` and `extension` entries and the
  `conformances` of structs and extensions. Reflection adds a namespace-qualified `fullName`
  beside `name`.
- `invariant` on a vertex shader's `SV_Position` output makes its depth match between passes on
  every target.
- C++ kernels inline the invocation into the group loop and read descriptors once per dispatch.
  A simple per-texel kernel runs 5 times faster with MSVC. A dispatch can now return 3, when a
  large parameter block could not be allocated.
- Two modules of one compile that declare the same name are an error naming both files. They
  used to share code silently or crash the compiler.
- An empty source, very deep expressions, `double` in WGSL and `Interlocked*` in WGSL give an
  error with a file and line. The one for `Interlocked*` names the `Atomic<T>` method to use.
- `__include` works in a module whose quoted name has a slash. A fragment shader written before
  the vertex shader it shares a nested struct with no longer crashes the WGSL target.
- A Mac without the Metal Toolchain gets one `unavailable` reason for `metallib` instead of an
  error per shader.

## 0.9.0 (2026-12-20)

- `-t cpp` and Rust's `Target::Cpp` compile compute kernels to standalone C++17 with
  Slang's CPU prelude included. Build one shared library with Zig and dispatch ranges of
  workgroups through the versioned C ABI. The `cpp` reflection object describes exported
  symbols, uniform layouts, buffer strides and 2D texture formats. The library also exports
  its reflection for load-time checks.
- Unsupported CPU resources and stages produce shader diagnostics with source locations.
  The Slang build is unchanged.

## 0.8.0 (2026-12-18)

- The `glsl` target takes a GLSL level as its profile: `glsl:es300` for WebGL 2 and OpenGL ES
  3.0, and `glsl:330`, `400`, `410`, `420`, `430`, `440`, `450` and `460` for desktop OpenGL.
  Plain `glsl` is still Vulkan GLSL 450. These levels cross-compile Slang's SPIR-V with
  SPIRV-Cross. Textures are combined with their samplers, bindings are removed and varyings
  are matched by name. The reflection's `glsl` object lists the names to bind and the
  texture and sampler behind each combined sampler. A feature the level lacks fails with a
  diagnostic naming both. Rust callers can use `Target::Glsl.with_profile("es300")` and
  `GlslLevel`.
- Every unknown `glsl` profile is rejected, including Slang names such as `glsl_330` that were
  accepted and ignored before. `glsl:es100` (WebGL 1) is not supported.
- `redslangc.exe` and `dxcompiler.dll` in the Windows archive are Authenticode-signed, with a
  build provenance attestation.

## 0.7.1 (2026-12-18)

- Slang 2026.23.1+redslang.f80d4448 uses WGSL `let` for immutable local values where possible,
  reducing the loads and stores naga emits in SPIR-V.

## 0.7.0 (2026-12-18)

- `dxil` and `dxbc` compile a single entry point from Slang through HLSL to shader model 6.0
  and 5.1 respectively. DXBC requires Windows. The Rust equivalents are `Target::Dxil` and
  `Target::Dxbc`.
- `reflections` and `--reflections FILE` provide layouts keyed by target name.
  `reflection` and `--reflection FILE` still give the first layout. Rust callers can use
  `Output::reflection(target)`.
- Slang 2026.23.1+redslang.5e247803 accepts `float4 : SV_ClipDistance` and emits clip
  arrays and indexed blend outputs for Metal and WGSL. Fragment outputs can be returned
  in nested structures or written through `out` parameters.

## 0.6.0 (2026-12-17)

- Regenerate checked-in DXIL when upgrading. The compiler identifier and shader hash change
  in every DXIL blob, even with unchanged shader source.
- All release archives include `dxcompiler` built from DirectXShaderCompiler v1.9.2609 source
  with its built-in validator and source license notices. Microsoft's prebuilt binaries and
  `LICENSE-MS.txt` have been removed.
- DXIL is available on Linux arm64 and macOS arm64. On Linux x86_64 the DXIL glibc requirement
  drops from 2.38 to 2.35, matching Linux arm64.
- Intel macOS is no longer supported. Windows arm64 source builds no longer download DXC.
  Supply a local `dxcompiler.dll` or set `REDSLANG_DXC_DIR=none` to skip DXC.

## 0.5.0 (2026-12-09)

- `--declarations` (`declarations` in a request) adds what every loaded module declares: each
  declaration's kind, name, file, line and column, user-defined attributes with their evaluated
  arguments, a variable's type through aliases and a function's parameters.
  `--interface NAME` (`interface`) lists the named interfaces each struct implements.
  `Request::declarations` and `Request::interface` ask for the same, and `Output::declarations`
  holds it.
- `Error::Compile` is a struct variant, `{ diagnostics, declarations }`: a compile that fails
  after its modules load keeps their declarations, and the JSON output of a failed request
  carries them.
- A Slang patch (`patches/slang/0003-…`) makes a name a module gives a built-in attribute with
  `attribute_syntax` stand for it per target: one name can be a built-in attribute on functions
  and a user-defined one on structs. `WGSLFormatAttribute` and `[wgsl_format]` take WGSL's texel
  format names (`rgba8unorm`), so a module can name `[format]` in WGSL's spelling.
- A read-write storage texture in a format WGSL only reads or writes is refused at its
  declaration, naming the format (E56106 named no file).
- Slang's reflection JSON says `"shadow": true` for a depth texture.
- The prebuilt Slang release is named after the patch set,
  `slang-v2026.23.1-<hash of the patches>`, so older redslang versions keep the archives they pin.

## 0.4.0 (2026-12-09)

- `--wgsl-reflection` (`wgsl-reflection` in a request) adds what naga reads of the WGSL target:
  struct layouts by WGSL's rules, globals with their sizes, each entry point's inputs, outputs,
  bindings and workgroup memory, and the textures sampled with each sampler, followed through
  function arguments. `redslang::codegen::reflect_wgsl` returns the same.

## 0.3.1 (2026-12-08)

- `codegen` takes a `shader-model` for the DXIL blobs, `6.0` to `6.9`, or `5.1` for DXBC that
  FXC compiles on Windows; wgpu's DXIL passthrough runs both. The tests compare the 6.5 and the
  5.1 blobs with wgpu-hal's own HLSL and output, as for 6.0.

## 0.3.0 (2026-12-08)

- Slang 2026.23.1, with patches (`patches/slang`, applied by `scripts/build-slang.sh`) that let
  its WGSL backend write what naga 31 accepts: `acceleration_structure` and `ray_query` types,
  `RayQuery` methods and `TraceRayInline` as naga's ray query builtins, and the
  `enable wgpu_ray_query;` and `enable wgpu_binding_array;` directives naga needs. The version
  reads `2026.23.1+redslang.<hash of the patches>` (`redslangc --version`, `slang_version()`
  and the archives' `VERSION`).
- `wgpu_*` directives are naga's own and Tint rejects them: every shader that uses an array of
  textures or samplers now gets `enable wgpu_binding_array;`, and one that uses a ray query
  `enable wgpu_ray_query;`, so such WGSL is for naga only.
- A `RayQuery` must be a local variable: functions that take one are inlined, and one kept in a
  struct, in an array or at module scope is refused (E56111).
- Arrays of acceleration structures are refused (E56110): naga 31.0.1 panics validating a
  non-constant index into a `binding_array<acceleration_structure>`. Arrays of constant
  buffers stay one uniform buffer holding an array, as before.
- Slang 2026.23 refuses `SampleCmp` and `GatherCmp` on a non-depth texture for WGSL with a
  static assertion in its core module; the diagnostic keeps the assertion's text.
- WGSL output changes with the new Slang: `loop` instead of `for(;;)`, parenthesised
  comparisons, `const` instead of `var<private>` for constant arrays, and other float literal
  spellings.
- A rebuilt Slang in `REDSLANG_SLANG_DIR` relinks the crates that use it.

## 0.2.0 (2026-12-06)

- `redslang::codegen` (cargo feature `codegen`) and the `codegen` request key build SPIR-V,
  DXIL and metallib per entry point from WGSL, with the naga 31.0.1 options and binding maps
  wgpu-hal 31.0.1 uses, for wgpu's passthrough shader modules. The output echoes the layout
  with its hash, and names the naga version, the binding scheme and the fixed targets (SPIR-V
  1.0, or 1.3 with subgroups; shader model 6.0; MSL 2.4 for macOS 12).
- DX12 vertex blobs per fragment input set and Metal vertex blobs per vertex buffer layout;
  blobs a backend cannot build are listed with a reason instead of failing the request.
- `redslangc --codegen FILE` reads the `codegen` object from a file, and `--dxc PATH` (or
  `REDSLANG_DXC`) names the `dxcompiler` library to use.
- DXC v1.9.2609 from Microsoft's release is downloaded at build time for Windows x86_64 and
  arm64 and Linux x86_64 and loaded at run time; the Windows and Linux x86_64 release archives
  carry `dxcompiler` and its licenses. Microsoft's `libdxcompiler.so` needs glibc 2.38 or
  newer, so on older Linux systems DXIL is unavailable. `REDSLANG_DXC_DIR=none` builds without
  DXC, and a failed download only warns.
- The minimum Rust version is 1.87, as naga 31 needs.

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
