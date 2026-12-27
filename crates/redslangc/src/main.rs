use std::collections::BTreeMap;
use std::fmt::Display;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;

use clap::{CommandFactory, FromArgMatches, Parser, ValueEnum};
use redslang::{
    CacheUse, Compiler, DebugInfo, Diagnostic, Diagnostics, EntryPoint, Error, MatrixLayout,
    Optimization, Output, Request, Severity, Target, TargetSpec,
};
use serde::{Deserialize, Deserializer, de};
use serde_json::{Map, Value, json, value::RawValue};

mod codegen;

use codegen::CodegenRequest;

const EXIT_COMPILE_ERROR: u8 = 1;
const EXIT_USAGE: u8 = 2;
const EXIT_TOOL_ERROR: u8 = 3;

/// Compile Slang shaders in-process.
///
/// Reads a .slang file (or stdin) and prints JSON with the code for every --target, reflection
/// and diagnostics, or writes the code to files with -o / --out-dir. Modules and include files
/// can come from other files under names you choose (--import, --file), or the whole request
/// can come as JSON (--request). With --codegen the WGSL also becomes SPIR-V, DXIL and metallib
/// blobs per entry point, translated by naga for a given pipeline layout.
///
/// Exit status: 0 success, 1 the shader has errors, 2 bad arguments, 3 anything else.
#[derive(Parser, Clone, Debug)]
#[command(name = "redslangc")]
struct Cli {
    /// Read and write length-prefixed JSON requests and responses until EOF.
    #[arg(long, exclusive = true)]
    serve: bool,

    /// Source file; `-` or nothing reads stdin.
    input: Option<PathBuf>,

    /// Read the source and the options that shape the compile as JSON from FILE (`-` for stdin).
    ///
    /// The keys are `source` (required) and the long names of the options below: `source-name`,
    /// `module`, `dxc`, `import` and `file` (objects from NAME or PATH to the contents), `target`,
    /// `include`, `define` and `entry` (arrays), `matrix-layout`, `optimization`, `debug`,
    /// `no-line-directives`, `warnings-as-errors`, `wgsl-reflection`, `declarations`, `interface`
    /// (an array), `dynamic-dispatch`, `dynamic-dispatch-prefix` (an array) and `codegen` (the --codegen
    /// object; `source` may then be left out if it has `wgsl`). -o, --out-dir, --reflection, --reflections and
    /// --no-reflection stay on the command line. For example:
    ///
    /// {"source": "import sk; ...", "source-name": "effects/glow.slang", "import": {"sk":
    /// "module sk; ..."}, "target": ["hlsl:sm_5_0", "wgsl"]}
    #[arg(
        long,
        value_name = "FILE",
        conflicts_with_all = [
            "input", "targets", "include", "imports", "files", "module", "source_name", "defines",
            "entries", "matrix_layout", "optimization", "debug", "no_line_directives",
            "warnings_as_errors", "dynamic_dispatch", "dynamic_dispatch_prefix", "codegen", "wgsl_reflection", "declarations", "interfaces",
        ]
    )]
    request: Option<PathBuf>,

    /// Build blobs from the WGSL as the JSON object in FILE describes, into the `codegen` key of
    /// the JSON output.
    ///
    /// Keys: `layout` (a GPUPipelineLayoutDescriptor with its bind group layouts inline, plus
    /// `immediateSize`), `backends` (`spirv`, `dxil`, `metallib`), `entry-points`, `vertex` (per
    /// vertex entry point: `fragments`, `fragment-inputs`, `depth-only`, `metal`),
    /// `capabilities`, `subgroups`, `text` and `wgsl` (WGSL to use instead of the source's).
    #[arg(long, value_name = "FILE", conflicts_with_all = ["output", "out_dir"])]
    codegen: Option<PathBuf>,

    /// The dxcompiler library (or a directory holding it) for DXIL, instead of the one beside
    /// redslangc or in $REDSLANG_DXC.
    #[arg(long, value_name = "PATH")]
    dxc: Option<PathBuf>,

    /// Output target, repeatable: hlsl, wgsl, metal, spirv, glsl, cpp (compute), dxil (6.0), dxbc (5.1,
    /// Windows). Append `:PROFILE` for a profile, e.g. `hlsl:sm_5_0`. The glsl profile is a
    /// GLSL level: es300 (WebGL 2) or 330 to 460 (OpenGL); plain glsl is Vulkan GLSL. DXIL,
    /// DXBC and the GLSL levels compile one entry point; use --entry to select it.
    #[arg(
        short,
        long = "target",
        value_name = "TARGET[:PROFILE]",
        default_value = "wgsl"
    )]
    targets: Vec<TargetSpec>,

    /// Write the code to FILE instead of printing JSON (one target only).
    #[arg(short, long, value_name = "FILE", conflicts_with = "out_dir")]
    output: Option<PathBuf>,

    /// Write `<module>.<ext>` per target into DIR instead of printing JSON.
    #[arg(long, value_name = "DIR")]
    out_dir: Option<PathBuf>,

    /// Also write the first target's reflection JSON to FILE.
    #[arg(long, value_name = "FILE")]
    reflection: Option<PathBuf>,

    /// Write every target's reflection JSON to FILE, keyed by target name.
    #[arg(long, value_name = "FILE")]
    reflections: Option<PathBuf>,

    /// Leave reflection out of the JSON output.
    #[arg(long)]
    no_reflection: bool,

    /// Add what naga reads of the WGSL target to the JSON output, as `wgsl-reflection`: structs
    /// with their layout, globals, each entry point's inputs, outputs, bindings and workgroup
    /// memory, and the textures sampled with each sampler.
    #[arg(long, conflicts_with_all = ["output", "out_dir"])]
    wgsl_reflection: bool,

    /// Add what the loaded modules declare to the JSON output, as `declarations`: each
    /// declaration's kind, name, file, line and column, user-defined attributes and, for a
    /// variable, its type. A compile that fails after its modules load still has them.
    #[arg(long, conflicts_with_all = ["output", "out_dir"])]
    declarations: bool,

    /// With --declarations, list under a struct's `conforms` whether it implements INTERFACE,
    /// repeatable.
    #[arg(
        long = "interface",
        value_name = "INTERFACE",
        requires = "declarations"
    )]
    interfaces: Vec<String>,

    /// Directory searched for `import` and `#include`, repeatable.
    #[arg(short = 'I', long = "include", value_name = "DIR")]
    include: Vec<PathBuf>,

    /// Serve FILE as module NAME, repeatable: `import NAME;` finds it without a search path,
    /// and #line directives and diagnostics call it `NAME.slang` (`a.b` is `a/b.slang`).
    #[arg(long = "import", value_name = "NAME=FILE")]
    imports: Vec<Mapping>,

    /// Serve FILE at PATH for `#include` and `import`, repeatable; #line directives and
    /// diagnostics call it PATH.
    #[arg(long = "file", value_name = "PATH=FILE")]
    files: Vec<Mapping>,

    /// Module name of the source [default: the file stem, or `shader` for stdin].
    #[arg(short, long = "module", value_name = "NAME")]
    module: Option<String>,

    /// Name used for the source in #line directives and diagnostics [default: the input path as
    /// given, or `<module>.slang` for stdin].
    #[arg(long, value_name = "NAME")]
    source_name: Option<String>,

    /// Preprocessor macro, repeatable.
    #[arg(short = 'D', long = "define", value_name = "NAME[=VALUE]")]
    defines: Vec<String>,

    /// Entry point to compile, repeatable [default: every `[shader(...)]` function]. Append
    /// `:STAGE` when the function has no `[shader]` attribute.
    #[arg(short, long = "entry", value_name = "NAME[:STAGE]")]
    entries: Vec<EntryPoint>,

    /// Matrix layout.
    #[arg(long, value_enum, default_value_t = Layout::RowMajor)]
    matrix_layout: Layout,

    /// Optimization level.
    #[arg(short = 'O', long, value_enum, default_value_t = Level::Default)]
    optimization: Level,

    /// Debug information level.
    #[arg(short = 'g', long = "debug", value_enum, default_value_t = Debug::None)]
    debug: Debug,

    /// Omit #line directives.
    #[arg(long)]
    no_line_directives: bool,

    /// Treat warnings as errors.
    #[arg(long)]
    warnings_as_errors: bool,

    /// Report runtime dispatch sites as warnings or errors.
    #[arg(long, value_enum, default_value_t = Dispatch::Off)]
    dynamic_dispatch: Dispatch,

    /// Limit dynamic dispatch reports to modules with this name prefix, repeatable.
    #[arg(long, value_name = "PREFIX")]
    dynamic_dispatch_prefix: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Dispatch {
    #[default]
    Off,
    #[value(alias = "warning")]
    #[serde(alias = "warning")]
    Warn,
    Error,
}

#[derive(Clone, Copy, Debug, ValueEnum, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Layout {
    RowMajor,
    ColumnMajor,
}

#[derive(Clone, Copy, Debug, ValueEnum, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Level {
    None,
    Default,
    High,
    Maximal,
}

#[derive(Clone, Copy, Debug, ValueEnum, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Debug {
    None,
    Minimal,
    Standard,
    Maximal,
}

/// `NAME=FILE` for --import and --file.
#[derive(Clone, Debug)]
struct Mapping {
    name: String,
    file: PathBuf,
}

impl FromStr for Mapping {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once('=') {
            Some((name, file)) if !name.is_empty() && !file.is_empty() => Ok(Mapping {
                name: name.to_owned(),
                file: file.into(),
            }),
            _ => Err(format!("expected NAME=FILE, got `{s}`")),
        }
    }
}

/// The --request JSON.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct JsonRequest {
    dxc: Option<PathBuf>,
    source: Option<String>,
    codegen: Option<CodegenRequest>,
    source_name: Option<String>,
    module: Option<String>,
    #[serde(default)]
    import: BTreeMap<String, String>,
    #[serde(default)]
    file: BTreeMap<String, String>,
    #[serde(default, deserialize_with = "parsed")]
    target: Vec<TargetSpec>,
    #[serde(default)]
    include: Vec<PathBuf>,
    #[serde(default)]
    define: Vec<String>,
    #[serde(default, deserialize_with = "parsed")]
    entry: Vec<EntryPoint>,
    matrix_layout: Option<Layout>,
    optimization: Option<Level>,
    debug: Option<Debug>,
    #[serde(default)]
    no_line_directives: bool,
    #[serde(default)]
    warnings_as_errors: bool,
    #[serde(default)]
    dynamic_dispatch: Dispatch,
    #[serde(default)]
    dynamic_dispatch_prefix: Vec<String>,
    #[serde(default)]
    wgsl_reflection: bool,
    #[serde(default)]
    declarations: bool,
    #[serde(default)]
    interface: Vec<String>,
}

fn parsed<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr<Err: Display>,
{
    Vec::<String>::deserialize(deserializer)?
        .iter()
        .map(|s| s.parse().map_err(de::Error::custom))
        .collect()
}

/// The source and the in-memory files it may import or include; no source when a codegen
/// request brings its own WGSL.
struct Sources {
    source: Option<String>,
    module: Option<String>,
    source_name: String,
    imports: Vec<(String, String)>,
    files: Vec<(String, Vec<u8>)>,
}

// Forward the compiler's JSON without decoding a potentially deep tree again.
#[derive(serde::Serialize)]
struct Response {
    #[serde(flatten)]
    fields: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    declarations: Option<Box<RawValue>>,
}

impl From<Value> for Response {
    fn from(fields: Value) -> Self {
        Self {
            fields,
            declarations: None,
        }
    }
}

struct Failure {
    fatal: bool,
    code: u8,
    message: String,
}

impl Failure {
    fn compiler(error: &Error) -> Self {
        Self {
            fatal: matches!(error, Error::Slang { .. }),
            code: EXIT_TOOL_ERROR,
            message: error.to_string(),
        }
    }

    fn usage(message: impl Into<String>) -> Failure {
        Failure {
            fatal: false,
            code: EXIT_USAGE,
            message: message.into(),
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Failure {
        Failure {
            fatal: false,
            code: EXIT_TOOL_ERROR,
            message,
        }
    }
}

fn main() -> ExitCode {
    let version = format!(
        "{} (Slang {})",
        env!("CARGO_PKG_VERSION"),
        redslang::slang_version()
    );
    let matches = Cli::command().version(version).get_matches();
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };
    match run(cli) {
        Ok(code) => ExitCode::from(code),
        Err(failure) => {
            eprintln!("redslangc: {}", failure.message);
            ExitCode::from(failure.code)
        }
    }
}

fn run(mut cli: Cli) -> Result<u8, Failure> {
    if cli.serve {
        return serve(&cli);
    }
    let (sources, codegen) = match cli.request.clone() {
        Some(path) => read_request(&mut cli, &path)?,
        None => (read_sources(&cli)?, read_codegen(&cli)?),
    };
    let (code, json) = execute(cli, sources, codegen, &mut None)?;
    if let Some(value) = json {
        print_json(&value)?;
    }
    Ok(code)
}

fn serve(defaults: &Cli) -> Result<u8, Failure> {
    let mut compiler = None;
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    let mut header = [0; 4];
    loop {
        if input.read(&mut header[..1]).map_err(|e| e.to_string())? == 0 {
            return Ok(0);
        }
        input
            .read_exact(&mut header[1..])
            .map_err(|e| format!("truncated request length: {e}"))?;
        let length = u32::from_le_bytes(header);
        let mut bytes = Vec::new();
        input
            .by_ref()
            .take(u64::from(length))
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() != length as usize {
            return Err("truncated request body".to_owned().into());
        }

        let mut cli = defaults.clone();
        let result = parse_request(&mut cli, &bytes)
            .and_then(|(sources, codegen)| execute(cli, sources, codegen, &mut compiler));
        let (value, fatal) = match result {
            Ok((_, Some(value))) => (value, false),
            Ok((_, None)) => unreachable!("serve has no file output"),
            Err(e) => (
                json!({"ok":false, "error":{"code":e.code, "message":e.message}}).into(),
                e.fatal,
            ),
        };
        let response = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
        let len = u32::try_from(response.len()).map_err(|_| "response exceeds 4 GiB".to_owned())?;
        output
            .write_all(&len.to_le_bytes())
            .and_then(|_| output.write_all(&response))
            .and_then(|_| output.flush())
            .map_err(|e| format!("writing response: {e}"))?;
        if fatal {
            return Ok(EXIT_TOOL_ERROR);
        }
    }
}

fn execute(
    mut cli: Cli,
    sources: Sources,
    codegen: Option<CodegenRequest>,
    compiler: &mut Option<Compiler>,
) -> Result<(u8, Option<Response>), Failure> {
    let codegen = codegen
        .map(|c| {
            let (parse, request) = c.resolve(cli.dxc.clone()).map_err(Failure::usage)?;
            Ok::<_, Failure>((c.wgsl, parse, request))
        })
        .transpose()?;
    let generate = |wgsl: &str, parse, request| {
        codegen::run(wgsl, parse, request).map_err(|e| Failure::usage(format!("codegen: {e}")))
    };
    // A request sets these past clap, which checks the same rules for the flags.
    if (cli.wgsl_reflection || cli.declarations) && (cli.output.is_some() || cli.out_dir.is_some())
    {
        return Err(Failure::usage(
            "wgsl-reflection and declarations are JSON output; leave out -o and --out-dir",
        ));
    }
    if !cli.interfaces.is_empty() && !cli.declarations {
        return Err(Failure::usage("interface needs declarations"));
    }
    if let Some((wgsl, parse, request)) = &codegen {
        if cli.output.is_some() || cli.out_dir.is_some() {
            return Err(Failure::usage(
                "codegen output is JSON only; leave out -o and --out-dir",
            ));
        }
        if wgsl.is_none() && !cli.targets.iter().any(|t| t.target == Target::Wgsl) {
            cli.targets.push(TargetSpec::from(Target::Wgsl));
        }
        if sources.source.is_none() {
            let wgsl = wgsl.as_deref().expect("read_request checked it");
            let (value, ok) = generate(wgsl, parse, request)?;
            let out = json!({
                "ok": ok,
                "reflection": null,
                "reflections": null,
                "diagnostics": "",
                "messages": [],
                "dependencies": [],
                "missing": [],
                "probed": [],
                "codegen": value,
            });
            return Ok((if ok { 0 } else { EXIT_COMPILE_ERROR }, Some(out.into())));
        }
    }
    let source = sources.source.expect("checked above");
    if cli.output.is_some() && cli.targets.len() > 1 {
        return Err(Failure::usage(
            "-o takes one target; use --out-dir for several",
        ));
    }
    for (i, spec) in cli.targets.iter().enumerate() {
        if cli.targets[..i].iter().any(|t| t.target == spec.target) {
            return Err(Failure::usage(format!(
                "target {} given twice",
                spec.target
            )));
        }
    }

    let mut request = Request::new(sources.source_name, source)
        .matrix_layout(match cli.matrix_layout {
            Layout::RowMajor => MatrixLayout::RowMajor,
            Layout::ColumnMajor => MatrixLayout::ColumnMajor,
        })
        .optimization(match cli.optimization {
            Level::None => Optimization::None,
            Level::Default => Optimization::Default,
            Level::High => Optimization::High,
            Level::Maximal => Optimization::Maximal,
        })
        .debug_info(match cli.debug {
            Debug::None => DebugInfo::None,
            Debug::Minimal => DebugInfo::Minimal,
            Debug::Standard => DebugInfo::Standard,
            Debug::Maximal => DebugInfo::Maximal,
        })
        .line_directives(!cli.no_line_directives)
        .warnings_as_errors(cli.warnings_as_errors)
        .reflection(cli.reflection.is_some() || cli.reflections.is_some() || !cli.no_reflection)
        .declarations(cli.declarations);
    if !matches!(cli.dynamic_dispatch, Dispatch::Off) {
        request = request.report_dynamic_dispatch(
            matches!(cli.dynamic_dispatch, Dispatch::Error),
            std::mem::take(&mut cli.dynamic_dispatch_prefix),
        );
    }
    if let Some(path) = &cli.dxc {
        request = request.dxc(path);
    }
    for interface in &cli.interfaces {
        request = request.interface(interface);
    }
    if let Some(module) = sources.module {
        request = request.module_name(module);
    }
    for (name, source) in sources.imports {
        request = request.module(&name, source);
    }
    for (path, contents) in sources.files {
        request = request.file(path, contents);
    }
    for spec in &cli.targets {
        request = request.target(spec.clone());
    }
    for dir in &cli.include {
        request = request.search_path(dir);
    }
    for define in &cli.defines {
        let (name, value) = define.split_once('=').unwrap_or((define, ""));
        request = request.define(name, value);
    }
    for entry in &cli.entries {
        request = request.entry_point(entry.clone());
    }

    let compiler = match compiler {
        Some(compiler) => compiler,
        None => compiler.insert(Compiler::new().map_err(|e| Failure::compiler(&e))?),
    };
    let json_mode = cli.output.is_none() && cli.out_dir.is_none();
    let result = if cli.serve {
        compiler.compile_cached(&request)
    } else {
        compiler.compile(&request)
    };

    if json_mode {
        let (mut value, mut code) = match &result {
            Ok(output) => (json_success(&cli, output), 0),
            Err(Error::Compile { diagnostics, .. }) => {
                (json_failure(&cli, diagnostics), EXIT_COMPILE_ERROR)
            }
            Err(other) => return Err(Failure::compiler(other)),
        };
        value["dependencies"] = Value::Array(
            compiler
                .dependencies()
                .map(|(name, path)| json!({"name":name,"path":path}))
                .collect(),
        );
        value["missing"] = Value::Array(compiler.missing().map(|(name,kind,file,line)| json!({"name":name,"kind":kind,"file":file,"line":line})).collect());
        value["probed"] = json!(compiler.probed().collect::<Vec<_>>());
        if cli.serve {
            let (state, reason) = match compiler.cache_use() {
                CacheUse::Hit => ("hit", None),
                CacheUse::Miss => ("miss", None),
                CacheUse::Skipped(reason) => ("skipped", Some(reason)),
                _ => ("skipped", None),
            };
            let reason = compiler.uncached_diagnostic().map_or_else(
                || reason.map(str::to_owned),
                |d| {
                    let file = d.file.as_deref().unwrap_or_default();
                    let line = d.line.unwrap_or_default();
                    let code = d.code.map_or_else(String::new, |c| format!(" E{c:05}"));
                    let reason = reason.unwrap_or_default();
                    Some(format!("{reason}: {file}({line}){code}: {}", d.message))
                },
            );
            value["cache"] = json!({"state": state, "reason": reason});
        }
        if let Some((wgsl, parse, request)) = &codegen {
            let generated = match (&result, wgsl) {
                (Ok(_), Some(wgsl)) => Some(generate(wgsl, parse, request)?),
                (Ok(output), None) => output
                    .get(Target::Wgsl)
                    .and_then(|t| t.text())
                    .map(|wgsl| generate(wgsl, parse, request))
                    .transpose()?,
                (Err(_), _) => None,
            };
            let (generated, ok) = generated.unwrap_or((Value::Null, code == 0));
            if !ok {
                value["ok"] = Value::Bool(false);
                code = EXIT_COMPILE_ERROR;
            }
            value["codegen"] = generated;
        }
        if let Ok(output) = &result {
            write_reflection(&cli, output)?;
        }
        let mut response = Response::from(value);
        if cli.declarations {
            let declarations = match result {
                Ok(output) => output.declarations,
                Err(Error::Compile { declarations, .. }) => declarations,
                Err(_) => unreachable!(),
            };
            response.declarations = Some(match declarations {
                Some(json) => RawValue::from_string(json).map_err(|e| e.to_string())?,
                None => RawValue::NULL.to_owned(),
            });
        }
        return Ok((code, Some(response)));
    }

    let output = match result {
        Ok(output) => output,
        Err(Error::Compile { diagnostics, .. }) => {
            eprint!("{}", diagnostics.raw);
            return Ok((EXIT_COMPILE_ERROR, None));
        }
        Err(other) => return Err(other.to_string().into()),
    };
    eprint!("{}", output.diagnostics.raw);
    if let Some(file) = &cli.output {
        write_file(file, &output.targets[0].code)?;
    }
    if let Some(dir) = &cli.out_dir {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let stem = request.effective_module_name();
        for target in &output.targets {
            write_file(
                &dir.join(format!("{stem}.{}", target.target().extension())),
                &target.code,
            )?;
        }
    }
    write_reflection(&cli, &output)?;
    Ok((0, None))
}

fn read_stdin() -> Result<String, String> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .read_to_end(&mut bytes)
        .map_err(|e| format!("reading stdin: {e}"))?;
    String::from_utf8(bytes).map_err(|_| "stdin is not UTF-8".to_string())
}

fn read_text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn read_sources(cli: &Cli) -> Result<Sources, String> {
    let (source, module, source_name) = match cli.input.as_deref().filter(|p| *p != Path::new("-"))
    {
        None => {
            let module = cli.module.clone().unwrap_or_else(|| "shader".into());
            let name = cli
                .source_name
                .clone()
                .unwrap_or_else(|| format!("{module}.slang"));
            (read_stdin()?, Some(module), name)
        }
        Some(path) => {
            let name = cli
                .source_name
                .clone()
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            (read_text(path)?, cli.module.clone(), name)
        }
    };
    let imports = cli
        .imports
        .iter()
        .map(|m| Ok((m.name.clone(), read_text(&m.file)?)))
        .collect::<Result<_, String>>()?;
    let files = cli
        .files
        .iter()
        .map(|m| {
            let contents =
                std::fs::read(&m.file).map_err(|e| format!("{}: {e}", m.file.display()))?;
            Ok((m.name.clone(), contents))
        })
        .collect::<Result<_, String>>()?;
    Ok(Sources {
        source: Some(source),
        module,
        source_name,
        imports,
        files,
    })
}

fn read_codegen(cli: &Cli) -> Result<Option<CodegenRequest>, Failure> {
    let Some(path) = &cli.codegen else {
        return Ok(None);
    };
    serde_json::from_str(&read_text(path)?)
        .map(Some)
        .map_err(|e| Failure::usage(format!("--codegen: {e}")))
}

/// Parses the --request JSON and moves its options into `cli`, which clap has checked are unset.
fn read_request(cli: &mut Cli, path: &Path) -> Result<(Sources, Option<CodegenRequest>), Failure> {
    let text = if path == Path::new("-") {
        read_stdin()?
    } else {
        read_text(path)?
    };
    parse_request(cli, text.as_bytes())
}

fn parse_request(
    cli: &mut Cli,
    bytes: &[u8],
) -> Result<(Sources, Option<CodegenRequest>), Failure> {
    let r: JsonRequest =
        serde_json::from_slice(bytes).map_err(|e| Failure::usage(format!("--request: {e}")))?;
    if r.source.is_none() && r.codegen.as_ref().is_none_or(|c| c.wgsl.is_none()) {
        return Err(Failure::usage(
            "--request: `source` is required unless `codegen` has `wgsl`",
        ));
    }
    if !r.target.is_empty() {
        cli.targets = r.target;
    }
    if r.dxc.is_some() {
        cli.dxc = r.dxc;
    }
    cli.include = r.include;
    cli.defines = r.define;
    cli.entries = r.entry;
    cli.matrix_layout = r.matrix_layout.unwrap_or(cli.matrix_layout);
    cli.optimization = r.optimization.unwrap_or(cli.optimization);
    cli.debug = r.debug.unwrap_or(cli.debug);
    cli.no_line_directives = r.no_line_directives;
    cli.warnings_as_errors = r.warnings_as_errors;
    cli.dynamic_dispatch = r.dynamic_dispatch;
    cli.dynamic_dispatch_prefix = r.dynamic_dispatch_prefix;
    cli.wgsl_reflection = r.wgsl_reflection;
    cli.declarations = r.declarations;
    cli.interfaces = r.interface;
    let module = r.module.unwrap_or_else(|| "shader".into());
    let sources = Sources {
        source_name: r.source_name.unwrap_or_else(|| format!("{module}.slang")),
        module: Some(module),
        source: r.source,
        imports: r.import.into_iter().collect(),
        files: r
            .file
            .into_iter()
            .map(|(path, contents)| (path, contents.into_bytes()))
            .collect(),
    };
    Ok((sources, r.codegen))
}

fn print_json(value: &Response) -> Result<(), String> {
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, value).map_err(|e| e.to_string())?;
    writeln!(stdout).map_err(|e| e.to_string())
}

fn write_reflection(cli: &Cli, output: &Output) -> Result<(), String> {
    if let Some(file) = &cli.reflection {
        let json = output.targets[0].reflection.as_deref().unwrap_or("null");
        write_file(file, json.as_bytes())?;
    }
    if let Some(file) = &cli.reflections {
        write_file(file, reflections(output).to_string().as_bytes())?;
    }
    Ok(())
}

fn reflections(output: &Output) -> Value {
    let mut map = Map::new();
    for target in &output.targets {
        let value = target
            .reflection
            .as_deref()
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or(Value::Null);
        map.insert(target.target().name().into(), value);
    }
    Value::Object(map)
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn json_success(cli: &Cli, output: &Output) -> Value {
    let mut map = Map::new();
    map.insert("ok".into(), Value::Bool(true));
    for target in &output.targets {
        let code = match target.text() {
            Some(text) => Value::String(text.to_owned()),
            None => Value::String(base64(&target.code)),
        };
        map.insert(target.target().name().into(), code);
    }
    let layouts = if cli.no_reflection {
        Value::Null
    } else {
        reflections(output)
    };
    map.insert(
        "reflection".into(),
        layouts[output.targets[0].target().name()].clone(),
    );
    map.insert("reflections".into(), layouts);
    map.insert(
        "diagnostics".into(),
        Value::String(output.diagnostics.raw.clone()),
    );
    map.insert("messages".into(), messages(&output.diagnostics));
    if cli.wgsl_reflection {
        let wgsl = output.get(Target::Wgsl).and_then(|t| t.text());
        map.insert(
            "wgsl-reflection".into(),
            wgsl.map_or(Value::Null, codegen::wgsl_reflection),
        );
    }
    Value::Object(map)
}

fn json_failure(cli: &Cli, diagnostics: &Diagnostics) -> Value {
    let mut map = Map::new();
    map.insert("ok".into(), Value::Bool(false));
    for spec in &cli.targets {
        map.insert(spec.target.name().into(), Value::Null);
    }
    map.insert("reflection".into(), Value::Null);
    map.insert("reflections".into(), Value::Null);
    map.insert("diagnostics".into(), Value::String(diagnostics.raw.clone()));
    map.insert("messages".into(), messages(diagnostics));
    Value::Object(map)
}

fn messages(diagnostics: &Diagnostics) -> Value {
    Value::Array(diagnostics.items.iter().map(message).collect())
}

fn message(d: &Diagnostic) -> Value {
    json!({
        "severity": match d.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        },
        "file": d.file,
        "line": d.line,
        "column": d.column,
        "code": d.code,
        "message": d.message,
    })
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (input, expected) in cases {
            assert_eq!(base64(input.as_bytes()), expected);
        }
    }

    #[test]
    fn cli_definition_is_consistent() {
        Cli::command().debug_assert();
    }
}
