// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! A qcow2 disk image converted into a sparse raw disk image in pure Rust.
//!
//! Fedora publishes its generic cloud image only as qcow2. Unallocated, zero-flagged, and
//! all-zero clusters are left as holes so APFS stores only written data (a 5 GiB Fedora image
//! takes ~0.8 GiB on disk).

#[path = "inflate.rs"]
mod inflate;
#[path = "qcow2.rs"]
mod qcow2;

use std::path::Path;

pub use qcow2::convert_qcow2_to_raw;

/// Legacy QEMU command-line builder retained for compatibility with callers/tests.
pub fn qemu_args(source: &Path, socket: &Path) -> Vec<String> {
    let text = |path: &Path| path.display().to_string().replace(',', ",,");
    vec![
        "-M".into(),
        "none".into(),
        "-accel".into(),
        "qtest".into(),
        "-nodefaults".into(),
        "-display".into(),
        "none".into(),
        "-qmp".into(),
        format!("unix:{},server=on,wait=off", text(socket)),
        "-blockdev".into(),
        format!("driver=file,filename={},node-name=srcf,read-only=on", text(source)),
        "-blockdev".into(),
        "driver=qcow2,file=srcf,node-name=src,read-only=on".into(),
    ]
}

/// What in a qcow2 image's header would make a reader open another file of the Mac by a path the
/// image chose, if anything does: a backing file, or an external data file (the header's
/// incompatible feature bit 2, from version 3). Either would put that file's bytes on the new
/// disk, where the guest reads them. The images taken here are whole in one file.
pub fn names_another_file(header: &[u8]) -> Option<&'static str> {
    let number = |at: usize, len: usize| {
        header
            .get(at..at + len)
            .map(|bytes| bytes.iter().fold(0u64, |sum, byte| (sum << 8) | u64::from(*byte)))
    };
    if number(8, 8)? != 0 || number(16, 4)? != 0 {
        return Some("a backing file");
    }
    if number(4, 4)? >= 3 && number(72, 8).is_none_or(|features| features & 0b100 != 0) {
        return Some("an external data file");
    }
    None
}

/// Converts the qcow2 image at `source` into the sparse raw disk image `target`.
///
/// The `_qemu` and `_socket` parameters are kept for source compatibility with existing callers;
/// conversion runs entirely in-process in pure Rust without spawning QEMU. `target` must not
/// already exist.
pub fn qcow2_to_raw(_qemu: &Path, source: &Path, target: &Path, _socket: &Path) -> Result<(), String> {
    convert_qcow2_to_raw(source, target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::io;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("gh-convert-{name}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Raw DEFLATE compression using macOS system `libz` (test-only helper to generate
    /// QEMU-identical compressed qcow2 clusters across stored, fixed, and dynamic Huffman modes).
    #[repr(C)]
    struct ZStream {
        next_in: *const u8,
        avail_in: libc::c_uint,
        total_in: libc::c_ulong,
        next_out: *mut u8,
        avail_out: libc::c_uint,
        total_out: libc::c_ulong,
        msg: *const libc::c_char,
        state: *mut libc::c_void,
        zalloc: *mut libc::c_void,
        zfree: *mut libc::c_void,
        opaque: *mut libc::c_void,
        data_type: libc::c_int,
        adler: libc::c_ulong,
        reserved: libc::c_ulong,
    }

    #[link(name = "z")]
    unsafe extern "C" {
        fn zlibVersion() -> *const libc::c_char;
        fn deflateInit2_(
            strm: *mut ZStream,
            level: libc::c_int,
            method: libc::c_int,
            window_bits: libc::c_int,
            mem_level: libc::c_int,
            strategy: libc::c_int,
            version: *const libc::c_char,
            stream_size: libc::c_int,
        ) -> libc::c_int;
        fn deflate(strm: *mut ZStream, flush: libc::c_int) -> libc::c_int;
        fn deflateEnd(strm: *mut ZStream) -> libc::c_int;
    }

    fn zlib_deflate_raw(input: &[u8], level: i32, window_bits: i32, strategy: i32) -> Vec<u8> {
        let mut out = vec![0u8; input.len() + 1024];
        let mut strm: ZStream = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            deflateInit2_(
                &raw mut strm,
                level,
                8, // Z_DEFLATED
                window_bits,
                8,
                strategy,
                zlibVersion(),
                std::mem::size_of::<ZStream>() as libc::c_int,
            )
        };
        assert_eq!(rc, 0, "deflateInit2_ failed: {rc}");
        strm.next_in = input.as_ptr();
        strm.avail_in = input.len() as libc::c_uint;
        strm.next_out = out.as_mut_ptr();
        strm.avail_out = out.len() as libc::c_uint;
        let rc = unsafe { deflate(&raw mut strm, 4) }; // Z_FINISH
        let total = strm.total_out as usize;
        unsafe {
            deflateEnd(&raw mut strm);
        }
        assert_eq!(rc, 1, "deflate(Z_FINISH) expected Z_STREAM_END, got {rc}");
        out.truncate(total);
        out
    }

    fn compressed_l2_entry(cluster_bits: u32, coffset: u64, comp_len: usize) -> u64 {
        let csize_bits = cluster_bits - 8;
        let csize_shift = 62 - csize_bits;
        let end = coffset + (comp_len as u64);
        let first_sec = coffset / 512;
        let last_sec = (end - 1) / 512;
        let nb_csectors = last_sec - first_sec; // additional sectors beyond first
        assert!(nb_csectors < (1u64 << csize_bits));
        (1u64 << 62) | (nb_csectors << csize_shift) | coffset
    }

    struct Qcow2Builder {
        cluster_bits: u32,
        incompat: u64,
        compression_type: Option<u8>,
        data: Vec<u8>,
        l1_offset: u64,
        l2_offset: u64,
    }

    impl Qcow2Builder {
        fn new(version: u32, cluster_bits: u32, virtual_size: u64) -> Self {
            let cs = 1usize << cluster_bits;
            // Cluster 0: header, Cluster 1: L1 table, Cluster 2: L2 table 0.
            let mut data = vec![0u8; cs * 3];
            data[0..4].copy_from_slice(b"QFI\xfb");
            data[4..8].copy_from_slice(&version.to_be_bytes());
            data[20..24].copy_from_slice(&cluster_bits.to_be_bytes());
            data[24..32].copy_from_slice(&virtual_size.to_be_bytes());
            data[36..40].copy_from_slice(&1u32.to_be_bytes()); // l1_size = 1
            let l1_offset = cs as u64;
            let l2_offset = (cs * 2) as u64;
            data[40..48].copy_from_slice(&l1_offset.to_be_bytes());
            if version == 3 {
                data[96..100].copy_from_slice(&4u32.to_be_bytes()); // refcount_order = 4
                data[100..104].copy_from_slice(&104u32.to_be_bytes()); // header_length
            }
            // L1[0] points to L2 table at cluster 2.
            let l1_entry = (1u64 << 63) | l2_offset;
            data[cs..cs + 8].copy_from_slice(&l1_entry.to_be_bytes());
            Self { cluster_bits, incompat: 0, compression_type: None, data, l1_offset, l2_offset }
        }

        fn cluster_size(&self) -> usize {
            1usize << self.cluster_bits
        }

        fn set_incompat(&mut self, flags: u64) {
            self.incompat = flags;
            self.data[72..80].copy_from_slice(&flags.to_be_bytes());
        }

        fn set_compression_type(&mut self, ct: u8) {
            self.compression_type = Some(ct);
            self.data[100..104].copy_from_slice(&112u32.to_be_bytes());
            self.data[104] = ct;
        }

        fn align_to_cluster(&mut self) -> u64 {
            let cs = self.cluster_size();
            let rem = self.data.len() % cs;
            if rem != 0 {
                self.data.resize(self.data.len() + (cs - rem), 0);
            }
            self.data.len() as u64
        }

        fn write_l2_entry(&mut self, idx: usize, entry: u64) {
            let off = (self.l2_offset as usize) + idx * 8;
            self.data[off..off + 8].copy_from_slice(&entry.to_be_bytes());
        }

        fn write_extended_l2_entry(&mut self, idx: usize, entry: u64, sub_bitmap: u64) {
            let off = (self.l2_offset as usize) + idx * 16;
            self.data[off..off + 8].copy_from_slice(&entry.to_be_bytes());
            self.data[off + 8..off + 16].copy_from_slice(&sub_bitmap.to_be_bytes());
        }

        fn add_raw_cluster(&mut self, l2_idx: usize, bytes: &[u8]) {
            let cs = self.cluster_size();
            assert_eq!(bytes.len(), cs);
            let off = self.align_to_cluster();
            self.data.extend_from_slice(bytes);
            self.write_l2_entry(l2_idx, (1u64 << 63) | off);
        }

        fn add_zero_cluster(&mut self, l2_idx: usize) {
            self.write_l2_entry(l2_idx, 1u64); // L2_ZERO_FLAG
        }

        fn add_compressed_cluster(&mut self, l2_idx: usize, comp: &[u8], unaligned_pad: usize) {
            if unaligned_pad > 0 {
                self.data.resize(self.data.len() + unaligned_pad, 0xee);
            }
            let coffset = self.data.len() as u64;
            self.data.extend_from_slice(comp);
            let entry = compressed_l2_entry(self.cluster_bits, coffset, comp.len());
            self.write_l2_entry(l2_idx, entry);
        }
    }

    #[test]
    fn qemu_runs_with_no_machine_and_no_jit_and_reads_the_image_only() {
        let args = qemu_args(Path::new("/d/Fedora,1.qcow2"), Path::new("/r/f/convert.sock"));
        let line = args.join(" ");
        assert!(line.starts_with("-M none -accel qtest -nodefaults -display none"));
        assert!(line.contains("-qmp unix:/r/f/convert.sock,server=on,wait=off"));
        assert!(line.contains("filename=/d/Fedora,,1.qcow2,node-name=srcf,read-only=on"));
        assert!(line.contains("driver=qcow2,file=srcf,node-name=src,read-only=on"));
    }

    /// With a real image: `GH_QCOW2=... cargo test real_image -- --ignored`.
    #[test]
    #[ignore]
    fn a_real_image_is_copied_whole_and_sparse() {
        let Some(image) = std::env::var_os("GH_QCOW2") else {
            return;
        };
        let scratch = Scratch::new("real");
        let target = scratch.0.join("disk.img");
        convert_qcow2_to_raw(Path::new(&image), &target).unwrap();
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(&target).unwrap();
        eprintln!("{} bytes long, {} used", meta.len(), meta.blocks() * 512);
        assert!(meta.len() > 1 << 30 && meta.blocks() * 512 < meta.len());
        let mut head = [0u8; 512 + 8];
        io::Read::read_exact(&mut File::open(&target).unwrap(), &mut head).unwrap();
        assert_eq!(&head[512..520], b"EFI PART", "a GPT disk");
    }

    /// A qcow2 header of `version` with the fields that name another file set as given.
    fn header(version: u32, backing_offset: u64, backing_size: u32, incompatible: u64) -> Vec<u8> {
        let mut bytes = vec![0u8; 104];
        bytes[..4].copy_from_slice(b"QFI\xfb");
        bytes[4..8].copy_from_slice(&version.to_be_bytes());
        bytes[8..16].copy_from_slice(&backing_offset.to_be_bytes());
        bytes[16..20].copy_from_slice(&backing_size.to_be_bytes());
        bytes[72..80].copy_from_slice(&incompatible.to_be_bytes());
        bytes
    }

    #[test]
    fn an_image_that_names_another_file_is_refused_before_qemu_opens_it() {
        assert_eq!(names_another_file(&header(3, 0, 0, 0)), None);
        assert_eq!(names_another_file(&header(3, 0, 0, 0b011)), None);
        assert_eq!(names_another_file(&header(2, 0, 0, 0)[..72]), None);
        assert_eq!(names_another_file(&header(3, 0x200, 17, 0)), Some("a backing file"));
        assert_eq!(names_another_file(&header(2, 0, 9, 0)), Some("a backing file"));
        assert_eq!(names_another_file(&header(3, 0, 0, 0b100)), Some("an external data file"));
        assert_eq!(names_another_file(&header(3, 0, 0, 0)[..72]), Some("an external data file"));

        let scratch = Scratch::new("ref");
        let image = scratch.0.join("image.qcow2");
        fs::write(&image, header(3, 0x200, 17, 0)).unwrap();
        let target = scratch.0.join("disk.img");
        let error =
            qcow2_to_raw(Path::new("/nonexistent/qemu"), &image, &target, &scratch.0.join("s")).unwrap_err();
        assert!(error.contains("a backing file"), "{error}");
        assert!(!target.exists());
    }

    #[test]
    fn a_target_that_is_there_is_not_written_over() {
        let scratch = Scratch::new("exists");
        let target = scratch.0.join("disk.img");
        fs::write(&target, b"keep").unwrap();
        let error = qcow2_to_raw(
            Path::new("/nonexistent/qemu"),
            &scratch.0.join("x.qcow2"),
            &target,
            &scratch.0.join("s"),
        )
        .unwrap_err();
        assert!(error.contains("there already"));
        assert_eq!(fs::read(&target).unwrap(), b"keep");
    }

    #[test]
    fn pure_rust_qcow2_v2_and_v3_raw_sparse_and_compressed_clusters() {
        let scratch = Scratch::new("v2v3");
        let cluster_bits = 12; // 4 KiB clusters
        let cs = 1usize << cluster_bits;
        // 8 clusters + partial trailing 777 bytes.
        let virtual_size = (8 * cs + 777) as u64;

        let mut expected = vec![0u8; virtual_size as usize];
        // Cluster 0: uncompressed pattern.
        let c0: Vec<u8> = (0..cs).map(|i| ((i * 7 + 3) & 0xff) as u8).collect();
        expected[0..cs].copy_from_slice(&c0);

        // Cluster 1: unallocated (all zeros).
        // Cluster 2: v3 zero-flag (or unallocated in v2).

        // Cluster 3: zlib-compressed dynamic Huffman with repeating + pseudo-random regions (wbits=-12 like QEMU).
        let mut c3 = vec![0u8; cs];
        for (i, b) in c3.iter_mut().enumerate() {
            *b = if i < 1500 {
                b"FEDORA-QCOW2-TEST-DATA-"[i % 23]
            } else if i < 2500 {
                0xaa
            } else {
                ((i.wrapping_mul(251) ^ (i >> 3)) & 0xff) as u8
            };
        }
        expected[3 * cs..4 * cs].copy_from_slice(&c3);

        // Cluster 4: zlib-compressed fixed Huffman (Z_FIXED = 4, wbits=-15).
        let c4: Vec<u8> = (0..cs).map(|i| b"ABCDE12345"[i % 10]).collect();
        expected[4 * cs..5 * cs].copy_from_slice(&c4);

        // Cluster 5: zlib-compressed stored block (level 0).
        let c5: Vec<u8> = (0..cs).map(|i| ((i * 131 + 17) & 0xff) as u8).collect();
        expected[5 * cs..6 * cs].copy_from_slice(&c5);

        // Cluster 6: allocated all-zero cluster (must remain sparse on target).
        let c6 = vec![0u8; cs];

        // Cluster 8 (partial final cluster): compressed right at EOF without sector padding!
        let mut c8 = vec![0u8; cs];
        for (i, b) in c8[..777].iter_mut().enumerate() {
            *b = ((i * 19 + 5) & 0xff) as u8;
        }
        expected[8 * cs..8 * cs + 777].copy_from_slice(&c8[..777]);

        for version in [2u32, 3u32] {
            let mut b = Qcow2Builder::new(version, cluster_bits, virtual_size);
            if version == 3 {
                // Set dirty bit (allowed for RO) + compression-type bit with zlib (0).
                b.set_incompat(0b1001);
                b.set_compression_type(0);
            }
            b.add_raw_cluster(0, &c0);
            if version == 3 {
                b.add_zero_cluster(2);
            }
            b.add_raw_cluster(6, &c6);
            // Non-512-byte-aligned compressed cluster offsets (like QEMU packs them).
            let comp3 = zlib_deflate_raw(&c3, 6, -12, 0);
            b.add_compressed_cluster(3, &comp3, 37);
            let comp4 = zlib_deflate_raw(&c4, 6, -15, 4);
            b.add_compressed_cluster(4, &comp4, 19);
            let comp5 = zlib_deflate_raw(&c5, 0, -12, 0);
            b.add_compressed_cluster(5, &comp5, 3);
            // Compressed cluster sitting at EOF (no trailing padding past stream end).
            let comp8 = zlib_deflate_raw(&c8, 9, -12, 0);
            b.add_compressed_cluster(8, &comp8, 11);

            let img = scratch.0.join(format!("v{version}.qcow2"));
            let out = scratch.0.join(format!("v{version}.raw"));
            fs::write(&img, &b.data).unwrap();

            // Works with zero QEMU binary!
            qcow2_to_raw(Path::new("/nonexistent/qemu"), &img, &out, &scratch.0.join("unused.sock")).unwrap();
            assert_eq!(fs::read(&out).unwrap(), expected, "v{version} exact byte mismatch");
        }
    }

    #[test]
    fn pure_rust_qcow2_preserves_apfs_sparse_holes() {
        let scratch = Scratch::new("sparse");
        let cluster_bits = 16; // 64 KiB clusters
        let cs = 1usize << cluster_bits;
        let virtual_size: u64 = 64 << 20; // 64 MiB virtual disk with only 2 written clusters

        let mut b = Qcow2Builder::new(3, cluster_bits, virtual_size);
        let first = vec![0x42u8; cs];
        let last = vec![0x99u8; cs];
        b.add_raw_cluster(0, &first);
        // Zero-flagged cluster and allocated all-zero cluster in between.
        b.add_zero_cluster(10);
        b.add_raw_cluster(20, &vec![0u8; cs]);
        // Cluster 1000 is at ~62.5 MiB.
        b.add_raw_cluster(1000, &last);

        let img = scratch.0.join("sparse.qcow2");
        let out = scratch.0.join("sparse.raw");
        fs::write(&img, &b.data).unwrap();
        convert_qcow2_to_raw(&img, &out).unwrap();

        use std::os::unix::fs::{FileExt, MetadataExt};
        let meta = fs::metadata(&out).unwrap();
        assert_eq!(meta.len(), virtual_size);
        let used_bytes = meta.blocks() * 512;
        assert!(used_bytes < 16 << 20, "expected sparse file, but {used_bytes} bytes allocated");

        let f = File::open(&out).unwrap();
        let mut buf = vec![0u8; cs];
        f.read_exact_at(&mut buf, 0).unwrap();
        assert_eq!(buf, first);
        f.read_exact_at(&mut buf, 1000 * (cs as u64)).unwrap();
        assert_eq!(buf, last);
        f.read_exact_at(&mut buf, 500 * (cs as u64)).unwrap();
        assert!(buf.iter().all(|&x| x == 0));
    }

    #[test]
    fn pure_rust_qcow2_v3_extended_l2_subclusters() {
        let scratch = Scratch::new("extl2");
        let cluster_bits = 14; // 16 KiB clusters, 512 B subclusters
        let cs = 1usize << cluster_bits;
        let sub = cs / 32;
        let virtual_size = (cs * 2) as u64;

        let mut b = Qcow2Builder::new(3, cluster_bits, virtual_size);
        b.set_incompat(1 << 4); // INCOMPAT_EXTENDED_L2
        let host_off = b.align_to_cluster();
        let mut cluster_data = vec![0u8; cs];
        cluster_data[0..sub].fill(0x11);
        cluster_data[5 * sub..6 * sub].fill(0x55);
        cluster_data[31 * sub..32 * sub].fill(0xee);
        b.data.extend_from_slice(&cluster_data);

        // Allocate subclusters 0 and 31, mark subcluster 5 as read-as-zero (must stay zero!).
        let alloc_mask: u64 = (1 << 0) | (1 << 31);
        let zero_mask: u64 = (1u64 << 5) << 32;
        b.write_extended_l2_entry(0, (1u64 << 63) | host_off, alloc_mask | zero_mask);

        let img = scratch.0.join("extl2.qcow2");
        let out = scratch.0.join("extl2.raw");
        fs::write(&img, &b.data).unwrap();
        convert_qcow2_to_raw(&img, &out).unwrap();

        let raw = fs::read(&out).unwrap();
        assert_eq!(raw.len(), virtual_size as usize);
        assert!(raw[0..sub].iter().all(|&x| x == 0x11));
        assert!(raw[5 * sub..6 * sub].iter().all(|&x| x == 0));
        assert!(raw[31 * sub..32 * sub].iter().all(|&x| x == 0xee));
        assert!(raw[cs..].iter().all(|&x| x == 0));
    }

    #[test]
    fn pure_rust_qcow2_rejects_malformed_unsupported_and_out_of_bounds_images() {
        let scratch = Scratch::new("reject");

        let assert_fails = |name: &str, bytes: &[u8], expect_substr: &str| {
            let img = scratch.0.join(format!("{name}.qcow2"));
            let out = scratch.0.join(format!("{name}.raw"));
            fs::write(&img, bytes).unwrap();
            let err = convert_qcow2_to_raw(&img, &out).unwrap_err();
            assert!(err.contains(expect_substr), "{name}: expected '{expect_substr}', got '{err}'");
            assert!(!out.exists(), "{name}: partial target file was not cleaned up");
        };

        // Bad magic & version.
        assert_fails("bad-magic", &[0u8; 104], "not a qcow2");
        assert_fails("v1", &header(1, 0, 0, 0), "unsupported qcow2 version");
        assert_fails("v4", &header(4, 0, 0, 0), "unsupported qcow2 version");

        // Backing file & external data file.
        assert_fails("backing", &header(3, 0x100, 10, 0), "a backing file");
        assert_fails("ext-data", &header(3, 0, 0, 1 << 2), "an external data file");

        // Corrupt image bit & unknown incompatible feature bit.
        let mut corrupt = Qcow2Builder::new(3, 12, 4096);
        corrupt.set_incompat(1 << 1);
        assert_fails("corrupt-flag", &corrupt.data, "corrupt");

        let mut unknown = Qcow2Builder::new(3, 12, 4096);
        unknown.set_incompat(1 << 10);
        assert_fails("unknown-incompat", &unknown.data, "incompatible features");

        // Encrypted image.
        let mut enc = Qcow2Builder::new(3, 12, 4096);
        enc.data[32..36].copy_from_slice(&2u32.to_be_bytes());
        assert_fails("encrypted", &enc.data, "encrypted");

        // Zstd compression type.
        let mut zstd = Qcow2Builder::new(3, 12, 4096);
        zstd.set_incompat(1 << 3);
        zstd.set_compression_type(1);
        assert_fails("zstd", &zstd.data, "zstd");

        // Non-zero compression type without incompat bit 3.
        let mut bad_ct = Qcow2Builder::new(3, 12, 4096);
        bad_ct.set_compression_type(1);
        assert_fails("bad-ct-no-bit", &bad_ct.data, "compression_type");

        // Invalid cluster_bits.
        let mut bad_cb = Qcow2Builder::new(3, 12, 4096);
        bad_cb.data[20..24].copy_from_slice(&8u32.to_be_bytes());
        assert_fails("cb-too-small", &bad_cb.data, "cluster_bits");
        bad_cb.data[20..24].copy_from_slice(&22u32.to_be_bytes());
        assert_fails("cb-too-large", &bad_cb.data, "cluster_bits");

        // Out-of-bounds L1 table offset & overflowing L1 table offset.
        let mut oob_l1 = Qcow2Builder::new(3, 12, 4096);
        oob_l1.data[40..48].copy_from_slice(&0x100_0000u64.to_be_bytes());
        assert_fails("oob-l1", &oob_l1.data, "L1 table extends past");
        oob_l1.data[36..40].copy_from_slice(&1024u32.to_be_bytes());
        oob_l1.data[40..48].copy_from_slice(&(u64::MAX - 4095).to_be_bytes());
        assert_fails("ovf-l1", &oob_l1.data, "overflowing L1");

        // Out-of-bounds L2 table offset.
        let mut oob_l2 = Qcow2Builder::new(3, 12, 4096);
        let l1_off = oob_l2.l1_offset as usize;
        oob_l2.data[l1_off..l1_off + 8].copy_from_slice(&0x100_0000u64.to_be_bytes());
        assert_fails("oob-l2", &oob_l2.data, "L2 table");

        // Out-of-bounds data cluster offset.
        let mut oob_data = Qcow2Builder::new(3, 12, 4096);
        oob_data.write_l2_entry(0, (1u64 << 63) | 0x100_0000u64);
        assert_fails("oob-data", &oob_data.data, "data cluster");

        // Reserved bits in L2 entry (v2 does not allow L2_ZERO_FLAG).
        let mut bad_v2_zero = Qcow2Builder::new(2, 12, 4096);
        bad_v2_zero.add_zero_cluster(0);
        assert_fails("v2-zero-flag", &bad_v2_zero.data, "reserved bits");

        // Corrupt compressed cluster stream.
        let mut bad_comp = Qcow2Builder::new(3, 12, 4096);
        bad_comp.add_compressed_cluster(0, &[0xff, 0xff, 0xff, 0xff], 0);
        assert_fails("bad-deflate", &bad_comp.data, "DEFLATE");

        // Truncated compressed cluster stream (valid deflate of only 100 bytes for a 4096-byte cluster).
        let mut short_comp = Qcow2Builder::new(3, 12, 4096);
        let short = zlib_deflate_raw(&[0x41u8; 100], 6, -12, 0);
        short_comp.add_compressed_cluster(0, &short, 0);
        assert_fails("short-deflate", &short_comp.data, "decompressed to 100 bytes");
    }
}
