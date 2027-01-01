pub fn select(instance: &wgpu::Instance, backends: wgpu::Backends) -> Option<wgpu::Adapter> {
    if let Ok(name) = std::env::var("WGPU_ADAPTER_NAME") {
        let name = name.to_lowercase();
        return pollster::block_on(instance.enumerate_adapters(backends))
            .into_iter()
            .find(|a| a.get_info().name.to_lowercase().contains(&name));
    }
    pollster::block_on(instance.request_adapter(&Default::default())).ok()
}
