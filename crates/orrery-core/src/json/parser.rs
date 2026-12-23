//! Structural JSON parsing with lexical numbers. Strings and number grammar
//! are validated by `serde_json`; this cursor owns structural punctuation only.
use serde::Deserializer as _;
// The only way to build a `Number` from its exact source text (ADR 0024):
// every public constructor rewrites exponents (`1E5` becomes `1e+5`). serde_json
// names this module after its patch version, so `Cargo.toml` pins that version
// and an upgrade stops here, at compile time, until this line is reviewed.
use serde_json::__private157::NumberTestingExt as _;
use serde_json::{Map, Number, Value};

use super::{NumberPolicy, ParseError};

pub(super) struct Parser<'a> {
    text: &'a str,
    at: usize,
    policy: NumberPolicy,
    /// Refuse an object that repeats a key, instead of keeping the last.
    unique_keys: bool,
    /// Where it refused one: (line, column).
    pub(super) duplicate_key: Option<(usize, usize)>,
}
impl<'a> Parser<'a> {
    pub(super) const fn new(text: &'a str, policy: NumberPolicy, unique_keys: bool) -> Self {
        Self {
            text,
            at: 0,
            policy,
            unique_keys,
            duplicate_key: None,
        }
    }
    fn position(&self) -> (usize, usize) {
        let prefix = self.text.get(..self.at).unwrap_or_default();
        (
            prefix.bytes().filter(|b| *b == b'\n').count() + 1,
            prefix.rsplit('\n').next().unwrap_or_default().len() + 1,
        )
    }
    fn error(&self) -> ParseError {
        let (line, column) = self.position();
        ParseError::Invalid { line, column }
    }
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }
    fn whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.at += 1;
        }
    }
    fn take(&mut self, byte: u8) -> Result<(), ParseError> {
        self.whitespace();
        if self.peek() != Some(byte) {
            return Err(self.error());
        }
        self.at += 1;
        Ok(())
    }
    pub(super) fn document(&mut self) -> Result<Value, ParseError> {
        let value = self.value()?;
        self.whitespace();
        if self.peek().is_some() {
            return Err(self.error());
        }
        Ok(value)
    }
    fn value(&mut self) -> Result<Value, ParseError> {
        self.whitespace();
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string().map(Value::String),
            Some(b't') => self.literal("true", Value::Bool(true)),
            Some(b'f') => self.literal("false", Value::Bool(false)),
            Some(b'n') => self.literal("null", Value::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(self.error()),
        }
    }
    fn literal(&mut self, token: &str, value: Value) -> Result<Value, ParseError> {
        if !self
            .text
            .get(self.at..)
            .is_some_and(|s| s.starts_with(token))
        {
            return Err(self.error());
        }
        self.at += token.len();
        Ok(value)
    }
    fn string(&mut self) -> Result<String, ParseError> {
        self.whitespace();
        let start = self.at;
        self.take(b'"')?;
        let mut escaped = false;
        while let Some(byte) = self.peek() {
            self.at += 1;
            match byte {
                b'"' => {
                    let token = self.text.get(start..self.at).ok_or_else(|| self.error())?;
                    if escaped {
                        return serde_json::from_str(token).map_err(|_| self.error());
                    }
                    // Nothing to decode: the text is UTF-8 already.
                    let inner = token.get(1..token.len() - 1);
                    return inner.map(str::to_owned).ok_or_else(|| self.error());
                }
                b'\\' => {
                    if self.peek().is_none() {
                        return Err(self.error());
                    }
                    escaped = true;
                    self.at += 1;
                }
                0..=0x1f => return Err(self.error()),
                _ => {}
            }
        }
        Err(self.error())
    }
    fn number(&mut self) -> Result<Value, ParseError> {
        let start = self.at;
        while matches!(
            self.peek(),
            Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
        ) {
            self.at += 1;
        }
        let token = self.text.get(start..self.at).ok_or_else(|| self.error())?;
        match self.policy {
            NumberPolicy::Exact => {
                if !is_json_number(token.as_bytes()) {
                    return Err(self.error());
                }
                // The source token itself, never a parsed form: parsing
                // normalizes exponents.
                Ok(Value::Number(Number::from_string_unchecked(
                    token.to_owned(),
                )))
            }
            NumberPolicy::Legacy => {
                // Typed number deserialization uses the historical integer /
                // binary64 path even when arbitrary_precision is enabled.
                let mut decoder = serde_json::Deserializer::from_str(token);
                let value = decoder
                    .deserialize_f64(LegacyNumber)
                    .map_err(|_| self.error())?;
                decoder.end().map_err(|_| self.error())?;
                Ok(value)
            }
        }
    }
    fn object(&mut self) -> Result<Value, ParseError> {
        self.take(b'{')?;
        let mut fields = Map::new();
        self.whitespace();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Ok(Value::Object(fields));
        }
        loop {
            let key = self.string()?;
            if self.unique_keys && fields.contains_key(&key) {
                self.duplicate_key = Some(self.position());
                return Err(self.error());
            }
            self.take(b':')?;
            fields.insert(key, self.value()?);
            self.whitespace();
            match self.peek() {
                Some(b'}') => {
                    self.at += 1;
                    return Ok(Value::Object(fields));
                }
                Some(b',') => {
                    self.at += 1;
                }
                _ => return Err(self.error()),
            }
        }
    }
    fn array(&mut self) -> Result<Value, ParseError> {
        self.take(b'[')?;
        let mut items = Vec::new();
        self.whitespace();
        if self.peek() == Some(b']') {
            self.at += 1;
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.whitespace();
            match self.peek() {
                Some(b']') => {
                    self.at += 1;
                    return Ok(Value::Array(items));
                }
                Some(b',') => {
                    self.at += 1;
                }
                _ => return Err(self.error()),
            }
        }
    }
}

/// The digits at the start of `bytes`, and what follows them.
fn digits(bytes: &[u8]) -> (usize, &[u8]) {
    let count = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    (count, bytes.get(count..).unwrap_or_default())
}

/// Whether `token` is a JSON number (RFC 8259, section 6). Numbers are most
/// of the cost of number-heavy text, so this is not a serde round trip.
pub(super) fn is_json_number(token: &[u8]) -> bool {
    let rest = token.strip_prefix(b"-").unwrap_or(token);
    let (integer, mut rest) = digits(rest);
    let leading_zero = integer > 1 && token.iter().find(|b| **b != b'-') == Some(&b'0');
    if integer == 0 || leading_zero {
        return false;
    }
    if let Some(fraction) = rest.strip_prefix(b".") {
        let (count, after) = digits(fraction);
        if count == 0 {
            return false;
        }
        rest = after;
    }
    if let Some(exponent) = rest.strip_prefix(b"e").or_else(|| rest.strip_prefix(b"E")) {
        let unsigned = exponent
            .strip_prefix(b"+")
            .or_else(|| exponent.strip_prefix(b"-"))
            .unwrap_or(exponent);
        let (count, after) = digits(unsigned);
        if count == 0 {
            return false;
        }
        rest = after;
    }
    rest.is_empty()
}

struct LegacyNumber;
impl serde::de::Visitor<'_> for LegacyNumber {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON number")
    }
    fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Value, E> {
        Ok(Value::from(value))
    }
    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Value, E> {
        Ok(Value::from(value))
    }
    fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Value, E> {
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("invalid number"))
    }
}
