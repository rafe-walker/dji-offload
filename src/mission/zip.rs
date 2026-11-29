//! A tiny ZIP writer and reader, just enough for DJI waypoint KMZ files
//! (a ZIP holding `wpmz/template.kml` and `wpmz/waylines.wpml`).
//!
//! Writing uses deflate with sizes in the local headers (no data
//! descriptors). Reading understands stored and deflated entries.

use anyhow::{Context, Result, bail};

fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    for (i, slot) in t.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *slot = c;
    }
    t
}

pub fn crc32(data: &[u8]) -> u32 {
    let t = crc_table();
    !data.iter().fold(!0u32, |c, &b| {
        t[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8)
    })
}

// 1980-01-01 00:00 like DJI Fly's own KMZ, and fixed so the same mission always gives the same bytes.
const DOS_DATE: u16 = (1 << 5) | 1;
const DOS_TIME: u16 = 0;

/// Build a ZIP archive from `(name, bytes)` entries, in order.
pub fn write(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in entries {
        let crc = crc32(data);
        let packed = miniz_oxide::deflate::compress_to_vec(data, 6);
        let (method, body): (u16, &[u8]) = if packed.len() < data.len() {
            (8, &packed)
        } else {
            (0, data)
        };
        let offset = out.len() as u32;
        let nm = name.as_bytes();
        // local file header
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8 names
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&DOS_TIME.to_le_bytes());
        out.extend_from_slice(&DOS_DATE.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(nm.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(nm);
        out.extend_from_slice(body);
        // central directory header
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&DOS_TIME.to_le_bytes());
        central.extend_from_slice(&DOS_DATE.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(body.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(nm.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0u8; 12]); // extra, comment, disk, attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(nm);
    }
    let cd_off = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0u8; 4]); // disk numbers
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn u16_at(b: &[u8], i: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(
        b.get(i..i + 2).context("truncated zip")?.try_into()?,
    ))
}

fn u32_at(b: &[u8], i: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(
        b.get(i..i + 4).context("truncated zip")?.try_into()?,
    ))
}

/// Every entry of a ZIP as `(name, bytes)`. Directories are skipped; CRCs are checked.
pub fn read(zip: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    let eocd = (0..zip.len().saturating_sub(21))
        .rev()
        .take(70_000)
        .find(|&i| zip[i..i + 4] == 0x0605_4b50u32.to_le_bytes())
        .context("not a zip file (no end-of-archive record)")?;
    let n = u16_at(zip, eocd + 10)? as usize;
    let mut p = u32_at(zip, eocd + 16)? as usize;
    let mut out = Vec::new();
    for _ in 0..n {
        if u32_at(zip, p)? != 0x0201_4b50 {
            bail!("zip directory is damaged");
        }
        let method = u16_at(zip, p + 10)?;
        let crc = u32_at(zip, p + 16)?;
        let csize = u32_at(zip, p + 20)? as usize;
        let name_len = u16_at(zip, p + 28)? as usize;
        let extra = u16_at(zip, p + 30)? as usize;
        let comment = u16_at(zip, p + 32)? as usize;
        let local = u32_at(zip, p + 42)? as usize;
        let name = String::from_utf8_lossy(
            zip.get(p + 46..p + 46 + name_len)
                .context("truncated zip")?,
        )
        .to_string();
        p += 46 + name_len + extra + comment;
        if name.ends_with('/') {
            continue;
        }
        if u32_at(zip, local)? != 0x0403_4b50 {
            bail!("zip entry {name} is damaged");
        }
        let start =
            local + 30 + u16_at(zip, local + 26)? as usize + u16_at(zip, local + 28)? as usize;
        let raw = zip
            .get(start..start + csize)
            .with_context(|| format!("zip entry {name} is cut short"))?;
        let data = match method {
            0 => raw.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec(raw)
                .map_err(|e| anyhow::anyhow!("cannot unpack {name}: {e:?}"))?,
            m => bail!("zip entry {name} uses unsupported compression {m}"),
        };
        if crc32(&data) != crc {
            bail!("zip entry {name} fails its checksum");
        }
        out.push((name, data));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn round_trips_compressible_and_tiny_entries() {
        let big = "<a>hello</a>\n".repeat(200);
        let z = write(&[("wpmz/one.kml", big.as_bytes()), ("wpmz/two.txt", b"x")]);
        let got = read(&z).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], ("wpmz/one.kml".to_string(), big.into_bytes()));
        assert_eq!(got[1].1, b"x");
        assert!(
            z.len() < 1000,
            "the repeated text should have been deflated"
        );
    }

    #[test]
    fn rejects_garbage_and_corruption() {
        assert!(read(b"not a zip at all, definitely not").is_err());
        let mut z = write(&[("a.txt", b"abcdefghij")]); // too short to deflate: stored
        let i = z.iter().position(|&b| b == b'c').unwrap();
        z[i] = b'z';
        assert!(read(&z).is_err(), "a flipped byte must fail the checksum");
    }
}
