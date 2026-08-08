mod auth;
pub mod dto;
pub mod error;
mod handlers;

use axum::{
    routing::{get, post},
    Router,
};

use crate::domain::AppState;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(handlers::healthz))
        .route("/quote", get(handlers::quote))
        .route("/feed", post(handlers::feed))
        .with_state(state)
}
