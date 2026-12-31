fn main() {
    // Linker search path for the Blood static library. Override with
    // LITTERA_VT_DIR when the library lives elsewhere (cross builds, CI).
    let vt_dir = std::env::var("LITTERA_VT_DIR").unwrap_or_else(|_| "../littera-vt".to_string());
    println!("cargo:rustc-link-search=native={vt_dir}");
    println!("cargo:rustc-link-lib=static=littera_vt");
    println!("cargo:rerun-if-changed={vt_dir}/liblittera_vt.a");
    println!("cargo:rerun-if-env-changed=LITTERA_VT_DIR");

    // System libraries the Blood runtime needs, per target OS.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    match target_os.as_str() {
        "windows" => {}
        "macos" | "ios" => {
            println!("cargo:rustc-link-lib=dylib=c");
        }
        _ => {
            println!("cargo:rustc-link-lib=dylib=pthread");
            println!("cargo:rustc-link-lib=dylib=m");
            println!("cargo:rustc-link-lib=dylib=dl");
        }
    }
}
