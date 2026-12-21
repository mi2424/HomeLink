use anyhow::{bail, Result};

pub fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn from_hex(text: &str) -> Result<Vec<u8>> {
    let text = text.as_bytes();
    if text.len() % 2 != 0 {
        bail!("hex text has an odd length");
    }
    let nibble = |c: u8| -> Result<u8> {
        Ok(match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => bail!("invalid hex character"),
        })
    };
    let mut out = Vec::with_capacity(text.len() / 2);
    for pair in text.chunks(2) {
        out.push((nibble(pair[0])? << 4) | nibble(pair[1])?);
    }
    Ok(out)
}

/// The 9-digit device ID shown to the user. It is derived from the device's
/// public key, so it stays the same when the IP address changes. Trust is
/// always decided by the full public key, never by this short ID.
pub fn device_id(public_key: &[u8]) -> String {
    let hash = blake3::hash(public_key);
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash.as_bytes()[..8]);
    format!("{:09}", u64::from_be_bytes(first) % 1_000_000_000)
}

/// "123456789" -> "123 456 789"
pub fn format_id(id: &str) -> String {
    let mut out = String::new();
    for (i, c) in id.chars().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        let data = [0u8, 1, 0xab, 0xff];
        assert_eq!(to_hex(&data), "0001abff");
        assert_eq!(from_hex("0001abff").unwrap(), data);
        assert!(from_hex("abc").is_err());
        assert!(from_hex("zz").is_err());
    }

    #[test]
    fn device_id_is_nine_digits_and_stable() {
        let id = device_id(b"some public key");
        assert_eq!(id.len(), 9);
        assert!(id.chars().all(|c| c.is_ascii_digit()));
        assert_eq!(id, device_id(b"some public key"));
        assert_eq!(format_id("123456789"), "123 456 789");
    }
}
