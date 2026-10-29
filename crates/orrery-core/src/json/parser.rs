//! Structural JSON parsing with lexical numbers. Strings and number grammar
//! are validated by `serde_json`; this cursor owns structural punctuation only.
use serde::Deserializer as _;
use serde_json::{Map, Number, Value};

use super::{NumberPolicy, ParseError};

pub(super) struct Parser<'a> {
    text: &'a str,
    at: usize,
    policy: NumberPolicy,
}
impl<'a> Parser<'a> {
    pub(super) const fn new(text: &'a str, policy: NumberPolicy) -> Self {
        Self {
            text,
            at: 0,
            policy,
        }
    }
    fn error(&self) -> ParseError {
        let prefix = self.text.get(..self.at).unwrap_or_default();
        ParseError::Invalid {
            line: prefix.bytes().filter(|b| *b == b'\n').count() + 1,
            column: prefix.rsplit('\n').next().unwrap_or_default().len() + 1,
        }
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
    pub(super) fn document(mut self) -> Result<Value, ParseError> {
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
        while let Some(byte) = self.peek() {
            self.at += 1;
            match byte {
                b'"' => {
                    let token = self.text.get(start..self.at).ok_or_else(|| self.error())?;
                    return serde_json::from_str(token).map_err(|_| self.error());
                }
                b'\\' => {
                    if self.peek().is_none() {
                        return Err(self.error());
                    }
                    self.at += 1;
                }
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
                // Validation alone normalizes exponents; store the validated
                // original token, never that intermediate representation.
                let _: Number = serde_json::from_str(token).map_err(|_| self.error())?;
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
