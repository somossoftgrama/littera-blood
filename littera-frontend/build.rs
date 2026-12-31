fn main() {
    // Link the Blood static library built in ../littera-vt.
    println!("cargo:rustc-link-search=native=../littera-vt");
    println!("cargo:rustc-link-lib=static=littera_vt");

    // System libraries the Blood runtime needs on Linux.
    println!("cargo:rustc-link-lib=dylib=pthread");
    println!("cargo:rustc-link-lib=dylib=m");
    println!("cargo:rustc-link-lib=dylib=dl");
    println!("cargo:rerun-if-changed=../littera-vt/liblittera_vt.a");
}
