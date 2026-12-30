use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app.manifest");
    println!("cargo:rerun-if-changed=tap/airwand_hogp_tap.c");

    let target = env::var("TARGET").unwrap_or_default();
    if !target.contains("windows") {
        return;
    }

    // 1. Compile native 18 KB WUDFHost HOGP tap DLL from C source into assets/airwand_hogp_tap.dll
    let dll_out = Path::new("assets/airwand_hogp_tap.dll");
    let gcc_candidates: &[&str] = if cfg!(target_os = "windows") {
        &["gcc", "x86_64-w64-mingw32-gcc"]
    } else {
        &["x86_64-w64-mingw32-gcc", "gcc"]
    };

    let mut dll_built = false;
    for gcc in gcc_candidates {
        let status = Command::new(gcc)
            .args([
                "-shared",
                "-O2",
                "-Wall",
                "-Wextra",
                "-s",
                "-static-libgcc",
                "tap/airwand_hogp_tap.c",
                "-o",
                "assets/airwand_hogp_tap.dll",
                "-lws2_32",
                "-lkernel32",
            ])
            .status();
        if let Ok(s) = status {
            if s.success() {
                dll_built = true;
                break;
            }
        }
    }
    if !dll_built && !dll_out.exists() {
        panic!("Failed to compile tap/airwand_hogp_tap.c: install MinGW-w64 gcc (x86_64-w64-mingw32-gcc / gcc).");
    }

    // 2. Compile Win32 resources (app icon + UAC manifest)
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let res_obj = out_dir.join("app_icon.o");

    let windres_candidates: &[&str] = if cfg!(target_os = "windows") {
        &["windres", "x86_64-w64-mingw32-windres"]
    } else {
        &["x86_64-w64-mingw32-windres", "windres"]
    };

    for windres in windres_candidates {
        let status = Command::new(windres)
            .args(["assets/app.rc", "-O", "coff", "-o"])
            .arg(&res_obj)
            .status();

        if let Ok(s) = status {
            if s.success() {
                println!("cargo:rustc-link-arg={}", res_obj.display());
                break;
            }
        }
    }
}
