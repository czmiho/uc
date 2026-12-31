// Included by the build scripts of the programs for Windows.

/// Gives the programs of a crate their icon and says what they are and where
/// they come from. Without that, antivirus programs take them for something
/// suspicious sooner.
fn describe(what: &str, file: &str, manifest: bool) {
    use std::{env::var, fs::write, path::Path};
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../packaging/windows");
    println!("cargo::rerun-if-changed={dir}");
    let version = env!("CARGO_PKG_VERSION");
    let numbers = version.split(['-', '+']).next().unwrap().replace('.', ",");
    let path = |name: &str| format!("{dir}/{name}").replace('\\', "/");
    let mut text = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {numbers},0
PRODUCTVERSION {numbers},0
FILEOS 0x40004
FILETYPE 1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Ultimate Commander"
      VALUE "ProductName", "Ultimate Commander"
      VALUE "FileDescription", "{what}"
      VALUE "InternalName", "{file}"
      VALUE "OriginalFilename", "{file}.exe"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
      VALUE "LegalCopyright", "Free software, GPL-2.0-or-later"
      VALUE "Comments", "https://github.com/czmiho/uc"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        icon = path("icon.ico"),
    );
    if manifest {
        text += &format!("1 24 \"{}\"\n", path("helper.manifest"));
    }
    let rc = Path::new(&var("OUT_DIR").unwrap()).join("program.rc");
    write(&rc, text).unwrap();
    embed_resource::compile(&rc, embed_resource::NONE).manifest_optional().expect("the resources");
}
