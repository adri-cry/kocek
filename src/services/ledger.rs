//! Lane A: ledger/akun/transaksi.
//!
//! Satu-satunya tempat saldo akun diubah. Semua mutasi uang lewat `apply_balance`
//! supaya invariant "saldo = saldo + delta, hanya untuk akun milik user" tidak
//! diduplikat di tiap route.

use crate::error::{AppError, AppResult};
use serde::de::{self, Visitor};
use sqlx::{Executor, Sqlite, SqlitePool, Transaction};
use std::fmt;

/// Deserializes `Option<i64>` from form strings where `""` or whitespace means `None`.
pub fn de_opt_i64<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct OptI64Visitor;
    impl<'de> Visitor<'de> for OptI64Visitor {
        type Value = Option<i64>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("optional integer or empty string")
        }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(None) }
        fn visit_some<D2: serde::Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_any(self)
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(Some(v)) }
        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            i64::try_from(v).map(Some).map_err(|_| E::custom("angka terlalu besar"))
        }
        fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                trimmed.parse::<i64>().map(Some).map_err(|_| E::custom("format angka tidak valid"))
            }
        }
    }
    deserializer.deserialize_any(OptI64Visitor)
}

/// Deserializes an `i64` field where an empty string becomes `0` so route validation can report a clean message.
pub fn de_i64_or_zero<'de, D>(deserializer: D) -> Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(de_opt_i64(deserializer)?.unwrap_or(0))
}

/// Parse string rupiah/cents yang sudah dalam satuan cents (terima "150000000", "150.000.000", "-5000").
/// Menolak karakter tak dikenal seperti huruf supaya input rusak tidak diam-diam jadi angka.
pub fn parse_cents_str(raw: &str) -> Result<i64, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Jumlah tidak valid.");
    }
    let (neg, rest) = match trimmed.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, trimmed),
    };
    if !rest.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | ' ')) {
        return Err("Jumlah tidak valid.");
    }
    let digits: String = rest.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return Err("Jumlah tidak valid.");
    }
    let val = digits.parse::<i64>().map_err(|_| "Jumlah tidak valid.")?;
    if neg {
        val.checked_neg().ok_or("Jumlah tidak valid.")
    } else {
        Ok(val)
    }
}

pub fn parse_cents(raw: &str) -> AppResult<i64> {
    parse_cents_str(raw).map_err(AppError::bad)
}

/// Escape satu sel CSV + netralkan formula injection (`=`, `+`, `-`, `@`, tab, CR).
pub fn csv_cell(s: &str) -> String {
    let safe = match s.as_bytes().first() {
        Some(b'=' | b'+' | b'-' | b'@' | b'\t' | b'\r') => format!("'{}", s),
        _ => s.to_string(),
    };
    if safe.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

/// Deserializes cents from form strings (accepting `""` as `0`, and formatted digits like `"150.000"` or `"-5000"`).
pub fn de_cents<'de, D>(deserializer: D) -> Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct CentsVisitor;
    impl<'de> Visitor<'de> for CentsVisitor {
        type Value = i64;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("cents integer or numeric string")
        }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> { Ok(0) }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> { Ok(0) }
        fn visit_some<D2: serde::Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_any(self)
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> { Ok(v) }
        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            i64::try_from(v).map_err(|_| E::custom("jumlah terlalu besar"))
        }
        fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
            if s.trim().is_empty() {
                return Ok(0);
            }
            parse_cents_str(s).map_err(E::custom)
        }
    }
    deserializer.deserialize_any(CentsVisitor)
}

/// Seed default categories once if a user has none yet.
pub async fn ensure_default_categories(db: &SqlitePool, user_id: i64) -> AppResult<()> {
    let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM categories WHERE user_id = ?")
        .bind(user_id)
        .fetch_one(db)
        .await?;
    if count.0 > 0 {
        return Ok(());
    }
    for (nama, warna, kind, bucket) in [
        ("Makan", "#d97706", "pengeluaran", "kebutuhan"),
        ("Transport", "#0284c7", "pengeluaran", "kebutuhan"),
        ("Rumah", "#059669", "pengeluaran", "kebutuhan"),
        ("Hiburan", "#7c3aed", "pengeluaran", "keinginan"),
        ("Kesehatan", "#dc2626", "pengeluaran", "kebutuhan"),
        ("Gaji", "#0d9488", "pemasukan", "kebutuhan"),
        ("Lainnya", "#475569", "pengeluaran", "keinginan"),
    ] {
        sqlx::query("INSERT OR IGNORE INTO categories (user_id, nama, warna, kind, bucket) VALUES (?, ?, ?, ?, ?)")
            .bind(user_id)
            .bind(nama)
            .bind(warna)
            .bind(kind)
            .bind(bucket)
            .execute(db)
            .await?;
    }
    Ok(())
}

/// Daftar akun milik user dalam format JSON untuk dropdown/list template.
pub async fn user_accounts_json(db: &SqlitePool, user_id: i64) -> AppResult<Vec<serde_json::Value>> {
    let rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT id, nama, saldo_cents FROM accounts WHERE user_id = ? ORDER BY nama",
    )
    .bind(user_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, nama, saldo_cents)| serde_json::json!({ "id": id, "nama": nama, "saldo_cents": saldo_cents }))
        .collect())
}

/// Daftar kategori milik user dalam format JSON untuk dropdown/list template.
pub async fn user_categories_json(db: &SqlitePool, user_id: i64) -> AppResult<Vec<serde_json::Value>> {
    let rows: Vec<(i64, String, String, String, String)> = sqlx::query_as(
        "SELECT id, nama, warna, kind, bucket FROM categories WHERE user_id = ? ORDER BY kind DESC, nama",
    )
    .bind(user_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, nama, warna, kind, bucket)| {
            serde_json::json!({ "id": id, "nama": nama, "warna": warna, "kind": kind, "bucket": bucket })
        })
        .collect())
}

/// Maksimal 5 kategori terakhir yang dipakai user untuk tombol 1-ketuk di Quick-Add.
pub async fn recent_categories_json(db: &SqlitePool, user_id: i64) -> AppResult<Vec<serde_json::Value>> {
    let rows: Vec<(i64, String, String, String)> = sqlx::query_as(
        "SELECT c.id, c.nama, c.warna, c.kind \
         FROM transactions t \
         JOIN categories c ON c.id = t.kategori_id AND c.user_id = t.user_id \
         WHERE t.user_id = ? \
         GROUP BY c.id \
         ORDER BY MAX(t.id) DESC LIMIT 5",
    )
    .bind(user_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, nama, warna, kind)| serde_json::json!({ "id": id, "nama": nama, "warna": warna, "kind": kind }))
        .collect())
}

/// Akun default untuk Quick-Add: akun dari transaksi terakhir, atau akun pertama milik user.
pub async fn default_account_id(db: &SqlitePool, user_id: i64) -> AppResult<Option<i64>> {
    let last_tx: Option<(i64,)> = sqlx::query_as(
        "SELECT t.akun_id FROM transactions t \
         JOIN accounts a ON a.id = t.akun_id AND a.user_id = t.user_id \
         WHERE t.user_id = ? ORDER BY t.id DESC LIMIT 1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    if let Some((id,)) = last_tx {
        return Ok(Some(id));
    }
    let first_acc: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM accounts WHERE user_id = ? ORDER BY id LIMIT 1")
            .bind(user_id)
            .fetch_optional(db)
            .await?;
    Ok(first_acc.map(|(id,)| id))
}

/// Terapkan efek mutasi saldo transaksi ke akun sumber (dan akun tujuan bila transfer).
pub async fn apply_tx_balance(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    kind: &str,
    akun_id: i64,
    tujuan_id: Option<i64>,
    amount: i64,
) -> AppResult<()> {
    match kind {
        "pemasukan" | "penyesuaian" => apply_balance(tx, user_id, akun_id, amount).await,
        "pengeluaran" => apply_balance(tx, user_id, akun_id, -amount).await,
        "transfer" => {
            let t = tujuan_id.ok_or_else(|| AppError::internal("transfer tanpa akun tujuan"))?;
            apply_balance(tx, user_id, akun_id, -amount).await?;
            apply_balance(tx, user_id, t, amount).await
        }
        _ => Err(AppError::bad("Jenis transaksi tidak dikenal.")),
    }
}

/// Balik efek mutasi saldo transaksi sebelumnya (dipakai saat edit dan hapus transaksi).
pub async fn reverse_tx_balance(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    kind: &str,
    akun_id: i64,
    tujuan_id: Option<i64>,
    amount: i64,
) -> AppResult<()> {
    match kind {
        "pemasukan" | "penyesuaian" => apply_balance(tx, user_id, akun_id, -amount).await,
        "pengeluaran" => apply_balance(tx, user_id, akun_id, amount).await,
        "transfer" => {
            let t = tujuan_id.ok_or_else(|| AppError::internal("transfer tanpa akun tujuan"))?;
            apply_balance(tx, user_id, akun_id, amount).await?;
            apply_balance(tx, user_id, t, -amount).await
        }
        _ => Err(AppError::internal("jenis transaksi tidak dikenal")),
    }
}

/// Tambah (atau kurang, lewat delta negatif) saldo akun. Akun harus milik `user_id`.
pub async fn apply_balance(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    akun_id: i64,
    delta_cents: i64,
) -> AppResult<()> {
    let result = sqlx::query(
        "UPDATE accounts SET saldo_cents = saldo_cents + ?, updated_at = ? \
         WHERE id = ? AND user_id = ?",
    )
    .bind(delta_cents)
    .bind(crate::time::now_utc_iso())
    .bind(akun_id)
    .bind(user_id)
    .execute(&mut **tx)
    .await?;

    if result.rows_affected() == 0 {
        return Err(AppError::NotFound); // tidak ada / bukan milik user (no IDOR)
    }
    Ok(())
}

/// Cek kepemilikan akun. Bisa dipakai dengan pool maupun dengan transaction.
pub async fn account_owned_by<'e, E>(executor: E, user_id: i64, akun_id: i64) -> AppResult<bool>
where
    E: Executor<'e, Database = Sqlite>,
{
    let row: Option<(i64,)> = sqlx::query_as("SELECT id FROM accounts WHERE id = ? AND user_id = ?")
        .bind(akun_id)
        .bind(user_id)
        .fetch_optional(executor)
        .await?;
    Ok(row.is_some())
}

/// Versi `account_owned_by` yang langsung mengembalikan error untuk route.
pub async fn ensure_account(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    akun_id: i64,
) -> AppResult<()> {
    if !account_owned_by(&mut **tx, user_id, akun_id).await? {
        return Err(AppError::bad("Akun tidak ditemukan."));
    }
    Ok(())
}

/// Klaim idempotency key. `false` = key sudah dipakai, route harus return redirect
/// tanpa effek. Key kosong dianggap "tidak ada key" dan selalu boleh lewat.
pub async fn claim_key(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    key: Option<&str>,
) -> AppResult<bool> {
    let key = key.map(str::trim).filter(|s| !s.is_empty());
    let Some(key) = key else { return Ok(true) };
    let result = sqlx::query(
        "INSERT OR IGNORE INTO request_keys (user_id, req_key, created_at) VALUES (?, ?, ?)",
    )
    .bind(user_id)
    .bind(key)
    .bind(crate::time::now_utc_iso())
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Mulai transaksi dan klaim idempotency key. `None` = key sudah pernah diproses.
pub async fn begin_idempotent<'a>(
    db: &'a SqlitePool,
    user_id: i64,
    key: Option<&str>,
) -> AppResult<Option<Transaction<'a, Sqlite>>> {
    let mut tx = db.begin().await?;
    if !claim_key(&mut tx, user_id, key).await? {
        tx.rollback().await?;
        return Ok(None);
    }
    Ok(Some(tx))
}

/// Validasi jumlah uang (cents) harus positif.
pub fn require_amount(cents: i64) -> AppResult<()> {
    if cents <= 0 {
        return Err(AppError::bad("Jumlah harus lebih dari 0."));
    }
    Ok(())
}

/// Tanggal finance harus `YYYY-MM-DD` valid.
pub fn require_date(tanggal: &str) -> AppResult<()> {
    if crate::time::parse_ymd(tanggal).is_none() {
        return Err(AppError::bad("Tanggal tidak valid (format YYYY-MM-DD)."));
    }
    Ok(())
}

/// Jenis transaksi yang diizinkan skema.
pub fn require_kind(kind: &str) -> AppResult<()> {
    match kind {
        "pemasukan" | "pengeluaran" | "transfer" | "penyesuaian" => Ok(()),
        _ => Err(AppError::bad("Jenis transaksi tidak dikenal.")),
    }
}
