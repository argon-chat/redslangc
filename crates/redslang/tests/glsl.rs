//! The OpenGL and GLSL ES levels of the glsl target. Each output goes through glslang
//! (`REDSLANG_GLSLANG`, else `glslangValidator` or `glslang` on PATH) when one is found; a missing
//! validator skips that step unless `REDSLANG_REQUIRE_BACKENDS` names `glslang`.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use redslang::{Compiler, Error, GlslLevel, Request, Target};
use serde_json::Value;

const GL: &str = include_str!("fixtures/gl.slang");
const COMPUTE: &str = include_str!("fixtures/compute.slang");

fn validator() -> Option<&'static str> {
    static FOUND: OnceLock<Option<String>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            let candidates = match std::env::var("REDSLANG_GLSLANG") {
                Ok(path) => vec![path],
                Err(_) => vec!["glslangValidator".into(), "glslang".into()],
            };
            candidates.into_iter().find(|c| {
                Command::new(c)
                    .arg("--version")
                    .output()
                    .is_ok_and(|o| o.status.success())
            })
        })
        .as_deref()
}

fn validate(code: &str, stage: &str) {
    let Some(glslang) = validator() else {
        let required = std::env::var("REDSLANG_REQUIRE_BACKENDS")
            .is_ok_and(|list| list.split(',').any(|b| b.trim() == "glslang"));
        assert!(!required, "glslang is required but was not found");
        return;
    };
    let mut child = Command::new(glslang)
        .args(["--stdin", "-S", stage])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(code.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "glslang rejects the {stage} shader:\n{}{}\n{code}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn compile(source: &str, profile: &str, entry: &str) -> Result<(String, Value), Error> {
    let output = Compiler::new()?.compile(
        &Request::new("gl.slang", source)
            .define("SCALE", "2.0")
            .entry_point(entry)
            .target(Target::Glsl.with_profile(profile)),
    )?;
    let target = &output.targets[0];
    let json: Value = serde_json::from_str(target.reflection.as_deref().unwrap()).unwrap();
    Ok((target.text().unwrap().to_owned(), json["glsl"].clone()))
}

#[test]
fn shared_position_is_invariant_only_in_the_vertex_stage() {
    let source = include_str!("fixtures/invariant.slang");
    let mut compiler = Compiler::new().unwrap();
    let program = Request::new("invariant.slang", source).target(Target::Glsl);
    let linked = compiler.compile(&program).unwrap();
    let combined = linked.get(Target::Glsl).unwrap().text().unwrap();
    assert!(combined.contains("invariant gl_Position;"));
    for (entry, stage) in [("vs", "vert"), ("fs", "frag")] {
        validate(combined, stage);
        let request = program.clone().entry_point(entry);
        let output = compiler.compile(&request).unwrap();
        let code = output.get(Target::Glsl).unwrap().text().unwrap();
        assert_eq!(code.contains("invariant gl_Position;"), entry == "vs");
        assert!(!code.contains("invariant gl_FragCoord"));
        validate(code, stage);
    }
}

#[test]
fn every_level_passes_the_validator() {
    for profile in GlslLevel::PROFILES {
        let level = GlslLevel::from_profile(Some(profile)).unwrap();
        for (entry, stage) in [("vertex", "vert"), ("fragment", "frag")] {
            let (code, _) =
                compile(GL, profile, entry).unwrap_or_else(|e| panic!("{profile}: {e}"));
            assert!(
                code.starts_with(&format!("#version {}\n", level.version())),
                "{code}"
            );
            assert!(!code.contains("binding"), "{code}");
            validate(&code, stage);
        }
        match compile(COMPUTE, profile, "tagged") {
            Ok((code, _)) => validate(&code, "comp"),
            Err(e) => assert!(
                matches!(level, GlslLevel::Es300 | GlslLevel::Desktop(..430))
                    && e.is_compile_error(),
                "{profile}: {e}"
            ),
        }
    }
}

#[test]
fn reflection_names_what_the_application_binds() {
    let (_, vertex) = compile(GL, "es300", "vertex").unwrap();
    let (fragment_code, fragment) = compile(GL, "es300", "fragment").unwrap();

    let names = |list: &Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|v| v["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let mut varyings_out = names(&vertex["outputs"]);
    let mut varyings_in = names(&fragment["inputs"]);
    varyings_out.sort();
    varyings_in.sort();
    assert_eq!(varyings_out, varyings_in);
    assert_eq!(vertex["inputs"].as_array().unwrap().len(), 3);
    assert_eq!(fragment["outputs"][1]["location"], 1);
    let uniforms = names(&vertex["uniforms"]);
    assert!(
        uniforms.contains(&"SPIRV_Cross_BaseVertex".to_owned()),
        "{uniforms:?}"
    );

    let samplers = fragment["samplers"].as_array().unwrap();
    let pair = |texture: &str| {
        samplers
            .iter()
            .find(|s| s["texture"]["name"] == texture)
            .unwrap_or_else(|| panic!("no sampler for {texture}: {samplers:?}"))
    };
    assert_eq!(pair("albedo")["sampler"]["name"], "linear");
    assert_eq!(pair("depth")["sampler"]["name"], "shadow");
    assert!(pair("ids")["sampler"].is_null());
    for sampler in samplers {
        let name = sampler["name"].as_str().unwrap();
        assert!(fragment_code.contains(&format!(" {name};")), "{name}");
    }
    let block = &fragment["uniformBlocks"][0];
    assert!(fragment_code.contains(&format!("uniform {}", block["name"].as_str().unwrap())));
    assert!(block["members"].as_array().unwrap().len() >= 4);
}

#[test]
fn names_agree_between_stages_and_with_the_code() {
    let source = "struct Params { float4 filter; float4 common; };\n\
                  ConstantBuffer<Params> params;\n\
                  Texture2D a_b; Texture2D a; SamplerState c; SamplerState b_c;\n\
                  [shader(\"fragment\")] float4 one(float2 uv : TEXCOORD0) : SV_Target\n\
                  { return a_b.Sample(c, uv) * params.filter; }\n\
                  [shader(\"fragment\")] float4 two(float2 uv : TEXCOORD0) : SV_Target\n\
                  { return a.Sample(b_c, uv) + params.common; }";
    let (one_code, one) = compile(source, "es300", "one").unwrap();
    let (_, two) = compile(source, "es300", "two").unwrap();
    assert_ne!(one["samplers"][0]["name"], two["samplers"][0]["name"]);
    for member in one["uniformBlocks"][0]["members"].as_array().unwrap() {
        let name = member["name"].as_str().unwrap();
        assert!(
            one_code.contains(&format!(" {name};")),
            "{name}\n{one_code}"
        );
    }
}

#[test]
fn instance_ids_ignore_the_base_instance() {
    let source = "[shader(\"vertex\")] float4 main(uint instance : SV_InstanceID) : SV_Position\n\
                  { return float4(float(instance), 0, 0, 1); }";
    for profile in GlslLevel::PROFILES {
        let (code, glsl) = compile(source, profile, "main").unwrap();
        let uniforms = glsl["uniforms"].to_string();
        assert!(!uniforms.contains("BaseInstance"), "{profile}: {uniforms}");
        if code.contains("BaseInstance") {
            assert!(code.contains("gl_InstanceID + "), "{profile}:\n{code}");
        }
        validate(&code, "vert");
    }
}

#[test]
fn what_a_level_lacks_is_a_compile_error() {
    let storage = "RWStructuredBuffer<float> values;\n\
                   [shader(\"fragment\")] float4 main() : SV_Target { values[0] = 1; return 0; }";
    for profile in ["es300", "330", "420"] {
        assert!(
            compile(storage, profile, "main")
                .unwrap_err()
                .is_compile_error()
        );
    }
    let two = Compiler::new()
        .unwrap()
        .compile(&Request::new("gl.slang", GL).target(Target::Glsl.with_profile("es300")));
    assert!(two.unwrap_err().is_compile_error());
    for profile in ["es100", "glsl_330", "es310"] {
        let result = Compiler::new()
            .unwrap()
            .compile(&Request::new("gl.slang", GL).target(Target::Glsl.with_profile(profile)));
        assert!(matches!(result, Err(Error::InvalidInput(_))), "{profile}");
    }
}

#[test]
fn plain_glsl_stays_vulkan_glsl() {
    let output = Compiler::new()
        .unwrap()
        .compile(
            &Request::new("gl.slang", GL)
                .entry_point("fragment")
                .target(Target::Glsl),
        )
        .unwrap();
    let code = output.targets[0].text().unwrap();
    assert!(code.starts_with("#version 450"), "{code}");
    assert!(code.contains("layout(binding"), "{code}");
}
