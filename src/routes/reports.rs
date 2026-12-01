use crate::auth::CurrentUser;
use crate::error::AppResult;
use crate::routes::dashboard::{cashflow, kategori, month_totals, selected_month, BulanQuery};
use crate::services::ledger::csv_cell;
use crate::state::AppState;
use crate::time::valid_month;
use crate::views::{base_ctx, render};
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::HeaderValue;
use axum::response::{Html, Response};
use axum::routing::get;
use axum::Router;
use serde_json::json;
use sqlx::{QueryBuilder, Sqlite};

pub async fn halaman(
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
    ctx.insert(
        "ringkasan".into(),
        json!({
            "pemasukan_cents": pemasukan_cents,
            "pengeluaran_cents": pengeluaran_cents,
            "penyesuaian_cents": penyesuaian_cents,
            "net_cents": pemasukan_cents - pengeluaran_cents + penyesuaian_cents,
        }),
    );

    // `cashflow` mengembalikan bulan kronologis (lama -> baru), bukan urutan alphabet.
    ctx.insert("bulanan".into(), json!(cashflow(&state.db, uid, &bulan).await?));
    ctx.insert("kategori".into(), json!(kategori(&state.db, uid, &bulan).await?));
    render(&state, "laporan.html", ctx)
}

pub async fn export_csv(
    State(state): State<AppState>,
    CurrentUser(uid): CurrentUser,
    Query(q): Query<BulanQuery>,
) -> AppResult<Response> {
    let bulan = q.bulan.as_deref().filter(|b| valid_month(b));
    let mut qb = QueryBuilder::<Sqlite>::new(
        "SELECT t.id, t.tanggal, t.kind, t.jumlah_cents, a.nama, \
                COALESCE(c.nama,''), t.catatan \
         FROM transactions t \
         JOIN accounts a ON a.id=t.akun_id AND a.user_id=t.user_id \
         LEFT JOIN categories c ON c.id=t.kategori_id AND c.user_id=t.user_id \
         WHERE t.user_id=",
    );
    qb.push_bind(uid);
    if let Some(b) = bulan {
        qb.push(" AND substr(t.tanggal,1,7)=");
        qb.push_bind(b);
    }
    qb.push(" ORDER BY t.tanggal DESC, t.id DESC");

    let rows: Vec<(i64, String, String, i64, String, String, String)> =
        qb.build_query_as().fetch_all(&state.db).await?;

    let mut csv = String::from("id,tanggal,kind,jumlah_cents,nama_akun,kategori,catatan\r\n");
    for (id, tanggal, kind, jumlah_cents, nama_akun, kategori, catatan) in rows {
        csv.push_str(&format!(
            "{},{},{},{},{},{},{}\r\n",
            id,
            csv_cell(&tanggal),
            csv_cell(&kind),
            jumlah_cents,
            csv_cell(&nama_akun),
            csv_cell(&kategori),
            csv_cell(&catatan)
        ));
    }

    let filename = match bulan {
        Some(b) => format!("attachment; filename=\"laporan-{}.csv\"", b),
        None => "attachment; filename=\"transaksi.csv\"".to_string(),
    };
    let mut res = Response::new(Body::from(csv));
    let headers = res.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/csv; charset=utf-8"));
    if let Ok(disp) = HeaderValue::from_str(&filename) {
        headers.insert(CONTENT_DISPOSITION, disp);
    }
    Ok(res)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/", get(halaman))
        .route("/export.csv", get(export_csv))
}

#[cfg(test)]
mod tests {
    use super::csv_cell;

    #[test]
    fn csv_escapes_quotes_separators_and_formulas() {
        assert_eq!(csv_cell("biasa"), "biasa");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("a\"b"), "\"a\"\"b\"");
        assert_eq!(csv_cell("baris\nbaru"), "\"baris\nbaru\"");
        assert_eq!(csv_cell("=SUM(A1)"), "'=SUM(A1)");
        assert_eq!(csv_cell("+cmd,1"), "\"'+cmd,1\"");
    }
}
