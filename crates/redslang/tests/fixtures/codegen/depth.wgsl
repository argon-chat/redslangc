struct VOut {
  @builtin(position) pos: vec4f,
  @location(0) color: vec4f,
}

@vertex fn vs(@builtin(instance_index) ii: u32, @location(0) p: vec2f, @location(1) c: vec4f) -> VOut {
  var o: VOut;
  o.pos = vec4f(p + vec2f(f32(ii) * 0.1, 0.0), 0.8 - f32(ii) * 0.3, 1.0);
  o.color = c;
  return o;
}

struct FOut {
  @builtin(frag_depth) depth: f32,
  @location(0) color: vec4f,
}

// Conservative depth, which naga's HLSL writer drops for a multisampled pipeline.
@fragment @early_depth_test(less_equal) fn fs(i: VOut) -> FOut {
  var o: FOut;
  o.depth = i.pos.z * (0.5 + 0.5 * i.color.x);
  o.color = i.color;
  return o;
}
