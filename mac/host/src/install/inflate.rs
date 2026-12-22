// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Pure-Rust RFC 1951 raw DEFLATE decompressor for qcow2 compressed clusters.

const MAX_BITS: usize = 15;
const FAST_BITS: usize = 9;
const FAST_SIZE: usize = 1 << FAST_BITS;
const FAST_MASK: usize = FAST_SIZE - 1;

const CODE_LEN_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195,
    227, 258,
];
const LEN_EXTRA: [u8; 29] =
    [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];

const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073,
    4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

struct BitReader<'a> {
    buf: &'a [u8],
    pos: usize,
    bits: u64,
    nbits: u32,
}

impl<'a> BitReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0, bits: 0, nbits: 0 }
    }

    #[inline]
    fn refill(&mut self) {
        while self.nbits <= 56 && self.pos < self.buf.len() {
            self.bits |= u64::from(self.buf[self.pos]) << self.nbits;
            self.pos += 1;
            self.nbits += 8;
        }
    }

    #[inline]
    fn read_bits(&mut self, n: u32) -> Result<u32, String> {
        if n == 0 {
            return Ok(0);
        }
        if self.nbits < n {
            self.refill();
            if self.nbits < n {
                return Err("Compressed cluster ended unexpectedly.".into());
            }
        }
        let val = (self.bits & ((1u64 << n) - 1)) as u32;
        self.bits >>= n;
        self.nbits -= n;
        Ok(val)
    }

    #[inline]
    fn align_to_byte(&mut self) {
        let drop = self.nbits & 7;
        self.bits >>= drop;
        self.nbits -= drop;
    }

    fn read_bytes_aligned(&mut self, dst: &mut [u8]) -> Result<(), String> {
        let mut out_pos = 0usize;
        while self.nbits >= 8 && out_pos < dst.len() {
            dst[out_pos] = (self.bits & 0xff) as u8;
            self.bits >>= 8;
            self.nbits -= 8;
            out_pos += 1;
        }
        let rem = dst.len() - out_pos;
        if rem > 0 {
            let end = self
                .pos
                .checked_add(rem)
                .filter(|&e| e <= self.buf.len())
                .ok_or_else(|| "Compressed cluster stored block is truncated.".to_owned())?;
            dst[out_pos..].copy_from_slice(&self.buf[self.pos..end]);
            self.pos = end;
        }
        Ok(())
    }
}

struct HuffmanTable {
    /// Entry layout: `(symbol << 4) | code_len`, or `0` if code length > `FAST_BITS` or invalid.
    fast: [u16; FAST_SIZE],
    counts: [u32; MAX_BITS + 1],
    first_code: [u32; MAX_BITS + 1],
    first_sym: [usize; MAX_BITS + 1],
    symbols: Vec<u16>,
}

impl HuffmanTable {
    fn build(lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0u32; MAX_BITS + 1];
        for &len in lengths {
            let bits = usize::from(len);
            if bits > MAX_BITS {
                return Err("Invalid Huffman code length in compressed cluster.".into());
            }
            if bits > 0 {
                counts[bits] += 1;
            }
        }

        // Verify the code length distribution is not oversubscribed.
        let mut left: i32 = 1;
        for &c in &counts[1..=MAX_BITS] {
            left = (left << 1) - (c as i32);
            if left < 0 {
                return Err("Oversubscribed Huffman table in compressed cluster.".into());
            }
        }

        let mut first_code = [0u32; MAX_BITS + 1];
        let mut first_sym = [0usize; MAX_BITS + 1];
        let mut next_code = [0u32; MAX_BITS + 1];
        let mut code = 0u32;
        let mut total = 0usize;
        for bits in 1..=MAX_BITS {
            code = (code + counts[bits - 1]) << 1;
            first_code[bits] = code;
            next_code[bits] = code;
            first_sym[bits] = total;
            total += counts[bits] as usize;
        }

        let mut symbols = vec![0u16; total];
        let mut offsets = first_sym;
        let mut fast = [0u16; FAST_SIZE];

        for (sym, &len) in lengths.iter().enumerate() {
            let bits = usize::from(len);
            if bits == 0 {
                continue;
            }
            let sym_u16 = sym as u16;
            let idx = offsets[bits];
            symbols[idx] = sym_u16;
            offsets[bits] += 1;

            let c = next_code[bits];
            next_code[bits] += 1;

            if bits <= FAST_BITS {
                let rev = reverse_bits(c, bits);
                let step = 1usize << bits;
                let entry = (sym_u16 << 4) | (bits as u16);
                let mut slot = rev;
                while slot < FAST_SIZE {
                    fast[slot] = entry;
                    slot += step;
                }
            }
        }

        Ok(Self { fast, counts, first_code, first_sym, symbols })
    }

    #[inline]
    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, String> {
        if br.nbits < FAST_BITS as u32 {
            br.refill();
        }
        let entry = self.fast[(br.bits as usize) & FAST_MASK];
        if entry != 0 {
            let len = u32::from(entry & 0x0f);
            if len <= br.nbits {
                br.bits >>= len;
                br.nbits -= len;
                return Ok(entry >> 4);
            }
        }

        let mut code = 0u32;
        for bits in 1..=MAX_BITS {
            code = (code << 1) | br.read_bits(1)?;
            let count = self.counts[bits];
            let first = self.first_code[bits];
            if code >= first && (code - first) < count {
                let idx = self.first_sym[bits] + (code - first) as usize;
                return Ok(self.symbols[idx]);
            }
        }
        Err("Invalid Huffman symbol in compressed cluster.".into())
    }
}

#[inline]
fn reverse_bits(mut code: u32, len: usize) -> usize {
    let mut rev = 0usize;
    for _ in 0..len {
        rev = (rev << 1) | ((code & 1) as usize);
        code >>= 1;
    }
    rev
}

fn fixed_tables() -> Result<(HuffmanTable, HuffmanTable), String> {
    let mut lit = [0u8; 288];
    for b in &mut lit[0..=143] {
        *b = 8;
    }
    for b in &mut lit[144..=255] {
        *b = 9;
    }
    for b in &mut lit[256..=279] {
        *b = 7;
    }
    for b in &mut lit[280..=287] {
        *b = 8;
    }
    let dist = [5u8; 32];
    Ok((HuffmanTable::build(&lit)?, HuffmanTable::build(&dist)?))
}

fn read_dynamic_tables(br: &mut BitReader<'_>) -> Result<(HuffmanTable, HuffmanTable), String> {
    let hlit = br.read_bits(5)? as usize + 257;
    let hdist = br.read_bits(5)? as usize + 1;
    let hclen = br.read_bits(4)? as usize + 4;

    if hlit > 286 || hdist > 32 {
        return Err("Invalid dynamic Huffman header in compressed cluster.".into());
    }

    let mut cl_lens = [0u8; 19];
    for i in 0..hclen {
        cl_lens[CODE_LEN_ORDER[i]] = br.read_bits(3)? as u8;
    }
    let cl_table = HuffmanTable::build(&cl_lens)?;

    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let sym = cl_table.decode(br)?;
        match sym {
            0..=15 => lengths.push(sym as u8),
            16 => {
                let Some(&prev) = lengths.last() else {
                    return Err("Invalid Huffman repeat code at start of table.".into());
                };
                let rep = br.read_bits(2)? as usize + 3;
                if lengths.len() + rep > total {
                    return Err("Huffman code-length table overflows header count.".into());
                }
                lengths.resize(lengths.len() + rep, prev);
            }
            17 => {
                let rep = br.read_bits(3)? as usize + 3;
                if lengths.len() + rep > total {
                    return Err("Huffman zero-repeat overflows header count.".into());
                }
                lengths.resize(lengths.len() + rep, 0);
            }
            18 => {
                let rep = br.read_bits(7)? as usize + 11;
                if lengths.len() + rep > total {
                    return Err("Huffman long zero-repeat overflows header count.".into());
                }
                lengths.resize(lengths.len() + rep, 0);
            }
            _ => return Err("Invalid code-length symbol in compressed cluster.".into()),
        }
    }

    if lengths[256] == 0 {
        return Err("Dynamic Huffman table omits end-of-block symbol.".into());
    }

    let lit_table = HuffmanTable::build(&lengths[..hlit])?;
    let dist_table = HuffmanTable::build(&lengths[hlit..])?;
    Ok((lit_table, dist_table))
}

fn decode_huffman_block(
    br: &mut BitReader<'_>,
    lit_table: &HuffmanTable,
    dist_table: &HuffmanTable,
    out: &mut [u8],
    out_pos: &mut usize,
) -> Result<(), String> {
    loop {
        let sym = lit_table.decode(br)?;
        match sym {
            0..=255 => {
                if *out_pos >= out.len() {
                    return Err("Compressed cluster expanded past cluster size.".into());
                }
                out[*out_pos] = sym as u8;
                *out_pos += 1;
            }
            256 => return Ok(()),
            257..=285 => {
                let li = usize::from(sym - 257);
                let length = usize::from(LEN_BASE[li]) + br.read_bits(u32::from(LEN_EXTRA[li]))? as usize;
                let dsym = dist_table.decode(br)?;
                if dsym >= 30 {
                    return Err("Invalid distance code in compressed cluster.".into());
                }
                let di = usize::from(dsym);
                let dist = usize::from(DIST_BASE[di]) + br.read_bits(u32::from(DIST_EXTRA[di]))? as usize;
                if dist == 0 || dist > *out_pos {
                    return Err("Compressed cluster back-reference reaches before cluster start.".into());
                }
                let end = out_pos
                    .checked_add(length)
                    .filter(|&e| e <= out.len())
                    .ok_or_else(|| "Compressed cluster expanded past cluster size.".to_owned())?;
                let src_start = *out_pos - dist;
                if dist >= length {
                    out.copy_within(src_start..src_start + length, *out_pos);
                } else {
                    for i in 0..length {
                        out[*out_pos + i] = out[src_start + i];
                    }
                }
                *out_pos = end;
            }
            _ => return Err("Reserved literal/length symbol in compressed cluster.".into()),
        }
    }
}

/// Decompresses a raw RFC 1951 DEFLATE stream (no zlib/gzip wrapper) into `out`, returning the
/// exact number of decompressed bytes written. Trailing sector padding after the final block is
/// ignored.
pub(super) fn inflate_raw(input: &[u8], out: &mut [u8]) -> Result<usize, String> {
    let mut br = BitReader::new(input);
    let mut out_pos = 0usize;
    let mut cached_fixed: Option<(HuffmanTable, HuffmanTable)> = None;

    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                br.align_to_byte();
                let mut hdr = [0u8; 4];
                br.read_bytes_aligned(&mut hdr)?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]);
                let nlen = u16::from_le_bytes([hdr[2], hdr[3]]);
                if len != !nlen {
                    return Err("Corrupt stored block length in compressed cluster.".into());
                }
                let end = out_pos
                    .checked_add(usize::from(len))
                    .filter(|&e| e <= out.len())
                    .ok_or_else(|| "Compressed cluster expanded past cluster size.".to_owned())?;
                br.read_bytes_aligned(&mut out[out_pos..end])?;
                out_pos = end;
            }
            1 => {
                let (lit, dist) = match &cached_fixed {
                    Some(tables) => tables,
                    None => {
                        cached_fixed = Some(fixed_tables()?);
                        cached_fixed.as_ref().expect("just populated")
                    }
                };
                decode_huffman_block(&mut br, lit, dist, out, &mut out_pos)?;
            }
            2 => {
                let (lit, dist) = read_dynamic_tables(&mut br)?;
                decode_huffman_block(&mut br, &lit, &dist, out, &mut out_pos)?;
            }
            _ => return Err("Reserved DEFLATE block type in compressed cluster.".into()),
        }
        if bfinal != 0 {
            break;
        }
    }

    Ok(out_pos)
}
