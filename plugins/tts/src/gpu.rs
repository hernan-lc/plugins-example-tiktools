//! Hardware execution provider selection, adapted from SonicBoom's
//! `onnx_runtime.rs` (same authors' upstream reference). Vulkan — ORT's
//! WebGPU EP backed by Dawn — is the default GPU path on Linux; CPU remains
//! the implicit final fallback inside ONNX Runtime.

use ort::ep::ExecutionProviderDispatch;
use ort::session::builder::SessionBuilder;

/// Everything that creates or runs GPU sessions holds this lock: concurrent
/// Dawn execution faulted inside the driver on RADV and D3D12. CPU-only work
/// does not need it, but taking it unconditionally keeps the rules simple and
/// synthesis is already serialized upstream.
pub fn gpu_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Hardware execution providers in priority order. CPU is not listed: it is
/// ORT's implicit final fallback. `TIKTOOLS_TTS_EP=cpu` forces CPU-only
/// inference for debugging or machines without a working driver.
pub fn execution_providers() -> Vec<ExecutionProviderDispatch> {
    let force_cpu =
        std::env::var("TIKTOOLS_TTS_EP").is_ok_and(|value| value.eq_ignore_ascii_case("cpu"));
    #[allow(unused_mut)]
    let mut providers = Vec::new();
    let _ = force_cpu;

    #[cfg(not(target_os = "android"))]
    if !force_cpu {
        use ort::ep::{webgpu::BufferCacheMode, WebGPU};
        // The default bucket cache returned corrupt dynamic-shape decoder
        // output on some RADV drivers upstream, so the modes stay tunable:
        // `TIKTOOLS_TTS_WEBGPU_BUFFER_CACHE=disabled|lazy|simple|bucket`.
        let cache = match std::env::var("TIKTOOLS_TTS_WEBGPU_BUFFER_CACHE")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "disabled" | "off" => BufferCacheMode::Disabled,
            "lazy" | "lazyrelease" => BufferCacheMode::LazyRelease,
            "simple" => BufferCacheMode::Simple,
            _ => BufferCacheMode::Bucket,
        };
        let ep = WebGPU::default()
            .with_storage_buffer_cache_mode(cache)
            .with_uniform_buffer_cache_mode(cache)
            .with_query_resolve_buffer_cache_mode(cache)
            .with_default_buffer_cache_mode(cache);
        #[cfg(target_os = "linux")]
        let ep = ep.with_dawn_backend_type(ort::ep::webgpu::DawnBackendType::Vulkan);
        #[cfg(target_os = "windows")]
        let ep = ep.with_dawn_backend_type(ort::ep::webgpu::DawnBackendType::D3D12);
        providers.push(ep.build().error_on_failure());
    }

    providers
}

/// A session builder plus whether a hardware EP was actually registered.
pub struct GpuSessionBuilder {
    pub builder: SessionBuilder,
    pub gpu: bool,
}

/// Attach the hardware execution providers to a session builder. Each EP is
/// registered separately with `error_on_failure`, so a missing or unusable
/// GPU is detected instead of silently producing a CPU session advertised as
/// GPU; a failed registration leaves the builder unchanged and the session
/// commits on CPU.
pub fn with_gpu(builder: SessionBuilder) -> GpuSessionBuilder {
    let mut builder = builder;
    let mut gpu = false;
    for ep in execution_providers() {
        builder = match builder.with_execution_providers([ep]) {
            Ok(ok) => {
                gpu = true;
                ok
            }
            Err(error) => {
                eprintln!(
                    "tts: GPU execution provider setup failed ({error}); falling back to CPU"
                );
                error.recover()
            }
        };
    }
    GpuSessionBuilder { builder, gpu }
}

#[cfg(test)]
mod tests {
    #[test]
    fn webgpu_registration_is_detected_or_recovered() {
        // Registration must never panic or corrupt the builder: on a Vulkan
        // machine the gpu flag comes back true, elsewhere the builder
        // recovers and commits on CPU.
        let environment = crate::engine::environment().expect("ort environment");
        let builder =
            ort::session::Session::builder(&environment).expect("session builder");
        let gpu = super::with_gpu(builder);
        eprintln!("webgpu ep registered: {}", gpu.gpu);
    }
}
