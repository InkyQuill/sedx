fn main() {
    const SOURCE: &str = "src/file_processor/common/locale_regex.c";
    println!("cargo:rerun-if-changed={SOURCE}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu")
    {
        cc::Build::new().file(SOURCE).compile("sedx_locale_regex");
    }
}
