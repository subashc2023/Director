//! Web Push (`plans/notifications.md`): a message encrypted to a browser's subscription
//! (RFC 8291, `aes128gcm`) and Director's signature for the push service that carries it
//! (VAPID, RFC 8292). The push service sees only ciphertext.

use aws_lc_rs::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::agreement::{self, ECDH_P256, PrivateKey, UnparsedPublicKey};
use aws_lc_rs::hmac;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;

/// The most a message may hold: a 4,096-byte push less the header (86), the tag (16) and the
/// record's delimiter (1).
pub const MAX_PLAINTEXT: usize = 3993;
const RECORD_SIZE: u32 = 4096;
/// An uncompressed P-256 point, as browsers give `p256dh` and as VAPID's `k` is sent.
const POINT_BYTES: usize = 65;
const AUTH_BYTES: usize = 16;

/// What the service worker shows: the title, the body, the page a tap opens, and the count for
/// the app's icon.
#[derive(Clone, Debug, Serialize)]
pub struct Message {
    pub title: String,
    pub body: String,
    pub url: String,
    /// What needs you, for the app's icon.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<i64>,
}

impl Message {
    /// The message as JSON within `MAX_PLAINTEXT`: the body is cut first, then the title, never
    /// the JSON.
    pub fn encode(&self) -> Vec<u8> {
        let mut message = self.clone();
        for title in [false, true] {
            if message.size() <= MAX_PLAINTEXT {
                break;
            }
            // The most characters of the text that fit.
            let full = message.text(title).clone();
            let (mut low, mut high) = (0, full.chars().count());
            while low < high {
                let mid = (low + high).div_ceil(2);
                *message.text(title) = cut(&full, mid);
                if message.size() <= MAX_PLAINTEXT {
                    low = mid;
                } else {
                    high = mid - 1;
                }
            }
            *message.text(title) = cut(&full, low);
        }
        serde_json::to_vec(&message).expect("a message serializes")
    }

    fn size(&self) -> usize {
        serde_json::to_vec(self)
            .expect("a message serializes")
            .len()
    }

    fn text(&mut self, title: bool) -> &mut String {
        if title {
            &mut self.title
        } else {
            &mut self.body
        }
    }
}

/// `text` to at most `chars` characters, ending in "…" when cut.
pub fn cut(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_owned();
    }
    if chars == 0 {
        return String::new();
    }
    let mut kept: String = text.chars().take(chars.saturating_sub(1)).collect();
    kept.push('…');
    kept
}

/// `plaintext` encrypted to a subscription's keys, as a push's body.
pub fn encrypt(p256dh: &[u8], auth: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let sender = PrivateKey::generate(&ECDH_P256).map_err(|_| "generating a key")?;
    let mut salt = [0u8; 16];
    aws_lc_rs::rand::fill(&mut salt).map_err(|_| "generating a salt")?;
    encrypt_with(&sender, salt, p256dh, auth, plaintext)
}

/// RFC 8291, section 3.4, with the sender's key and the salt given: a single record whose
/// header carries the salt, the record size and the sender's public key.
fn encrypt_with(
    sender: &PrivateKey,
    salt: [u8; 16],
    p256dh: &[u8],
    auth: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, String> {
    if p256dh.len() != POINT_BYTES || auth.len() != AUTH_BYTES {
        return Err("the subscription's keys are the wrong size".into());
    }
    if plaintext.len() > MAX_PLAINTEXT {
        return Err(format!("a push holds at most {MAX_PLAINTEXT} bytes"));
    }
    let sender_public = sender
        .compute_public_key()
        .map_err(|_| "the sender's key")?;
    let sender_public = sender_public.as_ref();
    let shared = agreement::agree(
        sender,
        UnparsedPublicKey::new(&ECDH_P256, p256dh),
        "the subscription's key isn't a P-256 point".to_owned(),
        |secret| Ok(secret.to_vec()),
    )?;
    let ikm = hkdf(auth, &shared, &[b"WebPush: info\0", p256dh, sender_public]);
    let cek = hkdf(&salt, &ikm, &[b"Content-Encoding: aes128gcm\0"]);
    let nonce = hkdf(&salt, &ikm, &[b"Content-Encoding: nonce\0"]);

    let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek[..16]).expect("16 bytes"));
    let nonce = Nonce::try_assume_unique_for_key(&nonce[..12]).expect("12 bytes");
    let mut record = plaintext.to_vec();
    // The last record's delimiter, with no padding.
    record.push(2);
    key.seal_in_place_append_tag(nonce, Aad::empty(), &mut record)
        .map_err(|_| "encrypting")?;

    let mut body = Vec::with_capacity(86 + record.len());
    body.extend_from_slice(&salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(POINT_BYTES as u8);
    body.extend_from_slice(sender_public);
    body.extend_from_slice(&record);
    Ok(body)
}

/// HKDF-SHA-256 with a single block of output, as RFC 8291 uses it: extract with `salt`, then
/// expand `info` (given in parts).
fn hkdf(salt: &[u8], secret: &[u8], info: &[&[u8]]) -> [u8; 32] {
    let prk = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, salt), secret);
    let mut expand = hmac::Context::with_key(&hmac::Key::new(hmac::HMAC_SHA256, prk.as_ref()));
    for part in info {
        expand.update(part);
    }
    expand.update(&[1]);
    expand
        .sign()
        .as_ref()
        .try_into()
        .expect("SHA-256 is 32 bytes")
}

/// Director's key for push services (VAPID). Its public half is the `applicationServerKey`
/// browsers subscribe with.
pub struct Vapid(EcdsaKeyPair);

impl Vapid {
    /// A new key, and its PKCS#8 form to keep.
    pub fn generate() -> Result<(Self, Vec<u8>), String> {
        let pkcs8 =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .map_err(|_| "generating the push key")?;
        let pkcs8 = pkcs8.as_ref().to_vec();
        Ok((Self::from_pkcs8(&pkcs8)?, pkcs8))
    }

    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self, String> {
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8)
            .map(Self)
            .map_err(|err| format!("the push key doesn't load: {err}"))
    }

    /// The public key, base64url, as browsers and the `k` parameter take it.
    pub fn public_key(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0.public_key().as_ref())
    }

    /// The `Authorization` header for a push to `endpoint`: a JWT for its origin, signed with
    /// this key, that expires at `expires` (seconds since 1970), naming `subject` (a URL).
    pub fn authorization(
        &self,
        endpoint: &str,
        subject: &str,
        expires: u64,
    ) -> Result<String, String> {
        let url = reqwest::Url::parse(endpoint).map_err(|err| format!("the endpoint: {err}"))?;
        let claims = serde_json::json!({
            "aud": url.origin().ascii_serialization(),
            "exp": expires,
            "sub": subject,
        });
        let signed = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#),
            URL_SAFE_NO_PAD.encode(claims.to_string()),
        );
        let signature = self
            .0
            .sign(&SystemRandom::new(), signed.as_bytes())
            .map_err(|_| "signing")?;
        Ok(format!(
            "vapid t={signed}.{}, k={}",
            URL_SAFE_NO_PAD.encode(signature.as_ref()),
            self.public_key()
        ))
    }
}

/// What `encrypt` sealed for the browser whose key is `receiver`: the push service's view
/// from the other end, for tests.
#[cfg(test)]
pub fn decrypt(receiver: &PrivateKey, auth: &[u8], body: &[u8]) -> Result<Vec<u8>, String> {
    let (salt, rest) = body.split_at(16);
    let length = usize::from(rest[4]);
    let (sender_public, record) = rest[5..].split_at(length);
    let receiver_public = receiver.compute_public_key().map_err(|_| "the key")?;
    let shared = agreement::agree(
        receiver,
        UnparsedPublicKey::new(&ECDH_P256, sender_public),
        "the sender's key".to_owned(),
        |secret| Ok(secret.to_vec()),
    )?;
    let info: [&[u8]; 3] = [b"WebPush: info\0", receiver_public.as_ref(), sender_public];
    let ikm = hkdf(auth, &shared, &info);
    let cek = hkdf(salt, &ikm, &[b"Content-Encoding: aes128gcm\0"]);
    let nonce = hkdf(salt, &ikm, &[b"Content-Encoding: nonce\0"]);
    let key = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &cek[..16]).unwrap());
    let nonce = Nonce::try_assume_unique_for_key(&nonce[..12]).unwrap();
    let mut record = record.to_vec();
    let plain = key
        .open_in_place(nonce, Aad::empty(), &mut record)
        .map_err(|_| "doesn't open")?;
    match plain.iter().rposition(|byte| *byte != 0) {
        Some(end) if plain[end] == 2 => Ok(plain[..end].to_vec()),
        _ => Err("no delimiter".into()),
    }
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};

    use super::*;

    fn decode(text: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(text.replace(' ', "")).unwrap()
    }

    #[test]
    fn rfc_8291s_worked_example_comes_out_byte_for_byte() {
        // RFC 8291, section 5 and Appendix A.
        let sender = PrivateKey::from_private_key(
            &ECDH_P256,
            &decode("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw"),
        )
        .unwrap();
        let p256dh = decode(
            "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcx aOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
        );
        let auth = decode("BTBZMqHH6r4Tts7J_aSIgg");
        let salt = decode("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let plaintext = decode("V2hlbiBJIGdyb3cgdXAsIEkgd2FudCB0byBiZSBhIHdhdGVybWVsb24");
        assert_eq!(plaintext, b"When I grow up, I want to be a watermelon");

        let body = encrypt_with(&sender, salt, &p256dh, &auth, &plaintext).unwrap();
        let mut expected = decode(
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z 9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml \
             mlMoZIIgDll6e3vCYLocInmYWAmS6Tlz AC8wEqKK6PBru3jl7A8",
        );
        assert_eq!(expected.len(), 86);
        expected.extend(decode(
            "8pfeW0KbunFT06SuDKoJH9Ql87S1QUrd irN6GcG7sFz1y1sqLgVi1VhjVkHsUoEs bI_0LpXMuGvnzQ",
        ));
        assert_eq!(
            URL_SAFE_NO_PAD.encode(&body),
            URL_SAFE_NO_PAD.encode(&expected)
        );
    }

    #[test]
    fn what_is_encrypted_opens_for_the_browser_alone() {
        let browser = PrivateKey::generate(&ECDH_P256).unwrap();
        let p256dh = browser.compute_public_key().unwrap();
        let auth = [9u8; 16];
        let body = encrypt(p256dh.as_ref(), &auth, b"Waits for your OK").unwrap();
        assert_eq!(
            decrypt(&browser, &auth, &body).unwrap(),
            b"Waits for your OK"
        );
        assert!(decrypt(&browser, &[8u8; 16], &body).is_err());
        let other = PrivateKey::generate(&ECDH_P256).unwrap();
        assert!(decrypt(&other, &auth, &body).is_err());
    }

    #[test]
    fn a_message_too_big_or_keys_the_wrong_size_are_refused() {
        let (p256dh, auth) = (
            decode(
                "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4",
            ),
            [7u8; 16],
        );
        let fits = encrypt(&p256dh, &auth, &[b'a'; MAX_PLAINTEXT]).unwrap();
        assert_eq!(fits.len(), 4096);
        assert!(
            encrypt(&p256dh, &auth, &[b'a'; MAX_PLAINTEXT + 1])
                .unwrap_err()
                .contains("at most")
        );
        assert!(
            encrypt(&p256dh[1..], &auth, b"hi")
                .unwrap_err()
                .contains("wrong size")
        );
        assert!(
            encrypt(&p256dh, &auth[1..], b"hi")
                .unwrap_err()
                .contains("wrong size")
        );
        let mut not_a_point = p256dh.clone();
        not_a_point[40] ^= 1;
        assert!(
            encrypt(&not_a_point, &auth, b"hi")
                .unwrap_err()
                .contains("P-256")
        );
    }

    #[test]
    fn a_long_message_is_cut_to_fit_and_stays_json() {
        let message = |title: &str, body: &str| Message {
            title: title.into(),
            body: body.into(),
            url: "/chat/7".into(),
            count: Some(2),
        };
        let short = message("Fix the build", "Waits for your OK: shell_run");
        assert_eq!(short.encode(), serde_json::to_vec(&short).unwrap());

        // Control characters take six bytes each in JSON: the cut counts bytes, not characters.
        for body in ["x".repeat(5000), "\u{1}".repeat(2000), "é".repeat(4000)] {
            let encoded = message("Fix the build", &body).encode();
            assert!(
                encoded.len() <= MAX_PLAINTEXT && encoded.len() > MAX_PLAINTEXT - 8,
                "{}",
                encoded.len()
            );
            let back: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(back["title"], "Fix the build");
            assert!(back["body"].as_str().unwrap().ends_with('…'));
        }
        let encoded = message(&"t".repeat(5000), "body").encode();
        let back: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(
            (back["body"].as_str(), back["url"].as_str()),
            (Some(""), Some("/chat/7"))
        );
        assert_eq!(cut("abcdef", 4), "abc…");
        assert_eq!(cut("abc", 3), "abc");
    }

    #[test]
    fn the_vapid_header_carries_a_jwt_for_the_endpoints_origin_signed_with_the_key() {
        let (vapid, pkcs8) = Vapid::generate().unwrap();
        assert_eq!(
            Vapid::from_pkcs8(&pkcs8).unwrap().public_key(),
            vapid.public_key()
        );
        let header = vapid
            .authorization(
                "https://web.push.apple.com/QGuQyavXutnMH?x=1",
                "https://director.example",
                1_800_000_000,
            )
            .unwrap();
        let (token, key) = header
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        assert_eq!(key, vapid.public_key());
        assert_eq!(decode(key).len(), 65);

        let (signed, signature) = token.rsplit_once('.').unwrap();
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, decode(key))
            .verify(signed.as_bytes(), &decode(signature))
            .unwrap();
        let (head, claims) = signed.split_once('.').unwrap();
        let head: serde_json::Value = serde_json::from_slice(&decode(head)).unwrap();
        assert_eq!(head, serde_json::json!({ "typ": "JWT", "alg": "ES256" }));
        let claims: serde_json::Value = serde_json::from_slice(&decode(claims)).unwrap();
        assert_eq!(
            claims,
            serde_json::json!({ "aud": "https://web.push.apple.com", "exp": 1_800_000_000u64, "sub": "https://director.example" })
        );
        assert!(Vapid::from_pkcs8(b"not a key").is_err());
    }
}
