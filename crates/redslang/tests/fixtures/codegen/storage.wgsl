@group(0) @binding(0) var out_tex: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(1) var in_tex: texture_storage_2d<r32float, read>;
@group(2) @binding(3) var<storage, read> weights: array<f32, 256>;

// Storage textures, with group 1 left empty.
@compute @workgroup_size(8, 8) fn cs(@builtin(global_invocation_id) g: vec3u) {
  let v = textureLoad(in_tex, g.xy).x * weights[(g.x + g.y * 8u) % 256u];
  textureStore(out_tex, g.xy, vec4f(fract(v), fract(v * 3.0), f32(g.x) / 64.0, 1.0));
}
