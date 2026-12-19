use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon.png");
    println!("cargo:rerun-if-changed=assets/icon.svg");
    println!("cargo:rerun-if-env-changed=CPAL_ASIO_DIR");
    println!("cargo:rerun-if-env-changed=WINDRES");
    println!("cargo:rerun-if-env-changed=AR");
    println!("cargo:rerun-if-changed=native/asio_dsd_shim.cpp");
    println!("cargo:rerun-if-changed=native/asio_dsd_shim_stub.cpp");
    println!("cargo:rerun-if-changed=native/asio_dsd_shim.h");
    println!("cargo:rustc-check-cfg=cfg(asio_native_sdk)");

    // Embed Windows .exe icon and version info.
    if env::var("CARGO_CFG_TARGET_OS").ok().as_deref() == Some("windows") {
        #[cfg(windows)]
        {
            if env::var("CARGO_CFG_TARGET_ENV").ok().as_deref() == Some("gnu") {
                embed_resource_gnu();
            } else {
                let mut res = winresource::WindowsResource::new();
                res.set_icon("assets/icon.ico");
                res.set("ProductName", "CHIFI Studio");
                res.set("FileDescription", "CHIFI Studio");
                if let Err(e) = res.compile() {
                    println!("cargo:warning=winresource icon embed failed: {e}");
                }
            }
        }
    }

    let asio_feature = env::var_os("CARGO_FEATURE_ASIO").is_some();
    let sdk = env::var_os("CPAL_ASIO_DIR").map(PathBuf::from);
    let sdk_ok = sdk
        .as_ref()
        .map(|p| p.join("common").join("asio.h").is_file())
        .unwrap_or(false);

    let mut build = cc::Build::new();
    build.cpp(true);
    build.include("native");
    build.file("native/asio_dsd_shim_stub.cpp");

    // `--features asio` pulls cpal's asio-sys, which already compiles the SDK
    // objects (and needs LLVM/bindgen). `HIFI_ASIO_NATIVE=1` compiles those
    // objects here instead, for a machine without libclang. Never set that
    // for the default zip: the stub keeps DoP as the everyday path.
    let native_env = env::var_os("HIFI_ASIO_NATIVE").is_some();
    let compile_real = sdk_ok && (asio_feature || native_env);
    if compile_real {
        let sdk = sdk.unwrap();
        let common = sdk.join("common");
        let host = sdk.join("host");
        let host_pc = host.join("pc");

        let mut real = cc::Build::new();
        real.cpp(true);
        real.include("native");
        real.include(&common);
        real.include(&host);
        if host_pc.is_dir() {
            real.include(&host_pc);
        }
        real.warnings(false);
        // MSVC on a zh-CN system reads UTF-8 source as GBK, which can swallow
        // the closing quote of Chinese string literals. Force UTF-8 sources.
        real.flag_if_supported("/utf-8");
        // SDK host sources use the ANSI registry API.
        real.flag("-UUNICODE");
        real.flag("-U_UNICODE");
        real.define("HIFI_ASIO_NATIVE_SDK", None);
        real.define("HIFI_HAS_LOAD_ASIO_DRIVER", None);
        // Static libstdc++, so a double-click does not need libstdc++-6.dll on PATH.
        real.cpp_link_stdlib_static(true);
        real.file("native/asio_dsd_shim.cpp");

        // With --features asio, asio-sys already links asio.cpp / asiodrivers.cpp /
        // asiolist.cpp. Compiling them again duplicates ASIOInit.
        if native_env && !asio_feature {
            real.file(common.join("asio.cpp"));
            real.file(host.join("asiodrivers.cpp"));
            real.file(host_pc.join("asiolist.cpp"));
            eprintln!("ASIO native DSD: compiling SDK host objects (HIFI_ASIO_NATIVE)");
        } else {
            eprintln!("ASIO native DSD shim against {}; SDK objects come from asio-sys", common.display());
        }

        if env::var("CARGO_CFG_TARGET_OS").ok().as_deref() == Some("windows") {
            println!("cargo:rustc-link-lib=ole32");
            println!("cargo:rustc-link-lib=user32");
            println!("cargo:rustc-link-lib=advapi32");
        }

        real.compile("hifi_asio_dsd");
        println!("cargo:rustc-cfg=asio_native_sdk");
    } else {
        build.compile("hifi_asio_dsd");
        if (asio_feature || native_env) && !sdk_ok {
            println!(
                "cargo:warning=ASIO native requested but CPAL_ASIO_DIR/asio.h missing — stub linked"
            );
        }
    }
}

/// Compile the icon + VERSIONINFO ourselves for windows-gnu.
///
/// winresource shells out to windres with its working directory set to `\` and a
/// relative icon path; recent binutils no longer resolves the icon from `-I`
/// there, so the resource silently vanished (generic icon, empty FileVersion).
/// Driving windres with absolute paths removes that failure mode.
#[cfg(windows)]
fn embed_resource_gnu() {
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    let (Ok(manifest), Ok(out_dir)) =
        (env::var("CARGO_MANIFEST_DIR"), env::var("OUT_DIR"))
    else {
        return;
    };
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let mut parts = version.split('.');
    let major: u16 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u16 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch: u16 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let icon = format!("{}/assets/icon.ico", manifest.replace('\\', "/"));

    let rc = format!(
        "#pragma code_page(65001)\r\n\
         1 VERSIONINFO\r\n\
         FILEVERSION {major},{minor},{patch},0\r\n\
         PRODUCTVERSION {major},{minor},{patch},0\r\n\
         FILEOS 0x40004\r\n\
         FILETYPE 0x1\r\n\
         FILESUBTYPE 0x0\r\n\
         FILEFLAGSMASK 0x3f\r\n\
         FILEFLAGS 0x0\r\n\
         {{\r\n\
         BLOCK \"StringFileInfo\"\r\n\
         {{\r\n\
         BLOCK \"000004b0\"\r\n\
         {{\r\n\
         VALUE \"FileDescription\", \"CHIFI Studio\"\r\n\
         VALUE \"FileVersion\", \"{version}\"\r\n\
         VALUE \"ProductName\", \"CHIFI Studio\"\r\n\
         VALUE \"ProductVersion\", \"{version}\"\r\n\
         }}\r\n\
         }}\r\n\
         BLOCK \"VarFileInfo\"\r\n\
         {{\r\n\
         VALUE \"Translation\", 0x0, 0x04b0\r\n\
         }}\r\n\
         }}\r\n\
         1 ICON \"{icon}\"\r\n"
    );

    let rc_path = PathBuf::from(&out_dir).join("chifi_res.rc");
    let obj_path = PathBuf::from(&out_dir).join("chifi_res.o");
    if fs::write(&rc_path, rc).is_err() {
        println!("cargo:warning=resource rc write failed");
        return;
    }
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target = if arch == "x86_64" { "pe-x86-64" } else { "pe-i386" };
    let windres = env::var("WINDRES").unwrap_or_else(|_| "windres".to_string());
    // Run through cmd: windres's built-in preprocessor uses popen, which fails
    // when windres is spawned directly from a cargo build script (it reported
    // "can't open file `definition.'"). A cmd layer gives it the environment it
    // expects; null stdio keeps cargo's pipes out of the way.
    let cmdline = format!(
        "{windres} -I {manifest} --target {target} {} {}",
        rc_path.display(),
        obj_path.display()
    );
    let status = Command::new("cmd")
        .arg("/c")
        .raw_arg(&cmdline)
        .env("TMPDIR", &out_dir)
        .env("TMP", &out_dir)
        .env("TEMP", &out_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    match status {
        Ok(s) if s.success() && obj_path.is_file() => {
            println!("cargo:rustc-link-arg={}", obj_path.display());
        }
        Ok(s) => println!("cargo:warning=windres resource embed failed ({s})"),
        Err(e) => println!("cargo:warning=windres could not run: {e}"),
    }
}

