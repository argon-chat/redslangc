//! Run the generated C++ kernel, including every binary16 input on the normal test path.
use std::ffi::c_void;
use std::fs;
use std::process::Command;

use half::f16;
use redslang::{Compiler, Request, Target};

#[path = "support/adapter.rs"]
mod adapter;
#[cfg(windows)]
#[path = "math/fxc.rs"]
mod fxc;
#[path = "math/gpu.rs"]
mod gpu;

const NAMES: [&str; 8] = [
    "asin",
    "acos",
    "atan",
    "atan2",
    "fast_asin",
    "fast_acos",
    "fast_atan",
    "fast_atan2",
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Precision {
    Half,
    Float,
    Double,
}

impl Precision {
    fn epsilon(self) -> f64 {
        match self {
            Self::Half => f16::EPSILON.to_f64(),
            Self::Float => f64::from(f32::EPSILON),
            Self::Double => f64::EPSILON,
        }
    }

    fn round(self, x: f64) -> f64 {
        match self {
            Self::Half => f16::from_f64(x).to_f64(),
            Self::Float => x as f32 as f64,
            Self::Double => x,
        }
    }

    fn bounds(self) -> [f64; 8] {
        match self {
            Self::Half => [0.002, 0.003, 0.002, 0.003, 0.003, 0.004, 0.002, 0.003],
            Self::Float => [2e-7, 4e-7, 2e-7, 4e-7, 4.2e-6, 1.1e-5, 6.4e-5, 6.4e-5],
            Self::Double => [6e-16, 1e-15, 5e-16, 1e-15, 1.2e-8, 4.2e-10, 1e-9, 1e-9],
        }
    }

    fn kernel(self) -> Request {
        let scalar = match self {
            Self::Half => "half",
            Self::Float => "float",
            Self::Double => "double",
        };
        let storage = if self == Self::Half { "float" } else { scalar };
        Request::new(
            "angles.slang",
            format!(
                r#"
            import default.math;
            RWStructuredBuffer<{storage}> samples;
            [shader("compute")][numthreads(64,1,1)]
            void main(uint id : SV_DispatchThreadID) {{
                uint i = id * 10;
                {scalar} x = {scalar}(samples[i]);
                {scalar} y = {scalar}(samples[i+1]);
                samples[i+2] = asin(x);
                samples[i+3] = acos(x);
                samples[i+4] = atan(x);
                samples[i+5] = atan2(y,x);
                samples[i+6] = fast_asin(x);
                samples[i+7] = fast_acos(x);
                samples[i+8] = fast_atan(x);
                samples[i+9] = fast_atan2(y,x);
            }}"#
            ),
        )
        .entry_point("main")
        .warnings_as_errors(true)
        .report_dynamic_dispatch(true, vec![])
    }
}

type Dispatch = unsafe extern "C" fn(*const u32, *const c_void, *const c_void) -> i32;

fn dispatch<T>(kernel: Dispatch, rows: &mut [[T; 10]]) {
    #[repr(C)]
    struct Buffer<T> {
        data: *mut T,
        len: usize,
    }
    assert_eq!(rows.len() % 64, 0);
    let range = [0, 0, 0, (rows.len() / 64) as u32, 1, 1];
    let buffer = Buffer {
        data: rows.as_mut_ptr().cast::<T>(),
        len: rows.len() * 10,
    };
    // SAFETY: the single RW buffer has ten elements per invocation, no other parameters.
    let status = unsafe { kernel(range.as_ptr(), (&raw const buffer).cast(), std::ptr::null()) };
    assert_eq!(status, 0);
}

fn with_cpp(precision: Precision, check: impl FnOnce(Dispatch)) {
    let output = Compiler::new()
        .unwrap()
        .compile(&precision.kernel().target(Target::Cpp))
        .unwrap();
    let dir = std::env::temp_dir().join(format!(
        "redslang-angles-{precision:?}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("angles.cpp"), &output.targets[0].code).unwrap();
    let file = format!("angles.{}", std::env::consts::DLL_EXTENSION);
    let clang = Command::new("clang++").arg("--version").output().is_ok();
    let mut command = if clang {
        Command::new("clang++")
    } else {
        let mut zig = Command::new("zig");
        zig.arg("c++");
        zig
    };
    // The Windows LLVM distribution omits the half conversion runtime helpers.
    #[cfg(all(windows, target_arch = "x86_64"))]
    if clang && precision == Precision::Half && std::is_x86_feature_detected!("f16c") {
        command.arg("-mf16c");
    }
    if !cfg!(windows) {
        command.arg("-fPIC");
    }
    let build = command
        .current_dir(&dir)
        .args([
            "-std=c++17",
            "-O3",
            "-ffp-contract=off",
            "-shared",
            "angles.cpp",
            "-o",
            &file,
        ])
        .output()
        .expect("math tests require clang++ or zig");
    assert!(
        build.status.success(),
        "{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    // SAFETY: the generated dispatch ABI is fixed and the DLL outlives all worker threads.
    unsafe {
        let lib = libloading::Library::new(dir.join(file)).unwrap();
        check(*lib.get::<Dispatch>(b"redslang_v1_dispatch_main").unwrap());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[derive(Default, Debug, Clone, Copy)]
struct Worst {
    error: f64,
    x: f64,
    y: f64,
}

impl Worst {
    fn record(&mut self, error: f64, x: f64, y: f64) {
        if error > self.error {
            *self = Self { error, x, y };
        }
    }
}

fn report(precision: Precision, worst: [Worst; 8], unary_only: bool) {
    for (i, w) in worst.iter().enumerate() {
        if unary_only && i % 4 == 3 {
            continue;
        }
        let args = if i % 4 == 3 {
            format!("{}, {}", w.y, w.x)
        } else {
            w.x.to_string()
        };
        eprintln!("{precision:?} {}({args}): {:.10e}", NAMES[i], w.error);
        assert!(
            w.error <= precision.bounds()[i],
            "{precision:?} {} {w:?}",
            NAMES[i]
        );
    }
}

fn check_row(row: [f64; 10], worst: &mut [Worst; 8], unary_only: bool) {
    let [x, y, ..] = row;
    let reference = [
        x.asin(),
        x.acos(),
        x.atan(),
        if unary_only || (x == 0.0 && y == 0.0) {
            0.0
        } else {
            (if y == 0.0 { 0.0 } else { y }).atan2(x)
        },
    ];
    for (i, &actual) in row[2..].iter().enumerate() {
        if unary_only && i % 4 == 3 {
            continue;
        }
        let expected = reference[i % 4];
        if expected.is_nan() {
            assert!(actual.is_nan(), "{}({x}, {y}) = {actual}", NAMES[i]);
        } else {
            assert!(actual.is_finite(), "{}({x}, {y}) = {actual}", NAMES[i]);
            worst[i].record((actual - expected).abs(), x, y);
        }
    }
}

#[test]
#[ignore = "all binary32 inputs, run with --release"]
fn exhaustive_float() {
    if cfg!(debug_assertions) {
        panic!("run exhaustive_float with --release");
    }
    with_cpp(Precision::Float, |kernel| {
        std::thread::scope(|scope| {
            let workers = (0..4u64)
                .map(|part| {
                    scope.spawn(move || {
                        let mut rows = vec![[0.0f32; 10]; 4096];
                        let mut worst = [Worst::default(); 8];
                        for base in ((part << 30)..((part + 1) << 30)).step_by(rows.len()) {
                            for (i, row) in rows.iter_mut().enumerate() {
                                row[0] = f32::from_bits(base as u32 + i as u32);
                            }
                            dispatch(kernel, &mut rows);
                            for row in &rows {
                                check_row(row.map(f64::from), &mut worst, true);
                            }
                        }
                        worst
                    })
                })
                .collect::<Vec<_>>();
            let mut worst = [Worst::default(); 8];
            for worker in workers {
                for (w, other) in worst.iter_mut().zip(worker.join().unwrap()) {
                    w.record(other.error, other.x, other.y);
                }
            }
            report(Precision::Float, worst, true);
        })
    });
}

fn grid(p: Precision) -> Vec<[f64; 10]> {
    let mut rows = Vec::new();
    let mut add = |x, y| {
        let mut row = [0.0; 10];
        row[0] = p.round(x);
        row[1] = p.round(y);
        rows.push(row);
    };
    for i in -128..=128 {
        for j in -128..=128 {
            add(f64::from(i) / 128.0, f64::from(j) / 128.0);
        }
    }
    if p == Precision::Half {
        for bits in 0..=u16::MAX {
            add(f16::from_bits(bits).to_f64(), 1.0);
        }
    } else {
        for i in -32768..=32768 {
            let t = f64::from(i) / 32768.0;
            add(t, 1.0);
            if i != 0 {
                add(t.recip(), -1.0);
            }
        }
    }
    let eps = p.epsilon();
    for sign in [-1.0, 1.0] {
        add(sign * eps * 0.125, 1.0);
        if p == Precision::Double {
            for x in [f64::MIN_POSITIVE, f64::MAX, f64::from_bits(1)] {
                add(sign * x, 1.0);
                add(sign * x, -x);
            }
        }
        for x in [0.5, 1.0] {
            add(sign * (x - x * eps * 0.5), 1.0);
            add(sign * (x + x * eps), 1.0);
        }
    }
    let special = [
        0.0,
        -0.0,
        1.0,
        -1.0,
        2.0,
        -2.0,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ];
    for x in special {
        for y in special {
            add(x, y);
        }
    }
    rows.resize(rows.len().next_multiple_of(64), [0.0; 10]);
    rows
}

fn evaluate(p: Precision, samples: &[[f64; 10]]) -> Vec<[f64; 10]> {
    let mut result = samples.to_vec();
    with_cpp(p, |kernel| {
        if p == Precision::Double {
            dispatch(kernel, &mut result);
        } else {
            let mut rows: Vec<_> = samples.iter().map(|r| r.map(|x| x as f32)).collect();
            dispatch(kernel, &mut rows);
            for (dst, src) in result.iter_mut().zip(rows) {
                *dst = src.map(f64::from);
            }
        }
    });
    result
}

#[test]
fn accuracy() {
    for p in [Precision::Half, Precision::Float, Precision::Double] {
        let mut worst = [Worst::default(); 8];
        for row in evaluate(p, &grid(p)) {
            check_row(row, &mut worst, false);
            let [x, y, ..] = row;
            for values in row[2..].chunks_exact(4) {
                if x.abs() < p.epsilon() {
                    assert_eq!(values[0], x);
                    assert_eq!(values[2], x);
                }
                if x == 0.0 || x.abs() == 1.0 {
                    assert_eq!(values[0], p.round(x.asin()));
                    assert_eq!(values[1], p.round(x.acos()));
                }
                if x == 0.0 || x.is_infinite() {
                    assert_eq!(values[2], p.round(x.atan()));
                }
                if (x == 0.0 || y == 0.0) && !x.is_nan() && !y.is_nan() {
                    let angle = if y == 0.0 {
                        if x < 0.0 { std::f64::consts::PI } else { 0.0 }
                    } else {
                        y.atan2(x)
                    };
                    assert_eq!(values[3], p.round(angle));
                }
            }
        }
        report(p, worst, false);
    }
}

#[test]
#[ignore = "reports compile times, run with --release"]
fn import_cost() {
    let mut compiler = Compiler::new().unwrap();
    for expr in ["x", "asin(x)"] {
        for import in ["", "import default.math;"] {
            let source = format!(
                r#"{import}
                [shader("fragment")] float4 fs(float4 x : TEXCOORD0) : SV_Target {{
                    return {expr};
                }}"#
            );
            let req = Request::new("cost.slang", source).target(Target::Wgsl);
            for cached in [false, true] {
                let mut times = Vec::new();
                for i in 0..32 {
                    let start = std::time::Instant::now();
                    if cached {
                        compiler.compile_cached(&req).unwrap();
                    } else {
                        compiler.compile(&req).unwrap();
                    }
                    let elapsed = start.elapsed();
                    if i != 0 {
                        times.push(elapsed);
                        if cached && !import.is_empty() {
                            assert_eq!(compiler.cache_use(), redslang::CacheUse::Hit);
                        }
                    }
                }
                times.sort_unstable();
                eprintln!(
                    "{expr} import={} cached={cached} median={:?}",
                    !import.is_empty(),
                    times[15]
                );
            }
        }
    }
}

#[test]
fn vector_specializations() {
    let mut compiler = Compiler::new().unwrap();
    for scalar in ["half", "float", "double"] {
        for width in 2..=4 {
            let ty = format!("{scalar}{width}");
            let source = format!(
                r#"
                import default.math;
                RWStructuredBuffer<{ty}> values;
                [shader("compute")][numthreads(1,1,1)]
                void angles() {{
                    {ty} x = values[0], y = values[1];
                    values[2] = asin(x)+acos(x)+atan(x)+atan2(y,x);
                    values[3] = fast_asin(x)+fast_acos(x)+fast_atan(x)+fast_atan2(y,x);
                }}"#
            );
            let mut request = Request::new("vectors.slang", source)
                .report_dynamic_dispatch(true, vec![])
                .warnings_as_errors(true)
                .target(Target::Hlsl)
                .target(Target::Spirv)
                .target(Target::Cpp);
            if scalar != "double" {
                request = request.target(Target::Wgsl).target(Target::Metal);
            }
            let output = compiler.compile(&request).unwrap();
            if let Some(wgsl) = output.get(Target::Wgsl) {
                naga::front::wgsl::parse_str(wgsl.text().unwrap()).unwrap();
            }
        }
    }
}
