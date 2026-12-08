use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon.png");
    println!("cargo:rerun-if-changed=assets/icon.svg");
    println!("cargo:rerun-if-env-changed=CPAL_ASIO_DIR");
    println!("cargo:rerun-if-changed=native/asio_dsd_shim.cpp");
    println!("cargo:rerun-if-changed=native/asio_dsd_shim_stub.cpp");
    println!("cargo:rerun-if-changed=native/asio_dsd_shim.h");
    println!("cargo:rustc-check-cfg=cfg(asio_native_sdk)");

    // Embed Windows .exe icon (taskbar / Explorer / installer package).
    if env::var("CARGO_CFG_TARGET_OS").ok().as_deref() == Some("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "CHIFI Player");
        res.set("FileDescription", "CHIFI Player");
        if let Err(e) = res.compile() {
            println!("cargo:warning=winresource icon embed failed: {e}");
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
        // SDK host sources use the ANSI registry API.
        real.flag("-UUNICODE");
        real.flag("-U_UNICODE");
        real.define("HIFI_ASIO_NATIVE_SDK", None);
        real.define("HIFI_HAS_LOAD_ASIO_DRIVER", None);
        real.file("native/asio_dsd_shim.cpp");

        // With --features asio, asio-sys already links asio.cpp / asiodrivers.cpp /
        // asiolist.cpp. Compiling them again duplicates ASIOInit.
        if native_env && !asio_feature {
            real.file(common.join("asio.cpp"));
            real.file(host.join("asiodrivers.cpp"));
            real.file(host_pc.join("asiolist.cpp"));
            println!("cargo:warning=ASIO native DSD: compiling SDK host objects (HIFI_ASIO_NATIVE)");
        } else {
            println!("cargo:warning=ASIO native DSD shim against {}; SDK objects come from asio-sys", common.display());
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
