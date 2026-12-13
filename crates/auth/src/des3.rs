//! DES / Triple-DES (FIPS 46-3, SP 800-67) block cipher, pure Rust.
//!
//! Exists for one reason: SAML XML Encryption's legacy
//! `http://www.w3.org/2001/04/xmlenc#tripledes-cbc` data-encryption
//! algorithm, which older IdPs (Shibboleth / ADFS-era configs) still
//! emit. No `des` crate is in the offline registry, so the cipher is
//! implemented here directly from the FIPS tables and pinned by
//! known-answer tests. New deployments should prefer AES-GCM; this is
//! decryption-of-legacy-traffic support, not an endorsement of 3DES.
//!
//! Only the operations XML-Enc needs are exposed: single-DES block
//! encrypt/decrypt (for the KATs and as the 3DES building block) and
//! 3DES-EDE (encrypt-decrypt-encrypt) with a 24-byte keying option 1
//! key, which is what `tripledes-cbc` carries (192 bits including
//! parity). CBC chaining and XML-Enc padding live in `saml_dsig`.

// FIPS 46-3 permutation tables. Entries are 1-based bit positions,
// most-significant bit first, exactly as printed in the standard.

const IP: [u8; 64] = [
    58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6,
    64, 56, 48, 40, 32, 24, 16, 8, 57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3, 61,
    53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
];

const FP: [u8; 64] = [
    40, 8, 48, 16, 56, 24, 64, 32, 39, 7, 47, 15, 55, 23, 63, 31, 38, 6, 46, 14, 54, 22, 62, 30,
    37, 5, 45, 13, 53, 21, 61, 29, 36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19, 59, 27,
    34, 2, 42, 10, 50, 18, 58, 26, 33, 1, 41, 9, 49, 17, 57, 25,
];

const E: [u8; 48] = [
    32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9, 8, 9, 10, 11, 12, 13, 12, 13, 14, 15, 16, 17, 16, 17, 18,
    19, 20, 21, 20, 21, 22, 23, 24, 25, 24, 25, 26, 27, 28, 29, 28, 29, 30, 31, 32, 1,
];

const P: [u8; 32] = [
    16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10, 2, 8, 24, 14, 32, 27, 3, 9, 19,
    13, 30, 6, 22, 11, 4, 25,
];

const PC1: [u8; 56] = [
    57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3, 60,
    52, 44, 36, 63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29,
    21, 13, 5, 28, 20, 12, 4,
];

const PC2: [u8; 48] = [
    14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2, 41, 52,
    31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32,
];

const SHIFTS: [u32; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];

/// S-boxes S1..S8, each 4 rows x 16 columns flattened row-major.
const SBOX: [[u8; 64]; 8] = [
    [
        14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12,
        11, 9, 5, 3, 8, 4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4, 9,
        1, 7, 5, 11, 3, 14, 10, 0, 6, 13,
    ],
    [
        15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1,
        10, 6, 9, 11, 5, 0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13, 8, 10, 1, 3, 15,
        4, 2, 11, 6, 7, 12, 0, 5, 14, 9,
    ],
    [
        10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5,
        14, 12, 11, 15, 1, 13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6,
        9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12,
    ],
    [
        7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2,
        12, 1, 10, 14, 9, 10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 1,
        13, 8, 9, 4, 5, 11, 12, 7, 2, 14,
    ],
    [
        2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15,
        10, 3, 9, 8, 6, 4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14,
        2, 13, 6, 15, 0, 9, 10, 4, 5, 3,
    ],
    [
        12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13,
        14, 0, 11, 3, 8, 9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6, 4, 3, 2, 12, 9, 5,
        15, 10, 11, 14, 1, 7, 6, 0, 8, 13,
    ],
    [
        4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5,
        12, 2, 15, 8, 6, 1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4,
        10, 7, 9, 5, 0, 15, 14, 2, 3, 12,
    ],
    [
        13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6,
        11, 0, 14, 9, 2, 7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10,
        8, 13, 15, 12, 9, 0, 3, 5, 6, 11,
    ],
];

/// Apply a FIPS permutation table: `input` holds `in_bits` significant
/// bits right-aligned; table entries are 1-based from the MSB of that
/// field. Output is right-aligned with `table.len()` bits.
fn permute(input: u64, in_bits: u32, table: &[u8]) -> u64 {
    let mut out = 0u64;
    for &pos in table {
        out = (out << 1) | ((input >> (in_bits - u32::from(pos))) & 1);
    }
    out
}

/// The 16 round subkeys (48 bits each, right-aligned) for an 8-byte
/// DES key. Parity bits are ignored, per FIPS 46-3.
fn subkeys(key: &[u8; 8]) -> [u64; 16] {
    let k = permute(u64::from_be_bytes(*key), 64, &PC1);
    let (mut c, mut d) = ((k >> 28) as u32, (k & 0x0fff_ffff) as u32);
    let mut out = [0u64; 16];
    for (i, &shift) in SHIFTS.iter().enumerate() {
        c = ((c << shift) | (c >> (28 - shift))) & 0x0fff_ffff;
        d = ((d << shift) | (d >> (28 - shift))) & 0x0fff_ffff;
        out[i] = permute((u64::from(c) << 28) | u64::from(d), 56, &PC2);
    }
    out
}

fn feistel(r: u32, subkey: u64) -> u32 {
    let expanded = permute(u64::from(r), 32, &E) ^ subkey;
    let mut s_out = 0u32;
    for (i, sbox) in SBOX.iter().enumerate() {
        let chunk = ((expanded >> (42 - 6 * i)) & 0x3f) as usize;
        // Row = outer bits (b1 b6), column = inner bits (b2..b5).
        let row = ((chunk & 0x20) >> 4) | (chunk & 1);
        let col = (chunk >> 1) & 0xf;
        s_out = (s_out << 4) | u32::from(sbox[row * 16 + col]);
    }
    permute(u64::from(s_out), 32, &P) as u32
}

fn des_block(key: &[u8; 8], block: &[u8; 8], decrypt: bool) -> [u8; 8] {
    let keys = subkeys(key);
    let ip = permute(u64::from_be_bytes(*block), 64, &IP);
    let (mut l, mut r) = ((ip >> 32) as u32, ip as u32);
    for i in 0..16 {
        let subkey = if decrypt { keys[15 - i] } else { keys[i] };
        let next = l ^ feistel(r, subkey);
        l = r;
        r = next;
    }
    // Final swap is folded into the pre-output block R16||L16.
    let pre = (u64::from(r) << 32) | u64::from(l);
    permute(pre, 64, &FP).to_be_bytes()
}

/// Single-DES encrypt one 8-byte block.
pub(crate) fn des_encrypt_block(key: &[u8; 8], block: &[u8; 8]) -> [u8; 8] {
    des_block(key, block, false)
}

/// Single-DES decrypt one 8-byte block.
pub(crate) fn des_decrypt_block(key: &[u8; 8], block: &[u8; 8]) -> [u8; 8] {
    des_block(key, block, true)
}

fn split_key(key: &[u8; 24]) -> ([u8; 8], [u8; 8], [u8; 8]) {
    let mut k1 = [0u8; 8];
    let mut k2 = [0u8; 8];
    let mut k3 = [0u8; 8];
    k1.copy_from_slice(&key[0..8]);
    k2.copy_from_slice(&key[8..16]);
    k3.copy_from_slice(&key[16..24]);
    (k1, k2, k3)
}

/// Triple-DES EDE encrypt: `E_K3(D_K2(E_K1(block)))` (SP 800-67).
/// Encryption is only needed to build test fixtures; production
/// SAML paths decrypt only.
#[cfg(any(test, feature = "test-fixtures"))]
pub(crate) fn triple_des_encrypt_block(key: &[u8; 24], block: &[u8; 8]) -> [u8; 8] {
    let (k1, k2, k3) = split_key(key);
    des_encrypt_block(&k3, &des_decrypt_block(&k2, &des_encrypt_block(&k1, block)))
}

/// Triple-DES EDE decrypt: `D_K1(E_K2(D_K3(block)))`.
pub(crate) fn triple_des_decrypt_block(key: &[u8; 24], block: &[u8; 8]) -> [u8; 8] {
    let (k1, k2, k3) = split_key(key);
    des_decrypt_block(&k1, &des_encrypt_block(&k2, &des_decrypt_block(&k3, block)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn arr8(s: &str) -> [u8; 8] {
        hex(s).try_into().unwrap()
    }

    #[test]
    fn des_known_answer_fips() {
        // FIPS 46-3 worked example: key 133457799BBCDFF1,
        // plaintext 0123456789ABCDEF -> 85E813540F0AB405.
        let key = arr8("133457799bbcdff1");
        let pt = arr8("0123456789abcdef");
        let ct = des_encrypt_block(&key, &pt);
        assert_eq!(ct, arr8("85e813540f0ab405"));
        assert_eq!(des_decrypt_block(&key, &ct), pt);
    }

    #[test]
    fn des_known_answer_now_is_the_time() {
        // Classic NBS vector: key 0123456789ABCDEF, "Now is t"
        // (4E6F772069732074) -> 3FA40E8A984D4815.
        let key = arr8("0123456789abcdef");
        let pt = arr8("4e6f772069732074");
        let ct = des_encrypt_block(&key, &pt);
        assert_eq!(ct, arr8("3fa40e8a984d4815"));
        assert_eq!(des_decrypt_block(&key, &ct), pt);
    }

    #[test]
    fn triple_des_known_answer() {
        // Cross-checked against OpenSSL `enc -des-ede3`:
        // key 0123456789ABCDEF FEDCBA9876543210 89ABCDEF01234567,
        // pt 0123456789ABCDEF -> 691747FD88B6D228.
        let key: [u8; 24] = hex("0123456789abcdeffedcba987654321089abcdef01234567")
            .try_into()
            .unwrap();
        let pt = arr8("0123456789abcdef");
        let ct = triple_des_encrypt_block(&key, &pt);
        assert_eq!(ct, arr8("691747fd88b6d228"));
        assert_eq!(triple_des_decrypt_block(&key, &ct), pt);
    }

    #[test]
    fn triple_des_same_key_collapses_to_single_des() {
        // EDE with K1=K2=K3 is exactly single DES (the reason EDE was
        // chosen) — FIPS vector through the 3DES path.
        let key: [u8; 24] = hex("133457799bbcdff1133457799bbcdff1133457799bbcdff1")
            .try_into()
            .unwrap();
        let pt = arr8("0123456789abcdef");
        assert_eq!(
            triple_des_encrypt_block(&key, &pt),
            arr8("85e813540f0ab405")
        );
        assert_eq!(
            triple_des_decrypt_block(&key, &arr8("85e813540f0ab405")),
            pt
        );
    }
}
