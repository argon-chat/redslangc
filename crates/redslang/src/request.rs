use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

/// A code generation target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Target {
    /// HLSL source, for D3D11/D3D12.
    Hlsl,
    /// WGSL source, for WebGPU and wgpu.
    Wgsl,
    /// Metal Shading Language source.
    Metal,
    /// SPIR-V binary, not run through spirv-opt.
    Spirv,
    /// GLSL source.
    Glsl,
    /// Shader model 6.0 bytecode, compiled from Slang's HLSL using DXC.
    Dxil,
    /// Shader model 5.1 bytecode, compiled from Slang's HLSL on Windows.
    Dxbc,
    /// C++17 source for CPU compute kernels.
    Cpp,
}

impl Target {
    /// Every target, in a stable order.
    pub const ALL: [Target; 8] = [
        Target::Hlsl,
        Target::Wgsl,
        Target::Metal,
        Target::Spirv,
        Target::Glsl,
        Target::Dxil,
        Target::Dxbc,
        Target::Cpp,
    ];

    /// Lowercase name, as accepted by [`FromStr`].
    pub fn name(self) -> &'static str {
        match self {
            Target::Hlsl => "hlsl",
            Target::Wgsl => "wgsl",
            Target::Metal => "metal",
            Target::Spirv => "spirv",
            Target::Glsl => "glsl",
            Target::Dxil => "dxil",
            Target::Dxbc => "dxbc",
            Target::Cpp => "cpp",
        }
    }

    /// Conventional file extension, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Target::Spirv => "spv",
            _ => self.name(),
        }
    }

    /// True when the output is binary rather than UTF-8 text.
    pub fn is_binary(self) -> bool {
        matches!(self, Target::Spirv | Target::Dxil | Target::Dxbc)
    }

    pub(crate) fn direct_profile(self) -> Option<&'static str> {
        match self {
            Target::Dxil => Some("sm_6_0"),
            Target::Dxbc => Some("sm_5_1"),
            _ => None,
        }
    }

    /// Attaches a profile such as `sm_5_0` or `spirv_1_5`.
    pub fn with_profile(self, profile: impl Into<String>) -> TargetSpec {
        TargetSpec {
            target: self,
            profile: Some(profile.into()),
        }
    }

    /// `SlangCompileTarget` value.
    pub(crate) fn slang_format(self) -> i32 {
        match self {
            Target::Hlsl | Target::Dxil | Target::Dxbc => 5,
            Target::Wgsl => 28,
            Target::Metal => 24,
            Target::Spirv => 6,
            Target::Glsl => 2,
            Target::Cpp => 13,
        }
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Target {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let lower = s.to_ascii_lowercase();
        Ok(match lower.as_str() {
            "hlsl" => Target::Hlsl,
            "wgsl" => Target::Wgsl,
            "metal" | "msl" => Target::Metal,
            "spirv" | "spir-v" | "spv" => Target::Spirv,
            "glsl" => Target::Glsl,
            "dxil" => Target::Dxil,
            "dxbc" => Target::Dxbc,
            "cpp" => Target::Cpp,
            _ => {
                let names: Vec<_> = Target::ALL.iter().map(|t| t.name()).collect();
                return Err(format!(
                    "unknown target `{s}` (expected one of: {})",
                    names.join(", ")
                ));
            }
        })
    }
}

/// The GLSL dialect of a [`Target::Glsl`] output, chosen by its profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GlslLevel {
    /// No profile: Vulkan GLSL 4.50 with separate textures and samplers and descriptor sets.
    Vulkan,
    /// `330` to `460`: desktop OpenGL GLSL.
    Desktop(u16),
    /// `es300`: GLSL ES 3.00, for WebGL 2 and OpenGL ES 3.0.
    Es300,
}

impl GlslLevel {
    /// Every profile the `glsl` target accepts.
    pub const PROFILES: [&'static str; 9] = [
        "es300", "330", "400", "410", "420", "430", "440", "450", "460",
    ];

    /// The level for a `glsl` profile; `None` is [`GlslLevel::Vulkan`].
    pub fn from_profile(profile: Option<&str>) -> Result<GlslLevel, String> {
        let Some(profile) = profile else {
            return Ok(GlslLevel::Vulkan);
        };
        match profile.to_ascii_lowercase().as_str() {
            "es300" => Ok(GlslLevel::Es300),
            "es100" => Err(
                "glsl:es100 (GLSL ES 1.00, WebGL 1) is not supported; use glsl:es300 for WebGL 2 \
                 and OpenGL ES 3.0"
                    .into(),
            ),
            p => match p.parse::<u16>() {
                Ok(v @ (330 | 400 | 410 | 420 | 430 | 440 | 450 | 460)) => {
                    Ok(GlslLevel::Desktop(v))
                }
                _ => Err(format!(
                    "unknown profile `{profile}` for target glsl (expected one of: {}, or none \
                     for Vulkan GLSL)",
                    GlslLevel::PROFILES.join(", ")
                )),
            },
        }
    }

    /// The profile name, as in `glsl:es300`; `None` for Vulkan GLSL.
    pub fn profile(self) -> Option<String> {
        match self {
            GlslLevel::Vulkan => None,
            GlslLevel::Desktop(v) => Some(v.to_string()),
            GlslLevel::Es300 => Some("es300".into()),
        }
    }

    /// What follows `#version`.
    pub fn version(self) -> String {
        match self {
            GlslLevel::Vulkan => "450".into(),
            GlslLevel::Desktop(v) => v.to_string(),
            GlslLevel::Es300 => "300 es".into(),
        }
    }

    /// True for GLSL ES.
    pub fn is_es(self) -> bool {
        self == GlslLevel::Es300
    }
}

impl fmt::Display for GlslLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.profile() {
            Some(profile) => write!(f, "glsl:{profile}"),
            None => f.write_str("glsl"),
        }
    }
}

/// A target plus an optional profile.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TargetSpec {
    /// The output language.
    pub target: Target,
    /// Profile name passed to Slang's `findProfile`, e.g. `sm_5_0`; for [`Target::Glsl`], one of
    /// [`GlslLevel::PROFILES`].
    pub profile: Option<String>,
}

impl TargetSpec {
    /// The GLSL dialect for a `glsl` target; `None` for other targets.
    pub fn glsl_level(&self) -> Option<Result<GlslLevel, String>> {
        (self.target == Target::Glsl).then(|| GlslLevel::from_profile(self.profile.as_deref()))
    }

    /// A `glsl` target compiled through SPIR-V for OpenGL or GLSL ES.
    pub(crate) fn gl_level(&self) -> Option<GlslLevel> {
        match self.glsl_level() {
            Some(Ok(GlslLevel::Vulkan)) | Some(Err(_)) | None => None,
            Some(Ok(level)) => Some(level),
        }
    }
}

impl From<Target> for TargetSpec {
    fn from(target: Target) -> Self {
        TargetSpec {
            target,
            profile: None,
        }
    }
}

impl FromStr for TargetSpec {
    type Err = String;

    /// Parses `TARGET` or `TARGET:PROFILE`, e.g. `hlsl:sm_5_0`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let spec: TargetSpec = match s.split_once(':') {
            Some((target, profile)) if !profile.is_empty() => {
                target.parse::<Target>()?.with_profile(profile)
            }
            Some(_) => return Err(format!("`{s}`: empty profile after `:`")),
            None => s.parse::<Target>()?.into(),
        };
        if let Some(Err(message)) = spec.glsl_level() {
            return Err(message);
        }
        Ok(spec)
    }
}

/// How matrices are laid out in memory. Slang's own default has changed between releases.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MatrixLayout {
    /// Row-major, Slang's historical default.
    #[default]
    RowMajor,
    /// Column-major.
    ColumnMajor,
}

/// Optimization level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Optimization {
    /// No optimization.
    None,
    /// Slang's default.
    #[default]
    Default,
    /// Aggressive.
    High,
    /// Everything, including slow passes.
    Maximal,
}

/// Debug information level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DebugInfo {
    /// No debug information.
    #[default]
    None,
    /// Minimal.
    Minimal,
    /// Standard.
    Standard,
    /// Everything available.
    Maximal,
}

/// A shader stage, for entry points without a `[shader("...")]` attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
#[allow(missing_docs)]
pub enum Stage {
    Vertex,
    Hull,
    Domain,
    Geometry,
    Fragment,
    Compute,
    RayGeneration,
    Intersection,
    AnyHit,
    ClosestHit,
    Miss,
    Callable,
    Mesh,
    Amplification,
}

impl Stage {
    pub(crate) fn slang_stage(self) -> u32 {
        match self {
            Stage::Vertex => 1,
            Stage::Hull => 2,
            Stage::Domain => 3,
            Stage::Geometry => 4,
            Stage::Fragment => 5,
            Stage::Compute => 6,
            Stage::RayGeneration => 7,
            Stage::Intersection => 8,
            Stage::AnyHit => 9,
            Stage::ClosestHit => 10,
            Stage::Miss => 11,
            Stage::Callable => 12,
            Stage::Mesh => 13,
            Stage::Amplification => 14,
        }
    }
}

impl FromStr for Stage {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "vertex" => Stage::Vertex,
            "hull" => Stage::Hull,
            "domain" => Stage::Domain,
            "geometry" => Stage::Geometry,
            "fragment" | "pixel" => Stage::Fragment,
            "compute" => Stage::Compute,
            "raygeneration" => Stage::RayGeneration,
            "intersection" => Stage::Intersection,
            "anyhit" => Stage::AnyHit,
            "closesthit" => Stage::ClosestHit,
            "miss" => Stage::Miss,
            "callable" => Stage::Callable,
            "mesh" => Stage::Mesh,
            "amplification" => Stage::Amplification,
            _ => return Err(format!("unknown stage `{s}`")),
        })
    }
}

/// An entry point to compile by name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EntryPoint {
    /// Function name.
    pub name: String,
    /// Stage, required when the function has no `[shader("...")]` attribute.
    pub stage: Option<Stage>,
}

impl FromStr for EntryPoint {
    type Err = String;

    /// Parses `NAME` or `NAME:STAGE`, e.g. `main:fragment`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once(':') {
            Some((name, stage)) => Ok(EntryPoint {
                name: name.to_owned(),
                stage: Some(stage.parse()?),
            }),
            None => Ok(EntryPoint {
                name: s.to_owned(),
                stage: None,
            }),
        }
    }
}

/// One compilation: a source, its in-memory dependencies, targets and options.
#[derive(Clone, Debug, Hash)]
pub struct Request {
    pub(crate) source_name: String,
    pub(crate) source: String,
    pub(crate) module_name: Option<String>,
    pub(crate) targets: Vec<TargetSpec>,
    pub(crate) files: Vec<(String, Vec<u8>)>,
    pub(crate) search_paths: Vec<PathBuf>,
    pub(crate) defines: Vec<(String, String)>,
    pub(crate) entry_points: Vec<EntryPoint>,
    pub(crate) matrix_layout: MatrixLayout,
    pub(crate) optimization: Optimization,
    pub(crate) debug_info: DebugInfo,
    pub(crate) line_directives: bool,
    pub(crate) reflection: bool,
    pub(crate) warnings_as_errors: bool,
    pub(crate) dynamic_dispatch: Option<(bool, Vec<String>)>,
    pub(crate) declarations: bool,
    pub(crate) interfaces: Vec<String>,
    pub(crate) dxc: Option<PathBuf>,
}

impl Request {
    /// A request for `source`, named `source_name` in `#line` directives and diagnostics.
    pub fn new(source_name: impl Into<String>, source: impl Into<String>) -> Self {
        Request {
            source_name: source_name.into(),
            source: source.into(),
            module_name: None,
            targets: Vec::new(),
            files: Vec::new(),
            search_paths: Vec::new(),
            defines: Vec::new(),
            entry_points: Vec::new(),
            matrix_layout: MatrixLayout::RowMajor,
            optimization: Optimization::Default,
            debug_info: DebugInfo::None,
            line_directives: true,
            reflection: true,
            warnings_as_errors: false,
            dynamic_dispatch: None,
            declarations: false,
            interfaces: Vec::new(),
            dxc: None,
        }
    }

    /// Adds an output target; compile once, get code for each.
    pub fn target(mut self, target: impl Into<TargetSpec>) -> Self {
        self.targets.push(target.into());
        self
    }

    /// Overrides the DXC library or its directory for [`Target::Dxil`].
    pub fn dxc(mut self, path: impl Into<PathBuf>) -> Self {
        self.dxc = Some(path.into());
        self
    }

    /// Module name of the source; derived from the source name when unset.
    pub fn module_name(mut self, name: impl Into<String>) -> Self {
        self.module_name = Some(name.into());
        self
    }

    /// Makes `import <name>;` resolve to `source` from memory. Dotted names map to directories.
    pub fn module(mut self, name: &str, source: impl Into<String>) -> Self {
        let source = source.into().into_bytes();
        let path = name.replace('.', "/");
        let dashed = path.replace('_', "-");
        if dashed != path {
            self.files.push((format!("{dashed}.slang"), source.clone()));
        }
        self.files.push((format!("{path}.slang"), source));
        self
    }

    /// Serves `contents` at `path` for `#include` and `import`, before any search path.
    pub fn file(mut self, path: impl Into<String>, contents: impl Into<Vec<u8>>) -> Self {
        self.files.push((path.into(), contents.into()));
        self
    }

    /// Adds a directory searched for `import` and `#include`.
    pub fn search_path(mut self, dir: impl Into<PathBuf>) -> Self {
        self.search_paths.push(dir.into());
        self
    }

    /// Defines a preprocessor macro.
    pub fn define(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.defines.push((name.into(), value.into()));
        self
    }

    /// Compiles only the named entry point(s) instead of every `[shader(...)]` function.
    pub fn entry_point(mut self, entry: impl Into<EntryPointArg>) -> Self {
        self.entry_points.push(entry.into().0);
        self
    }

    /// Matrix layout; row-major unless set.
    pub fn matrix_layout(mut self, layout: MatrixLayout) -> Self {
        self.matrix_layout = layout;
        self
    }

    /// Optimization level.
    pub fn optimization(mut self, level: Optimization) -> Self {
        self.optimization = level;
        self
    }

    /// Debug information level.
    pub fn debug_info(mut self, level: DebugInfo) -> Self {
        self.debug_info = level;
        self
    }

    /// Emits `#line` directives (on by default) naming the source by its source name.
    pub fn line_directives(mut self, enabled: bool) -> Self {
        self.line_directives = enabled;
        self
    }

    /// Produces reflection JSON per target (on by default).
    pub fn reflection(mut self, enabled: bool) -> Self {
        self.reflection = enabled;
        self
    }

    /// Treats every warning as an error.
    pub fn warnings_as_errors(mut self, enabled: bool) -> Self {
        self.warnings_as_errors = enabled;
        self
    }

    /// Reports dynamic dispatch as warnings or errors, in all modules when the prefix list is empty.
    pub fn report_dynamic_dispatch(
        mut self,
        as_errors: bool,
        module_prefixes: Vec<String>,
    ) -> Self {
        self.dynamic_dispatch = Some((as_errors, module_prefixes));
        self
    }

    /// Produces [`Output::declarations`](crate::Output::declarations): what the loaded modules
    /// declare and where.
    pub fn declarations(mut self, enabled: bool) -> Self {
        self.declarations = enabled;
        self
    }

    /// An interface, by a name the module can see, whose implementing structs the declarations
    /// list under `conforms`.
    pub fn interface(mut self, name: impl Into<String>) -> Self {
        self.interfaces.push(name.into());
        self
    }

    /// The module name Slang sees: the explicit one, else the source name's stem as an identifier.
    pub fn effective_module_name(&self) -> String {
        if let Some(name) = &self.module_name {
            return name.clone();
        }
        let file = self
            .source_name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&self.source_name);
        let stem = file.strip_suffix(".slang").unwrap_or(file);
        sanitize_identifier(stem)
    }
}

/// Converts a name into a Slang identifier by replacing anything else with `_`.
pub fn sanitize_identifier(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

/// Accepts a name (`"main"`), `"main:fragment"`, or an [`EntryPoint`].
#[derive(Debug)]
pub struct EntryPointArg(EntryPoint);

impl From<EntryPoint> for EntryPointArg {
    fn from(entry: EntryPoint) -> Self {
        EntryPointArg(entry)
    }
}

impl From<&str> for EntryPointArg {
    fn from(name: &str) -> Self {
        EntryPointArg(EntryPoint {
            name: name.to_owned(),
            stage: None,
        })
    }
}

impl From<(&str, Stage)> for EntryPointArg {
    fn from((name, stage): (&str, Stage)) -> Self {
        EntryPointArg(EntryPoint {
            name: name.to_owned(),
            stage: Some(stage),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_spec_parses_profiles() {
        let spec: TargetSpec = "hlsl:sm_5_0".parse().unwrap();
        assert_eq!(spec, Target::Hlsl.with_profile("sm_5_0"));
        assert_eq!("WGSL".parse::<TargetSpec>().unwrap(), Target::Wgsl.into());
        assert!("hlsl:".parse::<TargetSpec>().is_err());
        assert!("unknown".parse::<TargetSpec>().is_err());
        for profile in GlslLevel::PROFILES {
            let spec: TargetSpec = format!("glsl:{profile}").parse().unwrap();
            assert_eq!(
                spec.glsl_level().unwrap().unwrap().profile().as_deref(),
                Some(profile)
            );
        }
        for rejected in ["glsl:es100", "glsl:glsl_330", "glsl:es310", "glsl:150"] {
            assert!(rejected.parse::<TargetSpec>().is_err(), "{rejected}");
        }
        for target in Target::ALL {
            assert_eq!(target.name().parse::<Target>().unwrap(), target);
        }
    }

    #[test]
    fn entry_points_parse_stages() {
        let entry: EntryPoint = "main:pixel".parse().unwrap();
        assert_eq!(entry.stage, Some(Stage::Fragment));
        assert_eq!("cs".parse::<EntryPoint>().unwrap().stage, None);
        assert!("main:nope".parse::<EntryPoint>().is_err());
    }

    #[test]
    fn module_names_derive_from_source_names() {
        let req = Request::new("shaders/glow-fx.slang", "");
        assert_eq!(req.effective_module_name(), "glow_fx");
        assert_eq!(
            Request::new(r"C:\x\9lives.slang", "").effective_module_name(),
            "_9lives"
        );
        assert_eq!(
            Request::new("Свет.slang", "").effective_module_name(),
            "____"
        );
        assert_eq!(
            Request::new("a", "")
                .module_name("m")
                .effective_module_name(),
            "m"
        );
    }

    #[test]
    fn modules_register_dashed_file_names() {
        let req = Request::new("a", "").module("engine.my_math", "x");
        let paths: Vec<_> = req.files.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(paths, ["engine/my-math.slang", "engine/my_math.slang"]);
    }
}
