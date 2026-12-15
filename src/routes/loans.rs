use crate::auth::CurrentUser;
use crate::error::{AppError, AppResult};
use crate::services::{debt as d, ledger};
use crate::state::AppState;
use crate::time;
use crate::views::{base_ctx, render};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::json;
use sqlx::SqlitePool;

type LoanSummaryRow = (i64, String, String, i32, String, i64, i64, Option<String>);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(halaman))
        .route("/loan", post(create_loan))
        .route("/{id}/pay", post(pay_installment))
        .route("/{id}/delete", post(delete_loan))
}

#[derive(Deserialize)]
pub struct BulanQuery {
    pub bulan: Option<String>,
}

pub async fn halaman(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<BulanQuery>,
) -> AppResult<Html<String>> {
    let mut ctx = base_ctx(&state, uid).await?;
    let bulan = match q.bulan.as_deref() {
        Some(b) if time::valid_month(b) => b.to_string(),
        _ => "all".to_string(),
    };

    let loan_rows: Vec<LoanSummaryRow> = sqlx::query_as(
        "SELECT l.id, l.kode, l.nama, l.tenor, l.created_at, \
                COALESCE(SUM(i.jumlah_cents), 0), COALESCE(SUM(MIN(i.paid_cents, i.jumlah_cents)), 0), \
                MIN(CASE WHEN i.paid_cents < i.jumlah_cents \
                          AND (? = 'all' OR substr(i.jatuh_tempo,1,7) = ?) \
                         THEN i.jatuh_tempo END) AS next_due \
         FROM loans l \
         LEFT JOIN installments i ON i.loan_id = l.id AND i.user_id = l.user_id \
         WHERE l.user_id = ? AND (? = 'all' OR EXISTS ( \
           SELECT 1 FROM installments f WHERE f.user_id = l.user_id AND f.loan_id = l.id \
           AND substr(f.jatuh_tempo,1,7) = ?)) \
         GROUP BY l.id \
         ORDER BY (next_due IS NULL) ASC, next_due ASC, l.created_at DESC, l.id DESC",
    )
    .bind(&bulan)
    .bind(&bulan)
    .bind(uid)
    .bind(&bulan)
    .bind(&bulan)
    .fetch_all(&state.db)
    .await?;

    let mut loans = Vec::new();
    for (id, kode, nama, tenor, created_at, total, paid, _next_due) in loan_rows {
        let (pokok_cents, terbayar_cents, sisa_cents) = d::clamp_loan_totals(total, paid);
        loans.push(json!({
            "id": id,
            "kode": kode,
            "nama": nama,
            "pokok_cents": pokok_cents,
            "tenor": tenor,
            "terbayar_cents": terbayar_cents,
            "sisa_cents": sisa_cents,
            "created_at": created_at,
        }));
    }

    let rows: Vec<(i64, i64, String, i64, String, i64, i64)> = sqlx::query_as(
        "SELECT i.id, i.loan_id, l.nama, i.no, i.jatuh_tempo, i.jumlah_cents, i.paid_cents \
         FROM installments i JOIN loans l ON l.id = i.loan_id \
         WHERE i.user_id = ? AND (? = 'all' OR substr(i.jatuh_tempo,1,7) = ?) \
         ORDER BY i.jatuh_tempo ASC, i.loan_id ASC, i.no ASC",
    )
    .bind(uid)
    .bind(&bulan)
    .bind(&bulan)
    .fetch_all(&state.db)
    .await?;

    let mut installments = Vec::new();
    for (id, loan_id, nama_pinjaman, no, jatuh_tempo, jumlah_cents, paid_cents) in rows {
        let (status, lunas) = d::status_from_paid(paid_cents, jumlah_cents);
        installments.push(json!({
            "id": id,
            "loan_id": loan_id,
            "nama_pinjaman": nama_pinjaman,
            "no": no,
            "jatuh_tempo": jatuh_tempo,
            "jumlah_cents": jumlah_cents,
            "paid_cents": paid_cents,
            "status": status,
            "lunas": lunas,
        }));
    }

    let target_bulan = if bulan == "all" {
        time::current_month_wib()
    } else {
        bulan.clone()
    };
    let bulanan_rows: Vec<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT substr(jatuh_tempo, 1, 7) AS bln, \
                COALESCE(SUM(jumlah_cents), 0), \
                COALESCE(SUM(MIN(paid_cents, jumlah_cents)), 0), \
                COUNT(*) \
         FROM installments \
         WHERE user_id = ? \
         GROUP BY bln \
         HAVING SUM(MAX(jumlah_cents - paid_cents, 0)) > 0 OR bln = ? \
         ORDER BY bln ASC",
    )
    .bind(uid)
    .bind(&target_bulan)
    .fetch_all(&state.db)
    .await?;

    let mut bulanan = Vec::new();
    let mut aktif_tagihan: i64 = 0;
    let mut aktif_terbayar: i64 = 0;
    let mut aktif_sisa: i64 = 0;
    let mut aktif_jumlah: i64 = 0;
    for (bln, tagihan, terbayar, jumlah) in bulanan_rows {
        let sisa = (tagihan - terbayar).max(0);
        if bln == target_bulan {
            aktif_tagihan = tagihan;
            aktif_terbayar = terbayar;
            aktif_sisa = sisa;
            aktif_jumlah = jumlah;
        }
        bulanan.push(json!({
            "bulan": bln,
            "tagihan_cents": tagihan,
            "terbayar_cents": terbayar,
            "sisa_cents": sisa,
            "jumlah": jumlah,
        }));
    }

    let akun = ledger::user_accounts_json(&state.db, uid).await?;
    ctx.insert("loans".into(), json!(loans));
    ctx.insert("installments".into(), json!(installments));
    ctx.insert("bulanan".into(), json!(bulanan));
    ctx.insert(
        "bulan_aktif".into(),
        json!({
            "bulan": target_bulan,
            "tagihan_cents": aktif_tagihan,
            "terbayar_cents": aktif_terbayar,
            "sisa_cents": aktif_sisa,
            "jumlah": aktif_jumlah,
        }),
    );
    ctx.insert("filter_bulan".into(), json!(bulan));
    ctx.insert("akun".into(), json!(akun));
    render(&state, "cicilan.html", ctx)
}

#[derive(Deserialize)]
pub struct LoanForm {
    #[serde(default)]
    pub kode: String,
    pub nama: String,
    #[serde(default, deserialize_with = "ledger::de_cents")]
    pub pokok_cents: i64,
    #[serde(default, deserialize_with = "ledger::de_i64_or_zero")]
    pub tenor: i64,
    #[serde(default)]
    pub tanggal_mulai: String,
    #[serde(default)]
    pub catatan: String,
    #[serde(default, deserialize_with = "ledger::de_opt_i64")]
    pub akun_id: Option<i64>,
    #[serde(default)]
    pub ref_key: String,
}

pub async fn insert_loan_record(
    db: &SqlitePool,
    uid: i64,
    form: &LoanForm,
    ref_key: Option<&str>,
) -> AppResult<Option<i64>> {
    let pokok = form.pokok_cents;
    d::validate_positive_cents(pokok, "Pokok")?;
    if !(1..=600).contains(&form.tenor) {
        return Err(AppError::bad("Tenor harus antara 1 dan 600"));
    }
    let tenor = form.tenor as i32;
    // Tiap installment butuh >= 1 cent (CHECK jumlah_cents > 0).
    if pokok < tenor as i64 {
        return Err(AppError::bad("Pokok terlalu kecil untuk tenor ini"));
    }
    let tanggal_mulai = if form.tanggal_mulai.trim().is_empty() {
        time::today_wib()
    } else {
        d::parse_ymd_required(form.tanggal_mulai.trim(), "Tanggal mulai")?
    };
    let nama = form.nama.trim().to_string();
    if nama.is_empty() {
        return Err(AppError::bad("Nama pinjaman wajib diisi"));
    }
    let kode = if form.kode.trim().is_empty() {
        format!("UTG-{}", uuid::Uuid::new_v4().simple())
    } else {
        form.kode.trim().to_string()
    };

    let mut tx = db.begin().await?;
    if !ledger::claim_key(&mut tx, uid, ref_key).await? {
        tx.rollback().await?;
        return Ok(None);
    }

    let dupe: Option<(i64,)> = sqlx::query_as("SELECT id FROM loans WHERE user_id = ? AND kode = ?")
        .bind(uid)
        .bind(&kode)
        .fetch_optional(&mut *tx)
        .await?;
    if dupe.is_some() {
        return Err(AppError::bad("Kode pinjaman sudah digunakan"));
    }

    // Hanya cairkan ke saldo akun jika user eksplisit memilih akun pencairan.
    // Jika kosong (PayLater / tagihan berjalan), pokok_cents disimpan 0 agar tidak menyentuh saldo.
    let akun = match form.akun_id {
        Some(acc) => {
            ledger::ensure_account(&mut tx, uid, acc).await?;
            Some(acc)
        }
        None => None,
    };
    let pokok_disimpan = if akun.is_some() { pokok } else { 0 };
    let created_at = time::now_utc_iso();
    let insert_res = sqlx::query(
        "INSERT INTO loans (user_id, kode, nama, pokok_cents, tenor, tanggal_mulai, catatan, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(uid)
    .bind(&kode)
    .bind(&nama)
    .bind(pokok_disimpan)
    .bind(tenor)
    .bind(&tanggal_mulai)
    .bind(&form.catatan)
    .bind(&created_at)
    .execute(&mut *tx)
    .await;
    let loan_id = match insert_res {
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return Err(AppError::bad("Kode pinjaman sudah digunakan"));
        }
        Err(e) => return Err(e.into()),
        Ok(r) => r.last_insert_rowid(),
    };

    let base = pokok / tenor as i64;
    let remainder = pokok % tenor as i64;
    for i in 1..=tenor {
        let jumlah_cents = base + if i == tenor { remainder } else { 0 };
        let jatuh_tempo = time::add_months_clamped(&tanggal_mulai, i);
        sqlx::query(
            "INSERT INTO installments (user_id, loan_id, no, jatuh_tempo, jumlah_cents, paid_cents) \
             VALUES (?, ?, ?, ?, ?, 0)",
        )
        .bind(uid)
        .bind(loan_id)
        .bind(i)
        .bind(&jatuh_tempo)
        .bind(jumlah_cents)
        .execute(&mut *tx)
        .await?;
    }

    if let Some(acc) = akun {
        ledger::apply_balance(&mut tx, uid, acc, pokok).await?;
        sqlx::query(
            "INSERT INTO transactions (user_id, kind, tanggal, jumlah_cents, akun_id, catatan, created_at) \
             VALUES (?, 'penyesuaian', ?, ?, ?, ?, ?)",
        )
        .bind(uid)
        .bind(&tanggal_mulai)
        .bind(pokok)
        .bind(acc)
        .bind(format!("Pencairan pinjaman: {} ({})", nama, kode))
        .bind(&created_at)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(Some(loan_id))
}

pub async fn create_loan(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    headers: HeaderMap,
    Form(form): Form<LoanForm>,
) -> AppResult<Response> {
    let ref_key = d::ref_key_from(&form.ref_key, &headers);
    insert_loan_record(&state.db, uid, &form, ref_key.as_deref()).await?;
    Ok(Redirect::to("/cicilan").into_response())
}

#[derive(Deserialize)]
pub struct PayForm {
    #[serde(default, deserialize_with = "ledger::de_cents")]
    pub jumlah_cents: i64,
    #[serde(default)]
    pub tanggal: String,
    #[serde(default)]
    pub catatan: String,
    #[serde(default, deserialize_with = "ledger::de_opt_i64")]
    pub akun_id: Option<i64>,
    #[serde(default)]
    pub ref_key: String,
}

/// `id` = installment id (tombol Bayar di baris cicilan).
pub async fn pay_installment(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<PayForm>,
) -> AppResult<Response> {
    d::validate_positive_cents(form.jumlah_cents, "Jumlah bayar")?;
    let dibayar_at = if form.tanggal.trim().is_empty() {
        time::today_wib()
    } else {
        d::parse_ymd_required(form.tanggal.trim(), "Tanggal bayar")?
    };
    let ref_key = d::ref_key_from(&form.ref_key, &headers);

    let mut tx = state.db.begin().await?;
    if !ledger::claim_key(&mut tx, uid, ref_key.as_deref()).await? {
        tx.rollback().await?;
        return Ok(Redirect::to("/cicilan").into_response());
    }

    let row: Option<(i64, i64, String, i64)> = sqlx::query_as(
        "SELECT i.jumlah_cents, i.paid_cents, l.nama, i.no \
         FROM installments i JOIN loans l ON l.id = i.loan_id \
         WHERE i.id = ? AND i.user_id = ?",
    )
    .bind(id)
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?;
    let (jumlah_cents, paid_cents, loan_nama, inst_no) = row.ok_or(AppError::NotFound)?;
    let remaining = (jumlah_cents - paid_cents).max(0);
    if remaining <= 0 {
        return Err(AppError::bad("Cicilan ini sudah lunas"));
    }
    // Clamp: tidak pernah bayar melebihi sisa.
    let bayar = form.jumlah_cents.min(remaining);

    let akun = d::resolve_akun(&mut tx, uid, form.akun_id).await?;
    let now = time::now_utc_iso();

    sqlx::query(
        "INSERT INTO payments (user_id, installment_id, jumlah_cents, dibayar_at, catatan, created_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(uid)
    .bind(id)
    .bind(bayar)
    .bind(&dibayar_at)
    .bind(&form.catatan)
    .bind(&now)
    .execute(&mut *tx)
    .await?;

    let upd = sqlx::query(
        "UPDATE installments SET paid_cents = paid_cents + ? \
         WHERE id = ? AND user_id = ? AND paid_cents + ? <= jumlah_cents",
    )
    .bind(bayar)
    .bind(id)
    .bind(uid)
    .bind(bayar)
    .execute(&mut *tx)
    .await?;
    if upd.rows_affected() == 0 {
        return Err(AppError::bad("Pembayaran melebihi sisa cicilan"));
    }

    if let Some(acc) = akun {
        ledger::apply_balance(&mut tx, uid, acc, -bayar).await?;
        let tx_note = if form.catatan.trim().is_empty() {
            format!("Bayar cicilan {} ke-{}", loan_nama, inst_no)
        } else {
            format!("Bayar cicilan {} ke-{}: {}", loan_nama, inst_no, form.catatan.trim())
        };
        sqlx::query(
            "INSERT INTO transactions (user_id, kind, tanggal, jumlah_cents, akun_id, catatan, created_at) \
             VALUES (?, 'pengeluaran', ?, ?, ?, ?, ?)",
        )
        .bind(uid)
        .bind(&dibayar_at)
        .bind(bayar)
        .bind(acc)
        .bind(tx_note)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(Redirect::to("/cicilan").into_response())
}

#[derive(Deserialize)]
pub struct DeleteForm {
    #[serde(default)]
    pub ref_key: String,
}

pub async fn delete_loan(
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
        return Ok(Redirect::to("/cicilan").into_response());
    }

    let row: Option<(String, String, i64)> =
        sqlx::query_as("SELECT nama, kode, pokok_cents FROM loans WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?;
    let (loan_nama, loan_kode, pokok_disimpan) = row.ok_or(AppError::NotFound)?;

    // Data migrasi punya pokok_cents = 0 (tidak pernah dicairkan ke saldo akun Kocek),
    // jadi penghapusan hanya membalik saldo untuk pinjaman yang dibuat lewat Kocek.
    if pokok_disimpan > 0 {
        let totals: Option<(i64, i64)> = sqlx::query_as(
            "SELECT COALESCE(SUM(jumlah_cents),0), COALESCE(SUM(paid_cents),0) \
             FROM installments WHERE user_id = ? AND loan_id = ?",
        )
        .bind(uid)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let (total, paid) = totals.unwrap_or((0, 0));
        let (_, terbayar, _) = d::clamp_loan_totals(total, paid);
        let delta = terbayar - pokok_disimpan;

        // Cari akun yang sebenarnya menerima pencairan lewat catatan unik (nama + kode).
        let disb_acc: Option<(i64,)> = sqlx::query_as(
            "SELECT akun_id FROM transactions \
             WHERE user_id = ? AND kind = 'penyesuaian' AND catatan = ? \
             ORDER BY id DESC LIMIT 1",
        )
        .bind(uid)
        .bind(format!("Pencairan pinjaman: {} ({})", loan_nama, loan_kode))
        .fetch_optional(&mut *tx)
        .await?;
        let target_acc = match disb_acc {
            Some((acc,)) => Some(acc),
            None => d::resolve_akun(&mut tx, uid, None).await?,
        };
        if let Some(acc) = target_acc
            && delta != 0
        {
            ledger::apply_balance(&mut tx, uid, acc, delta).await?;
            sqlx::query(
                "INSERT INTO transactions (user_id, kind, tanggal, jumlah_cents, akun_id, catatan, created_at) \
                 VALUES (?, 'penyesuaian', ?, ?, ?, ?, ?)",
            )
            .bind(uid)
            .bind(time::today_wib())
            .bind(delta)
            .bind(acc)
            .bind(format!("Pembatalan pinjaman: {}", loan_nama))
            .bind(time::now_utc_iso())
            .execute(&mut *tx)
            .await?;
        }
    }

    let del = sqlx::query("DELETE FROM loans WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    if del.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }

    tx.commit().await?;
    Ok(Redirect::to("/cicilan").into_response())
}
