//! Authentication for the daemon's loopback control API.
//!
//! Every request must (1) name a loopback host, (2) not come from a browser (no `Origin`,
//! `Sec-Fetch-Site` absent or `none`), and (3) carry `Authorization: Bearer <token>`.
//! The token lives next to `config.json` in `daemon.token` (mode 0600), or comes from
//! `MODELTORRENT_DAEMON_TOKEN`.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use sha2::{Digest, Sha256};

/// Environment variable that overrides the token file (daemon and clients).
pub const TOKEN_ENV: &str = "MODELTORRENT_DAEMON_TOKEN";
const TOKEN_FILE: &str = "daemon.token";
const MIN_TOKEN_LEN: usize = 32;

/// `<config dir>/modeltorrent/daemon.token`, next to the default `config.json`.
pub fn token_path() -> PathBuf {
    crate::config::AppConfig::config_file_path().with_file_name(TOKEN_FILE)
}

fn env_token() -> Result<Option<String>> {
    match std::env::var(TOKEN_ENV) {
        Ok(v) if !v.trim().is_empty() => Ok(Some(validate(v.trim(), TOKEN_ENV)?)),
        _ => Ok(None),
    }
}

fn validate(token: &str, source: &str) -> Result<String> {
    if token.len() < MIN_TOKEN_LEN || !token.bytes().all(|b| b.is_ascii_graphic()) {
        anyhow::bail!(
            "daemon token from {source} is invalid: need at least {MIN_TOKEN_LEN} printable non-space characters"
        );
    }
    Ok(token.to_string())
}

/// Token the daemon enforces: `MODELTORRENT_DAEMON_TOKEN`, else the token file (created if missing).
pub fn server_token() -> Result<String> {
    match env_token()? {
        Some(t) => Ok(t),
        None => load_or_create_token(&token_path()),
    }
}

/// Token a client sends: `MODELTORRENT_DAEMON_TOKEN`, else the token file (never created).
pub fn client_token() -> Result<String> {
    if let Some(t) = env_token()? {
        return Ok(t);
    }
    let path = token_path();
    read_token_file(&path).with_context(|| {
        format!(
            "cannot read the daemon token at {}; the daemon is not running (start it with `modeltorrent daemon start`, which creates the token) or the token file is unreadable. You can also set {TOKEN_ENV}",
            path.display()
        )
    })
}

/// Read and check an existing token file: regular file, not a symlink, owned by us, mode 0600-ish.
pub fn read_token_file(path: &Path) -> Result<String> {
    if let Ok(md) = std::fs::symlink_metadata(path) {
        if md.file_type().is_symlink() {
            anyhow::bail!("refusing daemon token file {}: it is a symlink", path.display());
        }
    }
    let mut file = open_nofollow(path)
        .with_context(|| format!("failed to open daemon token file {}", path.display()))?;
    // Checks run on the opened descriptor (fstat), so a swapped path cannot slip through.
    let md = file
        .metadata()
        .with_context(|| format!("failed to stat daemon token file {}", path.display()))?;
    if !md.is_file() {
        anyhow::bail!("refusing daemon token file {}: not a regular file", path.display());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        if md.uid() != euid {
            anyhow::bail!(
                "refusing daemon token file {}: owned by uid {}, not the current user (uid {euid})",
                path.display(),
                md.uid()
            );
        }
        if md.mode() & 0o077 != 0 {
            anyhow::bail!(
                "refusing daemon token file {}: insecure permissions {:o} (group/other can access it); run `chmod 600 {}`",
                path.display(),
                md.mode() & 0o777,
                path.display()
            );
        }
    }
    let mut raw = String::new();
    file.take(4096)
        .read_to_string(&mut raw)
        .with_context(|| format!("failed to read daemon token file {}", path.display()))?;
    validate(raw.trim(), &path.display().to_string())
}

/// Load the token file, or create it atomically (0600 temp file, then hard-link into place
/// so a concurrent creator's token is never overwritten).
pub fn load_or_create_token(path: &Path) -> Result<String> {
    if std::fs::symlink_metadata(path).is_ok() {
        return read_token_file(path);
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory {}", parent.display()))?;

    let token = hex::encode(random_bytes()?);
    let base = path.file_name().and_then(|n| n.to_str()).unwrap_or(TOKEN_FILE);
    let tmp = parent.join(format!(".{base}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let write = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(token.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()
    })();
    let linked = write.and_then(|_| std::fs::hard_link(&tmp, path));
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => {}
        // Another process created it first: use theirs.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => {
            return Err(e)
                .with_context(|| format!("failed to create daemon token file {}", path.display()));
        }
    }
    read_token_file(path)
}

fn open_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

fn random_bytes() -> Result<[u8; 32]> {
    let mut buf = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .context("failed to read 32 random bytes from /dev/urandom for the daemon token")?;
    Ok(buf)
}

/// True if `host` (a Host header / URI authority, port optional) names a loopback address.
pub fn is_loopback_host(host: &str) -> bool {
    let (name, after, v6) = if let Some(rest) = host.strip_prefix('[') {
        let Some((inner, after)) = rest.split_once(']') else {
            return false;
        };
        (inner, after, true)
    } else {
        let i = host.find(':').unwrap_or(host.len());
        (&host[..i], &host[i..], false)
    };
    let port_ok = after.is_empty()
        || after.strip_prefix(':').is_some_and(|p| {
            !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit())
        });
    port_ok
        && if v6 {
            name.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback())
        } else {
            name.eq_ignore_ascii_case("localhost")
                || name.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
        }
}

/// True if `url` is an http(s) URL whose host is loopback (where the local token may be sent).
pub fn is_loopback_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(is_loopback_host)
    })
}

fn reject(status: StatusCode, msg: &str) -> Response {
    (status, Json(serde_json::json!({ "error": msg }))).into_response()
}

fn tokens_match(given: &str, expected: &str) -> bool {
    // Compare fixed-size digests so neither length nor content leaks through timing.
    let a = Sha256::digest(given.as_bytes());
    let b = Sha256::digest(expected.as_bytes());
    let diff = a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

/// axum middleware enforcing loopback Host, no browser origin, and the bearer token.
pub async fn require_auth(State(token): State<Arc<String>>, req: Request, next: Next) -> Response {
    let headers = req.headers();

    // Host: every Host header and any URI authority (HTTP/2 :authority) must be loopback,
    // and at least one must be present. This defeats DNS rebinding.
    let hosts: Vec<_> = headers.get_all(header::HOST).iter().collect();
    let authority = req.uri().authority().map(|a| a.as_str());
    let host_ok = hosts.len() <= 1
        && (!hosts.is_empty() || authority.is_some())
        && hosts
            .iter()
            .all(|h| h.to_str().is_ok_and(is_loopback_host))
        && authority.is_none_or(is_loopback_host);
    if !host_ok {
        return reject(StatusCode::FORBIDDEN, "forbidden: Host must be a loopback address");
    }

    // Browsers: any Origin header, or fetch metadata other than a user-typed navigation.
    let browser = headers.contains_key(header::ORIGIN)
        || headers
            .get_all("sec-fetch-site")
            .iter()
            .any(|v| v.as_bytes() != b"none");
    if browser {
        return reject(StatusCode::FORBIDDEN, "forbidden: browser requests are not allowed");
    }

    let auths: Vec<_> = headers.get_all(header::AUTHORIZATION).iter().collect();
    let authorized = auths.len() == 1
        && auths[0]
            .to_str()
            .ok()
            .and_then(|v| {
                let (scheme, cred) = v.split_once(' ')?;
                scheme.eq_ignore_ascii_case("bearer").then(|| cred.trim())
            })
            .is_some_and(|cred| tokens_match(cred, &token));
    if !authorized {
        return reject(StatusCode::UNAUTHORIZED, "unauthorized: missing or invalid daemon token");
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_host_parsing() {
        for ok in ["127.0.0.1", "127.0.0.1:7878", "localhost", "LOCALHOST:1", "[::1]", "[::1]:7878", "127.1.2.3"] {
            assert!(is_loopback_host(ok), "{ok}");
        }
        for bad in [
            "", "evil.com", "localhost.", "localhost.evil.com", "127.0.0.1.evil.com", "[::1]x",
            "[::1]:", "127.0.0.1:", "127.0.0.1:99999a", "::1", "[::ffff:127.0.0.1]", "0.0.0.0",
            "[::1", "localhost:80:80", "user@localhost",
        ] {
            assert!(!is_loopback_host(bad), "{bad}");
        }
        assert!(is_loopback_url("http://127.0.0.1:7878"));
        assert!(is_loopback_url("http://[::1]:7878/"));
        assert!(is_loopback_url("http://localhost:7878"));
        assert!(!is_loopback_url("http://203.0.113.1:7878"));
        assert!(!is_loopback_url("http://localhost.evil.com"));
        assert!(tokens_match("abc", "abc"));
        assert!(!tokens_match("abd", "abc"));
        assert!(!tokens_match("ab", "abc"));
    }
}
