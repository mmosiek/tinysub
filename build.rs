use std::path::PathBuf;
use std::{env, fs};

fn main() {
    slint_build::compile("ui/main.slint").expect("failed to compile the user interface");

    if env::var("CARGO_CFG_TARGET_OS").unwrap() == "macos" {
        // Homebrew's libraries are not in the linker's search path.
        println!("cargo:rustc-link-search=native=/opt/homebrew/lib");
    }

    if env::var("CARGO_CFG_WINDOWS").is_ok() {
        let mpv = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("mpv-dev");
        println!("cargo:rustc-link-search=native={}", mpv.display());
        println!("cargo:rerun-if-changed=mpv-dev");

        // OUT_DIR is somewhere in target/<profile>/build, and the executable goes to target/<profile>.
        let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
        let build_dir = out_dir.ancestors().find(|dir| dir.ends_with("build")).unwrap();
        fs::copy(mpv.join("libmpv-2.dll"), build_dir.with_file_name("libmpv-2.dll"))
            .expect("mpv-dev/libmpv-2.dll is missing, see BUILDING.md");

        winresource::WindowsResource::new().set_icon("assets/tinysub.ico").compile().expect("failed to add the icon");
    }
}
