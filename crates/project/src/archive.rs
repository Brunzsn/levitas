//! Dependency-free SHA-256, deterministic gzip/tar writing, and gzip/tar
//! reading for plugin tarballs (SPEC §14.3/§14.4).

// ---- SHA-256 ----

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub struct Sha256 {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total: u64,
}

impl Sha256 {
    pub fn new() -> Self {
        Sha256 {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0; 64],
            buf_len: 0,
            total: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let mut a = self.h[0];
        let mut b = self.h[1];
        let mut c = self.h[2];
        let mut d = self.h[3];
        let mut e = self.h[4];
        let mut f = self.h[5];
        let mut g = self.h[6];
        let mut h = self.h[7];
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        self.h[0] = self.h[0].wrapping_add(a);
        self.h[1] = self.h[1].wrapping_add(b);
        self.h[2] = self.h[2].wrapping_add(c);
        self.h[3] = self.h[3].wrapping_add(d);
        self.h[4] = self.h[4].wrapping_add(e);
        self.h[5] = self.h[5].wrapping_add(f);
        self.h[6] = self.h[6].wrapping_add(g);
        self.h[7] = self.h[7].wrapping_add(h);
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bit_len = self.total.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buf_len != 56 {
            self.update(&[0]);
        }
        // Append length without updating total semantics further (total was
        // already captured).
        let len_bytes = bit_len.to_be_bytes();
        self.buf[56..64].copy_from_slice(&len_bytes);
        let block = self.buf;
        self.compress(&block);
        let mut out = [0u8; 32];
        for (i, word) in self.h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let digest = h.finish();
    digest.iter().map(|b| format!("{:02x}", b)).collect()
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = if crc & 1 != 0 { 0xedb88320 } else { 0 };
            crc = (crc >> 1) ^ mask;
        }
    }
    !crc
}

/// Deterministic gzip using stored DEFLATE blocks (valid gzip, no compression).
pub fn gzip_store(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 64);
    out.extend_from_slice(&[0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xff]);
    if data.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
    } else {
        let mut pos = 0usize;
        while pos < data.len() {
            let take = (data.len() - pos).min(0xffff);
            let last = pos + take == data.len();
            out.push(if last { 0x01 } else { 0x00 });
            let len = take as u16;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(&data[pos..pos + take]);
            pos += take;
        }
    }
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

pub fn gunzip(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 18 || data[0] != 0x1f || data[1] != 0x8b {
        return Err("not a gzip stream".to_string());
    }
    if data[2] != 8 {
        return Err("unsupported gzip compression method".to_string());
    }
    let flags = data[3];
    if flags & 0xe0 != 0 {
        return Err("unsupported gzip header flag".to_string());
    }
    let mut pos = 10usize;
    if flags & 4 != 0 {
        // FEXTRA: two-byte little-endian length followed by data.
        if pos + 2 > data.len() {
            return Err("truncated gzip header".to_string());
        }
        let xlen = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2 + xlen;
        if pos > data.len() {
            return Err("truncated gzip header".to_string());
        }
    }
    if flags & 8 != 0 {
        // FNAME: skip NUL-terminated name.
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        if pos >= data.len() {
            return Err("truncated gzip header".to_string());
        }
        pos += 1;
    }
    if flags & 16 != 0 {
        // FCOMMENT: skip NUL-terminated comment.
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        if pos >= data.len() {
            return Err("truncated gzip header".to_string());
        }
        pos += 1;
    }
    if flags & 2 != 0 {
        // FHCRC: two-byte header CRC16.
        if pos + 2 > data.len() {
            return Err("truncated gzip header".to_string());
        }
        pos += 2;
    }
    if pos > data.len() {
        return Err("truncated gzip header".to_string());
    }
    let mut reader = BitReader::new(&data[pos..]);
    let out = inflate(&mut reader)?;
    let consumed_bytes = reader.byte_pos();
    let trailer_pos = pos + consumed_bytes;
    if trailer_pos + 8 > data.len() {
        return Err("truncated gzip trailer".to_string());
    }
    let expected_crc = u32::from_le_bytes([
        data[trailer_pos],
        data[trailer_pos + 1],
        data[trailer_pos + 2],
        data[trailer_pos + 3],
    ]);
    let expected_size = u32::from_le_bytes([
        data[trailer_pos + 4],
        data[trailer_pos + 5],
        data[trailer_pos + 6],
        data[trailer_pos + 7],
    ]);
    if crc32(&out) != expected_crc || (out.len() as u32) != expected_size {
        return Err("gzip checksum mismatch".to_string());
    }
    Ok(out)
}

struct BitReader<'a> {
    data: &'a [u8],
    byte: usize,
    bit: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader { data, byte: 0, bit: 0 }
    }

    fn byte_pos(&self) -> usize {
        // If the deflate stream ended mid-byte, the remaining bits of the
        // current byte are padding and the trailer starts after it.
        self.byte + usize::from(self.bit != 0)
    }

    fn bit(&mut self) -> Result<u32, String> {
        if self.byte >= self.data.len() {
            return Err("unexpected end of deflate stream".to_string());
        }
        let b = self.data[self.byte];
        let v = ((b >> self.bit) & 1) as u32;
        self.bit += 1;
        if self.bit == 8 {
            self.bit = 0;
            self.byte += 1;
        }
        Ok(v)
    }

    fn bits(&mut self, n: u32) -> Result<u32, String> {
        let mut out = 0u32;
        for i in 0..n {
            out |= self.bit()? << i;
        }
        Ok(out)
    }

    fn align_byte(&mut self) {
        if self.bit != 0 {
            self.bit = 0;
            self.byte += 1;
        }
    }

    fn read_u16_le(&mut self) -> Result<u16, String> {
        self.align_byte();
        if self.byte + 2 > self.data.len() {
            return Err("unexpected end of deflate stream".to_string());
        }
        let v = u16::from_le_bytes([self.data[self.byte], self.data[self.byte + 1]]);
        self.byte += 2;
        Ok(v)
    }

    fn read_bytes(&mut self, n: usize, out: &mut Vec<u8>) -> Result<(), String> {
        self.align_byte();
        if self.byte + n > self.data.len() {
            return Err("unexpected end of deflate stream".to_string());
        }
        out.extend_from_slice(&self.data[self.byte..self.byte + n]);
        self.byte += n;
        Ok(())
    }
}

struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn build(lengths: &[u8]) -> Result<Huffman, String> {
        let mut counts = [0u16; 16];
        for &len in lengths {
            if len > 15 {
                return Err("invalid deflate code length".to_string());
            }
            if len > 0 {
                counts[len as usize] += 1;
            }
        }
        let mut offsets = [0u16; 16];
        let mut total = 0u16;
        for len in 1..16 {
            offsets[len] = total;
            total = total
                .checked_add(counts[len])
                .ok_or_else(|| "invalid deflate tree".to_string())?;
        }
        let mut left = 1i32;
        for len in 1..16 {
            left <<= 1;
            left -= counts[len] as i32;
            if left < 0 {
                return Err("oversubscribed deflate tree".to_string());
            }
        }
        let mut symbols = vec![0u16; total as usize];
        let mut cursor = offsets;
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = cursor[len as usize] as usize;
                symbols[idx] = sym as u16;
                cursor[len as usize] += 1;
            }
        }
        Ok(Huffman { counts, symbols })
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, String> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: usize = 0;
        for len in 1..=15 {
            code |= reader.bit()? as i32;
            let count = self.counts[len] as i32;
            if code - first < count {
                return Ok(self.symbols[index + (code - first) as usize]);
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("invalid deflate symbol".to_string())
    }
}

fn inflate(reader: &mut BitReader<'_>) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let bfinal = reader.bit()?;
        let btype = reader.bits(2)?;
        match btype {
            0 => {
                let len = reader.read_u16_le()?;
                let nlen = reader.read_u16_le()?;
                if len != !nlen {
                    return Err("invalid stored deflate block length".to_string());
                }
                reader.read_bytes(len as usize, &mut out)?;
            }
            1 => {
                let mut lit_lens = vec![0u8; 288];
                for i in 0..=143 {
                    lit_lens[i] = 8;
                }
                for i in 144..=255 {
                    lit_lens[i] = 9;
                }
                for i in 256..=279 {
                    lit_lens[i] = 7;
                }
                for i in 280..=287 {
                    lit_lens[i] = 8;
                }
                let dist_lens = vec![5u8; 32];
                let lit = Huffman::build(&lit_lens)?;
                let dist = Huffman::build(&dist_lens)?;
                inflate_codes(reader, &lit, &dist, &mut out)?;
            }
            2 => {
                let hlit = reader.bits(5)? as usize + 257;
                let hdist = reader.bits(5)? as usize + 1;
                let hclen = reader.bits(4)? as usize + 4;
                if hlit > 286 || hdist > 30 {
                    return Err("invalid dynamic deflate header".to_string());
                }
                const ORDER: [usize; 19] = [
                    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                ];
                let mut cl_lens = [0u8; 19];
                for i in 0..hclen {
                    cl_lens[ORDER[i]] = reader.bits(3)? as u8;
                }
                let cl = Huffman::build(&cl_lens)?;
                let total = hlit + hdist;
                let mut lengths = Vec::with_capacity(total);
                while lengths.len() < total {
                    let sym = cl.decode(reader)?;
                    match sym {
                        0..=15 => lengths.push(sym as u8),
                        16 => {
                            let Some(&prev) = lengths.last() else {
                                return Err("invalid deflate repeat".to_string());
                            };
                            let repeat = reader.bits(2)? as usize + 3;
                            for _ in 0..repeat {
                                lengths.push(prev);
                            }
                        }
                        17 => {
                            let repeat = reader.bits(3)? as usize + 3;
                            for _ in 0..repeat {
                                lengths.push(0);
                            }
                        }
                        18 => {
                            let repeat = reader.bits(7)? as usize + 11;
                            for _ in 0..repeat {
                                lengths.push(0);
                            }
                        }
                        _ => return Err("invalid deflate code-length symbol".to_string()),
                    }
                }
                if lengths.len() != total {
                    return Err("invalid deflate code lengths".to_string());
                }
                let lit = Huffman::build(&lengths[..hlit])?;
                let dist = Huffman::build(&lengths[hlit..])?;
                inflate_codes(reader, &lit, &dist, &mut out)?;
            }
            _ => return Err("invalid deflate block type".to_string()),
        }
        if bfinal == 1 {
            break;
        }
    }
    Ok(out)
}

fn inflate_codes(
    reader: &mut BitReader<'_>,
    lit: &Huffman,
    dist: &Huffman,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u32; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u32; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12,
        12, 13, 13,
    ];
    loop {
        let sym = lit.decode(reader)?;
        if sym < 256 {
            out.push(sym as u8);
        } else if sym == 256 {
            return Ok(());
        } else {
            let len_idx = sym as usize - 257;
            if len_idx >= 29 {
                return Err("invalid deflate length symbol".to_string());
            }
            let length = LEN_BASE[len_idx] as usize + reader.bits(LEN_EXTRA[len_idx])? as usize;
            let dist_sym = dist.decode(reader)? as usize;
            if dist_sym >= 30 {
                return Err("invalid deflate distance symbol".to_string());
            }
            let distance =
                DIST_BASE[dist_sym] as usize + reader.bits(DIST_EXTRA[dist_sym])? as usize;
            if distance == 0 || distance > out.len() {
                return Err("invalid deflate back-reference".to_string());
            }
            for _ in 0..length {
                let b = out[out.len() - distance];
                out.push(b);
            }
        }
    }
}

// ---- Tar ----

#[derive(Debug, Clone)]
pub struct TarEntry {
    pub path: String,
    pub data: Vec<u8>,
}

fn write_octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let s = format!("{:0width$o}", value, width = width);
    let bytes = s.as_bytes();
    let start = width.saturating_sub(bytes.len());
    for b in field.iter_mut() {
        *b = b'0';
    }
    field[width] = 0;
    let copy = &bytes[bytes.len().saturating_sub(width)..];
    field[start..start + copy.len()].copy_from_slice(copy);
}

fn split_tar_path(path: &str) -> Result<(String, String), String> {
    if path.len() <= 100 {
        return Ok((path.to_string(), String::new()));
    }
    // Split at a '/' so prefix <= 155 and name <= 100.
    let mut split = None;
    for (idx, ch) in path.char_indices() {
        if ch == '/' && idx <= 155 {
            let name = &path[idx + 1..];
            if name.len() <= 100 && !name.is_empty() {
                split = Some(idx);
            }
        }
    }
    if let Some(idx) = split {
        Ok((path[idx + 1..].to_string(), path[..idx].to_string()))
    } else if path.len() <= 255 {
        // Best effort split at 100 boundary if a slash exists after it.
        if let Some(idx) = path.rfind('/') {
            if idx <= 155 && path.len() - idx - 1 <= 100 {
                return Ok((path[idx + 1..].to_string(), path[..idx].to_string()));
            }
        }
        Err(format!("archive path too long: {}", path))
    } else {
        Err(format!("archive path too long: {}", path))
    }
}

pub fn write_tar(mut entries: Vec<TarEntry>) -> Result<Vec<u8>, String> {
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let mut out = Vec::new();
    for entry in entries {
        let path = entry.path.replace('\\', "/");
        let (name, prefix) = split_tar_path(&path)?;
        let mut header = [0u8; 512];
        let name_bytes = name.as_bytes();
        header[..name_bytes.len()].copy_from_slice(name_bytes);
        write_octal(&mut header[100..108], 0o644);
        write_octal(&mut header[108..116], 0);
        write_octal(&mut header[116..124], 0);
        write_octal(&mut header[124..136], entry.data.len() as u64);
        write_octal(&mut header[136..148], 0);
        for b in &mut header[148..156] {
            *b = b' ';
        }
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        if !prefix.is_empty() {
            let prefix_bytes = prefix.as_bytes();
            header[345..345 + prefix_bytes.len()].copy_from_slice(prefix_bytes);
        }
        let mut sum = 0u32;
        for &b in &header {
            sum += b as u32;
        }
        let checksum = format!("{:06o}\0 ", sum);
        header[148..156].copy_from_slice(checksum.as_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(&entry.data);
        let pad = (512 - (entry.data.len() % 512)) % 512;
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    out.extend(std::iter::repeat_n(0u8, 1024));
    Ok(out)
}

fn parse_octal(field: &[u8]) -> Result<u64, String> {
    let s: String = field
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| b as char)
        .collect();
    let t = s.trim();
    if t.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(t, 8).map_err(|_| format!("invalid octal field '{}' in tar header", t))
}

pub fn read_tar(data: &[u8]) -> Result<Vec<TarEntry>, String> {
    let mut entries = Vec::new();
    let mut pos = 0usize;
    let mut long_name: Option<String> = None;
    let mut pax_path: Option<String> = None;
    while pos + 512 <= data.len() {
        let header = &data[pos..pos + 512];
        if header.iter().all(|&b| b == 0) {
            break;
        }
        let name_field = &header[0..100];
        let name_end = name_field.iter().position(|&b| b == 0).unwrap_or(100);
        let name = String::from_utf8_lossy(&name_field[..name_end]).to_string();
        let prefix_end = header[345..500]
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(155);
        let prefix = String::from_utf8_lossy(&header[345..345 + prefix_end]).to_string();
        let full = if prefix.is_empty() {
            name
        } else {
            format!("{}/{}", prefix, name)
        };
        let typeflag = header[156];
        if typeflag == b'1' || typeflag == b'2' {
            return Err("tar archive contains a link entry".to_string());
        }
        let size = parse_octal(&header[124..136])? as usize;
        let data_start = pos + 512;
        if data_start + size > data.len() {
            return Err("truncated tar entry".to_string());
        }
        let payload = &data[data_start..data_start + size];
        pos = data_start + ((size + 511) / 512) * 512;
        match typeflag {
            b'L' => {
                let s = String::from_utf8_lossy(payload)
                    .trim_end_matches('\0')
                    .to_string();
                long_name = Some(s);
            }
            b'x' | b'g' => {
                // Parse pax extended headers for path.
                let text = String::from_utf8_lossy(payload);
                for record in parse_pax_records(&text) {
                    if let Some(path) = record.strip_prefix("path=") {
                        pax_path = Some(path.to_string());
                    }
                }
            }
            b'0' | 0 => {
                let final_path = pax_path
                    .take()
                    .or_else(|| long_name.take())
                    .unwrap_or(full);
                entries.push(TarEntry { path: final_path, data: payload.to_vec() });
            }
            b'5' => {
                let _ = long_name.take();
                let _ = pax_path.take();
            }
            _ => {
                // Ignore other metadata-like entries.
                let _ = long_name.take();
            }
        }
    }
    Ok(entries)
}

fn parse_pax_records(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let Some(space) = bytes[pos..].iter().position(|&b| b == b' ') else {
            break;
        };
        let len_str = &text[pos..pos + space];
        let Ok(len) = len_str.parse::<usize>() else {
            break;
        };
        if len == 0 || pos + len > bytes.len() {
            break;
        }
        let record = &text[pos + space + 1..pos + len];
        let record = record.trim_end_matches('\n');
        out.push(record.to_string());
        pos += len;
    }
    out
}

pub fn make_targz(entries: Vec<TarEntry>) -> Result<Vec<u8>, String> {
    let tar = write_tar(entries)?;
    Ok(gzip_store(&tar))
}

pub fn read_targz(bytes: &[u8]) -> Result<Vec<TarEntry>, String> {
    let tar = gunzip(bytes)?;
    read_tar(&tar)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha256_hex_of(data: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(data);
        h.finish().iter().map(|b| format!("{:02x}", b)).collect()
    }

    #[test]
    fn sha256_nist_and_rfc6234_vectors() {
        // NIST FIPS 180-4 / CAVP example vectors and RFC 6234 TEST1..TEST4.
        let vectors: &[(&[u8], &str)] = &[
            (
                b"",
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
                "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
            ),
            (
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
                "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
            ),
            (
                &[b'a'; 1_000_000],
                "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
            ),
        ];
        for (msg, expected) in vectors {
            assert_eq!(sha256_hex_of(msg), *expected, "vector len {}", msg.len());
        }
    }

    #[test]
    fn sha256_padding_boundaries_and_streaming_chunks() {
        // Cross-checked against Python hashlib for block/padding boundaries:
        // 55-byte messages fill one block with padding; 56, 63, 64, 119,
        // 120, 127, 128 need the extra padding block.
        let vectors: &[(usize, &str)] = &[
            (0, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
            (1, "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb"),
            (3, "9834876dcfb05cb167a5c24953eba58c4ac89b1adf57f28f2f9d09af107ee8f0"),
            (55, "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"),
            (56, "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"),
            (57, "f13b2d724659eb3bf47f2dd6af1accc87b81f09f59f2b75e5c0bed6589dfe8c6"),
            (63, "7d3e74a05d7db15bce4ad9ec0658ea98e3f06eeecf16b4c6fff2da457ddc2f34"),
            (64, "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"),
            (65, "635361c48bb9eab14198e76ea8ab7f1a41685d6ad62aa9146d301d4f17eb0ae0"),
            (119, "31eba51c313a5c08226adf18d4a359cfdfd8d2e816b13f4af952f7ea6584dcfb"),
            (120, "2f3d335432c70b580af0e8e1b3674a7c020d683aa5f73aaaedfdc55af904c21c"),
            (127, "c57e9278af78fa3cab38667bef4ce29d783787a2f731d4e12200270f0c32320a"),
            (128, "6836cf13bac400e9105071cd6af47084dfacad4e5e302c94bfed24e013afb73e"),
            (129, "c12cb024a2e5551cca0e08fce8f1c5e314555cc3fef6329ee994a3db752166ae"),
            (255, "b0f3323e7a3cad8ae6778340cc2a17ae0cb31c818df3767cda7c3dd423725e90"),
            (256, "02d7160d77e18c6447be80c2e355c7ed4388545271702c50253b0914c65ce5fe"),
            (257, "e8d95cc2b4bc198c54b40bd214df958afb65f5e73d2c2eafe0593cf5c635c1f0"),
            (1000, "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"),
        ];
        for (len, expected) in vectors {
            let msg = vec![b'a'; *len];
            assert_eq!(sha256_hex_of(&msg), *expected, "one-shot len {}", len);
            // Exercise streaming updates with awkward chunk splits that cross
            // the 64-byte block and 56-byte padding boundaries.
            let mut h = Sha256::new();
            let mut pos = 0usize;
            let chunks = [1usize, 7, 55, 64, 130, 13, 500];
            let mut ci = 0usize;
            while pos < msg.len() {
                let take = chunks[ci % chunks.len()].min(msg.len() - pos);
                h.update(&msg[pos..pos + take]);
                pos += take;
                ci += 1;
            }
            h.update(&[]);
            let digest: String = h.finish().iter().map(|b| format!("{:02x}", b)).collect();
            assert_eq!(digest, *expected, "streaming len {}", len);
        }
        // Arbitrary binary input spanning multiple blocks.
        let mut binary = Vec::new();
        binary.extend(0u8..=255u8);
        for _ in 0..17 {
            binary.extend_from_slice(&[0xff, 0x00, 0x80, 0x7f]);
        }
        assert_eq!(
            sha256_hex(&binary),
            "a3812cf69eab9ccdc35f59defe2668bbbf0598e089a5089ec7c76cc0b5bf6996"
        );
    }

    #[test]
    fn gzip_roundtrip() {
        let data = b"hello world hello world".repeat(100);
        let gz = gzip_store(&data);
        assert_eq!(gunzip(&gz).unwrap(), data);
    }

    #[test]
    fn tar_roundtrip() {
        let entries = vec![
            TarEntry { path: "levitas.toml".into(), data: b"x = 1\n".to_vec() },
            TarEntry { path: "src/a.lv".into(), data: b"value: int = 1\n".to_vec() },
        ];
        let tgz = make_targz(entries).unwrap();
        let got = read_targz(&tgz).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].path, "levitas.toml");
        assert_eq!(got[1].data, b"value: int = 1\n");
    }
}
