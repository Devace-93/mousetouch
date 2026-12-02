//! Windows only: put the program's icon into the executable.
fn main() {
    println!("cargo:rerun-if-changed=packaging/windows");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("packaging/windows/mousetouch.rc", embed_resource::NONE).manifest_optional().unwrap();
    }
}
