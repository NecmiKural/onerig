//! The top-level `model` value of a request body (design section 4.3).

use std::fmt;
use std::ops::Range;

use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

/// Why a body does not name a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyError {
    NotAnObject,
    NoModel,
    ModelTwice,
    ModelNotAString,
}

impl fmt::Display for BodyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotAnObject => "the body is not a JSON object",
            Self::NoModel => "the body has no model",
            Self::ModelTwice => "the body has model twice",
            Self::ModelNotAString => "the body's model is not a string",
        })
    }
}

impl std::error::Error for BodyError {}

/// The group the body names and the byte range of its top-level `model`
/// value (quotes included).
pub fn find_model(body: &[u8]) -> Result<(String, Range<usize>), BodyError> {
    let mut deserializer = serde_json::Deserializer::from_slice(body);
    let found = (&mut deserializer)
        .deserialize_map(ModelVisitor { body })
        .map_err(|_| BodyError::NotAnObject)?;
    deserializer.end().map_err(|_| BodyError::NotAnObject)?;
    found
}

/// `body` with the bytes in `range` replaced by `model` as a JSON string;
/// every other byte unchanged.
pub fn splice_model(body: &[u8], range: Range<usize>, model: &str) -> Vec<u8> {
    let encoded = serde_json::to_string(model).expect("a string is always valid JSON");
    let mut spliced = Vec::with_capacity(body.len() - (range.end - range.start) + encoded.len());
    spliced.extend_from_slice(&body[..range.start]);
    spliced.extend_from_slice(encoded.as_bytes());
    spliced.extend_from_slice(&body[range.end..]);
    spliced
}

struct ModelVisitor<'de> {
    body: &'de [u8],
}

impl<'de> Visitor<'de> for ModelVisitor<'de> {
    type Value = Result<(String, Range<usize>), BodyError>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a JSON object")
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut model: Option<&'de RawValue> = None;
        let mut twice = false;
        while let Some(key) = map.next_key::<String>()? {
            let value = map.next_value::<&'de RawValue>()?;
            if key == "model" {
                if model.is_some() {
                    twice = true;
                } else {
                    model = Some(value);
                }
            }
        }
        if twice {
            return Ok(Err(BodyError::ModelTwice));
        }
        let Some(raw) = model else {
            return Ok(Err(BodyError::NoModel));
        };
        let Ok(group) = serde_json::from_str::<String>(raw.get()) else {
            return Ok(Err(BodyError::ModelNotAString));
        };
        let start = raw.get().as_ptr() as usize - self.body.as_ptr() as usize;
        Ok(Ok((group, start..start + raw.get().len())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn splice(body: &str, model: &str) -> String {
        let (_, range) = find_model(body.as_bytes()).unwrap();
        String::from_utf8(splice_model(body.as_bytes(), range, model)).unwrap()
    }

    #[test]
    fn only_the_model_value_changes() {
        let body = r#"{"tools":[{"input_schema":{"z":1,"a":2}}],"model" : "g","stream":true}"#;

        assert_eq!(
            splice(body, "claude-sonnet-4-5"),
            r#"{"tools":[{"input_schema":{"z":1,"a":2}}],"model" : "claude-sonnet-4-5","stream":true}"#
        );
    }

    #[test]
    fn the_group_is_the_model_string() {
        let (group, _) = find_model(br#"{"model":"graph","stream":false}"#).unwrap();

        assert_eq!(group, "graph");
    }

    #[test]
    fn model_twice_is_an_error() {
        assert_eq!(
            find_model(br#"{"model":"a","model":"b"}"#).unwrap_err(),
            BodyError::ModelTwice
        );
    }

    #[test]
    fn an_array_a_string_and_garbage_are_not_objects() {
        for body in [&b"[1]"[..], &b"\"x\""[..], &b"not json"[..]] {
            assert_eq!(find_model(body).unwrap_err(), BodyError::NotAnObject);
        }
    }

    #[test]
    fn no_model_is_an_error() {
        assert_eq!(
            find_model(br#"{"stream":true}"#).unwrap_err(),
            BodyError::NoModel
        );
    }

    #[test]
    fn a_nested_model_does_not_count() {
        assert_eq!(
            find_model(br#"{"tools":[{"model":"x"}]}"#).unwrap_err(),
            BodyError::NoModel
        );
    }

    #[test]
    fn a_model_that_is_not_a_string_is_an_error() {
        assert_eq!(
            find_model(br#"{"model":3}"#).unwrap_err(),
            BodyError::ModelNotAString
        );
    }

    #[test]
    fn an_escaped_model_key_counts_as_model() {
        let (group, _) = find_model(br#"{"mod\u0065l":"graph"}"#).unwrap();

        assert_eq!(group, "graph");
    }

    #[test]
    fn the_spliced_model_is_escaped() {
        let body = r#"{"model":"g"}"#;

        assert_eq!(splice(body, "a\"b\nc"), r#"{"model":"a\"b\nc"}"#);
    }

    #[test]
    fn each_error_variant_has_its_message() {
        assert_eq!(
            BodyError::NotAnObject.to_string(),
            "the body is not a JSON object"
        );
        assert_eq!(BodyError::NoModel.to_string(), "the body has no model");
        assert_eq!(
            BodyError::ModelTwice.to_string(),
            "the body has model twice"
        );
        assert_eq!(
            BodyError::ModelNotAString.to_string(),
            "the body's model is not a string"
        );
    }
}
