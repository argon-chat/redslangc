enable wgpu_binding_array;

var<immediate> push: vec4f;
@group(0) @binding(0) var layers: binding_array<texture_2d<f32>, 3>;
@group(0) @binding(2) var<storage, read_write> out: array<vec4f, 64>;

// Immediates and a binding array.
@compute @workgroup_size(8, 8) fn cs(@builtin(local_invocation_id) l: vec3u) {
  let texel = textureLoad(layers[1], vec2u(l.x, l.y), 0) + textureLoad(layers[2], vec2u(l.y, l.x), 0);
  out[l.y * 8u + l.x] = texel * push;
}
