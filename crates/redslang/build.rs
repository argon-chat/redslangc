//! Links a static Slang build: `REDSLANG_SLANG_DIR` if set, else the pinned prebuilt archive for
//! the target, downloaded once, checked against its sha256 and cached. With the `codegen`
//! feature, fetches Microsoft's `dxcompiler` library the same way for targets with an official
//! DXC release; DXC is optional at run time, so failing to download it only warns.

use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const DXC_RELEASE: &str = "v1.9.2609";
const DXC_URL: &str =
    "https://github.com/microsoft/DirectXShaderCompiler/releases/download/v1.9.2609";

/// Official DXC archives per target: archive, sha256, the library inside it, and the licence
/// files and release notes (which hold the licence table) copied into `licenses/`.
const DXC: &[(&str, &str, &str, &str, &[&str])] = &[
    (
        "x86_64-pc-windows-msvc",
        "dxc_2026_09_29.zip",
        "ad31b1fc8443175d204f77a611fdb3ef2ec42759bdc2f1167368de24a4a7e7f1",
        "bin/x64/dxcompiler.dll",
        &["LICENSE-LLVM.txt", "LICENSE-MS.txt", "LICENCE-MIT.txt"],
    ),
    (
        "aarch64-pc-windows-msvc",
        "dxc_2026_09_29.zip",
        "ad31b1fc8443175d204f77a611fdb3ef2ec42759bdc2f1167368de24a4a7e7f1",
        "bin/arm64/dxcompiler.dll",
        &["LICENSE-LLVM.txt", "LICENSE-MS.txt", "LICENCE-MIT.txt"],
    ),
    (
        "x86_64-unknown-linux-gnu",
        "linux_dxc_2026_09_28.x86_x64.tar.gz",
        "96faadc7f5c282d2ffda49804beb4c3ee38127bc252b723234e3c5cdf7aa39a1",
        "lib/libdxcompiler.so",
        &["LICENSE-LLVM.txt", "LICENSE-MS.txt", "ReleaseNotes.md"],
    ),
];

const SLANG_VERSION: &str = "2026.23.1";
/// The `slang prebuilt` release for this Slang and patch set: `slang-v<version>-<patch hash>`.
const RELEASE_URL: &str =
    "https://github.com/argon-chat/redslangc/releases/download/slang-v2026.23.1-0c8c28d9";

/// Prebuilt archives (`slang-<version>-<key>.tar.gz`) and their sha256, from the release's
/// SHA256SUMS. Windows has one build per MSVC runtime: `mt` for `+crt-static`, `md` otherwise.
/// An empty hash is a target whose archive the release does not have yet.
const PREBUILT: &[(&str, &str)] = &[
    (
        "x86_64-pc-windows-msvc-mt",
        "dc36c36efac23fc0dac3729f2d730a91ba557138edacb1f4aaed6a67f7b6125b",
    ),
    (
        "x86_64-pc-windows-msvc-md",
        "3824c40eaff4cf66c0e11ea5af5019568a828cf9c250f7df4382dc6542455cd3",
    ),
    (
        "x86_64-unknown-linux-gnu",
        "ada66a571b1d0f26978f5f1aa27579097e333d472967b3ea674da7719024c094",
    ),
    (
        "aarch64-unknown-linux-gnu",
        "3730750adebaec1ae5c998e9d1f05bcbc261f66d8ca6965488954975a4cf25e6",
    ),
    (
        "aarch64-apple-darwin",
        "4b47eefde7ac3e6152907eb3ff0843fd0b15ff8c9f5901e2a5150cb481adadd1",
    ),
    (
        "x86_64-apple-darwin",
        "7702e795d020f20ef0d405554e03810c88fd68a2d8f63469ef07b3f8bade0ed2",
    ),
];

const MAX_ARCHIVE_BYTES: u64 = 1 << 30;

fn main() {
    println!("cargo:rerun-if-changed=shim/shim.cpp");
    println!("cargo:rerun-if-env-changed=REDSLANG_SLANG_DIR");
    println!("cargo:rerun-if-env-changed=REDSLANG_CACHE_DIR");
    println!("cargo:rerun-if-env-changed=DOCS_RS");
    println!("cargo:rerun-if-env-changed=REDSLANG_DXC_DIR");
    if env::var_os("DOCS_RS").is_some() {
        return;
    }

    if env::var_os("CARGO_FEATURE_CODEGEN").is_some() {
        match dxcompiler() {
            Ok(Some(library)) => {
                println!("cargo:rustc-env=REDSLANG_DXCOMPILER={}", library.display())
            }
            Ok(None) => {}
            Err(message) => fail(&message),
        }
    }

    let slang = match env::var_os("REDSLANG_SLANG_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => {
            // A rebuilt Slang in the same directory must relink everything that uses it.
            println!("cargo:rerun-if-changed={}", Path::new(&dir).display());
            PathBuf::from(dir)
        }
        None => prebuilt().unwrap_or_else(|message| fail(&message)),
    };
    let include = slang.join("include");
    let link_list = slang.join("link.txt");
    if !include.join("slang.h").is_file() || !link_list.is_file() {
        fail(&format!(
            "{} is not a packaged static Slang (expected include/slang.h and link.txt); \
             build one with scripts/build-slang.sh",
            slang.display()
        ));
    }

    // build-slang.sh writes the release plus a hash of the patches it applied.
    let build = fs::read_to_string(slang.join("VERSION"))
        .map(|v| v.trim().to_owned())
        .unwrap_or_else(|_| SLANG_VERSION.to_owned());
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .file("shim/shim.cpp")
        .include(&include)
        .define(
            "REDSLANG_SLANG_VERSION",
            format!("\"{SLANG_VERSION}\"").as_str(),
        )
        .define("REDSLANG_SLANG_BUILD", format!("\"{build}\"").as_str())
        .warnings(false)
        .compile("redslang_shim");

    println!(
        "cargo:rustc-link-search=native={}",
        slang.join("lib").display()
    );
    let list = fs::read_to_string(&link_list).unwrap_or_else(|e| fail(&e.to_string()));
    for line in list.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match line.split_once(' ') {
            // Not bundled into the rlib: the compiler library alone is hundreds of megabytes.
            Some(("static", name)) => println!("cargo:rustc-link-lib=static:-bundle={name}"),
            Some(("system", name)) => println!("cargo:rustc-link-lib={name}"),
            Some(("framework", name)) => println!("cargo:rustc-link-lib=framework={name}"),
            _ => fail(&format!("{}: cannot parse `{line}`", link_list.display())),
        }
    }
}

fn fail(message: &str) -> ! {
    panic!("\n\nredslang: {message}\n\n");
}

fn prebuilt_key() -> Result<String, String> {
    let target = env::var("TARGET").map_err(|e| e.to_string())?;
    if target.ends_with("-windows-msvc") {
        let features = env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
        let crt = if features.split(',').any(|f| f == "crt-static") {
            "mt"
        } else {
            "md"
        };
        return Ok(format!("{target}-{crt}"));
    }
    Ok(target)
}

fn prebuilt() -> Result<PathBuf, String> {
    let key = prebuilt_key()?;
    let Some((_, sha256)) = PREBUILT
        .iter()
        .find(|(k, sha256)| *k == key && !sha256.is_empty())
    else {
        return Err(format!(
            "no prebuilt static Slang {SLANG_VERSION} for {key}. Build one with \
             scripts/build-slang.sh from https://github.com/argon-chat/redslangc and point \
             REDSLANG_SLANG_DIR at it."
        ));
    };
    let dir = cache_root().join(format!("slang-{SLANG_VERSION}-{key}-{}", &sha256[..12]));
    let marker = dir.join(".complete");
    if marker.is_file() {
        return Ok(dir);
    }

    let archive = format!("slang-{SLANG_VERSION}-{key}.tar.gz");
    let url = format!("{RELEASE_URL}/{archive}");
    let bytes = download(&url, sha256).map_err(|e| match e {
        Fetch::Unreachable(message) => {
            format!("{message}. Offline builds can set REDSLANG_SLANG_DIR.")
        }
        Fetch::Corrupt(message) => message,
    })?;
    install(&dir, sha256, |staging| {
        tar::Archive::new(flate2::read::GzDecoder::new(&bytes[..]))
            .unpack(staging)
            .map_err(|e| format!("unpacking {archive}: {e}"))
    })?;
    Ok(dir)
}

/// Unpacks into a staging directory next to `dir` and renames it into place, so a concurrent or
/// interrupted build never sees half a directory.
fn install(
    dir: &Path,
    sha256: &str,
    unpack: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let parent = dir.parent().expect("cache dir has a parent");
    let name = dir.file_name().unwrap().to_string_lossy();
    let staging = parent.join(format!(".{name}.partial-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
    unpack(&staging)?;
    fs::write(staging.join(".complete"), sha256).map_err(|e| e.to_string())?;
    if fs::rename(&staging, dir).is_err() {
        let _ = fs::remove_dir_all(&staging);
        if !dir.join(".complete").is_file() {
            return Err(format!(
                "cannot move the unpacked files to {}",
                dir.display()
            ));
        }
    }
    Ok(())
}

fn dxc_library_name() -> &'static str {
    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("windows") => "dxcompiler.dll",
        Ok("macos") => "libdxcompiler.dylib",
        _ => "libdxcompiler.so",
    }
}

/// The `dxcompiler` library for the target: from `REDSLANG_DXC_DIR` (`none` for no DXC), else
/// Microsoft's pinned release, else none (no official build for the target, or no network).
fn dxcompiler() -> Result<Option<PathBuf>, String> {
    if let Some(dir) = env::var_os("REDSLANG_DXC_DIR").filter(|v| !v.is_empty()) {
        if dir == "none" {
            return Ok(None);
        }
        let library = PathBuf::from(dir).join(dxc_library_name());
        if !library.is_file() {
            return Err(format!("REDSLANG_DXC_DIR has no {}", dxc_library_name()));
        }
        return Ok(Some(library));
    }
    let target = env::var("TARGET").map_err(|e| e.to_string())?;
    let Some(&(_, archive, sha256, member, licenses)) = DXC.iter().find(|d| d.0 == target) else {
        return Ok(None);
    };
    let dir = cache_root().join(format!("dxc-{DXC_RELEASE}-{target}-{}", &sha256[..12]));
    let library = dir.join(dxc_library_name());
    let installed = licenses
        .iter()
        .all(|l| dir.join("licenses").join(l).is_file());
    if dir.join(".complete").is_file() && installed {
        return Ok(Some(library));
    }
    let _ = fs::remove_dir_all(&dir);

    let url = format!("{DXC_URL}/{archive}");
    let bytes = match download(&url, sha256) {
        Ok(bytes) => bytes,
        Err(Fetch::Unreachable(message)) => {
            println!(
                "cargo:warning=redslang: {message}; DXIL will be unavailable unless a \
                 dxcompiler library is given at run time (REDSLANG_DXC_DIR=none silences this)"
            );
            return Ok(None);
        }
        Err(Fetch::Corrupt(message)) => return Err(message),
    };
    let mut wanted = vec![(member, dxc_library_name().to_owned())];
    wanted.extend(licenses.iter().map(|l| (*l, format!("licenses/{l}"))));
    install(&dir, sha256, |staging| {
        let files = if archive.ends_with(".zip") {
            unzip(&bytes, &wanted.iter().map(|w| w.0).collect::<Vec<_>>())?
        } else {
            untar(&bytes, &wanted.iter().map(|w| w.0).collect::<Vec<_>>())?
        };
        for ((_, to), contents) in wanted.iter().zip(files) {
            let path = staging.join(to);
            fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
            fs::write(&path, contents).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(())
    })?;
    Ok(Some(library))
}

/// The contents of `names` in a `.tar.gz`, in that order.
fn untar(bytes: &[u8], names: &[&str]) -> Result<Vec<Vec<u8>>, String> {
    let mut found = vec![None; names.len()];
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path().map_err(|e| e.to_string())?;
        let path = path.to_string_lossy();
        let path = path.trim_start_matches("./");
        if let Some(i) = names.iter().position(|n| *n == path) {
            let mut contents = Vec::new();
            entry
                .read_to_end(&mut contents)
                .map_err(|e| e.to_string())?;
            found[i] = Some(contents);
        }
    }
    collect(names, found)
}

/// The contents of `names` in a zip archive, in that order. Only what Microsoft's archives use:
/// stored or deflated entries, no zip64. Names compare with `\` read as `/`.
fn unzip(bytes: &[u8], names: &[&str]) -> Result<Vec<Vec<u8>>, String> {
    let u16_at = |at: usize| {
        bytes
            .get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let u32_at = |at: usize| {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let corrupt = || "corrupt zip archive".to_string();
    let end = (0..bytes.len().saturating_sub(21))
        .rev()
        .find(|&at| u32_at(at) == Some(0x0605_4b50))
        .ok_or_else(corrupt)?;
    let count = u16_at(end + 10).ok_or_else(corrupt)? as usize;
    let mut at = u32_at(end + 16).ok_or_else(corrupt)? as usize;
    let mut found = vec![None; names.len()];
    for _ in 0..count {
        if u32_at(at) != Some(0x0201_4b50) {
            return Err(corrupt());
        }
        let method = u16_at(at + 10).ok_or_else(corrupt)?;
        let size = u32_at(at + 20).ok_or_else(corrupt)? as usize;
        let name_len = u16_at(at + 28).ok_or_else(corrupt)? as usize;
        let skip = u16_at(at + 30).ok_or_else(corrupt)? as usize
            + u16_at(at + 32).ok_or_else(corrupt)? as usize;
        let local = u32_at(at + 42).ok_or_else(corrupt)? as usize;
        let name = bytes.get(at + 46..at + 46 + name_len).ok_or_else(corrupt)?;
        let name = String::from_utf8_lossy(name).replace('\\', "/");
        at += 46 + name_len + skip;
        let Some(i) = names.iter().position(|n| *n == name) else {
            continue;
        };
        if u32_at(local) != Some(0x0403_4b50) {
            return Err(corrupt());
        }
        let data = local
            + 30
            + u16_at(local + 26).ok_or_else(corrupt)? as usize
            + u16_at(local + 28).ok_or_else(corrupt)? as usize;
        let raw = bytes.get(data..data + size).ok_or_else(corrupt)?;
        found[i] = Some(match method {
            0 => raw.to_vec(),
            8 => {
                let mut out = Vec::new();
                flate2::read::DeflateDecoder::new(raw)
                    .read_to_end(&mut out)
                    .map_err(|e| format!("{name}: {e}"))?;
                out
            }
            _ => return Err(format!("{name}: unsupported zip method {method}")),
        });
    }
    collect(names, found)
}

fn collect(names: &[&str], found: Vec<Option<Vec<u8>>>) -> Result<Vec<Vec<u8>>, String> {
    names
        .iter()
        .zip(found)
        .map(|(name, contents)| contents.ok_or_else(|| format!("the archive has no {name}")))
        .collect()
}

/// `REDSLANG_CACHE_DIR`, else `$CARGO_HOME/redslang`, so `cargo clean` does not force a download.
fn cache_root() -> PathBuf {
    if let Some(dir) = env::var_os("REDSLANG_CACHE_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    let cargo_home = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .or_else(|| env::var_os("USERPROFILE"))
                .map(|home| Path::new(&home).join(".cargo"))
        })
        .unwrap_or_else(|| PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR")));
    cargo_home.join("redslang")
}

enum Fetch {
    /// The download did not complete.
    Unreachable(String),
    /// It completed with other bytes than pinned.
    Corrupt(String),
}

/// Downloads `url` and checks its sha256.
fn download(url: &str, sha256: &str) -> Result<Vec<u8>, Fetch> {
    let unreachable =
        |e: &dyn std::fmt::Display| Fetch::Unreachable(format!("downloading {url}: {e}"));
    let mut response = ureq::get(url).call().map_err(|e| unreachable(&e))?;
    let mut bytes = Vec::new();
    response
        .body_mut()
        .with_config()
        .limit(MAX_ARCHIVE_BYTES)
        .reader()
        .read_to_end(&mut bytes)
        .map_err(|e| unreachable(&e))?;
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if digest != sha256 {
        return Err(Fetch::Corrupt(format!(
            "{url} has sha256 {digest}, expected {sha256}"
        )));
    }
    Ok(bytes)
}
