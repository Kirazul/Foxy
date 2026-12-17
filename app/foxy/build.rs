//! Embeds the Windows manifest (modern common controls v6, per-monitor DPI v2, UTF-8, long paths, "as invoker":
//! Foxy never asks for admin rights), the app icon and the version info shown in Explorer and Task Manager.

use embed_manifest::{embed_manifest, new_manifest};

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_manifest(new_manifest("Foxy.Agent")).expect("unable to embed the Windows manifest");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../installer/foxy.ico")
            .set("ProductName", "Foxy")
            .set("FileDescription", "Foxy - uses your PC like a person")
            .set("CompanyName", "Foxy")
            .set("LegalCopyright", "Apache-2.0");
        res.compile().expect("unable to embed the icon and version info");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../installer/foxy.ico");
}
