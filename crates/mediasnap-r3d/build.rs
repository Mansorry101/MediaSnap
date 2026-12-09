use std::path::{Path, PathBuf};

fn find_r3d_sdk_dir(manifest_dir: &Path) -> Option<PathBuf> {
    if let Ok(env_dir) = std::env::var("R3DSDK_DIR") {
        let p = PathBuf::from(env_dir);
        if p.join("Include").join("R3DSDK.h").is_file() {
            return Some(p);
        }
    }

    let third_party = manifest_dir.join("..").join("..").join("third_party");
    if let Ok(entries) = std::fs::read_dir(&third_party) {
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join("Include").join("R3DSDK.h").is_file())
            .collect();
        candidates.sort();
        if let Some(best) = candidates.pop() {
            return Some(best);
        }
    }
    None
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_r3d_sdk)");
    println!("cargo:rerun-if-env-changed=R3DSDK_DIR");
    println!("cargo:rerun-if-changed=csrc/bridge.cpp");

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let Some(sdk_dir) = find_r3d_sdk_dir(&manifest_dir) else {
        println!(
            "cargo:warning=RED R3D SDK not found in third_party/ (or R3DSDK_DIR); building without native R3D SDK support"
        );
        return;
    };

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    let (lib_dir, lib_name) = match (target_os.as_str(), target_arch.as_str()) {
        ("windows", "x86_64") => {
            let dir = sdk_dir.join("Lib").join("win64");
            // Match our static CRT (+crt-static / /MT) build on MSVC
            let lib = if dir.join("R3DSDK-2017MT.lib").is_file() {
                "R3DSDK-2017MT"
            } else {
                "R3DSDK-2015MT"
            };
            (dir, lib)
        }
        ("windows", "aarch64") => (sdk_dir.join("Lib").join("winarm64"), "R3DSDK-2022MT"),
        ("macos", _) => (sdk_dir.join("Lib").join("mac64"), "R3DSDK-libcpp"),
        ("linux", "x86_64") => (sdk_dir.join("Lib").join("linux64"), "R3DSDKPIC-cpp11"),
        _ => {
            println!("cargo:warning=Unsupported target for R3D SDK: {target_os}/{target_arch}");
            return;
        }
    };

    let lib_file_win = lib_dir.join(format!("{lib_name}.lib"));
    let lib_file_unix = lib_dir.join(format!("lib{lib_name}.a"));
    if !lib_file_win.is_file() && !lib_file_unix.is_file() {
        println!(
            "cargo:warning=R3D SDK static library not found in {} (expected {lib_name})",
            lib_dir.display()
        );
        return;
    }

    let mut build = cc::Build::new();
    build
        .cpp(true)
        .include(sdk_dir.join("Include"))
        .file(manifest_dir.join("csrc").join("bridge.cpp"))
        .warnings(false);

    if target_env == "msvc" {
        build.static_crt(true);
        build.flag("/EHsc");
        build.flag("/O2");
    } else {
        build.flag("-std=c++11");
        build.flag("-O2");
    }

    build.compile("mediasnap_r3d_bridge");

    println!("cargo:rustc-cfg=has_r3d_sdk");
    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static={lib_name}");

    if target_os == "macos" {
        println!("cargo:rustc-link-lib=c++");
    } else if target_os == "linux" {
        println!("cargo:rustc-link-lib=stdc++");
        println!("cargo:rustc-link-lib=dl");
    }
}
