# MU-TH-UR 6000

A local AI console styled after "Mother", the ship computer from *Alien*. It talks to a
local [Ollama](https://ollama.com) model, can call tools (files, processes, shell, npm...),
and is drawn as a CRT terminal: pixel font, curved glass, phosphor glow, scanlines and
random analog glitches.

Written in Rust with `eframe`/`egui` and a custom OpenGL shader.

## Requirements

- Rust 1.100+ (edition 2024)
- A running Ollama (`ollama serve`), by default on `localhost:11434` (see Configuration)
- The model set in `MODEL` in `src/main.rs` (default `qwen3:4b`): `ollama pull qwen3:4b`
- OpenGL 3.3+ (the CRT effect is a GLSL 330 shader)

## Run

```sh
cargo run --release
```

On Wayland/X11 it opens a single window. If Ollama is unreachable a red
"NO AI CONNECTION" line is shown; start Ollama and press F5.

## Keys

| Key           | Action                                              |
|---------------|-----------------------------------------------------|
| Enter         | Send message                                        |
| Backspace     | Delete                                              |
| Mouse wheel / PgUp / PgDn | Scroll back through the log             |
| F2            | Switch phosphor colour (green / amber)              |
| F3            | Cycle text size (small / medium / large)            |
| F5            | Re-check the Ollama connection                      |

## The screen

The terminal is rendered into a pixel framebuffer with an 8x8 bitmap font (the character grid
follows the window size) and shown through a fragment shader:

- curved, rounded glass that fills the window (black outside the corners)
- phosphor bloom and afterglow, shadow mask, scanlines, slight colour fringing and corner defocus
- power-on warm-up at start, then random effects: roaming brightness bars (wobbling speed,
  any direction), CRT collapse to a line, static bursts with tearing, brightness flashes

Replies type out character by character in upper case. Tool calls show as dim `[SYS]` lines.

## Tools

The model can call tools such as `list_dir`, `read_file`, `write_file`, `find_file`,
`stat_file`, `delete_path`, `list_processes`, `manage_process`, `shell_exec_readonly`,
`npm_install`, `npm_run`, `nvm_list`, `nvm_use` and `reboot_system`.
File access is limited to a safe root, your home directory by default. Override it with:

```sh
MOTHER_SAFE_ROOT=/some/path cargo run --release
```

Treat this like giving a local model a shell: only run it with models and prompts you trust.

## Docker

A `Dockerfile` and `docker-compose.yml` are included (host networking so the container can reach
Ollama on `localhost:11434`; X11/Wayland sockets are mounted for the window). Run
`xhost +local:docker` once before `docker compose up --build`. The Docker setup is
untested with the current CRT shader; a native `cargo run --release` is the supported path.

## Configuration

Environment variables (both optional):

- `MUTHUR_OLLAMA_URL` - Ollama base URL, default `http://localhost:11434`
  (e.g. `http://<tailscale-ip-of-server>:11434` to use a server over Tailscale)
- `MUTHUR_MODEL` - model name, default `qwen3:4b`

`SYSTEM_PROMPT` (Mother's persona and tool-use instructions) is a constant at the top of `src/main.rs`.

## Install as an app (Linux)

```sh
cargo build --release
install -m755 target/release/MuThUr ~/.local/bin/muthur
```

then add a `.desktop` entry that runs `~/.local/bin/muthur` (see `muthur.ico` for an icon).

## Windows build

Cross-compiled from Linux with Docker (no Windows toolchain needed):

```sh
docker run --rm -v "$PWD":/src -w /src -e CARGO_TARGET_DIR=/src/target-win rust:1-bookworm bash -c \
  'apt-get update -qq && apt-get install -y -qq gcc-mingw-w64-x86-64 && \
   rustup target add x86_64-pc-windows-gnu && cargo build --release --target x86_64-pc-windows-gnu'
```

The result is `target-win/x86_64-pc-windows-gnu/release/MuThUr.exe` (GUI app, no console window).
Ship it with a `MuThUr.bat` that sets `MUTHUR_OLLAMA_URL` / `MUTHUR_MODEL` and starts the exe.
The shell/file tools are Linux-oriented, so only some of them work on Windows.
