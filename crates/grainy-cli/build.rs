#[cfg(all(windows, target_env = "msvc"))]
#[path = "../windows_resource.rs"]
mod windows_resource;

fn main() {
    #[cfg(all(windows, target_env = "msvc"))]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        windows_resource::embed("grainy-cli.exe", "Grainy RS command-line renderer", None);
    }
}
