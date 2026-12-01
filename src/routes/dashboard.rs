use crate::auth::CurrentUser;
use crate::error::AppResult;
use crate::state::AppState;
use crate::time::{
    add_months_clamped, bulan_label, current_month_wib, parse_ymd, today_wib, valid_month,
};
use crate::views::{base_ctx, render};
use axum::extract::{Query, State};
use axum::response::Html;
use axum::routing::get;
use axum::Router;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

type RecentTxRow = (i64, String, String, i64, String, String, String, String);

#[derive(Deserialize)]
pub struct BulanQuery {
    pub bulan: Option<String>,
}

pub(crate) fn selected_month(q: &BulanQuery) -> String {
    match &q.bulan {
        Some(b) if valid_month(b) => b.clone(),
        _ => current_month_wib(),
    }
}

/// Total pemasukan, pengeluaran, dan penyesuaian bertanda satu bulan (cents).
pub(crate) async fn month_totals(
    db: &sqlx::SqlitePool,
    user_id: i64,
    bulan: &str,
) -> AppResult<(i64, i64, i64)> {
    let row: (i64, i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(CASE WHEN kind='pemasukan' THEN jumlah_cents ELSE 0 END),0), \
                COALESCE(SUM(CASE WHEN kind='pengeluaran' THEN jumlah_cents ELSE 0 END),0), \
                COALESCE(SUM(CASE WHEN kind='penyesuaian' THEN jumlah_cents ELSE 0 END),0) \
         FROM transactions WHERE user_id=? AND substr(tanggal,1,7)=?",
    )
    .bind(user_id)
    .bind(bulan)
    .fetch_one(db)
    .await?;
    Ok(row)
}

/// `n` bulan berurutan berakhir di `bulan` (lama -> baru), bukan diurutkan alphabetically.
pub(crate) fn cashflow_months(bulan: &str, n: usize) -> Vec<String> {
    let first = format!("{}-01", bulan);
    (0..n)
        .rev()
        .map(|i| {
            let d = add_months_clamped(&first, -(i as i32));
            d[..7].to_string()
        })
        .collect()
}

pub(crate) async fn cashflow(
    db: &sqlx::SqlitePool,
    user_id: i64,
    bulan: &str,
) -> AppResult<Vec<Value>> {
    let months = cashflow_months(bulan, 6);
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT substr(tanggal,1,7) AS b, kind, SUM(jumlah_cents) FROM transactions \
         WHERE user_id=? AND substr(tanggal,1,7)>=? AND substr(tanggal,1,7)<=? \
           AND kind IN ('pemasukan','pengeluaran','penyesuaian') GROUP BY b, kind",
    )
    .bind(user_id)
    .bind(&months[0])
    .bind(bulan)
    .fetch_all(db)
    .await?;

    let mut masuk: HashMap<String, i64> = HashMap::new();
    let mut keluar: HashMap<String, i64> = HashMap::new();
    let mut selisih: HashMap<String, i64> = HashMap::new();
    for (b, kind, total) in rows {
        match kind.as_str() {
            "pemasukan" => masuk.insert(b, total),
            "pengeluaran" => keluar.insert(b, total),
            _ => selisih.insert(b, total),
        };
    }
    Ok(months
        .into_iter()
        .map(|b| {
            json!({
                "bulan": b,
                "label": bulan_label(&b),
                "pemasukan_cents": masuk.get(&b).copied().unwrap_or(0),
                "pengeluaran_cents": keluar.get(&b).copied().unwrap_or(0),
                "penyesuaian_cents": selisih.get(&b).copied().unwrap_or(0),
            })
        })
        .collect())
}

pub(crate) async fn kategori(
    db: &sqlx::SqlitePool,
    user_id: i64,
    bulan: &str,
) -> AppResult<Vec<Value>> {
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT COALESCE(c.nama,'Tanpa kategori'), COALESCE(c.warna,'#475569'), \
                SUM(t.jumlah_cents) \
         FROM transactions t \
         LEFT JOIN categories c ON c.id=t.kategori_id AND c.user_id=t.user_id \
         WHERE t.user_id=? AND substr(t.tanggal,1,7)=? AND t.kind='pengeluaran' \
         GROUP BY t.kategori_id ORDER BY SUM(t.jumlah_cents) DESC",
    )
    .bind(user_id)
    .bind(bulan)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(nama, warna, jumlah_cents)| {
            json!({ "nama": nama, "warna": warna, "jumlah_cents": jumlah_cents })
        })
        .collect())
}

pub async fn dashboard(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<BulanQuery>,
) -> AppResult<Html<String>> {
    let bulan = selected_month(&q);
    let mut ctx = base_ctx(&state, uid).await?;
    ctx.insert("bulan".into(), json!(bulan));
    if let Ok(y) = bulan[..4].parse::<i32>() {
        ctx.insert("tahun".into(), json!(y));
    }

    let (pemasukan_cents, pengeluaran_cents, penyesuaian_cents) =
        month_totals(&state.db, uid, &bulan).await?;
    let saldo: (i64,) = sqlx::query_as("SELECT COALESCE(SUM(saldo_cents),0) FROM accounts WHERE user_id=?")
        .bind(uid)
        .fetch_one(&state.db)
        .await?;
    let sisa_utang: (i64,) = sqlx::query_as(
        "SELECT COALESCE(SUM(MAX(jumlah_cents - paid_cents, 0)), 0) FROM installments WHERE user_id=?",
    )
    .bind(uid)
    .fetch_one(&state.db)
    .await?;
    let net_cents = pemasukan_cents - pengeluaran_cents + penyesuaian_cents;
    let savings_rate = if pemasukan_cents > 0 {
        ((net_cents.saturating_mul(100)) / pemasukan_cents).clamp(-999, 100)
    } else {
        0
    };
    ctx.insert(
        "summary".into(),
        json!({
            "pemasukan_cents": pemasukan_cents,
            "pengeluaran_cents": pengeluaran_cents,
            "penyesuaian_cents": penyesuaian_cents,
            "net_cents": net_cents,
            "saldo_cents": saldo.0,
            "utang_cents": sisa_utang.0,
            "savings_rate": savings_rate,
        }),
    );
    let akun = crate::services::ledger::user_accounts_json(&state.db, uid).await?;
    ctx.insert("akun".into(), json!(akun));
    ctx.insert("cashflow".into(), json!(cashflow(&state.db, uid, &bulan).await?));
    ctx.insert("kategori".into(), json!(kategori(&state.db, uid, &bulan).await?));

    let today = today_wib();
    let sampai = parse_ymd(&today)
        .map(|d| (d + chrono::Duration::days(7)).format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| today.clone());
    // Sertakan cicilan yang sudah lewat jatuh tempo dan belum lunas agar tidak hilang dari pantauan.
    let jatuh: Vec<(i64, String, i64, String, i64)> = sqlx::query_as(
        "SELECT i.id, l.nama, i.no, i.jatuh_tempo, i.jumlah_cents - i.paid_cents \
         FROM installments i JOIN loans l ON l.id=i.loan_id AND l.user_id=i.user_id \
         WHERE i.user_id=? AND i.jatuh_tempo<=? \
           AND i.paid_cents<i.jumlah_cents ORDER BY i.jatuh_tempo",
    )
    .bind(uid)
    .bind(&sampai)
    .fetch_all(&state.db)
    .await?;
    ctx.insert(
        "jatuh_tempo".into(),
        json!(jatuh
            .into_iter()
            .map(|(id, nama, no, tempo, sisa_cents)| {
                json!({ "id": id, "nama": nama, "no": no, "jatuh_tempo": tempo, "sisa_cents": sisa_cents })
            })
            .collect::<Vec<_>>()),
    );

    let warnings: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT c.nama, b.limit_cents, COALESCE(SUM(t.jumlah_cents),0) \
         FROM budgets b \
         JOIN categories c ON c.id=b.kategori_id AND c.user_id=b.user_id \
         LEFT JOIN transactions t ON t.user_id=b.user_id AND t.kategori_id=b.kategori_id \
              AND substr(t.tanggal,1,7)=b.bulan AND t.kind='pengeluaran' \
         WHERE b.user_id=? AND b.bulan=? AND b.limit_cents > 0 GROUP BY b.id \
         HAVING COALESCE(SUM(t.jumlah_cents),0) >= b.limit_cents",
    )
    .bind(uid)
    .bind(&bulan)
    .fetch_all(&state.db)
    .await?;
    ctx.insert(
        "budget_warnings".into(),
        json!(warnings
            .into_iter()
            .map(|(nama, limit_cents, terpakai_cents)| {
                json!({ "nama": nama, "limit_cents": limit_cents, "terpakai_cents": terpakai_cents })
            })
            .collect::<Vec<_>>()),
    );

    let goals: Vec<(i64, String, i64, i64)> = sqlx::query_as(
        "SELECT id, nama, target_cents, terkumpul_cents FROM goals WHERE user_id=? ORDER BY id DESC",
    )
    .bind(uid)
    .fetch_all(&state.db)
    .await?;
    ctx.insert(
        "goals".into(),
        json!(goals
            .into_iter()
            .map(|(id, nama, target_cents, terkumpul_cents)| {
                json!({ "id": id, "nama": nama, "target_cents": target_cents, "terkumpul_cents": terkumpul_cents })
            })
            .collect::<Vec<_>>()),
    );

    let recent: Vec<RecentTxRow> = sqlx::query_as(
        "SELECT t.id, t.kind, t.tanggal, t.jumlah_cents, a.nama, \
                COALESCE(b.nama, ''), COALESCE(c.nama, ''), t.catatan \
         FROM transactions t \
         JOIN accounts a ON a.id=t.akun_id AND a.user_id=t.user_id \
         LEFT JOIN accounts b ON b.id=t.akun_tujuan_id AND b.user_id=t.user_id \
         LEFT JOIN categories c ON c.id=t.kategori_id AND c.user_id=t.user_id \
         WHERE t.user_id=? ORDER BY t.tanggal DESC, t.id DESC LIMIT 6",
    )
    .bind(uid)
    .fetch_all(&state.db)
    .await?;
    ctx.insert("recent_tx".into(), json!(recent
            .into_iter()
            .map(|(id, kind, tanggal, jumlah_cents, nama_akun, nama_tujuan, kategori, catatan)| {
                json!({
                    "id": id, "kind": kind, "tanggal": tanggal,
                    "jumlah_cents": jumlah_cents, "nama_akun": nama_akun,
                    "nama_tujuan": nama_tujuan, "kategori": kategori, "catatan": catatan,
                })
            })
            .collect::<Vec<_>>()),
    );
    ctx.insert(
        "insights".into(),
        crate::services::insights::compute_user_insights(&state.db, uid).await?,
    );

    render(&state, "dashboard.html", ctx)
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/", get(dashboard))
}

#[cfg(test)]
mod tests {
    use super::{cashflow, month_totals};
    use crate::services::ledger::parse_cents;

    /// Penyesuaian saldo (bertanda) harus ikut total bulanan dan seri arus kas.
    #[tokio::test]
    async fn penyesuaian_counts_in_month_totals_and_cashflow() {
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(include_str!("../../schema.sql")).execute(&db).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id,email,username,password_hash,created_at) \
             VALUES (1,'a@b.c','A','x','2026-11-01T00:00:00Z')",
        )
        .execute(&db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO accounts (id,user_id,nama,saldo_cents,created_at,updated_at) \
             VALUES (1,1,'Kas',130000,'2026-11-01T00:00:00Z','2026-11-01T00:00:00Z')",
        )
        .execute(&db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO transactions (user_id,kind,tanggal,jumlah_cents,akun_id,created_at) VALUES \
             (1,'pemasukan','2026-11-05',100000,1,'2026-11-05T00:00:00Z'), \
             (1,'penyesuaian','2026-11-06',50000,1,'2026-11-06T00:00:00Z'), \
             (1,'penyesuaian','2026-11-07',-20000,1,'2026-11-07T00:00:00Z')",
        )
        .execute(&db)
        .await
        .unwrap();

        assert_eq!(
            month_totals(&db, 1, "2026-11").await.unwrap(),
            (100_000, 0, 30_000)
        );

        let flow = cashflow(&db, 1, "2026-11").await.unwrap();
        let nov = flow.iter().find(|r| r["bulan"] == "2026-11").unwrap();
        assert_eq!(nov["pemasukan_cents"], serde_json::json!(100_000));
        assert_eq!(nov["pengeluaran_cents"], serde_json::json!(0));
        assert_eq!(nov["penyesuaian_cents"], serde_json::json!(30_000));
    }

    #[test]
    fn submitted_money_is_already_cents() {
        assert_eq!(parse_cents("150000000").unwrap(), 150_000_000);
        assert_eq!(parse_cents("150.000.000").unwrap(), 150_000_000);
        assert_eq!(parse_cents("0").unwrap(), 0);
        assert!(parse_cents("").is_err());
        assert!(parse_cents("12abc34").is_err());
    }
}
