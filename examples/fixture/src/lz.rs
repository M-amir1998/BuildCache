//! A tiny LZ77-style codec. Format: a sequence of tokens, each starting with
//! a tag byte. Tag 0x00 = literal run (u8 length, bytes). Tag 0x01 = match
//! (u16 little-endian distance, u8 length). Anything else is corrupt.

const WINDOW: usize = 4096;
const MIN_MATCH: usize = 4;
const MAX_MATCH: usize = 255;

pub fn compress(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut literals: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < input.len() {
        let (dist, len) = longest_match(input, i);
        if len >= MIN_MATCH {
            flush(&mut out, &mut literals);
            out.push(0x01);
            out.extend_from_slice(&(dist as u16).to_le_bytes());
            out.push(len as u8);
            i += len;
        } else {
            literals.push(input[i]);
            if literals.len() == 255 {
                flush(&mut out, &mut literals);
            }
            i += 1;
        }
    }
    flush(&mut out, &mut literals);
    out
}

fn flush(out: &mut Vec<u8>, literals: &mut Vec<u8>) {
    if !literals.is_empty() {
        out.push(0x00);
        out.push(literals.len() as u8);
        out.extend_from_slice(literals);
        literals.clear();
    }
}

fn longest_match(input: &[u8], pos: usize) -> (usize, usize) {
    let start = pos.saturating_sub(WINDOW);
    let mut best = (0, 0);
    for cand in start..pos {
        let mut len = 0;
        while len < MAX_MATCH && pos + len < input.len() && input[cand + len] == input[pos + len] {
            len += 1;
        }
        if len > best.1 {
            best = (pos - cand, len);
        }
    }
    best
}

pub fn decompress(data: &[u8]) -> Option<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0;
    while i < data.len() {
        match data[i] {
            0x00 => {
                let n = *data.get(i + 1)? as usize;
                out.extend_from_slice(data.get(i + 2..i + 2 + n)?);
                i += 2 + n;
            }
            0x01 => {
                let d = u16::from_le_bytes([*data.get(i + 1)?, *data.get(i + 2)?]) as usize;
                let n = *data.get(i + 3)? as usize;
                if d == 0 || d > out.len() {
                    return None;
                }
                for _ in 0..n {
                    out.push(out[out.len() - d]);
                }
                i += 4;
            }
            _ => return None,
        }
    }
    Some(out)
}
