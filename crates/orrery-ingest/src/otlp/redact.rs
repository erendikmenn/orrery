//! Identity attribute redaction (`docs/contracts/data-model.md` section
//! 4.4, ADR 0034).
//!
//! Before mapping, every top-level attribute of a resource, scope, span,
//! span event or span link whose key is in the effective set is removed.
//! Matching is exact and case-sensitive on the whole key; values are never
//! inspected. What was removed, per map, is kept for the span's
//! `attributes.redacted`, and the union goes in the archive envelope, so a
//! replay removes exactly those keys.

use std::collections::{BTreeSet, HashSet};

use super::proto::{ExportTraceServiceRequest, KeyValue};

/// The keys removed from one span and its events and links.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpanRedaction {
    /// From the span's attributes.
    pub span: Vec<String>,
    /// From its events' attributes.
    pub events: Vec<String>,
    /// From its links' attributes.
    pub links: Vec<String>,
}

/// The keys removed from one scope and its spans.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeRedaction {
    /// From the scope's attributes.
    pub scope: Vec<String>,
    /// Per span, in order.
    pub spans: Vec<SpanRedaction>,
}

/// The keys removed from one resource and its scopes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResourceRedaction {
    /// From the resource's attributes.
    pub resource: Vec<String>,
    /// Per scope, in order.
    pub scopes: Vec<ScopeRedaction>,
}

/// What [`redact`] removed from a request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Redactions {
    /// Per resource, in order.
    pub resources: Vec<ResourceRedaction>,
    /// Every key removed anywhere, sorted.
    pub keys: BTreeSet<String>,
}

/// Removes every pair of `pairs` whose key is in `keys`; the keys removed,
/// sorted and without repeats.
fn remove_keys(
    pairs: &mut Vec<KeyValue>,
    keys: &HashSet<String>,
    all: &mut BTreeSet<String>,
) -> Vec<String> {
    let mut removed = BTreeSet::new();
    pairs.retain(|pair| {
        let key = std::str::from_utf8(&pair.key)
            .ok()
            .filter(|k| keys.contains(*k));
        if let Some(key) = key {
            removed.insert(key.to_owned());
            false
        } else {
            true
        }
    });
    all.extend(removed.iter().cloned());
    removed.into_iter().collect()
}

/// Removes the keys of `keys` from every attribute map of `request`.
#[allow(clippy::implicit_hasher)] // A KeySet's default hasher, as everywhere.
pub fn redact(request: &mut ExportTraceServiceRequest, keys: &HashSet<String>) -> Redactions {
    let mut redactions = Redactions::default();
    if keys.is_empty() {
        return redactions;
    }
    let all = &mut redactions.keys;
    for group in &mut request.resource_spans {
        let resource = group
            .resource
            .as_mut()
            .map_or_else(Vec::new, |r| remove_keys(&mut r.attributes, keys, all));
        let mut scopes = Vec::with_capacity(group.scope_spans.len());
        for scope_spans in &mut group.scope_spans {
            let scope = scope_spans
                .scope
                .as_mut()
                .map_or_else(Vec::new, |s| remove_keys(&mut s.attributes, keys, all));
            let mut spans = Vec::with_capacity(scope_spans.spans.len());
            for span in &mut scope_spans.spans {
                let span_keys = remove_keys(&mut span.attributes, keys, all);
                let events =
                    removed_from(span.events.iter_mut().map(|e| &mut e.attributes), keys, all);
                let links =
                    removed_from(span.links.iter_mut().map(|l| &mut l.attributes), keys, all);
                spans.push(SpanRedaction {
                    span: span_keys,
                    events,
                    links,
                });
            }
            scopes.push(ScopeRedaction { scope, spans });
        }
        redactions
            .resources
            .push(ResourceRedaction { resource, scopes });
    }
    redactions
}

/// Removes the keys from every map of `maps`; the union of what went.
fn removed_from<'a>(
    maps: impl Iterator<Item = &'a mut Vec<KeyValue>>,
    keys: &HashSet<String>,
    all: &mut BTreeSet<String>,
) -> Vec<String> {
    let mut removed = BTreeSet::new();
    for map in maps {
        removed.extend(remove_keys(map, keys, all));
    }
    removed.into_iter().collect()
}

impl Redactions {
    /// What was removed at this position (nothing when no redaction ran).
    pub(super) fn at(
        &self,
        resource: usize,
        scope: usize,
        span: usize,
    ) -> (Option<&[String]>, Option<&[String]>, Option<&SpanRedaction>) {
        let group = self.resources.get(resource);
        let scopes = group.and_then(|g| g.scopes.get(scope));
        (
            group.map(|g| g.resource.as_slice()),
            scopes.map(|s| s.scope.as_slice()),
            scopes.and_then(|s| s.spans.get(span)),
        )
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;

    use super::*;
    use crate::otlp::proto::{
        AnyValue, Event, InstrumentationScope, Link, Resource, ResourceSpans, ScopeSpans, Span,
        Value,
    };

    fn pair(key: &str, value: &str) -> KeyValue {
        KeyValue {
            key: Bytes::from(key.to_owned()),
            value: Some(AnyValue {
                value: Some(Value::StringValue(Bytes::from(value.to_owned()))),
            }),
        }
    }

    fn keys() -> HashSet<String> {
        ["user.email", "enduser.id"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn every_attribute_map_loses_exact_keys_only() {
        let mut request = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(Resource {
                    attributes: vec![pair("user.email", "a@example.invalid"), pair("svc", "x")],
                    dropped_attributes_count: 0,
                }),
                scope_spans: vec![ScopeSpans {
                    scope: Some(InstrumentationScope {
                        attributes: vec![pair("enduser.id", "1"), pair("user.email.x", "kept")],
                        ..InstrumentationScope::default()
                    }),
                    spans: vec![Span {
                        attributes: vec![
                            pair("user.email", "a"),
                            pair("USER.EMAIL", "kept"),
                            pair("user.email", "b"),
                        ],
                        events: vec![Event {
                            attributes: vec![pair("user.email", "c")],
                            ..Event::default()
                        }],
                        links: vec![Link {
                            attributes: vec![pair("enduser.id", "2"), pair("other", "kept")],
                            ..Link::default()
                        }],
                        ..Span::default()
                    }],
                }],
            }],
        };
        let redactions = redact(&mut request, &keys());
        assert_eq!(
            redactions
                .keys
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["enduser.id", "user.email"]
        );
        let group = &redactions.resources[0];
        assert_eq!(group.resource, ["user.email"]);
        assert_eq!(group.scopes[0].scope, ["enduser.id"]);
        let span = &group.scopes[0].spans[0];
        assert_eq!(span.span, ["user.email"]);
        assert_eq!(span.events, ["user.email"]);
        assert_eq!(span.links, ["enduser.id"]);
        let kept = &request.resource_spans[0];
        assert_eq!(kept.resource.as_ref().unwrap().attributes.len(), 1);
        let scope = &kept.scope_spans[0];
        assert_eq!(scope.scope.as_ref().unwrap().attributes.len(), 1);
        let span = &scope.spans[0];
        assert_eq!(span.attributes.len(), 1);
        assert_eq!(span.attributes[0].key, Bytes::from_static(b"USER.EMAIL"));
        assert!(span.events[0].attributes.is_empty());
        assert_eq!(span.links[0].attributes.len(), 1);
    }

    #[test]
    fn nothing_changes_without_keys_or_for_non_utf8_keys() {
        let mut request = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: None,
                scope_spans: vec![ScopeSpans {
                    scope: None,
                    spans: vec![Span {
                        attributes: vec![KeyValue {
                            key: Bytes::from_static(&[0xff, 0xfe]),
                            value: None,
                        }],
                        ..Span::default()
                    }],
                }],
            }],
        };
        assert_eq!(redact(&mut request, &HashSet::new()), Redactions::default());
        let redactions = redact(&mut request, &keys());
        assert!(redactions.keys.is_empty());
        assert_eq!(
            request.resource_spans[0].scope_spans[0].spans[0]
                .attributes
                .len(),
            1
        );
    }

    #[test]
    fn the_reserved_list_is_exactly_the_mapping_tables() {
        let shared: BTreeSet<&str> = orrery_core::redaction::reserved()
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(shared, crate::otlp::normalize::reserved_mapping_names());
    }
}
