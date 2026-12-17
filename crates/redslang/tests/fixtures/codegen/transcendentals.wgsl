enable wgpu_f64;

struct Results {
  single: array<f32, 7>,
  wide: array<f64, 7>,
}
@group(0) @binding(0) var<storage, read_write> results: Results;

// Function arguments keep the calls in naga's HLSL until DXC inlines them.
fn fold(x: f32, y: f64) {
  results.single = array(sin(x), cos(x), tan(x), asin(x), acos(x), exp2(x), log2(x));
  // DXIL exposes these intrinsics only at half and single precision.
  let t = f32(y);
  results.wide = array(f64(sin(t)) * y, f64(cos(t)) * y, f64(tan(t)) * y,
                       f64(asin(t)) * y, f64(acos(t)) * y, f64(exp2(t)) * y, f64(log2(t)) * y);
}

@compute @workgroup_size(1) fn cs() {
  fold(0.375, 0.68750000001);
}
