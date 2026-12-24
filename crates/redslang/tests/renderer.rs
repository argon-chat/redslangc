use naga::valid::{Capabilities, ValidationFlags, Validator};
use redslang::{Compiler, Error, Output, Request, Target};
use serde_json::Value;

// Exercise Apple's compiler directly on Slang's MSL, without a WGSL round trip.
#[path = "../src/codegen/metal.rs"]
mod metal;

const VERTEX: &str = r#"
    struct Vertex {
        float4 position : SV_Position;
        float4 clip : SV_ClipDistance;
        nointerpolation uint index : TEXCOORD0;
    };
    [shader("vertex")]
    Vertex vs(uint id : SV_VertexID) {
        Vertex v;
        v.position = float4(id, 0, 0, 1);
        v.clip = float4(float(id), 1, 2, 3);
        v.index = id;
        return v;
    }
"#;

const VERTEX_WITH_OUT: &str = r#"
    [shader("vertex")]
    float4 vs(uint id : SV_VertexID, out float4 clip : SV_ClipDistance) : SV_Position {
        clip = float4(float(id), 1, 2, 3);
        return float4(id, 0, 0, 1);
    }
"#;

const FRAGMENT: &str = r#"
    struct Colors {
        [[vk::location(0), vk::index(0)]] float4 primary : SV_Target0;
        [[vk::location(0), vk::index(1)]] float4 secondary : SV_Target1;
    };
    [shader("fragment")]
    Colors fs(float4 p : SV_Position) {
        Colors c;
        c.primary = p;
        c.secondary = p.wzyx;
        return c;
    }
"#;

const FRAGMENT_WITH_OUT: &str = r#"
    [shader("fragment")]
    void fs(float4 p : SV_Position,
        [[vk::location(0), vk::index(0)]] out float4 primary : SV_Target0,
        [[vk::location(0), vk::index(1)]] out float4 secondary : SV_Target1)
    {
        primary = p;
        secondary = p.wzyx;
    }
"#;

const FRAGMENT_NESTED: &str = r#"
    struct Colors {
        [[vk::location(0), vk::index(0)]] float4 primary : SV_Target0;
        [[vk::location(0), vk::index(1)]] float4 secondary : SV_Target1;
    };
    struct Output { Colors colors; float depth : SV_Depth; };
    [shader("fragment")]
    Output fs(float4 p : SV_Position) {
        Output o;
        o.colors.primary = p;
        o.colors.secondary = p.wzyx;
        o.depth = p.z;
        return o;
    }
"#;
const FRAGMENTS: [&str; 3] = [FRAGMENT, FRAGMENT_WITH_OUT, FRAGMENT_NESTED];

fn skip(backend: &str, message: &str) {
    let required = std::env::var("REDSLANG_REQUIRE_BACKENDS")
        .is_ok_and(|list| list.split(',').any(|b| b.trim() == backend));
    assert!(!required, "{backend} is required: {message}");
    eprintln!("skipped: {message}");
}

fn compile(source: &str) -> Output {
    Compiler::new()
        .unwrap()
        .compile(
            &Request::new("renderer.slang", source)
                .target(Target::Hlsl.with_profile("sm_5_1"))
                .target(Target::Metal)
                .target(Target::Wgsl)
                .line_directives(false),
        )
        .unwrap_or_else(|e| panic!("{e}"))
}

fn validate(output: &Output, capabilities: Capabilities) -> &str {
    let code = output.get(Target::Wgsl).unwrap().text().unwrap();
    let module = naga::front::wgsl::parse_str(code)
        .unwrap_or_else(|e| panic!("{}\n{code}", e.emit_to_string(code)));
    Validator::new(ValidationFlags::all(), capabilities)
        .validate(&module)
        .unwrap_or_else(|e| panic!("{e:?}\n{code}"));
    code
}

fn check_shared_position(output: &Output, vertex: bool, invariant: bool) {
    let wgsl = validate(output, Capabilities::empty());
    let msl = output.get(Target::Metal).unwrap().text().unwrap();
    let positions = 1 + usize::from(vertex);
    for (code, position, qualifier, result) in [
        (wgsl, "@builtin(position)", "@invariant", "->"),
        (msl, "[[position]]", "[[invariant]]", "[[vertex]]"),
    ] {
        assert_eq!(code.matches(position).count(), positions, "{code}");
        assert_eq!(
            code.matches(qualifier).count(),
            usize::from(vertex && invariant),
            "{code}"
        );
        if let Some((before, _)) = code.split_once(qualifier) {
            let (_, fields) = before.rsplit_once("struct ").unwrap();
            let name = fields.split_whitespace().next().unwrap();
            assert!(code.contains(&format!("{result} {name}")), "{code}");
        }
    }
    assert!(wgsl.contains("@fragment"));
    assert_eq!(wgsl.contains("@vertex"), vertex);
    if metal::unavailable().is_none() {
        metal::compile(msl).unwrap_or_else(|e| panic!("{e}\n{msl}"));
    }
}

#[test]
fn nested_position_survives_either_entry_order() {
    const VS: &str = r#"
        [shader("vertex")] Outer vs(float4 a : POSITION) {
            Outer o;
            o.inner.p = a;
            o.inner.uv = a.xy;
            return o;
        }
    "#;
    const FS: &str = r#"
        [shader("fragment")] float4 fs(Outer o) : SV_Target {
            return float4(o.inner.uv, o.inner.p.z, 1);
        }
    "#;
    let mut compiler = Compiler::new().unwrap();
    for qualifier in ["", "invariant"] {
        for (first, second) in [(VS, FS), (FS, VS), (FS, "")] {
            let source = format!(
                "struct V {{ {qualifier} float4 p : SV_Position; float2 uv : TEXCOORD; }};
                 struct Outer {{ V inner; }};
                 {first}{second}"
            );
            let request = Request::new("nested.slang", &source)
                .target(Target::Wgsl)
                .target(Target::Metal);
            let output = compiler
                .compile(&request)
                .unwrap_or_else(|e| panic!("{e}\n{source}"));
            check_shared_position(&output, !second.is_empty(), !qualifier.is_empty());
        }
    }
}

#[test]
fn shared_position_is_invariant_only_on_vertex_output() {
    let source = include_str!("fixtures/invariant.slang");
    let mut compiler = Compiler::new().unwrap();
    let dxc = redslang::dxc::Dxc::load();
    if let Err(message) = &dxc {
        skip("dxc", message);
    }
    for fragment_only in [false, true] {
        let mut request = Request::new("invariant.slang", source)
            .target(Target::Wgsl)
            .target(Target::Hlsl.with_profile("sm_5_1"))
            .target(Target::Metal)
            .target(Target::Spirv);
        if fragment_only {
            request = request.entry_point("fs");
        }
        let output = compiler.compile(&request).unwrap();
        check_shared_position(&output, !fragment_only, true);
        let expected = usize::from(!fragment_only);

        let hlsl = output.get(Target::Hlsl).unwrap().text().unwrap();
        for (entry, stage) in [("vs", "vs"), ("fs", "ps")] {
            if fragment_only && entry == "vs" {
                continue;
            }
            if let Ok(dxc) = &dxc {
                dxc.compile(hlsl, entry, &format!("{stage}_6_0"), &[])
                    .unwrap();
            }
            #[cfg(windows)]
            redslang::dxc::Fxc::load()
                .unwrap()
                .compile(hlsl, entry, &format!("{stage}_5_1"))
                .unwrap();
        }

        let words: Vec<_> = output
            .get(Target::Spirv)
            .unwrap()
            .code
            .chunks_exact(4)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
            .collect();
        // OpDecorate <id> Invariant must target BuiltIn Position, never FragCoord.
        let invariants: Vec<_> = words
            .windows(3)
            .filter(|w| w[0] == (3 << 16 | 71) && w[2] == 18)
            .map(|w| w[1])
            .collect();
        assert_eq!(invariants.len(), expected);
        for id in invariants {
            assert!(words.windows(4).any(|w| w == [4 << 16 | 71, id, 11, 0]));
        }
    }
}

#[test]
fn vertex_clip_vector_becomes_one_array_on_metal_and_wgsl() {
    for source in [VERTEX, VERTEX_WITH_OUT] {
        let output = compile(source);
        let hlsl = output.get(Target::Hlsl).unwrap().text().unwrap();
        assert!(hlsl.contains("SV_ClipDistance"), "{hlsl}");
        let metal = output.get(Target::Metal).unwrap().text().unwrap();
        assert!(metal.contains("[[clip_distance]][4]"), "{metal}");
        let wgsl = validate(&output, Capabilities::CLIP_DISTANCES);
        assert!(wgsl.contains("enable clip_distances;"), "{wgsl}");
        assert!(wgsl.contains("@builtin(clip_distances)"), "{wgsl}");
        assert!(wgsl.contains("array<f32, i32(4)>"), "{wgsl}");
        if source == VERTEX {
            assert_eq!(wgsl.matches("@interpolate(flat)").count(), 1, "{wgsl}");
            assert!(wgsl.contains("@interpolate(flat) @location(0)"), "{wgsl}");
        }
    }
}

#[test]
fn xcrun_compiles_clip_distances_and_dual_source_outputs() {
    if let Some(message) = metal::unavailable() {
        skip("metal", &message);
        return;
    }
    for (vertex, fragment) in [
        (VERTEX, FRAGMENT),
        (VERTEX_WITH_OUT, FRAGMENT_WITH_OUT),
        (VERTEX, FRAGMENT_NESTED),
    ] {
        let output = compile(&format!("{vertex}\n{fragment}"));
        let source = output.get(Target::Metal).unwrap().text().unwrap();
        let library = metal::compile(source).unwrap_or_else(|e| panic!("{e}\n{source}"));
        assert!(library.starts_with(b"MTLB"));
    }
}

#[test]
fn blend_index_selects_the_second_source_of_one_target() {
    for fragment in FRAGMENTS {
        let output = compile(fragment);
        let hlsl = output.get(Target::Hlsl).unwrap().text().unwrap();
        let metal = output.get(Target::Metal).unwrap().text().unwrap();
        let wgsl = validate(&output, Capabilities::DUAL_SOURCE_BLENDING);
        assert!(wgsl.contains("enable dual_source_blending;"), "{wgsl}");
        for i in [0, 1] {
            assert!(hlsl.contains(&format!("SV_Target{i}")), "{hlsl}");
            assert!(
                metal.contains(&format!("[[color(0), index({i})]]")),
                "{metal}"
            );
            assert!(
                wgsl.contains(&format!("@location(0) @blend_src({i})")),
                "{wgsl}"
            );
        }
        if fragment == FRAGMENT_NESTED {
            assert!(metal.contains("[[depth(any)]]"), "{metal}");
            assert!(wgsl.contains("@builtin(frag_depth)"), "{wgsl}");
        }
    }
}

#[test]
fn separate_render_targets_keep_separate_locations() {
    for fragment in FRAGMENTS {
        let source = fragment.replace("vk::location(0), vk::index(1)", "vk::location(1)");
        let output = compile(&source);
        let metal = output.get(Target::Metal).unwrap().text().unwrap();
        assert!(metal.contains("[[color(1)]]"), "{metal}");
        let wgsl = validate(&output, Capabilities::empty());
        assert!(
            wgsl.contains("@location(1)") && !wgsl.contains("blend_src"),
            "{wgsl}"
        );
    }
}

#[test]
fn fragment_out_parameters_can_use_only_vulkan_locations() {
    let source = FRAGMENT_WITH_OUT
        .replace(" : SV_Target0", "")
        .replace(" : SV_Target1", "");
    let output = compile(&source);
    let metal = output.get(Target::Metal).unwrap().text().unwrap();
    assert!(metal.contains("[[color(0), index(1)]]"), "{metal}");
    let wgsl = validate(&output, Capabilities::DUAL_SOURCE_BLENDING);
    assert!(wgsl.contains("@location(0) @blend_src(1)"), "{wgsl}");
}

#[test]
fn reflection_uses_each_targets_alignment_and_bindings() {
    let output = compile(
        r#"
        struct Params { float z; float2 v; };
        [[vk::binding(7, 0)]] ConstantBuffer<Params> params : register(b3);
        [shader("fragment")] float4 fs() : SV_Target { return float4(params.v, params.z, 1); }
    "#,
    );
    let parameter = |target| {
        let json: Value = serde_json::from_str(output.reflection(target).unwrap()).unwrap();
        json["parameters"][0].clone()
    };
    assert_eq!(parameter(Target::Hlsl)["binding"]["index"], 3);
    assert_eq!(parameter(Target::Wgsl)["binding"]["index"], 7);
    for (target, offset) in [(Target::Hlsl, 4), (Target::Metal, 8), (Target::Wgsl, 8)] {
        let fields = &parameter(target)["type"]["elementType"]["fields"];
        assert_eq!(fields[1]["binding"]["offset"], offset, "{target}");
    }
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn validate_container(bytes: &[u8], chunk: &[u8; 4], version: u32) {
    assert_eq!(&bytes[..4], b"DXBC");
    assert_ne!(&bytes[4..20], &[0; 16]);
    assert_eq!(word(bytes, 24) as usize, bytes.len());
    let chunks = word(bytes, 28) as usize;
    let mut found = false;
    for i in 0..chunks {
        let start = word(bytes, 32 + 4 * i) as usize;
        let end = start + 8 + word(bytes, start + 4) as usize;
        assert!(start >= 32 + 4 * chunks && end <= bytes.len());
        if &bytes[start..start + 4] != chunk {
            continue;
        }
        let program = &bytes[start + 8..end];
        assert_eq!(word(program, 0), version);
        assert_eq!(word(program, 4) as usize * 4, program.len());
        if chunk == b"DXIL" {
            assert_eq!(&program[8..12], b"DXIL");
            let bitcode = 8 + word(program, 16) as usize;
            assert_eq!(&program[bitcode..bitcode + 4], b"BC\xc0\xde");
        }
        found = true;
    }
    assert!(found, "missing program chunk {chunk:?}");
}

fn check_programs(target: Target, chunk: &[u8; 4], model: u32) {
    let source = format!("{VERTEX}\n{FRAGMENT}");
    let mut compiler = Compiler::new().unwrap();
    for (entry, stage) in [("vs", 1), ("fs", 0)] {
        let output = compiler
            .compile(
                &Request::new("stages.slang", &source)
                    .entry_point(entry)
                    .target(target)
                    .reflection(entry == "vs"),
            )
            .unwrap_or_else(|e| panic!("{e}"));
        let blob = output.get(target).unwrap();
        assert!(blob.text().is_none());
        assert_eq!(blob.reflection.is_some(), entry == "vs");
        validate_container(&blob.code, chunk, (stage << 16) | model);
    }
}

#[test]
fn dxil_has_a_signed_shader_model_6_program_for_each_stage() {
    if let Err(message) = redslang::dxc::Dxc::load() {
        skip("dxc", &message);
        return;
    }
    check_programs(Target::Dxil, b"DXIL", 0x60);
}

#[cfg(windows)]
#[test]
fn dxbc_has_a_shader_model_5_1_program_for_each_stage() {
    check_programs(Target::Dxbc, b"SHEX", 0x51);
}

#[cfg(not(windows))]
#[test]
fn dxbc_requires_windows() {
    let error = Compiler::new()
        .unwrap()
        .compile(&Request::new("renderer.slang", VERTEX).target(Target::Dxbc))
        .unwrap_err();
    assert!(error.to_string().contains("Windows"));
}

#[test]
fn direct_targets_refuse_an_ambiguous_stage_or_wrong_profile() {
    let source = r#"
        [shader("fragment")] float4 f() : SV_Target { return 1; }
        [shader("fragment")] float4 g() : SV_Target { return 2; }
    "#;
    let mut compiler = Compiler::new().unwrap();
    for (spec, expected) in [
        (Target::Dxil.into(), "one entry"),
        (Target::Dxil.with_profile("sm_5_1"), "sm_6_0"),
    ] {
        let err = compiler
            .compile(&Request::new("stages.slang", source).target(spec))
            .unwrap_err();
        assert!(
            matches!(err, Error::InvalidInput(ref message) if message.contains(expected)),
            "{err}"
        );
    }
}
