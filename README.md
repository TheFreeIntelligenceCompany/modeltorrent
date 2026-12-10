# ModelTorrent

**ModelTorrent** is a high-performance, cross-platform (Linux & macOS) Rust CLI for discovering, downloading, verifying, and seeding **OpenWeight** AI/ML models over modern BitTorrent.

Built on [`librqbit`](https://github.com/ikatson/rqbit), ModelTorrent combines the peer-to-peer simplicity of classic file-sharing tools with OpenWeight-aware tooling:
- **Modern BitTorrent Engine**: Pure Rust async I/O (`tokio`), DHT, uTP, UPnP, Local Service Discovery (LSD), HTTP/UDP trackers, magnet links, fastresume, and selective file downloads.
- **OpenWeight Model Catalog**: Search and filter OpenWeight models (Llama, Qwen, DeepSeek, Mistral, Gemma, Phi, Whisper, FLUX, etc.) by architecture family, format (`gguf`, `safetensors`), quantization (`Q4_K_M`, `BF16`, `FP8`, ...), license, and size — plus custom community JSON catalog feeds.
- **OpenWeight Manifest & Integrity Verification**: Automatic SHA-256 manifest (`modeltorrent.json`) generation, GGUF/SafeTensors header validation, and post-download cryptographic verification.
- **Library-First Architecture**: Clean `modeltorrent` Rust library crate ready to power a future TUI, desktop GUI, or web interface.

## Commands

```bash
# Search the OpenWeight model catalog
modeltorrent search llama --format gguf --quant Q4_K_M

# Inspect a .torrent file, magnet link, or catalog entry
modeltorrent info llama-3.3-70b-instruct-gguf

# Download an OpenWeight model (optionally filtering files by regex)
modeltorrent get <id-or-magnet-or-torrent> --output ./models --only "Q4_K_M" --seed

# Package a local OpenWeight model directory into a .torrent + SHA-256 manifest (and optionally seed)
modeltorrent publish ./my-openweight-model --license "Apache-2.0" --seed

# Seed an existing OpenWeight model directory or .torrent file
modeltorrent seed ./my-openweight-model

# Verify downloaded OpenWeight model weights against modeltorrent.json
modeltorrent verify ./my-openweight-model

# List local OpenWeight models and manage community catalogs
modeltorrent list
modeltorrent catalog list
```

## License

Dual-licensed under MIT or Apache-2.0. ModelTorrent is designed exclusively for distributing legitimate **OpenWeight** AI/ML models under their respective open licenses.
