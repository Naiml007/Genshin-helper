#[cfg(windows)]
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARGO_MANIFEST_DIR");

    #[cfg(windows)]
    if std::env::var_os("CARGO_CFG_TARGET_OS").as_deref() == Some(std::ffi::OsStr::new("windows"))
    {
        let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")));

        let mut res = winresource::WindowsResource::new();
        let icon_path = manifest_dir
            .join("..")
            .join("..")
            .join("..")
            .join("assets")
            .join("icons")
            .join("app.ico");
        if icon_path.is_file() {
            println!("cargo:rerun-if-changed={}", icon_path.display());
            res.set_icon(&icon_path.to_string_lossy());
        }

        res.set("ProductName", "Genshin Helper");
        res.set("FileDescription", "Genshin Helper Native Messaging Host");
        res.set("CompanyName", "Genshin-Helper Contributors");
        res.set(
            "LegalCopyright",
            "Copyright (c) Genshin-Helper Contributors (MIT License)",
        );
        res.set("OriginalFilename", "GenshinHelperHost.exe");
        res.set("InternalName", "GenshinHelperHost");
        res.set_manifest(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="1.0.0.0" processorArchitecture="*" name="GenshinHelperHost" type="win32"/>
  <description>Genshin Helper Native Messaging Host</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
</assembly>
"#,
        );

        if let Err(err) = res.compile() {
            panic!("failed to compile Windows resource: {err}");
        }
    }
}
