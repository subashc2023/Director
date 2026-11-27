//! A software passkey for tests: plays the user's authenticator, as a browser hands its
//! answers to a relying party (directord's sign-in, or a machine's lock). It signs ES256 with
//! aws-lc-rs and builds the CBOR by hand. Built for this crate's tests, and for directord's
//! through the `test-passkey` feature.

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The authenticator data's flags: user present, user verified, backup eligible and backed up,
/// credential data included.
const PRESENT: u8 = 0x01;
const VERIFIED: u8 = 0x04;
const BACKED_UP: u8 = 0x08 | 0x10;
const ATTESTED: u8 = 0x40;

pub struct SoftPasskey {
    key: EcdsaKeyPair,
    id: Vec<u8>,
    counter: u32,
    /// The origin its browser is on, as `clientDataJSON` says.
    pub origin: String,
    /// Whether it says the user verified themselves.
    pub verifies: bool,
    /// Whether it says it syncs, as a passkey in iCloud Keychain or a password manager does.
    pub synced: bool,
}

impl SoftPasskey {
    /// Its credential id, as the browser gives it (unpadded base64url).
    pub fn id(&self) -> String {
        URL_SAFE_NO_PAD.encode(&self.id)
    }

    /// A new passkey whose browser is on `origin`.
    pub fn new(origin: &str) -> Self {
        let mut id = vec![0u8; 16];
        getrandom::fill(&mut id).unwrap();
        Self {
            key: EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING).unwrap(),
            id,
            counter: 0,
            origin: origin.to_owned(),
            verifies: true,
            synced: false,
        }
    }

    /// A new passkey whose browser is on `origin`, enrolled with a relying party at that origin as
    /// an account does: the passkey as webauthn-rs stores it, and the authenticator holding its
    /// key. For a test that needs a pinned passkey, not one that tests enrollment itself.
    pub fn enroll(origin: &str) -> (Self, webauthn_rs::prelude::Passkey) {
        use webauthn_rs::prelude::{Url, Uuid, WebauthnBuilder};

        let url = Url::parse(origin).unwrap();
        let webauthn = WebauthnBuilder::new(url.domain().unwrap(), &url)
            .unwrap()
            .build()
            .unwrap();
        let (options, state) = webauthn
            .start_passkey_registration(Uuid::new_v4(), "ann@example.com", "Ann", None)
            .unwrap();
        let soft = Self::new(origin);
        let answer = soft.register(&serde_json::to_value(&options).unwrap());
        let passkey = webauthn
            .finish_passkey_registration(&serde_json::from_value(answer).unwrap(), &state)
            .unwrap();
        (soft, passkey)
    }

    /// `navigator.credentials.create`'s answer to `options` (`AddingPasskey::options`).
    pub fn register(&self, options: &Value) -> Value {
        let public_key = &options["publicKey"];
        let rp_id = public_key["rp"]["id"].as_str().unwrap();
        let client_data = self.client_data("webauthn.create", public_key);
        let point = self.key.public_key().as_ref();
        assert_eq!(
            (point.len(), point[0]),
            (65, 4),
            "an uncompressed P-256 point"
        );
        // The COSE key: {1: 2 (EC2), 3: -7 (ES256), -1: 1 (P-256), -2: x, -3: y}.
        let mut cose = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01];
        cose.extend([0x21, 0x58, 32]);
        cose.extend(&point[1..33]);
        cose.extend([0x22, 0x58, 32]);
        cose.extend(&point[33..]);
        let mut auth_data = self.auth_data(rp_id, ATTESTED);
        auth_data.extend([0u8; 16]);
        auth_data.extend(u16::try_from(self.id.len()).unwrap().to_be_bytes());
        auth_data.extend(&self.id);
        auth_data.extend(cose);
        // {"fmt": "none", "attStmt": {}, "authData": auth_data}
        let mut attestation = vec![0xa3];
        attestation.extend(cbor_text("fmt"));
        attestation.extend(cbor_text("none"));
        attestation.extend(cbor_text("attStmt"));
        attestation.push(0xa0);
        attestation.extend(cbor_text("authData"));
        attestation.extend(cbor_bytes(&auth_data));
        json!({
            "id": URL_SAFE_NO_PAD.encode(&self.id),
            "rawId": URL_SAFE_NO_PAD.encode(&self.id),
            "type": "public-key",
            "response": {
                "attestationObject": URL_SAFE_NO_PAD.encode(attestation),
                "clientDataJSON": URL_SAFE_NO_PAD.encode(client_data),
                "transports": ["internal"],
            },
            "clientExtensionResults": {},
        })
    }

    /// `navigator.credentials.get`'s answer to `options` (`{ publicKey: ... }`), signed.
    pub fn sign(&mut self, options: &Value) -> Value {
        let public_key = &options["publicKey"];
        let rp_id = public_key["rpId"].as_str().unwrap();
        self.counter += 1;
        let client_data = self.client_data("webauthn.get", public_key);
        let auth_data = self.auth_data(rp_id, 0);
        let mut signed = auth_data.clone();
        signed.extend(Sha256::digest(&client_data));
        let signature = self.key.sign(&SystemRandom::new(), &signed).unwrap();
        json!({
            "id": URL_SAFE_NO_PAD.encode(&self.id),
            "rawId": URL_SAFE_NO_PAD.encode(&self.id),
            "type": "public-key",
            "response": {
                "authenticatorData": URL_SAFE_NO_PAD.encode(auth_data),
                "clientDataJSON": URL_SAFE_NO_PAD.encode(client_data),
                "signature": URL_SAFE_NO_PAD.encode(signature.as_ref()),
                "userHandle": null,
            },
            "clientExtensionResults": {},
        })
    }

    fn client_data(&self, kind: &str, public_key: &Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "type": kind,
            "challenge": public_key["challenge"],
            "origin": self.origin,
            "crossOrigin": false,
        }))
        .unwrap()
    }

    /// The RP id's hash, the flags (with `extra`), and the counter.
    fn auth_data(&self, rp_id: &str, extra: u8) -> Vec<u8> {
        let verified = if self.verifies { VERIFIED } else { 0 };
        let synced = if self.synced { BACKED_UP } else { 0 };
        let mut data = Sha256::digest(rp_id.as_bytes()).to_vec();
        data.push(PRESENT | verified | synced | extra);
        data.extend(self.counter.to_be_bytes());
        data
    }
}

fn cbor_text(text: &str) -> Vec<u8> {
    let mut out = vec![0x60 | u8::try_from(text.len()).unwrap()];
    out.extend(text.as_bytes());
    out
}

fn cbor_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![0x59];
    out.extend(u16::try_from(bytes.len()).unwrap().to_be_bytes());
    out.extend(bytes);
    out
}
