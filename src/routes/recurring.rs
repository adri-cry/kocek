use crate::auth::CurrentUser;
use crate::error::{AppError, AppResult};
use crate::routes::budget::RefForm;
use crate::routes::goals::NoticeQuery;
use crate::services::ledger;
use crate::state::AppState;
use crate::time::{add_months_clamped, now_utc_iso, parse_ymd, today_wib};
use crate::views::{base_ctx, render};
use axum::extract::{Path, Query, State};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;
use serde_json::json;

type RecurringListRow = (i64, String, String, i64, String, String, i64, String);

fn recurring_notice(code: Option<&str>) -> Option<&'static str> {
    match code {
        Some("ran") => Some("Transaksi berulang berhasil dicatat."),
        _ => None,
    }
}

/// Maju sesuai frekuensi sampai tanggal tidak lewat; guard terhadap tanggal invalid.
fn advance_due_if_past(due: &str, today: &str, frekuensi: &str) -> String {
    let mut next = due.to_string();
    let mut steps = 0;
    while next.as_str() < today && steps < 10_000 {
        let advanced = next_due_after(&next, frekuensi);
        if advanced == next {
            break;
        }
        next = advanced;
        steps += 1;
    }
    next
}

pub fn next_due_after(due: &str, frekuensi: &str) -> String {
    match frekuensi {
        "mingguan" => parse_ymd(due)
            .map(|d| (d + chrono::Duration::days(7)).format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| due.to_string()),
        "tahunan" => add_months_clamped(due, 12),
        _ => add_months_clamped(due, 1),
    }
}

pub async fn halaman(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<NoticeQuery>,
) -> AppResult<Html<String>> {
    let mut ctx = base_ctx(&state, uid).await?;
    ctx.insert("notice".into(), json!(recurring_notice(q.notice.as_deref())));
    let rows: Vec<RecurringListRow> = sqlx::query_as(
        "SELECT r.id, r.nama, r.kind, r.jumlah_cents, r.frekuensi, r.next_due_date, \
                r.aktif, a.nama \
         FROM recurring r JOIN accounts a ON a.id=r.akun_id AND a.user_id=r.user_id \
         WHERE r.user_id=? ORDER BY r.next_due_date, r.id",
    )
    .bind(uid)
    .fetch_all(&state.db)
    .await?;
    let recurring: Vec<_> = rows
        .into_iter()
        .map(|(id, nama, kind, jumlah_cents, frekuensi, next_due_date, aktif, nama_akun)| {
            json!({
                "id": id, "nama": nama, "kind": kind, "jumlah_cents": jumlah_cents,
                "frekuensi": frekuensi, "next_due_date": next_due_date,
                "aktif": aktif != 0, "nama_akun": nama_akun,
            })
        })
        .collect();
    let akun = ledger::user_accounts_json(&state.db, uid).await?;
    let kategori = ledger::user_categories_json(&state.db, uid).await?;
    ctx.insert("recurring".into(), json!(recurring));
    ctx.insert("akun".into(), json!(akun));
    ctx.insert("kategori".into(), json!(kategori));
    render(&state, "recurring.html", ctx)
}

#[derive(Deserialize)]
pub struct RecurringForm {
    #[serde(default)]
    pub ref_key: String,
    pub nama: String,
    pub kind: String,
    #[serde(alias = "jumlah_cents")]
    pub jumlah: String,
    #[serde(default, deserialize_with = "ledger::de_i64_or_zero")]
    pub akun_id: i64,
    #[serde(default, deserialize_with = "ledger::de_opt_i64")]
    pub kategori_id: Option<i64>,
    #[serde(default)]
    pub frekuensi: Option<String>,
    pub next_due_date: String,
}

pub async fn buat(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Form(form): Form<RecurringForm>,
) -> AppResult<Response> {
    let nama = form.nama.trim();
    if nama.is_empty() {
        return Err(AppError::bad("Nama jadwal wajib diisi."));
    }
    if form.akun_id <= 0 {
        return Err(AppError::bad("Akun wajib dipilih."));
    }
    if form.kind != "pemasukan" && form.kind != "pengeluaran" {
        return Err(AppError::bad("Jenis tidak valid."));
    }
    let jumlah_cents = ledger::parse_cents(&form.jumlah)?;
    if jumlah_cents <= 0 {
        return Err(AppError::bad("Jumlah harus lebih dari nol."));
    }
    if parse_ymd(&form.next_due_date).is_none() {
        return Err(AppError::bad("Tanggal jatuh tempo tidak valid."));
    }
    let frekuensi = form
        .frekuensi
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("bulanan");
    if !matches!(frekuensi, "mingguan" | "bulanan" | "tahunan") {
        return Err(AppError::bad("Frekuensi tidak valid."));
    }
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/recurring").into_response());
    };
    let akun: Option<(i64,)> = sqlx::query_as("SELECT id FROM accounts WHERE id=? AND user_id=?")
        .bind(form.akun_id)
        .bind(uid)
        .fetch_optional(&mut *tx)
        .await?;
    if akun.is_none() {
        return Err(AppError::bad("Akun tidak ditemukan."));
    }
    if let Some(kid) = form.kategori_id {
        let kat: Option<(i64,)> = sqlx::query_as("SELECT id FROM categories WHERE id=? AND user_id=?")
            .bind(kid)
            .bind(uid)
            .fetch_optional(&mut *tx)
            .await?;
        if kat.is_none() {
            return Err(AppError::bad("Kategori tidak ditemukan."));
        }
    }
    sqlx::query(
        "INSERT INTO recurring (user_id, nama, kind, jumlah_cents, akun_id, kategori_id, \
         frekuensi, next_due_date, aktif) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1)",
    )
    .bind(uid)
    .bind(nama)
    .bind(&form.kind)
    .bind(jumlah_cents)
    .bind(form.akun_id)
    .bind(form.kategori_id)
    .bind(frekuensi)
    .bind(&form.next_due_date)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Redirect::to("/recurring").into_response())
}

pub async fn toggle(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<RefForm>,
) -> AppResult<Response> {
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/recurring").into_response());
    };
    let row: Option<(i64, String, String)> = sqlx::query_as(
        "SELECT aktif, next_due_date, frekuensi FROM recurring WHERE id=? AND user_id=?",
    )
    .bind(id)
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((aktif, next_due_date, frekuensi)) = row else {
        return Err(AppError::NotFound);
    };
    let baru = if aktif == 0 { 1 } else { 0 };
    let next_due_date = if baru == 1 {
        advance_due_if_past(&next_due_date, &today_wib(), &frekuensi)
    } else {
        next_due_date
    };
    sqlx::query("UPDATE recurring SET aktif=?, next_due_date=? WHERE id=? AND user_id=?")
        .bind(baru)
        .bind(&next_due_date)
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Redirect::to("/recurring").into_response())
}

type RecurringRunRow = (String, String, i64, i64, Option<i64>, String, String);

pub async fn jalankan(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<RefForm>,
) -> AppResult<Response> {
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/recurring").into_response());
    };
    let row: Option<RecurringRunRow> = sqlx::query_as(
        "SELECT nama, kind, jumlah_cents, akun_id, kategori_id, frekuensi, next_due_date \
         FROM recurring WHERE id=? AND user_id=?",
    )
    .bind(id)
    .bind(uid)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((nama, kind, jumlah_cents, akun_id, kategori_id, frekuensi, next_due_date)) = row else {
        return Err(AppError::NotFound);
    };

    ledger::ensure_account(&mut tx, uid, akun_id).await?;
    let delta = if kind == "pemasukan" { jumlah_cents } else { -jumlah_cents };
    ledger::apply_balance(&mut tx, uid, akun_id, delta).await?;

    sqlx::query(
        "INSERT INTO transactions (user_id, kind, tanggal, jumlah_cents, akun_id, kategori_id, catatan, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(uid)
    .bind(&kind)
    .bind(today_wib())
    .bind(jumlah_cents)
    .bind(akun_id)
    .bind(kategori_id)
    .bind(format!("Berulang: {}", nama))
    .bind(now_utc_iso())
    .execute(&mut *tx)
    .await?;

    let berikutnya = next_due_after(&next_due_date, &frekuensi);
    sqlx::query("UPDATE recurring SET next_due_date=? WHERE id=? AND user_id=?")
        .bind(&berikutnya)
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(Redirect::to("/recurring?notice=ran").into_response())
}

pub async fn hapus(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Path(id): Path<i64>,
    Form(form): Form<RefForm>,
) -> AppResult<Response> {
    let Some(mut tx) = ledger::begin_idempotent(&state.db, uid, Some(&form.ref_key)).await? else {
        return Ok(Redirect::to("/recurring").into_response());
    };
    sqlx::query("DELETE FROM recurring WHERE id=? AND user_id=?")
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Redirect::to("/recurring").into_response())
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(halaman).post(buat))
        .route("/{id}/run", post(jalankan))
        .route("/{id}/toggle", post(toggle))
        .route("/{id}/delete", post(hapus))
}

type AutoDueRow = (i64, i64, String, String, i64, i64, Option<i64>, String, String);

/// Eksekusi otomatis semua jadwal berulang aktif yang sudah jatuh tempo (`next_due_date <= today`).
/// Aman dipanggil berulang kali: dijamin idempoten lewat `request_keys` dan hanya maju 1 siklus per eksekusi.
pub async fn run_due_all(db: &sqlx::SqlitePool) -> AppResult<usize> {
    let today = today_wib();
    let due_rows: Vec<AutoDueRow> =
        sqlx::query_as(
            "SELECT id, user_id, nama, kind, jumlah_cents, akun_id, kategori_id, frekuensi, next_due_date \
             FROM recurring WHERE aktif = 1 AND next_due_date <= ?",
        )
        .bind(&today)
        .fetch_all(db)
        .await?;

    let mut executed = 0usize;
    for (id, uid, nama, kind, jumlah_cents, akun_id, kategori_id, frekuensi, due_date) in due_rows {
        let idem_key = format!("auto_rec_{}_{}", id, due_date);
        let Some(mut tx) = ledger::begin_idempotent(db, uid, Some(&idem_key)).await? else {
            continue;
        };
        if !ledger::account_owned_by(&mut *tx, uid, akun_id).await? {
            tx.rollback().await?;
            continue;
        }
        let delta = if kind == "pemasukan" {
            jumlah_cents
        } else {
            -jumlah_cents
        };
        ledger::apply_balance(&mut tx, uid, akun_id, delta).await?;
        sqlx::query(
            "INSERT INTO transactions (user_id, kind, tanggal, jumlah_cents, akun_id, kategori_id, catatan, ref_key, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(uid)
        .bind(&kind)
        .bind(&today)
        .bind(jumlah_cents)
        .bind(akun_id)
        .bind(kategori_id)
        .bind(format!("Berulang: {}", nama))
        .bind(&idem_key)
        .bind(now_utc_iso())
        .execute(&mut *tx)
        .await?;

        let mut berikutnya = next_due_after(&due_date, &frekuensi);
        let mut steps = 0;
        while berikutnya.as_str() <= today.as_str() && steps < 10_000 {
            let adv = next_due_after(&berikutnya, &frekuensi);
            if adv == berikutnya {
                break;
            }
            berikutnya = adv;
            steps += 1;
        }
        sqlx::query("UPDATE recurring SET next_due_date = ? WHERE id = ? AND user_id = ?")
            .bind(&berikutnya)
            .bind(id)
            .bind(uid)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        executed += 1;
    }
    Ok(executed)
}

#[cfg(test)]
mod tests {
    use super::{advance_due_if_past, run_due_all};

    #[test]
    fn due_date_only_advances_when_past() {
        assert_eq!(advance_due_if_past("2026-11-30", "2026-11-22", "bulanan"), "2026-11-30");
        assert_eq!(advance_due_if_past("2026-10-31", "2026-11-22", "bulanan"), "2026-11-30");
        assert_eq!(advance_due_if_past("2024-01-15", "2026-11-22", "bulanan"), "2026-12-15");
        assert_eq!(advance_due_if_past("2026-11-10", "2026-11-22", "mingguan"), "2026-11-24");
        assert_eq!(advance_due_if_past("2025-05-01", "2026-11-22", "tahunan"), "2027-05-01");
    }

    #[tokio::test]
    async fn run_due_all_executes_once_and_advances() {
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(include_str!("../../schema.sql")).execute(&db).await.unwrap();
        sqlx::query("INSERT INTO users (id,email,password_hash,created_at) VALUES (1,'u@k.id','x','now')")
            .execute(&db).await.unwrap();
        sqlx::query("INSERT INTO accounts (id,user_id,nama,saldo_cents,created_at,updated_at) VALUES (1,1,'BCA',50000000,'now','now')")
            .execute(&db).await.unwrap();
        sqlx::query("INSERT INTO recurring (id,user_id,nama,kind,jumlah_cents,akun_id,frekuensi,next_due_date,aktif) VALUES (1,1,'Wifi','pengeluaran',10000000,1,'bulanan','2026-01-01',1)")
            .execute(&db).await.unwrap();

        let n1 = run_due_all(&db).await.unwrap();
        let n2 = run_due_all(&db).await.unwrap();
        assert_eq!(n1, 1);
        assert_eq!(n2, 0);
        let (saldo,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1")
            .fetch_one(&db).await.unwrap();
        assert_eq!(saldo, 40_000_000);
    }
}
