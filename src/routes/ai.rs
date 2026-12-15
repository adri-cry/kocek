use crate::auth::CurrentUser;
use crate::error::{AppError, AppResult};
use crate::routes::budget::RefForm;
use crate::routes::loans::{self, LoanForm};
use crate::routes::transactions::{self, CreateTxForm};
use crate::services::{ai, ledger};
use crate::state::AppState;
use crate::time::{add_months_clamped, now_utc_iso, parse_ymd, today_wib};
use crate::views::{base_ctx, render};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, header::ACCEPT};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};

type MsgRow = (i64, String, String, Option<String>, String);

fn wants_json(headers: &HeaderMap) -> bool {
    headers
        .get(ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("application/json"))
}

fn msg_row_to_json((id, role, content, draft_raw, created_at): MsgRow) -> Value {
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
}

fn render_single_msg(
    state: &AppState,
    msg: &Value,
    default_akun_id: Option<i64>,
) -> AppResult<String> {
    let mut ctx = Map::new();
    ctx.insert("m".into(), msg.clone());
    ctx.insert("today".into(), json!(today_wib()));
    ctx.insert("quick_default_akun_id".into(), json!(default_akun_id));
    render(state, "_ai_msg.html", ctx).map(|Html(s)| s)
}

pub async fn halaman(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
) -> AppResult<Html<String>> {
    let mut ctx = base_ctx(&state, uid).await?;
    let cfg = ai::load_ai_config(&state.db, uid).await;

    // Ambil 80 pesan TERBARU lalu balikkan urutan agar kronologis dari lama -> baru.
    let mut rows: Vec<MsgRow> = sqlx::query_as(
        "SELECT id, role, content, draft_json, created_at \
         FROM ai_messages WHERE user_id = ? ORDER BY id DESC LIMIT 80",
    )
    .bind(uid)
    .fetch_all(&state.db)
    .await?;
    rows.reverse();

    let messages: Vec<Value> = rows.into_iter().map(msg_row_to_json).collect();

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
    headers: HeaderMap,
    Form(form): Form<ChatForm>,
) -> AppResult<Response> {
    let as_json = wants_json(&headers);
    let pesan = form.pesan.trim();
    if pesan.is_empty() {
        if as_json {
            return Ok((
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "Pesan tidak boleh kosong." })),
            )
                .into_response());
        }
        return Err(AppError::bad("Pesan tidak boleh kosong."));
    }
    if pesan.chars().count() > 1000 {
        if as_json {
            return Ok((
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "Pesan maksimal 1000 karakter." })),
            )
                .into_response());
        }
        return Err(AppError::bad("Pesan maksimal 1000 karakter."));
    }

    // Ambil riwayat singkat sebelum menyimpan pesan baru untuk konteks multi-turn LLM.
    let mut history: Vec<(String, String)> = sqlx::query_as(
        "SELECT role, content FROM ai_messages WHERE user_id = ? ORDER BY id DESC LIMIT 6",
    )
    .bind(uid)
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();
    history.reverse();

    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        if as_json {
            return Ok((StatusCode::OK, Json(json!({ "ok": true, "duplicate": true }))).into_response());
        }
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

    let (jawaban, draft, _used_llm) = ai::chat_with_kocek_ai(&state.db, uid, pesan, &history).await?;
    let draft_str = draft.as_ref().and_then(|d| serde_json::to_string(d).ok());
    let created_at = now_utc_iso();

    let ins = sqlx::query(
        "INSERT INTO ai_messages (user_id, role, content, draft_json, created_at) VALUES (?, 'assistant', ?, ?, ?)",
    )
    .bind(uid)
    .bind(&jawaban)
    .bind(&draft_str)
    .bind(&created_at)
    .execute(&state.db)
    .await?;
    let msg_id = ins.last_insert_rowid();

    if as_json {
        let def_acc = ledger::default_account_id(&state.db, uid).await?;
        let msg_val = msg_row_to_json((msg_id, "assistant".into(), jawaban, draft_str, created_at));
        let html = render_single_msg(&state, &msg_val, def_acc)?;
        return Ok((
            StatusCode::OK,
            Json(json!({ "ok": true, "id": msg_id, "html": html })),
        )
            .into_response());
    }

    Ok(Redirect::to("/ai").into_response())
}

#[derive(Deserialize)]
pub struct ConfirmDraftForm {
    #[serde(default)]
    pub nama: Option<String>,
    #[serde(default)]
    pub tanggal_mulai: Option<String>,
    #[serde(default)]
    pub catatan: Option<String>,
    #[serde(default, deserialize_with = "ledger::de_opt_i64")]
    pub akun_id: Option<i64>,
    #[serde(default)]
    pub tanggal: Option<String>,
}

pub async fn konfirmasi_draft(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(msg_id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<ConfirmDraftForm>,
) -> AppResult<Response> {
    let as_json = wants_json(&headers);

    let row: Option<MsgRow> = sqlx::query_as(
        "SELECT id, role, content, draft_json, created_at \
         FROM ai_messages WHERE id = ? AND user_id = ?",
    )
    .bind(msg_id)
    .bind(uid)
    .fetch_optional(&state.db)
    .await?;
    let (id, role, content, draft_raw, created_at) = row.ok_or(AppError::NotFound)?;
    let mut draft: Value = draft_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .ok_or_else(|| AppError::bad("Pesan ini tidak memiliki draf yang dapat disimpan."))?;

    let def_acc = ledger::default_account_id(&state.db, uid).await?;
    if draft["saved"].as_bool() == Some(true) {
        if as_json {
            let msg_val = msg_row_to_json((id, role, content, draft_raw, created_at));
            let html = render_single_msg(&state, &msg_val, def_acc)?;
            return Ok((
                StatusCode::OK,
                Json(json!({ "ok": true, "already_saved": true, "html": html, "message": "Draf ini sudah tersimpan sebelumnya." })),
            )
                .into_response());
        }
        return Ok(Redirect::to("/ai").into_response());
    }

    let ref_key = format!("ai-draft-{msg_id}");

    let toast_msg = if draft["draft_type"].as_str() == Some("loan") {
        let nama = form
            .nama
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| draft["nama"].as_str().unwrap_or("Cicilan"))
            .to_string();
        let tanggal_mulai = form
            .tanggal_mulai
            .as_deref()
            .map(str::trim)
            .filter(|d| parse_ymd(d).is_some())
            .unwrap_or_else(|| draft["tanggal_mulai"].as_str().unwrap_or(""))
            .to_string();
        let tanggal_mulai = if tanggal_mulai.is_empty() {
            today_wib()
        } else {
            tanggal_mulai
        };
        let pokok_cents = draft["pokok_cents"].as_i64().unwrap_or(0);
        let tenor = draft["tenor"].as_i64().unwrap_or(1);
        let catatan = form
            .catatan
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| draft["catatan"].as_str().unwrap_or(""))
            .to_string();

        let loan_form = LoanForm {
            kode: String::new(),
            nama: nama.clone(),
            pokok_cents,
            tenor,
            tanggal_mulai: tanggal_mulai.clone(),
            catatan: catatan.clone(),
            akun_id: draft["akun_id"].as_i64(),
            ref_key: ref_key.clone(),
        };

        let loan_id = match loans::insert_loan_record(&state.db, uid, &loan_form, Some(&ref_key)).await {
            Ok(id_opt) => id_opt,
            Err(AppError::BadRequest(m)) if as_json => {
                return Ok((StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": m }))).into_response());
            }
            Err(e) => return Err(e),
        };

        if let Some(obj) = draft.as_object_mut() {
            obj.insert("saved".into(), json!(true));
            obj.insert("saved_id".into(), json!(loan_id));
            obj.insert("nama".into(), json!(nama));
            obj.insert("tanggal_mulai".into(), json!(tanggal_mulai));
            obj.insert(
                "jatuh_tempo_pertama".into(),
                json!(add_months_clamped(&tanggal_mulai, 1)),
            );
            obj.insert(
                "jatuh_tempo_terakhir".into(),
                json!(add_months_clamped(&tanggal_mulai, tenor as i32)),
            );
            obj.insert("catatan".into(), json!(catatan));
        }
        format!(
            "Cicilan \"{}\" ({tenor} bulan) tersimpan.",
            draft["nama"].as_str().unwrap_or("Cicilan")
        )
    } else {
        let kind = draft["kind"].as_str().unwrap_or("pengeluaran").to_string();
        let jumlah_cents = draft["jumlah_cents"].as_i64().unwrap_or(0);
        let tanggal = form
            .tanggal
            .as_deref()
            .map(str::trim)
            .filter(|d| parse_ymd(d).is_some())
            .unwrap_or_else(|| draft["tanggal"].as_str().unwrap_or(""))
            .to_string();
        let tanggal = if tanggal.is_empty() { today_wib() } else { tanggal };
        let akun_id = form
            .akun_id
            .or_else(|| draft["akun_id"].as_i64())
            .or(def_acc)
            .unwrap_or(0);
        let akun_tujuan_id = draft["akun_tujuan_id"].as_i64();
        let kategori_id = draft["kategori_id"].as_i64();
        let catatan = form
            .catatan
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| draft["catatan"].as_str().unwrap_or(""))
            .to_string();

        let tx_form = CreateTxForm {
            kind,
            tanggal: tanggal.clone(),
            jumlah_cents,
            akun_id,
            akun_tujuan_id,
            kategori_id,
            catatan: catatan.clone(),
            ref_key: Some(ref_key),
            return_to: Some("/ai".into()),
        };

        let tx_id = match transactions::insert_tx_record(&state.db, uid, &tx_form).await {
            Ok(id_opt) => id_opt,
            Err(AppError::BadRequest(m)) if as_json => {
                return Ok((StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": m }))).into_response());
            }
            Err(e) => return Err(e),
        };

        if let Some(obj) = draft.as_object_mut() {
            obj.insert("saved".into(), json!(true));
            obj.insert("saved_id".into(), json!(tx_id));
            obj.insert("tanggal".into(), json!(tanggal));
            obj.insert("catatan".into(), json!(catatan));
        }
        "Transaksi dari draf AI tersimpan.".to_string()
    };

    let updated_raw = serde_json::to_string(&draft).ok();
    sqlx::query("UPDATE ai_messages SET draft_json = ? WHERE id = ? AND user_id = ?")
        .bind(&updated_raw)
        .bind(msg_id)
        .bind(uid)
        .execute(&state.db)
        .await?;

    if as_json {
        let msg_val = msg_row_to_json((id, role, content, updated_raw, created_at));
        let html = render_single_msg(&state, &msg_val, def_acc)?;
        return Ok((
            StatusCode::OK,
            Json(json!({ "ok": true, "html": html, "message": toast_msg })),
        )
            .into_response());
    }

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

#[derive(Deserialize)]
pub struct TranscribeForm {
    pub audio_data: String,
}

pub async fn transkrip_suara(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<TranscribeForm>,
) -> Response {
    match ai::transcribe_audio(&state.db, uid, &form.audio_data).await {
        Ok(text) => (StatusCode::OK, Json(json!({ "ok": true, "text": text }))).into_response(),
        Err(AppError::BadRequest(m)) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": m }))).into_response()
        }
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": "Gagal mentranskripsi suara." })),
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
        "max_tokens": 128,
        "messages": [{ "role": "user", "content": "Balas singkat: OK Kocek AI aktif." }]
    });
    match ai::call_openai_compatible_with_timeout(&cfg, &payload, 15).await {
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
        .route("/draft/{id}/confirm", post(konfirmasi_draft))
        .route("/clear", post(bersihkan))
        .route("/parse", post(parse_teks))
        .route("/ping", post(ping_ai))
        .route(
            "/receipt",
            post(baca_struk).layer(DefaultBodyLimit::max(6 * 1024 * 1024)),
        )
        .route(
            "/transcribe",
            post(transkrip_suara).layer(DefaultBodyLimit::max(6 * 1024 * 1024)),
        )
}
