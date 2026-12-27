use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo::rerun-if-changed=Cargo.toml");
    println!("cargo::rerun-if-changed=design/app.rc");
    println!("cargo::rerun-if-changed=design/app.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }

    println!("cargo::rerun-if-env-changed=PATH");
    println!("cargo::rerun-if-env-changed=ProgramFiles(x86)");
    let compiler = env::var_os("PATH")
        .and_then(|path| {
            env::split_paths(&path)
                .map(|directory| directory.join("rc.exe"))
                .find(|path| path.is_file())
        })
        .or_else(sdk_resource_compiler)
        .expect("Windows SDK resource compiler (rc.exe) was not found");
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let resource = output.join("app.res");
    // Layered child windows require a Windows compatibility manifest.
    println!("cargo::rerun-if-changed=design/app.manifest");
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("design/app.manifest");
    println!("cargo::rustc-link-arg=/MANIFEST:EMBED");
    println!(
        "cargo::rustc-link-arg=/MANIFESTINPUT:{}",
        manifest.display()
    );
    let major = env!("CARGO_PKG_VERSION_MAJOR")
        .parse::<u16>()
        .expect("Major version fits VERSIONINFO");
    let minor = env!("CARGO_PKG_VERSION_MINOR")
        .parse::<u16>()
        .expect("Minor version fits VERSIONINFO");
    let patch = env!("CARGO_PKG_VERSION_PATCH")
        .parse::<u16>()
        .expect("Patch version fits VERSIONINFO");
    fs::write(
        output.join("app-version.h"),
        format!(
            "#define APP_VERSION_NUMERIC {major},{minor},{patch},0\n#define APP_VERSION_TEXT \"{}\"\n",
            env!("CARGO_PKG_VERSION"),
        ),
    )
    .expect("could not write Windows version information");
    let status = Command::new(compiler)
        .current_dir("design")
        .args(["/nologo", "/i"])
        .arg(&output)
        .arg("/fo")
        .arg(&resource)
        .arg("app.rc")
        .status()
        .expect("failed to run the Windows SDK resource compiler");
    assert!(status.success(), "resource compilation failed: {status}");
    println!(
        "cargo::rustc-link-arg-bin=codex-usage-monitor={}",
        resource.display()
    );
}

fn sdk_resource_compiler() -> Option<PathBuf> {
    let sdk = PathBuf::from(env::var_os("ProgramFiles(x86)")?).join("Windows Kits/10/bin");
    fs::read_dir(sdk)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let version: Vec<u32> = entry
                .file_name()
                .to_str()?
                .split('.')
                .map(str::parse)
                .collect::<Result<_, _>>()
                .ok()?;
            let compiler = entry.path().join("x64/rc.exe");
            compiler.is_file().then_some((version, compiler))
        })
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, compiler)| compiler)
}
