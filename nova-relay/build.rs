// Windows version resource for nova-relay.exe (ProductName "Nova", the
// workspace version), from the same source as nova-server.exe and
// nova_shim.dll so the three always agree.
include!("../build-support/version_rc.rs");

fn main() {
    println!("cargo:rerun-if-changed=../build-support/version_rc.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default() != "msvc" {
        return;
    }
    let target = std::env::var("TARGET").unwrap();
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let res = compile_version_resource(
        &target,
        &out_dir,
        "nova-relay",
        "",
        &VersionInfo {
            file_description: "Nova Echo signalling relay",
            internal_name: "nova-relay",
            original_filename: "nova-relay.exe",
            is_dll: false,
        },
        env!("CARGO_PKG_VERSION"),
    );
    println!("cargo:rustc-link-arg-bin=nova-relay={}", res.display());
}
