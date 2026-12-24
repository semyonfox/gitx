//! Signatures in the form npm checks: ECDSA P-256 over
//! `name@version:integrity`.

use std::{fs, path::Path};

use aws_lc_rs::{
    rand::SystemRandom,
    signature::{
        ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair,
        UnparsedPublicKey,
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::error::{GitxError, Result};

/// What comes before the raw point in a P-256 public key file.
const SPKI: [u8; 26] = [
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

pub struct SigningKey {
    pair: EcdsaKeyPair,
    pub public: PublicKey,
}

fn failed(what: &str) -> GitxError {
    GitxError::Message(format!("{what} the registry's signing key"))
}

fn save(pair: &EcdsaKeyPair, path: &Path) -> Result<()> {
    let body = pair.to_pkcs8v1().map_err(|_| failed("writing"))?;
    // temporary files start private and stay that way when renamed
    crate::tool::home::write_atomic(path, body.as_ref(), false)
}

impl SigningKey {
    pub fn create(path: &Path) -> Result<()> {
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING)
            .map_err(|_| failed("making"))?;
        save(&pair, path)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        save(&self.pair, path)
    }

    pub fn open(path: &Path) -> Result<Self> {
        let body = fs::read(path).map_err(crate::tool::home::io(path, "reading"))?;
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &body)
            .map_err(|_| failed("reading"))?;
        let der = [&SPKI[..], pair.public_key().as_ref()].concat();
        let public = PublicKey {
            expires: None,
            keyid: format!(
                "SHA256:{}",
                STANDARD
                    .encode(sha2::Sha256::digest(&der))
                    .trim_end_matches('=')
            ),
            keytype: "ecdsa-sha2-nistp256".to_string(),
            scheme: "ecdsa-sha2-nistp256".to_string(),
            key: STANDARD.encode(der),
        };
        Ok(Self { pair, public })
    }

    pub fn sign(&self, text: &[u8]) -> Result<Signature> {
        let signature = self
            .pair
            .sign(&SystemRandom::new(), text)
            .map_err(|_| failed("using"))?;
        Ok(Signature {
            keyid: self.public.keyid.clone(),
            sig: STANDARD.encode(signature),
        })
    }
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
    fn only_the_signed_text_and_the_right_key_verify() {
        let dir = tempfile::tempdir().unwrap();
        let open = |name: &str| {
            let path = dir.path().join(name);
            SigningKey::create(&path).unwrap();
            SigningKey::open(&path).unwrap()
        };
        let (ours, other) = (open("a"), open("b"));
        let signed = [ours.sign(b"a@1.0.0:sha512-x").unwrap()];
        let keys = [ours.public.clone()];
        assert!(verify(&keys, &signed, b"a@1.0.0:sha512-x", None));
        assert!(!verify(&keys, &signed, b"a@1.0.0:sha512-y", None));
        assert!(!verify(&[other.public], &signed, b"a@1.0.0:sha512-x", None));
    }

    #[test]
    fn npm_signatures_are_understood() {
        // from registry.npmjs.org, December 2026
        let keys: Vec<PublicKey> =
            serde_json::from_str(include_str!("../../fixtures/npm-keys.json")).unwrap();
        let version: serde_json::Value =
            serde_json::from_str(include_str!("../../fixtures/npm-signed-version.json")).unwrap();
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
