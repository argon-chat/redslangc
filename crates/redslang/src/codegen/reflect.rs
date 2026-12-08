//! What a WGSL module declares and uses, as naga reads it: its structs laid out by WGSL's rules,
//! its globals, what each entry point takes, returns and uses, and which textures it samples with
//! which sampler. A build lays out buffers and writes pipeline layouts from these facts.

use std::collections::{BTreeSet, HashMap};

use naga::common::wgsl::{ToWgsl, TryToWgsl, TypeContext};
use naga::proc::Layouter;
use naga::valid::Capabilities;
use naga::{
    AddressSpace, ArraySize, Binding, Block, Expression, Function, GlobalVariable, Handle,
    ImageClass, Interpolation, Module, SampleLevel, Sampling, Scalar, ScalarKind, Statement,
    StorageAccess, Type, TypeInner,
};

use super::wgsl::blank_enable_subgroups;
use super::{Error, Stage};

/// A type as WGSL spells it, with what a layout needs of it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum WgslType {
    Scalar(&'static str),
    Vector {
        scalar: &'static str,
        length: u8,
    },
    Matrix {
        columns: u8,
        rows: u8,
        scalar: &'static str,
    },
    Atomic(&'static str),
    /// `count` is `None` for a runtime-sized array or one sized by an override.
    Array {
        element: Box<WgslType>,
        count: Option<u32>,
        stride: u32,
    },
    BindingArray {
        element: Box<WgslType>,
        count: Option<u32>,
    },
    Struct(String),
    /// A texture, sampler or other handle: `texture_storage_2d` with `["rgba8unorm", "write"]`.
    Opaque {
        name: String,
        params: Vec<String>,
    },
}

/// A struct member at its offset.
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct Member {
    pub name: String,
    pub ty: WgslType,
    pub offset: u32,
}

/// A struct with the size and alignment WGSL's layout rules give it.
#[derive(Clone, Debug)]
#[allow(missing_docs)]
pub struct StructLayout {
    pub name: String,
    pub size: u32,
    pub align: u32,
    pub members: Vec<Member>,
}

/// A module-scope variable.
#[derive(Clone, Debug)]
pub struct Global {
    /// Its name in the WGSL.
    pub name: String,
    /// `uniform`, `storage`, `workgroup`, `private`, `immediate`, or `None` for a handle.
    pub space: Option<&'static str>,
    /// A storage buffer's `read` or `read_write`.
    pub access: Option<&'static str>,
    /// `(group, binding)` of a resource.
    pub binding: Option<(u32, u32)>,
    /// Its type.
    pub ty: WgslType,
    /// Bytes; a runtime-sized array counts one element. `None` for a handle or an override-sized
    /// array.
    pub size: Option<u32>,
}

/// A value an entry point takes or returns; `ty` is its type as WGSL spells it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum Io {
    Location {
        location: u32,
        ty: String,
        /// `@interpolate` as written: `flat`, `linear,centroid`; `None` for the default.
        interpolate: Option<String>,
        blend_src: Option<u32>,
    },
    Builtin {
        name: String,
        ty: String,
    },
}

/// An entry point and what it uses.
#[derive(Clone, Debug)]
pub struct EntryUse {
    /// Its name in the WGSL.
    pub name: String,
    /// Its stage.
    pub stage: Stage,
    /// What it takes, structs flattened.
    pub inputs: Vec<Io>,
    /// What it returns, structs flattened.
    pub outputs: Vec<Io>,
    /// The `(group, binding)`s it uses, directly or through the functions it calls, sorted.
    pub bindings: Vec<(u32, u32)>,
    /// Bytes of workgroup memory as wgpu counts it, each variable rounded up to 16; `None` when a
    /// variable's size is known only to a pipeline.
    pub workgroup_storage: Option<u32>,
}

/// A texture sampled with a sampler, through a builtin, possibly through function arguments.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Sample {
    /// The texture global.
    pub texture: String,
    /// The sampler global; `None` when it is not a global the module passes down.
    pub sampler: Option<String>,
    /// The builtin as WGSL names it: `textureSample`, `textureGatherCompare`, …
    pub function: &'static str,
    /// A depth comparison.
    pub compare: bool,
}

/// What [`reflect_wgsl`] reads of a module.
#[derive(Clone, Debug)]
pub struct ModuleReflection {
    /// Every struct type, in declaration order.
    pub structs: Vec<StructLayout>,
    /// Every module-scope variable, in declaration order.
    pub globals: Vec<Global>,
    /// Every entry point, in declaration order.
    pub entry_points: Vec<EntryUse>,
    /// Each distinct texture and sampler pair a sampling builtin reads.
    pub samples: Vec<Sample>,
}

/// Parses `wgsl` with every capability and reflects it. The module is not validated, so a caller
/// can say in its own terms what is wrong with what it declares; an `Err` is WGSL naga cannot
/// read at all.
pub fn reflect_wgsl(wgsl: &str) -> Result<ModuleReflection, Error> {
    let text = blank_enable_subgroups(wgsl);
    let mut options = naga::front::wgsl::Options::new();
    options.capabilities = Capabilities::all();
    let module = naga::front::wgsl::Frontend::new_with_options(options)
        .parse(&text)
        .map_err(|e| Error::Parse(e.emit_to_string(&text)))?;
    Ok(Reader {
        module: &module,
        wgsl: &text,
    }
    .reflect())
}

/// The largest `@align(n)` in a struct's declaration. naga applies it to the members' offsets and
/// the struct's size, and its layouter forgets it, though WGSL counts it in the struct's alignment.
fn explicit_align(declaration: &str) -> u32 {
    declaration
        .match_indices("@align")
        .filter_map(|(at, word)| {
            let rest = declaration[at + word.len()..]
                .trim_start()
                .strip_prefix('(')?;
            let digits = rest.trim_start();
            let end = digits
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(digits.len());
            digits[..end].parse().ok()
        })
        .max()
        .unwrap_or(1)
}

fn scalar_name(scalar: Scalar) -> &'static str {
    scalar.try_to_wgsl().unwrap_or("?")
}

/// Where an image or sampler operand comes from: a global, or an argument of the function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Source {
    Global(Handle<GlobalVariable>),
    Argument(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Use {
    image: Source,
    sampler: Option<Source>,
    function: &'static str,
    compare: bool,
}

fn source(function: &Function, mut e: Handle<Expression>) -> Option<Source> {
    loop {
        match function.expressions[e] {
            Expression::GlobalVariable(h) => return Some(Source::Global(h)),
            Expression::FunctionArgument(i) => return Some(Source::Argument(i)),
            // An element of a binding array is its array.
            Expression::Access { base, .. } | Expression::AccessIndex { base, .. } => e = base,
            _ => return None,
        }
    }
}

fn sample_builtin(gather: bool, compare: bool, clamp: bool, level: &SampleLevel) -> &'static str {
    match (gather, compare, level) {
        (true, true, _) => "textureGatherCompare",
        (true, false, _) => "textureGather",
        (false, true, SampleLevel::Zero) => "textureSampleCompareLevel",
        (false, true, _) => "textureSampleCompare",
        _ if clamp => "textureSampleBaseClampToEdge",
        (false, false, SampleLevel::Auto) => "textureSample",
        (false, false, SampleLevel::Zero | SampleLevel::Exact(_)) => "textureSampleLevel",
        (false, false, SampleLevel::Bias(_)) => "textureSampleBias",
        (false, false, SampleLevel::Gradient { .. }) => "textureSampleGrad",
    }
}

fn direct_uses(function: &Function) -> Vec<Use> {
    let mut out = Vec::new();
    for (_, e) in function.expressions.iter() {
        let Expression::ImageSample {
            image,
            sampler,
            gather,
            ref level,
            depth_ref,
            clamp_to_edge,
            ..
        } = *e
        else {
            continue;
        };
        let Some(image) = source(function, image) else {
            continue;
        };
        out.push(Use {
            image,
            sampler: source(function, sampler),
            function: sample_builtin(gather.is_some(), depth_ref.is_some(), clamp_to_edge, level),
            compare: depth_ref.is_some(),
        });
    }
    out
}

fn calls(block: &Block, out: &mut Vec<(Handle<Function>, Vec<Handle<Expression>>)>) {
    for statement in block.iter() {
        match *statement {
            Statement::Block(ref b) => calls(b, out),
            Statement::If {
                ref accept,
                ref reject,
                ..
            } => {
                calls(accept, out);
                calls(reject, out);
            }
            Statement::Switch { ref cases, .. } => cases.iter().for_each(|c| calls(&c.body, out)),
            Statement::Loop {
                ref body,
                ref continuing,
                ..
            } => {
                calls(body, out);
                calls(continuing, out);
            }
            Statement::Call {
                function,
                ref arguments,
                ..
            } => out.push((function, arguments.clone())),
            _ => {}
        }
    }
}

/// The globals a function names, itself or through the functions it calls.
fn globals_used(
    module: &Module,
    function: &Function,
    memo: &mut HashMap<Handle<Function>, BTreeSet<Handle<GlobalVariable>>>,
) -> BTreeSet<Handle<GlobalVariable>> {
    let mut out: BTreeSet<_> = function
        .expressions
        .iter()
        .filter_map(|(_, e)| match *e {
            Expression::GlobalVariable(h) => Some(h),
            _ => None,
        })
        .collect();
    let mut called = Vec::new();
    calls(&function.body, &mut called);
    for (callee, _) in called {
        if !memo.contains_key(&callee) {
            let found = globals_used(module, &module.functions[callee], memo);
            memo.insert(callee, found);
        }
        out.extend(memo[&callee].iter().copied());
    }
    out
}

struct Reader<'a> {
    module: &'a Module,
    /// The text the module was parsed from, which its spans index.
    wgsl: &'a str,
}

impl Reader<'_> {
    fn reflect(&self) -> ModuleReflection {
        let module = self.module;
        let wgsl = self.wgsl;
        let mut layouter = Layouter::default();
        // The frontend laid out every type of a module it parsed.
        let _ = layouter.update(module.to_ctx());

        let type_of = |h: Handle<Type>| self.wgsl_type(h);
        let structs = module
            .types
            .iter()
            .filter_map(|(h, ty)| {
                let TypeInner::Struct { ref members, span } = ty.inner else {
                    return None;
                };
                let declaration = module
                    .types
                    .get_span(h)
                    .to_range()
                    .and_then(|r| wgsl.get(r));
                Some(StructLayout {
                    name: ty.name.clone().unwrap_or_default(),
                    size: span,
                    align: (layouter[h].alignment * 1).max(declaration.map_or(1, explicit_align)),
                    members: members
                        .iter()
                        .map(|m| Member {
                            name: m.name.clone().unwrap_or_default(),
                            ty: type_of(m.ty),
                            offset: m.offset,
                        })
                        .collect(),
                })
            })
            .collect();

        let globals: Vec<Global> = module
            .global_variables
            .iter()
            .map(|(_, g)| {
                let (space, access) = match g.space {
                    AddressSpace::Uniform => (Some("uniform"), None),
                    AddressSpace::Storage { access } => (
                        Some("storage"),
                        Some(if access.contains(StorageAccess::STORE) {
                            "read_write"
                        } else {
                            "read"
                        }),
                    ),
                    AddressSpace::WorkGroup => (Some("workgroup"), None),
                    AddressSpace::Private => (Some("private"), None),
                    AddressSpace::Immediate => (Some("immediate"), None),
                    _ => (None, None),
                };
                Global {
                    name: g.name.clone().unwrap_or_default(),
                    space,
                    access,
                    binding: g.binding.as_ref().map(|b| (b.group, b.binding)),
                    ty: type_of(g.ty),
                    size: self.size(g.ty),
                }
            })
            .collect();

        let mut memo = HashMap::new();
        let entry_points = module
            .entry_points
            .iter()
            .map(|ep| {
                let used = globals_used(module, &ep.function, &mut memo);
                let mut bindings = Vec::new();
                let mut workgroup = Some(0u32);
                for &h in &used {
                    let g = &module.global_variables[h];
                    if let Some(b) = &g.binding {
                        bindings.push((b.group, b.binding));
                    }
                    if g.space == AddressSpace::WorkGroup {
                        workgroup = workgroup
                            .zip(self.size(g.ty))
                            .map(|(n, s)| n + s.next_multiple_of(16));
                    }
                }
                bindings.sort_unstable();
                bindings.dedup();
                let mut inputs = Vec::new();
                for arg in &ep.function.arguments {
                    self.io(arg.ty, arg.binding.as_ref(), &mut inputs);
                }
                let mut outputs = Vec::new();
                if let Some(result) = &ep.function.result {
                    self.io(result.ty, result.binding.as_ref(), &mut outputs);
                }
                EntryUse {
                    name: ep.name.clone(),
                    stage: Stage::from_naga(ep.stage),
                    inputs,
                    outputs,
                    bindings,
                    workgroup_storage: workgroup,
                }
            })
            .collect();

        ModuleReflection {
            structs,
            samples: self.samples(&globals),
            globals,
            entry_points,
        }
    }

    /// Every texture the module samples with a sampler, followed through function arguments to
    /// the globals the callers pass. WGSL has no recursion, so the call graph is a DAG.
    fn samples(&self, globals: &[Global]) -> Vec<Sample> {
        let module = &self.module;
        let mut memo: HashMap<Handle<Function>, Vec<Use>> = HashMap::new();
        fn uses(
            module: &naga::Module,
            function: &Function,
            memo: &mut HashMap<Handle<Function>, Vec<Use>>,
        ) -> Vec<Use> {
            let mut out = direct_uses(function);
            let mut called = Vec::new();
            calls(&function.body, &mut called);
            for (callee, arguments) in called {
                if !memo.contains_key(&callee) {
                    let found = uses(module, &module.functions[callee], memo);
                    memo.insert(callee, found);
                }
                let through = |s: Source| match s {
                    Source::Global(_) => Some(s),
                    Source::Argument(i) => {
                        arguments.get(i as usize).and_then(|&a| source(function, a))
                    }
                };
                for u in &memo[&callee] {
                    let Some(image) = through(u.image) else {
                        continue;
                    };
                    out.push(Use {
                        image,
                        sampler: u.sampler.and_then(through),
                        ..*u
                    });
                }
            }
            out
        }
        let roots = module
            .functions
            .iter()
            .map(|(_, f)| f)
            .chain(module.entry_points.iter().map(|ep| &ep.function));
        let mut found = BTreeSet::new();
        let name = |s: Source| match s {
            Source::Global(h) => Some(globals[h.index()].name.clone()),
            Source::Argument(_) => None,
        };
        let mut out = Vec::new();
        for function in roots {
            for u in uses(module, function, &mut memo) {
                let Some(texture) = name(u.image) else {
                    continue;
                };
                let sample = Sample {
                    texture,
                    sampler: u.sampler.and_then(name),
                    function: u.function,
                    compare: u.compare,
                };
                if found.insert(sample.clone()) {
                    out.push(sample);
                }
            }
        }
        out
    }

    fn io(&self, ty: Handle<Type>, binding: Option<&Binding>, out: &mut Vec<Io>) {
        let module = &self.module;
        let Some(binding) = binding else {
            if let TypeInner::Struct { ref members, .. } = module.types[ty].inner {
                for m in members {
                    self.io(m.ty, m.binding.as_ref(), out);
                }
            }
            return;
        };
        let text = module.to_ctx().type_to_string(ty);
        out.push(match *binding {
            Binding::BuiltIn(b) => Io::Builtin {
                name: b.try_to_wgsl().unwrap_or("?").to_owned(),
                ty: text,
            },
            Binding::Location {
                location,
                interpolation,
                sampling,
                blend_src,
                ..
            } => {
                let float = module.types[ty].inner.scalar_kind() == Some(ScalarKind::Float);
                // naga gives a float without `@interpolate` perspective and center.
                let default = float
                    && interpolation == Some(Interpolation::Perspective)
                    && sampling == Some(Sampling::Center);
                let interpolate = interpolation.filter(|_| !default).map(|i| match sampling {
                    Some(s) => format!("{},{}", i.to_wgsl(), s.to_wgsl()),
                    None => i.to_wgsl().to_owned(),
                });
                Io::Location {
                    location,
                    ty: text,
                    interpolate,
                    blend_src,
                }
            }
        });
    }

    /// Bytes of a value of `ty`, a runtime-sized array counting one element.
    fn size(&self, ty: Handle<Type>) -> Option<u32> {
        let module = &self.module;
        match module.types[ty].inner {
            TypeInner::Array { size, stride, .. } => match size {
                ArraySize::Constant(n) => Some(n.get() * stride),
                ArraySize::Dynamic => Some(stride),
                ArraySize::Pending(_) => None,
            },
            TypeInner::Struct { ref members, span } => {
                let pending = members.iter().any(|m| self.size(m.ty).is_none());
                (!pending).then_some(span)
            }
            TypeInner::Image { .. }
            | TypeInner::Sampler { .. }
            | TypeInner::BindingArray { .. }
            | TypeInner::AccelerationStructure { .. }
            | TypeInner::RayQuery { .. } => None,
            ref inner => Some(inner.size(module.to_ctx())),
        }
    }

    fn wgsl_type(&self, ty: Handle<Type>) -> WgslType {
        let module = &self.module;
        let count = |size: ArraySize| match size {
            ArraySize::Constant(n) => Some(n.get()),
            _ => None,
        };
        match module.types[ty].inner {
            TypeInner::Scalar(s) => WgslType::Scalar(scalar_name(s)),
            TypeInner::Vector { size, scalar } => WgslType::Vector {
                scalar: scalar_name(scalar),
                length: size as u8,
            },
            TypeInner::Matrix {
                columns,
                rows,
                scalar,
            } => WgslType::Matrix {
                columns: columns as u8,
                rows: rows as u8,
                scalar: scalar_name(scalar),
            },
            TypeInner::Atomic(s) => WgslType::Atomic(scalar_name(s)),
            TypeInner::Array { base, size, stride } => WgslType::Array {
                element: Box::new(self.wgsl_type(base)),
                count: count(size),
                stride,
            },
            TypeInner::BindingArray { base, size } => WgslType::BindingArray {
                element: Box::new(self.wgsl_type(base)),
                count: count(size),
            },
            TypeInner::Struct { .. } => {
                WgslType::Struct(module.types[ty].name.clone().unwrap_or_default())
            }
            TypeInner::Image {
                dim,
                arrayed,
                class,
            } => {
                let shape = format!("{}{}", dim.to_wgsl(), if arrayed { "_array" } else { "" });
                let (name, params) = match class {
                    ImageClass::Sampled { kind, multi } => (
                        format!(
                            "texture_{}{shape}",
                            if multi { "multisampled_" } else { "" }
                        ),
                        vec![scalar_name(Scalar { kind, width: 4 }).to_owned()],
                    ),
                    ImageClass::Depth { multi } => (
                        format!(
                            "texture_depth_{}{shape}",
                            if multi { "multisampled_" } else { "" }
                        ),
                        Vec::new(),
                    ),
                    ImageClass::Storage { format, access } => {
                        let access = if access.contains(StorageAccess::ATOMIC) {
                            "atomic"
                        } else if access.contains(StorageAccess::LOAD | StorageAccess::STORE) {
                            "read_write"
                        } else if access.contains(StorageAccess::LOAD) {
                            "read"
                        } else {
                            "write"
                        };
                        (
                            format!("texture_storage_{shape}"),
                            vec![format.to_wgsl().to_owned(), access.to_owned()],
                        )
                    }
                    ImageClass::External => ("texture_external".to_owned(), Vec::new()),
                };
                WgslType::Opaque { name, params }
            }
            TypeInner::Sampler { comparison } => WgslType::Opaque {
                name: if comparison {
                    "sampler_comparison"
                } else {
                    "sampler"
                }
                .to_owned(),
                params: Vec::new(),
            },
            TypeInner::AccelerationStructure { .. } => WgslType::Opaque {
                name: "acceleration_structure".to_owned(),
                params: Vec::new(),
            },
            TypeInner::RayQuery { .. } => WgslType::Opaque {
                name: "ray_query".to_owned(),
                params: Vec::new(),
            },
            _ => WgslType::Opaque {
                name: module.to_ctx().type_to_string(ty),
                params: Vec::new(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lays_out_structs_and_follows_samples_through_arguments() {
        let wgsl = "
            struct Light { color: vec3<f32>, power: f32, dirs: array<vec4<f32>, 2> }
            struct Bag { n: u32, items: array<f32> }
            struct Std140 { @align(16) size: vec2<u32>, @align( 8 ) at: vec2<u32> }
            @group(0) @binding(0) var<uniform> light: Light;
            @group(0) @binding(2) var<uniform> padded: Std140;
            @group(0) @binding(1) var<storage, read_write> bag: Bag;
            @group(1) @binding(0) var tex: texture_2d<f32>;
            @group(1) @binding(1) var smp: sampler;
            @group(1) @binding(2) var depth: texture_depth_2d;
            @group(1) @binding(3) var cmp: sampler_comparison;
            var<workgroup> tile: array<u32, 5>;
            fn read(t: texture_2d<f32>, s: sampler, uv: vec2<f32>) -> vec4<f32> {
                return textureSampleLevel(t, s, uv, 0.0);
            }
            @fragment fn fs(@location(0) uv: vec2<f32>, @location(1) @interpolate(flat) id: u32)
                -> @location(0) vec4<f32> {
                let shadow = textureSampleCompare(depth, cmp, uv, 0.5);
                return read(tex, smp, uv) * light.power * shadow;
            }
            @compute @workgroup_size(1) fn cs() { tile[0] = bag.n; bag.items[0] = 1.0; }
        ";
        let r = reflect_wgsl(wgsl).unwrap();
        let light = r.structs.iter().find(|s| s.name == "Light").unwrap();
        assert_eq!((light.size, light.align), (48, 16));
        assert_eq!(
            light.members.iter().map(|m| m.offset).collect::<Vec<_>>(),
            [0, 12, 16]
        );
        let padded = r.structs.iter().find(|s| s.name == "Std140").unwrap();
        assert_eq!((padded.size, padded.align), (16, 16));
        let bag_struct = r.structs.iter().find(|s| s.name == "Bag").unwrap();
        assert_eq!(bag_struct.align, 4);
        let bag = r.globals.iter().find(|g| g.name == "bag").unwrap();
        assert_eq!(
            (bag.space, bag.access, bag.size),
            (Some("storage"), Some("read_write"), Some(8))
        );
        let fs = &r.entry_points[0];
        assert_eq!(fs.bindings, [(0, 0), (1, 0), (1, 1), (1, 2), (1, 3)]);
        assert_eq!(
            fs.inputs[1],
            Io::Location {
                location: 1,
                ty: "u32".into(),
                interpolate: Some("flat".into()),
                blend_src: None
            }
        );
        assert!(matches!(
            &fs.inputs[0],
            Io::Location {
                interpolate: None,
                ..
            }
        ));
        assert_eq!(r.entry_points[1].workgroup_storage, Some(32));
        let mut samples = r.samples.clone();
        samples.sort();
        assert_eq!(
            samples,
            [
                Sample {
                    texture: "depth".into(),
                    sampler: Some("cmp".into()),
                    function: "textureSampleCompare",
                    compare: true
                },
                Sample {
                    texture: "tex".into(),
                    sampler: Some("smp".into()),
                    function: "textureSampleLevel",
                    compare: false
                },
            ]
        );
    }

    #[test]
    fn reads_what_validation_would_refuse() {
        let wgsl = "
            struct Flags { @align(16) a: f32, on: bool }
            @group(0) @binding(0) var<uniform> flags: Flags;
            @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(select(0.0, flags.a, flags.on)); }
        ";
        let r = reflect_wgsl(wgsl).unwrap();
        assert_eq!((r.structs[0].size, r.structs[0].align), (16, 16));
        assert_eq!(r.entry_points[0].bindings, [(0, 0)]);
        assert!(reflect_wgsl("fn (").is_err());
    }
}
