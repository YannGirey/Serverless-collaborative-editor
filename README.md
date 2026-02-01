# Decentralized Collaborative Text Editor

A serverless, real-time collaborative text editor built with Rust, WebAssembly, and CRDTs.

This project demonstrates a Peer-to-Peer (P2P) architecture where users communicate directly via WebRTC, ensuring eventual consistency without a central authority storing the data.

## Key Features

- Decentralized: No central database. Data lives on the clients.
- Real-Time Collaboration: Low-latency syncing using WebRTC data channels.
- Conflict-Free: Uses a custom CRDT (Conflict-free Replicated Data Type) implementation to handle concurrent edits and network delays deterministically.
- High Performance: Frontend logic compiled to WebAssembly (Wasm) for near-native speed.

## Tech Stack

- **Language**: Rust
- **Frontend**: Yew (WASM framework)
- **Networking**: WebRTC, Matchbox (Signaling)
- **Build Tool**: Trunk
- Algorithm: Custom Sequence CRDT (inspired by the **FugueMax** algorithm to handle complex interleaving)

## Prerequisites

Ensure you have the following installed on your system:

1. Rust & Cargo: [Install Rust](https://www.rust-lang.org/tools/install)
2. Trunk (WASM bundler):
   `cargo install trunk`
3. Matchbox Server (WebRTC Signaling):
   `cargo install matchbox_server`
4. Ngrok (For public tunneling): [Download Ngrok](https://ngrok.com/download)

## Configuration

Ensure a Trunk.toml file exists at the project root to proxy WebSocket connections correctly. It should contain:

```toml
[build]
target = "index.html"

[[proxy]]
rewrite = "/room_demo"
backend = "ws://127.0.0.1:3536/room_demo"
ws = true
```

## Running the Project

Open three separate terminal windows and execute the following commands in order:

### 1. Start the Signaling Server
This server helps peers find each other (exchange ICE candidates) but does not store text.

```bash
matchbox_server
```

### 2. Build and Serve the Frontend
This compiles the Rust code to WASM and hosts the application locally.

```bash
trunk serve --release
```

### 3. Expose to the Internet
To allow remote devices (like a phone) to connect, use Ngrok to tunnel your local port (default 8080).

```bash
ngrok http 8080
```
Note: If you have a specific ngrok config file, you can use `ngrok start --all` instead.

## How to Use

1. Copy the HTTPS forwarding URL provided by the Ngrok terminal (e.g., [https://your-domain.ngrok-free.app](https://your-domain.ngrok-free.app)).
2. Open this URL in your browser.
3. Open the same URL on a second device (smartphone,another computer or other browser).
4. Type on one device and observe the synchronization in real-time!

---
Project created as part of a Rust engineering coursework.