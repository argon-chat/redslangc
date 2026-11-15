//! What Slang reads when it resolves `import` and `#include`: in-memory files first, the real
//! disk otherwise (through `std::fs`, which handles non-ASCII paths on every platform).

use std::collections::HashMap;

pub(crate) struct Resolver {
    files: HashMap<String, Vec<u8>>,
    last_read: Vec<u8>,
}

impl Resolver {
    pub(crate) fn new(files: &[(String, Vec<u8>)]) -> Self {
        Resolver {
            files: files
                .iter()
                .map(|(p, b)| (normalize(p), b.clone()))
                .collect(),
            last_read: Vec::new(),
        }
    }

    /// The bytes at `path`; valid until the next call.
    ///
    /// Slang asks for `<dir>/<name>` once per directory it searches: the importer's directory,
    /// each search path, and last the empty search path the compiler adds for in-memory files.
    /// A file stored as `<name>` answers only that last request, so Slang names it `<name>`, and
    /// hides `<name>` in every other directory.
    pub(crate) fn read(&mut self, path: &str) -> Option<&[u8]> {
        let key = normalize(path);
        if self.files.contains_key(&key) {
            return self.files.get(&key).map(Vec::as_slice);
        }
        if self.shadows(&key) {
            return None;
        }
        self.last_read = std::fs::read(path).ok()?;
        Some(&self.last_read)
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
