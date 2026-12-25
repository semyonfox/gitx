//! The registry's own key, which signs what it hands out.

use std::{fs, path::Path};

use aws_lc_rs::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::Digest;

use crate::{
    error::{GitxError, Result},
    signatures::{PublicKey, SPKI, Signature},
};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signatures::verify;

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
}
