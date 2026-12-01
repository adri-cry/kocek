use crate::auth::{self, CurrentUser};
use crate::db::{get_setting_cents, get_setting_str, upsert_setting};
use crate::error::{AppError, AppResult};
use crate::services::ledger;
use crate::state::AppState;
use crate::views::{base_ctx, render};
use axum::extract::{Query, State};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::json;

const GAJI_DEFAULT_CENTS: i64 = 350_000_000;
pub const KEY_GAJI: &str = "gaji_cents";
pub const KEY_PAYDAY: &str = "payday_day";
pub const KEY_AI_URL: &str = "ai_base_url";
pub const KEY_AI_MODEL: &str = "ai_model";
pub const KEY_AI_KEY: &str = "ai_api_key";

#[derive(Deserialize)]
pub struct NoticeQuery {
    pub notice: Option<String>,
}

fn settings_notice(code: Option<&str>) -> Option<&'static str> {
    match code {
        Some("saved") => Some("Pengaturan tersimpan."),
        Some("pw_saved") => Some("Kata sandi berhasil diperbarui."),
        Some("ai_saved") => Some("Konfigurasi endpoint AI berhasil disimpan."),
        _ => None,
    }
}

pub async fn halaman(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<NoticeQuery>,
) -> AppResult<Html<String>> {
    let mut ctx = base_ctx(&state, uid).await?;
    ctx.insert("notice".into(), json!(settings_notice(q.notice.as_deref())));
    let gaji_cents = get_setting_cents(&state.db, uid, KEY_GAJI, GAJI_DEFAULT_CENTS).await;
    let payday_day: i64 = get_setting_str(&state.db, uid, KEY_PAYDAY)
        .await
        .and_then(|v| v.parse().ok())
        .filter(|&d| (1..=28).contains(&d))
        .unwrap_or(1);
    let ai_base_url = get_setting_str(&state.db, uid, KEY_AI_URL)
        .await
        .unwrap_or_default();
    let ai_model = get_setting_str(&state.db, uid, KEY_AI_MODEL)
        .await
        .unwrap_or_default();
    let has_ai_key = get_setting_str(&state.db, uid, KEY_AI_KEY)
        .await
        .is_some_and(|k| !k.trim().is_empty());

    ctx.insert(
        "settings".into(),
        json!({
            "gaji_cents": gaji_cents,
            "payday_day": payday_day,
            "ai_base_url": ai_base_url,
            "ai_model": ai_model,
            "has_ai_key": has_ai_key,
        }),
    );
    render(&state, "settings.html", ctx)
}

#[derive(Deserialize)]
pub struct SettingsForm {
    #[serde(default)]
    pub ref_key: String,
    #[serde(alias = "gaji_cents")]
    pub gaji: String,
    #[serde(default, deserialize_with = "ledger::de_opt_i64")]
    pub payday_day: Option<i64>,
    #[serde(default)]
    pub nama: Option<String>,
}

pub async fn simpan(
    State(state): State<AppState>,
    sess: auth::RealSession,
    Form(form): Form<SettingsForm>,
) -> AppResult<Response> {
    let uid = sess.effective_ledger_id;
    let real_uid = sess.real_user_id;
    let gaji_cents = ledger::parse_cents(&form.gaji)?;
    if gaji_cents <= 0 {
        return Err(AppError::bad("Gaji harus lebih dari nol."));
    }
    if let Some(day) = form.payday_day
        && !(1..=28).contains(&day)
    {
        return Err(AppError::bad("Tanggal gajian harus antara 1 sampai 28."));
    }

    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/settings").into_response());
    };

    upsert_setting(&mut *tx, uid, KEY_GAJI, &gaji_cents.to_string()).await?;
    if let Some(day) = form.payday_day {
        upsert_setting(&mut *tx, uid, KEY_PAYDAY, &day.to_string()).await?;
    }
    if sess.active_space_id.is_none()
        && let Some(nama) = form.nama.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        if nama.chars().count() > 50 {
            return Err(AppError::bad("Nama tampilan maksimal 50 karakter."));
        }
        let dup: Option<(i64,)> =
            sqlx::query_as("SELECT id FROM users WHERE username = ? AND id != ?")
                .bind(nama)
                .bind(real_uid)
                .fetch_optional(&mut *tx)
                .await?;
        if dup.is_some() {
            return Err(AppError::bad("Nama tampilan tersebut sudah dipakai."));
        }
        sqlx::query("UPDATE users SET username = ? WHERE id = ?")
            .bind(nama)
            .bind(real_uid)
            .execute(&mut *tx)
            .await?;
    }

    tx.commit().await?;
    Ok(Redirect::to("/settings?notice=saved").into_response())
}

#[derive(Deserialize)]
pub struct PasswordForm {
    #[serde(default)]
    pub ref_key: String,
    pub password_lama: String,
    pub password_baru: String,
    pub password_konfirmasi: String,
}

pub async fn ganti_password(
    State(state): State<AppState>,
    sess: auth::RealSession,
    Form(form): Form<PasswordForm>,
) -> AppResult<Response> {
    let uid = sess.real_user_id;
    if form.password_baru.chars().count() < 8 {
        return Err(AppError::bad("Kata sandi baru minimal 8 karakter."));
    }
    if form.password_baru != form.password_konfirmasi {
        return Err(AppError::bad("Konfirmasi kata sandi baru tidak cocok."));
    }

    let row: Option<(String,)> =
        sqlx::query_as("SELECT password_hash FROM users WHERE id = ?")
            .bind(uid)
            .fetch_optional(&state.db)
            .await?;
    let valid = auth::verify_password(form.password_lama, row.map(|(h,)| h)).await;
    if !valid {
        return Err(AppError::bad("Kata sandi saat ini salah."));
    }

    let new_hash = auth::hash_password(form.password_baru).await?;
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/settings").into_response());
    };
    sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
        .bind(&new_hash)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Redirect::to("/settings?notice=pw_saved").into_response())
}

#[derive(Deserialize)]
pub struct AiConfigForm {
    #[serde(default)]
    pub ref_key: String,
    #[serde(default)]
    pub ai_base_url: String,
    #[serde(default)]
    pub ai_model: String,
    #[serde(default)]
    pub ai_api_key: String,
    #[serde(default)]
    pub hapus_key: Option<String>,
}

pub async fn simpan_ai(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<AiConfigForm>,
) -> AppResult<Response> {
    let url = form.ai_base_url.trim();
    if !url.is_empty() && !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(AppError::bad("Base URL AI harus diawali http:// atau https://."));
    }
    let model = form.ai_model.trim();
    let key = form.ai_api_key.trim();

    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/settings").into_response());
    };
    upsert_setting(&mut *tx, uid, KEY_AI_URL, url).await?;
    upsert_setting(&mut *tx, uid, KEY_AI_MODEL, model).await?;
    if form.hapus_key.as_deref() == Some("1") {
        upsert_setting(&mut *tx, uid, KEY_AI_KEY, "").await?;
    } else if !key.is_empty() {
        upsert_setting(&mut *tx, uid, KEY_AI_KEY, key).await?;
    }
    tx.commit().await?;
    Ok(Redirect::to("/settings?notice=ai_saved").into_response())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(halaman).post(simpan))
        .route("/password", post(ganti_password))
        .route("/ai", post(simpan_ai))
}
