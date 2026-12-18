//! OpenGL and GLSL ES output: Slang's SPIR-V cross-compiled by SPIRV-Cross. Textures and samplers
//! are combined, descriptor bindings dropped, and every name the application binds by is reported.

use std::fmt::Write;

use spirv_cross2::compile::CompilableTarget;
use spirv_cross2::compile::glsl::GlslVersion;
use spirv_cross2::handle::{Handle, TypeId, VariableId};
use spirv_cross2::reflect::{ImageClass, Resource, TypeInner};
use spirv_cross2::spirv::{Decoration, Dim, ExecutionModel};
use spirv_cross2::{Compiler, Module, SpirvCrossError, targets};

use crate::request::GlslLevel;

pub(crate) struct GlOutput {
    pub code: String,
    /// The `glsl` member added to the reflection JSON.
    pub reflection: String,
}

type Glsl = Compiler<targets::Glsl>;
type Binding = Option<(u32, u32)>;

/// WebGL 2's limit on identifier length.
const WEBGL_MAX_IDENTIFIER: usize = 1024;

/// `entry` is the entry point's name in the source, when Slang reported it.
pub(crate) fn cross_compile(
    spirv: &[u8],
    level: GlslLevel,
    entry: Option<&str>,
) -> Result<GlOutput, String> {
    if !spirv.len().is_multiple_of(4) || spirv.len() < 20 {
        return Err("Slang produced malformed SPIR-V".into());
    }
    let words: Vec<u32> = spirv
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
        .collect();
    let mut module = Spirv::parse(&words);
    if level.is_es() {
        webgl_names(&mut module);
    }
    if level != GlslLevel::Desktop(460) {
        draw_parameters_as_uniforms(&mut module);
    }
    let words = module.words();
    let fail = |e: SpirvCrossError| format!("{level}: {}", cross_message(e));
    let mut compiler = Glsl::new(Module::from_words(&words)).map_err(fail)?;

    let entries: Vec<(String, ExecutionModel)> = compiler
        .entry_points()
        .map_err(fail)?
        .map(|e| (e.name.to_string(), e.execution_model))
        .collect();
    let [(spirv_entry, model)] = entries.as_slice() else {
        return Err(format!(
            "{level} compiles one entry point at a time, and this request has {}; select one \
             with --entry",
            entries.len()
        ));
    };
    let model = *model;
    let entry = entry.unwrap_or(spirv_entry);
    let stage = check_stage(level, entry, model)?;

    let resources = compiler
        .shader_resources()
        .and_then(|r| r.all_resources())
        .map_err(fail)?;
    for r in &resources.storage_buffers {
        require(
            level,
            430,
            false,
            &format!("storage buffers (`{}`)", variable_name(&compiler, r)),
        )?;
    }
    for r in &resources.storage_images {
        require(
            level,
            420,
            false,
            &format!("storage images (`{}`)", variable_name(&compiler, r)),
        )?;
    }
    for (what, list) in [
        ("subpass inputs", &resources.subpass_inputs),
        ("atomic counters", &resources.atomic_counters),
        (
            "acceleration structures",
            &resources.acceleration_structures,
        ),
        ("shader record buffers", &resources.shader_record_buffers),
    ] {
        if let Some(r) = list.first() {
            return Err(format!(
                "{level} has no {what} (`{}`); OpenGL GLSL cannot express them",
                variable_name(&compiler, r)
            ));
        }
    }
    for r in resources
        .separate_images
        .iter()
        .chain(&resources.sampled_images)
    {
        check_texture(&compiler, level, r, &variable_name(&compiler, r))?;
    }

    let mut blocks = Vec::new();
    for r in &resources.uniform_buffers {
        let binding = binding_of(&compiler, r.id).map_err(fail)?;
        blocks.push((r.id, binding, r.base_type_id));
    }
    let mut plain = Vec::new();
    for r in resources
        .push_constant_buffers
        .iter()
        .chain(&resources.gl_plain_uniforms)
    {
        plain.push((r.id, r.base_type_id));
    }
    let mut storage = Vec::new();
    for r in &resources.storage_buffers {
        storage.push((r.id, binding_of(&compiler, r.id).map_err(fail)?));
    }
    let mut images = Vec::new();
    for r in &resources.storage_images {
        images.push((r.id, binding_of(&compiler, r.id).map_err(fail)?));
    }

    let mut textures = Vec::new();
    for r in resources
        .separate_images
        .iter()
        .chain(&resources.separate_samplers)
        .chain(&resources.sampled_images)
    {
        textures.push(Texture {
            id: r.id,
            name: variable_name(&compiler, r),
            binding: binding_of(&compiler, r.id).map_err(fail)?,
        });
    }
    let proof = compiler
        .create_dummy_sampler_for_combined_images()
        .map_err(fail)?;
    compiler
        .build_combined_image_samplers(proof)
        .map_err(fail)?;
    let declared: Vec<String> = resources
        .sampled_images
        .iter()
        .map(|r| variable_name(&compiler, r))
        .collect();
    let mut samplers = Vec::new();
    for c in compiler.combined_image_samplers().map_err(fail)? {
        let texture = textures.iter().find(|t| t.id == c.image_id);
        let sampler = textures.iter().find(|t| t.id == c.sampler_id);
        if let Some(t) = texture {
            let name = combined_name(&t.name, sampler.map(|s| s.name.as_str()));
            if declared.contains(&name) {
                return Err(format!(
                    "{level}: texture `{}` combined with its sampler is named `{name}`, which \
                     another sampler already has; rename one of them",
                    t.name
                ));
            }
            compiler.set_name(c.combined_id, &*name).map_err(fail)?;
        }
        samplers.push((c.combined_id, texture.cloned(), sampler.cloned()));
    }
    for r in &resources.sampled_images {
        let texture = textures.iter().find(|t| t.id == r.id).cloned();
        samplers.push((r.id, texture, None));
    }

    for r in resources
        .uniform_buffers
        .iter()
        .chain(&resources.storage_buffers)
        .chain(&resources.storage_images)
        .chain(&resources.separate_images)
        .chain(&resources.separate_samplers)
        .chain(&resources.sampled_images)
    {
        compiler
            .set_decoration(r.id, Decoration::Binding, None::<u32>)
            .map_err(fail)?;
        compiler
            .set_decoration(r.id, Decoration::DescriptorSet, None::<u32>)
            .map_err(fail)?;
    }

    // Varyings match between stages by name, so both sides are named after their location.
    let mut inputs = Vec::new();
    for r in &resources.stage_inputs {
        let varying = model != ExecutionModel::Vertex;
        inputs.push(interface(&mut compiler, r, varying).map_err(fail)?);
    }
    let mut outputs = Vec::new();
    for r in &resources.stage_outputs {
        let varying = model != ExecutionModel::Fragment;
        outputs.push(interface(&mut compiler, r, varying).map_err(fail)?);
    }

    let mut options = targets::Glsl::options();
    options.version = match level {
        GlslLevel::Es300 => GlslVersion::Glsl300Es,
        GlslLevel::Desktop(330) => GlslVersion::Glsl330,
        GlslLevel::Desktop(400) => GlslVersion::Glsl400,
        GlslLevel::Desktop(410) => GlslVersion::Glsl410,
        GlslLevel::Desktop(420) => GlslVersion::Glsl420,
        GlslLevel::Desktop(430) => GlslVersion::Glsl430,
        GlslLevel::Desktop(440) => GlslVersion::Glsl440,
        GlslLevel::Desktop(450) => GlslVersion::Glsl450,
        GlslLevel::Desktop(460) => GlslVersion::Glsl460,
        other => return Err(format!("{other} is not cross-compiled")),
    };
    options.vulkan_semantics = false;
    options.enable_420pack_extension = false;
    // At 4.60 Slang's `gl_BaseInstance` stays, so the instance index must include it too.
    options.support_nonzero_base_instance = level == GlslLevel::Desktop(460);
    // GLSL ES 3.00 guarantees highp in fragment shaders.
    options.es_default_float_precision_highp = true;
    options.es_default_int_precision_highp = true;

    let artifact = compiler.compile(&options).map_err(fail)?;
    let code = artifact.to_string();

    let name_of = |id: Handle<VariableId>| -> Result<String, String> {
        Ok(artifact
            .name(id)
            .map_err(fail)?
            .map(|s| s.to_string())
            .unwrap_or_default())
    };
    let block_name = |id: Handle<VariableId>| -> Result<String, String> {
        Ok(artifact
            .remapped_declared_block_name(id)
            .map_err(fail)?
            .map(|s| s.to_string())
            .unwrap_or_default())
    };

    let mut out = Json::object();
    out.key("version").string(&level.version());
    out.key("stage").string(stage);
    out.key("entryPoint").string(entry);
    out.key("uniformBlocks").begin_array();
    for (id, binding, ty) in &blocks {
        out.begin_object();
        out.key("name").string(&block_name(*id)?);
        out.key("instance").string(&name_of(*id)?);
        out.binding(*binding);
        out.members(&members_of(&artifact, *ty).map_err(fail)?);
        out.end_object();
    }
    out.end_array();
    out.key("uniforms").begin_array();
    for (id, ty) in &plain {
        out.begin_object();
        out.key("name").string(&name_of(*id)?);
        let members = members_of(&artifact, *ty).map_err(fail)?;
        if !members.is_empty() {
            out.members(&members);
        }
        out.end_object();
    }
    out.end_array();
    if !storage.is_empty() {
        out.key("storageBlocks").begin_array();
        for (id, binding) in &storage {
            out.begin_object();
            out.key("name").string(&block_name(*id)?);
            out.key("instance").string(&name_of(*id)?);
            out.binding(*binding);
            out.end_object();
        }
        out.end_array();
    }
    if !images.is_empty() {
        out.key("images").begin_array();
        for (id, binding) in &images {
            out.begin_object();
            out.key("name").string(&name_of(*id)?);
            out.binding(*binding);
            out.end_object();
        }
        out.end_array();
    }
    out.key("samplers").begin_array();
    for (id, texture, sampler) in &samplers {
        out.begin_object();
        out.key("name").string(&name_of(*id)?);
        for (key, part) in [("texture", texture), ("sampler", sampler)] {
            out.key(key);
            match part {
                Some(t) => {
                    out.begin_object();
                    out.key("name").string(&t.name);
                    out.binding(t.binding);
                    out.end_object();
                }
                None => out.null(),
            }
        }
        out.end_object();
    }
    out.end_array();
    for (key, items) in [("inputs", &inputs), ("outputs", &outputs)] {
        out.key(key).begin_array();
        for (id, location) in items {
            out.begin_object();
            out.key("name").string(&name_of(*id)?);
            out.key("location");
            match location {
                Some(l) => out.number(*l),
                None => out.null(),
            }
            out.end_object();
        }
        out.end_array();
    }
    out.key("extensions").begin_array();
    for extension in artifact.required_extensions() {
        out.string(&extension);
    }
    out.end_array();

    Ok(GlOutput {
        code,
        reflection: out.finish(),
    })
}

/// Adds the `glsl` member to Slang's reflection JSON object.
pub(crate) fn add_reflection(json: &str, glsl: &str) -> String {
    let Some(body) = json.trim_end().strip_suffix('}') else {
        return json.to_owned();
    };
    let body = body.trim_end();
    let separator = if body.ends_with('{') { "" } else { "," };
    format!("{body}{separator}\n    \"glsl\": {glsl}\n}}\n")
}

#[derive(Clone)]
struct Texture {
    id: Handle<VariableId>,
    name: String,
    binding: Binding,
}

fn cross_message(error: SpirvCrossError) -> String {
    match error {
        SpirvCrossError::InvalidSpirv(m)
        | SpirvCrossError::UnsupportedSpirv(m)
        | SpirvCrossError::InvalidArgument(m)
        | SpirvCrossError::InvalidOperation(m)
        | SpirvCrossError::OutOfMemory(m) => m,
        other => other.to_string(),
    }
}

fn check_stage(
    level: GlslLevel,
    entry: &str,
    model: ExecutionModel,
) -> Result<&'static str, String> {
    let (stage, min) = match model {
        ExecutionModel::Vertex => return Ok("vertex"),
        ExecutionModel::Fragment => return Ok("fragment"),
        ExecutionModel::Geometry => ("geometry", 330),
        ExecutionModel::TessellationControl => ("hull", 400),
        ExecutionModel::TessellationEvaluation => ("domain", 400),
        ExecutionModel::GLCompute => ("compute", 430),
        _ => {
            return Err(format!(
                "{level} has no {model:?} shaders (entry point `{entry}`); OpenGL GLSL cannot \
                 express them"
            ));
        }
    };
    require(
        level,
        min,
        false,
        &format!("{stage} shaders (entry point `{entry}`)"),
    )?;
    Ok(stage)
}

/// Fails unless `level` is desktop GLSL `desktop` or later, or GLSL ES 3.00 when `es` says it has
/// the feature.
fn require(level: GlslLevel, desktop: u16, es: bool, what: &str) -> Result<(), String> {
    let ok = match level {
        GlslLevel::Vulkan => true,
        GlslLevel::Desktop(v) => v >= desktop,
        GlslLevel::Es300 => es,
    };
    if ok {
        return Ok(());
    }
    let instead = if es {
        format!("glsl:es300 or glsl:{desktop}")
    } else {
        format!("glsl:{desktop} or later")
    };
    Err(format!("{level} has no {what}; they need {instead}"))
}

fn check_texture(
    compiler: &Glsl,
    level: GlslLevel,
    r: &Resource,
    name: &str,
) -> Result<(), String> {
    let base = compiler
        .type_description(r.base_type_id)
        .map_err(cross_message)?;
    let TypeInner::Image(image) = base.inner else {
        return Ok(());
    };
    let (multisampled, arrayed) = match image.class {
        ImageClass::Sampled {
            multisampled,
            arrayed,
            ..
        }
        | ImageClass::Texture {
            multisampled,
            arrayed,
        } => (multisampled, arrayed),
        ImageClass::Storage { .. } => return Ok(()),
    };
    let what = |kind: &str| format!("{kind} (`{name}`)");
    match image.dimension {
        Dim::Dim1D => require(level, 330, false, &what("1D textures"))?,
        Dim::DimBuffer => require(level, 330, false, &what("texture buffers"))?,
        Dim::DimCube if arrayed => require(level, 400, false, &what("cube map arrays"))?,
        _ => {}
    }
    if multisampled {
        require(level, 330, false, &what("multisampled textures"))?;
    }
    Ok(())
}

/// A stage input or output: vertex inputs and fragment outputs keep their names, varyings are
/// renamed after their location and lose the `location` layout that GLSL ES 3.00 forbids on them.
fn interface(
    compiler: &mut Glsl,
    r: &Resource,
    varying: bool,
) -> Result<(Handle<VariableId>, Option<u32>), SpirvCrossError> {
    let location = compiler
        .decoration(r.id, Decoration::Location)?
        .and_then(|v| v.as_literal());
    if let Some(location) = location.filter(|_| varying) {
        compiler.set_name(r.id, format!("_vary{location}").as_str())?;
        compiler.set_decoration(r.id, Decoration::Location, None::<u32>)?;
    }
    Ok((r.id, location))
}

fn variable_name(compiler: &Glsl, r: &Resource) -> String {
    compiler
        .name(r.id)
        .ok()
        .flatten()
        .map(|n| n.to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| r.name.to_string())
}

/// The same texture and sampler get the same name in every stage, and different pairs never share
/// one: `<texture>_<sampler>` when neither name has an underscore, else the sampler name's length
/// follows (`shadow_map_clamp_5`). A texture read without a sampler keeps its name, followed by
/// `_0` when it has an underscore.
fn combined_name(texture: &str, sampler: Option<&str>) -> String {
    match sampler {
        Some(s) if texture.contains('_') || s.contains('_') => {
            format!("{texture}_{s}_{}", s.len())
        }
        Some(s) => format!("{texture}_{s}"),
        None if texture.contains('_') => format!("{texture}_0"),
        None => texture.to_owned(),
    }
}

fn binding_of(compiler: &Glsl, id: Handle<VariableId>) -> Result<Binding, SpirvCrossError> {
    let literal = |d| -> Result<Option<u32>, SpirvCrossError> {
        Ok(compiler.decoration(id, d)?.and_then(|v| v.as_literal()))
    };
    Ok(match literal(Decoration::Binding)? {
        Some(binding) => Some((literal(Decoration::DescriptorSet)?.unwrap_or(0), binding)),
        None => None,
    })
}

fn members_of(compiler: &Glsl, ty: Handle<TypeId>) -> Result<Vec<(String, u32)>, SpirvCrossError> {
    let TypeInner::Struct(s) = compiler.type_description(ty)?.inner else {
        return Ok(Vec::new());
    };
    Ok(s.members
        .iter()
        .map(|m| {
            let name = m
                .name
                .as_ref()
                .map(|n| n.to_string())
                .unwrap_or_else(|| format!("_m{}", m.index));
            (name, m.offset)
        })
        .collect())
}

const OP_NAME: u32 = 5;
const OP_MEMBER_NAME: u32 = 6;
const OP_CAPABILITY: u32 = 17;
const OP_TYPE_POINTER: u32 = 32;
const OP_CONSTANT: u32 = 43;
const OP_VARIABLE: u32 = 59;
const OP_DECORATE: u32 = 71;
const DECORATION_BUILTIN: u32 = 11;
const BUILTIN_BASE_VERTEX: u32 = 4424;
const BUILTIN_BASE_INSTANCE: u32 = 4425;
const CAPABILITY_DRAW_PARAMETERS: u32 = 4427;
const STORAGE_UNIFORM_CONSTANT: u32 = 0;
const STORAGE_PRIVATE: u32 = 6;

/// A SPIR-V module as its header and instructions.
struct Spirv {
    header: Vec<u32>,
    code: Vec<Vec<u32>>,
}

impl Spirv {
    fn parse(words: &[u32]) -> Spirv {
        let mut code = Vec::new();
        let mut i = 5;
        while i < words.len() {
            let count = ((words[i] >> 16) as usize).clamp(1, words.len() - i);
            code.push(words[i..i + count].to_vec());
            i += count;
        }
        Spirv {
            header: words[..5].to_vec(),
            code,
        }
    }

    fn words(self) -> Vec<u32> {
        let mut out = self.header;
        out.extend(self.code.into_iter().flatten());
        out
    }

    fn fresh_id(&mut self) -> u32 {
        let id = self.header[3];
        self.header[3] += 1;
        id
    }
}

fn op(inst: &[u32]) -> u32 {
    inst[0] & 0xffff
}

fn instruction(opcode: u32, operands: &[u32]) -> Vec<u32> {
    let mut inst = vec![((operands.len() as u32 + 1) << 16) | opcode];
    inst.extend_from_slice(operands);
    inst
}

/// Renames what WebGL reserves (`webgl_`, `_webgl_`) and shortens names past its length limit.
fn webgl_names(spirv: &mut Spirv) {
    for inst in &mut spirv.code {
        let fixed_words = match op(inst) {
            OP_NAME => 2,
            OP_MEMBER_NAME => 3,
            _ => continue,
        };
        if inst.len() <= fixed_words {
            continue;
        }
        if let Some(name) = webgl_name(&decode(&inst[fixed_words..]), WEBGL_MAX_IDENTIFIER) {
            let mut operands = inst[1..fixed_words].to_vec();
            operands.extend(encode(&name));
            *inst = instruction(op(inst), &operands);
        }
    }
}

fn webgl_name(name: &str, max: usize) -> Option<String> {
    let mut fixed = name.to_owned();
    if fixed.starts_with("webgl_") || fixed.starts_with("_webgl_") {
        fixed.insert(0, 'x');
    }
    // Leaves room for the suffixes SPIRV-Cross appends to keep names unique.
    let limit = max - 16;
    if fixed.len() > limit {
        let hash = fixed.bytes().fold(0x811c_9dc5u32, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
        });
        let mut cut = limit - 9;
        while !fixed.is_char_boundary(cut) {
            cut -= 1;
        }
        fixed.truncate(cut);
        let _ = write!(fixed, "_{hash:08x}");
    }
    (fixed != name).then_some(fixed)
}

/// OpenGL before 4.60 and GLSL ES have no `gl_BaseVertex` or `gl_BaseInstance`, which Slang
/// subtracts from the vertex and instance index to give `SV_VertexID` and `SV_InstanceID` their D3D
/// meaning. The base vertex becomes a plain `int` uniform, zero unless the application sets it.
/// The base instance becomes zero: unlike Vulkan's instance index, `gl_InstanceID` never includes it.
fn draw_parameters_as_uniforms(spirv: &mut Spirv) {
    let mut builtins = Vec::new();
    for inst in &spirv.code {
        if op(inst) == OP_DECORATE && inst.len() == 4 && inst[2] == DECORATION_BUILTIN {
            match inst[3] {
                BUILTIN_BASE_VERTEX => {
                    builtins.push((inst[1], "SPIRV_Cross_BaseVertex", STORAGE_UNIFORM_CONSTANT))
                }
                BUILTIN_BASE_INSTANCE => builtins.push((inst[1], "_baseInstance", STORAGE_PRIVATE)),
                _ => {}
            }
        }
    }
    if builtins.is_empty() {
        return;
    }
    let builtin = |id: u32| builtins.iter().find(|b| b.0 == id);
    // (Input pointer type, storage class, replacement pointer type, zero constant for Private)
    let mut pointers: Vec<(u32, u32, u32, u32)> = Vec::new();
    for inst in &spirv.code {
        if op(inst) != OP_VARIABLE || inst.len() < 4 {
            continue;
        }
        if let Some(&(_, _, storage)) = builtin(inst[2]) {
            if !pointers.iter().any(|p| p.0 == inst[1] && p.1 == storage) {
                pointers.push((inst[1], storage, 0, 0));
            }
        }
    }
    for pointer in &mut pointers {
        pointer.2 = spirv.fresh_id();
        if pointer.1 == STORAGE_PRIVATE {
            pointer.3 = spirv.fresh_id();
        }
    }
    let mut code = Vec::with_capacity(spirv.code.len() + 2 * pointers.len() + builtins.len());
    let mut named = false;
    for inst in std::mem::take(&mut spirv.code) {
        match op(&inst) {
            OP_CAPABILITY if inst.get(1) == Some(&CAPABILITY_DRAW_PARAMETERS) => continue,
            OP_DECORATE if inst.len() == 4 && builtin(inst[1]).is_some() => continue,
            OP_NAME if inst.len() >= 2 && builtin(inst[1]).is_some() => continue,
            OP_NAME | OP_MEMBER_NAME | OP_DECORATE if !named => {
                named = true;
                for (id, name, _) in &builtins {
                    let mut operands = vec![*id];
                    operands.extend(encode(name));
                    code.push(instruction(OP_NAME, &operands));
                }
            }
            _ => {}
        }
        match op(&inst) {
            OP_TYPE_POINTER if inst.len() == 4 => {
                let original = inst[1];
                let pointee = inst[3];
                code.push(inst);
                for &(_, storage, pointer, zero) in pointers.iter().filter(|p| p.0 == original) {
                    code.push(instruction(OP_TYPE_POINTER, &[pointer, storage, pointee]));
                    if storage == STORAGE_PRIVATE {
                        code.push(instruction(OP_CONSTANT, &[pointee, zero, 0]));
                    }
                }
            }
            OP_VARIABLE if inst.len() >= 4 && builtin(inst[2]).is_some() => {
                let Some(&(_, _, storage)) = builtin(inst[2]) else {
                    continue;
                };
                let Some(&(_, _, pointer, zero)) =
                    pointers.iter().find(|p| p.0 == inst[1] && p.1 == storage)
                else {
                    code.push(inst);
                    continue;
                };
                let mut operands = vec![pointer, inst[2], storage];
                if storage == STORAGE_PRIVATE {
                    operands.push(zero);
                }
                code.push(instruction(OP_VARIABLE, &operands));
            }
            _ => code.push(inst),
        }
    }
    spirv.code = code;
}

fn decode(words: &[u32]) -> String {
    let bytes: Vec<u8> = words
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .take_while(|b| *b != 0)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn encode(text: &str) -> Vec<u32> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    bytes
        .chunks_exact(4)
        .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
        .collect()
}

/// Writes JSON in call order; a comma goes before every value but the first in its container.
struct Json {
    text: String,
    fresh: Vec<bool>,
    after_key: bool,
}

impl Json {
    fn object() -> Json {
        Json {
            text: "{".into(),
            fresh: vec![true],
            after_key: false,
        }
    }

    fn finish(mut self) -> String {
        self.text.push('}');
        self.text
    }

    fn separate(&mut self) {
        if std::mem::take(&mut self.after_key) {
            return;
        }
        if let Some(fresh) = self.fresh.last_mut() {
            if !std::mem::take(fresh) {
                self.text.push(',');
            }
        }
    }

    fn key(&mut self, key: &str) -> &mut Self {
        self.separate();
        push_string(&mut self.text, key);
        self.text.push(':');
        self.after_key = true;
        self
    }

    fn string(&mut self, value: &str) {
        self.separate();
        push_string(&mut self.text, value);
    }

    fn number(&mut self, value: u32) {
        self.separate();
        let _ = write!(self.text, "{value}");
    }

    fn null(&mut self) {
        self.separate();
        self.text.push_str("null");
    }

    fn begin_array(&mut self) {
        self.separate();
        self.text.push('[');
        self.fresh.push(true);
    }

    fn end_array(&mut self) {
        self.fresh.pop();
        self.text.push(']');
    }

    fn begin_object(&mut self) {
        self.separate();
        self.text.push('{');
        self.fresh.push(true);
    }

    fn end_object(&mut self) {
        self.fresh.pop();
        self.text.push('}');
    }

    fn binding(&mut self, binding: Binding) {
        if let Some((set, binding)) = binding {
            self.key("set").number(set);
            self.key("binding").number(binding);
        }
    }

    fn members(&mut self, members: &[(String, u32)]) {
        self.key("members").begin_array();
        for (name, offset) in members {
            self.begin_object();
            self.key("name").string(name);
            self.key("offset").number(*offset);
            self.end_object();
        }
        self.end_array();
    }
}

fn push_string(out: &mut String, value: &str) {
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webgl_reserved_and_long_names_are_rewritten() {
        assert_eq!(webgl_name("webgl_x", 1024).as_deref(), Some("xwebgl_x"));
        assert_eq!(webgl_name("_webgl_x", 1024).as_deref(), Some("x_webgl_x"));
        assert_eq!(webgl_name("color", 1024), None);
        let short = webgl_name(&"a".repeat(1100), 1024).unwrap();
        assert!(short.len() <= 1008, "{}", short.len());
        assert_ne!(webgl_name(&"b".repeat(1100), 1024).unwrap(), short);
    }
}
