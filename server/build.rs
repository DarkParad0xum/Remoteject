//! Bettet unter Windows das Programmsymbol und Versionsangaben in remoteject-server.exe ein.
//! Unter Linux (Docker) passiert hier nichts, dort fehlt auch assets/ (.dockerignore).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
            return;
        }
        println!("cargo:rerun-if-changed=../assets/remoteject.ico");
        let ico = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/remoteject.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon(ico.to_str().expect("Pfad"));
        res.set("FileDescription", "Remoteject-Server");
        res.set("ProductName", "Remoteject");
        res.set("OriginalFilename", "remoteject-server.exe");
        if let Err(e) = res.compile() {
            println!("cargo:warning=Programmsymbol nicht eingebettet: {e}");
        }
    }
}
