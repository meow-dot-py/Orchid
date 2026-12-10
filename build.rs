fn main() {
    println!("cargo:rerun-if-changed=assets/orchid.ico");
    println!("cargo:rerun-if-changed=frontend/dist");
    println!("cargo:rerun-if-changed=defaults");
    if cfg!(target_os = "windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/orchid.ico");
        res.set("ProductName", "Orchid");
        res.set("FileDescription", "Orchid Local AI Studio");
        // Branding metadata comes from Cargo.toml, never from code.
        let authors = std::env::var("CARGO_PKG_AUTHORS").unwrap_or_default();
        res.set("LegalCopyright", &format!("Copyright (c) {}", authors.replace(':', ", ")));
        if let Err(err) = res.compile() {
            panic!("Failed to compile Windows resource: {err}");
        }
    }
}
