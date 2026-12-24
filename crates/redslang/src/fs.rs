//! What Slang reads when it resolves `import` and `#include`: in-memory files first, the real
//! disk otherwise (through `std::fs`, which handles non-ASCII paths on every platform).

use std::collections::{BTreeSet, HashMap};
use std::hash::{BuildHasher, RandomState};
use std::path::{Path, PathBuf};

use crate::{DebugInfo, Diagnostics, Request, Target};

#[derive(Default, Clone, PartialEq, Eq)]
pub(crate) struct Trace {
    pub dependencies: BTreeSet<(String, Option<PathBuf>)>,
    pub probed: BTreeSet<PathBuf>,
    pub missing: Vec<(String, &'static str, String, u32)>,
}

// Keep one checked import graph. A new search result can change resolution even when
// the bytes of every previously loaded file are unchanged.
pub(crate) struct ModuleCache {
    hash: RandomState,
    key: u64,
    disk: Vec<(PathBuf, u64)>,
    binaries: BTreeSet<PathBuf>,
    pub trace: Trace,
    pub ir: HashMap<String, Vec<u8>>,
    #[cfg(test)]
    pub hits: std::cell::Cell<usize>,
}

impl ModuleCache {
    pub fn eligible(request: &Request) -> bool {
        // Serialized Slang modules lose declaration and #line locations.
        request.targets.len() == 1
            && request.targets[0].target == Target::Wgsl
            && request.debug_info == DebugInfo::None
            && !request.declarations
            && request.dynamic_dispatch.is_none()
            && !request
                .files
                .iter()
                .any(|(path, _)| path.ends_with(".slang-module"))
    }

    fn key(&self, request: &Request) -> u64 {
        // Disk searches depend on the importing file. Only a fully virtual graph
        // without failed source lookups can be shared across different shaders.
        if self.disk.is_empty() && self.trace.probed.is_empty() {
            let mut options = request.clone();
            options.source.clear();
            options.source_name.clear();
            options.module_name = None;
            self.hash.hash_one(options)
        } else {
            self.hash.hash_one(request)
        }
    }

    pub fn valid(&self, request: &Request) -> bool {
        self.key == self.key(request)
            && self
                .trace
                .probed
                .iter()
                .chain(&self.binaries)
                .all(|p| !p.is_file())
            && self.disk.iter().all(|(path, digest)| {
                std::fs::read(path).is_ok_and(|bytes| self.hash.hash_one(bytes) == *digest)
            })
    }

    pub fn capture(
        request: &Request,
        resolver: &Resolver,
        ir: HashMap<String, Vec<u8>>,
    ) -> Option<Self> {
        if ir.is_empty() || resolver.disk.keys().any(|p| p.ends_with(".slang-module")) {
            return None;
        }
        let trace = &resolver.trace;
        let size = resolver.disk.keys().map(String::len).sum::<usize>()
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
        if size > 32 * 1024 * 1024
            || trace.dependencies.len() + trace.probed.len() + resolver.binaries.len() > 4096
        {
            return None;
        }
        let hash = RandomState::new();
        let disk = resolver
            .disk
            .iter()
            .map(|(path, bytes)| (PathBuf::from(path), hash.hash_one(bytes)))
            .collect();
        let mut cache = Self {
            hash,
            #[cfg(test)]
            hits: std::cell::Cell::new(0),
            key: 0,
            disk,
            binaries: resolver.binaries.clone(),
            trace: trace.clone(),
            ir,
        };
        cache.key = cache.key(request);
        Some(cache)
    }
}

pub(crate) struct Resolver<'a> {
    pub cache: Option<&'a ModuleCache>,
    pub hit: bool,
    binaries: BTreeSet<PathBuf>,
    files: HashMap<String, Vec<u8>>,
    disk: HashMap<String, Vec<u8>>,
    roots: Vec<PathBuf>,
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
            cache: None,
            hit: false,
            binaries: BTreeSet::new(),
            disk: HashMap::new(),
            roots: Vec::new(),
            trace: Trace::default(),
            error: None,
        }
    }

    pub(crate) fn for_request(request: &Request) -> Self {
        let mut resolver = Self::new(&request.files);
        resolver.roots = request.search_paths.clone();
        if let Some(dir) = Path::new(&request.source_name).parent() {
            resolver.roots.push(dir.to_owned());
        }
        resolver
    }

    /// The bytes at `path`; valid until the next call.
    ///
    /// Slang asks for `<dir>/<name>` once per directory it searches: the importer's directory,
    /// each search path, and last the empty search path the compiler adds for in-memory files.
    /// A file stored as `<name>` answers only that last request, so Slang names it `<name>`, and
    /// hides `<name>` in every other directory.
    pub(crate) fn read(&mut self, path: &str) -> Option<&[u8]> {
        let key = normalize(path);
        if let Some(ir) = self.cache.and_then(|cache| cache.ir.get(&key)) {
            #[cfg(test)]
            if let Some(cache) = self.cache {
                cache.hits.set(cache.hits.get() + 1);
            }
            self.hit = true;
            return Some(ir);
        }
        let bytes = if let Some(bytes) = self.files.get(&key) {
            self.trace.dependencies.insert((key.clone(), None));
            bytes
        } else {
            if self.shadows(&key) {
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
    let mut offset = 0;
    for part in source
        .split_inclusive(|&c| c == b'\n')
        .take(line.saturating_sub(1) as usize)
    {
        offset += part.len();
    }
    let end = (offset + column.unwrap_or(1).saturating_sub(1) as usize).min(source.len());
    let prefix = String::from_utf8_lossy(&source[..end]);
    let statement = prefix.rsplit([';', '{', '}']).next().unwrap_or_default();
    statement
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|token| token == "__include")
}

// Slang recurses both while parsing nested expressions and while walking left-deep trees.
pub(crate) fn check_depth(path: &str, bytes: &[u8]) -> Option<String> {
    const LIMIT: usize = 2048;
    let (mut depth, mut operators) = (0usize, 0usize);
    let mut directive = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'#' if directive.is_none() => {
                directive = Some((depth, operators));
                (depth, operators) = (0, 0);
            }
            b'\n' if directive.is_some() => {
                let line = bytes[..i].strip_suffix(b"\r").unwrap_or(&bytes[..i]);
                if !line.ends_with(b"\\") {
                    (depth, operators) = directive.take().unwrap();
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && &bytes[i..i + 2] != b"*/" {
                    i += 1;
                }
                i += 1;
            }
            b'"' | b'\'' => {
                i += 1;
                while i < bytes.len() && bytes[i] != c && bytes[i] != b'\n' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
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
            let prefix = &bytes[..i];
            let line = 1 + prefix.iter().filter(|&&b| b == b'\n').count();
            let column = 1 + prefix
                .rsplit(|&b| b == b'\n')
                .next()
                .unwrap_or_default()
                .len();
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
    fn normalizes_separators_and_dots() {
        assert_eq!(normalize("./a/b.slang"), "a/b.slang");
        assert_eq!(normalize(r"a\b\..\c.slang"), "a/c.slang");
        assert_eq!(normalize("/x/./y"), "/x/y");
        assert_eq!(normalize("../up.slang"), "../up.slang");
        assert_eq!(normalize("a//b"), "a/b");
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
