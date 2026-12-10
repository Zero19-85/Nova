// Windows version resources for every binary the Nova installer ships:
// nova-server.exe, nova_shim.dll and nova-relay.exe.
//
// Pulled into nova-server/build.rs and nova-relay/build.rs with `include!`, so
// the product name, copyright and version cannot drift between them. The
// version is the crate's CARGO_PKG_VERSION, which both crates inherit from
// [workspace.package] in the root Cargo.toml.
//
// SignPath Foundation (code signing) requires every signed binary to carry
// the project's product name and the same product version within a build.
// Windows shows these fields in the file's Properties → Details tab.
//
// Names are fully qualified (`std::path::Path`, not `use`): this file is
// pasted into build scripts that import their own names, and a second `use`
// of the same name would not compile.

const PRODUCT_NAME: &str = "Nova";
const COMPANY_NAME: &str = "Bobby \"Zero\" Spicer";
const LEGAL_COPYRIGHT: &str = "Copyright (c) 2026 Bobby \"Zero\" Spicer. Licensed under MIT OR Apache-2.0.";

/// What differs between the binaries.
struct VersionInfo<'a> {
    /// Windows' "File description".
    file_description: &'a str,
    /// The file name without extension, e.g. `nova-server`.
    internal_name: &'a str,
    /// The file name the binary ships as, e.g. `nova-server.exe`.
    original_filename: &'a str,
    /// DLL (VFT_DLL) rather than application (VFT_APP).
    is_dll: bool,
}

/// `major.minor.patch` of a Cargo version as the four 16-bit fields of a
/// binary version. Pre-release and build suffixes (`-beta.1`, `+abc`) cannot
/// be represented there; they still appear in the string fields.
fn version_quad(version: &str) -> [u16; 4] {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let mut quad = [0u16; 4];
    for (slot, part) in quad.iter_mut().zip(core.split('.')) {
        *slot = part.parse().unwrap_or(0);
    }
    quad
}

/// A string as an RC string literal: `"` is written `""`.
fn rc_string(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

/// The VERSIONINFO resource. Numeric constants instead of winver.h names, so
/// rc.exe needs no include path: VOS_NT_WINDOWS32 = 0x40004, VFT_APP = 1,
/// VFT_DLL = 2. Language 0x0409 (US English), code page 1200 (Unicode).
fn version_resource(info: &VersionInfo, version: &str) -> String {
    let [a, b, c, d] = version_quad(version);
    let file_type = if info.is_dll { 2 } else { 1 };
    let strings = [
        ("CompanyName", COMPANY_NAME),
        ("FileDescription", info.file_description),
        ("FileVersion", version),
        ("InternalName", info.internal_name),
        ("LegalCopyright", LEGAL_COPYRIGHT),
        ("OriginalFilename", info.original_filename),
        ("ProductName", PRODUCT_NAME),
        ("ProductVersion", version),
    ];
    let mut rc = format!(
        "1 VERSIONINFO\n\
         FILEVERSION {a},{b},{c},{d}\n\
         PRODUCTVERSION {a},{b},{c},{d}\n\
         FILEFLAGSMASK 0x3F\n\
         FILEFLAGS 0x0\n\
         FILEOS 0x40004\n\
         FILETYPE {file_type}\n\
         FILESUBTYPE 0x0\n\
         BEGIN\n  BLOCK \"StringFileInfo\"\n  BEGIN\n    BLOCK \"040904B0\"\n    BEGIN\n"
    );
    for (name, value) in strings {
        rc.push_str(&format!("      VALUE \"{name}\", {}\n", rc_string(value)));
    }
    rc.push_str(
        "    END\n  END\n  BLOCK \"VarFileInfo\"\n  BEGIN\n    VALUE \"Translation\", 0x409, 1200\n  END\nEND\n",
    );
    rc
}

/// Writes `<out_dir>/<name>.rc` (`prefix`, then the version resource),
/// compiles it with rc.exe and returns the `.res` path, ready for the linker.
/// `prefix` carries a binary's other resources (manifest, icon).
fn compile_version_resource(
    target: &str,
    out_dir: &std::path::Path,
    name: &str,
    prefix: &str,
    info: &VersionInfo,
    version: &str,
) -> std::path::PathBuf {
    let rc_path = out_dir.join(format!("{name}.rc"));
    let res_path = out_dir.join(format!("{name}.res"));
    std::fs::write(&rc_path, format!("{prefix}{}", version_resource(info, version)))
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", rc_path.display()));

    let rc_exe = cc::windows_registry::find_tool(target, "rc.exe")
        .map(|t| t.path().to_path_buf())
        .unwrap_or_else(find_rc_exe_fallback);
    let status = std::process::Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .unwrap_or_else(|e| panic!("failed to run {}: {e}", rc_exe.display()));
    assert!(status.success(), "rc.exe failed to compile {}", rc_path.display());
    res_path
}

/// rc.exe from the newest Windows 10/11 SDK, when cc cannot find it.
fn find_rc_exe_fallback() -> std::path::PathBuf {
    let base = std::path::Path::new("C:/Program Files (x86)/Windows Kits/10/bin");
    let mut versions: Vec<_> = std::fs::read_dir(base)
        .expect("Windows Kits 10/bin not found — is the Windows SDK installed?")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.join("x64/rc.exe").exists())
        .collect();
    versions.sort();
    versions
        .last()
        .expect("No Windows Kits 10 version with x64/rc.exe found")
        .join("x64/rc.exe")
}
