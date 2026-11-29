//! Licences of the libraries this program is built from (direct dependencies;
//! each of those brings its own, listed on crates.io and in `cargo metadata`).
//! A test checks that every direct dependency in Cargo.toml is listed here.

/// (name, licence) as published by each crate.
pub const THIRD_PARTY: &[(&str, &str)] = &[
    ("ab_glyph", "Apache-2.0"),
    ("anyhow", "MIT OR Apache-2.0"),
    (
        "blake3",
        "CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception",
    ),
    ("chrono", "MIT OR Apache-2.0"),
    ("clap", "MIT OR Apache-2.0"),
    ("dirs", "MIT OR Apache-2.0"),
    ("dji-log-parser", "MIT"),
    ("fs4", "MIT OR Apache-2.0"),
    ("image", "MIT OR Apache-2.0"),
    ("jpeg-decoder", "MIT OR Apache-2.0"),
    ("kamadak-exif", "BSD-2-Clause"),
    ("miniz_oxide", "MIT OR Zlib OR Apache-2.0"),
    ("moxcms", "BSD-3-Clause OR Apache-2.0"),
    ("qrcode", "MIT OR Apache-2.0"),
    ("rusqlite", "MIT"),
    ("serde", "MIT OR Apache-2.0"),
    ("serde_json", "MIT OR Apache-2.0"),
    ("sha2", "MIT OR Apache-2.0"),
    ("tao", "Apache-2.0"),
    ("toml", "MIT OR Apache-2.0"),
    ("tray-icon", "MIT OR Apache-2.0"),
    ("ureq", "MIT OR Apache-2.0"),
    ("wry", "Apache-2.0 OR MIT"),
];

/// Bundled data and code that is not a crate.
pub const BUNDLED: &[(&str, &str)] = &[
    ("Roboto Bold (watermark font, subset)", "Apache-2.0"),
    ("SQLite (built into rusqlite)", "Public domain"),
];
