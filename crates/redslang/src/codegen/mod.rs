//! WGSL to the blobs wgpu's backends would build from it: SPIR-V for Vulkan, DXIL for DX12 and
//! metallibs for Metal, translated by naga with the binding maps wgpu-hal derives from the
//! pipeline layout, so that each blob can replace the WGSL through wgpu's shader passthrough.

mod dxc;
mod maps;
mod metal;
mod reflect;
mod wgsl;

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU32;
use std::path::PathBuf;

use naga::back::{hlsl, msl, spv};
use naga::valid::{Capabilities, ModuleInfo, ValidationFlags, Validator};
use naga::{AddressSpace, Module, ShaderStage, TypeInner};
use sha2::{Digest, Sha256};

pub use dxc::{DXC_VARIABLE, Dxc, FXC_FLAGS, Fxc};
pub use hlsl::ShaderModel;
pub use metal::{MACOS_MIN, MSL_VERSION};
pub use reflect::{
    EntryUse, Global, Io, Member, ModuleReflection, Sample, StructLayout, WgslType, reflect_wgsl,
};

/// The naga release the blobs are translated with, as pinned in this crate's manifest.
pub const NAGA_VERSION: &str = "31.0.1";

/// Version of the binding maps copied from wgpu-hal; bumped whenever they change.
pub const BINDING_SCHEME: u32 = 1;

/// The DXIL shader model when a request names none, with 16-bit types off.
const HLSL_SHADER_MODEL: hlsl::ShaderModel = hlsl::ShaderModel::V6_0;

/// DXC arguments besides `-E` and `-T`: wgpu-hal's, without debug information.
pub const DXC_ARGUMENTS: &[&str] = &["-HV", "2018", "-no-warnings", "-Ges"];

/// Override values the blobs are built with: every override at its default.
pub const PIPELINE_CONSTANTS: &str = "defaults";

/// `xcrun` arguments for metallibs, besides the input and output.
pub fn metal_arguments() -> Vec<String> {
    metal::arguments()
}

/// Something the request or the shader got wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// naga could not parse the WGSL; its report, with source excerpts.
    Parse(String),
    /// naga rejected the module; its report, with source excerpts.
    Validation(String),
    /// The pipeline layout does not describe what an entry point uses, or is not valid itself.
    Layout(String),
    /// The request names something the shader does not have, or asks for something unsupported.
    Request(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Parse(m) | Error::Validation(m) | Error::Layout(m) | Error::Request(m) => {
                f.write_str(m)
            }
        }
    }
}

impl std::error::Error for Error {}

/// Shader stages, as WebGPU's `GPUShaderStage` flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Stages(pub u32);

impl Stages {
    /// `GPUShaderStage.VERTEX`.
    pub const VERTEX: Stages = Stages(1);
    /// `GPUShaderStage.FRAGMENT`.
    pub const FRAGMENT: Stages = Stages(2);
    /// `GPUShaderStage.COMPUTE`.
    pub const COMPUTE: Stages = Stages(4);

    /// Whether every stage in `other` is in `self`.
    pub fn contains(self, other: Stages) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for Stages {
    type Output = Stages;
    fn bitor(self, other: Stages) -> Stages {
        Stages(self.0 | other.0)
    }
}

/// Access of a storage texture binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StorageAccess {
    /// `read-only`.
    ReadOnly,
    /// `write-only`.
    WriteOnly,
    /// `read-write`.
    ReadWrite,
    /// wgpu's `atomic`.
    Atomic,
}

impl StorageAccess {
    /// The WebGPU name, `read-only` etc.
    pub fn name(self) -> &'static str {
        match self {
            StorageAccess::ReadOnly => "read-only",
            StorageAccess::WriteOnly => "write-only",
            StorageAccess::ReadWrite => "read-write",
            StorageAccess::Atomic => "atomic",
        }
    }
}

/// What a binding holds, to the extent the binding maps depend on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BindingType {
    /// A uniform buffer.
    UniformBuffer {
        /// Bound with a dynamic offset.
        has_dynamic_offset: bool,
    },
    /// A storage buffer.
    StorageBuffer {
        /// `read-only-storage`.
        read_only: bool,
        /// Bound with a dynamic offset.
        has_dynamic_offset: bool,
    },
    /// A sampler of any kind.
    Sampler,
    /// A sampled texture of any kind.
    Texture,
    /// A storage texture.
    StorageTexture {
        /// Its access mode.
        access: StorageAccess,
    },
    /// An external texture.
    ExternalTexture,
    /// A ray tracing acceleration structure.
    AccelerationStructure,
}

/// One entry of a bind group layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BindingEntry {
    /// `@binding` in the shader.
    pub binding: u32,
    /// Stages that see the binding.
    pub visibility: Stages,
    /// What it holds.
    pub ty: BindingType,
    /// Number of elements for a binding array.
    pub count: Option<NonZeroU32>,
}

/// A pipeline layout: bind group layouts by group index (empty for a gap), and immediate size.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PipelineLayout {
    /// Entries of each group, in any order.
    pub bind_groups: Vec<Vec<BindingEntry>>,
    /// Bytes of immediate data.
    pub immediate_size: u32,
}

impl PipelineLayout {
    /// The same layout with each group's entries sorted by binding.
    pub fn normalized(&self) -> PipelineLayout {
        let mut layout = self.clone();
        for group in &mut layout.bind_groups {
            group.sort_by_key(|e| e.binding);
        }
        layout
    }

    /// sha256 (hex) of the normalized layout: equal for layouts the blobs cannot tell apart.
    pub fn hash(&self) -> String {
        let mut text = format!("immediates {}\n", self.immediate_size);
        for (index, group) in self.normalized().bind_groups.iter().enumerate() {
            text.push_str(&format!("group {index}\n"));
            for e in group {
                let kind = match e.ty {
                    BindingType::UniformBuffer { has_dynamic_offset } => {
                        format!("uniform dynamic={has_dynamic_offset}")
                    }
                    BindingType::StorageBuffer {
                        read_only,
                        has_dynamic_offset,
                    } => format!("storage read-only={read_only} dynamic={has_dynamic_offset}"),
                    BindingType::Sampler => "sampler".into(),
                    BindingType::Texture => "texture".into(),
                    BindingType::StorageTexture { access } => {
                        format!("storage-texture {}", access.name())
                    }
                    BindingType::ExternalTexture => "external-texture".into(),
                    BindingType::AccelerationStructure => "acceleration-structure".into(),
                };
                let count = e.count.map_or(0, NonZeroU32::get);
                text.push_str(&format!(
                    "binding {} visibility {} count {count} {kind}\n",
                    e.binding, e.visibility.0
                ));
            }
        }
        Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn check(&self) -> Result<(), Error> {
        for (index, group) in self.bind_groups.iter().enumerate() {
            for (i, e) in group.iter().enumerate() {
                if group[..i].iter().any(|other| other.binding == e.binding) {
                    return Err(Error::Layout(format!(
                        "group {index} has binding {} twice",
                        e.binding
                    )));
                }
                if e.visibility.0 & !7 != 0 {
                    return Err(Error::Layout(format!(
                        "group {index} binding {}: visibility {} has bits besides VERTEX (1), \
                         FRAGMENT (2) and COMPUTE (4)",
                        e.binding, e.visibility.0
                    )));
                }
            }
        }
        Ok(())
    }
}

/// Step mode of a vertex buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VertexStepMode {
    /// Advances per vertex.
    Vertex,
    /// Advances per instance.
    Instance,
}

macro_rules! vertex_formats {
    ($($name:literal => $variant:ident,)*) => {
        /// A vertex attribute format: WebGPU's `GPUVertexFormat`, and wgpu's 64-bit floats.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum VertexFormat {
            $(#[doc = concat!("`", $name, "`")] $variant,)*
        }

        impl VertexFormat {
            /// Every format.
            pub const ALL: &[VertexFormat] = &[$(VertexFormat::$variant,)*];

            /// The `GPUVertexFormat` name, e.g. `float32x2`.
            pub fn name(self) -> &'static str {
                match self {
                    $(VertexFormat::$variant => $name,)*
                }
            }

            fn naga(self) -> naga_types::VertexFormat {
                match self {
                    $(VertexFormat::$variant => naga_types::VertexFormat::$variant,)*
                }
            }
        }
    };
}

vertex_formats! {
    "uint8" => Uint8,
    "uint8x2" => Uint8x2,
    "uint8x4" => Uint8x4,
    "sint8" => Sint8,
    "sint8x2" => Sint8x2,
    "sint8x4" => Sint8x4,
    "unorm8" => Unorm8,
    "unorm8x2" => Unorm8x2,
    "unorm8x4" => Unorm8x4,
    "snorm8" => Snorm8,
    "snorm8x2" => Snorm8x2,
    "snorm8x4" => Snorm8x4,
    "uint16" => Uint16,
    "uint16x2" => Uint16x2,
    "uint16x4" => Uint16x4,
    "sint16" => Sint16,
    "sint16x2" => Sint16x2,
    "sint16x4" => Sint16x4,
    "unorm16" => Unorm16,
    "unorm16x2" => Unorm16x2,
    "unorm16x4" => Unorm16x4,
    "snorm16" => Snorm16,
    "snorm16x2" => Snorm16x2,
    "snorm16x4" => Snorm16x4,
    "float16" => Float16,
    "float16x2" => Float16x2,
    "float16x4" => Float16x4,
    "float32" => Float32,
    "float32x2" => Float32x2,
    "float32x3" => Float32x3,
    "float32x4" => Float32x4,
    "uint32" => Uint32,
    "uint32x2" => Uint32x2,
    "uint32x3" => Uint32x3,
    "uint32x4" => Uint32x4,
    "sint32" => Sint32,
    "sint32x2" => Sint32x2,
    "sint32x3" => Sint32x3,
    "sint32x4" => Sint32x4,
    "float64" => Float64,
    "float64x2" => Float64x2,
    "float64x3" => Float64x3,
    "float64x4" => Float64x4,
    "unorm10-10-10-2" => Unorm10_10_10_2,
    "unorm8x4-bgra" => Unorm8x4Bgra,
}

impl VertexFormat {
    /// The format with this `GPUVertexFormat` name.
    pub fn from_name(name: &str) -> Option<VertexFormat> {
        Self::ALL.iter().copied().find(|f| f.name() == name)
    }
}

/// One attribute of a vertex buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VertexAttribute {
    /// Format of the attribute.
    pub format: VertexFormat,
    /// Byte offset in the element.
    pub offset: u64,
    /// `@location` it feeds.
    pub shader_location: u32,
}

/// One vertex buffer of a render pipeline.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VertexBufferLayout {
    /// Bytes between elements.
    pub array_stride: u64,
    /// When it advances.
    pub step_mode: VertexStepMode,
    /// Its attributes.
    pub attributes: Vec<VertexAttribute>,
}

/// The render pipeline facts a Metal vertex stage is translated for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MetalVertex {
    /// The pipeline's vertex buffers by slot; `None` for an empty slot.
    pub buffers: Vec<Option<VertexBufferLayout>>,
    /// Point-list topology.
    pub points: bool,
}

impl MetalVertex {
    /// As wgpu-hal sees it: a buffer without attributes is an empty slot (wgpu-core drops it),
    /// and empty slots at the end are left out.
    pub fn normalized(&self) -> MetalVertex {
        let mut buffers: Vec<Option<VertexBufferLayout>> = self
            .buffers
            .iter()
            .map(|b| b.clone().filter(|b| !b.attributes.is_empty()))
            .collect();
        while buffers.last().is_some_and(Option::is_none) {
            buffers.pop();
        }
        MetalVertex {
            buffers,
            points: self.points,
        }
    }
}

/// A pipeline stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stage {
    /// Vertex.
    Vertex,
    /// Fragment.
    Fragment,
    /// Compute.
    Compute,
    /// A stage no blob is built for (`task`, `mesh`, `ray-generation`, ...).
    Unsupported(&'static str),
}

impl Stage {
    /// `vertex`, `fragment`, `compute`, or the unsupported stage's name.
    pub fn name(self) -> &'static str {
        match self {
            Stage::Vertex => "vertex",
            Stage::Fragment => "fragment",
            Stage::Compute => "compute",
            Stage::Unsupported(name) => name,
        }
    }

    fn from_naga(stage: ShaderStage) -> Stage {
        match stage {
            ShaderStage::Vertex => Stage::Vertex,
            ShaderStage::Fragment => Stage::Fragment,
            ShaderStage::Compute => Stage::Compute,
            ShaderStage::Task => Stage::Unsupported("task"),
            ShaderStage::Mesh => Stage::Unsupported("mesh"),
            ShaderStage::RayGeneration => Stage::Unsupported("ray-generation"),
            ShaderStage::Miss => Stage::Unsupported("miss"),
            ShaderStage::AnyHit => Stage::Unsupported("any-hit"),
            ShaderStage::ClosestHit => Stage::Unsupported("closest-hit"),
        }
    }

    fn bit(self) -> Stages {
        match self {
            Stage::Vertex => Stages::VERTEX,
            Stage::Fragment => Stages::FRAGMENT,
            Stage::Compute => Stages::COMPUTE,
            Stage::Unsupported(_) => Stages(0),
        }
    }
}

/// A blob format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Backend {
    /// SPIR-V for Vulkan.
    Spirv,
    /// DXIL for DX12.
    Dxil,
    /// A Metal library.
    Metallib,
}

impl Backend {
    /// Every backend.
    pub const ALL: [Backend; 3] = [Backend::Spirv, Backend::Dxil, Backend::Metallib];

    /// `spirv`, `dxil` or `metallib`.
    pub fn name(self) -> &'static str {
        match self {
            Backend::Spirv => "spirv",
            Backend::Dxil => "dxil",
            Backend::Metallib => "metallib",
        }
    }
}

/// How the WGSL is parsed and validated.
#[derive(Clone, Debug, Default)]
pub struct ParseOptions {
    /// naga validator capabilities by name (`SHADER_FLOAT64`), on top of naga's defaults.
    pub capabilities: Vec<String>,
    /// Blank `subgroups` out of `enable` directives before naga sees them, as a host does on a
    /// device with subgroups, and grant the `SUBGROUP` capability.
    pub subgroups: bool,
}

/// An entry point of the module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryPoint {
    /// Its name in the WGSL.
    pub name: String,
    /// Its stage.
    pub stage: Stage,
    /// `@workgroup_size` of a compute entry point.
    pub workgroup_size: Option<[u32; 3]>,
    /// The `@location`s a fragment entry point reads, sorted.
    pub input_locations: Option<Vec<u32>>,
}

/// A parsed and validated WGSL module.
#[derive(Debug)]
pub struct Shader {
    module: Module,
    info: ModuleInfo,
    capabilities: Capabilities,
}

impl Shader {
    /// Parses and validates `wgsl` the way wgpu-core does for `create_shader_module`.
    pub fn parse(wgsl: &str, options: &ParseOptions) -> Result<Shader, Error> {
        let mut capabilities = Capabilities::default();
        for name in &options.capabilities {
            capabilities |= Capabilities::from_name(name)
                .ok_or_else(|| Error::Request(format!("unknown naga capability `{name}`")))?;
        }
        let text = if options.subgroups {
            capabilities |= Capabilities::SUBGROUP;
            wgsl::blank_enable_subgroups(wgsl)
        } else {
            Cow::Borrowed(wgsl)
        };
        let mut frontend_options = naga::front::wgsl::Options::new();
        frontend_options.capabilities = capabilities;
        let module = naga::front::wgsl::Frontend::new_with_options(frontend_options)
            .parse(&text)
            .map_err(|e| Error::Parse(e.emit_to_string(&text)))?;
        let info = Validator::new(ValidationFlags::all(), capabilities)
            .validate(&module)
            .map_err(|e| Error::Validation(e.emit_to_string(&text)))?;
        Ok(Shader {
            module,
            info,
            capabilities,
        })
    }

    /// The naga capabilities the module was validated with, by name.
    pub fn capabilities(&self) -> Vec<&'static str> {
        self.capabilities
            .iter_names()
            .map(|(name, _)| name)
            .collect()
    }

    /// The SPIR-V version of the fixed target for this module: 1.0, or 1.3 when subgroup
    /// operations are allowed (wgpu offers them only on Vulkan 1.1 devices, which take 1.3).
    pub fn spirv_version(&self) -> (u8, u8) {
        if self.capabilities.contains(Capabilities::SUBGROUP) {
            (1, 3)
        } else {
            (1, 0)
        }
    }

    /// The entry points, in source order.
    pub fn entry_points(&self) -> Vec<EntryPoint> {
        self.module
            .entry_points
            .iter()
            .map(|ep| {
                let stage = Stage::from_naga(ep.stage);
                let workgroup_size = (stage == Stage::Compute).then(|| {
                    self.processed(&ep.name)
                        .map(|(m, _, _)| m.entry_points[0].workgroup_size)
                        .unwrap_or(ep.workgroup_size)
                });
                EntryPoint {
                    name: ep.name.clone(),
                    stage,
                    workgroup_size,
                    input_locations: (stage == Stage::Fragment)
                        .then(|| input_locations(&self.module, &ep.function)),
                }
            })
            .collect()
    }

    fn entry(&self, name: &str) -> Result<(usize, &naga::EntryPoint), Error> {
        self.module
            .entry_points
            .iter()
            .enumerate()
            .find(|(_, ep)| ep.name == name)
            .ok_or_else(|| Error::Request(format!("the shader has no entry point `{name}`")))
    }

    /// The module as wgpu-hal hands it to a backend writer: overrides at their defaults, and
    /// reduced to the one entry point only when naga's `process_overrides` compacts it.
    fn processed(
        &self,
        name: &str,
    ) -> Result<(Cow<'_, Module>, Cow<'_, ModuleInfo>, ShaderStage), String> {
        let (_, ep) = self.entry(name).map_err(|e| e.to_string())?;
        let (module, info) = naga::back::pipeline_constants::process_overrides(
            &self.module,
            &self.info,
            Some((ep.stage, name)),
            &Default::default(),
        )
        .map_err(|e| format!("overrides: {e}"))?;
        Ok((module, info, ep.stage))
    }

    /// Checks that `layout` has a binding for every resource `entry_point` uses, visible to its
    /// stage and of a matching kind, and room for the immediates it uses.
    pub fn check_layout(&self, layout: &PipelineLayout, entry_point: &str) -> Result<(), Error> {
        let (index, ep) = self.entry(entry_point)?;
        let stage = Stage::from_naga(ep.stage);
        if let Stage::Unsupported(_) = stage {
            return Ok(());
        }
        let usage = self.info.get_entry_point(index);
        for (handle, var) in self.module.global_variables.iter() {
            if usage[handle].is_empty() {
                continue;
            }
            let name = var.name.as_deref().unwrap_or("?");
            if var.space == AddressSpace::Immediate {
                let size = self.module.types[var.ty].inner.size(self.module.to_ctx());
                if size > layout.immediate_size {
                    return Err(Error::Layout(format!(
                        "`{entry_point}` uses {size} bytes of immediates (`{name}`), but the \
                         layout has {}",
                        layout.immediate_size
                    )));
                }
            }
            let Some(rb) = var.binding else { continue };
            let entry = layout
                .bind_groups
                .get(rb.group as usize)
                .and_then(|g| g.iter().find(|e| e.binding == rb.binding))
                .ok_or_else(|| {
                    Error::Layout(format!(
                        "`{entry_point}` uses `{name}` at @group({}) @binding({}), which the \
                         layout does not have",
                        rb.group, rb.binding
                    ))
                })?;
            let mismatch = |why: &str| {
                Error::Layout(format!(
                    "@group({}) @binding({}) (`{name}` in `{entry_point}`): {why}",
                    rb.group, rb.binding
                ))
            };
            if !entry.visibility.contains(stage.bit()) {
                return Err(mismatch(&format!(
                    "not visible to the {} stage",
                    stage.name()
                )));
            }
            let mut ty = &self.module.types[var.ty].inner;
            let is_array = if let TypeInner::BindingArray { base, .. } = *ty {
                ty = &self.module.types[base].inner;
                true
            } else {
                false
            };
            if is_array != entry.count.is_some() {
                return Err(mismatch(if is_array {
                    "the shader declares a binding array, the layout has no count"
                } else {
                    "the layout has a count, the shader declares no binding array"
                }));
            }
            let fits = match (var.space, entry.ty) {
                (AddressSpace::Uniform, BindingType::UniformBuffer { .. }) => true,
                (
                    AddressSpace::Storage { access },
                    BindingType::StorageBuffer { read_only, .. },
                ) => !read_only || !access.contains(naga::StorageAccess::STORE),
                (AddressSpace::Handle, kind) => match (ty, kind) {
                    (TypeInner::Sampler { .. }, BindingType::Sampler) => true,
                    (
                        TypeInner::AccelerationStructure { .. },
                        BindingType::AccelerationStructure,
                    ) => true,
                    (TypeInner::Image { class, .. }, kind) => match class {
                        naga::ImageClass::Storage { .. } => {
                            matches!(kind, BindingType::StorageTexture { .. })
                        }
                        naga::ImageClass::External => kind == BindingType::ExternalTexture,
                        _ => kind == BindingType::Texture,
                    },
                    _ => false,
                },
                _ => false,
            };
            if !fits {
                return Err(mismatch(&format!(
                    "the layout has {:?}, which does not fit the shader's declaration",
                    entry.ty
                )));
            }
        }
        Ok(())
    }

    /// SPIR-V for `entry_point` with the fixed target and the Vulkan binding map of `layout`.
    pub fn spirv(&self, layout: &PipelineLayout, entry_point: &str) -> Result<Vec<u32>, String> {
        let (module, info, stage) = self.processed(entry_point)?;
        let options = maps::spv_options(layout, self.capabilities, self.spirv_version());
        let pipeline = spv::PipelineOptions {
            shader_stage: stage,
            entry_point: entry_point.to_owned(),
        };
        spv::write_vec(&module, &info, &options, Some(&pipeline)).map_err(|e| e.to_string())
    }

    /// HLSL for `entry_point` and the name of its function, as wgpu-hal's DX12 backend writes it
    /// for `layout`. A vertex stage drops the outputs a fragment stage reading `fragment_inputs`
    /// does not read; `None` keeps them all, as for a pipeline without a fragment stage.
    pub fn hlsl(
        &self,
        layout: &PipelineLayout,
        entry_point: &str,
        fragment_inputs: Option<&[u32]>,
        multisampled: bool,
    ) -> Result<(String, String), String> {
        self.hlsl_at(
            layout,
            entry_point,
            fragment_inputs,
            multisampled,
            HLSL_SHADER_MODEL,
        )
    }

    /// [`Shader::hlsl`] for `shader_model`.
    pub fn hlsl_at(
        &self,
        layout: &PipelineLayout,
        entry_point: &str,
        fragment_inputs: Option<&[u32]>,
        multisampled: bool,
        shader_model: hlsl::ShaderModel,
    ) -> Result<(String, String), String> {
        let (module, info, stage) = self.processed(entry_point)?;
        let reader = match (stage, fragment_inputs) {
            (ShaderStage::Vertex, Some(locations)) => Some(fragment_reading(locations)?),
            _ => None,
        };
        let fragment = reader.as_ref().map(|m| {
            hlsl::FragmentEntryPoint::new(m, FRAGMENT_READER).expect("the reader has the entry")
        });
        let options = maps::hlsl_options(layout, shader_model);
        let pipeline = hlsl::PipelineOptions {
            entry_point: Some((stage, entry_point.to_owned())),
            multisampled,
        };
        let mut source = String::new();
        let mut reflection = hlsl::Writer::new(&mut source, &options, &pipeline)
            .write(&module, &info, fragment.as_ref())
            .map_err(|e| e.to_string())?;
        let name = reflection
            .entry_point_names
            .pop()
            .ok_or("no entry point written")?
            .map_err(|e| e.to_string())?;
        Ok((source, name))
    }

    /// MSL for `entry_point` and its name in it, as wgpu-hal's Metal backend writes it for
    /// `layout` on a device with MSL `lang_version`; `vertex` gives a vertex stage's buffers and
    /// topology.
    pub fn msl(
        &self,
        layout: &PipelineLayout,
        entry_point: &str,
        vertex: Option<&MetalVertex>,
        lang_version: (u8, u8),
    ) -> Result<(String, String), String> {
        let (module, info, stage) = self.processed(entry_point)?;
        let options = maps::msl_options(layout, stage, entry_point, lang_version);
        let vertex = vertex
            .filter(|_| stage == ShaderStage::Vertex)
            .map(MetalVertex::normalized);
        let pipeline = msl::PipelineOptions {
            entry_point: Some((stage, entry_point.to_owned())),
            allow_and_force_point_size: vertex.as_ref().is_some_and(|v| v.points),
            vertex_pulling_transform: true,
            vertex_buffer_mappings: vertex
                .as_ref()
                .map(maps::msl_vertex_buffer_mappings)
                .unwrap_or_default(),
            binding_array_length_map: maps::msl_binding_array_lengths(layout),
        };
        let (source, translation) =
            msl::write_string(&module, &info, &options, &pipeline).map_err(|e| e.to_string())?;
        let name = translation
            .entry_point_names
            .into_iter()
            .next()
            .ok_or("no entry point written")?
            .map_err(|e| e.to_string())?;
        Ok((source, name))
    }

    /// Why `entry_point` (with `vertex`, for a vertex stage) cannot run from a Metal blob: for a
    /// passthrough module wgpu allocates no workgroup memory and fills no buffer sizes but those
    /// of the vertex buffers, which it writes from the start of the sizes buffer.
    pub fn metal_blocker(
        &self,
        entry_point: &str,
        vertex: Option<&MetalVertex>,
    ) -> Option<NoBlobReason> {
        let (index, ep) = self.entry(entry_point).ok()?;
        if let Stage::Unsupported(_) = Stage::from_naga(ep.stage) {
            return Some(NoBlobReason::UnsupportedStage);
        }
        let usage = self.info.get_entry_point(index);
        let needs_size = |var: &naga::GlobalVariable, module: &Module| {
            module.types[var.ty]
                .inner
                .needs_host_buffer_byte_size(&module.types)
        };
        let used = || {
            self.module
                .global_variables
                .iter()
                .filter(|(handle, _)| !usage[*handle].is_empty())
                .map(|(_, var)| var)
        };
        if used().any(|var| var.space == AddressSpace::WorkGroup) {
            return Some(NoBlobReason::WorkgroupMemory);
        }
        if used().any(|var| needs_size(var, &self.module)) {
            return Some(NoBlobReason::RuntimeSizedArray);
        }
        let pulls_vertices = ep.stage == ShaderStage::Vertex
            && vertex.is_some_and(|v| v.normalized().buffers.iter().any(Option::is_some));
        if pulls_vertices {
            let (module, _, _) = self.processed(entry_point).ok()?;
            if module
                .global_variables
                .iter()
                .any(|(_, var)| needs_size(var, &module))
            {
                return Some(NoBlobReason::BufferSizes);
            }
        }
        None
    }

    /// Whether a fragment entry point's HLSL depends on the pipeline being multisampled: naga
    /// writes conservative depth only without multisampling.
    fn depends_on_multisampling(&self, entry_point: &str) -> bool {
        self.entry(entry_point).is_ok_and(|(_, ep)| {
            matches!(
                ep.early_depth_test,
                Some(naga::EarlyDepthTest::Allow {
                    conservative: naga::ConservativeDepth::GreaterEqual
                        | naga::ConservativeDepth::LessEqual
                })
            )
        })
    }
}

const FRAGMENT_READER: &str = "redslang_fragment_inputs";

/// A module whose only fragment entry point reads `locations`: what naga's HLSL writer needs to
/// know about the fragment stage a vertex stage is paired with.
fn fragment_reading(locations: &[u32]) -> Result<Module, String> {
    let args: Vec<String> = locations
        .iter()
        .map(|l| format!("@location({l}) l{l}: f32"))
        .collect();
    let source = format!("@fragment fn {FRAGMENT_READER}({}) {{}}", args.join(", "));
    naga::front::wgsl::parse_str(&source).map_err(|e| e.emit_to_string(&source))
}

fn input_locations(module: &Module, function: &naga::Function) -> Vec<u32> {
    let mut locations = Vec::new();
    let mut push = |binding: &Option<naga::Binding>| {
        if let Some(naga::Binding::Location { location, .. }) = *binding {
            locations.push(location);
        }
    };
    for arg in &function.arguments {
        match module.types[arg.ty].inner {
            TypeInner::Struct { ref members, .. } => {
                members.iter().for_each(|m| push(&m.binding));
            }
            _ => push(&arg.binding),
        }
    }
    locations.sort_unstable();
    locations.dedup();
    locations
}

/// Which pipelines a vertex entry point is built for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VertexVariants {
    /// DX12: fragment entry points of the module the stage is paired with.
    pub fragments: Vec<String>,
    /// DX12: explicit sets of fragment input locations.
    pub fragment_inputs: Vec<Vec<u32>>,
    /// DX12: also for pipelines without a fragment stage.
    pub depth_only: bool,
    /// Metal: vertex buffers and topology.
    pub metal: Vec<MetalVertex>,
}

/// What [`generate`] builds.
#[derive(Clone, Debug, Default)]
pub struct Request {
    /// The pipeline layout every blob is built for.
    pub layout: PipelineLayout,
    /// Backends to build for; empty for all.
    pub backends: Vec<Backend>,
    /// Entry points to build; empty for all.
    pub entry_points: Vec<String>,
    /// Pipelines per vertex entry point. Without an entry, DX12 builds the stage for every
    /// fragment entry point of the module (or for none if it has none) and Metal for a pipeline
    /// without vertex buffers and with a non-point topology.
    pub vertex: BTreeMap<String, VertexVariants>,
    /// Keep the HLSL and MSL each blob was compiled from.
    pub text: bool,
    /// The `dxcompiler` library to use instead of searching [`Dxc::search_paths`].
    pub dxc: Option<PathBuf>,
    /// The DXIL shader model; 6.0 when `None`. 5.1 is DXBC, which FXC compiles on Windows.
    pub shader_model: Option<hlsl::ShaderModel>,
}

/// The pipeline facts a blob was built for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobKey {
    /// Any pipeline with the layout.
    Any,
    /// A DX12 vertex stage, for the fragment stage reading these locations (`None`: no fragment
    /// stage).
    FragmentInputs(Option<Vec<u32>>),
    /// A DX12 fragment stage whose code depends on multisampling.
    Multisampled(bool),
    /// A Metal vertex stage, with its vertex buffers normalized.
    MetalVertex(MetalVertex),
}

/// One compiled entry point.
#[derive(Clone, Debug)]
pub struct Blob {
    /// Its format.
    pub backend: Backend,
    /// The entry point's function name inside the blob.
    pub function: String,
    /// The pipelines it is built for.
    pub key: BlobKey,
    /// SPIR-V words (little-endian), DXIL or a metallib.
    pub code: Vec<u8>,
    /// The HLSL or MSL it was compiled from, when asked for.
    pub text: Option<String>,
}

/// Why there is no blob for an entry point and key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoBlobReason {
    /// Not a vertex, fragment or compute entry point.
    UnsupportedStage,
    /// Metal: uses workgroup memory, which wgpu does not allocate for a passthrough module.
    WorkgroupMemory,
    /// Metal: uses a runtime-sized array, whose size wgpu does not pass to a passthrough module.
    RuntimeSizedArray,
    /// Metal: a vertex stage with vertex buffers in a module with a runtime-sized array, which
    /// moves the vertex buffer sizes away from where wgpu writes them.
    BufferSizes,
    /// Translation or compilation failed; the message.
    Failed(String),
}

impl NoBlobReason {
    /// `unsupported-stage`, `workgroup-memory`, `runtime-sized-array`, `buffer-sizes` or
    /// `failed`.
    pub fn code(&self) -> &'static str {
        match self {
            NoBlobReason::UnsupportedStage => "unsupported-stage",
            NoBlobReason::WorkgroupMemory => "workgroup-memory",
            NoBlobReason::RuntimeSizedArray => "runtime-sized-array",
            NoBlobReason::BufferSizes => "buffer-sizes",
            NoBlobReason::Failed(_) => "failed",
        }
    }
}

impl fmt::Display for NoBlobReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NoBlobReason::UnsupportedStage => "only vertex, fragment and compute stages are built",
            NoBlobReason::WorkgroupMemory => {
                "uses workgroup memory, which wgpu does not allocate for a Metal passthrough module"
            }
            NoBlobReason::RuntimeSizedArray => {
                "uses a runtime-sized array, whose buffer size wgpu does not pass to a Metal \
                 passthrough module"
            }
            NoBlobReason::BufferSizes => {
                "the module has a runtime-sized array, so naga places the vertex buffer sizes \
                 after its size, where wgpu does not write them for a passthrough module"
            }
            NoBlobReason::Failed(message) => message,
        })
    }
}

/// A blob that was not built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoBlob {
    /// Its format.
    pub backend: Backend,
    /// The pipelines it would have been for; `None` when no key of the backend could be built.
    pub key: Option<BlobKey>,
    /// Why.
    pub reason: NoBlobReason,
}

/// Blobs of one entry point.
#[derive(Clone, Debug)]
pub struct EntryPointOutput {
    /// The entry point.
    pub entry_point: EntryPoint,
    /// Its blobs.
    pub blobs: Vec<Blob>,
    /// Blobs it has not got, and why.
    pub no_blob: Vec<NoBlob>,
}

/// A fixed property of a target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fact {
    /// On or off.
    Flag(bool),
    /// A value.
    Text(String),
    /// Several values.
    List(Vec<String>),
}

/// What a backend's blobs were built with, beyond the layout and the vertex variants.
#[derive(Clone, Debug)]
pub struct Target {
    /// The backend.
    pub backend: Backend,
    /// Named facts, in a stable order.
    pub facts: Vec<(&'static str, Fact)>,
}

/// Everything [`generate`] built.
#[derive(Clone, Debug)]
pub struct Output {
    /// The backends built for.
    pub backends: Vec<Backend>,
    /// The layout the blobs are for, normalized; a blob is valid only with this exact layout.
    pub layout: PipelineLayout,
    /// [`PipelineLayout::hash`] of it.
    pub layout_hash: String,
    /// The fixed facts of each backend built for.
    pub targets: Vec<Target>,
    /// Backends that cannot be built on this host, and why.
    pub unavailable: Vec<(Backend, String)>,
    /// Per entry point, in source order.
    pub entry_points: Vec<EntryPointOutput>,
}

/// Builds the blobs `request` asks for.
pub fn generate(shader: &Shader, request: &Request) -> Result<Output, Error> {
    let backends: Vec<Backend> = if request.backends.is_empty() {
        Backend::ALL.to_vec()
    } else {
        Backend::ALL
            .into_iter()
            .filter(|b| request.backends.contains(b))
            .collect()
    };
    request.layout.check()?;
    let all = shader.entry_points();
    for name in request.entry_points.iter().chain(request.vertex.keys()) {
        if !all.iter().any(|ep| &ep.name == name) {
            return Err(Error::Request(format!(
                "the shader has no entry point `{name}`"
            )));
        }
    }
    let selected: Vec<EntryPoint> = all
        .iter()
        .filter(|ep| request.entry_points.is_empty() || request.entry_points.contains(&ep.name))
        .cloned()
        .collect();
    for ep in &selected {
        shader.check_layout(&request.layout, &ep.name)?;
    }
    let plans = selected
        .iter()
        .map(|ep| vertex_plan(&all, ep, request.vertex.get(&ep.name)))
        .collect::<Result<Vec<_>, Error>>()?;

    let shader_model = request.shader_model.unwrap_or(HLSL_SHADER_MODEL);
    let fxc = shader_model < hlsl::ShaderModel::V6_0;
    if fxc && shader_model != hlsl::ShaderModel::V5_1 {
        return Err(Error::Request(format!(
            "shader model {} is not built; 5.1 or 6.0 and later are",
            shader_model.to_str()
        )));
    }
    let mut unavailable = Vec::new();
    let mut dxc = None;
    if backends.contains(&Backend::Dxil) {
        let loaded = match (&request.dxc, fxc) {
            (_, true) => Fxc::load().map(DxilCompiler::Fxc),
            (Some(path), false) => Dxc::load_from(path).map(DxilCompiler::Dxc),
            (None, false) => Dxc::load().map(DxilCompiler::Dxc),
        };
        match loaded {
            Ok(loaded) => dxc = Some(loaded),
            Err(why) => unavailable.push((Backend::Dxil, why)),
        }
    }
    if backends.contains(&Backend::Metallib) {
        if let Some(why) = metal::unavailable() {
            unavailable.push((Backend::Metallib, why));
        }
    }
    let can = |b: Backend| backends.contains(&b) && !unavailable.iter().any(|(u, _)| *u == b);

    let mut entry_points = Vec::new();
    for (ep, (dx12_inputs, metal_vertices)) in selected.into_iter().zip(plans) {
        let mut out = EntryPointOutput {
            entry_point: ep.clone(),
            blobs: Vec::new(),
            no_blob: Vec::new(),
        };
        let name = ep.name.as_str();
        if let Stage::Unsupported(_) = ep.stage {
            out.no_blob = backends
                .iter()
                .filter(|b| can(**b))
                .map(|&backend| NoBlob {
                    backend,
                    key: None,
                    reason: NoBlobReason::UnsupportedStage,
                })
                .collect();
            entry_points.push(out);
            continue;
        }
        let record = |out: &mut EntryPointOutput,
                      backend,
                      key,
                      text,
                      built: Result<(Vec<u8>, String), String>| match built {
            Ok((code, function)) => out.blobs.push(Blob {
                backend,
                function,
                key,
                code,
                text: if request.text { text } else { None },
            }),
            Err(why) => out.no_blob.push(NoBlob {
                backend,
                key: Some(key),
                reason: NoBlobReason::Failed(why),
            }),
        };
        if can(Backend::Spirv) {
            let built = shader.spirv(&request.layout, name).map(|words| {
                let code = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                (code, ep.name.clone())
            });
            record(&mut out, Backend::Spirv, BlobKey::Any, None, built);
        }
        if let Some(dxc) = dxc.as_ref().filter(|_| can(Backend::Dxil)) {
            let profile = format!(
                "{}_{}",
                hlsl::shader_stage_to_hlsl_str(shader.entry(name)?.1.stage),
                shader_model.to_str()
            );
            let variants: Vec<(BlobKey, Option<&[u32]>, bool)> = match ep.stage {
                Stage::Vertex => dx12_inputs
                    .iter()
                    .map(|inputs| {
                        (
                            BlobKey::FragmentInputs(inputs.clone()),
                            inputs.as_deref(),
                            false,
                        )
                    })
                    .collect(),
                Stage::Fragment if shader.depends_on_multisampling(name) => vec![
                    (BlobKey::Multisampled(false), None, false),
                    (BlobKey::Multisampled(true), None, true),
                ],
                _ => vec![(BlobKey::Any, None, false)],
            };
            for (key, inputs, multisampled) in variants {
                let mut text = None;
                let built = shader
                    .hlsl_at(&request.layout, name, inputs, multisampled, shader_model)
                    .and_then(|(source, function)| {
                        let code = match dxc {
                            DxilCompiler::Dxc(dxc) => {
                                dxc.compile(&source, &function, &profile, DXC_ARGUMENTS)
                            }
                            DxilCompiler::Fxc(fxc) => fxc.compile(&source, &function, &profile),
                        };
                        text = Some(source);
                        Ok((code?, function))
                    });
                record(&mut out, Backend::Dxil, key, text, built);
            }
        }
        if can(Backend::Metallib) {
            let variants: Vec<(BlobKey, Option<&MetalVertex>)> = match ep.stage {
                Stage::Vertex => metal_vertices
                    .iter()
                    .map(|v| (BlobKey::MetalVertex(v.clone()), Some(v)))
                    .collect(),
                _ => vec![(BlobKey::Any, None)],
            };
            for (key, vertex) in variants {
                if let Some(reason) = shader.metal_blocker(name, vertex) {
                    out.no_blob.push(NoBlob {
                        backend: Backend::Metallib,
                        key: Some(key),
                        reason,
                    });
                    continue;
                }
                let mut text = None;
                let built = shader
                    .msl(&request.layout, name, vertex, MSL_VERSION)
                    .and_then(|(source, function)| {
                        let code = metal::compile(&source);
                        text = Some(source);
                        Ok((code?, function))
                    });
                record(&mut out, Backend::Metallib, key, text, built);
            }
        }
        entry_points.push(out);
    }

    let targets = backends
        .iter()
        .map(|&backend| Target {
            backend,
            facts: match backend {
                Backend::Spirv => maps::spv_facts(&maps::spv_options(
                    &request.layout,
                    shader.capabilities,
                    shader.spirv_version(),
                )),
                Backend::Dxil => {
                    let mut facts =
                        maps::hlsl_facts(&maps::hlsl_options(&request.layout, shader_model), fxc);
                    if let Some(DxilCompiler::Dxc(dxc)) = &dxc {
                        facts.push(("dxc", Fact::Text(dxc.version().to_owned())));
                    }
                    facts
                }
                Backend::Metallib => maps::msl_facts(&maps::msl_options(
                    &request.layout,
                    ShaderStage::Compute,
                    "",
                    MSL_VERSION,
                )),
            },
        })
        .collect();
    Ok(Output {
        backends,
        layout: request.layout.normalized(),
        layout_hash: request.layout.hash(),
        targets,
        unavailable,
        entry_points,
    })
}

/// DXC for shader model 6, FXC for 5.1.
enum DxilCompiler {
    Dxc(Dxc),
    Fxc(Fxc),
}

type VertexPlan = (Vec<Option<Vec<u32>>>, Vec<MetalVertex>);

fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn vertex_plan(
    all: &[EntryPoint],
    ep: &EntryPoint,
    variants: Option<&VertexVariants>,
) -> Result<VertexPlan, Error> {
    if ep.stage != Stage::Vertex {
        if variants.is_some() {
            return Err(Error::Request(format!(
                "`{}` is not a vertex entry point",
                ep.name
            )));
        }
        return Ok((Vec::new(), Vec::new()));
    }
    let variants = variants.cloned().unwrap_or_default();
    let mut inputs: Vec<Option<Vec<u32>>> = Vec::new();
    for name in &variants.fragments {
        let set = all
            .iter()
            .find(|f| &f.name == name && f.stage == Stage::Fragment)
            .and_then(|f| f.input_locations.clone())
            .ok_or_else(|| Error::Request(format!("`{name}` is not a fragment entry point")))?;
        push_unique(&mut inputs, Some(set));
    }
    for set in &variants.fragment_inputs {
        let mut set = set.clone();
        set.sort_unstable();
        set.dedup();
        push_unique(&mut inputs, Some(set));
    }
    if variants.depth_only {
        push_unique(&mut inputs, None);
    }
    if inputs.is_empty() {
        for f in all.iter().filter(|f| f.stage == Stage::Fragment) {
            push_unique(&mut inputs, f.input_locations.clone());
        }
        if inputs.is_empty() {
            inputs.push(None);
        }
    }

    let mut metal: Vec<MetalVertex> = Vec::new();
    for v in &variants.metal {
        if let Some(format) = v
            .buffers
            .iter()
            .flatten()
            .flat_map(|b| &b.attributes)
            .map(|a| a.format)
            .find(|f| maps::is_float64(*f))
        {
            return Err(Error::Request(format!(
                "vertex format `{}` is not supported by wgpu's Metal backend",
                format.name()
            )));
        }
        push_unique(&mut metal, v.normalized());
    }
    if metal.is_empty() {
        metal.push(MetalVertex::default());
    }
    Ok((inputs, metal))
}

#[doc(hidden)]
pub mod testing {
    //! Internals the tests compare against wgpu-hal.

    /// The Vulkan binding map of `layout`, formatted as wgpu-hal's pipeline layout `Debug` shows
    /// it.
    pub fn vulkan_binding_map(layout: &super::PipelineLayout) -> String {
        format!("binding_map: {:?}", super::maps::spv_binding_map(layout))
    }
}
