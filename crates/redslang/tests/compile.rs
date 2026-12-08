use redslang::{Compiler, Error, MatrixLayout, Request, Severity, Stage, Target, slang_version};
use serde_json::Value;

const SK: &str = include_str!("fixtures/sk.slang");
const GLOW: &str = include_str!("fixtures/glow.slang");
const COMPUTE: &str = include_str!("fixtures/compute.slang");

fn glow() -> Request {
    Request::new("effects/glow.slang", GLOW).module("sk", SK)
}

fn reflection(output: &redslang::Output, target: Target) -> Value {
    let json = output.get(target).unwrap().reflection.as_deref().unwrap();
    serde_json::from_str(json).unwrap_or_else(|e| panic!("reflection is not JSON: {e}\n{json}"))
}

fn validate_wgsl(code: &str) {
    let module = naga::front::wgsl::parse_str(code)
        .unwrap_or_else(|e| panic!("naga rejects the WGSL:\n{}\n{code}", e.emit_to_string(code)));
    naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .unwrap_or_else(|e| panic!("naga validation failed: {e:?}\n{code}"));
}

#[test]
fn reports_the_pinned_version() {
    assert_eq!(slang_version().split('+').next(), Some("2026.23.1"));
}

#[test]
fn one_compile_yields_every_target() {
    let mut compiler = Compiler::new().unwrap();
    let request = glow()
        .target(Target::Hlsl.with_profile("sm_5_0"))
        .target(Target::Wgsl)
        .target(Target::Metal)
        .target(Target::Spirv)
        .target(Target::Glsl);
    let output = compiler.compile(&request).unwrap();
    assert_eq!(output.targets.len(), 5);
    assert!(
        output.diagnostics.items.is_empty(),
        "{}",
        output.diagnostics.raw
    );

    let hlsl = output.get(Target::Hlsl).unwrap().text().unwrap();
    assert!(hlsl.contains("effect_fragment"), "{hlsl}");
    assert!(hlsl.contains("SV_TARGET"), "{hlsl}");

    validate_wgsl(output.get(Target::Wgsl).unwrap().text().unwrap());

    let metal = output.get(Target::Metal).unwrap().text().unwrap();
    assert!(metal.contains("[[fragment]]"), "{metal}");

    let spirv = &output.get(Target::Spirv).unwrap().code;
    assert!(spirv.len() > 20 && spirv.len().is_multiple_of(4));
    assert_eq!(
        u32::from_le_bytes(spirv[..4].try_into().unwrap()),
        0x0723_0203
    );
    assert!(output.get(Target::Spirv).unwrap().text().is_none());

    let glsl = output.get(Target::Glsl).unwrap().text().unwrap();
    assert!(glsl.contains("#version"), "{glsl}");

    for target in &output.targets {
        reflection(&output, target.target());
    }
}

#[test]
fn reflection_carries_attributes_and_repairs_escapes() {
    let mut compiler = Compiler::new().unwrap();
    let output = compiler.compile(&glow().target(Target::Hlsl)).unwrap();
    let json = reflection(&output, Target::Hlsl);
    let material = json["parameters"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "material")
        .expect("material parameter");
    let element = &material["type"]["elementType"];
    let attrs = element["userAttribs"].as_array().unwrap();
    let attr = |name: &str| attrs.iter().find(|a| a["name"] == name).unwrap()["arguments"].clone();
    assert_eq!(attr("SkEffect"), serde_json::json!(["glow"]));
    assert_eq!(
        attr("SkDoc"),
        serde_json::json!(["soft halo centred on the element's rounded edge"])
    );
    let radius = element["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "radius")
        .unwrap();
    let field_attrs = radius["userAttribs"].as_array().unwrap();
    assert!(field_attrs.iter().any(|a| a["name"] == "SkRange"));
}

#[test]
fn every_c_escape_in_an_attribute_survives_as_json() {
    let source = r#"
        [__AttributeUsage(_AttributeTargets.Struct)]
        struct NoteAttribute { string text; };
        [Note("it\'s \"quoted\" \\ back\tslash \x41 \? \101")]
        struct P { float4 c; };
        ConstantBuffer<P> p;
        [shader("fragment")] float4 main() : SV_Target { return p.c; }
    "#;
    let mut compiler = Compiler::new().unwrap();
    let output = compiler
        .compile(&Request::new("escapes.slang", source).target(Target::Wgsl))
        .unwrap();
    let json = reflection(&output, Target::Wgsl);
    let text = json["parameters"][0]["type"]["elementType"]["userAttribs"][0]["arguments"][0]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(text, "it's \"quoted\" \\ back\tslash A ? A");
}

#[test]
fn reflection_keeps_unreferenced_constant_buffers() {
    let source = r#"
        struct Unused { float4 tint; float amount; };
        ConstantBuffer<Unused> probe;
        [shader("fragment")] float4 main() : SV_Target { return 0; }
    "#;
    let mut compiler = Compiler::new().unwrap();
    let output = compiler
        .compile(&Request::new("probe.slang", source).target(Target::Hlsl))
        .unwrap();
    assert!(
        !output
            .get(Target::Hlsl)
            .unwrap()
            .text()
            .unwrap()
            .contains("tint")
    );
    let json = reflection(&output, Target::Hlsl);
    assert_eq!(json["parameters"][0]["name"], "probe");
}

#[test]
fn imports_resolve_from_memory_without_touching_disk() {
    let mut compiler = Compiler::new().unwrap();
    let request = Request::new(
        "nowhere/on/disk/main.slang",
        r#"
            import engine.color_math;
            [shader("fragment")] float4 main() : SV_Target { return tint(float4(1)); }
        "#,
    )
    .module(
        "engine.color_math",
        "module color_math; import engine.consts; public float4 tint(float4 c) { return c * HALF; }",
    )
    .module("engine.consts", "module consts; public static const float HALF = 0.5;")
    .target(Target::Wgsl);
    let output = compiler.compile(&request).unwrap();
    let wgsl = output.get(Target::Wgsl).unwrap().text().unwrap();
    assert!(wgsl.contains("0.5"), "{wgsl}");
    validate_wgsl(wgsl);
}

#[test]
fn includes_resolve_from_memory() {
    let mut compiler = Compiler::new().unwrap();
    let request = Request::new(
        "main.slang",
        "#include \"shared/consts.h\"\n[shader(\"fragment\")] float4 main() : SV_Target { return VALUE; }",
    )
    .file("shared/consts.h", "#define VALUE float4(0.25)\n")
    .target(Target::Hlsl);
    let output = compiler.compile(&request).unwrap();
    assert!(output.targets[0].text().unwrap().contains("0.25"));
}

#[test]
fn search_paths_with_non_ascii_directories() {
    let dir = std::env::temp_dir().join(format!("redslang-тест-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("disk_module.slang"),
        "module disk_module; public float k() { return 3.0; }",
    )
    .unwrap();
    let mut compiler = Compiler::new().unwrap();
    let request = Request::new(
        "main.slang",
        "import disk_module;\n[shader(\"fragment\")] float4 main() : SV_Target { return k(); }",
    )
    .search_path(&dir)
    .target(Target::Wgsl);
    let result = compiler.compile(&request);
    std::fs::remove_dir_all(&dir).unwrap();
    let output = result.unwrap();
    assert!(output.targets[0].text().unwrap().contains("3.0"));
}

#[test]
fn line_directives_use_the_given_source_name() {
    let mut compiler = Compiler::new().unwrap();
    let name = "Шейдеры/свечение.slang";
    let request = Request::new(name, GLOW)
        .module("sk", SK)
        .target(Target::Hlsl);
    let output = compiler.compile(&request).unwrap();
    let hlsl = output.targets[0].text().unwrap();
    assert!(hlsl.contains(&format!("#line 13 \"{name}\"")), "{hlsl}");
    assert!(hlsl.contains(" \"sk.slang\""), "{hlsl}");
    assert!(!hlsl.contains("effects/"), "{hlsl}");

    let output = compiler
        .compile(
            &Request::new(name, GLOW)
                .module("sk", SK)
                .target(Target::Hlsl)
                .line_directives(false),
        )
        .unwrap();
    assert!(!output.targets[0].text().unwrap().contains("#line"));
}

#[test]
fn errors_are_parsed_into_items() {
    let mut compiler = Compiler::new().unwrap();
    let source =
        "[shader(\"fragment\")]\nfloat4 main() : SV_Target\n{\n    return undefined_thing;\n}\n";
    let err = compiler
        .compile(&Request::new("Свет/broken.slang", source).target(Target::Wgsl))
        .unwrap_err();
    assert!(err.is_compile_error());
    let Error::Compile(diagnostics) = err else {
        unreachable!()
    };
    let first = diagnostics
        .items
        .iter()
        .find(|d| d.severity == Severity::Error)
        .unwrap_or_else(|| panic!("{}", diagnostics.raw));
    assert_eq!(first.file.as_deref(), Some("Свет/broken.slang"));
    assert_eq!((first.line, first.column), (Some(4), Some(12)));
    assert_eq!(first.code, Some(30015));
    assert!(first.message.contains("undefined_thing"), "{first:?}");
}

#[test]
fn warnings_come_back_with_the_output() {
    let mut compiler = Compiler::new().unwrap();
    let source = "[shader(\"fragment\")]\nfloat4 main() : SV_Target\n{\n    int x = 1.5;\n    return float4(x);\n}\n";
    let output = compiler
        .compile(&Request::new("warn.slang", source).target(Target::Wgsl))
        .unwrap();
    let warning = &output.diagnostics.items[0];
    assert_eq!(warning.severity, Severity::Warning);
    assert_eq!(warning.line, Some(4));

    let err = compiler
        .compile(
            &Request::new("warn.slang", source)
                .target(Target::Wgsl)
                .warnings_as_errors(true),
        )
        .unwrap_err();
    assert!(err.is_compile_error(), "{err}");
}

#[test]
fn entry_points_by_name_and_stage() {
    let mut compiler = Compiler::new().unwrap();
    let base = Request::new("compute.slang", COMPUTE).define("SCALE", "2.0");

    let all = compiler
        .compile(&base.clone().target(Target::Wgsl))
        .unwrap();
    let wgsl = all.targets[0].text().unwrap();
    assert!(
        wgsl.contains("fn tagged") && !wgsl.contains("fn double_it"),
        "{wgsl}"
    );

    let named = compiler
        .compile(
            &base
                .clone()
                .entry_point(("double_it", Stage::Compute))
                .target(Target::Wgsl),
        )
        .unwrap();
    let wgsl = named.targets[0].text().unwrap();
    assert!(
        wgsl.contains("fn double_it") && !wgsl.contains("fn tagged"),
        "{wgsl}"
    );
    assert!(wgsl.contains("2.0"), "{wgsl}");
    validate_wgsl(wgsl);

    let err = compiler
        .compile(&base.entry_point("missing").target(Target::Wgsl))
        .unwrap_err();
    let Error::Compile(diagnostics) = err else {
        panic!("{err}")
    };
    assert!(
        diagnostics
            .items
            .iter()
            .any(|d| d.message.contains("missing")),
        "{diagnostics:?}"
    );
}

#[test]
fn matrix_layout_is_explicit() {
    let mut compiler = Compiler::new().unwrap();
    let row = compiler.compile(&glow().target(Target::Hlsl)).unwrap();
    assert!(
        row.targets[0]
            .text()
            .unwrap()
            .contains("#pragma pack_matrix(row_major)")
    );
    let column = compiler
        .compile(
            &glow()
                .target(Target::Hlsl)
                .matrix_layout(MatrixLayout::ColumnMajor),
        )
        .unwrap();
    assert!(
        column.targets[0]
            .text()
            .unwrap()
            .contains("#pragma pack_matrix(column_major)")
    );
}

#[test]
fn bad_input_is_not_a_compile_error() {
    let mut compiler = Compiler::new().unwrap();
    let err = compiler
        .compile(&glow().target(Target::Hlsl.with_profile("sm_99_9")))
        .unwrap_err();
    assert!(matches!(err, Error::InvalidInput(_)), "{err}");
    let err = compiler.compile(&glow()).unwrap_err();
    assert!(matches!(err, Error::InvalidInput(_)), "{err}");
}

#[test]
fn requests_do_not_leak_modules_into_each_other() {
    let mut compiler = Compiler::new().unwrap();
    let main =
        "import helper;\n[shader(\"fragment\")] float4 main() : SV_Target { return value(); }";
    for value in ["1.25", "2.5", "3.75"] {
        let request = Request::new("main.slang", main)
            .module(
                "helper",
                format!("module helper; public float4 value() {{ return {value}; }}"),
            )
            .target(Target::Wgsl);
        let output = compiler.compile(&request).unwrap();
        assert!(output.targets[0].text().unwrap().contains(value));
    }
}

#[test]
fn compilers_run_in_parallel_threads() {
    let expected = Compiler::new()
        .unwrap()
        .compile(&glow().target(Target::Wgsl).target(Target::Hlsl))
        .unwrap();
    let threads: Vec<_> = (0..8)
        .map(|i| {
            std::thread::spawn(move || {
                let mut compiler = Compiler::new().unwrap();
                let mut outputs = Vec::new();
                for _ in 0..3 {
                    outputs.push(
                        compiler
                            .compile(&glow().target(Target::Wgsl).target(Target::Hlsl))
                            .unwrap(),
                    );
                    let compute = Request::new("compute.slang", COMPUTE)
                        .define("SCALE", format!("{i}.5"))
                        .entry_point(("double_it", Stage::Compute))
                        .target(Target::Wgsl);
                    let out = compiler.compile(&compute).unwrap();
                    assert!(out.targets[0].text().unwrap().contains(&format!("{i}.5")));
                }
                outputs
            })
        })
        .collect();
    for thread in threads {
        for output in thread.join().unwrap() {
            assert_eq!(output.targets[0].code, expected.targets[0].code);
            assert_eq!(output.targets[1].code, expected.targets[1].code);
        }
    }
}

#[test]
fn a_compiler_moves_between_threads() {
    let compiler = Compiler::new().unwrap();
    let handle = std::thread::spawn(move || {
        let mut compiler = compiler;
        compiler.compile(&glow().target(Target::Metal)).unwrap()
    });
    assert!(!handle.join().unwrap().targets[0].code.is_empty());
}
