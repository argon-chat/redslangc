//! Links a static Slang build: `REDSLANG_SLANG_DIR` if set, else the pinned prebuilt archive for
//! the target, downloaded once, checked against its sha256 and cached.

use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const SLANG_VERSION: &str = "2026.12";
const RELEASE_URL: &str =
    "https://github.com/argon-chat/redslangc/releases/download/slang-v2026.12";

/// Prebuilt archives (`slang-<version>-<key>.tar.gz`) and their sha256, from the release's
/// SHA256SUMS. Windows has one build per MSVC runtime: `mt` for `+crt-static`, `md` otherwise.
const PREBUILT: &[(&str, &str)] = &[
    (
        "x86_64-pc-windows-msvc-mt",
        "8b1f44eca1c43fa6c4a70667b69cc0dab21c9110626a62e6a49aad111f230b20",
    ),
    (
        "x86_64-pc-windows-msvc-md",
        "5b9b95b6424ccf1438d85214515b3a1dded3685caad0f8524e91f9faa91c3587",
    ),
    (
        "x86_64-unknown-linux-gnu",
        "30bfe34a4734d31cadfc7713ceb899c849094118f929a93993bee742292a9c66",
    ),
    (
        "aarch64-unknown-linux-gnu",
        "729cd5e8b396a8a4e64a643331d1262fb03c5b5a871c1de50af585b22fc5084f",
    ),
    (
        "aarch64-apple-darwin",
        "c79c0f42100d2c846893b9994afe3482bf60319dd777663c285bd45e0fb52315",
    ),
    (
        "x86_64-apple-darwin",
        "a0956ae50df80df760081535ef6e13c0b40190c66443fc7c464aea29dd34b2b0",
    ),
];

const MAX_ARCHIVE_BYTES: u64 = 1 << 30;

fn main() {
    println!("cargo:rerun-if-changed=shim/shim.cpp");
    println!("cargo:rerun-if-env-changed=REDSLANG_SLANG_DIR");
    println!("cargo:rerun-if-env-changed=REDSLANG_CACHE_DIR");
    println!("cargo:rerun-if-env-changed=DOCS_RS");
    if env::var_os("DOCS_RS").is_some() {
        return;
    }

    let slang = match env::var_os("REDSLANG_SLANG_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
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

    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .file("shim/shim.cpp")
        .include(&include)
        .define(
            "REDSLANG_SLANG_VERSION",
            format!("\"{SLANG_VERSION}\"").as_str(),
        )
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
    let Some((_, sha256)) = PREBUILT.iter().find(|(k, _)| *k == key) else {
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
    let bytes = download(&url)?;
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if digest != *sha256 {
        return Err(format!("{url} has sha256 {digest}, expected {sha256}"));
    }

    let parent = dir.parent().expect("cache dir has a parent");
    let staging = parent.join(format!(".{}.partial-{}", key, std::process::id()));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).map_err(|e| format!("{}: {e}", staging.display()))?;
    tar::Archive::new(flate2::read::GzDecoder::new(&bytes[..]))
        .unpack(&staging)
        .map_err(|e| format!("unpacking {archive}: {e}"))?;
    fs::write(staging.join(".complete"), sha256).map_err(|e| e.to_string())?;
    if fs::rename(&staging, &dir).is_err() {
        let _ = fs::remove_dir_all(&staging);
        if !marker.is_file() {
            return Err(format!(
                "cannot move the unpacked Slang to {}",
                dir.display()
            ));
        }
    }
    Ok(dir)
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

fn download(url: &str) -> Result<Vec<u8>, String> {
    let mut response = ureq::get(url).call().map_err(|e| {
        format!("downloading {url}: {e}. Offline builds can set REDSLANG_SLANG_DIR.")
    })?;
    let mut bytes = Vec::new();
    response
        .body_mut()
        .with_config()
        .limit(MAX_ARCHIVE_BYTES)
        .reader()
        .read_to_end(&mut bytes)
        .map_err(|e| format!("downloading {url}: {e}"))?;
    Ok(bytes)
}
