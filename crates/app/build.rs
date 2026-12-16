//! Embeds the application icon and Windows version metadata into `key-companion.exe`.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/app.ico");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/app.ico")
            .set("ProductName", "Key Companion")
            .set("FileDescription", "Key Companion — CLI & Audio Diagnostics")
            .set("InternalName", "key-companion")
            .set("OriginalFilename", "key-companion.exe");
        if let Err(error) = res.compile() {
            panic!("failed to compile Windows resource file: {error}");
        }
    }
}
