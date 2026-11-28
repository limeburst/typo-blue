//! Blogs' RSA keys. Fedify stored them as JWK in the `public_key_pem` and
//! `private_key_pem` columns, despite their names; those are read as they
//! are, and new keys are written the same way, so the columns keep one
//! format. A PEM in them is read too.

use anyhow::{Context as _, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rsa::pkcs8::{
    DecodePrivateKey as _, DecodePublicKey as _, EncodePrivateKey as _, EncodePublicKey as _,
    LineEnding,
};
use rsa::traits::{PrivateKeyParts as _, PublicKeyParts as _};
use rsa::{BigUint, RsaPrivateKey, RsaPublicKey};
use serde_json::{Value, json};

fn number(jwk: &Value, name: &str) -> anyhow::Result<BigUint> {
    let encoded = jwk[name]
        .as_str()
        .ok_or_else(|| anyhow!("the JWK has no {name}"))?;
    Ok(BigUint::from_bytes_be(&URL_SAFE_NO_PAD.decode(encoded)?))
}

fn encode(value: &BigUint) -> String {
    URL_SAFE_NO_PAD.encode(value.to_bytes_be())
}

/// The private key stored, as PKCS#8 PEM.
pub fn private_key_pem(stored: &str) -> anyhow::Result<String> {
    let stored = stored.trim();
    let key = if stored.starts_with('{') {
        let jwk: Value = serde_json::from_str(stored).context("reading the JWK")?;
        if jwk["kty"] != "RSA" {
            bail!("not an RSA JWK");
        }
        RsaPrivateKey::from_components(
            number(&jwk, "n")?,
            number(&jwk, "e")?,
            number(&jwk, "d")?,
            vec![number(&jwk, "p")?, number(&jwk, "q")?],
        )?
    } else {
        RsaPrivateKey::from_pkcs8_pem(stored)
            .or_else(|_| {
                use rsa::pkcs1::DecodeRsaPrivateKey as _;
                RsaPrivateKey::from_pkcs1_pem(stored)
            })
            .context("reading the private key")?
    };
    Ok(key.to_pkcs8_pem(LineEnding::LF)?.to_string())
}

/// The public key stored, as SPKI PEM, which `publicKeyPem` publishes.
pub fn public_key_pem(stored: &str) -> anyhow::Result<String> {
    let stored = stored.trim();
    let key = if stored.starts_with('{') {
        let jwk: Value = serde_json::from_str(stored).context("reading the JWK")?;
        RsaPublicKey::new(number(&jwk, "n")?, number(&jwk, "e")?)?
    } else {
        RsaPublicKey::from_public_key_pem(stored).context("reading the public key")?
    };
    Ok(key.to_public_key_pem(LineEnding::LF)?)
}

/// A new key pair, as the JWK `(public, private)` the columns keep, which
/// WebCrypto would import as Fedify did.
pub fn generate() -> anyhow::Result<(String, String)> {
    let mut rng = rsa::rand_core::OsRng;
    let key = RsaPrivateKey::new(&mut rng, 2048)?;
    let primes = key.primes();
    let (p, q) = (&primes[0], &primes[1]);
    let one = BigUint::from(1u8);
    let dp = key.d() % (p - &one);
    let dq = key.d() % (q - &one);
    let qi = key
        .crt_coefficient()
        .ok_or_else(|| anyhow!("the key has no CRT coefficient"))?;
    let public = json!({
        "kty": "RSA",
        "alg": "RS256",
        "e": encode(key.e()),
        "n": encode(key.n()),
        "key_ops": ["verify"],
        "ext": true,
    });
    let private = json!({
        "kty": "RSA",
        "alg": "RS256",
        "e": encode(key.e()),
        "n": encode(key.n()),
        "d": encode(key.d()),
        "p": encode(p),
        "q": encode(q),
        "dp": encode(&dp),
        "dq": encode(&dq),
        "qi": encode(&qi),
        "key_ops": ["sign"],
        "ext": true,
    });
    Ok((public.to_string(), private.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_keys_read_back_as_a_pair() {
        let (public, private) = generate().unwrap();
        let private_pem = private_key_pem(&private).unwrap();
        let public_pem = public_key_pem(&public).unwrap();
        let key = RsaPrivateKey::from_pkcs8_pem(&private_pem).unwrap();
        assert_eq!(
            key.to_public_key()
                .to_public_key_pem(LineEnding::LF)
                .unwrap(),
            public_pem
        );
        // A PEM reads back as itself.
        assert_eq!(private_key_pem(&private_pem).unwrap(), private_pem);
        assert_eq!(public_key_pem(&public_pem).unwrap(), public_pem);
        ojak::sig::PrivateKey::from_pem(&private_pem).unwrap();
    }
}
