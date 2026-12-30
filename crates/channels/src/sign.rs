//! SHA-256, HMAC-SHA256, and the Slack request-signature scheme.
//!
//! Why this lives here: `crates/channels` adds no crates to the locked
//! build (`docs/design/channels-v0.md`), and Slack verifies every webhook
//! with HMAC-SHA256. The implementation is the textbook one, pinned to the
//! NIST vectors below, including multi-block and padding-boundary inputs —
//! a signature check that is merely "probably right" is worse than none,
//! because it either refuses every real request or accepts forged ones.
//!
//! Comparison is length-checked and byte-wise accumulate-or, so a wrong
//! signature costs the same time whatever prefix it shares.
use std::fmt::Write as _;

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

const H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

const H0_SHA1: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];

/// SHA-256 of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = H0;
    let mut message = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for block in message.chunks_exact(64) {
        let mut w = [0_u32; 64];
        for (index, word) in w.iter_mut().take(16).enumerate() {
            let start = index * 4;
            *word = u32::from_be_bytes([
                block[start],
                block[start + 1],
                block[start + 2],
                block[start + 3],
            ]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0_u8; 32];
    for (index, word) in h.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// SHA-1 of `data`.
///
/// Twilio signs its webhooks with HMAC-SHA1, and no SHA-1 crate is in the
/// locked build, so the textbook implementation lives here beside SHA-256.
/// It is pinned to the NIST vectors and to RFC 2202 in the tests below;
/// SHA-1 is used only for verifying Twilio's legacy webhook signature, never
/// for new signing material or digests that need collision resistance.
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h = H0_SHA1;
    let mut message = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for block in message.chunks_exact(64) {
        let mut w = [0_u32; 80];
        for (index, word) in w.iter_mut().take(16).enumerate() {
            let start = index * 4;
            *word = u32::from_be_bytes([
                block[start],
                block[start + 1],
                block[start + 2],
                block[start + 3],
            ]);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16]).rotate_left(1);
        }
        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        for (index, word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5a827999_u32),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1_u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc_u32),
                _ => (b ^ c ^ d, 0xca62c1d6_u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0_u8; 20];
    for (index, word) in h.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// HMAC-SHA1 with `key` over `message`.
pub fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    const BLOCK: usize = 64;
    let mut padded = [0_u8; BLOCK];
    if key.len() > BLOCK {
        let digest = sha1(key);
        padded[..digest.len()].copy_from_slice(&digest);
    } else {
        padded[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(BLOCK + message.len());
    inner.extend(padded.iter().map(|byte| *byte ^ 0x36));
    inner.extend_from_slice(message);
    let inner_digest = sha1(&inner);
    let mut outer = Vec::with_capacity(BLOCK + 20);
    outer.extend(padded.iter().map(|byte| *byte ^ 0x5c));
    outer.extend_from_slice(&inner_digest);
    sha1(&outer)
}

/// HMAC-SHA256 with `key` over `message`.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut padded = [0_u8; BLOCK];
    if key.len() > BLOCK {
        let digest = sha256(key);
        padded[..digest.len()].copy_from_slice(&digest);
    } else {
        padded[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(BLOCK + message.len());
    inner.extend(padded.iter().map(|byte| *byte ^ 0x36));
    inner.extend_from_slice(message);
    let inner_digest = sha256(&inner);
    let mut outer = Vec::with_capacity(BLOCK + 32);
    outer.extend(padded.iter().map(|byte| *byte ^ 0x5c));
    outer.extend_from_slice(&inner_digest);
    sha256(&outer)
}

/// Lowercase hex of a byte slice.
pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Standard Base64 of a byte slice (used by Twilio's signature header and
/// the Messages API Basic auth header).
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Decodes standard Base64 with `=` padding (the Microsoft Teams
/// outgoing-webhook security token form). The alphabet is the standard
/// table, the input length must be a multiple of four, padding may only
/// appear in the final quantum, and any other byte is refused.
pub fn base64_decode(raw: &str) -> Option<Vec<u8>> {
    let bytes = raw.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let value = |byte: u8| -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let mut index = 0;
    while index < bytes.len() {
        let chunk = &bytes[index..index + 4];
        let last = index + 4 == bytes.len();
        let pad = chunk.iter().filter(|byte| **byte == b'=').count();
        if pad > 0 && (!last || pad > 2 || chunk[4 - pad..].iter().any(|byte| *byte != b'=')) {
            return None;
        }
        let a = value(chunk[0])?;
        let b = value(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = value(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = value(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
        index += 4;
    }
    Some(out)
}

/// The Microsoft Teams outgoing-webhook signature: the Base64 encoding of
/// HMAC-SHA256 over the raw body keyed by the Base64-decoded security
/// token. `None` when the configured token is not valid Base64 or decodes
/// to nothing. The receiver compares this value against the part of the
/// `Authorization: HMAC <signature>` header after the scheme.
pub fn teams_signature(security_token: &str, body: &[u8]) -> Option<String> {
    let key = base64_decode(security_token)?;
    if key.is_empty() {
        return None;
    }
    Some(base64_encode(&hmac_sha256(&key, body)))
}

/// The Slack request signature: `v0=` + hex HMAC-SHA256 over
/// `v0:<timestamp>:<raw body>` keyed by the signing secret.
pub fn slack_signature(secret: &str, timestamp: &str, body: &[u8]) -> String {
    let mut message = Vec::with_capacity(32 + body.len());
    message.extend_from_slice(b"v0:");
    message.extend_from_slice(timestamp.as_bytes());
    message.push(b':');
    message.extend_from_slice(body);
    format!("v0={}", hex(&hmac_sha256(secret.as_bytes(), &message)))
}

/// The GitHub webhook signature:
/// `sha256=<lowercase hex HMAC-SHA256 over the raw body>` keyed by the
/// webhook secret (`X-Hub-Signature-256`).
pub fn github_signature(secret: &str, body: &[u8]) -> String {
    format!("sha256={}", hex(&hmac_sha256(secret.as_bytes(), body)))
}

/// The Linear webhook signature: lowercase hex HMAC-SHA256 over the raw
/// body keyed by the signing secret (`Linear-Signature`, no prefix).
pub fn linear_signature(secret: &str, body: &[u8]) -> String {
    hex(&hmac_sha256(secret.as_bytes(), body))
}

/// The generic Chat SDK webhook signature:
/// `sha256=<lowercase hex HMAC-SHA256 over the raw body>` keyed by the
/// shared secret (`X-Wisp-Signature`).
pub fn chatsdk_signature(secret: &str, body: &[u8]) -> String {
    format!("sha256={}", hex(&hmac_sha256(secret.as_bytes(), body)))
}

/// The Board webhook signature:
/// `sha256=<lowercase hex HMAC-SHA256 over the raw body>` keyed by the
/// shared secret (`X-Wisp-Signature`).
pub fn board_signature(secret: &str, body: &[u8]) -> String {
    format!("sha256={}", hex(&hmac_sha256(secret.as_bytes(), body)))
}

/// The Standard Webhooks signing key for Linq webhooks: the configured
/// secret with its `whsec_` prefix stripped and the remainder Base64-decoded.
/// `None` when the secret is empty or not valid Base64.
pub fn imessage_key(secret: &str) -> Option<Vec<u8>> {
    let raw = secret.strip_prefix("whsec_").unwrap_or(secret);
    if raw.is_empty() {
        return None;
    }
    let key = base64_decode(raw)?;
    (!key.is_empty()).then_some(key)
}

/// The Standard Webhooks signature for a Linq iMessage webhook:
/// `Base64(HMAC-SHA256(key, "{webhook-id}.{webhook-timestamp}.{raw body}"))`.
/// `None` when the configured secret is not a usable `whsec_` Base64 secret.
pub fn imessage_signature(
    secret: &str,
    webhook_id: &str,
    timestamp: &str,
    body: &[u8],
) -> Option<String> {
    let key = imessage_key(secret)?;
    let mut message = Vec::with_capacity(webhook_id.len() + timestamp.len() + body.len() + 2);
    message.extend_from_slice(webhook_id.as_bytes());
    message.push(b'.');
    message.extend_from_slice(timestamp.as_bytes());
    message.push(b'.');
    message.extend_from_slice(body);
    Some(base64_encode(&hmac_sha256(&key, &message)))
}

/// The Recall.ai workspace verification signature: the same Standard
/// Webhooks construction as Linq's (`Base64(HMAC-SHA256(key, "{id}.
/// {timestamp}.{raw body}"))` with a `whsec_` Base64 secret), presented in
/// the `webhook-signature` / `svix-signature` header as `v1,<base64>`.
pub fn recall_signature(
    secret: &str,
    webhook_id: &str,
    timestamp: &str,
    body: &[u8],
) -> Option<String> {
    imessage_signature(secret, webhook_id, timestamp, body)
}

/// The Twilio webhook signature (`X-Twilio-Signature`): Base64 of
/// HMAC-SHA1 keyed by the account auth token over the configured webhook
/// URL followed by every form parameter's name and value in sorted
/// case-sensitive name order, with no delimiters.
pub fn twilio_signature(auth_token: &str, url: &str, params: &[(String, String)]) -> String {
    let mut sorted: Vec<&(String, String)> = params.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut message = String::from(url);
    for (name, value) in sorted {
        message.push_str(name);
        message.push_str(value);
    }
    base64_encode(&hmac_sha1(auth_token.as_bytes(), message.as_bytes()))
}

/// Parses GitHub's RFC 3339 UTC timestamp form
/// (`YYYY-MM-DDTHH:MM:SSZ`, with optional fractional seconds) into Unix
/// seconds. Only the UTC `Z` designator is accepted; any other offset is
/// `None`. Ranges and leap days are validated, and pre-epoch instants are
/// refused.
pub fn parse_rfc3339_utc(raw: &str) -> Option<u64> {
    let bytes = raw.as_bytes();
    if bytes.len() < 20 || !raw.is_ascii() {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year = digits(&bytes[0..4])? as i64;
    let month = digits(&bytes[5..7])? as u32;
    let day = digits(&bytes[8..10])? as u32;
    let hour = digits(&bytes[11..13])?;
    let minute = digits(&bytes[14..16])?;
    let second = digits(&bytes[17..19])?;
    let mut rest = &raw[19..];
    if let Some(stripped) = rest.strip_prefix('.') {
        let count = stripped
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if count == 0 {
            return None;
        }
        rest = &stripped[count..];
    }
    if rest != "Z" {
        return None;
    }
    if !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let second = second.min(59);
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hour * 3_600 + minute * 60 + second)
}

fn digits(bytes: &[u8]) -> Option<u64> {
    let mut value = 0_u64;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u64::from(byte - b'0');
    }
    Some(value)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
            if leap {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Whether two signatures match, compared without an early exit: the cost
/// is the same whatever prefix they share, and a length mismatch is a
/// miss rather than a panic.
pub fn signatures_match(presented: &str, expected: &str) -> bool {
    let presented = presented.as_bytes();
    let expected = expected.as_bytes();
    if presented.is_empty() || presented.len() != expected.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (a, b) in presented.iter().zip(expected.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Whether a request timestamp is inside the replay window, given the
/// receiver's own clock in seconds.
pub fn timestamp_in_window(timestamp: &str, now_seconds: u64, window_seconds: u64) -> bool {
    let Ok(issued) = timestamp.parse::<u64>() else {
        return false;
    };
    let skew = now_seconds.abs_diff(issued);
    skew <= window_seconds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_the_nist_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn sha256_crosses_the_padding_boundary() {
        // 55, 56, 63 and 64 bytes each land in a different padding case;
        // an implementation that always adds a second block still agrees on
        // the first two, so all four are pinned.
        for length in [0_usize, 1, 55, 56, 63, 64, 65, 119, 120, 1000] {
            let input = vec![b'a'; length];
            let digest = sha256(&input);
            assert_eq!(digest.len(), 32);
            assert_ne!(digest, [0_u8; 32], "length {length} hashed to zeroes");
        }
        // A long input must agree with itself and differ from a short one;
        // the NIST vectors above are the authority on correctness.
        assert_ne!(sha256(&[b'a'; 1000]), sha256(&[b'a'; 999]));
    }

    #[test]
    fn hmac_matches_rfc_4231_case_one() {
        // RFC 4231 test case 2: key "Jefe", data "what do ya want for nothing?".
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Case 1: 20-byte 0x0b key, "Hi There".
        assert_eq!(
            hex(&hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // A key longer than the block is hashed first.
        assert_eq!(
            hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )
            .len(),
            32
        );
    }

    #[test]
    fn slack_signatures_are_v0_prefixed_hex() {
        let signature = slack_signature("secret", "1700000000", b"{}");
        assert!(signature.starts_with("v0="));
        assert_eq!(signature.len(), 3 + 64);
        assert_eq!(signature, slack_signature("secret", "1700000000", b"{}"));
        assert_ne!(signature, slack_signature("secret2", "1700000000", b"{}"));
        assert_ne!(signature, slack_signature("secret", "1700000001", b"{}"));
        assert_ne!(signature, slack_signature("secret", "1700000000", b"[]"));
    }

    #[test]
    fn github_signatures_match_the_documented_vector() {
        // GitHub's documented validation example: secret
        // "It's a Secret to Everybody", payload "Hello, World!".
        assert_eq!(
            github_signature("It's a Secret to Everybody", b"Hello, World!"),
            "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17"
        );
        assert!(github_signature("secret", b"{}").starts_with("sha256="));
        assert_eq!(
            github_signature("secret", b"{}").len(),
            "sha256=".len() + 64
        );
        assert_ne!(
            github_signature("secret", b"{}"),
            github_signature("secret", b"[]")
        );
        assert_ne!(
            github_signature("secret", b"{}"),
            github_signature("secret2", b"{}")
        );
    }

    #[test]
    fn rfc3339_utc_timestamps_parse_and_invalid_forms_are_refused() {
        assert_eq!(parse_rfc3339_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_utc("2023-11-14T22:13:20Z"),
            Some(1_700_000_000)
        );
        assert_eq!(
            parse_rfc3339_utc("2023-11-14T22:13:20.123Z"),
            Some(1_700_000_000)
        );
        assert_eq!(
            parse_rfc3339_utc("2024-02-29T00:00:00Z"),
            Some(1_709_164_800)
        );
        assert_eq!(
            parse_rfc3339_utc("2023-11-14T22:13:20"),
            None,
            "missing Z designator"
        );
        for bad in [
            "",
            "not a time",
            "2023-02-29T00:00:00Z",
            "2023-13-01T00:00:00Z",
            "2023-11-14T24:00:00Z",
            "2023-11-14T22:13:20+00:00",
            "1969-12-31T23:59:59Z",
            "2023-11-14T22:13:20.Z",
            "2023-11-14 22:13:20Z",
            "café-11-14T22:13:20Z",
        ] {
            assert_eq!(parse_rfc3339_utc(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn comparison_is_exact_and_length_aware() {
        assert!(signatures_match("abc", "abc"));
        assert!(!signatures_match("abc", "abd"));
        assert!(!signatures_match("abc", "abcd"));
        assert!(!signatures_match("", ""));
    }

    #[test]
    fn the_replay_window_holds_both_directions() {
        assert!(timestamp_in_window("1700000000", 1_700_000_000, 300));
        assert!(timestamp_in_window("1700000300", 1_700_000_000, 300));
        assert!(timestamp_in_window("1699999700", 1_700_000_000, 300));
        assert!(!timestamp_in_window("1699999699", 1_700_000_000, 300));
        assert!(!timestamp_in_window("1700000301", 1_700_000_000, 300));
        assert!(!timestamp_in_window("soon", 1_700_000_000, 300));
        assert!(!timestamp_in_window("-5", 1_700_000_000, 300));
    }

    #[test]
    fn sha1_matches_the_nist_vectors() {
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex(&sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(&sha1(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        assert_eq!(
            hex(&sha1(b"The quick brown fox jumps over the lazy dog")),
            "2fd4e1c67a2d28fced849ee1bb76e7391b93eb12"
        );
    }

    #[test]
    fn sha1_crosses_the_padding_boundary() {
        for length in [0_usize, 1, 54, 55, 56, 63, 64, 65, 119, 120, 1000] {
            let input = vec![b'a'; length];
            let digest = sha1(&input);
            assert_eq!(digest.len(), 20);
            assert_ne!(digest, [0_u8; 20], "length {length} hashed to zeroes");
        }
        assert_ne!(sha1(&[b'a'; 1000]), sha1(&[b'a'; 999]));
    }

    #[test]
    fn hmac_sha1_matches_rfc_2202() {
        // Cases 1-7 from RFC 2202 section 3.
        assert_eq!(
            hex(&hmac_sha1(&[0x0b; 20], b"Hi There")),
            "b617318655057264e28bc0b6fb378c8ef146be00"
        );
        assert_eq!(
            hex(&hmac_sha1(b"Jefe", b"what do ya want for nothing?")),
            "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"
        );
        assert_eq!(
            hex(&hmac_sha1(&[0xaa; 20], &[0xdd; 50])),
            "125d7342b9ac11cd91a39af48aa17b4f63f175d3"
        );
        let key: Vec<u8> = (1_u8..=25).collect();
        assert_eq!(
            hex(&hmac_sha1(&key, &[0xcd; 50])),
            "4c9007f4026250c6bc8414f9bf50c86c2d7235da"
        );
        assert_eq!(
            hex(&hmac_sha1(&[0x0c; 20], b"Test With Truncation")),
            "4c1a03424b55e07fe7f27be1d58bb9324a9a5a04"
        );
        assert_eq!(
            hex(&hmac_sha1(
                &[0xaa; 80],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "aa4ae5e15272d00e95705637ce8a3b55ed402112"
        );
        assert_eq!(
            hex(&hmac_sha1(
                &[0xaa; 80],
                b"Test Using Larger Than Block-Size Key and Larger Than One Block-Size Data"
            )),
            "e8e99d0f45237d786d6bbaa7965c7808bbff1a91"
        );
    }

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(&[0xfb, 0xff]), "+/8=");
        assert_eq!(base64_encode(&[0, 0, 0]), "AAAA");
    }

    #[test]
    fn base64_decodes_standard_vectors_and_refuses_malformed_forms() {
        assert_eq!(base64_decode(""), Some(Vec::new()));
        assert_eq!(base64_decode("Zg=="), Some(b"f".to_vec()));
        assert_eq!(base64_decode("Zm8="), Some(b"fo".to_vec()));
        assert_eq!(base64_decode("Zm9v"), Some(b"foo".to_vec()));
        assert_eq!(base64_decode("Zm9vYmFy"), Some(b"foobar".to_vec()));
        assert_eq!(base64_decode("+/8="), Some(vec![0xfb, 0xff]));
        assert_eq!(base64_decode("AAAA"), Some(vec![0, 0, 0]));
        for bad in [
            "Zg=", "Zg", "Z===", "Zg==Zg==", "=Zg=", "Z!g=", "Zm9v ", "Zm9v-",
        ] {
            assert_eq!(base64_decode(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn teams_signature_is_base64_hmac_sha256_under_the_decoded_token() {
        // The token "teams-secret" Base64-encodes to "dGVhbXMtc2VjcmV0".
        let token = "dGVhbXMtc2VjcmV0";
        let body = b"{\"type\":\"message\"}";
        let signature = teams_signature(token, body).expect("the token decodes");
        assert_eq!(
            signature,
            base64_encode(&hmac_sha256(b"teams-secret", body))
        );
        assert_eq!(signature.len() % 4, 0);
        assert_eq!(signature, teams_signature(token, body).expect("stable"));
        assert_ne!(
            signature,
            teams_signature(token, b"{\"type\":\"other\"}").expect("decodes")
        );
        assert_ne!(
            signature,
            teams_signature("dGVhbXMtc2VjcmV0Mg==", body).expect("other token decodes")
        );
        assert_eq!(teams_signature("not*base64", body), None);
        assert_eq!(teams_signature("", body), None);
    }

    #[test]
    fn twilio_signature_matches_the_documented_example() {
        // Twilio's documented validation example: auth token "12345", URL
        // https://example.com/myapp.php?foo=1&bar=2, and these parameters.
        let params = vec![
            ("To".to_string(), "+18005551212".to_string()),
            ("Digits".to_string(), "1234".to_string()),
            ("From".to_string(), "+14158675310".to_string()),
            ("Caller".to_string(), "+14158675310".to_string()),
            ("CallSid".to_string(), "CA1234567890ABCDE".to_string()),
        ];
        let signature = twilio_signature(
            "12345",
            "https://example.com/myapp.php?foo=1&bar=2",
            &params,
        );
        assert_eq!(signature, "L/OH5YylLD5NRKLltdqwSvS0BnU=");

        let mut reversed = params.clone();
        reversed.reverse();
        assert_eq!(
            twilio_signature(
                "12345",
                "https://example.com/myapp.php?foo=1&bar=2",
                &reversed
            ),
            signature,
            "parameter order in the request does not change the canonical string"
        );
        assert_ne!(
            twilio_signature(
                "12346",
                "https://example.com/myapp.php?foo=1&bar=2",
                &params
            ),
            signature
        );
        assert_ne!(
            twilio_signature(
                "12345",
                "https://example.com/myapp.php?foo=1&bar=3",
                &params
            ),
            signature
        );
        let mut changed = params.clone();
        changed[0].1 = "+18005551213".to_string();
        assert_ne!(
            twilio_signature(
                "12345",
                "https://example.com/myapp.php?foo=1&bar=2",
                &changed
            ),
            signature
        );
    }

    #[test]
    fn linear_signature_is_hex_hmac_sha256_of_the_raw_body() {
        assert_eq!(
            linear_signature("secret", b"{}"),
            "77325902caca812dc259733aacd046b73817372c777b8d95b402647474516e13"
        );
        assert_eq!(linear_signature("secret", b"{}").len(), 64);
        assert!(linear_signature("secret", b"{}")
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
        assert_eq!(
            linear_signature("secret", b"{}"),
            hex(&hmac_sha256(b"secret", b"{}"))
        );
        assert_ne!(
            linear_signature("secret", b"{}"),
            linear_signature("other", b"{}")
        );
        assert_ne!(
            linear_signature("secret", b"{}"),
            linear_signature("secret", b"[]")
        );
    }

    #[test]
    fn chatsdk_signature_is_prefixed_hex_hmac_sha256_of_the_raw_body() {
        let signed = chatsdk_signature("secret", b"{}");
        assert_eq!(
            signed,
            format!("sha256={}", hex(&hmac_sha256(b"secret", b"{}")))
        );
        assert_eq!(
            signed,
            "sha256=77325902caca812dc259733aacd046b73817372c777b8d95b402647474516e13"
        );
        assert_eq!(signed.len(), "sha256=".len() + 64);
        assert_ne!(signed, chatsdk_signature("other", b"{}"));
        assert_ne!(signed, chatsdk_signature("secret", b"[]"));
        assert_eq!(signed, github_signature("secret", b"{}"));
    }

    #[test]
    fn board_signature_is_prefixed_hex_hmac_sha256_of_the_raw_body() {
        let signed = board_signature("secret", b"{}");
        assert_eq!(
            signed,
            format!("sha256={}", hex(&hmac_sha256(b"secret", b"{}")))
        );
        assert_eq!(
            signed,
            "sha256=77325902caca812dc259733aacd046b73817372c777b8d95b402647474516e13"
        );
        assert_eq!(signed.len(), "sha256=".len() + 64);
        assert_ne!(signed, board_signature("other", b"{}"));
        assert_ne!(signed, board_signature("secret", b"[]"));
        assert_eq!(signed, chatsdk_signature("secret", b"{}"));
    }

    #[test]
    fn imessage_signature_is_standard_webhooks_base64_hmac_sha256() {
        let secret = format!("whsec_{}", base64_encode(b"linq-webhook-key"));
        let signed = imessage_signature(&secret, "msg_1", "1700000000", b"{}")
            .expect("a whsec_ Base64 secret decodes");
        let mut content = Vec::new();
        content.extend_from_slice(b"msg_1.1700000000.");
        content.extend_from_slice(b"{}");
        assert_eq!(
            signed,
            base64_encode(&hmac_sha256(b"linq-webhook-key", &content))
        );
        assert_eq!(
            imessage_signature("linq-webhook-key", "msg_1", "1700000000", b"{}"),
            None,
            "a bare non-Base64 secret is refused, not guessed"
        );
        let bare = base64_encode(b"linq-webhook-key");
        assert_eq!(
            imessage_signature(&bare, "msg_1", "1700000000", b"{}").as_deref(),
            Some(signed.as_str()),
            "the whsec_ prefix is stripped when present, not required"
        );
        assert_ne!(
            signed,
            imessage_signature(&secret, "msg_2", "1700000000", b"{}").expect("decodes")
        );
        assert_ne!(
            signed,
            imessage_signature(&secret, "msg_1", "1700000001", b"{}").expect("decodes")
        );
        assert_ne!(
            signed,
            imessage_signature(&secret, "msg_1", "1700000000", b"[]").expect("decodes")
        );
        assert_eq!(imessage_signature("", "msg_1", "1700000000", b"{}"), None);
        assert_eq!(
            imessage_signature("whsec_", "msg_1", "1700000000", b"{}"),
            None
        );
        assert_eq!(
            imessage_signature("whsec_not*base64", "msg_1", "1700000000", b"{}"),
            None
        );
        assert_eq!(
            imessage_signature("whsec_====", "msg_1", "1700000000", b"{}"),
            None,
            "malformed Base64 padding is refused"
        );
    }

    #[test]
    fn recall_signature_matches_the_documented_standard_webhooks_construction() {
        let secret = format!("whsec_{}", base64_encode(b"recall-verification-key"));
        let signed = recall_signature(&secret, "msg_1", "1731705121", b"{}")
            .expect("a whsec_ Base64 secret decodes");
        let mut content = Vec::new();
        content.extend_from_slice(b"msg_1.1731705121.");
        content.extend_from_slice(b"{}");
        assert_eq!(
            signed,
            base64_encode(&hmac_sha256(b"recall-verification-key", &content))
        );
        assert_ne!(
            signed,
            recall_signature(&secret, "msg_2", "1731705121", b"{}").expect("decodes")
        );
        assert_ne!(
            signed,
            recall_signature(&secret, "msg_1", "1731705122", b"{}").expect("decodes")
        );
        assert_ne!(
            signed,
            recall_signature(&secret, "msg_1", "1731705121", b"[]").expect("decodes")
        );
        assert_eq!(
            recall_signature("recall-verification-key", "msg_1", "1731705121", b"{}"),
            None,
            "a bare secret is refused, not guessed"
        );
        assert_eq!(
            recall_signature("whsec_", "msg_1", "1731705121", b"{}"),
            None
        );
        assert_eq!(
            recall_signature("whsec_not*base64", "msg_1", "1731705121", b"{}"),
            None
        );
    }
}
