//! RSA key material helpers shared by the Zed native-app flow and the
//! SAML SP identity.
//!
//! Oracles:
//! - `js/9router/open-sse/shared/.zedAuth.orig.js:73-95`
//!   (`createZedNativeAuthData`: RSA-2048, PKCS#1 DER public key
//!   base64url-padded, PKCS#1 PEM private key wrapped in the
//!   `zed-rsa-pkcs1:` verifier) and `:116-142`
//!   (`decryptZedAccessToken`: RSAES-OAEP-SHA256, PKCS#1 v1.5 fallback
//!   with a UTF-8 sanity check).
//! - SAML SP certificate: the JS oracle has no SP keypair at all
//!   (`saml.js:88-102` passes the *IdP* cert as both `idpCert` and
//!   `cert`, and metadata falls back to a literal dummy cert). Here a
//!   real self-signed SP cert is generated instead; see
//!   [`generate_self_signed_cert_pem`].
//!
//! Private keys returned here are secrets: callers must never log them.

use base64::Engine as _;
use rsa::pkcs1::{
    DecodeRsaPrivateKey, DecodeRsaPublicKey, EncodeRsaPrivateKey, EncodeRsaPublicKey,
};
use sha2::Digest as _;

const B64: base64::engine::general_purpose::GeneralPurpose =
    base64::engine::general_purpose::STANDARD;
const B64URL: base64::engine::general_purpose::GeneralPurpose =
    base64::engine::general_purpose::URL_SAFE_NO_PAD;

pub const ZED_PRIVATE_KEY_PREFIX: &str = "zed-rsa-pkcs1:";

/// Generate a fresh RSA-2048 keypair (oracle `generateKeyPairSync("rsa",
/// { modulusLength: 2048, … })`).
pub fn generate_rsa2048() -> Result<rsa::PrivateKey, String> {
    let mut rng = getrandom::SysRng;
    rsa::PrivateKey::new(&mut rng, 2048).map_err(|e| format!("RSA key generation failed: {e}"))
}

/// PKCS#1 DER of the public key (oracle `publicKeyEncoding:
/// { type: "pkcs1", format: "der" }`).
pub fn public_key_pkcs1_der(key: &rsa::PrivateKey) -> Result<Vec<u8>, String> {
    rsa::PublicKey::from(key)
        .to_pkcs1_der()
        .map(|d| d.as_bytes().to_vec())
        .map_err(|e| e.to_string())
}

/// Standard base64 with `+`/`/` mapped to `-`/`_`,
/// padding kept.
pub fn b64url_padded(data: &[u8]) -> String {
    B64.encode(data).replace('+', "-").replace('/', "_")
}

pub fn b64_standard(data: &[u8]) -> String {
    B64.encode(data)
}

pub fn b64url_nopad(data: &[u8]) -> String {
    B64URL.encode(data)
}

pub fn b64_decode_flexible(s: &str) -> Option<Vec<u8>> {
    let cleaned: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    B64.decode(&cleaned)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(&cleaned))
        .or_else(|_| B64URL.decode(cleaned.trim_end_matches('=')))
        .ok()
}

/// PKCS#1 PEM of the private key (oracle `privateKeyEncoding:
/// { type: "pkcs1", format: "pem" }`). SECRET — never log.
pub fn private_key_pkcs1_pem(key: &rsa::PrivateKey) -> Result<String, String> {
    key.to_pkcs1_pem(rsa::pkcs8::LineEnding::LF)
        .map(|p| p.to_string())
        .map_err(|e| e.to_string())
}

/// Oracle `encodeZedPrivateKeyVerifier`. SECRET — never log.
pub fn encode_zed_private_key_verifier(private_key_pem: &str) -> String {
    format!(
        "{ZED_PRIVATE_KEY_PREFIX}{}",
        B64URL.encode(private_key_pem.as_bytes())
    )
}

pub fn decode_zed_private_key_verifier(verifier: &str) -> Result<String, String> {
    let Some(rest) = verifier.strip_prefix(ZED_PRIVATE_KEY_PREFIX) else {
        return Err("Missing Zed private key verifier; restart the login flow".to_string());
    };
    let bytes = b64_decode_flexible(rest)
        .ok_or_else(|| "Invalid Zed private key verifier encoding".to_string())?;
    String::from_utf8(bytes).map_err(|_| "Invalid Zed private key verifier".to_string())
}

/// Parse a PKCS#1 or PKCS#8 PEM private key.
pub fn parse_private_key_pem(pem: &str) -> Result<rsa::PrivateKey, String> {
    rsa::PrivateKey::from_pkcs1_pem(pem)
        .or_else(|_| {
            use rsa::pkcs8::DecodePrivateKey as _;
            rsa::PrivateKey::from_pkcs8_pem(pem)
        })
        .map_err(|e| format!("Invalid RSA private key: {e}"))
}

/// RSAES-OAEP with SHA-256 first, then
/// PKCS#1 v1.5; a v1.5 result that is not valid UTF-8 is rejected
/// (wrong-key unpadding can otherwise "succeed" with garbage).
pub fn decrypt_zed_access_token(encrypted_b64url: &str, verifier: &str) -> Result<String, String> {
    let pem = decode_zed_private_key_verifier(verifier)?;
    let key = parse_private_key_pem(&pem)
        .map_err(|e| format!("Failed to decrypt Zed access token: {e}"))?;
    let encrypted = b64_decode_flexible(encrypted_b64url)
        .ok_or_else(|| "Failed to decrypt Zed access token: invalid base64url".to_string())?;
    let oaep_err = match key.decrypt(rsa::Oaep::<rsa::sha2::Sha256>::new(), &encrypted) {
        Ok(bytes) => {
            return String::from_utf8(bytes).map_err(|_| {
                "Failed to decrypt Zed access token: decrypted token is not UTF-8".to_string()
            });
        }
        Err(e) => e.to_string(),
    };
    match key.decrypt(rsa::Pkcs1v15Encrypt, &encrypted) {
        Ok(bytes) => String::from_utf8(bytes)
            .map_err(|_| format!("Failed to decrypt Zed access token: {oaep_err}")),
        Err(_) => Err(format!("Failed to decrypt Zed access token: {oaep_err}")),
    }
}

/// RSASSA-PKCS1-v1_5 sign with SHA-256 (SAML `rsa-sha256`, cert signing).
pub fn sign_sha256(key: &rsa::PrivateKey, data: &[u8]) -> Result<Vec<u8>, String> {
    let digest = sha2::Sha256::digest(data);
    key.sign(
        rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha256>(),
        &digest,
    )
    .map_err(|e| e.to_string())
}

/// RSASSA-PKCS1-v1_5 sign with SHA-1 (legacy SAML `rsa-sha1` only).
pub fn sign_sha1(key: &rsa::PrivateKey, data: &[u8]) -> Result<Vec<u8>, String> {
    use sha1::Digest as _;
    let digest = sha1::Sha1::digest(data);
    key.sign(rsa::pkcs1v15::Pkcs1v15Sign::new::<sha1::Sha1>(), &digest)
        .map_err(|e| e.to_string())
}

pub fn verify_sha256(key: &rsa::PublicKey, data: &[u8], signature: &[u8]) -> Result<(), String> {
    let digest = sha2::Sha256::digest(data);
    key.verify(
        rsa::pkcs1v15::Pkcs1v15Sign::new::<rsa::sha2::Sha256>(),
        &digest,
        signature,
    )
    .map_err(|e| e.to_string())
}

pub fn verify_sha1(key: &rsa::PublicKey, data: &[u8], signature: &[u8]) -> Result<(), String> {
    use sha1::Digest as _;
    let digest = sha1::Sha1::digest(data);
    key.verify(
        rsa::pkcs1v15::Pkcs1v15Sign::new::<sha1::Sha1>(),
        &digest,
        signature,
    )
    .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Minimal DER reader — just enough to pull the RSA public key out of an
// X.509 certificate (IdP cert from SAML settings / assertion KeyInfo).
// No x509 crate is available offline; the structure walked here is the
// fixed RFC 5280 Certificate ::= SEQUENCE { tbsCertificate, … } with
// subjectPublicKeyInfo as the 7th TBS field (after the optional [0]
// version). Anything unexpected is an error, never a guess.
// ---------------------------------------------------------------------------

struct Der<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Der<'a> {
    fn read_tlv(&mut self) -> Result<(u8, &'a [u8], &'a [u8]), String> {
        let start = self.pos;
        let tag = *self.buf.get(self.pos).ok_or("truncated DER")?;
        self.pos += 1;
        // Only single-byte tags occur in certificates we accept.
        if tag & 0x1f == 0x1f {
            return Err("unsupported multi-byte DER tag".into());
        }
        let first_len = *self.buf.get(self.pos).ok_or("truncated DER length")?;
        self.pos += 1;
        let len = if first_len & 0x80 == 0 {
            first_len as usize
        } else {
            let n = (first_len & 0x7f) as usize;
            if n == 0 || n > 4 {
                return Err("unsupported DER length form".into());
            }
            let mut v = 0usize;
            for _ in 0..n {
                v = (v << 8) | *self.buf.get(self.pos).ok_or("truncated DER length")? as usize;
                self.pos += 1;
            }
            v
        };
        let end = self.pos.checked_add(len).ok_or("DER length overflow")?;
        if end > self.buf.len() {
            return Err("DER length exceeds buffer".into());
        }
        let content = &self.buf[self.pos..end];
        let whole = &self.buf[start..end];
        self.pos = end;
        Ok((tag, content, whole))
    }

    fn expect(&mut self, want: u8) -> Result<&'a [u8], String> {
        let (tag, content, _) = self.read_tlv()?;
        if tag != want {
            return Err(format!("unexpected DER tag {tag:#04x}, want {want:#04x}"));
        }
        Ok(content)
    }
}

const TAG_SEQ: u8 = 0x30;
const TAG_INT: u8 = 0x02;
const TAG_BITSTRING: u8 = 0x03;

/// RSA public key from a PKCS#1 `RSAPublicKey` DER blob.
fn rsa_pubkey_from_pkcs1_der(der: &[u8]) -> Result<rsa::PublicKey, String> {
    rsa::PublicKey::from_pkcs1_der(der).map_err(|e| format!("invalid RSA public key: {e}"))
}

/// RSA public key from SubjectPublicKeyInfo DER (algorithm must be
/// rsaEncryption 1.2.840.113549.1.1.1).
fn rsa_pubkey_from_spki_der(der: &[u8]) -> Result<rsa::PublicKey, String> {
    let mut top = Der { buf: der, pos: 0 };
    let spki = top.expect(TAG_SEQ)?;
    let mut r = Der { buf: spki, pos: 0 };
    let alg = r.expect(TAG_SEQ)?;
    let mut ar = Der { buf: alg, pos: 0 };
    let oid = ar.expect(0x06)?;
    // 1.2.840.113549.1.1.1
    if oid != [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01] {
        return Err("public key algorithm is not rsaEncryption".into());
    }
    let bits = r.expect(TAG_BITSTRING)?;
    let (unused, key_der) = bits.split_first().ok_or("empty SPKI bit string")?;
    if *unused != 0 {
        return Err("SPKI bit string is not byte-aligned".into());
    }
    rsa_pubkey_from_pkcs1_der(key_der)
}

/// RSA public key from an X.509 certificate DER blob.
pub fn rsa_pubkey_from_cert_der(der: &[u8]) -> Result<rsa::PublicKey, String> {
    let mut top = Der { buf: der, pos: 0 };
    let cert = top.expect(TAG_SEQ)?;
    let mut r = Der { buf: cert, pos: 0 };
    let tbs = r.expect(TAG_SEQ)?;
    let mut t = Der { buf: tbs, pos: 0 };
    // Optional [0] EXPLICIT version.
    let save = t.pos;
    let (tag, _, _) = t.read_tlv()?;
    if tag != 0xa0 {
        t.pos = save;
    }
    t.expect(TAG_INT)?; // serialNumber
    t.expect(TAG_SEQ)?; // signature algorithm
    t.expect(TAG_SEQ)?; // issuer Name
    t.expect(TAG_SEQ)?; // validity
    t.expect(TAG_SEQ)?; // subject Name
    let (_, _, spki_whole) = t.read_tlv()?; // subjectPublicKeyInfo
    rsa_pubkey_from_spki_der(spki_whole)
}

/// Extract the first PEM block's DER, or base64-decode a bare body.
pub fn pem_or_b64_to_der(input: &str) -> Result<Vec<u8>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty certificate/key".into());
    }
    let body: String = if trimmed.contains("-----BEGIN") {
        trimmed
            .lines()
            .filter(|l| !l.contains("-----") && !l.contains(':'))
            .collect::<Vec<_>>()
            .join("")
    } else {
        trimmed.chars().filter(|c| !c.is_whitespace()).collect()
    };
    b64_decode_flexible(&body).ok_or_else(|| "invalid base64 in certificate/key".to_string())
}

/// RSA public key from any of: X.509 cert (PEM or bare base64, as SAML
/// settings carry it), SPKI PEM/DER, PKCS#1 public PEM/DER.
pub fn rsa_pubkey_from_cert_or_key(input: &str) -> Result<rsa::PublicKey, String> {
    let der = pem_or_b64_to_der(input)?;
    rsa_pubkey_from_cert_der(&der)
        .or_else(|_| rsa_pubkey_from_spki_der(&der))
        .or_else(|_| rsa_pubkey_from_pkcs1_der(&der))
        .map_err(|e| format!("could not extract RSA public key from certificate: {e}"))
}

// ---------------------------------------------------------------------------
// Self-signed X.509 certificate generation (DER built by hand, signed
// RSASSA-PKCS1-v1_5/SHA-256). Used for the SAML SP identity so metadata
// never carries the oracle's dummy cert. No rcgen/x509 crate is in the
// offline registry; the encoding below is plain RFC 5280.
// ---------------------------------------------------------------------------

fn der_len(out: &mut Vec<u8>, len: usize) {
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let first = bytes.iter().position(|b| *b != 0).unwrap_or(7);
        out.push(0x80 | (8 - first) as u8);
        out.extend_from_slice(&bytes[first..]);
    }
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    der_len(&mut out, content.len());
    out.extend_from_slice(content);
    out
}

fn der_seq(parts: &[Vec<u8>]) -> Vec<u8> {
    der_tlv(TAG_SEQ, &parts.concat())
}

fn der_oid(bytes: &[u8]) -> Vec<u8> {
    der_tlv(0x06, bytes)
}

fn der_int_positive(bytes: &[u8]) -> Vec<u8> {
    // DER INTEGERs are minimally encoded (X.690 §8.3.2): strip
    // leading zero bytes first, then add the 0x00 sign byte only
    // when the top bit is set. Without the strip, a random cert
    // serial starting 0x00 followed by a byte < 0x80 (~1/512 of
    // generated certs) encoded non-minimally and strict parsers
    // (OpenSSL, Go x509) rejected the whole certificate — the
    // intermittent SAML SP cert failure. All-zero input is 0.
    let first_significant = bytes
        .iter()
        .position(|b| *b != 0)
        .unwrap_or(bytes.len().saturating_sub(1));
    let bytes = &bytes[first_significant.min(bytes.len())..];
    let mut content = Vec::new();
    if bytes.first().is_some_and(|b| b & 0x80 != 0) {
        content.push(0);
    }
    if bytes.is_empty() {
        content.push(0);
    } else {
        content.extend_from_slice(bytes);
    }
    der_tlv(TAG_INT, &content)
}

/// Whether DER INTEGER content bytes are the minimal positive
/// encoding: non-empty, top bit clear (positive), and no redundant
/// leading 0x00 (a leading 0x00 is required only before a byte
/// with the top bit set).
fn der_int_is_minimal_positive(content: &[u8]) -> bool {
    match content {
        [] => false,
        [first, ..] if first & 0x80 != 0 => false,
        [0, second, ..] => second & 0x80 != 0,
        _ => true,
    }
}

/// Whether a PEM/base64 X.509 cert's serialNumber INTEGER is
/// minimally encoded. Certs generated before the `der_int_positive`
/// strip fix could carry a non-minimal serial that strict parsers
/// reject; the persisted SAML SP identity uses this to regenerate
/// such a cert instead of serving it forever. Unparseable input is
/// `false`.
pub fn cert_serial_is_minimal_der(cert_pem: &str) -> bool {
    let Ok(der) = pem_or_b64_to_der(cert_pem) else {
        return false;
    };
    let mut top = Der { buf: &der, pos: 0 };
    let Ok(cert) = top.expect(TAG_SEQ) else {
        return false;
    };
    let mut r = Der { buf: cert, pos: 0 };
    let Ok(tbs) = r.expect(TAG_SEQ) else {
        return false;
    };
    let mut t = Der { buf: tbs, pos: 0 };
    // Optional [0] EXPLICIT version, then serialNumber INTEGER.
    let save = t.pos;
    match t.read_tlv() {
        Ok((0xa0, _, _)) => {}
        Ok(_) => t.pos = save,
        Err(_) => return false,
    }
    match t.expect(TAG_INT) {
        Ok(serial) => der_int_is_minimal_positive(serial),
        Err(_) => false,
    }
}

/// `YYMMDDHHMMSSZ` for UTCTime (valid 1950–2049; our window is now±10y).
fn utc_time(epoch_secs: i64) -> String {
    let days = epoch_secs.div_euclid(86_400);
    let secs = epoch_secs.rem_euclid(86_400);
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    if mo <= 2 {
        y += 1;
    }
    format!(
        "{:02}{:02}{:02}{:02}{:02}{:02}Z",
        y.rem_euclid(100),
        mo,
        d,
        h,
        m,
        s
    )
}

fn pem_wrap(label: &str, der: &[u8]) -> String {
    let b64 = B64.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----"));
    out
}

/// Generate a self-signed cert PEM for `key`, CN = `common_name`,
/// validity now−1d … now+10y, basicConstraints CA:false,
/// keyUsage digitalSignature+keyEncipherment.
pub fn generate_self_signed_cert_pem(
    key: &rsa::PrivateKey,
    common_name: &str,
) -> Result<String, String> {
    // sha256WithRSAEncryption 1.2.840.113549.1.1.11 + NULL params.
    let sig_alg = der_seq(&[
        der_oid(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b]),
        der_tlv(0x05, &[]),
    ]);
    // Name ::= SEQUENCE { SET { SEQUENCE { OID 2.5.4.3, UTF8String } } }
    let name = der_seq(&[der_tlv(
        0x31,
        &der_seq(&[
            der_oid(&[0x55, 0x04, 0x03]),
            der_tlv(0x0c, common_name.as_bytes()),
        ]),
    )]);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let validity = der_seq(&[
        der_tlv(0x17, utc_time(now - 86_400).as_bytes()),
        der_tlv(0x17, utc_time(now + 10 * 365 * 86_400).as_bytes()),
    ]);
    // SPKI: rsaEncryption + BIT STRING(0x00 || PKCS#1 public key).
    let mut spki_bits = vec![0u8];
    spki_bits.extend_from_slice(&public_key_pkcs1_der(key)?);
    let spki = der_seq(&[
        der_seq(&[
            der_oid(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01]),
            der_tlv(0x05, &[]),
        ]),
        der_tlv(TAG_BITSTRING, &spki_bits),
    ]);
    // Extensions [3] EXPLICIT SEQUENCE OF.
    let basic_constraints = der_seq(&[
        der_oid(&[0x55, 0x1d, 0x13]), // 2.5.29.19
        der_tlv(0x04, &der_seq(&[der_tlv(0x01, &[0x00])])),
    ]);
    let key_usage = der_seq(&[
        der_oid(&[0x55, 0x1d, 0x0f]), // 2.5.29.15
        // BIT STRING: digitalSignature(0) + keyEncipherment(2) → 10100000, 5 unused.
        der_tlv(0x04, &der_tlv(TAG_BITSTRING, &[0x05, 0xa0])),
    ]);
    let extensions = der_tlv(0xa3, &der_seq(&[basic_constraints, key_usage]));
    // Serial: 16 random bytes (positive via der_int_positive).
    let mut serial = [0u8; 16];
    {
        use getrandom::rand_core::TryRng as _;
        getrandom::SysRng
            .try_fill_bytes(&mut serial)
            .map_err(|e| format!("OS RNG failure: {e}"))?;
    }
    let tbs = der_seq(&[
        der_tlv(0xa0, &der_int_positive(&[2])), // version v3
        der_int_positive(&serial),
        sig_alg.clone(),
        name.clone(),
        validity,
        name,
        spki,
        extensions,
    ]);
    let signature = sign_sha256(key, &tbs)?;
    let mut sig_bits = vec![0u8];
    sig_bits.extend_from_slice(&signature);
    let cert = der_seq(&[tbs, sig_alg, der_tlv(TAG_BITSTRING, &sig_bits)]);
    Ok(pem_wrap("CERTIFICATE", &cert))
}

/// PEM body without armor/whitespace (SAML metadata `<ds:X509Certificate>`).
pub fn cert_pem_body(pem: &str) -> String {
    pem.lines()
        .filter(|l| !l.contains("-----"))
        .collect::<Vec<_>>()
        .join("")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zed_verifier_round_trip_and_decrypt() {
        let key = generate_rsa2048().unwrap();
        let pem = private_key_pkcs1_pem(&key).unwrap();
        let verifier = encode_zed_private_key_verifier(&pem);
        assert!(verifier.starts_with(ZED_PRIVATE_KEY_PREFIX));
        assert_eq!(decode_zed_private_key_verifier(&verifier).unwrap(), pem);

        // Encrypt like Zed does (OAEP-SHA256 against the public key).
        let pubkey = rsa::PublicKey::from(&key);
        let mut rng = getrandom::SysRng;
        let ct = pubkey
            .encrypt(
                &mut rng,
                rsa::Oaep::<rsa::sha2::Sha256>::new(),
                b"zed-token-123",
            )
            .unwrap();
        let token = decrypt_zed_access_token(&b64url_nopad(&ct), &verifier).unwrap();
        assert_eq!(token, "zed-token-123");

        // PKCS#1 v1.5 fallback.
        let ct15 = pubkey
            .encrypt(&mut rng, rsa::Pkcs1v15Encrypt, b"legacy-token")
            .unwrap();
        assert_eq!(
            decrypt_zed_access_token(&b64url_nopad(&ct15), &verifier).unwrap(),
            "legacy-token"
        );

        // Wrong key must fail, not return garbage.
        let other = generate_rsa2048().unwrap();
        let other_verifier =
            encode_zed_private_key_verifier(&private_key_pkcs1_pem(&other).unwrap());
        assert!(decrypt_zed_access_token(&b64url_nopad(&ct), &other_verifier).is_err());
    }

    #[test]
    fn der_int_positive_is_minimally_encoded() {
        // Regression: random cert serials starting 0x00 followed by
        // a byte < 0x80 used to encode non-minimally; OpenSSL
        // rejects such certs outright (~1/512 of generated SP
        // certs, the intermittent SAML cert failure).
        assert_eq!(
            der_int_positive(&[0x00, 0x12, 0x34]),
            [0x02, 0x02, 0x12, 0x34]
        );
        assert_eq!(der_int_positive(&[0x00, 0x00, 0x12]), [0x02, 0x01, 0x12]);
        // Sign byte kept when the top bit is set.
        assert_eq!(
            der_int_positive(&[0x00, 0x80, 0x01]),
            [0x02, 0x03, 0x00, 0x80, 0x01]
        );
        assert_eq!(der_int_positive(&[0x80]), [0x02, 0x02, 0x00, 0x80]);
        assert_eq!(der_int_positive(&[0x7f]), [0x02, 0x01, 0x7f]);
        assert_eq!(der_int_positive(&[0x00, 0x00]), [0x02, 0x01, 0x00]);
        assert_eq!(der_int_positive(&[]), [0x02, 0x01, 0x00]);
        assert!(der_int_is_minimal_positive(&[0x12, 0x34]));
        assert!(der_int_is_minimal_positive(&[0x00, 0x80]));
        assert!(!der_int_is_minimal_positive(&[0x00, 0x12]));
        assert!(!der_int_is_minimal_positive(&[0x80]));
        assert!(!der_int_is_minimal_positive(&[]));
    }

    #[test]
    fn self_signed_cert_parses_back_to_same_key() {
        let key = generate_rsa2048().unwrap();
        let pem = generate_self_signed_cert_pem(&key, "openproxy-saml-sp").unwrap();
        assert!(pem.starts_with("-----BEGIN CERTIFICATE-----"));
        let extracted = rsa_pubkey_from_cert_or_key(&pem).unwrap();
        let msg = b"metadata-signing-check";
        let sig = sign_sha256(&key, msg).unwrap();
        verify_sha256(&extracted, msg, &sig).unwrap();
        // Bare-base64 form (how SAML settings carry certs) also parses.
        let bare = cert_pem_body(&pem);
        let extracted2 = rsa_pubkey_from_cert_or_key(&bare).unwrap();
        verify_sha256(&extracted2, msg, &sig).unwrap();
        // Every generated cert carries a minimally encoded serial
        // (strict parsers reject the cert otherwise). Same key:
        // only the random serial varies between iterations.
        assert!(cert_serial_is_minimal_der(&pem));
        for _ in 0..32 {
            let pem = generate_self_signed_cert_pem(&key, "openproxy-saml-sp").unwrap();
            assert!(cert_serial_is_minimal_der(&pem), "{pem}");
        }
        assert!(!cert_serial_is_minimal_der("not a cert"));
    }
}
