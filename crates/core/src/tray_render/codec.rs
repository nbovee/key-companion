//! Zero-dependency PNG and Windows `.ico` encoders for RGBA icon buffers.

/// Encodes an RGBA image (`width * height * 4` bytes) as a valid uncompressed
/// PNG file without any external image crates.
#[must_use]
pub fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    // Standard 8-byte PNG signature.
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    // IHDR: width, height, 8-bit depth, RGBA (color type 6), deflate/filter/no interlace.
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    write_png_chunk(&mut out, *b"IHDR", &ihdr);

    // Raw filtered scanlines (filter byte 0 = None per row).
    let row_bytes = (width as usize)
        .checked_mul(4)
        .unwrap_or_else(|| panic!("PNG row width {width} overflows usize"));
    let total_raw = (height as usize)
        .checked_mul(row_bytes + 1)
        .unwrap_or_else(|| panic!("PNG dimensions {width}x{height} overflow usize"));
    let mut raw = Vec::with_capacity(total_raw);
    for y in 0..(height as usize) {
        raw.push(0);
        let start = y * row_bytes;
        let end = start + row_bytes;
        if let Some(row) = rgba.get(start..end) {
            raw.extend_from_slice(row);
        } else {
            raw.resize(raw.len() + row_bytes, 0);
        }
    }

    let zlib = zlib_store(&raw);
    write_png_chunk(&mut out, *b"IDAT", &zlib);
    write_png_chunk(&mut out, *b"IEND", &[]);
    out
}

/// Encodes one or more square RGBA frames `(size, rgba)` as a Windows `.ico`
/// file using PNG-compressed icon directory entries (supported since Windows Vista).
#[must_use]
pub fn encode_ico(frames: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let pngs: Vec<(u32, Vec<u8>)> = frames
        .iter()
        .map(|(size, rgba)| (*size, encode_png_rgba(*size, *size, rgba)))
        .collect();

    let Ok(count) = u16::try_from(pngs.len()) else {
        panic!("ICO frame count {} exceeds u16::MAX", pngs.len());
    };
    let mut out = Vec::new();
    // ICONDIR header: reserved=0, type=1 (ICO), count.
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());

    let mut offset = 6u32 + u32::from(count) * 16;
    for (size, png) in &pngs {
        // In ICO directory entries, 256px is encoded as byte `0`.
        let dim = if *size >= 256 {
            0u8
        } else {
            u8::try_from(*size).unwrap_or(0)
        };
        let Ok(bytes_len) = u32::try_from(png.len()) else {
            panic!("ICO frame payload {} exceeds u32::MAX", png.len());
        };
        out.push(dim); // width
        out.push(dim); // height
        out.push(0); // color count
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // color planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&bytes_len.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset = offset
            .checked_add(bytes_len)
            .unwrap_or_else(|| panic!("ICO file size exceeds 4 GiB"));
    }

    for (_, png) in &pngs {
        out.extend_from_slice(png);
    }
    out
}

fn write_png_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    let Ok(len) = u32::try_from(data.len()) else {
        panic!("PNG chunk exceeds u32::MAX bytes");
    };
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = crc32(kind, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn zlib_store(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 64);
    // Zlib header: CMF=0x78 (deflate, 32K window), FLG=0x01 (no dict, FCHECK).
    out.extend_from_slice(&[0x78, 0x01]);

    let chunks = data.chunks(65_535);
    let total = chunks.len().max(1);
    if data.is_empty() {
        out.push(0x01);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(!0u16).to_le_bytes());
    } else {
        for (index, chunk) in chunks.enumerate() {
            let is_last = index + 1 == total;
            out.push(u8::from(is_last));
            let Ok(len) = u16::try_from(chunk.len()) else {
                unreachable!("chunks(65_535) always fits in u16");
            };
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }

    let adler = adler32(data);
    out.extend_from_slice(&adler.to_be_bytes());
    out
}

fn crc32(kind: [u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in kind.iter().chain(data.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + u32::from(byte)) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}
