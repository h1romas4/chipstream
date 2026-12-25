fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;

    println!("cargo:rerun-if-changed=THIRD_PARTY_NOTICES.md");
    let notices = std::fs::read("THIRD_PARTY_NOTICES.md")?;
    let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?)
        .join("third-party-notices.md.gz");
    let mut encoder =
        flate2::write::GzEncoder::new(std::fs::File::create(output)?, flate2::Compression::best());
    encoder.write_all(&notices)?;
    encoder.finish()?;

    println!("cargo:rerun-if-changed=assets/icon/nddrv-icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS")? == "windows" {
        if std::env::var("CARGO_CFG_TARGET_ENV")? == "msvc" {
            println!("cargo:rustc-link-arg-bin=nddrv=/SUBSYSTEM:WINDOWS");
            println!("cargo:rustc-link-arg-bin=nddrv=/ENTRY:mainCRTStartup");
        }
        winresource::WindowsResource::new()
            .set_icon("assets/icon/nddrv-icon.ico")
            .compile()?;
    }
    Ok(())
}
