use std::ffi::{CStr, c_char, c_void};
use std::fs;
use std::process::Command;
use std::ptr;
use std::sync::Barrier;
use std::thread;
use std::time::Instant;

use libloading::Library;
use redslang::{Compiler, Error, MatrixLayout, Output, Request, Severity, Target};
use serde_json::{Value, json};

const MATH: &str = r#"
struct Settings { float scale; float bias; };
ConstantBuffer<Settings> settings;
StructuredBuffer<float> src;
RWStructuredBuffer<float> dst;
[shader("compute")][numthreads(4,1,1)]
void main(uint3 id : SV_DispatchThreadID, uniform float gain) {
    dst[id.x] = (src[id.x] * settings.scale + settings.bias) * gain;
}
[shader("compute")][numthreads(2,1,1)]
void square(uint3 id : SV_DispatchThreadID) { dst[id.x] *= dst[id.x]; }
"#;

const TEXTURE: &str = r#"
Texture2D<float4> src;
RWTexture2D<float4> dst;
[shader("compute")][numthreads(2,2,1)]
void filterPixels(uint3 id : SV_DispatchThreadID) {
    uint w, h;
    src.GetDimensions(w, h);
    if (id.x >= w || id.y >= h) return;
    let v = src.Load(int3(id.xy, 0), int2(0, 0));
    dst[id.xy] = v.yxwz + src[id.xy];
}
"#;

const MATRIX: &str = r#"
struct Particle { float3 v; float2x3 m; float s; };
StructuredBuffer<Particle> src;
RWStructuredBuffer<float2> dst;
[shader("compute")][numthreads(1,1,1)]
void simulate(uint3 id : SV_DispatchThreadID) {
    let p = src[id.x];
    dst[id.x] = mul(p.m, p.v) * p.s;
}
"#;

fn imported() -> Request {
    Request::new(
        "imported.slang",
        r#"
        import helpers;
        RWStructuredBuffer<uint> dst;
        [shader("compute")][numthreads(2,1,1)]
        void update(uint3 id : SV_DispatchThreadID) { dst[id.x] = stepValue(id.x); }
    "#,
    )
    .module(
        "helpers",
        "module helpers; public uint stepValue(uint x) { return x * 7u + 3u; }",
    )
}

fn compile(request: Request) -> Output {
    Compiler::new()
        .unwrap()
        .compile(&request.target(Target::Cpp))
        .unwrap()
}

fn reflection(output: &Output) -> Value {
    serde_json::from_str(output.reflection(Target::Cpp).unwrap()).unwrap()
}

#[test]
fn deterministic_with_imports_and_without_external_reflection() {
    let a = compile(imported());
    let b = compile(imported());
    let c = compile(imported().reflection(false));
    assert_eq!(a.targets[0].reflection, b.targets[0].reflection);
    assert!(a.targets[0].code == b.targets[0].code);
    assert!(a.targets[0].code == c.targets[0].code);
    assert!(c.reflection(Target::Cpp).is_none());
    assert!(
        a.targets[0]
            .text()
            .unwrap()
            .contains("redslang_v1_dispatch_update")
    );
}

#[test]
fn layouts_and_entries_are_per_target() {
    let output = compile(Request::new("particles.slang", MATRIX).target(Target::Wgsl));
    let layout = reflection(&output);
    let abi = &layout["cpp"];
    assert_eq!(abi["version"], 1);
    assert_eq!(abi["matrixLayout"], "row-major");
    assert_eq!(abi["globals"]["size"], 32);
    assert_eq!(abi["globals"]["parameters"][0]["stride"], 40);
    assert_eq!(abi["globals"]["parameters"][1]["offset"], 16);
    let fields = &layout["parameters"][0]["type"]["resultType"]["fields"];
    assert_eq!(fields[1]["binding"]["offset"], 12);
    assert_eq!(fields[1]["binding"]["size"], 24);
    assert_eq!(fields[2]["binding"]["offset"], 36);

    let wgsl = output.get(Target::Wgsl).unwrap().text().unwrap();
    let module = naga::front::wgsl::parse_str(wgsl).unwrap();
    assert_eq!(module.entry_points[0].name, "simulate");
    let particle = module
        .types
        .iter()
        .find(|(_, t)| t.name.as_deref().is_some_and(|n| n.starts_with("Particle")))
        .unwrap()
        .1;
    let naga::TypeInner::Struct { members, span } = &particle.inner else {
        panic!()
    };
    assert_eq!((*span, members[1].offset, members[2].offset), (64, 16, 48));

    let selected = compile(Request::new("math.slang", MATH).entry_point("main"));
    let entries = &reflection(&selected)["cpp"]["entryPoints"];
    assert_eq!(entries.as_array().unwrap().len(), 1);
    assert_eq!(entries[0]["symbol"], "redslang_v1_dispatch_main");
    assert_eq!(entries[0]["threadGroupSize"], json!([4, 1, 1]));
    assert_eq!(entries[0]["uniforms"]["size"], 4);
}

#[test]
fn unsupported_features_report_the_shader_location() {
    for (source, reason) in [
        (
            "SamplerState s;\n[shader(\"compute\")][numthreads(1,1,1)] void main(){}",
            "sampler",
        ),
        (
            "TextureCube<float4> cube;\n[shader(\"compute\")][numthreads(1,1,1)] void main(){}",
            "cube",
        ),
        (
            "Texture2DArray<float> arr;\n[shader(\"compute\")][numthreads(1,1,1)] void main(){}",
            "arr",
        ),
        (
            "[shader(\"fragment\")] float4 fs():SV_Target { return 1; }",
            "compute",
        ),
        (
            "[shader(\"compute\")][numthreads(1,1,1)] void main(uint3 id:SV_DispatchThreadID){ float x = ddx(float(id.x)); }",
            "ddx",
        ),
    ] {
        let request = Request::new("bad.slang", format!("\n{source}"))
            .target(Target::Cpp)
            .reflection(false);
        let Err(Error::Compile { diagnostics, .. }) = Compiler::new().unwrap().compile(&request)
        else {
            panic!("accepted {source}");
        };
        assert!(diagnostics.raw.contains(reason), "{}", diagnostics.raw);
        assert!(
            diagnostics
                .items
                .iter()
                .any(|d| d.severity == Severity::Error
                    && d.file.as_deref() == Some("bad.slang")
                    && d.line == Some(2)
                    && d.column.is_some()),
            "{}",
            diagnostics.raw
        );
    }
}

type Dispatch = unsafe extern "C" fn(*const u32, *const c_void, *const c_void) -> i32;

#[repr(C)]
struct Buffer<T> {
    data: *mut T,
    count: usize,
}

impl<T> Buffer<T> {
    fn new(data: &mut [T]) -> Self {
        Self {
            data: data.as_mut_ptr(),
            count: data.len(),
        }
    }
}

#[repr(C)]
struct Texture {
    data: *mut [f32; 4],
    width: u32,
    height: u32,
    row_stride: u64,
    format: u32,
    reserved: u32,
}

fn run(name: &str, request: Request, check: impl FnOnce(&[Dispatch])) {
    let output = compile(request);
    let code = &output.targets[0].code;
    let layout = reflection(&output);
    if let Err(e) = Command::new("zig").arg("version").output() {
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        eprintln!("skipping {name} native execution: zig not found on PATH");
        return;
    }
    let dir = std::env::temp_dir().join(format!("redslang-{name}-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("kernel.cpp"), code).unwrap();
    let file = format!("kernel.{}", std::env::consts::DLL_EXTENSION);
    let start = Instant::now();
    let build = Command::new("zig")
        .current_dir(&dir)
        .args([
            "c++",
            "-std=c++17",
            "-O2",
            "-shared",
            "kernel.cpp",
            "-o",
            &file,
        ])
        .output()
        .unwrap();
    eprintln!("{name}: {} bytes, Zig {:?}", code.len(), start.elapsed());
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    // SAFETY: this test built the library above and keeps it loaded through every call.
    unsafe {
        let lib = Library::new(dir.join(file)).unwrap();
        let info = lib
            .get::<unsafe extern "C" fn() -> *const c_char>(b"redslang_v1_layout")
            .unwrap();
        assert_eq!(
            CStr::from_ptr(info()).to_str().unwrap(),
            output.reflection(Target::Cpp).unwrap()
        );
        let functions: Vec<_> = layout["cpp"]["entryPoints"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                *lib.get::<Dispatch>(entry["symbol"].as_str().unwrap().as_bytes())
                    .unwrap()
            })
            .collect();
        check(&functions);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn math_and_disjoint_group_ranges() {
    run("math", Request::new("math.slang", MATH), |functions| {
        #[repr(C)]
        struct Globals {
            settings: *const [f32; 2],
            src: Buffer<f32>,
            dst: Buffer<f32>,
        }
        let mut src = std::array::from_fn::<_, 12, _>(|i| i as f32 - 4.0);
        let mut dst = [-1.0; 12];
        let globals = Globals {
            settings: &[2.0, 3.0],
            src: Buffer::new(&mut src),
            dst: Buffer::new(&mut dst),
        };
        let gain = 0.5f32;
        let dispatch = |i: usize, first: u32, end: u32| {
            let range = [first, 0, 0, end, 1, 1];
            // SAFETY: both entries use these live C layouts and stay within the 12 elements.
            unsafe {
                functions[i](
                    range.as_ptr(),
                    (&raw const globals).cast(),
                    (&raw const gain).cast(),
                )
            }
        };
        assert_eq!(dispatch(0, 1, 3), 0);
        assert_eq!(&dst[..4], &[-1.0; 4]);
        assert_eq!(dispatch(0, 0, 1), 0);
        let reference = src.map(|x| (x * 2.0 + 3.0) * gain);
        assert_eq!(dst, reference);
        assert_eq!(dispatch(1, 0, 6), 0);
        assert_eq!(dst, reference.map(|x| x * x));
    });
}

#[test]
fn parameter_block_rejects_nested_resources_at_the_binding() {
    let source = r#"struct Table { StructuredBuffer<float> values; };
struct Settings { float gain; Table table; };
ParameterBlock<Settings> settings;
[shader("compute")][numthreads(1,1,1)] void main() {}"#;
    let request = Request::new("table.slang", source).target(Target::Cpp);
    let Err(Error::Compile { diagnostics, .. }) = Compiler::new().unwrap().compile(&request) else {
        panic!()
    };
    assert!(
        diagnostics
            .items
            .iter()
            .any(|d| d.severity == Severity::Error
                && d.file.as_deref() == Some("table.slang")
                && d.line == Some(3)
                && d.column.is_some())
    );
}

#[test]
fn parameter_block_holds_a_pointer_to_plain_data() {
    let source = r#"
        struct Transform { float multiplier; float offset; };
        ParameterBlock<Transform> transform;
        RWStructuredBuffer<float> output;
        [shader("compute")][numthreads(1,1,1)]
        void apply() { output[0] = output[0] * transform.multiplier + transform.offset; }
    "#;
    let request = || Request::new("transform.slang", source);
    let layout = reflection(&compile(request().target(Target::Wgsl)));
    let params = &layout["cpp"]["globals"]["parameters"];
    assert_eq!(params[0]["kind"], "parameterBlock");
    assert_eq!(params[0]["size"], 8);
    assert_eq!(params[1]["offset"], 8);
    run("block", request(), |functions| {
        #[repr(C)]
        struct Globals {
            transform: *const [f32; 2],
            output: Buffer<f32>,
        }
        let mut output = [4.0];
        let globals = Globals {
            transform: &[3.0, -2.0],
            output: Buffer::new(&mut output),
        };
        let range = [0, 0, 0, 1, 1, 1];
        // SAFETY: the reflected pointer and descriptor are live for the single invocation.
        let status =
            unsafe { functions[0](range.as_ptr(), (&raw const globals).cast(), ptr::null()) };
        assert_eq!(status, 0);
        assert_eq!(output, [10.0]);
    });
}

#[test]
fn concurrent_ranges_match_one_dispatch() {
    let shader = r#"
        RWStructuredBuffer<uint> dst;
        [shader("compute")][numthreads(64,1,1)]
        void accumulate(uint3 id : SV_DispatchThreadID, uniform uint base) {
            uint count, stride;
            dst.GetDimensions(count, stride);
            uint i = id.x - base;
            if (i < count) dst[i] += id.x + 1u;
            else dst[0] = 0xffffffffu;
        }
    "#;
    run(
        "parallel",
        Request::new("parallel.slang", shader),
        |functions| {
            const WORKERS: usize = 4;
            const GROUPS: usize = 1021;
            const LANES: usize = 64;
            let dispatch = |first: usize, dst: &mut [u32]| {
                let range = [first as u32, 0, 0, (first + dst.len() / LANES) as u32, 1, 1];
                let base = (first * LANES) as u32;
                let globals = Buffer::new(dst);
                // SAFETY: each call owns its slice and the shader checks the local index against its length.
                let status = unsafe {
                    functions[0](
                        range.as_ptr(),
                        (&raw const globals).cast(),
                        (&raw const base).cast(),
                    )
                };
                assert_eq!(status, 0);
            };

            let mut single = vec![7; WORKERS * GROUPS * LANES];
            let mut split = single.clone();
            dispatch(0, &mut single);
            let start = Barrier::new(WORKERS);
            thread::scope(|scope| {
                let start = &start;
                for (worker, chunk) in split.chunks_mut(GROUPS * LANES).enumerate() {
                    scope.spawn(move || {
                        start.wait();
                        dispatch(worker * GROUPS, chunk);
                    });
                }
            });
            for (i, (actual, expected)) in split.into_iter().zip(single).enumerate() {
                assert_eq!(expected, 8 + i as u32, "single dispatch at {i}");
                assert_eq!(actual, expected, "split dispatch at {i}");
            }
        },
    );
}

#[test]
fn texture_rows_have_independent_pitches() {
    run(
        "texture",
        Request::new("texture.slang", TEXTURE),
        |functions| {
            let mut src = std::array::from_fn::<_, 15, _>(|i| [i as f32, 1., 2., 4.]);
            let mut dst = [[-1.0; 4]; 12];
            let input = Texture {
                data: src.as_mut_ptr(),
                width: 3,
                height: 3,
                row_stride: 80,
                format: 4,
                reserved: 0,
            };
            let mut output = Texture {
                data: dst.as_mut_ptr(),
                row_stride: 64,
                format: 3,
                ..input
            };
            let dispatch = |texture: &Texture| {
                let globals = [&raw const input, ptr::from_ref(texture)];
                // SAFETY: each descriptor has three rows, the shader guards partial groups.
                unsafe {
                    functions[0](
                        [0, 0, 0, 2, 2, 1].as_ptr(),
                        globals.as_ptr().cast(),
                        ptr::null(),
                    )
                }
            };
            assert_eq!(dispatch(&output), 2);
            output.format = 4;
            assert_eq!(dispatch(&output), 0);
            for y in 0..3 {
                for x in 0..3 {
                    let v = (y * 5 + x) as f32 + 1.;
                    assert_eq!(dst[y * 4 + x], [v, v, 6., 6.]);
                }
                assert_eq!(dst[y * 4 + 3], [-1.; 4]);
            }
        },
    );
}

#[test]
fn matrices_and_struct_stride() {
    for (name, layout, values) in [
        ("row", MatrixLayout::RowMajor, [1., 2., 3., 4., 5., 6.]),
        (
            "column",
            MatrixLayout::ColumnMajor,
            [1., 4., 2., 5., 3., 6.],
        ),
    ] {
        run(
            name,
            Request::new("matrix.slang", MATRIX).matrix_layout(layout),
            |functions| {
                let mut src = [[0f32; 10]; 2];
                for (i, p) in src.iter_mut().enumerate() {
                    p[..3].copy_from_slice(&[1., 2., 3.]);
                    p[3..9].copy_from_slice(&values);
                    p[9] = (i + 1) as f32;
                }
                let mut dst = [[0f32; 2]; 2];
                #[repr(C)]
                struct Globals(Buffer<[f32; 10]>, Buffer<[f32; 2]>);
                let globals = Globals(Buffer::new(&mut src), Buffer::new(&mut dst));
                // SAFETY: two groups of one thread, two records with the reflected strides.
                let result = unsafe {
                    functions[0](
                        [0, 0, 0, 2, 1, 1].as_ptr(),
                        (&raw const globals).cast(),
                        ptr::null(),
                    )
                };
                assert_eq!(result, 0);
                assert_eq!(dst, [[14., 32.], [28., 64.]]);
            },
        );
    }
}

#[test]
fn imported_function() {
    run("import", imported(), |functions| {
        let mut dst = [0u32; 8];
        let globals = Buffer::new(&mut dst);
        // SAFETY: four groups of two threads and a live eight-element buffer.
        let result = unsafe {
            functions[0](
                [0, 0, 0, 4, 1, 1].as_ptr(),
                (&raw const globals).cast(),
                ptr::null(),
            )
        };
        assert_eq!(result, 0);
        assert_eq!(dst, std::array::from_fn(|i| i as u32 * 7 + 3));
    });
}

#[test]
fn compute_body_is_inline_and_dispatch_captures_descriptors() {
    let output = compile(Request::new("texture.slang", TEXTURE));
    let cpp = output.targets[0].text().unwrap();
    assert!(cpp.contains("SLANG_FORCE_INLINE void _redslang_impl_0("));
    let dispatch = cpp
        .split_once("int32_t redslang_v1_dispatch_filterPixels(")
        .unwrap()
        .1;
    let setup = dispatch.split_once("redslang_impl_0(&input").unwrap().0;
    assert!(setup.contains("memcpy(globalsBlock, globals,"));
    assert_eq!(setup.matches("redBindTexture(").count(), 2);
}

#[test]
fn large_inline_uniforms_do_not_require_a_large_dispatch_stack() {
    let source = r#"
        uniform uint table[524288];
        RWStructuredBuffer<uint> dst;
        [shader("compute")][numthreads(1,1,1)]
        void lookup() { dst[0] = table[524287]; }
    "#;
    run("large", Request::new("large.slang", source), |functions| {
        let mut dst = [0u32];
        let mut globals = vec![0usize; 524288 / 2 + 2];
        globals[524288 / 2 - 1] = 42usize << 32;
        globals[524288 / 2] = dst.as_mut_ptr() as usize;
        globals[524288 / 2 + 1] = 1;
        // SAFETY: the aligned block holds the inline table and a one-element buffer.
        let status = unsafe {
            functions[0](
                [0, 0, 0, 1, 1, 1].as_ptr(),
                globals.as_ptr().cast(),
                ptr::null(),
            )
        };
        assert_eq!(status, 0);
        assert_eq!(dst, [42]);
    });
}

#[test]
fn aliased_writable_buffers_observe_stores_in_the_same_invocation() {
    let shader = r#"
        RWStructuredBuffer<uint> a;
        [shader("compute")][numthreads(8,1,1)]
        void update(uint3 id : SV_DispatchThreadID, uniform RWStructuredBuffer<uint> b) {
            a[id.x] += id.x;
            b[id.x] = 3u * b[id.x];
        }
    "#;
    run("alias", Request::new("alias.slang", shader), |functions| {
        let mut dst = [5u32; 24];
        let globals = Buffer::new(&mut dst);
        let uniforms = Buffer::new(&mut dst);
        // SAFETY: both descriptors cover the same 24 elements, one per invocation.
        let status = unsafe {
            functions[0](
                [0, 0, 0, 3, 1, 1].as_ptr(),
                (&raw const globals).cast(),
                (&raw const uniforms).cast(),
            )
        };
        assert_eq!(status, 0);
        assert_eq!(dst, std::array::from_fn(|i| (5 + i as u32) * 3));
    });
}
