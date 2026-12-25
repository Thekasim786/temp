//! On Windows, embeds the executable's icon (`assets/icon/knurl.ico`, made by
//! `script/make-icon.py`; GPUI gives its windows icon 1) and its version information
//! (shown in its properties, Task Manager and the installer). The manifest (DPI
//! awareness, common controls) comes from GPUI.
//!
//! A machine without the Windows SDK's resource compiler still builds, with a
//! warning; release packaging checks that the information is there.

use std::path::PathBuf;

/// The icon, from this crate's folder.
const ICON: &str = "../../assets/icon/knurl.ico";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ICON}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let version = |part: &str| -> u16 {
        std::env::var(format!("CARGO_PKG_VERSION_{part}"))
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    let (major, minor, patch) = (version("MAJOR"), version("MINOR"), version("PATCH"));
    let text = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let description = std::env::var("CARGO_PKG_DESCRIPTION").unwrap_or_default();
    let license = std::env::var("CARGO_PKG_LICENSE").unwrap_or_default();

    let manifest_dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets it"));
    // Forward slashes: the resource compiler takes them, and backslashes would be escapes.
    let icon = manifest_dir.join(ICON).to_string_lossy().replace('\\', "/");
    let rc = format!(
        r#"#include <winver.h>
1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK VS_FFI_FILEFLAGSMASK
FILEFLAGS 0
FILEOS VOS_NT_WINDOWS32
FILETYPE VFT_APP
FILESUBTYPE VFT2_UNKNOWN
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "CompanyName", "Knurl contributors"
            VALUE "FileDescription", "Knurl"
            VALUE "FileVersion", "{text}"
            VALUE "InternalName", "knurl"
            VALUE "LegalCopyright", "{license}"
            VALUE "OriginalFilename", "knurl.exe"
            VALUE "ProductName", "Knurl"
            VALUE "ProductVersion", "{text}"
            VALUE "Comments", "{description}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#,
        icon = escape(&icon),
        description = escape(&description),
        license = escape(&license),
        text = escape(&text),
    );
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    let path = out.join("knurl.rc");
    std::fs::write(&path, rc).expect("the resource script can be written to OUT_DIR");
    match embed_resource::compile(&path, embed_resource::NONE) {
        embed_resource::CompilationResult::Ok | embed_resource::CompilationResult::NotWindows => {}
        // No resource compiler here: the build goes on without the information.
        not_attempted @ embed_resource::CompilationResult::NotAttempted(_) => {
            println!("cargo:warning=no version information in the executable: {not_attempted}")
        }
        // The compiler is there and refused our script: a bug to fix, not to ship.
        failed @ embed_resource::CompilationResult::Failed(_) => panic!("{failed}"),
    }
}

/// Text inside a resource-script string: quotes are doubled, and only printable
/// characters are kept.
fn escape(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .flat_map(|c| if c == '"' { vec!['"', '"'] } else { vec![c] })
        .collect()
}
