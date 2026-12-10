use serde::Serialize;

/// Deterministic exit codes for ModelTorrent (documented in `modeltorrent guide` & `schema`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum ExitCode {
    Success = 0,
    General = 1,
    Usage = 2,
    VerificationFailed = 3,
    NotFound = 4,
    Interrupted = 130,
}

impl ExitCode {
    pub fn as_i32(self) -> i32 {
        self as i32
    }

    pub fn code_str(self) -> &'static str {
        match self {
            ExitCode::Success => "ok",
            ExitCode::General => "runtime_error",
            ExitCode::Usage => "usage_error",
            ExitCode::VerificationFailed => "verification_failed",
            ExitCode::NotFound => "not_found",
            ExitCode::Interrupted => "interrupted",
        }
    }
}

/// Structured CLI error carrying a deterministic exit code, machine-readable code string,
/// optional hint, and optional structured details (e.g., a failed `VerificationReport`).
#[derive(Debug)]
pub struct AppError {
    pub exit_code: ExitCode,
    pub message: String,
    pub hint: Option<String>,
    pub details: Option<serde_json::Value>,
}

impl AppError {
    pub fn new(exit_code: ExitCode, message: impl Into<String>) -> Self {
        Self {
            exit_code,
            message: message.into(),
            hint: None,
            details: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn usage(msg: impl Into<String>) -> Self {
        Self::new(ExitCode::Usage, msg)
    }

    pub fn not_found(msg: impl Into<String>) -> Self {
        Self::new(ExitCode::NotFound, msg)
    }

    pub fn verification_failed(msg: impl Into<String>) -> Self {
        Self::new(ExitCode::VerificationFailed, msg)
    }

    pub fn interrupted(msg: impl Into<String>) -> Self {
        Self::new(ExitCode::Interrupted, msg)
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for AppError {}

#[derive(Serialize)]
struct JsonErrorBody<'a> {
    code: &'a str,
    exit_code: i32,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<&'a serde_json::Value>,
}

#[derive(Serialize)]
struct JsonErrorEnvelope<'a> {
    error: JsonErrorBody<'a>,
}

/// Inspect an `anyhow::Error` for a typed `AppError` (defaulting to `ExitCode::General`).
pub fn classify_error(
    err: &anyhow::Error,
) -> (ExitCode, String, Option<String>, Option<serde_json::Value>) {
    if let Some(app_err) = err.downcast_ref::<AppError>() {
        return (
            app_err.exit_code,
            app_err.message.clone(),
            app_err.hint.clone(),
            app_err.details.clone(),
        );
    }
    (ExitCode::General, format!("{err:#}"), None, None)
}

/// Render an error cleanly as a SINGLE JSON document when `--json` is active,
/// or as a one-line NDJSON error event when `--ndjson` is active, or human text otherwise.
pub fn report_error(err: &anyhow::Error, as_json: bool, as_ndjson: bool) -> i32 {
    let (exit_code, message, hint, details) = classify_error(err);
    if as_json {
        let env = JsonErrorEnvelope {
            error: JsonErrorBody {
                code: exit_code.code_str(),
                exit_code: exit_code.as_i32(),
                message: &message,
                hint: hint.as_deref(),
                details: details.as_ref(),
            },
        };
        if let Ok(serialized) = serde_json::to_string_pretty(&env) {
            println!("{serialized}");
        }
        eprintln!(
            "modeltorrent: error {}: {}",
            exit_code.code_str(),
            message
        );
    } else if as_ndjson {
        let line = serde_json::json!({
            "event": "error",
            "code": exit_code.code_str(),
            "exit_code": exit_code.as_i32(),
            "message": message,
            "hint": hint,
            "details": details,
        });
        if let Ok(s) = serde_json::to_string(&line) {
            println!("{s}");
        }
        eprintln!(
            "modeltorrent: error {}: {}",
            exit_code.code_str(),
            message
        );
    } else {
        eprintln!("error [{}]: {}", exit_code.code_str(), message);
        if let Some(h) = hint {
            eprintln!("hint: {h}");
        }
    }
    exit_code.as_i32()
}
