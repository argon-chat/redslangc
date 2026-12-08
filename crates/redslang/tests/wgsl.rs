//! WGSL for what naga (wgpu's shader front end) accepts beyond standard WGSL. Slang writes the
//! `enable` directives itself, so each output must parse as it is and validate with no more
//! than the capabilities the feature needs.

use naga::valid::{Capabilities as Caps, ValidationFlags, Validator};
use redslang::{Compiler, Request, Target};

fn wgsl(request: Request) -> String {
    let output = Compiler::new()
        .unwrap()
        .compile(&request.target(Target::Wgsl))
        .unwrap_or_else(|e| panic!("{e}"));
    output.get(Target::Wgsl).unwrap().text().unwrap().to_owned()
}

fn validate(code: &str, capabilities: Caps) {
    let module = naga::front::wgsl::parse_str(code)
        .unwrap_or_else(|e| panic!("naga rejects the WGSL:\n{}\n{code}", e.emit_to_string(code)));
    Validator::new(ValidationFlags::all(), capabilities)
        .validate(&module)
        .unwrap_or_else(|e| panic!("naga validation failed: {e:?}\n{code}"));
}

#[test]
fn ray_queries_lower_to_naga_builtins() {
    let source = r#"
        struct Scene { RaytracingAccelerationStructure tlas; float4 tint; };
        ParameterBlock<Scene> scene;
        RWStructuredBuffer<float4> hits;

        void resolve(inout RayQuery<RAY_FLAG_NONE> q)
        {
            while (q.Proceed())
            {
                if (q.CandidateType() == CANDIDATE_PROCEDURAL_PRIMITIVE)
                    q.CommitProceduralPrimitiveHit(1.0);
                else if (q.CandidateTriangleFrontFace())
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
            q.TraceRayInline(scene.tlas, RAY_FLAG_CULL_BACK_FACING_TRIANGLES, 0xff, ray);
            resolve(q);
            float4 hit = 0;
            if (q.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
            {
                float3x4 toWorld = q.CommittedObjectToWorld3x4();
                hit = float4(q.CommittedTriangleBarycentrics(), q.CommittedRayT(), toWorld[0].w)
                    + float(q.CommittedInstanceID() + q.CommittedPrimitiveIndex());
            }
            hits[id.x] = hit * scene.tint;
        }
    "#;
    validate(&wgsl(Request::new("rays.slang", source)), Caps::RAY_QUERY);
}

#[test]
fn resource_arrays_are_binding_arrays() {
    let source = r#"
        struct Light { float4 color; };
        struct Material { Texture2D<float4> maps[4]; SamplerState samplers[2]; float4 tint; };
        ParameterBlock<Material> material;
        Texture2D<float4> bindless[];
        RWTexture2D<float4> targets[2];
        ConstantBuffer<Light> lights[3];
        RaytracingAccelerationStructure scenes[2];

        [shader("compute")]
        [numthreads(8, 1, 1)]
        void main(uint3 id : SV_DispatchThreadID)
        {
            uint i = id.x;
            float4 c = material.maps[i & 3].SampleLevel(material.samplers[i & 1], float2(0.5), 0);
            c = c * material.tint + bindless[NonUniformResourceIndex(i)].Load(int3(0));
            c += lights[i % 3].color;
            RayDesc ray = { float3(0, 0, -1), 0.0, float3(0, 0, 1), 10.0 };
            RayQuery<RAY_FLAG_NONE> q;
            q.TraceRayInline(scenes[1], RAY_FLAG_NONE, 0xff, ray);
            q.Proceed();
            targets[i & 1][id.xy] = c + q.CommittedRayT();
        }
    "#;
    validate(
        &wgsl(Request::new("arrays.slang", source)),
        Caps::TEXTURE_AND_SAMPLER_BINDING_ARRAY
            | Caps::TEXTURE_AND_SAMPLER_BINDING_ARRAY_NON_UNIFORM_INDEXING
            | Caps::STORAGE_TEXTURE_BINDING_ARRAY
            | Caps::STORAGE_TEXTURE_BINDING_ARRAY_NON_UNIFORM_INDEXING
            | Caps::BUFFER_BINDING_ARRAY
            | Caps::BUFFER_BINDING_ARRAY_NON_UNIFORM_INDEXING
            | Caps::ACCELERATION_STRUCTURE_BINDING_ARRAY
            | Caps::RAY_QUERY,
    );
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
    validate(&wgsl(request), Caps::DEBUG_PRINTF);
}
