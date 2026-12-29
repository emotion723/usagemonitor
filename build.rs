use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=src/icons/icon.ico");
    println!("cargo:rerun-if-changed=src/app.manifest");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut res = winresource::WindowsResource::new();
        if let (Some(bin_path), Some(sdk_ver)) = (
            std::env::var_os("WindowsSdkBinPath"),
            std::env::var_os("WindowsSDKVersion"),
        ) {
            let candidate = PathBuf::from(bin_path)
                .join(sdk_ver.to_string_lossy().trim_end_matches(['\\', '/']))
                .join("x64");
            if candidate.join("rc.exe").is_file() {
                res.set_toolkit_path(&candidate.to_string_lossy());
            }
        }
        res.set_icon("src/icons/icon.ico");
        res.set_manifest_file("src/app.manifest");
        if let Err(err) = res.compile() {
            panic!("failed to compile Windows resources: {err}");
        }
    }
}
