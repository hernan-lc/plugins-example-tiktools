fn main() {
    // Shared native dependencies (ORT WebGPU EP and companions) load their
    // shared objects as hard NEEDED entries. Without an rpath the loader
    // never looks next to the binary, so the plugin only started inside
    // target/. `$ORIGIN` makes the staged install location self-contained.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN");
    }
}
