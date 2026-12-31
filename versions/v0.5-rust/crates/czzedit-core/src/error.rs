use serde::Serialize;
use std::fmt;

#[derive(Debug, Clone, Serialize)]
pub struct AppError {
    pub code: &'static str,
    pub message: String,
}

impl AppError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn input(message: impl Into<String>) -> Self {
        Self::new("INPUT", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("NOT_FOUND", message)
    }

    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(code, message)
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self::new("STORAGE", message)
    }

    pub fn http_status(&self) -> u16 {
        match self.code {
            "INPUT" | "TIME_RANGE" | "BASIS" | "SOURCE" | "REVIEW" | "INVALID_RANGE" | "DEMO" | "PLAYBACK_UNAVAILABLE" => 400,
            "UNAUTHORIZED" | "PLAYBACK_RESTRICTED" => 403,
            "NOT_FOUND" => 404,
            "VERSION" | "OP_REUSED" | "OPEN_RANGE" | "ORDER" | "EXPORT_STALE" => 409,
            "PAYLOAD_TOO_LARGE" => 413,
            "EDITOR_BUSY" | "BUSY" => 503,
            _ => 500,
        }
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for AppError {}

impl From<rusqlite::Error> for AppError {
    fn from(err: rusqlite::Error) -> Self {
        let lower = err.to_string().to_lowercase();
        if lower.contains("locked") || lower.contains("busy") {
            Self::new("EDITOR_BUSY", "편집 저장소가 사용 중입니다. 같은 요청으로 다시 시도해 주세요.")
        } else {
            Self::storage(format!("저장소 오류: {}", err))
        }
    }
}

impl From<serde_json::Error> for AppError {
    fn from(err: serde_json::Error) -> Self {
        Self::input(format!("JSON 형식 오류: {}", err))
    }
}

impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        Self::storage(format!("파일 입출력 오류: {}", err))
    }
}

pub type Result<T> = std::result::Result<T, AppError>;
