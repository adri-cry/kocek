use crate::auth::CurrentUser;
use crate::error::{AppError, AppResult};
use crate::services::ledger;
use crate::state::AppState;
use crate::views::{base_ctx, render};
use axum::extract::{Path, State};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::{Value, json};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(index).post(create))
        .route("/{id}/delete", post(delete))
        .route("/{id}/adjust", post(adjust))
        .route("/{id}", get(detail))
}

/// Mutasi terakhir. Kalau `akun_id` ada, hanya transaksi yang menyentuh akun itu.
async fn mutasi(state: &AppState, uid: i64, akun_id: Option<i64>) -> AppResult<Vec<Value>> {
    let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT t.tanggal, t.kind, t.jumlah_cents, t.catatan, a.nama, COALESCE(b.nama, '') \
         FROM transactions t \
         JOIN accounts a ON a.id = t.akun_id AND a.user_id = t.user_id \
         LEFT JOIN accounts b ON b.id = t.akun_tujuan_id AND b.user_id = t.user_id \
         WHERE t.user_id = ",
    );
    qb.push_bind(uid);
    if let Some(id) = akun_id {
        qb.push(" AND (t.akun_id = ");
        qb.push_bind(id);
        qb.push(" OR t.akun_tujuan_id = ");
        qb.push_bind(id);
        qb.push(")");
    }
    qb.push(" ORDER BY t.tanggal DESC, t.id DESC LIMIT 50");

    let rows: Vec<(String, String, i64, String, String, String)> =
        qb.build_query_as().fetch_all(&state.db).await?;
    Ok(rows
        .into_iter()
        .map(|(tanggal, kind, jumlah_cents, catatan, nama_akun, nama_tujuan)| {
            json!({
                "tanggal": tanggal,
                "kind": kind,
                "jumlah_cents": jumlah_cents,
                "catatan": catatan,
                "nama_akun": nama_akun,
                "nama_tujuan": nama_tujuan,
            })
        })
        .collect())
}

pub async fn index(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
) -> AppResult<Html<String>> {
    let mut ctx = base_ctx(&state, uid).await?;
    let akun = ledger::user_accounts_json(&state.db, uid).await?;
    let total_saldo: i64 = akun.iter().filter_map(|a| a["saldo_cents"].as_i64()).sum();
    ctx.insert("akun".into(), json!(akun));
    ctx.insert("total_saldo_cents".into(), json!(total_saldo));
    ctx.insert("selected_akun".into(), Value::Null);
    ctx.insert("mutasi".into(), json!(mutasi(&state, uid, None).await?));
    render(&state, "akun.html", ctx)
}

pub async fn detail(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
) -> AppResult<Html<String>> {
    let row: Option<(String, i64)> =
        sqlx::query_as("SELECT nama, saldo_cents FROM accounts WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(uid)
            .fetch_optional(&state.db)
            .await?;
    let (nama, saldo_cents) = row.ok_or(AppError::NotFound)?;

    let mut ctx = base_ctx(&state, uid).await?;
    let akun = ledger::user_accounts_json(&state.db, uid).await?;
    let total_saldo: i64 = akun.iter().filter_map(|a| a["saldo_cents"].as_i64()).sum();
    ctx.insert("akun".into(), json!(akun));
    ctx.insert("total_saldo_cents".into(), json!(total_saldo));
    ctx.insert(
        "selected_akun".into(),
        json!({ "id": id, "nama": nama, "saldo_cents": saldo_cents }),
    );
    ctx.insert("mutasi".into(), json!(mutasi(&state, uid, Some(id)).await?));
    render(&state, "akun.html", ctx)
}

#[derive(Debug, Deserialize)]
pub struct CreateForm {
    pub nama: String,
    #[serde(default, alias = "saldo", deserialize_with = "ledger::de_cents")]
    pub saldo_cents: i64,
    pub ref_key: Option<String>,
}

pub async fn create(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<CreateForm>,
) -> AppResult<Response> {
    let nama = form.nama.trim().to_string();
    if nama.is_empty() {
        return Err(AppError::bad("Nama akun wajib diisi."));
    }
    if form.saldo_cents < 0 {
        return Err(AppError::bad("Saldo awal tidak boleh negatif."));
    }

    let mut tx = state.db.begin().await?;
    if !ledger::claim_key(&mut tx, uid, form.ref_key.as_deref()).await? {
        return Ok(Redirect::to("/akun").into_response());
    }

    let now = crate::time::now_utc_iso();
    let result = sqlx::query(
        "INSERT INTO accounts (user_id, nama, saldo_cents, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(uid)
    .bind(&nama)
    .bind(form.saldo_cents)
    .bind(&now)
    .bind(&now)
    .execute(&mut *tx)
    .await;
    match result {
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return Err(AppError::bad("Akun dengan nama itu sudah ada."));
        }
        Err(e) => return Err(e.into()),
        Ok(_) => {}
    }

    tx.commit().await?;
    Ok(Redirect::to("/akun").into_response())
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
        return Ok(Redirect::to("/akun").into_response());
    }

    // Jangan hapus akun yang masih dirujuk transaksi (FK akan menolak juga,
    // tapi pesan ini jelas untuk user).
    let used: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM transactions WHERE user_id = ? AND (akun_id = ? OR akun_tujuan_id = ?)",
    )
    .bind(uid)
    .bind(id)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if used.0 > 0 {
        return Err(AppError::bad("Akun tidak bisa dihapus karena masih memiliki transaksi."));
    }

    let used_rec: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM recurring WHERE user_id = ? AND akun_id = ?",
    )
    .bind(uid)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if used_rec.0 > 0 {
        return Err(AppError::bad("Akun tidak bisa dihapus karena masih dipakai jadwal berulang."));
    }

    let result = sqlx::query("DELETE FROM accounts WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }

    tx.commit().await?;
    Ok(Redirect::to("/akun").into_response())
}

#[derive(Debug, Deserialize)]
pub struct AdjustForm {
    /// Delta bertanda (boleh negatif) — dipakai bila `mode != "target"`.
    #[serde(default, alias = "delta_cents", deserialize_with = "ledger::de_cents")]
    pub jumlah_cents: i64,
    /// Saldo akhir nyata di rekening/dompet — selisih dihitung otomatis bila `mode == "target"`.
    #[serde(default, deserialize_with = "ledger::de_opt_i64")]
    pub target_cents: Option<i64>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub tanggal: String,
    #[serde(default)]
    pub catatan: String,
    pub ref_key: Option<String>,
}

pub async fn adjust(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<AdjustForm>,
) -> AppResult<Response> {
    let is_target_mode = form.mode.as_deref() == Some("target") || form.target_cents.is_some();
    if !is_target_mode && form.jumlah_cents == 0 {
        return Err(AppError::bad("Jumlah penyesuaian tidak boleh nol."));
    }
    let tanggal = if form.tanggal.trim().is_empty() {
        crate::time::today_wib()
    } else {
        form.tanggal.trim().to_string()
    };
    ledger::require_date(&tanggal)?;

    let mut tx = state.db.begin().await?;
    if !ledger::claim_key(&mut tx, uid, form.ref_key.as_deref()).await? {
        return Ok(Redirect::to(&format!("/akun/{id}")).into_response());
    }
    let row: Option<(i64,)> =
        sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id = ? AND user_id = ?")
            .bind(id)
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?;
    let (saldo_sekarang,) = row.ok_or(AppError::bad("Akun tidak ditemukan."))?;

    let delta_cents = if is_target_mode {
        let target = form
            .target_cents
            .ok_or_else(|| AppError::bad("Masukkan saldo asli saat ini."))?;
        if target < 0 {
            return Err(AppError::bad("Saldo asli tidak boleh negatif."));
        }
        target - saldo_sekarang
    } else {
        form.jumlah_cents
    };

    if delta_cents == 0 {
        tx.commit().await?;
        return Ok(Redirect::to(&format!("/akun/{id}")).into_response());
    }

    ledger::apply_balance(&mut tx, uid, id, delta_cents).await?;
    let note = if form.catatan.trim().is_empty() && is_target_mode {
        "Sinkron saldo asli"
    } else {
        form.catatan.trim()
    };

    sqlx::query(
        "INSERT INTO transactions \
         (user_id, kind, tanggal, jumlah_cents, akun_id, catatan, ref_key, created_at) \
         VALUES (?, 'penyesuaian', ?, ?, ?, ?, ?, ?)",
    )
    .bind(uid)
    .bind(&tanggal)
    .bind(delta_cents)
    .bind(id)
    .bind(note)
    .bind(form.ref_key.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    .bind(crate::time::now_utc_iso())
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Redirect::to(&format!("/akun/{id}")).into_response())
}
