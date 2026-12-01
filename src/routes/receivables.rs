use crate::auth::CurrentUser;
use crate::error::{AppError, AppResult};
use crate::services::{debt as d, ledger};
use crate::state::AppState;
use crate::time;
use crate::views::{base_ctx, render};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::json;

type ReceivableRow = (i64, String, i64, i64, Option<String>, Option<String>);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(halaman))
        .route("/", post(create_piutang))
        .route("/{id}/pay", post(bayar_piutang))
        .route("/{id}/delete", post(delete_piutang))
}

pub async fn halaman(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
) -> AppResult<Html<String>> {
    let mut ctx = base_ctx(&state, uid).await?;

    let rows: Vec<ReceivableRow> = sqlx::query_as(
        "SELECT id, nama, jumlah_cents, dibayar_cents, jatuh_tempo, janji_kembali \
         FROM receivables WHERE user_id = ? ORDER BY created_at DESC, id DESC",
    )
    .bind(uid)
    .fetch_all(&state.db)
    .await?;

    let mut piutang = Vec::new();
    for (id, nama, jumlah_cents, dibayar_cents, jatuh_tempo, janji_kembali) in rows {
        let (status, _) = d::status_from_paid(dibayar_cents, jumlah_cents);
        piutang.push(json!({
            "id": id,
            "nama": nama,
            "jumlah_cents": jumlah_cents,
            "dibayar_cents": dibayar_cents,
            "status": status,
            "jatuh_tempo": jatuh_tempo,
            "janji_kembali": janji_kembali,
        }));
    }

    let akun = ledger::user_accounts_json(&state.db, uid).await?;
    ctx.insert("piutang".into(), json!(piutang));
    ctx.insert("akun".into(), json!(akun));
    render(&state, "piutang.html", ctx)
}

#[derive(Deserialize)]
pub struct PiutangForm {
    pub nama: String,
    #[serde(default, deserialize_with = "ledger::de_cents")]
    pub jumlah_cents: i64,
    #[serde(default)]
    pub jatuh_tempo: String,
    #[serde(default)]
    pub janji_kembali: String,
    #[serde(default)]
    pub catatan: String,
    #[serde(default, deserialize_with = "ledger::de_opt_i64")]
    pub akun_id: Option<i64>,
    #[serde(default)]
    pub ref_key: String,
}

pub async fn create_piutang(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    headers: HeaderMap,
    Form(form): Form<PiutangForm>,
) -> AppResult<Response> {
    d::validate_positive_cents(form.jumlah_cents, "Jumlah")?;
    let nama = form.nama.trim().to_string();
    if nama.is_empty() {
        return Err(AppError::bad("Nama wajib diisi"));
    }
    let jatuh_tempo = d::parse_ymd_optional(&form.jatuh_tempo, "Jatuh tempo")?;
    let janji_kembali = d::parse_ymd_optional(&form.janji_kembali, "Janji kembali")?;
    let ref_key = d::ref_key_from(&form.ref_key, &headers);

    let mut tx = state.db.begin().await?;
    if !ledger::claim_key(&mut tx, uid, ref_key.as_deref()).await? {
        tx.rollback().await?;
        return Ok(Redirect::to("/piutang").into_response());
    }

    let akun = d::resolve_akun(&mut tx, uid, form.akun_id).await?;
    let now_utc = time::now_utc_iso();
    sqlx::query(
        "INSERT INTO receivables (user_id, nama, jumlah_cents, dibayar_cents, jatuh_tempo, \
         janji_kembali, catatan, created_at) VALUES (?, ?, ?, 0, ?, ?, ?, ?)",
    )
    .bind(uid)
    .bind(&nama)
    .bind(form.jumlah_cents)
    .bind(&jatuh_tempo)
    .bind(&janji_kembali)
    .bind(form.catatan)
    .bind(&now_utc)
    .execute(&mut *tx)
    .await?;

    // Uang keluar saat piutang dibuat.
    if let Some(acc) = akun {
        ledger::apply_balance(&mut tx, uid, acc, -form.jumlah_cents).await?;
        sqlx::query(
            "INSERT INTO transactions (user_id, kind, tanggal, jumlah_cents, akun_id, catatan, created_at) \
             VALUES (?, 'penyesuaian', ?, ?, ?, ?, ?)",
        )
        .bind(uid)
        .bind(time::today_wib())
        .bind(-form.jumlah_cents)
        .bind(acc)
        .bind(format!("Piutang baru: {}", nama))
        .bind(&now_utc)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(Redirect::to("/piutang").into_response())
}

#[derive(Deserialize)]
pub struct BayarForm {
    #[serde(default, deserialize_with = "ledger::de_cents")]
    pub jumlah_cents: i64,
    #[serde(default, deserialize_with = "ledger::de_opt_i64")]
    pub akun_id: Option<i64>,
    #[serde(default)]
    pub ref_key: String,
}

pub async fn bayar_piutang(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<BayarForm>,
) -> AppResult<Response> {
    d::validate_positive_cents(form.jumlah_cents, "Jumlah bayar")?;
    let ref_key = d::ref_key_from(&form.ref_key, &headers);

    let mut tx = state.db.begin().await?;
    if !ledger::claim_key(&mut tx, uid, ref_key.as_deref()).await? {
        tx.rollback().await?;
        return Ok(Redirect::to("/piutang").into_response());
    }

    let row: Option<(i64, i64, String)> = sqlx::query_as(
        "SELECT jumlah_cents, dibayar_cents, nama FROM receivables WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?;
    let (jumlah_cents, dibayar_cents, nama) = row.ok_or(AppError::NotFound)?;
    let remaining = (jumlah_cents - dibayar_cents).max(0);
    if remaining <= 0 {
        return Err(AppError::bad("Piutang ini sudah lunas"));
    }
    // Clamp: pembayaran partial tidak boleh melebihi sisa.
    let bayar = form.jumlah_cents.min(remaining);

    let akun = d::resolve_akun(&mut tx, uid, form.akun_id).await?;
    let upd = sqlx::query(
        "UPDATE receivables SET dibayar_cents = dibayar_cents + ? \
         WHERE id = ? AND user_id = ? AND dibayar_cents + ? <= jumlah_cents",
    )
    .bind(bayar)
    .bind(id)
    .bind(uid)
    .bind(bayar)
    .execute(&mut *tx)
    .await?;
    if upd.rows_affected() == 0 {
        return Err(AppError::bad("Pembayaran melebihi sisa piutang"));
    }

    // Uang masuk saat piutang dibayar.
    if let Some(acc) = akun {
        ledger::apply_balance(&mut tx, uid, acc, bayar).await?;
        sqlx::query(
            "INSERT INTO transactions (user_id, kind, tanggal, jumlah_cents, akun_id, catatan, created_at) \
             VALUES (?, 'penyesuaian', ?, ?, ?, ?, ?)",
        )
        .bind(uid)
        .bind(time::today_wib())
        .bind(bayar)
        .bind(acc)
        .bind(format!("Pembayaran piutang dari {}", nama))
        .bind(time::now_utc_iso())
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(Redirect::to("/piutang").into_response())
}

#[derive(Deserialize)]
pub struct DeleteForm {
    #[serde(default)]
    pub ref_key: String,
}

pub async fn delete_piutang(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<DeleteForm>,
) -> AppResult<Response> {
    let ref_key = d::ref_key_from(&form.ref_key, &headers);
    let mut tx = state.db.begin().await?;
    if !ledger::claim_key(&mut tx, uid, ref_key.as_deref()).await? {
        tx.rollback().await?;
        return Ok(Redirect::to("/piutang").into_response());
    }

    let row: Option<(i64, i64, String)> = sqlx::query_as(
        "SELECT jumlah_cents, dibayar_cents, nama FROM receivables WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?;
    let (jumlah_cents, dibayar_cents, nama) = row.ok_or(AppError::NotFound)?;

    let delta = jumlah_cents - dibayar_cents;
    let orig_acc: Option<(i64,)> = sqlx::query_as(
        "SELECT akun_id FROM transactions \
         WHERE user_id = ? AND kind = 'penyesuaian' AND catatan = ? \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(uid)
    .bind(format!("Piutang baru: {}", nama))
    .fetch_optional(&mut *tx)
    .await?;
    let target_acc = match orig_acc {
        Some((acc,)) => Some(acc),
        None => d::resolve_akun(&mut tx, uid, None).await?,
    };
    if let Some(acc) = target_acc
        && delta != 0
    {
        // Balikkan create (-jumlah) & pembayaran (+dibayar) -> sisa piutang.
        ledger::apply_balance(&mut tx, uid, acc, delta).await?;
        sqlx::query(
            "INSERT INTO transactions (user_id, kind, tanggal, jumlah_cents, akun_id, catatan, created_at) \
             VALUES (?, 'penyesuaian', ?, ?, ?, ?, ?)",
        )
        .bind(uid)
        .bind(time::today_wib())
        .bind(delta)
        .bind(acc)
        .bind(format!("Hapus piutang: {}", nama))
        .bind(time::now_utc_iso())
        .execute(&mut *tx)
        .await?;
    }

    let del = sqlx::query("DELETE FROM receivables WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    if del.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }

    tx.commit().await?;
    Ok(Redirect::to("/piutang").into_response())
}
