//! MRG-029 vectors were computed independently with Python hashlib SHA-1.
#![allow(clippy::unwrap_used)]

use orrery_core::ids::{EventId, RequestId};
use uuid::Uuid;

#[test]
fn acceptance_event_ids_match_independent_vectors_and_reject_wrong_domain_or_byte_order() {
    let request: RequestId = "00112233-4455-6677-8899-aabbccddeeff".parse().unwrap();
    for (index, expected) in [
        (0, "c746441a-cbf5-5b03-bec9-ecc517d38a70"),
        (1, "b18e5c1c-855e-50e0-be3c-37a0995dd8f0"),
        (256, "9670c487-d354-5df5-ac7c-87d5cc02ec07"),
        (u32::MAX, "ec3bf017-13eb-5187-a286-e6dad160b22f"),
    ] {
        let actual = EventId::derive(request, index);
        assert_eq!(actual.to_string(), expected);
        assert_eq!(actual.as_uuid().get_version_num(), 5);
        assert_ne!(
            EventId::derive(RequestId::from_uuid(Uuid::nil()), index),
            actual
        );
    }
    let mut little_endian = request.as_bytes().to_vec();
    little_endian.extend_from_slice(&1_u32.to_le_bytes());
    let namespace = Uuid::parse_str("6b1d3c6e-6f72-7265-7279-2d6576656e74").unwrap();
    assert_ne!(
        EventId::derive(request, 1).as_uuid(),
        Uuid::new_v5(&namespace, &little_endian)
    );
    let mut correct_name = request.as_bytes().to_vec();
    correct_name.extend_from_slice(&1_u32.to_be_bytes());
    assert_ne!(
        EventId::derive(request, 1).as_uuid(),
        Uuid::new_v5(&Uuid::NAMESPACE_URL, &correct_name)
    );
    assert_ne!(
        EventId::derive(request, 0),
        EventId::derive(request, u32::MAX)
    );
}
