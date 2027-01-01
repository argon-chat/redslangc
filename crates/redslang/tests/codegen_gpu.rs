//! The generated code against wgpu itself. The HLSL and MSL that wgpu-hal logs for a WGSL pipeline
//! and the binding map of its Vulkan pipeline layouts must equal ours, and pipelines built from
//! the blobs must produce the same pixels and buffers as the WGSL. A test skips when the machine
//! has no adapter with shader passthrough for its backend, unless `REDSLANG_REQUIRE_BACKENDS`
//! (comma-separated: dx12, vulkan, metal) names the backend.

use std::num::{NonZeroU32, NonZeroU64};
use std::sync::{Mutex, OnceLock};

use redslang::codegen::{self as cg, Backend, BlobKey, NoBlobReason, Shader};

#[path = "support/adapter.rs"]
mod adapter;

const SCENE: &str = include_str!("fixtures/codegen/scene.wgsl");
const COMPUTE: &str = include_str!("fixtures/codegen/compute.wgsl");
const FEATURES: &str = include_str!("fixtures/codegen/features.wgsl");
const DEPTH: &str = include_str!("fixtures/codegen/depth.wgsl");
const STORAGE: &str = include_str!("fixtures/codegen/storage.wgsl");
const SIZE: u32 = 64;

struct Capture(Mutex<Vec<String>>);

impl log::Log for Capture {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.target().starts_with("wgpu_hal")
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            let message = record.args().to_string();
            if message.starts_with("Naga generated shader") {
                self.0.lock().unwrap().push(message);
            }
        }
    }

    fn flush(&self) {}
}

static CAPTURE: Capture = Capture(Mutex::new(Vec::new()));

fn logged(message: &str) -> bool {
    CAPTURE.0.lock().unwrap().iter().any(|m| m == message)
}

fn required(backend: &str) -> bool {
    std::env::var("REDSLANG_REQUIRE_BACKENDS")
        .is_ok_and(|list| list.split(',').any(|b| b.trim() == backend))
}

fn skip(backend: &str, why: &str) -> Option<Gpu> {
    assert!(!required(backend), "{backend} is required: {why}");
    eprintln!("skipped: {why}");
    None
}

/// The DX12 tests crash with an access violation when they run at once on the software adapter.
fn dx12_serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
}

fn gpu(backends: wgpu::Backends, name: &str) -> Option<Gpu> {
    gpu_at(backends, name, Some(wgpu::DxcShaderModel::V6_0))
}

/// A DX12 device whose wgpu-hal writes HLSL for `model`, with DXC; for 5.1 with FXC when `None`.
fn gpu_at(
    backends: wgpu::Backends,
    name: &str,
    model: Option<wgpu::DxcShaderModel>,
) -> Option<Gpu> {
    static LOGGER: OnceLock<()> = OnceLock::new();
    LOGGER.get_or_init(|| {
        let _ = log::set_logger(&CAPTURE);
        log::set_max_level(log::LevelFilter::Debug);
    });
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = backends;
    desc.flags = wgpu::InstanceFlags::empty();
    if backends == wgpu::Backends::DX12 {
        let Some(model) = model else {
            desc.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc;
            return device(&wgpu::Instance::new(desc), backends, name);
        };
        let Some(dxc) = cg::Dxc::search_paths().into_iter().find(|p| p.is_file()) else {
            return skip(name, "no dxcompiler for this target");
        };
        desc.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::DynamicDxc {
            dxc_path: dxc.to_string_lossy().into_owned(),
        };
        // SAFETY: the device's own shader model limit still applies; this only caps it at the
        // model the blobs are built for, so wgpu-hal writes the same HLSL.
        desc.backend_options.dx12.force_shader_model =
            unsafe { wgpu::ForceShaderModelToken::with_shader_model(model) };
    }
    device(&wgpu::Instance::new(desc), backends, name)
}

fn device(instance: &wgpu::Instance, backends: wgpu::Backends, name: &str) -> Option<Gpu> {
    let Some(adapter) = adapter::select(instance, backends) else {
        return skip(name, &format!("no {backends:?} adapter"));
    };
    eprintln!("{backends:?} adapter: {}", adapter.get_info().name);
    if !adapter
        .features()
        .contains(wgpu::Features::PASSTHROUGH_SHADERS)
    {
        return skip(
            name,
            &format!("the {backends:?} adapter has no shader passthrough"),
        );
    }
    let wanted = wgpu::Features::PASSTHROUGH_SHADERS
        | wgpu::Features::IMMEDIATES
        | wgpu::Features::TEXTURE_BINDING_ARRAY
        | wgpu::Features::SHADER_EARLY_DEPTH_TEST;
    match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: adapter.features() & wanted,
        required_limits: adapter.limits(),
        ..Default::default()
    })) {
        Ok((device, queue)) => Some(Gpu { device, queue }),
        Err(e) => skip(name, &format!("no {name} device: {e}")),
    }
}

#[derive(Clone, Copy)]
enum Pass {
    Render {
        vs: &'static str,
        fs: &'static str,
        points: bool,
        samples: u32,
        depth: bool,
    },
    Compute(&'static str, [u32; 3]),
}

const fn render(vs: &'static str, fs: &'static str) -> Pass {
    draw(vs, fs, false, 1, false)
}

const fn draw(vs: &'static str, fs: &'static str, points: bool, samples: u32, depth: bool) -> Pass {
    Pass::Render {
        vs,
        fs,
        points,
        samples,
        depth,
    }
}

type Buffers = fn() -> Vec<Option<wgpu::VertexBufferLayout<'static>>>;

struct Case {
    name: &'static str,
    wgsl: &'static str,
    /// Bind group layouts; `None` leaves the group out of the pipeline layout.
    groups: Vec<Option<Vec<wgpu::BindGroupLayoutEntry>>>,
    immediate_size: u32,
    features: wgpu::Features,
    capabilities: &'static [&'static str],
    buffers: Buffers,
    /// Name DX12 vertex variants by fragment input sets rather than by fragment entry points.
    explicit_inputs: bool,
    passes: Vec<Pass>,
    /// Entry points that get no Metal blob, and why.
    no_metal: &'static [(&'static str, &'static str)],
}

const VERTEX_ATTRIBUTES: [wgpu::VertexAttribute; 2] =
    wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4];
const POSITION: [wgpu::VertexAttribute; 1] = wgpu::vertex_attr_array![0 => Float32x2];
const COLOR: [wgpu::VertexAttribute; 1] = wgpu::vertex_attr_array![1 => Float32x4];

fn one_buffer() -> Vec<Option<wgpu::VertexBufferLayout<'static>>> {
    vec![Some(wgpu::VertexBufferLayout {
        array_stride: 24,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &VERTEX_ATTRIBUTES,
    })]
}

/// Position per vertex, a buffer without attributes, then colour per instance.
fn three_buffers() -> Vec<Option<wgpu::VertexBufferLayout<'static>>> {
    vec![
        Some(wgpu::VertexBufferLayout {
            array_stride: 24,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &POSITION,
        }),
        Some(wgpu::VertexBufferLayout {
            array_stride: 16,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[],
        }),
        Some(wgpu::VertexBufferLayout {
            array_stride: 24,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &[wgpu::VertexAttribute {
                offset: 8,
                ..COLOR[0]
            }],
        }),
    ]
}

fn entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    ty: wgpu::BindingType,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty,
        count: None,
    }
}

fn buffer(ty: wgpu::BufferBindingType, has_dynamic_offset: bool) -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty,
        has_dynamic_offset,
        min_binding_size: None,
    }
}

fn texture(sample_type: wgpu::TextureSampleType) -> wgpu::BindingType {
    wgpu::BindingType::Texture {
        sample_type,
        view_dimension: wgpu::TextureViewDimension::D2,
        multisampled: false,
    }
}

fn storage_texture(
    access: wgpu::StorageTextureAccess,
    format: wgpu::TextureFormat,
) -> wgpu::BindingType {
    wgpu::BindingType::StorageTexture {
        access,
        format,
        view_dimension: wgpu::TextureViewDimension::D2,
    }
}

fn cases() -> Vec<Case> {
    use wgpu::{BufferBindingType as B, SamplerBindingType as S, ShaderStages as V};
    let float = wgpu::TextureSampleType::Float { filterable: true };
    let (f, c) = (V::FRAGMENT, V::COMPUTE);
    let scene_groups = || {
        vec![
            Some(vec![entry(
                0,
                V::VERTEX_FRAGMENT,
                buffer(B::Uniform, false),
            )]),
            Some(vec![
                entry(7, f, buffer(B::Uniform, false)),
                entry(0, f, texture(float)),
                entry(3, f, wgpu::BindingType::Sampler(S::Filtering)),
            ]),
            Some(vec![
                entry(1, f, texture(float)),
                entry(2, f, wgpu::BindingType::Sampler(S::Filtering)),
                entry(5, f, texture(wgpu::TextureSampleType::Depth)),
                entry(6, f, wgpu::BindingType::Sampler(S::Comparison)),
            ]),
        ]
    };
    vec![
        Case {
            name: "samplers, non-dense bindings, special constants, points",
            wgsl: SCENE,
            groups: scene_groups(),
            immediate_size: 0,
            features: wgpu::Features::empty(),
            capabilities: &[],
            buffers: one_buffer,
            explicit_inputs: false,
            passes: vec![
                render("vs", "fs"),
                render("vs", "fs_subset"),
                render("vs", "main"),
                draw("vs", "fs_subset", true, 1, false),
            ],
            no_metal: &[],
        },
        Case {
            name: "several vertex buffers, an empty slot, instance step, explicit fragment inputs",
            wgsl: SCENE,
            groups: scene_groups(),
            immediate_size: 0,
            features: wgpu::Features::empty(),
            capabilities: &[],
            buffers: three_buffers,
            explicit_inputs: true,
            passes: vec![render("vs", "main"), render("vs", "fs_subset")],
            no_metal: &[],
        },
        Case {
            name: "conservative depth, multisampled and not",
            wgsl: DEPTH,
            groups: Vec::new(),
            immediate_size: 0,
            features: wgpu::Features::SHADER_EARLY_DEPTH_TEST,
            capabilities: &["EARLY_DEPTH_TEST"],
            buffers: one_buffer,
            explicit_inputs: false,
            passes: vec![
                draw("vs", "fs", false, 1, true),
                draw("vs", "fs", false, 4, true),
            ],
            no_metal: &[],
        },
        Case {
            name: "dynamic offsets, workgroup memory, runtime-sized arrays",
            wgsl: COMPUTE,
            groups: vec![
                Some(vec![
                    entry(0, c, buffer(B::Storage { read_only: true }, false)),
                    entry(1, c, buffer(B::Storage { read_only: false }, false)),
                    entry(2, c, buffer(B::Uniform, true)),
                ]),
                Some(vec![
                    entry(0, c, buffer(B::Storage { read_only: false }, false)),
                    entry(4, c, buffer(B::Storage { read_only: true }, true)),
                ]),
            ],
            immediate_size: 0,
            features: wgpu::Features::empty(),
            capabilities: &[],
            buffers: one_buffer,
            explicit_inputs: false,
            passes: vec![
                Pass::Compute("cs", [4, 1, 1]),
                Pass::Compute("cs_fixed", [4, 2, 1]),
            ],
            no_metal: &[("cs", "workgroup-memory")],
        },
        Case {
            name: "storage textures, an empty group between used ones",
            wgsl: STORAGE,
            groups: vec![
                Some(vec![
                    entry(
                        0,
                        c,
                        storage_texture(
                            wgpu::StorageTextureAccess::WriteOnly,
                            wgpu::TextureFormat::Rgba8Unorm,
                        ),
                    ),
                    entry(
                        1,
                        c,
                        storage_texture(
                            wgpu::StorageTextureAccess::ReadOnly,
                            wgpu::TextureFormat::R32Float,
                        ),
                    ),
                ]),
                None,
                Some(vec![entry(
                    3,
                    c,
                    buffer(B::Storage { read_only: true }, false),
                )]),
            ],
            immediate_size: 0,
            features: wgpu::Features::empty(),
            capabilities: &[],
            buffers: one_buffer,
            explicit_inputs: false,
            passes: vec![Pass::Compute("cs", [8, 8, 1])],
            no_metal: &[],
        },
        Case {
            name: "immediates, binding arrays",
            wgsl: FEATURES,
            groups: vec![Some(vec![
                wgpu::BindGroupLayoutEntry {
                    count: NonZeroU32::new(3),
                    ..entry(0, c, texture(float))
                },
                entry(2, c, buffer(B::Storage { read_only: false }, false)),
            ])],
            immediate_size: 16,
            features: wgpu::Features::IMMEDIATES | wgpu::Features::TEXTURE_BINDING_ARRAY,
            capabilities: &["IMMEDIATES", "TEXTURE_AND_SAMPLER_BINDING_ARRAY"],
            buffers: one_buffer,
            explicit_inputs: false,
            passes: vec![Pass::Compute("cs", [1, 1, 1])],
            no_metal: &[],
        },
    ]
}

fn cg_entry(e: &wgpu::BindGroupLayoutEntry) -> cg::BindingEntry {
    let ty = match e.ty {
        wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset,
            ..
        } => cg::BindingType::UniformBuffer { has_dynamic_offset },
        wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset,
            ..
        } => cg::BindingType::StorageBuffer {
            read_only,
            has_dynamic_offset,
        },
        wgpu::BindingType::Sampler(_) => cg::BindingType::Sampler,
        wgpu::BindingType::Texture { .. } => cg::BindingType::Texture,
        wgpu::BindingType::StorageTexture { access, .. } => cg::BindingType::StorageTexture {
            access: match access {
                wgpu::StorageTextureAccess::ReadOnly => cg::StorageAccess::ReadOnly,
                wgpu::StorageTextureAccess::WriteOnly => cg::StorageAccess::WriteOnly,
                wgpu::StorageTextureAccess::ReadWrite => cg::StorageAccess::ReadWrite,
                wgpu::StorageTextureAccess::Atomic => cg::StorageAccess::Atomic,
            },
        },
        wgpu::BindingType::ExternalTexture => cg::BindingType::ExternalTexture,
        wgpu::BindingType::AccelerationStructure { .. } => cg::BindingType::AccelerationStructure,
    };
    cg::BindingEntry {
        binding: e.binding,
        visibility: [
            (wgpu::ShaderStages::VERTEX, cg::Stages::VERTEX),
            (wgpu::ShaderStages::FRAGMENT, cg::Stages::FRAGMENT),
            (wgpu::ShaderStages::COMPUTE, cg::Stages::COMPUTE),
        ]
        .into_iter()
        .filter(|(w, _)| e.visibility.contains(*w))
        .fold(cg::Stages::default(), |all, (_, s)| all | s),
        ty,
        count: e.count,
    }
}

fn cg_layout(case: &Case) -> cg::PipelineLayout {
    cg::PipelineLayout {
        bind_groups: case
            .groups
            .iter()
            .map(|g| g.iter().flatten().map(cg_entry).collect())
            .collect(),
        immediate_size: case.immediate_size,
    }
}

fn metal_vertex(case: &Case, points: bool) -> cg::MetalVertex {
    cg::MetalVertex {
        buffers: (case.buffers)()
            .iter()
            .map(|b| {
                b.as_ref().map(|b| cg::VertexBufferLayout {
                    array_stride: b.array_stride,
                    step_mode: match b.step_mode {
                        wgpu::VertexStepMode::Vertex => cg::VertexStepMode::Vertex,
                        wgpu::VertexStepMode::Instance => cg::VertexStepMode::Instance,
                    },
                    attributes: b
                        .attributes
                        .iter()
                        .map(|a| cg::VertexAttribute {
                            format: match a.format {
                                wgpu::VertexFormat::Float32x2 => cg::VertexFormat::Float32x2,
                                wgpu::VertexFormat::Float32x4 => cg::VertexFormat::Float32x4,
                                other => unreachable!("{other:?}"),
                            },
                            offset: a.offset,
                            shader_location: a.shader_location,
                        })
                        .collect(),
                })
            })
            .collect(),
        points,
    }
}

fn f32_bytes(values: impl IntoIterator<Item = f32>) -> Vec<u8> {
    values.into_iter().flat_map(f32::to_le_bytes).collect()
}

/// The resources of a case, bound the same way for every run.
struct Bound {
    layout: wgpu::PipelineLayout,
    groups: Vec<Option<(wgpu::BindGroup, Vec<u32>)>>,
    outputs: Vec<wgpu::Buffer>,
    storage_outputs: Vec<wgpu::Texture>,
    vertices: wgpu::Buffer,
    target: wgpu::Texture,
}

fn bind(gpu: &Gpu, case: &Case) -> Bound {
    let device = &gpu.device;
    let layouts: Vec<Option<wgpu::BindGroupLayout>> = case
        .groups
        .iter()
        .map(|entries| {
            entries.as_ref().map(|entries| {
                device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: None,
                    entries,
                })
            })
        })
        .collect();
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &layouts.iter().map(Option::as_ref).collect::<Vec<_>>(),
        immediate_size: case.immediate_size,
    });
    let mut outputs = Vec::new();
    let mut storage_outputs = Vec::new();
    let mut seed = 0;
    let groups = case
        .groups
        .iter()
        .zip(&layouts)
        .map(|(entries, bgl)| {
            let (entries, bgl) = (entries.as_ref()?, bgl.as_ref()?);
            let mut sorted = entries.clone();
            sorted.sort_by_key(|e| e.binding);
            let mut buffers = Vec::new();
            let mut views = Vec::new();
            let mut samplers = Vec::new();
            let mut offsets = Vec::new();
            for e in &sorted {
                seed += 1;
                match e.ty {
                    wgpu::BindingType::Buffer {
                        ty,
                        has_dynamic_offset,
                        ..
                    } => {
                        let writable = ty == wgpu::BufferBindingType::Storage { read_only: false };
                        let data = if writable {
                            vec![0; 1024]
                        } else {
                            f32_bytes((0..256).map(|i| ((i * 7 + seed * 13) % 23) as f32 * 0.125))
                        };
                        let usage = match ty {
                            wgpu::BufferBindingType::Uniform => wgpu::BufferUsages::UNIFORM,
                            _ => wgpu::BufferUsages::STORAGE,
                        };
                        let b = device.create_buffer(&wgpu::BufferDescriptor {
                            label: None,
                            size: data.len() as u64,
                            usage: usage
                                | wgpu::BufferUsages::COPY_DST
                                | wgpu::BufferUsages::COPY_SRC,
                            mapped_at_creation: false,
                        });
                        gpu.queue.write_buffer(&b, 0, &data);
                        if has_dynamic_offset {
                            offsets.push(256);
                        }
                        if writable {
                            outputs.push(b.clone());
                        }
                        buffers.push((e.binding, b, has_dynamic_offset));
                    }
                    wgpu::BindingType::Texture { sample_type, .. } => {
                        let count = e.count.map_or(1, NonZeroU32::get);
                        let list = (0..count)
                            .map(|k| texture_view(gpu, sample_type, seed + k))
                            .collect::<Vec<_>>();
                        views.push((e.binding, list));
                    }
                    wgpu::BindingType::StorageTexture { access, format, .. } => {
                        let t = storage(gpu, format, seed);
                        if access != wgpu::StorageTextureAccess::ReadOnly {
                            storage_outputs.push(t.clone());
                        }
                        views.push((e.binding, vec![t.create_view(&Default::default())]));
                    }
                    wgpu::BindingType::Sampler(kind) => {
                        let linear = kind == wgpu::SamplerBindingType::Filtering;
                        let filter = if linear {
                            wgpu::FilterMode::Linear
                        } else {
                            wgpu::FilterMode::Nearest
                        };
                        samplers.push((
                            e.binding,
                            device.create_sampler(&wgpu::SamplerDescriptor {
                                address_mode_u: wgpu::AddressMode::Repeat,
                                address_mode_v: wgpu::AddressMode::Repeat,
                                mag_filter: filter,
                                min_filter: filter,
                                compare: (kind == wgpu::SamplerBindingType::Comparison)
                                    .then_some(wgpu::CompareFunction::LessEqual),
                                ..Default::default()
                            }),
                        ));
                    }
                    ref other => unreachable!("no resource for {other:?}"),
                }
            }
            let view_refs: Vec<(u32, Vec<&wgpu::TextureView>)> = views
                .iter()
                .map(|(b, list)| (*b, list.iter().collect()))
                .collect();
            let mut bg_entries: Vec<wgpu::BindGroupEntry> = Vec::new();
            for (binding, b, dynamic) in &buffers {
                bg_entries.push(wgpu::BindGroupEntry {
                    binding: *binding,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: b,
                        offset: 0,
                        size: if *dynamic { NonZeroU64::new(256) } else { None },
                    }),
                });
            }
            for (binding, list) in &view_refs {
                let e = sorted.iter().find(|e| e.binding == *binding).unwrap();
                bg_entries.push(wgpu::BindGroupEntry {
                    binding: *binding,
                    resource: if e.count.is_some() {
                        wgpu::BindingResource::TextureViewArray(list)
                    } else {
                        wgpu::BindingResource::TextureView(list[0])
                    },
                });
            }
            for (binding, s) in &samplers {
                bg_entries.push(wgpu::BindGroupEntry {
                    binding: *binding,
                    resource: wgpu::BindingResource::Sampler(s),
                });
            }
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: bgl,
                entries: &bg_entries,
            });
            Some((group, offsets))
        })
        .collect();

    let corners = [
        (-0.9f32, -0.9f32),
        (0.6, -0.8),
        (-0.7, 0.7),
        (-0.2, -0.5),
        (0.9, 0.1),
        (0.1, 0.9),
        (-0.95, 0.2),
        (0.3, 0.95),
        (-0.1, -0.95),
        (0.8, 0.8),
        (-0.8, 0.4),
        (0.2, -0.3),
    ];
    let vertex_data = f32_bytes(corners.iter().enumerate().flat_map(|(k, (x, y))| {
        [
            *x,
            *y,
            1.0 - k as f32 * 0.07,
            0.3 + k as f32 * 0.05,
            0.6,
            1.0,
        ]
    }));
    let vertices = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: vertex_data.len() as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    gpu.queue.write_buffer(&vertices, 0, &vertex_data);
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: extent(),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    Bound {
        layout,
        groups,
        outputs,
        storage_outputs,
        vertices,
        target,
    }
}

fn extent() -> wgpu::Extent3d {
    wgpu::Extent3d {
        width: SIZE,
        height: SIZE,
        depth_or_array_layers: 1,
    }
}

/// A SIZE x SIZE storage texture of a 4-byte `format`, filled from `seed`.
fn storage(gpu: &Gpu, format: wgpu::TextureFormat, seed: u32) -> wgpu::Texture {
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: extent(),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::STORAGE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let data = f32_bytes((0..SIZE * SIZE).map(|i| ((i * 31 + seed * 7) % 97) as f32 * 0.0625));
    gpu.queue.write_texture(
        texture.as_image_copy(),
        &data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(SIZE * 4),
            rows_per_image: None,
        },
        extent(),
    );
    texture
}

fn texture_view(gpu: &Gpu, sample_type: wgpu::TextureSampleType, seed: u32) -> wgpu::TextureView {
    let depth = sample_type == wgpu::TextureSampleType::Depth;
    let size = wgpu::Extent3d {
        width: 16,
        height: 16,
        depth_or_array_layers: 1,
    };
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: if depth {
            wgpu::TextureFormat::Depth32Float
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        },
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = texture.create_view(&Default::default());
    if depth {
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.6),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        gpu.queue.submit([encoder.finish()]);
    } else {
        let data: Vec<u8> = (0..16u32 * 16)
            .flat_map(|i| {
                let v = (i % 16) * 37 + (i / 16) * 101 + seed * 53;
                [
                    (v * 13 % 256) as u8,
                    (v * 7 % 256) as u8,
                    (i * 3 % 256) as u8,
                    255,
                ]
            })
            .collect();
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(16 * 4),
                rows_per_image: None,
            },
            size,
        );
    }
    view
}

enum Readback<'a> {
    Buffer(&'a wgpu::Buffer),
    /// A SIZE x SIZE texture of 4 bytes per texel.
    Texture(&'a wgpu::Texture),
}

fn read(gpu: &Gpu, encoder: &mut wgpu::CommandEncoder, source: Readback<'_>) -> wgpu::Buffer {
    let size = match source {
        Readback::Buffer(b) => b.size(),
        Readback::Texture(_) => u64::from(SIZE * SIZE * 4),
    };
    let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    match source {
        Readback::Buffer(b) => encoder.copy_buffer_to_buffer(b, 0, &staging, 0, size),
        Readback::Texture(t) => encoder.copy_texture_to_buffer(
            t.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(SIZE * 4),
                    rows_per_image: None,
                },
            },
            t.size(),
        ),
    }
    staging
}

fn attachment(gpu: &Gpu, format: wgpu::TextureFormat, samples: u32) -> wgpu::TextureView {
    gpu.device
        .create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent(),
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
        .create_view(&Default::default())
}

/// Runs one pass with the stages given as (module, entry point name) and returns what it wrote.
fn run(
    gpu: &Gpu,
    case: &Case,
    bound: &Bound,
    pass: Pass,
    stages: &[(&wgpu::ShaderModule, &str)],
) -> Result<Vec<u8>, String> {
    let device = &gpu.device;
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut encoder = device.create_command_encoder(&Default::default());
    for out in &bound.outputs {
        encoder.clear_buffer(out, 0, None);
    }
    let immediates = f32_bytes([0.5, 2.0, 1.5, 0.25]);
    match pass {
        Pass::Render {
            points,
            samples,
            depth,
            ..
        } => {
            let buffers = (case.buffers)();
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: None,
                layout: Some(&bound.layout),
                vertex: wgpu::VertexState {
                    module: stages[0].0,
                    entry_point: Some(stages[0].1),
                    compilation_options: Default::default(),
                    buffers: &buffers,
                },
                primitive: wgpu::PrimitiveState {
                    topology: if points {
                        wgpu::PrimitiveTopology::PointList
                    } else {
                        wgpu::PrimitiveTopology::TriangleList
                    },
                    ..Default::default()
                },
                depth_stencil: depth.then(|| wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Depth32Float,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: samples,
                    ..Default::default()
                },
                fragment: Some(wgpu::FragmentState {
                    module: stages[1].0,
                    entry_point: Some(stages[1].1),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
                }),
                multiview_mask: None,
                cache: None,
            });
            let target = bound.target.create_view(&Default::default());
            let msaa =
                (samples > 1).then(|| attachment(gpu, wgpu::TextureFormat::Rgba8Unorm, samples));
            let depth_view =
                depth.then(|| attachment(gpu, wgpu::TextureFormat::Depth32Float, samples));
            let mut rp = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: msaa.as_ref().unwrap_or(&target),
                    depth_slice: None,
                    resolve_target: msaa.as_ref().map(|_| &target),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.05,
                            g: 0.1,
                            b: 0.15,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: depth_view.as_ref().map(|view| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }
                }),
                ..Default::default()
            });
            rp.set_pipeline(&pipeline);
            for (i, group) in bound.groups.iter().enumerate() {
                if let Some((group, offsets)) = group {
                    rp.set_bind_group(i as u32, group, offsets);
                }
            }
            if case.immediate_size != 0 {
                rp.set_immediates(0, &immediates);
            }
            for (slot, layout) in buffers.iter().enumerate() {
                if layout.is_some() {
                    rp.set_vertex_buffer(slot as u32, bound.vertices.slice(..));
                }
            }
            rp.draw(0..3, 0..1);
            rp.draw(3..12, 1..3);
        }
        Pass::Compute(_, groups) => {
            let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: None,
                layout: Some(&bound.layout),
                module: stages[0].0,
                entry_point: Some(stages[0].1),
                compilation_options: Default::default(),
                cache: None,
            });
            let mut cp = encoder.begin_compute_pass(&Default::default());
            cp.set_pipeline(&pipeline);
            for (i, group) in bound.groups.iter().enumerate() {
                if let Some((group, offsets)) = group {
                    cp.set_bind_group(i as u32, group, offsets);
                }
            }
            if case.immediate_size != 0 {
                cp.set_immediates(0, &immediates);
            }
            cp.dispatch_workgroups(groups[0], groups[1], groups[2]);
        }
    }
    let mut staging = vec![read(gpu, &mut encoder, Readback::Texture(&bound.target))];
    staging.extend(
        bound
            .outputs
            .iter()
            .map(|b| read(gpu, &mut encoder, Readback::Buffer(b))),
    );
    staging.extend(
        bound
            .storage_outputs
            .iter()
            .map(|t| read(gpu, &mut encoder, Readback::Texture(t))),
    );
    gpu.queue.submit([encoder.finish()]);
    for s in &staging {
        s.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
    }
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| e.to_string())?;
    let bytes = staging
        .iter()
        .flat_map(|s| s.slice(..).get_mapped_range().unwrap().to_vec())
        .collect();
    let validation = pollster::block_on(validation.pop());
    let internal = pollster::block_on(internal.pop());
    match validation.or(internal) {
        Some(e) => Err(e.to_string()),
        None => Ok(bytes),
    }
}

fn wgsl_module(gpu: &Gpu, source: &str) -> wgpu::ShaderModule {
    gpu.device
        .create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Wgsl(source.into()),
        })
}

fn shader(case: &Case) -> Shader {
    let options = cg::ParseOptions {
        capabilities: case.capabilities.iter().map(|c| (*c).into()).collect(),
        ..Default::default()
    };
    Shader::parse(case.wgsl, &options).unwrap()
}

fn inputs(shader: &Shader, fs: &str) -> Option<Vec<u32>> {
    shader
        .entry_points()
        .into_iter()
        .find(|e| e.name == fs)
        .and_then(|e| e.input_locations)
}

fn request(
    case: &Case,
    shader: &Shader,
    backend: Backend,
    shader_model: Option<cg::ShaderModel>,
) -> cg::Request {
    let mut request = cg::Request {
        layout: cg_layout(case),
        backends: vec![backend],
        shader_model,
        ..Default::default()
    };
    for pass in &case.passes {
        if let Pass::Render { vs, fs, points, .. } = *pass {
            let v = request.vertex.entry(vs.to_owned()).or_default();
            if case.explicit_inputs {
                v.fragment_inputs.push(inputs(shader, fs).unwrap());
            } else {
                v.fragments.push(fs.to_owned());
            }
            v.metal.push(metal_vertex(case, points));
        }
    }
    request
}

fn blob_module(
    gpu: &Gpu,
    output: &cg::Output,
    name: &str,
    key: impl Fn(&BlobKey) -> bool,
) -> Result<(wgpu::ShaderModule, String), Vec<cg::NoBlob>> {
    let ep = output
        .entry_points
        .iter()
        .find(|e| e.entry_point.name == name)
        .unwrap();
    let blob = ep
        .blobs
        .iter()
        .find(|b| key(&b.key))
        .ok_or_else(|| ep.no_blob.clone())?;
    let workgroup_size = ep.entry_point.workgroup_size.unwrap_or([1, 1, 1]);
    let mut desc = wgpu::ShaderModuleDescriptorPassthrough {
        entry_points: vec![wgpu::PassthroughShaderEntryPoint {
            name: blob.function.clone().into(),
            workgroup_size: (workgroup_size[0], workgroup_size[1], workgroup_size[2]),
        }]
        .into(),
        ..Default::default()
    };
    match blob.backend {
        Backend::Spirv => {
            let words: Vec<u32> = blob
                .code
                .chunks_exact(4)
                .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
                .collect();
            desc.spirv = Some(words.into());
        }
        Backend::Dxil => desc.dxil = Some(blob.code.clone().into()),
        Backend::Metallib => desc.metallib = Some(blob.code.clone().into()),
    }
    // SAFETY: the blob was built from WGSL that wgpu validated for this same layout.
    let module = unsafe { gpu.device.create_shader_module_passthrough(desc) };
    Ok((module, blob.function.clone()))
}

/// Builds every pass of every supported case from WGSL and from `backend`'s blobs and requires
/// the same output; `check` runs after the WGSL pipelines exist and compares the translation.
fn compare(
    gpu: &Gpu,
    backend: Backend,
    shader_model: Option<cg::ShaderModel>,
    check: impl Fn(&Case, &Shader, &cg::PipelineLayout),
) {
    for case in cases() {
        if !gpu.device.features().contains(case.features) {
            eprintln!(
                "skipped `{}`: the device lacks {:?}",
                case.name, case.features
            );
            continue;
        }
        let shader = shader(&case);
        let layout = cg_layout(&case);
        let bound = bind(gpu, &case);
        let wgsl = wgsl_module(gpu, case.wgsl);
        let mut reference = Vec::new();
        for &pass in &case.passes {
            let stages: Vec<(&wgpu::ShaderModule, &str)> = match pass {
                Pass::Render { vs, fs, .. } => vec![(&wgsl, vs), (&wgsl, fs)],
                Pass::Compute(cs, _) => vec![(&wgsl, cs)],
            };
            reference.push(
                run(gpu, &case, &bound, pass, &stages)
                    .unwrap_or_else(|e| panic!("`{}` from WGSL failed: {e}", case.name)),
            );
        }
        check(&case, &shader, &layout);

        let output =
            cg::generate(&shader, &request(&case, &shader, backend, shader_model)).unwrap();
        assert!(
            output.unavailable.is_empty(),
            "`{}`: {:?}",
            case.name,
            output.unavailable
        );
        let mut missing = Vec::new();
        for (&pass, expected) in case.passes.iter().zip(&reference) {
            let modules = match pass {
                Pass::Render {
                    vs,
                    fs,
                    points,
                    samples,
                    ..
                } => {
                    let fs_inputs = inputs(&shader, fs);
                    let vertex = metal_vertex(&case, points).normalized();
                    let vs_module = blob_module(gpu, &output, vs, |k| match k {
                        BlobKey::Any => true,
                        BlobKey::FragmentInputs(set) => *set == fs_inputs,
                        BlobKey::MetalVertex(v) => *v == vertex,
                        BlobKey::Multisampled(_) => false,
                    });
                    let fs_module = blob_module(gpu, &output, fs, |k| match k {
                        BlobKey::Any => true,
                        BlobKey::Multisampled(m) => *m == (samples > 1),
                        _ => false,
                    });
                    vs_module.and_then(|v| Ok(vec![v, fs_module?]))
                }
                Pass::Compute(cs, _) => {
                    blob_module(gpu, &output, cs, |k| *k == BlobKey::Any).map(|m| vec![m])
                }
            };
            let modules = match modules {
                Ok(m) => m,
                Err(no_blob) => {
                    let name = match pass {
                        Pass::Render { vs, .. } => vs,
                        Pass::Compute(cs, _) => cs,
                    };
                    let codes: Vec<&str> = no_blob.iter().map(|n| n.reason.code()).collect();
                    let expected = case
                        .no_metal
                        .iter()
                        .find(|(entry, _)| *entry == name)
                        .filter(|_| backend == Backend::Metallib);
                    match expected {
                        Some((_, code)) if codes == [*code] => missing.push(name),
                        _ => panic!(
                            "`{}`: no {backend:?} blob for `{name}`: {no_blob:?}",
                            case.name
                        ),
                    }
                    continue;
                }
            };
            let stages: Vec<(&wgpu::ShaderModule, &str)> =
                modules.iter().map(|(m, n)| (m, n.as_str())).collect();
            let got = run(gpu, &case, &bound, pass, &stages)
                .unwrap_or_else(|e| panic!("`{}` from {backend:?} blobs failed: {e}", case.name));
            assert!(
                got == *expected,
                "`{}` {pass:?}: {backend:?} blobs differ from the WGSL in {} of {} bytes",
                case.name,
                got.iter().zip(expected).filter(|(a, b)| a != b).count(),
                got.len()
            );
        }
        if backend == Backend::Metallib {
            let expected: Vec<&str> = case.no_metal.iter().map(|(entry, _)| *entry).collect();
            assert_eq!(missing, expected, "`{}`", case.name);
        }
    }
}

impl std::fmt::Debug for Pass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Pass::Render {
                vs,
                fs,
                points,
                samples,
                ..
            } => write!(f, "{vs}+{fs} points={points} samples={samples}"),
            Pass::Compute(cs, _) => write!(f, "{cs}"),
        }
    }
}

#[test]
fn dx12_matches_wgpu_hal() {
    let _serial = dx12_serial();
    let Some(gpu) = gpu(wgpu::Backends::DX12, "dx12") else {
        return;
    };
    compare(&gpu, Backend::Dxil, None, dx12_hlsl(cg::ShaderModel::V6_0));
}

#[test]
fn dx12_at_shader_model_6_5_matches_wgpu_hal() {
    let _serial = dx12_serial();
    let Some(gpu) = gpu_at(
        wgpu::Backends::DX12,
        "dx12",
        Some(wgpu::DxcShaderModel::V6_5),
    ) else {
        return;
    };
    let model = cg::ShaderModel::V6_5;
    compare(&gpu, Backend::Dxil, Some(model), dx12_hlsl(model));
}

/// DXBC from FXC runs through wgpu's DXIL passthrough, as wgpu-hal's own FXC output does.
#[cfg(windows)]
#[test]
fn dx12_at_shader_model_5_1_matches_wgpu_hal_with_fxc() {
    let _serial = dx12_serial();
    let Some(gpu) = gpu_at(wgpu::Backends::DX12, "dx12", None) else {
        return;
    };
    let model = cg::ShaderModel::V5_1;
    compare(&gpu, Backend::Dxil, Some(model), dx12_hlsl(model));
}

/// Requires that wgpu-hal wrote the HLSL we write for `model`, for every stage of the case.
fn dx12_hlsl(model: cg::ShaderModel) -> impl Fn(&Case, &Shader, &cg::PipelineLayout) {
    move |case, shader, layout| {
        for pass in &case.passes {
            let stages = match *pass {
                Pass::Render {
                    vs, fs, samples, ..
                } => vec![
                    (vs, "Vertex", inputs(shader, fs), false),
                    (fs, "Fragment", None, samples > 1),
                ],
                Pass::Compute(cs, _) => vec![(cs, "Compute", None, false)],
            };
            for (name, stage, fs_inputs, multisampled) in stages {
                let (source, translated) = shader
                    .hlsl_at(layout, name, fs_inputs.as_deref(), multisampled, model)
                    .unwrap();
                let message =
                    format!("Naga generated shader for {translated:?} at {stage}:\n{source}");
                assert!(
                    logged(&message),
                    "`{}`: wgpu-hal wrote other HLSL for `{name}`. Ours:\n{source}",
                    case.name
                );
            }
        }
    }
}

// wgpu-hal has no Vulkan backend on Apple platforms without the portability feature.
#[cfg(not(target_vendor = "apple"))]
#[test]
fn vulkan_matches_wgpu_hal() {
    use wgpu::hal::Device as _;

    let Some(gpu) = gpu(wgpu::Backends::VULKAN, "vulkan") else {
        return;
    };
    compare(&gpu, Backend::Spirv, None, |case, _, layout| {
        // SAFETY: the hal objects are created and destroyed here and never used by wgpu-core.
        unsafe {
            let hal = gpu
                .device
                .as_hal::<wgpu::hal::api::Vulkan>()
                .expect("a Vulkan device");
            let bgls: Vec<_> = case
                .groups
                .iter()
                .map(|entries| {
                    let mut sorted = entries.clone()?;
                    sorted.sort_by_key(|e| e.binding);
                    let bgl = hal.create_bind_group_layout(&wgpu::hal::BindGroupLayoutDescriptor {
                        label: None,
                        flags: wgpu::hal::BindGroupLayoutFlags::empty(),
                        entries: &sorted,
                    });
                    Some(bgl.unwrap())
                })
                .collect();
            let refs: Vec<Option<&_>> = bgls.iter().map(Option::as_ref).collect();
            let pipeline_layout = hal
                .create_pipeline_layout(&wgpu::hal::PipelineLayoutDescriptor {
                    label: None,
                    flags: wgpu::hal::PipelineLayoutFlags::FIRST_VERTEX_INSTANCE
                        | wgpu::hal::PipelineLayoutFlags::NUM_WORK_GROUPS,
                    bind_group_layouts: &refs,
                    immediate_size: case.immediate_size,
                })
                .unwrap();
            let theirs = format!("{pipeline_layout:?}");
            let ours = cg::testing::vulkan_binding_map(layout);
            hal.destroy_pipeline_layout(pipeline_layout);
            for bgl in bgls.into_iter().flatten() {
                hal.destroy_bind_group_layout(bgl);
            }
            assert!(
                theirs.contains(&ours),
                "`{}`: wgpu-hal's Vulkan layout differs:\n{theirs}\nours: {ours}",
                case.name
            );
        }
    });
}

/// wgpu-hal writes MSL at the device's language version, not configurable, so the MSL is compared
/// at that version; the blobs themselves (MSL 2.4) are checked by the pixels.
#[test]
fn metal_matches_wgpu_hal() {
    let Some(gpu) = gpu(wgpu::Backends::METAL, "metal") else {
        return;
    };
    compare(&gpu, Backend::Metallib, None, |case, shader, layout| {
        for pass in &case.passes {
            let stages = match *pass {
                Pass::Render { vs, fs, points, .. } => vec![
                    (vs, "Vertex", Some(metal_vertex(case, points))),
                    (fs, "Fragment", None),
                ],
                Pass::Compute(cs, _) => vec![(cs, "Compute", None)],
            };
            for (name, stage, vertex) in stages {
                let prefix =
                    format!("Naga generated shader for entry point '{name}' and stage {stage}\n");
                let candidates: Vec<String> = CAPTURE
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|m| m.starts_with(&prefix))
                    .cloned()
                    .collect();
                // The device's MSL version, from the `// language: metalX.Y` line naga writes.
                let version = candidates
                    .first()
                    .and_then(|m| m[prefix.len()..].lines().next())
                    .and_then(|l| l.strip_prefix("// language: metal"))
                    .and_then(|v| v.split_once('.'))
                    .map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap()))
                    .unwrap_or_else(|| {
                        panic!("`{}`: wgpu-hal logged no MSL for `{name}`", case.name)
                    });
                let (source, _) = shader.msl(layout, name, vertex.as_ref(), version).unwrap();
                assert!(
                    candidates.contains(&format!("{prefix}{source}")),
                    "`{}`: wgpu-hal wrote other MSL for `{name}`. Ours:\n{source}",
                    case.name
                );
            }
        }
    });
    metal_vertex_stage_with_an_unused_runtime_array(&gpu);
}

/// A single-entry-point vertex module keeps an unused runtime-sized array, which moves the vertex
/// buffer sizes in naga's MSL: wgpu runs it from WGSL, and redslang gives no blob for it.
fn metal_vertex_stage_with_an_unused_runtime_array(gpu: &Gpu) {
    let vertex_only = "@group(0) @binding(0) var<storage, read> unused: array<f32>;
        struct VOut { @builtin(position) pos: vec4f, @location(0) color: vec4f }
        @vertex fn vs(@location(0) p: vec2f, @location(1) c: vec4f) -> VOut {
            return VOut(vec4f(p, 0.0, 1.0), c);
        }";
    let case = Case {
        name: "unused runtime-sized array beside vertex buffers",
        wgsl: vertex_only,
        groups: vec![Some(vec![entry(
            0,
            wgpu::ShaderStages::VERTEX,
            buffer(wgpu::BufferBindingType::Storage { read_only: true }, false),
        )])],
        immediate_size: 0,
        features: wgpu::Features::empty(),
        capabilities: &[],
        buffers: one_buffer,
        explicit_inputs: false,
        passes: Vec::new(),
        no_metal: &[],
    };
    let shader = shader(&case);
    let request = cg::Request {
        vertex: [(
            "vs".to_owned(),
            cg::VertexVariants {
                metal: vec![metal_vertex(&case, false), cg::MetalVertex::default()],
                ..Default::default()
            },
        )]
        .into(),
        ..request(&case, &shader, Backend::Metallib, None)
    };
    let output = cg::generate(&shader, &request).unwrap();
    let vs = &output.entry_points[0];
    assert_eq!(vs.blobs.len(), 1);
    assert_eq!(vs.blobs[0].key, BlobKey::MetalVertex(Default::default()));
    assert_eq!(vs.no_blob.len(), 1);
    assert_eq!(vs.no_blob[0].reason, NoBlobReason::BufferSizes);

    let bound = bind(gpu, &case);
    let module = wgsl_module(gpu, vertex_only);
    let fragment = wgsl_module(
        gpu,
        "@fragment fn fs(@location(0) c: vec4f) -> @location(0) vec4f { return c; }",
    );
    run(
        gpu,
        &case,
        &bound,
        render("vs", "fs"),
        &[(&module, "vs"), (&fragment, "fs")],
    )
    .unwrap();
}
