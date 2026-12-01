use crate::auth::{self, CurrentUser};
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::views::render;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};

fn page_ctx(
    error: Option<&str>,
    registration_open: bool,
    invite_kode: Option<&str>,
    invite_space_nama: Option<&str>,
) -> Map<String, Value> {
    let mut ctx = Map::new();
    ctx.insert("user".into(), json!({ "id": null, "email": "", "nama": "" }));
    ctx.insert("bulan".into(), json!(crate::time::current_month_wib()));
    ctx.insert(
        "tahun".into(),
        json!(crate::time::now_wib().format("%Y").to_string().parse::<i32>().unwrap_or(0)),
    );
    ctx.insert(
        "error".into(),
        match error {
            Some(e) => json!(e),
            None => Value::Null,
        },
    );
    ctx.insert("registration_open".into(), json!(registration_open));
    ctx.insert("invite_kode".into(), json!(invite_kode.unwrap_or("")));
    ctx.insert("invite_space_nama".into(), json!(invite_space_nama));
    ctx
}

fn error_page(
    state: &AppState,
    template: &str,
    msg: &str,
    registration_open: bool,
    invite_kode: Option<&str>,
    invite_space_nama: Option<&str>,
) -> AppResult<Response> {
    Ok(render(
        state,
        template,
        page_ctx(Some(msg), registration_open, invite_kode, invite_space_nama),
    )?
    .into_response())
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
    let count: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM users WHERE password_hash != '!'")
            .fetch_one(db)
            .await?;
    Ok(count.0 == 0)
}

/// Cek apakah kode undangan 6 digit Couple valid, belum kedaluwarsa, dan slot anggota < 2.
pub async fn find_valid_invite(
    db: &sqlx::SqlitePool,
    raw_kode: Option<&str>,
) -> AppResult<Option<(i64, String, String)>> {
    let Some(kode) = raw_kode
        .map(|s| s.chars().filter(|c| c.is_ascii_digit()).collect::<String>())
        .filter(|s| s.len() == 6)
    else {
        return Ok(None);
    };
    let now = crate::time::now_utc_iso();
    let row: Option<(i64, String, i64)> = sqlx::query_as(
        "SELECT cs.id, cs.nama, \
                (SELECT COUNT(*) FROM couple_members cm WHERE cm.space_id = cs.id) \
         FROM couple_spaces cs \
         WHERE cs.invite_code = ? AND cs.invite_expires > ?",
    )
    .bind(&kode)
    .bind(&now)
    .fetch_optional(db)
    .await?;

    match row {
        Some((id, nama, cnt)) if cnt < 2 => Ok(Some((id, nama, kode))),
        _ => Ok(None),
    }
}

pub async fn login_page(State(state): State<AppState>) -> AppResult<Html<String>> {
    let open = is_registration_open(&state.db).await?;
    render(&state, "login.html", page_ctx(None, open, None, None))
}

#[derive(Debug, Default, Deserialize)]
pub struct RegisterQuery {
    pub kode: Option<String>,
}

pub async fn register_page(
    State(state): State<AppState>,
    Query(q): Query<RegisterQuery>,
) -> AppResult<Html<String>> {
    let open = is_registration_open(&state.db).await?;
    let invite = find_valid_invite(&state.db, q.kode.as_deref()).await?;
    let can_register = open || invite.is_some();
    let err = if !can_register && q.kode.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        Some("Kode undangan pasangan tidak valid atau sudah kedaluwarsa.")
    } else if !can_register {
        Some("Pendaftaran akun baru ditutup. Masukkan kode undangan 6 digit dari pasangan bila bergabung ke Mode Couple.")
    } else {
        None
    };
    render(
        &state,
        "register.html",
        page_ctx(
            err,
            can_register,
            invite.as_ref().map(|(_, _, k)| k.as_str()).or(q.kode.as_deref()),
            invite.as_ref().map(|(_, n, _)| n.as_str()),
        ),
    )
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
        "SELECT id, password_hash FROM users \
         WHERE (email = ? OR username = ?) AND password_hash != '!' LIMIT 1",
    )
    .bind(&ident)
    .bind(&ident)
    .fetch_optional(&state.db)
    .await?;

    let valid = auth::verify_password(form.password, row.as_ref().map(|(_, h)| h.clone())).await;
    let Some((user_id, _)) = row.filter(|_| valid) else {
        let open = is_registration_open(&state.db).await?;
        return error_page(
            &state,
            "login.html",
            "Email atau kata sandi salah.",
            open,
            None,
            None,
        );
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
    #[serde(default)]
    pub kode: Option<String>,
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
    let open = is_registration_open(&state.db).await?;
    let invite = find_valid_invite(&state.db, form.kode.as_deref()).await?;

    if !open && invite.is_none() {
        let msg = if form.kode.as_deref().is_some_and(|k| !k.trim().is_empty()) {
            "Kode undangan pasangan tidak valid atau sudah kedaluwarsa."
        } else {
            "Pendaftaran akun baru ditutup."
        };
        return error_page(&state, "register.html", msg, false, form.kode.as_deref(), None);
    }

    let email = form.email.trim().to_lowercase();
    let nama = form.nama.trim().to_string();
    let inv_code = invite.as_ref().map(|(_, _, k)| k.as_str());
    let inv_name = invite.as_ref().map(|(_, n, _)| n.as_str());

    if email.is_empty() || nama.is_empty() || form.password.is_empty() {
        return error_page(
            &state,
            "register.html",
            "Semua field wajib diisi.",
            true,
            inv_code,
            inv_name,
        );
    }
    if form.password.chars().count() < 8 {
        return error_page(
            &state,
            "register.html",
            "Kata sandi minimal 8 karakter.",
            true,
            inv_code,
            inv_name,
        );
    }

    let dup: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM users WHERE email = ? OR username = ? LIMIT 1")
            .bind(&email)
            .bind(&nama)
            .fetch_optional(&state.db)
            .await?;
    if dup.is_some() {
        return error_page(
            &state,
            "register.html",
            "Email atau username sudah terdaftar.",
            true,
            inv_code,
            inv_name,
        );
    }

    let hash = auth::hash_password(form.password).await?;
    let now = crate::time::now_utc_iso();
    let mut tx = state.db.begin().await?;
    let result = sqlx::query(
        "INSERT INTO users (email, username, password_hash, created_at) VALUES (?, ?, ?, ?)",
    )
    .bind(&email)
    .bind(&nama)
    .bind(hash)
    .bind(&now)
    .execute(&mut *tx)
    .await;

    let result = match result {
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            tx.rollback().await?;
            return error_page(
                &state,
                "register.html",
                "Email atau username sudah terdaftar.",
                true,
                inv_code,
                inv_name,
            );
        }
        Err(e) => return Err(e.into()),
        Ok(r) => r,
    };

    let user_id = result.last_insert_rowid();
    let mut initial_space: Option<i64> = None;

    if let Some((space_id, _, _)) = invite {
        sqlx::query(
            "INSERT INTO couple_members (space_id, user_id, role, joined_at) VALUES (?, ?, 'member', ?)",
        )
        .bind(space_id)
        .bind(user_id)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE couple_spaces SET invite_code = NULL, invite_expires = NULL WHERE id = ?")
            .bind(space_id)
            .execute(&mut *tx)
            .await?;
        initial_space = Some(space_id);
    }
    tx.commit().await?;

    crate::services::ledger::ensure_default_categories(&state.db, user_id).await?;

    let token = auth::create_session_with_space(&state.db, user_id, initial_space).await?;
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
