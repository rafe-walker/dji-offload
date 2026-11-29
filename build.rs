//! Build script: embeds the help pages (docs/help/*.md) as a generated table
//! and exposes the git short hash to the About window.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));

    // ---- help pages: one include_str! per file, sorted by name ----
    let dir = root.join("docs").join("help");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "md"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    let mut table = String::from(
        "/// (file stem, markdown), generated from docs/help by build.rs.\npub const PAGES: &[(&str, &str)] = &[\n",
    );
    for f in &files {
        let stem = f.file_stem().unwrap().to_string_lossy();
        table.push_str(&format!(
            "    ({:?}, include_str!({:?})),\n",
            stem,
            f.display().to_string()
        ));
    }
    table.push_str("];\n");
    fs::write(out.join("help_pages.rs"), table).expect("write help_pages.rs");
    println!("cargo:rerun-if-changed=docs/help");

    // ---- git short hash, "unknown" when not built from a checkout ----
    let hash = Command::new("git")
        .args(["rev-parse", "--short=7", "HEAD"])
        .current_dir(&root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit()))
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=DJI_OFFLOAD_GIT_HASH={hash}");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=build.rs");
}
