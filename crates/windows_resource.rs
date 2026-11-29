use std::{env, fs, path::PathBuf, process::Command};

pub fn embed(filename: &str, description: &str, icon: Option<&str>) {
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let numbers = ["MAJOR", "MINOR", "PATCH"].map(|part| {
        env::var(format!("CARGO_PKG_VERSION_{part}")).unwrap().parse::<u16>().expect("Windows version component")
    });
    let [major, minor, patch] = numbers;
    let icon = icon.map(|path| format!("1 ICON \"{path}\"")).unwrap_or_default();
    let copyright = include_str!("../LICENSE").lines().find(|line| line.starts_with("Copyright ")).unwrap();
    let script = format!(
        r#"#include <winver.h>
{icon}
1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK VS_FFI_FILEFLAGSMASK
FILEFLAGS 0
FILEOS VOS_NT_WINDOWS32
FILETYPE VFT_APP
FILESUBTYPE 0
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "ProductName", "Grainy RS\0"
            VALUE "ProductVersion", "{version}\0"
            VALUE "FileVersion", "{version}.0\0"
            VALUE "FileDescription", "{description}\0"
            VALUE "OriginalFilename", "{filename}\0"
            VALUE "LegalCopyright", "{copyright}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
    );
    let source = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("version.rc");
    fs::write(&source, script).expect("write Windows version resource");
    compile(&source, None);
}

pub fn compile(source: impl AsRef<std::path::Path>, resource_dir: Option<&str>) {
    let resource = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("grainy.res");
    let target = env::var("TARGET").unwrap();
    let mut command = cc::windows_registry::find(&target, "rc.exe").unwrap_or_else(|| Command::new("rc.exe"));
    let source = source.as_ref().canonicalize().expect("locate Windows resource script");
    if let Some(dir) = resource_dir {
        command.current_dir(dir);
    }
    let status = command.args(["/nologo", "/fo"]).arg(&resource).arg(source).status().expect("run Windows SDK rc.exe");
    assert!(status.success(), "compile Windows resources");
    println!("cargo:rustc-link-arg-bins={}", resource.display());
}
