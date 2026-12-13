fn main() {
    println!("cargo:rerun-if-changed=icon.ico");
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        winresource::WindowsResource::new().set_icon("icon.ico").compile().expect("the Windows SDK adds the icon");
    }
}
