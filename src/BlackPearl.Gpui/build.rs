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

// The Windows release workflow passes file names. Leave their contents out
// of build-script output, environment directives and generated Rust source.
fn provider_file(service: &str) {
    let variable = format!("BLACKPEARL_{service}_KEY_FILE");
    let flag = format!("bundled_{}_file", service.to_ascii_lowercase());
    println!("cargo:rustc-check-cfg=cfg({flag})");
    println!("cargo:rerun-if-env-changed={variable}");
    let Some(path) = std::env::var_os(&variable).filter(|s| !s.is_empty()) else {
        return;
    };
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| panic!("Cannot locate {variable}"));
    let bytes = std::fs::metadata(&path)
        .expect("Read provider key file size")
        .len();
    assert!(bytes > 0 && bytes <= 16384, "Invalid {variable} file size");
    println!("cargo:rerun-if-changed={}", path.display());
    println!(
        "cargo:rustc-env=BLACKPEARL_{service}_PATH={}",
        path.display()
    );
    println!("cargo:rustc-cfg={flag}");
}

fn main() {
    provider_file("TMDB");
    provider_file("OPENSUBTITLES");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../Directory.Build.props");
    let props =
        std::fs::read_to_string("../../Directory.Build.props").expect("Read BlackPearl version");
    let version = props
        .split_once("<Version>")
        .and_then(|(_, tail)| tail.split_once("</Version>"))
        .expect("Version in Directory.Build.props")
        .0;
    assert!(
        version.split('.').count() == 3 && version.split('.').all(|v| v.parse::<u32>().is_ok())
    );
    println!("cargo:rustc-env=BLACKPEARL_VERSION={version}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        check_windows_shaders();
        println!("cargo:rerun-if-changed=app.rc");
        println!("cargo:rerun-if-changed=../BlackPearl.Desktop/Assets/BlackPearl.ico");
        let parts = version.split('.').collect::<Vec<_>>();
        embed_resource::compile(
            "app.rc",
            [
                format!("BP_VERSION={version}"),
                format!("BP_MAJOR={}", parts[0]),
                format!("BP_MINOR={}", parts[1]),
                format!("BP_PATCH={}", parts[2]),
            ],
        )
        .manifest_required()
        .expect("Embed the original BlackPearl icon");
    }
}
