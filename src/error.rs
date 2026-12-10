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
        }
    }
}

/// Structured CLI error carrying a deterministic exit code and machine-readable code string.
#[derive(Debug)]
pub struct AppError {
    pub exit_code: ExitCode,
    pub message: String,
    pub hint: Option<String>,
}

impl AppError {
    pub fn new(exit_code: ExitCode, message: impl Into<String>) -> Self {
        Self {
            exit_code,
            message: message.into(),
            hint: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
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
}

#[derive(Serialize)]
struct JsonErrorEnvelope<'a> {
    error: JsonErrorBody<'a>,
}

/// Inspect an `anyhow::Error` for a typed `AppError` (defaulting to `ExitCode::General`).
pub fn classify_error(err: &anyhow::Error) -> (ExitCode, String, Option<String>) {
    if let Some(app_err) = err.downcast_ref::<AppError>() {
        return (
            app_err.exit_code,
            app_err.message.clone(),
            app_err.hint.clone(),
        );
    }
    (ExitCode::General, format!("{err:#}"), None)
}

/// Render an error cleanly for either `--json` consumers (agents/scripts) or humans.
pub fn report_error(err: &anyhow::Error, as_json: bool) -> i32 {
    let (exit_code, message, hint) = classify_error(err);
    if as_json {
        let env = JsonErrorEnvelope {
            error: JsonErrorBody {
                code: exit_code.code_str(),
                exit_code: exit_code.as_i32(),
                message: &message,
                hint: hint.as_deref(),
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
    } else {
        eprintln!("error [{}]: {}", exit_code.code_str(), message);
        if let Some(h) = hint {
            eprintln!("hint: {h}");
        }
    }
    exit_code.as_i32()
}
