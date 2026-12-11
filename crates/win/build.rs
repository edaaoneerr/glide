//! Embeds the app icon into glide.exe.  Only the MSVC toolchain (what the
//! release build uses) has a resource compiler for sure; other builds (the
//! Linux type-check in CI) simply go without an icon.

fn main() {
    println!("cargo:rerun-if-changed=glide.rc");
    println!("cargo:rerun-if-changed=../../packaging/icons/glide.ico");
    let target = std::env::var("TARGET").unwrap_or_default();
    if target.contains("windows") && target.contains("msvc") {
        embed_resource::compile("glide.rc", embed_resource::NONE).manifest_optional().unwrap();
    }
}
