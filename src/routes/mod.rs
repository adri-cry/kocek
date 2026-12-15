pub mod accounts;
pub mod ai;
pub mod auth;
pub mod budget;
pub mod calendar;
pub mod categories;
pub mod couple;
pub mod dashboard;
pub mod goals;
pub mod inbox;
pub mod loans;
pub mod recurring;
pub mod receivables;
pub mod reports;
pub mod settings;
pub mod transactions;

use crate::state::AppState;
use axum::extract::Request;
use axum::http::header::{CACHE_CONTROL, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS};
use axum::http::HeaderValue;
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::get;
use axum::Router;

pub async fn security_headers(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let is_static = path.starts_with("/static/");
    let is_sw = path == "/sw.js";
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    if is_sw {
        h.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    } else if is_static {
        h.insert(CACHE_CONTROL, HeaderValue::from_static("public, max-age=0, must-revalidate"));
    } else if !is_static {
        h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    res
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/health", get(|| async { "ok" }))
        .nest("/auth", auth::routes())
        .merge(dashboard::routes())
        .nest("/akun", accounts::routes())
        .nest("/ai", ai::routes())
        .nest("/couple", couple::routes())
        .nest("/inbox", inbox::routes())
        .nest("/api/webhook", inbox::webhook_routes())
        .nest("/transaksi", transactions::routes())
        .nest("/kategori", categories::routes())
        .nest("/kalender", calendar::routes())
        .nest("/cicilan", loans::routes())
        .nest("/piutang", receivables::routes())
        .nest("/budget", budget::routes())
        .nest("/goals", goals::routes())
        .nest("/recurring", recurring::routes())
        .nest("/laporan", reports::routes())
        .nest("/settings", settings::routes())
        .layer(middleware::from_fn(security_headers))
}
