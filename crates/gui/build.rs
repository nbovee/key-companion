//! Embeds the application icon and Windows version metadata into `key-companion-gui.exe`.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/app.ico");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/app.ico")
            .set("ProductName", "Key Companion")
            .set("FileDescription", "Key Companion — Rotary Audio Controller")
            .set("InternalName", "key-companion-gui")
            .set("OriginalFilename", "key-companion-gui.exe");
        if let Err(error) = res.compile() {
            panic!("failed to compile Windows resource file: {error}");
        }
    }
}
