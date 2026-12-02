use crate::auth::CurrentUser;
use crate::error::AppResult;
use crate::routes::transactions::tx_row_to_json;
use crate::services::ledger;
use crate::state::AppState;
use crate::time::{current_month_wib, parse_ymd, today_wib, valid_month};
use crate::views::{base_ctx, render};
use axum::extract::{Query, State};
use axum::response::Html;
use axum::routing::get;
use axum::Router;
use chrono::Datelike;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;

type DayAggRow = (String, i64, i64, i64);
type CalTxRow = (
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

#[derive(Debug, Default, Deserialize)]
pub struct CalendarQuery {
    pub bulan: Option<String>,
    pub tanggal: Option<String>,
}

fn days_in_ym(year: i32, month: u32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

fn heat_level(keluar_cents: i64, max_keluar_cents: i64) -> u8 {
    if keluar_cents <= 0 || max_keluar_cents <= 0 {
        return 0;
    }
    let ratio = (keluar_cents as f64) / (max_keluar_cents as f64);
    if ratio >= 0.75 {
        4
    } else if ratio >= 0.45 {
        3
    } else if ratio >= 0.20 {
        2
    } else {
        1
    }
}

pub async fn halaman(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<CalendarQuery>,
) -> AppResult<Html<String>> {
    let today = today_wib();
    let bulan = match q.bulan.as_deref() {
        Some(b) if valid_month(b) => b.to_string(),
        _ => current_month_wib(),
    };
    let first_str = format!("{}-01", bulan);
    let first_date = parse_ymd(&first_str).unwrap_or_else(|| parse_ymd(&today).unwrap());
    let year = first_date.year();
    let month = first_date.month();
    let total_days = days_in_ym(year, month);
    let offset_monday = first_date.weekday().num_days_from_monday();

    let agg_rows: Vec<DayAggRow> = sqlx::query_as(
        "SELECT tanggal, \
                COALESCE(SUM(CASE WHEN kind = 'pemasukan' THEN jumlah_cents ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN kind = 'pengeluaran' THEN jumlah_cents ELSE 0 END), 0), \
                COUNT(*) \
         FROM transactions \
         WHERE user_id = ? AND substr(tanggal, 1, 7) = ? \
         GROUP BY tanggal",
    )
    .bind(uid)
    .bind(&bulan)
    .fetch_all(&state.db)
    .await?;

    let mut by_day: HashMap<String, (i64, i64, i64)> = HashMap::new();
    let mut max_keluar: i64 = 0;
    let mut total_masuk: i64 = 0;
    let mut total_keluar: i64 = 0;
    let mut hari_aktif: i64 = 0;
    let mut last_active_day: Option<String> = None;

    for (tgl, masuk, keluar, cnt) in agg_rows {
        if keluar > max_keluar {
            max_keluar = keluar;
        }
        total_masuk += masuk;
        total_keluar += keluar;
        if cnt > 0 {
            hari_aktif += 1;
            if last_active_day.as_deref().is_none_or(|prev| tgl.as_str() > prev) {
                last_active_day = Some(tgl.clone());
            }
        }
        by_day.insert(tgl, (masuk, keluar, cnt));
    }

    let selected_tanggal = match q.tanggal.as_deref() {
        Some(t) if parse_ymd(t).is_some() && t.starts_with(&bulan) => t.to_string(),
        _ if today.starts_with(&bulan) => today.clone(),
        _ => last_active_day.unwrap_or(first_str),
    };

    let mut cells: Vec<Value> = Vec::with_capacity((offset_monday + total_days) as usize);
    for _ in 0..offset_monday {
        cells.push(json!({ "empty": true }));
    }
    for d in 1..=total_days {
        let ymd = format!("{:04}-{:02}-{:02}", year, month, d);
        let (masuk, keluar, cnt) = by_day.get(&ymd).copied().unwrap_or((0, 0, 0));
        cells.push(json!({
            "empty": false,
            "hari": d,
            "tanggal": ymd,
            "masuk_cents": masuk,
            "keluar_cents": keluar,
            "tx_count": cnt,
            "heat": heat_level(keluar, max_keluar),
            "is_today": ymd == today,
            "is_selected": ymd == selected_tanggal,
        }));
    }

    let day_tx_rows: Vec<CalTxRow> = sqlx::query_as(
        "SELECT t.id, t.kind, t.tanggal, t.jumlah_cents, t.akun_id, t.akun_tujuan_id, t.kategori_id, \
                a.nama, COALESCE(b.nama, ''), COALESCE(c.nama, ''), COALESCE(c.warna, '#a3aea5'), t.catatan \
         FROM transactions t \
         JOIN accounts a ON a.id = t.akun_id AND a.user_id = t.user_id \
         LEFT JOIN accounts b ON b.id = t.akun_tujuan_id AND b.user_id = t.user_id \
         LEFT JOIN categories c ON c.id = t.kategori_id AND c.user_id = t.user_id \
         WHERE t.user_id = ? AND t.tanggal = ? ORDER BY t.id DESC",
    )
    .bind(uid)
    .bind(&selected_tanggal)
    .fetch_all(&state.db)
    .await?;

    let day_tx: Vec<Value> = day_tx_rows.into_iter().map(tx_row_to_json).collect();
    let (sel_masuk, sel_keluar, sel_count) =
        by_day.get(&selected_tanggal).copied().unwrap_or((0, 0, 0));
    let rata_keluar = if hari_aktif > 0 {
        total_keluar / hari_aktif
    } else {
        0
    };

    let mut ctx = base_ctx(&state, uid).await?;
    ctx.insert("bulan".into(), json!(bulan));
    ctx.insert("tahun".into(), json!(year));
    ctx.insert("selected_tanggal".into(), json!(selected_tanggal));
    ctx.insert("cells".into(), json!(cells));
    ctx.insert("day_tx".into(), json!(day_tx));
    ctx.insert("sel_masuk_cents".into(), json!(sel_masuk));
    ctx.insert("sel_keluar_cents".into(), json!(sel_keluar));
    ctx.insert("sel_count".into(), json!(sel_count));
    ctx.insert("total_masuk_cents".into(), json!(total_masuk));
    ctx.insert("total_keluar_cents".into(), json!(total_keluar));
    ctx.insert("hari_aktif".into(), json!(hari_aktif));
    ctx.insert("rata_keluar_cents".into(), json!(rata_keluar));
    ctx.insert(
        "akun".into(),
        json!(ledger::user_accounts_json(&state.db, uid).await?),
    );
    ctx.insert(
        "kategori".into(),
        json!(ledger::user_categories_json(&state.db, uid).await?),
    );
    render(&state, "kalender.html", ctx)
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/", get(halaman))
}
