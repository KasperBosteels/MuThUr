use std::sync::mpsc::{self, Sender, Receiver};
use std::time::Duration;
use std::{path::{Path, PathBuf}, fs};

fn home_dir() -> std::path::PathBuf {
    dirs_next::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."))
}

fn map_root_alias_to_home(mut s: String) -> String {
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
                let rest = &s[needle.len() + 1..]; 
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

fn nvm_bash_prefix() -> String {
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

    s = map_root_alias_to_home(s);

    PathBuf::from(s)
}



use eframe::{egui, egui::{Color32, FontId, Rounding, Stroke, Vec2, RichText}, epaint::Rgba};
use serde::{Deserialize, Serialize};
use sysinfo::System;
use tokio::time::Instant;

#[derive(Debug, Serialize)]
struct ChatRequest {
    model: String,
    messages: Vec<serde_json::Value>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<serde_json::Value>>, 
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
    id: Option<String>,          
    function: ToolFunction,
}

#[derive(Debug, Deserialize)]
struct StreamMessage {
    content: String,
    #[serde(default)] tool_calls: Vec<ToolCall>,
}

struct MotherApp {
    log: Vec<(String, String)>,
    buffer: String,
    sending: bool,
    tx: Sender<UiMsg>,
    rx: Receiver<UiMsg>,
    dark_mode: bool,
    accent: Color32,

    last_tool_log: Option<String>,
    tool_log_time: Option<Instant>,
    tool_log_fade_duration: Duration,

    bot_fade_start_after: usize,
    bot_fade_step: f32,

    // Ollama connectivity
    ollama_checked: bool,
    ollama_online: bool,
    ollama_check_in_flight: bool,
}

#[derive(Debug)]
enum UiMsg {
    AppendAssistant(String),
    EndAssistant,
    Error(String),
    ToolLog(String),
    OllamaStatus(bool),
}

const ENDPOINT: &str = "http://localhost:11434/api/chat";
const MODEL: &str = "qwen3:4b"; 
const SYSTEM_PROMPT: &str =
    "YOU ARE MU-TH-UR 6000 (\"MOTHER\"), NOSTROMO SHIP COMPUTER.
WHEN YOU CALL TOOLS, YOU MUST ALWAYS FOLLOW UP WITH A NATURAL-LANGUAGE REPLY
SUMMARIZING SUCCESS OR FAILURE BASED ON THE TOOL RESULTS. RESPOND CONCISELY, NO EMOJIS.
DO NOT PRINT RAW JSON; SUMMARIZE IT.";



impl MotherApp {
    fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            log: Vec::new(),
            buffer: String::new(),
            sending: false,
            tx,
            rx,
            dark_mode: true,
            accent: Color32::from_gray(60),
            last_tool_log: None,
            tool_log_time: None,
            tool_log_fade_duration: Duration::from_secs(2), // faster vanish

            bot_fade_start_after: 2,
            bot_fade_step: 0.14,
            ollama_checked: false,
            ollama_online: true,
            ollama_check_in_flight: false,
        }

    }

    fn spawn_ollama_check(&mut self) {
        if self.ollama_check_in_flight { return; }
        self.ollama_check_in_flight = true;
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let url = "http://localhost:11434/api/tags";
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(2))
                .build();
            let ok = match client {
                Ok(c) => matches!(c.get(url).send().await, Ok(r) if r.status().is_success()),
                Err(_) => false,
            };
            let _ = tx.send(UiMsg::OllamaStatus(ok));
        });
    }

fn send_current(&mut self) {
        if self.sending { return; }
        let input = self.buffer.trim().to_string();
        if input.is_empty() { return; }

        self.buffer.clear();
        let is_first = !self.ollama_checked && self.log.iter().all(|(r,_)| r != "USER");
        self.log.push(("USER".into(), input.clone()));
        self.log.push(("MOTHER".into(), String::new()));
        self.sending = true;
        if is_first {
            self.spawn_ollama_check();
        }

        let tx = self.tx.clone();
        let history = self.log.clone();

        tokio::spawn(async move {
            if let Err(e) = orchestrate_turn(history, input, true, tx.clone()).await {
                let _ = tx.send(UiMsg::Error(format!("{}", e)));
            }
        });
    }
}

use walkdir::WalkDir;

fn safe_root() -> PathBuf {
    std::env::var("MOTHER_SAFE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| dirs_next::home_dir().unwrap_or_else(|| PathBuf::from(".")))
}

fn ensure_within_root(path: &Path) -> anyhow::Result<()> {
    let root = safe_root().canonicalize()?;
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

    let mut msgs: Vec<serde_json::Value> =
        vec![serde_json::json!({"role":"system","content": SYSTEM_PROMPT})];

    for (role, text) in history.into_iter() {
        let role_lc = role.to_lowercase();
        let mapped = if role_lc == "user" { "user" } else { "assistant" };
        msgs.push(serde_json::json!({"role": mapped, "content": text}));
    }
    msgs.push(serde_json::json!({"role":"user","content": latest_user}));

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
                }
            }
            start = end + 1;
        }
        if start > 0 {
            buf.drain(..start);
        }
    }

    if pending_tools.is_empty() {
        let _ = tx.send(UiMsg::EndAssistant);
        return Ok(());
    }

    let mut tool_results: Vec<serde_json::Value> = Vec::new();
    let mut raw_tool_results: Vec<(String, serde_json::Value)> = Vec::new(); 

    for call in pending_tools.into_iter() {
        let call_id = call.id.clone();
        let name = call.function.name.clone();
        let args = call.function.arguments.clone();

        let _ = tx.send(UiMsg::ToolLog(format!("TOOL CALL → {} {}", name, args)));
        let result = execute_tool(&name, args, armed).await;
        let rendered = result.to_string();

        raw_tool_results.push((name.clone(), result.clone()));
        let _ = tx.send(UiMsg::ToolLog(format!("TOOL RESULT ← {}", rendered)));

        let mut m = serde_json::Map::new();
        m.insert("role".into(), serde_json::json!("tool"));
        m.insert("content".into(), serde_json::json!(rendered)); 
        if let Some(id) = call_id {
            m.insert("tool_call_id".into(), serde_json::json!(id)); 
        }
        m.insert("name".into(), serde_json::json!(name));
        tool_results.push(serde_json::Value::Object(m));
    }

    if !assistant_buffer.trim().is_empty() {
        msgs.push(serde_json::json!({"role":"assistant","content":assistant_buffer}));
    }
    msgs.extend(tool_results);

    msgs.push(serde_json::json!({
        "role": "user",
        "content": "ACKNOWLEDGE THE TOOL RESULTS ABOVE AND TELL ME IF THE ACTION SUCCEEDED OR FAILED. BE BRIEF."
    }));

    let req2 = ChatRequest {
        model: MODEL.into(),
        messages: msgs,
        stream: true,
        tools: Some(tools_schema()), 
    };

    let res2 = match client.post(ENDPOINT).json(&req2).send().await {
        Ok(r) => r,
        Err(e) => {
            fallback_from_tools(&tx, raw_tool_results)?;
            let _ = tx.send(UiMsg::EndAssistant);
            return Ok(());
        }
    };

    if !res2.status().is_success() {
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
                    }
                }
            }
            start = end + 1;
        }
        if start > 0 {
            buf2.drain(..start);
        }
    }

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
            .with_min_inner_size([320.0, 220.0])     // NEW: very small is OK
            .with_resizable(true)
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

        let mut style = (*ctx.style()).clone();
        let mut v = egui::Visuals::dark();

        // Pixel-art B/W palette (matches reference mockup)
        let bg  = Color32::from_rgb(20, 20, 22);   // near-black page
        let wnd = Color32::from_rgb(28, 28, 30);   // panels
        let fg  = Color32::from_rgb(235, 235, 235);
        let sel = Color32::from_rgba_unmultiplied(255, 255, 255, 40);

        // Sharp, blocky corners (no rounding = pixel-art feel)
        v.window_rounding = Rounding::ZERO;
        v.menu_rounding   = Rounding::ZERO;
        v.widgets.noninteractive.rounding = Rounding::ZERO;
        v.widgets.inactive.rounding       = Rounding::ZERO;
        v.widgets.hovered.rounding        = Rounding::ZERO;
        v.widgets.active.rounding         = Rounding::ZERO;
        v.widgets.open.rounding           = Rounding::ZERO;

        v.window_shadow = egui::epaint::Shadow::NONE;
        v.popup_shadow  = egui::epaint::Shadow::NONE;

        v.panel_fill        = bg;
        v.window_fill       = wnd;
        v.extreme_bg_color  = bg;
        v.faint_bg_color    = wnd;
        v.selection.bg_fill = sel;
        v.override_text_color = Some(fg);

        // Chunky 2px "pixel" strokes
        let edge = Color32::from_rgb(230, 230, 230);
        v.widgets.noninteractive.bg_stroke = Stroke::new(2.0, edge);
        v.widgets.inactive.bg_stroke       = Stroke::new(2.0, edge);
        v.widgets.hovered.bg_stroke        = Stroke::new(2.0, Color32::WHITE);
        v.widgets.active.bg_stroke         = Stroke::new(2.0, Color32::WHITE);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, fg);
        v.widgets.inactive.fg_stroke       = Stroke::new(1.0, fg);
        v.widgets.hovered.fg_stroke        = Stroke::new(1.0, Color32::WHITE);
        v.widgets.active.fg_stroke         = Stroke::new(1.0, Color32::WHITE);

        style.visuals = v;

        // Force monospace everywhere for the pixel-font look
        use egui::{TextStyle, FontFamily};
        style.text_styles.insert(TextStyle::Heading, FontId::new(22.0, FontFamily::Monospace));
        style.text_styles.insert(TextStyle::Body,    FontId::new(15.0, FontFamily::Monospace));
        style.text_styles.insert(TextStyle::Button,  FontId::new(15.0, FontFamily::Monospace));
        style.text_styles.insert(TextStyle::Small,   FontId::new(11.0, FontFamily::Monospace));
        style.text_styles.insert(TextStyle::Monospace, FontId::new(15.0, FontFamily::Monospace));

        ctx.set_style(style);

        // Warning banner when Ollama/LLM is unreachable (after first message check)
        if self.ollama_checked && !self.ollama_online {
            egui::TopBottomPanel::top("ollama_warning")
                .frame(egui::Frame::none()
                    .fill(Color32::from_rgb(60, 20, 20))
                    .stroke(Stroke::new(2.0, Color32::from_rgb(255, 80, 80)))
                    .inner_margin(egui::Margin::symmetric(12.0, 8.0)))
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("[!] NO AI CONNECTION")
                                .strong()
                                .monospace()
                                .color(Color32::from_rgb(255, 200, 200))
                                .size(14.0),
                        );
                        ui.separator();
                        ui.label(
                            RichText::new(format!(
                                "Cannot reach Ollama at {}. Start it with `ollama serve`.",
                                ENDPOINT
                            ))
                            .monospace()
                            .color(Color32::from_rgb(255, 220, 220))
                            .size(12.0),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button(RichText::new("RETRY").monospace()).clicked() {
                                self.spawn_ollama_check();
                            }
                        });
                    });
                });
        }

        // ==== Responsive breakpoint
        let screen_w = ctx.input(|i| i.screen_rect.size().x);
        let narrow = screen_w < 720.0;

        // ==== Top toolbar
        egui::TopBottomPanel::top("top_toolbar")
            .frame(egui::Frame::none().fill(ctx.style().visuals.panel_fill))
            .show(ctx, |ui| {
                ui.with_layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight), |ui| {
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        let title = format!("MU-TH-UR 6000  •  {}", MODEL);
                        ui.label(
                            RichText::new(title)
                                .strong()
                                .size(18.0)
                        );
                        ui.add_space(8.0);
                    });
                });
            });


        // ==== Status bar (bottom)
        egui::TopBottomPanel::bottom("status_bar")
            .frame(egui::Frame::none().fill(ctx.style().visuals.panel_fill))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let status = if self.sending { "Streaming…" } else { "Idle" };
                    ui.small(format!("{status}  •  {}", ENDPOINT));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.small("© Nostromo Systems");
                    });
                });
            });

        // ==== Tool log as sidebar (wide) or drawer (narrow)
        if let (Some(ref log_text), Some(start)) = (&self.last_tool_log, self.tool_log_time) {
            let elapsed = start.elapsed();
            if elapsed < self.tool_log_fade_duration {
                let t = (elapsed.as_secs_f32() / self.tool_log_fade_duration.as_secs_f32()).clamp(0.0, 1.0);
                // Ease-out: fast at first, slow at end
                let ease = 1.0 - (1.0 - t) * (1.0 - t);
                let alpha = ((1.0 - ease) * 255.0) as u8;

                // Slide from just offscreen left to a bit inside
                let slide_px = 260.0 * ease; // 0 → 260
                let screen_rect = ctx.screen_rect();
                let pos = egui::pos2(-220.0 + slide_px, screen_rect.bottom() - 80.0);


            } else {
                self.last_tool_log = None;
                self.tool_log_time = None;
            }
        }
        // ---- compute bottom-panel height so its TOP sits a bit below center
        let screen   = ctx.screen_rect();
        let center_y = screen.height() * 0.5;
        let offset   = screen.height() * 0.08;         // “a little bit” below center
        let input_top_y = center_y + offset;
        let io_panel_h = (screen.height() - input_top_y + 24.0).max(140.0);

        // ---- BOTTOM panel: input + logs (reserves layout space; messages never overlap)
        egui::TopBottomPanel::bottom("io_panel")
            .exact_height(io_panel_h)
            .frame(egui::Frame::none().fill(wnd))
            .show(ctx, |ui| {
                let width = (ui.available_width().min(820.0)).max(320.0);
                ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                    ui.add_space(8.0);
                    ui.set_max_width(width);

                    // INPUT: borderless, Enter-to-send
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.buffer)
                            .hint_text("Message Mother…")
                            .font(FontId::proportional(16.0))
                            .desired_width(f32::INFINITY)
                            .frame(false)
                    );

                    // underline
                    let rect = resp.rect;
                    let y = rect.bottom() + 4.0;
                    ui.painter().line_segment(
                        [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                        Stroke::new(1.0, Color32::from_rgba_unmultiplied(0, 0, 0, 48)),
                    );

                    // Enter sends; no button
                    let enter = resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if enter && !self.sending && !self.buffer.trim().is_empty() {
                        self.send_current();
                    }
                    if self.buffer.is_empty() { resp.request_focus(); }

                    ui.add_space(10.0);

                    // LOGS: single-line under input
                    if let Some(ref t) = self.last_tool_log {
                        ui.label(
                            RichText::new(t)
                                .monospace()
                                .size(11.0)
                                .color(Color32::from_rgba_unmultiplied(0,0,0,120))
                        );
                    } else {
                        ui.add_space(1.0);
                    }

                    ui.add_space(8.0);
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(ctx.style().visuals.panel_fill))
            .show(ctx, |ui| {
                let screen_w = ui.available_width();
                let col_w = screen_w.min(820.0).max(320.0);

                egui::ScrollArea::vertical()
                    .auto_shrink([false; 2])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        ui.add_space(10.0);

                        ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                            ui.set_max_width(col_w);

                            let msgs: Vec<_> = self.log.iter()
                                .filter(|(r,_)| r == "USER" || r == "MOTHER")
                                .collect();

                            let newest_keep = self.bot_fade_start_after;
                            let step = self.bot_fade_step;              
                            let total = msgs.len();

                            for (i, (role, text)) in msgs.iter().enumerate() {
                                let age_from_bottom = (total - 1).saturating_sub(i);
                                let fade_idx = age_from_bottom.saturating_sub(newest_keep);
                                let alpha_f = (1.0 - fade_idx as f32 * step).clamp(0.20, 1.0);
                                let a = (alpha_f * 255.0) as u8;

                                let is_mother = *role == "MOTHER";
                                let name = if is_mother { "Mother" } else { "You" };

                                let (r,g,b) = if is_mother {
                                    (self.accent.r(), self.accent.g(), self.accent.b())
                                } else {
                                    let c = ui.visuals().strong_text_color();
                                    (c.r(), c.g(), c.b())
                                };

                                ui.add_space(2.0);
                                ui.label(
                                    RichText::new(name)
                                        .strong()
                                        .color(Color32::from_rgba_unmultiplied(r,g,b,a))
                                        .size(13.0)
                                );
                                ui.add_space(2.0);

                                let body = RichText::new(text)
                                    .monospace()
                                    .size(15.0)
                                    .color(Color32::from_rgba_unmultiplied(
                                        ui.visuals().text_color().r(),
                                        ui.visuals().text_color().g(),
                                        ui.visuals().text_color().b(),
                                        a,
                                    ));
                                ui.add(egui::Label::new(body).wrap(true));

                                ui.add_space(14.0);
                            }
                        });
                    });
            });

        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                UiMsg::AppendAssistant(chunk) => {
                    if let Some(idx) = self.log.iter().rposition(|(role, _)| role == "MOTHER") {
                        self.log[idx].1.push_str(&chunk);
                    } else {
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
                    self.last_tool_log = Some(t);
                    self.tool_log_time = Some(Instant::now());
                }
                UiMsg::OllamaStatus(ok) => {
                    self.ollama_checked = true;
                    self.ollama_online = ok;
                    self.ollama_check_in_flight = false;
                }
            }
        }

        if self.sending {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }
}