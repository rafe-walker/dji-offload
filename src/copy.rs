//! Verified copies: hash while copying, re-read the copy, compare, then rename
//! into place. A file only ever appears under its real name once it is proven
//! identical to the original.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};

const BUF: usize = 8 << 20;

/// Which pass of a verified copy is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Reading the drone and writing the copy.
    Copy,
    /// Re-reading to compare hashes.
    Check,
}

/// Progress callback: (pass, bytes done in this pass, bytes in this pass).
/// Called after every buffer (8 MB); callers throttle.
pub type Progress<'a> = &'a mut dyn FnMut(Phase, u64, u64);

fn hash_file(path: &Path) -> Result<blake3::Hash> {
    hash_file_with(path, 0, 0, &mut |_, _, _| {})
}

/// Hash a file, reporting `Phase::Check` progress as `offset + read` of `total`.
fn hash_file_with(
    path: &Path,
    offset: u64,
    total: u64,
    progress: Progress,
) -> Result<blake3::Hash> {
    let mut f = File::open(path)?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; BUF];
    let mut read = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        read += n as u64;
        progress(Phase::Check, offset + read, total);
    }
    Ok(h.finalize())
}

/// BLAKE3 of a file, as hex.
pub fn hash_hex(path: &Path) -> Result<String> {
    Ok(hash_file(path)?.to_hex().to_string())
}

pub enum Outcome {
    Copied(String),
    AlreadyThere(String),
}

/// Copy `src` to `dst`, verifying with BLAKE3. Returns the hex hash.
pub fn copy_verified(src: &Path, dst: &Path) -> Result<Outcome> {
    copy_verified_with(src, dst, &mut |_, _, _| {})
}

/// Like [`copy_verified`], reporting progress for the copy pass and the
/// check pass (two reads when the file turns out to be there already).
pub fn copy_verified_with(src: &Path, dst: &Path, progress: Progress) -> Result<Outcome> {
    let parent = dst.parent().context("destination has no parent")?;
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let src_meta = fs::metadata(src)?;

    if let Ok(m) = fs::metadata(dst) {
        if m.len() == src_meta.len() {
            let total = m.len() * 2;
            let a = hash_file_with(src, 0, total, progress)?;
            let b = hash_file_with(dst, m.len(), total, progress)?;
            if a == b {
                return Ok(Outcome::AlreadyThere(a.to_hex().to_string()));
            }
        }
        bail!(
            "{} already exists and differs from the drone's copy; leaving it alone",
            dst.display()
        );
    }

    let name = dst.file_name().context("no file name")?.to_string_lossy();
    let partial = parent.join(format!(".{name}.partial"));
    let result = (|| -> Result<String> {
        let mut input = File::open(src).with_context(|| format!("opening {}", src.display()))?;
        let mut output = File::create(&partial)?;
        let mut h = blake3::Hasher::new();
        let mut buf = vec![0u8; BUF];
        let mut done = 0u64;
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            output.write_all(&buf[..n])?;
            done += n as u64;
            progress(Phase::Copy, done, src_meta.len());
        }
        output.sync_all()?;
        if let Ok(t) = src_meta.modified() {
            let _ = output.set_modified(t);
        }
        drop(output);
        let want = h.finalize();
        let got = hash_file_with(&partial, 0, src_meta.len(), progress)?;
        if want != got {
            bail!(
                "verification failed for {} (copy does not match the drone)",
                src.display()
            );
        }
        fs::rename(&partial, dst)?;
        Ok(want.to_hex().to_string())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result.map(Outcome::Copied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_and_is_idempotent() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("a.JPG");
        fs::write(&src, vec![7u8; 1_000_003]).unwrap();
        let dst = d.path().join("out/2026-04-28/Flight-1_1827/a.JPG");
        let h1 = match copy_verified(&src, &dst).unwrap() {
            Outcome::Copied(h) => h,
            _ => panic!("expected a copy"),
        };
        assert_eq!(fs::read(&dst).unwrap(), fs::read(&src).unwrap());
        match copy_verified(&src, &dst).unwrap() {
            Outcome::AlreadyThere(h) => assert_eq!(h, h1),
            _ => panic!("second run must not copy again"),
        }
        assert!(!dst.parent().unwrap().join(".a.JPG.partial").exists());
    }

    #[test]
    fn reports_progress_for_the_copy_and_the_check_pass() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("clip.MP4");
        let size = 2 * BUF + 123; // three buffers
        fs::write(&src, vec![1u8; size]).unwrap();
        let dst = d.path().join("out/clip.MP4");
        let mut seen: Vec<(Phase, u64, u64)> = Vec::new();
        copy_verified_with(&src, &dst, &mut |p, done, total| {
            seen.push((p, done, total))
        })
        .unwrap();
        let of = |ph| {
            seen.iter()
                .filter(|s| s.0 == ph)
                .map(|s| s.1)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            of(Phase::Copy),
            vec![BUF as u64, 2 * BUF as u64, size as u64]
        );
        assert_eq!(
            of(Phase::Check),
            vec![BUF as u64, 2 * BUF as u64, size as u64]
        );
        assert!(seen.iter().all(|s| s.2 == size as u64));

        // Already there: both files are read, shown as one check pass of twice the size.
        seen.clear();
        assert!(matches!(
            copy_verified_with(&src, &dst, &mut |p, done, total| seen
                .push((p, done, total)))
            .unwrap(),
            Outcome::AlreadyThere(_)
        ));
        assert!(
            seen.iter()
                .all(|s| s.0 == Phase::Check && s.2 == 2 * size as u64)
        );
        assert_eq!(seen.last().unwrap().1, 2 * size as u64);
    }

    #[test]
    fn refuses_to_overwrite_a_different_file() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("a.JPG");
        let dst = d.path().join("b.JPG");
        fs::write(&src, b"drone").unwrap();
        fs::write(&dst, b"other").unwrap();
        assert!(copy_verified(&src, &dst).is_err());
        assert_eq!(fs::read(&dst).unwrap(), b"other");
    }
}
