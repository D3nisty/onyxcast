//! Reads a request's fields, with the protocol's status code for each way
//! they can be wrong.

use std::ops::RangeInclusive;

use serde_json::{Map, Value};

use crate::model::{Failure, status};

pub(crate) struct Fields<'a>(pub(crate) Option<&'a Map<String, Value>>);

type Result<T> = std::result::Result<T, Failure>;

fn wrong_type(name: &str, wanted: &str) -> Failure {
    Failure::new(
        status::INVALID_REQUEST_FIELD_TYPE,
        format!("The field value of `{name}` must be {wanted}."),
    )
}

impl<'a> Fields<'a> {
    /// The field, unless it is missing or null.
    pub(crate) fn get(&self, name: &str) -> Option<&'a Value> {
        self.0?.get(name).filter(|v| !v.is_null())
    }

    fn need(&self, name: &str) -> Result<&'a Value> {
        if self.0.is_none() {
            return Err(Failure::new(
                status::MISSING_REQUEST_DATA,
                "Your request data is missing or invalid (non-object).",
            ));
        }
        self.get(name).ok_or_else(|| {
            Failure::new(
                status::MISSING_REQUEST_FIELD,
                format!("Your request is missing the `{name}` field."),
            )
        })
    }

    /// A text that isn't empty, or `None` if the field is missing.
    pub(crate) fn text_or_none(&self, name: &str) -> Result<Option<&'a str>> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        match value.as_str() {
            Some("") => Err(Failure::new(
                status::REQUEST_FIELD_EMPTY,
                format!("The field value of `{name}` must not be empty."),
            )),
            Some(text) => Ok(Some(text)),
            None => Err(wrong_type(name, "a string")),
        }
    }

    pub(crate) fn text(&self, name: &str) -> Result<&'a str> {
        self.need(name)?;
        self.text_or_none(name)?
            .ok_or_else(|| wrong_type(name, "a string"))
    }

    /// The one of `first` and `second` that is there (a name or a UUID).
    pub(crate) fn text_either(&self, first: &str, second: &str) -> Result<(bool, &'a str)> {
        if let Some(text) = self.text_or_none(first)? {
            return Ok((true, text));
        }
        if let Some(text) = self.text_or_none(second)? {
            return Ok((false, text));
        }
        let code = if self.0.is_none() {
            status::MISSING_REQUEST_DATA
        } else {
            status::MISSING_REQUEST_FIELD
        };
        Err(Failure::new(
            code,
            format!(
                "Your request must contain at least one of the following fields: \
                 `{first}`, `{second}`."
            ),
        ))
    }

    pub(crate) fn flag(&self, name: &str) -> Result<bool> {
        (self.need(name)?.as_bool()).ok_or_else(|| wrong_type(name, "a boolean"))
    }

    pub(crate) fn flag_or(&self, name: &str, default: bool) -> Result<bool> {
        match self.get(name) {
            Some(_) => self.flag(name),
            None => Ok(default),
        }
    }

    pub(crate) fn number_or_none(
        &self,
        name: &str,
        range: RangeInclusive<f64>,
    ) -> Result<Option<f64>> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        let number = (value.as_f64()).ok_or_else(|| wrong_type(name, "a number"))?;
        if range.contains(&number) {
            return Ok(Some(number));
        }
        Err(Failure::new(
            status::REQUEST_FIELD_OUT_OF_RANGE,
            format!(
                "The field value of `{name}` must be from {} to {}.",
                range.start(),
                range.end()
            ),
        ))
    }

    pub(crate) fn number(&self, name: &str, range: RangeInclusive<f64>) -> Result<f64> {
        self.need(name)?;
        self.number_or_none(name, range)?
            .ok_or_else(|| wrong_type(name, "a number"))
    }

    pub(crate) fn object(&self, name: &str) -> Result<&'a Map<String, Value>> {
        (self.need(name)?.as_object()).ok_or_else(|| wrong_type(name, "an object"))
    }

    pub(crate) fn object_or_empty(&self, name: &str) -> Result<Value> {
        Ok(match self.get(name) {
            Some(_) => Value::Object(self.object(name)?.clone()),
            None => Value::Object(Map::new()),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn code<T: std::fmt::Debug>(result: Result<T>) -> u16 {
        result.unwrap_err().code
    }

    #[test]
    fn each_mistake_has_its_code() {
        assert_eq!(code(Fields(None).text("a")), 301);
        let data = json!({"n": 5, "t": "x", "e": "", "z": null, "o": {}});
        let fields = Fields(data.as_object());
        assert_eq!(code(fields.text("missing")), 300);
        assert_eq!(code(fields.text("z")), 300);
        assert_eq!(code(fields.text("n")), 401);
        assert_eq!(code(fields.text("e")), 403);
        assert_eq!(fields.text("t"), Ok("x"));
        assert_eq!(code(fields.flag("n")), 401);
        assert_eq!(code(fields.number("t", 0.0..=9.0)), 401);
        assert_eq!(code(fields.number("n", 0.0..=4.0)), 402);
        assert_eq!(fields.number("n", 0.0..=5.0), Ok(5.0));
        assert_eq!(fields.number_or_none("missing", 0.0..=4.0), Ok(None));
        assert_eq!(code(fields.object("n")), 401);
        assert_eq!(fields.object_or_empty("missing"), Ok(json!({})));
        assert_eq!(fields.text_either("missing", "t"), Ok((false, "x")));
        assert_eq!(code(fields.text_either("missing", "z")), 300);
        assert_eq!(code(Fields(None).text_either("a", "b")), 301);
    }
}
