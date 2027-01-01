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
fn fast_math_allows_contraction_and_keeps_scalar_helpers_internal() {
    let mut compiler = Compiler::new().unwrap();
    let source = r#"module client;
        import default.math;
        [shader("fragment")] float4 fs(float2 p : TEXCOORD0) : SV_Target {
            return float4(fast_asin(p.x), fast_acos(p.x), fast_atan(p.x), fast_atan2(p.y,p.x));
        }"#;
    let request = |text: &str| Request::new("client.slang", text).target(Target::Hlsl);
    for (shader, precise) in [
        (source.to_owned(), false),
        (source.replace("fast_", ""), true),
    ] {
        let out = compiler.compile(&request(&shader)).unwrap();
        let hlsl = out.get(Target::Hlsl).unwrap().text().unwrap();
        assert_eq!(hlsl.contains("precise "), precise, "{hlsl}");
    }
    let private = source.replace("fast_asin(p.x)", "float.arcHalfPi()");
    assert!(matches!(
        compiler.compile(&request(&private)),
        Err(Error::Compile { .. })
    ));
}

#[test]
fn standard_math_is_opt_in_and_shadowed_by_caller_modules() {
    use redslang::CacheUse;

    let mut compiler = Compiler::new().unwrap();
    let shader = r#"[shader("fragment")] float4 main(float4 p : SV_Position) : SV_Target {
        return asin(p) + acos(p) + atan(p) + atan2(p, p.yxwz);
    }"#;
    let plain = Request::new("effects/main.slang", shader).target(Target::Wgsl);
    let code = |out: redslang::Output| out.targets[0].text().unwrap().to_owned();
    let native = code(compiler.compile(&plain).unwrap());
    let dir = std::env::temp_dir().join(format!("redslang-override-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("default")).unwrap();
    let imported = Request::new(
        "effects/main.slang",
        format!("import default.math;\n{shader}"),
    )
    .search_path(&dir)
    .warnings_as_errors(true)
    .target(Target::Wgsl);
    let standard = code(compiler.compile_cached(&imported).unwrap());
    assert_eq!(compiler.cache_use(), CacheUse::Miss);
    validate_wgsl(&standard);
    for name in ["asin(", "acos(", "atan(", "atan2("] {
        assert!(native.contains(name));
        assert!(!standard.contains(name));
    }
    let cached = code(compiler.compile_cached(&imported).unwrap());
    assert_eq!(compiler.cache_use(), CacheUse::Hit);
    assert_eq!(standard, cached);
    assert_eq!(
        compiler.dependencies().collect::<Vec<_>>(),
        [("default/math.slang", None)]
    );
    let replacement = r#"module "default/math";"#;
    let file = dir.join("default/math.slang");
    std::fs::write(&file, replacement).unwrap();
    let disk = code(compiler.compile_cached(&imported).unwrap());
    assert!(disk.contains("asin("));
    assert_eq!(
        compiler.dependencies().next().unwrap().1,
        Some(file.as_path())
    );
    let supplied = imported.clone().module("default.math", replacement);
    assert_eq!(code(compiler.compile_cached(&supplied).unwrap()), disk);
    assert_eq!(compiler.dependencies().next().unwrap().1, None);
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(code(compiler.compile_cached(&imported).unwrap()), standard);
    assert_eq!(code(compiler.compile(&plain).unwrap()), native);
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
    let Error::Compile { diagnostics, .. } = err else {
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
    let Error::Compile { diagnostics, .. } = err else {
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

/// A module's own names for `[shader]`, `[numthreads]` and `[wgsl_format]`, where `Workgroup` on
/// a struct is a user-defined attribute instead (patches/slang/0003).
const ALIASES: &str = r#"
    __attributeTarget(FuncDecl)
    attribute_syntax [Stage(stage)] : EntryPointAttribute;
    __attributeTarget(FuncDecl)
    attribute_syntax [Workgroup(x: int, y: int = 1, z: int = 1)] : NumThreadsAttribute;
    [__AttributeUsage(_AttributeTargets.Struct)]
    struct WorkgroupAttribute { int x; int y = 1; int z = 1; };
    __attributeTarget(VarDeclBase)
    attribute_syntax [Texels(format : String)] : WGSLFormatAttribute;
    [__AttributeUsage(_AttributeTargets.Var)] struct ScaleAttribute { float s; }; [__AttributeUsage(_AttributeTargets.Var)] struct CountAttribute { uint n; };
    interface IKernel { void run(uint3 id); };
    [Workgroup(4, 4)]
    struct Blur : IKernel { float radius; void run(uint3 id) {} };
    namespace inner { struct Other : IKernel { void run(uint3 id) {} }; }
    typedef SamplerComparisonState Shadow;
    struct Lights { [Count(4294967295u)] Shadow shadow; [Scale(0.00000001)] float bias; };

    ConstantBuffer<Blur> blur;
    [Texels("rgba8unorm")] WTexture2D<float4> image;
    [wgsl_format("r32float")] RWTexture2D<float> depth;

    [Stage("compute")]
    [Workgroup(8, 2)]
    void kernel(uint3 id : SV_DispatchThreadID)
    {
        image.Store(id.xy, float4(blur.radius));
        depth[id.xy] = blur.radius;
    }
"#;

#[test]
fn an_alias_takes_precedence_over_a_struct_attribute_for_the_same_target() {
    let mut compiler = Compiler::new().unwrap();
    let source = r#"
        __attributeTarget(FuncDecl)
        attribute_syntax [Size(x: int, y: int = 1, z: int = 1)] : NumThreadsAttribute;
        [__AttributeUsage(_AttributeTargets.Function)]
        struct SizeAttribute { int x; };
        RWStructuredBuffer<uint> out;
        [shader("compute")] [Size(4, 2)]
        void main(uint3 id : SV_DispatchThreadID) { out[id.x] = 1; }
    "#;
    let output = compiler
        .compile(&Request::new("size.slang", source).target(Target::Wgsl))
        .unwrap();
    let wgsl = output.get(Target::Wgsl).unwrap().text().unwrap();
    assert!(wgsl.contains("@workgroup_size(4, 2, 1)"), "{wgsl}");
}

#[test]
fn attributes_declared_per_target_and_wgsl_texel_formats() {
    let mut compiler = Compiler::new().unwrap();
    let output = compiler
        .compile(&Request::new("aliases.slang", ALIASES).target(Target::Wgsl))
        .unwrap();
    let wgsl = output.get(Target::Wgsl).unwrap().text().unwrap();
    validate_wgsl(wgsl);
    assert!(wgsl.contains("@workgroup_size(8, 2, 1)"), "{wgsl}");
    assert!(
        wgsl.contains("texture_storage_2d<rgba8unorm, write>"),
        "{wgsl}"
    );
    assert!(
        wgsl.contains("texture_storage_2d<r32float, read_write>"),
        "{wgsl}"
    );
    let entry = &reflection(&output, Target::Wgsl)["entryPoints"][0];
    assert_eq!(
        (&entry["name"], &entry["stage"]),
        (&"kernel".into(), &"compute".into())
    );

    let unknown = compiler.compile(
        &Request::new(
            "format.slang",
            ALIASES.replace("\"rgba8unorm\"", "\"rgba8\""),
        )
        .target(Target::Wgsl),
    );
    let Err(Error::Compile { diagnostics, .. }) = unknown else {
        panic!("a Slang format name is not a WGSL texel format");
    };
    assert!(
        diagnostics.raw.contains("unknown image format 'rgba8'"),
        "{}",
        diagnostics.raw
    );
}

#[test]
fn declarations_say_where_each_one_is_written() {
    let mut compiler = Compiler::new().unwrap();
    let output = compiler
        .compile(
            &Request::new("aliases.slang", ALIASES)
                .target(Target::Wgsl)
                .declarations(true)
                .interface("IKernel"),
        )
        .unwrap();
    let json: Value = serde_json::from_str(output.declarations.as_deref().unwrap()).unwrap();
    let module = json["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "aliases")
        .expect("the compiled module");
    let decls = module["declarations"].as_array().unwrap();
    let named =
        |list: &[Value], name: &str| list.iter().find(|d| d["name"] == name).cloned().unwrap();

    let blur = named(decls, "Blur");
    assert_eq!(
        (&blur["kind"], &blur["file"], &blur["line"], &blur["column"]),
        (
            &"struct".into(),
            &"aliases.slang".into(),
            &13.into(),
            &12.into()
        )
    );
    assert_eq!(
        blur["userAttribs"],
        serde_json::json!([{"name": "Workgroup", "arguments": [4, 4, 1]}])
    );
    assert_eq!(blur["conforms"], serde_json::json!(["IKernel"]));
    let radius = named(blur["children"].as_array().unwrap(), "radius");
    assert_eq!(
        (&radius["kind"], &radius["type"]),
        (&"variable".into(), &"float".into())
    );

    let other = named(
        named(decls, "inner")["children"].as_array().unwrap(),
        "Other",
    );
    assert_eq!(other["conforms"], serde_json::json!(["IKernel"]));
    let shadow = named(
        named(decls, "Lights")["children"].as_array().unwrap(),
        "shadow",
    );
    assert_eq!(shadow["type"], "SamplerComparisonState");
    assert_eq!(
        shadow["userAttribs"],
        serde_json::json!([{"name": "Count", "arguments": [4294967295u32]}])
    );
    let bias = named(
        named(decls, "Lights")["children"].as_array().unwrap(),
        "bias",
    );
    assert_eq!(
        bias["userAttribs"][0]["arguments"][0]
            .as_f64()
            .map(|s| s as f32),
        Some(1e-8)
    );
    let kernel = named(decls, "kernel");
    assert_eq!(
        (&kernel["kind"], &kernel["line"]),
        (&"func".into(), &24.into())
    );
    assert!(
        kernel.get("userAttribs").is_none(),
        "[Stage] and [Workgroup] are built-in attributes"
    );
    let id = named(kernel["children"].as_array().unwrap(), "id");
    assert_eq!(
        (&id["kind"], &id["line"], &id["type"]),
        (&"variable".into(), &24.into(), &"vector<uint,3>".into())
    );

    let without = compiler
        .compile(&Request::new("aliases.slang", ALIASES).target(Target::Wgsl))
        .unwrap();
    assert!(without.declarations.is_none());
}

#[test]
fn declarations_list_the_files_a_module_includes() {
    let mut compiler = Compiler::new().unwrap();
    let source = "#language slang 2026\nmodule \"game/api\";\n__include \"part.slang\";\n\
                  public interface IShape { float area(); }\n";
    let part = "implementing \"game/api\";\n__include \"nested.slang\";\n\
                namespace game { public float val() { return 1; } }\n";
    let nested = "implementing \"game/api\";\n\
                  struct Box : IShape { float side; float area() { return side; } }\n";
    let user = "import \"game/api\";\nfloat twice() { return game.val() * 2; }\n";
    let list = |json: &str, module: &str| -> Value {
        let json: Value = serde_json::from_str(json).unwrap();
        let modules = json["modules"].as_array().unwrap();
        let found = modules
            .iter()
            .find(|m| m["file"].as_str().unwrap().ends_with(module));
        found.unwrap_or_else(|| panic!("{module}: {json}"))["declarations"].clone()
    };
    let check = |declarations: &Value| {
        let named = |list: &Value, name: &str| -> Value {
            let mut found = list
                .as_array()
                .unwrap()
                .iter()
                .filter(|d| d["name"] == name);
            let one = found
                .next()
                .unwrap_or_else(|| panic!("no {name}: {declarations}"));
            assert!(found.next().is_none(), "{name} twice: {declarations}");
            one.clone()
        };
        assert_eq!(declarations.as_array().unwrap().len(), 3, "{declarations}");
        named(declarations, "IShape");
        let val = named(&named(declarations, "game")["children"], "val");
        assert_eq!(
            (&val["visibility"], &val["line"]),
            (&"public".into(), &3.into())
        );
        assert!(
            val["file"].as_str().unwrap().ends_with("part.slang"),
            "{val}"
        );
        let shape = named(declarations, "Box");
        assert_eq!(shape["visibility"], "internal");
        assert_eq!(shape["conformances"], serde_json::json!(["IShape"]));
        assert!(
            shape["file"].as_str().unwrap().ends_with("nested.slang"),
            "{shape}"
        );
        named(&shape["children"], "side");
    };

    let own = Request::new("game/api.slang", source)
        .target(Target::Wgsl)
        .declarations(true)
        .file("game/part.slang", part)
        .file("game/nested.slang", nested);
    check(&list(
        compiler
            .compile(&own)
            .unwrap()
            .declarations
            .as_deref()
            .unwrap(),
        "api.slang",
    ));

    let imported = Request::new("user.slang", user)
        .target(Target::Wgsl)
        .declarations(true)
        .file("game/api.slang", source)
        .file("game/part.slang", part)
        .file("game/nested.slang", nested);
    check(&list(
        compiler
            .compile(&imported)
            .unwrap()
            .declarations
            .as_deref()
            .unwrap(),
        "api.slang",
    ));
}

#[test]
fn a_compile_that_fails_after_its_modules_load_keeps_their_declarations() {
    let mut compiler = Compiler::new().unwrap();
    let source = "struct S { Texture2D<float> t; SamplerComparisonState c; };\nConstantBuffer<S> s;\n[shader(\"fragment\")]\nfloat4 main(float4 p : SV_Position) : SV_Target { return s.t.SampleCmp(s.c, p.xy, 0.5); }\n";
    let loaded = compiler.compile(
        &Request::new("late.slang", source)
            .target(Target::Wgsl)
            .declarations(true),
    );
    let Err(Error::Compile { declarations, .. }) = loaded else {
        panic!("WGSL compares only against a depth texture");
    };
    assert!(declarations.unwrap().contains("\"name\":\"S\""));

    let broken = compiler.compile(
        &Request::new("broken.slang", "struct S { nope v; };")
            .target(Target::Wgsl)
            .declarations(true),
    );
    let Err(Error::Compile { declarations, .. }) = broken else {
        panic!("`nope` is not a type");
    };
    assert!(declarations.is_none(), "the module did not load");
}

#[test]
fn a_storage_texture_wgsl_only_reads_or_writes_is_refused_at_its_variable() {
    let mut compiler = Compiler::new().unwrap();
    let source = "struct T { float4 v; };\n[format(\"rgba16f\")] RWTexture2D<float4> image;\n[shader(\"compute\")] [numthreads(1, 1, 1)]\nvoid main(uint3 id : SV_DispatchThreadID) { image[id.xy] = image[id.xy] * 2; }\n";
    let refused = compiler.compile(&Request::new("rw.slang", source).target(Target::Wgsl));
    let Err(Error::Compile { diagnostics, .. }) = refused else {
        panic!("WGSL does not read and write rgba16float");
    };
    let error = diagnostics
        .items
        .iter()
        .find(|d| d.code == Some(56106))
        .unwrap_or_else(|| panic!("{}", diagnostics.raw));
    assert_eq!(
        (error.file.as_deref(), error.line),
        (Some("rw.slang"), Some(2))
    );
    assert!(error.message.contains("rgba16float"), "{error:?}");
}

#[test]
fn reflection_says_a_texture_is_a_depth_texture() {
    let mut compiler = Compiler::new().unwrap();
    let source = "DepthTexture2D depth;\nTexture2D<float> plain;\n[shader(\"fragment\")]\nfloat4 main() : SV_Target { return depth.Load(int3(0)) + plain.Load(int3(0)); }\n";
    let output = compiler
        .compile(&Request::new("depth.slang", source).target(Target::Wgsl))
        .unwrap();
    let parameters = reflection(&output, Target::Wgsl)["parameters"].clone();
    let shadow = |name: &str| {
        parameters
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .unwrap()["type"]
            .get("shadow")
            .cloned()
    };
    assert_eq!(shadow("depth"), Some(Value::Bool(true)));
    assert_eq!(shadow("plain"), None);
}

#[test]
fn declarations_distinguish_direct_conformances_and_extension_owners() {
    let source = r#"
        module model;
        namespace orbit {
            public interface IShape { float area(); }
            public interface ITag {}
            public struct Circle : IShape {
                private float radius;
                public float area() { return radius * radius; }
            }
            struct Hidden {}
            interface IValue<T> {}
            struct Box<T> : IValue<T> {}
        }
        extension orbit.Circle : orbit.ITag {}
        [shader("compute")][numthreads(1,1,1)] void main() {}
    "#;
    let request = Request::new("model.slang", source)
        .declarations(true)
        .interface("orbit.ITag")
        .target(Target::Hlsl);
    let output = Compiler::new().unwrap().compile(&request).unwrap();
    let json: Value = serde_json::from_str(output.declarations.as_deref().unwrap()).unwrap();
    let decls = &json["modules"][0]["declarations"];
    fn named<'a>(list: &'a Value, name: &str) -> &'a Value {
        list.as_array()
            .unwrap()
            .iter()
            .find(|d| d["name"] == name)
            .unwrap()
    }
    let namespace = named(decls, "orbit");
    assert_eq!(namespace["visibility"], "public");
    let children = &namespace["children"];
    let interface = named(children, "IShape");
    assert_eq!(interface["kind"], "interface");
    assert_eq!(
        named(&interface["children"], "area")["visibility"],
        "public"
    );
    assert_eq!(named(children, "Hidden")["visibility"], "internal");
    let circle = named(children, "Circle");
    assert_eq!(circle["visibility"], "public");
    assert_eq!(
        named(&circle["children"], "radius")["visibility"],
        "private"
    );
    assert_eq!(circle["conformances"], serde_json::json!(["orbit.IShape"]));
    assert_eq!(circle["conforms"], serde_json::json!(["orbit.ITag"]));
    let extension = named(decls, "orbit.Circle");
    assert_eq!(extension["kind"], "extension");
    assert_eq!(extension["file"], "model.slang");
    assert!(extension["line"].is_number());
    let generic = named(children, "Box");
    assert_eq!(generic["kind"], "generic");
    assert_eq!(
        generic["children"][0]["conformances"],
        serde_json::json!(["orbit.IValue<T>"])
    );
    assert_eq!(extension["conformances"], serde_json::json!(["orbit.ITag"]));
}

#[test]
fn duplicate_extension_conformances_report_both_imports() {
    let source = r#"import first; import second;
        [shader("compute")][numthreads(1,1,1)] void main() {}"#;
    let mut request = Request::new("main.slang", source)
        .module(
            "common",
            "module common; namespace game { public interface ITag {} public struct A {}; }",
        )
        .declarations(true)
        .target(Target::Hlsl);
    for name in ["first", "second"] {
        request = request.module(
            name,
            format!("module {name}; import common; extension game.A : game.ITag {{}}"),
        );
    }
    let Err(Error::Compile {
        diagnostics,
        declarations,
    }) = Compiler::new().unwrap().compile(&request)
    else {
        panic!("duplicate conformance was accepted");
    };
    assert!(diagnostics.items.iter().any(|d| d.code == Some(56118)));
    let json: Value = serde_json::from_str(declarations.as_deref().unwrap()).unwrap();
    let modules = json["modules"].as_array().unwrap();
    for name in ["first", "second"] {
        let path = format!("{name}.slang");
        assert!(
            diagnostics
                .items
                .iter()
                .any(|d| d.file.as_ref() == Some(&path) && d.line == Some(1) && d.column.is_some())
        );
        let owner = modules.iter().find(|m| m["name"] == name).unwrap();
        let extension = &owner["declarations"][0];
        assert_eq!(extension["kind"], "extension");
        assert_eq!(extension["name"], "game.A");
        assert_eq!(extension["conformances"], serde_json::json!(["game.ITag"]));
    }
}

#[test]
fn qualified_names_reach_nested_fields_and_buffer_elements() {
    let source = r#"
        namespace orbit { namespace sim {
            struct Particle { float4 position; };
            struct Frame { Particle first; };
        } }
        ConstantBuffer<orbit.sim.Frame> frame;
        StructuredBuffer<orbit.sim.Particle> particles;
        [shader("fragment")] float4 main() : SV_Target {
            return frame.first.position + particles[0].position;
        }
    "#;
    let request = Request::new("types.slang", source)
        .target(Target::Hlsl)
        .target(Target::Wgsl);
    let output = Compiler::new().unwrap().compile(&request).unwrap();
    for target in [Target::Hlsl, Target::Wgsl] {
        let json = reflection(&output, target);
        let params = &json["parameters"];
        let frame = &params[0]["type"]["elementType"];
        assert_eq!(frame["name"], "Frame");
        assert_eq!(frame["fullName"], "orbit.sim.Frame");
        for particle in [
            &frame["fields"][0]["type"],
            &params[1]["type"]["resultType"],
        ] {
            assert_eq!(particle["name"], "Particle");
            assert_eq!(particle["fullName"], "orbit.sim.Particle");
        }
    }
}

#[test]
fn implementing_matches_the_whole_quoted_module_name() {
    let mut compiler = Compiler::new().unwrap();
    let dir = std::env::temp_dir().join(format!("redslang-include-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["game/test", "sk.color", "game/ui/test"] {
        let source = format!(
            r#"module "{name}";
            __include "part";
            [shader("fragment")] float4 main() : SV_Target {{ return color(); }}"#
        );
        let part = format!(r#"implementing "{name}"; float4 color() {{ return 1; }}"#);
        let request = || {
            Request::new("test.slang", &source)
                .module_name(name)
                .target(Target::Hlsl)
        };
        compiler
            .compile(&request().file("part.slang", part.as_bytes()))
            .unwrap();
        std::fs::write(dir.join("part.slang"), &part).unwrap();
        compiler.compile(&request().search_path(&dir)).unwrap();
        let other = request().file("part.slang", part.replace(name, "other/test"));
        let Err(Error::Compile { diagnostics, .. }) = compiler.compile(&other) else {
            panic!("accepted an implementation of another module");
        };
        assert!(diagnostics.items.iter().any(|d| d.code == Some(30502)));
    }
    std::fs::remove_file(dir.join("part.slang")).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn wgsl_diagnoses_only_live_doubles_at_the_shader() {
    let mut compiler = Compiler::new().unwrap();
    let source = r#"RWStructuredBuffer<double> values;
        [shader("compute")][numthreads(1,1,1)]
        void main(uint3 id : SV_DispatchThreadID) { values[id.x] += 1.0; }
    "#;
    for source in [source.to_owned(), source.replace("double", "double2")] {
        let request = Request::new("precision.slang", source).target(Target::Wgsl);
        let Err(Error::Compile { diagnostics, .. }) = compiler.compile(&request) else {
            panic!("WGSL cannot represent double");
        };
        assert!(
            diagnostics
                .items
                .iter()
                .any(|d| d.severity == Severity::Error
                    && d.file.as_deref() == Some("precision.slang")
                    && matches!(d.line, Some(1 | 3))
                    && d.message.contains("double")),
            "{}",
            diagnostics.raw
        );
    }
    let dead = r#"double unused(double x) { return x * x; }
        [shader("compute")][numthreads(1,1,1)] void main() {}"#;
    compiler
        .compile(&Request::new("dead.slang", dead).target(Target::Wgsl))
        .unwrap();
}

fn invariant_position(words: &[u32]) -> bool {
    // OpDecorate <id> Invariant
    words
        .windows(3)
        .any(|w| w[0] == (3 << 16 | 71) && w[2] == 18)
}

#[test]
fn invariant_vertex_position_survives_each_backend() {
    for source in [
        r#"struct Out { invariant float4 p : SV_Position; };
[shader("vertex")] Out vs(float4 pos : POSITION) { Out o; o.p = pos; return o; }"#,
        r#"[shader("vertex")] void vs(float4 pos : POSITION, invariant out float4 p : SV_Position) { p = pos; }"#,
    ]
    .into_iter()
    .flat_map(|s| [s.to_owned(), s.replace("SV_Position", "SV_Position0")])
    {
        let request = Request::new("position.slang", source)
            .target(Target::Wgsl)
            .target(Target::Hlsl)
            .target(Target::Glsl)
            .target(Target::Metal)
            .target(Target::Spirv);
        let output = Compiler::new().unwrap().compile(&request).unwrap();
        let text = |t| output.get(t).unwrap().text().unwrap();
        let wgsl = text(Target::Wgsl);
        validate_wgsl(wgsl);
        for (target, needle) in [
            (Target::Hlsl, "precise "),
            (Target::Wgsl, "@invariant"),
            (Target::Metal, "[[invariant]]"),
            (Target::Glsl, "invariant gl_Position;"),
        ] {
            assert!(text(target).contains(needle), "{}", text(target));
        }
        let words: Vec<_> = output
            .get(Target::Spirv)
            .unwrap()
            .code
            .chunks_exact(4)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
            .collect();
        assert!(invariant_position(&words));

        #[cfg(feature = "codegen")]
        {
            use redslang::codegen::{MSL_VERSION, ParseOptions, PipelineLayout, Shader};
            let shader = Shader::parse(wgsl, &ParseOptions::default()).unwrap();
            let layout = PipelineLayout::default();
            assert!(invariant_position(&shader.spirv(&layout, "vs").unwrap()));
            let (hlsl, _) = shader.hlsl(&layout, "vs", None, false).unwrap();
            assert!(hlsl.contains("precise "), "{hlsl}");
            let (msl, _) = shader.msl(&layout, "vs", None, MSL_VERSION).unwrap();
            assert!(msl.contains("invariant"), "{msl}");
        }
    }
}

#[test]
fn invariant_requires_a_vertex_position_output() {
    for source in [
        r#"struct Invalid { invariant float value; }; [shader("compute")][numthreads(1,1,1)] void main() {}"#,
        r#"struct V { invariant float4 p : SV_Position; };
            [shader("compute")][numthreads(1,1,1)] void main(V v) {}"#,
        r#"struct V { invariant float4 p : SV_Position; };
            [shader("fragment")] float4 fs(V v[1]) : SV_Target { return v[0].p; }"#,
        r#"struct V { invariant float4 p : SV_Position; };
            [shader("compute")][numthreads(1,1,1)] void main(V v[1][1]) {}"#,
        r#"[shader("fragment")] float4 fs(invariant float4 p : SV_Position) : SV_Target { return p; }"#,
        r#"[shader("vertex")] void vs(invariant out float4 p : TEXCOORD0) { p = 1; }"#,
    ] {
        let request = Request::new("invalid.slang", source).target(Target::Wgsl);
        let Err(Error::Compile { diagnostics, .. }) = Compiler::new().unwrap().compile(&request)
        else {
            panic!("accepted {source}");
        };
        assert!(diagnostics.items.iter().any(|d| d.code == Some(56117)));
    }
}
