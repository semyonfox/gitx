//! Signatures in the form npm checks: ECDSA P-256 over
//! `name@version:integrity`.

use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1, UnparsedPublicKey};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

/// What comes before the raw point in a P-256 public key file.
pub const SPKI: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicKey {
    #[serde(default)]
    pub expires: Option<String>,
    pub keyid: String,
    pub keytype: String,
    pub scheme: String,
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Signature {
    pub keyid: String,
    pub sig: String,
}

/// The text npm signs for one version.
pub fn statement(name: &str, version: &str, integrity: &str) -> String {
    format!("{name}@{version}:{integrity}")
}

/// Whether one of these keys signed this text. An expired key still counts
/// for what it signed while it was valid.
pub fn verify(
    keys: &[PublicKey],
    signatures: &[Signature],
    text: &[u8],
    published: Option<&str>,
) -> bool {
    signatures.iter().any(|signature| {
        keys.iter()
            .filter(|key| key.keyid == signature.keyid)
            .filter(|key| match (&key.expires, published) {
                (Some(expires), Some(published)) => published < expires.as_str(),
                (Some(_), None) => false,
                (None, _) => true,
            })
            .any(|key| check(key, signature, text).is_some())
    })
}

fn check(key: &PublicKey, signature: &Signature, text: &[u8]) -> Option<()> {
    let der = STANDARD.decode(&key.key).ok()?;
    let point = der.strip_prefix(&SPKI[..])?;
    let signature = STANDARD.decode(&signature.sig).ok()?;
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, point)
        .verify(text, &signature)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn npm_signatures_are_understood() {
        // from registry.npmjs.org, December 2026
        let keys: Vec<PublicKey> =
            serde_json::from_str(include_str!("../fixtures/npm-keys.json")).unwrap();
        let version: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/npm-signed-version.json")).unwrap();
        let signatures: Vec<Signature> =
            serde_json::from_value(version["dist"]["signatures"].clone()).unwrap();
        let text = statement(
            "is-odd",
            "3.0.1",
            version["dist"]["integrity"].as_str().unwrap(),
        );
        let published = Some("2018-05-31T20:01:01.000Z");
        assert!(verify(&keys, &signatures, text.as_bytes(), published));
        assert!(!verify(
            &keys,
            &signatures,
            b"is-odd@3.0.1:sha512-other",
            published
        ));
    }
}
