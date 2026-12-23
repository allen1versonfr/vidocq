//! The photo and video decoders of CleanSweep, which travel inside the program.

use std::{
    io::Read,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

const PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/decoders.bin"));
pub const LICENSES: &str = "LICENSES.txt";

/// Puts the decoders where Windows can load them, and returns that folder. A development
/// build may have none.
pub fn unpack(base: &Path) -> Result<Option<PathBuf>, String> {
    if PACKED.is_empty() {
        return Ok(None);
    }
    unpack_from(PACKED, base).map(Some).map_err(|error| {
        format!("The parts for iPhone photos and videos could not be unpacked ({error})")
    })
}

fn unpack_from(packed: &[u8], base: &Path) -> std::io::Result<PathBuf> {
    let version = format!("{:x}", Sha256::digest(packed));
    let folder = base.join(&version[..16]);
    std::fs::create_dir_all(&folder)?;
    let mut files = flate2::read::DeflateDecoder::new(packed);
    loop {
        let mut length = [0];
        if files.read(&mut length)? == 0 {
            break;
        }
        let mut name = vec![0; length[0].into()];
        files.read_exact(&mut name)?;
        let mut size = [0; 8];
        files.read_exact(&mut size)?;
        let mut contents = Vec::new();
        files
            .by_ref()
            .take(u64::from_le_bytes(size))
            .read_to_end(&mut contents)?;
        let path = folder.join(String::from_utf8_lossy(&name).as_ref());
        // Only the exact file that belongs here is ever loaded.
        if std::fs::read(&path).is_ok_and(|there| there == contents) {
            continue;
        }
        let part = path.with_extension("part");
        std::fs::write(&part, &contents)?;
        std::fs::rename(&part, &path)?;
    }
    // Leftovers of earlier versions. One that is still in use stays until next time.
    for other in std::fs::read_dir(base)?.flatten() {
        if other.path() != folder {
            let _ = std::fs::remove_dir_all(other.path());
        }
    }
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn decoders_are_unpacked_and_repaired() {
        let mut packed =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
        for (name, contents) in [("one.dll", &b"first"[..]), ("two.txt", b"")] {
            packed.write_all(&[name.len() as u8]).unwrap();
            packed.write_all(name.as_bytes()).unwrap();
            packed
                .write_all(&(contents.len() as u64).to_le_bytes())
                .unwrap();
            packed.write_all(contents).unwrap();
        }
        let packed = packed.finish().unwrap();
        let base = tempfile::tempdir().unwrap();
        std::fs::create_dir(base.path().join("old")).unwrap();
        let folder = unpack_from(&packed, base.path()).unwrap();
        assert!(!base.path().join("old").exists());
        assert!(folder.join("two.txt").is_file());
        std::fs::write(folder.join("one.dll"), "changed").unwrap();
        unpack_from(&packed, base.path()).unwrap();
        assert_eq!(std::fs::read(folder.join("one.dll")).unwrap(), b"first");
    }
}
