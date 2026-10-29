//! Special IPv6 encodings cannot hide a non-public IPv4 destination.
#![allow(clippy::unwrap_used)]
use orrery_llm::is_public;

#[test]
fn translated_and_reserved_addresses_are_not_public() {
    let mut admitted = Vec::new();
    for address in [
        "::ffff:0:127.0.0.1",
        "::ffff:0:169.254.169.254",
        "::ffff:0:10.0.0.1",
        "::ffff:0:192.168.1.1",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
        "::127.0.0.1",
        "::169.254.169.254",
        "::8.8.8.8", // Deprecated compatible form remains denied.
        "64:ff9b::127.0.0.1",
        "64:ff9b::169.254.169.254",
        "2002:7f00:1::1",
        "2002:a9fe:a9fe::1",
        "4000::1",
        "8000::1",
        "100:0:0:1::1",
        "1fff::1",
        "6000::1",
    ] {
        if is_public(address.parse().unwrap()) {
            admitted.push(address);
        }
    }
    assert!(
        admitted.is_empty(),
        "non-public addresses admitted: {admitted:?}"
    );
}

#[test]
fn global_unicast_and_public_ipv4_translation_remain_usable() {
    for address in [
        "2606:4700:4700::1111",
        "2001:4860:4860::8888",
        "::ffff:8.8.8.8",
        "::ffff:0:8.8.8.8",
        "64:ff9b::8.8.8.8",
        "2002:0808:0808::1",
    ] {
        assert!(is_public(address.parse().unwrap()), "{address}");
    }
}
