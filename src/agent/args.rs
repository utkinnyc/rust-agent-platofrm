use crate::agent::{AgentRequest, McpEndpoint};
use crate::{Error, Result};
use serde_json::json;

// `Skill` only loads the plugin's skills: no file, shell or web access.
const SAFE_BUILTIN_TOOLS: &[&str] = &["Skill"];

/// Allowed built-ins also go into `--tools`, so this is what keeps `Bash` and co. out.
pub fn validate_allowed_tools(requested: &[String], server: &str) -> Result<Vec<String>> {
    let prefix = format!("mcp__{server}__");
    let mut out: Vec<String> = Vec::new();
    for name in requested {
        let name = name.trim();
        let ok = match name.strip_prefix(&prefix) {
            Some(tool) => {
                !tool.is_empty() && tool.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            }
            None => SAFE_BUILTIN_TOOLS.contains(&name),
        };
        if !ok {
            return Err(Error::Agent(format!(
                "tool {name:?} may not be allowlisted for the agent"
            )));
        }
        if !out.iter().any(|t| t == name) {
            out.push(name.to_string());
        }
    }
    Ok(out)
}

/// Holds the token: write it to a 0600 file, never to argv or logs.
pub fn mcp_config_json(mcp: &McpEndpoint, server: &str) -> serde_json::Value {
    json!({
        "mcpServers": {
            server: {
                "type": "http",
                "url": mcp.url,
                "headers": { "Authorization": format!("Bearer {}", mcp.token) },
            }
        }
    })
}

pub fn system_prompt(base: &str, req: &AgentRequest) -> String {
    match req.system_prompt_append.as_deref().map(str::trim) {
        Some(extra) if !extra.is_empty() => format!("{base}\n\n{extra}"),
        _ => base.to_string(),
    }
}

/// `allowed` must come from [`validate_allowed_tools`].
pub fn build_args(
    req: &AgentRequest,
    allowed: &[String],
    mcp_config_path: &str,
    plugin_dir: Option<&str>,
    base_prompt: &str,
) -> Vec<String> {
    let builtins: Vec<&str> = allowed
        .iter()
        .map(String::as_str)
        .filter(|t| !t.starts_with("mcp__"))
        .collect();
    let mut a: Vec<String> = Vec::new();
    let mut push = |xs: &[&str]| a.extend(xs.iter().map(|s| s.to_string()));

    // stream-json output needs --verbose in print mode.
    push(&["--print", "--verbose"]);
    push(&[
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
    ]);
    push(&["--model", &req.model]);
    push(&["--max-turns", &req.max_turns.to_string()]);
    // No user/project settings or hooks, no code-running tools.
    push(&["--restricted"]);
    // Ignore every other MCP source.
    push(&["--strict-mcp-config", "--mcp-config", mcp_config_path]);
    if let Some(dir) = plugin_dir {
        push(&["--plugin-dir", dir]);
    }
    // Built-ins loaded at all: only the allowed safe ones ("" = none).
    push(&["--tools", &builtins.join(",")]);
    push(&["--allowedTools", &allowed.join(",")]);
    // Anything not pre-approved is denied; nobody is asked.
    push(&[
        "--permission-mode",
        "dontAsk",
        "--permission-prompts",
        "none",
    ]);
    push(&["--no-session-persistence"]);
    push(&["--append-system-prompt", &system_prompt(base_prompt, req)]);
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{JobId, UserId};
    use std::time::Duration;

    fn req() -> AgentRequest {
        AgentRequest {
            job_id: JobId::new(),
            user_id: UserId::new(),
            prompt: "hi".into(),
            images: vec![],
            system_prompt_append: Some("Job: summarize this document.".into()),
            allowed_tools: vec![],
            mcp: McpEndpoint {
                url: "http://127.0.0.1:8788/mcp".into(),
                token: "secret-token".into(),
            },
            max_turns: 7,
            timeout: Duration::from_secs(5),
            model: "sonnet".into(),
        }
    }

    #[test]
    fn allowlist_rejects_anything_dangerous() {
        for bad in [
            "Bash",
            "Read",
            "WebFetch",
            "Agent",
            "mcp__example__*",
            "mcp__example__",
            "mcp__other__list_documents",
            "mcp__examplex__get_document",
            "Bash(ls)",
        ] {
            assert!(
                validate_allowed_tools(&[bad.to_string()], "example").is_err(),
                "{bad} accepted"
            );
        }
        let ok = validate_allowed_tools(
            &[
                "mcp__example__get_document".into(),
                "Skill".into(),
                "mcp__example__get_document".into(),
            ],
            "example",
        )
        .unwrap();
        assert_eq!(ok, vec!["mcp__example__get_document", "Skill"]);
    }

    #[test]
    fn exact_argv() {
        let mut r = req();
        r.allowed_tools = vec!["mcp__example__get_document".into(), "Skill".into()];
        let allowed = validate_allowed_tools(&r.allowed_tools, "example").unwrap();
        let args = build_args(
            &r,
            &allowed,
            "/tmp/x/mcp.json",
            Some("/opt/example-plugin"),
            "BASE",
        );
        let all_tools = allowed.join(",");
        let expected: Vec<String> = [
            "--print",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--model",
            "sonnet",
            "--max-turns",
            "7",
            "--restricted",
            "--strict-mcp-config",
            "--mcp-config",
            "/tmp/x/mcp.json",
            "--plugin-dir",
            "/opt/example-plugin",
            "--tools",
            "Skill",
            "--allowedTools",
            &all_tools,
            "--permission-mode",
            "dontAsk",
            "--permission-prompts",
            "none",
            "--no-session-persistence",
            "--append-system-prompt",
            &system_prompt("BASE", &r),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(args, expected);

        // Without Skill, no built-in tools are loaded at all.
        let only_mcp = &allowed[..1];
        let args = build_args(&r, only_mcp, "/tmp/x/mcp.json", None, "BASE");
        let i = args.iter().position(|a| a == "--tools").unwrap();
        assert_eq!(args[i + 1], "");
    }
}
