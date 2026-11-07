//! F-14: signed attachment URLs: only a token minted with the key verifies,
//! and it authorizes exactly what was signed.

use arbitrary::{Result, Unstructured};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use orrery_blob::keys;
use orrery_blob::signed_url::{MAX_TOKEN_LEN, TokenRejection, UrlSigner};
use orrery_core::ids::{EventId, ProjectId, RunId, TraceId, WorkspaceId, WorkspaceScope};
use orrery_core::run::RunIdentity;
use orrery_core::secret::SecretBytes;
use orrery_core::time::Timestamp;
use orrery_ingest::parts::MAX_CONTENT_TYPE_BYTES;

const NOW: i64 = 1_800_000_000;

fn signer(byte: u8) -> UrlSigner {
    UrlSigner::new(&SecretBytes::new(vec![byte; 32])).unwrap()
}

fn id(u: &mut Unstructured<'_>) -> Result<uuid::Uuid> {
    Ok(uuid::Uuid::from_u128(u.arbitrary()?))
}

fn minted(data: &[u8]) -> Result<()> {
    let mut u = Unstructured::new(data);
    let workspace = WorkspaceId::from_uuid(id(&mut u)?);
    let scope = WorkspaceScope::new(workspace);
    let identity = RunIdentity {
        workspace_id: workspace,
        project_id: ProjectId::from_uuid(id(&mut u)?),
        trace_id: TraceId::from_uuid(id(&mut u)?),
        run_id: RunId::from_uuid(id(&mut u)?),
        start_time: Timestamp::from_micros(u.int_in_range(0..=4_000_000_000_000_000)?),
    };
    let key = keys::attachment_key(&identity, EventId::from_uuid(id(&mut u)?), u.arbitrary()?);
    let content_type: &str = u.arbitrary()?;
    let expires_at = NOW + i64::from(u.int_in_range(1..=7_200_u32)?);
    let signer = signer(1);
    let token = signer.sign(&scope, &key, content_type, expires_at);

    if token.len() <= MAX_TOKEN_LEN {
        let signed = signer.verify(&token, NOW).expect("a minted token");
        assert_eq!(signed.workspace_id, workspace);
        assert_eq!(signed.key, key);
        assert_eq!(signed.content_type, content_type);
        assert_eq!(signed.expires_at, expires_at);
        assert_eq!(signer.verify(&token, expires_at).unwrap_err().reason, TokenRejection::Expired);
    } else {
        // Length comes first: an over-long token is refused before its
        // expiry is read. Only a content type the product never stores gets
        // here, so no URL it hands out is refused this way.
        assert!(content_type.len() > MAX_CONTENT_TYPE_BYTES, "{content_type:?}");
        assert_eq!(signer.verify(&token, NOW).unwrap_err().reason, TokenRejection::Malformed);
        assert_eq!(signer.verify(&token, expires_at).unwrap_err().reason, TokenRejection::Malformed);
    }

    // Another key.
    assert!(self::signer(2).verify(&token, NOW).is_err());

    // A changed token is another token: base64 has one spelling here, so
    // it never verifies.
    let mut bytes = token.clone().into_bytes();
    if !bytes.is_empty() {
        let at = usize::from(u.arbitrary::<u16>()?) % bytes.len();
        bytes[at] = u.arbitrary()?;
        if let Ok(changed) = String::from_utf8(bytes)
            && changed != token
        {
            assert!(signer.verify(&changed, NOW).is_err(), "{changed}");
        }
    }

    // The key signed for another workspace.
    let foreign = WorkspaceScope::new(WorkspaceId::from_uuid(uuid::Uuid::from_u128(
        workspace.as_uuid().as_u128() ^ 1,
    )));
    let stolen = signer.sign(&foreign, &key, content_type, expires_at);
    if stolen.len() <= MAX_TOKEN_LEN {
        assert_eq!(signer.verify(&stolen, NOW).unwrap_err().reason, TokenRejection::ForeignKey);
    }
    Ok(())
}

pub fn run(data: &[u8]) {
    // No input can have been minted with this key.
    let text = String::from_utf8_lossy(data);
    assert!(signer(3).verify(&text, NOW).is_err());
    assert!(signer(3).verify(&text, i64::MIN).is_err());
    // Claims under the token format, with a signature that cannot match.
    let forged = format!("{}.{}", URL_SAFE_NO_PAD.encode(data), URL_SAFE_NO_PAD.encode([0_u8; 32]));
    assert!(signer(3).verify(&forged, NOW).is_err());
    let _ = minted(data);
}
