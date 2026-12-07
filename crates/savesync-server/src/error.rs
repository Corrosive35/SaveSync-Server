use std::io;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use savesync_core::Sha256;
use savesync_core::api::{ConflictBody, ErrorBody, ErrorCode, SnapshotSummary};

#[derive(Debug)]
pub enum ApiError {
    Plain { status: StatusCode, body: ErrorBody },
    Conflict(Box<ConflictBody>),
}

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        let status = StatusCode::from_u16(code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        Self::with_status(status, code, message)
    }

    pub fn with_status(status: StatusCode, code: ErrorCode, message: impl Into<String>) -> Self {
        Self::Plain {
            status,
            body: ErrorBody::new(code, message),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::BadRequest, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }

    pub fn unauthorized() -> Self {
        Self::new(ErrorCode::Unauthorized, "authentification requise")
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Forbidden, message)
    }

    pub fn insufficient_storage(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InsufficientStorage, message)
    }

    pub fn missing_blobs(missing: Vec<Sha256>) -> Self {
        let mut error = Self::new(
            ErrorCode::MissingBlobs,
            format!("{} blob(s) absent(s) du serveur", missing.len()),
        );
        if let Self::Plain { body, .. } = &mut error {
            body.missing = missing;
        }
        error
    }

    pub fn offset_mismatch(offset: u64) -> Self {
        let mut error = Self::new(
            ErrorCode::UploadOffsetMismatch,
            format!("reprendre l'envoi à l'octet {offset}"),
        );
        if let Self::Plain { body, .. } = &mut error {
            body.offset = Some(offset);
        }
        error
    }

    pub fn head_moved(head: SnapshotSummary) -> Self {
        Self::Conflict(Box::new(ConflictBody {
            code: ErrorCode::HeadMoved,
            message: format!("la version actuelle du jeu est maintenant la n° {}", head.seq),
            head,
        }))
    }

    pub fn internal(context: &str, error: impl std::fmt::Display) -> Self {
        tracing::error!("{context} : {error}");
        Self::new(ErrorCode::Internal, "erreur interne du serveur (voir ses journaux)")
    }

    pub fn io(context: &str, error: &io::Error) -> Self {
        if error.kind() == io::ErrorKind::StorageFull {
            tracing::warn!("{context} : disque plein");
            Self::insufficient_storage("plus assez d'espace sur le serveur")
        } else {
            Self::internal(context, error)
        }
    }

    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Plain { body, .. } => body.code,
            Self::Conflict(body) => body.code,
        }
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(error: rusqlite::Error) -> Self {
        Self::internal("base de données", error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        match self {
            Self::Plain { status, body } => (status, Json(body)).into_response(),
            Self::Conflict(body) => (StatusCode::CONFLICT, Json(*body)).into_response(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_follows_the_code() {
        assert_eq!(ApiError::bad_request("x").code(), ErrorCode::BadRequest);
        let full = ApiError::io("écriture", &io::Error::from(io::ErrorKind::StorageFull));
        assert_eq!(full.code(), ErrorCode::InsufficientStorage);
        let response = ApiError::missing_blobs(vec![Sha256::digest(b"x")]).into_response();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}
