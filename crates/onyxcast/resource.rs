// The Windows resource script for Onyxcast's programs: the icon (id 1,
// which Explorer, the taskbar and the window title bars show) and the
// version information Explorer's Properties → Details shows. Included by
// the build scripts of `onyxcast` and `onyxcast-launcher`.

/// `0.1.0-beta.2` → `0,1,0,0`: the numeric version Windows wants.
fn numeric_version(version: &str) -> String {
    let core = version.split(['-', '+']).next().unwrap_or("0");
    let mut parts: Vec<u16> = core.split('.').map(|p| p.parse().unwrap_or(0)).collect();
    parts.resize(4, 0);
    parts
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn resource(icon: &std::path::Path, version: &str, file_name: &str) -> String {
    let icon = icon.display().to_string().replace('\\', "/");
    let numeric = numeric_version(version);
    format!(
        r#"#include <winver.h>
1 ICON "{icon}"
VS_VERSION_INFO VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEOS VOS_NT_WINDOWS32
FILETYPE VFT_APP
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "D3nisty"
      VALUE "FileDescription", "Onyxcast"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "{file_name}"
      VALUE "LegalCopyright", "Copyright (C) 2026 D3nisty. GPL-3.0-or-later"
      VALUE "OriginalFilename", "{file_name}"
      VALUE "ProductName", "Onyxcast"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    )
}
