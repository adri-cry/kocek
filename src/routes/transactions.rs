use crate::auth::CurrentUser;
use crate::error::{AppError, AppResult};
use crate::services::ledger;
use crate::state::AppState;
use crate::views::{base_ctx, render, rupiah};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Sqlite, SqlitePool};

type TxRow = (
    i64,
    String,
    String,
    i64,
    i64,
    Option<i64>,
    Option<i64>,
    String,
    String,
    String,
    String,
    String,
);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(list).post(create))
        .route("/quick", post(create_quick))
        .route("/{id}/edit", post(edit))
        .route("/{id}/delete", post(delete))
        .route("/export.csv", get(export_csv))
}

#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    pub bulan: Option<String>,
    pub kind: Option<String>,
    pub q: Option<String>,
    #[serde(default, deserialize_with = "ledger::de_opt_i64")]
    pub akun_id: Option<i64>,
    #[serde(default, deserialize_with = "ledger::de_opt_i64")]
    pub kategori_id: Option<i64>,
    pub dari: Option<String>,
    pub sampai: Option<String>,
    pub notice: Option<String>,
}

struct CleanFilter {
    bulan: Option<String>,
    kind: Option<String>,
    q: Option<String>,
    akun_id: Option<i64>,
    kategori_id: Option<i64>,
    dari: Option<String>,
    sampai: Option<String>,
}

fn clean_opt(s: &Option<String>) -> Option<String> {
    s.as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

fn tx_notice(code: Option<&str>) -> Option<&'static str> {
    match code {
        Some("saved") => Some("Transaksi berhasil disimpan."),
        Some("updated") => Some("Perubahan transaksi berhasil disimpan."),
        Some("deleted") => Some("Transaksi dihapus dan saldo akun telah disesuaikan."),
        _ => None,
    }
}

fn safe_return_to(raw: Option<&str>, default: &str) -> String {
    match raw.map(str::trim) {
        Some(p) if p.starts_with('/') && !p.starts_with("//") && !p.contains(['\r', '\n']) => {
            p.to_string()
        }
        _ => default.to_string(),
    }
}

/// Validasi seluruh parameter pencarian & filter transaksi.
fn parse_filters(q: &ListQuery) -> AppResult<CleanFilter> {
    let bulan = clean_opt(&q.bulan);
    if let Some(b) = &bulan
        && b != "all"
        && !crate::time::valid_month(b)
    {
        return Err(AppError::bad("Bulan tidak valid (format YYYY-MM)."));
    }
    let kind = clean_opt(&q.kind);
    if let Some(k) = &kind {
        ledger::require_kind(k)?;
    }
    let dari = clean_opt(&q.dari);
    if let Some(d) = &dari {
        ledger::require_date(d)?;
    }
    let sampai = clean_opt(&q.sampai);
    if let Some(s) = &sampai {
        ledger::require_date(s)?;
    }
    if let (Some(d), Some(s)) = (&dari, &sampai)
        && d > s
    {
        return Err(AppError::bad("Tanggal awal tidak boleh melebihi tanggal akhir."));
    }
    let search = clean_opt(&q.q).map(|s| s.chars().take(100).collect::<String>());
    Ok(CleanFilter {
        bulan,
        kind,
        q: search,
        akun_id: q.akun_id.filter(|&id| id > 0),
        kategori_id: q.kategori_id.filter(|&id| id > 0),
        dari,
        sampai,
    })
}

fn push_where(qb: &mut QueryBuilder<Sqlite>, uid: i64, f: &CleanFilter) {
    qb.push(" WHERE t.user_id = ");
    qb.push_bind(uid);
    if let Some(b) = f.bulan.as_deref().filter(|b| *b != "all") {
        qb.push(" AND substr(t.tanggal, 1, 7) = ");
        qb.push_bind(b.to_string());
    }
    if let Some(k) = f.kind.as_deref() {
        qb.push(" AND t.kind = ");
        qb.push_bind(k.to_string());
    }
    if let Some(aid) = f.akun_id {
        qb.push(" AND (t.akun_id = ");
        qb.push_bind(aid);
        qb.push(" OR t.akun_tujuan_id = ");
        qb.push_bind(aid);
        qb.push(")");
    }
    if let Some(kid) = f.kategori_id {
        qb.push(" AND t.kategori_id = ");
        qb.push_bind(kid);
    }
    if let Some(d) = f.dari.as_deref() {
        qb.push(" AND t.tanggal >= ");
        qb.push_bind(d.to_string());
    }
    if let Some(s) = f.sampai.as_deref() {
        qb.push(" AND t.tanggal <= ");
        qb.push_bind(s.to_string());
    }
    if let Some(q) = f.q.as_deref() {
        let pat = format!("%{}%", q.to_lowercase());
        qb.push(" AND (LOWER(t.catatan) LIKE ");
        qb.push_bind(pat.clone());
        qb.push(" OR LOWER(COALESCE(c.nama, '')) LIKE ");
        qb.push_bind(pat.clone());
        qb.push(" OR LOWER(a.nama) LIKE ");
        qb.push_bind(pat);
        qb.push(")");
    }
}

async fn fetch_rows(
    db: &SqlitePool,
    uid: i64,
    f: &CleanFilter,
    limit: Option<i64>,
) -> AppResult<Vec<TxRow>> {
    let mut qb = QueryBuilder::<Sqlite>::new(
        "SELECT t.id, t.kind, t.tanggal, t.jumlah_cents, t.akun_id, t.akun_tujuan_id, t.kategori_id, \
         a.nama, COALESCE(b.nama, ''), COALESCE(c.nama, ''), COALESCE(c.warna, '#a3aea5'), t.catatan \
         FROM transactions t \
         JOIN accounts a ON a.id = t.akun_id AND a.user_id = t.user_id \
         LEFT JOIN accounts b ON b.id = t.akun_tujuan_id AND b.user_id = t.user_id \
         LEFT JOIN categories c ON c.id = t.kategori_id AND c.user_id = t.user_id",
    );
    push_where(&mut qb, uid, f);
    qb.push(" ORDER BY t.tanggal DESC, t.id DESC");
    if let Some(lim) = limit {
        qb.push(" LIMIT ");
        qb.push_bind(lim);
    }
    Ok(qb.build_query_as().fetch_all(db).await?)
}

async fn fetch_totals(db: &SqlitePool, uid: i64, f: &CleanFilter) -> AppResult<(i64, i64)> {
    let mut qb = QueryBuilder::<Sqlite>::new(
        "SELECT COALESCE(SUM(CASE WHEN t.kind = 'pemasukan' THEN t.jumlah_cents ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN t.kind = 'pengeluaran' THEN t.jumlah_cents ELSE 0 END), 0) \
         FROM transactions t \
         JOIN accounts a ON a.id = t.akun_id AND a.user_id = t.user_id \
         LEFT JOIN categories c ON c.id = t.kategori_id AND c.user_id = t.user_id",
    );
    push_where(&mut qb, uid, f);
    Ok(qb.build_query_as().fetch_one(db).await?)
}

pub fn tx_row_to_json(row: TxRow) -> Value {
    let (
        id,
        kind,
        tanggal,
        jumlah_cents,
        akun_id,
        akun_tujuan_id,
        kategori_id,
        nama_akun,
        nama_tujuan,
        kategori,
        warna_kategori,
        catatan,
    ) = row;
    json!({
        "id": id,
        "kind": kind,
        "tanggal": tanggal,
        "jumlah_cents": jumlah_cents,
        "akun_id": akun_id,
        "akun_tujuan_id": akun_tujuan_id,
        "kategori_id": kategori_id,
        "nama_akun": nama_akun,
        "nama_tujuan": nama_tujuan,
        "kategori": kategori,
        "warna_kategori": warna_kategori,
        "catatan": catatan,
    })
}

pub async fn list(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<ListQuery>,
) -> AppResult<Html<String>> {
    let f = parse_filters(&q)?;
    let rows = fetch_rows(&state.db, uid, &f, Some(500)).await?;
    let (total_masuk_cents, total_keluar_cents) = fetch_totals(&state.db, uid, &f).await?;

    let mut ctx = base_ctx(&state, uid).await?;
    let transaksi: Vec<Value> = rows.into_iter().map(tx_row_to_json).collect();
    let akun = ledger::user_accounts_json(&state.db, uid).await?;
    let kategori = ledger::user_categories_json(&state.db, uid).await?;

    let has_extra_filter = f.q.is_some()
        || f.akun_id.is_some()
        || f.kategori_id.is_some()
        || f.dari.is_some()
        || f.sampai.is_some();

    ctx.insert("transaksi".into(), json!(transaksi));
    ctx.insert("akun".into(), json!(akun));
    ctx.insert("kategori".into(), json!(kategori));
    ctx.insert("notice".into(), json!(tx_notice(q.notice.as_deref())));
    ctx.insert(
        "filter_bulan".into(),
        json!(f.bulan.unwrap_or_else(|| "all".to_string())),
    );
    ctx.insert("filter_kind".into(), json!(f.kind.unwrap_or_default()));
    ctx.insert("filter_q".into(), json!(f.q.unwrap_or_default()));
    ctx.insert("filter_akun_id".into(), json!(f.akun_id));
    ctx.insert("filter_kategori_id".into(), json!(f.kategori_id));
    ctx.insert("filter_dari".into(), json!(f.dari.unwrap_or_default()));
    ctx.insert("filter_sampai".into(), json!(f.sampai.unwrap_or_default()));
    ctx.insert("has_extra_filter".into(), json!(has_extra_filter));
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
    pub return_to: Option<String>,
}

struct ValidatedTx<'a> {
    kind: &'a str,
    tanggal: &'a str,
    amount: i64,
    akun_id: i64,
    tujuan: Option<i64>,
    kategori_id: Option<i64>,
    catatan: &'a str,
}

fn validate_tx_form(form: &CreateTxForm) -> AppResult<ValidatedTx<'_>> {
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
        Some(
            form.akun_tujuan_id
                .ok_or_else(|| AppError::bad("Akun tujuan wajib diisi."))?,
        )
    } else {
        None
    };
    if let Some(t) = tujuan
        && t == form.akun_id
    {
        return Err(AppError::bad("Akun tujuan harus berbeda dari akun sumber."));
    }
    let kategori_id = if kind == "transfer" {
        None
    } else {
        form.kategori_id.filter(|&k| k > 0)
    };
    Ok(ValidatedTx {
        kind,
        tanggal,
        amount,
        akun_id: form.akun_id,
        tujuan,
        kategori_id,
        catatan: form.catatan.trim(),
    })
}

pub async fn insert_tx_record(
    db: &SqlitePool,
    uid: i64,
    form: &CreateTxForm,
) -> AppResult<Option<i64>> {
    let v = validate_tx_form(form)?;
    let mut tx = db.begin().await?;
    if !ledger::claim_key(&mut tx, uid, form.ref_key.as_deref()).await? {
        tx.rollback().await?;
        return Ok(None);
    }
    ledger::ensure_account(&mut tx, uid, v.akun_id).await?;
    if let Some(t) = v.tujuan {
        ledger::ensure_account(&mut tx, uid, t).await?;
    }
    if let Some(k) = v.kategori_id {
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

    ledger::apply_tx_balance(&mut tx, uid, v.kind, v.akun_id, v.tujuan, v.amount).await?;

    let res = sqlx::query(
        "INSERT INTO transactions \
         (user_id, kind, tanggal, jumlah_cents, akun_id, akun_tujuan_id, kategori_id, \
          catatan, ref_key, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(uid)
    .bind(v.kind)
    .bind(v.tanggal)
    .bind(v.amount)
    .bind(v.akun_id)
    .bind(v.tujuan)
    .bind(v.kategori_id)
    .bind(v.catatan)
    .bind(form.ref_key.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    .bind(crate::time::now_utc_iso())
    .execute(&mut *tx)
    .await?;

    let new_id = res.last_insert_rowid();
    tx.commit().await?;
    Ok(Some(new_id))
}

pub async fn create(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<CreateTxForm>,
) -> AppResult<Response> {
    let dest = safe_return_to(form.return_to.as_deref(), "/transaksi?notice=saved");
    insert_tx_record(&state.db, uid, &form).await?;
    Ok(Redirect::to(&dest).into_response())
}

/// Endpoint AJAX untuk modal Quick-Add 3 detik tanpa reload penuh.
pub async fn create_quick(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<CreateTxForm>,
) -> Response {
    match insert_tx_record(&state.db, uid, &form).await {
        Ok(tx_id) => {
            let saldo: (i64,) =
                sqlx::query_as("SELECT COALESCE(SUM(saldo_cents), 0) FROM accounts WHERE user_id = ?")
                    .bind(uid)
                    .fetch_one(&state.db)
                    .await
                    .unwrap_or((0,));
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "id": tx_id,
                    "duplicate": tx_id.is_none(),
                    "message": format!("Tersimpan · {}", rupiah(form.jumlah_cents)),
                    "saldo_cents": saldo.0,
                    "saldo_rupiah": rupiah(saldo.0),
                })),
            )
                .into_response()
        }
        Err(err) => {
            let (status, msg) = match &err {
                AppError::BadRequest(m) => (StatusCode::BAD_REQUEST, m.clone()),
                AppError::Conflict(m) => (StatusCode::CONFLICT, m.clone()),
                AppError::Forbidden => (StatusCode::FORBIDDEN, "Akses ditolak.".to_string()),
                AppError::NotFound => (StatusCode::NOT_FOUND, "Data tidak ditemukan.".to_string()),
                AppError::Unauthorized => (StatusCode::UNAUTHORIZED, "Sesi berakhir, silakan masuk kembali.".to_string()),
                AppError::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "Gagal menyimpan transaksi.".to_string()),
            };
            (status, Json(json!({ "ok": false, "error": msg }))).into_response()
        }
    }
}

pub async fn edit(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<CreateTxForm>,
) -> AppResult<Response> {
    let v = validate_tx_form(&form)?;
    let dest = safe_return_to(form.return_to.as_deref(), "/transaksi?notice=updated");

    let mut tx = state.db.begin().await?;
    if !ledger::claim_key(&mut tx, uid, form.ref_key.as_deref()).await? {
        tx.rollback().await?;
        return Ok(Redirect::to(&dest).into_response());
    }

    let old: Option<(String, i64, i64, Option<i64>)> = sqlx::query_as(
        "SELECT kind, jumlah_cents, akun_id, akun_tujuan_id \
         FROM transactions WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?;
    let (old_kind, old_amount, old_akun_id, old_tujuan) = old.ok_or(AppError::NotFound)?;

    ledger::ensure_account(&mut tx, uid, v.akun_id).await?;
    if let Some(t) = v.tujuan {
        ledger::ensure_account(&mut tx, uid, t).await?;
    }
    if let Some(k) = v.kategori_id {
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

    // 1. Balik efek saldo transaksi lama, 2. Terapkan efek saldo transaksi baru.
    ledger::reverse_tx_balance(&mut tx, uid, &old_kind, old_akun_id, old_tujuan, old_amount).await?;
    ledger::apply_tx_balance(&mut tx, uid, v.kind, v.akun_id, v.tujuan, v.amount).await?;

    sqlx::query(
        "UPDATE transactions SET kind = ?, tanggal = ?, jumlah_cents = ?, akun_id = ?, \
         akun_tujuan_id = ?, kategori_id = ?, catatan = ? WHERE id = ? AND user_id = ?",
    )
    .bind(v.kind)
    .bind(v.tanggal)
    .bind(v.amount)
    .bind(v.akun_id)
    .bind(v.tujuan)
    .bind(v.kategori_id)
    .bind(v.catatan)
    .bind(id)
    .bind(uid)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Redirect::to(&dest).into_response())
}

#[derive(Debug, Deserialize)]
pub struct KeyForm {
    pub ref_key: Option<String>,
    pub return_to: Option<String>,
}

pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<KeyForm>,
) -> AppResult<Response> {
    let dest = safe_return_to(form.return_to.as_deref(), "/transaksi?notice=deleted");
    let mut tx = state.db.begin().await?;
    if !ledger::claim_key(&mut tx, uid, form.ref_key.as_deref()).await? {
        return Ok(Redirect::to(&dest).into_response());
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

    ledger::reverse_tx_balance(&mut tx, uid, &kind, akun_id, tujuan, amount).await?;

    sqlx::query("DELETE FROM transactions WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Redirect::to(&dest).into_response())
}

pub async fn export_csv(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<ListQuery>,
) -> AppResult<Response> {
    let f = parse_filters(&q)?;
    let rows = fetch_rows(&state.db, uid, &f, None).await?;

    let mut csv =
        String::from("id,kind,tanggal,jumlah_cents,nama_akun,nama_tujuan,kategori,catatan\r\n");
    for (
        id,
        kind,
        tanggal,
        jumlah_cents,
        _aid,
        _tid,
        _kid,
        nama_akun,
        nama_tujuan,
        kategori,
        _warna,
        catatan,
    ) in rows
    {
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
