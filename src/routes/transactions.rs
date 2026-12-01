use crate::auth::CurrentUser;
use crate::error::{AppError, AppResult};
use crate::services::ledger;
use crate::state::AppState;
use crate::views::{base_ctx, render};
use axum::extract::{Path, Query, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Sqlite, SqlitePool};

type TxRow = (i64, String, String, i64, String, String, String, String);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(list).post(create))
        .route("/{id}/delete", post(delete))
        .route("/export.csv", get(export_csv))
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub bulan: Option<String>,
    pub kind: Option<String>,
}

/// Validasi filter; `bulan = all` berarti tanpa filter bulan.
fn filters(q: &ListQuery) -> AppResult<(Option<String>, Option<String>)> {
    let bulan = q
        .bulan
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(b) = &bulan
        && b != "all"
        && !crate::time::valid_month(b)
    {
        return Err(AppError::bad("Bulan tidak valid (format YYYY-MM)."));
    }
    let kind = q
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(k) = &kind {
        ledger::require_kind(k)?;
    }
    Ok((bulan, kind))
}

async fn fetch_rows(
    db: &SqlitePool,
    uid: i64,
    bulan: Option<&str>,
    kind: Option<&str>,
    limit: Option<i64>,
) -> AppResult<Vec<TxRow>> {
    let mut qb = QueryBuilder::<Sqlite>::new(
        "SELECT t.id, t.kind, t.tanggal, t.jumlah_cents, a.nama, \
         COALESCE(b.nama, ''), COALESCE(c.nama, ''), t.catatan \
         FROM transactions t \
         JOIN accounts a ON a.id = t.akun_id AND a.user_id = t.user_id \
         LEFT JOIN accounts b ON b.id = t.akun_tujuan_id AND b.user_id = t.user_id \
         LEFT JOIN categories c ON c.id = t.kategori_id AND c.user_id = t.user_id \
         WHERE t.user_id = ",
    );
    qb.push_bind(uid);
    if let Some(b) = bulan.filter(|b| *b != "all") {
        qb.push(" AND substr(t.tanggal, 1, 7) = ");
        qb.push_bind(b);
    }
    if let Some(k) = kind {
        qb.push(" AND t.kind = ");
        qb.push_bind(k);
    }
    qb.push(" ORDER BY t.tanggal DESC, t.id DESC");
    if let Some(lim) = limit {
        qb.push(" LIMIT ");
        qb.push_bind(lim);
    }
    Ok(qb.build_query_as().fetch_all(db).await?)
}

async fn fetch_totals(
    db: &SqlitePool,
    uid: i64,
    bulan: Option<&str>,
    kind: Option<&str>,
) -> AppResult<(i64, i64)> {
    let mut qb = QueryBuilder::<Sqlite>::new(
        "SELECT COALESCE(SUM(CASE WHEN kind = 'pemasukan' THEN jumlah_cents ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN kind = 'pengeluaran' THEN jumlah_cents ELSE 0 END), 0) \
         FROM transactions WHERE user_id = ",
    );
    qb.push_bind(uid);
    if let Some(b) = bulan.filter(|b| *b != "all") {
        qb.push(" AND substr(tanggal, 1, 7) = ");
        qb.push_bind(b);
    }
    if let Some(k) = kind {
        qb.push(" AND kind = ");
        qb.push_bind(k);
    }
    Ok(qb.build_query_as().fetch_one(db).await?)
}

pub async fn list(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<ListQuery>,
) -> AppResult<Html<String>> {
    let (bulan, kind) = filters(&q)?;
    let rows = fetch_rows(&state.db, uid, bulan.as_deref(), kind.as_deref(), Some(500)).await?;
    let (total_masuk_cents, total_keluar_cents) =
        fetch_totals(&state.db, uid, bulan.as_deref(), kind.as_deref()).await?;

    let mut ctx = base_ctx(&state, uid).await?;
    let transaksi: Vec<Value> = rows
        .into_iter()
        .map(|(id, kind, tanggal, jumlah_cents, nama_akun, nama_tujuan, kategori, catatan)| {
            json!({
                "id": id,
                "kind": kind,
                "tanggal": tanggal,
                "jumlah_cents": jumlah_cents,
                "nama_akun": nama_akun,
                "nama_tujuan": nama_tujuan,
                "kategori": kategori,
                "catatan": catatan,
            })
        })
        .collect();

    let akun = ledger::user_accounts_json(&state.db, uid).await?;
    let kategori = ledger::user_categories_json(&state.db, uid).await?;

    ctx.insert("transaksi".into(), json!(transaksi));
    ctx.insert("akun".into(), json!(akun));
    ctx.insert("kategori".into(), json!(kategori));
    ctx.insert("filter_bulan".into(), json!(bulan.unwrap_or_else(|| "all".to_string())));
    ctx.insert("filter_kind".into(), json!(kind.unwrap_or_default()));
    ctx.insert("total_masuk_cents".into(), json!(total_masuk_cents));
    ctx.insert("total_keluar_cents".into(), json!(total_keluar_cents));
    render(&state, "transaksi.html", ctx)
}

/// Alias menerima juga nama pendek dari form (jumlah, akun, tujuan, kategori, tipe).
/// Semua field uang tetap integer cents — bukan rupiah.
#[derive(Debug, Deserialize)]
pub struct CreateTxForm {
    #[serde(alias = "tipe")]
    pub kind: String,
    pub tanggal: String,
    #[serde(default, alias = "jumlah", deserialize_with = "ledger::de_cents")]
    pub jumlah_cents: i64,
    #[serde(default, alias = "akun", deserialize_with = "ledger::de_i64_or_zero")]
    pub akun_id: i64,
    #[serde(default, alias = "tujuan", deserialize_with = "ledger::de_opt_i64")]
    pub akun_tujuan_id: Option<i64>,
    #[serde(default, alias = "kategori", deserialize_with = "ledger::de_opt_i64")]
    pub kategori_id: Option<i64>,
    #[serde(default)]
    pub catatan: String,
    pub ref_key: Option<String>,
}

pub async fn create(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<CreateTxForm>,
) -> AppResult<Response> {
    let kind = form.kind.trim();
    ledger::require_kind(kind)?;
    let tanggal = form.tanggal.trim();
    ledger::require_date(tanggal)?;
    if form.akun_id <= 0 {
        return Err(AppError::bad("Akun wajib dipilih."));
    }

    let amount = form.jumlah_cents;
    if kind == "penyesuaian" {
        if amount == 0 {
            return Err(AppError::bad("Jumlah penyesuaian tidak boleh nol."));
        }
    } else {
        ledger::require_amount(amount)?;
    }

    let tujuan = if kind == "transfer" {
        Some(form.akun_tujuan_id.ok_or(AppError::bad("Akun tujuan wajib diisi."))?)
    } else {
        None
    };
    if let Some(t) = tujuan
        && t == form.akun_id
    {
        return Err(AppError::bad("Akun tujuan harus berbeda dari akun sumber."));
    }

    let mut tx = state.db.begin().await?;
    if !ledger::claim_key(&mut tx, uid, form.ref_key.as_deref()).await? {
        return Ok(Redirect::to("/transaksi").into_response());
    }
    ledger::ensure_account(&mut tx, uid, form.akun_id).await?;
    if let Some(t) = tujuan {
        ledger::ensure_account(&mut tx, uid, t).await?;
    }
    if let Some(k) = form.kategori_id {
        let owned: Option<(i64,)> =
            sqlx::query_as("SELECT id FROM categories WHERE id = ? AND user_id = ?")
                .bind(k)
                .bind(uid)
                .fetch_optional(&mut *tx)
                .await?;
        if owned.is_none() {
            return Err(AppError::bad("Kategori tidak ditemukan."));
        }
    }

    // Arah saldo: pemasukan +, pengeluaran -, transfer -, penyesuaian = delta bertanda.
    match kind {
        "pemasukan" | "penyesuaian" => {
            ledger::apply_balance(&mut tx, uid, form.akun_id, amount).await?;
        }
        "pengeluaran" => {
            ledger::apply_balance(&mut tx, uid, form.akun_id, -amount).await?;
        }
        "transfer" => {
            let t = tujuan.ok_or(AppError::internal("transfer tanpa akun tujuan"))?;
            ledger::apply_balance(&mut tx, uid, form.akun_id, -amount).await?;
            ledger::apply_balance(&mut tx, uid, t, amount).await?;
        }
        _ => return Err(AppError::bad("Jenis transaksi tidak dikenal.")),
    }

    sqlx::query(
        "INSERT INTO transactions \
         (user_id, kind, tanggal, jumlah_cents, akun_id, akun_tujuan_id, kategori_id, \
          catatan, ref_key, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(uid)
    .bind(kind)
    .bind(tanggal)
    .bind(amount)
    .bind(form.akun_id)
    .bind(tujuan)
    .bind(form.kategori_id)
    .bind(form.catatan.trim())
    .bind(form.ref_key.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    .bind(crate::time::now_utc_iso())
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Redirect::to("/transaksi").into_response())
}

#[derive(Debug, Deserialize)]
pub struct KeyForm {
    pub ref_key: Option<String>,
}

pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<KeyForm>,
) -> AppResult<Response> {
    let mut tx = state.db.begin().await?;
    if !ledger::claim_key(&mut tx, uid, form.ref_key.as_deref()).await? {
        return Ok(Redirect::to("/transaksi").into_response());
    }

    let row: Option<(String, i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT kind, jumlah_cents, akun_id, akun_tujuan_id \
         FROM transactions WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?;
    let (kind, amount, akun_id, tujuan) = row.ok_or(AppError::NotFound)?;

    // Balik efek saldo persis seperti saat transaksi dibuat.
    match kind.as_str() {
        "pemasukan" | "penyesuaian" => {
            ledger::apply_balance(&mut tx, uid, akun_id, -amount).await?;
        }
        "pengeluaran" => {
            ledger::apply_balance(&mut tx, uid, akun_id, amount).await?;
        }
        "transfer" => {
            let t = tujuan.ok_or(AppError::internal("transfer tanpa akun tujuan"))?;
            ledger::apply_balance(&mut tx, uid, akun_id, amount).await?;
            ledger::apply_balance(&mut tx, uid, t, -amount).await?;
        }
        _ => return Err(AppError::internal("jenis transaksi tidak dikenal")),
    }

    sqlx::query("DELETE FROM transactions WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Redirect::to("/transaksi").into_response())
}

pub async fn export_csv(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<ListQuery>,
) -> AppResult<Response> {
    let (bulan, kind) = filters(&q)?;
    let rows = fetch_rows(&state.db, uid, bulan.as_deref(), kind.as_deref(), None).await?;

    let mut csv = String::from("id,kind,tanggal,jumlah_cents,nama_akun,nama_tujuan,kategori,catatan\r\n");
    for (id, kind, tanggal, jumlah_cents, nama_akun, nama_tujuan, kategori, catatan) in rows {
        csv.push_str(&format!(
            "{id},{},{},{},{},{},{},{}\r\n",
            ledger::csv_cell(&kind),
            tanggal,
            jumlah_cents,
            ledger::csv_cell(&nama_akun),
            ledger::csv_cell(&nama_tujuan),
            ledger::csv_cell(&kategori),
            ledger::csv_cell(&catatan),
        ));
    }

    // shortcut: CSV dibangun di memori (single-user personal finance, ribuan baris), bukan stream.
    Ok((
        [
            (CONTENT_TYPE, "text/csv; charset=utf-8"),
            (CONTENT_DISPOSITION, "attachment; filename=\"transaksi.csv\""),
        ],
        csv,
    )
        .into_response())
}
