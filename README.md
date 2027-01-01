# redslangc

[![ci](https://github.com/argon-chat/redslangc/actions/workflows/ci.yml/badge.svg)](https://github.com/argon-chat/redslangc/actions/workflows/ci.yml)

redslangc compiles [Slang](https://github.com/shader-slang/slang) shaders with Slang linked into
the program, either from Rust (the `redslang` crate) or from the command line (`redslangc`). One
call turns one source into HLSL, WGSL, Metal, SPIR-V, GLSL, DXIL, DXBC and C++, with reflection
for each target and parsed diagnostics.

It exists because the `slangc` command line is hard to drive from build tools: it only reads and
writes real files, concurrent runs race on their outputs, it mishandles non-ASCII paths, it writes
the absolute input path into every `#line` directive, and its `-reflection-json` emits invalid
JSON when an attribute string contains `\'`. Here sources and imported modules can come from
memory, output goes to stdout or to files you name, `#line` uses a name you choose, and the
reflection JSON is repaired.

## Install

```
cargo install --locked redslangc
```

or download a binary from the [releases](https://github.com/argon-chat/redslangc/releases)
(Windows x86_64, Linux x86_64 and arm64, macOS arm64). Each archive includes
the `dxcompiler` shared library beside `redslangc` for [backend code](#backend-code). Keep both
files together. Linux requires glibc 2.35 or newer and macOS requires version 11 or newer.
On Windows, `redslangc.exe` and `dxcompiler.dll` are Authenticode-signed; check the provenance of
either with `gh attestation verify redslangc.exe --repo argon-chat/redslangc --signer-repo argon-chat/sign-action`.

Building needs a C++17 compiler for the small shim between Rust and Slang's C++ API. The first
build downloads a prebuilt static Slang (see [Slang](#slang)). A release build such as
`cargo install` looks for `dxcompiler` only beside the program or where `--dxc` or
`REDSLANG_DXC` points; copy it from `$CARGO_HOME/redslang/dxc-*` next to `redslangc` to get DXIL.

## Command line

```
# JSON on stdout: {"ok", "hlsl", "wgsl", "reflection", "reflections", "diagnostics", "messages"}
redslangc effects/glow.slang -I shaders/modules -t hlsl:sm_5_0 -t wgsl

# stdin works too
redslangc -t wgsl --module glow < effects/glow.slang

# files instead of JSON: build/glow.hlsl, build/glow.wgsl, build/glow.metal
redslangc effects/glow.slang -t hlsl -t wgsl -t metal --out-dir build --reflection build/glow.json

# On Windows, compile one vertex stage to both D3D formats and save both layouts
redslangc scene.slang -e vs -t dxil -t dxbc --out-dir build --reflections build/layouts.json

# `import sk;` and `#include "shared/consts.h"` answered by these files, no search path needed
redslangc effects/glow.slang --import sk=engine/prelude.slang --file shared/consts.h=gen/consts.h

# the whole request as JSON on stdin
echo '{"source": "import sk; ...", "import": {"sk": "module sk; ..."}, "target": ["wgsl"]}' \
  | redslangc --request -
```

`--import` and `--file` serve a file under the name the source asks for, and `#line` directives
and diagnostics use that name. With `--request`, the source, its modules and files and the
compile options come as one JSON object whose keys are the long option names, so a build tool
needs no temporary files. `-o`, `--out-dir`, `--reflection` and `--reflections` stay on the command line.

In the JSON output each `--target` gets a key holding its code. SPIR-V, DXIL and DXBC are
base64 strings in JSON and raw bytes in output files. `reflections` maps each target name
to its layout. `reflection` still describes the first target. `--no-reflection` makes both
keys null. `diagnostics` holds the compiler text and `messages` the same diagnostics parsed
into `severity`, `file`, `line`, `column`, `code` and `message`.

In both `reflection` and `reflections`, named types keep their short `name` and add a
namespace-qualified `fullName`. For example, `orbit.sim.Particle` has `"name": "Particle"`
and `"fullName": "orbit.sim.Particle"`. This includes nested fields, a constant buffer's
`elementType` and a structured buffer's `resultType`.

Use `--dynamic-dispatch warn` to see where Slang emits runtime dispatch, or
`--dynamic-dispatch error` to reject it. The default is `off`. Repeat
`--dynamic-dispatch-prefix app.` to limit reports to modules whose declared names start
with any listed prefix. The equivalent request keys are `"dynamic-dispatch":"error"` and
`"dynamic-dispatch-prefix":["app.","lib."]`. The reports include the file, line and column.
`--warnings-as-errors` also promotes dispatch warnings.

Every shader result, including a failed compile, has three arrays for dependency tracking.
They are empty for standalone WGSL code generation.

- `dependencies` lists the files read besides the main source, sorted by name and path.
  An entry such as `{"name":"sk/math.slang","path":null}` uses the requested file name
  with forward slashes. Files supplied in memory have a null path. A disk file has an
  absolute path, with the search root omitted from its name.
- `missing` lists unresolved files, for example
  `{"name":"shared.h","kind":"#include","file":"shader.slang","line":3}`.
  The kind is `import`, `__include` or `#include`. Lines start at one.
- `probed` lists absolute paths of failed disk lookups, excluding `.slang-module` probes.
  Watch these for higher-priority files that could change resolution.

The exit status is 0 on success, 1 when the shader has errors (the JSON still says why), 2 for
bad arguments and 3 for everything else. `redslangc --help` lists every option; the matrix layout
defaults to row-major and can be changed with `--matrix-layout column-major`.

### Persistent mode

Run `redslangc --serve` on its own. Send the same JSON objects as `--request` on stdin.
In both directions each frame starts with a four-byte unsigned little-endian length and
contains exactly that many bytes of UTF-8 JSON. Read one response from stdout per request.
The optional `"dxc"` string selects the DXC library or directory for that request, overriding
`--dxc` when using `--request`. Each compile has its own Slang session in a shared global session.

The server keeps imported modules as Slang IR and evicts the least recently used import
graphs to stay within 32 MiB of data and 4,096 file and probe records. Edits to function
bodies can reuse imports. Import order matters because the first file loaded under a name
can determine what later modules import. Each graph tracks that order, its input files and
failed searches on disk. Editing an include or creating a higher-priority file invalidates
the graph. Main sources with `#define`, `#include` or line continuations and requests with
non-numeric macro values use source compilation to avoid missing macro-generated imports.

WGSL can use the cache by default. To cache combinations of HLSL, WGSL, Metal, GLSL,
DXIL and DXBC, use `--no-line-directives` (`"no-line-directives":true`). `declarations` are kept
with the IR, except when the request names an `interface`. Debug information uses source.
Warnings about imported modules are kept too. The compiler also falls back to source for
diagnostics that need locations: warnings about the main source, those of code generation and
every dynamic dispatch site, even one outside `dynamic-dispatch-prefix`.

Each compile response says what the cache did in `cache`: `{"state":"hit","reason":null}` when
every import came from it, `miss` when the imports were compiled and kept, and `skipped` with the
`reason` when they were compiled and not kept. When a diagnostic is the reason, it is named with
its file and line.

A shader error returns the usual JSON with `ok: false`. Bad requests and tool failures return
`{"ok":false,"error":{"code":2,"message":"..."}}` with exit code 2 or 3. Continue after a bad
request. A Slang exception ends the process after the error response. Restart on a nonzero exit
or incomplete response. Closing stdin between frames exits successfully. A partial frame is an error.

## Library

```rust
use redslang::{Compiler, Error, Request, Target};

let mut compiler = Compiler::new()?;
let request = Request::new("effects/glow.slang", source)
    .module("sk", prelude) // `import sk;` is served from memory
    .target(Target::Hlsl.with_profile("sm_5_0"))
    .target(Target::Wgsl);

match compiler.compile(&request) {
    Ok(output) => {
        let hlsl = output.get(Target::Hlsl).unwrap().text().unwrap();
        let reflection = output.reflection(Target::Wgsl);
    }
    Err(Error::Compile { diagnostics, .. }) => {
        for d in &diagnostics.items {
            eprintln!("{:?}:{:?}: {}", d.file, d.line, d.message);
        }
    }
    Err(other) => return Err(other.into()),
}
```

A `Compiler` owns a Slang global session. Creating one takes about 0.1 s; a compile then takes
10 to 20 ms per target. Slang global sessions are not thread-safe, so `Compiler` is `Send` but
not `Sync`: create one per thread. Every compile runs in its own Slang session, so modules never
leak from one request into the next.

Files added with `module` or `file` take precedence over a file with the same relative path in
any directory Slang searches, and are named by that path in `#line` directives and diagnostics;
everything else is read from disk through the search paths.

## Standard math

```slang
import default.math;

float arc = 2 * asin(min(length(a - b) * 0.5, 1));
half3 lobe = fast_acos(h);
```

In the importing file the four ordinary names take precedence over Slang's intrinsics.
Without the import the intrinsics keep their usual meaning. All eight functions take
`half`, `float` or `double` scalars and vectors, component by component. Use the same
type and width for both arguments of `atan2(y, x)`. Angles are in radians.
The compiler serves `default/math.slang` from memory (null dependency path) after
caller modules and search paths. It participates in the usual import cache.

The ordinary functions reduce the argument, evaluate an odd polynomial and
restore the quadrant. The half-angle formula for `acos` avoids cancellation near
1. For double square roots the module refines a float seed with two Newton
steps, including on DXBC and DXIL. The polynomial length and unrolled vector
width are compile-time choices. The scalar extensions and helpers are internal.

The `fast_*` functions allow fused multiply-add. `fast_asin` multiplies x by a
polynomial in √(1 − |x|) whose value at 1 is exactly 1. `fast_acos` multiplies
that square root by a polynomial in |x| and reflects the result for negative x.
Both use a single approximation across the interval. `fast_atan` and `fast_atan2`
use a shorter polynomial on the same reduced interval as the ordinary functions.
Both versions of `asin` and `atan` have exact zero and unit slope at the origin.

| Input | Result (also for `fast_*`) |
|---|---|
| `asin(-1), asin(0), asin(1)` | −π/2, 0, π/2 |
| `acos(-1), acos(0), acos(1)` | π, π/2, 0 |
| `asin`, `acos` outside [−1, 1], including infinities | NaN |
| `atan(0), atan(±1), atan(±∞)` | 0, approximately ±π/4, ±π/2 |
| `atan2(0, x)` | π for x < 0, otherwise 0, including the origin |
| `atan2(y, 0)` for y ≠ 0 | ±π/2 with the sign of y |
| `atan2` with one infinite argument | limiting angle on that axis, with the sign of y |
| `atan2(±∞, +∞), atan2(±∞, −∞)` | approximately ±π/4, ±3π/4 |
| Any NaN argument | NaN |

Both signs of zero select the same quadrant. These rules assume IEEE arithmetic
with NaNs and infinities. Fast math, flushing subnormals and targets that only
specify finite inputs can change exceptional results.

### Accuracy and cost

Largest observed absolute error in radians on the `cpp` target, with one input
that attains it. Each cell gives **error / test limit** followed by the argument
or the pair (y, x). Errors are rounded for display. The reference is the host's
binary64 math library, so the double column measures agreement with that library.

| Function | half | float | double |
|---|---|---|---|
| `asin` | 1.2111e−3 / 2e−3 (0.853515625) | 1.6569e−7 / 2e−7 (0.8713120818138123) | 2.2204e−16 / 6e−16 (−0.96875) |
| `acos` | 2.5117e−3 / 3e−3 (−0.51171875) | 3.0077e−7 / 4e−7 (−0.5365759134292603) | 8.8818e−16 / 1e−15 (−0.5108642578125) |
| `atan` | 1.3048e−3 / 2e−3 (1.66015625) | 1.6226e−7 / 2e−7 (1.8196109533309937) | 2.2204e−16 / 5e−16 (−1.0365683917499684) |
| `atan2` | 2.3959e−3 / 3e−3 (−0.640625, −0.734375) | 2.6852e−7 / 4e−7 (−1, −1.0911391973495483) | 4.4409e−16 / 1e−15 (−0.984375, −1) |
| `fast_asin` | 1.1179e−3 / 3e−3 (0.9267578125) | 4.1278e−6 / 4.2e−6 (0.9992606043815613) | 1.1435e−8 / 1.2e−8 (−0.200164794921875) |
| `fast_acos` | 2.5053e−3 / 4e−3 (−0.484619140625) | 1.0748e−5 / 1.1e−5 (−0.7898265719413757) | 4.0869e−10 / 4.2e−10 (0.99395751953125) |
| `fast_atan` | 1.2206e−3 / 2e−3 (3.34765625) | 6.2732e−5 / 6.4e−5 (0.8421522974967957) | 9.1618e−10 / 1e−9 (−0.76519775390625) |
| `fast_atan2` | 2.4591e−3 / 3e−3 (−0.859375, −0.8828125) | 6.2872e−5 / 6.4e−5 (1, −0.842498779296875) | 9.1618e−10 / 1e−9 (1, 0.76519775390625) |

The unary columns for half and float cover every bit pattern. The regular grid
includes all half inputs, 65,537 points on [−1, 1] and their nonzero reciprocals
for float and double, a 257 × 257 square for `atan2`, reduction boundaries and
exceptional values. Grid maxima are samples, not exhaustive bounds.

For the ordinary functions HLSL uses `precise` for the polynomial, including
the DXBC and DXIL paths. SPIR-V uses `NoContraction` where Slang emits it.
The fast variants leave contraction enabled. C++ tests disable contraction.
For Metal use strict math. WGSL permits fusion and reassociation. Square root
and division can round differently across devices. The guarantees are numerical,
with no promise of identical bits. The shader target still has to support each
type used. In particular WGSL lacks double and the default D3D profiles widen
half arithmetic to float.

On a GeForce RTX 3070 Ti the largest differences from C++ on the regular grid
were as follows. The test allows 4 ULP in the result type, rounding widened
half results to binary16 first. It compares NaNs by classification. For HLSL
the module keeps double constants in registers to avoid incorrect packed
DXBC literals observed on DX12. This adds instructions for double.

| Target | half (ordinary / fast) | float (ordinary / fast) | double (ordinary / fast) |
|---|---:|---:|---:|
| DXBC (FXC) | 1 / 1 | 2 / 3 | 0 / 2 |
| DXIL (DXC) | 1 / 1 | 2 / 3 | 0 / 2 |
| SPIR-V (Vulkan) | 2 / 2 | 2 / 3 | 0 / 2 |

The tests compile generated C++17 with `clang++` or `zig c++` at `-O3`.
The full binary32 sweep splits the bit range among four workers. The optional GPU
test needs Vulkan with shader passthrough and both f16 and f64, plus DX12
and DXC on Windows. Set `WGPU_ADAPTER_NAME` to a device name substring to
choose an adapter.

```sh
cargo test --locked -p redslang --test math -- --nocapture
cargo test --locked -p redslang --release --test math exhaustive_float -- --ignored --nocapture
cargo test --locked -p redslang --features codegen --test math gpu_grid -- --ignored --nocapture
```

DXBC instruction counts from `fxc /dumpbin` (`ps_5_1`, excluding
declarations and `ret`). Each cell lists **built-in / ordinary / fast**.
The pixel shader reads `float2 p : TEXCOORD0` and returns the scalar result
for `p.x` or `(p.y, p.x)` in all four channels. The direct `dxbc` target keeps
separate multiply and add instructions for the ordinary functions. The WGSL
route through `redslang::codegen` with shader model 5.1 loses `precise` and
FXC can fuse both variants.

| Function and input | Direct DXBC | WGSL → HLSL → FXC |
|---|---:|---:|
| `asin(float)` | 11 / 22 / 10 | 11 / 17 / 10 |
| `acos(float)` | 10 / 24 / 10 | 10 / 19 / 10 |
| `atan(float)` | 17 / 30 / 16 | 17 / 21 / 16 |
| `atan2(float, float)` | 23 / 33 / 19 | 23 / 24 / 19 |
| `asin(half)` | 11 / 16 / 8 | 11 / 14 / 8 |
| `acos(half)` | 10 / 18 / 9 | 10 / 16 / 9 |
| `atan(half)` | 17 / 20 / 15 | 17 / 16 / 15 |
| `atan2(half, half)` | 23 / 23 / 18 | 23 / 19 / 18 |
| `asin(double)` | 11 / 88 / 67 | — |
| `acos(double)` | 10 / 89 / 68 | — |
| `atan(double)` | 17 / 111 / 75 | — |
| `atan2(double, double)` | 23 / 104 / 71 | — |

For half and double the shader converts p to that type and converts the
result back to float. The half WGSL path enables `SHADER_FLOAT16`. For
double, FXC emits single-precision arithmetic for the built-ins in this
shader. Both module variants keep double arithmetic, so even the fast
version costs more than that lower-precision baseline. WGSL has no double.

### Import cost

Median compilation time in milliseconds on Windows x86-64, building one
fragment shader to WGSL in Release. Each cell gives **without / with**
`import default.math;`. The input x is a `float4`. The first row isolates
the cost of the import without calling a math function.

| Return value | Cold imports (`compile`) | Warm imports (`compile_cached`) |
|---|---:|---:|
| `x` | 1.47 / 25.00 | 1.41 / 4.06 |
| `asin(x)` | 8.66 / 37.65 | 8.04 / 16.22 |

The test reuses one compiler, excluding global session startup, and takes
31 samples after one warm-up per case. Each call creates a new Slang session.
A cold import parses and checks the whole module, including all three scalar
extensions, even if the shader uses none of them. A cache hit loads checked
IR and validates dependencies. The main shader still needs specialization
and code generation. Without the import there is no IR to cache.

```sh
cargo test --locked -p redslang --release --test math import_cost -- --ignored --nocapture
```

## Backend code

`redslang::codegen` (cargo feature `codegen`, which `redslangc` turns on) turns WGSL into the code
a wgpu backend would build from it, ahead of time: SPIR-V for Vulkan, DXIL for DX12 and metallib
for Metal, one blob per entry point, ready for wgpu's passthrough shader modules. The WGSL is
parsed and validated by naga **31.0.1** and translated with the options and binding maps
wgpu-hal 31.0.1 derives from a pipeline layout, so a blob binds like the WGSL module it replaces.
Every override keeps its default value.

The tests build each case from the WGSL and from the blobs on a real device and compare the
pixels and buffers. They also compare the generated HLSL with the HLSL wgpu-hal's DX12 backend
writes, byte for byte. Metal is compared the same way, at the device's MSL version, because
wgpu-hal writes MSL for the device it runs on. The Vulkan binding maps are compared with
wgpu-hal's, but not the SPIR-V: wgpu-hal does not log it, and its writer options depend on the
device. The fixed SPIR-V target matches wgpu-hal's options for a device of the matching Vulkan
version without robustness features, except that `LABEL_VARYINGS` (debug names, which wgpu-hal
turns off on Qualcomm) is off, and the capabilities wgpu-hal adds for device properties rather
than features (`Int8` and the `DotProduct` set) are left out, so naga polyfills packed dot
products. `StorageImageWriteWithoutFormat` (for `bgra8unorm` storage textures) is not allowed
either; such a shader gets no SPIR-V blob.

On the command line it is the `codegen` key of a request (or `--codegen FILE` next to a Slang
source). Its WGSL is the Slang source compiled to WGSL in the same run, or `codegen.wgsl`, in
which case `source` may be left out:

```
redslangc --request shaders.json
```

```json
{"source": "...", "codegen": {
  "layout": {"bindGroupLayouts": [
    {"entries": [{"binding": 0, "visibility": 2, "texture": {"sampleType": "float"}},
                 {"binding": 1, "visibility": 2, "sampler": {"type": "filtering"}}]},
    null,
    {"entries": [{"binding": 0, "visibility": 3, "buffer": {"hasDynamicOffset": true}}]}
  ], "immediateSize": 0},
  "vertex": {"vmain": {
    "fragments": ["fmain"],
    "metal": [{"buffers": [{"arrayStride": 8, "attributes": [
      {"format": "float32x2", "offset": 0, "shaderLocation": 0}]}]}]
  }}
}}
```

Objects that mirror a WebGPU dictionary keep its camelCase names; redslangc's own keys are
kebab-case. Unknown keys are errors.

| key | meaning |
| --- | --- |
| `layout` | the pipeline layout: WebGPU's `GPUPipelineLayoutDescriptor` with the bind group layout descriptors in place (`null` for an empty group), plus wgpu's `immediateSize`, `count`, `externalTexture` and `accelerationStructure`. Fields the blobs do not depend on (`label`, `minBindingSize`, `sampleType`, `viewDimension`, `multisampled`, `format`, the sampler `type`) are accepted and ignored |
| `backends` | any of `spirv`, `dxil`, `metallib`; all by default |
| `entry-points` | entry points to build; all by default |
| `capabilities` | naga validator capabilities by name (`"FLOAT64"`), added to naga's defaults |
| `subgroups` | `true` blanks `enable subgroups;` and grants `SUBGROUP` (add `SUBGROUP_BARRIER` to `capabilities` for barriers); without it the directive is a parse error, as in naga. SPIR-V is then 1.3, which every Vulkan device wgpu offers subgroups on accepts |
| `vertex` | per vertex entry point: `fragments` and `fragment-inputs` (location sets) it is paired with, `depth-only` for a pipeline without a fragment stage, and `metal`, a list of `{"buffers": [GPUVertexBufferLayout or null], "points"}` |
| `text` | also return the HLSL and MSL each blob was built from, for debugging |
| `shader-model` | the DXIL shader model, `"6.0"` (the default) to `"6.9"`, as naga writes HLSL for it and DXC compiles it. `"5.1"` is DXBC, compiled with FXC (`d3dcompiler_47.dll`) the way wgpu-hal compiles it without a DXC: only on Windows, and listed under `unavailable` elsewhere. Its `dxil` facts give `fxc-flags` instead of `arguments` |

DX12 needs one vertex blob per set of locations the fragment stage reads, and Metal one per
vertex buffer layout and point topology, so a vertex entry point gets a blob for each variant
`vertex` names. Without it, DX12 gets one blob per input set of the module's fragment entry
points and Metal one for no vertex buffers. A Metal vertex buffer without attributes counts as
an empty slot, as wgpu treats it. A fragment entry point with conservative depth gets a DX12
blob for single-sampled and one for multisampled targets.

The output has a `codegen` key:

```
{"ok": true, "naga": "31.0.1", "binding-scheme": 1, "pipeline-constants": "defaults",
 "layout": {"bindGroupLayouts": [...], "immediateSize": 0},
 "layout-hash": "24b540d4...",
 "capabilities": ["MULTISAMPLED_SHADING", "CUBE_ARRAY_TEXTURES"],
 "targets": {
   "spirv": {"version": "1.0", "capabilities": ["DerivativeControl", ...],
             "index-bounds-checks": "restrict", "buffer-bounds-checks": "restrict",
             "image-load-bounds-checks": "restrict", "binding-array-bounds-checks": "unchecked",
             "zero-initialize-workgroup-memory": "polyfill", "storage-input-output-16": false,
             "label-varyings": false, "force-point-size": true, "force-loop-bounding": true,
             "int-div-checks": true},
   "dxil": {"shader-model": "6.0", "16-bit-types": false,
            "arguments": ["-HV", "2018", "-no-warnings", "-Ges"], "restrict-indexing": true,
            "zero-initialize-workgroup-memory": true, "force-loop-bounding": true,
            "dxc": "1.9 (5512 commits, 01b62ad4)"},
   "metallib": {"msl": "2.4", "macos": "12.0", "arguments": ["-sdk", "macosx", "metal", ...],
                "index-bounds-checks": "restrict", ..., "zero-initialize-workgroup-memory": true,
                "force-loop-bounding": true, "int-div-checks": true, "vertex-pulling": true}},
 "unavailable": {"metallib": "..."},
 "entry-points": [
   {"name": "vmain", "stage": "vertex", "workgroup-size": null,
    "spirv": [{"function": "vmain", "code": "<base64>"}],
    "dxil": [{"function": "vmain", "fragment-inputs": [0], "code": "<base64>"}],
    "metallib": [{"function": "vmain", "buffers": [...], "points": false, "code": "<base64>"}],
    "no-blob": []},
   {"name": "cs", "stage": "compute", "workgroup-size": [64, 1, 1], ...,
    "no-blob": [{"backend": "metallib", "reason": "workgroup-memory", "message": "..."}]}]}
```

A blob is valid only with exactly the layout it was built for: the DX12 registers, the Vulkan
bindings and the Metal slots all follow from the whole layout, so a change in an unrelated group
can move them. `layout` echoes it with each group's entries sorted, and `layout-hash` is a
sha256 of that; key a cache of blobs by the layout hash, the naga version and `binding-scheme`,
which changes whenever the binding maps do. `function` in a blob is the entry point's name in
it, which naga renames where a backend reserves it (`main` in MSL).

A backend this machine cannot build for is listed in `unavailable`. A blob that could not be
built is listed in its entry point's `no-blob`, with its key, a `reason` (`failed`,
`unsupported-stage` for task, mesh and ray tracing stages, and for Metal, where wgpu gives a
passthrough module neither workgroup memory nor buffer sizes, `workgroup-memory`,
`runtime-sized-array` and `buffer-sizes`) and a `message`; the other blobs are still built. A
layout that does not cover what an entry point uses, or the WGSL failing to parse or validate,
sets `ok` to `false` with an `error` and redslangc exits with 1. A request naming an entry point
the shader does not have, or a malformed one, exits with 2.

### WGSL reflection

`--wgsl-reflection` (`"wgsl-reflection": true` in a request) adds what naga reads of the WGSL
target, for a build that lays out buffers and writes pipeline layouts without parsing WGSL:

```
{"ok": true,
 "structs": {"Light": {"size": 48, "align": 16, "members": [
   {"name": "color", "type": {"kind": "vector", "scalar": "f32", "length": 3}, "offset": 0}, ...]}},
 "globals": [{"name": "light", "space": "uniform", "access": null, "group": 0, "binding": 0,
              "type": {"kind": "struct", "name": "Light"}, "size": 48}, ...],
 "entry-points": [{"name": "fs", "stage": "fragment",
   "inputs": [{"location": 0, "type": "vec2<f32>"}, {"location": 1, "type": "u32", "interpolate": "flat"}],
   "outputs": [{"location": 0, "type": "vec4<f32>"}],
   "bindings": [{"group": 0, "binding": 0}], "workgroup-storage": 0}],
 "samples": [{"texture": "tex", "sampler": "smp", "function": "textureSampleLevel", "compare": false}]}
```

Struct layouts follow WGSL's rules, `@align` included. A type's `kind` is `scalar`, `vector`,
`matrix`, `atomic`, `array` (with its `stride`; `count` is `null` when runtime-sized or set by an
override), `binding-array`, `struct` or `opaque` (a texture, sampler or other handle, with its
`params`: `["rgba8unorm", "write"]`). A global's `size` counts one element of a runtime-sized
array. An entry point's `inputs` and `outputs` flatten structs, and `interpolate` is left out for
naga's default; `bindings` and `workgroup-storage` (each workgroup variable rounded up to 16
bytes, as wgpu counts it) cover the functions it calls. `samples` follows textures and samplers
through function arguments. The module is parsed but not validated, so a build can say in its own
words what is wrong with what it declares; WGSL naga cannot parse gives `{"ok": false, "error"}`.

### Declarations

`--declarations` (`"declarations": true`) adds what every loaded module declares, and where, for
a build that reads a shader's own declarations without parsing Slang:

```
"declarations": {"modules": [{"name": "shader", "file": "shader.slang", "declarations": [
  {"kind": "struct", "name": "Blur", "file": "shader.slang", "line": 13, "column": 12,
   "visibility": "public", "conformances": ["IKernel"], "conforms": ["IKernel"],
   "userAttribs": [{"name": "Workgroup", "arguments": [4, 4, 1]}],
   "children": [{"kind": "variable", "name": "radius", "type": "float", ...}, ...]},
  {"kind": "func", "name": "kernel", "line": 24, "column": 10,
   "children": [{"kind": "variable", "name": "id", "type": "vector<uint,3>", ...}]}]}]}
```

A declaration's `kind` is `struct`, `class`, `interface`, `extension`, `func`, `property`,
`subscript`, `variable`, `namespace`, `generic`, `enum`, `enumCase`, `typeAlias` or `module`.
Each declaration has its effective `visibility` (`public`,
`internal` or `private`), including language and module defaults. An extension's `name`
is the full name of the type it extends. Structs and extensions list the fully qualified
interfaces declared on them in `conformances`, including an empty array when there are none.
For example, `extension orbit.Circle : orbit.ITag {}` has `"name": "orbit.Circle"` and
`"conformances": ["orbit.ITag"]` in the module declaring the extension. A generic declaration
keeps its `generic` kind and places its inner declaration first in `children`.
For an interface method `X` with a body, Slang can also expose a generated generic
`X$defaultImpl` alongside `X`. A generic's `genericParameters` list names each type and
value parameter, with the type of each value. Each type constraint in `constraints`
has `sub`, `sup`, `relation` (`:` or `==`),
`where` and `optional`. The latter two distinguish inline bounds, `where` and `where optional`.

`fullName` includes enclosing namespaces and types. `documentation`, when present, comes from
Slang's documentation comments. Functions and methods have a `returnType` with `name` and
`fullName`, the same shape as a variable's `typeInfo`. Parameters include `direction` (`in`,
`out`, `inout`, `ref`, `ref_readonly`, `ref_writeonly` or `borrow`) and `hasDefault`. For an
explicit default, `defaultExpression` is the expression text from the parsed token span.
Macro expansions can give expanded text. A parameter attribute such as `[Default(4)]`
appears separately in `userAttribs`.

Definitions have an opaque `id` based on Slang's linkage name. Use it to distinguish overloads.
Extensions of the same type with the same list of interfaces in one module can share an
`id`. Their digests and dependencies are combined for fingerprinting.
`references` lists direct IDs in the loaded declarations, including member definitions of
containers. To cover implicit dispatch through conformances, a type conservatively references
all its loaded extensions. Extensions of a bare type parameter can affect every nominal type.
`fingerprint` hashes the definition and its reachable graph, including cycles,
imports, signatures, default arguments and bodies. It uses preprocessed tokens and resolved
references, so moving a declaration or editing comments and whitespace leaves it unchanged
unless preprocessing or linkage changes.

The graph describes source before specialization and backend optimization. For binary
`.slang-module` inputs only IDs and available references contribute. Source token digests
are unavailable. Cache keys for compiled code must separately include the compiler
version, target, compiler options, entry-point binding layout and the contents of binary
modules. The fingerprint does not encode those inputs.

Repeating a conformance of the same type to the same interface produces error 56118 and a
note at the other declaration, even across imports and without `--declarations`.
Generic extensions are left to Slang because witness names omit their constraints.

`file`, `line` and `column` point at the declaration; a module lists those of the files it
`__include`s among its own. `userAttribs` are the user-defined attributes, with
their arguments: integer expressions evaluated, strings, and float literals (Slang does not fold
a float expression, which reads as `null`). Built-in attributes, whatever name a module gives
them, are not listed. A
variable's `type` is the full name through `typedef`s and `typealias`es, and a function's
children are its parameters. `--interface NAME` (`"interface": [...]`), repeatable, lists under a
struct's `conforms` the named interfaces it implements. A compile that fails after its modules
load still has them, beside its diagnostics.

### Attribute aliases

A module can give a built-in attribute a name of its own with `attribute_syntax`, and its
importers use that name as they would the built-in one. One name can stand for a built-in
attribute on functions and a user-defined one (a `struct NameAttribute`) on structs: Slang takes
the declaration that applies to what the attribute is written on.

```
public __attributeTarget(FuncDecl) attribute_syntax [Stage(stage : string)] : EntryPointAttribute;
public __attributeTarget(FuncDecl) attribute_syntax [Workgroup(x : int, y : int = 1, z : int = 1)] : NumThreadsAttribute;
[__AttributeUsage(_AttributeTargets.Struct)] public struct WorkgroupAttribute { public int x; public int y = 1; public int z = 1; };
public __attributeTarget(VarDeclBase) attribute_syntax [Texels(format : string)] : WGSLFormatAttribute;
```

`[Stage("compute")] [Workgroup(8, 8)]` on a function makes it a compute entry point, and
`[Workgroup(8, 8)]` on a struct is a user attribute the declarations list. `WGSLFormatAttribute`
(and the built-in `[wgsl_format]`) takes a texel format as WGSL names it (`rgba8unorm`), where
`[format]` takes Slang's (`rgba8`).

DXIL is compiled by DXC, loaded at run time: from `--dxc PATH` or `$REDSLANG_DXC` (the library
or a directory holding it) when given, else from beside the program (and, in debug builds, from
where the build downloaded it). With the `codegen` feature, `build.rs` downloads
the SHA-256-checked [DXC prebuilt](#dxc) for the four release platforms. A network failure
warns and leaves DXIL unavailable unless you supply the library. Set `REDSLANG_DXC_DIR` at
build time to a directory holding `dxcompiler.dll`, `libdxcompiler.so` or `libdxcompiler.dylib`,
or set it to `none` to skip DXC. DXC validates and signs DXIL itself without `dxil.dll`.
Windows arm64 has no DXC prebuilt. To build there, provide a local Slang build and either
supply `dxcompiler.dll` yourself or skip DXC. Metallib needs macOS with Xcode's `metal` tool.

## Targets and platforms

HLSL, WGSL, Metal and GLSL are generated by Slang itself. SPIR-V is generated too, but is not run
through spirv-opt, which lives in `slang-glslang`. The static build leaves it out.

### Invariant vertex positions

Use `invariant` on a vertex output field or an `out` parameter with the `SV_Position` semantic
when two passes need matching depth values.

```slang
struct VertexOutput { invariant float4 p : SV_Position; };

[shader("vertex")]
VertexOutput vs(float4 position : POSITION) {
    VertexOutput result;
    result.p = position;
    return result;
}
```

The parameter form is `invariant out float4 p : SV_Position`. This emits WGSL `@invariant`,
GLSL `invariant gl_Position;`, SPIR-V `Invariant`, Metal `[[invariant]]` and HLSL `precise`.
A fragment shader can take the same struct as input. The guarantee applies to the vertex
output. The indexed spelling `SV_Position0` works too. Direct fragment parameters and arrays
of position structs cannot be marked `invariant`. The qualifier is independent of Slang's
`precise` arithmetic modifier.

When plain GLSL contains a vertex shader with an invariant position and its fragment shader,
compile the source once for each stage. The generated guards use `GL_VERTEX_SHADER` and
`GL_FRAGMENT_SHADER`, which glslang defines for the selected stage. Selecting one entry
with `--entry` produces standalone GLSL without these guards.

### C++ compute kernels

`-t cpp`, `"target": ["cpp"]` or `Target::Cpp` emits one C++17 translation unit for the selected
compute entry points. It includes the pinned Slang CPU prelude, the memory-backed texture
implementation and the C exports. Build one shared library per translation unit. Zig supplies
the target's C/C++ headers, runtime and math functions. No Slang SDK, Slang runtime, GPU
driver or DXC is needed to build or run it.

```sh
redslangc particles.slang -t cpp -o particles.cpp --reflection particles.json
zig c++ -std=c++17 -O2 -shared particles.cpp -o particles.dll
```

For cross-compilation add `-target x86_64-windows-gnu`, `x86_64-linux-gnu`,
`aarch64-linux-gnu` or `aarch64-macos` to the Zig command and use the platform's library
extension. Use `-e update` to select one entry from a file with several stages. The target
takes no profile. Keep source names, imports, options and compiler version fixed for
reproducible output. Use `--no-line-directives` to omit source paths.

#### C ABI version 1

For the following shader, a host can use the C declarations below, or the equivalent
layout in another language.

```slang
RWStructuredBuffer<float> values;
[shader("compute")][numthreads(64, 1, 1)]
void update(uint3 id : SV_DispatchThreadID, uniform float gain) {
    values[id.x] *= gain;
}
```

```c
#include <stdint.h>
typedef struct { void *data; uint64_t count; } Buffer;
typedef struct {
    void *data;
    uint32_t width, height;
    uint64_t rowStride;
    uint32_t format, reserved;
} Texture;

const char *redslang_v1_layout(void);
int32_t redslang_v1_dispatch_update(const uint32_t range[6], const void *globals,
                                    const void *uniforms);

int32_t scale_128(float *values) {
    const uint32_t range[] = {0, 0, 0, 2, 1, 1};
    Buffer globals = {values, 128};
    float gain = 2.0f;
    return redslang_v1_dispatch_update(range, &globals, &gain);
}
```

- Load `redslang_v1_layout` first. It returns a borrowed NUL-terminated UTF-8 string valid
  for the lifetime of the library, containing the same target reflection as `--reflection`
  with `cpp` first (or `reflections.cpp`). The embedded layout remains available with
  `--no-reflection`. Check its `cpp.version`, layouts and entry names before dispatch.
- Each `cpp.entryPoints[]` gives the shader `name`, exact C `symbol`
  (`redslang_v1_dispatch_<name>`), `threadGroupSize` and `uniforms` block. Use distinct
  ASCII entry names. All exports use the platform C calling convention and 64-bit pointers.
- `range` stores start XYZ followed by exclusive end XYZ in **workgroups**. Group IDs
  are absolute. Split any axis into disjoint ranges on host threads. Each call runs
  synchronously. The host must prevent data races and guard partial groups in the shader.
  An empty range runs no threads.
- `globals` points to the block in `cpp.globals`. `uniforms` points to the entry's block
  for parameters declared `uniform` on that function. Pass null for empty blocks. Each
  block has byte `size`, `alignment` and `parameters` with `name`, byte `offset`, `size`
  and `kind`. Use natural alignment and little-endian data. Keep all storage alive for
  the call. A return value of 0 means success, 1 means a required argument is null,
  2 means an invalid texture descriptor and 3 means allocation failed for a large block.
  Buffer bounds and pointer validity are the caller's responsibility.

| Parameter kind | Field in the block |
| --- | --- |
| `value` | Inline scalar, vector, matrix, fixed array or plain struct |
| `constantBuffer` | Pointer to the constants, including for `cbuffer` |
| `parameterBlock` | Pointer to the plain fixed-size data in `ParameterBlock<T>`. Nested resources are unsupported. |
| `structuredBuffer` | Inline `Buffer`, count in elements of the reflected byte `stride` |
| `byteAddressBuffer` | Inline `Buffer`, count in bytes, a multiple of four |
| `texture2D` | Pointer to a `Texture` descriptor with the reflected `format` |

Use the corresponding Slang `parameters[].type` (or `entryPoints[].parameters[].type`)
for data layouts. Follow `elementType` for constant buffers and parameter blocks, and `resultType` for structured
buffers. Struct `fields[].binding` gives byte offsets and sizes. Arrays have `uniformStride`.
The uniform entry in `sizes` gives each type's size and alignment. The `cpp.range`,
`cpp.buffer` and `cpp.texture` objects give the ABI sizes and field offsets in bytes.

Texture rows start `rowStride` bytes apart. Use positive dimensions, four-byte aligned
data and pitch, at least `width * pixelStride` bytes per row and zero for `reserved`.
Pixels are contiguous R, RG, RGB or RGBA. Formats 1–4 have one to four float32 channels,
5–8 int32 and 9–12 uint32. Read with `Load` or indexing, write through `RWTexture2D`
indexing and query the single level with `GetDimensions`. There is no conversion or
filtering. Keep coordinates in bounds and use mip level zero.

CPU vectors and matrix rows are packed at scalar alignment. The default `cpp.matrixLayout`
is `row-major`. `--matrix-layout column-major` packs columns instead. Keep all matrix
declarations consistent with the option. For example, a structured-buffer element with
`float3 v; float2x3 m; float s;` has offsets 0, 12, 36 and stride 40 on CPU. With default
layout the same shader's WGSL has offsets 0, 16, 48 and stride 64. Use each target's
reflection when packing data.

Dispatch snapshots blocks containing resource descriptors once and inlines the invocation
into the group loop. Snapshots up to 16 KiB use the stack. Larger blocks use the heap.
Keep parameter blocks and texture descriptors unchanged during dispatch. Writable buffers
may point at the same storage. Their contents remain live throughout the call.

Use independent compute invocations. Workgroup synchronization, communication through
`groupshared`, wave operations, derivatives, samplers, resource arrays and other texture
shapes are outside this ABI. Slang checks target capabilities and redslangc rejects
unsupported bindings, including unused ones. Native execution trusts the shader and the host.
Floating-point math can vary across compilers and processors.

### GLSL levels

The `glsl` target's profile picks the dialect: `--target glsl:es300`, `"target": ["glsl:es300"]`
in a request, or `Target::Glsl.with_profile("es300")`.

| Profile | For | `#version` |
| --- | --- | --- |
| none | Vulkan GLSL | `450` |
| `es300` | WebGL 2, OpenGL ES 3.0 | `300 es` |
| `330`, `400`, `410`, `420`, `430`, `440`, `450`, `460` | desktop OpenGL | as named |

Plain `glsl` is Slang's own Vulkan GLSL, with separate textures and samplers and descriptor sets.
The other levels compile Slang's SPIR-V with [SPIRV-Cross](https://github.com/KhronosGroup/SPIRV-Cross):

- Each texture is combined with the sampler it is used with into one `sampler2D`, named
  `<texture>_<sampler>`. When either name contains an underscore, the length of the sampler
  name is appended (`shadow_map_clamp_5`), so a pair has the same name in every stage and two
  pairs never share one. A texture read without a sampler keeps its own name, with `_0`
  appended if the name contains an underscore.
- No `layout(binding)` or `layout(set)`. Uniform blocks and samplers are bound by name, and
  varyings are named `_vary<location>` so the vertex and fragment shaders match by name.
- GLSL ES 3.00 gets `precision highp` defaults, `in`/`out` and `layout(location)` on vertex
  inputs and fragment outputs. WebGL's reserved `webgl_` and `_webgl_` prefixes are renamed,
  and names longer than WebGL's limit are shortened.
- Below GLSL 4.60, `SV_VertexID` subtracts the uniform `SPIRV_Cross_BaseVertex`, which is zero
  unless the application sets it. `SV_InstanceID` is `gl_InstanceID` at every level.
- One entry point per compile. Use `--entry` when the module has several.

A feature the level lacks is a compile error naming the feature and the level that has it, for
example ``glsl:es300 has no storage buffers (`values`); they need glsl:430 or later``. Compute
and storage buffers need `430`, storage images `420`, and tessellation `400`. GLSL ES 1.00
(WebGL 1) is not supported, so `glsl:es100` is rejected.

The reflection of these levels adds a `glsl` object to Slang's layout, which still gives each
parameter's original set and binding:

```json
"glsl": {
  "version": "300 es", "stage": "fragment", "entryPoint": "fragment",
  "uniformBlocks": [{"name": "Frame_std140", "instance": "frame", "set": 0, "binding": 0,
                     "members": [{"name": "tint", "offset": 64}]}],
  "uniforms": [],
  "samplers": [{"name": "albedo_linear",
                "texture": {"name": "albedo", "set": 0, "binding": 1},
                "sampler": {"name": "linear", "set": 0, "binding": 6}}],
  "inputs": [{"name": "_vary0", "location": 0}],
  "outputs": [{"name": "entryPointParam_fragment_color", "location": 0}],
  "extensions": []
}
```

`uniformBlocks[].name` is the block name for `getUniformBlockIndex`. `uniforms` lists plain
uniforms such as `SPIRV_Cross_BaseVertex`. `storageBlocks` and `images` appear when the level
has them.

`Target::Dxil` and `Target::Dxbc` compile Slang's HLSL directly. DXIL uses the bundled DXC at
shader model 6.0. DXBC uses the system `d3dcompiler_47.dll` at shader model 5.1 and requires
Windows. A binary contains one shader stage. Use `--entry` or `Request::entry_point` when the
module contains several entry points. For example, a JSON request can include
`"target": ["dxil", "dxbc"], "entry": ["vs"]`. The stage comes from Slang, so a vertex
shader produces `vs_6_0` and `vs_5_1`, a fragment shader `ps_6_0` and `ps_5_1`. Each binary
target reflects its HLSL input. `Request::dxc` overrides the DXC library. The separate
[`--codegen` path](#backend-code) translates WGSL using wgpu's pipeline layout.

Declare `float4 clip : SV_ClipDistance` in a vertex output struct or as an `out` parameter.
Metal and WGSL receive a four-element array. To blend two sources on one color attachment,
give both outputs location zero and distinct indices.

```slang
struct Colors {
    [[vk::location(0), vk::index(0)]] float4 primary : SV_Target0;
    [[vk::location(0), vk::index(1)]] float4 secondary : SV_Target1;
};
```

WGSL requests the corresponding `clip_distances` and `dual_source_blending` extensions.
The WebGPU device needs the matching features.

Prebuilt Slang libraries exist for `x86_64-pc-windows-msvc` (both the static and the dynamic C
runtime, picked by `+crt-static`), `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`
(Ubuntu 22.04, glibc 2.35 or newer), and `aarch64-apple-darwin` (macOS 11 or newer). For anything
else, build Slang yourself as described below.

## Slang

The pinned version is Slang **2026.23.1** with the patches in `patches/slang`.
`crates/redslang/build.rs` downloads `slang-2026.23.1-<target>.tar.gz` from this repository's
`slang-v2026.23.1-<hash of the patches>` release, checks it against the sha256 in its `PREBUILT`
table and unpacks it into `$CARGO_HOME/redslang` (`REDSLANG_CACHE_DIR` overrides the location).
Nothing is downloaded on docs.rs.

The patches make the WGSL backend write what naga accepts: `acceleration_structure` and
`ray_query`, `RayQuery` methods as naga's ray query builtins, and the `enable` directives these
and `binding_array` need (`wgpu_ray_query`, `wgpu_binding_array`). Tint rejects those
directives, so WGSL that uses resource arrays or ray queries is for naga only. A `RayQuery`
must be a local variable, and arrays of acceleration structures are refused until naga can
index them. A module function can ask for any other directive with Slang's
`__wgsl_extension(name)` modifier; every shader that calls it gets `enable name;`. Other patches
make [attribute aliases](#attribute-aliases) work per target and with WGSL's texel format names,
say where a storage texture WGSL cannot read and write is declared, and add a texture's `shadow`
flag to the reflection JSON. The WGSL backend can emit `let` for immutable scalar and vector
temporaries whose address is never taken.

Each patch starts with a description of what it changes, the archives carry them under
`licenses/slang-patches`, and their `VERSION` (like `redslangc --version`) reads
`2026.23.1+redslang.<hash of the patches>`.

To build offline, or against your own Slang, point `REDSLANG_SLANG_DIR` at a directory made by
`scripts/build-slang.sh`, which applies the patches:

```
scripts/build-slang.sh v2026.23.1 /tmp/slang-work /opt/slang-static md
REDSLANG_SLANG_DIR=/opt/slang-static cargo build
```

On Windows run the script from a Visual Studio developer shell; the last argument picks the C
runtime (`mt` to match `+crt-static`, `md` otherwise). It needs git, CMake and Ninja.

For development, `scripts/with-slang.sh` runs a command with the current patch set. It uses
the pinned prebuilt when the hashes agree. For unpublished patches it builds and caches
Slang under `debug/` by version, patch hash and C runtime. Use Git Bash in a Visual Studio
developer shell on Windows. The commands below assume a static CRT on Windows.

```sh
bash scripts/with-slang.sh mt cargo build --locked -p redslangc
bash scripts/with-slang.sh mt cargo test --locked --workspace
```

To move to a new Slang release:

1. Rebase `patches/slang` onto the new tag (apply them to a checkout, fix what does not apply,
   `git format-patch` them back) and drop the ones upstream has taken.
2. Run the [slang prebuilt](https://github.com/argon-chat/redslangc/actions/workflows/slang.yml)
   workflow with the new tag. It builds every platform and publishes the
   `slang-<tag>-<hash of the patches>` release; a changed patch set gets a release of its own.
3. Update `SLANG_VERSION`, `RELEASE_URL` and the `PREBUILT` hashes in `crates/redslang/build.rs`
   from the release's `SHA256SUMS`.
4. Run the tests. `shim/shim.cpp` refuses headers of any other version at compile time, and is
   the only code that talks to Slang's C++ API.

## DXC

The [DXC prebuilt](https://github.com/argon-chat/redslangc/actions/workflows/dxc.yml) workflow
builds the upstream `dxcompiler` shared target from
[DirectXShaderCompiler v1.9.2609](https://github.com/microsoft/DirectXShaderCompiler/tree/01b62ad47db7dee3dd33f90e7339cf9e860b3f93)
and its submodules. This keeps DXC's allocator and LLVM initialization and shutdown inside
the library. DXC's fixed version header names the redslang build and the pinned commit in
`llvm.ident`. Changing this string changes the DXIL and its hashes. The workflow runs the
codegen tests and compares the DXIL bytes from two runs of the packaged CLI and across all four hosts.
DXC uses the host math library to fold transcendental constants, so other inputs or runtime
versions can still produce different bytes.

For a local build, run `scripts/build-dxc.sh /tmp/dxc-work /tmp/dxc-out` with a fresh work
directory, git, Python 3, CMake, Ninja and a C++17 compiler (a Visual Studio developer shell
on Windows). Set `REDSLANG_DXC_DIR` to the output directory for Cargo.

To update DXC, change the tag and commit in `scripts/build-dxc.sh`, refresh `licenses/dxc`
from the same sources and run the workflow with `publish` enabled. It creates a new
`dxc-<tag>` release after verification. In `crates/redslang/build.rs`, set `DXC_RELEASE` to the
upstream tag without the `dxc-` prefix (for example, `v1.9.2609` for `dxc-v1.9.2609`). Copy
each host's digest from the release's `SHA256SUMS` into `DXC`.

## License

MIT for the code in this repository. Release binaries and the prebuilt archives contain Slang
(Apache-2.0 WITH LLVM-exception) and the libraries it builds with; their licenses are included
in `licenses/`. The DXC source license (University of Illinois/NCSA), LLVM notices and
other third-party licenses are in `licenses/dxc/` here and in the CLI archives, and in
`licenses/` in each DXC prebuilt.
