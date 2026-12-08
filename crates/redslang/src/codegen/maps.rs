//! The binding maps and naga options wgpu-hal 31.0.1 derives from a pipeline layout: dx12, vulkan
//! and metal `create_pipeline_layout`, and the options of each backend's shader translation.
//! wgpu-core hands hal every group's entries sorted by binding, and an empty group as none.

use std::collections::BTreeMap;

use naga::back::{hlsl, msl, spv};
use naga::proc::{BoundsCheckPolicies, BoundsCheckPolicy};
use naga::{ResourceBinding, ShaderStage};

use super::{BindingEntry, BindingType, PipelineLayout, Stages, StorageAccess, VertexStepMode};
use super::{DXC_ARGUMENTS, Fact, MACOS_MIN, MetalVertex, VertexFormat};

/// Groups as hal sees them: index, entries sorted by binding; empty groups left out.
fn groups(layout: &PipelineLayout) -> impl Iterator<Item = (u32, Vec<&BindingEntry>)> {
    layout
        .bind_groups
        .iter()
        .enumerate()
        .filter(|(_, entries)| !entries.is_empty())
        .map(|(index, entries)| {
            let mut sorted: Vec<&BindingEntry> = entries.iter().collect();
            sorted.sort_by_key(|e| e.binding);
            (index as u32, sorted)
        })
}

fn count(entry: &BindingEntry) -> u32 {
    entry.count.map_or(1, |c| c.get())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Range {
    Cbv,
    Srv,
    Uav,
    Sampler,
}

fn dx12_range(ty: BindingType) -> Range {
    match ty {
        BindingType::Sampler => Range::Sampler,
        BindingType::UniformBuffer { .. } => Range::Cbv,
        BindingType::StorageBuffer {
            read_only: true, ..
        }
        | BindingType::Texture
        | BindingType::AccelerationStructure => Range::Srv,
        BindingType::StorageBuffer {
            read_only: false, ..
        }
        | BindingType::StorageTexture { .. } => Range::Uav,
        BindingType::ExternalTexture => unreachable!("external textures take several ranges"),
    }
}

/// `dx12::Device::create_pipeline_layout` and the options it stores for the HLSL writer.
pub(super) fn hlsl_options(
    layout: &PipelineLayout,
    shader_model: hlsl::ShaderModel,
) -> hlsl::Options {
    let mut binding_map = hlsl::BindingMap::default();
    let mut sampler_buffer_binding_map = hlsl::SamplerIndexBufferBindingMap::default();
    let mut external_texture_binding_map = hlsl::ExternalTextureBindingMap::default();
    let mut bind_cbv = hlsl::BindTarget::default();
    let mut bind_srv = hlsl::BindTarget::default();
    let mut bind_uav = hlsl::BindTarget::default();
    let mut immediates_target = None;
    if layout.immediate_size != 0 {
        immediates_target = Some(bind_cbv);
        bind_cbv.register += 1;
        bind_cbv.space += 1;
    }
    let mut dynamic_storage_buffer_offsets_targets = BTreeMap::new();

    for (group, entries) in groups(layout) {
        let mut dynamic_storage_buffers = 0;
        for entry in &entries {
            let rb = ResourceBinding {
                group,
                binding: entry.binding,
            };
            let count = count(entry);
            if entry.ty == BindingType::ExternalTexture {
                let planes = std::array::from_fn(|_| {
                    let target = bind_srv;
                    bind_srv.register += count;
                    target
                });
                let params = bind_cbv;
                bind_cbv.register += count;
                external_texture_binding_map
                    .insert(rb, hlsl::ExternalTextureBindTarget { planes, params });
                continue;
            }
            let has_dynamic_offset = match entry.ty {
                BindingType::UniformBuffer {
                    has_dynamic_offset: true,
                } => continue,
                BindingType::StorageBuffer {
                    has_dynamic_offset, ..
                } => has_dynamic_offset,
                _ => false,
            };
            let target = match dx12_range(entry.ty) {
                Range::Cbv => &mut bind_cbv,
                Range::Srv => &mut bind_srv,
                Range::Uav => &mut bind_uav,
                Range::Sampler => continue,
            };
            let dynamic_storage_buffer_offsets_index = has_dynamic_offset.then(|| {
                dynamic_storage_buffers += 1;
                dynamic_storage_buffers - 1
            });
            binding_map.insert(
                rb,
                hlsl::BindTarget {
                    binding_array_size: entry.count.map(|c| c.get()),
                    dynamic_storage_buffer_offsets_index,
                    ..*target
                },
            );
            target.register += count;
        }

        let mut sampler_index = 0;
        for entry in entries.iter().filter(|e| e.ty == BindingType::Sampler) {
            binding_map.insert(
                ResourceBinding {
                    group,
                    binding: entry.binding,
                },
                hlsl::BindTarget {
                    space: 255,
                    register: sampler_index,
                    binding_array_size: None,
                    dynamic_storage_buffer_offsets_index: None,
                    restrict_indexing: false,
                },
            );
            sampler_index += 1;
        }
        if sampler_index != 0 {
            sampler_buffer_binding_map.insert(hlsl::SamplerIndexBufferKey { group }, bind_srv);
            bind_srv.register += 1;
        }

        for entry in &entries {
            if entry.ty
                != (BindingType::UniformBuffer {
                    has_dynamic_offset: true,
                })
            {
                continue;
            }
            binding_map.insert(
                ResourceBinding {
                    group,
                    binding: entry.binding,
                },
                hlsl::BindTarget {
                    binding_array_size: entry.count.map(|c| c.get()),
                    restrict_indexing: true,
                    ..bind_cbv
                },
            );
            bind_cbv.register += count(entry);
        }

        if dynamic_storage_buffers > 0 {
            dynamic_storage_buffer_offsets_targets.insert(
                group,
                hlsl::OffsetsBindTarget {
                    space: bind_cbv.space,
                    register: bind_cbv.register,
                    size: dynamic_storage_buffers,
                },
            );
            bind_cbv.register += 1;
        }
    }

    let heap_target = |register| hlsl::BindTarget {
        space: 0,
        register,
        binding_array_size: None,
        dynamic_storage_buffer_offsets_index: None,
        restrict_indexing: false,
    };
    hlsl::Options {
        shader_model,
        binding_map,
        fake_missing_bindings: false,
        // wgpu-core always asks for FIRST_VERTEX_INSTANCE | NUM_WORK_GROUPS.
        special_constants_binding: Some(bind_cbv),
        immediates_target,
        dynamic_storage_buffer_offsets_targets,
        zero_initialize_workgroup_memory: true,
        restrict_indexing: true,
        sampler_heap_target: hlsl::SamplerHeapBindTargets {
            standard_samplers: heap_target(0),
            comparison_samplers: heap_target(2048),
        },
        sampler_buffer_binding_map,
        external_texture_binding_map,
        force_loop_bounding: true,
        task_dispatch_limits: None,
        mesh_shader_primitive_indices_clamp: true,
        ray_query_initialization_tracking: true,
    }
}

/// `vulkan::Device::create_bind_group_layout` and `create_pipeline_layout`: bindings renumbered
/// densely per group, four slots for an external texture.
pub fn spv_binding_map(layout: &PipelineLayout) -> spv::BindingMap {
    let mut map = spv::BindingMap::default();
    for (group, entries) in groups(layout) {
        let mut next = 0;
        for entry in entries {
            let external_texture = entry.ty == BindingType::ExternalTexture;
            map.insert(
                ResourceBinding {
                    group,
                    binding: entry.binding,
                },
                spv::BindingInfo {
                    descriptor_set: group,
                    binding: next,
                    binding_array_size: if external_texture {
                        None
                    } else {
                        entry.count.map(|c| c.get())
                    },
                    external_texture,
                },
            );
            next += if external_texture { 4 } else { 1 };
        }
    }
    map
}

/// The SPIR-V capabilities wgpu-hal allows on a device with exactly the features behind
/// `caps`. Those it adds for device properties rather than features (Int8 and the DotProduct
/// set, which make naga use native packed dot products) are left out, so naga polyfills.
pub(super) fn spirv_capabilities(caps: naga::valid::Capabilities) -> Vec<spv::Capability> {
    use naga::valid::Capabilities as C;
    use spv::Capability as S;
    let mut list = vec![
        S::Shader,
        S::Matrix,
        S::Sampled1D,
        S::Image1D,
        S::ImageQuery,
        S::DerivativeControl,
        S::StorageImageExtendedFormats,
    ];
    let mut add = |when: bool, more: &[S]| {
        if when {
            list.extend_from_slice(more);
        }
    };
    add(
        caps.contains(C::CUBE_ARRAY_TEXTURES),
        &[S::SampledCubeArray],
    );
    add(
        caps.contains(C::MULTISAMPLED_SHADING),
        &[S::SampleRateShading],
    );
    add(caps.contains(C::MULTIVIEW), &[S::MultiView]);
    add(caps.contains(C::PRIMITIVE_INDEX), &[S::Geometry]);
    add(
        caps.intersects(C::SUBGROUP | C::SUBGROUP_VERTEX_STAGE),
        &[
            S::GroupNonUniform,
            S::GroupNonUniformVote,
            S::GroupNonUniformArithmetic,
            S::GroupNonUniformBallot,
            S::GroupNonUniformShuffle,
            S::GroupNonUniformShuffleRelative,
            S::GroupNonUniformQuad,
        ],
    );
    add(
        caps.intersects(
            C::TEXTURE_AND_SAMPLER_BINDING_ARRAY_NON_UNIFORM_INDEXING
                | C::STORAGE_TEXTURE_BINDING_ARRAY_NON_UNIFORM_INDEXING
                | C::BUFFER_BINDING_ARRAY_NON_UNIFORM_INDEXING,
        ),
        &[S::ShaderNonUniform],
    );
    add(caps.contains(C::SHADER_INT64), &[S::Int64]);
    add(caps.contains(C::SHADER_FLOAT16), &[S::Float16]);
    add(caps.contains(C::FLOAT64), &[S::Float64]);
    add(caps.contains(C::SHADER_INT16), &[S::Int16]);
    add(
        caps.intersects(
            C::SHADER_INT64_ATOMIC_ALL_OPS
                | C::SHADER_INT64_ATOMIC_MIN_MAX
                | C::TEXTURE_INT64_ATOMIC,
        ),
        &[S::Int64Atomics],
    );
    add(caps.contains(C::TEXTURE_INT64_ATOMIC), &[S::Int64ImageEXT]);
    add(caps.contains(C::RAY_QUERY), &[S::RayQueryKHR]);
    add(
        caps.contains(C::SHADER_FLOAT32_ATOMIC),
        &[S::AtomicFloat32AddEXT],
    );
    add(caps.contains(C::CLIP_DISTANCES), &[S::ClipDistance]);
    add(
        caps.intersects(C::SHADER_BARYCENTRICS | C::PER_VERTEX),
        &[S::FragmentBarycentricKHR],
    );
    add(caps.contains(C::DRAW_INDEX), &[S::DrawParameters]);
    list
}

pub(super) fn restrict() -> BoundsCheckPolicies {
    BoundsCheckPolicies {
        index: BoundsCheckPolicy::Restrict,
        buffer: BoundsCheckPolicy::Restrict,
        image_load: BoundsCheckPolicy::Restrict,
        binding_array: BoundsCheckPolicy::Unchecked,
    }
}

/// The fixed SPIR-V target: wgpu-hal's options for a device of the oldest Vulkan version that
/// takes `lang_version`, without robustness features or native workgroup zero-initialisation.
/// `LABEL_VARYINGS` is off, as wgpu-hal has it on Qualcomm; it only adds names.
pub(super) fn spv_options(
    layout: &PipelineLayout,
    caps: naga::valid::Capabilities,
    lang_version: (u8, u8),
) -> spv::Options<'static> {
    spv::Options {
        lang_version,
        flags: spv::WriterFlags::FORCE_POINT_SIZE,
        capabilities: Some(spirv_capabilities(caps).into_iter().collect()),
        bounds_check_policies: restrict(),
        zero_initialize_workgroup_memory: spv::ZeroInitializeWorkgroupMemoryMode::Polyfill,
        force_loop_bounding: true,
        ray_query_initialization_tracking: true,
        use_storage_input_output_16: false,
        fake_missing_bindings: false,
        binding_map: spv_binding_map(layout),
        debug_info: None,
        task_dispatch_limits: None,
        mesh_shader_primitive_indices_clamp: true,
        trace_ray_argument_validation: true,
        emit_int_div_checks: true,
    }
}

fn stage_bit(stage: ShaderStage) -> Stages {
    match stage {
        ShaderStage::Vertex => Stages::VERTEX,
        ShaderStage::Fragment => Stages::FRAGMENT,
        _ => Stages::COMPUTE,
    }
}

/// `metal::Device::create_pipeline_layout`: one stage's slots, counted over the entries visible
/// to it, after the immediates buffer and before the sizes buffer.
pub(super) fn msl_resources(
    layout: &PipelineLayout,
    stage: ShaderStage,
) -> msl::EntryPointResources {
    let stage_bit = stage_bit(stage);
    let (mut buffers, mut textures, mut samplers) = (0u32, 0u32, 0u32);
    let mut immediates_buffer = None;
    if layout.immediate_size != 0 {
        immediates_buffer = Some(buffers as msl::Slot);
        buffers += 1;
    }
    let mut need_sizes_buffer = false;
    let mut resources = msl::BindingMap::default();
    for (group, entries) in groups(layout) {
        for entry in entries {
            if !entry.visibility.contains(stage_bit) {
                continue;
            }
            if matches!(entry.ty, BindingType::StorageBuffer { .. }) {
                need_sizes_buffer = true;
            }
            let mut target = msl::BindTarget::default();
            if entry.count.is_some() {
                target.buffer = Some(buffers as msl::Slot);
                buffers += 1;
            } else {
                match entry.ty {
                    BindingType::UniformBuffer { .. } | BindingType::AccelerationStructure => {
                        target.buffer = Some(buffers as msl::Slot);
                        buffers += 1;
                    }
                    BindingType::StorageBuffer { read_only, .. } => {
                        target.buffer = Some(buffers as msl::Slot);
                        buffers += 1;
                        target.mutable = !read_only;
                    }
                    BindingType::Sampler => {
                        target.sampler = Some(msl::BindSamplerTarget::Resource(samplers as _));
                        samplers += 1;
                    }
                    BindingType::Texture => {
                        target.texture = Some(textures as msl::Slot);
                        textures += 1;
                    }
                    BindingType::StorageTexture { access } => {
                        target.texture = Some(textures as msl::Slot);
                        textures += 1;
                        target.mutable = access != StorageAccess::ReadOnly;
                    }
                    BindingType::ExternalTexture => {
                        target.external_texture = Some(msl::BindExternalTextureTarget {
                            planes: [
                                textures as msl::Slot,
                                (textures + 1) as msl::Slot,
                                (textures + 2) as msl::Slot,
                            ],
                            params: buffers as msl::Slot,
                        });
                        textures += 3;
                        buffers += 1;
                    }
                }
            }
            resources.insert(
                ResourceBinding {
                    group,
                    binding: entry.binding,
                },
                target,
            );
        }
    }
    let sizes_buffer =
        (need_sizes_buffer || stage == ShaderStage::Vertex).then_some(buffers as msl::Slot);
    msl::EntryPointResources {
        immediates_buffer,
        sizes_buffer,
        resources,
    }
}

/// Storage buffer binding arrays and their lengths, as the Metal layout records them.
pub(super) fn msl_binding_array_lengths(
    layout: &PipelineLayout,
) -> naga::FastHashMap<ResourceBinding, u32> {
    let mut map = naga::FastHashMap::default();
    for (group, entries) in groups(layout) {
        for entry in entries {
            if let (Some(count), BindingType::StorageBuffer { .. }) = (entry.count, entry.ty) {
                map.insert(
                    ResourceBinding {
                        group,
                        binding: entry.binding,
                    },
                    count.get(),
                );
            }
        }
    }
    map
}

/// wgpu-hal's Metal options for a naga module with all runtime checks on.
pub(super) fn msl_options(
    layout: &PipelineLayout,
    stage: ShaderStage,
    entry_point: &str,
    lang_version: (u8, u8),
) -> msl::Options {
    msl::Options {
        lang_version,
        inline_samplers: Default::default(),
        spirv_cross_compatibility: false,
        fake_missing_bindings: false,
        per_entry_point_map: msl::EntryPointResourceMap::from([(
            entry_point.to_owned(),
            msl_resources(layout, stage),
        )]),
        bounds_check_policies: restrict(),
        zero_initialize_workgroup_memory: true,
        force_loop_bounding: true,
        task_dispatch_limits: None,
        mesh_shader_primitive_indices_clamp: true,
        emit_int_div_checks: true,
        ray_query_initialization_tracking: true,
    }
}

/// Vertex buffer `i` is pulled from buffer slot 30 - i (`MAX_BUFFERS - 1 - i`).
pub(super) fn msl_vertex_buffer_mappings(vertex: &MetalVertex) -> Vec<msl::VertexBufferMapping> {
    vertex
        .buffers
        .iter()
        .enumerate()
        .filter_map(|(i, buffer)| {
            let buffer = buffer.as_ref()?;
            let stride = if buffer.array_stride > 0 {
                buffer.array_stride
            } else {
                buffer
                    .attributes
                    .iter()
                    .map(|a| a.offset + a.format.naga().size())
                    .max()
                    .unwrap_or(0)
            };
            Some(msl::VertexBufferMapping {
                id: 30 - i as u32,
                stride: stride as u32,
                step_mode: match (buffer.array_stride == 0, buffer.step_mode) {
                    (true, _) => msl::VertexBufferStepMode::Constant,
                    (false, VertexStepMode::Vertex) => msl::VertexBufferStepMode::ByVertex,
                    (false, VertexStepMode::Instance) => msl::VertexBufferStepMode::ByInstance,
                },
                attributes: buffer
                    .attributes
                    .iter()
                    .map(|a| msl::AttributeMapping {
                        shader_location: a.shader_location,
                        offset: a.offset as u32,
                        format: a.format.naga(),
                    })
                    .collect(),
            })
        })
        .collect()
}

fn policy(policy: BoundsCheckPolicy) -> Fact {
    Fact::Text(
        match policy {
            BoundsCheckPolicy::Restrict => "restrict",
            BoundsCheckPolicy::ReadZeroSkipWrite => "read-zero-skip-write",
            BoundsCheckPolicy::Unchecked => "unchecked",
        }
        .into(),
    )
}

fn bounds_facts(policies: &BoundsCheckPolicies) -> [(&'static str, Fact); 4] {
    [
        ("index-bounds-checks", policy(policies.index)),
        ("buffer-bounds-checks", policy(policies.buffer)),
        ("image-load-bounds-checks", policy(policies.image_load)),
        (
            "binding-array-bounds-checks",
            policy(policies.binding_array),
        ),
    ]
}

/// What a host can check about the SPIR-V target.
pub(super) fn spv_facts(options: &spv::Options) -> Vec<(&'static str, Fact)> {
    let (major, minor) = options.lang_version;
    let mut capabilities: Vec<String> = options
        .capabilities
        .iter()
        .flatten()
        .map(|c| format!("{c:?}"))
        .collect();
    capabilities.sort();
    let flag = |f| Fact::Flag(options.flags.contains(f));
    let mut facts = vec![
        ("version", Fact::Text(format!("{major}.{minor}"))),
        ("capabilities", Fact::List(capabilities)),
    ];
    facts.extend(bounds_facts(&options.bounds_check_policies));
    facts.extend([
        (
            "zero-initialize-workgroup-memory",
            Fact::Text(
                match options.zero_initialize_workgroup_memory {
                    spv::ZeroInitializeWorkgroupMemoryMode::Native => "native",
                    spv::ZeroInitializeWorkgroupMemoryMode::Polyfill => "polyfill",
                    spv::ZeroInitializeWorkgroupMemoryMode::None => "none",
                }
                .into(),
            ),
        ),
        (
            "storage-input-output-16",
            Fact::Flag(options.use_storage_input_output_16),
        ),
        ("label-varyings", flag(spv::WriterFlags::LABEL_VARYINGS)),
        ("force-point-size", flag(spv::WriterFlags::FORCE_POINT_SIZE)),
        (
            "force-loop-bounding",
            Fact::Flag(options.force_loop_bounding),
        ),
        ("int-div-checks", Fact::Flag(options.emit_int_div_checks)),
    ]);
    facts
}

/// What a host can check about the DXIL target; with `fxc`, of DXBC that FXC compiled.
pub(super) fn hlsl_facts(options: &hlsl::Options, fxc: bool) -> Vec<(&'static str, Fact)> {
    let (compiler, arguments) = if fxc {
        ("fxc-flags", super::FXC_FLAGS)
    } else {
        ("arguments", DXC_ARGUMENTS)
    };
    vec![
        (
            "shader-model",
            Fact::Text(options.shader_model.to_str().replace('_', ".")),
        ),
        ("16-bit-types", Fact::Flag(false)),
        (
            compiler,
            Fact::List(arguments.iter().map(|a| (*a).into()).collect()),
        ),
        ("restrict-indexing", Fact::Flag(options.restrict_indexing)),
        (
            "zero-initialize-workgroup-memory",
            Fact::Flag(options.zero_initialize_workgroup_memory),
        ),
        (
            "force-loop-bounding",
            Fact::Flag(options.force_loop_bounding),
        ),
    ]
}

/// What a host can check about the metallib target.
pub(super) fn msl_facts(options: &msl::Options) -> Vec<(&'static str, Fact)> {
    let (major, minor) = options.lang_version;
    let mut facts = vec![
        ("msl", Fact::Text(format!("{major}.{minor}"))),
        ("macos", Fact::Text(MACOS_MIN.into())),
        ("arguments", Fact::List(super::metal::arguments())),
    ];
    facts.extend(bounds_facts(&options.bounds_check_policies));
    facts.extend([
        (
            "zero-initialize-workgroup-memory",
            Fact::Flag(options.zero_initialize_workgroup_memory),
        ),
        (
            "force-loop-bounding",
            Fact::Flag(options.force_loop_bounding),
        ),
        ("int-div-checks", Fact::Flag(options.emit_int_div_checks)),
        ("vertex-pulling", Fact::Flag(true)),
    ]);
    facts
}

pub(super) fn is_float64(format: VertexFormat) -> bool {
    matches!(
        format,
        VertexFormat::Float64
            | VertexFormat::Float64x2
            | VertexFormat::Float64x3
            | VertexFormat::Float64x4
    )
}
