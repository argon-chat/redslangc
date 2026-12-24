//! Metal libraries from MSL with Apple's toolchain (`xcrun metal`).

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// The MSL version naga writes and the compiler is told to use.
pub const MSL_VERSION: (u8, u8) = (2, 4);
/// The oldest macOS the libraries load on; Metal 2.4 needs macOS 12.
pub const MACOS_MIN: &str = "12.0";

/// `xcrun metal` arguments besides the input and output. wgpu-hal compiles naga's MSL with
/// `preserveInvariance`, which `-fpreserve-invariance` matches.
pub fn arguments() -> Vec<String> {
    vec![
        "-sdk".into(),
        "macosx".into(),
        "metal".into(),
        format!("-std=macos-metal{}.{}", MSL_VERSION.0, MSL_VERSION.1),
        format!("-mmacosx-version-min={MACOS_MIN}"),
        "-fpreserve-invariance".into(),
    ]
}

/// Why no Metal library can be built here, if it cannot.
pub fn unavailable() -> Option<String> {
    if !cfg!(target_os = "macos") {
        return Some("metallib needs macOS with the Metal toolchain (`xcrun metal`)".into());
    }
    static READY: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
    let mut ready = READY.lock().unwrap_or_else(|e| e.into_inner());
    if !*ready {
        // xcrun can find the Metal stub even when Xcode has no compiler installed.
        if let Err(why) = compile("#include <metal_stdlib>\nkernel void probe() {}\n") {
            return Some(format!(
                "Metal probe failed ({why}). Install Xcode and run `xcodebuild -downloadComponent MetalToolchain`"
            ));
        }
        *ready = true;
    }
    None
}

/// Compiles MSL `source` into a metallib.
pub fn compile(source: &str) -> Result<Vec<u8>, String> {
    let dir = fresh_dir()?;
    let result = compile_in(&dir, source);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// A new, empty directory under the temporary directory, with a name nobody can predict.
fn fresh_dir() -> Result<PathBuf, String> {
    let temp = std::env::temp_dir();
    let mut last = String::new();
    for _ in 0..16 {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u32(std::process::id());
        let dir = temp.join(format!("redslang-metal-{:016x}", hasher.finish()));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) => last = format!("{}: {e}", dir.display()),
        }
    }
    Err(last)
}

fn compile_in(dir: &std::path::Path, source: &str) -> Result<Vec<u8>, String> {
    let input: PathBuf = dir.join("shader.metal");
    let output: PathBuf = dir.join("shader.metallib");
    std::fs::write(&input, source).map_err(|e| format!("{}: {e}", input.display()))?;
    let run = Command::new("xcrun")
        .args(arguments())
        .arg("-o")
        .arg(&output)
        .arg(&input)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("xcrun: {e}"))?;
    if !run.status.success() {
        return Err(format!(
            "xcrun metal failed: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        ));
    }
    std::fs::read(&output).map_err(|e| format!("{}: {e}", output.display()))
}
