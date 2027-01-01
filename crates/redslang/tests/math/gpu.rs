use super::{Compiler, NAMES, Precision, Target, adapter, evaluate, f16, grid};
use wgpu::util::DeviceExt;

fn run(target: Target, p: Precision, samples: &[[f64; 10]]) -> Vec<u8> {
    let vulkan = target == Target::Spirv;
    let backend = if vulkan {
        wgpu::Backends::VULKAN
    } else {
        wgpu::Backends::DX12
    };
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = backend;
    desc.flags = wgpu::InstanceFlags::empty();
    let instance = wgpu::Instance::new(desc);
    let adapter = adapter::select(&instance, backend).expect("no matching adapter");
    eprintln!("{target:?} {p:?} on {}", adapter.get_info().name);
    let mut features = wgpu::Features::PASSTHROUGH_SHADERS;
    if vulkan {
        features |= match p {
            Precision::Double => wgpu::Features::SHADER_F64,
            Precision::Half => wgpu::Features::SHADER_F16,
            Precision::Float => wgpu::Features::empty(),
        };
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: features,
        ..Default::default()
    }))
    .unwrap();
    let output = Compiler::new()
        .unwrap()
        .compile(&p.kernel().target(target))
        .unwrap();
    let code = &output.targets[0].code;
    let mut shader = wgpu::ShaderModuleDescriptorPassthrough {
        entry_points: vec![wgpu::PassthroughShaderEntryPoint {
            name: "main".into(),
            workgroup_size: (64, 1, 1),
        }]
        .into(),
        ..Default::default()
    };
    if vulkan {
        let words: Vec<_> = code
            .chunks_exact(4)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
            .collect();
        shader.spirv = Some(words.into());
    } else {
        shader.dxil = Some(code.as_slice().into());
    }
    // SAFETY: this test compiles a fixed shader with a single storage buffer at u0/set 0,
    // ten elements per lane and exactly as many lanes as the supplied buffer can hold.
    let module = unsafe { device.create_shader_module_passthrough(shader) };
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: false },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: None,
        layout: Some(&layout),
        module: &module,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    let values = samples.iter().flatten();
    let bytes: Vec<u8> = if p == Precision::Double {
        values.flat_map(|v| v.to_le_bytes()).collect()
    } else {
        values.flat_map(|&v| (v as f32).to_le_bytes()).collect()
    };
    let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: None,
        contents: &bytes,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
    });
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }],
    });
    let read = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: buffer.size(),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    assert_eq!(samples.len() % 64, 0);
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups((samples.len() / 64) as u32, 1, 1);
    }
    encoder.copy_buffer_to_buffer(&buffer, 0, &read, 0, buffer.size());
    queue.submit([encoder.finish()]);
    read.slice(..)
        .map_async(wgpu::MapMode::Read, |r| r.unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    read.slice(..).get_mapped_range().unwrap().to_vec()
}

fn ulps(p: Precision, a: f64, b: f64) -> u64 {
    if a == b || (a.is_nan() && b.is_nan()) {
        return 0;
    }
    assert!(a.is_finite() && b.is_finite(), "{a} vs {b}");
    let bits = |x: f64| match p {
        Precision::Half => u64::from(f16::from_f64(x.abs()).to_bits()),
        Precision::Float => u64::from((x.abs() as f32).to_bits()),
        Precision::Double => x.abs().to_bits(),
    };
    if a.is_sign_negative() == b.is_sign_negative() {
        bits(a).abs_diff(bits(b))
    } else {
        bits(a) + bits(b)
    }
}

#[test]
#[ignore = "requires shader passthrough, Vulkan f16/f64 and (on Windows) DX12 and DXC"]
fn gpu_grid() {
    for p in [Precision::Half, Precision::Float, Precision::Double] {
        let samples = grid(p);
        let reference = evaluate(p, &samples);
        for target in [Target::Spirv, Target::Dxbc, Target::Dxil] {
            if !cfg!(windows) && target != Target::Spirv {
                continue;
            }
            let result = run(target, p, &samples);
            let size = if p == Precision::Double { 8 } else { 4 };
            let mut max = [0; 8];
            for (row, data) in reference.iter().zip(result.chunks_exact(size * 10)) {
                for (i, b) in data.chunks_exact(size).skip(2).enumerate() {
                    let actual = if size == 8 {
                        f64::from_le_bytes(b.try_into().unwrap())
                    } else {
                        f64::from(f32::from_le_bytes(b.try_into().unwrap()))
                    };
                    let delta = ulps(p, actual, row[2 + i]);
                    if delta > max[i] {
                        max[i] = delta;
                        if delta > 4 {
                            eprintln!(
                                "{} x={} y={} {actual} vs {}: {delta} ULP",
                                NAMES[i],
                                row[0],
                                row[1],
                                row[2 + i]
                            );
                        }
                    }
                }
            }
            eprintln!("{p:?} {target:?} ULP: {max:?}");
            assert!(max.into_iter().all(|n| n <= 4));
        }
    }
}
