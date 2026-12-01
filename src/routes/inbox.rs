use crate::auth::CurrentUser;
use crate::db::{get_setting_str, upsert_setting};
use crate::error::{AppError, AppResult};
use crate::routes::budget::RefForm;
use crate::routes::goals::NoticeQuery;
use crate::services::{bank_parser, ledger};
use crate::state::AppState;
use crate::time::{now_utc_iso, now_wib, today_wib};
use crate::views::{base_ctx, render, rupiah};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header::CONTENT_TYPE};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const KEY_WEBHOOK_TOKEN: &str = "webhook_token";

type DraftRow = (
    i64,
    String,
    String,
    String,
    String,
    i64,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    String,
    String,
);

fn inbox_notice(code: Option<&str>) -> Option<&'static str> {
    match code {
        Some("approved") => Some("Draf berhasil dibukukan ke transaksi & saldo akun."),
        Some("approved_all") => Some("Seluruh draf valid berhasil dibukukan."),
        Some("dismissed") => Some("Draf dihapus dari kotak masuk."),
        Some("simulated") => Some("Teks simulasi berhasil diurai ke kotak masuk draf."),
        Some("rotated") => Some("Token webhook baru berhasil dibuat. Perbarui token di iPhone Shortcuts Anda."),
        _ => None,
    }
}

async fn ensure_webhook_token(db: &sqlx::SqlitePool, uid: i64) -> AppResult<String> {
    if let Some(existing) = get_setting_str(db, uid, KEY_WEBHOOK_TOKEN)
        .await
        .filter(|s| s.len() >= 24)
    {
        return Ok(existing);
    }
    let fresh = format!("{}{}", Uuid::new_v4().simple(), &Uuid::new_v4().simple().to_string()[..16]);
    upsert_setting(db, uid, KEY_WEBHOOK_TOKEN, &fresh).await?;
    Ok(fresh)
}

pub async fn halaman(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<NoticeQuery>,
) -> AppResult<Html<String>> {
    let mut ctx = base_ctx(&state, uid).await?;
    let token = ensure_webhook_token(&state.db, uid).await?;

    let rows: Vec<DraftRow> = sqlx::query_as(
        "SELECT id, source, raw_text, kind, tanggal, jumlah_cents, \
                akun_id, akun_tujuan_id, kategori_id, catatan, created_at \
         FROM inbox_drafts WHERE user_id = ? ORDER BY id DESC LIMIT 100",
    )
    .bind(uid)
    .fetch_all(&state.db)
    .await?;

    let drafts: Vec<Value> = rows
        .into_iter()
        .map(
            |(id, source, raw_text, kind, tanggal, jumlah_cents, akun_id, akun_tujuan_id, kategori_id, catatan, created_at)| {
                json!({
                    "id": id,
                    "source": source,
                    "raw_text": raw_text,
                    "kind": kind,
                    "tanggal": tanggal,
                    "jumlah_cents": jumlah_cents,
                    "akun_id": akun_id,
                    "akun_tujuan_id": akun_tujuan_id,
                    "kategori_id": kategori_id,
                    "catatan": catatan,
                    "created_at": created_at,
                })
            },
        )
        .collect();

    ctx.insert("notice".into(), json!(inbox_notice(q.notice.as_deref())));
    ctx.insert("drafts".into(), json!(drafts));
    ctx.insert("webhook_token".into(), json!(token));
    ctx.insert(
        "akun".into(),
        json!(ledger::user_accounts_json(&state.db, uid).await?),
    );
    ctx.insert(
        "kategori".into(),
        json!(ledger::user_categories_json(&state.db, uid).await?),
    );
    render(&state, "inbox.html", ctx)
}

#[derive(Deserialize)]
pub struct SimulateForm {
    #[serde(default)]
    pub ref_key: String,
    pub raw_text: String,
    #[serde(default)]
    pub source: Option<String>,
}

pub async fn simulasi(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<SimulateForm>,
) -> AppResult<Response> {
    let raw = form.raw_text.trim();
    if raw.is_empty() {
        return Err(AppError::bad("Teks bukti bayar / kalimat tidak boleh kosong."));
    }
    let Some(tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/inbox").into_response());
    };
    tx.commit().await?;

    let accounts = ledger::user_accounts_json(&state.db, uid).await?;
    let categories = ledger::user_categories_json(&state.db, uid).await?;
    let def_acc = ledger::default_account_id(&state.db, uid).await?;
    let today = today_wib();
    let parsed = bank_parser::parse_iphone_ingest(raw, &accounts, &categories, &today, def_acc, None);

    let src = form
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Simulasi Uji");

    sqlx::query(
        "INSERT INTO inbox_drafts \
         (user_id, source, raw_text, kind, tanggal, jumlah_cents, akun_id, akun_tujuan_id, kategori_id, catatan, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(uid)
    .bind(src)
    .bind(raw)
    .bind(parsed["kind"].as_str().unwrap_or("pengeluaran"))
    .bind(parsed["tanggal"].as_str().unwrap_or(&today))
    .bind(parsed["jumlah_cents"].as_i64().unwrap_or(0))
    .bind(parsed["akun_id"].as_i64())
    .bind(parsed["akun_tujuan_id"].as_i64())
    .bind(parsed["kategori_id"].as_i64())
    .bind(parsed["catatan"].as_str().unwrap_or(""))
    .bind(now_utc_iso())
    .execute(&state.db)
    .await?;

    Ok(Redirect::to("/inbox?notice=simulated").into_response())
}

pub async fn putar_token(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<RefForm>,
) -> AppResult<Response> {
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/inbox").into_response());
    };
    let fresh = format!("{}{}", Uuid::new_v4().simple(), &Uuid::new_v4().simple().to_string()[..16]);
    upsert_setting(&mut *tx, uid, KEY_WEBHOOK_TOKEN, &fresh).await?;
    tx.commit().await?;
    Ok(Redirect::to("/inbox?notice=rotated").into_response())
}

#[derive(Deserialize)]
pub struct ApproveForm {
    #[serde(default)]
    pub ref_key: String,
    pub kind: String,
    pub tanggal: String,
    #[serde(default, deserialize_with = "ledger::de_cents")]
    pub jumlah_cents: i64,
    #[serde(default, deserialize_with = "ledger::de_i64_or_zero")]
    pub akun_id: i64,
    #[serde(default, deserialize_with = "ledger::de_opt_i64")]
    pub akun_tujuan_id: Option<i64>,
    #[serde(default, deserialize_with = "ledger::de_opt_i64")]
    pub kategori_id: Option<i64>,
    #[serde(default)]
    pub catatan: String,
}

pub async fn setujui(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<ApproveForm>,
) -> AppResult<Response> {
    let kind = form.kind.trim();
    if !matches!(kind, "pemasukan" | "pengeluaran" | "transfer") {
        return Err(AppError::bad("Jenis draf tidak valid."));
    }
    let tanggal = form.tanggal.trim();
    ledger::require_date(tanggal)?;
    ledger::require_amount(form.jumlah_cents)?;
    if form.akun_id <= 0 {
        return Err(AppError::bad("Pilih akun terlebih dahulu."));
    }
    let tujuan = if kind == "transfer" {
        let t = form
            .akun_tujuan_id
            .ok_or_else(|| AppError::bad("Akun tujuan transfer wajib dipilih."))?;
        if t == form.akun_id {
            return Err(AppError::bad("Akun tujuan harus berbeda dari akun sumber."));
        }
        Some(t)
    } else {
        None
    };

    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/inbox").into_response());
    };

    let exists: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM inbox_drafts WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?;
    if exists.is_none() {
        return Ok(Redirect::to("/inbox").into_response());
    }

    ledger::ensure_account(&mut tx, uid, form.akun_id).await?;
    if let Some(t) = tujuan {
        ledger::ensure_account(&mut tx, uid, t).await?;
    }
    let kat = if kind == "transfer" {
        None
    } else {
        form.kategori_id.filter(|&k| k > 0)
    };
    if let Some(k) = kat {
        let own: Option<(i64,)> =
            sqlx::query_as("SELECT id FROM categories WHERE id = ? AND user_id = ?")
                .bind(k)
                .bind(uid)
                .fetch_optional(&mut *tx)
                .await?;
        if own.is_none() {
            return Err(AppError::bad("Kategori tidak ditemukan."));
        }
    }

    ledger::apply_tx_balance(&mut tx, uid, kind, form.akun_id, tujuan, form.jumlah_cents).await?;
    sqlx::query(
        "INSERT INTO transactions \
         (user_id, kind, tanggal, jumlah_cents, akun_id, akun_tujuan_id, kategori_id, catatan, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(uid)
    .bind(kind)
    .bind(tanggal)
    .bind(form.jumlah_cents)
    .bind(form.akun_id)
    .bind(tujuan)
    .bind(kat)
    .bind(form.catatan.trim())
    .bind(now_utc_iso())
    .execute(&mut *tx)
    .await?;

    sqlx::query("DELETE FROM inbox_drafts WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(Redirect::to("/inbox?notice=approved").into_response())
}

type BulkDraftRow = (
    i64,
    String,
    String,
    i64,
    i64,
    Option<i64>,
    Option<i64>,
    String,
);

pub async fn setujui_semua(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<RefForm>,
) -> AppResult<Response> {
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/inbox").into_response());
    };

    let rows: Vec<BulkDraftRow> = sqlx::query_as(
        "SELECT id, kind, tanggal, jumlah_cents, akun_id, akun_tujuan_id, kategori_id, catatan \
         FROM inbox_drafts \
         WHERE user_id = ? AND jumlah_cents > 0 AND akun_id IS NOT NULL ORDER BY id ASC",
    )
    .bind(uid)
    .fetch_all(&mut *tx)
    .await?;

    for (id, kind, tanggal, jumlah_cents, akun_id, tujuan, kat, catatan) in rows {
        if !ledger::account_owned_by(&mut *tx, uid, akun_id).await? {
            continue;
        }
        if kind == "transfer" {
            let Some(t) = tujuan else { continue };
            if t == akun_id || !ledger::account_owned_by(&mut *tx, uid, t).await? {
                continue;
            }
        }
        ledger::apply_tx_balance(&mut tx, uid, &kind, akun_id, tujuan, jumlah_cents).await?;
        sqlx::query(
            "INSERT INTO transactions \
             (user_id, kind, tanggal, jumlah_cents, akun_id, akun_tujuan_id, kategori_id, catatan, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(uid)
        .bind(&kind)
        .bind(&tanggal)
        .bind(jumlah_cents)
        .bind(akun_id)
        .bind(tujuan)
        .bind(kat)
        .bind(&catatan)
        .bind(now_utc_iso())
        .execute(&mut *tx)
        .await?;

        sqlx::query("DELETE FROM inbox_drafts WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(uid)
            .execute(&mut *tx)
            .await?;
    }

    tx.commit().await?;
    Ok(Redirect::to("/inbox?notice=approved_all").into_response())
}

pub async fn abaikan(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<RefForm>,
) -> AppResult<Response> {
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/inbox").into_response());
    };
    sqlx::query("DELETE FROM inbox_drafts WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Redirect::to("/inbox?notice=dismissed").into_response())
}

/* ============================================================
   WEBHOOK API UNTUK IPHONE SHORTCUTS (/api/webhook/ingest)
   ============================================================ */

#[derive(Debug, Default, Deserialize)]
pub struct WebhookQuery {
    pub token: Option<String>,
    pub source: Option<String>,
    pub akun: Option<String>,
    pub auto_save: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct WebhookPayload {
    token: Option<String>,
    text: Option<String>,
    teks: Option<String>,
    source: Option<String>,
    akun: Option<String>,
    auto_save: Option<Value>,
}

fn url_decode_str(s: &str) -> String {
    let mut bytes = Vec::with_capacity(s.len());
    let raw = s.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            b'+' => {
                bytes.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < raw.len() => {
                if let Ok(hex_str) = std::str::from_utf8(&raw[i + 1..i + 3])
                    && let Ok(val) = u8::from_str_radix(hex_str, 16)
                {
                    bytes.push(val);
                    i += 3;
                    continue;
                }
                bytes.push(raw[i]);
                i += 1;
            }
            b => {
                bytes.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&bytes).to_string()
}

fn parse_webhook_body(headers: &HeaderMap, body: &[u8]) -> WebhookPayload {
    let ct = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let raw_str = String::from_utf8_lossy(body);
    let trimmed = raw_str.trim();

    if (ct.contains("json") || trimmed.starts_with('{'))
        && let Ok(p) = serde_json::from_slice::<WebhookPayload>(body)
    {
        return p;
    }
    if ct.contains("x-www-form-urlencoded")
        || (trimmed.contains('=') && !trimmed.contains('\n'))
    {
        let mut p = WebhookPayload::default();
        for pair in trimmed.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                let val = url_decode_str(v);
                match k.trim() {
                    "token" => p.token = Some(val),
                    "text" | "teks" | "body" => p.text = Some(val),
                    "source" => p.source = Some(val),
                    "akun" => p.akun = Some(val),
                    "auto_save" => p.auto_save = Some(json!(val)),
                    _ => {}
                }
            }
        }
        if p.text.is_some() || p.token.is_some() {
            return p;
        }
    }

    WebhookPayload {
        text: Some(trimmed.to_string()),
        ..Default::default()
    }
}

fn extract_token(headers: &HeaderMap, q: &WebhookQuery, p: &WebhookPayload) -> Option<String> {
    if let Some(v) = headers.get("x-kocek-token").and_then(|h| h.to_str().ok()) {
        let t = v.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    if let Some(v) = headers.get("authorization").and_then(|h| h.to_str().ok())
        && let Some(b) = v.trim().strip_prefix("Bearer ")
    {
        let t = b.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    q.token
        .clone()
        .or_else(|| p.token.clone())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn truthy_flag(q_flag: Option<&str>, body_val: Option<&Value>) -> bool {
    if let Some(s) = q_flag {
        return matches!(s.trim(), "1" | "true" | "yes");
    }
    match body_val {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        Some(Value::String(s)) => matches!(s.trim(), "1" | "true" | "yes"),
        _ => false,
    }
}

pub async fn webhook_ingest(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<WebhookQuery>,
    body: Bytes,
) -> Response {
    let payload = parse_webhook_body(&headers, &body);
    let Some(token) = extract_token(&headers, &q, &payload).filter(|t| t.len() >= 24) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Token webhook tidak valid atau kosong." })),
        )
            .into_response();
    };

    let owner: Option<(i64,)> = sqlx::query_as(
        "SELECT user_id FROM settings WHERE kunci = ? AND nilai = ? LIMIT 1",
    )
    .bind(KEY_WEBHOOK_TOKEN)
    .bind(&token)
    .fetch_optional(&state.db)
    .await
    .ok()
    .flatten();
    let Some((uid,)) = owner else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Token webhook tidak dikenali." })),
        )
            .into_response();
    };

    let raw_text = payload
        .text
        .or(payload.teks)
        .unwrap_or_default()
        .trim()
        .to_string();
    if raw_text.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "Teks transaksi kosong." })),
        )
            .into_response();
    }

    // Deduplikasi 1 menit untuk mencegah kiriman kembar bila Back Tap terketuk dua kali.
    let minute_bucket = now_wib().format("%Y%m%d%H%M").to_string();
    let mut hasher = Sha256::new();
    hasher.update(raw_text.as_bytes());
    hasher.update(b":");
    hasher.update(minute_bucket.as_bytes());
    let idem_key = format!("wh_{}", &hex::encode(hasher.finalize())[..20]);

    let Ok(Some(mut tx)) = ledger::begin_idempotent(&state.db, uid, Some(&idem_key)).await else {
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "duplicate": true,
                "summary": "Sudah diterima sebelumnya."
            })),
        )
            .into_response();
    };

    let accounts = ledger::user_accounts_json(&state.db, uid)
        .await
        .unwrap_or_default();
    let categories = ledger::user_categories_json(&state.db, uid)
        .await
        .unwrap_or_default();
    let def_acc = ledger::default_account_id(&state.db, uid)
        .await
        .ok()
        .flatten();
    let today = today_wib();
    let akun_hint = q.akun.as_deref().or(payload.akun.as_deref());
    let parsed =
        bank_parser::parse_iphone_ingest(&raw_text, &accounts, &categories, &today, def_acc, akun_hint);

    let kind = parsed["kind"].as_str().unwrap_or("pengeluaran");
    let cents = parsed["jumlah_cents"].as_i64().unwrap_or(0);
    let akun_id = parsed["akun_id"].as_i64();
    let tujuan_id = parsed["akun_tujuan_id"].as_i64();
    let kategori_id = parsed["kategori_id"].as_i64();
    let catatan = parsed["catatan"].as_str().unwrap_or("iPhone Shortcut");
    let source = q
        .source
        .as_deref()
        .or(payload.source.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("iPhone Shortcut");
    let auto_save = truthy_flag(q.auto_save.as_deref(), payload.auto_save.as_ref());

    if auto_save
        && cents > 0
        && let Some(aid) = akun_id
        && kind != "transfer"
        && ledger::apply_tx_balance(&mut tx, uid, kind, aid, None, cents)
            .await
            .is_ok()
    {
        let _ = sqlx::query(
            "INSERT INTO transactions \
             (user_id, kind, tanggal, jumlah_cents, akun_id, kategori_id, catatan, ref_key, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(uid)
        .bind(kind)
        .bind(&today)
        .bind(cents)
        .bind(aid)
        .bind(kategori_id)
        .bind(catatan)
        .bind(&idem_key)
        .bind(now_utc_iso())
        .execute(&mut *tx)
        .await;
        let _ = tx.commit().await;
        return (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "mode": "booked",
                "jumlah_rupiah": rupiah(cents),
                "catatan": catatan,
                "summary": format!("Tersimpan langsung: {} · {}", rupiah(cents), catatan),
            })),
        )
            .into_response();
    }

    let _ = sqlx::query(
        "INSERT INTO inbox_drafts \
         (user_id, source, raw_text, kind, tanggal, jumlah_cents, akun_id, akun_tujuan_id, kategori_id, catatan, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(uid)
    .bind(source)
    .bind(&raw_text)
    .bind(kind)
    .bind(&today)
    .bind(cents)
    .bind(akun_id)
    .bind(tujuan_id)
    .bind(kategori_id)
    .bind(catatan)
    .bind(now_utc_iso())
    .execute(&mut *tx)
    .await;
    let _ = tx.commit().await;

    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "mode": "draft",
            "jumlah_rupiah": rupiah(cents),
            "catatan": catatan,
            "summary": format!("Masuk Kotak Draf: {} · {}", rupiah(cents), catatan),
        })),
    )
        .into_response()
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(halaman))
        .route("/simulate", post(simulasi))
        .route("/rotate-token", post(putar_token))
        .route("/approve-all", post(setujui_semua))
        .route("/{id}/approve", post(setujui))
        .route("/{id}/dismiss", post(abaikan))
}

pub fn webhook_routes() -> Router<AppState> {
    Router::new().route(
        "/ingest",
        post(webhook_ingest).layer(DefaultBodyLimit::max(512 * 1024)),
    )
}
