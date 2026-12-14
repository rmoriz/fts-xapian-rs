use std::env;
use std::path::PathBuf;
use std::process::Command;

fn pkg_config(args: &[&str]) -> Option<String> {
    let out = Command::new("pkg-config")
        .args(args)
        .arg("xapian-core")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn find_xapian() -> (PathBuf, Option<PathBuf>) {
    if let Ok(prefix) = env::var("XAPIAN_PREFIX") {
        let p = PathBuf::from(prefix);
        return (p.join("include"), Some(p.join("lib")));
    }
    if let Some(flags) = pkg_config(&["--cflags-only-I"]) {
        let inc = flags
            .split_whitespace()
            .find_map(|w| w.strip_prefix("-I"))
            .map(PathBuf::from);
        if let Some(inc) = inc {
            let lib = pkg_config(&["--libs-only-L"]).and_then(|l| {
                l.split_whitespace()
                    .find_map(|w| w.strip_prefix("-L"))
                    .map(PathBuf::from)
            });
            return (inc, lib);
        }
    }
    for prefix in ["/opt/homebrew/opt/xapian", "/usr/local", "/usr"] {
        let p = PathBuf::from(prefix);
        if p.join("include/xapian.h").exists() {
            let lib = p.join("lib");
            return (p.join("include"), if lib.is_dir() { Some(lib) } else { None });
        }
    }
    panic!("xapian headers not found: set XAPIAN_PREFIX or install libxapian-dev");
}

fn find_generated_base(dir: &std::path::Path) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) == Some("src")
                && path.join("lib.rs.h").exists()
            {
                return path.parent().map(|p| p.to_path_buf());
            }
            if let Some(found) = find_generated_base(&path) {
                return Some(found);
            }
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-changed=xapian-bind.cc");
    println!("cargo:rerun-if-changed=xapian-bind.h");
    println!("cargo:rerun-if-changed=src/lib.rs");
    println!("cargo:rerun-if-env-changed=XAPIAN_PREFIX");
    let (include, lib) = find_xapian();
    let mut build = cxx_build::bridge("src/lib.rs");
    build
        .file("xapian-bind.cc")
        .include(&include)
        .include(".")
        .flag_if_supported("-std=c++14");
    if let Ok(out) = env::var("OUT_DIR") {
        if let Some(base) = find_generated_base(std::path::Path::new(&out)) {
            build.include(base);
        }
    }
    build.compile("xapian-rusty");
    if let Some(lib) = lib {
        println!("cargo:rustc-link-search=native={}", lib.display());
    }
    println!("cargo:rustc-link-lib=xapian");
}
