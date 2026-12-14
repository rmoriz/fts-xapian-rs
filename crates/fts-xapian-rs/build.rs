use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn parse_abi_version(path: &Path) -> Option<String> {
    let s = fs::read_to_string(path).ok()?;
    for line in s.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("#define DOVECOT_ABI_VERSION") {
            return Some(rest.trim().trim_matches('"').to_string());
        }
    }
    None
}

fn from_dovecot_config(cfg: &str) -> Option<(Option<PathBuf>, Option<PathBuf>)> {
    if !Path::new(cfg).exists() {
        return None;
    }
    let out = Command::new("sh")
        .arg("-c")
        .arg(format!(
            ". {} >/dev/null 2>&1; echo \"$LIBDOVECOT_INCLUDE|$LIBDOVECOT\"",
            cfg
        ))
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let mut parts = s.trim().split('|');
    let inc = parts
        .next()
        .and_then(|v| v.split_whitespace().find_map(|w| w.strip_prefix("-I")))
        .map(PathBuf::from);
    let lib = parts
        .next()
        .and_then(|v| v.split_whitespace().find_map(|w| w.strip_prefix("-L")))
        .map(PathBuf::from);
    Some((inc, lib))
}

fn find_dovecot() -> Option<(PathBuf, Option<PathBuf>, String)> {
    let mut inc = env::var("DOVECOT_INCLUDE").ok().map(PathBuf::from);
    let mut libdir = env::var("DOVECOT_LIBDIR").ok().map(PathBuf::from);
    if inc.is_none() {
        for cfg in [
            "/usr/lib/dovecot/dovecot-config",
            "/usr/lib64/dovecot/dovecot-config",
            "/usr/libexec/dovecot/dovecot-config",
            "/usr/local/lib/dovecot/dovecot-config",
        ] {
            if let Some((i, l)) = from_dovecot_config(cfg) {
                if inc.is_none() {
                    inc = i;
                }
                if libdir.is_none() {
                    libdir = l;
                }
                break;
            }
        }
    }
    if inc.is_none() {
        for cand in ["/usr/include/dovecot", "/usr/local/include/dovecot"] {
            if Path::new(cand).join("fts-api.h").exists() {
                inc = Some(PathBuf::from(cand));
                break;
            }
        }
    }
    let inc = inc?;
    if !inc.join("fts-api.h").exists() {
        return None;
    }
    if libdir.is_none() {
        for cand in [
            "/usr/lib/dovecot",
            "/usr/lib64/dovecot",
            "/usr/local/lib/dovecot",
        ] {
            if Path::new(cand).join("libdovecot.so").exists() {
                libdir = Some(PathBuf::from(cand));
                break;
            }
        }
    }
    let abi = parse_abi_version(&inc.join("config.h")).unwrap_or_else(|| "0".to_string());
    Some((inc, libdir, abi))
}

fn main() {
    println!("cargo:rerun-if-changed=../dovecot-shim/src/shim.c");
    println!("cargo:rerun-if-changed=../dovecot-shim/src/stub.c");
    println!("cargo:rerun-if-changed=../dovecot-shim/include/shim.h");
    println!("cargo:rerun-if-env-changed=DOVECOT_INCLUDE");
    println!("cargo:rerun-if-env-changed=DOVECOT_LIBDIR");

    if let Some((inc, libdir, abi)) = find_dovecot() {
        println!("cargo:rustc-env=DOVECOT_ABI_VERSION={abi}");
        cc::Build::new()
            .file("../dovecot-shim/src/shim.c")
            .include(&inc)
            .include("../dovecot-shim/include")
            .define("HAVE_CONFIG_H", None)
            .flag_if_supported("-std=gnu11")
            .warnings(false)
            .compile("dovecot_shim");
        if let Some(lib) = libdir {
            println!("cargo:rustc-link-search=native={}", lib.display());
        }
        println!("cargo:rustc-link-lib=dylib=dovecot");
        println!("cargo:rustc-link-lib=dylib=dovecot-storage");
    } else {
        println!("cargo:rustc-env=DOVECOT_ABI_VERSION=0");
        cc::Build::new()
            .file("../dovecot-shim/src/stub.c")
            .include("../dovecot-shim/include")
            .compile("dovecot_shim_stub");
    }
}
