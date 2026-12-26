//! Tool argument checks; each failure names the field so the model can fix its call.

use std::borrow::Cow;
use std::fmt::Display;

use crate::{Attrs, DateRange, Error, Result};
use chrono::{Duration, NaiveDate};
use rmcp::ErrorData;
use rmcp::handler::server::common::FromContextPart;
use rmcp::handler::server::tool::ToolCallContext;
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// rmcp's `Parameters` extractor, but a bad argument names its path (`items[3].count: ...`).
/// rmcp's `#[tool]` takes the input schema from any argument type named `Parameters`.
pub struct Parameters<T>(pub T);

impl<S, T: DeserializeOwned> FromContextPart<ToolCallContext<'_, S>> for Parameters<T> {
    fn from_context_part(ctx: &mut ToolCallContext<'_, S>) -> Result<Self, ErrorData> {
        let v = Value::Object(ctx.arguments.take().unwrap_or_default());
        serde_path_to_error::deserialize(v).map(Self).map_err(|e| {
            let path = e.path().to_string();
            let field = if path == "." { "arguments" } else { &path };
            ErrorData::invalid_params(format!("{field}: {}", e.inner()), None)
        })
    }
}

impl<T: JsonSchema> JsonSchema for Parameters<T> {
    fn schema_name() -> Cow<'static, str> {
        T::schema_name()
    }
    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        T::json_schema(generator)
    }
}

/// Trimmed, non-empty, at most `max` chars, no control chars but newline and tab.
pub fn text(field: &str, v: &str, max: usize) -> Result<String> {
    let v = v.trim();
    if v.is_empty() {
        return Err(Error::Invalid(format!("{field}: must not be empty")));
    }
    let n = v.chars().count();
    if n > max {
        return Err(Error::Invalid(format!(
            "{field}: {n} characters, at most {max} allowed"
        )));
    }
    if v.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(Error::Invalid(format!(
            "{field}: contains control characters"
        )));
    }
    Ok(v.to_string())
}

/// Blank becomes `None`.
pub fn opt_text(field: &str, v: Option<&str>, max: usize) -> Result<Option<String>> {
    match v {
        Some(s) if !s.trim().is_empty() => text(field, s, max).map(Some),
        _ => Ok(None),
    }
}

/// `Draft Note` → `draft_note`.
pub fn snake_name(field: &str, v: &str, max: usize) -> Result<String> {
    let s: String = v
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c == ' ' || c == '-' { '_' } else { c })
        .collect();
    if s.is_empty() || s.len() > max {
        return Err(Error::Invalid(format!(
            "{field}: must be 1..={max} characters"
        )));
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        || s.starts_with('_')
    {
        return Err(Error::Invalid(format!(
            "{field}: {v:?} must be snake_case ([a-z0-9_]), e.g. draft_note"
        )));
    }
    Ok(s)
}

/// NaN is never in range.
pub fn range<T: PartialOrd + Display + Copy>(
    field: &str,
    v: Option<T>,
    min: T,
    max: T,
) -> Result<Option<T>> {
    match v {
        Some(v) if !(min..=max).contains(&v) => Err(Error::Invalid(format!(
            "{field}: {v} is out of range {min}..={max}"
        ))),
        v => Ok(v),
    }
}

pub fn attrs(field: &str, v: Option<Attrs>, max_bytes: usize) -> Result<Attrs> {
    let v = v.unwrap_or_default();
    let n = serde_json::to_vec(&v)
        .map(|b| b.len())
        .unwrap_or(usize::MAX);
    if n > max_bytes {
        return Err(Error::Invalid(format!(
            "{field}: {n} bytes, at most {max_bytes} allowed"
        )));
    }
    Ok(v)
}

pub fn max_items<T>(field: &str, v: &[T], max: usize) -> Result<()> {
    if v.len() > max {
        return Err(Error::Invalid(format!(
            "{field}: {} items, at most {max} allowed",
            v.len()
        )));
    }
    Ok(())
}

/// Missing `to` ends `default_days` after `from` (capped at today), or is today; missing
/// `from` is `default_days` before `to`.
pub fn date_range(
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    today: NaiveDate,
    default_days: i64,
    max_days: i64,
) -> Result<DateRange> {
    let to = to.unwrap_or(match from {
        Some(f) => (f + Duration::days(default_days - 1)).min(today.max(f)),
        None => today,
    });
    let from = from.unwrap_or(to - Duration::days(default_days - 1));
    let range = DateRange::new(from, to)?;
    let span = (to - from).num_days() + 1;
    if span > max_days {
        return Err(Error::Invalid(format!(
            "date range {from}..{to} is {span} days; at most {max_days} allowed, page with smaller ranges"
        )));
    }
    Ok(range)
}

pub fn date_near(
    field: &str,
    d: NaiveDate,
    today: NaiveDate,
    back: i64,
    ahead: i64,
) -> Result<NaiveDate> {
    let lo = today - Duration::days(back);
    let hi = today + Duration::days(ahead);
    if d < lo || d > hi {
        return Err(Error::Invalid(format!(
            "{field}: {d} must be between {lo} and {hi}"
        )));
    }
    Ok(d)
}
