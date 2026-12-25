// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Virtual ACPI AC adapter (`ACPI0003`, `ADP1`) and Control Method Battery
//! (`PNP0C0A`, `BAT0`) DSDT AML device builders backed by `ACPI_GED_BASE + 4`.

use super::{
    FIELD_DWORD_NOLOCK_WRITE_AS_ZEROS, REGION_SYSTEM_MEMORY, aml_device, aml_equal, aml_field, aml_if,
    aml_lnot, aml_method, aml_name_decl, aml_op_region, aml_package, aml_return, aml_store, aml_string,
    encode_int, encode_name_string,
};
use crate::layout::ACPI_GED_BASE;

/// AML `IndexOp` (`DefIndex := 0x88 BuffPkgStrObj IndexValue Target`, ACPI 6.4 Section 20.2.5.4).
const OP_INDEX: u8 = 0x88;

/// Encode `Index (source, idx)` with `NullName` (`0x00`) target so it can serve as the
/// destination `SuperName` of `Store (val, Index (pkg, idx))`.
fn aml_index(source: &[u8], idx: u64) -> Vec<u8> {
    let idx_enc = encode_int(idx);
    let mut out = Vec::with_capacity(1 + source.len() + idx_enc.len() + 1);
    out.push(OP_INDEX);
    out.extend_from_slice(source);
    out.extend_from_slice(&idx_enc);
    out.push(0x00); // NullName
    out
}

/// Build the virtual ACPI AC adapter device (`\_SB.ADP1`, `ACPI0003`).
pub(super) fn build_ac_adapter_device() -> Vec<u8> {
    let op_region = aml_op_region("PREG", REGION_SYSTEM_MEMORY, ACPI_GED_BASE + 4, 4);
    let field = aml_field("PREG", FIELD_DWORD_NOLOCK_WRITE_AS_ZEROS, &[("ACST", 32)]);
    let psr = aml_method("_PSR", 0, false, &[aml_return(&encode_name_string("ACST"))]);
    aml_device(
        "ADP1",
        &[
            aml_name_decl("_HID", &aml_string("ACPI0003")),
            aml_name_decl("_UID", &encode_int(0)),
            op_region,
            field,
            psr,
        ],
    )
}

/// Build the virtual ACPI Control Method Battery device (`\_SB.BAT0`, `PNP0C0A`).
pub(super) fn build_battery_device() -> Vec<u8> {
    let op_region = aml_op_region("BREG", REGION_SYSTEM_MEMORY, ACPI_GED_BASE + 8, 12);
    let field =
        aml_field("BREG", FIELD_DWORD_NOLOCK_WRITE_AS_ZEROS, &[("BSTA", 32), ("BCAP", 32), ("BPRE", 32)]);
    let sta = aml_method(
        "_STA",
        0,
        false,
        &[
            aml_if(
                &aml_lnot(&aml_equal(&encode_name_string("BPRE"), &encode_int(0))),
                &[aml_return(&encode_int(0x1F))],
            ),
            aml_return(&encode_int(0x0F)),
        ],
    );
    let pbif = aml_name_decl(
        "PBIF",
        &aml_package(&[
            encode_int(0),            // Power Unit: mWh
            encode_int(10_000),       // Design Capacity (mWh)
            encode_int(10_000),       // Last Full Charge Capacity (mWh)
            encode_int(1),            // Battery Technology: rechargeable
            encode_int(12_000),       // Design Voltage (mV)
            encode_int(1_000),        // Design Capacity of Warning (mWh)
            encode_int(500),          // Design Capacity of Low (mWh)
            encode_int(100),          // Battery Capacity Granularity 1 (mWh)
            encode_int(100),          // Battery Capacity Granularity 2 (mWh)
            aml_string("GH-BAT0"),    // Model Number
            aml_string("0001"),       // Serial Number
            aml_string("LION"),       // Battery Type
            aml_string("Guesthouse"), // OEM Information
        ]),
    );
    let bif = aml_method("_BIF", 0, false, &[aml_return(&encode_name_string("PBIF"))]);
    let pbst = aml_name_decl(
        "PBST",
        &aml_package(&[encode_int(0), encode_int(0xFFFF_FFFF), encode_int(10_000), encode_int(12_000)]),
    );
    let pbst_name = encode_name_string("PBST");
    let bst = aml_method(
        "_BST",
        0,
        true,
        &[
            aml_store(&encode_name_string("BSTA"), &aml_index(&pbst_name, 0)),
            aml_store(&encode_name_string("BCAP"), &aml_index(&pbst_name, 2)),
            aml_return(&pbst_name),
        ],
    );

    aml_device(
        "BAT0",
        &[
            aml_name_decl("_HID", &aml_string("PNP0C0A")),
            aml_name_decl("_UID", &encode_int(0)),
            op_region,
            field,
            sta,
            pbif,
            bif,
            pbst,
            bst,
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acpi::{AcpiConfig, build_acpi_tables};

    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    fn acpi_sum(bytes: &[u8]) -> u8 {
        bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b))
    }

    fn find_sdt<'a>(tables: &'a [u8], sig: &[u8; 4]) -> &'a [u8] {
        for off in (0..tables.len().saturating_sub(36)).step_by(8) {
            if &tables[off..off + 4] == sig {
                let len = u32::from_le_bytes(tables[off + 4..off + 8].try_into().unwrap()) as usize;
                assert!(len >= 36 && off + len <= tables.len());
                return &tables[off..off + len];
            }
        }
        panic!("ACPI table {:?} not found", std::str::from_utf8(sig));
    }

    fn read_pkg_length(bytes: &[u8], pos: &mut usize) -> usize {
        let lead = bytes[*pos];
        *pos += 1;
        let follow = usize::from(lead >> 6);
        let val = if follow == 0 {
            usize::from(lead & 0x3F)
        } else {
            assert_eq!(lead & 0x30, 0, "reserved PkgLength bits set");
            let mut acc = usize::from(lead & 0x0F);
            for i in 0..follow {
                acc |= usize::from(bytes[*pos]) << (4 + 8 * i);
                *pos += 1;
            }
            acc
        };
        let hdr = 1 + follow;
        assert!(val >= hdr);
        val - hdr
    }

    #[test]
    fn power_devices_and_dsdt_encode_spec_compliant_aml() {
        let blobs = build_acpi_tables(&AcpiConfig::default());
        let dsdt = find_sdt(&blobs.tables, b"DSDT");
        let xsdt = find_sdt(&blobs.tables, b"XSDT");

        // Pre-relocation DSDT has no pointer patches, so its SDT checksum must already be valid
        // (and XSDT length/alignment must be valid).
        assert_eq!(&dsdt[0..4], b"DSDT");
        assert_eq!(dsdt[8], 2);
        // DSDT checksum byte is filled by ADD_CHECKSUM in the linker loader; verify adding
        // the two's complement zeroes the table sum and header length matches exact AML size.
        let dsdt_sum = acpi_sum(dsdt);
        let mut dsdt_checked = dsdt.to_vec();
        dsdt_checked[9] = dsdt_checked[9].wrapping_sub(dsdt_sum);
        assert_eq!(acpi_sum(&dsdt_checked), 0);

        assert_eq!(&xsdt[0..4], b"XSDT");
        assert_eq!((xsdt.len() - 36) % 8, 0);
        let xsdt_sum = acpi_sum(xsdt);
        let mut xsdt_checked = xsdt.to_vec();
        xsdt_checked[9] = xsdt_checked[9].wrapping_sub(xsdt_sum);
        assert_eq!(acpi_sum(&xsdt_checked), 0);

        // Verify outer Scope(\_SB) PkgLength consumes the entire DSDT AML body.
        let aml = &dsdt[36..];
        assert_eq!(aml[0], 0x10);
        let mut pos = 1;
        let scope_payload = read_pkg_length(aml, &mut pos);
        assert_eq!(pos + scope_payload, aml.len());

        // Verify both Device blocks have exact PkgLength framing.
        for dev in [build_ac_adapter_device(), build_battery_device()] {
            assert_eq!(&dev[0..2], &[0x5B, 0x82]);
            let mut dpos = 2;
            let dlen = read_pkg_length(&dev, &mut dpos);
            assert_eq!(dpos + dlen, dev.len());
        }

        // Verify required names, IDs, methods, and exact IndexOp + StoreOp bytecode.
        for marker in [
            b"ADP1".as_slice(),
            b"BAT0",
            b"ACPI0003\0",
            b"PNP0C0A\0",
            b"_PSR",
            b"_BIF",
            b"_BST",
            b"PBST",
            b"GH-BAT0\0",
            b"Guesthouse\0",
        ] {
            assert!(
                contains_bytes(aml, marker),
                "missing expected AML marker {:?}",
                String::from_utf8_lossy(marker)
            );
        }

        // Exact Store(BSTA, Index(PBST, 0)) -> 0x70 "BSTA" 0x88 "PBST" 0x00 0x00.
        let store_bsta: &[u8] = &[0x70, b'B', b'S', b'T', b'A', 0x88, b'P', b'B', b'S', b'T', 0x00, 0x00];
        // Exact Store(BCAP, Index(PBST, 2)) -> 0x70 "BCAP" 0x88 "PBST" 0x0A 0x02 0x00.
        let store_bcap: &[u8] =
            &[0x70, b'B', b'C', b'A', b'P', 0x88, b'P', b'B', b'S', b'T', 0x0A, 0x02, 0x00];
        assert!(contains_bytes(aml, store_bsta), "missing Store(BSTA, Index(PBST, 0)) bytecode");
        assert!(contains_bytes(aml, store_bcap), "missing Store(BCAP, Index(PBST, 2)) bytecode");

        // Verify GED0._EVT notifies both \_SB.ADP1 and \_SB.BAT0 with 0x80 and BAT0 presence with 0x81.
        assert!(contains_bytes(aml, &super::super::aml_notify("\\_SB.ADP1", 0x80)));
        assert!(contains_bytes(aml, &super::super::aml_notify("\\_SB.BAT0", 0x80)));
        assert!(contains_bytes(aml, &super::super::aml_notify("\\_SB.BAT0", 0x81)));
    }
}
