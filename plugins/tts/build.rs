fn main() {
    // The ORT WebGPU EP loads libwebgpu_dawn.so as a hard NEEDED dependency.
    // ORT ships no rpath, so the binary only finds it when the loader looks
    // next to itself — required once the plugin is staged outside target/.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN");
    }
}
