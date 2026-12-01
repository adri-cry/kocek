use crate::auth::CurrentUser;
use crate::error::{AppError, AppResult};
use crate::routes::budget::RefForm;
use crate::services::{ai, ledger};
use crate::state::AppState;
use crate::time::now_utc_iso;
use crate::views::{base_ctx, render};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

type MsgRow = (i64, String, String, Option<String>, String);

pub async fn halaman(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
) -> AppResult<Html<String>> {
    let mut ctx = base_ctx(&state, uid).await?;
    let cfg = ai::load_ai_config(&state.db, uid).await;

    let rows: Vec<MsgRow> = sqlx::query_as(
        "SELECT id, role, content, draft_json, created_at \
         FROM ai_messages WHERE user_id = ? ORDER BY id ASC LIMIT 80",
    )
    .bind(uid)
    .fetch_all(&state.db)
    .await?;

    let messages: Vec<Value> = rows
        .into_iter()
        .map(|(id, role, content, draft_raw, created_at)| {
            let draft = draft_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            json!({
                "id": id,
                "role": role,
                "content": content,
                "draft": draft,
                "created_at": created_at,
            })
        })
        .collect();

    ctx.insert("messages".into(), json!(messages));
    ctx.insert("ai_ready".into(), json!(cfg.is_ready()));
    ctx.insert("ai_model".into(), json!(cfg.model));
    ctx.insert("ai_base_url".into(), json!(cfg.base_url));
    render(&state, "ai.html", ctx)
}

#[derive(Deserialize)]
pub struct ChatForm {
    #[serde(default)]
    pub ref_key: String,
    pub pesan: String,
}

pub async fn kirim_pesan(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<ChatForm>,
) -> AppResult<Response> {
    let pesan = form.pesan.trim();
    if pesan.is_empty() {
        return Err(AppError::bad("Pesan tidak boleh kosong."));
    }
    if pesan.chars().count() > 1000 {
        return Err(AppError::bad("Pesan maksimal 1000 karakter."));
    }

    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/ai").into_response());
    };
    sqlx::query(
        "INSERT INTO ai_messages (user_id, role, content, created_at) VALUES (?, 'user', ?, ?)",
    )
    .bind(uid)
    .bind(pesan)
    .bind(now_utc_iso())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let (jawaban, draft, _used_llm) = ai::chat_with_kocek_ai(&state.db, uid, pesan).await?;
    let draft_str = draft.as_ref().and_then(|d| serde_json::to_string(d).ok());

    sqlx::query(
        "INSERT INTO ai_messages (user_id, role, content, draft_json, created_at) VALUES (?, 'assistant', ?, ?, ?)",
    )
    .bind(uid)
    .bind(&jawaban)
    .bind(draft_str)
    .bind(now_utc_iso())
    .execute(&state.db)
    .await?;

    Ok(Redirect::to("/ai").into_response())
}

pub async fn bersihkan(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<RefForm>,
) -> AppResult<Response> {
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/ai").into_response());
    };
    sqlx::query("DELETE FROM ai_messages WHERE user_id = ?")
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Redirect::to("/ai").into_response())
}

#[derive(Deserialize)]
pub struct ParseForm {
    pub teks: String,
}

pub async fn parse_teks(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<ParseForm>,
) -> Response {
    match ai::parse_natural_smart(&state.db, uid, &form.teks).await {
        Ok(draft) => (StatusCode::OK, Json(json!({ "ok": true, "draft": draft }))).into_response(),
        Err(AppError::BadRequest(m)) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": m }))).into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "Gagal mengurai kalimat." })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct ReceiptForm {
    pub image_data: String,
}

pub async fn baca_struk(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<ReceiptForm>,
) -> Response {
    match ai::scan_receipt(&state.db, uid, &form.image_data).await {
        Ok(draft) => (StatusCode::OK, Json(json!({ "ok": true, "draft": draft }))).into_response(),
        Err(AppError::BadRequest(m)) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": m }))).into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "Gagal memindai struk belanja." })),
        )
            .into_response(),
    }
}

pub async fn ping_ai(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
) -> Response {
    let cfg = ai::load_ai_config(&state.db, uid).await;
    if !cfg.is_ready() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "Simpan Base URL dan Model AI terlebih dahulu." })),
        )
            .into_response();
    }
    let payload = json!({
        "model": cfg.model,
        "max_tokens": 24,
        "messages": [{ "role": "user", "content": "Balas singkat: OK Kocek AI aktif." }]
    });
    match ai::call_openai_compatible(&cfg, &payload).await {
        Ok(reply) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "reply": reply, "model": cfg.model })),
        )
            .into_response(),
        Err(AppError::BadRequest(m)) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": m }))).into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "Koneksi ke server AI gagal." })),
        )
            .into_response(),
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(halaman))
        .route("/chat", post(kirim_pesan))
        .route("/clear", post(bersihkan))
        .route("/parse", post(parse_teks))
        .route("/ping", post(ping_ai))
        .route(
            "/receipt",
            post(baca_struk).layer(DefaultBodyLimit::max(6 * 1024 * 1024)),
        )
}
