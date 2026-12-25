// gpui_renderer_d3d11 0.3 generates empty shader files for debug builds
// cross-compiled without fxc. They link, but cannot render a single frame.
fn check_windows_shaders() {
    println!("cargo:rerun-if-env-changed=GPUI_SHADERS_DIR");
    let Some(dir) = std::env::var_os("GPUI_SHADERS_DIR") else {
        if cfg!(windows) {
            return; // The renderer invokes the Windows SDK's fxc directly.
        }
        panic!(
            "Set GPUI_SHADERS_DIR to the compiled gpui_renderer_d3d11 shaders before cross-compiling BlackPearl for Windows. See the GPUI README."
        );
    };
    let dir = std::path::Path::new(&dir);
    for module in [
        "quad",
        "opaque_quad",
        "shadow",
        "path_tile",
        "underline",
        "monochrome_sprite",
        "subpixel_sprite",
        "polychrome_sprite",
    ] {
        for stage in ["vs", "ps"] {
            let path = dir.join(format!("{module}_{stage}.cso"));
            println!("cargo:rerun-if-changed={}", path.display());
            let bytes = std::fs::read(&path)
                .unwrap_or_else(|error| panic!("Cannot read {}: {error}", path.display()));
            assert!(
                bytes.starts_with(b"DXBC")
                    && bytes.len() >= 32
                    && u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize
                        == bytes.len(),
                "Missing or invalid Direct3D shader in {}",
                path.display()
            );
        }
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        check_windows_shaders();
        println!("cargo:rerun-if-changed=app.rc");
        println!("cargo:rerun-if-changed=../BlackPearl.Desktop/Assets/BlackPearl.ico");
        embed_resource::compile("app.rc", embed_resource::NONE)
            .manifest_required()
            .expect("Embed the original BlackPearl icon");
    }
}
