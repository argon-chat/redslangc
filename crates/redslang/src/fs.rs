//! What Slang reads when it resolves `import` and `#include`: in-memory files first, the real
//! disk otherwise (through `std::fs`, which handles non-ASCII paths on every platform).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use crate::{Diagnostics, Request};

#[derive(Default, Clone, PartialEq, Eq)]
pub(crate) struct Trace {
    pub dependencies: BTreeSet<(String, Option<PathBuf>)>,
    pub probed: BTreeSet<PathBuf>,
    pub missing: Vec<(String, &'static str, String, u32)>,
}

pub(crate) struct Resolver {
    files: HashMap<String, Vec<u8>>,
    disk: HashMap<String, Vec<u8>>,
    roots: Vec<PathBuf>,
    pub(crate) trace: Trace,
    pub(crate) error: Option<String>,
}

impl Resolver {
    pub(crate) fn new(files: &[(String, Vec<u8>)]) -> Self {
        Resolver {
            files: files
                .iter()
                .map(|(p, b)| (normalize(p), b.clone()))
                .collect(),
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
        let bytes = if let Some(bytes) = self.files.get(&key) {
            self.trace.dependencies.insert((key.clone(), None));
            bytes
        } else {
            if self.shadows(&key) {
                return None;
            }
            let absolute = std::path::absolute(path).ok()?;
            let Ok(bytes) = std::fs::read(path) else {
                if !key.ends_with(".slang-module") {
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
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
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
