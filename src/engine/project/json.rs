//! Refuse ambiguous JSON and numbers the source representation cannot preserve.

use std::collections::BTreeSet;
use std::fmt;

use serde::Deserialize;
use serde::de::{self, MapAccess, SeqAccess, Visitor};

/// Checks unique JSON keys and lossless numeric representation.
/// # Errors
/// Rejects malformed, ambiguous or unsupported precision input.
pub fn check_editable_source(bytes: &[u8]) -> Result<(), String> {
    check_number_precision(bytes)?;
    let mut parser = serde_json::Deserializer::from_slice(bytes);
    let _checked = UniqueKeys::deserialize(&mut parser)
        .map_err(|error| format!("Invalid source JSON: {error}"))?;
    parser.end().map_err(|error| error.to_string())
}

fn check_number_precision(bytes: &[u8]) -> Result<(), String> {
    let mut quoted = false;
    let mut escaped = false;
    let mut index = 0_usize;
    while let Some(byte) = bytes.get(index).copied() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
        } else if byte == b'"' {
            quoted = true;
        } else if byte == b'-' || byte.is_ascii_digit() {
            let begin = index;
            index = index.saturating_add(1);
            while bytes.get(index).is_some_and(|candidate| {
                candidate.is_ascii_digit() || matches!(candidate, b'-' | b'+' | b'.' | b'e' | b'E')
            }) {
                index = index.saturating_add(1);
            }
            let token = bytes
                .get(begin..index)
                .ok_or("Invalid JSON number bounds")?;
            let original = std::str::from_utf8(token).map_err(|error| error.to_string())?;
            check_number(original).map_err(|error| {
                let field = number_field(bytes.get(..begin).unwrap_or_default());
                format!("Unsupported numeric precision at {field:?} (byte {begin}): {error}")
            })?;
            continue;
        }
        index = index.saturating_add(1);
    }
    Ok(())
}

fn check_number(original: &str) -> Result<(), String> {
    let parsed: serde_json::Number =
        serde_json::from_str(original).map_err(|error| error.to_string())?;
    if normalize_number(original)? != normalize_number(&parsed.to_string())? {
        return Err("number cannot round-trip exactly".into());
    }
    Ok(())
}

// The numeric scan records the byte offset. Recover its JSON Pointer only
// on failure, so successful validation does not allocate paths for values.
fn number_field(prefix: &[u8]) -> String {
    enum Frame<'a> {
        Object(&'a [u8]),
        Array(usize),
    }
    let mut stack = Vec::new();
    let mut quoted_at = None;
    let mut escaped = false;
    for (index, byte) in prefix.iter().copied().enumerate() {
        if let Some(start) = quoted_at {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted_at = None;
                if let Some(Frame::Object(key)) = stack.last_mut()
                    && prefix
                        .get(index.saturating_add(1)..)
                        .into_iter()
                        .flatten()
                        .find(|candidate| !candidate.is_ascii_whitespace())
                        == Some(&b':')
                {
                    *key = prefix.get(start..=index).unwrap_or_default();
                }
            }
            continue;
        }
        if stack.len() >= 128 && matches!(byte, b'{' | b'[') {
            return "#".into();
        }
        match byte {
            b'"' => quoted_at = Some(index),
            b'{' => stack.push(Frame::Object(&[])),
            b'[' => stack.push(Frame::Array(0)),
            b'}' | b']' => {
                let _closed = stack.pop();
            }
            b',' => {
                if let Some(Frame::Array(item)) = stack.last_mut() {
                    *item = item.saturating_add(1);
                }
            }
            _ => {}
        }
    }
    let mut pointer = String::from("#");
    for item in stack {
        pointer.push('/');
        match item {
            Frame::Object(key) => {
                let decoded: String = serde_json::from_slice(key).unwrap_or_default();
                pointer.push_str(&decoded.replace('~', "~0").replace('/', "~1"));
            }
            Frame::Array(index) => pointer.push_str(&index.to_string()),
        }
    }
    pointer
}

/// Decimal normalization compares mathematical values, so 1e-06 and 0.000001
/// are equivalent while a rounded large integer or long fraction is refused.
fn normalize_number(text: &str) -> Result<(bool, String, i64), String> {
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (
            mantissa,
            exponent.parse::<i64>().map_err(|error| error.to_string())?,
        ),
        None => (text, 0_i64),
    };
    let negative = mantissa.starts_with('-');
    let unsigned = mantissa.strip_prefix('-').unwrap_or(mantissa);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let digits = format!("{whole}{fraction}");
    let leading_trimmed = digits.trim_start_matches('0');
    let significant = leading_trimmed.trim_end_matches('0');
    if significant.is_empty() {
        return Ok((false, String::new(), 0));
    }
    let fraction_count = i64::try_from(fraction.len()).map_err(|error| error.to_string())?;
    let trailing_count = i64::try_from(leading_trimmed.len().saturating_sub(significant.len()))
        .map_err(|error| error.to_string())?;
    let normalized_exponent = exponent
        .checked_sub(fraction_count)
        .and_then(|value| value.checked_add(trailing_count))
        .ok_or("decimal exponent is out of range")?;
    Ok((negative, significant.into(), normalized_exponent))
}

struct UniqueKeys;

impl<'de> Deserialize<'de> for UniqueKeys {
    fn deserialize<D: de::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(UniqueVisitor)
    }
}

struct UniqueVisitor;

impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = UniqueKeys;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("JSON with unique object keys")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut keys = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !keys.insert(key.clone()) {
                return Err(de::Error::custom(format!("duplicate key '{key}'")));
            }
            let _checked = map.next_value::<UniqueKeys>()?;
        }
        Ok(UniqueKeys)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<Self::Value, A::Error> {
        while sequence.next_element::<UniqueKeys>()?.is_some() {}
        Ok(UniqueKeys)
    }

    fn visit_bool<E: de::Error>(self, _value: bool) -> Result<Self::Value, E> {
        Ok(UniqueKeys)
    }

    fn visit_i64<E: de::Error>(self, _value: i64) -> Result<Self::Value, E> {
        Ok(UniqueKeys)
    }

    fn visit_u64<E: de::Error>(self, _value: u64) -> Result<Self::Value, E> {
        Ok(UniqueKeys)
    }

    fn visit_f64<E: de::Error>(self, _value: f64) -> Result<Self::Value, E> {
        Ok(UniqueKeys)
    }

    fn visit_str<E: de::Error>(self, _value: &str) -> Result<Self::Value, E> {
        Ok(UniqueKeys)
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(UniqueKeys)
    }
}
