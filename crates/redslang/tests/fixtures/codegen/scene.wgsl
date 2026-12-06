struct Scene {
  tint: vec4f,
  offset: vec2f,
  scale: f32,
  pad: f32,
}
@group(0) @binding(0) var<uniform> scene: Scene;
@group(1) @binding(0) var albedo: texture_2d<f32>;
@group(1) @binding(3) var linear_s: sampler;
@group(1) @binding(7) var<uniform> extra: vec4f;
@group(2) @binding(1) var detail: texture_2d<f32>;
@group(2) @binding(2) var nearest_s: sampler;
@group(2) @binding(5) var shadow: texture_depth_2d;
@group(2) @binding(6) var shadow_s: sampler_comparison;

struct VOut {
  @builtin(position) pos: vec4f,
  @location(0) uv: vec2f,
  @location(1) color: vec4f,
  @location(2) marker: vec4f,
}

@vertex fn vs(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32, @location(0) p: vec2f, @location(1) c: vec4f) -> VOut {
  var o: VOut;
  let shift = vec2f(f32(ii) * 0.25, 0.0);
  o.pos = vec4f(p * scene.scale + scene.offset + shift, 0.0, 1.0);
  o.uv = p * 0.5 + 0.5;
  o.color = c * select(1.0, 0.5, vi >= 6u);
  o.marker = vec4f(f32(vi) / 8.0, f32(ii), 0.25, 1.0);
  return o;
}

@fragment fn fs(i: VOut) -> @location(0) vec4f {
  let a = textureSample(albedo, linear_s, i.uv) * scene.tint * i.color;
  let d = textureSample(detail, nearest_s, i.uv * 3.0) * extra;
  let s = textureSampleCompareLevel(shadow, shadow_s, i.uv, 0.5);
  return a + d * s + i.marker * 0.125;
}

// Reads a subset of the varyings, in another order.
@fragment fn fs_subset(@location(1) color: vec4f, @location(0) uv: vec2f) -> @location(0) vec4f {
  return textureSample(albedo, linear_s, uv) * color;
}

// A name the HLSL and MSL writers rename.
@fragment fn main(@location(2) marker: vec4f, @location(1) color: vec4f) -> @location(0) vec4f {
  return color * 0.5 + marker * 0.5;
}
