//! Build script: compiles the Slint UI and embeds the Windows resources (icon, version info).

fn main() {
    println!("cargo:rerun-if-changed=ui");
    println!("cargo:rerun-if-changed=assets");
    slint_build::compile("ui/app.slint").expect("Slint compilation failed");
    embed_resource::compile("assets/mighty-clicker.rc", embed_resource::NONE)
        .manifest_optional()
        .expect("Failed to compile Windows resources");
}
