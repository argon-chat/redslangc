//! Validate the emitted WGSL with only the Naga capabilities each shader needs.

use naga::valid::{Capabilities as Caps, ValidationFlags, Validator};
use redslang::{Compiler, Error, Request, Target};

fn wgsl(request: Request) -> String {
    let output = Compiler::new()
        .unwrap()
        .compile(&request.target(Target::Wgsl))
        .unwrap_or_else(|e| panic!("{e}"));
    output.get(Target::Wgsl).unwrap().text().unwrap().to_owned()
}

fn refusal(request: Request) -> u32 {
    let err = Compiler::new()
        .unwrap()
        .compile(&request.target(Target::Wgsl))
        .unwrap_err();
    let Error::Compile { diagnostics, .. } = err else {
        panic!("{err}")
    };
    diagnostics
        .items
        .iter()
        .find_map(|d| d.code)
        .unwrap_or_else(|| panic!("{}", diagnostics.raw))
}

fn validate(code: &str, enables: &[&str], capabilities: Caps) {
    let found: Vec<&str> = code
        .lines()
        .filter_map(|l| l.trim().strip_prefix("enable "))
        .map(|l| l.trim_end_matches(';'))
        .collect();
    assert_eq!(found, enables, "{code}");
    let module = naga::front::wgsl::parse_str(code)
        .unwrap_or_else(|e| panic!("naga rejects the WGSL:\n{}\n{code}", e.emit_to_string(code)));
    Validator::new(ValidationFlags::all(), capabilities)
        .validate(&module)
        .unwrap_or_else(|e| panic!("naga validation failed: {e:?}\n{code}"));
}

fn assert_contains(code: &str, parts: &[&str]) {
    for part in parts {
        assert!(code.contains(part), "no `{part}` in\n{code}");
    }
}

fn assert_binding(code: &str, keyword: &str, ty: &str) {
    let prefix = format!("{keyword} ");
    let annotation = format!(" : {ty} = ");
    assert!(
        code.lines()
            .any(|line| line.trim_start().starts_with(&prefix) && line.contains(&annotation)),
        "no `{keyword}` binding of type `{ty}` in\n{code}"
    );
}

#[test]
fn immutable_locals_use_let_but_inout_arguments_stay_addressable() {
    let source = r#"
        void bump(inout float x, float delta) { x += delta; }
        [shader("fragment")]
        float4 main(float4 c : TEXCOORD0) : SV_Target0 {
            float a = c.x * c.y;
            float2 pair = float2(a + c.z, a - c.w);
            float v = pair.x;
            bump(v, c.x);
            bump(v, c.w);
            return float4(pair.y, v, pair.x, a);
        }
    "#;
    let code = wgsl(Request::new("inout.slang", source));
    validate(&code, &[], Caps::empty());
    assert_binding(&code, "let", "f32");
    assert_binding(&code, "var", "f32");
    assert_contains(&code, &["&("]);
}

#[test]
fn swizzle_and_index_writes_keep_a_mutable_vector() {
    let source = r#"
        [shader("fragment")]
        float4 main(float4 c : TEXCOORD0) : SV_Target0 {
            float4 v = c * c;
            v.zx = v.yy + c.w;
            uint i = uint(abs(c.x)) % 4;
            v[i] = v.y + c.x;
            for (uint j = 0; j < i; ++j) v[j] += v.w;
            return v;
        }
    "#;
    let code = wgsl(Request::new("update.slang", source));
    validate(&code, &[], Caps::empty());
    assert_binding(&code, "let", "vec4<f32>");
    assert_binding(&code, "var", "vec4<f32>");
    assert_contains(&code, &["loop"]);
}

#[test]
fn a_value_initialized_in_separate_branches_remains_mutable() {
    let source = r#"
        [shader("fragment")]
        float4 main(float4 c : TEXCOORD0) : SV_Target0 {
            float2 v;
            if (c.x > 0) v = c.xy;
            else v = c.zw;
            float x = dot(v, v);
            return float4(v * x, x + c.x, x * c.y);
        }
    "#;
    let code = wgsl(Request::new("branches.slang", source));
    validate(&code, &[], Caps::empty());
    assert!(
        code.lines()
            .any(|line| line.trim_start().starts_with("var ") && line.ends_with(" : vec2<f32>;")),
        "{code}"
    );
}

#[test]
fn plain_shaders_get_no_enable_directives() {
    let source = r#"
        struct Params { float4 tint; uint count; };
        ConstantBuffer<Params> params;
        Texture2D<float4> image;
        SamplerState linear;
        StructuredBuffer<float4> weights;
        RWStructuredBuffer<float4> result;

        [shader("compute")]
        [numthreads(8, 1, 1)]
        void main(uint3 id : SV_DispatchThreadID)
        {
            float4 c = image.SampleLevel(linear, float2(id.xy) / 8.0, 0);
            result[id.x] = c * params.tint + weights[id.x % params.count];
        }
    "#;
    validate(
        &wgsl(Request::new("plain.slang", source)),
        &[],
        Caps::empty(),
    );
}

#[test]
fn ray_query_methods_map_onto_naga_builtins() {
    let source = r#"
        RaytracingAccelerationStructure scene;
        RWStructuredBuffer<float4> hits;

        [shader("compute")]
        [numthreads(8, 1, 1)]
        void main(uint3 id : SV_DispatchThreadID)
        {
            RayDesc ray;
            ray.Origin = float3(1, 2, 3);
            ray.TMin = 0.25;
            ray.Direction = float3(4, 5, 6);
            ray.TMax = 75.0;
            RayQuery<RAY_FLAG_NONE> q;
            q.TraceRayInline(scene, RAY_FLAG_CULL_BACK_FACING_TRIANGLES, 0x3c, ray);
            float4 r = 0;
            while (q.Proceed())
            {
                if (q.CandidateType() == CANDIDATE_PROCEDURAL_PRIMITIVE)
                    q.CommitProceduralPrimitiveHit(q.CandidateInstanceIndex());
                else if (q.CandidateTriangleFrontFace())
                    q.CommitNonOpaqueTriangleHit();
            }
            if (q.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
            {
                float3x4 a = q.CommittedObjectToWorld3x4();
                float4x3 b = q.CommittedWorldToObject4x3();
                r = a[0] + float4(b[3], q.CommittedRayT());
            }
            hits[id.x] = r;
        }
    "#;
    let code = wgsl(Request::new("map.slang", source));
    // RayDesc(flags, cull_mask, t_min, t_max, origin, dir); naga's intersection kinds are
    // NONE 0, TRIANGLE 1, GENERATED 2, AABB 3, so a committed status is the kind itself and a
    // candidate is procedural when it is an AABB.
    assert_contains(
        &code,
        &[
            "rayQueryInitialize(&(q_0), (scene_0), RayDesc((u32(16)), (u32(60)), \
             (ray_0.TMin_0), (ray_0.TMax_0), (ray_0.Origin_0), (ray_0.Direction_0)));",
            "rayQueryProceed(&(q_0))",
            "(u32(rayQueryGetCandidateIntersection(&(q_0)).kind == RAY_QUERY_INTERSECTION_AABB))",
            "(rayQueryGetCandidateIntersection(&(q_0)).instance_index)",
            "rayQueryGenerateIntersection(&(q_0), (f32(",
            "(rayQueryGetCandidateIntersection(&(q_0)).front_face)",
            "rayQueryConfirmIntersection(&(q_0));",
            "u32 = (rayQueryGetCommittedIntersection(&(q_0)).kind);",
            "mat3x4<f32> = (transpose(rayQueryGetCommittedIntersection(&(q_0)).object_to_world));",
            "mat4x3<f32> = (rayQueryGetCommittedIntersection(&(q_0)).world_to_object);",
            "(rayQueryGetCommittedIntersection(&(q_0)).t)",
        ],
    );
    validate(&code, &["wgpu_ray_query"], Caps::RAY_QUERY);
}

#[test]
fn functions_taking_a_ray_query_are_inlined() {
    let source = r#"
        struct Scene { RaytracingAccelerationStructure tlas; float4 tint; };
        ParameterBlock<Scene> scene;
        RWStructuredBuffer<float4> hits;

        void resolve(inout RayQuery<RAY_FLAG_NONE> q)
        {
            while (q.Proceed())
            {
                if (q.CandidateTriangleFrontFace())
                    q.CommitNonOpaqueTriangleHit();
                else
                    q.Abort();
            }
        }

        [shader("compute")]
        [numthreads(8, 1, 1)]
        void main(uint3 id : SV_DispatchThreadID)
        {
            RayDesc ray = { float3(id.xy, -1), 0.01, float3(0, 0, 1), 100.0 };
            RayQuery<RAY_FLAG_NONE> q;
            q.TraceRayInline(scene.tlas, RAY_FLAG_NONE, 0xff, ray);
            resolve(q);
            hits[id.x] = q.CommittedRayT() * scene.tint;
        }
    "#;
    let code = wgsl(Request::new("inline.slang", source));
    assert_contains(&code, &["rayQueryTerminate(&("]);
    validate(&code, &["wgpu_ray_query"], Caps::RAY_QUERY);
}

#[test]
fn ray_queries_outside_a_local_variable_are_refused() {
    let source = r#"
        RaytracingAccelerationStructure scene;
        RWStructuredBuffer<float> hits;
        struct Tracer { RayQuery<RAY_FLAG_NONE> q; float bias; };

        [shader("compute")]
        [numthreads(8, 1, 1)]
        void main(uint3 id : SV_DispatchThreadID)
        {
            Tracer t;
            RayDesc ray = { float3(id.xy, -1), 0.01, float3(0, 0, 1), 100.0 };
            t.q.TraceRayInline(scene, RAY_FLAG_NONE, 0xff, ray);
            t.q.Proceed();
            hits[id.x] = t.q.CommittedRayT();
        }
    "#;
    assert_eq!(refusal(Request::new("struct.slang", source)), 56111);
}

#[test]
fn texture_and_sampler_arrays_are_binding_arrays() {
    let source = r#"
        struct Material { Texture2D<float4> maps[4]; SamplerState samplers[2]; float4 tint; };
        ParameterBlock<Material> material;
        Texture2D<float4> bindless[];
        RWTexture2D<float4> targets[2];

        [shader("compute")]
        [numthreads(8, 1, 1)]
        void main(uint3 id : SV_DispatchThreadID)
        {
            uint i = id.x;
            float4 c = material.maps[i & 3].SampleLevel(material.samplers[i & 1], float2(0.5), 0);
            c = c * material.tint + bindless[NonUniformResourceIndex(i)].Load(int3(0));
            targets[i & 1][id.xy] = c;
        }
    "#;
    validate(
        &wgsl(Request::new("arrays.slang", source)),
        &["wgpu_binding_array"],
        Caps::TEXTURE_AND_SAMPLER_BINDING_ARRAY
            | Caps::TEXTURE_AND_SAMPLER_BINDING_ARRAY_NON_UNIFORM_INDEXING
            | Caps::STORAGE_TEXTURE_BINDING_ARRAY
            | Caps::STORAGE_TEXTURE_BINDING_ARRAY_NON_UNIFORM_INDEXING,
    );
}

#[test]
fn acceleration_structure_arrays_are_refused() {
    // naga 31.0.1 panics validating a non-constant index into a
    // `binding_array<acceleration_structure>`.
    let source = r#"
        RaytracingAccelerationStructure scenes[3];
        RWStructuredBuffer<float> hits;

        [shader("compute")]
        [numthreads(8, 1, 1)]
        void main(uint3 id : SV_DispatchThreadID)
        {
            RayDesc ray = { float3(id.xy, -1), 0.0, float3(0, 0, 1), 10.0 };
            RayQuery<RAY_FLAG_NONE> q;
            q.TraceRayInline(scenes[id.x % 3], RAY_FLAG_NONE, 0xff, ray);
            q.Proceed();
            hits[id.x] = q.CommittedRayT();
        }
    "#;
    assert_eq!(refusal(Request::new("scenes.slang", source)), 56110);
}

#[test]
fn constant_buffer_arrays_stay_uniform_arrays() {
    let source = r#"
        struct Light { float4 color; };
        ConstantBuffer<Light> lights[3];
        RWStructuredBuffer<float4> result;

        [shader("compute")]
        [numthreads(8, 1, 1)]
        void main(uint3 id : SV_DispatchThreadID)
        {
            result[id.x] = lights[id.x % 3].color;
        }
    "#;
    let code = wgsl(Request::new("lights.slang", source));
    assert_contains(
        &code,
        &["var<uniform> lights_0 : array<Light_std140_0, i32(3)>;"],
    );
    validate(&code, &[], Caps::empty());
}

#[test]
fn module_functions_declare_the_wgsl_extensions_they_need() {
    let module = r#"
        module naga_printf;

        __wgsl_extension(wgpu_debug_printf)
        public void debugPrint(uint value)
        {
            __target_switch
            {
            case wgsl: __intrinsic_asm "debugPrintf(\"%u\", $0)";
            }
        }
    "#;
    let source = r#"
        import naga_printf;

        [shader("compute")]
        [numthreads(1, 1, 1)]
        void main(uint3 id : SV_DispatchThreadID) { debugPrint(id.x); }
    "#;
    let request = Request::new("main.slang", source).module("naga_printf", module);
    validate(&wgsl(request), &["wgpu_debug_printf"], Caps::DEBUG_PRINTF);
}
