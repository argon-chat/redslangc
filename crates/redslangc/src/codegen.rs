//! The `codegen` object of a request and the `codegen` key of the output. Objects that mirror a
//! WebGPU dictionary keep its camelCase field names; everything else is kebab-case.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::path::PathBuf;

use redslang::codegen::{
    self as cg, Backend, BindingEntry, BindingType, BlobKey, Fact, MetalVertex, NoBlob,
    ShaderModel, StorageAccess, VertexAttribute, VertexBufferLayout, VertexFormat, VertexStepMode,
};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Map, Value, json};

use crate::base64;

/// `codegen` in a request: what to build from the WGSL.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CodegenRequest {
    /// WGSL to build from instead of the Slang source's.
    pub wgsl: Option<String>,
    #[serde(default)]
    layout: Layout,
    #[serde(default)]
    backends: Vec<BackendName>,
    #[serde(default)]
    entry_points: Vec<String>,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    subgroups: bool,
    #[serde(default)]
    vertex: BTreeMap<String, Vertex>,
    #[serde(default)]
    text: bool,
    /// The DXIL shader model, `5.1` or `6.0` to `6.9`; `6.0` when absent.
    shader_model: Option<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum BackendName {
    Spirv,
    Dxil,
    Metallib,
}

/// `GPUPipelineLayoutDescriptor` with the bind group layout descriptors in place, and wgpu's
/// `immediateSize`.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Layout {
    #[serde(default, rename = "label")]
    _label: IgnoredAny,
    #[serde(default)]
    bind_group_layouts: Vec<Option<Group>>,
    #[serde(default)]
    immediate_size: u32,
}

/// `GPUBindGroupLayoutDescriptor`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Group {
    #[serde(default, rename = "label")]
    _label: IgnoredAny,
    entries: Vec<Entry>,
}

/// `GPUBindGroupLayoutEntry`, with wgpu's `count`, `externalTexture` and `accelerationStructure`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    binding: u32,
    visibility: u32,
    buffer: Option<Buffer>,
    sampler: Option<Sampler>,
    texture: Option<Texture>,
    storage_texture: Option<StorageTexture>,
    external_texture: Option<Empty>,
    acceleration_structure: Option<AccelerationStructure>,
    count: Option<NonZeroU32>,
}

/// `GPUBufferBindingLayout`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Buffer {
    #[serde(rename = "type")]
    ty: Option<String>,
    #[serde(default)]
    has_dynamic_offset: bool,
    #[serde(default, rename = "minBindingSize")]
    _min_binding_size: IgnoredAny,
}

/// `GPUSamplerBindingLayout`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sampler {
    #[serde(default, rename = "type")]
    _ty: IgnoredAny,
}

/// `GPUTextureBindingLayout`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Texture {
    #[serde(default, rename = "sampleType")]
    _sample_type: IgnoredAny,
    #[serde(default, rename = "viewDimension")]
    _view_dimension: IgnoredAny,
    #[serde(default, rename = "multisampled")]
    _multisampled: IgnoredAny,
}

/// `GPUStorageTextureBindingLayout`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageTexture {
    access: Option<String>,
    #[serde(default, rename = "format")]
    _format: IgnoredAny,
    #[serde(default, rename = "viewDimension")]
    _view_dimension: IgnoredAny,
}

/// wgpu's acceleration structure binding.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccelerationStructure {
    #[serde(default, rename = "vertexReturn")]
    _vertex_return: IgnoredAny,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Vertex {
    #[serde(default)]
    fragments: Vec<String>,
    #[serde(default)]
    fragment_inputs: Vec<Vec<u32>>,
    #[serde(default)]
    depth_only: bool,
    #[serde(default)]
    metal: Vec<Metal>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Metal {
    #[serde(default)]
    buffers: Vec<Option<VertexBuffer>>,
    #[serde(default)]
    points: bool,
}

/// `GPUVertexBufferLayout`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VertexBuffer {
    array_stride: u64,
    step_mode: Option<String>,
    attributes: Vec<Attribute>,
}

/// `GPUVertexAttribute`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Attribute {
    format: String,
    offset: u64,
    shader_location: u32,
}

fn binding_type(e: &Entry) -> Result<BindingType, String> {
    let at = || format!("binding {}", e.binding);
    let kinds = [
        e.buffer.is_some(),
        e.sampler.is_some(),
        e.texture.is_some(),
        e.storage_texture.is_some(),
        e.external_texture.is_some(),
        e.acceleration_structure.is_some(),
    ];
    if kinds.iter().filter(|k| **k).count() != 1 {
        return Err(format!(
            "{}: give exactly one of buffer, sampler, texture, storageTexture, \
             externalTexture, accelerationStructure",
            at()
        ));
    }
    if let Some(b) = &e.buffer {
        let has_dynamic_offset = b.has_dynamic_offset;
        return match b.ty.as_deref().unwrap_or("uniform") {
            "uniform" => Ok(BindingType::UniformBuffer { has_dynamic_offset }),
            "storage" => Ok(BindingType::StorageBuffer {
                read_only: false,
                has_dynamic_offset,
            }),
            "read-only-storage" => Ok(BindingType::StorageBuffer {
                read_only: true,
                has_dynamic_offset,
            }),
            other => Err(format!("{}: unknown buffer type `{other}`", at())),
        };
    }
    if let Some(t) = &e.storage_texture {
        let access = match t.access.as_deref().unwrap_or("write-only") {
            "read-only" => StorageAccess::ReadOnly,
            "write-only" => StorageAccess::WriteOnly,
            "read-write" => StorageAccess::ReadWrite,
            "atomic" => StorageAccess::Atomic,
            other => {
                return Err(format!(
                    "{}: unknown storage texture access `{other}`",
                    at()
                ));
            }
        };
        return Ok(BindingType::StorageTexture { access });
    }
    Ok(if e.sampler.is_some() {
        BindingType::Sampler
    } else if e.texture.is_some() {
        BindingType::Texture
    } else if e.external_texture.is_some() {
        BindingType::ExternalTexture
    } else {
        BindingType::AccelerationStructure
    })
}

fn shader_model(name: &str) -> Option<ShaderModel> {
    Some(match name {
        "5.1" => ShaderModel::V5_1,
        "6.0" => ShaderModel::V6_0,
        "6.1" => ShaderModel::V6_1,
        "6.2" => ShaderModel::V6_2,
        "6.3" => ShaderModel::V6_3,
        "6.4" => ShaderModel::V6_4,
        "6.5" => ShaderModel::V6_5,
        "6.6" => ShaderModel::V6_6,
        "6.7" => ShaderModel::V6_7,
        "6.8" => ShaderModel::V6_8,
        "6.9" => ShaderModel::V6_9,
        _ => return None,
    })
}

fn vertex_buffer(b: &VertexBuffer) -> Result<VertexBufferLayout, String> {
    let step_mode = match b.step_mode.as_deref().unwrap_or("vertex") {
        "vertex" => VertexStepMode::Vertex,
        "instance" => VertexStepMode::Instance,
        other => return Err(format!("unknown vertex step mode `{other}`")),
    };
    let attributes = b
        .attributes
        .iter()
        .map(|a| {
            Ok(VertexAttribute {
                format: VertexFormat::from_name(&a.format)
                    .ok_or_else(|| format!("unknown vertex format `{}`", a.format))?,
                offset: a.offset,
                shader_location: a.shader_location,
            })
        })
        .collect::<Result<_, String>>()?;
    Ok(VertexBufferLayout {
        array_stride: b.array_stride,
        step_mode,
        attributes,
    })
}

impl CodegenRequest {
    /// Parse options and the library request; an `Err` is a malformed request.
    pub fn resolve(&self, dxc: Option<PathBuf>) -> Result<(cg::ParseOptions, cg::Request), String> {
        let parse = cg::ParseOptions {
            capabilities: self.capabilities.clone(),
            subgroups: self.subgroups,
        };
        let bind_groups = self
            .layout
            .bind_group_layouts
            .iter()
            .map(|group| {
                group
                    .iter()
                    .flat_map(|g| &g.entries)
                    .map(|e| {
                        Ok(BindingEntry {
                            binding: e.binding,
                            visibility: cg::Stages(e.visibility),
                            ty: binding_type(e)?,
                            count: e.count,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()
            })
            .collect::<Result<Vec<_>, String>>()?;
        let mut vertex = BTreeMap::new();
        for (name, v) in &self.vertex {
            let metal = v
                .metal
                .iter()
                .map(|m| {
                    Ok(MetalVertex {
                        buffers: m
                            .buffers
                            .iter()
                            .map(|b| b.as_ref().map(vertex_buffer).transpose())
                            .collect::<Result<_, String>>()?,
                        points: m.points,
                    })
                })
                .collect::<Result<_, String>>()?;
            vertex.insert(
                name.clone(),
                cg::VertexVariants {
                    fragments: v.fragments.clone(),
                    fragment_inputs: v.fragment_inputs.clone(),
                    depth_only: v.depth_only,
                    metal,
                },
            );
        }
        let request = cg::Request {
            layout: cg::PipelineLayout {
                bind_groups,
                immediate_size: self.layout.immediate_size,
            },
            backends: self
                .backends
                .iter()
                .map(|b| match b {
                    BackendName::Spirv => Backend::Spirv,
                    BackendName::Dxil => Backend::Dxil,
                    BackendName::Metallib => Backend::Metallib,
                })
                .collect(),
            entry_points: self.entry_points.clone(),
            vertex,
            text: self.text,
            dxc,
            shader_model: self
                .shader_model
                .as_deref()
                .map(|name| {
                    shader_model(name).ok_or_else(|| {
                        format!("unknown shader model `{name}`: give 5.1, or 6.0 to 6.9")
                    })
                })
                .transpose()?,
        };
        Ok((parse, request))
    }
}

/// Builds the blobs: the `codegen` value of the output and whether it succeeded, or a message
/// when the request itself is wrong.
pub fn run(
    wgsl: &str,
    parse: &cg::ParseOptions,
    request: &cg::Request,
) -> Result<(Value, bool), String> {
    let mut map = Map::new();
    map.insert("naga".into(), json!(cg::NAGA_VERSION));
    map.insert("binding-scheme".into(), json!(cg::BINDING_SCHEME));
    let result = cg::Shader::parse(wgsl, parse).and_then(|s| {
        let output = cg::generate(&s, request)?;
        Ok((s, output))
    });
    let (shader, output) = match result {
        Ok(done) => done,
        Err(cg::Error::Request(message)) => return Err(message),
        Err(e) => {
            map.insert("ok".into(), json!(false));
            map.insert("error".into(), json!(e.to_string()));
            return Ok((Value::Object(map), false));
        }
    };
    map.insert("ok".into(), json!(true));
    map.insert("pipeline-constants".into(), json!(cg::PIPELINE_CONSTANTS));
    map.insert("layout".into(), layout_json(&output.layout));
    map.insert("layout-hash".into(), json!(output.layout_hash));
    map.insert("capabilities".into(), json!(shader.capabilities()));
    let targets = output
        .targets
        .iter()
        .map(|t| {
            let facts = t
                .facts
                .iter()
                .map(|(name, fact)| {
                    let value = match fact {
                        Fact::Flag(on) => json!(on),
                        Fact::Text(text) => json!(text),
                        Fact::List(list) => json!(list),
                    };
                    ((*name).to_owned(), value)
                })
                .collect();
            (t.backend.name().to_owned(), Value::Object(facts))
        })
        .collect();
    map.insert("targets".into(), Value::Object(targets));
    let unavailable = output
        .unavailable
        .iter()
        .map(|(b, why)| {
            let mut why = why.clone();
            if *b == Backend::Dxil
                && request.dxc.is_none()
                && request.shader_model != Some(ShaderModel::V5_1)
            {
                why.push_str(", or pass --dxc PATH");
            }
            (b.name().to_owned(), json!(why))
        })
        .collect();
    map.insert("unavailable".into(), Value::Object(unavailable));
    let entry_points = output
        .entry_points
        .iter()
        .map(|e| entry_point(e, &output.backends))
        .collect();
    map.insert("entry-points".into(), Value::Array(entry_points));
    Ok((Value::Object(map), true))
}

fn layout_json(layout: &cg::PipelineLayout) -> Value {
    let groups: Vec<Value> = layout
        .bind_groups
        .iter()
        .map(|group| {
            if group.is_empty() {
                return Value::Null;
            }
            let entries: Vec<Value> = group
                .iter()
                .map(|e| {
                    let mut entry = Map::new();
                    entry.insert("binding".into(), json!(e.binding));
                    entry.insert("visibility".into(), json!(e.visibility.0));
                    let (key, value) = match e.ty {
                        BindingType::UniformBuffer { has_dynamic_offset } => (
                            "buffer",
                            json!({"type": "uniform", "hasDynamicOffset": has_dynamic_offset}),
                        ),
                        BindingType::StorageBuffer {
                            read_only,
                            has_dynamic_offset,
                        } => (
                            "buffer",
                            json!({
                                "type": if read_only { "read-only-storage" } else { "storage" },
                                "hasDynamicOffset": has_dynamic_offset,
                            }),
                        ),
                        BindingType::Sampler => ("sampler", json!({})),
                        BindingType::Texture => ("texture", json!({})),
                        BindingType::StorageTexture { access } => {
                            ("storageTexture", json!({"access": access.name()}))
                        }
                        BindingType::ExternalTexture => ("externalTexture", json!({})),
                        BindingType::AccelerationStructure => ("accelerationStructure", json!({})),
                    };
                    entry.insert(key.into(), value);
                    if let Some(count) = e.count {
                        entry.insert("count".into(), json!(count));
                    }
                    Value::Object(entry)
                })
                .collect();
            json!({"entries": entries})
        })
        .collect();
    json!({"bindGroupLayouts": groups, "immediateSize": layout.immediate_size})
}

fn entry_point(e: &cg::EntryPointOutput, backends: &[Backend]) -> Value {
    let ep = &e.entry_point;
    let mut map = Map::new();
    map.insert("name".into(), json!(ep.name));
    map.insert("stage".into(), json!(ep.stage.name()));
    map.insert("workgroup-size".into(), json!(ep.workgroup_size));
    if let Some(locations) = &ep.input_locations {
        map.insert("input-locations".into(), json!(locations));
    }
    for backend in backends {
        let blobs: Vec<Value> = e
            .blobs
            .iter()
            .filter(|b| b.backend == *backend)
            .map(blob)
            .collect();
        map.insert(backend.name().into(), Value::Array(blobs));
    }
    map.insert(
        "no-blob".into(),
        Value::Array(e.no_blob.iter().map(no_blob).collect()),
    );
    Value::Object(map)
}

fn key_fields(key: &BlobKey, map: &mut Map<String, Value>) {
    match key {
        BlobKey::Any => {}
        BlobKey::FragmentInputs(set) => {
            map.insert("fragment-inputs".into(), json!(set));
        }
        BlobKey::Multisampled(m) => {
            map.insert("multisampled".into(), json!(m));
        }
        BlobKey::MetalVertex(v) => {
            map.insert(
                "buffers".into(),
                Value::Array(v.buffers.iter().map(vertex_buffer_json).collect()),
            );
            map.insert("points".into(), json!(v.points));
        }
    }
}

fn blob(b: &cg::Blob) -> Value {
    let mut map = Map::new();
    map.insert("function".into(), json!(b.function));
    key_fields(&b.key, &mut map);
    map.insert("code".into(), json!(base64(&b.code)));
    match (b.backend, &b.text) {
        (Backend::Dxil, Some(text)) => {
            map.insert("hlsl".into(), json!(text));
        }
        (Backend::Metallib, Some(text)) => {
            map.insert("msl".into(), json!(text));
        }
        _ => {}
    }
    Value::Object(map)
}

fn no_blob(n: &NoBlob) -> Value {
    let mut map = Map::new();
    map.insert("backend".into(), json!(n.backend.name()));
    if let Some(key) = &n.key {
        key_fields(key, &mut map);
    }
    map.insert("reason".into(), json!(n.reason.code()));
    map.insert("message".into(), json!(n.reason.to_string()));
    Value::Object(map)
}

/// The `wgsl-reflection` value of the output: what naga reads of the WGSL, or why it refuses it.
pub fn wgsl_reflection(wgsl: &str) -> Value {
    let r = match cg::reflect_wgsl(wgsl) {
        Ok(r) => r,
        Err(e) => return json!({"ok": false, "error": e.to_string()}),
    };
    let structs: Map<String, Value> = r
        .structs
        .iter()
        .map(|s| {
            let members: Vec<Value> = s
                .members
                .iter()
                .map(|m| json!({"name": m.name, "type": type_json(&m.ty), "offset": m.offset}))
                .collect();
            (
                s.name.clone(),
                json!({"size": s.size, "align": s.align, "members": members}),
            )
        })
        .collect();
    let globals: Vec<Value> = r
        .globals
        .iter()
        .map(|g| {
            json!({
                "name": g.name,
                "space": g.space,
                "access": g.access,
                "group": g.binding.map(|b| b.0),
                "binding": g.binding.map(|b| b.1),
                "type": type_json(&g.ty),
                "size": g.size,
            })
        })
        .collect();
    let entry_points: Vec<Value> = r
        .entry_points
        .iter()
        .map(|e| {
            let mut map = Map::new();
            map.insert("name".into(), json!(e.name));
            map.insert("stage".into(), json!(e.stage.name()));
            map.insert("inputs".into(), e.inputs.iter().map(io_json).collect());
            map.insert("outputs".into(), e.outputs.iter().map(io_json).collect());
            map.insert(
                "bindings".into(),
                e.bindings
                    .iter()
                    .map(|(group, binding)| json!({"group": group, "binding": binding}))
                    .collect(),
            );
            map.insert("workgroup-storage".into(), json!(e.workgroup_storage));
            Value::Object(map)
        })
        .collect();
    let samples: Vec<Value> = r
        .samples
        .iter()
        .map(|s| {
            json!({
                "texture": s.texture,
                "sampler": s.sampler,
                "function": s.function,
                "compare": s.compare,
            })
        })
        .collect();
    json!({
        "ok": true,
        "structs": structs,
        "globals": globals,
        "entry-points": entry_points,
        "samples": samples,
    })
}

fn type_json(t: &cg::WgslType) -> Value {
    use cg::WgslType as T;
    match t {
        T::Scalar(s) => json!({"kind": "scalar", "scalar": s}),
        T::Vector { scalar, length } => {
            json!({"kind": "vector", "scalar": scalar, "length": length})
        }
        T::Matrix {
            columns,
            rows,
            scalar,
        } => json!({"kind": "matrix", "columns": columns, "rows": rows, "scalar": scalar}),
        T::Atomic(s) => json!({"kind": "atomic", "scalar": s}),
        T::Array {
            element,
            count,
            stride,
        } => {
            json!({"kind": "array", "element": type_json(element), "count": count, "stride": stride})
        }
        T::BindingArray { element, count } => {
            json!({"kind": "binding-array", "element": type_json(element), "count": count})
        }
        T::Struct(name) => json!({"kind": "struct", "name": name}),
        T::Opaque { name, params } => json!({"kind": "opaque", "name": name, "params": params}),
    }
}

/// An entry point's input or output as a host checks pipelines against it: `blendSrc` keeps the
/// camelCase of the shader set files it is written into.
fn io_json(io: &cg::Io) -> Value {
    match io {
        cg::Io::Builtin { name, ty } => json!({"builtin": name, "type": ty}),
        cg::Io::Location {
            location,
            ty,
            interpolate,
            blend_src,
        } => {
            let mut map = Map::new();
            map.insert("location".into(), json!(location));
            map.insert("type".into(), json!(ty));
            if let Some(i) = interpolate {
                map.insert("interpolate".into(), json!(i));
            }
            if let Some(b) = blend_src {
                map.insert("blendSrc".into(), json!(b));
            }
            Value::Object(map)
        }
    }
}

fn vertex_buffer_json(b: &Option<VertexBufferLayout>) -> Value {
    let Some(b) = b else { return Value::Null };
    json!({
        "arrayStride": b.array_stride,
        "stepMode": match b.step_mode {
            VertexStepMode::Vertex => "vertex",
            VertexStepMode::Instance => "instance",
        },
        "attributes": b.attributes.iter().map(|a| json!({
            "format": a.format.name(),
            "offset": a.offset,
            "shaderLocation": a.shader_location,
        })).collect::<Vec<_>>(),
    })
}
