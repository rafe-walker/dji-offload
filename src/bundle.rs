//! The `Drone Offload.app` bundle that `dji-offload install --menubar` makes:
//! a real app (own name and identity in the menu bar and in System Settings,
//! no Terminal behind it) wrapping a copy of this binary. The text and path
//! choices are pure so they are tested everywhere; the file work is plain std.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

pub const APP_DIR: &str = "Drone Offload.app";
pub const BUNDLE_ID: &str = "io.github.rafe-walker.dji-offload";
pub const APP_NAME: &str = "Drone Offload";
pub const EXE_NAME: &str = "dji-offload";
const ICON_FILE: &str = "AppIcon.icns";

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// `Contents/Info.plist` for the given version.
pub fn info_plist(version: &str, has_icon: bool) -> String {
    let icon = if has_icon {
        "  <key>CFBundleIconFile</key><string>AppIcon</string>\n"
    } else {
        ""
    };
    let v = xml_escape(version);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>{BUNDLE_ID}</string>
  <key>CFBundleName</key><string>{APP_NAME}</string>
  <key>CFBundleDisplayName</key><string>{APP_NAME}</string>
  <key>CFBundleExecutable</key><string>{EXE_NAME}</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleShortVersionString</key><string>{v}</string>
  <key>CFBundleVersion</key><string>{v}</string>
{icon}  <key>LSUIElement</key><true/>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
"#
    )
}

/// `/Applications` when `writable(/Applications)`, else `<home>/Applications`.
pub fn apps_dir(home: &Path, writable: impl Fn(&Path) -> bool) -> PathBuf {
    let system = Path::new("/Applications");
    if writable(system) {
        system.to_path_buf()
    } else {
        home.join("Applications")
    }
}

/// Both places an install may have put the bundle.
pub fn candidate_dirs(home: &Path) -> [PathBuf; 2] {
    [PathBuf::from("/Applications"), home.join("Applications")]
}

/// Can files be created in `dir`? (Tried for real: group permissions and
/// MDM rules are not visible in the mode bits.)
pub fn dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!(".dji-offload-probe-{}", std::process::id()));
    let ok = fs::write(&probe, b"").is_ok();
    let _ = fs::remove_file(&probe);
    ok
}

/// The executable inside a bundle at `app`.
pub fn exe_in(app: &Path) -> PathBuf {
    app.join("Contents/MacOS").join(EXE_NAME)
}

/// Write the bundle at `<apps>/Drone Offload.app`, in place if it exists:
/// the binary is written beside the old one and renamed over it, so a copy
/// that is running keeps its file. `icon` is an optional .icns to include.
/// Returns the app path. Does not sign.
pub fn create(exe: &Path, apps: &Path, version: &str, icon: Option<&Path>) -> Result<PathBuf> {
    let app = apps.join(APP_DIR);
    let macos = app.join("Contents/MacOS");
    let res = app.join("Contents/Resources");
    fs::create_dir_all(&macos).with_context(|| format!("creating {}", macos.display()))?;
    let icon = icon.filter(|p| p.is_file());
    if let Some(i) = icon {
        fs::create_dir_all(&res)?;
        fs::copy(i, res.join(ICON_FILE))?;
    } else {
        let _ = fs::remove_file(res.join(ICON_FILE));
    }
    fs::write(
        app.join("Contents/Info.plist"),
        info_plist(version, icon.is_some()),
    )?;
    let dest = exe_in(&app);
    if exe != dest {
        let tmp = macos.join(".dji-offload.new");
        fs::copy(exe, &tmp).context("copying the binary into the app")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        }
        fs::rename(&tmp, &dest).context("copying the binary into the app")?;
    }
    Ok(app)
}

/// Ad-hoc sign the bundle (`codesign -f -s -`). `Err` carries a short reason;
/// the caller warns and carries on, since an unsigned bundle still runs.
pub fn sign(app: &Path) -> std::result::Result<(), String> {
    if !cfg!(target_os = "macos") {
        return Ok(());
    }
    match Command::new("codesign")
        .args(["-f", "-s", "-"])
        .arg(app)
        .output()
    {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// Remove the bundle from every place it may be. Returns the paths removed.
pub fn remove(dirs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut gone = Vec::new();
    for d in dirs {
        let app = d.join(APP_DIR);
        if app.exists() {
            fs::remove_dir_all(&app).with_context(|| format!("removing {}", app.display()))?;
            gone.push(app);
        }
    }
    Ok(gone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_has_the_required_keys() {
        let p = info_plist("1.2.3", false);
        for want in [
            "<key>CFBundleIdentifier</key><string>io.github.rafe-walker.dji-offload</string>",
            "<key>CFBundleName</key><string>Drone Offload</string>",
            "<key>CFBundleExecutable</key><string>dji-offload</string>",
            "<key>CFBundleShortVersionString</key><string>1.2.3</string>",
            "<key>LSUIElement</key><true/>",
            "<key>LSMinimumSystemVersion</key><string>12.0</string>",
            "<key>NSHighResolutionCapable</key><true/>",
        ] {
            assert!(p.contains(want), "{want}\n{p}");
        }
        assert!(!p.contains("CFBundleIconFile"));
        assert!(
            info_plist("1", true).contains("<key>CFBundleIconFile</key><string>AppIcon</string>")
        );
        assert!(p.starts_with("<?xml") && p.trim_end().ends_with("</plist>"));
    }

    #[test]
    fn applications_when_writable_else_the_home_one() {
        let home = Path::new("/Users/pilot");
        assert_eq!(apps_dir(home, |_| true), Path::new("/Applications"));
        assert_eq!(
            apps_dir(home, |_| false),
            Path::new("/Users/pilot/Applications")
        );
    }

    #[test]
    fn writable_probe_is_real() {
        let d = tempfile::tempdir().unwrap();
        assert!(dir_writable(d.path()));
        assert!(!dir_writable(&d.path().join("missing")));
        assert_eq!(
            fs::read_dir(d.path()).unwrap().count(),
            0,
            "probe file cleaned up"
        );
    }

    #[test]
    fn create_updates_in_place_and_remove_cleans_up() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("src-bin");
        fs::write(&exe, "v1").unwrap();
        let apps = d.path().join("Applications");
        fs::create_dir_all(&apps).unwrap();
        let app = create(&exe, &apps, "0.4.0", None).unwrap();
        assert_eq!(app, apps.join("Drone Offload.app"));
        assert_eq!(fs::read_to_string(exe_in(&app)).unwrap(), "v1");
        assert!(
            fs::read_to_string(app.join("Contents/Info.plist"))
                .unwrap()
                .contains("0.4.0")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(exe_in(&app)).unwrap().permissions().mode() & 0o111,
                0o111
            );
        }

        // re-install with a newer binary and an icon: same bundle, updated
        fs::write(&exe, "v2").unwrap();
        let icon = d.path().join("i.icns");
        fs::write(&icon, "icns").unwrap();
        let again = create(&exe, &apps, "0.5.0", Some(&icon)).unwrap();
        assert_eq!(again, app);
        assert_eq!(fs::read_to_string(exe_in(&app)).unwrap(), "v2");
        assert!(
            fs::read_to_string(app.join("Contents/Info.plist"))
                .unwrap()
                .contains("CFBundleIconFile")
        );
        assert_eq!(
            fs::read_to_string(app.join("Contents/Resources/AppIcon.icns")).unwrap(),
            "icns"
        );
        assert!(!app.join("Contents/MacOS/.dji-offload.new").exists());

        // running from inside the bundle: the binary is left alone
        let inside = exe_in(&app);
        create(&inside, &apps, "0.5.0", None).unwrap();
        assert_eq!(fs::read_to_string(&inside).unwrap(), "v2");

        let gone = remove(&[d.path().join("nowhere"), apps.clone()]).unwrap();
        assert_eq!(gone, vec![app.clone()]);
        assert!(!app.exists());
        assert!(remove(&[apps]).unwrap().is_empty());
    }
}

/// The real thing, on a real Mac: build the bundle around a real executable,
/// sign it and let `codesign` verify it (CI's `e2e-macos` job runs this).
#[cfg(all(test, target_os = "macos"))]
mod macos_signing_tests {
    use super::*;

    #[test]
    fn a_built_bundle_signs_and_verifies() {
        let d = tempfile::tempdir().unwrap();
        let apps = d.path().join("Applications");
        fs::create_dir_all(&apps).unwrap();
        let me = std::env::current_exe().unwrap();
        let app = create(&me, &apps, env!("CARGO_PKG_VERSION"), None).unwrap();
        sign(&app).expect("ad-hoc signing works on macOS");
        let out = Command::new("codesign")
            .args(["--verify", "--deep", "--strict", "--verbose=2"])
            .arg(&app)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "codesign --verify failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        // Signing again (an upgrade over an existing bundle) still verifies.
        sign(&app).unwrap();
        assert!(
            Command::new("codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&app)
                .status()
                .unwrap()
                .success()
        );
        let info = Command::new("codesign")
            .args(["-dv"])
            .arg(&app)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&info.stderr).to_string();
        assert!(text.contains("Identifier="), "{text}");
    }
}
