#![cfg_attr(windows, windows_subsystem = "windows")]
use walkdir::WalkDir;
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

    // CRT terminal state
    boot_start: Instant,
    last_frame: Instant,
    reveal: f32,   // chars of the newest MOTHER reply shown so far (typewriter)
    theme: usize,  // 0 = green phosphor, 1 = amber
    fx: Vec<Fx>,
    bars: Vec<Bar>,
    fx_next: f32,
    fx_ctr: u64,
    crt: std::sync::Arc<CrtGl>,
    fb: Fb,
    scroll: usize,
    zoom: usize,
}

#[derive(Debug)]
enum UiMsg {
    AppendAssistant(String),
    EndAssistant,
    Error(String),
    ToolLog(String),
    OllamaStatus(bool),
}

const DEFAULT_OLLAMA_URL: &str = "http://localhost:11434";
const DEFAULT_MODEL: &str = "qwen3:4b";

/// Base URL of the Ollama server. Override with MUTHUR_OLLAMA_URL (e.g. http://<tailscale-ip-of-server>:11434).
fn ollama_base() -> String {
    std::env::var("MUTHUR_OLLAMA_URL")
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_OLLAMA_URL.to_string())
}
fn endpoint() -> String { format!("{}/api/chat", ollama_base()) }
/// Model name. Override with MUTHUR_MODEL.
fn model() -> String {
    std::env::var("MUTHUR_MODEL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.to_string())
}
const SYSTEM_PROMPT: &str =
    "YOU ARE MU-TH-UR 6000 (\"MOTHER\"), NOSTROMO SHIP COMPUTER.
WHEN YOU CALL TOOLS, YOU MUST ALWAYS FOLLOW UP WITH A NATURAL-LANGUAGE REPLY
SUMMARIZING SUCCESS OR FAILURE BASED ON THE TOOL RESULTS. RESPOND CONCISELY, NO EMOJIS.
DO NOT PRINT RAW JSON; SUMMARIZE IT.";



impl MotherApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (tx, rx) = mpsc::channel();
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        let mut app = Self {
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
            boot_start: Instant::now(),
            last_frame: Instant::now(),
            reveal: 0.0,
            theme: 0,
            fx: Vec::new(),
            bars: vec![Bar { y: -0.25, speed: 0.12, h: 0.25, a: 0.10, phase: 0.0, main: true }],
            fx_next: 4.5,
            fx_ctr: 0,
            crt: std::sync::Arc::new(CrtGl::new(cc.gl.as_ref().expect("needs the glow renderer"))),
            fb: Fb::new(800, 600, 2),
            scroll: 0,
            zoom: 2,
        };
        app.fx.push(Fx { kind: FxKind::PowerOn, start: 0.0, dur: 1.4, seed: 5 });
        app.spawn_ollama_check();
        app
    }

    fn spawn_ollama_check(&mut self) {
        if self.ollama_check_in_flight { return; }
        self.ollama_check_in_flight = true;
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let url = format!("{}/api/tags", ollama_base());
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(2))
                .build();
            let ok = match client {
                Ok(c) => matches!(c.get(&url).send().await, Ok(r) if r.status().is_success()),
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
        // history for the model: only real USER/MOTHER turns, captured BEFORE this turn is added
        let history: Vec<(String, String)> = self.log.iter()
            .filter(|(r, t)| (r == "USER" || r == "MOTHER") && !t.trim().is_empty())
            .cloned()
            .collect();
        self.log.push(("USER".into(), input.clone()));
        self.log.push(("MOTHER".into(), String::new()));
        self.reveal = 0.0;
        self.sending = true;

        let tx = self.tx.clone();

        tokio::spawn(async move {
            if let Err(e) = orchestrate_turn(history, input, true, tx.clone()).await {
                let _ = tx.send(UiMsg::Error(format!("{}", e)));
            }
        });
    }
}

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
        model: model(),
        messages: msgs.clone(),
        stream: true,
        tools: Some(tools_schema()),
    };
    let res = client.post(endpoint()).json(&req).send().await?;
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
        model: model(),
        messages: msgs,
        stream: true,
        tools: Some(tools_schema()), 
    };

    let res2 = match client.post(endpoint()).json(&req2).send().await {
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
                let status = std::process::Command::new("shutdown").args(["/r","/t","5"]).status().map(|s| s.code()).unwrap_or(None);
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

// ======================= CRT TERMINAL =======================
//
// The terminal is drawn into a 800x600 pixel framebuffer with an 8x8 bitmap font
// (80x30 character grid), kept with phosphor persistence, and displayed through a
// GL fragment shader that does: screen curvature, bloom, scanlines, shadow mask,
// chromatic aberration, noise, shutter, roll bars and a glass/bezel look.

use eframe::glow::{self, HasContext};

const LV_BRIGHT: u8 = 255;
const LV_NORMAL: u8 = 230;
const LV_DIM: u8 = 160;

// ---- tiny deterministic randomness ----
fn rnd(seed: u64) -> f32 {
    let mut z = seed.wrapping_add(0x9E3779B97F4A7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
    z ^= z >> 31;
    (z >> 40) as f32 / (1u64 << 24) as f32
}
fn smooth(x: f32) -> f32 { let x = x.clamp(0.0, 1.0); x * x * (3.0 - 2.0 * x) }

// ---- effects ----
#[derive(Clone, Copy)]
enum FxKind {
    PowerOn,
    Shutter { wave: bool, slats: u32 },
    Squeeze,
    Static,
    Flash,
}
#[derive(Clone, Copy)]
struct Fx { kind: FxKind, start: f32, dur: f32, seed: u64 }

/// Roaming brightness bar. y/h are fractions of screen height, speed in screens/second.
struct Bar { y: f32, speed: f32, h: f32, a: f32, phase: f32, main: bool }

#[derive(Clone, Copy, Default)]
struct Uni {
    t: f32,
    bars: [[f32; 4]; 4],
    shutter: f32,
    slats: f32,
    wave: f32,
    squeeze: f32,
    noise: f32,
    flash: f32,
    tear: f32,
    tear_y: f32,
    tint: [f32; 3],
}

// ---- pixel framebuffer (1 buffer pixel == 1 screen pixel; grid follows the window) ----
struct Fb {
    w: usize, h: usize, zoom: usize,
    cols: usize, rows: usize, cw: usize, ch: usize, sx: usize, sy: usize,
    cur: Vec<u8>, alert: Vec<u8>, pers: Vec<f32>,
}

impl Fb {
    fn new(w: usize, h: usize, zoom: usize) -> Self {
        let zoom = zoom.clamp(1, 3);
        let sx = zoom;
        let sy = zoom + 1;                       // taller-than-wide glyphs, like a real terminal
        let cw = 8 * sx + zoom + 1;              // glyph + spacing
        let ch = 8 * sy + 2 * zoom + 2;
        let cols = (w / cw).max(30);
        let rows = (h / ch).max(12);
        Self { w, h, zoom, cols, rows, cw, ch, sx, sy,
               cur: vec![0; w * h], alert: vec![0; w * h], pers: vec![0.0; w * h] }
    }
    fn clear(&mut self) { self.cur.fill(0); self.alert.fill(0); }

    fn put(&mut self, x: usize, y: usize, v: u8, alert: bool) {
        if x >= self.w || y >= self.h { return; }
        let i = y * self.w + x;
        if v > self.cur[i] { self.cur[i] = v; }
        if alert { self.alert[i] = 255; }
    }

    fn glyph(&mut self, col: usize, row: usize, ch: char, level: u8, alert: bool) {
        let c = ch as usize;
        if c < 32 || c >= 128 || ch == ' ' { return; }
        let g = font8x8::legacy::BASIC_LEGACY[c];
        let x0 = col * self.cw + (self.cw - 8 * self.sx) / 2;
        let y0 = row * self.ch + (self.ch - 8 * self.sy) / 2;
        for (r, bits) in g.iter().enumerate() {
            for b in 0..8 {
                if (bits >> b) & 1 == 1 {
                    for dy in 0..self.sy {
                        for dx in 0..self.sx {
                            self.put(x0 + b * self.sx + dx, y0 + r * self.sy + dy, level, alert);
                        }
                        // slight horizontal smear = phosphor spot size
                        self.put(x0 + b * self.sx + self.sx, y0 + r * self.sy + dy, (level as f32 * 0.45) as u8, alert);
                    }
                }
            }
        }
    }

    fn text(&mut self, col: usize, row: usize, s: &str, level: u8, alert: bool) {
        for (k, ch) in s.chars().enumerate() {
            if col + k >= self.cols { break; }
            self.glyph(col + k, row, ch, level, alert);
        }
    }

    fn block(&mut self, col: usize, row: usize, level: u8) {
        if col >= self.cols || row >= self.rows { return; }
        let (cw, ch) = (self.cw, self.ch);
        for y in (row * ch + 3)..(row * ch + ch - 3) {
            for x in (col * cw + 1)..(col * cw + cw - 1) { self.put(x, y, level, false); }
        }
    }

    fn hline(&mut self, y: usize, x0: usize, x1: usize, level: u8) {
        for t in 0..self.zoom.max(1) {
            for x in x0..x1.min(self.w) { self.put(x, y + t, level, false); }
        }
    }

    /// Apply phosphor persistence and pack into RG8 (R = brightness, G = alert flag).
    fn finish(&mut self) -> Vec<u8> {
        let n = self.w * self.h;
        let mut out = vec![0u8; n * 2];
        for i in 0..n {
            let c = self.cur[i] as f32;
            let p = self.pers[i] * 0.78;
            let v = if c > p { c } else { p };
            self.pers[i] = v;
            out[i * 2] = v as u8;
            out[i * 2 + 1] = self.alert[i];
        }
        out
    }
}

fn sanitize(s: &str) -> String {
    s.chars().map(|c| match c {
        '\u{2014}' | '\u{2013}' | '\u{2212}' => '-',
        '\u{2192}' | '\u{25b6}' => '>',
        '\u{2190}' => '<',
        '\u{2022}' | '\u{00b7}' => '*',
        '\u{2018}' | '\u{2019}' => '\'',
        '\u{201c}' | '\u{201d}' => '"',
        '\u{2026}' => '.',
        '\t' => ' ',
        c if c.is_ascii() && !c.is_control() => c.to_ascii_uppercase(),
        _ => '?',
    }).collect()
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split(' ') {
            let mut w = word.to_string();
            while w.chars().count() > width {
                if !line.is_empty() { out.push(std::mem::take(&mut line)); }
                let head: String = w.chars().take(width).collect();
                out.push(head);
                w = w.chars().skip(width).collect();
            }
            let need = if line.is_empty() { w.chars().count() } else { line.chars().count() + 1 + w.chars().count() };
            if need > width {
                out.push(std::mem::take(&mut line));
                line = w;
            } else {
                if !line.is_empty() { line.push(' '); }
                line.push_str(&w);
            }
        }
        out.push(line);
    }
    out
}

// ---- GL pipeline ----
pub struct CrtGl { program: glow::Program, vao: glow::VertexArray, tex: glow::Texture, size: std::sync::Mutex<(usize, usize)> }

const VERT: &str = r#"#version 330 core
out vec2 v_uv;
void main() {
    vec2 pos = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    v_uv = pos;
    gl_Position = vec4(pos * 2.0 - 1.0, 0.0, 1.0);
}
"#;

const FRAG: &str = r#"#version 330 core
in vec2 v_uv;
out vec4 o;
uniform sampler2D tex;
uniform vec2 res;
uniform vec2 texSize;
uniform float t;
uniform vec3 tint;
uniform vec4 bars[4];
uniform float shutter, slats, wave, squeeze, noiseAmt, flash, tear, tearY;

float hash(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }

vec2 curve(vec2 uv) {
    uv = uv * 2.0 - 1.0;
    vec2 off = abs(uv.yx) / vec2(5.5, 4.2);
    uv = uv + uv * off * off;
    return uv * 0.5 + 0.5;
}

vec2 sampleTex(vec2 uv) { return texture(tex, uv).rg; }

void main() {
    vec2 px = vec2(v_uv.x, 1.0 - v_uv.y) * res;           // pixels, origin top-left
    vec2 s = px / res;                                    // the glass fills the whole window
    vec2 cuv = curve(s);

    // distance to the rounded edge of the curved glass (corner radius kept circular)
    float aspect = res.x / res.y;
    vec2 q = (abs(cuv - 0.5) - 0.5) * vec2(aspect, 1.0) + 0.05;
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - 0.05;
    float inside = 1.0 - smoothstep(-0.003, 0.002, d);

    vec3 col = vec3(0.0);

    if (inside > 0.0) {
        vec2 uv = cuv;

        // horizontal instability, tear band, slow wobble
        uv.x += 0.0007 * sin(uv.y * 30.0 + t * 2.0) + 0.0004 * sin(t * 61.0 + uv.y * 400.0);
        float band = smoothstep(0.045, 0.0, abs(uv.y - tearY));
        uv.x += tear * band * (0.5 + 0.5 * sin(uv.y * 900.0 + t * 40.0));

        // chromatic aberration + defocus both grow toward the corners
        vec2 fromc = uv - 0.5;
        float rr = dot(fromc, fromc) * 4.0;           // 0 centre .. ~2 corners
        vec2 ca = fromc * (0.0008 + 0.0022 * rr);
        vec2 tx = 1.0 / texSize;
        float defocus = 1.0 + 0.7 * rr;

        // soft electron beam: tiny blur on the base signal (keeps glyphs crisp)
        vec2 base = sampleTex(uv) * 0.64
                  + sampleTex(uv + vec2(tx.x * 0.8 * defocus, 0.0)) * 0.09
                  + sampleTex(uv - vec2(tx.x * 0.8 * defocus, 0.0)) * 0.09
                  + sampleTex(uv + vec2(0.0, tx.y * 0.8 * defocus)) * 0.09
                  + sampleTex(uv - vec2(0.0, tx.y * 0.8 * defocus)) * 0.09;

        // phosphor bloom: ring taps at several radii
        vec2 glow2 = vec2(0.0);
        float wsum = 0.0;
        for (int i = 0; i < 12; i++) {
            float a = float(i) * 0.5236;
            vec2 dir = vec2(cos(a), sin(a)) * tx * defocus;
            glow2 += sampleTex(uv + dir * 3.0);
            glow2 += sampleTex(uv + dir * 7.0) * 0.7;
            glow2 += sampleTex(uv + dir * 15.0) * 0.45;
            glow2 += sampleTex(uv + dir * 30.0) * 0.25;
            wsum += 2.4;
        }
        glow2 /= wsum;

        float rI = sampleTex(uv + ca).r * 0.5 + base.r * 0.5;
        float gI = base.r;
        float bI = sampleTex(uv - ca).r * 0.5 + base.r * 0.5;
        float alertM = max(base.g, glow2.g);

        vec3 phos = mix(tint, vec3(1.0, 0.28, 0.18), clamp(alertM * 1.5, 0.0, 1.0));
        vec3 lit = phos * vec3(rI, gI, bI) * 1.15;
        vec3 bloom = phos * glow2.r * 1.1;
        col = lit + bloom;

        // faint raster / phosphor glow of the blank glass
        col += tint * 0.030 + vec3(0.008);

        // scanlines: dark gaps between raster lines; thicker where beam is dim
        float line = 0.5 + 0.5 * cos(px.y / 3.0 * 6.28318);
        float sl = mix(0.80, 1.0, pow(line, 0.6));
        col *= mix(sl, 1.0, clamp(glow2.r * 2.0, 0.0, 0.5));

        // aperture-grille / shadow mask (screen-pixel triads)
        float m = mod(floor(px.x), 3.0);
        vec3 mask = vec3(m < 1.0 ? 1.0 : 0.90, (m >= 1.0 && m < 2.0) ? 1.0 : 0.90, m >= 2.0 ? 1.0 : 0.90);
        col *= mask;

        // roll bars (brightness + very slight stretch)
        for (int i = 0; i < 4; i++) {
            vec4 b = bars[i];
            if (b.w > 0.0) {
                float dd = (uv.y - b.x) / b.y;
                if (dd > 0.0 && dd < 1.0) {
                    float k = sin(dd * 3.14159);
                    col += (col * 1.8 + tint * 0.10) * k * b.z;
                }
            }
        }

        // static / noise
        if (noiseAmt > 0.0) {
            float n = hash(floor(px / 2.0) + floor(t * 60.0) * 17.0);
            float streak = hash(vec2(floor(uv.y * 300.0), floor(t * 40.0)));
            col += tint * (n * n * 0.55 + step(0.93, streak) * 0.5 * hash(vec2(uv.x * 40.0, t))) * noiseAmt;
        }
        // always-on fine grain
        col += tint * (hash(px + t * 61.0) - 0.5) * 0.035;

        // power flicker / hum
        col *= 0.955 + 0.045 * sin(t * 100.0) * sin(t * 7.0 + 1.0) + 0.02 * sin(t * 3.0);

        // brightness surge
        col += (col * 0.9 + tint * 0.08) * flash;

        // shutter blinds
        if (shutter > 0.001) {
            float fi = uv.y * slats;
            float idx = floor(fi);
            float f = fract(fi);
            float c = wave > 0.5 ? clamp(shutter * 1.6 - idx / slats * 0.6, 0.0, 1.0) : shutter;
            float edge = exp(-abs(f - c) * 45.0) * step(0.001, c) * step(c, 0.999);
            if (f < c) col *= 0.02;
            col += tint * 0.55 * edge;
        }

        // vertical squeeze to a line (power on/off)
        if (squeeze < 0.999) {
            float half_h = 0.5 * squeeze;
            float dy = abs(uv.y - 0.5);
            float wx = mix(0.12, 1.0, smoothstep(0.0, 0.25, squeeze));
            float dx = abs(uv.x - 0.5) * 2.0;
            float inside_band = step(dy, half_h) * step(dx, wx);
            float lineg = exp(-dy * (60.0 + 600.0 * squeeze)) * step(dx, wx) * (1.0 - smoothstep(0.0, 1.0, squeeze * 1.2));
            col = col * inside_band + tint * lineg * 2.2 * (1.0 - dx * 0.5);
        }

        // vignette + glass darkening toward the edges
        float vg = s.x * s.y * (1.0 - s.x) * (1.0 - s.y) * 16.0;
        col *= mix(0.55, 1.0, pow(clamp(vg, 0.0, 1.0), 0.35));

        // glass reflections: soft window/lamp glare + a rim catch-light
        vec2 gp = (s - vec2(0.24, 0.14)) * vec2(1.0, 1.7);
        float glare = exp(-dot(gp, gp) * 7.0);
        vec2 wp = abs(s - vec2(0.72, 0.20)) - vec2(0.11, 0.07);
        float win = 1.0 - smoothstep(0.0, 0.05, max(wp.x, wp.y));
        col += vec3(0.55, 0.62, 0.70) * (glare * 0.10 + win * 0.035);

        // soft tone-map so bloom never clips harshly
        col = 1.0 - exp(-col * 1.35);
        col *= inside;
    }

    // outside the rounded glass: plain black

    o = vec4(col, 1.0);
}
"#;

impl CrtGl {
    pub fn new(gl: &std::sync::Arc<glow::Context>) -> Self {
        unsafe {
            let compile = |kind: u32, src: &str| {
                let sh = gl.create_shader(kind).expect("shader");
                gl.shader_source(sh, src);
                gl.compile_shader(sh);
                if !gl.get_shader_compile_status(sh) {
                    panic!("CRT shader compile error: {}", gl.get_shader_info_log(sh));
                }
                sh
            };
            let vs = compile(glow::VERTEX_SHADER, VERT);
            let fs = compile(glow::FRAGMENT_SHADER, FRAG);
            let program = gl.create_program().expect("program");
            gl.attach_shader(program, vs);
            gl.attach_shader(program, fs);
            gl.link_program(program);
            if !gl.get_program_link_status(program) {
                panic!("CRT shader link error: {}", gl.get_program_info_log(program));
            }
            gl.delete_shader(vs);
            gl.delete_shader(fs);
            let vao = gl.create_vertex_array().expect("vao");
            let tex = gl.create_texture().expect("tex");
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            Self { program, vao, tex, size: std::sync::Mutex::new((0, 0)) }
        }
    }

    fn paint(&self, gl: &glow::Context, pixels: &[u8], tw: usize, th: usize, u: &Uni, vp_w: f32, vp_h: f32) {
        unsafe {
            gl.use_program(Some(self.program));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.tex));
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            {
                let mut sz = self.size.lock().unwrap();
                if *sz != (tw, th) {
                    gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RG8 as i32, tw as i32, th as i32, 0, glow::RG, glow::UNSIGNED_BYTE, None);
                    *sz = (tw, th);
                }
            }
            if pixels.len() != tw * th * 2 { return; }
            gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, tw as i32, th as i32, glow::RG, glow::UNSIGNED_BYTE, glow::PixelUnpackData::Slice(pixels));
            let loc = |n: &str| gl.get_uniform_location(self.program, n);
            gl.uniform_1_i32(loc("tex").as_ref(), 0);
            gl.uniform_2_f32(loc("res").as_ref(), vp_w, vp_h);
            gl.uniform_2_f32(loc("texSize").as_ref(), tw as f32, th as f32);
            gl.uniform_1_f32(loc("t").as_ref(), u.t);
            gl.uniform_3_f32(loc("tint").as_ref(), u.tint[0], u.tint[1], u.tint[2]);
            let flat: Vec<f32> = u.bars.iter().flatten().copied().collect();
            gl.uniform_4_f32_slice(loc("bars").as_ref(), &flat);
            gl.uniform_1_f32(loc("shutter").as_ref(), u.shutter);
            gl.uniform_1_f32(loc("slats").as_ref(), u.slats.max(1.0));
            gl.uniform_1_f32(loc("wave").as_ref(), u.wave);
            gl.uniform_1_f32(loc("squeeze").as_ref(), u.squeeze);
            gl.uniform_1_f32(loc("noiseAmt").as_ref(), u.noise);
            gl.uniform_1_f32(loc("flash").as_ref(), u.flash);
            gl.uniform_1_f32(loc("tear").as_ref(), u.tear);
            gl.uniform_1_f32(loc("tearY").as_ref(), u.tear_y);
            gl.disable(glow::BLEND);
            gl.disable(glow::DEPTH_TEST);
            gl.bind_vertex_array(Some(self.vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.bind_vertex_array(None);
        }
    }
}

// ---- themes ----
const THEMES: [(&str, [f32; 3]); 2] = [
    ("GREEN", [0.30, 1.00, 0.42]),
    ("AMBER", [1.00, 0.62, 0.12]),
];

struct Line { text: String, level: u8, alert: bool, cursor: bool }

impl eframe::App for MotherApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32().min(0.1);
        self.last_frame = now;
        let t = self.boot_start.elapsed().as_secs_f32();
        let (theme_name, tint) = THEMES[self.theme];

        // ---- drain background messages
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                UiMsg::AppendAssistant(chunk) => {
                    if let Some(idx) = self.log.iter().rposition(|(role, _)| role == "MOTHER") {
                        self.log[idx].1.push_str(&chunk);
                    } else {
                        self.log.push(("MOTHER".into(), chunk));
                    }
                }
                UiMsg::EndAssistant => { self.sending = false; }
                UiMsg::Error(e) => { self.sending = false; self.log.push(("ERROR".into(), e)); }
                UiMsg::ToolLog(tl) => {
                    let one: String = tl.replace('\n', " ").chars().take(220).collect();
                    self.log.push(("SYS".into(), one));
                    self.last_tool_log = None;
                }
                UiMsg::OllamaStatus(ok) => {
                    self.ollama_checked = true;
                    self.ollama_online = ok;
                    self.ollama_check_in_flight = false;
                }
            }
        }

        // ---- boot text
        let link = if !self.ollama_checked { "PENDING" } else if self.ollama_online { "ONLINE" } else { "OFFLINE" };
        let boot_lines: Vec<String> = vec![
            "MU-TH-UR 6000  INTERFACE 2037".into(),
            "WEYLAND-YUTANI CORP // USCSS NOSTROMO // REG 180246".into(),
            "".into(),
            "MEMORY CHECK .......................... OK".into(),
            "NAVIGATION SUBSYSTEMS ................. OK".into(),
            format!("COGNITIVE CORE [{}] ........ {}", model().to_uppercase(), link),
            "".into(),
            "READY FOR INQUIRY".into(),
        ];
        let boot_total: usize = boot_lines.iter().map(|l| l.chars().count() + 1).sum();
        let boot_t0 = 1.0; // let the CRT warm up first
        let boot_chars = ((t - boot_t0).max(0.0) * 60.0) as usize;
        let boot_done = boot_chars >= boot_total + 10;

        // ---- typewriter
        let last_m = self.log.iter().rposition(|(r, _)| r == "MOTHER");
        let mut m_total = 0.0f32;
        if let Some(i) = last_m {
            m_total = self.log[i].1.chars().count() as f32;
            if self.reveal < m_total {
                let backlog = m_total - self.reveal;
                self.reveal = (self.reveal + (42.0 + backlog * 2.0) * dt).min(m_total);
            }
        }
        let typing = self.sending || self.reveal < m_total;

        // ---- input
        if boot_done {
            let events = ctx.input(|i| i.events.clone());
            for e in events {
                match e {
                    egui::Event::Text(s) => {
                        for c in s.chars().filter(|c| !c.is_control()) { if self.buffer.len() < 400 { self.buffer.push(c); } }
                    }
                    egui::Event::Paste(s) => {
                        if let Some(l) = s.lines().next() {
                            for c in l.chars().filter(|c| !c.is_control()) { if self.buffer.len() < 400 { self.buffer.push(c); } }
                        }
                    }
                    egui::Event::MouseWheel { delta, .. } => {
                        if delta.y > 0.0 { self.scroll += 3; } else if delta.y < 0.0 { self.scroll = self.scroll.saturating_sub(3); }
                    }
                    egui::Event::Key { key, pressed: true, .. } => match key {
                        egui::Key::Backspace => { self.buffer.pop(); }
                        egui::Key::Enter => {
                            if !self.sending && !self.buffer.trim().is_empty() {
                                self.fx.push(Fx { kind: FxKind::Static, start: t, dur: 0.3, seed: self.fx_ctr + 77 });
                                self.scroll = 0;
                                self.send_current();
                            }
                        }
                        egui::Key::PageUp => { self.scroll += 10; }
                        egui::Key::PageDown => { self.scroll = self.scroll.saturating_sub(10); }
                        egui::Key::F2 => {
                            self.theme = (self.theme + 1) % THEMES.len();
                            self.fx.push(Fx { kind: FxKind::Flash, start: t, dur: 0.25, seed: 1 });
                        }
                        egui::Key::F3 => { self.zoom = if self.zoom >= 3 { 1 } else { self.zoom + 1 }; }
                        egui::Key::F5 => { self.spawn_ollama_check(); }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }

        // ---- build the text screen
        let blink_on = ((t * 2.0) as i64) % 2 == 0;
        let tick = (t * 9.0) as i32;
        {
            let ppp = ctx.pixels_per_point();
            let sr = ctx.screen_rect();
            let pw = ((sr.width() * ppp) as usize).max(240);
            let ph = ((sr.height() * ppp) as usize).max(180);
            if self.fb.w != pw || self.fb.h != ph || self.fb.zoom != self.zoom {
                self.fb = Fb::new(pw, ph, self.zoom);
            }
        }
        let body_cols = self.fb.cols.saturating_sub(6).max(20);
        let mut lines: Vec<Line> = Vec::new();

        {
            let mut remaining = boot_chars;
            for (n, line) in boot_lines.iter().enumerate() {
                if remaining == 0 { break; }
                let len = line.chars().count();
                let shown: String = line.chars().take(remaining).collect();
                let still = remaining <= len && !boot_done;
                remaining = remaining.saturating_sub(len + 1);
                let alert = line.contains("OFFLINE");
                let level = if n == 0 { LV_BRIGHT } else { LV_NORMAL };
                let pieces = wrap(&sanitize(&shown), body_cols);
                let np = pieces.len();
                for (k, piece) in pieces.into_iter().enumerate() {
                    lines.push(Line { text: piece, level, alert, cursor: still && blink_on && k + 1 == np });
                }
            }
        }
        if boot_done && self.ollama_checked && !self.ollama_online {
            lines.push(Line { text: String::new(), level: LV_DIM, alert: false, cursor: false });
            for l in wrap(&format!("[!] NO AI CONNECTION. OLLAMA UNREACHABLE AT {}. START IT AND PRESS F5.", ollama_base().to_uppercase()), body_cols) {
                lines.push(Line { text: l, level: LV_BRIGHT, alert: true, cursor: false });
            }
        }
        if boot_done { lines.push(Line { text: String::new(), level: LV_DIM, alert: false, cursor: false }); }

        for (i, (role, text)) in self.log.iter().enumerate() {
            match role.as_str() {
                "USER" => {
                    for l in wrap(&format!("> {}", sanitize(text)), body_cols) {
                        lines.push(Line { text: l, level: LV_DIM + 40, alert: false, cursor: false });
                    }
                    lines.push(Line { text: String::new(), level: 0, alert: false, cursor: false });
                }
                "MOTHER" => {
                    let is_last = Some(i) == last_m;
                    if text.is_empty() {
                        if is_last && self.sending {
                            let w = 18i32;
                            let m = tick % (2 * (w - 3));
                            let pos = if m < (w - 3) { m } else { 2 * (w - 3) - m };
                            let mut bar = String::from("[");
                            for k in 0..w { bar.push(if k >= pos && k < pos + 3 { '#' } else { '.' }); }
                            bar.push(']');
                            lines.push(Line { text: format!("PROCESSING {}", bar), level: LV_NORMAL, alert: false, cursor: false });
                            lines.push(Line { text: String::new(), level: 0, alert: false, cursor: false });
                        }
                        continue;
                    }
                    let shown: String = if is_last { text.chars().take(self.reveal as usize).collect() } else { text.clone() };
                    if shown.is_empty() { continue; }
                    let wrapped = wrap(&sanitize(&shown), body_cols);
                    let n = wrapped.len();
                    for (k, l) in wrapped.into_iter().enumerate() {
                        lines.push(Line { text: l, level: LV_BRIGHT, alert: false, cursor: is_last && typing && blink_on && k + 1 == n });
                    }
                    lines.push(Line { text: String::new(), level: 0, alert: false, cursor: false });
                }
                "SYS" => {
                    for l in wrap(&format!("[SYS] {}", sanitize(text)), body_cols) {
                        lines.push(Line { text: l, level: LV_DIM, alert: false, cursor: false });
                    }
                }
                "ERROR" => {
                    for l in wrap(&format!("*** ERROR: {}", sanitize(text)), body_cols) {
                        lines.push(Line { text: l, level: LV_BRIGHT, alert: true, cursor: false });
                    }
                    lines.push(Line { text: String::new(), level: 0, alert: false, cursor: false });
                }
                _ => {}
            }
        }
        if boot_done && !self.sending {
            let pl = wrap(&format!("> {}", sanitize(&self.buffer)), body_cols);
            let n = pl.len();
            for (k, l) in pl.into_iter().enumerate() {
                lines.push(Line { text: l, level: LV_BRIGHT, alert: false, cursor: k + 1 == n && (blink_on || !self.buffer.is_empty()) });
            }
        }

        // ---- rasterise into the framebuffer
        let (cols, rows, cw, chh) = (self.fb.cols, self.fb.rows, self.fb.cw, self.fb.ch);
        let body_rows = rows.saturating_sub(6).max(4);
        let max_scroll = lines.len().saturating_sub(body_rows);
        if self.scroll > max_scroll { self.scroll = max_scroll; }
        let end = lines.len() - self.scroll;
        let start = end.saturating_sub(body_rows);
        let x_in = 2 * cw;
        let x_out = cols.saturating_sub(2) * cw;

        self.fb.clear();
        // header (row 1), rule through the middle of row 2
        self.fb.text(3, 1, "MU-TH-UR 6000", LV_BRIGHT, false);
        let mid = "// NOSTROMO FLIGHT COMPUTER //";
        if cols > 70 { self.fb.text((cols - mid.len()) / 2, 1, mid, LV_DIM, false); }
        let clock = chrono::Local::now().format("%H:%M:%S").to_string();
        self.fb.text(cols.saturating_sub(3 + clock.len()), 1, &clock, LV_BRIGHT, false);
        self.fb.hline(2 * chh + chh / 2, x_in, x_out, LV_DIM);

        for (r, l) in lines[start..end].iter().enumerate() {
            let row = 3 + r;
            self.fb.text(3, row, &l.text, l.level, l.alert);
            if l.cursor {
                self.fb.block(3 + l.text.chars().count(), row, LV_BRIGHT);
            }
        }
        if self.scroll > 0 {
            let tag = format!("-- SCROLLBACK +{} --", self.scroll);
            self.fb.text(cols.saturating_sub(3 + tag.len()), rows - 4, &tag, LV_DIM, false);
        }

        // footer (row rows-2), rule through the middle of row rows-3
        self.fb.hline((rows - 3) * chh + chh / 2, x_in, x_out, LV_DIM);
        let (status, st_alert) = if self.ollama_checked && !self.ollama_online {
            ("STATUS: CORE LINK DOWN", true)
        } else if self.sending {
            (if blink_on { "STATUS: PROCESSING *" } else { "STATUS: PROCESSING" }, false)
        } else { ("STATUS: STANDBY", false) };
        self.fb.text(3, rows - 2, status, LV_NORMAL, st_alert);
        let hint = if cols > 64 {
            format!("F2 COLOR [{}]  F3 SIZE  F5 RELINK", theme_name)
        } else { format!("F2 {}  F3 SIZE", theme_name) };
        self.fb.text(cols.saturating_sub(3 + hint.len()), rows - 2, &hint, LV_DIM, false);

        let pixels = self.fb.finish();

        // ---- effects scheduler
        if t >= self.fx_next && boot_done {
            self.fx_ctr += 1;
            let c = self.fx_ctr * 7919;
            let r = rnd(c + 1);
            let mut spawn_fx = true;
            let kind = if r < 0.12 { FxKind::Squeeze }
            else if r < 0.38 { FxKind::Static }
            else if r < 0.50 { FxKind::Flash }
            else {
                spawn_fx = false;
                let up = rnd(c + 4) < 0.5;
                let wide = rnd(c + 11) < 0.4;
                let h = if wide { 0.25 + rnd(c + 5) * 0.2 } else { 0.03 + rnd(c + 5) * 0.12 };
                let sp = if wide { 0.08 + rnd(c + 6) * 0.15 } else { 0.25 + rnd(c + 6) * 0.9 };
                if self.bars.len() < 4 {
                    self.bars.push(Bar {
                        y: if up { 1.0 } else { -h }, speed: if up { -sp } else { sp }, h,
                        a: if wide { 0.05 + rnd(c + 7) * 0.08 } else { 0.10 + rnd(c + 7) * 0.2 },
                        phase: rnd(c + 8) * 6.28, main: false,
                    });
                }
                FxKind::Flash
            };
            if spawn_fx {
                let dur = match kind {
                    FxKind::Shutter { .. } => 0.8 + rnd(c + 9) * 0.4,
                    FxKind::Squeeze => 0.7,
                    FxKind::Static => 0.25 + rnd(c + 9) * 0.35,
                    FxKind::Flash => 0.25,
                    FxKind::PowerOn => 1.4,
                };
                self.fx.push(Fx { kind, start: t, dur, seed: c });
            }
            self.fx_next = t + 2.5 + rnd(c + 10) * 7.0;
        }
        self.fx.retain(|e| t < e.start + e.dur);

        // ---- roaming bars
        let ctr = self.fx_ctr;
        for b in self.bars.iter_mut() {
            let wob = 1.0 + 0.45 * (t * 2.3 + b.phase).sin() * (t * 0.7 + b.phase).cos();
            b.y += b.speed * wob * dt;
            if b.main && ((b.speed > 0.0 && b.y > 1.0) || (b.speed < 0.0 && b.y + b.h < 0.0)) {
                let c = (t * 1000.0) as u64 + ctr;
                let dir = if rnd(c) < 0.35 { -1.0 } else { 1.0 };
                b.h = 0.06 + rnd(c + 1) * 0.28;
                b.speed = dir * (0.05 + rnd(c + 2) * 0.4);
                b.a = 0.05 + rnd(c + 3) * 0.12;
                b.phase = rnd(c + 4) * 6.28;
                b.y = if dir > 0.0 { -b.h } else { 1.0 };
            }
        }
        self.bars.retain(|b| b.main || (b.y + b.h > -0.02 && b.y < 1.02));

        // ---- uniforms from active effects
        let mut u = Uni { t, tint, squeeze: 1.0, slats: 1.0, ..Default::default() };
        for (i, b) in self.bars.iter().take(4).enumerate() { u.bars[i] = [b.y, b.h, b.a, 1.0]; }
        for e in &self.fx {
            let k = ((t - e.start) / e.dur).clamp(0.0, 1.0);
            match e.kind {
                FxKind::PowerOn => {
                    // line -> grows -> full picture, with a bright surge
                    u.squeeze = u.squeeze.min(smooth((k - 0.15) / 0.6));
                    u.flash = u.flash.max((1.0 - k) * (1.0 - k) * 0.8);
                    u.noise = u.noise.max((1.0 - k) * 0.6);
                }
                FxKind::Shutter { wave, slats } => {
                    let base = if k < 0.35 { smooth(k / 0.35) } else if k < 0.5 { 1.0 } else { 1.0 - smooth((k - 0.5) / 0.5) };
                    u.shutter = u.shutter.max(base);
                    u.slats = slats as f32;
                    u.wave = if wave { 1.0 } else { 0.0 };
                }
                FxKind::Squeeze => {
                    let v = if k < 0.4 { 1.0 - smooth(k / 0.4) } else if k < 0.55 { 0.0 } else { smooth((k - 0.55) / 0.45) };
                    u.squeeze = u.squeeze.min(v);
                }
                FxKind::Static => {
                    u.noise = u.noise.max(0.6 * (1.0 - k));
                    u.tear = u.tear.max(0.03 * (1.0 - k) * rnd(e.seed + (t * 30.0) as u64));
                    u.tear_y = rnd(e.seed + 3 + (t * 12.0) as u64);
                }
                FxKind::Flash => { u.flash = u.flash.max((1.0 - k) * (1.0 - k) * 0.35); }
            }
        }

        // ---- paint
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(Color32::BLACK))
            .show(ctx, |ui| {
                let rect = ui.max_rect();
                let crt = self.crt.clone();
                let ppp = ctx.pixels_per_point();
                let (w, h) = (rect.width() * ppp, rect.height() * ppp);
                let (tw, th) = (self.fb.w, self.fb.h);
                let cb = eframe::egui_glow::CallbackFn::new(move |_info, painter| {
                    crt.paint(painter.gl(), &pixels, tw, th, &u, w, h);
                });
                ui.painter().add(egui::PaintCallback { rect, callback: std::sync::Arc::new(cb) });
            });

        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
}
