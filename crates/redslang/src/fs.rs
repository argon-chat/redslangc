//! What Slang reads when it resolves `import` and `#include`: in-memory files first, the real
//! disk (through `std::fs`, which handles non-ASCII paths on every platform), then the standard library.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, Hash, Hasher, RandomState};
use std::path::{Path, PathBuf};

use crate::{DebugInfo, Diagnostic, Diagnostics, Request, Target};

// A final, virtual search root keeps caller files (including -I) ahead of the library
// without making unrelated imports search the working directory. Its name must not be that of
// a directory a caller may have: Windows forbids the brackets, and nobody uses them elsewhere.
pub(crate) const STANDARD_ROOT: &str = "<redslang>";

fn standard_file(key: &str) -> Option<(&str, &'static [u8])> {
    let name = key.strip_prefix(STANDARD_ROOT)?.strip_prefix('/')?;
    match name {
        "default/math.slang" => Some((name, include_bytes!("default/math.slang"))),
        _ => None,
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Trace {
    pub dependencies: BTreeSet<(String, Option<PathBuf>)>,
    pub probed: BTreeSet<PathBuf>,
    pub missing: Vec<(String, &'static str, String, u32)>,
}

/// Where Slang looks for the IR of the module at `path`.
pub(crate) fn module_key(path: &str) -> String {
    let path = normalize(path);
    if path.ends_with("-module") {
        path
    } else {
        path + "-module"
    }
}

// Slang resolves an import name once per session. A module checked after an
// earlier import can therefore bind a different file than the same module alone.
fn resolution_context(source: &str) -> Option<String> {
    if source.contains("\\\n") || source.contains("\\\r") || source.contains('\0') {
        return None;
    }
    let bytes = source.as_bytes();
    let mut context = Vec::new();
    let mut statement = false;
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        if let Some(next) = skip_comment_or_literal(bytes, i) {
            i = next.min(bytes.len());
            if bytes[start] == b'/' {
                if statement {
                    context.push(b' ');
                }
                continue;
            }
        } else if bytes[i] == b'#' {
            // Includes can introduce arbitrary macros, and token pasting can
            // synthesize import declarations invisible to this scan.
            let line = source[i..].split(['\r', '\n']).next()?;
            let directive = line[1..].split_ascii_whitespace().next()?;
            if !matches!(
                directive,
                "language"
                    | "line"
                    | "if"
                    | "ifdef"
                    | "ifndef"
                    | "else"
                    | "elif"
                    | "endif"
                    | "undef"
            ) || line.contains("/*")
                || line.contains("__LINE__")
                || line.contains("__COUNTER__")
            {
                return None;
            }
            context.extend_from_slice(line.as_bytes());
            context.push(b'\n');
            i += line.len();
            continue;
        } else if bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            statement |= matches!(
                &bytes[start..i],
                b"import" | b"__include" | b"implementing" | b"module"
            );
        } else {
            i += 1;
        }
        if statement {
            context.extend_from_slice(&bytes[start..i]);
            if bytes[start] == b';' {
                statement = false;
            }
        }
    }
    String::from_utf8(context).ok()
}

const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_FILES: usize = 4096;

#[derive(Default)]
pub(crate) struct ModuleCache {
    hash: RandomState,
    graphs: VecDeque<Graph>,
    #[cfg(test)]
    pub hits: usize,
}

pub(crate) struct Graph {
    key: u64,
    size: usize,
    memory: u64,
    disk: Vec<(PathBuf, u64)>,
    binaries: BTreeSet<PathBuf>,
    trace: Trace,
    ir: HashMap<String, Vec<u8>>,
    declarations: HashMap<String, String>,
    /// What checking the modules reported.
    diagnostics: String,
}

impl Graph {
    fn files(&self) -> usize {
        self.trace.dependencies.len() + self.trace.probed.len() + self.binaries.len()
    }

    fn valid(&self, hash: &RandomState, resolver: &Resolver) -> bool {
        self.memory == resolver.digest(hash, &self.trace)
            && self
                .trace
                .probed
                .iter()
                .chain(&self.binaries)
                .all(|p| !p.is_file())
            && self.disk.iter().all(|(path, digest)| {
                std::fs::read(path).is_ok_and(|bytes| hash.hash_one(bytes) == *digest)
            })
    }
}

impl ModuleCache {
    /// Why `request` cannot use the cache.
    pub fn refusal(request: &Request) -> Option<&'static str> {
        // Serialized Slang modules lose declaration and #line locations.
        for spec in &request.targets {
            match spec.target {
                Target::Wgsl => {}
                Target::Hlsl | Target::Metal | Target::Glsl | Target::Dxil | Target::Dxbc => {
                    if request.line_directives {
                        return Some("a target needs no-line-directives");
                    }
                }
                _ => return Some("a target is not covered"),
            }
        }
        if request.debug_info != DebugInfo::None {
            return Some("debug information needs source");
        }
        // The main source can add a conformance to an imported type.
        if !request.interfaces.is_empty() {
            return Some("interface needs source");
        }
        if request
            .files
            .iter()
            .any(|(path, _)| path.ends_with(".slang-module"))
        {
            return Some("a file is a .slang-module");
        }
        None
    }

    pub fn key(&self, request: &Request) -> Result<u64, &'static str> {
        // Names affect search and shadowing. Only the files read by a particular
        // graph need their contents checked. The main shader always loads from source.
        if request
            .defines
            .iter()
            .any(|(_, value)| !value.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err("a define is not a number");
        }
        let mut options = request.clone();
        options.source = resolution_context(&request.source)
            .ok_or("the source has a directive or line continuation that can change its imports")?;
        for (_, bytes) in &mut options.files {
            bytes.clear();
        }
        Ok(self
            .hash
            .hash_one((env!("CARGO_PKG_VERSION"), crate::slang_version(), options)))
    }

    pub fn lookup<'a>(&'a self, key: u64, resolver: &mut Resolver<'a>) {
        resolver.graph = self
            .graphs
            .iter()
            .enumerate()
            .find(|(_, graph)| graph.key == key && graph.valid(&self.hash, resolver));
    }

    pub fn promote(&mut self, index: usize) {
        #[cfg(test)]
        {
            self.hits += 1;
        }
        if index != 0 {
            let graph = self.graphs.remove(index).unwrap();
            self.graphs.push_front(graph);
        }
    }

    pub fn capture(
        &self,
        key: u64,
        resolver: &Resolver,
        ir: HashMap<String, Vec<u8>>,
        mut declarations: HashMap<String, String>,
    ) -> Option<Graph> {
        if ir.is_empty() || resolver.disk.keys().any(|p| p.ends_with(".slang-module")) {
            return None;
        }
        declarations.retain(|path, _| ir.contains_key(path));
        let trace = &resolver.trace;
        let size = declarations
            .iter()
            .map(|(k, v)| k.len() + v.len())
            .sum::<usize>()
            + resolver.checked.len()
            + resolver.disk.keys().map(String::len).sum::<usize>()
            + ir.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>()
            + trace
                .dependencies
                .iter()
                .map(|(k, p)| k.len() + p.as_ref().map_or(0, |p| p.as_os_str().len()))
                .sum::<usize>()
            + trace
                .probed
                .iter()
                .chain(&resolver.binaries)
                .map(|p| p.as_os_str().len())
                .sum::<usize>();
        let graph = Graph {
            key,
            size,
            memory: resolver.digest(&self.hash, trace),
            disk: resolver
                .disk
                .iter()
                .map(|(path, bytes)| (PathBuf::from(path), self.hash.hash_one(bytes)))
                .collect(),
            binaries: resolver.binaries.clone(),
            trace: trace.clone(),
            ir,
            declarations,
            diagnostics: resolver.checked.clone(),
        };
        (size <= MAX_BYTES && graph.files() <= MAX_FILES).then_some(graph)
    }

    pub fn insert(&mut self, graph: Graph) {
        self.graphs.retain(|old| old.key != graph.key);
        self.graphs.push_front(graph);
        let (mut bytes, mut files) = (0, 0);
        self.graphs.retain(|g| {
            bytes += g.size;
            files += g.files();
            bytes <= MAX_BYTES && files <= MAX_FILES
        });
    }
}

pub(crate) struct Resolver<'a> {
    graph: Option<(usize, &'a Graph)>,
    served: HashSet<String>,
    binaries: BTreeSet<PathBuf>,
    files: HashMap<String, Vec<u8>>,
    disk: HashMap<String, Vec<u8>>,
    roots: Vec<PathBuf>,
    main: String,
    /// The main source can move its own diagnostics to other files.
    main_spans_files: bool,
    /// What checking the main source and its imports reported.
    pub(crate) checked: String,
    pub(crate) trace: Trace,
    pub(crate) error: Option<String>,
}

impl Resolver<'_> {
    pub(crate) fn new(files: &[(String, Vec<u8>)]) -> Self {
        Resolver {
            files: files
                .iter()
                .map(|(p, b)| (normalize(p), b.clone()))
                .collect(),
            graph: None,
            served: HashSet::new(),
            binaries: BTreeSet::new(),
            disk: HashMap::new(),
            roots: Vec::new(),
            main: String::new(),
            main_spans_files: false,
            checked: String::new(),
            trace: Trace::default(),
            error: None,
        }
    }

    pub(crate) fn for_request(request: &Request) -> Self {
        let mut resolver = Self::new(&request.files);
        resolver.roots = request.search_paths.clone();
        resolver.main = normalize(&request.source_name);
        resolver.main_spans_files = request.source.contains("__include")
            || request
                .source
                .split('#')
                .skip(1)
                .any(|directive| directive.trim_start().starts_with("line"));
        if let Some(dir) = Path::new(&request.source_name).parent() {
            resolver.roots.push(dir.to_owned());
        }
        resolver
    }

    fn digest(&self, hash: &RandomState, trace: &Trace) -> u64 {
        let mut digest = hash.build_hasher();
        for (name, path) in &trace.dependencies {
            if path.is_none() {
                self.files.get(name).hash(&mut digest);
            }
        }
        digest.finish()
    }

    pub fn used_ir(&self) -> bool {
        !self.served.is_empty()
    }

    /// The first diagnostic of `checked` that an edit of the main source could change.
    pub fn own_diagnostic(&self) -> Option<Diagnostic> {
        if self.checked.is_empty() {
            return None;
        }
        let mut items = Diagnostics::parse(self.checked.clone()).items;
        let own = items.iter().position(|d| {
            self.main_spans_files || d.file.as_ref().is_none_or(|f| normalize(f) == self.main)
        })?;
        Some(items.swap_remove(own))
    }

    /// What checking the modules of the graph in use reported.
    pub fn kept_diagnostics(&self) -> &str {
        self.graph.map_or("", |(_, graph)| &graph.diagnostics)
    }

    pub fn is_cached(&self, path: &str) -> bool {
        self.served.contains(&module_key(path))
    }

    /// The declarations kept with the IR of a module this compile loaded from the cache.
    pub fn declarations(&self, key: &str) -> Option<&str> {
        let (_, graph) = self.graph.filter(|_| self.served.contains(key))?;
        graph.declarations.get(key).map(String::as_str)
    }

    pub fn matched_graph(&mut self) -> Option<usize> {
        let (index, graph) = self.graph?;
        if graph.trace.dependencies != self.trace.dependencies
            || graph.ir.len() != self.served.len()
            || !graph.ir.keys().all(|key| self.served.contains(key))
        {
            return None;
        }
        // Slang makes additional source probes to validate serialized modules.
        self.trace.probed.clone_from(&graph.trace.probed);
        Some(index)
    }

    /// The bytes at `path`; valid until the next call.
    ///
    /// Slang asks for `<dir>/<name>` once per directory it searches: the importer's directory,
    /// each search path, the empty root for in-memory files and finally the standard library.
    /// A file stored as `<name>` answers only the empty root, so Slang names it `<name>`, and
    /// hides `<name>` in every other directory.
    pub(crate) fn read(&mut self, path: &str) -> Option<&[u8]> {
        let key = normalize(path);
        if let Some(ir) = self.graph.and_then(|(_, graph)| graph.ir.get(&key)) {
            // Slang can use a standalone IR file without reopening its primary source.
            if let Some(source) = key.strip_suffix("-module") {
                if self.files.contains_key(source) {
                    self.trace.dependencies.insert((source.to_owned(), None));
                } else if let Some((name, _)) = standard_file(source) {
                    self.trace.dependencies.insert((name.to_owned(), None));
                }
            }
            self.served.insert(key);
            return Some(ir);
        }
        let bytes = if let Some(bytes) = self.files.get(&key) {
            self.trace.dependencies.insert((key.clone(), None));
            bytes
        } else if let Some((name, bytes)) = standard_file(&key) {
            self.trace.dependencies.insert((name.to_owned(), None));
            bytes
        } else {
            if key
                .split_once('/')
                .is_some_and(|(root, _)| root == STANDARD_ROOT)
                || self.shadows(&key)
            {
                return None;
            }
            let absolute = std::path::absolute(path).ok()?;
            let Ok(bytes) = std::fs::read(path) else {
                if key.ends_with(".slang-module") {
                    self.binaries.insert(absolute);
                } else {
                    self.trace.probed.insert(absolute);
                }
                return None;
            };
            let name = self
                .roots
                .iter()
                .filter(|root| !root.as_os_str().is_empty())
                .find_map(|root| Path::new(path).strip_prefix(root).ok())
                .map_or_else(
                    || key.clone(),
                    |relative| normalize(&relative.to_string_lossy()),
                );
            self.trace.dependencies.insert((name, Some(absolute)));
            self.disk.entry(key.clone()).or_insert(bytes)
        };
        if !key.ends_with(".slang-module") {
            if let Some(error) = check_depth(path, bytes) {
                self.error = Some(error);
                return None;
            }
        }
        Some(bytes)
    }

    pub(crate) fn record_missing(&mut self, request: &Request, diagnostics: &Diagnostics) {
        for d in &diagnostics.items {
            let (Some(code @ (1 | 15300)), Some(file), Some(line)) = (d.code, &d.file, d.line)
            else {
                continue;
            };
            let Some((_, name)) = d.message.split_once('\'') else {
                continue;
            };
            let Some(name) = name.strip_suffix('\'') else {
                continue;
            };
            let kind = if code == 15300 {
                "#include"
            } else {
                let key = normalize(file);
                let source = if key == normalize(&request.source_name) {
                    Some(request.source.as_bytes())
                } else {
                    self.files
                        .get(&key)
                        .or_else(|| self.disk.get(&key))
                        .map(Vec::as_slice)
                };
                if source.is_some_and(|s| is_include(s, line, d.column)) {
                    "__include"
                } else {
                    "import"
                }
            };
            self.trace
                .missing
                .push((name.to_owned(), kind, file.clone(), line));
        }
    }

    fn shadows(&self, key: &str) -> bool {
        let mut rest = key;
        while let Some((_, tail)) = rest.split_once('/') {
            if self.files.contains_key(tail) {
                return true;
            }
            rest = tail;
        }
        false
    }
}

// E00001 covers both import and __include. Its location points at the operand.
fn is_include(source: &[u8], line: u32, column: Option<u32>) -> bool {
    let offset = line_starts(source)
        .nth(line.saturating_sub(1) as usize)
        .unwrap_or(source.len());
    let end = (offset + column.unwrap_or(1).saturating_sub(1) as usize).min(source.len());
    let mut include = false;
    let mut i = 0;
    while i < end {
        if let Some(next) = skip_comment_or_literal(source, i) {
            i = next;
        } else if source[i].is_ascii_alphanumeric() || source[i] == b'_' {
            let start = i;
            while i < end && (source[i].is_ascii_alphanumeric() || source[i] == b'_') {
                i += 1;
            }
            include = &source[start..i] == b"__include";
        } else {
            i += 1;
        }
    }
    include
}

fn after_newline(bytes: &[u8], i: usize) -> usize {
    match (bytes[i], bytes.get(i + 1)) {
        (b'\r', Some(b'\n')) | (b'\n', Some(b'\r')) => i + 2,
        _ => i + 1,
    }
}

fn line_starts(bytes: &[u8]) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors(Some(0), |&start| {
        let end = bytes[start..]
            .iter()
            .position(|b| matches!(b, b'\r' | b'\n'))?;
        Some(after_newline(bytes, start + end))
    })
}

fn skip_continuations(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i) == Some(&b'\\') && matches!(bytes.get(i + 1), Some(b'\r' | b'\n')) {
        i = after_newline(bytes, i + 1);
    }
    i
}

fn skip_comment(bytes: &[u8], slash: usize) -> Option<usize> {
    let mut i = skip_continuations(bytes, slash + 1);
    match bytes.get(i)? {
        b'/' => {
            i = skip_continuations(bytes, i + 1);
            while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                i = skip_continuations(bytes, i + 1);
            }
            Some(i)
        }
        b'*' => {
            i += 1;
            while i < bytes.len() {
                let star = bytes[i] == b'*';
                i = skip_continuations(bytes, i + 1);
                if star && bytes.get(i) == Some(&b'/') {
                    return Some(i + 1);
                }
            }
            Some(i)
        }
        _ => None,
    }
}

fn skip_comment_or_literal(bytes: &[u8], mut i: usize) -> Option<usize> {
    match bytes[i] {
        b'/' => skip_comment(bytes, i),
        b'R' if bytes.get(i + 1) == Some(&b'"')
            && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_')) =>
        {
            i += 2;
            let start = i;
            while i < bytes.len() && !matches!(bytes[i], b'(' | b'"') {
                i += 1;
            }
            if bytes.get(i) != Some(&b'(') {
                return None;
            }
            let delimiter = &bytes[start..i];
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b')'
                    && bytes[i + 1..]
                        .strip_prefix(delimiter)
                        .is_some_and(|tail| tail.starts_with(b"\""))
                {
                    return Some(i + delimiter.len() + 2);
                }
                i += 1;
            }
            Some(i)
        }
        quote @ (b'"' | b'\'') => {
            i = skip_continuations(bytes, i + 1);
            while i < bytes.len() && bytes[i] != quote && !matches!(bytes[i], b'\n' | b'\r') {
                if bytes[i] == b'\\' {
                    i = skip_continuations(bytes, i + 1);
                }
                i = skip_continuations(bytes, i + 1);
            }
            Some((i + usize::from(bytes.get(i) == Some(&quote))).min(bytes.len()))
        }
        _ => None,
    }
}

// Slang recurses both while parsing nested expressions and while walking left-deep trees.
pub(crate) fn check_depth(path: &str, bytes: &[u8]) -> Option<String> {
    const LIMIT: usize = 2048;
    let (mut depth, mut operators) = (0usize, 0usize);
    let mut directive = None;
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next) = skip_comment_or_literal(bytes, i) {
            i = next;
            continue;
        }
        let c = bytes[i];
        match c {
            b'#' if directive.is_none() => {
                directive = Some((depth, operators));
                (depth, operators) = (0, 0);
            }
            b'\\' if matches!(bytes.get(i + 1), Some(b'\r' | b'\n')) => {
                i = skip_continuations(bytes, i);
                continue;
            }
            b'\n' | b'\r' => {
                if let Some(saved) = directive.take() {
                    (depth, operators) = saved;
                }
                i = after_newline(bytes, i);
                continue;
            }
            b'(' | b'[' | b'{' => {
                depth += 1;
                if c == b'{' {
                    operators = 0;
                } else {
                    operators += 1;
                }
            }
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b';' | b',' => operators = 0,
            b'+' | b'-' | b'*' | b'/' | b'%' | b'=' | b'<' | b'>' | b'!' | b'~' | b'&' | b'|'
            | b'^' | b'?' | b'.' => operators += 1,
            _ => {}
        }
        if depth > LIMIT || operators > LIMIT {
            let (index, start) = line_starts(&bytes[..i]).enumerate().last().unwrap();
            let line = index + 1;
            let column = i - start + 1;
            return Some(format!(
                "{path}({line},{column}): error: nesting or expression exceeds {LIMIT} levels or operators; split the expression\n"
            ));
        }
        i += 1;
    }
    None
}

/// The key a path is stored and looked up under: forward slashes, no `.` or empty segments.
pub(crate) fn normalize(path: &str) -> String {
    let path = path.replace('\\', "/");
    let mut out: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." if out.last().is_some_and(|s| *s != "..") => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    let joined = out.join("/");
    if path.starts_with('/') {
        format!("/{joined}")
    } else {
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_follows_comment_splices_and_raw_string_delimiters() {
        let deep = "(".repeat(2049);
        for nl in ["\r", "\n", "\r\n", "\n\r"] {
            let comment = format!("// comment \\{nl}{deep}{nl}");
            assert!(check_depth("test", comment.as_bytes()).is_none());
            let closed = format!("/* comment *\\{nl}/{deep}");
            assert!(
                check_depth("test", closed.as_bytes())
                    .unwrap()
                    .starts_with("test(2,")
            );
            let include = format!("// \\{nl}import{nl}__include \"gone\";");
            assert!(is_include(include.as_bytes(), 3, Some(11)));
            let imports = format!("// comment{nl}import a;");
            assert_eq!(
                resolution_context(&imports),
                resolution_context("import a;")
            );
        }
        let raw = format!("R\"tag(\"\n)other\"{deep}import hidden;)tag\"");
        assert!(check_depth("test", raw.as_bytes()).is_none());
        assert_eq!(resolution_context(&raw), resolution_context(""));
        assert!(check_depth("test", format!("{raw}{deep}").as_bytes()).is_some());
    }

    #[test]
    fn import_context_ignores_body_edits_and_tracks_lookup_order() {
        let context = resolution_context("module app; import a; import b; float f(){return 1;}");
        assert!(context.is_some());
        assert_eq!(
            context,
            resolution_context(
                "module app; /* import c; */ import a;\nimport b; float f(){return 2;}"
            )
        );
        assert_ne!(
            context,
            resolution_context("module app; import b; import a;")
        );
        for directive in [
            "module other;",
            "__include \"part.slang\";",
            "implementing app;",
            "#if 0\nimport a;\n#endif",
        ] {
            assert_ne!(resolution_context(directive), resolution_context(""));
        }
        assert_ne!(
            resolution_context("import \"a;b\";"),
            resolution_context("import \"a;c\";")
        );
        assert_eq!(resolution_context("#define LOAD import leaf;\nLOAD"), None);
        assert_eq!(resolution_context("#include \"macros.h\"\nLOAD"), None);
        assert_eq!(resolution_context("im\\\nport leaf;"), None);
        let cache = ModuleCache::default();
        assert_eq!(
            cache.key(&Request::new("main.slang", "LOAD").define("LOAD", "import leaf;")),
            Err("a define is not a number")
        );
    }

    #[test]
    fn cache_evicts_the_least_recently_used_graph() {
        let graph = |key| Graph {
            declarations: HashMap::new(),
            diagnostics: String::new(),
            key,
            size: MAX_BYTES / 2,
            memory: 0,
            disk: Vec::new(),
            binaries: BTreeSet::new(),
            trace: Trace::default(),
            ir: HashMap::new(),
        };
        let mut cache = ModuleCache::default();
        cache.insert(graph(1));
        cache.insert(graph(2));
        cache.promote(1);
        cache.insert(graph(3));
        assert_eq!(
            cache.graphs.iter().map(|g| g.key).collect::<Vec<_>>(),
            [3, 1]
        );
    }

    #[test]
    fn normalizes_separators_and_dots() {
        assert_eq!(normalize("./a/b.slang"), "a/b.slang");
        assert_eq!(normalize(r"a\b\..\c.slang"), "a/c.slang");
        assert_eq!(normalize("/x/./y"), "/x/y");
        assert_eq!(normalize("../up.slang"), "../up.slang");
        assert_eq!(normalize("a//b"), "a/b");
    }

    #[test]
    fn standard_files_answer_only_under_the_virtual_root() {
        let mut r = Resolver::new(&[]);
        assert!(
            r.read(&format!("{STANDARD_ROOT}/default/math.slang"))
                .is_some()
        );
        assert!(r.read("default/math.slang").is_none());
        assert!(r.read("@redslang/default/math.slang").is_none());
        assert_eq!(r.trace.probed.len(), 2);
    }

    #[test]
    fn memory_files_answer_only_under_their_own_name() {
        let mut r = Resolver::new(&[
            ("helpers.slang".into(), b"h".to_vec()),
            ("engine/math.slang".into(), b"m".to_vec()),
        ]);
        assert_eq!(r.read("./helpers.slang"), Some(&b"h"[..]));
        assert_eq!(r.read(r"engine\math.slang"), Some(&b"m"[..]));
        assert_eq!(r.read("Свет/helpers.slang"), None);
        assert_eq!(r.read(r"C:\x\.\helpers.slang"), None);
        assert_eq!(r.read("engine/engine/math.slang"), None);
        assert_eq!(r.read("helpers.slang-module"), None);
    }

    #[test]
    fn misses_fall_back_to_disk() {
        let dir = std::env::temp_dir().join(format!("redslang-fs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Свет.slang");
        std::fs::write(&file, b"disk").unwrap();
        let mut r = Resolver::new(&[]);
        assert_eq!(r.read(file.to_str().unwrap()), Some(&b"disk"[..]));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
