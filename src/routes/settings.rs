use crate::auth::CurrentUser;
use crate::error::{AppError, AppResult};
use crate::services::ledger;
use crate::state::AppState;
use crate::views::{base_ctx, render};
use axum::extract::{Query, State};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::json;

const GAJI_DEFAULT_CENTS: i64 = 350_000_000;
const KEY_GAJI: &str = "gaji_cents";

#[derive(Deserialize)]
pub struct NoticeQuery {
    pub notice: Option<String>,
}

fn settings_notice(code: Option<&str>) -> Option<&'static str> {
    match code {
        Some("saved") => Some("Pengaturan tersimpan."),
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
    let gaji_cents = crate::db::get_setting_cents(&state.db, uid, KEY_GAJI, GAJI_DEFAULT_CENTS).await;
    ctx.insert("settings".into(), json!({ "gaji_cents": gaji_cents }));
    render(&state, "settings.html", ctx)
}

#[derive(Deserialize)]
pub struct SettingsForm {
    #[serde(default)]
    pub ref_key: String,
    #[serde(alias = "gaji_cents")]
    pub gaji: String,
}

pub async fn simpan(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<SettingsForm>,
) -> AppResult<Response> {
    let gaji_cents = ledger::parse_cents(&form.gaji)?;
    if gaji_cents <= 0 {
        return Err(AppError::bad("Gaji harus lebih dari nol."));
    }
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/settings").into_response());
    };
    sqlx::query(
        "INSERT INTO settings (user_id, kunci, nilai) VALUES (?, ?, ?) \
         ON CONFLICT(user_id, kunci) DO UPDATE SET nilai=excluded.nilai",
    )
    .bind(uid)
    .bind(KEY_GAJI)
    .bind(gaji_cents.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Redirect::to("/settings?notice=saved").into_response())
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/", get(halaman).post(simpan))
}
