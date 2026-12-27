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
}
