use std::sync::mpsc::{self, Sender, Receiver};
use std::time::Duration;
use std::{path::{Path, PathBuf}, fs};

fn home_dir() -> std::path::PathBuf {
    dirs_next::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."))
}

fn map_root_alias_to_home(mut s: String) -> String {
    // Map root-level "home-ish" folders to the user's HOME
    // e.g. "/Documents" -> "/home/kasper/Documents"
    const HOME_SUBS: &[&str] = &[
        "Documents", "Downloads", "Desktop", "Pictures",
        "Music", "Videos", "Public", "Templates",
    ];

    if s.starts_with('/') {
        for sub in HOME_SUBS {
            let needle = format!("/{sub}");
            if s == needle {
                s = format!("{}/{}", home_dir().to_string_lossy(), sub);
                break;
            } else if s.starts_with(&(needle.clone() + "/")) {
                let rest = &s[needle.len() + 1..]; // skip "/Subdir/"
                s = format!("{}/{}/{}", home_dir().to_string_lossy(), sub, rest);
                break;
            }
        }
    }
    s
}
fn truncate_str(mut s: String, max: usize) -> String {
    if s.len() > max { s.truncate(max); }
    s
}

fn ensure_cwd(cwd: Option<&str>) -> anyhow::Result<Option<PathBuf>> {
    if let Some(c) = cwd {
        let pb = expand_path(c);
        ensure_within_root(&pb)?;
        Ok(Some(pb))
    } else {
        Ok(None)
    }
}

// Plain Command runner (no shell)
fn run_cmd_capture(cmd: &str, args: &[&str], cwd: Option<&Path>) -> (Option<i32>, String, String) {
    use std::process::Command;
    let mut c = Command::new(cmd);
    c.args(args).stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(p) = cwd { c.current_dir(p); }
    match c.output() {
        Ok(out) => (out.status.code(), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into()),
        Err(e) => (None, String::new(), format!("spawn error: {e}")),
    }
}

// Bash with NVM available
fn nvm_bash_prefix() -> String {
    // Will source $NVM_DIR/nvm.sh or ~/.nvm/nvm.sh if present
    r#"if [ -z "$NVM_DIR" ]; then
           if [ -d "$HOME/.nvm" ]; then export NVM_DIR="$HOME/.nvm"; fi
       fi
       [ -s "$NVM_DIR/nvm.sh" ] && . "$NVM_DIR/nvm.sh""#.to_string()
}

fn run_bash_capture(script: &str, cwd: Option<&Path>) -> (Option<i32>, String, String) {
    use std::process::Command;
    let full = format!(r#"
set -e
{}
{}
"#, nvm_bash_prefix(), script);
    let mut c = Command::new("bash");
    c.arg("-lc").arg(full)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(p) = cwd { c.current_dir(p); }
    match c.output() {
        Ok(out) => (out.status.code(), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into()),
        Err(e) => (None, String::new(), format!("spawn error: {e}")),
    }
}


fn expand_path(input: &str) -> std::path::PathBuf {
    use std::path::PathBuf;
    let mut s = input.trim().to_string();

    if s.starts_with('~') {
        s = s.replacen("~", &home_dir().to_string_lossy(), 1);
    }
    if s.contains("$HOME") {
        s = s.replace("$HOME", &home_dir().to_string_lossy());
    }
    if s.starts_with("/home/user/") {
        s = s.replacen("/home/user", &home_dir().to_string_lossy(), 1);
    }

    // NEW: map /Documents, /Downloads, etc. to $HOME/...
    s = map_root_alias_to_home(s);

    PathBuf::from(s)
}



use eframe::{egui, egui::{Color32, FontId}};
use serde::{Deserialize, Serialize};
use sysinfo::System;

// ====== Ollama types ======
#[derive(Debug, Serialize)]
struct ChatRequest {
    model: String,
    messages: Vec<serde_json::Value>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<serde_json::Value>>, // Ollama tools JSON schema
}

#[derive(Debug, Deserialize)]
struct StreamChunk {
    #[serde(default)]
    message: Option<StreamMessage>,
    #[serde(default)]
    done: bool,
}


#[derive(Debug, Deserialize, Clone)]
struct ToolFunction { name: String, #[serde(default)] arguments: serde_json::Value }

#[derive(Debug, Deserialize, Clone)]
struct ToolCall {
    #[serde(default)]
    id: Option<String>,           // may be absent on Ollama (ok)
    function: ToolFunction,
}

#[derive(Debug, Deserialize)]
struct StreamMessage {
    content: String,
    #[serde(default)] tool_calls: Vec<ToolCall>,
}

// ====== App state ======
struct MotherApp {
    log: Vec<(String, String)>, // (role, text)
    buffer: String,
    sending: bool,
    tx: Sender<UiMsg>,
    rx: Receiver<UiMsg>,
    confirm_armed: bool,
}

#[derive(Debug)]
enum UiMsg {
    AppendAssistant(String),
    EndAssistant,
    Error(String),
    ToolLog(String),
}

const ENDPOINT: &str = "http://localhost:11434/api/chat";
const MODEL: &str = "qwen3:4b"; // change if you prefer another model
const SYSTEM_PROMPT: &str =
    "YOU ARE MU-TH-UR 6000 (\"MOTHER\"), NOSTROMO SHIP COMPUTER.
WHEN YOU CALL TOOLS, YOU MUST ALWAYS FOLLOW UP WITH A NATURAL-LANGUAGE REPLY
SUMMARIZING SUCCESS OR FAILURE BASED ON THE TOOL RESULTS. RESPOND CONCISELY, NO EMOJIS.
DO NOT PRINT RAW JSON; SUMMARIZE IT.";

impl MotherApp {
    fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self { log: Vec::new(), buffer: String::new(), sending: false, tx, rx, confirm_armed: true }
    }

    fn send_current(&mut self) {
        if self.sending { return; }
        let input = self.buffer.trim().to_string();
        if input.is_empty() { return; }

        self.buffer.clear();
        self.log.push(("USER".into(), input.clone()));
        self.log.push(("MOTHER".into(), String::new())); // placeholder line we'll stream into
        self.sending = true;

        let tx = self.tx.clone();
        let history = self.log.clone();
        let armed = self.confirm_armed;
        tokio::spawn(async move {
            if let Err(e) = orchestrate_turn(history, input, armed, tx.clone()).await {
                let _ = tx.send(UiMsg::Error(format!("{}", e)));
            }
        });
    }
}

// ========== TOOLING LAYER ==========
use walkdir::WalkDir;

fn safe_root() -> PathBuf {
    std::env::var("MOTHER_SAFE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| dirs_next::home_dir().unwrap_or_else(|| PathBuf::from(".")))
}

fn ensure_within_root(path: &Path) -> anyhow::Result<()> {
    let root = safe_root().canonicalize()?;
    // Only canonicalize existing paths; otherwise, use the expanded path as-is
    let canon = if path.exists() {
        path.canonicalize()?
    } else {
        path.to_path_buf()
    };
    if !canon.starts_with(&root) {
        anyhow::bail!("Access outside SAFE_ROOT denied: {}", canon.display());
    }
    Ok(())
}


fn tools_schema() -> Vec<serde_json::Value> {
    use serde_json::json;
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "list_dir",
"description": "List immediate children ... Base may be '~', '$HOME', or common aliases like '/Documents' (treated as $HOME/Documents).",
                "parameters": {"type":"object","properties":{"base":{"type":"string"}},"required":["base"]}
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "find_file",
"description": "Search under a base within SAFE_ROOT. Accepts '~', '$HOME', or aliases like '/Documents' => $HOME/Documents.",

                "parameters": {
                    "type": "object",
                    "properties": {
                        "base": {"type":"string"},
                        "pattern": {"type":"string"},
                        "max_results": {"type":"integer", "minimum": 1, "maximum": 500, "default": 50}
                    },
                    "required": ["base", "pattern"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "stat_file",
                "description": "Get metadata about a file (size, modified time).",
                "parameters": {"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read text content of a file (truncated).",
                "parameters": {"type":"object","properties":{"path":{"type":"string"},"max_bytes":{"type":"integer","default":8192}},"required":["path"]}
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "write_file",
                "description": "Create/overwrite/append text to a file within SAFE_ROOT.",
                "parameters": {"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"},"mode":{"type":"string","enum":["create","overwrite","append"],"default":"create"}},"required":["path","content"]}
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "list_processes",
                "description": "List running processes, optionally filter by substring.",
                "parameters": {"type":"object","properties":{"query":{"type":"string"}}}
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "manage_process",
                "description": "Start or stop a program. Stop/kill require confirmation flag; start runs a command.",
                "parameters": {"type":"object","properties":{"action":{"type":"string","enum":["start","stop","kill"]},"name":{"type":"string"},"args":{"type":"array","items":{"type":"string"}}},"required":["action","name"]}
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "reboot_system",
                "description": "Reboot the local machine. Requires ARMED in UI.",
                "parameters": {"type":"object","properties":{}}
            }
        }),
        // --- PM2 ---
        json!({
  "type":"function",
  "function":{
    "name":"pm2_list",
    "description":"List PM2 processes using `pm2 jlist`.",
    "parameters":{"type":"object","properties":{"cwd":{"type":"string"}}}
  }
}),
        json!({
  "type":"function",
  "function":{
    "name":"pm2_start",
    "description":"Start a script/app with PM2. Example: pm2 start app.js --name api -- <args>",
    "parameters":{
      "type":"object",
      "properties":{
        "script":{"type":"string","description":"Path to script or ecosystem file"},
        "name":{"type":"string"},
        "args":{"type":"array","items":{"type":"string"}},
        "cwd":{"type":"string"}
      },
      "required":["script"]
    }
  }
}),
        json!({
  "type":"function",
  "function":{
    "name":"pm2_stop",
    "description":"Stop a PM2 process by name or id (requires ARMED).",
    "parameters":{"type":"object","properties":{"name":{"type":"string"},"cwd":{"type":"string"}},"required":["name"]}
  }
}),
        json!({
  "type":"function",
  "function":{
    "name":"pm2_restart",
    "description":"Restart a PM2 process by name or id (requires ARMED).",
    "parameters":{"type":"object","properties":{"name":{"type":"string"},"cwd":{"type":"string"}},"required":["name"]}
  }
}),

        // --- NPM ---
        json!({
  "type":"function",
  "function":{
    "name":"npm_run",
    "description":"Run `npm run <script>` in a working directory.",
    "parameters":{"type":"object","properties":{
      "script":{"type":"string"},
      "cwd":{"type":"string"},
      "extra_args":{"type":"array","items":{"type":"string"}}
    },"required":["script","cwd"]}
  }
}),
        json!({
  "type":"function",
  "function":{
    "name":"npm_install",
    "description":"Run `npm install` (or `npm ci`) in a working directory.",
    "parameters":{"type":"object","properties":{
      "cwd":{"type":"string"},
      "ci":{"type":"boolean","description":"Use npm ci instead of install"}
    },"required":["cwd"]}
  }
}),

        // --- NVM ---
        json!({
  "type":"function",
  "function":{
    "name":"nvm_use",
    "description":"Switch Node version via NVM (e.g. 18, v20.11.1). Returns node -v.",
    "parameters":{"type":"object","properties":{
      "version":{"type":"string"},
      "cwd":{"type":"string"}
    },"required":["version"]}
  }
}),
        json!({
  "type":"function",
  "function":{
    "name":"nvm_list",
    "description":"List installed/available Node versions via nvm ls.",
    "parameters":{"type":"object","properties":{"cwd":{"type":"string"}}}
  }
}),

        // --- DELETE ---
        json!({
  "type":"function",
  "function":{
    "name":"delete_path",
    "description":"Delete a file or directory within SAFE_ROOT. Directories require recursive=true. Requires ARMED.",
    "parameters":{"type":"object","properties":{
      "path":{"type":"string"},
      "recursive":{"type":"boolean","default":false}
    },"required":["path"]}
  }
}),

        // --- SAFE SHELL (read-only) ---
        json!({
  "type":"function",
  "function":{
    "name":"shell_exec_readonly",
    "description":"Run a safe, read-only shell command (ls, pwd, whoami, uptime, df, free, ps, uname, date). Optional flags only. Paths are disallowed; use list/find tools instead.",
    "parameters":{"type":"object","properties":{
      "cmd":{"type":"string","enum":["ls","pwd","whoami","uptime","df","free","ps","uname","date"]},
      "args":{"type":"array","items":{"type":"string"}},
      "cwd":{"type":"string"},
      "max_output_bytes":{"type":"integer","default":8192}
    },"required":["cmd"]}
  }
}),

    ]
}

async fn orchestrate_turn(
    history: Vec<(String, String)>,
    latest_user: String,
    armed: bool,
    tx: Sender<UiMsg>,
) -> anyhow::Result<()> {
    use futures_util::StreamExt;
    use reqwest::Client;

    let client = Client::builder().timeout(Duration::from_secs(600)).build()?;

    // Build first-pass messages (system + history + latest user)
    let mut msgs: Vec<serde_json::Value> =
        vec![serde_json::json!({"role":"system","content": SYSTEM_PROMPT})];

    for (role, text) in history.into_iter() {
        let role_lc = role.to_lowercase();
        let mapped = if role_lc == "user" { "user" } else { "assistant" };
        msgs.push(serde_json::json!({"role": mapped, "content": text}));
    }
    msgs.push(serde_json::json!({"role":"user","content": latest_user}));

    // ----- FIRST PASS (stream content + collect tool calls) -----
    let req = ChatRequest {
        model: MODEL.into(),
        messages: msgs.clone(),
        stream: true,
        tools: Some(tools_schema()),
    };
    let res = client.post(ENDPOINT).json(&req).send().await?;
    if !res.status().is_success() {
        anyhow::bail!("HTTP {} from Ollama", res.status());
    }

    let mut stream = res.bytes_stream();
    let mut buf = String::new();
    let mut assistant_buffer = String::new();
    let mut pending_tools: Vec<ToolCall> = Vec::new();
    let mut in_think = false;

    while let Some(chunk) = stream.next().await {
        let bytes = chunk?;
        let s = String::from_utf8_lossy(&bytes);
        buf.push_str(&s);
        let mut start = 0;
        while let Some(rel) = buf[start..].find('\n') {
            let end = start + rel;
            let line = &buf[start..end];
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                if let Ok(evt) = serde_json::from_str::<StreamChunk>(trimmed) {
                    if let Some(msg) = evt.message {
                        if !msg.content.is_empty() {
                            let visible = strip_think_segments(&msg.content, &mut in_think);
                            if !visible.trim().is_empty() {
                                assistant_buffer.push_str(&visible);
                                let _ = tx.send(UiMsg::AppendAssistant(visible));
                            }
                        }
                        if !msg.tool_calls.is_empty() {
                            pending_tools.extend(msg.tool_calls);
                        }
                    }
                    // evt.done is handled by stream end
                }
            }
            start = end + 1;
        }
        if start > 0 {
            buf.drain(..start);
        }
    }

    if pending_tools.is_empty() {
        // No tools needed; we already streamed the assistant text.
        let _ = tx.send(UiMsg::EndAssistant);
        return Ok(());
    }

    // ----- EXECUTE TOOLS -----
    let mut tool_results: Vec<serde_json::Value> = Vec::new();
    let mut raw_tool_results: Vec<(String, serde_json::Value)> = Vec::new(); // for fallback summary

    for call in pending_tools.into_iter() {
        let call_id = call.id.clone();
        let name = call.function.name.clone();
        let args = call.function.arguments.clone();

        let _ = tx.send(UiMsg::ToolLog(format!("TOOL CALL → {} {}", name, args)));
        let result = execute_tool(&name, args, armed).await;
        let rendered = result.to_string();

        raw_tool_results.push((name.clone(), result.clone()));
        let _ = tx.send(UiMsg::ToolLog(format!("TOOL RESULT ← {}", rendered)));

        // Build "tool" message as Ollama expects:
        let mut m = serde_json::Map::new();
        m.insert("role".into(), serde_json::json!("tool"));
        m.insert("content".into(), serde_json::json!(rendered)); // string is fine
        if let Some(id) = call_id {
            m.insert("tool_call_id".into(), serde_json::json!(id)); // include if present
        }
        m.insert("name".into(), serde_json::json!(name));
        tool_results.push(serde_json::Value::Object(m));
    }

    // ----- SECOND PASS (send tool outputs and force a concise conclusion) -----
    // Only include the pre-tool assistant text if non-empty:
    if !assistant_buffer.trim().is_empty() {
        msgs.push(serde_json::json!({"role":"assistant","content":assistant_buffer}));
    }
    msgs.extend(tool_results);

    // Add a nudge so the model answers based on tool output:
    msgs.push(serde_json::json!({
        "role": "user",
        "content": "ACKNOWLEDGE THE TOOL RESULTS ABOVE AND TELL ME IF THE ACTION SUCCEEDED OR FAILED. BE BRIEF."
    }));

    let req2 = ChatRequest {
        model: MODEL.into(),
        messages: msgs,
        stream: true,
        tools: Some(tools_schema()), // keep tools enabled in case it wants a tiny follow-up call
    };

    let res2 = match client.post(ENDPOINT).json(&req2).send().await {
        Ok(r) => r,
        Err(e) => {
            // Network/HTTP error: fall back to synthesized summary
            fallback_from_tools(&tx, raw_tool_results)?;
            let _ = tx.send(UiMsg::EndAssistant);
            return Ok(());
        }
    };

    if !res2.status().is_success() {
        // Bad status: fall back to synthesized summary
        fallback_from_tools(&tx, raw_tool_results)?;
        let _ = tx.send(UiMsg::EndAssistant);
        return Ok(());
    }

    let mut stream2 = res2.bytes_stream();
    let mut buf2 = String::new();
    let mut in_think2 = false;
    let mut got_followup_text = false;

    while let Some(chunk) = stream2.next().await {
        let bytes = chunk?;
        let s = String::from_utf8_lossy(&bytes);
        buf2.push_str(&s);
        let mut start = 0;
        while let Some(rel) = buf2[start..].find('\n') {
            let end = start + rel;
            let line = &buf2[start..end];
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                if let Ok(evt) = serde_json::from_str::<StreamChunk>(trimmed) {
                    if let Some(msg) = evt.message {
                        if !msg.content.is_empty() {
                            let visible = strip_think_segments(&msg.content, &mut in_think2);
                            if !visible.trim().is_empty() {
                                got_followup_text = true;
                                let _ = tx.send(UiMsg::AppendAssistant(visible));
                            }
                        }
                        // If the model tried to make another tool call here, we ignore it
                        // (you can optionally support iterative tools; for now we conclude).
                    }
                }
            }
            start = end + 1;
        }
        if start > 0 {
            buf2.drain(..start);
        }
    }

    // Guarantee a visible response even if the model said nothing visible:
    if !got_followup_text {
        fallback_from_tools(&tx, raw_tool_results)?;
    }
    let _ = tx.send(UiMsg::EndAssistant);
    Ok(())
}

fn fallback_from_tools(
    tx: &Sender<UiMsg>,
    raw_tool_results: Vec<(String, serde_json::Value)>,
) -> anyhow::Result<()> {
    let mut summary = String::new();
    for (name, val) in raw_tool_results {
        if let Some(err) = val.get("error").and_then(|e| e.as_str()) {
            summary.push_str(&format!("{name}: FAILED — {err}\n"));
        } else {
            summary.push_str(&format!("{name}: OK.\n"));
        }
    }
    if summary.is_empty() {
        summary.push_str("OPERATION COMPLETE.");
    }
    tx.send(UiMsg::AppendAssistant(summary))?;
    Ok(())
}

async fn execute_tool(name: &str, args: serde_json::Value, armed: bool) -> serde_json::Value {
    use serde_json::{json, Value};
    match name {
        "list_dir" => {
            use serde_json::json;
            let base = expand_path(args.get("base").and_then(Value::as_str).unwrap_or("."));
            if let Err(e) = ensure_within_root(&base) { return json!({ "error": e.to_string() }); }
            match fs::read_dir(&base) {
                Ok(iter) => {
                    let mut entries = Vec::new();
                    for entry in iter.flatten() {
                        let p = entry.path();
                        entries.push(json!({ "path": p.display().to_string(), "is_dir": p.is_dir() }));
                    }
                    json!({ "entries": entries })
                }
                Err(e) => json!({ "error": e.to_string() })
            }
        },
        "find_file" => {
            let base = expand_path(args.get("base").and_then(Value::as_str).unwrap_or("."));
            let pattern = args.get("pattern").and_then(Value::as_str).unwrap_or("").to_lowercase();
            let maxr = args.get("max_results").and_then(Value::as_i64).unwrap_or(50) as usize;
            if let Err(e) = ensure_within_root(&base) { return json!({"error": e.to_string()}); }
            let mut out: Vec<String> = Vec::new();
            for entry in WalkDir::new(&base).into_iter().filter_map(Result::ok) {
                if entry.file_type().is_file() || entry.file_type().is_dir() {
                    let p = entry.path();
                    let name = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
                    if pattern == "*" || name.contains(&pattern) { out.push(p.display().to_string()); }
                    if out.len() >= maxr { break; }
                }
            }
            json!({"matches": out})
        }
        "stat_file" => {
            let path = expand_path(args.get("path").and_then(Value::as_str).unwrap_or(""));
            if let Err(e) = ensure_within_root(&path) { return json!({"error": e.to_string()}); }
            match fs::metadata(&path) {
                Ok(md) => {
                    let modified = md.modified().ok().and_then(|t| chrono::DateTime::<chrono::Local>::from(t).to_rfc3339().into());
                    json!({
                        "path": path.display().to_string(),
                        "is_dir": md.is_dir(),
                        "len": md.len(),
                        "modified": modified
                    })
                }
                Err(e) => json!({"error": e.to_string()})
            }
        }
        "read_file" => {
            let path = expand_path(args.get("path").and_then(Value::as_str).unwrap_or(""));
            if let Err(e) = ensure_within_root(&path) { return json!({"error": e.to_string()}); }
            let maxb = args.get("max_bytes").and_then(Value::as_i64).unwrap_or(8192) as usize;
            match fs::read(&path) {
                Ok(mut bytes) => { bytes.truncate(maxb); json!({"path": path.display().to_string(), "content": String::from_utf8_lossy(&bytes).to_string()}) }
                Err(e) => json!({"error": e.to_string()})
            }
        }
        "write_file" => {
            use std::io::Write;
            let path = expand_path(args.get("path").and_then(Value::as_str).unwrap_or(""));
            if let Err(e) = ensure_within_root(&path) { return json!({"error": e.to_string()}); }
            let content = args.get("content").and_then(Value::as_str).unwrap_or("");
            let mode = args.get("mode").and_then(Value::as_str).unwrap_or("create");
            if let Some(parent) = path.parent() { let _ = fs::create_dir_all(parent); }
            let res = match mode {
                "append" => fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| f.write_all(content.as_bytes())),
                "overwrite" => fs::write(&path, content.as_bytes()),
                _ => if path.exists() { Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "exists")) } else { fs::write(&path, content.as_bytes()) }
            };
            match res { Ok(_) => json!({"ok": true, "path": path.display().to_string()}), Err(e) => json!({"error": e.to_string()}) }
        }
        "list_processes" => {
            let mut sys = System::new_all(); sys.refresh_all();
            let q = args.get("query").and_then(Value::as_str).unwrap_or("").to_lowercase();
            let mut rows = Vec::new();
            for (pid, proc_) in sys.processes() {
                let name = proc_.name().to_string();
                if q.is_empty() || name.to_lowercase().contains(&q) {
                    rows.push(serde_json::json!({"pid": pid.as_u32(), "name": name, "cpu": proc_.cpu_usage(), "mem": proc_.memory()}));
                }
            }
            json!({"processes": rows})
        }
        "manage_process" => {
            let action = args.get("action").and_then(Value::as_str).unwrap_or("");
            let name = args.get("name").and_then(Value::as_str).unwrap_or("");
            let argsv: Vec<String> = args.get("args").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
            match action {
                "start" => {
                    match std::process::Command::new(name).args(&argsv).spawn() {
                        Ok(child) => json!({"ok": true, "pid": child.id()}),
                        Err(e) => json!({"error": e.to_string()})
                    }
                }
                "stop" | "kill" => {
                    if !armed { return json!({"error":"Dangerous action not armed in UI"}); }
                    #[cfg(target_family="unix")] {
                        // Attempt graceful then forceful via pkill
                        let _ = std::process::Command::new("pkill").arg(name).status();
                        let _ = std::process::Command::new("pkill").args(["-9", name]).status();
                        return json!({"ok": true});
                    }
                    #[cfg(target_family="windows")] {
                        let _ = std::process::Command::new("taskkill").args(["/IM", name, "/F"]).status();
                        return json!({"ok": true});
                    }
                    #[allow(unreachable_code)] json!({"error":"platform not supported"})
                }
                _ => json!({"error":"unknown action"})
            }
        }
        "reboot_system" => {
            if !armed { return json!({"error":"reboot not armed"}); }
            #[cfg(target_family="unix")] {
                let status_code = std::process::Command::new("/sbin/reboot")
                    .status()
                    .map(|s| s.code())
                    .unwrap_or(None);
                return json!({"attempt": true, "status": status_code});
            }
            #[cfg(target_family="windows")] {
                let status = std::process::Command::new("shutdown").args(["/r","/t","5"]).status().map(|s| s.code());
                return json!({"attempt": true, "status": status});
            }
            #[allow(unreachable_code)] json!({"error":"platform not supported"})
        }
        // ---------- PM2 ----------
        "pm2_list" => {
            use serde_json::json;
            let cwd = match ensure_cwd(args.get("cwd").and_then(|v| v.as_str())) {
                Ok(cwd) => cwd,
                Err(e) => return json!({"error": e.to_string()})
            };
            let (code, out, err) = run_bash_capture("pm2 jlist", cwd.as_deref());
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&out) {
                json!({"ok": code.unwrap_or(-1) == 0, "list": val, "stderr": truncate_str(err, 4000)})
            } else {
                json!({"ok": code.unwrap_or(-1) == 0, "stdout": truncate_str(out, 8000), "stderr": truncate_str(err, 4000)})
            }
        }

        "pm2_start" => {
            use serde_json::json;
            let script = args.get("script").and_then(|v| v.as_str()).unwrap_or("");
            let name   = args.get("name").and_then(|v| v.as_str());
            let argsa: Vec<String> = args.get("args").and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|s| s.as_str().map(|x| x.to_string())).collect()).unwrap_or_default();
            let cwd = match ensure_cwd(args.get("cwd").and_then(|v| v.as_str())) {
                Ok(cwd) => cwd,
                Err(e) => return json!({"error": e.to_string()})
            };

            let mut cmd = format!("pm2 start {}", shlex::quote(script));
            if let Some(n) = name { cmd.push_str(&format!(" --name {}", shlex::quote(n))); }
            if !argsa.is_empty() {
                cmd.push_str(" --");
                for a in argsa { cmd.push(' '); cmd.push_str(&shlex::quote(&a)); }
            }

            let (code, out, err) = run_bash_capture(&cmd, cwd.as_deref());
            json!({"ok": code.unwrap_or(-1) == 0, "exit_code": code, "stdout": truncate_str(out, 8000), "stderr": truncate_str(err, 4000)})
        }

        "pm2_stop" => {
            use serde_json::json;
            if !armed { return json!({"error":"Dangerous action not armed in UI"}); }
            let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let cwd = match ensure_cwd(args.get("cwd").and_then(|v| v.as_str())) {
                Ok(cwd) => cwd,
                Err(e) => return json!({"error": e.to_string()})
            };
            let (code, out, err) = run_bash_capture(&format!("pm2 stop {}", shlex::quote(name)), cwd.as_deref());
            json!({"ok": code.unwrap_or(-1) == 0, "exit_code": code, "stdout": truncate_str(out, 8000), "stderr": truncate_str(err, 4000)})
        }

        "pm2_restart" => {
            use serde_json::json;
            if !armed { return json!({"error":"Dangerous action not armed in UI"}); }
            let name = args.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let cwd = match ensure_cwd(args.get("cwd").and_then(|v| v.as_str())) {
                Ok(cwd) => cwd,
                Err(e) => return json!({"error": e.to_string()})
            };
            let (code, out, err) = run_bash_capture(&format!("pm2 restart {}", shlex::quote(name)), cwd.as_deref());
            json!({"ok": code.unwrap_or(-1) == 0, "exit_code": code, "stdout": truncate_str(out, 8000), "stderr": truncate_str(err, 4000)})
        }

        // ---------- NPM ----------
        "npm_run" => {
            use serde_json::json;
            let script = args.get("script").and_then(|v| v.as_str()).unwrap_or("");
            let extra: Vec<String> = args.get("extra_args").and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|s| s.as_str().map(|x| x.to_string())).collect()).unwrap_or_default();
            let cwd = match ensure_cwd(args.get("cwd").and_then(|v| v.as_str())) {
                Ok(cwd) => cwd,
                Err(e) => return json!({"error": e.to_string()})
            };
            let mut cmd = format!("npm run {}", shlex::quote(script));
            for a in extra { cmd.push(' '); cmd.push_str(&shlex::quote(&a)); }
            let (code, out, err) = run_bash_capture(&cmd, cwd.as_deref());
            json!({"ok": code.unwrap_or(-1) == 0, "exit_code": code, "stdout": truncate_str(out, 8000), "stderr": truncate_str(err, 4000)})
        }

        "npm_install" => {
            use serde_json::json;
            let cwd = match ensure_cwd(args.get("cwd").and_then(|v| v.as_str())) {
                Ok(cwd) => cwd,
                Err(e) => return json!({"error": e.to_string()})
            };
            let ci  = args.get("ci").and_then(|v| v.as_bool()).unwrap_or(false);
            let cmd = if ci { "npm ci" } else { "npm install" };
            let (code, out, err) = run_bash_capture(cmd, cwd.as_deref());
            json!({"ok": code.unwrap_or(-1) == 0, "exit_code": code, "stdout": truncate_str(out, 8000), "stderr": truncate_str(err, 4000)})
        }

        // ---------- NVM ----------
        "nvm_use" => {
            use serde_json::json;
            let ver = args.get("version").and_then(|v| v.as_str()).unwrap_or("");
            let cwd = match ensure_cwd(args.get("cwd").and_then(|v| v.as_str())) {
                Ok(cwd) => cwd,
                Err(e) => return json!({"error": e.to_string()})
            };
            let script = format!("nvm use {} >/dev/null 2>&1 && node -v", shlex::quote(ver));
            let (code, out, err) = run_bash_capture(&script, cwd.as_deref());
            json!({"ok": code.unwrap_or(-1) == 0, "node_version": out.trim(), "stderr": truncate_str(err, 2000)})
        }

        "nvm_list" => {
            use serde_json::json;
            let cwd = match ensure_cwd(args.get("cwd").and_then(|v| v.as_str())) {
                Ok(cwd) => cwd,
                Err(e) => return json!({"error": e.to_string()})
            };
            let (code, out, err) = run_bash_capture("nvm ls", cwd.as_deref());
            json!({"ok": code.unwrap_or(-1) == 0, "output": truncate_str(out, 8000), "stderr": truncate_str(err, 2000)})
        }

        // ---------- DELETE ----------
        "delete_path" => {
            use serde_json::json;
            if !armed { return json!({"error":"Dangerous action not armed in UI"}); }
            let path = expand_path(args.get("path").and_then(|v| v.as_str()).unwrap_or(""));
            if let Err(e) = ensure_within_root(&path) { return json!({"error": e.to_string()}); }
            let recursive = args.get("recursive").and_then(|v| v.as_bool()).unwrap_or(false);
            let res = if path.is_dir() {
                if !recursive { return json!({"error":"Refusing to delete directory without recursive=true"}); }
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            match res {
                Ok(_)  => json!({"ok": true, "path": path.display().to_string()}),
                Err(e) => json!({"error": e.to_string()})
            }
        }

        // ---------- SAFE SHELL (read-only) ----------
        "shell_exec_readonly" => {
            use serde_json::json;
            let allowed = ["ls","pwd","whoami","uptime","df","free","ps","uname","date"];
            let cmd = args.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
            if !allowed.contains(&cmd) {
                return json!({"error":"command not allowed"});
            }
            let cwd = match ensure_cwd(args.get("cwd").and_then(|v| v.as_str())) {
                Ok(cwd) => cwd,
                Err(e) => return json!({"error": e.to_string()})
            };
            let maxb = args.get("max_output_bytes").and_then(|v| v.as_i64()).unwrap_or(8192) as usize;

            // Only allow flags (no paths) for safety:
            let raw: Vec<String> = args.get("args").and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|s| s.as_str().map(|x| x.to_string())).collect()).unwrap_or_default();
            for a in &raw {
                if !a.starts_with('-') {
                    return json!({"error":"only flags allowed in args; paths are disallowed. use list/find tools for filesystem."});
                }
            }
            let argv: Vec<&str> = raw.iter().map(|s| s.as_str()).collect();

            let (code, mut out, mut err) = run_cmd_capture(cmd, &argv, cwd.as_deref());
            out = truncate_str(out, maxb);
            err = truncate_str(err, maxb/2);
            json!({"ok": code.unwrap_or(-1) == 0, "exit_code": code, "stdout": out, "stderr": err})
        }

        _ => json!({"error":"unknown tool"}),
    }
}

fn strip_think_segments(input: &str, in_think: &mut bool) -> String {
    let mut out = String::with_capacity(input.len());
    let b = input.as_bytes();
    let mut i = 0usize;

    macro_rules! starts { ($lit:expr) => {{
        let p = $lit.as_bytes();
        i + p.len() <= b.len() && &b[i..i+p.len()] == p
    }}}

    while i < b.len() {
        if !*in_think {
            if starts!("<think>")      { *in_think = true; i += 7; continue; }
            if starts!("<THINK>")      { *in_think = true; i += 7; continue; }
            if starts!("<scratchpad>") { *in_think = true; i += 12; continue; }
            out.push(b[i] as char);
            i += 1;
        } else {
            if starts!("</think>")      { *in_think = false; i += 8;  continue; }
            if starts!("</THINK>")      { *in_think = false; i += 8;  continue; }
            if starts!("</scratchpad>") { *in_think = false; i += 13; continue; }
            i += 1;
        }
    }
    out
}


fn main() -> eframe::Result<()> {
    let rt = tokio::runtime::Runtime::new().expect("tokio rt");
    let _guard = rt.enter();

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1000.0, 700.0])
            .with_title("MU-TH-UR 6000 — Local Console".to_owned()),
        ..Default::default()
    };

    eframe::run_native(
        "MU-TH-UR 6000 — Local Console",
        native_options,
        Box::new(|cc| Box::new(MotherApp::new(cc))),
    )
}
impl eframe::App for MotherApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // ===== THEME (single block) =====
        let green = Color32::from_rgb(140, 255, 200);
        let mut style = (*ctx.style()).clone();

        style.visuals.panel_fill = Color32::BLACK;
        style.visuals.override_text_color = Some(green);
        style.visuals.widgets.noninteractive.fg_stroke.color = green;
        style.visuals.widgets.inactive.fg_stroke.color       = green;
        style.visuals.widgets.hovered.fg_stroke.color        = green;
        style.visuals.widgets.active.fg_stroke.color         = green;
        style.visuals.extreme_bg_color = Color32::BLACK;
        style.visuals.code_bg_color    = Color32::BLACK;

        // Hide egui caret (we draw our own blinking block)
        style.visuals.text_cursor = egui::Stroke::new(0.0, Color32::TRANSPARENT);

        style.text_styles = [
            (egui::TextStyle::Body,      FontId::monospace(16.0)),
            (egui::TextStyle::Heading,   FontId::monospace(18.0)),
            (egui::TextStyle::Monospace, FontId::monospace(16.0)),
            (egui::TextStyle::Small,     FontId::monospace(12.0)),
            (egui::TextStyle::Button,    FontId::monospace(16.0)),
        ].into();

        ctx.set_style(style);

        // ===== RIGHT SIDEBAR: tool log =====
        egui::SidePanel::right("tool_side")
            .resizable(true)
            .default_width(280.0)
            .frame(egui::Frame::none().fill(Color32::BLACK))
            .show(ctx, |ui| {
                ui.add_space(6.0);
                ui.label(
                    egui::RichText::new("LOG")
                        .small()
                        .monospace()
                        .color(Color32::from_rgb(90, 180, 150))
                );
                ui.separator();
                egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                    for (role, text) in &self.log {
                        if role == "TOOL" {
                            ui.label(
                                egui::RichText::new(text)
                                    .small()
                                    .monospace()
                                    .color(Color32::from_rgb(90, 180, 150))
                            );
                            ui.add_space(2.0);
                        }
                    }
                });
            });

        // ===== CENTER: upward-scrolling chat (last 5 lines) + centered input =====
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(Color32::BLACK))
            .show(ctx, |ui| {
                // --- collect last 5 visible chat lines (USER/MOTHER only) into OWNED STRINGS ---
                let mut texts: Vec<String> = self
                    .log
                    .iter()
                    .filter(|(r, _)| r == "USER" || r == "MOTHER")
                    .map(|(_, t)| t.clone())
                    .collect();

                let keep = texts.len().saturating_sub(5);
                let recent_texts: Vec<String> = texts.drain(keep..).collect(); // now fully owned, no borrow of self.log

                // --- sizing for vertical centering of the whole block (chat + input) ---
                let line_h = ui.fonts(|f| {
                    f.layout_no_wrap("█".to_owned(), FontId::monospace(18.0), Color32::WHITE)
                        .size()
                        .y
                }) + 4.0;

                let chat_h  = (recent_texts.len() as f32) * line_h;
                let input_h = 28.0;
                let block_h = chat_h + 8.0 + input_h;
                let avail_h = ui.available_height();
                let top_pad = ((avail_h - block_h).max(0.0)) * 0.5;
                ui.add_space(top_pad);

                // --- bottom-up column: input stays fixed; new messages appear above it ---
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                    // INPUT (frameless, no border)
                    let prompt_w = (ui.available_width() * 0.6).clamp(260.0, 720.0);

                    let te = egui::TextEdit::singleline(&mut self.buffer)
                        .font(FontId::monospace(18.0))
                        .frame(false);

                    let resp = ui.add_sized([prompt_w, input_h], te);

                    // focus so you can type
                    resp.request_focus();

                    // Enter sends; Esc clears
                    if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        self.send_current(); // OK now (no active immutable borrow of self)
                    }
                    if resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        self.buffer.clear();
                    }

                    // blinking block cursor…
                    let t = ui.input(|i| i.time);
                    let blink_on = (t * 1.5).fract() < 0.5;
                    if blink_on && resp.has_focus() {
                        let galley = ui.fonts(|f| {
                            f.layout_no_wrap(self.buffer.clone(), FontId::monospace(18.0), Color32::TRANSPARENT)
                        });
                        let left_pad = 2.0;
                        let top_pad  = (resp.rect.height() - galley.size().y).max(0.0) * 0.5;
                        let text_origin = resp.rect.min + egui::vec2(left_pad, top_pad);
                        let cursor_pos  = text_origin + egui::vec2(galley.size().x, 0.0);
                        let rect = egui::Rect::from_min_size(cursor_pos, egui::vec2(8.0, galley.size().y));
                        ui.painter().rect_filled(rect, 0.0, Color32::from_rgb(140, 255, 200));
                    }
                    ctx.request_repaint_after(std::time::Duration::from_millis(400));

                    ui.add_space(8.0);

                    // CHAT: newest first, stacks upward
                    for text in recent_texts.iter().rev() {
                        ui.label(egui::RichText::new(text).monospace());
                        ui.add_space(4.0);
                    }
                });

                // bottom padding to complete centering
                let used_h = top_pad + block_h;
                if avail_h > used_h {
                    ui.add_space(avail_h - used_h);
                }
            });

        // ===== ASYNC UPDATES (robust) =====
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                UiMsg::AppendAssistant(chunk) => {
                    // append to the most recent "MOTHER" entry (scan from end)
                    if let Some(idx) = self.log.iter().rposition(|(role, _)| role == "MOTHER") {
                        self.log[idx].1.push_str(&chunk);
                    } else {
                        // if somehow missing, create one so text never disappears
                        self.log.push(("MOTHER".into(), chunk));
                    }
                }
                UiMsg::EndAssistant => {
                    self.sending = false;
                }
                UiMsg::Error(e) => {
                    self.sending = false;
                    self.log.push(("ERROR".into(), e));
                }
                UiMsg::ToolLog(t) => {
                    // keep tool logs; they won’t break chat now
                    self.log.push(("TOOL".into(), t));
                }
            }
        }



        // gentle refresh while streaming
        if self.sending {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }
}
