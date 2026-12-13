fn main() {
    println!("cargo:rerun-if-changed=../../assets/sharexcreen.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/sharexcreen.ico");
        res.set("ProductName", "Instalador ShareXcreen");
        res.set("FileDescription", "Instalador Oficial do ShareXcreen");
        res.set("OriginalFilename", "ShareXcreen-Setup.exe");
        res.compile()
            .expect("Falha ao embutir recurso de ícone Windows em ShareXcreen-Setup.exe");
    }
}
