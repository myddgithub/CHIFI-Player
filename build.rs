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

    // When building with --features asio AND a local SDK, also compile the real shim
    // and prefer it by defining a switch (stub symbols would clash — so replace stub).
    if asio_feature && sdk_ok {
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
        real.define("HIFI_ASIO_NATIVE_SDK", None);
        real.file("native/asio_dsd_shim.cpp");

        // Optional SDK host helpers for loadAsioDriver.
        let drivers = host.join("asiodrivers.cpp");
        if drivers.is_file() {
            real.file(&drivers);
            real.define("HIFI_HAS_LOAD_ASIO_DRIVER", None);
        }
        let asiolist = host_pc.join("asiolist.cpp");
        if asiolist.is_file() {
            real.file(&asiolist);
        }

        if env::var("CARGO_CFG_TARGET_OS").ok().as_deref() == Some("windows") {
            real.define("_WIN32", None);
            println!("cargo:rustc-link-lib=ole32");
            println!("cargo:rustc-link-lib=user32");
        }

        // Drop the stub — only compile the real shim.
        real.compile("hifi_asio_dsd");
        println!("cargo:rustc-cfg=asio_native_sdk");
        println!("cargo:warning=ASIO native DSD shim: compiling against {}", common.display());
    } else {
        build.compile("hifi_asio_dsd");
        if asio_feature && !sdk_ok {
            println!(
                "cargo:warning=ASIO feature on but CPAL_ASIO_DIR/asio.h missing — native DSD stub linked"
            );
        }
    }
}
