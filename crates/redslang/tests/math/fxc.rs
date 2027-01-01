use super::{Compiler, NAMES, Request, Target};

#[cfg(feature = "codegen")]
fn compile_wgsl(wgsl: &str, expression: &str) {
    use redslang::codegen::{Backend, ParseOptions, Request, Shader, ShaderModel, generate};

    let shader = Shader::parse(
        wgsl,
        &ParseOptions {
            capabilities: vec!["SHADER_FLOAT16".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let output = generate(
        &shader,
        &Request {
            backends: vec![Backend::Dxil],
            shader_model: Some(ShaderModel::V5_1),
            ..Default::default()
        },
    )
    .unwrap();
    let entry = &output.entry_points[0];
    assert_eq!(
        entry.blobs.len(),
        1,
        "{expression}: {:?} {:?}",
        output.unavailable,
        entry.no_blob
    );
}

#[test]
fn argument_modifiers_compile_with_fxc() {
    let mut compiler = Compiler::new().unwrap();
    for scalar in ["float", "half"] {
        let mut check = |expression: &str| {
            let source = format!(
                r#"import default.math;
                [shader("fragment")] float4 fs(float4 p : TEXCOORD0) : SV_Target {{
                    {scalar}4 v = {scalar}4(p);
                    return {expression};
                }}"#
            );
            let request = Request::new("angles.slang", source)
                .entry_point("fs")
                .target(Target::Dxbc);
            #[cfg(feature = "codegen")]
            let request = request.target(Target::Wgsl);
            let output = compiler
                .compile_cached(&request)
                .unwrap_or_else(|e| panic!("{scalar} {expression}: {e}"));
            assert!(output.get(Target::Dxbc).is_some());
            #[cfg(feature = "codegen")]
            compile_wgsl(
                output.get(Target::Wgsl).unwrap().text().unwrap(),
                expression,
            );
        };
        for f in NAMES {
            if f.ends_with('2') {
                // Keep both reproducers isolated so FXC can combine the two selects.
                check(&format!("float({f}(-v.y, v.x))"));
                check(&format!("float({f}(length(v.xy), -dot(v.xy, v.zw)))"));
                check(&format!("float({f}(-{scalar}(0.5), v.x))"));
                check(&format!(
                    "float4({f}(abs(v.x), -v.y), {f}(-length(v.zw), v.x),
                            select(v.w > 0, {f}(-v.xy, abs(v.zw)), {f}(v.zw, -{scalar}2(0.5))))"
                ));
            } else {
                check(&format!(
                    "float4({f}(-v.x), {f}(abs(v.y)), {f}(-dot(v.xy, v.zw)), {f}(-length(v.zw)))"
                ));
                check(&format!(
                    "float4({f}(-v.xy), select(v.w > 0, {f}(abs(v.zw)), {f}(-{scalar}2(0.5))))"
                ));
            }
        }
    }
}
