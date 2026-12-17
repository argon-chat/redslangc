use std::num::NonZeroU32;

use redslang::codegen::{
    Backend, BindingEntry, BindingType, BlobKey, Error, MetalVertex, NoBlobReason, ParseOptions,
    PipelineLayout, Request, Shader, Stage, Stages, VertexAttribute, VertexBufferLayout,
    VertexFormat, VertexStepMode, VertexVariants, generate,
};

const SCENE: &str = include_str!("fixtures/codegen/scene.wgsl");
const COMPUTE: &str = include_str!("fixtures/codegen/compute.wgsl");

/// Whether `REDSLANG_REQUIRE_BACKENDS` (comma-separated) names `backend`, so that its absence
/// fails the test instead of skipping it.
fn required(backend: &str) -> bool {
    std::env::var("REDSLANG_REQUIRE_BACKENDS")
        .is_ok_and(|list| list.split(',').any(|b| b.trim() == backend))
}

fn skip(backend: &str, why: &str) {
    assert!(!required(backend), "{backend} is required: {why}");
    eprintln!("skipped: {why}");
}

fn entry(binding: u32, visibility: Stages, ty: BindingType) -> BindingEntry {
    BindingEntry {
        binding,
        visibility,
        ty,
        count: None,
    }
}

fn storage(read_only: bool) -> BindingType {
    BindingType::StorageBuffer {
        read_only,
        has_dynamic_offset: false,
    }
}

fn scene_layout() -> PipelineLayout {
    let f = Stages::FRAGMENT;
    let uniform = BindingType::UniformBuffer {
        has_dynamic_offset: false,
    };
    PipelineLayout {
        bind_groups: vec![
            vec![entry(0, Stages::VERTEX | f, uniform)],
            vec![
                entry(0, f, BindingType::Texture),
                entry(3, f, BindingType::Sampler),
                entry(7, f, uniform),
            ],
            vec![
                entry(1, f, BindingType::Texture),
                entry(2, f, BindingType::Sampler),
                entry(5, f, BindingType::Texture),
                entry(6, f, BindingType::Sampler),
            ],
        ],
        immediate_size: 0,
    }
}

fn compute_layout() -> PipelineLayout {
    let c = Stages::COMPUTE;
    PipelineLayout {
        bind_groups: vec![
            vec![
                entry(0, c, storage(true)),
                entry(1, c, storage(false)),
                entry(
                    2,
                    c,
                    BindingType::UniformBuffer {
                        has_dynamic_offset: true,
                    },
                ),
            ],
            vec![
                entry(0, c, storage(false)),
                entry(
                    4,
                    c,
                    BindingType::StorageBuffer {
                        read_only: true,
                        has_dynamic_offset: true,
                    },
                ),
            ],
        ],
        immediate_size: 0,
    }
}

fn parse(wgsl: &str) -> Shader {
    Shader::parse(wgsl, &ParseOptions::default()).unwrap()
}

fn buffer(stride: u64, step_mode: VertexStepMode, attributes: &[(u32, u64)]) -> VertexBufferLayout {
    VertexBufferLayout {
        array_stride: stride,
        step_mode,
        attributes: attributes
            .iter()
            .map(|&(shader_location, offset)| VertexAttribute {
                format: VertexFormat::Float32x4,
                offset,
                shader_location,
            })
            .collect(),
    }
}

#[test]
fn naga_version_matches_the_locked_naga() {
    let lock =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock")).unwrap();
    let locked: Vec<&str> = lock
        .split("[[package]]")
        .filter(|p| p.contains("\nname = \"naga\"\n"))
        .filter_map(|p| p.split("\nversion = \"").nth(1)?.split('"').next())
        .collect();
    assert_eq!(locked, [redslang::codegen::NAGA_VERSION]);
}

#[test]
fn dxil_is_signed() {
    let shader = parse(COMPUTE);
    let output = generate(
        &shader,
        &Request {
            layout: compute_layout(),
            backends: vec![Backend::Dxil],
            ..Default::default()
        },
    )
    .unwrap();
    if let Some((_, why)) = output.unavailable.first() {
        return skip("dxc", why);
    }
    let blobs: Vec<_> = output.entry_points.iter().flat_map(|e| &e.blobs).collect();
    assert_eq!(blobs.len(), 2);
    for blob in blobs {
        assert_eq!(&blob.code[..4], b"DXBC");
        let digest = &blob.code[4..20];
        assert_ne!(digest, [0; 16], "unsigned DXIL");
        assert_ne!(digest, [2; 16], "DXC preview validation bypass");
    }
}

#[cfg(windows)]
#[test]
fn dxc_never_loads_an_external_validator() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut std::ffi::c_void;
    }
    let shader = parse(COMPUTE);
    let output = generate(
        &shader,
        &Request {
            layout: compute_layout(),
            backends: vec![Backend::Dxil],
            ..Default::default()
        },
    )
    .unwrap();
    if let Some((_, why)) = output.unavailable.first() {
        return skip("dxc", why);
    }
    assert!(!output.entry_points[0].blobs.is_empty());
    let name: Vec<u16> = "dxil.dll\0".encode_utf16().collect();
    // SAFETY: a NUL-terminated name; the handle is only compared with null.
    assert!(unsafe { GetModuleHandleW(name.as_ptr()) }.is_null());
}

#[test]
fn dx12_vertex_blobs_follow_the_fragment_inputs() {
    let shader = parse(SCENE);
    let layout = scene_layout();
    let inputs = |name: &str| {
        shader
            .entry_points()
            .into_iter()
            .find(|e| e.name == name)
            .unwrap()
            .input_locations
            .unwrap()
    };
    assert_eq!(inputs("fs"), [0, 1, 2]);
    assert_eq!(inputs("fs_subset"), [0, 1]);
    assert_eq!(inputs("main"), [1, 2]);

    let hlsl = |set: Option<&[u32]>| shader.hlsl(&layout, "vs", set, false).unwrap().0;
    assert_ne!(hlsl(Some(&[0, 1])), hlsl(Some(&[0, 1, 2])));
    assert_ne!(hlsl(Some(&[1, 2])), hlsl(Some(&[0, 1, 2])));
    assert_eq!(hlsl(Some(&[0, 1, 2])), hlsl(None));

    let keys = |vertex| {
        let output = generate(
            &shader,
            &Request {
                layout: scene_layout(),
                backends: vec![Backend::Dxil],
                entry_points: vec!["vs".into()],
                vertex,
                ..Default::default()
            },
        )
        .unwrap();
        if let Some((_, why)) = output.unavailable.first() {
            skip("dxc", why);
            return None;
        }
        let vs = &output.entry_points[0];
        assert!(vs.no_blob.is_empty(), "{:?}", vs.no_blob);
        Some(vs.blobs.iter().map(|b| b.key.clone()).collect::<Vec<_>>())
    };
    let set = |s: &[u32]| BlobKey::FragmentInputs(Some(s.to_vec()));
    let Some(default) = keys(Default::default()) else {
        return;
    };
    assert_eq!(default, [set(&[0, 1, 2]), set(&[0, 1]), set(&[1, 2])]);
    let explicit = keys(
        [(
            "vs".to_owned(),
            VertexVariants {
                fragment_inputs: vec![vec![2, 1], vec![0]],
                depth_only: true,
                ..Default::default()
            },
        )]
        .into(),
    )
    .unwrap();
    assert_eq!(
        explicit,
        [set(&[1, 2]), set(&[0]), BlobKey::FragmentInputs(None)]
    );
}

#[test]
fn entry_point_names_follow_each_backend() {
    let shader = parse(SCENE);
    let layout = scene_layout();
    let (_, msl) = shader
        .msl(&layout, "main", None, redslang::codegen::MSL_VERSION)
        .unwrap();
    assert_ne!(msl, "main");
    let (_, hlsl) = shader.hlsl(&layout, "fs", None, false).unwrap();
    assert_eq!(hlsl, "fs");
}

#[test]
fn metal_blobs_skip_what_wgpu_does_not_provide_for_passthrough() {
    let shader = parse(COMPUTE);
    assert_eq!(
        shader.metal_blocker("cs", None),
        Some(NoBlobReason::WorkgroupMemory)
    );
    assert_eq!(shader.metal_blocker("cs_fixed", None), None);
    let runtime_only = parse(
        "@group(0) @binding(0) var<storage, read_write> data: array<u32>;
         @compute @workgroup_size(1) fn cs() { data[0] = arrayLength(&data); }",
    );
    assert_eq!(
        runtime_only.metal_blocker("cs", None),
        Some(NoBlobReason::RuntimeSizedArray)
    );

    let unused_array = parse(
        "@group(0) @binding(0) var<storage, read> unused: array<f32>;
         @vertex fn vs(@location(0) p: vec4f) -> @builtin(position) vec4f { return p; }",
    );
    let pulled = MetalVertex {
        buffers: vec![Some(buffer(16, VertexStepMode::Vertex, &[(0, 0)]))],
        points: false,
    };
    assert_eq!(unused_array.metal_blocker("vs", None), None);
    assert_eq!(
        unused_array.metal_blocker("vs", Some(&pulled)),
        Some(NoBlobReason::BufferSizes)
    );
    let compacted = parse(
        "@group(0) @binding(0) var<storage, read> unused: array<f32>;
         @vertex fn vs(@location(0) p: vec4f) -> @builtin(position) vec4f { return p; }
         @fragment fn fs() -> @location(0) vec4f { return vec4f(unused[0]); }",
    );
    assert_eq!(compacted.metal_blocker("vs", Some(&pulled)), None);
}

#[test]
fn metal_vertex_buffers_without_attributes_are_empty_slots() {
    let position = buffer(16, VertexStepMode::Vertex, &[(0, 0)]);
    let color = buffer(32, VertexStepMode::Instance, &[(1, 16)]);
    let given = MetalVertex {
        buffers: vec![
            Some(position.clone()),
            Some(buffer(8, VertexStepMode::Vertex, &[])),
            Some(color.clone()),
            Some(buffer(8, VertexStepMode::Vertex, &[])),
            None,
        ],
        points: false,
    };
    let normalized = MetalVertex {
        buffers: vec![Some(position), None, Some(color)],
        points: false,
    };
    assert_eq!(given.normalized(), normalized);
    let shader = parse(
        "@vertex fn vs(@location(0) p: vec4f, @location(1) c: vec4f) -> @builtin(position) vec4f {
             return p * c;
         }",
    );
    let layout = PipelineLayout::default();
    assert_eq!(
        shader.msl(&layout, "vs", Some(&given), (2, 4)).unwrap(),
        shader
            .msl(&layout, "vs", Some(&normalized), (2, 4))
            .unwrap()
    );
}

#[test]
fn the_layout_must_cover_what_an_entry_point_uses() {
    let shader = parse(SCENE);
    let mut missing = scene_layout();
    missing.bind_groups[1].retain(|e| e.binding != 7);
    assert!(matches!(
        shader.check_layout(&missing, "fs"),
        Err(Error::Layout(_))
    ));
    assert!(shader.check_layout(&missing, "vs").is_ok());

    let mut hidden = scene_layout();
    hidden.bind_groups[0][0].visibility = Stages::FRAGMENT;
    assert!(matches!(
        shader.check_layout(&hidden, "vs"),
        Err(Error::Layout(_))
    ));

    let mut wrong_kind = scene_layout();
    wrong_kind.bind_groups[1][1].ty = BindingType::Texture;
    assert!(matches!(
        shader.check_layout(&wrong_kind, "fs"),
        Err(Error::Layout(_))
    ));

    let mut array = scene_layout();
    array.bind_groups[1][0].count = NonZeroU32::new(2);
    assert!(matches!(
        shader.check_layout(&array, "fs"),
        Err(Error::Layout(_))
    ));

    let mut twice = scene_layout();
    twice.bind_groups[2].push(entry(5, Stages::FRAGMENT, BindingType::Sampler));
    let request = Request {
        layout: twice,
        backends: vec![Backend::Spirv],
        ..Default::default()
    };
    assert!(matches!(generate(&shader, &request), Err(Error::Layout(_))));
}

#[test]
fn immediates_must_fit_the_layout() {
    let shader = Shader::parse(
        "struct Push { a: vec4f, b: vec4f }
         var<immediate> push: Push;
         @compute @workgroup_size(1) fn cs() { _ = push.b; }",
        &ParseOptions {
            capabilities: vec!["IMMEDIATES".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let layout = |immediate_size| PipelineLayout {
        bind_groups: Vec::new(),
        immediate_size,
    };
    assert!(matches!(
        shader.check_layout(&layout(16), "cs"),
        Err(Error::Layout(_))
    ));
    assert!(shader.check_layout(&layout(32), "cs").is_ok());
}

#[test]
fn the_layout_hash_ignores_entry_order_only() {
    let layout = scene_layout();
    let mut reordered = scene_layout();
    reordered.bind_groups[2].reverse();
    assert_eq!(layout.hash(), reordered.hash());
    let mut gap = scene_layout();
    gap.bind_groups.insert(1, Vec::new());
    assert_ne!(layout.hash(), gap.hash());
    let mut immediates = scene_layout();
    immediates.immediate_size = 16;
    assert_ne!(layout.hash(), immediates.hash());
}

#[test]
fn subgroups_raise_the_spirv_version_and_are_blanked_only_when_asked() {
    let source = "enable subgroups;
        @group(0) @binding(0) var<storage, read_write> data: array<u32, 64>;
        @compute @workgroup_size(64) fn cs(@builtin(local_invocation_index) i: u32) {
            data[i] = subgroupAdd(i);
        }";
    assert!(matches!(
        Shader::parse(source, &ParseOptions::default()),
        Err(Error::Parse(_))
    ));
    let subgroups = ParseOptions {
        subgroups: true,
        ..Default::default()
    };
    let shader = Shader::parse(source, &subgroups).unwrap();
    let layout = PipelineLayout {
        bind_groups: vec![vec![entry(0, Stages::COMPUTE, storage(false))]],
        immediate_size: 0,
    };
    assert_eq!(shader.spirv(&layout, "cs").unwrap()[1], 0x0001_0300);
    let plain = parse(
        "@group(0) @binding(0) var<storage, read_write> data: array<u32, 64>;
         @compute @workgroup_size(64) fn cs(@builtin(local_invocation_index) i: u32) {
             data[i] = i;
         }",
    );
    assert_eq!(plain.spirv(&layout, "cs").unwrap()[1], 0x0001_0000);

    let barrier = "enable subgroups;
        @compute @workgroup_size(64) fn cs() { subgroupBarrier(); }";
    assert!(Shader::parse(barrier, &subgroups).is_err());
    let with_barrier = ParseOptions {
        capabilities: vec!["SUBGROUP_BARRIER".into()],
        subgroups: true,
    };
    assert!(Shader::parse(barrier, &with_barrier).is_ok());
}

#[test]
fn unsupported_stages_get_no_blob() {
    let shader = Shader::parse(
        "enable wgpu_mesh_shader;
         var<task_payload> payload: u32;
         @task @payload(payload) @workgroup_size(1)
         fn ts() -> @builtin(mesh_task_size) vec3<u32> {
             payload = 1u;
             return vec3(1u, 1u, 1u);
         }
         @group(0) @binding(0) var<storage, read_write> data: array<u32, 4>;
         @compute @workgroup_size(4) fn cs(@builtin(local_invocation_index) i: u32) {
             data[i] = i;
         }",
        &ParseOptions {
            capabilities: vec!["MESH_SHADER".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let output = generate(
        &shader,
        &Request {
            layout: PipelineLayout {
                bind_groups: vec![vec![entry(0, Stages::COMPUTE, storage(false))]],
                immediate_size: 0,
            },
            backends: vec![Backend::Spirv],
            ..Default::default()
        },
    )
    .unwrap();
    let ts = &output.entry_points[0];
    assert_eq!(ts.entry_point.stage, Stage::Unsupported("task"));
    assert!(ts.blobs.is_empty());
    assert_eq!(ts.no_blob[0].reason, NoBlobReason::UnsupportedStage);
    assert_eq!(output.entry_points[1].blobs.len(), 1);
}
