# syntax=docker/dockerfile:1.6
# ---------- Build stage ----------
FROM rust:1.82-bookworm AS builder

# System deps needed to compile eframe/egui (winit, glutin, wayland/x11, fontconfig, openssl, etc.)
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config \
    libssl-dev \
    libfontconfig1-dev \
    libfreetype6-dev \
    libx11-dev \
    libxcb1-dev \
    libxkbcommon-dev \
    libxkbcommon-x11-dev \
    libwayland-dev \
    libgl1-mesa-dev \
    libegl1-mesa-dev \
    libgtk-3-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Cache deps first
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src && echo "fn main() {}" > src/main.rs \
    && cargo build --release \
    && rm -rf src target/release/deps/muthur* target/release/MuThUr* target/release/mu_th_ur* 2>/dev/null || true

# Now build with the real sources
COPY src ./src
RUN touch src/main.rs && cargo build --release

# ---------- Runtime stage ----------
FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3 \
    libfontconfig1 \
    libfreetype6 \
    libx11-6 \
    libxcb1 \
    libxkbcommon0 \
    libxkbcommon-x11-0 \
    libwayland-client0 \
    libwayland-cursor0 \
    libwayland-egl1 \
    libgl1 \
    libegl1 \
    libgtk-3-0 \
    fonts-dejavu-core \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app

# Copy the compiled binary. The binary name matches the package name in Cargo.toml (MuThUr).
COPY --from=builder /app/target/release/MuThUr /usr/local/bin/muthur

# The app talks to Ollama on the host by default.
# When running in Docker, override to reach the host machine:
#   -e OLLAMA_HOST=http://host.docker.internal:11434
ENV RUST_LOG=info

# GUI app — needs an X server / Wayland socket from the host.
#
# Linux (X11) example:
#   xhost +local:docker
#   docker build -t muthur .
#   docker run --rm -it \
#     -e DISPLAY=$DISPLAY \
#     -v /tmp/.X11-unix:/tmp/.X11-unix \
#     --network host \
#     muthur
#
# macOS / Windows: use XQuartz / VcXsrv and set DISPLAY accordingly.

ENTRYPOINT ["/usr/local/bin/muthur"]
