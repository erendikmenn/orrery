//! JSON Merge Patch fields (RFC 7396), as the orrery API's `PATCH` bodies
//! use them: an omitted field is unchanged, an explicit `null` clears a
//! nullable field, a value sets it.

use serde::{Deserialize, Deserializer};

/// One field of a merge patch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Patch<T> {
    /// The field was omitted.
    #[default]
    Unchanged,
    /// The field was `null`.
    Clear,
    /// The field was set.
    Set(T),
}

impl<T: Clone> Patch<T> {
    /// Applies the patch to a nullable field.
    pub fn apply_to(&self, target: &mut Option<T>) {
        match self {
            Self::Unchanged => {}
            Self::Clear => *target = None,
            Self::Set(value) => *target = Some(value.clone()),
        }
    }
}

impl<T> Patch<T> {
    /// Whether the field was omitted.
    pub const fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged)
    }

    /// The patch as an SQL update of a nullable column: whether to set it,
    /// and to what (`None` clears it).
    pub fn into_column(self) -> (bool, Option<T>) {
        match self {
            Self::Unchanged => (false, None),
            Self::Clear => (true, None),
            Self::Set(value) => (true, Some(value)),
        }
    }
}

/// `deserialize_with` helper for a [`Patch`] field; combine with
/// `#[serde(default)]` so an omitted field is [`Patch::Unchanged`].
pub fn deserialize<'de, D, T>(deserializer: D) -> Result<Patch<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(|value| value.map_or(Patch::Clear, Patch::Set))
}

/// `deserialize_with` helper for a non-nullable field of a merge patch;
/// combine with `#[serde(default)]` so an omitted field stays `None`. A `null`
/// is an error, since it would otherwise read as omitted and leave the rest
/// of the patch applied.
pub fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    #[test]
    fn patches_become_column_updates() {
        assert_eq!(super::Patch::<u8>::Unchanged.into_column(), (false, None));
        assert_eq!(super::Patch::<u8>::Clear.into_column(), (true, None));
        assert_eq!(super::Patch::Set(3_u8).into_column(), (true, Some(3)));
    }

    use super::*;

    #[derive(Debug, Deserialize)]
    struct Body {
        #[serde(default, deserialize_with = "deserialize")]
        name: Patch<String>,
    }

    fn parse(json: &str) -> Patch<String> {
        serde_json::from_str::<Body>(json).unwrap().name
    }

    #[test]
    fn distinguishes_omitted_null_and_values() {
        assert_eq!(parse("{}"), Patch::Unchanged);
        assert_eq!(parse(r#"{"name": null}"#), Patch::Clear);
        assert_eq!(parse(r#"{"name": "x"}"#), Patch::Set("x".to_owned()));
        assert!(parse("{}").is_unchanged());

        let mut field = Some("old".to_owned());
        Patch::Unchanged.apply_to(&mut field);
        assert_eq!(field.as_deref(), Some("old"));
        Patch::Set("new".to_owned()).apply_to(&mut field);
        assert_eq!(field.as_deref(), Some("new"));
        Patch::Clear.apply_to(&mut field);
        assert_eq!(field, None);
    }

    #[test]
    fn a_non_nullable_field_refuses_null_and_may_be_omitted() {
        #[derive(Debug, Deserialize)]
        struct Body {
            #[serde(default, deserialize_with = "super::present")]
            name: Option<String>,
        }
        let parse = serde_json::from_str::<Body>;
        assert_eq!(parse("{}").unwrap().name, None);
        assert_eq!(parse(r#"{"name":"x"}"#).unwrap().name.as_deref(), Some("x"));
        assert!(parse(r#"{"name":null}"#).is_err());
    }

    #[test]
    fn only_an_omitted_field_is_unchanged() {
        assert!(super::Patch::<u8>::Unchanged.is_unchanged());
        assert!(!super::Patch::<u8>::Clear.is_unchanged());
        assert!(!super::Patch::Set(1_u8).is_unchanged());
    }
}
