//! Programmsymbol, Versionsangaben und Manifest. Das Manifest verlangt keine Adminrechte: das Tray-Symbol braucht keine, das
//! Fenster fordert sie beim Dienst selbst an (src/host.rs).

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges>
    <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
  </requestedPrivileges></security></trustInfo>
  <dependency><dependentAssembly>
    <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
  </dependentAssembly></dependency>
</assembly>"#;

fn main() {
    println!("cargo:rerun-if-changed=../../assets/remoteject.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rustc-env=BUILD_DATE={}", chrono::Local::now().format("%d.%m.%Y"));
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/remoteject.ico");
        res.set_manifest(MANIFEST);
        res.set("FileDescription", "Remoteject-Server-Manager");
        res.set("ProductName", "Remoteject");
        res.set("OriginalFilename", "Remoteject-Server-Manager.exe");
        if let Err(e) = res.compile() {
            println!("cargo:warning=Programmsymbol nicht eingebettet: {e}");
        }
    }
}
