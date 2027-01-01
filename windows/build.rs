fn main() {
    println!("cargo:rerun-if-changed=../docs/icon.png");
    #[cfg(all(windows, target_env = "msvc"))]
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    #[cfg(windows)]
    resources();
}

#[cfg(windows)]
fn resources() {
    let dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    // ICO supports a lossless, embedded 256 x 256 PNG.
    let png = include_bytes!("../docs/icon.png");
    let mut icon = vec![0, 0, 1, 0, 1, 0, 0, 0, 0, 0, 1, 0, 32, 0];
    icon.extend_from_slice(&(png.len() as u32).to_le_bytes());
    icon.extend_from_slice(&22u32.to_le_bytes());
    icon.extend_from_slice(png);
    let path = dir.join("Midulive.ico");
    std::fs::write(&path, icon).unwrap();
    let manifest_path = dir.join("Midulive.manifest");
    std::fs::write(
        &manifest_path,
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="dev.midu.Midulive" version="1.0.0.0" processorArchitecture="amd64"/>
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
    )
    .unwrap();
    let rc = dir.join("Midulive.rc");
    let path = path.display().to_string().replace('\\', "/");
    let manifest = manifest_path.display().to_string().replace('\\', "/");
    let version = env!("CARGO_PKG_VERSION");
    let tuple = format!(
        "{},{},{},0",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH")
    );
    std::fs::write(
        &rc,
        format!(
            r#"
1 ICON "{path}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {tuple}
PRODUCTVERSION {tuple}
FILEFLAGSMASK 0x3f
FILEFLAGS 2
FILEOS 0x40004
FILETYPE 1
BEGIN
 BLOCK "StringFileInfo"
 BEGIN
  BLOCK "040904b0"
  BEGIN
   VALUE "CompanyName", "midudev"
   VALUE "FileDescription", "Midulive for Windows (BETA)"
   VALUE "ProductName", "Midulive Windows BETA"
   VALUE "FileVersion", "{version}"
   VALUE "ProductVersion", "{version}"
   VALUE "OriginalFilename", "Midulive.exe"
  END
 END
 BLOCK "VarFileInfo"
 BEGIN
  VALUE "Translation", 0x409, 1200
 END
END
"#
        ),
    )
    .unwrap();
    embed_resource::compile(rc, embed_resource::NONE)
        .manifest_required()
        .expect("Windows resource compiler");
}
