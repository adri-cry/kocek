// Lane B: utang/cicilan/piutang. Helper bersama — status selalu diturunkan,
// sisa utang dihitung dari installments (tanpa counter tersimpan).

use crate::error::{AppError, AppResult};
use crate::time;
use axum::http::HeaderMap;
use sqlx::sqlite::Sqlite;
use sqlx::{SqlitePool, Transaction};

pub type Tx<'a> = Transaction<'a, Sqlite>;

/// Status + lunas SELALU diturunkan dari paid_cents, tidak pernah dari client.
/// Dipakai installment maupun piutang: BELUM / SEBAGIAN / LUNAS.
pub fn status_from_paid(paid_cents: i64, jumlah_cents: i64) -> (&'static str, bool) {
    let lunas = jumlah_cents > 0 && paid_cents >= jumlah_cents;
    let status = if lunas {
        "LUNAS"
    } else if paid_cents > 0 {
        "SEBAGIAN"
    } else {
        "BELUM"
    };
    (status, lunas)
}

pub fn validate_positive_cents(cents: i64, field: &str) -> AppResult<()> {
    if cents <= 0 {
        return Err(AppError::bad(format!("{} harus lebih dari 0", field)));
    }
    Ok(())
}

pub fn parse_ymd_required(s: &str, field: &str) -> AppResult<String> {
    if time::parse_ymd(s).is_some() {
        Ok(s.to_string())
    } else {
        Err(AppError::bad(format!("{} harus berformat YYYY-MM-DD", field)))
    }
}

pub fn parse_ymd_optional(s: &str, field: &str) -> AppResult<Option<String>> {
    if s.trim().is_empty() {
        Ok(None)
    } else {
        parse_ymd_required(s.trim(), field).map(Some)
    }
}

/// ref_key dari form hidden input, fallback ke header X-Ref-Key. `None` jika kosong.
pub fn ref_key_from(form: &str, headers: &HeaderMap) -> Option<String> {
    let raw = if !form.trim().is_empty() {
        form.trim()
    } else {
        headers.get("x-ref-key").and_then(|v| v.to_str().ok()).unwrap_or("").trim()
    };
    if raw.is_empty() { None } else { Some(raw.to_string()) }
}

/// Hitung (pokok, terbayar, sisa) dengan batas aman agar terbayar + sisa selalu sama dengan pokok.
pub fn clamp_loan_totals(total: i64, paid: i64) -> (i64, i64, i64) {
    let pokok = total.max(0);
    let terbayar = paid.clamp(0, pokok);
    (pokok, terbayar, pokok - terbayar)
}

/// Ringkasan pinjaman = (pokok, terbayar, sisa) dari installments — sumber kebenaran.
/// `loans.pokok_cents` bisa 0 pada data migrasi, jadi tidak dipakai untuk tampilan.
/// `paid_cents` dibatasi per angsuran agar kelebihan bayar di satu bulan tidak mengurangi sisa bulan lain.
pub async fn ringkasan_pinjaman(db: &SqlitePool, user_id: i64, loan_id: i64) -> AppResult<(i64, i64, i64)> {
    let (total, paid): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(jumlah_cents),0), COALESCE(SUM(MIN(paid_cents, jumlah_cents)),0) \
         FROM installments WHERE user_id = ? AND loan_id = ?",
    )
    .bind(user_id)
    .bind(loan_id)
    .fetch_one(db)
    .await?;
    Ok(clamp_loan_totals(total, paid))
}

/// Akun tujuan: pakai akun_id dari form (must be owned), else fallback ke akun pertama user.
pub async fn resolve_akun(
    tx: &mut Tx<'_>,
    user_id: i64,
    akun_id: Option<i64>,
) -> AppResult<Option<i64>> {
    if let Some(id) = akun_id {
        let found: Option<(i64,)> = sqlx::query_as(
            "SELECT id FROM accounts WHERE id = ? AND user_id = ?",
        )
        .bind(id)
        .bind(user_id)
        .fetch_optional(&mut **tx)
        .await?;
        if found.is_none() {
            return Err(AppError::bad("Akun tidak ditemukan"));
        }
        Ok(Some(id))
    } else {
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT id FROM accounts WHERE user_id = ? ORDER BY id LIMIT 1")
                .bind(user_id)
                .fetch_optional(&mut **tx)
                .await?;
        Ok(row.map(|(id,)| id))
    }
}

#[cfg(test)]
mod tests {
    use super::ringkasan_pinjaman;

    async fn db_dengan_angsuran(paid: i64) -> sqlx::SqlitePool {
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(include_str!("../../schema.sql")).execute(&db).await.unwrap();
        sqlx::query("INSERT INTO users (id,email,username,password_hash,created_at) VALUES (1,'a@b.c','A','x','2026-11-01T00:00:00Z')")
            .execute(&db).await.unwrap();
        sqlx::query("INSERT INTO accounts (id,user_id,nama,created_at,updated_at) VALUES (1,1,'Kas','2026-11-01T00:00:00Z','2026-11-01T00:00:00Z')")
            .execute(&db).await.unwrap();
        // Data migrasi: pokok tersimpan 0, angsuran yang jadi sumber kebenaran.
        sqlx::query("INSERT INTO loans (id,user_id,kode,nama,pokok_cents,tenor,tanggal_mulai,created_at) VALUES (1,1,'UTG-1','Laptop',0,2,'2026-11-01','2026-11-01T00:00:00Z')")
            .execute(&db).await.unwrap();
        sqlx::query("INSERT INTO installments (user_id,loan_id,no,jatuh_tempo,jumlah_cents,paid_cents) VALUES (1,1,1,'2026-12-01',40000,?), (1,1,2,'2027-01-01',60000,0)")
            .bind(paid).execute(&db).await.unwrap();
        db
    }

    #[tokio::test]
    async fn pokok_terbayar_sisa_berasal_dari_angsuran() {
        let db = db_dengan_angsuran(40_000).await;
        assert_eq!(ringkasan_pinjaman(&db, 1, 1).await.unwrap(), (100_000, 40_000, 60_000));
    }

    #[tokio::test]
    async fn pembayaran_lebih_besar_tidak_membuat_sisa_negatif() {
        // Kelebihan bayar di angsuran 1 (40rb dibayar 120rb) tidak boleh memotong sisa angsuran 2 (60rb).
        let db = db_dengan_angsuran(120_000).await;
        assert_eq!(ringkasan_pinjaman(&db, 1, 1).await.unwrap(), (100_000, 40_000, 60_000));
    }
}
