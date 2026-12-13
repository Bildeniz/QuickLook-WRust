use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=windows.manifest");
    println!("cargo:rerun-if-changed=windows.rc");
    println!("cargo:rerun-if-changed=assets/quicklook-wrust.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        embed_resource::compile_for("windows.rc", ["quicklook-wrust"], embed_resource::NONE)
            .manifest_required()
            .expect("compile Windows application icon");
        let manifest = PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest directory"),
        )
        .join("windows.manifest");
        println!("cargo:rustc-link-arg-bin=quicklook-wrust=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=quicklook-wrust=/MANIFESTINPUT:{}",
            manifest.display()
        );
    }
}
