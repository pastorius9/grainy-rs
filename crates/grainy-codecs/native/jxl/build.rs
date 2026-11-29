use std::{env, fs, path::PathBuf, process::Command};

pub fn build() {
    const ARCHIVE: &str = "vendor/libjxl/libjxl-0.13.0.tar.gz";
    println!("cargo:rerun-if-changed={ARCHIVE}");
    println!("cargo:rerun-if-env-changed=CMAKE");
    println!("cargo:rerun-if-env-changed=MACOSX_DEPLOYMENT_TARGET");
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let build = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("jxl");
    fs::create_dir_all(&build).unwrap();
    let target = env::var("TARGET").unwrap();
    let msvc = target.ends_with("-msvc");
    let cmake = env::var_os("CMAKE")
        .map(PathBuf::from)
        .or_else(|| {
            if !msvc {
                return None;
            }
            let msbuild = cc::windows_registry::find_tool(&target, "msbuild.exe")?;
            msbuild
                .path()
                .ancestors()
                .map(|p| p.join("Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe"))
                .find(|p| p.is_file())
        })
        .unwrap_or_else(|| PathBuf::from("cmake"));
    let run = |args: &[&str]| {
        let status = Command::new(&cmake).current_dir(&build).args(args).status().expect("run CMake for libjxl");
        assert!(status.success(), "CMake failed: {args:?}");
    };
    run(&["-E", "tar", "xf", root.join(ARCHIVE).to_str().unwrap()]);
    // libjxl normally replaces a supplied representable ICC with enumerated colour fields in XYB
    // files. Grainy preserves the actual profile (including its description and ancillary tags).
    let encoder = build.join("libjxl/lib/jxl/encode.cc");
    let upstream = fs::read_to_string(&encoder).unwrap();
    let omit_profile = "enc->metadata.m.color_encoding.DecideIfWantICC(enc->cms);";
    assert_eq!(upstream.matches(omit_profile).count(), 1, "review ICC preservation on libjxl updates");
    fs::write(encoder, upstream.replace(omit_profile, "/* Preserve the explicitly supplied ICC. */")).unwrap();
    let src = root.join("native/jxl");
    let mut config = vec!["-S", src.to_str().unwrap(), "-B", ".", "-DCMAKE_BUILD_TYPE=Release"];
    if msvc {
        config.extend(["-A", "x64"]);
        if env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default().split(',').any(|f| f == "crt-static") {
            config.push("-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded");
        }
    }
    if target.ends_with("-apple-darwin") {
        config.push("-DCMAKE_SYSTEM_NAME=Darwin");
        config.push(if target.starts_with("aarch64") {
            "-DCMAKE_SYSTEM_PROCESSOR=arm64"
        } else {
            "-DCMAKE_SYSTEM_PROCESSOR=x86_64"
        });
        config.push(if target.starts_with("aarch64") {
            "-DCMAKE_OSX_ARCHITECTURES=arm64"
        } else {
            "-DCMAKE_OSX_ARCHITECTURES=x86_64"
        });
        println!("cargo:rustc-link-lib=c++");
    } else if !msvc {
        println!("cargo:rustc-link-lib=stdc++");
    }
    run(&config);
    run(&["--build", ".", "--config", "Release", "--target", "grainy_jxl", "--parallel", "4"]);
    let archives = build.join("archives");
    println!("cargo:rustc-link-search=native={}", archives.display());
    for lib in ["grainy_jxl", "jxl", "jxl_cms", "jxl_threads", "hwy", "brotlienc", "brotlidec", "brotlicommon"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
}
