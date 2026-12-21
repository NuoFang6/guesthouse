// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Writing a disk image that is mostly zeros as a sparse file: each block of zeros is skipped
//! over instead of written, so the file takes only the room of what it holds. An unpacked Debian
//! image is 3 GiB, of which about one is written. APFS fills a short gap (a megabyte) with zeros
//! all the same; the long runs of an empty disk become holes.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

/// The block that is skipped when it is all zeros: the size of an APFS block and more.
const BLOCK: usize = 64 * 1024;

/// Copies `from` into the empty file `to`, leaving holes for its blocks of zeros, and returns the
/// number of bytes copied, which is the file's length at the end.
pub fn copy(from: &mut dyn Read, to: &mut File) -> io::Result<u64> {
    let mut buffer = vec![0u8; BLOCK];
    let mut length = 0u64;
    loop {
        let mut filled = 0;
        while filled < BLOCK {
            let read = from.read(&mut buffer[filled..])?;
            if read == 0 {
                break;
            }
            filled += read;
        }
        if filled == 0 {
            break;
        }
        let block = &buffer[..filled];
        if block.iter().all(|&b| b == 0) {
            to.seek(SeekFrom::Current(filled as i64))?;
        } else {
            to.write_all(block)?;
        }
        length += filled as u64;
        if filled < BLOCK {
            break;
        }
    }
    // A file that ends in zeros has its length only once it is set.
    to.set_len(length)?;
    Ok(length)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn the_copy_is_the_same_bytes_and_its_zeros_take_no_room() {
        let dir = std::env::temp_dir().join(format!("gh-sparse-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Data, 40 MiB of zeros, data: a gap long enough for APFS to leave as a hole.
        let mut data = vec![0u8; 48 << 20];
        data[10] = 1;
        data[(40 << 20) + 5] = 2;
        // Ends in zeros, and not on a block's edge.
        data.extend_from_slice(&[0u8; 100]);
        let path = dir.join("disk.raw");
        let mut file = File::create(&path).unwrap();
        assert_eq!(copy(&mut data.as_slice(), &mut file).unwrap(), data.len() as u64);
        drop(file);
        assert_eq!(fs::read(&path).unwrap(), data);
        use std::os::unix::fs::MetadataExt;
        let used = fs::metadata(&path).unwrap().blocks() * 512;
        // APFS decides how much of the end it fills; the long gap is a hole whatever it does.
        assert!(used < 16 << 20, "{used} bytes used for two blocks of data");
        let _ = fs::remove_dir_all(dir);
    }
}
