// Minimal DNS message helpers shared by the host and guest resolvers.

pub const SUFFIX: &str = "firdock.local";

// Returns the lowercase query name, the question's end offset and the query type.
pub fn question(q: &[u8]) -> Option<(String, usize, u16)> {
    let mut i = 12;
    let mut labels = Vec::new();
    loop {
        let n = *q.get(i)? as usize;
        i += 1;
        if n == 0 {
            break;
        }
        if n > 63 {
            return None;
        }
        labels.push(String::from_utf8_lossy(q.get(i..i + n)?).to_lowercase());
        i += n;
    }
    let qtype = u16::from_be_bytes([*q.get(i)?, *q.get(i + 1)?]);
    q.get(i + 3)?;
    Some((labels.join("."), i + 4, qtype))
}

pub fn is_local(name: &str) -> bool {
    name == SUFFIX || name.ends_with(&format!(".{SUFFIX}"))
}

// Answers an A query with `ip`. Other types get an empty NOERROR reply.
pub fn answer(q: &[u8], end: usize, qtype: u16, ip: [u8; 4]) -> Vec<u8> {
    let mut r = q[..end].to_vec();
    r[2] = 0x81 | (q[2] & 1);
    r[3] = 0x80;
    r[6..12].fill(0);
    r[5] = 1;
    if qtype == 1 {
        r[7] = 1;
        r.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 5, 0, 4]);
        r.extend_from_slice(&ip);
    }
    r
}
