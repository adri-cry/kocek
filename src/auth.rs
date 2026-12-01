use crate::error::AppError;
use crate::state::AppState;
use axum::extract::FromRequestParts;
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use uuid::Uuid;

pub const COOKIE_NAME: &str = "kocek_session";
const MAX_AGE: u64 = 7 * 24 * 60 * 60;

fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

static DUMMY_HASH: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    bcrypt::hash("kocek-dummy-password", bcrypt::DEFAULT_COST).unwrap_or_default()
});

pub async fn hash_password(password: String) -> Result<String, AppError> {
    tokio::task::spawn_blocking(move || bcrypt::hash(&password, bcrypt::DEFAULT_COST))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(|e| AppError::internal(e.to_string()))
}

pub async fn verify_password(password: String, hash: Option<String>) -> bool {
    let has_real = hash.is_some();
    let target = hash.unwrap_or_else(|| DUMMY_HASH.clone());
    if target.is_empty() {
        return false;
    }
    let matched = tokio::task::spawn_blocking(move || bcrypt::verify(&password, &target).unwrap_or(false))
        .await
        .unwrap_or(false);
    has_real && matched
}

pub async fn create_session(db: &SqlitePool, user_id: i64) -> Result<String, AppError> {
    let token = Uuid::new_v4().to_string();
    let now = crate::time::now_utc_iso();
    let expires = (crate::time::now_wib() + chrono::Duration::days(7))
        .with_timezone(&chrono::Utc)
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let _ = sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
        .bind(&now)
        .execute(db)
        .await;
    sqlx::query("INSERT INTO sessions (token, user_id, expires_at, created_at) VALUES (?, ?, ?, ?)")
        .bind(token_hash(&token)).bind(user_id).bind(expires).bind(now)
        .execute(db).await?;
    Ok(token)
}

pub async fn delete_session(db: &SqlitePool, token: &str) {
    let _ = sqlx::query("DELETE FROM sessions WHERE token = ?")
        .bind(token_hash(token)).execute(db).await;
}

pub async fn user_id_for_token(db: &SqlitePool, token: &str) -> Option<i64> {
    let now = crate::time::now_utc_iso();
    let row: Option<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM sessions WHERE token = ? AND expires_at > ?"
    ).bind(token_hash(token)).bind(now).fetch_optional(db).await.ok().flatten();
    row.map(|(id,)| id)
}

pub fn token_from_headers(headers: &HeaderMap) -> Option<String> {
    let cookie = headers.get(COOKIE)?.to_str().ok()?;
    for part in cookie.split(';') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix(COOKIE_NAME)
            && let Some(v) = v.strip_prefix('=')
        {
            return Some(v.to_string());
        }
    }
    None
}

pub fn is_https(headers: &HeaderMap) -> bool {
    if matches!(
        std::env::var("KOCEK_SECURE_COOKIE").as_deref(),
        Ok("1") | Ok("true")
    ) {
        return true;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.split(',').next().unwrap_or("").trim().eq_ignore_ascii_case("https"))
        .unwrap_or(false)
}

pub fn set_cookie(headers: &mut HeaderMap, token: &str, secure: bool) {
    let sec = if secure { "; Secure" } else { "" };
    let value = format!(
        "{}={}; Path=/; HttpOnly; SameSite=Lax{}; Max-Age={}",
        COOKIE_NAME, token, sec, MAX_AGE
    );
    if let Ok(v) = HeaderValue::from_str(&value) {
        headers.insert(SET_COOKIE, v);
    }
}

pub fn clear_cookie(headers: &mut HeaderMap, secure: bool) {
    let sec = if secure { "; Secure" } else { "" };
    let value = format!(
        "{}=; Path=/; HttpOnly; SameSite=Lax{}; Max-Age=0",
        COOKIE_NAME, sec
    );
    if let Ok(v) = HeaderValue::from_str(&value) {
        headers.insert(SET_COOKIE, v);
    }
}

/// Extractor: user yang sudah terautentikasi. Semua handler privat memakai ini.
#[derive(Debug, Clone, Copy)]
pub struct CurrentUser(pub i64);

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let token = token_from_headers(&parts.headers).ok_or(AppError::Unauthorized)?;
        let id = user_id_for_token(&state.db, &token).await.ok_or(AppError::Unauthorized)?;
        Ok(Self(id))
    }
}
