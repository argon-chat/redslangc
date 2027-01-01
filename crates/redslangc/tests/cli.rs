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
    pipe(redslangc().args(args), stdin)
}

fn pipe(command: &mut Command, stdin: &str) -> Output {
    let mut child = command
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
        text.contains(env!("CARGO_PKG_VERSION")) && text.contains("Slang 2026.23.1"),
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
fn cpp_is_text_in_requests_and_files() {
    let source = r#"[shader("compute")][numthreads(1,1,1)] void main() {}"#;
    let request = serde_json::json!({"source": source, "target": ["cpp"]});
    let out = run_with_stdin(&["--request", "-"], &request.to_string());
    let result = json(&out);
    assert_eq!(result["ok"], true, "{result}");
    let entry = &result["reflections"]["cpp"]["cpp"]["entryPoints"][0];
    assert_eq!(entry["symbol"], "redslang_v1_dispatch_main");
    let dir = TempDir::new("cpp");
    let file = run_with_stdin(&["-t", "cpp", "--out-dir", dir.0.to_str().unwrap()], source);
    assert!(file.status.success());
    assert_eq!(
        std::fs::read_to_string(dir.0.join("shader.cpp")).unwrap(),
        result["cpp"].as_str().unwrap()
    );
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
    assert_eq!(v["reflection"], v["reflections"]["hlsl"]);
    for target in ["hlsl", "wgsl", "metal", "spirv"] {
        assert!(
            v["reflections"][target]["entryPoints"].is_array(),
            "{target}"
        );
    }
    assert_ne!(
        v["reflections"]["hlsl"]["parameters"][0]["binding"]["kind"],
        v["reflections"]["wgsl"]["parameters"][0]["binding"]["kind"]
    );
    assert!(
        v["spirv"].as_str().unwrap().starts_with("AwIjBw"),
        "SPIR-V magic, base64"
    );
    assert_eq!(v["diagnostics"], "");
}

#[test]
fn direct_targets_work_as_a_request_without_a_source_target() {
    if let Err(message) = redslang::dxc::Dxc::load() {
        let required = std::env::var("REDSLANG_REQUIRE_BACKENDS")
            .is_ok_and(|list| list.split(',').any(|b| b.trim() == "dxc"));
        assert!(!required, "{message}");
        return;
    }
    let mut targets = vec!["dxil"];
    if cfg!(windows) {
        targets.push("dxbc");
    }
    let request = serde_json::json!({
        "target": targets,
        "source": SHADER,
        "entry": ["fs_main"],
    })
    .to_string();
    let out = run_with_stdin(&["--request", "-"], &request);
    let v = json(&out);
    assert_eq!(v["ok"], true, "{v}");
    assert!(v.get("hlsl").is_none());
    for target in targets {
        assert!(v[target].as_str().unwrap().starts_with("RFhCQ"));
        assert_eq!(
            v["reflections"][target]["entryPoints"][0]["name"],
            "fs_main"
        );
    }
}

#[test]
fn glsl_levels_come_from_the_request_target() {
    let request = serde_json::json!({ "target": ["glsl:es300"], "source": SHADER }).to_string();
    let v = json(&run_with_stdin(&["--request", "-"], &request));
    assert_eq!(v["ok"], true, "{v}");
    assert!(v["glsl"].as_str().unwrap().starts_with("#version 300 es\n"));
    assert_eq!(v["reflections"]["glsl"]["glsl"]["version"], "300 es");

    for profile in ["glsl:es100", "glsl:glsl_330"] {
        let request = serde_json::json!({ "target": [profile], "source": SHADER }).to_string();
        let out = run_with_stdin(&["--request", "-"], &request);
        assert_eq!(out.status.code(), Some(2), "{profile}");
    }
}

#[test]
fn disabling_reflection_hides_both_json_forms() {
    let out = run_with_stdin(&["--no-reflection", "-t", "hlsl", "-t", "metal"], SHADER);
    let v = json(&out);
    assert_eq!(v["ok"], true);
    assert!(v["reflection"].is_null());
    assert!(v["reflections"].is_null());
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
    let usage = redslangc().args(["-t", "unknown"]).output().unwrap();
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
    let reflections = dir.join("reflections.json");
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
        .arg("--reflections")
        .arg(&reflections)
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
    let all: Value = serde_json::from_slice(&std::fs::read(&reflections).unwrap()).unwrap();
    assert_eq!(all["wgsl"], reflection);
    assert!(all["hlsl"]["entryPoints"].is_array());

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
    assert_eq!(both.status.code(), Some(2));
}

const EFFECT: &str = "import sk;\n#include \"shared/consts.h\"\n[shader(\"fragment\")]\nfloat4 main() : SV_Target { return tint(float4(SCALE)); }\n";

/// A prelude and a header under file names that no `import` or `#include` would find.
fn memory_inputs(dir: &Path) -> (PathBuf, PathBuf) {
    let lib = dir.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let prelude = lib.join("prelude-v2.slang");
    std::fs::write(
        &prelude,
        "module sk;\npublic float4 tint(float4 c) { return c * 0.25; }\n",
    )
    .unwrap();
    let header = lib.join("consts.txt");
    std::fs::write(&header, "#define SCALE 3.0\n").unwrap();
    (prelude, header)
}

#[test]
fn imports_and_files_come_from_memory_under_their_names() {
    let tmp = TempDir::new("memory");
    let (prelude, header) = memory_inputs(&tmp.0);
    let compile = || {
        let mut command = redslangc();
        command
            .current_dir(&tmp.0)
            .args(["-t", "hlsl", "--source-name", "effects/glow.slang"])
            .arg("--import")
            .arg(format!("sk={}", prelude.display()))
            .arg("--file")
            .arg(format!("shared/consts.h={}", header.display()));
        pipe(&mut command, EFFECT)
    };

    let out = compile();
    assert_eq!(out.status.code(), Some(0), "{}", json(&out)["diagnostics"]);
    let hlsl = json(&out)["hlsl"].as_str().unwrap().to_owned();
    assert!(hlsl.contains("#line 2 \"sk.slang\""), "{hlsl}");
    assert!(hlsl.contains("0.25") && hlsl.contains("3.0"), "{hlsl}");

    std::fs::write(
        &prelude,
        "module sk;\npublic float4 tint(float4 c) { return nope; }\n",
    )
    .unwrap();
    let out = compile();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(json(&out)["messages"][0]["file"], "sk.slang");
}

#[test]
fn a_json_request_matches_the_flag_form() {
    let tmp = TempDir::new("request");
    let (prelude, header) = memory_inputs(&tmp.0);
    let flags = run_with_stdin(
        &[
            "-t",
            "hlsl:sm_5_0",
            "-t",
            "wgsl",
            "--module",
            "glow",
            "--source-name",
            "effects/glow.slang",
            "--import",
            &format!("sk={}", prelude.display()),
            "--file",
            &format!("shared/consts.h={}", header.display()),
            "-e",
            "main",
            "-D",
            "UNUSED=1",
            "--matrix-layout",
            "column-major",
        ],
        EFFECT,
    );
    assert_eq!(
        flags.status.code(),
        Some(0),
        "{}",
        json(&flags)["diagnostics"]
    );

    let request = serde_json::json!({
        "source": EFFECT,
        "source-name": "effects/glow.slang",
        "module": "glow",
        "import": { "sk": std::fs::read_to_string(&prelude).unwrap() },
        "file": { "shared/consts.h": std::fs::read_to_string(&header).unwrap() },
        "target": ["hlsl:sm_5_0", "wgsl"],
        "entry": ["main"],
        "define": ["UNUSED=1"],
        "matrix-layout": "column-major",
    });
    let piped = run_with_stdin(&["--request", "-"], &request.to_string());
    assert_eq!(
        piped.status.code(),
        Some(0),
        "{}",
        json(&piped)["diagnostics"]
    );
    assert_eq!(json(&piped), json(&flags));

    let typo = run_with_stdin(
        &["--request", "-"],
        r#"{"source": "", "targets": ["wgsl"]}"#,
    );
    assert_eq!(typo.status.code(), Some(2));
}

#[test]
fn wgsl_reflection_reads_the_wgsl_target() {
    let request = serde_json::json!({
        "source": SHADER, "target": ["wgsl"], "wgsl-reflection": true,
    });
    let piped = run_with_stdin(&["--request", "-"], &request.to_string());
    assert_eq!(
        piped.status.code(),
        Some(0),
        "{}",
        json(&piped)["diagnostics"]
    );
    let flags = run_with_stdin(&["-t", "wgsl", "--wgsl-reflection"], SHADER);
    assert_eq!(json(&piped), json(&flags));

    let r = &json(&piped)["wgsl-reflection"];
    assert_eq!(r["ok"], true);
    let global = &r["globals"][0];
    assert_eq!(
        (&global["space"], &global["group"], &global["size"]),
        (&"uniform".into(), &0.into(), &16.into())
    );
    let entry = &r["entry-points"][0];
    assert_eq!(entry["stage"], "fragment");
    assert_eq!(
        entry["inputs"][0],
        serde_json::json!({"builtin": "position", "type": "vec4<f32>"})
    );
    assert_eq!(
        entry["bindings"],
        serde_json::json!([{"group": 0, "binding": 0}])
    );

    let without = run_with_stdin(&["-t", "wgsl"], SHADER);
    assert!(json(&without).get("wgsl-reflection").is_none());
}

#[test]
fn json_only_request_keys_refuse_file_output() {
    let dir = TempDir::new("json-only");
    let out = dir.0.join("shader.wgsl");
    for key in ["wgsl-reflection", "declarations"] {
        let request = serde_json::json!({ "source": SHADER, "target": ["wgsl"], key: true });
        let refused = run_with_stdin(
            &["--request", "-", "-o", out.to_str().unwrap()],
            &request.to_string(),
        );
        assert_eq!(refused.status.code(), Some(2), "{key}");
    }
    let request = serde_json::json!({ "source": SHADER, "target": ["wgsl"], "interface": ["I"] });
    let refused = run_with_stdin(&["--request", "-"], &request.to_string());
    assert_eq!(refused.status.code(), Some(2));
    assert!(!out.exists());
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

const BLOCKS: &str = r#"
struct V { float4 pos : SV_Position; float2 uv : TEXCOORD0; float4 tint : COLOR0; };
struct Material { float4 tint; };
ParameterBlock<Material> material;
Texture2D albedo;
SamplerState samp;
[shader("vertex")] V vs(float2 p : POSITION) {
    V o; o.pos = float4(p, 0, 1); o.uv = p; o.tint = material.tint; return o;
}
[shader("fragment")] float4 fs(V i) : SV_Target { return albedo.Sample(samp, i.uv) * i.tint; }
[shader("fragment")] float4 fs_flat(V i) : SV_Target { return i.tint; }
"#;

fn blocks_layout() -> Value {
    serde_json::json!({
        "label": "blocks",
        "bindGroupLayouts": [
            {"label": "material", "entries": [
                {"binding": 1, "visibility": 2, "sampler": {"type": "filtering"}},
                {"binding": 0, "visibility": 2, "texture": {
                    "sampleType": "float", "viewDimension": "2d", "multisampled": false,
                }},
            ]},
            {"entries": [{"binding": 0, "visibility": 1, "buffer": {
                "type": "uniform", "hasDynamicOffset": false, "minBindingSize": 16,
            }}]},
        ],
    })
}

fn codegen(request: &Value, args: &[&str]) -> (Output, Value) {
    let out = run_with_stdin(&[&["--request", "-"], args].concat(), &request.to_string());
    let v = if out.status.code() == Some(2) {
        Value::Null
    } else {
        json(&out)
    };
    (out, v)
}

#[test]
fn codegen_builds_blobs_per_entry_point() {
    let request = serde_json::json!({
        "source": BLOCKS,
        "codegen": {
            "layout": blocks_layout(),
            "vertex": {"vs": {
                "fragments": ["fs", "fs_flat"],
                "depth-only": true,
                "metal": [{"buffers": [{"arrayStride": 8, "attributes": [
                    {"format": "float32x2", "offset": 0, "shaderLocation": 0},
                ]}]}],
            }},
        },
    });
    let (out, v) = codegen(&request, &[]);
    assert_eq!(out.status.code(), Some(0), "{v}");
    assert!(v["wgsl"].as_str().unwrap().contains("@vertex"));
    let codegen = &v["codegen"];
    assert_eq!(codegen["ok"], true);
    assert_eq!(
        codegen["layout"]["bindGroupLayouts"][0]["entries"][0]["binding"],
        0
    );
    let names: Vec<&str> = codegen["entry-points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["vs", "fs", "fs_flat"]);
    let vs = &codegen["entry-points"][0];
    assert_eq!(vs["spirv"][0]["function"], "vs");
    assert!(
        vs["spirv"][0]["code"]
            .as_str()
            .unwrap()
            .starts_with("AwIjBw")
    );
    if codegen["unavailable"].get("dxil").is_none() {
        let keys: Vec<&Value> = vs["dxil"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| &b["fragment-inputs"])
            .collect();
        assert_eq!(keys.len(), 2);
        assert_ne!(keys[0], keys[1]);
        assert!(vs["dxil"][0]["code"].as_str().unwrap().starts_with("RFhCQ"));
    }
    if codegen["unavailable"].get("metallib").is_none() {
        assert_eq!(vs["metallib"][0]["buffers"][0]["arrayStride"], 8);
    }
}

#[test]
fn codegen_echoes_the_layout_and_its_hash() {
    let run = |layout: Value| {
        let request = serde_json::json!({"source": BLOCKS, "codegen": {
            "layout": layout, "backends": ["spirv"],
        }});
        let (out, v) = codegen(&request, &[]);
        assert_eq!(out.status.code(), Some(0), "{v}");
        v["codegen"].clone()
    };
    let given = run(blocks_layout());
    let mut reordered = blocks_layout();
    reordered["bindGroupLayouts"][0]["entries"]
        .as_array_mut()
        .unwrap()
        .reverse();
    let reordered = run(reordered);
    assert_eq!(given["layout"], reordered["layout"]);
    assert_eq!(given["layout-hash"], reordered["layout-hash"]);
    let mut grown = blocks_layout();
    grown["bindGroupLayouts"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!(null));
    grown["bindGroupLayouts"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"entries": [
            {"binding": 0, "visibility": 1, "buffer": {"type": "uniform"}},
        ]}));
    let grown = run(grown);
    assert_eq!(grown["layout"]["bindGroupLayouts"][2], Value::Null);
    assert_ne!(given["layout-hash"], grown["layout-hash"]);
}

#[test]
fn codegen_takes_wgsl_without_a_source() {
    let request = serde_json::json!({
        "codegen": {
            "wgsl": "@group(0) @binding(3) var<storage, read_write> data: array<u32, 4>;
                     @compute @workgroup_size(4) fn main(@builtin(local_invocation_index) i: u32) {
                         data[i] = i;
                     }",
            "layout": {"bindGroupLayouts": [{"entries": [
                {"binding": 3, "visibility": 4, "buffer": {"type": "storage"}},
            ]}]},
            "backends": ["spirv"],
        },
    });
    let (out, v) = codegen(&request, &[]);
    assert_eq!(out.status.code(), Some(0), "{v}");
    assert!(v.get("wgsl").is_none());
    let main = &v["codegen"]["entry-points"][0];
    assert_eq!(main["workgroup-size"], serde_json::json!([4, 1, 1]));
    assert_eq!(main["spirv"].as_array().unwrap().len(), 1);
    assert!(main.get("dxil").is_none());

    let mut interfaces = request.clone();
    interfaces["interface"] = serde_json::json!(["I"]);
    let (out, _) = codegen(&interfaces, &[]);
    assert_eq!(out.status.code(), Some(2), "interface needs declarations");
}

#[test]
fn codegen_fails_on_a_layout_without_a_used_binding() {
    let mut layout = blocks_layout();
    layout["bindGroupLayouts"][1] = Value::Null;
    let request = serde_json::json!({"source": BLOCKS, "codegen": {"layout": layout}});
    let (out, v) = codegen(&request, &[]);
    assert_eq!(out.status.code(), Some(1), "{v}");
    assert_eq!(v["ok"], false);
    assert_eq!(v["codegen"]["ok"], false);
    assert!(v["codegen"]["error"].is_string());
}

#[test]
fn malformed_codegen_requests_are_usage_errors() {
    let with = |change: &dyn Fn(&mut Value)| {
        let mut request = serde_json::json!({"source": BLOCKS, "codegen": {
            "layout": blocks_layout(),
        }});
        change(&mut request["codegen"]);
        codegen(&request, &[]).0.status.code()
    };
    assert_eq!(with(&|_| {}), Some(0));
    assert_eq!(
        with(
            &|c| c["layout"]["bindGroupLayouts"][1]["entries"][0]["buffer"]["hasDynamicOffsets"] =
                true.into()
        ),
        Some(2)
    );
    assert_eq!(with(&|c| c["layout"]["immediatesize"] = 16.into()), Some(2));
    assert_eq!(with(&|c| c["shader-model"] = "5.0".into()), Some(2));
    assert_eq!(
        with(&|c| c["entry-points"] = serde_json::json!(["nowhere"])),
        Some(2)
    );
    assert_eq!(
        with(&|c| c["vertex"] = serde_json::json!({"fs": {"depth-only": true}})),
        Some(2)
    );
    assert_eq!(
        with(
            &|c| c["vertex"] = serde_json::json!({"vs": {"metal": [{"buffers": [
                {"arrayStride": 8, "attributes": [
                    {"format": "vec2", "offset": 0, "shaderLocation": 0},
                ]},
            ]}]}})
        ),
        Some(2)
    );
}

#[test]
fn dxc_comes_from_beside_the_program_or_where_it_is_named() {
    let request = serde_json::json!({"source": BLOCKS, "codegen": {
        "layout": blocks_layout(), "backends": ["dxil"],
    }});
    let missing = std::env::temp_dir().join("redslangc-no-dxcompiler-here");
    let dxil = |out: Output| {
        let v = json(&out);
        assert_eq!(out.status.code(), Some(0), "{v}");
        let available = v["codegen"]["unavailable"].get("dxil").is_none();
        let blobs = v["codegen"]["entry-points"][0]["dxil"]
            .as_array()
            .unwrap()
            .len();
        (available, blobs)
    };
    let named = dxil(run_with_stdin(
        &["--request", "-", "--dxc", missing.to_str().unwrap()],
        &request.to_string(),
    ));
    assert_eq!(named, (false, 0));
    let from_env = dxil(pipe(
        redslangc()
            .args(["--request", "-"])
            .env("REDSLANG_DXC", &missing),
        &request.to_string(),
    ));
    assert_eq!(from_env, (false, 0));

    let (_, default) = codegen(&request, &[]);
    if default["codegen"]["unavailable"].get("dxil").is_some() {
        return;
    }
    let real = redslang_dxc();
    let given = dxil(run_with_stdin(
        &["--request", "-", "--dxc", real.to_str().unwrap()],
        &request.to_string(),
    ));
    assert!(given.0 && given.1 > 0, "{given:?}");
}

#[test]
fn dxil_facts_name_the_shader_model_and_compiler_the_blobs_were_built_with() {
    let facts = |model: &str| {
        let request = serde_json::json!({"source": BLOCKS, "codegen": {
            "layout": blocks_layout(), "backends": ["dxil"], "shader-model": model,
        }});
        let (out, v) = codegen(&request, &[]);
        assert_eq!(out.status.code(), Some(0), "{v}");
        let built = v["codegen"]["unavailable"].get("dxil").is_none();
        (built, v["codegen"]["targets"]["dxil"].clone())
    };
    let (built, dxc) = facts("6.5");
    assert_eq!(dxc["shader-model"], "6.5");
    assert!(dxc["arguments"].is_array() && dxc.get("fxc-flags").is_none());
    if built {
        assert!(dxc["dxc"].is_string());
    }
    let (built, fxc) = facts("5.1");
    assert_eq!(built, cfg!(windows));
    assert_eq!(fxc["shader-model"], "5.1");
    assert!(fxc["fxc-flags"].is_array() && fxc.get("arguments").is_none());
}

/// The dxcompiler the library finds on its own in a debug build.
fn redslang_dxc() -> PathBuf {
    redslang::codegen::Dxc::search_paths()
        .into_iter()
        .find(|p| p.is_file())
        .unwrap()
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

#[test]
fn duplicate_declared_modules_fail_before_linking() {
    let dir = TempDir::new("duplicate");
    let a = "module one; public struct S { int x; };";
    let b = "module one; public struct S { float y; };";
    std::fs::write(dir.0.join("a.slang"), a).unwrap();
    std::fs::write(dir.0.join("b.slang"), b).unwrap();
    for request in [
        serde_json::json!({"source":"import a; import b;", "import":{"a":a,"b":b}}),
        serde_json::json!({"source":"import a; import b;", "include":[dir.0]}),
    ] {
        let out = run_with_stdin(&["--request", "-"], &request.to_string());
        assert_eq!(out.status.code(), Some(1));
        let v = json(&out);
        let message = v["messages"][0]["message"].as_str().unwrap();
        assert!(
            ["one", "a.slang", "b.slang"]
                .iter()
                .all(|s| message.contains(s)),
            "{v}"
        );
    }
    let request = serde_json::json!({"source":"import a.common; import b.common;",
        "import":{"a.common":"public float x;", "b.common":"public float y;"}});
    let out = run_with_stdin(&["--request", "-"], &request.to_string());
    assert!(out.status.success(), "{}", json(&out));
}

fn server() -> std::process::Child {
    redslangc()
        .arg("--serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn send(child: &mut std::process::Child, bytes: &[u8]) -> Value {
    use std::io::Read;
    let input = child.stdin.as_mut().unwrap();
    input
        .write_all(&(bytes.len() as u32).to_le_bytes())
        .unwrap();
    input.write_all(bytes).unwrap();
    let output = child.stdout.as_mut().unwrap();
    let mut length = [0; 4];
    output.read_exact(&mut length).unwrap();
    let mut buf = vec![0; u32::from_le_bytes(length) as usize];
    output.read_exact(&mut buf).unwrap();
    serde_json::from_slice(&buf).unwrap()
}

fn request(child: &mut std::process::Child, value: &Value) -> Value {
    send(child, &serde_json::to_vec(value).unwrap())
}

#[test]
fn standard_math_from_stdin_request_and_server() {
    let source = r#"import default.math;
        [shader("fragment")] float4 main(float4 x : SV_Position) : SV_Target {
            return fast_asin(x) + atan2(x, x.yxwz);
        }"#;
    let input = serde_json::json!({"source":source,"target":["wgsl"]});
    let cli = json(&run_with_stdin(&["-t", "wgsl"], source));
    let piped = json(&run_with_stdin(&["--request", "-"], &input.to_string()));
    let mut child = server();
    let first = request(&mut child, &input);
    let second = request(&mut child, &input);
    for output in [&cli, &piped, &first, &second] {
        assert_eq!(output["ok"], true, "{output}");
        assert_eq!(
            output["dependencies"],
            serde_json::json!([{"name":"default/math.slang","path":null}])
        );
        assert_eq!(output["wgsl"], cli["wgsl"]);
    }
    assert_eq!(first["cache"]["state"], "miss");
    assert_eq!(second["cache"]["state"], "hit");
    assert!(child.wait_with_output().unwrap().status.success());
}

#[test]
fn serve_isolates_requests_and_recovers_from_bad_frames() {
    let mut child = server();
    let source = format!("// 🍀 {{}}\n{SHADER}");
    let good =
        serde_json::json!({"source":source,"dxc":"elsewhere","file":{"unused":"\u{4}\0\0\0"}});
    let first = request(&mut child, &good);
    assert_eq!(first["ok"], true, "{first}");
    for bad in [&[4, 0, 0, 0, b'{', b'}'][..], b"", b"{}", b"\xff"] {
        assert_eq!(send(&mut child, bad)["error"]["code"], 2);
    }
    let invalid = serde_json::json!({"source":SHADER,"target":["hlsl:nonexistent"]});
    assert_eq!(request(&mut child, &invalid)["error"]["code"], 3);
    let broken = request(&mut child, &serde_json::json!({"source":"bad !!!"}));
    assert_eq!(broken["ok"], false);
    assert!(broken["messages"].is_array());
    assert_eq!(request(&mut child, &good), first);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
}

#[test]
fn serve_rejects_truncated_headers_and_bodies() {
    for truncated in [&[5, 0][..], &[5, 0, 0, 0, b'{']] {
        let mut child = server();
        child.stdin.take().unwrap().write_all(truncated).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn empty_and_deep_sources_have_locations_and_leave_server_usable() {
    let mut child = server();
    let nested = |n| {
        format!(
            "float f() {{\nreturn {}1{}; }}",
            "(".repeat(n),
            ")".repeat(n)
        )
    };
    let chain = |n| format!("float f() {{\nreturn {}1; }}", "1+".repeat(n));
    for source in [String::new(), nested(10000), chain(10000)] {
        let v = request(&mut child, &serde_json::json!({"source":source}));
        assert_eq!(v["ok"], false);
        let d = &v["messages"][0];
        assert_eq!(d["file"], "shader.slang");
        assert!(d["line"].is_number() && d["column"].is_number());
    }
    let bad = request(
        &mut child,
        &serde_json::json!({"source":"import x;", "import":{"x":nested(10000)}}),
    );
    assert_eq!(bad["messages"][0]["file"], "x.slang");
    for source in [
        nested(1000),
        chain(1000),
        format!("/* {} */\n{SHADER}", "(".repeat(10000)),
    ] {
        let v = request(&mut child, &serde_json::json!({"source":source}));
        assert_eq!(v["ok"], true, "{v}");
    }
    assert!(child.wait_with_output().unwrap().status.success());
}

#[test]
fn files_and_probes_cover_imports_and_both_include_kinds() {
    use serde_json::json;
    let dir = TempDir::new("dependencies");
    let file = dir.0.join("disk.slang");
    std::fs::write(&file, "module disk; public float gain(){return 1;}").unwrap();
    let mut child = server();
    let input = json!({
        "source":"module root; __include \"part.slang\";\n#include \"config.h\"\nimport disk; import m;",
        "include":[dir.0.join("first"),dir.0],
        "file":{"part.slang":"implementing root;", "config.h":"#define K 2", "unused.h":"bad"},
        "import":{"m":"module m;"}
    });
    let v = request(&mut child, &input);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(
        v["dependencies"],
        json!([
            {"name":"config.h","path":null},{"name":"disk.slang","path":file},
            {"name":"m.slang","path":null},{"name":"part.slang","path":null}
        ])
    );
    assert_eq!(v["missing"], json!([]));
    let probes = v["probed"].as_array().unwrap();
    assert!(probes.contains(&json!(dir.0.join("first").join("disk.slang"))));
    assert!(probes.iter().all(|p| {
        let path = p.as_str().unwrap();
        Path::new(path).is_absolute() && !path.ends_with(".slang-module")
    }));
    for (directive, kind, name) in [
        ("import foo.bar;", "import", "foo/bar.slang"),
        ("__include \"missing.slang\";", "__include", "missing.slang"),
        ("#include \"missing.h\"", "#include", "missing.h"),
    ] {
        let v = request(
            &mut child,
            &json!({"source":"import m;","import":{"m":format!("module m;\n{directive}")}}),
        );
        assert_eq!(v["ok"], false);
        assert_eq!(v["dependencies"], json!([{"name":"m.slang","path":null}]));
        assert_eq!(
            v["missing"],
            json!([{"name":name,"kind":kind,"file":"m.slang","line":2}]),
            "{v}"
        );
        assert!(!v["probed"].as_array().unwrap().is_empty());
    }
    assert!(child.wait_with_output().unwrap().status.success());
}

#[cfg(target_os = "macos")]
#[test]
fn metal_probe_retries_after_failure_and_remembers_success() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("metal");
    let fake = dir.0.join("xcrun");
    std::fs::write(
        &fake,
        r#"#!/bin/sh
echo x >> "$LOG"
[ -f "$READY" ] || exit 1
while [ "$1" != "-o" ]; do shift; done
echo library > "$2"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let log = dir.0.join("calls");
    let ready = dir.0.join("ready");
    let mut child = redslangc()
        .arg("--serve")
        .env("PATH", &dir.0)
        .env("LOG", &log)
        .env("READY", &ready)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = serde_json::json!({"codegen":{
        "backends":["metallib"],
        "wgsl":"@compute @workgroup_size(1) fn a() {} @compute @workgroup_size(1) fn b() {}"
    }});
    let bad = request(&mut child, &input);
    let missing = &bad["codegen"]["unavailable"]["metallib"];
    assert!(
        missing.as_str().unwrap().contains("MetalToolchain"),
        "{bad}"
    );
    for entry in bad["codegen"]["entry-points"].as_array().unwrap() {
        assert!(entry["no-blob"].as_array().unwrap().is_empty());
    }
    let count = || std::fs::read_to_string(&log).unwrap().lines().count();
    assert_eq!(count(), 1);
    std::fs::write(&ready, "").unwrap();
    let good = request(&mut child, &input);
    assert!(
        good["codegen"]["unavailable"]["metallib"].is_null(),
        "{good}"
    );
    assert_eq!(count(), 4);
    std::fs::remove_file(ready).unwrap();
    let individual = request(&mut child, &input);
    assert!(individual["codegen"]["unavailable"]["metallib"].is_null());
    for entry in individual["codegen"]["entry-points"].as_array().unwrap() {
        assert_eq!(entry["no-blob"].as_array().unwrap().len(), 1);
    }
    assert_eq!(count(), 6);
    assert!(child.wait_with_output().unwrap().status.success());
}

#[test]
fn wgsl_interlocked_points_to_the_atomic_operation() {
    for (op, method) in [("InterlockedAdd", ".add()"), ("InterlockedMax", ".max()")] {
        let source = format!(
            "RWStructuredBuffer<uint> b;\n[shader(\"compute\")][numthreads(1,1,1)] void main(){{\n  {op}(b[0],1);\n}}"
        );
        let v = json(&run_with_stdin(&["-t", "wgsl"], &source));
        let m = &v["messages"][0];
        assert_eq!(m["code"], 36107, "{v}");
        assert_eq!(m["file"], "shader.slang");
        assert_eq!(m["line"], 3);
        assert_eq!(m["column"], 3);
        let message = m["message"].as_str().unwrap();
        for part in [
            op,
            method,
            "RWStructuredBuffer<Atomic<uint>>",
            "groupshared Atomic<uint>",
        ] {
            assert!(message.contains(part), "{m}");
        }
        assert_ne!(v["messages"][1]["severity"], "note");
    }
}

#[test]
fn dynamic_dispatch_uses_declared_module_prefix_and_reports_the_call() {
    let source = r#"import foo;
[shader("fragment")] float4 main(float4 pos:SV_Position):SV_Target {return run(pos.x > 0);}"#;
    let module = r#"module "app.impl";
interface IModel { float eval(); }
struct A : IModel { float eval() { return 1; } }
struct B : IModel { float eval() { return 2; } }
IModel pick(bool b) { if (b) return A(); return B(); }
public float run(bool b) { return pick(b).eval(); }"#;
    let mut child = server();
    let mut input = serde_json::json!({"source":source,"import":{"foo":module}});
    let off = request(&mut child, &input);
    assert_eq!(off["ok"], true);
    assert_eq!(off["messages"], serde_json::json!([]));
    input["dynamic-dispatch"] = "warn".into();
    let warn = request(&mut child, &input);
    assert_eq!(warn["ok"], true);
    assert_eq!(warn["wgsl"], off["wgsl"]);
    let site = &warn["messages"][0];
    assert_eq!(site["severity"], "warning", "{warn}");
    assert_eq!(site["file"], "foo.slang");
    assert_eq!(site["line"], 6);
    assert!(site["column"].as_u64().unwrap() > 0);
    input["dynamic-dispatch"] = "error".into();
    input["dynamic-dispatch-prefix"] = serde_json::json!(["else.", "app."]);
    let error = request(&mut child, &input);
    assert_eq!(error["ok"], false);
    assert_eq!(error["messages"][0]["severity"], "error");
    input["dynamic-dispatch-prefix"] = serde_json::json!(["else."]);
    let filtered = request(&mut child, &input);
    assert_eq!(filtered["wgsl"], off["wgsl"]);
    assert_eq!(filtered["messages"], off["messages"]);
    assert!(child.wait_with_output().unwrap().status.success());
    let direct = r#"interface IModel { float eval(); }
struct A : IModel { float eval() { return 1; } }
struct B : IModel { float eval() { return 2; } }
IModel pick(bool b) { if (b) return A(); return B(); }
[shader("fragment")] float4 main(float4 pos:SV_Position):SV_Target {return pick(pos.x > 0).eval();}"#;
    let out = run_with_stdin(
        &[
            "--dynamic-dispatch",
            "error",
            "--dynamic-dispatch-prefix",
            "shader",
        ],
        direct,
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(json(&out)["messages"][0]["code"], 50102);
    let generic = direct
        .replace("eval()", "eval<T>(T x)")
        .replace(".eval<T>(T x)", ".eval<float>(1.0)");
    let included = serde_json::json!({
        "source":"module root; __include \"part.slang\";",
        "file":{"part.slang":format!("implementing root;\n{generic}")},
        "dynamic-dispatch":"error", "dynamic-dispatch-prefix":["root"]
    });
    let out = run_with_stdin(&["--request", "-"], &included.to_string());
    let v = json(&out);
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["messages"][0]["code"], 50103);
    assert_eq!(v["messages"][0]["file"], "part.slang");
}

fn cold_and_warm(child: &mut std::process::Child, input: &Value) -> Value {
    let cold = json(&run_with_stdin(&["--request", "-"], &input.to_string()));
    for _ in 0..2 {
        let mut warm = request(child, input);
        let cache = warm.as_object_mut().unwrap().remove("cache").unwrap();
        assert_eq!(cache["state"] == "skipped", cache["reason"].is_string());
        assert_eq!(warm, cold);
    }
    cold
}

#[test]
fn cli_forwards_deep_declarations() {
    #[derive(serde::Deserialize)]
    struct Response<'a> {
        #[serde(borrow)]
        declarations: &'a serde_json::value::RawValue,
    }
    let source = format!(
        "{}struct Leaf {{}};{}\n{SHADER}",
        "namespace N {".repeat(110),
        "}".repeat(110)
    );
    let output = run_with_stdin(&["-t", "wgsl", "--declarations"], &source);
    assert!(output.status.success());
    let response: Response<'_> = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        response
            .declarations
            .get()
            .contains(&format!("{}Leaf", "N.".repeat(110)))
    );
}

#[test]
fn server_joins_cached_and_fresh_definition_graphs() {
    use serde_json::json;
    let mut child = server();
    let mut input = json!({
        "source":"import tones;\nfloat evaluate(float x = 2.0) { return adjust(x); }",
        "import":{"tones":"module tones;\n/// Apply gain.\npublic float adjust(float x){return 3*x;}"},
        "declarations":true,
        "target":["wgsl"]
    });
    let mut compile = |input: &Value| {
        let response = cold_and_warm(&mut child, input);
        assert_eq!(response["ok"], true, "{response}");
        let modules = response["declarations"]["modules"].as_array().unwrap();
        let find =
            |name| modules.iter().find(|m| m["name"] == name).unwrap()["declarations"][0].clone();
        let eval = find("shader");
        let adjust = find("tones");
        assert_eq!(eval["references"], json!([adjust["id"]]));
        assert!(adjust["documentation"].is_string());
        assert_eq!(eval["returnType"]["fullName"], "float");
        assert_eq!(eval["children"][0]["defaultExpression"], "2.0");
        eval["fingerprint"].clone()
    };
    let original = compile(&input);
    input["import"]["tones"] =
        "module tones;\n/// Apply gain.\npublic float adjust(float x){return 4*x;}".into();
    assert_ne!(original, compile(&input));
    assert!(child.wait_with_output().unwrap().status.success());
}

#[test]
fn cached_imports_track_transitive_files_options_and_diagnostics() {
    use serde_json::json;
    let mut child = server();
    let mut input = json!({
        "source":"import top;\n[shader(\"fragment\")] float4 main(float4 p:SV_Position):SV_Target {return gain(p);}",
        "import":{
            "top":"module top; import mid; public float4 gain(float4 p) {return scale(p);}",
            "mid":"module mid; import leaf; public float4 scale(float4 p){return p * factor();}",
            "leaf":"module leaf;\n#include \"factor.h\"\npublic float factor(){return BASE * K;}"
        },
        "file":{"factor.h":"#define BASE 0.25"},
        "define":["K=1"]
    });
    let first = cold_and_warm(&mut child, &input);
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["dependencies"].as_array().unwrap().len(), 4);
    input["source-name"] = "effects/tint.slang".into();
    input["source"] = input["source"]
        .as_str()
        .unwrap()
        .replace("gain(p)", "gain(p).wzyx")
        .into();
    let changed = cold_and_warm(&mut child, &input);
    assert_ne!(first["wgsl"], changed["wgsl"]);
    input["file"]["factor.h"] = "#define BASE 0.125".into();
    let included = cold_and_warm(&mut child, &input);
    assert_ne!(changed["wgsl"], included["wgsl"]);
    input["define"] = json!(["K=3"]);
    let defined = cold_and_warm(&mut child, &input);
    assert_ne!(included["wgsl"], defined["wgsl"]);
    input["import"]["leaf"] = "module leaf; public float factor(){return 0.625;}".into();
    let leaf = cold_and_warm(&mut child, &input);
    assert_ne!(defined["wgsl"], leaf["wgsl"]);
    assert_eq!(leaf["dependencies"].as_array().unwrap().len(), 3);
    input["declarations"] = true.into();
    let declarations = cold_and_warm(&mut child, &input);
    assert!(declarations["declarations"]["modules"][0]["declarations"][0]["line"].is_number());
    input["declarations"] = false.into();
    input["source"] = "module leaf; import top;".into();
    let duplicate = cold_and_warm(&mut child, &input);
    assert_eq!(duplicate["ok"], false);
    assert!(
        duplicate["messages"][0]["message"]
            .as_str()
            .unwrap()
            .contains("leaf.slang")
    );
    input["source"] = "import top;".into();
    input["import"]["leaf"] = "module leaf; public float factor(){ int t = 1.5; return t; }".into();
    let warning = cold_and_warm(&mut child, &input);
    assert_eq!(warning["messages"][0]["severity"], "warning", "{warning}");
    input["import"]["leaf"] = "module leaf;\n#include \"absent.h\"".into();
    let missing = cold_and_warm(&mut child, &input);
    assert_eq!(missing["missing"][0]["name"], "absent.h");
    assert!(child.wait_with_output().unwrap().status.success());
}

#[test]
fn cached_disk_imports_recheck_sources_and_higher_priority_probes() {
    let dir = TempDir::new("cached");
    let early = dir.0.join("first");
    std::fs::create_dir(&early).unwrap();
    let mut child = server();
    let input = serde_json::json!({"source":"import lib;\n[shader(\"fragment\")] float4 main():SV_Target {return value();}",
        "include":[early,dir.0]});
    std::fs::write(
        dir.0.join("lib.slang"),
        "module lib;\n#include \"constants.h\"\npublic float value(){return VALUE;}",
    )
    .unwrap();
    std::fs::write(dir.0.join("constants.h"), "#define VALUE 0.5").unwrap();
    let cold = cold_and_warm(&mut child, &input);
    assert_eq!(cold["ok"], true, "{cold}");
    std::fs::write(dir.0.join("constants.h"), "#define VALUE 0.7").unwrap();
    let edit = cold_and_warm(&mut child, &input);
    assert_ne!(cold["wgsl"], edit["wgsl"]);
    std::fs::write(
        early.join("lib.slang"),
        "module lib; public float value(){return 0.3;}",
    )
    .unwrap();
    let shadow = cold_and_warm(&mut child, &input);
    assert_ne!(edit["wgsl"], shadow["wgsl"]);
    assert_eq!(shadow["dependencies"].as_array().unwrap().len(), 1);
    assert!(child.wait_with_output().unwrap().status.success());
}

#[test]
fn depth_limit_counts_one_logical_directive_at_a_time() {
    let mut child = server();
    let definitions: String = (0..1200)
        .map(|i| format!("#define K{i} (1.0) // constant\n"))
        .collect();
    let valid = serde_json::json!({"source":format!("{definitions}\n{SHADER}")});
    let v = request(&mut child, &valid);
    assert_eq!(v["ok"], true, "{v}");
    for continuation in ["\\\n", "\\\r\n"] {
        let terms = "1+".repeat(1100);
        let source = format!("#define SUM {terms}{continuation}{terms}1\n{SHADER}");
        let v = request(&mut child, &serde_json::json!({"source":source}));
        assert_eq!(v["ok"], false);
        assert_eq!(v["messages"][0]["line"], 2);
    }
    assert!(child.wait_with_output().unwrap().status.success());
}

#[test]
fn missing_directives_ignore_comments_and_strings() {
    let mut child = server();
    for (source, kind) in [
        ("// __include is handled here\nimport absent;", "import"),
        ("import /* __include */ \"absent\";", "import"),
        ("#define LABEL \"__include\"\nimport absent;", "import"),
        ("__include /* import */\n \"absent.slang\";", "__include"),
    ] {
        let v = request(&mut child, &serde_json::json!({"source":source}));
        assert_eq!(v["missing"][0]["kind"], kind, "{v}");
    }
    assert!(child.wait_with_output().unwrap().status.success());
}

#[test]
fn dispatch_in_a_shared_header_follows_the_active_declaration() {
    let mut child = server();
    let mut input = serde_json::json!({
        "source":"import first; import second;\n[shader(\"fragment\")] float4 main(float4 pos:SV_Position):SV_Target {return run(pos.x > 0) + fixedValue();}",
        "import":{"first":"module \"app.a\";\n#define STATIC 1\n#include \"shared.h\"","second":"module \"other.b\";\n#include \"shared.h\""},
        "file":{"shared.h":r#"#ifdef STATIC
public float fixedValue(){return 1;}
#else
interface IModel { float eval(); }
struct A : IModel { float eval() { return 1; } }
struct B : IModel { float eval() { return 2; } }
IModel pick(bool b) { if (b) return A(); return B(); }
public float run(bool b) { return pick(b).eval(); }
#endif"#},
        "dynamic-dispatch":"error", "dynamic-dispatch-prefix":["app."]
    });
    let allowed = request(&mut child, &input);
    assert_eq!(allowed["ok"], true, "{allowed}");
    input["dynamic-dispatch-prefix"] = serde_json::json!(["other."]);
    let denied = request(&mut child, &input);
    assert_eq!(denied["ok"], false, "{denied}");
    assert_eq!(denied["messages"][0]["file"], "shared.h");
    assert_eq!(denied["messages"][0]["code"], 50102);
    assert!(child.wait_with_output().unwrap().status.success());
}
