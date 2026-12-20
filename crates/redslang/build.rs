//! Links a static Slang build: `REDSLANG_SLANG_DIR` if set, else the pinned prebuilt archive for
//! the target, downloaded once, checked against its sha256 and cached. The optional codegen
//! feature also fetches the shared DXC build from the redslangc releases.

use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const DXC_RELEASE: &str = "v1.9.2609";
const _: () = assert!(
    matches!(DXC_RELEASE.as_bytes(), [b'v', b'0'..=b'9', ..]),
    "DXC_RELEASE must be the upstream tag (e.g. v1.9.2609) without the dxc- prefix"
);
const DXC: &[(&str, &str)] = &[
    (
        "x86_64-pc-windows-msvc",
        "1f2b426ed37d5c93b924731b6e144f9e68ef57fa4fc4e9f8177c8aac03bcff91",
    ),
    (
        "x86_64-unknown-linux-gnu",
        "f99d3b414d4f402fe94828de46c1f8a3e5428c031936dd46ebe06ad6565f2cdb",
    ),
    (
        "aarch64-unknown-linux-gnu",
        "35eb5f7304dfe84168ea01b7dd03764bc484e3ab96df47e669c48a222abfe290",
    ),
    (
        "aarch64-apple-darwin",
        "19659e0cb0a16d54b09e54d47f7aeb394d27e480e6ae938034e446f0c4daf55d",
    ),
];

const SLANG_VERSION: &str = "2026.23.1";
/// The `slang prebuilt` release for this Slang and patch set: `slang-v<version>-<patch hash>`.
const RELEASE_URL: &str =
    "https://github.com/argon-chat/redslangc/releases/download/slang-v2026.23.1-f80d4448";

/// Prebuilt archives (`slang-<version>-<key>.tar.gz`) and their sha256, from the release's
/// SHA256SUMS. Windows has one build per MSVC runtime: `mt` for `+crt-static`, `md` otherwise.
/// An empty hash is a target whose archive the release does not have yet.
const PREBUILT: &[(&str, &str)] = &[
    (
        "x86_64-pc-windows-msvc-mt",
        "67368ac89b657b4998dec4b637515ecbebfce60753209e167b299a48c46f81e5",
    ),
    (
        "x86_64-pc-windows-msvc-md",
        "177d32028d47e47531ae2d5d90864606189684e2c32091851c9c0c5cc3959047",
    ),
    (
        "x86_64-unknown-linux-gnu",
        "b8745299fd8a017fbad2d2ef5845a7fd6d765def874ea94295d283c8d3ff308e",
    ),
    (
        "aarch64-unknown-linux-gnu",
        "b2d2c72218b930fd11e7b4486e82c5022918ee031dd4b9a8eddbef460af20ed1",
    ),
    (
        "aarch64-apple-darwin",
        "61cdee5b676a5f36df64fafbf293d3f66295bad33ab447c0e8dd64361863d31c",
    ),
];

const MAX_ARCHIVE_BYTES: u64 = 1 << 30;

fn main() {
    println!("cargo:rerun-if-changed=shim/shim.cpp");
    println!("cargo:rerun-if-changed=shim/cpu.h");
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
    if key == "x86_64-apple-darwin" {
        return Err(
            "Intel macOS is unsupported and has no Slang or DXC prebuilt. \
             Use macOS arm64 or another supported host."
                .into(),
        );
    }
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
    install(&dir, sha256, &archive, &bytes)?;
    Ok(dir)
}

/// Unpacks into a staging directory next to `dir` and renames it into place, so a concurrent or
/// interrupted build never sees half a directory.
fn install(dir: &Path, sha256: &str, archive: &str, bytes: &[u8]) -> Result<(), String> {
    let parent = dir.parent().expect("cache dir has a parent");
    let name = dir.file_name().unwrap().to_string_lossy();
    let staging = parent.join(format!(".{name}.partial-{}", std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
    tar::Archive::new(flate2::read::GzDecoder::new(bytes))
        .unpack(&staging)
        .map_err(|e| format!("unpacking {archive}: {e}"))?;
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
/// the pinned prebuilt, if available.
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
    let Some(&(_, sha256)) = DXC.iter().find(|d| d.0 == target) else {
        println!(
            "cargo:warning=redslang: no DXC prebuilt for {target}. Build dxcompiler with \
             scripts/build-dxc.sh from https://github.com/argon-chat/redslangc and set \
             REDSLANG_DXC_DIR to the output directory, or set REDSLANG_DXC_DIR=none to skip DXC."
        );
        return Ok(None);
    };
    let dir = cache_root().join(format!("dxc-{DXC_RELEASE}-{target}-{}", &sha256[..12]));
    let library = dir.join(dxc_library_name());
    if dir.join(".complete").is_file() {
        return check_library(library);
    }

    let version = &DXC_RELEASE[1..];
    let archive = format!("dxc-{version}-{target}.tar.gz");
    let url = format!(
        "https://github.com/argon-chat/redslangc/releases/download/dxc-{DXC_RELEASE}/{archive}"
    );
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
    install(&dir, sha256, &archive, &bytes)?;
    check_library(library)
}

fn check_library(library: PathBuf) -> Result<Option<PathBuf>, String> {
    if !library.is_file() {
        return Err(format!("missing {} in DXC prebuilt", library.display()));
    }
    Ok(Some(library))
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
