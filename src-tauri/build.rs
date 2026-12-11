fn main() {
    if std::env::var("TARGET").as_deref() == Ok("x86_64-pc-windows-msvc") {
        // Resolve these imports before Tauri 1.x's windows.lib can bind them to vertdll.dll.
        println!("cargo:rustc-link-lib=dylib=synchronization");
        for symbol in ["WaitOnAddress", "WakeByAddressAll", "WakeByAddressSingle"] {
            println!("cargo:rustc-link-arg=/INCLUDE:__imp_{symbol}");
        }
    }
    tauri_build::build()
}
