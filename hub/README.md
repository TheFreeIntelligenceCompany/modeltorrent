# Public Discovery Hub

`Dockerfile` at the repo root builds the hub in curated mode. It accepts
announcements only for models listed in `hub/allowlist.json`.

## Approving a model

Add an entry to `hub/allowlist.json` and redeploy:

```json
[
  {
    "id": "qwen2.5-0.5b-instruct-q4_k_m",
    "name": "Qwen2.5 0.5B Instruct",
    "family": "qwen",
    "parameters": "0.5B",
    "format": "gguf",
    "quantization": "Q4_K_M",
    "license": "Apache-2.0",
    "size_bytes": 491400032,
    "infohash": "<40 hex characters from `modeltorrent info <torrent>`>"
  }
]
```

The hub refuses to start if an entry has a bad infohash, an unsupported
format, or an id that duplicates another (ignoring case).

## Notes

- `railway.json` deploys one replica, health-checked at `/v1/health`, so a
  deployment whose allowlist fails to load never replaces the running one.

- Run exactly one instance: the live seeder list is kept in memory.
- A restart empties the list until seeders check in again (within ~3 minutes).
