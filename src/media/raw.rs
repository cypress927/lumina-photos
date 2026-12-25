use std::fs::File;
use std::io::Read;
use std::path::Path;

pub fn is_raw_extension(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        "arw" | "cr2" | "cr3" | "nef" | "nrw" | "dng" | "orf" | "rw2" | "raf" | "pef" | "srw"
    )
}

/// Fast pure-Rust embedded JPEG preview extractor for RAW camera files.
/// Camera RAW files (ARW/CR2/CR3/NEF/DNG/ORF/RW2/RAF) embed a high-res JPEG preview;
/// scanning the first ~12MB for the largest valid SOI..EOI JPEG stream decodes RAWs in ~15ms.
pub fn extract_raw_embedded_jpeg(path: &Path) -> Option<Vec<u8>> {
    let mut f = File::open(path).ok()?;
    let meta_len = f.metadata().ok()?.len() as usize;
    let read_cap = meta_len.min(16 * 1024 * 1024);
    let mut buf = vec![0u8; read_cap];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);

    let mut best: Option<(usize, usize)> = None;
    let mut i = 0usize;
    while i + 4 < buf.len() {
        // Look for JPEG SOI followed by a valid JPEG marker (0xFF 0xE0..0xFE or 0xDB or 0xC0)
        if buf[i] == 0xFF
            && buf[i + 1] == 0xD8
            && buf[i + 2] == 0xFF
            && matches!(buf[i + 3], 0xE0..=0xEF | 0xDB | 0xC0 | 0xC4)
        {
            if let Some(end) = find_jpeg_end(&buf, i) {
                let len = end - i;
                // Ignore tiny EXIF thumbnails (< 12KB) if larger preview exists
                if len >= 8 * 1024 && best.map_or(true, |(bs, be)| len > (be - bs)) {
                    best = Some((i, end));
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }

    best.map(|(s, e)| buf[s..e].to_vec())
}

fn find_jpeg_end(buf: &[u8], start: usize) -> Option<usize> {
    let mut pos = start + 2;
    while pos + 4 < buf.len() {
        if buf[pos] != 0xFF {
            pos += 1;
            continue;
        }
        while pos < buf.len() && buf[pos] == 0xFF {
            pos += 1;
        }
        if pos >= buf.len() {
            return None;
        }
        let marker = buf[pos];
        pos += 1;

        if marker == 0xD9 {
            return Some(pos);
        }
        if marker == 0xDA {
            // Start of Scan: scan entropy-coded data until unescaped 0xFF 0xD9
            while pos + 1 < buf.len() {
                if buf[pos] == 0xFF {
                    let next = buf[pos + 1];
                    if next == 0xD9 {
                        return Some(pos + 2);
                    }
                    if next == 0x00 || (0xD0..=0xD7).contains(&next) {
                        pos += 2;
                        continue;
                    }
                }
                pos += 1;
            }
            return None;
        }
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if pos + 2 > buf.len() {
            return None;
        }
        let seg_len = u16::from_be_bytes([buf[pos], buf[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > buf.len() {
            return None;
        }
        pos += seg_len;
    }
    None
}
