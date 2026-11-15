use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;

const SHADER: &str = r#"
[__AttributeUsage(_AttributeTargets.Struct)]
struct DocAttribute { string text; };
[Doc("the element's edge")]
struct Params { float4 tint; };
ConstantBuffer<Params> params;
[shader("fragment")]
float4 fs_main(float4 pos : SV_Position) : SV_Target { return params.tint * pos.x; }
"#;

fn redslangc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_redslangc"))
}

fn run_with_stdin(args: &[&str], stdin: &str) -> Output {
    let mut child = redslangc()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}):\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("redslangc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn version_names_both_versions() {
    let out = redslangc().arg("--version").output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains(env!("CARGO_PKG_VERSION")) && text.contains("Slang 2026.12"),
        "{text}"
    );
}

#[test]
fn stdin_to_json_keeps_the_prototype_shape() {
    let out = run_with_stdin(&["--module", "probe"], SHADER);
    assert_eq!(out.status.code(), Some(0));
    let v = json(&out);
    assert_eq!(v["ok"], true);
    assert!(v["wgsl"].as_str().unwrap().contains("@fragment"));
    assert_eq!(v["diagnostics"], "");
    let attrs = &v["reflection"]["parameters"][0]["type"]["elementType"]["userAttribs"];
    assert_eq!(attrs[0]["arguments"][0], "the element's edge");
}

#[test]
fn several_targets_in_one_run() {
    let out = run_with_stdin(
        &[
            "-t",
            "hlsl:sm_5_0",
            "-t",
            "wgsl",
            "-t",
            "metal",
            "-t",
            "spirv",
        ],
        SHADER,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v = json(&out);
    assert!(v["hlsl"].as_str().unwrap().contains(" \"shader.slang\""));
    assert!(v["metal"].as_str().unwrap().contains("[[fragment]]"));
    assert!(
        v["spirv"].as_str().unwrap().starts_with("AwIjBw"),
        "SPIR-V magic, base64"
    );
    assert_eq!(v["diagnostics"], "");
}

#[test]
fn compile_errors_exit_1_with_structured_messages() {
    let out = run_with_stdin(
        &["--source-name", "Свет/broken.slang"],
        "[shader(\"fragment\")]\nfloat4 main() : SV_Target\n{\n    return nope;\n}\n",
    );
    assert_eq!(out.status.code(), Some(1));
    let v = json(&out);
    assert_eq!(v["ok"], false);
    assert_eq!(v["wgsl"], Value::Null);
    let first = &v["messages"][0];
    assert_eq!(first["severity"], "error");
    assert_eq!(first["file"], "Свет/broken.slang");
    assert_eq!(first["line"], 4);
    assert_eq!(first["code"], 30015);
    assert!(v["diagnostics"].as_str().unwrap().contains("nope"));
}

#[test]
fn tool_and_usage_errors_have_their_own_codes() {
    let missing = redslangc().arg("does-not-exist.slang").output().unwrap();
    assert_eq!(missing.status.code(), Some(3));
    let usage = redslangc().args(["-t", "dxil"]).output().unwrap();
    assert_eq!(usage.status.code(), Some(2));
    let profile = run_with_stdin(&["-t", "hlsl:sm_99_9"], SHADER);
    assert_eq!(profile.status.code(), Some(3));
}

#[test]
fn files_out_with_non_ascii_paths() {
    let tmp = TempDir::new("files");
    let dir = tmp.0.join("Шейдеры");
    std::fs::create_dir_all(dir.join("modules")).unwrap();
    std::fs::write(
        dir.join("modules").join("helpers.slang"),
        "module helpers; public float4 twice(float4 x) { return x * 2; }",
    )
    .unwrap();
    let input = dir.join("эффект.slang");
    std::fs::write(
        &input,
        "import helpers;\n[shader(\"fragment\")] float4 main() : SV_Target { return twice(float4(1)); }\n",
    )
    .unwrap();

    let out_dir = dir.join("выход");
    let reflection = dir.join("reflection.json");
    let out = redslangc()
        .arg(&input)
        .args(["-t", "wgsl", "-t", "hlsl", "-I"])
        .arg(dir.join("modules"))
        .args([
            "--module",
            "effect",
            "--source-name",
            "effects/эффект.slang",
            "--out-dir",
        ])
        .arg(&out_dir)
        .arg("--reflection")
        .arg(&reflection)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty());
    let hlsl = std::fs::read_to_string(out_dir.join("effect.hlsl")).unwrap();
    assert!(hlsl.contains("#line 2 \"effects/эффект.slang\""), "{hlsl}");
    assert!(
        std::fs::read_to_string(out_dir.join("effect.wgsl"))
            .unwrap()
            .contains("@fragment")
    );
    let reflection: Value = serde_json::from_slice(&std::fs::read(&reflection).unwrap()).unwrap();
    assert!(reflection["entryPoints"].is_array());

    let single = dir.join("single.metal");
    let out = redslangc()
        .arg(&input)
        .args(["-t", "metal", "-I"])
        .arg(dir.join("modules"))
        .arg("-o")
        .arg(&single)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        std::fs::read_to_string(&single)
            .unwrap()
            .contains("[[fragment]]")
    );

    let both = redslangc()
        .arg(&input)
        .args(["-t", "wgsl", "-t", "hlsl", "-o", "x"])
        .output()
        .unwrap();
    assert_eq!(both.status.code(), Some(3));
}

#[test]
fn concurrent_processes_write_their_own_outputs() {
    let tmp = TempDir::new("parallel");
    let children: Vec<_> = (0..8)
        .map(|i| {
            let source = format!(
                "[shader(\"fragment\")] float4 main() : SV_Target {{ return float4({i}.5); }}\n"
            );
            let path = tmp.0.join(format!("s{i}.slang"));
            std::fs::write(&path, source).unwrap();
            redslangc()
                .arg(&path)
                .args(["-t", "wgsl", "-t", "hlsl", "--out-dir"])
                .arg(&tmp.0)
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in children {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    for i in 0..8 {
        let read = |ext: &str| std::fs::read_to_string(tmp.0.join(format!("s{i}.{ext}"))).unwrap();
        assert!(read("wgsl").contains(&format!("{i}.5")));
        assert!(read("hlsl").contains(&format!("{i}.5")));
    }
}

#[test]
fn json_mode_on_a_file_uses_its_path_and_stem() {
    let tmp = TempDir::new("stem");
    let path: &Path = &tmp.0.join("my-effect.slang");
    std::fs::write(path, SHADER).unwrap();
    let out = redslangc().arg(path).args(["-t", "hlsl"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let v = json(&out);
    let hlsl = v["hlsl"].as_str().unwrap();
    assert!(hlsl.contains("my-effect.slang\""), "{hlsl}");
}
