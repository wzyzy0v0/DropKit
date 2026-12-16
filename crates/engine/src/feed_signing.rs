//! Ed25519 update-feed signatures.
//!
//! The signed bytes are a domain-separation prefix plus the
//! canonical JSON of the feed with the top-level `signatures`
//! field removed. Canonical form: object keys sorted (serde_json's
//! default BTreeMap), no whitespace, integers only — a float
//! anywhere in the feed, including unknown fields, is rejected so
//! future fields cannot smuggle in non-canonical numbers.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde_json::Value;

use crate::config::UpdateKey;
use crate::error::{Error, Result};

pub const FEED_DOMAIN: &[u8] = b"dropkit-feed-v1\0";
pub const MAX_FEED_BYTES: usize = 16 * 1024 * 1024;

pub fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

pub fn key_id_for(public_key: &[u8]) -> String {
    let digest = crate::package::sha256_hex(public_key);
    digest[..16].to_string()
}

pub fn public_key_hex(seed: &[u8; 32]) -> String {
    hex_encode(SigningKey::from_bytes(seed).verifying_key().as_bytes())
}

pub fn is_valid_public_key_hex(text: &str) -> bool {
    let Some(bytes) = hex_decode(text) else {
        return false;
    };
    let Ok(array) = <[u8; 32]>::try_from(bytes.as_slice()) else {
        return false;
    };
    match VerifyingKey::from_bytes(&array) {
        Ok(key) => !key.is_weak(),
        Err(_) => false,
    }
}

fn reject_floats(value: &Value) -> Result<()> {
    match value {
        Value::Number(n) if n.is_f64() => Err(Error::Payload(
            "update feed: floating-point numbers are not allowed in a feed".into(),
        )),
        Value::Array(items) => items.iter().try_for_each(reject_floats),
        Value::Object(map) => map.values().try_for_each(reject_floats),
        _ => Ok(()),
    }
}

/// Canonical signed bytes for a parsed feed value.
pub fn canonical_feed_bytes(feed: &Value) -> Result<Vec<u8>> {
    reject_floats(feed)?;
    let mut stripped = feed.clone();
    if let Value::Object(map) = &mut stripped {
        map.remove("signatures");
    }
    let mut out = FEED_DOMAIN.to_vec();
    out.extend_from_slice(
        &serde_json::to_vec(&stripped)
            .map_err(|e| Error::Payload(format!("update feed canonicalize: {e}")))?,
    );
    Ok(out)
}

pub fn sign_canonical(seed: &[u8; 32], canonical: &[u8]) -> String {
    let key = SigningKey::from_bytes(seed);
    hex_encode(&key.sign(canonical).to_bytes())
}

/// Sign a feed value with one or more seeds, returning the
/// `signatures` array value to embed.
pub fn signatures_for(feed: &Value, seeds: &[[u8; 32]]) -> Result<Value> {
    let canonical = canonical_feed_bytes(feed)?;
    let entries: Vec<Value> = seeds
        .iter()
        .map(|seed| {
            let public = SigningKey::from_bytes(seed).verifying_key();
            serde_json::json!({
                "algorithm": "ed25519",
                "key_id": key_id_for(public.as_bytes()),
                "value": sign_canonical(seed, &canonical),
            })
        })
        .collect();
    Ok(Value::Array(entries))
}

#[derive(Debug, Clone, PartialEq)]
pub struct FeedVerification {
    pub signed: bool,
    pub key_id: Option<String>,
    pub sequence: u64,
    pub canonical_sha256: String,
}

fn payload(message: impl Into<String>) -> Error {
    Error::Payload(format!("update feed: {}", message.into()))
}

/// Verify feed bytes against the trust set before any field is
/// trusted. Fail-closed: every malformed or untrusted signature is
/// a payload error (exit code 4); nothing is downloaded.
#[allow(clippy::too_many_arguments)]
pub fn verify_feed_bytes(
    bytes: &[u8],
    trust_keys: &[UpdateKey],
    target_channel: &str,
    require_signature: bool,
    recorded_sequence: u64,
    recorded_sha256: &str,
    now_unix: i64,
) -> Result<(Value, FeedVerification)> {
    if bytes.len() > MAX_FEED_BYTES {
        return Err(payload(format!(
            "feed is {} bytes, over the 16 MiB limit",
            bytes.len()
        )));
    }
    let feed: Value =
        serde_json::from_slice(bytes).map_err(|e| payload(format!("parse error: {e}")))?;
    reject_floats(&feed)?;
    let canonical = canonical_feed_bytes(&feed)?;
    let canonical_sha256 = crate::package::sha256_hex(&canonical);
    let signatures = match feed.get("signatures") {
        None => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(_) => return Err(payload("signatures must be an array")),
    };
    // Shape-check every signature entry; a malformed signature is
    // never treated as "unsigned".
    let mut parsed: Vec<(String, Vec<u8>)> = Vec::new();
    for entry in &signatures {
        let algorithm = entry.get("algorithm").and_then(Value::as_str).unwrap_or("");
        let key_id = entry.get("key_id").and_then(Value::as_str).unwrap_or("");
        let value = entry.get("value").and_then(Value::as_str).unwrap_or("");
        if algorithm != "ed25519" || key_id.len() != 16 || value.len() != 128 {
            return Err(payload("malformed signature entry"));
        }
        let Some(sig_bytes) = hex_decode(value) else {
            return Err(payload("signature value is not hex"));
        };
        if parsed.iter().any(|(id, _)| id == key_id) {
            return Err(payload(format!("duplicate signature key_id {key_id}")));
        }
        parsed.push((key_id.to_string(), sig_bytes));
    }

    if parsed.is_empty() {
        if require_signature {
            return Err(payload("signature required but feed is unsigned"));
        }
        return Ok((
            feed,
            FeedVerification {
                signed: false,
                key_id: None,
                sequence: 0,
                canonical_sha256,
            },
        ));
    }
    if trust_keys.is_empty() {
        if require_signature {
            return Err(payload(
                "signature required but no public key is configured",
            ));
        }
        // Migration form: signed feed, package has no trust anchor.
        let sequence = feed.get("sequence").and_then(Value::as_u64).unwrap_or(0);
        return Ok((
            feed,
            FeedVerification {
                signed: false,
                key_id: None,
                sequence,
                canonical_sha256,
            },
        ));
    }

    let feed_channel = feed.get("channel").and_then(Value::as_str).unwrap_or("");
    let mut verified_key: Option<String> = None;
    let mut any_trusted_id = false;
    for (key_id, sig_bytes) in &parsed {
        for trust in trust_keys {
            let Some(public_bytes) = hex_decode(&trust.public_key) else {
                continue;
            };
            if key_id_for(&public_bytes) != *key_id {
                continue;
            }
            any_trusted_id = true;
            if !trust.channels.is_empty() && !trust.channels.iter().any(|c| c == feed_channel) {
                continue;
            }
            let Ok(public_array) = <[u8; 32]>::try_from(public_bytes.as_slice()) else {
                continue;
            };
            let Ok(verifying) = VerifyingKey::from_bytes(&public_array) else {
                continue;
            };
            let Ok(sig_array) = <[u8; 64]>::try_from(sig_bytes.as_slice()) else {
                continue;
            };
            let signature = Signature::from_bytes(&sig_array);
            match verifying.verify_strict(&canonical, &signature) {
                Ok(()) => verified_key = Some(key_id.clone()),
                Err(_) => {
                    // A trusted key_id with a bad signature is
                    // tamper evidence; another valid signature must
                    // not mask it.
                    return Err(payload(format!(
                        "signature from trusted key {key_id} is invalid"
                    )));
                }
            }
        }
    }
    let Some(key_id) = verified_key else {
        return Err(payload(if any_trusted_id {
            "no signature is valid for this channel (channel-bound key?)".to_string()
        } else {
            "signed by an unknown key".to_string()
        }));
    };

    // Additional validity rules for signed feeds.
    if feed_channel.is_empty() || feed_channel != target_channel {
        return Err(payload(format!(
            "signed feed channel '{feed_channel}' does not match target channel '{target_channel}'"
        )));
    }
    let sequence = feed.get("sequence").and_then(Value::as_u64).unwrap_or(0);
    if sequence < 1 {
        return Err(payload("signed feed sequence must be at least 1"));
    }
    let issued = feed
        .get("issued_at")
        .and_then(Value::as_str)
        .and_then(crate::timeutil::parse_rfc3339_utc)
        .ok_or_else(|| payload("signed feed issued_at is missing or invalid"))?;
    if issued > now_unix + 24 * 3600 {
        return Err(payload("signed feed issued_at is in the future"));
    }
    if let Some(expires_text) = feed.get("expires_at").and_then(Value::as_str) {
        let expires = crate::timeutil::parse_rfc3339_utc(expires_text)
            .ok_or_else(|| payload("signed feed expires_at is invalid"))?;
        if expires <= issued {
            return Err(payload("signed feed expires_at is not after issued_at"));
        }
        if expires < now_unix {
            return Err(payload(
                "signed feed has expired; the publisher must re-sign and re-upload it",
            ));
        }
    }
    if sequence < recorded_sequence {
        return Err(payload(format!(
            "signed feed sequence {sequence} is below the recorded {recorded_sequence} (replay?)"
        )));
    }
    if sequence == recorded_sequence
        && recorded_sequence > 0
        && !recorded_sha256.is_empty()
        && recorded_sha256 != canonical_sha256
    {
        return Err(payload("signed feed sequence forks from the recorded feed"));
    }

    Ok((
        feed,
        FeedVerification {
            signed: true,
            key_id: Some(key_id),
            sequence,
            canonical_sha256,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED_HEX: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";

    fn seed() -> [u8; 32] {
        hex_decode(SEED_HEX).unwrap().try_into().unwrap()
    }

    #[test]
    fn golden_vector() {
        let public = public_key_hex(&seed());
        assert_eq!(
            public,
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        );
        assert_eq!(
            key_id_for(&hex_decode(&public).unwrap()),
            "21fe31dfa154a261"
        );
        let feed = serde_json::json!({
            "app_id": "com.example.hello-app",
            "channel": "stable",
            "releases": [{
                "files": [{"path": "hello.txt", "sha256": "a".repeat(64), "size": 5}],
                "rollout_percent": 10,
                "version": "1.1.0"
            }],
            "schema_version": 1,
            "sequence": 7
        });
        let canonical = canonical_feed_bytes(&feed).unwrap();
        assert_eq!(
            sign_canonical(&seed(), &canonical),
            "828cb42fd071f70c95ce46311f75939a43208f1acf7a427cb8e0ba53586e361db53c451ba8fe4a039706642dc6ef06b5c722bad9ca78be22e6056810e528b30f"
        );
    }

    #[test]
    fn verify_matrix() {
        let trust = vec![UpdateKey {
            public_key: public_key_hex(&seed()),
            channels: vec![],
        }];
        let mut feed = serde_json::json!({
            "schema_version": 1,
            "app_id": "hello-app",
            "channel": "stable",
            "sequence": 3,
            "issued_at": "2026-12-16T08:00:00Z",
            "expires_at": "2027-03-16T08:00:00Z",
            "releases": [{"version": "1.1.0", "files": []}]
        });
        let now = crate::timeutil::parse_rfc3339_utc("2026-12-20T00:00:00Z").unwrap();
        // Unsigned + required rejects.
        let bytes = serde_json::to_vec(&feed).unwrap();
        assert!(verify_feed_bytes(&bytes, &trust, "stable", true, 0, "", now).is_err());
        assert!(verify_feed_bytes(&bytes, &trust, "stable", false, 0, "", now).is_ok());
        // Signed verifies; tampering breaks it.
        feed["signatures"] = signatures_for(&feed, &[seed()]).unwrap();
        let bytes = serde_json::to_vec(&feed).unwrap();
        let (_, v) = verify_feed_bytes(&bytes, &trust, "stable", true, 0, "", now).unwrap();
        assert!(v.signed && v.sequence == 3);
        let mut tampered = feed.clone();
        tampered["releases"][0]["version"] = Value::String("9.9.9".into());
        let bytes = serde_json::to_vec(&tampered).unwrap();
        assert!(verify_feed_bytes(&bytes, &trust, "stable", true, 0, "", now).is_err());
        // Channel-bound key cannot sign stable.
        let bound = vec![UpdateKey {
            public_key: public_key_hex(&seed()),
            channels: vec!["beta".into()],
        }];
        let bytes = serde_json::to_vec(&feed).unwrap();
        assert!(verify_feed_bytes(&bytes, &bound, "stable", true, 0, "", now).is_err());
        // Replay below recorded sequence rejects.
        assert!(verify_feed_bytes(&bytes, &trust, "stable", true, 4, "", now).is_err());
        // Floats reject.
        let float_feed = br#"{"app_id":"x","channel":"stable","releases":[],"rollout":0.5}"#;
        assert!(verify_feed_bytes(float_feed, &trust, "stable", false, 0, "", now).is_err());
    }
}
