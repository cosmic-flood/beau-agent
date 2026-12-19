fn main() {
    println!("cargo:rerun-if-changed=assets/translator.ico");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    winresource::WindowsResource::new()
        .set_icon("assets/translator.ico")
        .set_manifest_file("assets/app.manifest")
        .set("FileDescription", "划词翻译")
        .compile()
        .expect("Windows SDK resource compiler is required");
}
