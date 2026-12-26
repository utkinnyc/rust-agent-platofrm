//! Bounded summaries of tool arguments for the audit log.

use serde_json::{Map, Value};

const MAX_STR: usize = 80;
const MAX_ITEMS: usize = 3;
const MAX_KEYS: usize = 20;
const MAX_DEPTH: usize = 3;

pub(crate) fn summarize_args(v: &Value) -> Value {
    summarize(v, 0)
}

fn summarize(v: &Value, depth: usize) -> Value {
    match v {
        Value::String(s) if s.chars().count() > MAX_STR => {
            Value::String(format!("{}…", s.chars().take(MAX_STR).collect::<String>()))
        }
        Value::Array(a) if depth >= MAX_DEPTH => Value::String(format!("[{} items]", a.len())),
        Value::Object(o) if depth >= MAX_DEPTH => Value::String(format!("{{{} keys}}", o.len())),
        Value::Array(a) => {
            let mut out: Vec<Value> = a
                .iter()
                .take(MAX_ITEMS)
                .map(|x| summarize(x, depth + 1))
                .collect();
            if a.len() > MAX_ITEMS {
                out.push(Value::String(format!("…(+{} more)", a.len() - MAX_ITEMS)));
            }
            Value::Array(out)
        }
        Value::Object(o) => {
            let mut out: Map<String, Value> = o
                .iter()
                .take(MAX_KEYS)
                .map(|(k, x)| (truncate(k, 40), summarize(x, depth + 1)))
                .collect();
            if o.len() > MAX_KEYS {
                out.insert("…".into(), Value::from(o.len() - MAX_KEYS));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shortens_long_args() {
        let long = "x".repeat(500);
        let v = json!({"card": long, "entries": [1, 2, 3, 4, 5], "a": {"b": {"c": {"d": 1}}}});
        let s = summarize_args(&v);
        assert_eq!(s["card"].as_str().unwrap().chars().count(), 81);
        assert_eq!(s["entries"], json!([1, 2, 3, "…(+2 more)"]));
        assert_eq!(s["a"]["b"]["c"], json!("{1 keys}"));
    }
}
