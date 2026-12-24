// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use meridian_auth::AuthError;
use meridian_engine::EngineError;
use meridian_secrets::SecretError;
use meridian_triggers::TriggerError;
use serde_json::json;
use tracing::error;

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, message)
    }

    pub fn not_found(what: impl std::fmt::Display) -> Self {
        Self::new(StatusCode::NOT_FOUND, format!("{what} not found"))
    }

    /// The details go to the log, not to the caller.
    fn internal(e: &dyn std::fmt::Display) -> Self {
        error!(error = %e, "a request failed");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
    }
}

impl From<EngineError> for ApiError {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::NotFound(_) => Self::new(StatusCode::NOT_FOUND, e.to_string()),
            EngineError::Conflict(message) => Self::new(StatusCode::CONFLICT, message),
            EngineError::LimitReached(_) => Self::new(StatusCode::TOO_MANY_REQUESTS, e.to_string()),
            EngineError::Frozen => Self::new(StatusCode::LOCKED, e.to_string()),
            EngineError::Invalid(message) => Self::invalid(message),
            _ => Self::internal(&e),
        }
    }
}

impl From<SecretError> for ApiError {
    fn from(e: SecretError) -> Self {
        match e {
            SecretError::NotFound(_) => Self::new(StatusCode::NOT_FOUND, e.to_string()),
            SecretError::Invalid(message) => Self::invalid(message),
            SecretError::Engine(e) => e.into(),
            SecretError::Decrypt => Self::internal(&e),
        }
    }
}

impl From<TriggerError> for ApiError {
    fn from(e: TriggerError) -> Self {
        match e {
            TriggerError::Invalid(message) => Self::invalid(message),
            TriggerError::Refused => Self::new(StatusCode::FORBIDDEN, e.to_string()),
            TriggerError::Engine(e) => e.into(),
            TriggerError::Secret(e) => e.into(),
            TriggerError::Bus(_) => Self::internal(&e),
        }
    }
}

impl From<AuthError> for ApiError {
    fn from(e: AuthError) -> Self {
        match e {
            AuthError::Unauthenticated(reason) => Self::new(StatusCode::UNAUTHORIZED, reason),
            AuthError::Provider(_) => {
                error!(error = %e, "could not verify a token");
                Self::new(StatusCode::SERVICE_UNAVAILABLE, "the identity provider is unavailable")
            }
            AuthError::Engine(e) => e.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (self.status, Json(json!({ "error": self.message }))).into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }
}
