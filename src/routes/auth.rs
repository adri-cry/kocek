use crate::auth::{self, CurrentUser};
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::views::render;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};

/// Konteks halaman auth (publik): sengaja tidak pakai `base_ctx` karena belum login.
/// `user`/`bulan`/`tahun` diisi dummy supaya base.html tidak menerima undefined.
fn page_ctx(error: Option<&str>, registration_open: bool) -> Map<String, Value> {
    let mut ctx = Map::new();
    ctx.insert("user".into(), json!({ "id": null, "email": "", "nama": "" }));
    ctx.insert("bulan".into(), json!(crate::time::current_month_wib()));
    ctx.insert(
        "tahun".into(),
        json!(crate::time::now_wib().format("%Y").to_string().parse::<i32>().unwrap_or(0)),
    );
    ctx.insert("error".into(), match error { Some(e) => json!(e), None => Value::Null });
    ctx.insert("registration_open".into(), json!(registration_open));
    ctx
}

fn error_page(state: &AppState, template: &str, msg: &str, registration_open: bool) -> AppResult<Response> {
    Ok(render(state, template, page_ctx(Some(msg), registration_open))?.into_response())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/login", get(login_page).post(login_submit))
        .route("/register", get(register_page).post(register_submit))
        .route("/logout", post(logout))
        .route("/me", get(me))
}

async fn is_registration_open(db: &sqlx::SqlitePool) -> AppResult<bool> {
    if registration_explicitly_enabled() {
        return Ok(true);
    }
    let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(db)
        .await?;
    Ok(count.0 == 0)
}

pub async fn login_page(State(state): State<AppState>) -> AppResult<Html<String>> {
    let open = is_registration_open(&state.db).await?;
    render(&state, "login.html", page_ctx(None, open))
}

pub async fn register_page(State(state): State<AppState>) -> AppResult<Html<String>> {
    let open = is_registration_open(&state.db).await?;
    let err = if open { None } else { Some("Pendaftaran akun baru ditutup.") };
    render(&state, "register.html", page_ctx(err, open))
}

#[derive(Debug, Deserialize)]
pub struct LoginForm {
    pub email: String,
    pub password: String,
}

pub async fn login_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> AppResult<Response> {
    let ident = form.email.trim().to_lowercase();
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT id, password_hash FROM users WHERE email = ? OR username = ? LIMIT 1",
    )
    .bind(&ident)
    .bind(&ident)
    .fetch_optional(&state.db)
    .await?;

    let valid = auth::verify_password(form.password, row.as_ref().map(|(_, h)| h.clone())).await;
    let Some((user_id, _)) = row.filter(|_| valid) else {
        let open = is_registration_open(&state.db).await?;
        return error_page(&state, "login.html", "Email atau kata sandi salah.", open);
    };

    let token = auth::create_session(&state.db, user_id).await?;
    let mut resp = Redirect::to("/").into_response();
    auth::set_cookie(resp.headers_mut(), &token, auth::is_https(&headers));
    Ok(resp)
}

#[derive(Debug, Deserialize)]
pub struct RegisterForm {
    pub email: String,
    pub nama: String,
    pub password: String,
}

fn registration_explicitly_enabled() -> bool {
    matches!(
        std::env::var("KOCEK_ALLOW_REGISTRATION").as_deref(),
        Ok("1") | Ok("true")
    )
}

pub async fn register_submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<RegisterForm>,
) -> AppResult<Response> {
    // Izinkan registrasi pertama saat DB masih kosong; setelah itu butuh KOCEK_ALLOW_REGISTRATION=1
    // supaya perangkat/akun lain di Tailnet tidak bisa mendaftar sembarangan.
    if !is_registration_open(&state.db).await? {
        return error_page(&state, "register.html", "Pendaftaran akun baru ditutup.", false);
    }

    let email = form.email.trim().to_lowercase();
    let nama = form.nama.trim().to_string();
    if email.is_empty() || nama.is_empty() || form.password.is_empty() {
        return error_page(&state, "register.html", "Semua field wajib diisi.", true);
    }
    if form.password.chars().count() < 8 {
        return error_page(&state, "register.html", "Kata sandi minimal 8 karakter.", true);
    }

    let dup: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM users WHERE email = ? OR username = ? LIMIT 1")
            .bind(&email)
            .bind(&nama)
            .fetch_optional(&state.db)
            .await?;
    if dup.is_some() {
        return error_page(&state, "register.html", "Email atau username sudah terdaftar.", true);
    }

    let hash = auth::hash_password(form.password).await?;
    let now = crate::time::now_utc_iso();
    let result = sqlx::query(
        "INSERT INTO users (email, username, password_hash, created_at) VALUES (?, ?, ?, ?)",
    )
    .bind(&email)
    .bind(&nama)
    .bind(hash)
    .bind(now)
    .execute(&state.db)
    .await;

    let result = match result {
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return error_page(&state, "register.html", "Email atau username sudah terdaftar.", true);
        }
        Err(e) => return Err(e.into()),
        Ok(r) => r,
    };

    let user_id = result.last_insert_rowid();
    // Kategori default supaya form budget & transaksi langsung bisa dipakai.
    crate::services::ledger::ensure_default_categories(&state.db, user_id).await?;

    let token = auth::create_session(&state.db, user_id).await?;
    let mut resp = Redirect::to("/").into_response();
    auth::set_cookie(resp.headers_mut(), &token, auth::is_https(&headers));
    Ok(resp)
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> AppResult<Response> {
    if let Some(token) = auth::token_from_headers(&headers) {
        auth::delete_session(&state.db, &token).await;
    }
    let mut resp = Redirect::to("/auth/login").into_response();
    auth::clear_cookie(resp.headers_mut(), auth::is_https(&headers));
    Ok(resp)
}

pub async fn me(State(state): State<AppState>, CurrentUser(uid): CurrentUser) -> AppResult<Response> {
    let row: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT email, username FROM users WHERE id = ?")
            .bind(uid)
            .fetch_optional(&state.db)
            .await?;
    let (email, username) = row.ok_or(AppError::Unauthorized)?;
    Ok(Json(json!({
        "id": uid,
        "email": email,
        "nama": username.unwrap_or_default(),
    }))
    .into_response())
}
