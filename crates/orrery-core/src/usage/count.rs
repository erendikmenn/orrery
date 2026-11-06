//! Checked decimal-to-`UInt64` conversion; never round through binary64.
use serde_json::Value;

/// Count conversion recorded in an ingest mapping version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CountPolicy {
    /// Versions 1/2: lexical LangSmith integers, bounded OTLP floats.
    Legacy,
    /// Version 3: exact mathematical integers in the full `UInt64` range.
    Exact,
}

impl CountPolicy {
    /// A LangSmith count or priced detail count.
    pub fn langsmith(self, value: Option<&Value>) -> Option<u64> {
        let value = value?;
        match self {
            Self::Legacy => value.as_u64(),
            Self::Exact => exact(value),
        }
    }

    /// An OTLP count, including a JSON number in embedded usage details.
    pub fn otel(self, value: Option<&Value>) -> Option<u64> {
        if self == Self::Exact {
            return self.langsmith(value);
        }
        let value = value?;
        value.as_u64().or_else(|| {
            let float = value.as_f64()?;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            (float.is_finite()
                && float >= 0.0
                && float.fract() == 0.0
                && float <= 9_007_199_254_740_992.0)
                .then_some(float as u64)
        })
    }
}

fn exact(value: &Value) -> Option<u64> {
    let Value::Number(number) = value else {
        return None;
    };
    let text = number.to_string();
    let (negative, magnitude) = text
        .strip_prefix('-')
        .map_or((false, text.as_str()), |s| (true, s));
    let (mantissa, exponent) = magnitude.split_once(['e', 'E']).unwrap_or((magnitude, "0"));
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let digits = digits.trim_start_matches('0');
    // Every exponent of mathematical zero is zero, even one too large for i64.
    if digits.is_empty() {
        return Some(0);
    }
    if negative {
        return None;
    }
    let significant = digits.trim_end_matches('0');
    let trailing = i64::try_from(digits.len() - significant.len()).ok()?;
    let scale = exponent
        .parse::<i64>()
        .ok()?
        .checked_sub(i64::try_from(fraction.len()).ok()?)?
        .checked_add(trailing)?;
    let scale = usize::try_from(scale).ok()?;
    if significant.len().checked_add(scale)? > 20 {
        return None;
    }
    let mut count = significant.parse::<u64>().ok()?;
    for _ in 0..scale {
        count = count.checked_mul(10)?;
    }
    Some(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse;

    #[test]
    fn exact_counts_accept_integral_decimal_spellings_without_rounding() {
        for (text, expected) in [
            ("3", 3),
            ("3.0", 3),
            ("3e0", 3),
            ("30e-1", 3),
            ("-0", 0),
            ("-0.0e9999999999999999999999", 0),
            ("18446744073709551615.000", u64::MAX),
            ("184467440737095516150e-1", u64::MAX),
            ("9007199254740993.0", 9_007_199_254_740_993),
        ] {
            let value = parse(text).unwrap();
            assert_eq!(
                CountPolicy::Exact.langsmith(Some(&value)),
                Some(expected),
                "{text}"
            );
            assert_eq!(
                CountPolicy::Exact.otel(Some(&value)),
                Some(expected),
                "{text}"
            );
        }
        for text in [
            "3.0000000000000000001",
            "-1",
            "18446744073709551616",
            "18446744073709551615.1",
            "1e999999999999999999999",
            "1e-99999999999999999999",
            "\"3\"",
            "true",
            "null",
            "{}",
        ] {
            let value = parse(text).unwrap();
            assert_eq!(CountPolicy::Exact.langsmith(Some(&value)), None, "{text}");
            assert_eq!(CountPolicy::Exact.otel(Some(&value)), None, "{text}");
        }
    }

    #[test]
    fn recorded_legacy_count_policy_keeps_its_protocol_difference() {
        let three = parse("3.0").unwrap();
        assert_eq!(CountPolicy::Legacy.langsmith(Some(&three)), None);
        assert_eq!(CountPolicy::Legacy.otel(Some(&three)), Some(3));
        let large = parse("9007199254740994.0").unwrap();
        assert_eq!(CountPolicy::Legacy.otel(Some(&large)), None);
        assert_eq!(
            CountPolicy::Exact.otel(Some(&large)),
            Some(9_007_199_254_740_994)
        );
    }
}
