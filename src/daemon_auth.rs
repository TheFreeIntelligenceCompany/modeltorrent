//! Authentication for the daemon's loopback control API.
//!
//! Every request must (1) name a loopback host, (2) not come from a browser (no `Origin`,
//! `Sec-Fetch-Site` absent or `none`), and (3) carry `Authorization: Bearer <token>`.
//! The token lives in `daemon.token` (mode 0600, no ACL) next to the active config file
//! (`--config` / `MODELTORRENT_CONFIG`, else the default `config.json`), or comes from
//! `MODELTORRENT_DAEMON_TOKEN`.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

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
const MAX_TOKEN_LEN: usize = 256;

static CONFIG_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Record the active config file (`--config`, which clap also fills from `MODELTORRENT_CONFIG`)
/// so the daemon and its clients put and look for the token next to it. Call once at startup.
pub fn set_config_path(path: Option<PathBuf>) {
    if let Some(p) = path {
        let _ = CONFIG_PATH.set(p);
    }
}

/// `daemon.token` next to the active config file: the `--config` path, else
/// `MODELTORRENT_CONFIG`, else the default `<config dir>/modeltorrent/config.json`.
pub fn token_path() -> PathBuf {
    CONFIG_PATH
        .get()
        .cloned()
        .or_else(|| std::env::var_os("MODELTORRENT_CONFIG").filter(|v| !v.is_empty()).map(PathBuf::from))
        .unwrap_or_else(crate::config::AppConfig::config_file_path)
        .with_file_name(TOKEN_FILE)
}

fn env_token() -> Result<Option<String>> {
    match std::env::var(TOKEN_ENV) {
        Ok(v) if !v.trim().is_empty() => Ok(Some(validate(v.trim(), TOKEN_ENV)?)),
        _ => Ok(None),
    }
}

fn validate(token: &str, source: &str) -> Result<String> {
    if !(MIN_TOKEN_LEN..=MAX_TOKEN_LEN).contains(&token.len())
        || !token.bytes().all(|b| b.is_ascii_graphic())
    {
        anyhow::bail!(
            "daemon token from {source} is invalid: need {MIN_TOKEN_LEN} to {MAX_TOKEN_LEN} printable non-space characters"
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

/// Read and check an existing token file: regular file, not a symlink, owned by us, mode 0600-ish,
/// and (macOS) no ACL entries.
pub fn read_token_file(path: &Path) -> Result<String> {
    if std::fs::symlink_metadata(path).is_ok_and(|md| md.file_type().is_symlink()) {
        anyhow::bail!("refusing daemon token file {}: it is a symlink", path.display());
    }
    let file = open_nofollow(path)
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
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        let has_acl = acl::has_entries(file.as_raw_fd())
            .with_context(|| format!("failed to read the ACL of daemon token file {}", path.display()))?;
        if has_acl {
            anyhow::bail!(
                "refusing daemon token file {}: it has ACL entries, which can grant other users access despite mode 0600; run `chmod -N {}`",
                path.display(),
                path.display()
            );
        }
    }
    // Allow a trailing newline (CRLF); anything longer is refused rather than truncated.
    let limit = MAX_TOKEN_LEN + 2;
    let mut raw = String::new();
    file.take(limit as u64 + 1)
        .read_to_string(&mut raw)
        .with_context(|| format!("failed to read daemon token file {}", path.display()))?;
    if raw.len() > limit {
        anyhow::bail!(
            "refusing daemon token file {}: too long (more than {limit} bytes)",
            path.display()
        );
    }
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
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    // Random temp name, created exclusively; never unlink a name we did not create.
    let mut attempts = 0;
    let (tmp, mut f) = loop {
        let tmp = parent.join(format!(".{base}.{}.tmp", hex::encode(&random_bytes()?[..8])));
        match opts.open(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempts < 8 => attempts += 1,
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("failed to create a temp file for the daemon token in {}", parent.display())
                });
            }
        }
    };
    let write = (|| -> std::io::Result<()> {
        // Drop any ACL inherited from the directory before the token is written.
        #[cfg(target_os = "macos")]
        acl::clear(std::os::fd::AsRawFd::as_raw_fd(&f))?;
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
        // O_NONBLOCK: opening a FIFO planted at the path returns at once instead of hanging.
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    opts.open(path)
}

/// macOS extended ACLs (`chmod +a`), which grant access independently of the mode bits.
#[cfg(target_os = "macos")]
mod acl {
    use std::io;
    use std::os::raw::{c_int, c_void};

    unsafe extern "C" {
        fn acl_init(count: c_int) -> *mut c_void;
        fn acl_get_fd(fd: c_int) -> *mut c_void;
        fn acl_set_fd(fd: c_int, acl: *mut c_void) -> c_int;
        fn acl_get_entry(acl: *mut c_void, entry_id: c_int, entry: *mut *mut c_void) -> c_int;
        fn acl_free(obj: *mut c_void) -> c_int;
    }
    const ACL_FIRST_ENTRY: c_int = 0;

    /// True if the open file has at least one ACL entry.
    pub fn has_entries(fd: c_int) -> io::Result<bool> {
        // SAFETY: fd is an open descriptor; a non-null result is freed below.
        let acl = unsafe { acl_get_fd(fd) };
        if acl.is_null() {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                // No ACL, or a filesystem without ACL support.
                Some(libc::ENOENT) | Some(libc::ENOTSUP) | Some(libc::EOPNOTSUPP) => Ok(false),
                _ => Err(err),
            };
        }
        let mut entry = std::ptr::null_mut();
        // SAFETY: acl is a valid ACL from acl_get_fd; entry is a valid out-pointer.
        let found = unsafe { acl_get_entry(acl, ACL_FIRST_ENTRY, &mut entry) } == 0;
        // SAFETY: acl came from acl_get_fd and is freed once.
        unsafe { acl_free(acl) };
        Ok(found)
    }

    /// Replace the open file's ACL with an empty one (drops inherited entries).
    pub fn clear(fd: c_int) -> io::Result<()> {
        // SAFETY: acl_init has no preconditions; a non-null result is freed below.
        let acl = unsafe { acl_init(0) };
        if acl.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd is open and acl is a valid empty ACL.
        let rc = unsafe { acl_set_fd(fd, acl) };
        let err = io::Error::last_os_error();
        // SAFETY: acl came from acl_init and is freed once.
        unsafe { acl_free(acl) };
        if rc == 0 { Ok(()) } else { Err(err) }
    }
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

/// True if `url` is an http(s) URL whose host is a loopback IP literal (127.0.0.0/8 or `[::1]`).
/// Names, including `localhost`, do not count: the client pins `localhost` to 127.0.0.1 instead.
pub fn is_loopback_url(url: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.host_str().is_some_and(|h| {
                h.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
                    || h.strip_prefix('[')
                        .and_then(|h| h.strip_suffix(']'))
                        .is_some_and(|h| h.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback()))
            })
    })
}

/// Rewrite a `localhost` host to 127.0.0.1 so the client never depends on name resolution.
pub fn pin_localhost(url: &str) -> String {
    let url = url.trim_end_matches('/');
    match reqwest::Url::parse(url) {
        Ok(mut u) if u.host_str().is_some_and(|h| h.eq_ignore_ascii_case("localhost")) => {
            if u.set_host(Some("127.0.0.1")).is_ok() {
                return u.as_str().trim_end_matches('/').to_string();
            }
            url.to_string()
        }
        _ => url.to_string(),
    }
}

/// Check that the auto-loaded local token (env or token file) may be sent to `url`: it must be a
/// loopback IP literal, and when `trusted` is set (a URL an MCP caller supplied), the same host
/// and port as that configured daemon URL, so another local user's listener never receives it.
pub fn check_local_token_target(url: &str, trusted: Option<&str>) -> Result<()> {
    if !is_loopback_url(url) {
        anyhow::bail!(
            "refusing to send the local daemon token to non-loopback URL {url}; reach remote daemons through an SSH tunnel to 127.0.0.1"
        );
    }
    if let Some(trusted) = trusted {
        let origin = |s: &str| {
            reqwest::Url::parse(s)
                .ok()
                .map(|u| (u.host_str().map(str::to_owned), u.port_or_known_default()))
        };
        if origin(url) != origin(trusted) {
            anyhow::bail!(
                "refusing to send the local daemon token to {url}: a caller-supplied daemon URL must match the configured daemon at {trusted}"
            );
        }
    }
    Ok(())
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
    // HTTP/1.x must carry exactly one Host header; only HTTP/2 may rely on :authority alone.
    let hosts: Vec<_> = headers.get_all(header::HOST).iter().collect();
    let authority = req.uri().authority().map(|a| a.as_str());
    let http1 = req.version() < axum::http::Version::HTTP_2;
    let host_ok = hosts.len() <= 1
        && (hosts.len() == 1 || (!http1 && authority.is_some()))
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
        assert!(!is_loopback_url("http://localhost:7878"));
        assert!(!is_loopback_url("http://203.0.113.1:7878"));
        assert_eq!(pin_localhost("http://LOCALHOST:7878/"), "http://127.0.0.1:7878");
        assert_eq!(pin_localhost("http://[::1]:7878"), "http://[::1]:7878");
        assert!(check_local_token_target("http://127.0.0.1:7878", Some("http://127.0.0.1:7878")).is_ok());
        assert!(check_local_token_target("http://127.0.0.1:9999", Some("http://127.0.0.1:7878")).is_err());
        assert!(check_local_token_target("http://[::1]:7878", Some("http://127.0.0.1:7878")).is_err());
        assert!(check_local_token_target("http://127.0.0.1:9999", None).is_ok());
        assert!(!is_loopback_url("http://localhost.evil.com"));
        assert!(tokens_match("abc", "abc"));
        assert!(!tokens_match("abd", "abc"));
        assert!(!tokens_match("ab", "abc"));
    }
}
