//! The app is a binary crate with no library target, so the fuzz crate
//! compiles the app's own `src/main.rs` as the body of a library, with every
//! `mod name;` pointed at its file in `../src`. It also writes the help-page
//! table and version hash the app's build.rs would, because `help` includes
//! them.

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let fuzz = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let root = fuzz.parent().unwrap().to_path_buf();
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let main_rs = fs::read_to_string(root.join("src/main.rs")).expect("../src/main.rs");

    // main.rs itself becomes the library's body: every `mod name;` gets an
    // explicit path, and everything else (the `Cli`, `ShotEnv` and other items
    // some modules reach for as `crate::...`) is copied as it is. Modules for
    // the macOS windows and tests keep their `cfg` attributes, so they are
    // simply not compiled here.
    let mut app = String::new();
    for line in main_rs.lines() {
        let t = line.trim();
        if t.starts_with("//!") {
            continue;
        }
        if let Some(name) = t.strip_prefix("mod ").and_then(|r| r.strip_suffix(';')) {
            let file = ["", "/mod"]
                .iter()
                .map(|s| root.join(format!("src/{name}{s}.rs")))
                .find(|p| p.exists())
                .unwrap_or_else(|| root.join(format!("src/{name}.rs")));
            app.push_str(&format!("#[path = {:?}]\n", file.display().to_string()));
        }
        app.push_str(line);
        app.push('\n');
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
