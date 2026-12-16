use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.ico");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_env == "msvc" {
        let res_file = out_dir.join("app_res.res");
        let compiled = try_compile_rc(&res_file);
        if compiled {
            println!("cargo:rustc-link-arg={}", res_file.display());
        } else {
            println!(
                "cargo:warning=Windows SDK rc.exe not found; building without embedded EXE icon"
            );
        }
        return;
    }

    let res_obj = out_dir.join("app_res.o");
    for tool in ["x86_64-w64-mingw32-windres", "windres"] {
        if let Ok(status) = Command::new(tool)
            .args(["-I", "assets", "-O", "coff", "-i", "assets/app.rc", "-o"])
            .arg(&res_obj)
            .status()
        {
            if status.success() {
                println!("cargo:rustc-link-arg={}", res_obj.display());
                return;
            }
        }
    }

    println!("cargo:warning=windres not found; building without embedded EXE icon");
}

fn try_compile_rc(res_file: &PathBuf) -> bool {
    let mut candidates: Vec<PathBuf> = vec![PathBuf::from("rc.exe"), PathBuf::from("llvm-rc")];

    if let Ok(pf86) = env::var("ProgramFiles(x86)") {
        let kits_bin = PathBuf::from(pf86).join(r"Windows Kits\10\bin");
        if let Ok(entries) = std::fs::read_dir(kits_bin) {
            let mut versions: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|e| e.path().join(r"x64\rc.exe"))
                .filter(|p| p.is_file())
                .collect();
            versions.sort();
            versions.reverse();
            candidates.extend(versions);
        }
    }

    for tool in candidates {
        if let Ok(status) = Command::new(&tool)
            .args(["/I", "assets", "/fo"])
            .arg(res_file)
            .arg("assets/app.rc")
            .status()
        {
            if status.success() {
                return true;
            }
        }
    }

    false
}
