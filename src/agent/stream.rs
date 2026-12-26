//! The CLI's stream-json stdout, one event per line: `system`/`init`, `assistant` and
//! `result` are read, the rest ignored.

use std::time::Duration;

use crate::AgentExit;
use crate::agent::AgentOutcome;
use serde_json::Value;

#[derive(Debug, Default)]
pub struct StreamState {
    allowed: Vec<String>,
    denied_tools: Vec<String>,
    bad_lines: usize,
    pub errors: Vec<String>,
    pub result: Option<Value>,
}

impl StreamState {
    pub fn new(allowed: &[String]) -> Self {
        Self {
            allowed: allowed.to_vec(),
            ..Self::default()
        }
    }

    fn deny(&mut self, tool: &str) {
        if !tool.is_empty() && !self.denied_tools.iter().any(|t| t == tool) {
            self.denied_tools.push(tool.to_string());
        }
    }

    pub fn push_line(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            self.bad_lines += 1;
            return;
        };
        match v["type"].as_str() {
            Some("system") if v["subtype"] == "init" => {
                for s in v["mcp_servers"].as_array().into_iter().flatten() {
                    let status = s["status"].as_str().unwrap_or("unknown");
                    if status != "connected" {
                        let name = s["name"].as_str().unwrap_or("?");
                        self.errors
                            .push(format!("MCP server {name:?} status {status:?}"));
                    }
                }
            }
            Some("assistant") => {
                for block in v["message"]["content"].as_array().into_iter().flatten() {
                    if block["type"] == "tool_use" {
                        let name = block["name"].as_str().unwrap_or_default();
                        if !self.allowed.iter().any(|a| a == name) {
                            self.deny(name);
                        }
                    }
                }
            }
            Some("result") => {
                for d in v["permission_denials"].as_array().into_iter().flatten() {
                    let name = d["tool_name"].as_str().unwrap_or_default().to_string();
                    self.deny(&name);
                }
                self.result = Some(v);
            }
            _ => {}
        }
    }

    pub fn finish(
        mut self,
        timed_out: bool,
        exit_ok: Option<bool>,
        elapsed: Duration,
    ) -> AgentOutcome {
        if self.bad_lines > 0 {
            self.errors
                .push(format!("{} unparseable stdout line(s)", self.bad_lines));
        }
        let r = self.result.take().unwrap_or(Value::Null);
        let has_result = !r.is_null();
        let subtype = r["subtype"].as_str().unwrap_or_default();
        let is_error = r["is_error"].as_bool().unwrap_or(false);

        let exit = if timed_out {
            AgentExit::Timeout
        } else if !has_result {
            AgentExit::Error
        } else if subtype == "error_max_turns" {
            AgentExit::MaxTurns
        } else if subtype == "success" && !is_error {
            AgentExit::Success
        } else {
            AgentExit::Error
        };

        if timed_out {
            self.errors
                .insert(0, format!("timed out after {}s", elapsed.as_secs()));
        } else if !has_result {
            self.errors
                .insert(0, "CLI ended without a result event".into());
        } else if exit != AgentExit::Success {
            let listed: Vec<String> = r["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| e.as_str().map(String::from))
                .collect();
            if listed.is_empty() {
                self.errors.insert(0, format!("result {subtype:?}"));
            } else {
                self.errors.splice(0..0, listed);
            }
        }
        if exit_ok == Some(false) && has_result {
            self.errors.push("CLI exited with a non-zero status".into());
        }

        let final_text = r["result"].as_str().unwrap_or_default().to_string();
        let structured = match &r["structured_output"] {
            Value::Null => parse_structured(&final_text),
            v => Some(v.clone()),
        };
        let usage = &r["usage"];
        let input_tokens = usage["input_tokens"].as_u64().map(|n| {
            n + usage["cache_creation_input_tokens"].as_u64().unwrap_or(0)
                + usage["cache_read_input_tokens"].as_u64().unwrap_or(0)
        });
        let duration = r["duration_ms"]
            .as_u64()
            .map(Duration::from_millis)
            .unwrap_or(elapsed);

        AgentOutcome {
            exit,
            final_text: if exit == AgentExit::Success {
                final_text
            } else {
                String::new()
            },
            structured: if exit == AgentExit::Success {
                structured
            } else {
                None
            },
            cost_usd: r["total_cost_usd"].as_f64().unwrap_or(0.0),
            turns: r["num_turns"].as_u64().unwrap_or(0) as u32,
            duration,
            input_tokens,
            output_tokens: usage["output_tokens"].as_u64(),
            denied_tools: self.denied_tools,
            errors: self.errors,
        }
    }
}

/// JSON from the final text: the whole text, or the last ```json fenced block.
pub fn parse_structured(text: &str) -> Option<Value> {
    let t = text.trim();
    if (t.starts_with('{') || t.starts_with('['))
        && let Ok(v) = serde_json::from_str(t)
    {
        return Some(v);
    }
    let start = t.rfind("```json")? + "```json".len();
    let body = &t[start..];
    let end = body.find("```")?;
    serde_json::from_str(body[..end].trim()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(lines: &[&str]) -> AgentOutcome {
        let mut s = StreamState::new(&["mcp__example__get_document".into(), "Skill".into()]);
        for l in lines {
            s.push_line(l);
        }
        s.finish(false, Some(true), Duration::from_secs(3))
    }

    #[test]
    fn success_result() {
        let o = run(&[
            r#"{"type":"system","subtype":"init","session_id":"s1","mcp_servers":[{"name":"example","status":"connected"}]}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"mcp__example__get_document","input":{}}]},"session_id":"s1"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"{\"ok\":true}","total_cost_usd":0.12,"num_turns":3,"duration_ms":4500,"usage":{"input_tokens":10,"cache_read_input_tokens":5,"output_tokens":7},"session_id":"s1","permission_denials":[]}"#,
        ]);
        assert_eq!(o.exit, AgentExit::Success);
        assert_eq!(o.final_text, "{\"ok\":true}");
        assert_eq!(o.structured, Some(serde_json::json!({"ok": true})));
        assert_eq!(o.cost_usd, 0.12);
        assert_eq!(o.turns, 3);
        assert_eq!(o.duration, Duration::from_millis(4500));
        assert_eq!(o.input_tokens, Some(15));
        assert_eq!(o.output_tokens, Some(7));
        assert!(o.denied_tools.is_empty() && o.errors.is_empty(), "{o:?}");
    }

    #[test]
    fn denials_and_attempts_recorded_once() {
        let o = run(&[
            r#"{"type":"system","subtype":"init","mcp_servers":[{"name":"example","status":"failed"}]}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"x"},{"type":"tool_use","name":"Bash","input":{"command":"ls"}}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{}}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"done","total_cost_usd":0.01,"num_turns":2,"permission_denials":[{"tool_name":"Bash","tool_use_id":"t1","tool_input":{}}]}"#,
        ]);
        assert_eq!(o.exit, AgentExit::Success);
        assert_eq!(o.denied_tools, vec!["Bash", "Read"]);
        assert!(o.errors[0].contains("example"));
    }

    #[test]
    fn error_subtypes() {
        let o = run(&[
            r#"{"type":"result","subtype":"error_max_turns","is_error":true,"total_cost_usd":0.5,"num_turns":30}"#,
        ]);
        assert_eq!(o.exit, AgentExit::MaxTurns);
        assert_eq!(o.cost_usd, 0.5);
        assert_eq!(o.errors, vec!["result \"error_max_turns\""]);

        let o = run(&[
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["boom"],"total_cost_usd":0.2}"#,
        ]);
        assert_eq!(o.exit, AgentExit::Error);
        assert_eq!(o.errors, vec!["boom"]);

        let o =
            run(&[r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error"}"#]);
        assert_eq!(o.exit, AgentExit::Error);
        assert_eq!(o.final_text, "");
    }

    #[test]
    fn malformed_and_missing_result() {
        let o = run(&["not json", "{\"type\":", ""]);
        assert_eq!(o.exit, AgentExit::Error);
        assert_eq!(o.errors[0], "CLI ended without a result event");
        assert!(o.errors.iter().any(|e| e == "2 unparseable stdout line(s)"));
        assert_eq!(o.duration, Duration::from_secs(3));
    }

    #[test]
    fn structured_from_fence() {
        assert_eq!(
            parse_structured("Here:\n```json\n{\"a\":1}\n```\nbye"),
            Some(serde_json::json!({"a": 1}))
        );
        assert_eq!(parse_structured("Logged it."), None);
    }
}
