fn main() {
    println!("cargo:rerun-if-changed=../../assets/sharexcreen.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/sharexcreen.ico");
        res.set("ProductName", "ShareXcreen");
        res.set(
            "FileDescription",
            "ShareXcreen — Compartilhamento de Tela e Áudio P2P",
        );
        res.set("OriginalFilename", "sharexcreen.exe");
        res.compile()
            .expect("Falha ao embutir recurso de ícone Windows em sharexcreen.exe");
    }
}
