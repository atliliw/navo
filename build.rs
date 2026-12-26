use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=web/navo.ico");
    println!("cargo:rerun-if-changed=web/navo.rc");
    if env::var("TARGET").as_deref() != Ok("x86_64-pc-windows-gnu") {
        return;
    }
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("navo-icon.o");
    match Command::new("windres")
        .args(["-i", "web/navo.rc", "-O", "coff", "-o"])
        .arg(&output)
        .status()
    {
        Ok(status) if status.success() => {
            println!("cargo:rustc-link-arg-bin=navo={}", output.display())
        }
        _ => println!("cargo:warning=Could not embed the Windows executable icon with windres"),
    }
}
