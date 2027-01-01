use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;
use std::sync::Mutex;

use crate::diagnostics::{Diagnostic, Diagnostics, DispatchModules};
use crate::dxc::{Dxc, Fxc};
use crate::error::Error;
use crate::fs::{ModuleCache, Resolver, Trace};
use crate::gl::{add_reflection, cross_compile};
use crate::reflection::repair_json;
use crate::request::{DebugInfo, MatrixLayout, Optimization, Request, Target, TargetSpec};
use crate::sys;

/// The Slang release linked into this build, e.g. `2026.23.1+redslang.0123abcd` when it carries
/// this repository's patches (the suffix is a hash of them).
pub fn slang_version() -> &'static str {
    // SAFETY: the shim returns a pointer to a static NUL-terminated string literal.
    unsafe { CStr::from_ptr(sys::rs_slang_version()) }
        .to_str()
        .unwrap_or("unknown")
}

/// Code and reflection for one target.
#[derive(Clone, Debug)]
pub struct TargetOutput {
    /// The target and profile this was compiled for.
    pub spec: TargetSpec,
    /// Generated code as UTF-8 text or raw bytes for binary targets.
    pub code: Vec<u8>,
    /// Reflection JSON for this target's layout, when requested.
    pub reflection: Option<String>,
}

impl TargetOutput {
    /// The target.
    pub fn target(&self) -> Target {
        self.spec.target
    }

    /// The code as text; `None` for binary targets or invalid UTF-8.
    pub fn text(&self) -> Option<&str> {
        if self.spec.target.is_binary() {
            return None;
        }
        std::str::from_utf8(&self.code).ok()
    }
}

/// A successful compilation.
#[derive(Clone, Debug)]
pub struct Output {
    /// One entry per requested target, in request order.
    pub targets: Vec<TargetOutput>,
    /// Warnings and notes; a failed compile reports through [`Error::Compile`] instead.
    pub diagnostics: Diagnostics,
    /// What the loaded modules declare, as JSON, when requested with
    /// [`Request::declarations`]: `{"modules": [{"name", "file", "declarations": [...]}]}`.
    pub declarations: Option<String>,
}

impl Output {
    /// The first output for `target`.
    pub fn get(&self, target: Target) -> Option<&TargetOutput> {
        self.targets.iter().find(|t| t.spec.target == target)
    }

    /// This target's reflection JSON, when requested.
    pub fn reflection(&self, target: Target) -> Option<&str> {
        self.get(target)?.reflection.as_deref()
    }
}

/// A Slang global session, reused across compiles.
///
/// A global session is not thread-safe, so a `Compiler` is `Send` but not `Sync`: move it to a
/// worker or create one per thread. Each [`compile`](Compiler::compile) runs in a fresh Slang
/// session, so requests never see each other's modules.
pub struct Compiler {
    global: *mut c_void,
    trace: Trace,
    cache_use: CacheUse,
    uncached: Option<Diagnostic>,
    cache: ModuleCache,
}

impl std::fmt::Debug for Compiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compiler")
            .field("slang", &slang_version())
            .finish_non_exhaustive()
    }
}

// SAFETY: a global session has no thread affinity; it only forbids concurrent use, which `&mut
// self` on `compile` and the absence of `Sync` rule out.
unsafe impl Send for Compiler {}

impl Drop for Compiler {
    fn drop(&mut self) {
        // SAFETY: `global` is the reference `rs_global_session_create` gave us.
        unsafe { sys::rs_global_session_release(self.global) };
    }
}

/// What the import cache did for the last compile.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheUse {
    /// Every import came from the cache.
    Hit,
    /// The imports were compiled from source and kept for the next request.
    Miss,
    /// The imports were compiled from source and not kept, for this reason.
    Skipped(&'static str),
}

static CREATE: Mutex<()> = Mutex::new(());

const UNCACHED: &str = "the cache was not requested";
const DIAGNOSTICS: &str = "diagnostics need source locations";

#[derive(Clone, Copy, PartialEq, Eq)]
enum CacheMode {
    Off,
    Lookup,
    Capture,
}

impl Compiler {
    /// Creates a global session. This sets up Slang's core module and takes around 0.1 s, so
    /// keep the compiler around.
    pub fn new() -> Result<Compiler, Error> {
        let mut global = ptr::null_mut();
        let result = {
            // Slang's one-time global initialization is not documented as thread-safe.
            let _guard = CREATE.lock().unwrap_or_else(|e| e.into_inner());
            let prelude = concat!(include_str!("cpu-prelude.h"), "\0");
            // SAFETY: `global` is a valid out-pointer and the prelude is static and NUL-terminated.
            unsafe { sys::rs_global_session_create(&mut global, prelude.as_ptr().cast()) }
        };
        if result < 0 || global.is_null() {
            return Err(Error::Slang {
                call: "slang_createGlobalSession2",
                code: result,
                message: String::new(),
            });
        }
        Ok(Compiler {
            global,
            trace: Trace::default(),
            cache_use: CacheUse::Skipped(UNCACHED),
            uncached: None,
            cache: ModuleCache::default(),
        })
    }

    /// Files read by the last compile as (requested path, absolute disk path or None for memory).
    pub fn dependencies(&self) -> impl Iterator<Item = (&str, Option<&std::path::Path>)> {
        self.trace
            .dependencies
            .iter()
            .map(|(name, path)| (name.as_str(), path.as_deref()))
    }

    /// Unsuccessful source lookups on disk during the last compile.
    pub fn probed(&self) -> impl Iterator<Item = &std::path::Path> {
        self.trace.probed.iter().map(|p| p.as_path())
    }

    /// Unresolved files in the last compile as (name, directive, referring file, line).
    pub fn missing(&self) -> impl Iterator<Item = (&str, &str, &str, u32)> {
        self.trace
            .missing
            .iter()
            .map(|(name, kind, file, line)| (name.as_str(), *kind, file.as_str(), *line))
    }

    /// Compiles `request` for each of its targets.
    pub fn compile(&mut self, request: &Request) -> Result<Output, Error> {
        self.run(request, CacheMode::Off)
    }

    /// Compiles with a bounded in-memory import cache for requests without source locations.
    pub fn compile_cached(&mut self, request: &Request) -> Result<Output, Error> {
        let refusal = ModuleCache::refusal(request);
        let mode = if refusal.is_none() {
            CacheMode::Lookup
        } else {
            CacheMode::Off
        };
        let result = self.run(request, mode);
        if let Some(reason) = refusal {
            self.cache_use = CacheUse::Skipped(reason);
        }
        result
    }

    /// What the import cache did for the last [`compile_cached`](Compiler::compile_cached).
    pub fn cache_use(&self) -> CacheUse {
        self.cache_use
    }

    /// The diagnostic that kept the last [`compile_cached`](Compiler::compile_cached) from the cache.
    pub fn uncached_diagnostic(&self) -> Option<&Diagnostic> {
        self.uncached
            .as_ref()
            .filter(|_| self.cache_use == CacheUse::Skipped(DIAGNOSTICS))
    }

    fn run(&mut self, request: &Request, cache: CacheMode) -> Result<Output, Error> {
        self.trace = Trace::default();
        self.uncached = None;
        self.cache_use = CacheUse::Skipped(if cache == CacheMode::Off {
            UNCACHED
        } else {
            "the request was not compiled"
        });
        std::thread::scope(|scope| {
            let worker = std::thread::Builder::new()
                .stack_size(64 * 1024 * 1024)
                .spawn_scoped(scope, || self.compile_inner(request, cache))
                .map_err(|e| Error::Slang {
                    call: "starting compiler thread",
                    code: -1,
                    message: e.to_string(),
                })?;
            worker
                .join()
                .unwrap_or_else(|e| std::panic::resume_unwind(e))
        })
    }

    fn compile_inner(&mut self, request: &Request, cache: CacheMode) -> Result<Output, Error> {
        if request.targets.is_empty() {
            return Err(Error::InvalidInput("no targets requested".into()));
        }
        for spec in &request.targets {
            if spec.target == Target::Cpp && spec.profile.is_some() {
                return Err(Error::InvalidInput(
                    "cpp takes no profile, omit the profile suffix".into(),
                ));
            }
            if spec.target == Target::Dxbc && !cfg!(windows) {
                return Err(Error::InvalidInput(
                    "dxbc needs d3dcompiler_47.dll; build this target on Windows".into(),
                ));
            }
            if let Some(profile) = spec.target.direct_profile() {
                if spec.profile.as_deref().is_some_and(|p| p != profile) {
                    return Err(Error::InvalidInput(format!(
                        "{} requires profile {profile}",
                        spec.target
                    )));
                }
            }
            if let Some(Err(message)) = spec.glsl_level() {
                return Err(Error::InvalidInput(message));
            }
        }
        let error = if request.source.trim().is_empty() {
            Some(format!(
                "{}(1,1): error: source is empty\n",
                request.source_name
            ))
        } else {
            crate::fs::check_depth(&request.source_name, request.source.as_bytes())
        };
        if let Some(raw) = error {
            return Err(Error::Compile {
                diagnostics: Diagnostics::parse(raw),
                declarations: None,
            });
        }
        let strings = Strings::new(request)?;
        let targets: Vec<sys::RsTarget> = request
            .targets
            .iter()
            .zip(&strings.profiles)
            .map(|(spec, profile)| sys::RsTarget {
                format: match spec.gl_level() {
                    Some(_) => Target::Spirv.slang_format(),
                    None => spec.target.slang_format(),
                },
                profile: profile.as_ref().map_or(ptr::null(), |p| p.as_ptr()),
                direct: (spec.target.direct_profile().is_some() || spec.gl_level().is_some())
                    .into(),
            })
            .collect();
        let search_paths: Vec<*const c_char> =
            strings.search_paths.iter().map(|s| s.as_ptr()).collect();
        let macro_names: Vec<*const c_char> =
            strings.defines.iter().map(|d| d.0.as_ptr()).collect();
        let macro_values: Vec<*const c_char> =
            strings.defines.iter().map(|d| d.1.as_ptr()).collect();
        let entry_points: Vec<sys::RsEntryPoint> = request
            .entry_points
            .iter()
            .zip(&strings.entry_points)
            .map(|(entry, name)| sys::RsEntryPoint {
                name: name.as_ptr(),
                stage: entry.stage.map_or(0, |s| s.slang_stage()),
            })
            .collect();
        let interfaces: Vec<*const c_char> =
            strings.interfaces.iter().map(|s| s.as_ptr()).collect();

        let mut resolver = Resolver::for_request(request);
        let key = if cache == CacheMode::Off {
            None
        } else {
            match self.cache.key(request) {
                Ok(key) => Some(key),
                Err(reason) => {
                    self.cache_use = CacheUse::Skipped(reason);
                    None
                }
            }
        };
        if let Some(key) = key.filter(|_| cache == CacheMode::Lookup) {
            self.cache.lookup(key, &mut resolver);
        }
        let raw = sys::RsRequest {
            source_name: strings.source_name.as_ptr(),
            module_name: strings.module_name.as_ptr(),
            source: request.source.as_ptr().cast(),
            source_len: request.source.len(),
            targets: targets.as_ptr(),
            target_count: targets.len(),
            search_paths: search_paths.as_ptr(),
            search_path_count: search_paths.len(),
            macro_names: macro_names.as_ptr(),
            macro_values: macro_values.as_ptr(),
            macro_count: macro_names.len(),
            entry_points: entry_points.as_ptr(),
            entry_point_count: entry_points.len(),
            matrix_layout: match request.matrix_layout {
                MatrixLayout::RowMajor => 1,
                MatrixLayout::ColumnMajor => 2,
            },
            optimization: optimization_level(request.optimization),
            debug_info: debug_level(request.debug_info),
            line_directives: request.line_directives.into(),
            reflection: request.reflection.into(),
            warnings_as_errors: request.warnings_as_errors.into(),
            dynamic_dispatch: request.dynamic_dispatch.is_some().into(),
            declarations: request.declarations.into(),
            capture_ir: key.is_some().into(),
            interfaces: interfaces.as_ptr(),
            interface_count: interfaces.len(),
            read: read_callback,
            cached: cached_callback,
            keep: keep_callback,
            read_user: (&raw mut resolver).cast(),
        };

        let mut collected = Collected {
            diagnostics: String::new(),
            code: vec![None; targets.len()],
            reflection: vec![None; targets.len()],
            messages: Vec::new(),
            modules: DispatchModules::default(),
            ir: HashMap::new(),
            ir_path: None,
            declarations: Vec::new(),
            entry: None,
        };
        // SAFETY: every pointer in `raw` borrows from locals that outlive the call; the shim
        // invokes `read_callback` and `sink_callback` only during it, with the user pointers we pass.
        let result = unsafe {
            sys::rs_compile(
                self.global,
                &raw,
                sink_callback,
                (&raw mut collected).cast(),
            )
        };

        collected.diagnostics = Diagnostics::without_spirv_opt(collected.diagnostics);
        let own = resolver.own_diagnostic();
        // E40100 is a locationless entry-point rename emitted at code generation.
        let rename = |line: &str| line.starts_with("warning[E40100]:");
        let later = collected.diagnostics.strip_prefix(&resolver.checked);
        let reusable = own.is_none() && later.is_some_and(|text| text.lines().all(rename));
        if !resolver.used_ir() && !reusable {
            let later = later.unwrap_or(&collected.diagnostics).to_owned();
            self.uncached = own.or_else(|| {
                let items = Diagnostics::parse(later).items;
                items.into_iter().find(|d| d.code != Some(40100))
            });
        }
        let mut matched = None;
        let mut captured = None;
        if resolver.used_ir() {
            if result == sys::RS_COMPILE_FAILED || (result == sys::RS_OK && !reusable) {
                self.cache_use = CacheUse::Skipped(DIAGNOSTICS);
                return self.compile_inner(request, CacheMode::Off);
            }
            if result == sys::RS_OK {
                matched = resolver.matched_graph();
                if matched.is_none() {
                    // A partial hit requires a new source trace.
                    return self.compile_inner(request, CacheMode::Capture);
                }
                collected
                    .diagnostics
                    .insert_str(0, resolver.kept_diagnostics());
            }
        } else if let Some(key) = key {
            if result == sys::RS_OK && reusable {
                let kept = collected
                    .declarations
                    .iter()
                    .map(|(path, text)| (crate::fs::module_key(path), text.clone()))
                    .collect();
                captured = self.cache.capture(key, &resolver, collected.ir, kept);
                self.cache_use = if captured.is_some() {
                    CacheUse::Miss
                } else {
                    CacheUse::Skipped("there are no imports to keep, or they are too large")
                };
            } else {
                self.cache_use = CacheUse::Skipped(DIAGNOSTICS);
            }
        }
        let declarations = (!collected.declarations.is_empty())
            .then(|| {
                let modules: Vec<&str> = collected
                    .declarations
                    .iter()
                    .map(|(path, text)| {
                        let kept = || resolver.declarations(&crate::fs::module_key(path));
                        if text.is_empty() {
                            kept().unwrap_or_default()
                        } else {
                            text
                        }
                    })
                    .collect();
                crate::declarations::resolve(&format!("{{\"modules\":[{}]}}", modules.join(",")))
            })
            .transpose();
        self.trace = std::mem::take(&mut resolver.trace);
        if let Some(raw) = resolver.error {
            return Err(Error::Compile {
                diagnostics: Diagnostics::parse(raw),
                declarations: None,
            });
        }
        if let Some((errors, prefixes)) = &request.dynamic_dispatch {
            let failed = Diagnostics::dispatch_sites(
                &mut collected.diagnostics,
                *errors || request.warnings_as_errors,
                prefixes,
                &collected.modules,
            );
            if failed && result == sys::RS_OK {
                return Err(Error::Compile {
                    diagnostics: Diagnostics::parse(collected.diagnostics),
                    declarations: declarations.unwrap_or_default(),
                });
            }
        }
        match result {
            sys::RS_OK => {}
            sys::RS_COMPILE_FAILED => {
                let mut raw = collected.diagnostics;
                for (index, _) in &collected.messages {
                    if let Some(entry) = request.entry_points.get(*index) {
                        raw.push_str(&format!(
                            "error: entry point '{}' not found in {}{}\n",
                            entry.name,
                            request.source_name,
                            if entry.stage.is_none() {
                                " (give it a [shader(\"...\")] attribute or name its stage)"
                            } else {
                                ""
                            }
                        ));
                    }
                }
                let diagnostics = Diagnostics::parse(raw);
                resolver.record_missing(request, &diagnostics);
                self.trace.missing = resolver.trace.missing;
                return Err(Error::Compile {
                    diagnostics,
                    declarations: declarations.unwrap_or_default(),
                });
            }
            sys::RS_INVALID => {
                let (index, _) = collected.messages.first().cloned().unwrap_or_default();
                let spec = &request.targets[index.min(request.targets.len() - 1)];
                return Err(Error::InvalidInput(format!(
                    "unknown profile `{}` for target {}",
                    spec.profile.as_deref().unwrap_or_default(),
                    spec.target
                )));
            }
            code => {
                let message = collected
                    .messages
                    .iter()
                    .map(|(_, m)| m.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(Error::Slang {
                    call: "compile",
                    code,
                    message: format!("{message}\n{}", collected.diagnostics),
                });
            }
        }

        let declarations = declarations?;
        if let Some(index) = matched {
            self.cache.promote(index);
            self.cache_use = CacheUse::Hit;
        } else if let Some(graph) = captured {
            self.cache.insert(graph);
        }
        let mut outputs = Vec::with_capacity(request.targets.len());
        for ((spec, code), reflection) in request
            .targets
            .iter()
            .zip(collected.code)
            .zip(collected.reflection)
        {
            let mut code = code.unwrap_or_default();
            let mut reflection =
                reflection.map(|json| repair_json(&String::from_utf8_lossy(&json)));
            if let Some(level) = spec.gl_level() {
                let entry = collected.entry.as_ref().map(|(_, name)| name.as_str());
                let gl = cross_compile(&code, level, entry).map_err(|message| Error::Compile {
                    diagnostics: Diagnostics::parse(format!(
                        "{}error: {message}\n",
                        collected.diagnostics
                    )),
                    declarations: declarations.clone(),
                })?;
                code = gl.code.into_bytes();
                reflection = reflection.map(|json| add_reflection(&json, &gl.reflection));
            }
            while spec.target != Target::Spirv && code.last() == Some(&0) {
                code.pop();
            }
            if spec.target == Target::Cpp {
                let layout = reflection
                    .as_deref()
                    .expect("the CPU shim always emits layout");
                embed_layout(&mut code, layout);
                if !request.reflection {
                    reflection = None;
                }
            }
            if let Some(profile) = spec.target.direct_profile() {
                let Some((stage, entry)) = &collected.entry else {
                    return Err(Error::InvalidInput(format!(
                        "{} needs exactly one entry point; select one with --entry",
                        spec.target
                    )));
                };
                let prefix = match stage {
                    1 => "vs",
                    2 => "hs",
                    3 => "ds",
                    4 => "gs",
                    5 => "ps",
                    6 => "cs",
                    _ => {
                        return Err(Error::InvalidInput(format!(
                            "entry point `{entry}` has a stage unsupported by {profile}"
                        )));
                    }
                };
                let profile = profile.replacen("sm", prefix, 1);
                let hlsl = std::str::from_utf8(&code)
                    .map_err(|e| Error::InvalidInput(format!("invalid HLSL from Slang: {e}")))?;
                let result = if spec.target == Target::Dxil {
                    let dxc = request
                        .dxc
                        .as_deref()
                        .map_or_else(Dxc::load, Dxc::load_from)
                        .map_err(Error::InvalidInput)?;
                    dxc.compile(hlsl, entry, &profile, &["-HV", "2018", "-Ges"])
                } else {
                    Fxc::load()
                        .map_err(Error::InvalidInput)?
                        .compile(hlsl, entry, &profile)
                };
                code = result.map_err(|message| Error::Compile {
                    diagnostics: Diagnostics::parse(format!(
                        "{}error: {entry} ({profile}): {message}\n",
                        collected.diagnostics
                    )),
                    declarations: declarations.clone(),
                })?;
            }
            outputs.push(TargetOutput {
                spec: spec.clone(),
                code,
                reflection,
            });
        }
        Ok(Output {
            targets: outputs,
            diagnostics: Diagnostics::parse(collected.diagnostics),
            declarations,
        })
    }
}

// Embed the same repaired JSON the host receives, including Slang's nested struct layouts.
fn embed_layout(code: &mut Vec<u8>, layout: &str) {
    code.extend_from_slice(b"\nREDSLANG_EXPORT const char* redslang_v1_layout() {\n    return \"");
    for byte in layout.bytes() {
        match byte {
            b'\\' | b'"' => code.extend_from_slice(&[b'\\', byte]),
            b'\n' => code.extend_from_slice(b"\\n\"\n        \""),
            b'\r' => code.extend_from_slice(b"\\r"),
            _ => code.push(byte),
        }
    }
    code.extend_from_slice(b"\";\n}\n");
}

struct Collected {
    diagnostics: String,
    code: Vec<Option<Vec<u8>>>,
    reflection: Vec<Option<Vec<u8>>>,
    messages: Vec<(usize, String)>,
    modules: DispatchModules,
    ir: HashMap<String, Vec<u8>>,
    ir_path: Option<String>,
    declarations: Vec<(String, String)>,
    entry: Option<(usize, String)>,
}

unsafe extern "C" fn read_callback(
    user: *mut c_void,
    path: *const c_char,
    data: *mut *const u8,
    len: *mut usize,
) -> i32 {
    // SAFETY: `user` is the `Resolver` passed in `RsRequest::read_user`, alive for the compile;
    // `path` is a NUL-terminated string from Slang; `data` and `len` are valid out-pointers.
    unsafe {
        let resolver = &mut *user.cast::<Resolver>();
        let path = CStr::from_ptr(path).to_string_lossy();
        match resolver.read(&path) {
            Some(bytes) => {
                *data = bytes.as_ptr();
                *len = bytes.len();
                0
            }
            None => 1,
        }
    }
}

unsafe extern "C" fn cached_callback(user: *mut c_void, path: *const c_char) -> u8 {
    if path.is_null() {
        return 0;
    }
    // SAFETY: as for `read_callback`; `path` is not null.
    unsafe {
        let resolver = &*user.cast::<Resolver>();
        resolver
            .is_cached(&CStr::from_ptr(path).to_string_lossy())
            .into()
    }
}

unsafe extern "C" fn keep_callback(user: *mut c_void, text: *const c_char, len: usize) -> u8 {
    // SAFETY: as for `read_callback`; `text` points at `len` bytes.
    unsafe {
        let resolver = &mut *user.cast::<Resolver>();
        let bytes = std::slice::from_raw_parts(text.cast::<u8>(), len);
        let text = String::from_utf8_lossy(bytes);
        resolver.checked = text.trim_end_matches('\0').to_owned();
        resolver.own_diagnostic().is_none().into()
    }
}

unsafe extern "C" fn sink_callback(
    user: *mut c_void,
    kind: u32,
    index: usize,
    data: *const c_void,
    len: usize,
) {
    // SAFETY: `user` is the `Collected` passed to `rs_compile`; `data` points at `len` bytes
    // that live for the duration of this call.
    let (collected, bytes) = unsafe {
        let bytes = if data.is_null() || len == 0 {
            &[][..]
        } else {
            std::slice::from_raw_parts(data.cast::<u8>(), len)
        };
        (&mut *user.cast::<Collected>(), bytes)
    };
    match kind {
        sys::RS_DIAGNOSTICS => {
            let text = String::from_utf8_lossy(bytes);
            collected.diagnostics.push_str(text.trim_end_matches('\0'));
        }
        sys::RS_CODE => {
            if let Some(slot) = collected.code.get_mut(index) {
                *slot = Some(bytes.to_vec());
            }
        }
        sys::RS_REFLECTION => {
            if let Some(slot) = collected.reflection.get_mut(index) {
                *slot = Some(bytes.to_vec());
            }
        }
        sys::RS_MESSAGE => collected
            .messages
            .push((index, String::from_utf8_lossy(bytes).into_owned())),
        sys::RS_DECLARATIONS => {
            let text = String::from_utf8_lossy(bytes);
            let (path, json) = text.split_once('\0').unwrap_or_default();
            collected
                .declarations
                .push((path.to_owned(), json.to_owned()));
        }
        sys::RS_IR_PATH => {
            collected.ir_path = Some(format!(
                "{}-module",
                crate::fs::normalize(&String::from_utf8_lossy(bytes))
            ));
        }
        sys::RS_IR => {
            if let Some(path) = collected.ir_path.take() {
                collected.ir.insert(path, bytes.to_vec());
            }
        }
        sys::RS_MODULE => collected.modules.record(index, bytes),
        sys::RS_ENTRY_POINT => {
            collected.entry = Some((index, String::from_utf8_lossy(bytes).into_owned()));
        }
        _ => {}
    }
}

fn optimization_level(level: Optimization) -> i32 {
    match level {
        Optimization::None => 0,
        Optimization::Default => 1,
        Optimization::High => 2,
        Optimization::Maximal => 3,
    }
}

fn debug_level(level: DebugInfo) -> i32 {
    match level {
        DebugInfo::None => 0,
        DebugInfo::Minimal => 1,
        DebugInfo::Standard => 2,
        DebugInfo::Maximal => 3,
    }
}

/// NUL-terminated copies of every string handed to Slang, alive for the whole compile.
struct Strings {
    source_name: CString,
    module_name: CString,
    profiles: Vec<Option<CString>>,
    search_paths: Vec<CString>,
    defines: Vec<(CString, CString)>,
    entry_points: Vec<CString>,
    interfaces: Vec<CString>,
}

impl Strings {
    fn new(request: &Request) -> Result<Strings, Error> {
        let c = |what: &str, s: &str| {
            CString::new(s).map_err(|_| Error::InvalidInput(format!("{what} contains a NUL byte")))
        };
        let mut search_paths = Vec::new();
        for dir in &request.search_paths {
            let Some(text) = dir.to_str() else {
                return Err(Error::InvalidInput(format!(
                    "search path {} is not valid UTF-8",
                    dir.display()
                )));
            };
            search_paths.push(c("search path", text)?);
        }
        if !request.files.is_empty() {
            search_paths.push(CString::default());
        }
        search_paths.push(CString::new(crate::fs::STANDARD_ROOT).unwrap());
        Ok(Strings {
            source_name: c("source name", &request.source_name)?,
            module_name: c("module name", &request.effective_module_name())?,
            profiles: request
                .targets
                .iter()
                .map(|t| {
                    t.profile
                        .as_deref()
                        .filter(|_| t.target != Target::Glsl)
                        .or(t.target.direct_profile())
                        .map(|p| c("profile", p))
                        .transpose()
                })
                .collect::<Result<_, _>>()?,
            search_paths,
            defines: request
                .defines
                .iter()
                .map(|(n, v)| Ok((c("macro name", n)?, c("macro value", v)?)))
                .collect::<Result<_, Error>>()?,
            entry_points: request
                .entry_points
                .iter()
                .map(|e| c("entry point", &e.name))
                .collect::<Result<_, _>>()?,
            interfaces: request
                .interfaces
                .iter()
                .map(|i| c("interface", i))
                .collect::<Result<_, _>>()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compare(compiler: &mut Compiler, request: &Request, hit: bool) -> Output {
        let before = compiler.cache.hits;
        let actual = compiler.compile_cached(request).unwrap();
        let trace = compiler.trace.clone();
        let cold = compiler.compile(request).unwrap();
        assert_eq!(cold.diagnostics, actual.diagnostics);
        assert_eq!(cold.declarations, actual.declarations);
        assert_eq!(trace, compiler.trace);
        assert_eq!(cold.targets.len(), actual.targets.len());
        for (lhs, rhs) in cold.targets.iter().zip(&actual.targets) {
            assert_eq!(lhs.code, rhs.code, "{}", lhs.spec.target);
            assert_eq!(lhs.reflection, rhs.reflection);
        }
        assert_eq!(
            compiler.cache.hits - before,
            usize::from(hit),
            "{}",
            request.source
        );
        actual
    }

    fn shader(imports: &str, expression: &str) -> Request {
        Request::new(
            "edited.slang",
            format!(
                "{imports}\n[shader(\"fragment\")] float4 main(float4 p:SV_Position):SV_Target {{ return {expression}; }}"
            ),
        )
    }

    #[test]
    fn import_order_selects_the_same_leaf_as_a_fresh_compile() {
        let dir = std::env::temp_dir().join(format!("redslang-order-{}", std::process::id()));
        let app = dir.join("app");
        let lib = dir.join("lib");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&lib).unwrap();
        let local = "public float leaf(){return 100;}";
        let sibling = "public float leaf(){return 1;}";
        let mid = "import leaf; public float mid(){return leaf();}";
        std::fs::write(app.join("leaf.slang"), local).unwrap();
        std::fs::write(lib.join("leaf.slang"), sibling).unwrap();
        std::fs::write(lib.join("mid.slang"), mid).unwrap();
        std::fs::write(app.join("pre.slang"), "import leaf;").unwrap();
        for disk in [false, true] {
            for reverse in [false, true] {
                let mut compiler = Compiler::new().unwrap();
                let mut cases = [
                    ("import leaf; import mid;", "100.0f"),
                    ("import mid;", "1.0f"),
                    ("import mid; import leaf;", "1.0f"),
                    ("import pre; import mid;", "100.0f"),
                    ("import mid; import pre;", "1.0f"),
                ];
                if reverse {
                    cases.swap(0, 1);
                }
                for round in 0..2 {
                    for (imports, value) in cases {
                        let mut request = shader(imports, "mid()").target(Target::Wgsl);
                        request.source.push_str(&format!("\n// edit {round}"));
                        if disk {
                            request.source_name =
                                app.join("main.slang").to_string_lossy().into_owned();
                            request = request.search_path(&app).search_path(&lib);
                        } else {
                            request = request
                                .search_path("lib")
                                .file("leaf.slang", local)
                                .file("lib/leaf.slang", sibling)
                                .file("pre.slang", "import leaf;")
                                .file("lib/mid.slang", mid);
                        }
                        let result = compare(&mut compiler, &request, round != 0);
                        let code = result.targets[0].text().unwrap();
                        assert!(code.contains(value), "{imports} {code}");
                    }
                }
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn declarations_of_cached_modules_match_a_fresh_compile() {
        let mut compiler = Compiler::new().unwrap();
        for i in 0..4 {
            let imports = if i < 2 {
                "import top; import leaf;"
            } else {
                "import leaf; import top;"
            };
            let request = shader(imports, &format!("f() + {i}"))
                .file(
                    "top.slang",
                    "module top; __include part; import leaf; public float f(){return g();}",
                )
                .file(
                    "part.slang",
                    "implementing top; public struct Part : ITag { internal float x; }",
                )
                .file(
                    "leaf.slang",
                    "module leaf; public interface ITag {} public float g(){return 1;}",
                )
                .declarations(true)
                .target(Target::Wgsl);
            let output = compare(&mut compiler, &request, i % 2 == 1);
            let declarations = output.declarations.unwrap();
            for text in ["part.slang", "\"conformances\":[\"ITag\"]", "\"internal\""] {
                assert!(declarations.contains(text), "{declarations}");
            }
        }
        let request = shader("import top;", "1")
            .file("top.slang", "module top; public struct S {}")
            .declarations(true)
            .interface("S")
            .target(Target::Wgsl);
        compiler.compile_cached(&request).unwrap();
        assert!(matches!(compiler.cache_use(), CacheUse::Skipped(_)));
    }

    #[test]
    fn warnings_of_cached_modules_are_kept() {
        let mut compiler = Compiler::new().unwrap();
        let mut run = |expression: &str, leaf: &str, hit: bool| {
            let request = shader("import top;", expression)
                .file(
                    "top.slang",
                    "import leaf; public float f(float x){ int i = x; return i + g(x); }
                    [deprecated(\"no\")] public float old(){ return 1; }",
                )
                .file("leaf.slang", format!("public float g(float x){{ {leaf} }}"))
                .target(Target::Wgsl);
            let output = compare(&mut compiler, &request, hit);
            compiler.compile_cached(&request).unwrap();
            let uncached = compiler.uncached_diagnostic().cloned();
            (output.diagnostics.items.len(), uncached)
        };
        let leaf = "int i = x, j = x; return i + j;";
        assert_eq!(run("f(p.x)", leaf, false), (3, None));
        assert_eq!(run("f(p.y)", leaf, true), (3, None));
        let (count, diagnostic) = run("f(p.x) + old()", leaf, false);
        let diagnostic = diagnostic.unwrap();
        assert_eq!((count, diagnostic.code), (4, Some(31200)));
        assert_eq!(diagnostic.file.as_deref(), Some("edited.slang"));
        assert_eq!(run("f(p.z)", leaf, true), (3, None));
        assert_eq!(run("f(p.z)", "return x;", false), (1, None));
        assert_eq!(run("f(p.w)", "return x;", true), (1, None));
    }

    #[test]
    fn dispatch_sites_of_cached_modules_are_reported_from_source() {
        let library = "module lib; public interface IOp { float run(float x); }
            public struct A : IOp { public float k; public float run(float x) { return x * k; } }
            public struct B : IOp { public float k; public float run(float x) { return x + k; } }
            public float pick(int i, float x) {
                IOp op;
                if (i == 0) op = A(2.0); else op = B(3.0);
                return op.run(x);
            }
            public float plain(float x) { return x; }";
        for prefix in ["lib", "other"] {
            let mut compiler = Compiler::new().unwrap();
            let mut run = |expression: &str| {
                let request = shader("import lib;", expression)
                    .file("lib.slang", library)
                    .report_dynamic_dispatch(true, vec![prefix.into()])
                    .target(Target::Wgsl);
                let warm = compiler.compile_cached(&request);
                let cache = compiler.cache_use();
                let cold = compiler.compile(&request);
                assert_eq!(format!("{cold:?}"), format!("{warm:?}"));
                (warm.is_ok(), cache)
            };
            assert_eq!(run("plain(p.x)"), (true, CacheUse::Miss));
            assert_eq!(run("plain(p.y)"), (true, CacheUse::Hit));
            assert_eq!(
                run("pick(int(p.x), p.y)"),
                (prefix != "lib", CacheUse::Skipped(DIAGNOSTICS))
            );
            assert_eq!(run("plain(p.z)"), (true, CacheUse::Hit));
        }
    }

    #[test]
    fn imported_modules_can_change_which_leaf_loads_first() {
        let mut compiler = Compiler::new().unwrap();
        for imports in [
            "import leaf; import mid;",
            "import mid;",
            "import mid; import leaf;",
            "import leaf; import mid;",
        ] {
            let request = shader("import top;", "f()")
                .file(
                    "top.slang",
                    format!("{imports} public float f(){{return mid();}}"),
                )
                .file("leaf.slang", "public float leaf(){return 100;}")
                .file("lib/leaf.slang", "public float leaf(){return 1;}")
                .file(
                    "lib/mid.slang",
                    "import leaf; public float mid(){return leaf();}",
                )
                .search_path("lib")
                .target(Target::Wgsl);
            compare(&mut compiler, &request, false);
            compare(&mut compiler, &request, true);
        }
    }

    #[test]
    fn alternating_import_graphs_hit_after_edits() {
        let mut compiler = Compiler::new().unwrap();
        for i in 0..6 {
            let (imports, expr) = if i % 2 == 0 {
                ("import a;", "f(p)")
            } else {
                ("import b; import c;", "g(p)*K")
            };
            let request = shader(imports, &format!("({expr}) + {i}"))
                .module("a", "module a; public float4 f(float4 p){return p*0.25;}")
                .module(
                    "b",
                    "module b; import a; public float4 g(float4 p){return f(p)*0.75;}",
                )
                .module("c", "module c; public static const float K=0.25;")
                .module("unused", format!("module unused; // {i}"))
                .target(Target::Wgsl);
            compare(&mut compiler, &request, i >= 2);
        }
    }

    #[test]
    fn adding_and_removing_a_main_include_updates_probes() {
        let dir = std::env::temp_dir().join(format!("redslang-probes-{}", std::process::id()));
        let app = dir.join("app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(dir.join("config.h"), "#define VALUE 0.25\n").unwrap();
        std::fs::write(
            dir.join("a.slang"),
            "#include \"config.h\"\npublic float f(){return VALUE;}",
        )
        .unwrap();
        let mut compiler = Compiler::new().unwrap();
        for (include, hit) in [(false, false), (true, false), (false, true)] {
            let imports = if include {
                "import a;\n#include \"config.h\""
            } else {
                "import a;"
            };
            let mut request = shader(imports, "f()")
                .search_path(&app)
                .search_path(&dir)
                .target(Target::Wgsl);
            request.source_name = app.join("main.slang").to_string_lossy().into_owned();
            compare(&mut compiler, &request, hit);
            assert_eq!(
                compiler.trace.probed.contains(&app.join("config.h")),
                include
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn disk_graphs_follow_source_edits_and_revalidate_searches() {
        let dir = std::env::temp_dir().join(format!("redslang-graph-{}", std::process::id()));
        let early = dir.join("first");
        std::fs::create_dir_all(&early).unwrap();
        let top = dir.join("top.slang");
        let leaf = dir.join("leaf.slang");
        let header = dir.join("value.h");
        std::fs::write(
            &top,
            "module top; import leaf; public float f(){return g();}",
        )
        .unwrap();
        std::fs::write(
            &leaf,
            "module leaf;\n#include \"value.h\"\npublic float g(){return K;}",
        )
        .unwrap();
        std::fs::write(&header, "#define K 0.1").unwrap();
        let mut compiler = Compiler::new().unwrap();
        let mut check = |i, hit| {
            let request = shader("import top;", &format!("f() + {i}"))
                .search_path(&early)
                .search_path(&dir)
                .target(Target::Wgsl);
            compare(&mut compiler, &request, hit);
        };
        check(0, false);
        check(1, true);
        std::fs::write(&header, "#define K 0.2").unwrap();
        check(2, false);
        check(3, true);
        std::fs::write(&leaf, "module leaf; public float g(){return 0.3;}").unwrap();
        check(4, false);
        check(5, true);
        std::fs::write(
            &top,
            "module top; import leaf; public float f(){return g()*2;}",
        )
        .unwrap();
        check(6, false);
        check(7, true);
        std::fs::write(
            early.join("top.slang"),
            "module top; public float f(){return 0.4;}",
        )
        .unwrap();
        check(8, false);
        check(9, true);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn text_targets_without_line_directives_hit_and_match_source() {
        let mut compiler = Compiler::new().unwrap();
        let mut request = shader("import utilities;", "twice(p)")
            .module(
                "utilities",
                "module utilities; public float4 twice(float4 v){return v*2;}",
            )
            .target(Target::Hlsl.with_profile("sm_5_0"))
            .target(Target::Wgsl)
            .target(Target::Metal)
            .line_directives(false);
        compare(&mut compiler, &request, false);
        request.source = request.source.replace("twice(p)", "twice(p.zyxw)");
        compare(&mut compiler, &request, true);
        compare(&mut compiler, &request.clone().line_directives(true), false);
        request = request.target(Target::Glsl);
        compare(&mut compiler, &request, false);
        compare(&mut compiler, &request, true);
    }

    #[test]
    fn direct_targets_without_line_directives_hit_and_match_source() {
        let mut compiler = Compiler::new().unwrap();
        for (target, available) in [
            (Target::Dxil, Dxc::load().is_ok()),
            (Target::Dxbc, Fxc::load().is_ok()),
        ] {
            if !available {
                continue;
            }
            let mut request = shader("import utilities;", "twice(p)")
                .module(
                    "utilities",
                    "module utilities; public float4 twice(float4 v){return v*2;}",
                )
                .target(target)
                .line_directives(false);
            compare(&mut compiler, &request, false);
            request.source = request.source.replace("twice(p)", "twice(p.zyxw)");
            compare(&mut compiler, &request, true);
        }
    }

    #[test]
    fn serve_keeps_checked_modules_and_reuses_them_across_main_sources() {
        let request = Request::new("glow.slang", include_str!("../tests/fixtures/glow.slang"))
            .module("sk", include_str!("../tests/fixtures/sk.slang"))
            .target(Target::Wgsl);
        let mut compiler = Compiler::new().unwrap();
        let cold = compiler.compile(&request).unwrap();
        assert_eq!(compiler.cache.hits, 0);
        let first = compiler.compile_cached(&request).unwrap();
        assert_eq!(cold.targets[0].code, first.targets[0].code);
        let mut edited = request.clone();
        edited.source = edited.source.replace("0.001", "0.025");
        let warm = compiler.compile_cached(&edited).unwrap();
        assert_eq!(compiler.cache.hits, 1);
        let uncached = compiler.compile(&edited).unwrap();
        assert_ne!(cold.targets[0].code, warm.targets[0].code);
        assert_eq!(warm.targets[0].code, uncached.targets[0].code);
        assert_eq!(warm.targets[0].reflection, uncached.targets[0].reflection);
        assert_eq!(warm.diagnostics, uncached.diagnostics);
    }
}
