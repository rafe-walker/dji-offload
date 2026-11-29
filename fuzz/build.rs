//! The app is a binary crate with no library target, so the fuzz crate
//! compiles the app's own source files as modules of a library. This reads
//! `../src/main.rs`, and for every `mod name;` (except the macOS-only window
//! code and test helpers) emits `#[path = ".../src/name.rs"] mod name;`.
//! It also writes the help-page table and version hash the app's build.rs
//! would, because `help` includes them.

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let fuzz = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let root = fuzz.parent().unwrap().to_path_buf();
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let main_rs = fs::read_to_string(root.join("src/main.rs")).expect("../src/main.rs");

    let mut app = String::new();
    let mut attrs: Vec<String> = Vec::new();
    for line in main_rs.lines() {
        let t = line.trim();
        if t.starts_with("#[") {
            attrs.push(t.to_string());
        } else if let Some(name) = t.strip_prefix("mod ").and_then(|r| r.strip_suffix(';')) {
            let skip = attrs.iter().any(|a| a.contains("cfg(test)") || a.contains("target_os = \"macos\"") && !a.contains("not("));
            if !skip {
                let file = ["", "/mod"]
                    .iter()
                    .map(|s| root.join(format!("src/{name}{s}.rs")))
                    .find(|p| p.exists())
                    .unwrap_or_else(|| panic!("no source file for module {name}"));
                for a in attrs.iter().filter(|a| !a.contains("cfg(")) {
                    app.push_str(a);
                    app.push('\n');
                }
                app.push_str(&format!("#[path = {:?}]\nmod {name};\n", file.display().to_string()));
            }
            attrs.clear();
        } else if !t.starts_with("//") {
            attrs.clear();
        }
    }
    fs::write(out.join("app.rs"), app).unwrap();

    let dir = root.join("docs").join("help");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect())
        .unwrap_or_default();
    files.sort();
    let mut table = String::from("pub const PAGES: &[(&str, &str)] = &[\n");
    for f in &files {
        table.push_str(&format!("    ({:?}, include_str!({:?})),\n", f.file_stem().unwrap().to_string_lossy(), f.display().to_string()));
    }
    table.push_str("];\n");
    fs::write(out.join("help_pages.rs"), table).unwrap();
    println!("cargo:rustc-env=DJI_OFFLOAD_GIT_HASH=fuzz");
    println!("cargo:rerun-if-changed=../src/main.rs");
    println!("cargo:rerun-if-changed=../docs/help");
}
