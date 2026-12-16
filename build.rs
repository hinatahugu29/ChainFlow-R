fn main() {
    println!("cargo:rerun-if-changed=assets/app_icon.ico");
    #[cfg(windows)]
    {
        if std::path::Path::new("assets/app_icon.ico").exists() {
            let mut res = winresource::WindowsResource::new();
            res.set_icon("assets/app_icon.ico");
            if let Err(e) = res.compile() {
                println!("cargo:warning=Failed to embed Windows icon resource: {}", e);
            }
        }
    }
}
