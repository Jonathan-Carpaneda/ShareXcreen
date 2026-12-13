fn main() {
    println!("cargo:rerun-if-changed=../../assets/sharexcreen.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/sharexcreen.ico");
        res.set("ProductName", "ShareXcreen Setup & Updater");
        res.set("FileDescription", "Instalador, Atualizador e Desinstalador do ShareXcreen");
        res.compile()
            .expect("Falha ao embutir recurso de ícone Windows em sxc-installer");
    }
}
