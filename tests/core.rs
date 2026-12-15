use axum::body::Body;
use axum::extract::{Form, FromRequest};
use axum::http::{header::CONTENT_TYPE, Request};
use kocek::routes::{
    accounts::{AdjustForm, CreateForm as AccountCreateForm},
    loans::{LoanForm, PayForm},
    receivables::{BayarForm, PiutangForm},
    recurring::{next_due_after, RecurringForm},
    transactions::CreateTxForm,
};
use kocek::services::debt::status_from_paid;
use kocek::services::ledger::{de_cents, de_opt_i64};
use kocek::state::{load_templates, AppState};
use kocek::time::{add_months_clamped, bulan_label, current_month_wib, parse_ymd, today_wib, valid_month};
use kocek::views::{render, rupiah, rupiah_int, rupiah_short};
use serde::Deserialize;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[test]
fn wib_dates_are_well_formed() {
    let t = today_wib();
    assert_eq!(t.len(), 10, "{}", t);
    assert!(parse_ymd(&t).is_some(), "{}", t);
    let m = current_month_wib();
    assert!(valid_month(&m), "{}", m);
    assert_eq!(&m[0..7], &t[0..7]);
}

#[test]
fn add_months_clamps_end_of_month() {
    assert_eq!(add_months_clamped("2026-01-31", 1), "2026-02-28");
    assert_eq!(add_months_clamped("2028-01-31", 1), "2028-02-29");
    assert_eq!(add_months_clamped("2026-12-15", 2), "2027-02-15");
    assert_eq!(add_months_clamped("2026-03-31", 1), "2026-04-30");
}

#[test]
fn month_validation() {
    assert!(valid_month("2026-01"));
    assert!(valid_month("2026-12"));
    assert!(!valid_month("2026-13"));
    assert!(!valid_month("2026-1"));
    assert!(!valid_month("2026/01"));
    assert_eq!(bulan_label("2026-08"), "Agu");
    assert_eq!(bulan_label("2026-01"), "Jan");
}

#[test]
fn rupiah_formatting() {
    assert_eq!(rupiah(150_000_000), "Rp 1.500.000");
    assert_eq!(rupiah(0), "Rp 0");
    assert_eq!(rupiah(-2_500_000), "-Rp 25.000");
    assert!(rupiah(i64::MIN).starts_with("-Rp "));
    assert_eq!(rupiah_short(150_000_000), "1.5jt");
    assert_eq!(rupiah_short(199_999_900), "2jt");
    assert_eq!(rupiah_short(200_000), "2rb");
    assert_eq!(rupiah_short(0), "0");
}

#[tokio::test]
async fn schema_enforces_tenant_uniqueness_and_foreign_keys() {
    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
    sqlx::raw_sql(include_str!("../schema.sql")).execute(&pool).await.unwrap();

    sqlx::query("INSERT INTO users (email, password_hash, created_at) VALUES ('a@b.c','x','now')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO accounts (user_id, nama, created_at, updated_at) VALUES (1,'Kas','now','now')")
        .execute(&pool).await.unwrap();

    let dup = sqlx::query("INSERT INTO accounts (user_id, nama, created_at, updated_at) VALUES (1,'Kas','now','now')")
        .execute(&pool).await;
    assert!(dup.is_err(), "duplicate (user_id,nama) harus ditolak");

    let orphan = sqlx::query("INSERT INTO transactions (user_id, kind, tanggal, jumlah_cents, akun_id, created_at) VALUES (1,'pemasukan','2026-01-01',100,999,'now')")
        .execute(&pool).await;
    assert!(orphan.is_err(), "akun_id harus terikat FK");
}

#[test]
fn rupiah_int_has_no_decimal_drift() {
    assert_eq!(rupiah_int(350_000_000), 3_500_000);
    assert_eq!(rupiah_int(0), 0);
    assert_eq!(rupiah_int(-250_000), -2_500);
}

#[test]
fn status_and_recurring_dates_work() {
    assert_eq!(status_from_paid(0, 100_000), ("BELUM", false));
    assert_eq!(status_from_paid(50_000, 100_000), ("SEBAGIAN", false));
    assert_eq!(status_from_paid(100_000, 100_000), ("LUNAS", true));
    assert_eq!(next_due_after("2026-01-31", "bulanan"), "2026-02-28");
    assert_eq!(next_due_after("2026-11-22", "mingguan"), "2026-11-29");
    assert_eq!(next_due_after("2026-02-28", "tahunan"), "2027-02-28");
}

#[derive(Deserialize)]
struct SampleOpt {
    #[serde(default, deserialize_with = "de_opt_i64")]
    id: Option<i64>,
    #[serde(default, deserialize_with = "de_cents")]
    amount: i64,
}

async fn parse_form<T: serde::de::DeserializeOwned>(body: &'static str) -> T {
    let req = Request::builder()
        .method("POST")
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap();
    Form::<T>::from_request(req, &()).await.unwrap().0
}

#[tokio::test]
async fn forms_accept_empty_optional_fields_and_formatted_amounts() {
    let s: SampleOpt = parse_form("id=&amount=").await;
    assert_eq!(s.id, None);
    assert_eq!(s.amount, 0);

    let acc: AccountCreateForm = parse_form("nama=BCA&saldo_cents=&ref_key=k1").await;
    assert_eq!(acc.saldo_cents, 0);

    let adj: AdjustForm = parse_form("jumlah_cents=-500000&tanggal=&catatan=").await;
    assert_eq!(adj.jumlah_cents, -500_000);

    let tx: CreateTxForm = parse_form(
        "kind=pengeluaran&tanggal=2026-11-22&jumlah_cents=1500000&akun_id=1&akun_tujuan_id=&kategori_id=&catatan=Kopi",
    ).await;
    assert_eq!(tx.akun_tujuan_id, None);
    assert_eq!(tx.kategori_id, None);
    assert_eq!(tx.jumlah_cents, 1_500_000);

    let loan: LoanForm = parse_form(
        "kode=&nama=Laptop&pokok_cents=1200000000&tenor=12&tanggal_mulai=2026-11-22&akun_id=",
    ).await;
    assert_eq!(loan.akun_id, None);
    assert_eq!(loan.tenor, 12);

    let pay: PayForm = parse_form("jumlah_cents=100000000&akun_id=").await;
    assert_eq!(pay.akun_id, None);

    let piutang: PiutangForm = parse_form("nama=Budi&jumlah_cents=5000000&akun_id=").await;
    assert_eq!(piutang.akun_id, None);

    let bayar: BayarForm = parse_form("jumlah_cents=5000000&akun_id=").await;
    assert_eq!(bayar.akun_id, None);

    let rec: RecurringForm = parse_form(
        "nama=Internet&kind=pengeluaran&jumlah=35000000&akun_id=1&kategori_id=&frekuensi=bulanan&next_due_date=2026-12-01",
    ).await;
    assert_eq!(rec.kategori_id, None);
}

async fn http_call(port: u16, method: &str, path: &str, cookie: Option<&str>, body: Option<&str>) -> (u16, String, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let payload = body.unwrap_or("");
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    if let Some(c) = cookie {
        req.push_str(&format!("Cookie: {c}\r\n"));
    }
    if body.is_some() {
        req.push_str("Content-Type: application/x-www-form-urlencoded\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    req.push_str("\r\n");
    req.push_str(payload);
    stream.write_all(req.as_bytes()).await.unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, resp_body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
    (status, head.to_string(), resp_body.to_string())
}

#[tokio::test]
async fn end_to_end_flows_and_all_pages_render_200() {
    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
    sqlx::raw_sql(include_str!("../schema.sql")).execute(&pool).await.unwrap();
    let templates = Arc::new(load_templates().unwrap());
    let state = AppState { db: pool.clone(), templates };

    let app = kocek::routes::router().with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // 1. Register user & grab session cookie
    let (st, head, _) = http_call(
        port, "POST", "/auth/register", None,
        Some("email=test%40kocek.id&nama=Tester&password=password123"),
    ).await;
    assert_eq!(st, 303);
    let cookie = head.lines()
        .find(|l| l.to_ascii_lowercase().starts_with("set-cookie:"))
        .and_then(|l| l.split(':').nth(1))
        .and_then(|v| v.trim().split(';').next())
        .unwrap()
        .to_string();

    // 2. Create two accounts (one with empty saldo_cents)
    let (st, _, _) = http_call(port, "POST", "/akun", Some(&cookie), Some("nama=Kas&saldo_cents=")).await;
    assert_eq!(st, 303);
    let (st, _, _) = http_call(port, "POST", "/akun", Some(&cookie), Some("nama=Bank&saldo_cents=50000000")).await;
    assert_eq!(st, 303);

    // 3. Record income, transfer, and check balances
    let (st, _, _) = http_call(
        port, "POST", "/transaksi", Some(&cookie),
        Some("kind=pemasukan&tanggal=2026-11-22&jumlah_cents=10000000&akun_id=1&akun_tujuan_id=&kategori_id=&catatan=Bonus"),
    ).await;
    assert_eq!(st, 303);
    let (st, _, _) = http_call(
        port, "POST", "/transaksi", Some(&cookie),
        Some("kind=transfer&tanggal=2026-11-22&jumlah_cents=2500000&akun_id=2&akun_tujuan_id=1&kategori_id=&catatan=Tarik"),
    ).await;
    assert_eq!(st, 303);

    // 3b. Penyesuaian saldo wajib ikut arus kas, bukan hilang dari ringkasan.
    let (st, _, _) = http_call(
        port, "POST", "/transaksi", Some(&cookie),
        Some("kind=penyesuaian&tanggal=2026-11-22&jumlah_cents=2500000&akun_id=1&akun_tujuan_id=&kategori_id=&catatan=Koreksi"),
    ).await;
    assert_eq!(st, 303);
    let (_, _, dash) = http_call(port, "GET", "/?bulan=2026-11", Some(&cookie), None).await;
    assert!(dash.contains("flow-adj"), "penyesuaian harus tampil di ringkasan dashboard");
    assert!(dash.contains("bar-adj"), "penyesuaian harus tampil di grafik arus kas");

    // 4. Create recurring schedule and run it once
    let (st, _, _) = http_call(
        port, "POST", "/recurring", Some(&cookie),
        Some("nama=Listrik&kind=pengeluaran&jumlah_cents=15000000&akun_id=2&kategori_id=&frekuensi=bulanan&next_due_date=2026-11-22"),
    ).await;
    assert_eq!(st, 303);
    let (st, _, _) = http_call(port, "POST", "/recurring/1/run", Some(&cookie), Some("")).await;
    assert_eq!(st, 303);

    // 5. Create piutang and pay it off -> must show LUNAS
    let (st, _, _) = http_call(
        port, "POST", "/piutang", Some(&cookie),
        Some("nama=Rina&jumlah_cents=5000000&akun_id=1"),
    ).await;
    assert_eq!(st, 303);
    let (st, _, _) = http_call(
        port, "POST", "/piutang/1/pay", Some(&cookie),
        Some("jumlah_cents=5000000&akun_id=1"),
    ).await;
    assert_eq!(st, 303);
    let (_, _, piutang_html) = http_call(port, "GET", "/piutang", Some(&cookie), None).await;
    assert!(piutang_html.contains("1 orang"), "piutang lunas counter must show 1 orang");

    // 5b. Filter bulan cicilan hanya menampilkan angsuran dengan jatuh tempo di bulan itu.
    let (st, _, _) = http_call(
        port, "POST", "/cicilan/loan", Some(&cookie),
        Some("nama=Laptop&kode=&pokok_cents=20000000&tenor=2&tanggal_mulai=2026-11-01&catatan=&akun_id=1&ref_key=test-loan-filter"),
    ).await;
    assert_eq!(st, 303);
    let (code, _, des) = http_call(port, "GET", "/cicilan?bulan=2026-12", Some(&cookie), None).await;
    assert_eq!(code, 200);
    assert!(des.contains("Angsuran ke-1") && !des.contains("Angsuran ke-2"), "filter 2026-12 salah");
    let (code, _, jan) = http_call(port, "GET", "/cicilan?bulan=2027-01", Some(&cookie), None).await;
    assert_eq!(code, 200);
    assert!(jan.contains("Angsuran ke-2") && !jan.contains("Angsuran ke-1"), "filter 2027-01 salah");

    // 5c. Kartu pinjaman diurutkan dari jatuh tempo belum lunas terdekat, yang sudah lunas di bawah.
    let (st, _, _) = http_call(
        port, "POST", "/cicilan/loan", Some(&cookie),
        Some("nama=LunasDuluan&kode=LUN-1&pokok_cents=10000000&tenor=1&tanggal_mulai=2026-10-01&akun_id=1"),
    ).await;
    assert_eq!(st, 303);
    let (lunas_inst_id,): (i64,) = sqlx::query_as(
        "SELECT i.id FROM installments i JOIN loans l ON l.id = i.loan_id WHERE l.kode = 'LUN-1'",
    ).fetch_one(&pool).await.unwrap();
    let (st, _, _) = http_call(
        port, "POST", &format!("/cicilan/{lunas_inst_id}/pay"), Some(&cookie),
        Some("jumlah_cents=10000000&akun_id=1"),
    ).await;
    assert_eq!(st, 303);
    let (st, _, _) = http_call(
        port, "POST", "/cicilan/loan", Some(&cookie),
        Some("nama=MepetBanget&kode=MEP-1&pokok_cents=10000000&tenor=1&tanggal_mulai=2026-10-15&akun_id=1"),
    ).await;
    assert_eq!(st, 303);
    let (code, _, cicilan_all) = http_call(port, "GET", "/cicilan", Some(&cookie), None).await;
    assert_eq!(code, 200);
    assert!(cicilan_all.contains("Jadwal tagihan per bulan"), "kartu tagihan per bulan harus tampil");
    assert!(cicilan_all.contains("/cicilan?bulan=2026-12"), "tautan filter bulan 2026-12 harus ada");
    let pos_mepet = cicilan_all.find("MepetBanget").unwrap(); // jatuh tempo 2026-11-15
    let pos_laptop = cicilan_all.find("Laptop").unwrap(); // jatuh tempo 2026-12-01
    let pos_lunas = cicilan_all.find("LunasDuluan").unwrap(); // sudah lunas -> paling bawah
    assert!(pos_mepet < pos_laptop && pos_laptop < pos_lunas, "urutan jatuh tempo cicilan salah");

    // 6. All main routes render HTTP 200 cleanly (including /kategori, /kalender, /ai, /inbox, /couple)
    for route in ["/", "/akun", "/akun/1", "/ai", "/couple", "/inbox", "/transaksi", "/kategori", "/kalender", "/cicilan", "/piutang", "/budget", "/goals", "/recurring", "/laporan", "/settings"] {
        let (code, _, body) = http_call(port, "GET", route, Some(&cookie), None).await;
        assert_eq!(code, 200, "route {route} failed with status {code}: {body}");
        assert!(!body.contains("Terjadi kesalahan"), "route {route} returned error page");
    }

    // 6b. Stage 1: Quick-Add JSON endpoint, Edit transaction balance reversal, Search, Category CRUD, Settings AI/Payday
    let (s1_pre,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1").fetch_one(&pool).await.unwrap();
    let (s2_pre,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=2").fetch_one(&pool).await.unwrap();

    // Create custom category -> assign via Quick-Add AJAX -> edit transaction account & nominal -> delete category safely
    let (st, _, _) = http_call(
        port, "POST", "/kategori", Some(&cookie),
        Some("nama=Ngopi&kind=pengeluaran&warna=%23c8f169&ref_key=kat-1"),
    ).await;
    assert_eq!(st, 303);
    let (kat_id,): (i64,) = sqlx::query_as("SELECT id FROM categories WHERE nama='Ngopi'")
        .fetch_one(&pool).await.unwrap();

    let (q_code, _, q_body) = http_call(
        port, "POST", "/transaksi/quick", Some(&cookie),
        Some(&format!("kind=pengeluaran&tanggal=2026-11-25&jumlah_cents=3500000&akun_id=1&kategori_id={kat_id}&catatan=Espresso+Pagi&ref_key=qtx-1")),
    ).await;
    assert_eq!(q_code, 200, "quick add failed: {q_body}");
    let q_json: serde_json::Value = serde_json::from_str(&q_body).unwrap();
    assert_eq!(q_json["ok"], serde_json::json!(true));
    let quick_tx_id = q_json["id"].as_i64().unwrap();

    let (s1_mid,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1").fetch_one(&pool).await.unwrap();
    assert_eq!(s1_mid, s1_pre - 3_500_000, "quick add harus memotong saldo akun 1");

    // Edit transaksi: pindahkan dari akun 1 (Rp 35rb) ke akun 2 (Rp 50rb) -> akun 1 kembali penuh, akun 2 berkurang Rp 50rb
    let (st, _, _) = http_call(
        port, "POST", &format!("/transaksi/{quick_tx_id}/edit"), Some(&cookie),
        Some(&format!("kind=pengeluaran&tanggal=2026-11-25&jumlah_cents=5000000&akun_id=2&kategori_id={kat_id}&catatan=Espresso+Double&ref_key=etx-1")),
    ).await;
    assert_eq!(st, 303);
    let (s1_post_edit,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1").fetch_one(&pool).await.unwrap();
    let (s2_post_edit,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=2").fetch_one(&pool).await.unwrap();
    assert_eq!(s1_post_edit, s1_pre, "edit pindah akun harus mengembalikan saldo akun lama");
    assert_eq!(s2_post_edit, s2_pre - 5_000_000, "edit pindah akun harus memotong saldo akun baru");

    // Search & filter transaksi + kalender tanggal spesifik
    let (code, _, search_html) = http_call(port, "GET", "/transaksi?q=espresso&akun_id=2", Some(&cookie), None).await;
    assert_eq!(code, 200);
    assert!(search_html.contains("Espresso Double"));
    let (code, _, cal_html) = http_call(port, "GET", "/kalender?bulan=2026-11&tanggal=2026-11-25", Some(&cookie), None).await;
    assert_eq!(code, 200);
    assert!(cal_html.contains("Espresso Double"));

    // Hapus transaksi tadi agar ekspektasi saldo test selanjutnya tetap identik, lalu uji edit & hapus kategori
    let (st, _, _) = http_call(
        port, "POST", &format!("/transaksi/{quick_tx_id}/delete"), Some(&cookie),
        Some("ref_key=dtx-1"),
    ).await;
    assert_eq!(st, 303);
    let (st, _, _) = http_call(
        port, "POST", &format!("/kategori/{kat_id}/edit"), Some(&cookie),
        Some("nama=Kopi+Sore&kind=pengeluaran&warna=%2310b981&ref_key=kat-ed-1"),
    ).await;
    assert_eq!(st, 303);
    let (st, _, _) = http_call(
        port, "POST", &format!("/kategori/{kat_id}/delete"), Some(&cookie),
        Some("ref_key=kat-del-1"),
    ).await;
    assert_eq!(st, 303);

    // Settings: simpan payday_day & konfigurasi endpoint AI, lalu verifikasi 50/30/20 & skor kesehatan
    let (st, _, _) = http_call(
        port, "POST", "/settings", Some(&cookie),
        Some("gaji_cents=1000000000&payday_day=25&nama=TesterPro&ref_key=set-payday-1"),
    ).await;
    assert_eq!(st, 303);
    let (_, _, bud_html) = http_call(port, "GET", "/budget", Some(&cookie), None).await;
    assert!(bud_html.contains("50% Kebutuhan pokok"));
    assert!(bud_html.contains("30% Keinginan"));
    assert!(bud_html.contains("20% Tabungan"));
    let (_, _, dash_s2) = http_call(port, "GET", "/", Some(&cookie), None).await;
    assert!(dash_s2.contains("Aman dibelanjakan hari ini"));
    assert!(dash_s2.contains("Kesehatan finansial"));
    assert!(dash_s2.contains("tgl 25"));

    // Stage 3: /ai/parse & /ai/chat (dalam mode analis lokal sebelum endpoint eksternal diisi)
    let (p_code, _, p_body) = http_call(
        port, "POST", "/ai/parse", Some(&cookie),
        Some("teks=beli+kopi+25rb+pakai+bank"),
    ).await;
    assert_eq!(p_code, 200);
    let p_json: serde_json::Value = serde_json::from_str(&p_body).unwrap();
    assert_eq!(p_json["ok"], true);
    assert_eq!(p_json["draft"]["jumlah_cents"], 2_500_000);
    assert_eq!(p_json["draft"]["akun_id"], 2);

    let (st, _, _) = http_call(
        port, "POST", "/ai/chat", Some(&cookie),
        Some("pesan=Catat+makan+siang+40rb+pakai+kas&ref_key=aichat-1"),
    ).await;
    assert_eq!(st, 303);
    let (code, _, ai_html) = http_call(port, "GET", "/ai", Some(&cookie), None).await;
    assert_eq!(code, 200);
    assert!(ai_html.contains("Konfirmasi simpan"), "draf transaksi harus tampil di percakapan AI");

    // Stage 3b: Perintah tambah cicilan 68613x6 tanggal 12 des tiktokpaylater -> draf -> konfirmasi -> 6 angsuran tercipta & idempoten
    let (st, _, _) = http_call(
        port, "POST", "/ai/chat", Some(&cookie),
        Some("pesan=tambahin+cicilan+68613x6+tanggal+12+des+tiktokpaylater&ref_key=aichat-loan-1"),
    ).await;
    assert_eq!(st, 303);
    let (loan_msg_id,): (i64,) = sqlx::query_as(
        "SELECT id FROM ai_messages WHERE user_id=1 AND role='assistant' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let (_, _, ai_loan_html) = http_call(port, "GET", "/ai", Some(&cookie), None).await;
    assert!(ai_loan_html.contains("Konfirmasi simpan cicilan"));
    assert!(ai_loan_html.contains("TikTokPaylater"));
    assert!(ai_loan_html.contains("Rp 411.678"));

    let (s1_b4_ailoan,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1")
        .fetch_one(&pool).await.unwrap();
    let (st, _, _) = http_call(
        port, "POST", &format!("/ai/draft/{loan_msg_id}/confirm"), Some(&cookie), Some(""),
    ).await;
    assert_eq!(st, 303);
    // Konfirmasi kedua pada draf yang sama tidak boleh membuat pinjaman duplikat
    let (st, _, _) = http_call(
        port, "POST", &format!("/ai/draft/{loan_msg_id}/confirm"), Some(&cookie), Some(""),
    ).await;
    assert_eq!(st, 303);

    let (tt_count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM loans WHERE user_id=1 AND nama='TikTokPaylater'")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(tt_count, 1, "konfirmasi cicilan AI harus tepat 1 pinjaman (idempoten)");
    let (tt_id, tt_tenor, tt_mulai): (i64, i64, String) = sqlx::query_as(
        "SELECT id, tenor, tanggal_mulai FROM loans WHERE user_id=1 AND nama='TikTokPaylater'",
    )
    .fetch_one(&pool).await.unwrap();
    assert_eq!(tt_tenor, 6);
    assert!(tt_mulai.ends_with("-12-12"), "tanggal mulai harus 12 Des, dapat {tt_mulai}");
    let (inst_cnt, inst_sum, inst_min): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), SUM(jumlah_cents), MIN(jumlah_cents) FROM installments WHERE loan_id=?",
    )
    .bind(tt_id).fetch_one(&pool).await.unwrap();
    assert_eq!(inst_cnt, 6);
    assert_eq!(inst_min, 6_861_300);
    assert_eq!(inst_sum, 41_167_800);
    let (s1_aft_ailoan,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(s1_aft_ailoan, s1_b4_ailoan, "cicilan PayLater dari AI tidak boleh mengubah saldo akun");
    let (_, _, ai_saved_html) = http_call(port, "GET", "/ai", Some(&cookie), None).await;
    assert!(ai_saved_html.contains("Cicilan tersimpan"));
    // Bersihkan pinjaman uji agar ekspektasi saldo/pinjaman test berikutnya tetap bersih
    let (st, _, _) = http_call(port, "POST", &format!("/cicilan/{tt_id}/delete"), Some(&cookie), Some("")).await;
    assert_eq!(st, 303);

    // Stage 3c: Konfirmasi draf transaksi AI (aichat-1) memotong saldo & idempoten pada klik kedua
    let (tx_msg_id,): (i64,) = sqlx::query_as(
        "SELECT id FROM ai_messages WHERE user_id=1 AND role='assistant' AND draft_json LIKE '%makan siang%' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let (s1_b4_aitx,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1")
        .fetch_one(&pool).await.unwrap();
    let (st, _, _) = http_call(
        port, "POST", &format!("/ai/draft/{tx_msg_id}/confirm"), Some(&cookie), Some(""),
    ).await;
    assert_eq!(st, 303);
    let (st, _, _) = http_call(
        port, "POST", &format!("/ai/draft/{tx_msg_id}/confirm"), Some(&cookie), Some(""),
    ).await;
    assert_eq!(st, 303);
    let (s1_aft_aitx,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(s1_aft_aitx, s1_b4_aitx - 4_000_000, "konfirmasi transaksi AI harus memotong saldo tepat 1x");
    let (ai_tx_id,): (i64,) = sqlx::query_as(
        "SELECT id FROM transactions WHERE user_id=1 AND catatan LIKE '%makan siang%' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&pool).await.unwrap();
    let (st, _, _) = http_call(port, "POST", &format!("/transaksi/{ai_tx_id}/delete"), Some(&cookie), Some("ref_key=aitx-clean")).await;
    assert_eq!(st, 303);

    // Stage 3d: /ai/transcribe menolak format audio tak valid & meminta konfigurasi AI bila belum diatur
    let (tr_bad, _, tr_bad_body) = http_call(
        port, "POST", "/ai/transcribe", Some(&cookie), Some("audio_data=invalid"),
    ).await;
    assert_eq!(tr_bad, 400);
    assert!(tr_bad_body.contains("\"ok\":false"));
    let (tr_nocfg, _, tr_nocfg_body) = http_call(
        port, "POST", "/ai/transcribe", Some(&cookie),
        Some("audio_data=data%3Aaudio%2Fwav%3Bbase64%2CUklGRiQAAABXQVZFZm10IBAAAAABAAEA"),
    ).await;
    assert_eq!(tr_nocfg, 400);
    assert!(tr_nocfg_body.contains("Pengaturan"));

    // Stage 4: iPhone Webhook ingest (token auth, tanpa cookie) -> Kotak Masuk Draf -> Approve -> Cleanup
    let (unauth_code, _, _) = http_call(port, "POST", "/api/webhook/ingest", None, Some("text=kopi+25rb")).await;
    assert_eq!(unauth_code, 401);

    let (wh_token,): (String,) = sqlx::query_as("SELECT nilai FROM settings WHERE user_id=1 AND kunci='webhook_token'")
        .fetch_one(&pool).await.unwrap();
    let (wh_code, _, wh_body) = http_call(
        port, "POST", &format!("/api/webhook/ingest?token={wh_token}&source=Back+Tap"),
        None,
        Some("text=Pembayaran+QRIS%0AMerchant%0AINDOMARET%0ATotal+Bayar+IDR+42.500%2C00"),
    ).await;
    assert_eq!(wh_code, 200, "webhook failed: {wh_body}");
    let wh_json: serde_json::Value = serde_json::from_str(&wh_body).unwrap();
    assert_eq!(wh_json["mode"], "draft");

    let (draft_id, draft_cents): (i64, i64) = sqlx::query_as("SELECT id, jumlah_cents FROM inbox_drafts WHERE user_id=1")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(draft_cents, 4_250_000, "IDR 42.500,00 harus terbaca Rp 42.500 (4.250.000 cents)");

    let (_, _, inbox_html) = http_call(port, "GET", "/inbox", Some(&cookie), None).await;
    assert!(inbox_html.contains("QRIS · INDOMARET"));
    assert!(inbox_html.contains("1 draf"));

    let (s1_b4_inb,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1").fetch_one(&pool).await.unwrap();
    let (st, _, _) = http_call(
        port, "POST", &format!("/inbox/{draft_id}/approve"), Some(&cookie),
        Some("kind=pengeluaran&tanggal=2026-12-01&jumlah_cents=4250000&akun_id=1&catatan=QRIS+INDOMARET&ref_key=inb-ok-1"),
    ).await;
    assert_eq!(st, 303);
    let (s1_aft_inb,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1").fetch_one(&pool).await.unwrap();
    assert_eq!(s1_aft_inb, s1_b4_inb - 4_250_000);
    let (inb_tx_id,): (i64,) = sqlx::query_as("SELECT id FROM transactions WHERE catatan='QRIS INDOMARET'")
        .fetch_one(&pool).await.unwrap();
    let (st, _, _) = http_call(port, "POST", &format!("/transaksi/{inb_tx_id}/delete"), Some(&cookie), Some("ref_key=inb-cleanup-1")).await;
    assert_eq!(st, 303);

    let (st, _, _) = http_call(
        port, "POST", "/settings/ai", Some(&cookie),
        Some("ai_base_url=http%3A%2F%2F127.0.0.1%3A20128%2Fv1&ai_model=gemini-2.5-flash&ai_api_key=sk-test&ref_key=ai-1"),
    ).await;
    assert_eq!(st, 303);
    let (_, _, set_html) = http_call(port, "GET", "/settings", Some(&cookie), None).await;
    assert!(set_html.contains("Siap dipakai"));
    assert!(!set_html.contains("sk-test"), "API key mentah tidak boleh bocor di HTML");

    // 7. Styled error response on invalid transaction
    let (code, _, err_body) = http_call(
        port, "POST", "/transaksi", Some(&cookie),
        Some("kind=pengeluaran&tanggal=2026-11-22&jumlah_cents=0&akun_id=1"),
    ).await;
    assert_eq!(code, 400);
    assert!(err_body.contains("/static/app.css"));
    assert!(err_body.contains("Kembali"));

    // 8. Second user registration must be blocked by default once a user exists
    let (st, _, reg_body) = http_call(
        port, "POST", "/auth/register", None,
        Some("email=intruder%40kocek.id&nama=Intruder&password=password123"),
    ).await;
    assert_eq!(st, 200);
    assert!(reg_body.contains("Pendaftaran akun baru ditutup"));

    // 9. Check direct template render helper still works
    let _ = render(&state, "login.html", serde_json::Map::new()).unwrap();

    // 10. Regression checks for audit fixes
    // 10a. Security headers & privacy toggle markup present on HTML responses
    let (code, head, dash_body) = http_call(port, "GET", "/", Some(&cookie), None).await;
    assert_eq!(code, 200);
    assert!(dash_body.contains("/static/app.css?v="), "app.css harus punya query versi cache-busting");
    assert!(dash_body.contains("data-priv-toggle"), "tombol sembunyikan saldo harus tampil");
    assert!(dash_body.contains("kocek_hide_saldo"), "skrip anti-flash privasi harus ada di head");
    assert!(dash_body.contains("i-eye") && dash_body.contains("i-eye-off"), "ikon mata privasi harus dimuat");
    assert!(dash_body.contains("data-live-saldo data-priv"), "saldo utama harus bertanda data-priv");
    let (_, _, akun_body) = http_call(port, "GET", "/akun", Some(&cookie), None).await;
    assert!(akun_body.contains("account-saldo\" data-priv"), "saldo kartu akun harus bertanda data-priv");
    let (_, _, set_priv_body) = http_call(port, "GET", "/settings", Some(&cookie), None).await;
    assert!(set_priv_body.contains("data-priv-input"), "input gaji harus bertanda data-priv-input");
    let head_lc = head.to_ascii_lowercase();
    assert!(head_lc.contains("x-content-type-options: nosniff"));
    assert!(head_lc.contains("x-frame-options: deny"));
    assert!(head_lc.contains("cache-control: no-store"));

    // 10b. Two account adjustments with empty ref_key must both succeed (no UNIQUE crash on "")
    // plus mode=target syncs exact balance without manual delta math
    let (st, _, _) = http_call(port, "POST", "/akun/1/adjust", Some(&cookie), Some("jumlah_cents=10000&ref_key=")).await;
    assert_eq!(st, 303);
    let (st, _, _) = http_call(port, "POST", "/akun/1/adjust", Some(&cookie), Some("jumlah_cents=20000&ref_key=")).await;
    assert_eq!(st, 303);
    let (s1_cur,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1").fetch_one(&pool).await.unwrap();
    let (st, _, _) = http_call(
        port, "POST", "/akun/1/adjust", Some(&cookie),
        Some(&format!("mode=target&target_cents={}&ref_key=sync-1", s1_cur + 50_000)),
    ).await;
    assert_eq!(st, 303);
    let (s1_synced,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1").fetch_one(&pool).await.unwrap();
    assert_eq!(s1_synced, s1_cur + 50_000);

    // 10c. Deleting account referenced only by recurring returns clean 400 (not 500)
    let (st, _, _) = http_call(port, "POST", "/akun", Some(&cookie), Some("nama=DompetRec&saldo_cents=0")).await;
    assert_eq!(st, 303);
    let (st, _, _) = http_call(
        port, "POST", "/recurring", Some(&cookie),
        Some("nama=Cloud&kind=pengeluaran&jumlah_cents=100000&akun_id=3&frekuensi=mingguan&next_due_date=2026-12-01"),
    ).await;
    assert_eq!(st, 303);
    let (code, _, body) = http_call(port, "POST", "/akun/3/delete", Some(&cookie), Some("")).await;
    assert_eq!(code, 400);
    assert!(body.contains("jadwal berulang"));

    // 10d. Invalid recurring frekuensi rejected cleanly
    let (code, _, _) = http_call(
        port, "POST", "/recurring", Some(&cookie),
        Some("nama=Bad&kind=pengeluaran&jumlah_cents=10000&akun_id=1&frekuensi=harian&next_due_date=2026-12-01"),
    ).await;
    assert_eq!(code, 400);

    // 10e. Non-transfer transaction ignores stray akun_tujuan_id + CSV neutralizes formulas
    let (st, _, _) = http_call(
        port, "POST", "/transaksi", Some(&cookie),
        Some("kind=pengeluaran&tanggal=2026-11-22&jumlah_cents=100000&akun_id=1&akun_tujuan_id=2&catatan=%3DSUM(A1)"),
    ).await;
    assert_eq!(st, 303);
    let stray: (Option<i64>,) = sqlx::query_as(
        "SELECT akun_tujuan_id FROM transactions WHERE catatan = '=SUM(A1)' LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stray.0, None);
    let (code, _, csv_body) = http_call(port, "GET", "/transaksi/export.csv", Some(&cookie), None).await;
    assert_eq!(code, 200);
    assert!(csv_body.contains("'=SUM(A1)"), "CSV formula must be neutralized: {csv_body}");
    let (code, _, lap_csv) = http_call(port, "GET", "/laporan/export.csv?bulan=2026-11", Some(&cookie), None).await;
    assert_eq!(code, 200);
    assert!(lap_csv.contains("'=SUM(A1)"));

    // 10f. Arbitrary ?notice= query text is not reflected; known code is mapped
    let (_, _, spoof) = http_call(port, "GET", "/settings?notice=Akun+diblokir", Some(&cookie), None).await;
    assert!(!spoof.contains("Akun diblokir"));
    let (_, _, valid_notice) = http_call(port, "GET", "/settings?notice=saved", Some(&cookie), None).await;
    assert!(valid_notice.contains("Pengaturan tersimpan."));

    // 10g. Deleting a migrated loan (pokok_cents=0) must not alter account balances;
    // deleting a Kocek-created loan reverses on its disbursed account (akun_id=2), not akun_id=1.
    let (saldo1_before,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1")
        .fetch_one(&pool).await.unwrap();
    let (saldo2_before,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=2")
        .fetch_one(&pool).await.unwrap();
    sqlx::query("INSERT INTO loans (id,user_id,kode,nama,pokok_cents,tenor,tanggal_mulai,created_at) VALUES (99,1,'MIG-1','Migrasi',0,1,'2026-10-01','2026-10-01T00:00:00Z')")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO installments (user_id,loan_id,no,jatuh_tempo,jumlah_cents,paid_cents) VALUES (1,99,1,'2026-11-01',50000000,0)")
        .execute(&pool).await.unwrap();
    let (st, _, _) = http_call(port, "POST", "/cicilan/99/delete", Some(&cookie), Some("")).await;
    assert_eq!(st, 303);
    let (saldo1_after_mig,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(saldo1_after_mig, saldo1_before, "hapus pinjaman migrasi tidak boleh memotong saldo");

    let (st, _, _) = http_call(
        port, "POST", "/cicilan/loan", Some(&cookie),
        Some("nama=HP&kode=HP-1&pokok_cents=30000000&tenor=2&tanggal_mulai=2026-11-01&akun_id=2"),
    ).await;
    assert_eq!(st, 303);
    let (hp_id,): (i64,) = sqlx::query_as("SELECT id FROM loans WHERE kode='HP-1'")
        .fetch_one(&pool).await.unwrap();
    let (st, _, _) = http_call(port, "POST", &format!("/cicilan/{hp_id}/delete"), Some(&cookie), Some("")).await;
    assert_eq!(st, 303);
    let (saldo1_after,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1")
        .fetch_one(&pool).await.unwrap();
    let (saldo2_after,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=2")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(saldo1_after, saldo1_before);
    assert_eq!(saldo2_after, saldo2_before);

    // 10g2. Membuat & menghapus cicilan tanpa akun pencairan tidak boleh mengubah saldo akun mana pun.
    let (st, _, _) = http_call(
        port, "POST", "/cicilan/loan", Some(&cookie),
        Some("nama=TagihanPaylater&kode=PL-1&pokok_cents=31200000&tenor=1&tanggal_mulai=2026-12-01&akun_id="),
    ).await;
    assert_eq!(st, 303);
    let (s1_pl,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(s1_pl, saldo1_before, "cicilan tanpa akun tidak boleh menambah saldo");
    let (pl_id,): (i64,) = sqlx::query_as("SELECT id FROM loans WHERE kode='PL-1'")
        .fetch_one(&pool).await.unwrap();
    let (st, _, _) = http_call(port, "POST", &format!("/cicilan/{pl_id}/delete"), Some(&cookie), Some("")).await;
    assert_eq!(st, 303);
    let (s1_pl_del,): (i64,) = sqlx::query_as("SELECT saldo_cents FROM accounts WHERE id=1")
        .fetch_one(&pool).await.unwrap();
    assert_eq!(s1_pl_del, saldo1_before, "hapus cicilan tanpa pencairan tidak boleh memotong saldo");

    // 10h. Stage 5: Mode Couple (6-digit invite registration, shared wallet, 100% personal isolation)
    let (st, _, _) = http_call(
        port, "POST", "/couple/create", Some(&cookie),
        Some("nama=Kas+Berdua&ref_key=cp-create-1"),
    ).await;
    assert_eq!(st, 303);

    // Dalam Mode Couple aktif, akun pribadi Tester ("DompetRec") tidak boleh bocor ke daftar akun bersama
    let (_, _, couple_akun_html) = http_call(port, "GET", "/akun", Some(&cookie), None).await;
    assert!(couple_akun_html.contains("Kas Bersama"));
    assert!(!couple_akun_html.contains("DompetRec"), "akun pribadi tidak boleh terlihat di Ruang Bersama");

    let (inv_code, shared_acc_id): (String, i64) = sqlx::query_as(
        "SELECT cs.invite_code, a.id FROM couple_spaces cs \
         JOIN accounts a ON a.user_id = cs.ledger_user_id LIMIT 1",
    ).fetch_one(&pool).await.unwrap();
    assert_eq!(inv_code.len(), 6);

    // Pasangan mendaftar memakai kode 6 digit -> berhasil & kode langsung hangus untuk orang ke-3
    let (p_st, p_head, _) = http_call(
        port, "POST", "/auth/register", None,
        Some(&format!("email=pasangan%40kocek.id&nama=Pasangan&password=password123&kode={inv_code}")),
    ).await;
    assert_eq!(p_st, 303);
    let partner_cookie = p_head.lines()
        .find(|l| l.to_ascii_lowercase().starts_with("set-cookie:"))
        .and_then(|l| l.split(':').nth(1))
        .and_then(|v| v.trim().split(';').next())
        .unwrap()
        .to_string();

    let (third_st, _, third_body) = http_call(
        port, "POST", "/auth/register", None,
        Some(&format!("email=orang3%40kocek.id&nama=Orang3&password=password123&kode={inv_code}")),
    ).await;
    assert_eq!(third_st, 200);
    assert!(third_body.contains("tidak valid"), "kode undangan yang sudah dipakai harus ditolak");

    // Pasangan mencatat pemasukan Rp 500.000 ke Kas Bersama -> Tester langsung melihatnya di Ruang Bersama
    let (st, _, _) = http_call(
        port, "POST", "/transaksi", Some(&partner_cookie),
        Some(&format!("kind=pemasukan&tanggal=2026-12-01&jumlah_cents=50000000&akun_id={shared_acc_id}&catatan=Patungan+Dapur&ref_key=cp-tx-1")),
    ).await;
    assert_eq!(st, 303);
    let (_, _, shared_tx_html) = http_call(port, "GET", "/transaksi", Some(&cookie), None).await;
    assert!(shared_tx_html.contains("Patungan Dapur"));

    // Pindah kembali ke Dompet Pribadi -> transaksi bersama tidak tercampur ke buku kas pribadi
    let (st, _, _) = http_call(port, "POST", "/couple/switch", Some(&cookie), Some("mode=pribadi&return_to=/transaksi")).await;
    assert_eq!(st, 303);
    let (_, _, priv_tx_html) = http_call(port, "GET", "/transaksi", Some(&cookie), None).await;
    assert!(!priv_tx_html.contains("Patungan Dapur"), "transaksi bersama tidak boleh bocor ke Dompet Pribadi");

    // 10i. Logout requires POST (GET rejected with 405), and POST invalidates session
    let (code, _, _) = http_call(port, "GET", "/auth/logout", Some(&cookie), None).await;
    assert_eq!(code, 405);
    let (st, _, _) = http_call(port, "POST", "/auth/logout", Some(&cookie), Some("")).await;
    assert_eq!(st, 303);
    let (st, _, _) = http_call(port, "GET", "/", Some(&cookie), None).await;
    assert_eq!(st, 303, "session harus tidak valid setelah logout");
}
