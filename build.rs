// Bettet Programmsymbol und Versionsangaben in die Windows-.exe ein.
// Das Symbol erzeugt assets/make_icon.py (python -I assets/make_icon.py assets).
fn main() {
    println!("cargo:rerun-if-changed=assets/remoteject.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");
    // Baudatum für Hilfe > Über; neu, sobald sich am Quelltext etwas ändert
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rustc-env=REMOTEJECT_BUILD_DATE={}", chrono::Local::now().format("%Y-%m-%d"));
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/remoteject.ico");
        res.set("FileDescription", "Remoteject");
        res.set("ProductName", "Remoteject");
        res.set("OriginalFilename", "Remoteject.exe");
        if let Err(e) = res.compile() {
            println!("cargo:warning=Programmsymbol nicht eingebettet: {e}");
        }
    }
}
