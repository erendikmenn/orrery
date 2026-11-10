//! F-15: API keys, worker tokens and job keys: parsing accepts exactly the
//! text the type prints. Verification itself is `subtle`'s constant-time
//! comparison, reviewed (`crates/orrery-core/src/prefixed.rs`): no branch
//! on secret bytes for a harness to observe.

use arbitrary::Unstructured;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use orrery_core::api_key::ApiKey;
use orrery_core::job::JobKey;
use orrery_core::worker_token::WorkerToken;

fn check(text: &str) {
    if let Ok(key) = ApiKey::parse_str(text) {
        assert_eq!(key.to_key_string().expose(), text);
        assert!(key.verify(&key.secret_sha256()));
        let mut other = key.secret_sha256();
        other[0] ^= 1;
        assert!(!key.verify(&other));
        assert!(!key.verify(&[]));
        assert_eq!(key.prefix().len(), orrery_core::api_key::PREFIX_LEN);
        assert!(!format!("{key:?}").contains(key.to_key_string().expose()));
    }
    if let Ok(token) = WorkerToken::parse_str(text) {
        assert_eq!(token.to_token_string().expose(), text);
        assert!(WorkerToken::is_tagged(text));
        assert!(token.verify(&token.secret_sha256()));
        assert!(!format!("{token:?}").contains(token.to_token_string().expose()));
    }
    if let Ok(key) = JobKey::parse_str(text) {
        assert_eq!(key.to_key_string().expose(), text);
        assert!(JobKey::is_tagged(text));
        assert!(key.verify(&key.secret_sha256()));
        assert!(!format!("{key:?}").contains(key.to_key_string().expose()));
    } else if text.starts_with("orrj_") {
        assert!(JobKey::is_tagged(text));
    }
}

/// Texts of the right shape, whose secret bytes and suffixes vary.
fn shaped(data: &[u8]) -> Option<()> {
    let mut u = Unstructured::new(data);
    let id: [u8; 12] = u.arbitrary().ok()?;
    let id: String = id.iter().map(|b| char::from(b"abcdefghijklmnopqrstuvwxyz234567"[usize::from(b % 32)])).collect();
    let secret: Vec<u8> = u.bytes(32).ok()?.to_vec();
    let encoded = URL_SAFE_NO_PAD.encode(&secret);
    let job = uuid::Uuid::from_u128(u.arbitrary().ok()?).simple().to_string();
    let attempt: u32 = u.arbitrary().ok()?;
    let tail = String::from_utf8_lossy(u.take_rest()).into_owned();
    for tag in ["orr", "orrw", "orrk", "ows", "lsv2"] {
        check(&format!("{tag}_{id}_{encoded}"));
        check(&format!("{tag}_{id}_{encoded}{tail}"));
    }
    check(&format!("orrj_{job}_{attempt}_{encoded}"));
    check(&format!("orrj_{job}_{attempt}_{encoded}{tail}"));
    check(&format!("orrj_{job}_{tail}_{encoded}"));
    Some(())
}

pub fn run(data: &[u8]) {
    check(&String::from_utf8_lossy(data));
    shaped(data);
}
