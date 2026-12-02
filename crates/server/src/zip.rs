//! A minimal ZIP writer: files stored as they are (no compression; the region masks are PNGs,
//! already compressed), UTF-8 names, no ZIP64 (each file and the archive under 4 GB).

use anyhow::{Result, bail};

/// A ZIP archive of `files` (name, bytes), in that order.
pub fn stored(files: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    // 1980-01-01 00:00, the earliest DOS date: the masks have no meaningful time
    let (time, date) = (0u16, (1u16 << 5) | 1);
    for (name, data) in files {
        let (Ok(size), Ok(offset), Ok(nlen)) =
            (u32::try_from(data.len()), u32::try_from(out.len()), u16::try_from(name.len()))
        else {
            bail!("too large for a ZIP without ZIP64");
        };
        let crc = crc32fast::hash(data);
        // the fields shared by the local header and the central directory entry, from the
        // version needed on
        let mut common = Vec::with_capacity(26);
        common.extend_from_slice(&20u16.to_le_bytes()); // version needed: 2.0
        common.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8 names
        common.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        common.extend_from_slice(&time.to_le_bytes());
        common.extend_from_slice(&date.to_le_bytes());
        common.extend_from_slice(&crc.to_le_bytes());
        common.extend_from_slice(&size.to_le_bytes()); // compressed
        common.extend_from_slice(&size.to_le_bytes()); // uncompressed
        common.extend_from_slice(&nlen.to_le_bytes());
        common.extend_from_slice(&0u16.to_le_bytes()); // extra field length

        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&common);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&common);
        central.extend_from_slice(&0u16.to_le_bytes()); // comment length
        central.extend_from_slice(&0u16.to_le_bytes()); // disk number
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attributes
        central.extend_from_slice(&0u32.to_le_bytes()); // external attributes
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let (Ok(n), Ok(cd_size), Ok(cd_offset)) =
        (u16::try_from(files.len()), u32::try_from(central.len()), u32::try_from(out.len()))
    else {
        bail!("too large for a ZIP without ZIP64");
    };
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // this disk
    out.extend_from_slice(&0u16.to_le_bytes()); // disk with the central directory
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment length
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_back() {
        let files = vec![("a.png".to_string(), b"hello".to_vec()), ("Sky é.png".to_string(), vec![7; 1000])];
        let z = stored(&files).unwrap();
        // the end record points at the central directory, which points at each file
        let end = z.len() - 22;
        assert_eq!(u32_at(&z, end), 0x0605_4b50);
        assert_eq!(u16_at(&z, end + 10), 2);
        let mut at = u32_at(&z, end + 16) as usize;
        for (name, data) in &files {
            assert_eq!(u32_at(&z, at), 0x0201_4b50);
            assert_eq!(u32_at(&z, at + 16), crc32fast::hash(data));
            let nlen = u16_at(&z, at + 28) as usize;
            assert_eq!(&z[at + 46..at + 46 + nlen], name.as_bytes());
            let local = u32_at(&z, at + 42) as usize;
            assert_eq!(u32_at(&z, local), 0x0403_4b50);
            let start = local + 30 + u16_at(&z, local + 26) as usize;
            assert_eq!(&z[start..start + data.len()], data.as_slice());
            at += 46 + nlen;
        }
        assert_eq!(at, end);
        assert_eq!(stored(&[]).unwrap().len(), 22);
    }

    fn u16_at(b: &[u8], i: usize) -> u16 {
        u16::from_le_bytes([b[i], b[i + 1]])
    }
    fn u32_at(b: &[u8], i: usize) -> u32 {
        u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
    }
}
