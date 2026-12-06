struct Params {
  scale: f32,
  bias: f32,
  pad0: f32,
  pad1: f32,
}
@group(0) @binding(0) var<storage, read> input: array<f32>;
@group(0) @binding(1) var<storage, read_write> output: array<f32>;
@group(0) @binding(2) var<uniform> params: Params;
@group(1) @binding(0) var<storage, read_write> fixed_out: array<f32, 256>;
@group(1) @binding(4) var<storage, read> lut: array<f32, 64>;
var<workgroup> tile: array<f32, 64>;

// Workgroup memory and runtime-sized arrays.
@compute @workgroup_size(64) fn cs(@builtin(local_invocation_id) l: vec3u, @builtin(global_invocation_id) g: vec3u) {
  let n = arrayLength(&input);
  tile[l.x] = select(0.0, input[g.x], g.x < n);
  workgroupBarrier();
  var s = 0.0;
  for (var k = 0u; k < 64u; k++) {
    s += tile[k];
  }
  if (g.x < arrayLength(&output)) {
    output[g.x] = s * params.scale + params.bias + f32(n);
  }
}

// Fixed-size buffers only, with dynamic offsets on the uniform and the lookup table.
@compute @workgroup_size(32, 2) fn cs_fixed(@builtin(global_invocation_id) g: vec3u, @builtin(num_workgroups) groups: vec3u) {
  let i = g.y * 128u + g.x;
  if (i < 256u) {
    fixed_out[i] = lut[i % 64u] * params.scale + params.bias + f32(groups.x);
  }
}
